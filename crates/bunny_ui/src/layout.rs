//! Proposal/response layout — the protocol and the algorithms, headless.
//!
//! The contract has two phases and three rules:
//!
//! 1. **The parent proposes** ([`Proposal`] — `None` = "you decide"),
//!    **the child answers** with a [`Size`], **the parent positions**. The
//!    answer is a TOTAL function of the proposal: every proposal has an
//!    answer, there is no layout error.
//! 2. **Measuring returns a [`Fit`]** — what measurement found and
//!    placement reuses. `place` consumes the `Fit` **by value**: the type
//!    system guarantees the phase order (no placing without measuring, no
//!    placing twice) and that nothing gets measured twice.
//! 3. **Shrinking is the container's decision, in the proposal.** There is
//!    no "automatic minimum" that leaks from the content behind the
//!    scenes, and no visual property that changes size semantics: a
//!    [`LayoutNode::Scroll`] answers what it was offered on the scroll
//!    axis and keeps the content size to itself — no `min_h(0)` anywhere.
//!
//! The [`LayoutNode`] is the RUNTIME tree that render produces: the body
//! runs ONCE per pass and emits print and layout together (evaluating
//! twice would duplicate identity anchors). After the bodies are
//! evaluated, everything reduces to the built-ins — a closed set, so an
//! enum. Text metrics come from the frame's [`TextEngine`] (the house's
//! deterministic [`PixelFont`] by default — 8px per character, 16px per
//! line; CoreText on Mac); the frames come out addressed by the identity
//! path of the boundaries.
//!
//! [`PixelFont`]: crate::text_engine::PixelFont

use motor::hash::FxHashMap as HashMap;
use motor::state::LayoutDirection;
use motor::views::ContentMode;
use std::rc::Rc;
use std::sync::Arc;

use crate::image_engine::{ImageEngine, ImageSource, RawImages, intrinsic_of};
use crate::text_engine::{FontPatch, FontSpec, MeasureCache, PixelFont, TextEngine};

mod grid;
pub use grid::{CellArea, grid_cells};
mod paragraph;
pub use paragraph::{Decoration, InkSpan, RuleInk, RunStyle, TextMarks, TextRun};

/// Logical pixels. Snapping to device pixels is the real backend's
/// decision, at a single point of the pipeline — never spread around.
pub type Px = f64;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Size {
    pub width: Px,
    pub height: Px,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Point {
    pub x: Px,
    pub y: Px,
}

impl Point {
    /// The origin — where a box's own coordinates start.
    pub const ZERO: Point = Point { x: 0.0, y: 0.0 };
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect {
    pub origin: Point,
    pub size: Size,
}

/// The four corners of a box, clockwise from the top left.
///
/// One number spreads to all four, so everything that has a single
/// radius stays what it was: `.corner_radius(8.0)` and
/// `Corners::all(8.0)` are the same value.
///
/// The shape that needs four is a figure made of BANDS — a selection
/// over three lines rounds the top of the first, nothing on the
/// middle, and the bottom of the last:
///
/// ```ignore
/// painter.fill_rounded(first,  tint, Corners::top(4.0));
/// painter.fill_rounded(middle, tint, Corners::ZERO);
/// painter.fill_rounded(last,   tint, Corners::bottom(4.0));
/// ```
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Corners {
    pub top_left: Px,
    pub top_right: Px,
    pub bottom_right: Px,
    pub bottom_left: Px,
}

impl Corners {
    /// Four square corners — the plain rectangle.
    pub const ZERO: Corners =
        Corners { top_left: 0.0, top_right: 0.0, bottom_right: 0.0, bottom_left: 0.0 };

    /// The same radius on all four.
    pub const fn all(radius: Px) -> Corners {
        Corners {
            top_left: radius,
            top_right: radius,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    /// Rounds the two TOP corners and leaves the bottom square — the
    /// first band of a stack.
    pub const fn top(radius: Px) -> Corners {
        Corners { top_left: radius, top_right: radius, ..Corners::ZERO }
    }

    /// Rounds the two BOTTOM corners — the last band of a stack.
    pub const fn bottom(radius: Px) -> Corners {
        Corners { bottom_right: radius, bottom_left: radius, ..Corners::ZERO }
    }

    /// Rounds the two LEFT corners — the first cell of a row.
    pub const fn left(radius: Px) -> Corners {
        Corners { top_left: radius, bottom_left: radius, ..Corners::ZERO }
    }

    /// Rounds the two RIGHT corners — the last cell of a row.
    pub const fn right(radius: Px) -> Corners {
        Corners { top_right: radius, bottom_right: radius, ..Corners::ZERO }
    }

    /// Are all four square? The straight rectangle takes the short path
    /// in every pipeline.
    pub fn is_zero(&self) -> bool {
        self.max() <= 0.0
    }

    /// The one radius all four share, if they do — what a consumer with
    /// room for a single number asks before it spends four.
    pub fn uniform(&self) -> Option<Px> {
        (self.top_left == self.top_right
            && self.top_left == self.bottom_right
            && self.top_left == self.bottom_left)
            .then_some(self.top_left)
    }

    /// The largest of the four — the reach a corner loop must cover.
    pub fn max(&self) -> Px {
        self.top_left.max(self.top_right).max(self.bottom_right).max(self.bottom_left)
    }

    /// Each corner cut to the box it rounds: never negative, never more
    /// than half a side. A radius under half a pixel becomes square —
    /// the straight rectangle it already painted as.
    pub fn clamped(&self, width: Px, height: Px) -> Corners {
        let cut = |radius: Px| {
            let radius = radius.max(0.0).min(width / 2.0).min(height / 2.0);
            if radius < 0.5 { 0.0 } else { radius }
        };
        Corners {
            top_left: cut(self.top_left),
            top_right: cut(self.top_right),
            bottom_right: cut(self.bottom_right),
            bottom_left: cut(self.bottom_left),
        }
    }
}

impl From<Px> for Corners {
    fn from(radius: Px) -> Corners {
        Corners::all(radius)
    }
}

impl std::ops::Mul<Px> for &Corners {
    type Output = Corners;

    fn mul(self, factor: Px) -> Corners {
        *self * factor
    }
}

impl std::ops::Mul<Px> for Corners {
    type Output = Corners;

    /// The device-pixel scale reaches all four at once.
    fn mul(self, factor: Px) -> Corners {
        Corners {
            top_left: self.top_left * factor,
            top_right: self.top_right * factor,
            bottom_right: self.bottom_right * factor,
            bottom_left: self.bottom_left * factor,
        }
    }
}

/// The parent's proposal. `None` on an axis = "answer your ideal size".
///
/// Deliberately **no `Default`**: a forgotten value cannot silently
/// degrade into "minimum" — whoever proposes chooses, always.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Proposal {
    pub width: Option<Px>,
    pub height: Option<Px>,
}

impl Proposal {
    /// An exact proposal on both axes.
    pub fn exact(size: Size) -> Self {
        Proposal { width: Some(size.width), height: Some(size.height) }
    }

    /// "You decide" on both axes — the child's ideal size.
    pub fn unspecified() -> Self {
        Proposal { width: None, height: None }
    }
}

/// The main axis of a stack.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Axis {
    Vertical,
    Horizontal,
}

/// Alignment on the cross axis, already in layout terms (the per-axis API
/// types — `HorizontalAlignment`/`VerticalAlignment` — converge here when
/// the node is built).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CrossAlign {
    Start,
    Center,
    End,
    /// Rows sit on a SHARED first baseline: text by its ascent, a
    /// baselineless box by its bottom edge. Meaningful in horizontal
    /// stacks; elsewhere it behaves as `Start`.
    Baseline,
}

/// The per-row extent closure of a variable-height virtual list —
/// wrapped so the layout tree stays `Debug`.
#[derive(Clone)]
pub struct RowHeights(pub Rc<dyn Fn(usize) -> Px>);

/// What a list whose rows MEASURE themselves keeps of them, per region:
/// each row's height from the last time it was on the glass, the
/// estimate for a row never seen, the starts those heights add up to,
/// the scroll a changed height above the viewport owes, and the tail it
/// may be following.
///
/// Public in name only — a layout node mentions it, and a layout node is
/// public. An app reaches it through `virtual_list(…).measured_rows(…)`.
pub struct RowCache {
    pub(crate) path: String,
    /// By row index; NaN is a row never measured.
    heights: std::cell::RefCell<Vec<Px>>,
    estimate: std::cell::Cell<Px>,
    /// The rows' prefix offsets as they were last worked out —
    /// `offsets[i]` is row `i`'s start, and one entry more holds the
    /// total. Handed out whole: a layout's fit, its scroll region and the
    /// next body's window read the same `Rc`, and it is never written
    /// while anyone else holds it, so what a finished layout read stays
    /// what it read.
    offsets: std::cell::RefCell<Rc<Vec<Px>>>,
    /// How many leading entries of `offsets` still hold. A row whose
    /// height changed leaves every start above it standing and every
    /// start below it to add up again.
    summed: std::cell::Cell<usize>,
    /// The ordinal of row zero in the list's own history (`first_row`) —
    /// `None` until the list first says it.
    first: std::cell::Cell<Option<usize>>,
    /// What rows above the viewport grew by since the last layout —
    /// the offset moves by it so what is on the glass stays put.
    shift: std::cell::Cell<Px>,
    /// The tail's binding, while the list follows one.
    pub(crate) follow: std::cell::RefCell<Option<motor::state::Binding<bool>>>,
    /// Where the list last put itself to follow the tail: a region found
    /// anywhere else was moved by the reader.
    /// A real width has measured the list: from then on a measure with
    /// no width is a probe, and reads the heights without moving them.
    sized: std::cell::Cell<bool>,
    pub(crate) followed_to: std::cell::Cell<Option<Px>>,
    /// Where the reader was last seen away from the tail: the follow
    /// resumes when they move from there toward the end, never because
    /// they stopped near it.
    pub(crate) parked_at: std::cell::Cell<Option<Px>>,
    /// The boxes of the row the top of the glass cut at the last placement.
    cut: std::cell::RefCell<Option<RowLandmarks>>,
}

/// One box placed inside a row, as the list remembers it: who it is among
/// the row's boxes, and where it stood from the row's own top.
#[derive(Clone, Copy, Debug)]
struct Landmark {
    /// The box's place in the row's tree — the ordinal of each box on the
    /// way down to it, folded. A box keeps it while the boxes before it
    /// change inside, which is what a reply does as it streams and a
    /// group does as it folds.
    key: u64,
    depth: u32,
    top: Px,
    height: Px,
}

/// The row the top of the glass cuts, as it was last placed: its height
/// and its boxes. A row above the glass that changes owes the scroll its
/// whole difference, and a row on the glass owes nothing; the row between
/// the two owes what moved the box the reader is looking at, and only
/// its boxes can say how much that is.
struct RowLandmarks {
    row: usize,
    height: Px,
    marks: Vec<Landmark>,
}

impl RowLandmarks {
    /// How far the box the reader was looking at moved inside the row:
    /// `now` is the row as it is placed now, `at` the top of the glass
    /// from the row's top as the reader saw it.
    ///
    /// The box is a LEAF still reaching the glass — a text, a fill, an
    /// image — and never a backdrop: a leaf that spans another one (the
    /// bubble behind the paragraphs, the rail beside a group) starts
    /// where the row starts and would answer "nothing moved" for all of
    /// them. Of those, the one the top of the glass cuts; between two
    /// boxes, the next one down. A box that left the row hands the
    /// question to the next nearest, and a row with none of its boxes
    /// left answers zero: its top is where it was.
    ///
    /// A leaf taller than the glass that changes is taken to change at
    /// its END — a paragraph streaming in — because its top is all the
    /// list knows of it.
    fn moved(&self, now: &[Landmark], at: Px) -> Px {
        let leaves: Vec<&Landmark> = self
            .marks
            .iter()
            .enumerate()
            .filter(|(index, mark)| self.marks.get(index + 1).is_none_or(|next| next.depth <= mark.depth))
            .map(|(_, mark)| mark)
            .filter(|mark| mark.top + mark.height > at + SETTLED)
            .collect();
        let backdrop = |mark: &Landmark| {
            leaves.iter().any(|other| {
                other.height < mark.height - SETTLED
                    && other.top >= mark.top - SETTLED
                    && other.top + other.height <= mark.top + mark.height + SETTLED
            })
        };
        let mut nearest: Vec<&Landmark> = leaves.iter().copied().filter(|mark| !backdrop(mark)).collect();
        // the one the glass cuts first (the lowest top of them), then
        // the ones below it, top to bottom
        nearest.sort_by(|a, b| {
            let rank = |mark: &Landmark| if mark.top <= at { (0, at - mark.top) } else { (1, mark.top - at) };
            let (a, b) = (rank(a), rank(b));
            a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))
        });
        nearest
            .iter()
            .find_map(|mark| now.iter().find(|placed| placed.key == mark.key).map(|placed| placed.top - mark.top))
            .unwrap_or(0.0)
    }
}

/// The boxes of ONE row, gathered while it is placed ([`Landmark`]).
#[derive(Debug)]
struct LandmarkTrail {
    /// The row's top: a landmark stands from it.
    origin: Px,
    /// The boxes entered so far under each open box, and the keys of the
    /// open boxes — the walk's own stack.
    ordinals: Vec<u32>,
    keys: Vec<u64>,
    /// How deep the walk is under a box that scrolls its own content: what
    /// is in there moves with ITS offset, and says nothing of the row.
    closed: u32,
    marks: Vec<Landmark>,
}

impl LandmarkTrail {
    fn new(origin: Px) -> LandmarkTrail {
        LandmarkTrail { origin, ordinals: vec![0], keys: vec![0xcbf2_9ce4_8422_2325], closed: 0, marks: Vec::new() }
    }

    fn enter(&mut self, top: Px, height: Px, closes: bool) {
        if self.closed > 0 {
            self.closed += 1;
            return;
        }
        let ordinal = self.ordinals.last_mut().expect("the row is open");
        let key = (self.keys.last().expect("the row is open") ^ u64::from(*ordinal).wrapping_add(1))
            .wrapping_mul(0x0000_0100_0000_01b3)
            .rotate_left(17);
        *ordinal += 1;
        self.marks.push(Landmark { key, depth: self.keys.len() as u32, top: top - self.origin, height });
        self.keys.push(key);
        self.ordinals.push(0);
        self.closed = u32::from(closes);
    }

    fn leave(&mut self) {
        if self.closed > 1 {
            self.closed -= 1;
            return;
        }
        self.closed = 0;
        self.keys.pop();
        self.ordinals.pop();
    }

    /// A box left unplaced is still a box: the ones after it keep their
    /// ordinals whether it is far off the glass or not.
    fn skip(&mut self) {
        if self.closed == 0 {
            *self.ordinals.last_mut().expect("the row is open") += 1;
        }
    }
}

impl RowCache {
    pub(crate) fn new(path: String) -> RowCache {
        RowCache {
            path,
            heights: std::cell::RefCell::new(Vec::new()),
            estimate: std::cell::Cell::new(0.0),
            offsets: std::cell::RefCell::new(Rc::new(Vec::new())),
            summed: std::cell::Cell::new(0),
            first: std::cell::Cell::new(None),
            shift: std::cell::Cell::new(0.0),
            follow: std::cell::RefCell::new(None),
            sized: std::cell::Cell::new(false),
            followed_to: std::cell::Cell::new(None),
            parked_at: std::cell::Cell::new(None),
            cut: std::cell::RefCell::new(None),
        }
    }

    pub(crate) fn set_estimate(&self, estimate: Px) {
        let estimate = estimate.max(0.0);
        if self.estimate.replace(estimate) == estimate {
            return;
        }
        // a row never measured stands at the estimate: the starts under
        // the first of them moved with it, and none above it did
        let heights = self.heights.borrow();
        let unseen = heights.iter().position(|height| height.is_nan()).unwrap_or(heights.len());
        self.stale_under(unseen);
    }

    /// Row zero is now the `first`-th row of the list's history. Rows that
    /// left the head since the list last said so take their heights with
    /// them — kept by index, they would otherwise be lent to the rows that
    /// moved up into their places — and the scroll owes their sum: the rows
    /// on the glass stay where the reader is looking, and a tail being
    /// followed is found where the list left it. The kept starts move up
    /// with their rows, less what left.
    ///
    /// A head that moved BACK is a list that started over: nothing kept
    /// describes its rows any more.
    pub(crate) fn rebase(&self, first: usize) {
        let Some(before) = self.first.replace(Some(first)) else {
            return;
        };
        if first < before {
            self.heights.borrow_mut().clear();
            self.summed.set(0);
            self.cut.borrow_mut().take();
            return;
        }
        let dropped = first - before;
        if dropped == 0 {
            return;
        }
        {
            // the row the glass cut moved up with the others, or left
            let mut cut = self.cut.borrow_mut();
            *cut = cut.take().and_then(|kept| {
                kept.row.checked_sub(dropped).map(|row| RowLandmarks { row, ..kept })
            });
        }
        let estimate = self.estimate.get();
        let gone: Px = {
            let mut heights = self.heights.borrow_mut();
            let known = dropped.min(heights.len());
            let measured: Px = heights
                .drain(..known)
                .map(|height| if height.is_nan() { estimate } else { height })
                .sum();
            measured + (dropped - known) as Px * estimate
        };
        // one pass over the starts that were summed, and no height asked:
        // a start below the drop is where it was, less where the first
        // row that stayed began
        let mut offsets = self.offsets.borrow_mut();
        let summed = self.summed.get().min(offsets.len());
        if summed > dropped {
            let base = offsets[dropped];
            *offsets = Rc::new(offsets[dropped..summed].iter().map(|start| start - base).collect());
            crate::stats::note_rows_summed(summed - dropped);
            self.summed.set(summed - dropped);
        } else {
            self.summed.set(0);
        }
        drop(offsets);
        self.shift.set(self.shift.get() - gone);
        if let Some(left) = self.followed_to.get() {
            self.followed_to.set(Some((left - gone).max(0.0)));
        }
        if let Some(parked) = self.parked_at.get() {
            self.parked_at.set(Some((parked - gone).max(0.0)));
        }
    }

    /// A row's height: the last it measured, or the estimate.
    pub(crate) fn height(&self, index: usize) -> Px {
        row_height(&self.heights.borrow(), index, self.estimate.get())
    }

    /// Was the row ever measured? One that was not stands at the estimate.
    fn seen(&self, index: usize) -> bool {
        self.heights.borrow().get(index).is_some_and(|height| !height.is_nan())
    }

    /// Keeps what a row measured; answers the height it was counted at
    /// before — its last measure, or the estimate — when that differs.
    fn record(&self, index: usize, height: Px) -> Option<Px> {
        let before = self.height(index);
        {
            let mut heights = self.heights.borrow_mut();
            if heights.len() <= index {
                heights.resize(index + 1, Px::NAN);
            }
            heights[index] = height;
        }
        if height != before {
            self.stale_under(index);
        }
        ((before - height).abs() > SETTLED).then_some(before)
    }

    /// The rows under `index` start somewhere else now; `index` itself,
    /// and every row above it, starts where it did.
    fn stale_under(&self, index: usize) {
        self.summed.set(self.summed.get().min(index + 1));
    }

    /// The prefix offsets of the list's `count` rows: `offsets[i]` is row
    /// `i`'s start, and the last entry the total.
    ///
    /// Kept, not worked out again. A list where nothing changed hands back
    /// the `Rc` it handed out before; after a change only the starts it
    /// left behind add up again — from the topmost row that changed to the
    /// end, once, however many changed. A transcript changes at its tail (a
    /// reply streaming into the newest entry, an entry arriving), where
    /// that is a sum or two. A change far above the tail — history read for
    /// the first time, a new width re-measuring the window — pays the
    /// linear pass every layout used to pay, on the layout that measured it
    /// and no other.
    pub(crate) fn offsets(&self, count: usize) -> Rc<Vec<Px>> {
        let mut offsets = self.offsets.borrow_mut();
        let summed = self.summed.get().min(offsets.len()).min(count + 1);
        if summed == count + 1 && offsets.len() == count + 1 {
            self.check_offsets(&offsets);
            return Rc::clone(&offsets);
        }
        if Rc::get_mut(&mut offsets).is_none() {
            // a finished layout still reads the old starts: they stay what
            // it read, and the ones that hold are copied, never re-summed
            let mut fresh = Vec::with_capacity(count + 1);
            fresh.extend_from_slice(&offsets[..summed]);
            *offsets = Rc::new(fresh);
        }
        let starts = Rc::get_mut(&mut offsets).expect("the starts are this cache's alone now");
        starts.truncate(summed);
        if starts.is_empty() {
            starts.push(0.0);
        }
        let heights = self.heights.borrow();
        let estimate = self.estimate.get();
        let mut total = *starts.last().expect("row zero starts at zero");
        for index in starts.len() - 1..count {
            total += row_height(&heights, index, estimate).max(0.0);
            starts.push(total);
        }
        crate::stats::note_rows_summed(count + 1 - summed.max(1));
        self.summed.set(count + 1);
        drop(heights);
        self.check_offsets(&offsets);
        Rc::clone(&offsets)
    }

    /// Paranoid: the kept starts are the ones a fresh sum would give. A
    /// thousandth of a point is arithmetic — a head's drop subtracts where
    /// a sum adds; a start missed by a change is off by a row.
    fn check_offsets(&self, offsets: &[Px]) {
        if !crate::paranoid::on(crate::paranoid::ROWS) {
            return;
        }
        let heights = self.heights.borrow();
        let estimate = self.estimate.get();
        let mut fresh: Px = 0.0;
        for (index, kept) in offsets.iter().enumerate() {
            assert!(
                (kept - fresh).abs() < 1e-3,
                "row {index} of `{}` starts at {kept} kept, {fresh} summed",
                self.path
            );
            fresh += row_height(&heights, index, estimate).max(0.0);
        }
    }

    /// The shift owed since the last ask, spent by asking.
    pub(crate) fn take_shift(&self) -> Px {
        self.shift.replace(0.0)
    }
}

/// A row's height in a list that measures its own: what it measured, or
/// the estimate for a row never seen.
fn row_height(heights: &[Px], index: usize, estimate: Px) -> Px {
    heights.get(index).copied().filter(|height| !height.is_nan()).unwrap_or(estimate)
}

impl std::fmt::Debug for RowCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "row-cache({})", self.path)
    }
}

impl std::fmt::Debug for RowHeights {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("row-heights(fn)")
    }
}

/// Which edge of its anchor a popover prefers. The cross axis centers
/// on the anchor; when the preferred side has no room the frame flips,
/// and what still does not fit clamps inside the overlay container.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Top,
    Bottom,
    Leading,
    Trailing,
}

/// How an anchored popover participates in native keyboard navigation.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PopoverFocus {
    /// Controls form a scope, borrowing focus until the popover closes.
    #[default]
    Scope,
    /// Keep the current owner and include choices in the existing Tab order.
    /// Useful for completion lists whose editor must keep receiving text.
    Preserve,
}

/// One of the window's own buttons, marked on a scene-drawn control
/// so the platform treats it as the real thing (snap layouts hover
/// the maximize button; the system closes on close). Shells without
/// window chrome of their own ignore it honestly.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WindowControl {
    Close,
    Minimize,
    Maximize,
}

impl Side {
    fn opposite(self) -> Side {
        match self {
            Side::Top => Side::Bottom,
            Side::Bottom => Side::Top,
            Side::Leading => Side::Trailing,
            Side::Trailing => Side::Leading,
        }
    }

    /// The side as the window sees it: leading is the right one in a
    /// right-to-left scene. Decided where the anchor is placed, so the
    /// frame math that follows stays physical and knows nothing.
    pub fn physical(self, rtl: bool) -> Side {
        match self {
            Side::Leading if rtl => Side::Trailing,
            Side::Trailing if rtl => Side::Leading,
            side => side,
        }
    }
}

/// What the pointer should LOOK like over a box.
///
/// The shell's own rule — anything hovered gets the hand — is right for a
/// scene of buttons and rows, and wrong for the two surfaces a workbench
/// spends its day in: text under a hand reads as a link, and there was no way
/// to say otherwise because there was no I-beam to name and no door to name it
/// through.
///
/// A box answers per POINT ([`crate::custom::CustomElement::cursor`]), because
/// one box is often several surfaces: an editor's gutter is not its text.
///
/// The four `Resize…` sentences belong to a FRAME a drag resizes — a
/// popup's edge, a panel's corner — and they name the way that edge
/// travels, the vocabulary every platform shares (`ew`/`ns`/`nwse`/`nesw`
/// in CSS, `IDC_SIZE*` on Windows). A divider between two lanes is not a
/// frame: the split announces its own seam, and macOS draws the two
/// differently. The box that answers one also takes the press
/// ([`crate::custom::CustomElement::event`]) and holds the pointer until the
/// release, and while it holds it the box names the cursor wherever the hand
/// has run ([`crate::runtime::Runtime::hovered_cursor`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cursor {
    /// The plain arrow — chrome, gutters, anything that is not text and not
    /// a control.
    Arrow,
    /// The I-beam: this is text, and a press puts a caret in it.
    Text,
    /// The hand: this does something when pressed.
    Pointing,
    /// The fat cross: a rectangle of CONTENT is selected here.
    ///
    /// The fourth sentence, and it is not the I-beam said again — there is
    /// no caret until a press ENTERS a cell — nor the arrow, which claims
    /// chrome over the most emphatically content-bearing surface a sheet
    /// has. Every platform names it: `NSCursor.crosshair`, `IDC_CROSS`,
    /// and `cell`/`crosshair` in CSS.
    Cell,
    /// A frame's side edge: the box grows and shrinks left and right.
    ResizeLeftRight,
    /// A frame's top or bottom edge: up and down.
    ResizeUpDown,
    /// A frame's top-leading or bottom-trailing corner: both axes at once,
    /// along the falling diagonal (↖↘).
    ResizeUpLeftDownRight,
    /// A frame's top-trailing or bottom-leading corner: along the rising
    /// diagonal (↗↙).
    ResizeUpRightDownLeft,
    /// The open hand: what is under it moves with a drag — a canvas, a
    /// map, a world.
    Grab,
    /// The closed hand: what is under it is moving with the drag now.
    Grabbing,
    /// The four arrows: a drag moves the thing under the pointer, in any
    /// direction.
    Move,
    /// The thin cross: a press lands on an exact point — a drawing's
    /// snap, a measure. Where a platform has no thin cross, its cross.
    Crosshair,
}

/// Padding insets, per edge.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Edges {
    pub top: Px,
    pub trailing: Px,
    pub bottom: Px,
    pub leading: Px,
}

impl Edges {
    /// No inset on any edge.
    pub const ZERO: Edges = Edges { top: 0.0, trailing: 0.0, bottom: 0.0, leading: 0.0 };

    pub fn uniform(amount: Px) -> Self {
        Edges { top: amount, trailing: amount, bottom: amount, leading: amount }
    }

    /// The rect inside these insets — leading is the left edge (no
    /// right-to-left flip yet). An inset larger than the rect answers a
    /// zero side, never a negative one.
    pub fn inset(self, rect: Rect) -> Rect {
        Rect {
            origin: Point { x: rect.origin.x + self.leading, y: rect.origin.y + self.top },
            size: Size {
                width: (rect.size.width - self.horizontal()).max(0.0),
                height: (rect.size.height - self.vertical()).max(0.0),
            },
        }
    }

    fn horizontal(&self) -> Px {
        self.leading + self.trailing
    }

    fn vertical(&self) -> Px {
        self.top + self.bottom
    }
}

/// Line height of the [`PixelFont`] — public for the frame tests.
///
/// [`PixelFont`]: crate::text_engine::PixelFont
pub const LINE_H: Px = 16.0;

/// The context that goes down through both phases: the frame's text
/// engine, the measure cache, the scroll offsets (the `Runtime` owns
/// them) and the current INHERITED font — [`LayoutNode::Styled`] swaps it
/// on the way down.
#[derive(Clone, Copy)]
pub struct LayoutEnv<'a> {
    pub text: &'a dyn TextEngine,
    /// The frame's image edge — decode and resample stay the
    /// platform's; geometry consults it for intrinsic sizes.
    pub images: &'a dyn ImageEngine,
    pub cache: &'a MeasureCache,
    pub scroll_offsets: &'a HashMap<String, Point>,
    pub font: FontSpec,
    /// The inherited line height a paragraph steps by. `None` = the
    /// face's own box; a value overrides it, set by `.line_height(…)`.
    pub line_height: Option<Px>,
    /// The most lines a text below shows, set by `.line_limit(…)`; the
    /// last one shown ends with an ellipsis. Zero is no limit.
    pub line_limit: u8,
    /// Where a wrapped line sits inside its box. `None` = leading.
    pub text_align: Option<motor::views::TextAlignment>,
    /// Which way the leading edge faces. PLACEMENT reads it — a row lays
    /// out from the right, a padding's leading edge is the right one,
    /// `Start` hugs the right — and measure never does: a sum of widths,
    /// a padding's total and a split's division have no side. Left out
    /// of [`MeasureKey`] for that reason, like `text_align`. The runtime
    /// seeds it from the locale in effect; a `Styled` turns it for an
    /// island that reads the other way.
    pub direction: LayoutDirection,
    /// Does the subtree flip its pictures when the direction is right
    /// to left (`.flips_for_right_to_left_layout_direction(true)`)?
    /// Inherited like the font and decided per picture by
    /// [`LayoutEnv::mirrors`], so an island that reads the other way
    /// stops — or starts — flipping on its own.
    pub flips: bool,
    /// The pass's frame state — consulted BY PATH during placement.
    pub stamp: FrameStamp<'a>,
    /// The frame's animator — `None` in bare layouts (tests, direct
    /// [`layout`]): animated props then paint their targets.
    pub animator: Option<&'a std::cell::RefCell<crate::anim::Animator>>,
    /// The animation scope opened by the nearest `Animated` ancestor.
    pub anim: Option<AnimScope<'a>>,
    /// The loop opened by the nearest `.looping(...)` ancestor — the
    /// custom boxes below paint by its phase.
    pub live: Option<crate::anim::Loop>,
    /// Where overlays may live. `None` = the pass's viewport (web,
    /// headless); the mac shell sets the SCREEN in layout coordinates —
    /// a popover then overflows the window by plain geometry, and the
    /// whole policy stays testable headless.
    pub overlay_bounds: Option<Rect>,
    /// The frames the SHELL is holding open dialogs at, by overlay
    /// path — a real window the user dragged, resized or zoomed. `None`
    /// (and a missing entry) = the dialog opens centered at its
    /// minimum; an entry makes layout follow the window.
    pub dialog_frames: Option<&'a HashMap<String, Rect>>,
    /// How many PHYSICAL pixels one point covers. It only reaches a
    /// custom box's paint — the geometry never consults it, so layout
    /// stays resolution independent by construction.
    pub scale: Px,
    /// Did the last pointer input come from a finger
    /// ([`crate::runtime::Runtime::last_input_was_touch`])? Rides here
    /// for the same reason `scale` does: it reaches a custom box's
    /// PAINT and nothing else, because a modality decides chrome and
    /// never geometry.
    pub touch: bool,
    /// Collect native accessibility semantics during this placement.
    pub accessibility: bool,
}

impl LayoutEnv<'_> {
    /// Does the leading edge face right?
    pub fn rtl(&self) -> bool {
        self.direction.is_rtl()
    }

    /// Is a picture placed here drawn mirrored — the subtree asked to
    /// flip, and the scene reads right to left?
    pub fn mirrors(&self) -> bool {
        self.flips && self.rtl()
    }
}

/// An open animation scope, walking down with the placement. The
/// `Animated` node itself flies its origin (anchored to the enclosing
/// scroll box); the nearest styled below takes the colors and disarms
/// them; crossing a boundary closes the scope — `.animated` styles the
/// view that declared it, never a child component's — and the boundary
/// un-shifts its recorded frame, so retained frames stay the REAL
/// target (scroll-to never chases a moving row).
#[derive(Clone, Copy)]
pub struct AnimScope<'a> {
    /// The identity captured when `.animated` applied.
    pub key: &'a str,
    pub spec: crate::anim::Spring,
    /// The nearest styled below still animates its colors.
    pub colors: bool,
    /// Painted-minus-real origin of the flight in progress.
    pub shift: (Px, Px),
}

/// The FRAME state that placement consults by path: pointer
/// (hover/pressed of the `Interactive`s), focus and caret (of the
/// `Field`s). It lives in the ENV, never in the tree — retention and the
/// layout tree stay free of frame state by construction (the hover LAW,
/// now by type), and a hover/blink frame re-places without cloning a
/// single node.
#[derive(Clone, Copy)]
pub struct FrameStamp<'a> {
    pub interaction: &'a Interaction,
    pub focus: Option<&'a str>,
    pub carets: &'a HashMap<String, crate::text_input::CaretState>,
    /// Blink phase — the caret only paints when visible.
    pub caret_visible: bool,
    /// Did focus last move by the KEYBOARD? A control's focus ring is
    /// for the reader who travels by keys — `:focus-visible` in a
    /// browser, and what a Mac does, where a pressed button shows no
    /// ring. A field keeps its focus border either way.
    pub focus_visible: bool,
}

impl<'a> FrameStamp<'a> {
    /// A frame with no pointer and no focus — the default for tests and
    /// for direct [`layout`].
    pub fn idle(
        interaction: &'a Interaction,
        carets: &'a HashMap<String, crate::text_input::CaretState>,
    ) -> Self {
        FrameStamp { interaction, focus: None, carets, caret_visible: true, focus_visible: true }
    }
}

/// Where the ellipsis lives when the text does not fit and wrapping is off.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Truncation {
    /// `…end/of/path` — keeps the end (paths).
    Start,
    /// `start…end` — keeps both ends (file names).
    Middle,
    /// `start…` — the classic.
    End,
}

/// Where a split's seam stands: a number fixed at render, or a binding the
/// layout reads for itself on every frame. The seam is app state a drag
/// writes on every pointer move; read in the body, each write re-ran the
/// body that holds the split — the whole window's, for a dock — and every
/// body under it, before a frame could lay out. Read by the layout, a
/// write is a frame and nothing else.
#[derive(Clone)]
pub enum SeamAt {
    Fixed(Px),
    Bound(Rc<crate::bind::Bound<f64>>),
}

impl SeamAt {
    /// The seam now.
    pub fn value(&self) -> Px {
        match self {
            SeamAt::Fixed(at) => *at,
            SeamAt::Bound(bound) => bound.get(),
        }
    }
}

impl From<Px> for SeamAt {
    fn from(at: Px) -> Self {
        SeamAt::Fixed(at)
    }
}

impl std::fmt::Debug for SeamAt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SeamAt::Fixed(at) => write!(f, "{at}"),
            SeamAt::Bound(bound) => write!(f, "{} (bound)", bound.get()),
        }
    }
}

/// The layout tree that a render pass emits. A closed set (everything
/// reduces to the built-ins after the bodies), children in a `Vec` — the
/// static dispatch lives in the VIEW tree; this is the runtime structure.
#[derive(Clone, Debug)]
pub enum LayoutNode {
    /// Text: breaks at every `\n`, wraps by word against the proposal,
    /// or shows an ellipsis when truncation is on.
    Text {
        /// The text — fixed, or read by the node itself (a binding).
        content: crate::bind::TextSource,
        /// What the text paints beyond its face ([`TextMarks`]): the
        /// runs of a rich paragraph, a highlight's inks, the rules the
        /// whole text wears. Named for the first of them, which paints
        /// spans without touching the measure.
        highlights: Option<Rc<TextMarks>>,
        truncation: Option<Truncation>,
        /// What an `.element(…)` over the text says ([`ElementHints`]).
        hints: ElementHints,
        /// The action an `.on_click(…)` over the text arms: the text is
        /// the target an [`LayoutNode::Interactive`] around it was.
        action: Option<Rc<str>>,
    },
    /// Flexible on the main axis of the stack that contains it.
    Spacer,
    /// Rigid box (the indeterminate ProgressView and friends, until
    /// they exist for real).
    Leaf { size: Size },
    /// An image: the platform decodes and resamples ([`ImageEngine`]),
    /// the layout owns geometry. `source: None` is the print-parity
    /// stub — a rigid 40×40 outline box. Non-resizable draws at the
    /// intrinsic size (1 pixel = 1 point); `.resizable()` negotiates
    /// with the proposal, and `fit` picks contain ([`ContentMode::Fit`])
    /// or cover-with-built-in-clip ([`ContentMode::Fill`]). While the
    /// platform has not decoded (async web), the node measures zero and
    /// reflows when the engine reports in — pin a `.frame` around it
    /// when the layout must not shift.
    Image {
        source: Option<ImageSource>,
        resizable: bool,
        fit: Option<ContentMode>,
    },
    /// A vector glyph. Rigid by nature — the natural size follows the
    /// INHERITED font (a glyph beside text scales with the text), and
    /// `.resizable()` hands the axes to the proposal, the file-icon
    /// idiom. It paints the largest CENTRED square of its frame, which
    /// is also what the browser's default `preserveAspectRatio` does —
    /// the pixel pipelines and the Dom agree without an attribute.
    /// A house glyph. `forced` spends the drawing's own palette, so
    /// the inherited ink covers every stroke — see
    /// [`crate::views::Icon::monochrome`].
    /// `turn` is radians clockwise about the glyph's centre — zero for
    /// the upright glyph, which paints the bytes it always did.
    Icon { symbol: crate::icon::Symbol, resizable: bool, forced: bool, turn: f32 },
    /// A view whose resolved size (`.on_measure`) or frame (`.on_frame`)
    /// goes back to the app.
    ///
    /// Transparent to the layout in both directions: it measures as its
    /// child and places at the frame it is given. All it adds is the
    /// RECORD — the frame lands in [`LayoutResult::frames`] under
    /// `path`, which is the only thing the runtime needs to hand the
    /// size or the frame over. The last segment of the path says which.
    Measured { path: String, child: Box<LayoutNode> },
    /// Semantic information with no effect on geometry or paint.
    Accessible { semantics: crate::accessibility::Semantics, child: Box<LayoutNode> },
    /// Where the child was written (`crate::provenance`): transparent to
    /// measure and place, it records a [`crate::provenance::SitePlacement`]
    /// with the frame it was placed at. Only made while a runtime records
    /// sites — a pass nobody watches never holds one.
    Sited {
        site: crate::provenance::Site,
        mounted: Option<crate::provenance::MountedId>,
        reading: Option<crate::provenance::ReadBinding>,
        kind: crate::provenance::NodeKind,
        modifier: Option<&'static str>,
        child: Box<LayoutNode>,
    },
    /// Fills whatever the proposal gives (Rectangle).
    Fill,
    /// A rectangle filled with the inherited shape ink.
    Rectangle,
    /// A filled ellipse inscribed in the proposed rectangle.
    Ellipse,
    /// `hints` are what an `.element(…)` over the stack says
    /// ([`ElementHints`]), and `action` the one an `.on_click(…)` over
    /// it arms — the stack is the target an [`LayoutNode::Interactive`]
    /// around it was.
    Stack {
        axis: Axis,
        spacing: Px,
        align: CrossAlign,
        children: Vec<LayoutNode>,
        hints: ElementHints,
        action: Option<Rc<str>>,
    },
    /// A row that WRAPS (`hstack!(…).wrapping()`): the children go left to
    /// right at their own size, and a child that would pass the width the
    /// row was offered starts the next line. `spacing` separates the
    /// children of a line, `line_spacing` the lines; `align` places each
    /// child inside the height of its line.
    ///
    /// The wrap is the CONTENT's: where a line ends depends on how wide
    /// the chips are, which no fixed pairing of columns can reproduce. A
    /// child wider than the whole width takes a line of its own and is
    /// offered that width, so a long label wraps inside it instead of
    /// overflowing.
    Flow { spacing: Px, line_spacing: Px, align: CrossAlign, children: Vec<LayoutNode> },
    /// Equal-width tracks with sparse placement and per-child spans.
    /// `align` and `vertical` place each child inside its cell.
    Grid {
        columns: usize,
        spacing: Px,
        row_spacing: Px,
        align: CrossAlign,
        vertical: CrossAlign,
        children: Vec<LayoutNode>,
    },
    /// Overlay: all children in the same frame (ZStack, sheet on top).
    /// `align` is the HORIZONTAL edge each child sits on and `vertical`
    /// the vertical one: SwiftUI's `.leading` is `Start` over `Center`,
    /// its `.topLeading` is `Start` over `Start`.
    ///
    /// `modal` says the topmost child CAPTURES what it COVERS: the
    /// pointer and the wheel do not reach anything the scene painted
    /// before it, whether or not the modal draws over that spot — a
    /// press beside the card is as dead as a press on it.
    ///
    /// "Covers" is paint, not the window: a sibling drawn AFTER the
    /// pile is drawn on TOP of the modal, and a thing on top of a
    /// modal was never behind it. So a sheet hung deep in a stack
    /// captures its own subtree and what came before, and nothing
    /// else — which is why a sheet belongs where a sheet belongs, over
    /// the scene it is modal to. A plain pile captures nothing.
    Layered { align: CrossAlign, vertical: CrossAlign, modal: bool, children: Vec<LayoutNode> },
    /// `.overlay(at, view)` — a layer painted OVER the box (or UNDER
    /// it, with `behind`), taking the box's size and giving it NOTHING
    /// back.
    ///
    /// The base measures alone and its answer IS this node's answer;
    /// the layer only ever negotiates against that resolved box. So a
    /// rule wide enough to cross a box that HUGS its content never asks
    /// the parent for room — which is the whole difference from
    /// [`LayoutNode::Layered`], where every child enters the max and a
    /// flexible one makes the stack above it flexible too.
    ///
    /// `at` places the layer the way a [`UnitPoint`] places anything: a
    /// point of the layer meets the same point of the box, so
    /// `UnitPoint::BOTTOM` hangs a rule on the bottom edge and
    /// `TOP_TRAILING` parks a badge in the corner.
    Overlay {
        at: UnitPoint,
        behind: bool,
        layer: Box<LayoutNode>,
        child: Box<LayoutNode>,
    },
    /// A child parameter read by its enclosing stack, transparent elsewhere.
    Placed { at: Point, child: Box<LayoutNode> },
    /// Track occupancy read by the enclosing grid, transparent elsewhere.
    Spanned {
        columns: usize,
        rows: usize,
        child: Box<LayoutNode>,
    },
    Padding {
        edges: Edges,
        child: Box<LayoutNode>,
    },
    /// `.frame(width:height:)` — `Some` axes override proposal and answer.
    ///
    /// `align` places the child INSIDE that answer on the horizontal axis
    /// and `vertical` on the vertical one: an exact box centres by
    /// default, as SwiftUI does, and a column of a grid says `Start` so
    /// every cell has the same reading edge. `Alignment`'s middle row
    /// (`.leading`, `.center`, `.trailing`) centres vertically; its top
    /// and bottom rows hold the child against that edge.
    Frame {
        width: Option<Px>,
        height: Option<Px>,
        align: CrossAlign,
        vertical: CrossAlign,
        child: Box<LayoutNode>,
    },
    /// `.frame(maxWidth:maxHeight:)` — `∞` = "fill what was proposed".
    MaxFrame {
        max_width: Px,
        max_height: Px,
        align: CrossAlign,
        vertical: CrossAlign,
        child: Box<LayoutNode>,
    },
    /// A flexible box with a floor: it fills what it is proposed, never
    /// less than the floor — and unproposed on an axis it IS the floor,
    /// not its content, which is what lets a table's lane stay one width
    /// on every row under a sideways scroll (proposed nothing) and still
    /// share a pane that is wider. A floor of zero hugs the content on
    /// that axis.
    FlexFrame {
        min_width: Px,
        min_height: Px,
        align: CrossAlign,
        vertical: CrossAlign,
        child: Box<LayoutNode>,
    },
    /// `.frame(minWidth:minHeight:)` — the box hugs its content, never
    /// smaller than the floor: the child is offered the proposal raised
    /// to the floor, and the box answers the child's size held between
    /// the floor and that offer, as `SwiftUI`'s flexible frame does. A
    /// floor of zero is none.
    MinFrame {
        min_width: Px,
        min_height: Px,
        align: CrossAlign,
        vertical: CrossAlign,
        child: Box<LayoutNode>,
    },
    /// Vertical scroll region: answers what it was offered, measures the
    /// content without restriction and keeps the excess to itself (the
    /// shrink contract). `path` is the region's structural identity — the
    /// address of the retained offset (scrolling restores when the list
    /// remounts).
    Scroll {
        path: Option<String>,
        /// The item the region follows: when its id CHANGES, the runtime
        /// reveals the row — just enough, or at the anchor it names — and
        /// the wheel stays sovereign in between (`.scroll_target(id)`).
        target: Option<ScrollTarget>,
        /// Which way the region travels. A list is vertical; an editor
        /// without wrap, a terminal and a spreadsheet go sideways too.
        axes: ScrollAxes,
        /// The offset the APP is holding, read at render — `Some` only
        /// when the region was given a binding. It is the value, the
        /// way a split carries `at`; the writer that sends a move back
        /// is retained beside it. An offset counts from the content's
        /// LEADING edge: `x` zero shows the start of a strip whichever
        /// way it reads, so an app's number means the same in a
        /// right-to-left scene.
        commanded: Option<Point>,
        /// The child is at least as big as the VIEWPORT on the scrolling
        /// axes, however little content it holds.
        ///
        /// A scrolling axis is proposed nothing — that is what lets the child
        /// answer its own extent and hand the region the thumb, the wheel and
        /// the travel. The cost is that a child SMALLER than the region
        /// leaves glass the child does not own: a short file ends and the
        /// panel below its last line belongs to nobody, so a press there
        /// misses the editor entirely. Every editor puts the caret at the end
        /// of the file for that press, and the same is true sideways of the
        /// widest line.
        fill: bool,
        /// When the thumb shows ([`ScrollIndicators`]).
        indicators: ScrollIndicators,
        child: Box<LayoutNode>,
    },
    /// Takes AT MOST what its child needs on one axis.
    ///
    /// The axis is measured OPEN, so the child answers its natural extent,
    /// and this node then answers `min(natural, offered)`. It stays flexible
    /// so the stack's waterfall still offers it the room — it simply gives
    /// back what it does not use, which the waterfall already re-splits.
    ///
    /// The one thing that needs it is a scroll region that must be as tall as
    /// its content up to a cap and no taller: a region answers what it is
    /// PROPOSED (that is what lets one fill a panel), so a card wrapping one
    /// in a `MaxFrame` is a card that is always exactly the cap, whatever is
    /// in it.
    Hug {
        axis: Axis,
        child: Box<LayoutNode>,
    },
    /// A two-lane split with a user-draggable divider. The position is
    /// APP state — the view renders the binding's value into `at`, the
    /// runtime writes the drag back through a retained closure — and
    /// the node only resolves it against its clamps. Children are lane
    /// A, the divider's own visual (an ORDINARY child: a 1px styled
    /// strut that lowers honestly on every target), then lane B. Place
    /// exposes a grip band over the divider to the hit-test as
    /// `{path}/#split`; the band wins the reverse walk, so content
    /// near the seam stays clickable right up to it.
    Split {
        path: String,
        axis: Axis,
        unit: SeamUnit,
        /// Where the seam stands — read by the LAYOUT when it is a
        /// binding, so a drag moves it with no body between the hand and
        /// the frame.
        at: SeamAt,
        min_a: Px,
        min_b: Px,
        /// Which lane the seam names. `false` — the default — is lane A:
        /// it is exactly `at` and everything the window gains goes to B.
        /// `true` is the mirror, which is what a dock on the trailing
        /// side needs: it has to BE lane B to sit on that side, and lane
        /// B is otherwise the one that absorbs the window.
        trailing: bool,
        children: Vec<LayoutNode>,
    },
    /// A virtualized vertical run: `count` rows, only a window of them
    /// materialized — each child carries its row index (the window
    /// plus pins need not be contiguous). The full extent keeps the
    /// scroll geometry honest (scrollbar, wheel travel, clamps see ALL
    /// the content) while off-window rows do not exist. Uniform by
    /// default (`row_extent` seeds the window math; the measured first
    /// child is authoritative); with `heights` every row's extent
    /// comes from the closure and offsets are prefix sums — the
    /// closure is the AUTHORITY, and a row that measures taller than
    /// its slot overlaps the next (the app's contract to keep).
    VirtualStack {
        row_extent: Px,
        count: usize,
        children: Vec<(usize, LayoutNode)>,
        heights: Option<RowHeights>,
        /// Rows that measure themselves: what each measures on the
        /// glass is kept, and the heights read it.
        measured: Option<Rc<RowCache>>,
    },
    /// Semantic visual property: background behind the child, border on
    /// top, foreground inherited. Transparent to the measure — by type.
    /// `hints` are what an `.element(…)` over the style says
    /// ([`ElementHints`]), and `action` the one an `.on_click(…)` over
    /// it arms: the style is the target an [`LayoutNode::Interactive`]
    /// around it was, and paints by that target's hover and press.
    Styled {
        props: Rc<VisualProps>,
        child: Box<LayoutNode>,
        hints: ElementHints,
        action: Option<Rc<str>>,
    },
    /// An animation scope: the nearest styled below interpolates its
    /// colors through this spring, keyed by the identity captured at
    /// render (`key` is `None` outside a pass — the scope is inert).
    /// Transparent to geometry; in Dom it lowers to a CSS transition.
    Animated { key: Option<Rc<str>>, spec: crate::anim::Spring, child: Box<LayoutNode> },
    /// Text field — semantic end to end (in Dom it becomes an `<input>`
    /// or a `<textarea>`; in Gpu, chrome + text + caret + selection
    /// from here). Focus, caret, selection and IME composition do NOT
    /// live here: placement consults the env's [`FrameStamp`] by
    /// `path` — the tree never carries frame state.
    Field {
        path: String,
        content: Arc<str>,
        placeholder: Arc<str>,
        /// One line, or many. A one-line field is rigid in height and
        /// scrolls sideways; a many-line one takes the height the
        /// parent offers, wraps inside it, and scrolls down.
        multiline: bool,
        /// When the field asks for the keyboard by itself — never, on its
        /// first appearance, or on each new beat the app hands it.
        auto_focus: AutoFocus,
        /// No chrome of its own: no fill, no border, and the clip is
        /// square. What is behind the field shows through, so a cell in
        /// a grid can be editable without wearing a box the design
        /// never had. Padding, caret, selection and the key gate are
        /// untouched — this is paint, and only paint.
        bare: bool,
        /// Between the field's edge and its text: [`FIELD_INSET`] when
        /// `None`, the caller's own otherwise — boxed, because almost
        /// every field keeps the house inset and the node is the size of
        /// its widest kind. Measure, the text's origin, the caret, the
        /// selection and the run's scroll all count from it, so a field
        /// set into a design's own padding can take none.
        inset: Option<Rc<Edges>>,
        /// Stretches of the CONTENT in another ink — the same record a
        /// `text(…)` carries, read by the same run splitter. It is what
        /// tints a `{{variable}}` inside an editable line.
        ///
        /// The ranges index the content, so a field showing its
        /// PLACEHOLDER ignores them. A field honours the INKS alone: its
        /// caret and selection are measured on one shaping, which a run
        /// in another face would move.
        highlights: Option<Rc<TextMarks>>,
        /// The field must not SHOW what it holds: every character is
        /// drawn as a bullet, and the platform is refused a copy.
        ///
        /// It is paint and refusal, never storage — the app owns the
        /// real string through its binding, exactly as it always did,
        /// and the caret, the selection and the click still speak in
        /// characters of it. The reveal a password box offers is the
        /// app flipping this back off.
        secret: bool,
        /// What the field holds, for the platform's autofill
        /// (`TextField::autocomplete`). `None` says nothing: the
        /// platform decides. The element lowering writes it on the
        /// input; the placement carries it to the shells whose input
        /// system asks the focused view what it holds (macOS, iOS).
        autocomplete: Option<crate::text_input::Autocomplete>,
        /// The field's accessible name, when a chain gave it one
        /// (`.accessibility_label`). It rides the node, and not only
        /// the semantic wrapper a capture adds, so a lowering that
        /// keeps no accessibility tree of its own — the browser's
        /// elements — can still say it. `None` is the placeholder.
        label: Option<Arc<str>>,
    },
    /// View boundary (a view with a `body`): records the frame at the identity
    /// path — the address for tests and, later on, for hit-testing.
    Boundary {
        path: Rc<str>,
        children: Vec<LayoutNode>,
        /// Is everything under this boundary only paint? Asked when the
        /// boundary sits far off the glass, answered once for the tree
        /// ([`Quiet`]).
        quiet: std::cell::OnceCell<Quiet>,
    },
    /// Interaction target (Button): the frame enters the hit-test list
    /// with the path that indexes the action registered in the
    /// reconciler. Hover and pressed do NOT live here — placement
    /// consults the env's [`FrameStamp`] by `path` (pointer state never
    /// sticks to a tree). Only around a node that cannot carry the
    /// action itself, or already carries one: a stack, a text and a
    /// style hold their own.
    Interactive { path: Rc<str>, child: Box<LayoutNode> },
    /// `.hover_group()` — the subtree can paint by THIS box's pointer
    /// state instead of by its own nearest target. The group is hovered
    /// while the hovered target is the group's path or anything under
    /// it, which is what makes the mark inside a chip stay lit when the
    /// pointer finally reaches it (the rule CSS keeps for `:hover`).
    HoverGroup { path: String, child: Box<LayoutNode> },
    /// `glass_container(…)` — the panes of glass placed under it that
    /// stand side by side are painted as one piece. Transparent to the
    /// layout: what it changes is the draw list.
    GlassContainer { join: crate::glass::slab::GlassJoin, child: Box<LayoutNode> },
    /// Reference to a retained boundary (skipped by the reconciler);
    /// measure and place resolve ON-THE-FLY against the retention — the
    /// frame's tree is never stitched into a copy. `hints` are what an
    /// `.element(…)` over the boundary says: the reference carries them
    /// itself, where a [`LayoutNode::Hinted`] around it was a box for
    /// every row of a list, each time the list re-ran.
    BoundaryRef { path: Rc<str>, slot: Rc<crate::reconciler::Slot>, hints: ElementHints },
    /// `.rendering(Gpu)`: this subtree insists on the pixel pipeline.
    /// Transparent to geometry everywhere; in Dom mode it becomes a
    /// CANVAS ISLAND — an element our layout positions, filled with the
    /// subtree's own draw commands. On pixel targets it dissolves:
    /// everything is the pixel pipeline there already. `path` is the
    /// island's identity: a flexible island has no slot to trust, so it
    /// keys the box the browser reports for it by this path.
    Island { path: Option<String>, child: Box<LayoutNode> },
    /// `.looping(...)`: the boxes below paint by a repeating clock.
    /// Transparent to geometry — the phase reaches the paint and
    /// nothing else, so a step of the loop repaints the box and the
    /// scene stays byte-identical.
    Live { spec: crate::anim::Loop, child: Box<LayoutNode> },
    /// `.popover(...)`: the child is the ANCHOR; the overlay does not
    /// descend here. Placement queues it — the pass places every
    /// overlay AFTER the root, so the popover paints on top, its hits
    /// win, no scroll clip cuts it, and the Dom capture mounts it as
    /// the root's last child (the portal, by construction). The anchor
    /// re-resolves on every layout: scroll and resize re-anchor free.
    /// `.sheet(…)`: a modal layer that LEAVES the scene.
    ///
    /// Geometrically it is a pile — the content centres over the child
    /// and the child keeps its own frame. What makes it its own node is
    /// where it is PRESENTED: like a popover, its commands go out as
    /// their own slice, so a shell that puts overlays on their own
    /// surfaces lifts it above a native child view instead of painting
    /// it underneath one.
    ///
    /// It also CAPTURES: what it covers is out of reach while it is up,
    /// which is what modal has always meant.
    Sheet {
        /// The sheet's identity, carried into its placement.
        path: String,
        content: Rc<LayoutNode>,
        child: Box<LayoutNode>,
        /// The surface the layer asks for — a `.sheet(…)` is a
        /// `Layer`; a `.dialog(…)` asks for a real `Window` on the
        /// shells that have one, and degrades to the same layer
        /// everywhere else.
        surface: OverlaySurface,
    },
    Anchored {
        /// The popover's identity (dismiss registrations key on it).
        path: String,
        side: Side,
        focus: PopoverFocus,
        overlay: Rc<LayoutNode>,
        child: Box<LayoutNode>,
    },
    /// `.window_drag_region()`: pressing the child's frame (where no
    /// interactive target wins) drags the WINDOW — the scene's own
    /// title bar on a chrome-less window. Transparent to geometry;
    /// shells without windows ignore it honestly.
    DragRegion { child: Box<LayoutNode> },
    /// `.ignores_safe_area()`: the child reclaims the safe-area bands
    /// its frame touches. The ROOT lays out inside the window's safe
    /// area (a phone's notch, its home indicator, the keyboard); a
    /// subtree wearing this grows back out to the window's edge on
    /// every side where it already meets the safe area's edge — the
    /// root reclaims the whole window, a header at the top reclaims the
    /// band above it. Transparent to geometry when there is no inset,
    /// which is every desktop and every headless test.
    IgnoresSafeArea { child: Box<LayoutNode> },
    /// `.window_control(…)`: the child IS one of the window's own
    /// buttons on a scene-drawn title bar. The region wins by design —
    /// the platform activates it, so a press never reaches the scene.
    ControlRegion { control: WindowControl, child: Box<LayoutNode> },
    /// `.tooltip(…)`: hovering the child long enough shows a small
    /// framework-drawn label beside it. Transparent to geometry and to
    /// interaction — the region never steals a hover. The RUNTIME owns
    /// when it shows (the scene stays pointer-invariant); the bubble
    /// itself rides the overlay machinery, so on the desktop it leaves
    /// the window like a popover does.
    Tooltip { text: Arc<str>, side: Side, child: Box<LayoutNode> },
    /// `.context_menu(…)`: a right press inside the child offers these
    /// items at the pointer. The RUNTIME owns the open menu (macOS has
    /// no app state for menus and neither do we); the panel rides the
    /// overlay machinery and leaves the window on the desktop.
    ContextSource {
        items: std::rc::Rc<[crate::views::MenuItem]>,
        /// `.on_context_click(…)`: the app hears the press instead, and draws
        /// whatever it wants at the point. The door exists because a menu row
        /// in a real app is rarely a label and an action — it carries a
        /// keybind hint, a state dot, a checked mark, a submenu — and none of
        /// that fits items the runtime owns.
        on_click: Option<ContextClick>,
        child: Box<LayoutNode>,
    },
    /// `.on_drag(…)`: pressing the child and moving past the threshold
    /// begins a typed drag. The closure builds the payload AT LIFT —
    /// fresh state, never a stale capture.
    DragSource { payload: DragBuilder, child: Box<LayoutNode> },
    /// `.on_drop(…)`: while a drag of the accepted type is over the
    /// child, the framework rings it; on release the action takes the
    /// value. The runtime finds targets by GEOMETRY — a drop lands
    /// through any opaque hover gate, which is the transparent catcher
    /// the dock asked for.
    ///
    /// Nested targets resolve INNERMOST first: a chip inside a pane
    /// takes its own drop, and an ancestor of the same type stops being
    /// a catch-all for what lands on its own children.
    DropTarget {
        accepts: std::any::TypeId,
        action: DropAction,
        /// The app's own preview: called with the position while a
        /// compatible drag moves over this box, and with `None` the
        /// moment it leaves, lands or is cancelled. Declaring it makes
        /// the framework's ring stand down — the box paints its own.
        over: Option<DragOverAction>,
        child: Box<LayoutNode>,
    },
    /// `.layout(Exact)`: this subtree keeps the ENGINE's layout on
    /// the element lowering — measured, placed and captured with the
    /// absolute machinery, pixel-partner to the canvas. Transparent on
    /// every pixel target (they are exact already, by construction).
    ExactLayout { child: Box<LayoutNode> },
    /// `.quarter_turn(…)`: the child lays out UPRIGHT in a box whose
    /// axes the turn swaps, and what it paints turns with the box — its
    /// lines become [`DrawCommand::TurnedText`], its fills and edges turn
    /// their rects. The box is the turned one: a label turned a quarter
    /// is as wide as it was tall, so the row beside it makes room.
    Turned { turn: crate::angle::QuarterTurn, child: Box<LayoutNode> },
    /// A class for the ENCLOSING boundary's element, declared from
    /// inside its body — the door a row uses to flip its own `<tr>`
    /// class without its parent hearing. Invisible everywhere: zero
    /// size, no paint, no hit.
    BoundaryHint { class: Option<crate::bind::ClassSource> },
    /// Element hints for the Dom lowering — a real tag, a class, an
    /// id. Transparent everywhere else, like `.rendering()`: a pixel
    /// target never knows the child was ever going to be a `<tr>`.
    /// Only around a node that cannot carry the hints itself: a stack,
    /// a text, a style and a reference to a retained boundary hold
    /// their own ([`ElementHints`]).
    Hinted {
        tag: Option<std::rc::Rc<str>>,
        class: Option<std::rc::Rc<str>>,
        dom_id: Option<std::rc::Rc<str>>,
        href: Option<std::rc::Rc<str>>,
        test_id: Option<std::rc::Rc<str>>,
        child: Box<LayoutNode>,
    },
    /// The escape hatch (`custom(…)` / `canvas(…)`): a box the APP
    /// measures and paints, in the same command vocabulary the built-ins
    /// emit. `path` is its identity — the address of the events it
    /// answers. On the element lowering it becomes a canvas island by
    /// construction: what the app paints is PIXELS, never elements.
    Custom { path: String, element: crate::custom::Custom },
    /// The native host (`webview(…)`): a box a PLATFORM view owns. The
    /// framework measures and places it and paints AROUND it, never
    /// over it — the platform composites the view above the scene, and
    /// [`HostPlacement`] is how the shell learns where. It emits no
    /// draw command: the scene keeps the ground, the view lands on
    /// top.
    Host { path: String, spec: crate::host::HostSpec },
}

/// The element hints a node carries itself — a stack, a text, a style,
/// a reference to a retained boundary: the nodes an `.element(…)` lands
/// on most. They are the words a [`LayoutNode::Hinted`] around the node
/// would hold, and as transparent: only the Dom lowering reads them, and
/// a node that wears them lowers as the wrapper they replace did. A row
/// of a list hints a cell, a link and a glyph in every body it runs, and
/// a box around each was an allocation per hint per row.
///
/// Public in name only, like the slot beside it.
#[derive(Clone, Debug, Default)]
pub struct ElementHints {
    /// Native semantics are independent of DOM hints and their folding rules.
    pub(crate) semantics: Option<Rc<crate::accessibility::Semantics>>,
    pub(crate) tag: Option<Rc<str>>,
    pub(crate) class: Option<Rc<str>>,
    /// The id and the href, the rare words: one shared record, so
    /// the many nodes that carry neither pay one word for both.
    pub(crate) address: Option<Rc<Address>>,
}

/// What a built-in activation control IS — said by the control, never
/// guessed from the state it happens to carry. The keyboard reads it (which
/// keys activate) and assistive technology reads it (which role it has).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum ControlKind {
    /// A press runs it. Space and Enter activate it.
    #[default]
    Button,
    /// Two states behind a mark. Space toggles it; Enter is left to the
    /// form around it.
    Checkbox,
    /// Two states behind a switch. Keys as a checkbox.
    Switch,
    /// One of a set: a press selects it. Space and Enter select it.
    Radio,
    /// One of a set of pages: a press shows its page.
    Tab,
    /// A press opens a list of choices. Space, Enter and the vertical
    /// arrows open it.
    PopUp,
}

impl ControlKind {
    /// The role assistive technology hears.
    pub(crate) const fn role(self) -> crate::accessibility::Role {
        use crate::accessibility::Role;
        match self {
            ControlKind::Button => Role::Button,
            ControlKind::Checkbox => Role::Checkbox,
            ControlKind::Switch => Role::Switch,
            ControlKind::Radio => Role::RadioButton,
            ControlKind::Tab => Role::Tab,
            ControlKind::PopUp => Role::PopUpButton,
        }
    }

    /// The name the control prints by.
    pub(crate) const fn print_name(self) -> &'static str {
        match self {
            ControlKind::Button => "Button",
            ControlKind::Checkbox => "Checkbox",
            ControlKind::Switch => "Toggle",
            ControlKind::Radio => "Choice",
            ControlKind::Tab => "Tab",
            ControlKind::PopUp => "PopUp",
        }
    }

    /// Do the bare vertical arrows activate it? They open a list of
    /// choices, as on a native pop-up button.
    pub(crate) const fn arrows_activate(self) -> bool {
        matches!(self, ControlKind::PopUp)
    }

    /// Does a bare Enter activate it? A two-state control leaves Enter to
    /// the form around it, as a native checkbox does.
    pub(crate) const fn enter_activates(self) -> bool {
        !matches!(self, ControlKind::Checkbox | ControlKind::Switch)
    }
}

/// What an element says of itself that is neither what it is nor its
/// name: that it is decoration, or that it changes by itself. Two rare
/// words, held beside the name in the element's [`Address`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Voice {
    /// Decoration: assistive technology passes over it (`aria-hidden`).
    pub hidden: bool,
    /// A region read out when it changes (`aria-live`).
    pub live: Option<crate::accessibility::Live>,
}

impl Voice {
    /// The voice as one byte of the element wire (`dom::ABI_VERSION` 26);
    /// zero says nothing. Bit 0: hidden. Bits 1–2: live (0 none, 1
    /// polite, 2 assertive).
    pub(crate) const fn wire(self) -> u8 {
        let live = match self.live {
            None => 0,
            Some(crate::accessibility::Live::Polite) => 1,
            Some(crate::accessibility::Live::Assertive) => 2,
        };
        self.hidden as u8 | live << 1
    }
}

/// State shared by built-in activation controls, keyboard navigation and AT.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ControlState {
    pub enabled: bool,
    pub checked: Option<bool>,
    /// Whether what the control opens is open — a pop-up's list, a
    /// disclosure's panel. `None` for a control that opens nothing.
    pub expanded: Option<bool>,
    pub kind: ControlKind,
}

impl ControlState {
    /// The state as one byte of the element wire (`dom::ABI_VERSION` 25),
    /// never zero — zero is an element that is no control. Bits 0–2: the
    /// kind, one past its place in [`ControlKind`]. Bit 3: enabled. Bits
    /// 4–5: the checked value (0 publishes none, 1 unchecked, 2 checked).
    /// Bits 6–7, since ABI 26: the expanded state, counted the same way.
    pub(crate) const fn wire(self) -> u8 {
        let kind = match self.kind {
            ControlKind::Button => 1,
            ControlKind::Checkbox => 2,
            ControlKind::Switch => 3,
            ControlKind::Radio => 4,
            ControlKind::Tab => 5,
            ControlKind::PopUp => 6,
        };
        let checked = match self.checked {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        };
        let expanded = match self.expanded {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        };
        kind | (self.enabled as u8) << 3 | checked << 4 | expanded << 6
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FocusStop {
    pub path: Rc<str>,
    pub frame: Rect,
    pub region: Option<usize>,
    pub control: Option<ControlState>,
}

/// The controls under one node travel as ONE group: Tab enters the group
/// and leaves it, and the arrows move inside it. It is how the segments
/// of a choice, the tabs of a bar, the rows of a list of choices and the
/// days of a month are reached — one Tab stop each, as the native ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct GroupSpec {
    /// The members in one row. The vertical arrows move by this many, so
    /// a month is seven and a list is one. A group of ONE row moves by
    /// one on the vertical arrows too.
    pub columns: u8,
    /// Moving onto a member also activates it — the rule of a set of
    /// radio buttons, where the focused one is the selected one. `false`
    /// for a list that selects on Space or Enter.
    pub selects: bool,
    /// A layer that opens with this group in it opens with the keyboard
    /// on the group, also when other controls stand before it: the days
    /// of a calendar's list, under the two buttons that change the month.
    pub leads: bool,
    /// A group of one row or one column goes round at its ends, as a set
    /// of radio buttons does. `false` for a group that is a window on a
    /// longer line — the days of one month: the arrows stop at its ends,
    /// and the vertical arrows move by a row also when it has one row.
    pub round: bool,
}

/// A group as the last layout placed it: its members are the focus stops
/// `start..end`, in reading order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FocusGroup {
    pub start: usize,
    pub end: usize,
    pub spec: GroupSpec,
    /// The group reads right to left: the horizontal arrows swap.
    pub rtl: bool,
}

impl FocusGroup {
    pub(crate) const fn holds(&self, stop: usize) -> bool {
        self.start <= stop && stop < self.end
    }
}

impl ElementHints {
    pub(crate) fn control(&self) -> Option<ControlState> {
        self.address.as_ref().and_then(|address| address.control)
    }
    pub(crate) fn group(&self) -> Option<GroupSpec> {
        self.address.as_ref().and_then(|address| address.group)
    }
    pub(crate) fn test_id(&self) -> Option<&Rc<str>> {
        self.address.as_ref().and_then(|address| address.test_id.as_ref())
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.tag.is_none() && self.class.is_none() && self.address.is_none()
    }
}

/// An element's address: its `id`, and where it goes when it is a link
/// (`.link(…)`). Rare beside the tag and the class, so the hints hold
/// it behind one shared word ([`Address::over`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Address {
    pub(crate) control: Option<ControlState>,
    /// The name the element answers to (`.accessibility_label`), said on
    /// a page as `aria-label`.
    pub(crate) label: Option<Rc<str>>,
    /// What else the element says of itself to assistive technology.
    pub(crate) voice: Voice,
    /// The controls under this node travel as one group ([`GroupSpec`]).
    pub(crate) group: Option<GroupSpec>,
    pub dom_id: Option<Rc<str>>,
    pub href: Option<Rc<str>>,
    /// The name a harness finds the view by (`.test_id(…)`): the
    /// page's `data-testid`, and an entry of the frame table the pixel
    /// pipelines keep ([`LayoutResult::test_frames`]).
    pub test_id: Option<Rc<str>>,
}

thread_local! {
    /// The addresses a page speaks, each held once — as the words in
    /// them are. A row's `.element_id("first")` is the same address a
    /// thousand times over; it should cost a thousand pointer bumps,
    /// not a thousand records.
    static ADDRESSES: std::cell::RefCell<motor::hash::FxHashSet<Rc<Address>>> =
        std::cell::RefCell::new(motor::hash::FxHashSet::default());
}

/// The addresses a page may speak before the table stops growing: a
/// page that mints an id per row keeps its own records past this.
const SHARED_ADDRESSES: usize = 4096;

impl Address {
    /// `base` with the words an outer hint speaks written over it —
    /// the outer word wins where both speak, as with the tag.
    pub fn over(
        base: &Option<Rc<Address>>,
        dom_id: &Option<Rc<str>>,
        href: &Option<Rc<str>>,
    ) -> Option<Rc<Address>> {
        if dom_id.is_none() && href.is_none() {
            return base.clone();
        }
        let mut address = base.as_deref().cloned().unwrap_or_default();
        if dom_id.is_some() {
            address.dom_id.clone_from(dom_id);
        }
        if href.is_some() {
            address.href.clone_from(href);
        }
        Some(Address::shared(address))
    }

    /// `base` answering to `test_id` — the outer name wins, as the
    /// outer id does.
    #[must_use]
    pub fn tested(base: &Option<Rc<Self>>, test_id: Option<&Rc<str>>) -> Option<Rc<Self>> {
        let Some(test_id) = test_id else { return base.clone() };
        let mut address = base.as_deref().cloned().unwrap_or_default();
        address.test_id = Some(Rc::clone(test_id));
        Some(Self::shared(address))
    }

    /// `base` with what the control under it IS written over it. The
    /// element lowering has no accessibility tree to ask, so the state a
    /// control publishes rides its address to the element that answers
    /// its press, and the page says it as attributes.
    pub(crate) fn controlling(base: &Option<Rc<Address>>, control: ControlState) -> Rc<Address> {
        let mut address = base.as_deref().cloned().unwrap_or_default();
        address.control = Some(control);
        Address::shared(address)
    }

    /// `base` answering to `label`. The element lowering has no
    /// accessibility tree to hang a name on, so the name rides the
    /// address of the element it names.
    pub(crate) fn named(base: &Option<Rc<Address>>, label: Rc<str>) -> Rc<Address> {
        let mut address = base.as_deref().cloned().unwrap_or_default();
        address.label = Some(label);
        Address::shared(address)
    }

    /// `base` with `say` applied to what it says of itself.
    pub(crate) fn voiced(base: &Option<Rc<Address>>, say: impl FnOnce(&mut Voice)) -> Rc<Address> {
        let mut address = base.as_deref().cloned().unwrap_or_default();
        say(&mut address.voice);
        Address::shared(address)
    }

    /// One shared copy of an address.
    pub(crate) fn shared(address: Self) -> Rc<Self> {
        ADDRESSES.with(|addresses| {
            let mut addresses = addresses.borrow_mut();
            if let Some(shared) = addresses.get(&address) {
                return Rc::clone(shared);
            }
            let shared = Rc::new(address);
            if addresses.len() < SHARED_ADDRESSES {
                addresses.insert(Rc::clone(&shared));
            }
            shared
        })
    }
}

impl LayoutNode {
    pub(crate) fn without_semantics(&self) -> &Self {
        match self {
            Self::Accessible { child, .. } => child.without_semantics(),
            node => node,
        }
    }

    /// The hints a stack, a text or a style carries itself — `None` for
    /// any other node. A reference to a retained boundary keeps its own,
    /// read where the reference is.
    pub(crate) fn carried_hints(&self) -> Option<&ElementHints> {
        match self {
            LayoutNode::Stack { hints, .. }
            | LayoutNode::Text { hints, .. }
            | LayoutNode::Styled { hints, .. } => Some(hints),
            _ => None,
        }
    }

    /// The harness's name for this node (`.test_id(…)`), wherever the
    /// modifier left it: on the node, on a reference to a retained
    /// boundary, or on the wrapper around a node that holds no hints.
    fn test_id(&self) -> Option<&Rc<str>> {
        match self {
            Self::Hinted { test_id, .. } => test_id.as_ref(),
            Self::BoundaryRef { hints, .. } => hints.test_id(),
            node => node.carried_hints().and_then(ElementHints::test_id),
        }
    }

    /// The same hints, to write — where an `.element(…)` folds its words
    /// into the node instead of boxing it.
    pub(crate) fn carried_hints_mut(&mut self) -> Option<&mut ElementHints> {
        match self {
            LayoutNode::Stack { hints, .. }
            | LayoutNode::Text { hints, .. }
            | LayoutNode::Styled { hints, .. } => Some(hints),
            _ => None,
        }
    }

    /// The action a stack, a text or a style carries itself — the path
    /// an `.on_click(…)` over it registered.
    pub(crate) fn carried_action(&self) -> Option<&Rc<str>> {
        match self {
            LayoutNode::Stack { action, .. }
            | LayoutNode::Text { action, .. }
            | LayoutNode::Styled { action, .. } => action.as_ref(),
            _ => None,
        }
    }

    /// The place for that action, to write — `None` for a node that
    /// cannot carry one.
    pub(crate) fn carried_action_mut(&mut self) -> Option<&mut Option<Rc<str>>> {
        match self {
            LayoutNode::Stack { action, .. }
            | LayoutNode::Text { action, .. }
            | LayoutNode::Styled { action, .. } => Some(action),
            _ => None,
        }
    }

    /// Does the node stand alone — no hints and no action of its own? A
    /// node that carries either stood behind a wrapper once, and a
    /// rewrite or a fold that looked for the bare node never reached it
    /// there.
    pub(crate) fn is_bare(&self) -> bool {
        self.carried_hints().is_none_or(ElementHints::is_empty) && self.carried_action().is_none()
    }

    /// The one child a wrapper stands around while both are still the
    /// SAME view — `None` for a leaf, for a container, and for a wrapper
    /// a modifier does not cross.
    ///
    /// A leaf modifier (`.auto_focus()`, `.truncation_mode(…)`,
    /// `.scroll_target(…)`, `.resizable()`) changes the leaf of the view
    /// it is written on, whatever stands between the two. This is the
    /// one place that says which nodes stand between. The match names
    /// every variant on purpose: a new node does not compile until it is
    /// classified here, so a new wrapper can never stop a leaf modifier
    /// in silence.
    pub(crate) fn seen_through_mut(&mut self) -> Option<&mut LayoutNode> {
        match self {
            // one child, and still the same view
            LayoutNode::Measured { child, .. }
            | LayoutNode::Accessible { child, .. }
            | LayoutNode::Sited { child, .. }
            | LayoutNode::Placed { child, .. }
            | LayoutNode::Spanned { child, .. }
            | LayoutNode::Padding { child, .. }
            | LayoutNode::Frame { child, .. }
            | LayoutNode::MaxFrame { child, .. }
            | LayoutNode::FlexFrame { child, .. }
            | LayoutNode::MinFrame { child, .. }
            | LayoutNode::Hug { child, .. }
            | LayoutNode::Animated { child, .. }
            | LayoutNode::HoverGroup { child, .. }
            | LayoutNode::Island { child, .. }
            | LayoutNode::Live { child, .. }
            | LayoutNode::GlassContainer { child, .. }
            | LayoutNode::DragRegion { child }
            | LayoutNode::IgnoresSafeArea { child }
            | LayoutNode::ControlRegion { child, .. }
            | LayoutNode::Tooltip { child, .. }
            | LayoutNode::ContextSource { child, .. }
            | LayoutNode::DragSource { child, .. }
            | LayoutNode::DropTarget { child, .. }
            | LayoutNode::ExactLayout { child }
            | LayoutNode::Turned { child, .. }
            // the base is the view; the layer, the sheet and the popover
            // are views of their own and are never descended into
            | LayoutNode::Overlay { child, .. }
            | LayoutNode::Sheet { child, .. }
            | LayoutNode::Anchored { child, .. } => Some(&mut **child),
            // a style is a wrapper until it carries hints or an action:
            // from there it is a target of its own, as a button's chrome
            LayoutNode::Styled { child, hints, action, .. } => {
                if hints.is_empty() && action.is_none() { Some(&mut **child) } else { None }
            }
            // these two stand in for a node that could not carry the
            // action or the hints itself, and stop a rewrite as it does
            LayoutNode::Interactive { .. } | LayoutNode::Hinted { .. } => None,
            // leaves
            LayoutNode::Text { .. }
            | LayoutNode::Spacer
            | LayoutNode::Leaf { .. }
            | LayoutNode::Image { .. }
            | LayoutNode::Icon { .. }
            | LayoutNode::Fill
            | LayoutNode::Rectangle
            | LayoutNode::Ellipse
            | LayoutNode::Field { .. }
            | LayoutNode::BoundaryHint { .. }
            | LayoutNode::Custom { .. }
            | LayoutNode::Host { .. }
            // containers and boundaries: other views live inside
            | LayoutNode::Stack { .. }
            | LayoutNode::Flow { .. }
            | LayoutNode::Grid { .. }
            | LayoutNode::Layered { .. }
            | LayoutNode::Scroll { .. }
            | LayoutNode::Split { .. }
            | LayoutNode::VirtualStack { .. }
            | LayoutNode::Boundary { .. }
            | LayoutNode::BoundaryRef { .. } => None,
        }
    }
}

/// How the element lowering lays a subtree out: the browser's flow
/// (the default), or the engine's own numbers (`Exact` — pixel parity
/// with the canvas, at the price of our layout running for it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutMode {
    Flow,
    Exact,
}

/// Where a subtree renders when the scene lowers to elements. The v1
/// capability table is total and deterministic: every built-in lowers
/// to Dom; only an explicit [`Rendering::Gpu`] claims a canvas island.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rendering {
    /// The table decides (v1: everything lowers to Dom).
    Auto,
    /// Force the subtree onto a canvas island.
    Gpu,
}

/// The handoff between the phases — the structural mirror of the
/// [`LayoutNode`]: no placing without measuring, and no measuring twice.
/// Placement reads it; it does not consume it, so a boundary's fit can be
/// kept from one frame to the next ([`Fit::Shared`]).
#[derive(Debug)]
pub enum Fit {
    Leaf,
    /// Sizes and fits of the children, in order — measured ONCE.
    Children(Vec<(Size, Fit)>),
    /// The virtual run's handoff: the AUTHORITATIVE row extent (from
    /// the measured first child) plus the materialized window, each
    /// child with its row index. Variable-height runs carry the
    /// prefix-sum offsets instead (`offsets[i]` = row `i`'s start;
    /// one extra entry holds the total).
    Virtual {
        row_extent: Px,
        children: Vec<(usize, Size, Fit)>,
        offsets: Option<Rc<Vec<Px>>>,
    },
    Wrapped(Size, Box<Fit>),
    /// A flow's lines: the index each line STARTS at, and the children's
    /// sizes and fits in order. The breaks are the measure's, kept, so
    /// the place draws the lines that were measured and never breaks
    /// them again against a frame of another width.
    Lines(Vec<usize>, Vec<(Size, Fit)>),
    /// Cell allocation, resolved row heights and measured children.
    Grid {
        areas: Vec<CellArea>,
        rows: Vec<Px>,
        cells: Vec<(Size, Fit)>,
    },
    /// The real content size (it can exceed the frame — that is what scrolls).
    ScrollContent(Size, Box<Fit>),
    /// A retained boundary's KEPT fit: measured on an earlier frame for
    /// the same question, and handed back whole. Transparent everywhere —
    /// [`Fit::unshared`] is what a reader looks through.
    Shared(Rc<Fit>),
}

impl Fit {
    /// The fit itself, through any number of [`Fit::Shared`] handles.
    pub(crate) fn unshared(&self) -> &Fit {
        let mut fit = self;
        while let Fit::Shared(inner) = fit {
            fit = inner;
        }
        fit
    }

    /// Structural equality, looking through shared handles on both sides.
    /// The paranoid check of the measure memo asks it.
    pub(crate) fn same_as(&self, other: &Fit) -> bool {
        let pairs = |a: &[(Size, Fit)], b: &[(Size, Fit)]| {
            a.len() == b.len()
                && a.iter().zip(b).all(|((sa, fa), (sb, fb))| sa == sb && fa.same_as(fb))
        };
        match (self.unshared(), other.unshared()) {
            (Fit::Leaf, Fit::Leaf) => true,
            (Fit::Children(a), Fit::Children(b)) => pairs(a, b),
            (
                Fit::Grid {
                    areas: aa,
                    rows: ra,
                    cells: ca,
                },
                Fit::Grid {
                    areas: ab,
                    rows: rb,
                    cells: cb,
                },
            ) => aa == ab && ra == rb && pairs(ca, cb),
            (Fit::Lines(la, a), Fit::Lines(lb, b)) => la == lb && pairs(a, b),
            (
                Fit::Virtual { row_extent: ra, children: ca, offsets: oa },
                Fit::Virtual { row_extent: rb, children: cb, offsets: ob },
            ) => {
                ra == rb
                    && oa == ob
                    && ca.len() == cb.len()
                    && ca.iter().zip(cb).all(|((ia, sa, fa), (ib, sb, fb))| {
                        ia == ib && sa == sb && fa.same_as(fb)
                    })
            }
            (Fit::Wrapped(sa, fa), Fit::Wrapped(sb, fb))
            | (Fit::ScrollContent(sa, fa), Fit::ScrollContent(sb, fb)) => {
                sa == sb && fa.same_as(fb)
            }
            _ => false,
        }
    }
}

/// Everything a measure reads that is not the tree itself: the question
/// (the proposal) and the inherited text settings. Two measures of one
/// retained tree under the same key answer the same size — unless the
/// tree holds a node whose measure is not a function of these, and such
/// a node says so ([`poison_measure`]).
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct MeasureKey {
    pub proposal: Proposal,
    pub font: FontSpec,
    pub line_height: Option<Px>,
    pub line_limit: u8,
}

thread_local! {
    /// Counts the measures that are NOT a function of the [`MeasureKey`]:
    /// an app box with a measure of its own, an image whose size is not
    /// known yet, a virtual run that asks the app for its row heights.
    static MEASURE_POISON: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// This measure may answer differently next frame with the same key: no
/// boundary above it keeps its fit.
fn poison_measure() {
    MEASURE_POISON.with(|count| count.set(count.get().wrapping_add(1)));
}

/// The poison count — a boundary reads it before and after it measures.
pub(crate) fn measure_poison() -> u64 {
    MEASURE_POISON.with(std::cell::Cell::get)
}

/// RGBA color, no drama. Real styling arrives with the visual modifiers;
/// for now the pipeline uses the one-pencil-theme defaults.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const BLACK: Color = Color { r: 20, g: 20, b: 25, a: 255 };
    pub const WHITE: Color = Color { r: 255, g: 255, b: 255, a: 255 };
    pub const FILL: Color = Color { r: 200, g: 205, b: 215, a: 255 };
    pub const OUTLINE: Color = Color { r: 150, g: 155, b: 165, a: 255 };
    /// Default window background — cool off-white, the floor of the one-pencil theme.
    pub const CANVAS: Color = Color::hex(0xF2F3F7);
    /// The scrollbar thumb — a translucent veil (the blending is real).
    pub const SCROLLBAR: Color = Color { r: 0, g: 0, b: 0, a: 90 };
    /// Border of a focused field.
    pub const FOCUS: Color = Color::hex(0x3B82F6);
    /// Placeholder text.
    pub const PLACEHOLDER: Color = Color::hex(0x9AA2B1);
    /// Text selection veil.
    pub const SELECTION: Color = Color::hex_a(0x3B82F640);

    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color { r, g, b, a }
    }

    /// `0xRRGGBB`, alpha 255 — color written the way you read it.
    pub const fn hex(rgb: u32) -> Color {
        Color { r: (rgb >> 16) as u8, g: (rgb >> 8) as u8, b: rgb as u8, a: 255 }
    }

    /// `0xRRGGBBAA` — real-world veils carry alpha for real.
    pub const fn hex_a(rgba: u32) -> Color {
        Color { r: (rgba >> 24) as u8, g: (rgba >> 16) as u8, b: (rgba >> 8) as u8, a: rgba as u8 }
    }

    /// The same color at another alpha — `0` is clear, `255` solid.
    /// How a theme's canvas is thinned for a window that stands on a
    /// blur: `theme::canvas().with_alpha(153)`.
    #[must_use]
    pub const fn with_alpha(self, a: u8) -> Color {
        Color { a, ..self }
    }

    /// The same color with no alpha — where a ramp fades OUT.
    /// Interpolation is straight, so a glow that ends at
    /// `rgba(0,0,0,0)` drags its ramp through grey; ending at its own
    /// color with alpha zero keeps the hue to the last pixel.
    pub const fn fade(self) -> Color {
        Color { a: 0, ..self }
    }
}

impl std::fmt::Display for Color {
    /// `#RRGGBB` (alpha only when it is not 255) — readable print
    /// suffixes and test messages.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.a == 255 {
            write!(f, "#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
        } else {
            write!(f, "#{:02X}{:02X}{:02X}{:02X}", self.r, self.g, self.b, self.a)
        }
    }
}

/// A point inside a box, in its own proportions: `(0, 0)` is the
/// top-left corner and `(1, 1)` the bottom-right. What a gradient
/// anchors to, so one declaration follows a box of any size.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct UnitPoint {
    pub x: f64,
    pub y: f64,
}

impl UnitPoint {
    pub const TOP_LEADING: UnitPoint = UnitPoint { x: 0.0, y: 0.0 };
    pub const TOP: UnitPoint = UnitPoint { x: 0.5, y: 0.0 };
    pub const TOP_TRAILING: UnitPoint = UnitPoint { x: 1.0, y: 0.0 };
    pub const LEADING: UnitPoint = UnitPoint { x: 0.0, y: 0.5 };
    pub const CENTER: UnitPoint = UnitPoint { x: 0.5, y: 0.5 };
    pub const TRAILING: UnitPoint = UnitPoint { x: 1.0, y: 0.5 };
    pub const BOTTOM_LEADING: UnitPoint = UnitPoint { x: 0.0, y: 1.0 };
    pub const BOTTOM: UnitPoint = UnitPoint { x: 0.5, y: 1.0 };
    pub const BOTTOM_TRAILING: UnitPoint = UnitPoint { x: 1.0, y: 1.0 };

    pub const fn new(x: f64, y: f64) -> UnitPoint {
        UnitPoint { x, y }
    }

    /// The same point seen from the other side: leading becomes
    /// trailing, the middle stays. What a right-to-left scene does to
    /// every anchor, so `TOP_LEADING` parks a badge in the top RIGHT
    /// corner there.
    pub const fn flipped(self) -> UnitPoint {
        UnitPoint { x: 1.0 - self.x, y: self.y }
    }

    /// The point in the scene's coordinates.
    fn resolve(self, rect: Rect) -> Point {
        Point {
            x: rect.origin.x + self.x * rect.size.width,
            y: rect.origin.y + self.y * rect.size.height,
        }
    }
}

/// A paint ramp behind a view — the glow of a hero panel, the sheen of a
/// bar.
///
/// Declared in the box's own proportions (a [`UnitPoint`] centre, a
/// direction) so it survives a resize, and resolved to px once the
/// frame is known. It runs from one color to another, through the
/// [`Stops`] between them: `Gradient::linear(red, blue).stop(0.5,
/// green)` is `SwiftUI`'s `Gradient(stops:)` with three.
///
/// A ramp that fades out must fade to the SAME color with no alpha
/// ([`Color::fade`]): interpolation is straight, so fading to a
/// transparent black drags the ramp through grey.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Gradient {
    /// Rings around `center`: `inner` at `start` px, `outer` at `end`
    /// px. `end: None` = the box's own reach — the farthest corner.
    /// `aspect` scales the field's Y — `1.0` is the circle it always
    /// was; `260.0 / 560.0` is the D89 wash, an ellipse whose radii
    /// are `end` across and `end · aspect` down (the `start` fraction
    /// rides both axes).
    Radial {
        center: UnitPoint,
        start: Px,
        end: Option<Px>,
        aspect: f64,
        inner: Color,
        outer: Color,
        stops: Stops,
    },
    /// A ramp along the line from `start` to `end`.
    Linear { start: UnitPoint, end: UnitPoint, from: Color, to: Color, stops: Stops },
}

/// The colors a ramp passes through between its two ends — `SwiftUI`'s
/// `Gradient.Stop`s other than the first and the last — each at its
/// location along the ramp, 0 its start and 1 its end, in order.
///
/// A ramp holds [`Stops::MOST`] of them, inline, so a gradient stays a
/// plain value that every backend paints with the colors it already
/// mixes two at a time. One more drops the stop whose loss changes the
/// ramp least.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Stops {
    count: u8,
    locations: [f32; Stops::MOST],
    colors: [Color; Stops::MOST],
}

impl Default for Stops {
    fn default() -> Self {
        Self::NONE
    }
}

impl Stops {
    /// How many stops a ramp holds between its ends: a rainbow's seven
    /// colors fit, with one to spare.
    pub const MOST: usize = 6;
    /// A ramp straight from one end to the other.
    pub const NONE: Stops = Stops {
        count: 0,
        locations: [0.0; Stops::MOST],
        colors: [Color { r: 0, g: 0, b: 0, a: 0 }; Stops::MOST],
    };

    #[must_use]
    pub const fn len(&self) -> usize {
        self.count as usize
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Each stop's location and color, in order.
    pub fn iter(&self) -> impl Iterator<Item = (f64, Color)> + '_ {
        self.locations[..self.len()].iter().zip(&self.colors[..self.len()]).map(|(at, color)| (f64::from(*at), *color))
    }

    /// One more stop between `from` and `to`, after any stop already at
    /// its location (two stops at one place draw a hard edge).
    #[must_use]
    pub fn with(self, location: f64, color: Color, from: Color, to: Color) -> Stops {
        #[allow(clippy::cast_possible_truncation, reason = "a fraction of the ramp")]
        let location = location.clamp(0.0, 1.0) as f32;
        let mut stops: Vec<(f32, Color)> = self.locations[..self.len()].iter().copied().zip(self.colors[..self.len()].iter().copied()).collect();
        let at = stops.iter().position(|(other, _)| *other > location).unwrap_or(stops.len());
        stops.insert(at, (location, color));
        while stops.len() > Self::MOST {
            // the stop the ramp misses least: its color closest to what
            // its neighbours would mix at its place without it
            let miss = |index: usize| {
                let (before, after) = (
                    if index == 0 { (0.0, from) } else { stops[index - 1] },
                    stops.get(index + 1).copied().unwrap_or((1.0, to)),
                );
                let (location, color) = stops[index];
                let span = after.0 - before.0;
                let mixed = if span > 0.0 { mix(before.1, after.1, f64::from((location - before.0) / span)) } else { color };
                [mixed.r.abs_diff(color.r), mixed.g.abs_diff(color.g), mixed.b.abs_diff(color.b), mixed.a.abs_diff(color.a)].into_iter().max().unwrap_or(0)
            };
            let least = (0..stops.len()).min_by_key(|index| miss(*index)).unwrap_or(0);
            stops.remove(least);
        }
        let mut out = Self::NONE;
        #[allow(clippy::cast_possible_truncation, reason = "at most MOST")]
        let count = stops.len() as u8;
        out.count = count;
        for (index, (location, color)) in stops.into_iter().enumerate() {
            out.locations[index] = location;
            out.colors[index] = color;
        }
        out
    }
}

/// One two-color piece of a ramp, which paints its own stretch alone.
///
/// It mixes `from` into `to` between their locations: a painter that
/// mixes two colors at a time paints the whole ramp piece by piece.
/// Each piece owns its start and not its end, as
/// [`GradientPaint::at`] reads them; the first owns everything before
/// it and the last everything after.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct RampPiece {
    pub from: (f64, Color),
    pub to: (f64, Color),
    /// Paints nothing before its start.
    pub cuts_below: bool,
    /// Paints nothing at its end and past it.
    pub cuts_above: bool,
}

/// The pieces of the ramp `from` → `stops` → `to`; a stretch of no
/// length (a hard edge) is no piece.
#[must_use]
pub fn ramp_pieces(from: Color, to: Color, stops: &Stops) -> Vec<RampPiece> {
    let points: Vec<(f64, Color)> = std::iter::once((0.0, from)).chain(stops.iter()).chain(std::iter::once((1.0, to))).collect();
    let mut pieces: Vec<RampPiece> = points
        .windows(2)
        .filter(|pair| pair[1].0 > pair[0].0)
        .map(|pair| RampPiece { from: pair[0], to: pair[1], cuts_below: true, cuts_above: true })
        .collect();
    if pieces.is_empty() {
        // every stop at one place: the last color, everywhere
        pieces.push(RampPiece { from: (0.0, to), to: (1.0, to), cuts_below: false, cuts_above: false });
    }
    if let Some(first) = pieces.first_mut() {
        first.cuts_below = false;
    }
    if let Some(last) = pieces.last_mut() {
        last.cuts_above = false;
    }
    pieces
}

/// The color at `t` (in 0…1) of the ramp `from` → `stops` → `to`.
fn ramp(from: Color, to: Color, stops: &Stops, t: f64) -> Color {
    let mut lower = (0.0, from);
    for (location, color) in stops.iter().chain(std::iter::once((1.0, to))) {
        if t < location {
            let span = location - lower.0;
            return if span > 0.0 { mix(lower.1, color, (t - lower.0) / span) } else { color };
        }
        lower = (location, color);
    }
    to
}

impl Gradient {
    /// The same ramp seen from the other side: every anchor flipped
    /// across the box, which is what a right-to-left scene does to a
    /// wash named from its leading corner. The colours stay.
    pub fn flipped(self) -> Gradient {
        match self {
            Gradient::Radial { center, start, end, aspect, inner, outer, stops } => Gradient::Radial {
                center: center.flipped(),
                start,
                end,
                aspect,
                inner,
                outer,
                stops,
            },
            Gradient::Linear { start, end, from, to, stops } => {
                Gradient::Linear { start: start.flipped(), end: end.flipped(), from, to, stops }
            }
        }
    }

    /// Rings from the centre, reaching the box's farthest corner.
    pub fn radial(inner: Color, outer: Color) -> Gradient {
        Gradient::Radial {
            center: UnitPoint::CENTER,
            start: 0.0,
            end: None,
            aspect: 1.0,
            inner,
            outer,
            stops: Stops::NONE,
        }
    }

    /// A ramp from the top edge to the bottom one.
    pub fn linear(from: Color, to: Color) -> Gradient {
        Gradient::Linear { start: UnitPoint::TOP, end: UnitPoint::BOTTOM, from, to, stops: Stops::NONE }
    }

    /// `Gradient.Stop(color:location:)` — one more color the ramp passes
    /// through, at `location` along it (0 the start, 1 the end):
    /// `Gradient::linear(red, blue).stop(0.5, green)`. A stop at the
    /// place of another draws a hard edge between them.
    #[must_use]
    pub fn stop(self, location: f64, color: Color) -> Gradient {
        match self {
            Gradient::Radial { center, start, end, aspect, inner, outer, stops } => Gradient::Radial {
                center,
                start,
                end,
                aspect,
                inner,
                outer,
                stops: stops.with(location, color, inner, outer),
            },
            Gradient::Linear { start, end, from, to, stops } => {
                Gradient::Linear { start, end, from, to, stops: stops.with(location, color, from, to) }
            }
        }
    }

    /// The stops between the ramp's two ends.
    #[must_use]
    pub const fn stops(&self) -> &Stops {
        match self {
            Gradient::Radial { stops, .. } | Gradient::Linear { stops, .. } => stops,
        }
    }

    /// Moves a radial gradient's centre (a linear one keeps its line).
    pub fn center(self, center: UnitPoint) -> Gradient {
        match self {
            Gradient::Radial { start, end, aspect, inner, outer, stops, .. } => {
                Gradient::Radial { center, start, end, aspect, inner, outer, stops }
            }
            other => other,
        }
    }

    /// The two radii of a radial gradient, in px.
    pub fn radius(self, start: Px, end: Px) -> Gradient {
        match self {
            Gradient::Radial { center, aspect, inner, outer, stops, .. } => {
                Gradient::Radial { center, start, end: Some(end), aspect, inner, outer, stops }
            }
            other => other,
        }
    }

    /// Squeezes a radial gradient into an ELLIPSE: the Y radius is the
    /// X radius times `aspect`. A 560×260 wash is
    /// `.radius(0.0, 560.0).aspect(260.0 / 560.0)` — and its 70% stop
    /// is `.radius(392.0, 560.0)`, because `start` rides both axes.
    /// One honest limit: an elliptical ramp ignores the box's corner
    /// radius (the wire has no room for both) — a rounded wash clips
    /// through `.clipped()`, which cuts every paint anyway.
    pub fn aspect(self, aspect: f64) -> Gradient {
        match self {
            Gradient::Radial { center, start, end, inner, outer, stops, .. } => {
                Gradient::Radial { center, start, end, aspect, inner, outer, stops }
            }
            other => other,
        }
    }

    /// The line a linear gradient runs along (a radial one keeps its
    /// rings).
    pub fn direction(self, start: UnitPoint, end: UnitPoint) -> Gradient {
        match self {
            Gradient::Linear { from, to, stops, .. } => Gradient::Linear { start, end, from, to, stops },
            other => other,
        }
    }

    /// The gradient in px against the box that carries it — the form
    /// every rasterizer consumes (the CPU resolves in f64; the shaders
    /// only evaluate).
    pub fn resolve(self, rect: Rect) -> GradientPaint {
        match self {
            Gradient::Radial { center, start, end, aspect, inner, outer, stops } => {
                let center = center.resolve(rect);
                let reach = end.unwrap_or_else(|| corner_reach(center, rect));
                GradientPaint::Radial {
                    center,
                    start,
                    end: reach.max(start + 0.001),
                    aspect: if aspect > 0.0 { aspect } else { 1.0 },
                    inner,
                    outer,
                    stops,
                }
            }
            Gradient::Linear { start, end, from, to, stops } => GradientPaint::Linear {
                start: start.resolve(rect),
                end: end.resolve(rect),
                from,
                to,
                stops,
            },
        }
    }
}

/// The distance from `center` to the farthest corner of `rect`.
fn corner_reach(center: Point, rect: Rect) -> Px {
    let x = (center.x - rect.origin.x).max(rect.origin.x + rect.size.width - center.x);
    let y = (center.y - rect.origin.y).max(rect.origin.y + rect.size.height - center.y);
    x.hypot(y)
}

/// A [`Gradient`] with its geometry in logical px — what a draw command
/// carries.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum GradientPaint {
    Radial { center: Point, start: Px, end: Px, aspect: f64, inner: Color, outer: Color, stops: Stops },
    Linear { start: Point, end: Point, from: Color, to: Color, stops: Stops },
}

impl GradientPaint {
    /// The color at a point, straight sRGB — the one formula, which the
    /// shaders repeat piece by piece ([`ramp_pieces`]).
    pub fn at(&self, point: Point) -> Color {
        match *self {
            GradientPaint::Radial { center, start, end, aspect, inner, outer, ref stops } => {
                // the ellipse is a circle in a Y-scaled space: at the
                // point (0, end·aspect) the division lands on `end`
                let distance =
                    (point.x - center.x).hypot((point.y - center.y) / aspect);
                ramp(inner, outer, stops, ((distance - start) / (end - start)).clamp(0.0, 1.0))
            }
            GradientPaint::Linear { start, end, from, to, ref stops } => {
                let (dx, dy) = (end.x - start.x, end.y - start.y);
                let length = dx * dx + dy * dy;
                if length <= 0.0 {
                    return to;
                }
                let along = ((point.x - start.x) * dx + (point.y - start.y) * dy) / length;
                ramp(from, to, stops, along.clamp(0.0, 1.0))
            }
        }
    }

    /// The stops between the ramp's two ends.
    #[must_use]
    pub const fn stops(&self) -> &Stops {
        match self {
            GradientPaint::Radial { stops, .. } | GradientPaint::Linear { stops, .. } => stops,
        }
    }

    /// The same ramp in device pixels — the rasterizers work there.
    pub fn scaled(self, factor: f64) -> GradientPaint {
        let scale = |point: Point| Point { x: point.x * factor, y: point.y * factor };
        match self {
            GradientPaint::Radial { center, start, end, aspect, inner, outer, stops } => {
                GradientPaint::Radial {
                    center: scale(center),
                    start: start * factor,
                    end: end * factor,
                    aspect,
                    inner,
                    outer,
                    stops,
                }
            }
            GradientPaint::Linear { start, end, from, to, stops } => {
                GradientPaint::Linear { start: scale(start), end: scale(end), from, to, stops }
            }
        }
    }

    /// Shifted into another surface's coordinates.
    pub(crate) fn shifted(self, dx: Px, dy: Px) -> GradientPaint {
        let shift = |point: Point| Point { x: point.x + dx, y: point.y + dy };
        match self {
            GradientPaint::Radial { center, start, end, aspect, inner, outer, stops } => {
                GradientPaint::Radial { center: shift(center), start, end, aspect, inner, outer, stops }
            }
            GradientPaint::Linear { start, end, from, to, stops } => {
                GradientPaint::Linear { start: shift(start), end: shift(end), from, to, stops }
            }
        }
    }
}

/// Straight per-channel interpolation — the formula both shaders repeat.
fn mix(from: Color, to: Color, t: f64) -> Color {
    let channel = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * t).round() as u8;
    Color {
        r: channel(from.r, to.r),
        g: channel(from.g, to.g),
        b: channel(from.b, to.b),
        a: channel(from.a, to.a),
    }
}

/// The liquid-glass material: a pane that reads what is painted behind
/// it, blurs that, bends it through a rounded lens and lays a tint over
/// the result.
///
/// Every knob is optional and an unset knob takes the tuned value, so
/// two glass modifiers on one view MERGE knob by knob (the one closest
/// to the view wins). `.liquid_glass().backdrop_blur(16.0)` is one
/// material with one changed number, not two materials.
///
/// The pane samples the draw list ALREADY BEHIND IT. Three consequences
/// are part of the contract:
///
/// - The box's own background, border, text and children paint AFTER,
///   and stay sharp. That is what makes glass usable.
/// - The box's own halo is captured INTO the glass: the shadow paints
///   first and it overlaps. Blurred and tinted it reads as depth. To
///   keep a halo out of the pane, hang it on a wrapper box.
/// - A pane over nothing shows nothing. Glass is a material, not a
///   color: it needs something behind it to bend.
///
/// Declared in the box's own proportions (a [`UnitPoint`] for the
/// spot), the same as [`Gradient`], so it survives a resize.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Glass {
    /// Gaussian sigma of the backdrop blur, in logical px. The floor is
    /// the material's own: a value below the first level of the blur
    /// pyramid renders as that level. The minimum glass is light
    /// glass, never clear glass — a pane fades to clear by its
    /// [`Glass::opacity`], not by its blur.
    ///
    /// CAUTION: the blur decides what the LENS has left to bend. A
    /// blur erases every detail thinner than itself, so a heavy blur
    /// over hairlines leaves a tinted box with a bright rim and no
    /// bend at all — which is how a fake looks. Give the scene behind
    /// the pane shapes wider than the blur, or lower the blur.
    pub blur: Option<Px>,
    /// Composited OVER the blurred backdrop.
    pub tint: Option<Color>,
    /// `(band, amount)`: how far inward the rim bends the backdrop, and
    /// the peak displacement at the very edge, both in logical px. An
    /// amount of zero makes a flat pane — blur and tint only, which is
    /// what a nested panel and text-heavy glass want.
    pub refraction: Option<(Px, Px)>,
    /// Per-channel spread of the rim displacement. `0.0`, the tuned
    /// value, has no fringe at all.
    pub chromatic: Option<f64>,
    /// `(color, band, intensity)` of the specular rim.
    pub highlight: Option<(Color, Px, f64)>,
    /// `1.0` leaves the backdrop as it is. Above that keeps color alive
    /// through a heavy blur.
    pub saturation: Option<f64>,
    /// `1.0` leaves the backdrop as it is.
    pub brightness: Option<f64>,
    /// Flat additive white over the whole pane, `0..1` — the uniform
    /// half of a touch sheen.
    pub sheen: Option<f64>,
    /// `(centre, radius, alpha)` of a radial additive white spot: where
    /// it sits in the pane, its radius as a fraction of the pane's
    /// SMALLER side, and its peak white.
    pub spot: Option<(UnitPoint, f64, f64)>,
    /// How much of the pane lands over the scene, `0..1`: the material
    /// alone fades, and what the box draws over it keeps its own alpha.
    /// A pane arriving or leaving fades by this — its blur stops at the
    /// pyramid's floor, and a pane faded by that alone holds the floor's
    /// frost and then vanishes. `.opacity(…)` around the view multiplies
    /// it.
    pub opacity: Option<f64>,
}

impl Glass {
    /// The tuned material. The numbers are a lens, not a frost: a small
    /// blur over nearly-legible content, a displacement about one and a
    /// half times its band, saturation above one, and no fringe.
    pub const TUNED_BLUR: Px = 8.0;
    pub const TUNED_TINT: Color = Color { r: 255, g: 255, b: 255, a: 51 };
    pub const TUNED_REFRACTION: (Px, Px) = (16.0, 24.0);
    pub const TUNED_HIGHLIGHT: (Color, Px, f64) = (Color::WHITE, 2.0, 0.9);
    pub const TUNED_SATURATION: f64 = 1.5;

    /// The tuned material, with nothing pinned — an outer
    /// `.backdrop_*()` can still move any knob.
    pub const fn regular() -> Glass {
        Glass {
            blur: None,
            tint: None,
            refraction: None,
            chromatic: None,
            highlight: None,
            saturation: None,
            brightness: None,
            sheen: None,
            spot: None,
            opacity: None,
        }
    }

    /// Barely there: a thin tint and a stronger lens. What a control
    /// over a photograph wants.
    pub const fn clear() -> Glass {
        Glass {
            blur: Some(4.0),
            tint: Some(Color { r: 255, g: 255, b: 255, a: 26 }),
            refraction: Some((12.0, 28.0)),
            ..Glass::regular()
        }
    }

    /// A flat frosted pane: a heavy blur and NO lens. What a panel
    /// full of text wants — a bent rim under a paragraph is noise.
    pub const fn frosted() -> Glass {
        Glass {
            blur: Some(24.0),
            tint: Some(Color { r: 255, g: 255, b: 255, a: 61 }),
            refraction: Some((0.0, 0.0)),
            ..Glass::regular()
        }
    }

    pub const fn blur(mut self, sigma: Px) -> Glass {
        self.blur = Some(sigma);
        self
    }

    pub const fn tint(mut self, color: Color) -> Glass {
        self.tint = Some(color);
        self
    }

    /// How far inward the rim bends the backdrop, and by how much.
    pub const fn refraction(mut self, band: Px, amount: Px) -> Glass {
        self.refraction = Some((band, amount));
        self
    }

    /// The per-channel spread of the rim displacement. `0.0` has no
    /// fringe.
    pub const fn chromatic(mut self, amount: f64) -> Glass {
        self.chromatic = Some(amount);
        self
    }

    pub const fn highlight(mut self, color: Color, band: Px, intensity: f64) -> Glass {
        self.highlight = Some((color, band, intensity));
        self
    }

    pub const fn saturation(mut self, saturation: f64) -> Glass {
        self.saturation = Some(saturation);
        self
    }

    pub const fn brightness(mut self, brightness: f64) -> Glass {
        self.brightness = Some(brightness);
        self
    }

    pub const fn sheen(mut self, sheen: f64) -> Glass {
        self.sheen = Some(sheen);
        self
    }

    /// A pool of light in the pane: where, how wide as a fraction of
    /// the pane's smaller side, and how bright.
    /// The material seen from the other side: its spot, the one knob
    /// with a place in the pane, flipped across it.
    pub fn flipped(self) -> Glass {
        Glass {
            spot: self.spot.map(|(center, radius, alpha)| (center.flipped(), radius, alpha)),
            ..self
        }
    }

    pub const fn spot(mut self, center: UnitPoint, radius: f64, alpha: f64) -> Glass {
        self.spot = Some((center, radius, alpha));
        self
    }

    /// How much of the pane lands over the scene: 1 all of it, 0 none.
    pub const fn opacity(mut self, opacity: f64) -> Glass {
        self.opacity = Some(opacity);
        self
    }

    /// Merge of two glass modifiers on the same view: the knob already
    /// set (CLOSEST to the view) wins, and the outer one only fills
    /// what is missing — the same rule [`VisualProps::or`] follows.
    pub fn or(self, outer: Glass) -> Glass {
        Glass {
            blur: self.blur.or(outer.blur),
            tint: self.tint.or(outer.tint),
            refraction: self.refraction.or(outer.refraction),
            chromatic: self.chromatic.or(outer.chromatic),
            highlight: self.highlight.or(outer.highlight),
            saturation: self.saturation.or(outer.saturation),
            brightness: self.brightness.or(outer.brightness),
            sheen: self.sheen.or(outer.sheen),
            spot: self.spot.or(outer.spot),
            opacity: self.opacity.or(outer.opacity),
        }
    }

    /// The knobs this material actually named, in a fixed order — what
    /// the scene print shows. A view that only asked for the material
    /// names nothing.
    pub fn knobs(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(blur) = self.blur {
            parts.push(format!("blur: {blur}"));
        }
        if let Some(tint) = self.tint {
            parts.push(format!("tint: {tint}"));
        }
        if let Some((band, amount)) = self.refraction {
            parts.push(format!("refraction: {band}/{amount}"));
        }
        if let Some(chromatic) = self.chromatic {
            parts.push(format!("chromatic: {chromatic}"));
        }
        if let Some((color, band, intensity)) = self.highlight {
            parts.push(format!("highlight: {color} {band}/{intensity}"));
        }
        if let Some(saturation) = self.saturation {
            parts.push(format!("saturation: {saturation}"));
        }
        if let Some(brightness) = self.brightness {
            parts.push(format!("brightness: {brightness}"));
        }
        if let Some(sheen) = self.sheen {
            parts.push(format!("sheen: {sheen}"));
        }
        if let Some((center, radius, alpha)) = self.spot {
            parts.push(format!("spot: {} {} {radius}/{alpha}", center.x, center.y));
        }
        if let Some(opacity) = self.opacity {
            parts.push(format!("opacity: {opacity}"));
        }
        parts.join(", ")
    }

    /// The material in px against the box that carries it — the form
    /// every rasterizer consumes (the CPU resolves in f64; the shaders
    /// only evaluate).
    pub fn resolve(self, rect: Rect) -> GlassPaint {
        let (refraction_band, refraction_amount) = self.refraction.unwrap_or(Glass::TUNED_REFRACTION);
        let (highlight, highlight_band, highlight_intensity) =
            self.highlight.unwrap_or(Glass::TUNED_HIGHLIGHT);
        let smaller = rect.size.width.min(rect.size.height);
        let (spot_center, spot_radius, spot_alpha) = match self.spot {
            Some((center, radius, alpha)) => (center.resolve(rect), radius * smaller, alpha),
            None => (rect.origin, 0.0, 0.0),
        };
        GlassPaint {
            blur: self.blur.unwrap_or(Glass::TUNED_BLUR).max(0.0),
            tint: self.tint.unwrap_or(Glass::TUNED_TINT),
            refraction_band: refraction_band.max(0.0),
            refraction_amount,
            chromatic: self.chromatic.unwrap_or(0.0).max(0.0),
            highlight,
            highlight_band: highlight_band.max(0.0),
            highlight_intensity: highlight_intensity.max(0.0),
            saturation: self.saturation.unwrap_or(Glass::TUNED_SATURATION).max(0.0),
            brightness: self.brightness.unwrap_or(1.0).max(0.0),
            sheen: self.sheen.unwrap_or(0.0).clamp(0.0, 1.0),
            spot_center,
            spot_radius,
            spot_alpha: spot_alpha.clamp(0.0, 1.0),
            opacity: self.opacity.map_or(1.0, |opacity| opacity.clamp(0.0, 1.0)),
            shares: false,
        }
    }
}

/// A [`Glass`] with every number resolved in logical px — what a draw
/// command carries.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct GlassPaint {
    pub blur: Px,
    pub tint: Color,
    pub refraction_band: Px,
    pub refraction_amount: Px,
    pub chromatic: f64,
    pub highlight: Color,
    pub highlight_band: Px,
    pub highlight_intensity: f64,
    pub saturation: f64,
    pub brightness: f64,
    pub sheen: f64,
    pub spot_center: Point,
    pub spot_radius: Px,
    pub spot_alpha: f64,
    /// How much of the pane there is: the pane composites over the scene
    /// beneath at this alpha, so at 0.4 the pixels are 0.4 of the whole
    /// pane over 0.6 of the scene, and at 0 they are the scene. What
    /// `.opacity(…)` sets ([`DisplayList::fade_from`]). A pane faded by
    /// its blur alone stops clearing at the pyramid's floor, 5.2 device
    /// px, and then vanishes in one frame (T2-BUNNY-394).
    pub opacity: f64,
    /// The pane reads the scene its ENCLOSING pane read, not the scene
    /// as it stands: the capture the pane around it took, before that
    /// pane and everything in it were painted. It is what
    /// [`BackgroundBlend::Replace`] means on glass — one blur and one
    /// tint at any depth, where a pane in a pane otherwise blurs the blur
    /// and lays its tint over the other. Set by the placement pass only
    /// where the enclosing pane's capture is still the last one taken;
    /// a renderer with no capture to share reads the scene as it stands.
    pub shares: bool,
}

impl GlassPaint {
    /// Every number that changes what this material answers, as bytes a memo
    /// can compare — so a pane whose knobs have not moved is recognised
    /// without deriving it again. The opacity is left out: it scales how
    /// much of the answer lands, after the answer, so a pane fading in or
    /// out derives its pixels once.
    #[must_use]
    pub fn signature(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(96);
        for value in [
            self.blur,
            self.refraction_band,
            self.refraction_amount,
            self.chromatic,
            self.highlight_band,
            self.highlight_intensity,
            self.saturation,
            self.brightness,
            self.sheen,
            self.spot_center.x,
            self.spot_center.y,
            self.spot_radius,
            self.spot_alpha,
        ] {
            out.extend_from_slice(&value.to_bits().to_le_bytes());
        }
        for color in [self.tint, self.highlight] {
            out.extend_from_slice(&[color.r, color.g, color.b, color.a]);
        }
        out
    }

    /// The same material in device pixels — the rasterizers work there.
    pub fn scaled(self, factor: f64) -> GlassPaint {
        GlassPaint {
            blur: self.blur * factor,
            refraction_band: self.refraction_band * factor,
            refraction_amount: self.refraction_amount * factor,
            highlight_band: self.highlight_band * factor,
            spot_center: Point {
                x: self.spot_center.x * factor,
                y: self.spot_center.y * factor,
            },
            spot_radius: self.spot_radius * factor,
            ..self
        }
    }

    /// The same material, reaching `depth` further for what it shows: a
    /// seam's bend adds to the rim's where the two meet.
    #[must_use]
    pub fn reaching(self, depth: Px) -> GlassPaint {
        GlassPaint { refraction_amount: self.refraction_amount.abs() + depth.abs(), ..self }
    }

    /// Whether two panes are cut from the same glass. A pool of light is
    /// a thing ON the glass, and a pane may carry its own.
    pub(crate) fn same_glass(&self, other: &GlassPaint) -> bool {
        let bare = |paint: &GlassPaint| GlassPaint {
            spot_center: Point { x: 0.0, y: 0.0 },
            spot_radius: 0.0,
            spot_alpha: 0.0,
            ..*paint
        };
        bare(self) == bare(other)
    }

    /// Shifted into another surface's coordinates.
    pub(crate) fn shifted(self, dx: Px, dy: Px) -> GlassPaint {
        GlassPaint {
            spot_center: Point { x: self.spot_center.x + dx, y: self.spot_center.y + dy },
            ..self
        }
    }

    /// How far outside the pane the material reads, in the same units
    /// as its own numbers — a SUPERSET, which is what a damage rect
    /// always wants. The lens pulls from `refraction_amount` away and
    /// the fringe spreads that; the blur reaches about four sigma, and
    /// never less than the pyramid's own floor.
    pub fn reach(&self) -> Px {
        let fringe = self.refraction_amount.abs() * (1.0 + self.chromatic.max(0.0));
        self.blur.max(3.0) * 4.0 + fringe
    }
}

/// VISUAL properties of a scene node — paint only, by construction: no
/// field here changes measure (the "hover does not touch layout" LAW,
/// guaranteed by the type). In Dom mode this becomes the element's CSS;
/// in Gpu, draw commands — the semantics never die before the backend
/// gets to choose.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct VisualProps {
    pub background: Option<Color>,
    /// How the background meets what is already painted under it —
    /// see [`BackgroundBlend`]. `None` is [`BackgroundBlend::Over`]. It
    /// is the box's own word and is NOT inherited: a hover veil inside a
    /// panel that replaces would otherwise replace the panel.
    pub blend: Option<BackgroundBlend>,
    /// A ramp painted OVER the flat background and under the child —
    /// the two compose (`.background_color(base).background_gradient(…)`).
    pub gradient: Option<Gradient>,
    /// The liquid-glass material behind the box: it reads what is
    /// already painted, blurs it, bends it at the rim and lays a tint
    /// over the result. Paint only, like everything here — a pane
    /// measures exactly like the box it dresses.
    pub glass: Option<Glass>,
    /// Inherited downward: the text below paints with the current foreground.
    pub foreground: Option<Color>,
    /// `.foreground_gradient(…)` — the text below paints with this ramp,
    /// laid across this box, as `SwiftUI`'s `.foregroundStyle(gradient)`.
    /// A foreground color set further in wins, as in `SwiftUI`.
    pub foreground_gradient: Option<Gradient>,
    pub border: Option<(Color, Px)>,
    /// How the border's line is drawn — `None` is the solid ring.
    pub border_style: Option<crate::shapes::BorderStyle>,
    /// Bands painted over the background and the ramp, under the child.
    pub stripes: Option<crate::shapes::Stripes>,
    pub corner_radius: Option<Corners>,
    /// Alternate background under hover/pressed of the ancestor
    /// `Interactive` — in Dom, `:hover`/`:active`. (Generalizing the
    /// state to the whole `VisualProps` waits for the theme port.)
    pub background_hovered: Option<Color>,
    pub background_pressed: Option<Color>,
    /// The same two states for the INK the text below inherits — a
    /// faint glyph that brightens under the pointer. Paint only, like
    /// its background twins: the measure never hears about it.
    pub foreground_hovered: Option<Color>,
    pub foreground_pressed: Option<Color>,
    /// Inherited font patch — the EXCEPTION to the "props is paint only"
    /// rule: font changes measure, so it goes down the `LayoutEnv`
    /// already at measure time (hover state is still forbidden to touch
    /// it).
    pub font: FontPatch,
    /// Inherited line height, the same exception as `font`: it sets the
    /// box a paragraph measures, so it travels at measure time. `None`
    /// keeps the face's own box (`ascent + descent`); a value steps the
    /// lines by it and centres the glyphs in the taller box — the CSS
    /// half-leading.
    pub line_height: Option<Px>,
    /// `.line_limit(…)` — the most lines the text below shows, inherited
    /// and measured like `line_height`. `Some(0)` lifts a limit set
    /// further out; `None` inherits.
    pub line_limit: Option<u8>,
    /// Where each WRAPPED line sits inside the box the text was given.
    /// Inherited beside the font; `None` is leading, which is where every
    /// line has always been placed.
    pub text_align: Option<motor::views::TextAlignment>,
    /// Which way the subtree reads — what an `.environment(…)` that
    /// turned the direction becomes, so the layout, which never sees
    /// the environment, reads the island from its own side. Placement
    /// only, like `text_align`: a direction changes no measure.
    pub direction: Option<LayoutDirection>,
    /// `.flips_for_right_to_left_layout_direction(…)` — do the pictures
    /// below mirror in a right-to-left scene? `Some(false)` turns an
    /// ancestor's flip off again; `None` inherits.
    pub flips: Option<bool>,
    /// A soft halo behind the view: `(radius, color)`. The falloff is
    /// quadratic; the halo paints OUTSIDE the shape and follows the
    /// corner radius — including the notch behind a rounded corner,
    /// which belongs to the shadow, not to the backdrop.
    pub shadow: Option<(Px, Color)>,
    /// `.shadow_offset(x, y)` — where the halo sits from the box: SwiftUI's
    /// `.shadow(…, x:, y:)`, CSS's offset. `None` is under the box.
    pub shadow_offset: Option<(Px, Px)>,
    /// `.offset(x, y)` — the box and everything in it drawn this far from
    /// where the layout put it, as SwiftUI's `.offset`: paint and pointer
    /// move, the layout around it never hears of it.
    pub offset: Option<(Px, Px)>,
    /// `.rotation_effect(…)` — the box and everything in it drawn turned
    /// this many degrees, clockwise, about this point of the box, as
    /// `SwiftUI`'s `.rotationEffect`: paint only, the layout never hears of
    /// it. The pixel pipelines turn the subtree's picture as one sprite.
    pub rotation: Option<(f64, UnitPoint)>,
    /// `.clipped()` — the subtree cannot paint outside this box, and
    /// the cut FOLLOWS `.corner_radius(…)` when there is one. Paint
    /// only, like everything here: the measure never hears about it.
    pub clip: bool,
    /// `.opacity(…)` — everything the subtree paints fades by this
    /// factor, `0..1`. Paint only, like the rest: a box at zero still
    /// measures, still lays out and still clicks.
    ///
    /// In the pixel pipelines the fade lands on each COMMAND, not on a
    /// layer: two children of one faded box that overlap show through
    /// each other. That is the price of a compositor with no offscreen
    /// pass, and it is invisible in the case the modifier exists for —
    /// a crossfade between two glyphs that share a slot.
    pub opacity: Option<f64>,
    /// Foreground blur in logical pixels. A compositing boundary: styles never fold across it.
    pub blur: Option<Px>,
    /// `.grayscale(…)`, `.saturation(…)`, `.contrast(…)`,
    /// `.hue_rotation(…)`, `.color_invert()` — the colors of everything
    /// the box and its subtree paint go through these, in order. Nothing
    /// set further out folds in: a ground laid around a filtered view
    /// keeps its color, as in `SwiftUI`.
    pub filters: crate::color_filter::ColorFilters,
    /// The same fade under hover and pressed, so a mark can appear
    /// under the pointer without the scene changing what it CONTAINS
    /// (the LAW: hover swaps paint, never content).
    pub opacity_hovered: Option<f64>,
    pub opacity_pressed: Option<f64>,
    /// `.hidden()` — the box keeps its place and shows no pixel: no
    /// command of its subtree reaches the list, not even for a reader
    /// that keeps the unseen (hidden is by design, not by the glass),
    /// and no hit inside it exists. Paint only, like the rest: the box
    /// measures and lays out exactly as it would.
    pub hidden: bool,
    /// `.group_hovered()` — this box's hover and pressed paint follows
    /// the nearest `.hover_group()` above it, not the interactive
    /// target it belongs to.
    pub from_group: bool,
    /// `.allows_hit_testing(false)` — the subtree takes no pointer: no
    /// hit, tooltip, menu, drag or drop region inside it exists, so a
    /// press or a hover reaches what is painted beneath. Paint, focus and
    /// layout are untouched — a decoration drawn over a control (plants
    /// over a room, a glow over a chart) stops being a wall.
    pub passive: bool,
    /// `.sticky(top)` — CSS `position: sticky; top`. Placement only, like
    /// `text_align`: the box measures and takes its slot as it would, and
    /// the placement moves it down to the line `top` below its nearest
    /// vertical region's top edge once the region has carried the slot
    /// above that line — never past the bottom of its containing block,
    /// the box of the stack, grid or pile that lays it out.
    pub sticky: Option<Px>,
}

impl VisualProps {
    /// Does this box paint another colour under the pointer? Only such a
    /// box makes a change of hover a change of picture.
    pub(crate) fn paints_pointer_state(&self) -> bool {
        self.background_hovered.is_some()
            || self.background_pressed.is_some()
            || self.foreground_hovered.is_some()
            || self.foreground_pressed.is_some()
    }

    /// Merge of modifiers stacked on the same view: what is already set
    /// (CLOSEST to the view) wins; the outer one only fills what is
    /// missing.
    pub fn or(self, outer: VisualProps) -> VisualProps {
        VisualProps {
            background: self.background.or(outer.background),
            blend: self.blend.or(outer.blend),
            gradient: self.gradient.or(outer.gradient),
            // knob by knob, so a chain of `.backdrop_*()` builds ONE
            // material instead of the innermost one winning whole
            glass: match (self.glass, outer.glass) {
                (Some(inner), Some(outer)) => Some(inner.or(outer)),
                (inner, outer) => inner.or(outer),
            },
            clip: self.clip || outer.clip,
            foreground: self.foreground.or(outer.foreground),
            // the ink nearer the view wins: a color set inside drops a
            // ramp set outside
            foreground_gradient: if self.foreground.is_some() {
                self.foreground_gradient
            } else {
                self.foreground_gradient.or(outer.foreground_gradient)
            },
            border: self.border.or(outer.border),
            border_style: self.border_style.or(outer.border_style),
            stripes: self.stripes.or(outer.stripes),
            corner_radius: self.corner_radius.or(outer.corner_radius),
            background_hovered: self.background_hovered.or(outer.background_hovered),
            background_pressed: self.background_pressed.or(outer.background_pressed),
            foreground_hovered: self.foreground_hovered.or(outer.foreground_hovered),
            foreground_pressed: self.foreground_pressed.or(outer.foreground_pressed),
            font: self.font.or(outer.font),
            line_height: self.line_height.or(outer.line_height),
            line_limit: self.line_limit.or(outer.line_limit),
            text_align: self.text_align.or(outer.text_align),
            direction: self.direction.or(outer.direction),
            flips: self.flips.or(outer.flips),
            shadow: self.shadow.or(outer.shadow),
            shadow_offset: self.shadow_offset.or(outer.shadow_offset),
            // two offsets add up, as SwiftUI's do: `.offset(x: 1).offset(x: 2)`
            // is three
            offset: match (self.offset, outer.offset) {
                (Some((x, y)), Some((outer_x, outer_y))) => Some((x + outer_x, y + outer_y)),
                (inner, outer) => inner.or(outer),
            },
            // two turns about one point add up; the inner one names it
            rotation: match (self.rotation, outer.rotation) {
                (Some((degrees, anchor)), Some((outer_degrees, _))) => Some((degrees + outer_degrees, anchor)),
                (inner, outer) => inner.or(outer),
            },
            opacity: self.opacity.or(outer.opacity),
            blur: self.blur.or(outer.blur),
            // the inner ones first; a chain too long for one stays nested
            filters: self.filters.then(outer.filters).unwrap_or(self.filters),
            opacity_hovered: self.opacity_hovered.or(outer.opacity_hovered),
            opacity_pressed: self.opacity_pressed.or(outer.opacity_pressed),
            hidden: self.hidden || outer.hidden,
            from_group: self.from_group || outer.from_group,
            passive: self.passive || outer.passive,
            sticky: self.sticky.or(outer.sticky),
        }
    }

    /// One record of these props, shared: the one the last styled nodes
    /// were given when the look is the same. The rows of a list wear a
    /// few looks a thousand times over, and a thousand cells in one ink
    /// hold one record of it.
    pub(crate) fn shared(self) -> Rc<VisualProps> {
        LOOKS.with(|looks| {
            let mut looks = looks.borrow_mut();
            if let Some(held) = looks.find(&self) {
                return held;
            }
            let look = Rc::new(self);
            looks.keep(&look);
            look
        })
    }

    /// The record of `outer` merged under the props a node holds ([`or`]:
    /// what the node holds wins), shared like [`shared`], in the node's
    /// own field. A chain of modifiers on one view makes its record ONCE:
    /// the step a chain made a moment ago, worn by nothing else yet,
    /// becomes the next step in place — a look nobody repeats costs what
    /// a box cost.
    ///
    /// [`or`]: VisualProps::or
    /// [`shared`]: VisualProps::shared
    pub(crate) fn restyle(held: &mut Rc<VisualProps>, outer: VisualProps) {
        let merged = (**held).or(outer);
        LOOKS.with(|looks| {
            let mut looks = looks.borrow_mut();
            if let Some(look) = looks.find(&merged) {
                *held = look;
                return;
            }
            let newest = looks.newest;
            if looks.held[newest].as_ref().is_some_and(|look| Rc::ptr_eq(look, held))
                && Rc::strong_count(held) == 2
            {
                looks.held[newest] = None;
                if let Some(props) = Rc::get_mut(held) {
                    *props = merged;
                    looks.held[newest] = Some(Rc::clone(held));
                    return;
                }
            }
            let look = Rc::new(merged);
            looks.keep(&look);
            *held = look;
        })
    }
}

/// How many looks the styled nodes share from: the few a row wears.
const LOOKS_HELD: usize = 4;

/// The looks the last styled nodes were given, newest at `newest`.
#[derive(Default)]
struct Looks {
    held: [Option<Rc<VisualProps>>; LOOKS_HELD],
    newest: usize,
}

impl Looks {
    fn find(&self, props: &VisualProps) -> Option<Rc<VisualProps>> {
        self.held.iter().flatten().find(|look| ***look == *props).cloned()
    }

    fn keep(&mut self, look: &Rc<VisualProps>) {
        self.newest = (self.newest + 1) % LOOKS_HELD;
        self.held[self.newest] = Some(Rc::clone(look));
    }
}

thread_local! {
    static LOOKS: std::cell::RefCell<Looks> = std::cell::RefCell::new(Looks::default());
}

/// Interaction state of a frame — resolved BEFORE layout and stamped into
/// the expansion (the LAW: hover swaps paint, never measure). The
/// `Runtime` owns it; it lives here because it is scene vocabulary
/// (paths + point).
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Interaction {
    pub pointer: Option<Point>,
    pub hovered: Option<String>,
    pub pressed: Option<String>,
    /// The split whose divider is being dragged — moves route to its
    /// retained position writer instead of hover until the release.
    pub split_drag: Option<String>,
    /// The scrollbar thumb being dragged: the region's path, whether it
    /// is the horizontal one, and WHERE inside the thumb the press
    /// landed — without that offset the thumb jumps to the pointer on
    /// the first move.
    pub thumb_drag: Option<ThumbDrag>,
    /// The app's box that owns the pointer: a press inside it keeps
    /// every move until the release, even outside the frame (dragging
    /// a selection out of the box and back is one gesture).
    pub element_grab: Option<String>,
    /// The app's box that took the press of a button past the primary
    /// one, and which button: it hears every move until that button
    /// lifts.
    pub button_grab: Option<(String, crate::custom::PointerButton)>,
    /// The field whose selection is being swept: the press dropped the
    /// anchor, every move until the release carries the caret away
    /// from it, and the release changes nothing.
    pub field_drag: Option<String>,
    /// The tooltip the runtime decided to SHOW — resolved before
    /// layout like everything here (the delay is the shell's clock,
    /// never the scene's). The placement turns it into an overlay.
    pub tooltip: Option<(Arc<str>, Side, Rect)>,
    /// The open context menu — the runtime's, resolved before layout.
    pub menu: Option<MenuOpen>,
    /// The live drag — the runtime's, resolved before layout.
    pub drag: Option<DragLive>,
    /// The regions a scroll gesture is moving — the wheel's latch, one
    /// per axis at most. A region whose thumb only shows mid-gesture
    /// ([`ScrollIndicators::Hidden`]) shows it while it is named here.
    pub scrolling: Vec<String>,
}

/// A scrollbar thumb under the pointer, mid-drag.
#[derive(Clone, Debug, PartialEq)]
pub struct ThumbDrag {
    pub path: String,
    pub horizontal: bool,
    /// Distance from the thumb's left (or top) edge to the press — a
    /// physical measure, whichever way the region reads.
    pub grab: Px,
}

/// Where an image's pixels land against the device's pixel grid.
///
/// A browser does both: an image in the flow is snapped to whole pixels,
/// and a transformed one is sampled where the transform puts it, which is
/// how a slow drift glides instead of stepping. The default is the snap:
/// an icon or a photo half a pixel off the grid stays crisp.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ImagePlacement {
    /// The origin is rounded once to the nearest device pixel and the
    /// pixels are pasted one for one — the same bytes on every backend.
    #[default]
    Pixel,
    /// The origin stays where it is, between pixels when it falls there.
    /// Each device pixel takes its share of the four the picture puts
    /// under it, weighed in PREMULTIPLIED colour (a transparent texel adds
    /// no colour, so a soft edge never darkens), and the box grows by the
    /// one pixel the fraction spills into. A whole-pixel origin paints the
    /// very bytes [`ImagePlacement::Pixel`] does.
    ///
    /// The CPU raster and the Metal tier place by the fraction. A GPU tier
    /// that cannot (`AtlasGround::subpixel` is `false`) snaps, as before.
    Subpixel,
}

/// A flat affine map: the point `(x, y)` lands at
/// `(a·x + c·y + e, b·x + d·y + f)` — the six numbers CSS's `matrix()` and
/// Core Graphics name the same way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Affine {
    pub const IDENTITY: Affine = Affine {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub const fn translation(dx: Px, dy: Px) -> Affine {
        Affine {
            e: dx,
            f: dy,
            ..Affine::IDENTITY
        }
    }

    pub const fn scale(factor: f64) -> Affine {
        Affine {
            a: factor,
            d: factor,
            ..Affine::IDENTITY
        }
    }

    /// `inner` first, then `self`.
    pub fn then(&self, inner: &Affine) -> Affine {
        Affine {
            a: self.a * inner.a + self.c * inner.b,
            b: self.b * inner.a + self.d * inner.b,
            c: self.a * inner.c + self.c * inner.d,
            d: self.b * inner.c + self.d * inner.d,
            e: self.a * inner.e + self.c * inner.f + self.e,
            f: self.b * inner.e + self.d * inner.f + self.f,
        }
    }

    pub fn apply(&self, point: Point) -> Point {
        Point {
            x: self.a * point.x + self.c * point.y + self.e,
            y: self.b * point.x + self.d * point.y + self.f,
        }
    }

    pub fn determinant(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    /// The map back, unless the map flattens the plane onto a line.
    pub fn inverse(&self) -> Option<Affine> {
        let det = self.determinant();
        if det.abs() < 1e-12 || !det.is_finite() {
            return None;
        }
        Some(Affine {
            a: self.d / det,
            b: -self.b / det,
            c: -self.c / det,
            d: self.a / det,
            e: (self.c * self.f - self.d * self.e) / det,
            f: (self.b * self.e - self.a * self.f) / det,
        })
    }

    /// Does it only move? Then a picture keeps every pixel it has.
    pub fn is_translation(&self) -> bool {
        self.a == 1.0 && self.b == 0.0 && self.c == 0.0 && self.d == 1.0
    }

    /// Where the four corners of `rect` land, clockwise from its top left.
    pub fn corners(&self, rect: Rect) -> [Point; 4] {
        let (x0, y0) = (rect.origin.x, rect.origin.y);
        let (x1, y1) = (x0 + rect.size.width, y0 + rect.size.height);
        [
            self.apply(Point { x: x0, y: y0 }),
            self.apply(Point { x: x1, y: y0 }),
            self.apply(Point { x: x1, y: y1 }),
            self.apply(Point { x: x0, y: y1 }),
        ]
    }

    /// The upright box that holds `rect` once it is mapped.
    pub fn bounds(&self, rect: Rect) -> Rect {
        let corners = self.corners(rect);
        let mut low = corners[0];
        let mut high = corners[0];
        for corner in &corners[1..] {
            low.x = low.x.min(corner.x);
            low.y = low.y.min(corner.y);
            high.x = high.x.max(corner.x);
            high.y = high.y.max(corner.y);
        }
        Rect {
            origin: low,
            size: Size {
                width: high.x - low.x,
                height: high.y - low.y,
            },
        }
    }

    pub fn is_finite(&self) -> bool {
        [self.a, self.b, self.c, self.d, self.e, self.f]
            .iter()
            .all(|value| value.is_finite())
    }
}

/// How a view's background meets what is already painted under it —
/// `.background_blend(…)`.
///
/// ```ignore
/// sidebar.background_color(veil).background_blend(BackgroundBlend::Replace)
/// ```
///
/// A window that stands on a blur is where the difference shows. With
/// the default, a veil at 50 % inside a veil at 50 % over a canvas at
/// 60 % is 90 % solid, and the blur is gone two panels in. With
/// `Replace` each of the three is exactly what it names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BackgroundBlend {
    /// The background lies ON TOP of what is under it: source-over, the
    /// rule every paint follows. Alphas add up with depth, and a pane of
    /// glass blurs the pane beneath it again.
    #[default]
    Over,
    /// The background takes the PLACE of what is under it. The shape is
    /// first returned to the ground of the surface — the canvas in an
    /// opaque window, what is behind the window in one that is not — and
    /// the background is painted on the ground alone, at any depth. A
    /// halo the same view casts stays outside the shape, where a halo
    /// belongs, instead of darkening a translucent box from inside.
    Replace,
}

/// A draw command — the output of the placement pass, in paint order
/// (whoever comes later paints on top; `Layered` counts on that).
/// It is the rasterizer's interface and, later on, any backend's.
/// Equality is "paints alike" — see the `PartialEq` impl.
#[derive(Clone, Debug)]
pub enum DrawCommand {
    /// `corner_radius: Corners::ZERO` = plain rectangle (the usual
    /// straight path). Four numbers, so a band of a bigger figure can
    /// round only the corners that end it.
    FillRect { rect: Rect, color: Color, corner_radius: Corners },
    /// Returns the shape a `FillRect` covers to the GROUND of the surface:
    /// everything painted there so far is taken away, by `opacity`. The
    /// ground is whatever is behind the scene — the canvas on an opaque
    /// surface, what is behind the window on one the system composites
    /// by its own alpha. It is how a background replaces what is under
    /// it instead of adding to it ([`BackgroundBlend::Replace`]): the
    /// paint that follows lands on the ground alone, at any depth.
    ///
    /// It carries no colour of its own, so a fade scales its `opacity`:
    /// a view at zero takes nothing away.
    Knockout { rect: Rect, corner_radius: Corners, opacity: f64 },
    /// A two-stop ramp inside the rounded rect — the same shape a
    /// `FillRect` covers, with the color resolved per pixel.
    Gradient { rect: Rect, paint: GradientPaint, corner_radius: Corners },
    /// The liquid-glass pane: it READS the pixels the commands before
    /// it left behind, blurs them, bends them through the rounded lens
    /// and lays the tint over the result. The only command that reads
    /// what it paints on, which is why it must keep its place in paint
    /// order — a pane moved earlier shows a scene that did not exist
    /// yet.
    ///
    /// With a `slab` it is several panes fused into one piece: `rect` is
    /// the box around them and the outline is the slab's.
    Backdrop { rect: Rect, glass: GlassPaint, corner_radius: Corners, slab: Option<Rc<crate::glass::slab::GlassSlab>> },
    /// A soft halo OUTSIDE the rounded rect: alpha falls off
    /// quadratically from the edge over `radius` px. `corner_radius`
    /// makes the halo follow the corners — including the little notch
    /// BEHIND a rounded corner, which belongs to the shadow, not to the
    /// backdrop.
    Shadow { rect: Rect, radius: Px, color: Color, corner_radius: Corners },
    /// A border painted INWARD from the edge, `width` logical px —
    /// it follows `corner_radius` around the corners (an anti-aliased
    /// ring; `0.0` = the four straight bars).
    StrokeRect { rect: Rect, color: Color, width: Px, corner_radius: Corners },
    /// One already-wrapped line of text. `origin` is the TOP-left of the
    /// line box (the engine converts to baseline internally); `font` is
    /// the effective inherited font. The painted span is
    /// `content[range.0..range.1]` — a SLICE of the node's whole content
    /// (the `Rc` clones cheap; no String is born per line on the hot
    /// path).
    TextLine {
        origin: Point,
        content: Arc<str>,
        range: (usize, usize),
        color: Color,
        font: FontSpec,
    },
    /// One line of text TURNED a quarter, a half or three quarters —
    /// the label on a chart's vertical axis. The engine shapes and
    /// rasterizes it upright, through the caches every line shares, and
    /// the raster turns afterwards: a quarter turn moves each pixel to
    /// another pixel, so nothing is resampled.
    ///
    /// `pivot` is where the line STARTS ON ITS BASELINE — the one point
    /// an upright line and its turned twin share. The baseline snaps to
    /// a whole pixel there, once, the way an upright line's does, and
    /// the line reads away from it in the turn's direction: down for a
    /// quarter, left for a half, up for three quarters.
    TurnedText {
        pivot: Point,
        content: Arc<str>,
        range: (usize, usize),
        color: Color,
        font: FontSpec,
        turn: crate::angle::QuarterTurn,
    },
    /// One image. `rect` is the destination in logical px — the backend
    /// asks the frame's [`ImageEngine`] for pixels at the rect's
    /// PHYSICAL size, so every pipeline composites the same bytes. The
    /// command carries identity, never pixels (equality is the source
    /// key — cheap for the damage diff). `placement` says where those
    /// pixels land against the device grid.
    Image { rect: Rect, source: ImageSource, placement: ImagePlacement },
    /// From here to the paired [`DrawCommand::PopClip`], every draw is
    /// cut to this box — the rect INTERSECTS whatever clip is already
    /// open (each consumer keeps that stack), and `corner_radius` bends
    /// the cut around the corners (`0.0` = the straight rectangle this
    /// command was born as). The rect arrives in the pushing node's OWN
    /// coordinates: a curve has no corner left after somebody else's
    /// intersection, so the composition lives where the stacks live.
    PushClip { rect: Rect, corner_radius: Corners },
    PopClip,
    /// One picture under an affine map and a group opacity: a layer a
    /// compositor turns, scales and fades without painting it again.
    /// `rect` is the picture's box in its OWN coordinates and `transform`
    /// lays those coordinates onto the scene. The backend asks the frame's
    /// [`ImageEngine`] for pixels at the rect's PHYSICAL size, as for an
    /// image, and samples them where the map puts each device pixel's
    /// centre: four texels, weighed in premultiplied colour, and nothing
    /// past the picture's edge — so a turned edge fades over one texel
    /// instead of stepping.
    Sprite {
        rect: Rect,
        source: ImageSource,
        transform: Affine,
        opacity: f64,
    },
}

/// Two commands are equal when they paint alike. Every kind compares
/// field by field, except a line of text: it compares the span it paints,
/// not the content it slices that span from. A keystroke gives the whole
/// note a new string, and the lines it did not touch still paint the same
/// pixels — so the diffs that keep a frame (the presenters' skip, the
/// retained surface, a patch) see one changed line, not the screen. It is
/// cheaper too: a line compares its own bytes, never the note's.
impl PartialEq for DrawCommand {
    fn eq(&self, other: &DrawCommand) -> bool {
        use DrawCommand::*;
        // exhaustive over `self`: a new kind of command must say what its
        // equality is
        match self {
            FillRect { rect, color, corner_radius } => matches!(other,
                FillRect { rect: r, color: c, corner_radius: k } if rect == r && color == c && corner_radius == k),
            Knockout { rect, corner_radius, opacity } => matches!(other,
                Knockout { rect: r, corner_radius: k, opacity: o }
                    if rect == r && corner_radius == k && opacity == o),
            Gradient { rect, paint, corner_radius } => matches!(other,
                Gradient { rect: r, paint: p, corner_radius: k } if rect == r && paint == p && corner_radius == k),
            Backdrop { rect, glass, corner_radius, slab } => matches!(other,
                Backdrop { rect: r, glass: g, corner_radius: k, slab: s }
                    if rect == r && glass == g && corner_radius == k && slab == s),
            Shadow { rect, radius, color, corner_radius } => matches!(other,
                Shadow { rect: r, radius: d, color: c, corner_radius: k }
                    if rect == r && radius == d && color == c && corner_radius == k),
            StrokeRect { rect, color, width, corner_radius } => matches!(other,
                StrokeRect { rect: r, color: c, width: w, corner_radius: k }
                    if rect == r && color == c && width == w && corner_radius == k),
            TextLine { origin, content, range, color, font } => matches!(other,
                TextLine { origin: o, content: t, range: g, color: c, font: f }
                    if origin == o && color == c && font == f
                        && ((Arc::ptr_eq(content, t) && range == g)
                            || content[range.0..range.1] == t[g.0..g.1])),
            TurnedText { pivot, content, range, color, font, turn } => matches!(other,
                TurnedText { pivot: o, content: t, range: g, color: c, font: f, turn: q }
                    if pivot == o && color == c && font == f && turn == q
                        && ((Arc::ptr_eq(content, t) && range == g)
                            || content[range.0..range.1] == t[g.0..g.1])),
            Image { rect, source, placement } => matches!(other,
                Image { rect: r, source: s, placement: p } if rect == r && source == s && placement == p),
            PushClip { rect, corner_radius } => matches!(other,
                PushClip { rect: r, corner_radius: k } if rect == r && corner_radius == k),
            PopClip => matches!(other, PopClip),
            Sprite {
                rect,
                source,
                transform,
                opacity,
            } => matches!(other,
                Sprite { rect: r, source: s, transform: t, opacity: o }
                    if rect == r && source == s && transform == t && opacity == o),
        }
    }
}

/// Can a subtree be LEFT UNPLACED while it sits far off the glass?
///
/// A placement does more than draw: it records the regions a wheel finds,
/// the fields a key reaches, the frames a probe reads; it keeps a flight
/// alive; it calls an app's `paint`, which the app may read as "this frame
/// happened". A subtree is QUIET when it holds none of that — text, fills,
/// images, stacks and frames, targets and tooltips (which exist only where
/// they are visible anyway) — so that leaving it unplaced changes nothing
/// but the work. The rows of a long list are quiet, and only ten of two
/// hundred are on the glass.
///
/// The answer is a property of a TREE, so it is kept where a tree has a
/// memory: in a [`LayoutNode::Boundary`] and in the slot of a retained one.
/// A retained boundary inside the tree can re-run on its own, so a tree that
/// holds any answers "as long as they all are", and they are asked each time.
#[derive(Clone, Debug)]
pub enum Quiet {
    No,
    Yes,
    While(Rc<[Rc<crate::reconciler::Slot>]>),
}

impl Quiet {
    /// Is the subtree quiet NOW?
    pub(crate) fn holds(&self) -> bool {
        match self {
            Quiet::No => false,
            Quiet::Yes => true,
            Quiet::While(slots) => slots.iter().all(|slot| slot.quiet_now()),
        }
    }

    /// The answer for a run of sibling trees.
    pub(crate) fn of_all(nodes: &[LayoutNode]) -> Quiet {
        let mut held = Vec::new();
        if nodes.iter().all(|node| node.collect_quiet(&mut held)) {
            if held.is_empty() { Quiet::Yes } else { Quiet::While(held.into()) }
        } else {
            Quiet::No
        }
    }
}

impl LayoutNode {
    /// Walks the tree once: `false` = something under here is more than
    /// paint. The retained boundaries met on the way are collected — their
    /// own trees are asked through their slots, each time.
    fn collect_quiet(&self, held: &mut Vec<Rc<crate::reconciler::Slot>>) -> bool {
        // Keyboard navigation must retain controls beyond the visible band.
        // Their draw commands can be culled, but their placement cannot.
        if self.carried_hints().and_then(ElementHints::control).is_some_and(|state| state.enabled) {
            return false;
        }
        match self {
            LayoutNode::Text { .. }
            | LayoutNode::Spacer
            | LayoutNode::Leaf { .. }
            | LayoutNode::Image { .. }
            | LayoutNode::Icon { .. }
            | LayoutNode::Fill
            | LayoutNode::Ellipse
            | LayoutNode::Rectangle
            | LayoutNode::BoundaryHint { .. } => true,
            LayoutNode::Stack { children, .. }
            | LayoutNode::Flow { children, .. }
            | LayoutNode::Grid { children, .. }
            | LayoutNode::Boundary { children, .. } => {
                children.iter().all(|child| child.collect_quiet(held))
            }
            // a modal pile draws the line no pointer crosses: not paint
            LayoutNode::Layered { modal, children, .. } => {
                !modal && children.iter().all(|child| child.collect_quiet(held))
            }
            LayoutNode::Overlay { layer, child, .. } => {
                layer.collect_quiet(held) && child.collect_quiet(held)
            }
            LayoutNode::Spanned { child, .. }
            | LayoutNode::Placed { child, .. }
            | LayoutNode::Accessible { child, .. }
            | LayoutNode::Sited { child, .. }
            | LayoutNode::Padding { child, .. }
            | LayoutNode::Frame { child, .. }
            | LayoutNode::MaxFrame { child, .. }
            | LayoutNode::FlexFrame { child, .. }
            | LayoutNode::MinFrame { child, .. }
            | LayoutNode::Hug { child, .. }
            | LayoutNode::Styled { child, .. }
            // a target, a tooltip, a menu, a drag and a drop exist only
            // where a pointer can reach them: off the glass they are
            // not recorded at all
            | LayoutNode::Interactive { child, .. }
            | LayoutNode::HoverGroup { child, .. }
            | LayoutNode::Tooltip { child, .. }
            | LayoutNode::ContextSource { child, .. }
            | LayoutNode::DragSource { child, .. }
            | LayoutNode::DropTarget { child, .. }
            | LayoutNode::Hinted { child, .. } => child.collect_quiet(held),
            LayoutNode::BoundaryRef { slot, .. } => {
                held.push(Rc::clone(slot));
                true
            }
            // a record, a region, a field, a flight, an app's paint, a
            // platform view, a layer of its own: a placement is owed
            _ => false,
        }
    }

    /// Is this CHILD OF A STACK quiet now? Only a node with a memory
    /// answers yes: a boundary, or a reference to a retained one. Anything
    /// else would be walked to find out, which is the work being saved.
    fn quiet_now(&self) -> bool {
        match self {
            LayoutNode::Boundary { children, quiet, .. } => {
                quiet.get_or_init(|| Quiet::of_all(children)).holds()
            }
            // a hinted reference answers as the wrapper it stands for
            // did: a hint is no memory, and the placement goes ahead
            LayoutNode::BoundaryRef { slot, hints, .. } => hints.is_empty() && slot.quiet_now(),
            _ => false,
        }
    }

    /// A quiet child left unplaced still answers WHERE it is: the frame of
    /// each boundary on its way down, through single children — the address
    /// a scroll-to reveals a row by is the row's own boundary.
    fn record_unplaced(&self, frame: Rect, env: &LayoutEnv<'_>, out: &mut Placement) {
        match self {
            LayoutNode::Boundary { path, children, .. } => {
                let real = match env.anim {
                    Some(scope) => Rect {
                        origin: Point {
                            x: frame.origin.x - scope.shift.0,
                            y: frame.origin.y - scope.shift.1,
                        },
                        size: frame.size,
                    },
                    None => frame,
                };
                out.frames.record(path, real);
                if let [only] = children.as_slice() {
                    only.record_unplaced(frame, env, out);
                }
            }
            LayoutNode::BoundaryRef { slot, .. } => slot.with_layout(|layout| {
                if let Some(node) = layout {
                    node.record_unplaced(frame, env, out);
                }
            }),
            _ => {}
        }
    }
}

/// The draw list of one frame.
impl DrawCommand {
    /// Can this command put ink inside `clip`? A SUPERSET test, free of
    /// the text engine — the reach each raster already trusts when it asks
    /// whether a command touches a damaged rectangle: a stroke reaches half
    /// its width out, a shadow its radius, and a line of text runs from its
    /// origin to the right without end and three sizes down. A clip pair
    /// always answers yes: it is structure, not ink.
    pub(crate) fn may_reach(&self, clip: Rect) -> bool {
        let (x0, y0) = (clip.origin.x, clip.origin.y);
        let (x1, y1) = (x0 + clip.size.width, y0 + clip.size.height);
        let hits = |bx0: Px, by0: Px, bx1: Px, by1: Px| bx0 < x1 && bx1 > x0 && by0 < y1 && by1 > y0;
        let around = |rect: &Rect, reach: Px| {
            hits(
                rect.origin.x - reach,
                rect.origin.y - reach,
                rect.origin.x + rect.size.width + reach,
                rect.origin.y + rect.size.height + reach,
            )
        };
        match self {
            DrawCommand::FillRect { rect, .. }
            | DrawCommand::Knockout { rect, .. }
            | DrawCommand::Gradient { rect, .. }
            | DrawCommand::Backdrop { rect, .. }
            | DrawCommand::Image { rect, .. } => around(rect, 0.0),
            DrawCommand::StrokeRect { rect, width, .. } => around(rect, (width / 2.0).max(1.0)),
            DrawCommand::Shadow { rect, radius, .. } => around(rect, radius.max(1.0)),
            DrawCommand::TextLine { origin, font, .. } => {
                hits(origin.x - 1.0, origin.y - 1.0, Px::INFINITY, origin.y + font.size * 3.0)
            }
            // the same reach, turned: without end the way the line reads,
            // three sizes either side of its baseline
            DrawCommand::TurnedText { pivot, font, turn, .. } => {
                let across = font.size * 3.0;
                match turn {
                    crate::angle::QuarterTurn::Clockwise => {
                        hits(pivot.x - across, pivot.y - 1.0, pivot.x + across, Px::INFINITY)
                    }
                    crate::angle::QuarterTurn::Half => {
                        hits(Px::NEG_INFINITY, pivot.y - across, pivot.x + 1.0, pivot.y + across)
                    }
                    crate::angle::QuarterTurn::Counterclockwise => {
                        hits(pivot.x - across, Px::NEG_INFINITY, pivot.x + across, pivot.y + 1.0)
                    }
                }
            }
            DrawCommand::Sprite {
                rect, transform, ..
            } => around(&transform.bounds(*rect), 1.0),
            DrawCommand::PushClip { .. } | DrawCommand::PopClip => true,
        }
    }

    /// The same command `by` further right and down — how a kept picture
    /// is replayed at a box's new place. `None` for a command whose paint
    /// was resolved against absolute geometry (a gradient, a glass pane):
    /// moving its box would not move its ramp.
    pub(crate) fn translated(&self, by: Point) -> Option<DrawCommand> {
        let moved = |rect: &Rect| Rect {
            origin: Point { x: rect.origin.x + by.x, y: rect.origin.y + by.y },
            size: rect.size,
        };
        Some(match self {
            DrawCommand::FillRect { rect, color, corner_radius } => DrawCommand::FillRect {
                rect: moved(rect),
                color: *color,
                corner_radius: *corner_radius,
            },
            DrawCommand::Knockout { rect, corner_radius, opacity } => DrawCommand::Knockout {
                rect: moved(rect),
                corner_radius: *corner_radius,
                opacity: *opacity,
            },
            DrawCommand::Shadow { rect, radius, color, corner_radius } => DrawCommand::Shadow {
                rect: moved(rect),
                radius: *radius,
                color: *color,
                corner_radius: *corner_radius,
            },
            DrawCommand::StrokeRect { rect, color, width, corner_radius } => {
                DrawCommand::StrokeRect {
                    rect: moved(rect),
                    color: *color,
                    width: *width,
                    corner_radius: *corner_radius,
                }
            }
            DrawCommand::TextLine { origin, content, range, color, font } => {
                DrawCommand::TextLine {
                    origin: Point { x: origin.x + by.x, y: origin.y + by.y },
                    content: Arc::clone(content),
                    range: *range,
                    color: *color,
                    font: *font,
                }
            }
            DrawCommand::TurnedText { pivot, content, range, color, font, turn } => {
                DrawCommand::TurnedText {
                    pivot: Point { x: pivot.x + by.x, y: pivot.y + by.y },
                    content: Arc::clone(content),
                    range: *range,
                    color: *color,
                    font: *font,
                    turn: *turn,
                }
            }
            DrawCommand::Image { rect, source, placement } => {
                DrawCommand::Image { rect: moved(rect), source: source.clone(), placement: *placement }
            }
            DrawCommand::PushClip { rect, corner_radius } => {
                DrawCommand::PushClip { rect: moved(rect), corner_radius: *corner_radius }
            }
            DrawCommand::PopClip => DrawCommand::PopClip,
            DrawCommand::Sprite {
                rect,
                source,
                transform,
                opacity,
            } => DrawCommand::Sprite {
                rect: *rect,
                source: source.clone(),
                transform: Affine::translation(by.x, by.y).then(transform),
                opacity: *opacity,
            },
            DrawCommand::Gradient { .. } | DrawCommand::Backdrop { .. } => return None,
        })
    }
}

/// A box's kept picture ([`crate::custom::CustomView::cached`]): everything
/// the paint was given, and the commands it answered, in the box's OWN
/// coordinates. `None` = this version paints something that cannot be moved,
/// so it is painted on every frame and never asked about again.
struct Picture {
    version: u64,
    size: Size,
    scale: Px,
    font: FontSpec,
    ink: Color,
    theme: u64,
    touch: bool,
    commands: Option<Rc<[DrawCommand]>>,
}

/// More kept pictures than this, and the store starts again: a box that left
/// the scene leaves its picture behind, and nothing else sweeps it.
const KEPT_PICTURES: usize = 512;

thread_local! {
    /// Kept pictures, by the box's identity path (a path carries its scene,
    /// so two windows on one thread never share an entry).
    static PICTURES: std::cell::RefCell<HashMap<String, Picture>> =
        std::cell::RefCell::new(HashMap::default());
}

thread_local! {
    /// Can the shell show a box's overlay on a layer of its own? Set by
    /// the runtime before each layout from the shell's word; off, a box
    /// paints its overlay inline and no island is placed for it.
    static OVERLAY_LAYERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn set_overlay_layers(on: bool) {
    OVERLAY_LAYERS.with(|flag| flag.set(on));
}

fn overlay_layers() -> bool {
    OVERLAY_LAYERS.with(|flag| flag.get())
}

thread_local! {
    /// Can the shell show a scrollbar's thumb on a layer of its own? Set by
    /// the runtime before each layout from the shell's word; off, every
    /// thumb paints in the scene.
    static THUMB_LAYERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn set_thumb_layers(on: bool) {
    THUMB_LAYERS.with(|flag| flag.set(on));
}

fn thumb_layers() -> bool {
    THUMB_LAYERS.with(|flag| flag.get())
}

/// The island path of a box's overlay: the box's own, with a last step.
fn overlay_path(path: &str) -> String {
    format!("{path}/overlay")
}

/// Diagnostics: how many kept pictures stand.
pub(crate) fn pictures_len() -> usize {
    PICTURES.with(|pictures| pictures.borrow().len())
}

/// Drops every kept picture — a newborn world starts with none.
pub(crate) fn forget_pictures() {
    PICTURES.with(|pictures| pictures.borrow_mut().clear());
}

#[derive(Clone, Default, Debug)]
pub struct DisplayList {
    commands: Vec<DrawCommand>,
}

/// A list from its commands, as they will paint — what a backend's
/// tests and tools build by hand.
impl From<Vec<DrawCommand>> for DisplayList {
    fn from(commands: Vec<DrawCommand>) -> DisplayList {
        DisplayList { commands }
    }
}

impl DisplayList {
    /// This list with what no pixel can show taken out — the rule the
    /// placement applies while it walks ([`Placement::draw`]), as a pure
    /// function of a finished list: a command that cannot reach the clip it
    /// stands under goes, and so does everything under an empty clip, the
    /// clip's own pair included. The paranoid check compares the two.
    /// [`Self::seen_only`] for the TAIL of a list under construction: the
    /// commands from `from` on, which stand under `clip`. What an app's box
    /// painted goes through here, because a painter writes to the list and
    /// not through the placement.
    pub(crate) fn cut_unseen_from(&mut self, from: usize, clip: Option<Rect>) {
        let Some(clip) = clip else { return };
        let mut clips: Vec<Rect> = vec![clip];
        let mut muted = 0u32;
        let mut kept = from;
        for index in from..self.commands.len() {
            let keep = match &self.commands[index] {
                DrawCommand::PushClip { rect, .. } => {
                    let rect = *rect;
                    let shown = !rect.is_empty();
                    if !shown {
                        muted += 1;
                    }
                    clips.push(rect);
                    shown && muted == 0
                }
                DrawCommand::PopClip => {
                    if clips.len() > 1 && clips.pop().is_some_and(|clip| clip.is_empty()) {
                        muted = muted.saturating_sub(1);
                        false
                    } else {
                        muted == 0
                    }
                }
                command => muted == 0 && clips.last().is_none_or(|clip| command.may_reach(*clip)),
            };
            if keep {
                self.commands.swap(kept, index);
                kept += 1;
            } else {
                crate::stats::note_unseen();
            }
        }
        self.commands.truncate(kept);
    }

    pub(crate) fn seen_only(&self) -> DisplayList {
        let mut kept = DisplayList::default();
        let mut clips: Vec<Rect> = Vec::new();
        let mut muted = 0u32;
        for command in &self.commands {
            match command {
                DrawCommand::PushClip { rect, .. } => {
                    if rect.is_empty() {
                        muted += 1;
                    } else if muted == 0 {
                        kept.commands.push(command.clone());
                    }
                    clips.push(*rect);
                }
                DrawCommand::PopClip => {
                    if clips.pop().is_some_and(|clip| clip.is_empty()) {
                        muted = muted.saturating_sub(1);
                    } else if muted == 0 {
                        kept.commands.push(command.clone());
                    }
                }
                command => {
                    let reaches = clips.last().is_none_or(|clip| command.may_reach(*clip));
                    if muted == 0 && reaches {
                        kept.commands.push(command.clone());
                    }
                }
            }
        }
        kept
    }

    pub(crate) fn push(&mut self, command: DrawCommand) {
        self.commands.push(command);
    }

    /// Takes out the commands at these indices, given in increasing order.
    fn remove_sorted(&mut self, indices: &[usize]) {
        let mut index = 0;
        let mut gone = indices.iter().peekable();
        self.commands.retain(|_| {
            let keep = gone.peek() != Some(&&index);
            if !keep {
                gone.next();
            }
            index += 1;
            keep
        });
    }

    pub(crate) fn extend(&mut self, other: DisplayList) {
        self.commands.extend(other.commands);
    }

    pub fn iter(&self) -> impl Iterator<Item = &DrawCommand> {
        self.commands.iter()
    }

    pub fn as_slice(&self) -> &[DrawCommand] {
        &self.commands
    }

    pub fn len(&self) -> usize {
        self.commands.len()
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// Fades everything pushed since `from` — what `.opacity(…)`
    /// leaves behind in the pixel pipelines. The multiply lands on the
    /// ALPHA of each command's own paint (an image takes a veil over
    /// its source), so a nested fade multiplies, exactly as a stack of
    /// layers would.
    pub(crate) fn fade_from(&mut self, from: usize, opacity: f64) {
        let scale = |alpha: u8| ((alpha as f64) * opacity).round().clamp(0.0, 255.0) as u8;
        let fade = |color: &mut Color| color.a = scale(color.a);
        for command in &mut self.commands[from..] {
            match command {
                DrawCommand::FillRect { color, .. }
                | DrawCommand::StrokeRect { color, .. }
                | DrawCommand::Shadow { color, .. }
                | DrawCommand::TextLine { color, .. }
                | DrawCommand::TurnedText { color, .. } => fade(color),
                // the pane fades whole: what it lands over is the scene it
                // samples, so a pane at opacity 0.4 is 0.4 of itself over
                // the scene. Fading its tint and lights alone left the
                // blurred scene at full strength, an empty box at 0
                DrawCommand::Backdrop { glass, .. } => glass.opacity *= opacity,
                // it has no colour to fade: what fades is how much of the
                // scene under it is taken away, so a view at zero leaves
                // that scene whole
                DrawCommand::Knockout { opacity: strength, .. } => *strength *= opacity,
                DrawCommand::Gradient { paint, .. } => match paint {
                    GradientPaint::Radial { inner, outer, .. } => {
                        fade(inner);
                        fade(outer);
                    }
                    GradientPaint::Linear { from, to, .. } => {
                        fade(from);
                        fade(to);
                    }
                },
                DrawCommand::Image { source, .. } => *source = source.faded(opacity),
                DrawCommand::Sprite {
                    opacity: strength, ..
                } => *strength *= opacity,
                DrawCommand::PushClip { .. } | DrawCommand::PopClip => {}
            }
        }
    }

    /// Turns everything painted since `from` with its box: `upright` is
    /// the box the commands were placed in, and they land in the box the
    /// turn makes of it, at the same top-left corner. A line becomes a
    /// [`DrawCommand::TurnedText`] standing on its own baseline (`ascent`
    /// answers where that is), a turned line turns again, a glyph turns
    /// its drawing; fills, edges, halos, clips and ramps turn their
    /// geometry. Any other picture keeps its pixels upright in its turned
    /// box — a photograph is not a mark.
    pub(crate) fn turn_from(
        &mut self,
        from: usize,
        upright: Rect,
        turn: crate::angle::QuarterTurn,
        ascent: impl Fn(&str, &FontSpec) -> Px,
    ) {
        use crate::angle::QuarterTurn;
        let (w, h) = (upright.size.width, upright.size.height);
        let o = upright.origin;
        let point = |p: Point| {
            let (x, y) = (p.x - o.x, p.y - o.y);
            let (x, y) = match turn {
                QuarterTurn::Clockwise => (h - y, x),
                QuarterTurn::Half => (w - x, h - y),
                QuarterTurn::Counterclockwise => (y, w - x),
            };
            Point { x: x + o.x, y: y + o.y }
        };
        let rect = |r: Rect| {
            let a = point(r.origin);
            let b = point(Point { x: r.origin.x + r.size.width, y: r.origin.y + r.size.height });
            Rect {
                origin: Point { x: a.x.min(b.x), y: a.y.min(b.y) },
                size: Size { width: (a.x - b.x).abs(), height: (a.y - b.y).abs() },
            }
        };
        // a corner goes where the turn takes it
        let corners = |c: Corners| match turn {
            QuarterTurn::Clockwise => Corners {
                top_left: c.bottom_left,
                top_right: c.top_left,
                bottom_right: c.top_right,
                bottom_left: c.bottom_right,
            },
            QuarterTurn::Half => Corners {
                top_left: c.bottom_right,
                top_right: c.bottom_left,
                bottom_right: c.top_left,
                bottom_left: c.top_right,
            },
            QuarterTurn::Counterclockwise => Corners {
                top_left: c.top_right,
                top_right: c.bottom_right,
                bottom_right: c.bottom_left,
                bottom_left: c.top_left,
            },
        };
        for command in &mut self.commands[from..] {
            *command = match std::mem::replace(command, DrawCommand::PopClip) {
                DrawCommand::FillRect { rect: r, color, corner_radius } => {
                    DrawCommand::FillRect { rect: rect(r), color, corner_radius: corners(corner_radius) }
                }
                DrawCommand::Knockout { rect: r, corner_radius, opacity } => DrawCommand::Knockout {
                    rect: rect(r),
                    corner_radius: corners(corner_radius),
                    opacity,
                },
                DrawCommand::StrokeRect { rect: r, color, width, corner_radius } => DrawCommand::StrokeRect {
                    rect: rect(r),
                    color,
                    width,
                    corner_radius: corners(corner_radius),
                },
                DrawCommand::Shadow { rect: r, radius, color, corner_radius } => DrawCommand::Shadow {
                    rect: rect(r),
                    radius,
                    color,
                    corner_radius: corners(corner_radius),
                },
                DrawCommand::Backdrop { rect: r, glass, corner_radius, slab } => DrawCommand::Backdrop {
                    rect: rect(r),
                    glass,
                    corner_radius: corners(corner_radius),
                    slab: slab.map(|slab| Rc::new(slab.mapped(rect, corners))),
                },
                DrawCommand::Gradient { rect: r, paint, corner_radius } => DrawCommand::Gradient {
                    rect: rect(r),
                    paint: match paint {
                        GradientPaint::Linear { start, end, from, to, stops } => {
                            GradientPaint::Linear { start: point(start), end: point(end), from, to, stops }
                        }
                        GradientPaint::Radial { center, start, end, aspect, inner, outer, stops } => {
                            GradientPaint::Radial { center: point(center), start, end, aspect, inner, outer, stops }
                        }
                    },
                    corner_radius: corners(corner_radius),
                },
                DrawCommand::TextLine { origin, content, range, color, font } => {
                    let rise = ascent(&content[range.0..range.1], &font);
                    DrawCommand::TurnedText {
                        pivot: point(Point { x: origin.x, y: origin.y + rise }),
                        content,
                        range,
                        color,
                        font,
                        turn,
                    }
                }
                DrawCommand::TurnedText { pivot, content, range, color, font, turn: inner } => {
                    let pivot = point(pivot);
                    match inner.then(turn) {
                        Some(turn) => DrawCommand::TurnedText { pivot, content, range, color, font, turn },
                        // two turns that make a whole stand the line up again
                        None => {
                            let rise = ascent(&content[range.0..range.1], &font);
                            DrawCommand::TextLine {
                                origin: Point { x: pivot.x, y: pivot.y - rise },
                                content,
                                range,
                                color,
                                font,
                            }
                        }
                    }
                }
                DrawCommand::Image { rect: r, source, placement } => DrawCommand::Image {
                    rect: rect(r),
                    placement,
                    source: match source {
                        crate::image_engine::ImageSource::Symbol { symbol, color, forced, turn: spun, .. } => {
                            crate::image_engine::ImageSource::symbol_turned(
                                symbol,
                                color,
                                forced,
                                crate::angle::Angle::radians(f64::from(spun) + turn.angle().as_radians()),
                            )
                        }
                        other => other,
                    },
                },
                DrawCommand::PushClip { rect: r, corner_radius } => {
                    DrawCommand::PushClip { rect: rect(r), corner_radius: corners(corner_radius) }
                }
                DrawCommand::PopClip => DrawCommand::PopClip,
                DrawCommand::Sprite {
                    rect: r,
                    source,
                    transform,
                    opacity,
                } => {
                    let zero = point(Point::ZERO);
                    let across = point(Point { x: 1.0, y: 0.0 });
                    let down = point(Point { x: 0.0, y: 1.0 });
                    let turned = Affine {
                        a: across.x - zero.x,
                        b: across.y - zero.y,
                        c: down.x - zero.x,
                        d: down.y - zero.y,
                        e: zero.x,
                        f: zero.y,
                    };
                    DrawCommand::Sprite {
                        rect: r,
                        source,
                        transform: turned.then(&transform),
                        opacity,
                    }
                }
            };
        }
    }

    /// A translated copy of `commands[range]` — what a second surface
    /// (a popover's child panel, a canvas island) re-presents in its
    /// own coordinates. Clip pairs inside an overlay slice are
    /// balanced by construction: the subtree closes what it opens.
    pub fn translated_slice(&self, range: (usize, usize), dx: Px, dy: Px) -> DisplayList {
        let shift_rect = |rect: Rect| Rect {
            origin: Point { x: rect.origin.x + dx, y: rect.origin.y + dy },
            size: rect.size,
        };
        let commands = self
            .commands
            .get(range.0..range.1)
            .unwrap_or_default()
            .iter()
            .cloned()
            .map(|command| match command {
                DrawCommand::FillRect { rect, color, corner_radius } => {
                    DrawCommand::FillRect { rect: shift_rect(rect), color, corner_radius }
                }
                DrawCommand::Knockout { rect, corner_radius, opacity } => {
                    DrawCommand::Knockout { rect: shift_rect(rect), corner_radius, opacity }
                }
                DrawCommand::StrokeRect { rect, color, width, corner_radius } => {
                    DrawCommand::StrokeRect { rect: shift_rect(rect), color, width, corner_radius }
                }
                DrawCommand::Backdrop { rect, glass, corner_radius, slab } => DrawCommand::Backdrop {
                    rect: shift_rect(rect),
                    glass: glass.shifted(dx, dy),
                    corner_radius,
                    slab: slab.map(|slab| Rc::new(slab.shifted(dx, dy))),
                },
                DrawCommand::Gradient { rect, paint, corner_radius } => DrawCommand::Gradient {
                    rect: shift_rect(rect),
                    paint: paint.shifted(dx, dy),
                    corner_radius,
                },
                DrawCommand::Shadow { rect, radius, color, corner_radius } => {
                    DrawCommand::Shadow { rect: shift_rect(rect), radius, color, corner_radius }
                }
                DrawCommand::TextLine { origin, content, range, color, font } => {
                    DrawCommand::TextLine {
                        origin: Point { x: origin.x + dx, y: origin.y + dy },
                        content,
                        range,
                        color,
                        font,
                    }
                }
                DrawCommand::TurnedText { pivot, content, range, color, font, turn } => {
                    DrawCommand::TurnedText {
                        pivot: Point { x: pivot.x + dx, y: pivot.y + dy },
                        content,
                        range,
                        color,
                        font,
                        turn,
                    }
                }
                DrawCommand::Image { rect, source, placement } => {
                    DrawCommand::Image { rect: shift_rect(rect), source, placement }
                }
                DrawCommand::PushClip { rect, corner_radius } => {
                    DrawCommand::PushClip { rect: shift_rect(rect), corner_radius }
                }
                DrawCommand::PopClip => DrawCommand::PopClip,
                DrawCommand::Sprite {
                    rect,
                    source,
                    transform,
                    opacity,
                } => DrawCommand::Sprite {
                    rect,
                    source,
                    transform: Affine::translation(dx, dy).then(&transform),
                    opacity,
                },
            })
            .collect();
        DisplayList { commands }
    }

    /// A copy without the commands of `slices` — how a presenter leaves
    /// a live box to the box's own surface. Each slice is a balanced
    /// `start..end` run (the box closes the clip it opens), so the
    /// remainder stays balanced too.
    pub fn without_slices(&self, slices: &[(usize, usize)]) -> DisplayList {
        let keep = |index: usize| {
            !slices
                .iter()
                .any(|(start, end)| index >= *start && index < *end)
        };
        DisplayList {
            commands: self
                .commands
                .iter()
                .enumerate()
                .filter(|(index, _)| keep(*index))
                .map(|(_, command)| command.clone())
                .collect(),
        }
    }

    /// The list with a picture spliced in at each host's mark — for a
    /// shell that OWNS its page pixels (the Linux shell) and paints
    /// them as one [`DrawCommand::Image`] where the host stood, so
    /// everything the scene painted after the mark stays above the
    /// page by list order, on every tier, and the clip open at the
    /// mark still cuts it (a page inside a scroll region is cut like
    /// anything else there). Marks come in any order; one past the end
    /// appends; the rect is the host's frame, in window coordinates.
    pub fn with_host_pixels(&self, pictures: &[(usize, Rect, ImageSource)]) -> DisplayList {
        let mut order: Vec<&(usize, Rect, ImageSource)> = pictures.iter().collect();
        order.sort_by_key(|(mark, _, _)| *mark);
        let mut next = order.into_iter().peekable();
        let mut commands = Vec::with_capacity(self.commands.len() + pictures.len());
        for (index, command) in self.commands.iter().enumerate() {
            while let Some((mark, rect, source)) = next.peek().copied() {
                if *mark > index {
                    break;
                }
                commands.push(DrawCommand::Image { rect: *rect, source: source.clone(), placement: ImagePlacement::Pixel });
                next.next();
            }
            commands.push(command.clone());
        }
        commands.extend(
            next.map(|(_, rect, source)| DrawCommand::Image {
                rect: *rect,
                source: source.clone(),
                placement: ImagePlacement::Pixel,
            }),
        );
        DisplayList { commands }
    }
}

/// How a split's seam and its floors are measured.
///
/// The unit rides the BINDING's type, never a builder call: a
/// `Binding<f64>` is points and a [`Binding<Fraction>`] is a share, so
/// a seam and its floors can never disagree about what they mean.
///
/// [`Binding<Fraction>`]: Fraction
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SeamUnit {
    /// Points: lane A is exactly `at` wide, and everything the window
    /// gains goes to lane B.
    Points,
    /// A share of the room the two lanes have, `0..1`: both keep their
    /// SLICE when the window changes size, which is what a tree of
    /// panes wants.
    Fraction,
}

/// A seam measured as a share of its container, `0..1`.
///
/// `hsplit(state.share.binding(), a, b)` with a `State<Fraction>` is
/// the whole ceremony: the floors become shares too (a tenth of the
/// pair by default), and a resize moves both lanes together.
#[derive(Clone, Copy, PartialEq, PartialOrd, Debug, Default)]
pub struct Fraction(pub f64);

impl Fraction {
    pub fn amount(self) -> f64 {
        self.0
    }
}

/// The outputs of the placement pass: frames by identity (tests), the
/// draw list (rasterizer/backends) and the interaction targets (in paint
/// order — hit-testing scans back to front, the top one wins).
/// The directions a scroll region travels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScrollAxes {
    Vertical,
    Horizontal,
    Both,
}

impl ScrollAxes {
    pub fn vertical(self) -> bool {
        matches!(self, ScrollAxes::Vertical | ScrollAxes::Both)
    }

    pub fn horizontal(self) -> bool {
        matches!(self, ScrollAxes::Horizontal | ScrollAxes::Both)
    }
}

/// When a region shows its thumb — SwiftUI's `ScrollIndicatorVisibility`,
/// and the CSS `scrollbar-width` a design system writes.
///
/// The thumb is chrome, not content: a strip of icons that scrolls when
/// the window is narrow (a product rail, a row of mode links) says
/// nothing with a bar under it, and a transcript or a navigation list
/// reads cleaner when its bar only appears while the hand moves it,
/// the way an overlay scrollbar does on a Mac.
///
/// Every value scrolls the same: the wheel, the keyboard, a reveal and
/// a finger travel as they always did. Only the thumb and its grab band
/// come and go — a thumb that is not shown cannot be grabbed.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum ScrollIndicators {
    /// Painted whenever the content overflows — every region's default.
    #[default]
    Visible,
    /// Painted only while the region is in a scroll gesture (a wheel
    /// turn or a finger's pan, until the slow clock ages the gesture
    /// out) or its thumb is held: an overlay scrollbar.
    /// `scrollbar-width: thin` on the web, where the platform decides.
    Hidden,
    /// Never painted, never grabbed — `scrollbar-width: none`.
    Never,
}

/// The row a region follows (`.scroll_target`), and where in the window it
/// is held when it changes.
///
/// No anchor reveals it by the shortest distance: nothing moves when the
/// row already shows, and a row above or below lands on the near edge —
/// keyboard selection, which must never jump. An anchor names a POINT,
/// SwiftUI's `scrollTo(id, anchor:)`: that height of the row meets the
/// same height of the window, so 0.5 centres it (the browser's
/// `scrollIntoView({block: 'center'})`), 0 sets it at the top and 1 at
/// the bottom — clamped to the travel the region has.
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollTarget {
    pub id: String,
    pub anchor: Option<Px>,
}

/// Where a modal layer drew its line: how long every list the pointer
/// consults was when the layer went up. Everything recorded from those
/// marks on is ABOVE the modal and still answers; what came before is
/// what the modal covers, and it is out of reach until the modal
/// closes.
///
/// ONE line across ALL of them, because a layer that captures the
/// wheel but not the right press is not a modal — it is a modal with
/// holes, and the holes are where the bugs live.
///
/// It is written on ENTRY to the layer, so the LAST write is the
/// topmost one — nested sheets and sibling sheets both resolve to the
/// one on top without a stack to keep.
#[derive(Clone, Copy, Debug)]
pub struct ModalFloor {
    pub hits: usize,
    pub scrolls: usize,
    pub tooltips: usize,
    pub menus: usize,
    pub drag_sources: usize,
    pub drops: usize,
    /// The native hosts placed before the line — a page under a sheet
    /// is out of reach for a shell that routes the hand to its hosts
    /// itself.
    pub hosts: usize,
}

/// A placed scroll region — the wheel's map, in PAINT order (last =
/// topmost), the same convention the overlays, the tooltips and the
/// pointer's own hits already keep. A child paints over its parent and
/// a layer over what it covers, so ONE walk back answers both
/// "innermost" and "on top".
#[derive(Clone, Debug)]
pub struct ScrollRegion {
    pub(crate) parent: Option<usize>,
    pub path: String,
    pub frame: Rect,
    pub content: Size,
    /// The declared scroll target (`.scroll_target(id)`), if any.
    pub target: Option<ScrollTarget>,
    /// The offset the app is holding, when the region was given a
    /// binding to hold it in (`.offset(binding)`).
    pub commanded: Option<Point>,
    /// A region under an animation scope reveals its target through
    /// this spring instead of snapping.
    pub anim: Option<crate::anim::Spring>,
    /// A virtualized region's uniform row extent (measured) — the
    /// runtime snapshots it for the next body's window math.
    pub row_extent: Option<Px>,
    /// A variable-height region's prefix-sum offsets (`offsets[i]` =
    /// row `i`'s start; last entry = total) — snapshot material too.
    pub row_offsets: Option<Rc<Vec<Px>>>,
    /// Which way the region reads. The horizontal offset counts from
    /// the content's leading edge either way; right to left that edge
    /// is the right one, so the wheel's and the thumb's physical moves
    /// change the offset the other way round.
    pub direction: LayoutDirection,
    /// When its thumb shows: the slow clock that ends a gesture asks for
    /// a frame only when a thumb that only shows mid-gesture must go.
    pub indicators: ScrollIndicators,
}

/// What SURFACE a modal layer asks the shell for.
///
/// Every popover, menu and sheet is a `Layer`: an in-scene slice the
/// desktop shell lifts onto a borderless child panel that never takes
/// key. A `Window` is the other thing entirely — a REAL titled window
/// with dialog manners (the settings dialog every IDE opens): its own
/// bar, its own resize, the keyboard while it is up, the parent inert
/// underneath. An `Alert` is a real window too, with an ask's manners
/// instead: one size, and the keyboard's answers are the framework's.
/// A shell without real windows presents either exactly like a sheet,
/// and loses nothing but the chrome.
#[derive(Clone, Debug, PartialEq)]
pub enum OverlaySurface {
    /// The in-scene layer — the road every popover and sheet rides.
    Layer,
    /// A real titled window. Its rare spec is shared to keep every retained node small.
    Window(Rc<DialogSpec>),
    /// A real window with an alert's manners, wearing the spec.
    Alert(AlertSpec),
}

/// Who draws a dialog's top edge.
///
/// The vocabulary is the window's own, said platform-neutrally: on
/// `Scene` the CONTENT owns the whole frame and the shell keeps the
/// window's controls alive inside it — macOS places the native
/// traffic lights at `lights` (points from the window's top-left);
/// a shell that draws its controls in the scene (windows, linux)
/// honors the content's own `.window_control(…)` regions instead,
/// exactly as it does for the main window. The title is still given
/// to the OS either way — Mission Control and the taskbar name the
/// window by it — it just is not drawn on `Scene`. Shells that
/// present the dialog as a sheet have no top edge to argue about.
#[derive(Clone, Debug, PartialEq)]
pub enum DialogChrome {
    /// The system's own title bar, wearing the title.
    Native,
    /// The content owns the top edge; the window's controls sit where
    /// the app's own header puts them.
    Scene {
        /// Where macOS puts the traffic lights, in points from the
        /// window's top-left corner.
        lights: Point,
    },
}

/// What the shell needs to raise a dialog's window: the title, who
/// draws its top edge, the smallest content it may shrink to, and the
/// size it OPENS at, centered over the parent — the floor unless
/// [`DialogSpec::opens_at`] says otherwise. Where the user then drags
/// or resizes it to is the shell's to report back
/// (`Runtime::set_dialog_frame`); layout follows the window, never the
/// other way around.
#[derive(Clone, Debug, PartialEq)]
pub struct DialogSpec {
    pub title: Arc<str>,
    pub min: Size,
    /// The size the dialog opens at, when it is not the floor. Read it
    /// through [`DialogSpec::opening_size`], which never answers under
    /// the floor.
    pub open: Option<Size>,
    pub chrome: DialogChrome,
    /// Optional native placement restoration and observation, owned by the app.
    pub geometry: Option<crate::window::DialogGeometry>,
}

impl DialogSpec {
    /// A dialog named for its bar, at the house floor size — grow it
    /// with [`DialogSpec::min_size`].
    pub fn titled(title: impl Into<Arc<str>>) -> Self {
        Self {
            title: title.into(),
            min: Size { width: 320.0, height: 240.0 },
            open: None,
            chrome: DialogChrome::Native,
            geometry: None,
        }
    }

    /// The smallest content the window may shrink to — and, unless
    /// [`DialogSpec::opens_at`] says otherwise, the size it opens at.
    pub fn min_size(mut self, width: Px, height: Px) -> Self {
        self.min = Size { width, height };
        self
    }

    /// The size the dialog opens at, over the floor: a window designed
    /// at 1220×820 that may still be dragged down to 720×480. A size
    /// under the floor opens at the floor.
    pub fn opens_at(mut self, width: Px, height: Px) -> Self {
        self.open = Some(Size { width, height });
        self
    }

    /// Restores and observes native content placement through a persistent controller.
    /// Layout-local frames are not global desktop coordinates.
    #[must_use]
    pub fn geometry(mut self, geometry: crate::window::DialogGeometry) -> Self {
        self.geometry = Some(geometry);
        self
    }

    /// The size the dialog opens at — the floor, or what `opens_at`
    /// said, whichever is larger on each axis.
    #[must_use]
    pub fn opening_size(&self) -> Size {
        self.open.map_or(self.min, |open| Size {
            width: open.width.max(self.min.width),
            height: open.height.max(self.min.height),
        })
    }

    /// The content owns the top edge ([`DialogChrome::Scene`]): no
    /// system bar — the app's own header carries the window's
    /// controls, and macOS places the native lights at `(x, y)`.
    pub fn scene_lights(mut self, x: Px, y: Px) -> Self {
        self.chrome = DialogChrome::Scene { lights: Point { x, y } };
        self
    }
}

/// What the shell needs to raise an ALERT's window: the name the OS
/// knows it by, and how wide its content is. That is all an ask has.
///
/// An alert is not a small dialog. A dialog is a place the reader works
/// in, so the window is theirs to size; an alert is a question, so it
/// has exactly one size — `width` wide and as tall as its content there,
/// fitted by layout on every pass, never by the reader's hand. The
/// reader may MOVE it; nothing resizes, zooms or minimizes it, and each
/// shell dresses it in its own platform's alert manners: no bar and no
/// lights on macOS (the system's own alerts have none), a caption with
/// only the close button on Windows, one fixed size on Linux.
///
/// Where a dialog remembers the spot the reader left it, an alert opens
/// centred every time: a question should appear where questions appear.
#[derive(Clone, Debug, PartialEq)]
pub struct AlertSpec {
    /// Names the window to the OS — the caption on a platform whose
    /// alerts wear one, the accessibility name where they do not.
    pub title: Arc<str>,
    /// The content's width. Its height is the content's own answer at
    /// this width.
    pub width: Px,
    /// Native acknowledgement token used by the framework confirmation adapter.
    #[doc(hidden)]
    pub confirmation_token: Option<std::num::NonZeroUsize>,
}

impl AlertSpec {
    /// An ask named `title`, laid out `width` points wide.
    pub fn new(title: impl Into<Arc<str>>, width: Px) -> Self {
        Self {
            title: title.into(),
            width,
            confirmation_token: None,
        }
    }
}

/// One placed overlay: its identity, the anchor it hangs from, the
/// resolved frame, and its slice `[start, end)` of the display list —
/// a shell that wants the popover on its own surface (the mac child
/// panel) re-presents exactly that slice, translated.
#[derive(Clone, Debug)]
pub struct OverlayPlacement {
    pub path: String,
    pub anchor: Rect,
    pub frame: Rect,
    pub display: (usize, usize),
    /// The anchor still intersects its clip — a popover whose anchor
    /// scrolled away dismisses on the follow-up.
    pub anchor_visible: bool,
    /// The surface this overlay asked for — the shell presents a
    /// `Layer` on the panel road and a `Window` on a real one.
    pub surface: OverlaySurface,
}

/// One `.tooltip(…)` region of the placed scene — the anchor the
/// runtime watches and the side the bubble prefers.
#[derive(Clone, Debug)]
pub struct TooltipRegion {
    pub text: Arc<str>,
    /// The side as the window sees it — a leading side of a
    /// right-to-left scene is recorded as the right one.
    pub side: Side,
    pub rect: Rect,
}

/// One `.context_menu(…)` region of the placed scene — the items a
/// right press inside `rect` offers.
#[derive(Clone, Debug)]
pub struct MenuRegion {
    pub items: std::rc::Rc<[crate::views::MenuItem]>,
    pub rect: Rect,
    /// The app's own answer to the press, when it asked for one
    /// (`.on_context_click`). A region carries this OR `items`: the
    /// framework's panel and an app-drawn one are two answers to the same
    /// gesture, and a region that gave both would open two menus.
    pub on_click: Option<ContextClick>,
    /// Which way the region reads: the panel it opens hangs down-left
    /// of the press and lays its rows out from the right in a
    /// right-to-left scene.
    pub direction: LayoutDirection,
}

/// What an app does with a right press it asked to hear — the point, in
/// WINDOW coordinates, which is where a panel of its own would be placed.
///
/// A cheap handle rather than the closure itself, so the tree stays `Debug`
/// (the pattern `Custom` set).
#[derive(Clone)]
pub struct ContextClick(pub std::rc::Rc<dyn Fn(Point)>);

impl std::fmt::Debug for ContextClick {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("on_context_click")
    }
}

/// The closure that builds a payload at lift — a cheap handle that
/// keeps the tree `Debug` (the pattern `Custom` set).
#[derive(Clone)]
pub struct DragBuilder(pub std::rc::Rc<dyn Fn() -> crate::views::DragPayload>);

impl std::fmt::Debug for DragBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("on_drag")
    }
}

/// The closure a drop lands in — same story.
#[derive(Clone)]
pub struct DropAction(pub std::rc::Rc<DropHandler>);

/// A typed-value drop handler after erasure at the layout boundary.
pub type DropHandler = dyn Fn(&dyn std::any::Any, DropPoint);

impl std::fmt::Debug for DropAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("on_drop")
    }
}

/// The closure a live drag reports its position to — the app's own
/// preview (a veil over the quadrant it would split into, a marker
/// between two chips). `None` means the drag left, landed or died.
#[derive(Clone)]
pub struct DragOverAction(pub std::rc::Rc<dyn Fn(Option<DropPoint>)>);

impl std::fmt::Debug for DragOverAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("preview")
    }
}

/// One `.on_drag(…)` region of the placed scene.
#[derive(Clone)]
pub struct DragSourceRegion {
    pub payload: DragBuilder,
    pub rect: Rect,
}

impl std::fmt::Debug for DragSourceRegion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DragSourceRegion({:?})", self.rect)
    }
}

/// Where a drag sits inside a drop target — the answer to "the cursor
/// is HERE over this box", which is what turns one drop into a move,
/// a split toward an edge or an insertion before a chip.
///
/// The point is in the target's OWN coordinates (its top-left is zero)
/// against its OWN size — never the visible slice. A target half
/// scrolled out of view still answers honestly: its quadrants do not
/// move because part of it is off screen.
///
/// Values outside the box are legal on purpose (a pointer dragged past
/// an edge): every consumer clamps, so the type carries no invariant.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct DropPoint {
    /// The pointer in the target's own coordinates.
    pub local: Point,
    /// The target's own box size — what the fraction divides by.
    pub size: Size,
    /// Which way the target reads — what [`DropPoint::leading_fraction`]
    /// counts from.
    pub direction: LayoutDirection,
}

impl DropPoint {
    /// The pointer as a FRACTION of the box: `0.0` at the origin edge,
    /// `1.0` at the far edge, each axis on its own. A quadrant, a half
    /// or an insertion index is decided from this and nothing else.
    /// Physical: the left edge is zero whichever way the target reads.
    pub fn fraction(&self) -> (Px, Px) {
        let axis = |value: Px, extent: Px| if extent > 0.0 { value / extent } else { 0.0 };
        (axis(self.local.x, self.size.width), axis(self.local.y, self.size.height))
    }

    /// [`DropPoint::fraction`] counted from the LEADING edge: `0.0` where
    /// the target's content starts, which is its right edge in a
    /// right-to-left scene. An insertion index into a row of chips reads
    /// this, so dropping before the first chip means the same both ways.
    pub fn leading_fraction(&self) -> (Px, Px) {
        let (x, y) = self.fraction();
        if self.direction.is_rtl() { (1.0 - x, y) } else { (x, y) }
    }
}

/// One `.on_drop(…)` region of the placed scene.
#[derive(Clone)]
pub struct DropRegion {
    pub accepts: std::any::TypeId,
    pub action: DropAction,
    pub over: Option<DragOverAction>,
    /// The VISIBLE slice — what a pointer must be inside to land here
    /// (a target scrolled half away takes a drop only on the half you
    /// can see, exactly like a hit).
    pub rect: Rect,
    /// The target's OWN box, whole. The fraction divides by this, so a
    /// clipped target never lies about where the hand is.
    pub frame: Rect,
    /// Which way the target reads — carried into the [`DropPoint`].
    pub direction: LayoutDirection,
}

impl std::fmt::Debug for DropRegion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DropRegion({:?})", self.rect)
    }
}

/// A live drag as the STAMP carries it — data only, the value stays
/// with the runtime and lands on the drop.
#[derive(Clone, PartialEq, Debug)]
pub struct DragLive {
    /// The label the cursor wears.
    pub label: Arc<str>,
    /// Where the pointer is.
    pub at: Point,
    /// The compatible target under the pointer, by its region RECT —
    /// geometry needs no identity, and the ring compares its own.
    pub over: Option<Rect>,
}

/// The open context menu as the STAMP carries it — data only, the
/// actions stay with the runtime and fire by index.
#[derive(Clone, PartialEq, Debug)]
pub struct MenuOpen {
    /// Where the right press landed — the panel hangs off this point.
    pub at: Point,
    /// The labels in order; `None` is a divider.
    pub entries: Vec<Option<Arc<str>>>,
    /// The row under the pointer — the runtime's, never CSS.
    pub hovered: Option<usize>,
    /// Which way the panel reads — the region's, or the scene's for a
    /// box that asked.
    pub direction: LayoutDirection,
}

/// An overlay waiting for the deferred pass (the anchor placed, the
/// popover not yet).
#[derive(Debug)]
struct QueuedOverlay {
    path: String,
    focus: PopoverFocus,
    /// Where it hangs from — PHYSICAL, decided where the anchor was
    /// placed (a leading popover of a right-to-left island hangs at its
    /// right). `None` is a SHEET: it hangs from nothing and centres in
    /// the window — never in the overlay container, which on a desktop
    /// is the whole screen. A sheet is modal to the window it belongs
    /// to and has no business outside it.
    side: Option<Side>,
    /// The surface the layer asked for — carried into the placement.
    surface: OverlaySurface,
    node: Rc<LayoutNode>,
    anchor: Rect,
    anchor_visible: bool,
    /// The direction the anchor was placed in: the overlay's content is
    /// laid out in it, not in the root's.
    direction: LayoutDirection,
}

/// When a field asks for the keyboard by itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AutoFocus {
    /// Never: the keyboard comes by a click, a Tab or the app's own call.
    #[default]
    Off,
    /// `.auto_focus()` — on the field's FIRST appearance, and only when
    /// nobody holds the keyboard. Never again: a user blur is final.
    First,
    /// `.auto_focus_beat(beat)` — on each NEW beat, from whoever holds
    /// the keyboard. A beat is one intent of the app's, fired once.
    Beat(u64),
    /// `.select_on_beat(beat)` — as [`AutoFocus::Beat`], and each new
    /// beat also selects the field's whole text, whether it moved the
    /// keyboard to the field or found it there: an intent to REPLACE what
    /// the field holds.
    Selecting(u64),
}

/// A placed text field: geometry + EFFECTIVE font at that point of the
/// scene — click-to-position and IME sync measure through here.
#[derive(Clone, Debug)]
pub struct FieldPlacement {
    pub path: String,
    pub frame: Rect,
    /// One line, or many — the runtime asks before it hands the field
    /// a break or a vertical arrow.
    pub multiline: bool,
    /// One visual line's height: the step between wrapped lines, and
    /// what a vertical arrow travels.
    pub line_height: Px,
    /// The box the run may occupy — the frame minus the field's own
    /// padding. The runtime keeps the caret inside THIS; the padding
    /// itself stays layout's business.
    pub run: Rect,
    /// Left edge of the first displayed line and top of its line box.
    /// Later visual lines resolve alignment from their own widths.
    pub text_origin: Point,
    pub font: FontSpec,
    /// When the field asks for the keyboard by itself.
    pub auto_focus: AutoFocus,
    /// The field shows bullets, not what it holds — so the runtime
    /// measures the MASK when it turns a click into a caret, and
    /// refuses the platform a copy.
    pub secret: bool,
    /// What the field holds, for the platform's autofill
    /// (`TextField::autocomplete`) — `None` when it said nothing. The
    /// runtime answers it for the focused field
    /// ([`crate::runtime::Runtime::focus_autocomplete`]).
    pub autocomplete: Option<crate::text_input::Autocomplete>,
    /// Which way the scene around the field reads: where a line that
    /// fits is anchored ([`field_run_x`]). A line's OWN direction is its
    /// first letter's, decided by whoever reads it.
    pub direction: LayoutDirection,
    /// Alignment within the padded run; absent means direction-relative leading.
    pub text_align: Option<motor::views::TextAlignment>,
}

/// Where a field's run of `text_width` starts inside `run` — the frame
/// minus the field's padding — scrolled by `offset_x`. A line that fits
/// follows the requested alignment relative to the SCENE's direction;
/// absent alignment means leading. A line that overflows scrolls by its OWN
/// reading direction, so offset zero always shows the text's start and
/// the caret's reveal counts in logical units either way. The answer is
/// the run's LEFT edge, which is what a `TextLine` and every reader of
/// one count from. Written once, read by the placement and by the
/// runtime that turns a click back into a byte.
pub(crate) fn field_run_x(
    run: Rect,
    offset_x: Px,
    text_width: Px,
    alignment: Option<motor::views::TextAlignment>,
    anchor_rtl: bool,
    line_rtl: bool,
) -> Px {
    if text_width <= run.size.width {
        use motor::views::TextAlignment;
        let room = run.size.width - text_width;
        let shift = match (alignment, anchor_rtl) {
            (None | Some(TextAlignment::Leading), false)
            | (Some(TextAlignment::Trailing), true) => 0.0,
            (Some(TextAlignment::Center), _) => room / 2.0,
            (None | Some(TextAlignment::Leading), true)
            | (Some(TextAlignment::Trailing), false) => room,
        };
        run.origin.x + shift
    } else if line_rtl {
        run.origin.x + run.size.width - text_width + offset_x
    } else {
        run.origin.x - offset_x
    }
}

/// Which visual line owns a byte: the FIRST whose end reaches it, so a
/// caret at a break belongs to the line it was typed on and not to the
/// one after. Never empty — a field always has at least one line.
pub fn line_of(lines: &[(usize, usize)], byte: usize) -> usize {
    // the lines run in order, so their ends do: the first end that
    // reaches the byte is found by halving, not by walking a note
    let row = lines.partition_point(|&(_, end)| end < byte);
    if row < lines.len() { row } else { lines.len().saturating_sub(1) }
}

/// The widths a note asks for when its parent proposes none. A short
/// note keeps the answer it always had (the whole string, measured); a
/// long one is as wide as its widest paragraph, each measured on its own
/// and kept — shaping a document as one line would be the cost of the
/// document, and the widest paragraph is the honest width anyway.
fn note_natural_width(sample: &str, env: &LayoutEnv<'_>) -> Px {
    const MEASURED_WHOLE: usize = 4096;
    if sample.len() <= MEASURED_WHOLE {
        return env.cache.get_or_measure(sample, &env.font, env.text).width;
    }
    sample
        .split('\n')
        .map(|paragraph| env.cache.get_or_measure(paragraph, &env.font, env.text).width)
        .fold(0.0, Px::max)
}

/// Block/underline carets cover the next glyph at a soft wrap. Keep this
/// affinity shared with scroll reveal so painting never outruns the viewport.
pub(crate) fn caret_line(
    lines: &[(usize, usize)],
    byte: usize,
    shape: crate::text_input::CaretShape,
) -> usize {
    let row = line_of(lines, byte);
    if shape != crate::text_input::CaretShape::Bar
        && lines.get(row + 1).is_some_and(|&(start, _)| start == byte)
    {
        row + 1
    } else {
        row
    }
}

/// A placed split — the geometry the runtime needs to route a divider
/// drag back into layout coordinates (mirror of [`FieldPlacement`]).
#[derive(Clone, Debug)]
pub struct SplitPlacement {
    pub path: String,
    pub frame: Rect,
    pub axis: Axis,
    pub unit: SeamUnit,
    /// What the two lanes share — the frame's main extent minus the
    /// divider. A fractional drag divides by THIS, never by the frame.
    pub room: Px,
    pub min_a: Px,
    pub min_b: Px,
    /// Which lane the seam names — see [`LayoutNode::Split`]. The drag
    /// reads it so the pointer writes back the lane the app is holding.
    pub trailing: bool,
    /// Which way the lanes read: right to left, lane A stands at the
    /// right and the pointer's reach is counted from the frame's right
    /// edge.
    pub direction: LayoutDirection,
}

/// A placed escape hatch — what the runtime needs to route an event
/// into the app's own coordinates (mirror of [`FieldPlacement`]). The
/// element rides along: a skipped subtree keeps answering, because the
/// retained tree kept it.
#[derive(Clone, Debug)]
pub struct CustomPlacement {
    pub path: String,
    pub frame: Rect,
    /// What the clip stack lets through, in the box's LOCAL
    /// coordinates — the viewport a box reads to page, and the same
    /// rect its paint was given.
    pub visible: Rect,
    /// The scroll region the box sits inside, if any: where a reveal
    /// the box asks for is spent.
    pub region: Option<String>,
    /// The font the box inherited — the metrics an event resolves with.
    pub font: FontSpec,
    /// The foreground the box inherited — a live repaint hands the
    /// paint the same ink the place did.
    pub ink: Color,
    pub element: crate::custom::Custom,
    /// The loop the box paints by, when a `.looping(...)` holds it —
    /// the runtime repaints this box alone on each step of the clock.
    pub live: Option<crate::anim::Loop>,
    /// A box's OVERLAY, placed as an island of its own
    /// ([`crate::custom::CustomElement::paint_overlay`]): the path is the
    /// box's with `/overlay`, the frame is what the overlay covers, and the
    /// runtime repaints it alone when a write reaches what it read.
    pub overlay: bool,
    /// This box paints inside a foreground effect; its animation repaints the scene.
    pub composited: bool,
    /// Paint that follows the box in the list lands on what it shows. A
    /// surface of its own would sit above that paint, so the box stays in
    /// the scene and its steps repaint the frame. Decided once the list is
    /// whole, after layout.
    pub covered: bool,
    /// The box's own commands in the frame's display list
    /// (`start..end`) — what a live repaint replaces, and what the GPU
    /// presenter routes to the box's own layer.
    pub slice: (usize, usize),
    /// Which way the box's scene reads — what its paint and its events
    /// are told, and the direction a menu it opens hangs in.
    pub direction: LayoutDirection,
    /// Does the box take the pointer? `false` for a box that declines it
    /// ([`crate::custom::CustomElement::takes_pointer`]) and for one in a
    /// subtree that declines hit testing (`.allows_hit_testing(false)`).
    /// Such a box records no hit, and the pointer's roads pass it by even
    /// when it shares its path with the control around it.
    pub pointer: bool,
    /// The rect the popover holding the box hangs from, when it sits in
    /// one ([`crate::custom::PaintCtx::anchor`]).
    pub anchor: Option<Rect>,
}

impl CustomPlacement {
    /// Does the box present on a surface of its own — a loop's box, or
    /// an overlay, when it paints inside no effect and nothing painted
    /// after it reaches it?
    pub fn is_island(&self) -> bool {
        !self.composited && !self.covered && (self.live.is_some() || self.overlay)
    }

    /// The rect the box shows, in the window's coordinates — the most a
    /// surface of its own can cover.
    fn shown(&self) -> Rect {
        Rect {
            origin: Point {
                x: self.frame.origin.x + self.visible.origin.x,
                y: self.frame.origin.y + self.visible.origin.y,
            },
            size: self.visible.size,
        }
    }
}

/// A placed native host — what the shell needs to mount the platform
/// view over the scene (mirror of [`CustomPlacement`], minus paint: a
/// host has no commands, the platform draws).
#[derive(Clone, Debug, PartialEq)]
pub struct HostPlacement {
    pub path: String,
    pub frame: Rect,
    /// What the clip stack lets through, in the box's LOCAL
    /// coordinates — the shell clips the platform view to it, so a
    /// host inside a scroll region hides instead of escaping it. An
    /// empty window is a box entirely clipped away: the view hides,
    /// it is not unmounted (a page keeps its state while it is
    /// scrolled off).
    pub visible: Rect,
    /// The scroll region the box sits inside, if any.
    pub region: Option<String>,
    /// What the box holds — the shell mounts by it.
    pub spec: crate::host::HostSpec,
    /// Where in the display list the host stood: every command after
    /// this mark painted ABOVE the host, and a shell that composites
    /// the platform view over the scene carves that tail out and
    /// presents it on a surface of its own — paint order stays the
    /// truth, island or no island.
    pub mark: usize,
}

/// The grip band's thickness over a split divider, in points.
pub const SPLIT_GRIP: Px = 6.0;

/// A line of text a ramp inks: where it stands in the display list, the
/// ramp, and how opaque the line was drawn — what a fade does to it
/// later scales the ink.
#[cfg(feature = "canvas")]
#[derive(Clone, Copy, Debug)]
struct Inked {
    index: usize,
    ramp: GradientPaint,
    alpha: u8,
}

/// A turned subtree, open: where its commands, its named boxes and its
/// texts begin, and the turn — degrees clockwise about a point of the box.
#[cfg(feature = "canvas")]
#[derive(Clone, Copy)]
struct TurnScope {
    degrees: f64,
    anchor: UnitPoint,
    display: usize,
    tests: usize,
    texts: usize,
}

/// A filtered subtree, open: where its commands and its custom boxes
/// begin, and the filters its colors go through.
#[cfg(feature = "canvas")]
#[derive(Clone, Copy)]
struct FilterScope {
    filters: crate::color_filter::ColorFilters,
    display: usize,
    customs: usize,
}

#[cfg(feature = "canvas")]
#[derive(Clone, Copy)]
struct BlurScope {
    radius: Px,
    display: usize,
    customs: usize,
    hosts: usize,
}

/// A glass container while its subtree is placed.
#[derive(Debug)]
struct Fusing {
    join: crate::glass::slab::GlassJoin,
    /// Where its commands start in the display list.
    from: usize,
    /// How many panes, clips and pixel effects were open around it: a
    /// pane under more of any is not one of its own.
    depth: usize,
    clips: usize,
    compositing: usize,
    /// The capture its panes read, once the first is placed.
    capture: Option<usize>,
    panes: Vec<Fused>,
}

/// A pane a container may fuse.
#[derive(Debug)]
struct Fused {
    /// Its command, unless it stands past the clip.
    at: Option<usize>,
    rect: Rect,
    glass: GlassPaint,
    corner_radius: Corners,
}

#[derive(Default, Debug)]
pub struct Placement {
    /// Nested pixel effects keep custom and scrollbar paint on the scene.
    compositing: usize,
    /// The pictures composited effects painted so far this pass, in the
    /// order they closed: each takes the next feed slot
    /// ([`crate::image_engine::FeedKey::effect`]).
    effects: u64,
    /// The sited nodes placed so far (`crate::provenance`), in placement
    /// order; empty unless the pass recorded sites.
    pub(crate) sites: Vec<crate::provenance::SitePlacement>,
    /// The enclosing sited nodes, by index into `sites`.
    site_stack: Vec<u32>,
    /// The enclosing component boundaries, by path — what a site names.
    boundary_stack: Vec<Rc<str>>,
    pub(crate) focus_order: Vec<FocusStop>,
    pub(crate) focus_groups: Vec<FocusGroup>,
    pub(crate) focus_floor: usize,
    pub(crate) focus_scope: Option<Rc<str>>,
    accessibility_viewport: Option<Rect>,
    accessibility_surface: Option<Rc<str>>,
    /// The anchor of the popover being placed, told to the custom boxes
    /// inside it.
    popover_anchor: Option<Rect>,
    pub(crate) accessibility: Vec<crate::accessibility::Placed>,
    pub frames: Frames,
    /// Every view a `.test_id(…)` names, with its frame, in placement
    /// order.
    pub(crate) test_frames: Vec<(Rc<str>, Rect)>,
    /// Every text's frame, while [`record_text_frames`] is on.
    pub(crate) text_frames: Vec<Rect>,
    pub display: DisplayList,
    /// A Dom frame with no live island skips the display list — the
    /// clip stack still runs, only the command collection sleeps.
    skip_display: bool,
    /// The window and its safe area, when the pass has insets at all —
    /// `None` on every desktop, so the zero-inset walk is today's walk
    /// byte for byte. [`LayoutNode::IgnoresSafeArea`] reads it.
    pub(crate) safe: Option<SafeFrame>,
    pub hits: Vec<(String, Rect)>,
    pub scrolls: Vec<ScrollRegion>,
    pub fields: Vec<FieldPlacement>,
    pub splits: Vec<SplitPlacement>,
    /// The app's own boxes, in paint order — where an event goes when
    /// the hit-test lands on one.
    pub customs: Vec<CustomPlacement>,
    /// The native hosts, in paint order — where the shell mounts the
    /// platform views that composite above the scene.
    pub hosts: Vec<HostPlacement>,
    /// How many panes have captured the scene so far in this pass.
    captures: usize,
    /// Stack of the open panes: for each, the count of captures at the
    /// moment its own was taken. A pane inside finds the enclosing
    /// capture still live when the count has not moved since.
    panes: Vec<usize>,
    /// Stack of the open glass containers, each with the panes it may
    /// fuse.
    fusing: Vec<Fusing>,
    /// Stack of the inherited foreground — the top colors the text.
    foreground: Vec<Color>,
    /// Stack of the open foreground ramps, each with the depth of the
    /// foreground stack it was opened at: a ramp inks the text drawn
    /// while no color has been set since.
    ramps: Vec<(usize, GradientPaint)>,
    /// The lines a ramp inks, in paint order: each turns into its
    /// picture when its ramp closes, or sooner, when a picture of the
    /// subtree around it is taken first.
    #[cfg(feature = "canvas")]
    inked: Vec<Inked>,
    /// Stack of the nearest `Interactive`'s `(hovered, pressed)` — the
    /// `Styled` picks its background by it.
    pointer: Vec<(bool, bool)>,
    /// The same, but only for targets that DECLARED themselves a group
    /// (`.hover_group()`): a descendant marked `.group_hovered()` reads
    /// this stack instead, so the pointer over a chip can light the
    /// mark inside it.
    groups: Vec<(bool, bool)>,
    /// Stack of the nearest `Interactive`'s index in `hits` — `None` for
    /// a target outside the clip, which no pointer can reach. A `Styled`
    /// that paints a pointer state marks that hit as hover-sensitive.
    pointer_hit: Vec<Option<usize>>,
    /// One mark for each open `.hover_group()`: did a descendant paint by
    /// the group's pointer state?
    group_marks: Vec<bool>,
    /// The hits whose hover changes the picture, as indices into `hits`.
    pub(crate) hover_sensitive: Vec<usize>,
    /// The groups whose hover changes the picture, by path.
    pub(crate) sensitive_groups: Vec<String>,
    /// Stack of the current clip (intersections in logical coordinates) —
    /// whoever records a hit consults it; the raster redoes the cut in
    /// physical px.
    clip: Vec<Rect>,
    /// What each open clip's command carries, beside `clip`: the same cut
    /// intersected only with the clips opened since the innermost blurred
    /// picture began at [`Placement::picture_floor`]. A blur spreads the
    /// whole picture and the clips around it cut the result, as CSS and
    /// SwiftUI do; a picture cut first fades at a border nobody drew.
    drawn_clip: Vec<Rect>,
    /// The depth of `clip` where the innermost blurred picture opened.
    picture_floor: usize,
    /// Stack of scroll CONTENT origins — animated origins anchor here,
    /// so scrolling moves content 1:1 and never bends a spring.
    anchors: Vec<Point>,
    /// Stack of the enclosing scroll region paths — a virtual window
    /// that misses reports against the innermost one.
    region_stack: Vec<String>,
    /// Stack of the enclosing VERTICAL regions' viewports — the edge a
    /// sticky box holds its line against ([`Placement::stuck`]). A
    /// sideways strip between them joins nothing.
    ports: Vec<Rect>,
    /// Stack of the open containing blocks: the box of every node that
    /// lays out several children side by side ([`LayoutNode::holds_siblings`])
    /// and the content of every scroll region. A sticky box never
    /// crosses the bottom edge of the innermost — CSS's containing
    /// block, which is the element that lays the box out.
    containing: Vec<Rect>,
    /// Regions whose virtual window failed to cover the visible band —
    /// the runtime invalidates their boundary for a follow-up pass.
    pub misses: Vec<String>,
    /// The line the topmost modal layer drew, if any — `None` is a
    /// scene with nothing capturing, and it costs nothing.
    pub modal_floor: Option<ModalFloor>,
    /// Overlays queued by `Anchored` during the walk — drained AFTER
    /// the root places (an empty scene never allocates).
    overlay_queue: Vec<QueuedOverlay>,
    /// The placed overlays, in paint order (last = topmost).
    pub overlays: Vec<OverlayPlacement>,
    /// Window-drag regions (clipped) — where a press with no
    /// interactive target drags the window on the desktop shell.
    pub drag_regions: Vec<Rect>,
    /// The window's own buttons on a scene-drawn bar, in paint order.
    pub control_regions: Vec<(WindowControl, Rect)>,
    /// Tooltip regions, OUTER before INNER and siblings in paint order
    /// — what the runtime's hover consults, walking back so the
    /// innermost of the topmost answers. Never a hit: a tooltip
    /// explains, it does not intercept.
    pub tooltips: Vec<TooltipRegion>,
    /// Context-menu regions, in the same order — what a right press
    /// consults.
    pub menus: Vec<MenuRegion>,
    /// Drag sources, in the same order — what a press arms.
    pub drag_sources: Vec<DragSourceRegion>,
    /// Drop targets, in the same order — what a live drag consults, by
    /// geometry, through every hover gate.
    ///
    /// The order is the one [`Placement::hits`] keeps and the only one
    /// that answers BOTH questions a pointer asks: an ancestor is
    /// recorded before the subtree it holds, so the reverse walk finds
    /// the innermost target; siblings keep paint order, so the one
    /// drawn later still wins where they overlap.
    pub drops: Vec<DropRegion>,
    /// The Dom capture, when that mode is on ([`layout_dom`]) — the
    /// placement braços feed it the SEMANTIC scene while they walk.
    /// `None` costs one branch per hook and nothing else.
    pub(crate) dom: Option<crate::dom::DomCapture>,
    /// How many EMPTY clips are open. Nothing drawn under an empty clip
    /// reaches a pixel, so nothing under one joins the list — not even the
    /// clip's own two commands, which keeps the list balanced.
    muted: u32,
    /// How many subtrees that decline hit testing are open
    /// ([`VisualProps::passive`]): while any is, no pointer region joins.
    passive: u32,
    /// Keep every command, seen or not: the control of the cut below
    /// ([`Placement::draw`]). The Dom lowering places with it, because a
    /// browser scrolls what was lowered without asking for a new layout.
    keep_unseen: bool,
    /// Where a box that nobody can see paints: the app may read its own
    /// `paint` as "this frame happened", so the call is made and the
    /// commands go nowhere.
    unseen: DisplayList,
    /// The thumbs may leave the scene for layers of their own — the
    /// shell's word, on its own frames. The placement remembers where each
    /// thumb it drew stands, and [`lift_thumbs`] decides after the walk.
    thumb_layers: bool,
    thumb_marks: Vec<usize>,
    /// The boxes of the row being placed, while a list that measures its
    /// rows wants them ([`RowLandmarks`]). `None` costs a branch a box.
    landmarks: Option<LandmarkTrail>,
}

impl Placement {
    /// Controllers declared inside an exact DOM subtree or canvas island.
    pub(crate) fn dialog_geometry(
        &self,
    ) -> impl Iterator<Item = (&str, &crate::window::DialogGeometry)> {
        self.overlay_queue
            .iter()
            .map(|overlay| (overlay.path.as_str(), &overlay.surface))
            .chain(
                self.overlays
                    .iter()
                    .map(|overlay| (overlay.path.as_str(), &overlay.surface)),
            )
            .filter_map(|(path, surface)| match surface {
                OverlaySurface::Window(spec) => {
                    spec.geometry.as_ref().map(|controller| (path, controller))
                }
                _ => None,
            })
    }

    fn can_reveal_focus(&self, frame: Rect) -> bool {
        !frame.is_empty() && (!self.region_stack.is_empty() || self.accessible_bounds(frame).is_some())
    }

    fn accessible_bounds(&self, frame: Rect) -> Option<Rect> {
        let frame = match self.accessibility_viewport {
            Some(viewport) => frame.intersection(viewport)?,
            None => frame,
        };
        match self.clip.last() {
            Some(clip) => frame.intersection(*clip),
            None => Some(frame),
        }
    }


    /// A placement seeded with an inherited ink — an island placed
    /// LOCALLY still paints with the foreground its subtree sits in.
    pub(crate) fn with_ink(ink: Color) -> Placement {
        Placement { foreground: vec![ink], ..Placement::default() }
    }

    /// [`Placement::with_ink`] with the Dom capture riding — the
    /// `.layout(Exact)` door: a LOCAL absolute lowering of one
    /// subtree, spliced back into the flow by the caller.
    pub(crate) fn with_capture(size: Size, ink: Color) -> Placement {
        Placement {
            foreground: vec![ink],
            accessibility_viewport: Some(Rect { origin: Point::default(), size }),
            dom: Some(crate::dom::DomCapture::new(size)),
            keep_unseen: true,
            ..Placement::default()
        }
    }

    /// Takes the capture out — the caller splices its scene.
    pub(crate) fn take_capture(&mut self) -> crate::dom::DomCapture {
        self.dom.take().expect("the capture was riding")
    }

    /// How far down a sticky box placed at `slot` moves: to the line
    /// `inset` below the nearest vertical region's top edge, once the
    /// region has carried the slot above it — and never so far that the
    /// box crosses the bottom edge of its containing block, which is
    /// what carries it away again. Zero outside every vertical region,
    /// for a slot at or below the line, and for an inset that is no
    /// finite number.
    ///
    /// The bound is the block CSS uses, carried down the walk, not the
    /// region's content: a panel beside a catalogue leaves with the
    /// catalogue's row, and never slides over the footer below it.
    fn stuck(&self, slot: Rect, inset: Px) -> Px {
        let Some(port) = self.ports.last().filter(|_| inset.is_finite()) else {
            return 0.0;
        };
        let wanted = port.origin.y + inset - slot.origin.y;
        // a region always opens a block (its content), so the fallback
        // only answers a box with no room at all
        let room = self.containing.last().map_or(0.0, |block| {
            (block.origin.y + block.size.height) - (slot.origin.y + slot.size.height)
        });
        if wanted > 0.0 { wanted.min(room).max(0.0) } else { 0.0 }
    }

    /// A draw command joins the display list — unless this pass skips
    /// collection (a Dom frame with no live island: nothing consumes
    /// the list, so nothing pays for it).
    ///
    /// And unless NO PIXEL can show it. A page that scrolls places every
    /// row it holds, on every frame, and a legend of two hundred rows shows
    /// ten: the other hundred and ninety were drawn, carried to the
    /// presenter, walked there, and clipped away one by one. A command is
    /// tested against the clip it stands under with the reach the rasters
    /// already trust for damage ([`DrawCommand::may_reach`]) — a superset of
    /// its ink — so what is dropped is exactly what the clip would have
    /// erased.
    #[inline]
    /// A pane of glass, and the capture of the scene it reads. Under a
    /// container it is also noted there, to be fused when that closes.
    fn draw_pane(&mut self, rect: Rect, glass: GlassPaint, corner_radius: Corners) {
        let quiet = self.skip_display || self.muted > 0 || self.dom.is_some();
        let fuses = !quiet
            && !glass.shares
            && self.fusing.last().is_some_and(|open| {
                open.depth == self.panes.len()
                    && open.clips == self.clip.len()
                    && open.compositing == self.compositing
            });
        // the panes of one piece read one capture: the first takes it
        let taken = match self.fusing.last_mut().filter(|_| fuses) {
            Some(open) => *open.capture.get_or_insert_with(|| {
                self.captures += 1;
                self.captures
            }),
            None => {
                self.captures += usize::from(!glass.shares);
                self.captures
            }
        };
        self.panes.push(taken);
        let at = self.display.len();
        self.draw(DrawCommand::Backdrop { rect, glass, corner_radius, slab: None });
        if fuses {
            // a pane past the clip paints nothing and still shapes the
            // piece: what is seen of it must not change as it scrolls out
            let at = (self.display.len() > at).then_some(at);
            let open = self.fusing.last_mut().expect("the container the filter found");
            open.panes.push(Fused { at, rect, glass, corner_radius });
        }
    }

    /// Closes a glass container: the panes that stand side by side become
    /// one piece, painted where the first of them stood.
    fn fuse(&mut self) {
        use crate::glass::slab::{GlassSlab, SlabPane};
        let Some(open) = self.fusing.pop() else { return };
        // what a fade between the pane and the container made of it since
        let panes: Vec<Fused> = open
            .panes
            .into_iter()
            .filter(|pane| match pane.at.map(|at| &self.display.commands[at]) {
                Some(DrawCommand::Backdrop { glass, .. }) => *glass == pane.glass,
                Some(_) => false,
                None => true,
            })
            .collect();
        // the piece each pane belongs to, by the first pane of it
        let mut piece: Vec<usize> = (0..panes.len()).collect();
        for later in 0..panes.len() {
            for earlier in 0..later {
                let (a, b) = (&panes[earlier], &panes[later]);
                if piece[earlier] != piece[later]
                    && a.glass.same_glass(&b.glass)
                    && open.join.joins(a.rect, b.rect)
                {
                    let (into, from) = (piece[earlier].min(piece[later]), piece[earlier].max(piece[later]));
                    for of in &mut piece {
                        if *of == from {
                            *of = into;
                        }
                    }
                }
            }
        }
        for first in 0..panes.len() {
            let members: Vec<&Fused> =
                panes.iter().zip(&piece).filter(|(_, of)| **of == first).map(|(pane, _)| pane).collect();
            let Some(at) = members.iter().find_map(|pane| pane.at) else { continue };
            if members.len() < 2 {
                continue;
            }
            let slab = GlassSlab {
                panes: members
                    .iter()
                    .map(|pane| SlabPane { rect: pane.rect, corners: pane.corner_radius })
                    .collect(),
                join: open.join,
            };
            // the light a pane carries is the piece's: the last one lit
            let lit = members.iter().rev().find(|pane| pane.glass.spot_alpha > 0.0).unwrap_or(&members[0]);
            // the panes' own commands stay where they are, as paint that
            // paints nothing: what noted an index keeps its place
            for pane in &members {
                if let Some(at) = pane.at {
                    self.display.commands[at] = DrawCommand::FillRect {
                        rect: pane.rect,
                        color: Color { r: 0, g: 0, b: 0, a: 0 },
                        corner_radius: Corners::ZERO,
                    };
                }
            }
            self.display.commands[at] = DrawCommand::Backdrop {
                rect: slab.bounds(),
                glass: lit.glass,
                corner_radius: Corners::ZERO,
                slab: Some(Rc::new(slab)),
            };
        }
        // more than one capture was taken after all: a pane inside that
        // counted on the first being the last reads the scene as it stands
        let mut captures = 0;
        for command in &mut self.display.commands[open.from..] {
            if let DrawCommand::Backdrop { glass, .. } = command {
                if !glass.shares {
                    captures += 1;
                } else if captures > 1 && open.capture.is_some() {
                    glass.shares = false;
                }
            }
        }
    }

    fn draw(&mut self, command: DrawCommand) {
        if self.skip_display || self.muted > 0 {
            return;
        }
        if !self.keep_unseen
            && let Some(clip) = self.clip.last()
            && !command.may_reach(*clip)
        {
            crate::stats::note_unseen();
            return;
        }
        #[cfg(feature = "canvas")]
        if let Some((depth, ramp)) = self.ramps.last()
            && *depth == self.foreground.len()
            && let DrawCommand::TextLine { color, .. } | DrawCommand::TurnedText { color, .. } = &command
        {
            self.inked.push(Inked { index: self.display.len(), ramp: *ramp, alpha: color.a });
        }
        self.display.push(command);
    }

    #[cfg(feature = "canvas")]
    /// Closes a turned subtree: its commands become one picture laid on
    /// the scene turned about its pivot, and its named boxes and texts
    /// report the box they cover once turned, as the page's
    /// `getBoundingClientRect` does.
    fn turn_from(&mut self, scope: TurnScope, frame: Rect, env: &LayoutEnv<'_>) {
        self.ink_since(scope.display, env);
        let pivot = Point {
            x: frame.size.width.mul_add(scope.anchor.x, frame.origin.x),
            y: frame.size.height.mul_add(scope.anchor.y, frame.origin.y),
        };
        let map = crate::turn::about(scope.degrees, pivot);
        for (_, rect) in &mut self.test_frames[scope.tests..] {
            *rect = crate::turn::bounds_of(*rect, map);
        }
        for rect in &mut self.text_frames[scope.texts..] {
            *rect = crate::turn::bounds_of(*rect, map);
        }
        let layer = DisplayList { commands: self.display.commands.split_off(scope.display) };
        let slot = crate::image_engine::FeedKey::effect(self.effects);
        self.effects += 1;
        if let Some(sprite) = crate::turn::paint(&layer, map, env, slot) {
            self.draw(sprite);
        }
    }

    /// Closes a filtered subtree: its commands become one picture, its
    /// colors through the filters, laid where they were. A custom box
    /// inside paints in that picture now.
    #[cfg(feature = "canvas")]
    fn filter_from(&mut self, scope: FilterScope, env: &LayoutEnv<'_>) {
        self.ink_since(scope.display, env);
        let layer = DisplayList { commands: self.display.commands.split_off(scope.display) };
        let slot = crate::image_engine::FeedKey::effect(self.effects);
        self.effects += 1;
        if let Some(sprite) = crate::color_filter::paint(&layer, &scope.filters, env, slot) {
            self.draw(sprite);
        }
        for custom in &mut self.customs[scope.customs..] {
            custom.slice = (scope.display, self.display.len());
        }
    }

    /// Turns the lines a ramp inks, from the `mark`-th on, into their
    /// pictures, in place.
    #[cfg(feature = "canvas")]
    fn ink_from(&mut self, mark: usize, env: &LayoutEnv<'_>) {
        for inked in self.inked.split_off(mark.min(self.inked.len())) {
            let Some(command) = self.display.commands.get(inked.index) else { continue };
            let alpha = match command {
                DrawCommand::TextLine { color, .. } | DrawCommand::TurnedText { color, .. } if inked.alpha > 0 => {
                    f64::from(color.a) / f64::from(inked.alpha)
                }
                _ => continue,
            };
            let slot = crate::image_engine::FeedKey::effect(self.effects);
            self.effects += 1;
            // a line with no ink (white space) has no picture, and paints
            // nothing as it is
            if let Some(picture) = crate::ink::paint(command, &inked.ramp, alpha, env, slot) {
                self.display.commands[inked.index] = picture;
            }
        }
    }

    /// Inks the lines at or past `display` before a picture of the
    /// subtree there is taken.
    #[cfg(feature = "canvas")]
    fn ink_since(&mut self, display: usize, env: &LayoutEnv<'_>) {
        let mark = self.inked.partition_point(|inked| inked.index < display);
        self.ink_from(mark, env);
    }

    /// Replace framework paint with its composite and rebind dependent ranges.
    /// Native hosts are paint barriers: each side stays on its original layer.
    #[cfg(feature = "canvas")]
    fn blur_from(&mut self, scope: BlurScope, viewport: Rect, env: &LayoutEnv<'_>) {
        self.ink_since(scope.display, env);
        let original = DisplayList {
            commands: self.display.commands.split_off(scope.display),
        };
        let boundaries: Vec<usize> = self.hosts[scope.hosts..]
            .iter()
            .map(|host| host.mark - scope.display)
            .chain(std::iter::once(original.len()))
            .collect();
        let mut start = 0;
        for (index, end) in boundaries.into_iter().enumerate() {
            // A native host can split an inner clip. Carry the open stack
            // into each segment and close it locally, without painting it.
            let mut clips = Vec::new();
            for command in &original.commands[..start] {
                match command {
                    DrawCommand::PushClip { .. } => clips.push(command.clone()),
                    DrawCommand::PopClip => {
                        clips.pop();
                    }
                    _ => {}
                }
            }
            let mut layer = DisplayList {
                commands: clips.clone(),
            };
            for command in &original.commands[start..end] {
                match command {
                    DrawCommand::PushClip { .. } => clips.push(command.clone()),
                    DrawCommand::PopClip => {
                        clips.pop();
                    }
                    _ => {}
                }
                layer.push(command.clone());
            }
            for _ in clips {
                layer.push(DrawCommand::PopClip);
            }
            let beneath = if layer
                .iter()
                .any(|command| matches!(command, DrawCommand::Backdrop { .. }))
            {
                self.display.clone()
            } else {
                DisplayList::default()
            };
            let slot = crate::image_engine::FeedKey::effect(self.effects);
            self.effects += 1;
            if let Some(image) = crate::blur::paint(&layer, &beneath, scope.radius, viewport, env, slot) {
                self.draw(image);
            }
            if let Some(host) = self.hosts.get_mut(scope.hosts + index) {
                host.mark = self.display.len();
            }
            start = end;
        }
        for custom in &mut self.customs[scope.customs..] {
            // There is no independent slice inside a composited group. Its
            // pixels move together; interaction still uses the original box.
            custom.slice = (scope.display, self.display.len());
        }
    }

    /// Is this box vertically FAR off the glass — a whole window away from the clip
    /// it stands under, and never less than 64 points? A quiet child of a
    /// stack that far out is left unplaced ([`Quiet`]). The distance is for
    /// what a box draws outside itself — a shadow, a badge hung on a corner,
    /// a child wider than its parent: the clip erases all of it, and a window
    /// away nothing of it could have reached.
    fn leaves_unplaced(&self, frame: Rect) -> bool {
        if self.keep_unseen || self.skip_display || self.dom.is_some() {
            return false;
        }
        self.clip.last().is_some_and(|clip| {
            // Text's horizontal paint reach is deliberately unbounded in
            // `may_reach`: a narrow frame does not clip a long line. A row
            // off either side must still place its children and let each
            // draw command decide whether it can reach the viewport.
            let far_y = clip.size.height.max(64.0);
            frame.origin.y + frame.size.height < clip.origin.y - far_y
                || frame.origin.y > clip.origin.y + clip.size.height + far_y
        })
    }

    /// Can nothing drawn between these two heights show? A text asks
    /// BEFORE it measures and breaks its lines: the rows of a long list
    /// that are off the glass pay for neither.
    fn hides_band(&self, top: Px, bottom: Px) -> bool {
        if self.skip_display || self.muted > 0 {
            return true;
        }
        if self.keep_unseen {
            return false;
        }
        let hidden = self.clip.last().is_some_and(|clip| {
            bottom <= clip.origin.y || top >= clip.origin.y + clip.size.height
        });
        if hidden {
            crate::stats::note_unseen();
        }
        hidden
    }

    /// The command carries the INTERSECTED window, the same rect the
    /// stack keeps. It used to carry this node's own box on the theory
    /// that every consumer rebuilds the stack and re-intersects — but the
    /// island carve deliberately does not (it re-wraps a lifted command
    /// in the clip commands that governed it where it stood), so a raw
    /// box wider than its scroll viewport let a lifted command paint far
    /// outside the region a reader ever saw it in. Intersection is
    /// idempotent and associative, so consumers that DO re-intersect land
    /// on the same integers either way; emitting the intersection is
    /// strictly narrowing, never a second semantics.
    fn push_clip(&mut self, rect: Rect, corner_radius: impl Into<Corners>) {
        let cut = |top: Option<&Rect>| match top {
            Some(top) => rect
                .intersection(*top)
                .unwrap_or(Rect { origin: rect.origin, size: Size::default() }),
            None => rect,
        };
        let clipped = cut(self.clip.last());
        let drawn = cut(self.drawn_clip.last().filter(|_| self.drawn_clip.len() > self.picture_floor));
        self.drawn_clip.push(drawn);
        // an EMPTY clip shows nothing, and says so once: everything under
        // it is muted, its own pair of commands included
        if !self.keep_unseen && clipped.is_empty() {
            self.muted += 1;
            self.clip.push(clipped);
            return;
        }
        if !self.skip_display && self.muted == 0 {
            self.display.push(DrawCommand::PushClip {
                rect: drawn,
                corner_radius: corner_radius.into(),
            });
        }
        self.clip.push(clipped);
    }

    fn pop_clip(&mut self) {
        self.drawn_clip.pop();
        let closed = self.clip.pop();
        if !self.keep_unseen && closed.is_some_and(|clip| clip.is_empty()) {
            self.muted = self.muted.saturating_sub(1);
            return;
        }
        if !self.skip_display && self.muted == 0 {
            self.display.push(DrawCommand::PopClip);
        }
    }

    /// Opens a box that shows no pixel — `.hidden()`. Muted like a box
    /// under an empty clip, and under one, so no hit inside it exists;
    /// but muted for EVERY reader, the one that keeps the unseen
    /// included: a hidden box is hidden by design, not by the glass.
    fn push_hidden(&mut self, at: Point) {
        self.muted += 1;
        self.push_clip(Rect { origin: at, size: Size::default() }, Corners::default());
    }

    fn pop_hidden(&mut self) {
        self.pop_clip();
        self.muted = self.muted.saturating_sub(1);
    }

    fn current_clip(&self) -> Option<Rect> {
        self.clip.last().copied()
    }

    /// A scrollbar's thumb joins the list like any fill; when the shell
    /// layers thumbs, the placement remembers where it stands.
    fn draw_thumb(&mut self, rect: Rect) {
        let at = self.display.len();
        self.draw(DrawCommand::FillRect {
            rect,
            color: crate::theme::current().scrollbar,
            corner_radius: Corners::all(SCROLLBAR_W / 2.0),
        });
        if self.thumb_layers && self.display.len() > at {
            self.thumb_marks.push(at);
        }
    }
}

impl Rect {
    /// A box of `width × height` centred on `center` — the box around a
    /// point a mark or a label stands on.
    pub fn around(center: Point, width: Px, height: Px) -> Rect {
        Rect {
            origin: Point { x: center.x - width * 0.5, y: center.y - height * 0.5 },
            size: Size { width, height },
        }
    }

    /// No area: nothing drawn under this clip reaches a pixel.
    pub fn is_empty(&self) -> bool {
        self.size.width <= 0.0 || self.size.height <= 0.0
    }

    pub fn contains(&self, x: Px, y: Px) -> bool {
        x >= self.origin.x
            && y >= self.origin.y
            && x < self.origin.x + self.size.width
            && y < self.origin.y + self.size.height
    }

    /// `None` = empty intersection.
    pub fn intersection(&self, other: Rect) -> Option<Rect> {
        let x0 = self.origin.x.max(other.origin.x);
        let y0 = self.origin.y.max(other.origin.y);
        let x1 = (self.origin.x + self.size.width).min(other.origin.x + other.size.width);
        let y1 = (self.origin.y + self.size.height).min(other.origin.y + other.size.height);
        (x1 > x0 && y1 > y0).then_some(Rect {
            origin: Point { x: x0, y: y0 },
            size: Size { width: x1 - x0, height: y1 - y0 },
        })
    }
}

/// The topmost target under the point — the key of the registered action.
pub fn hit_test(hits: &[(String, Rect)], x: Px, y: Px) -> Option<&str> {
    hits.iter()
        .rev()
        .find(|(_, rect)| rect.contains(x, y))
        .map(|(path, _)| path.as_str())
}

/// The last segment of a measurement probe's path. It is punctuation an
/// app cannot spell — `.id` rejects the brackets and the slash — so a
/// probe's record can never be confused with a boundary's.
pub(crate) const MEASURE_SEGMENT: &str = "/#measure";

/// [`MEASURE_SEGMENT`] for a probe that hears the whole frame
/// (`.on_frame`). A segment of its own: one view may carry both probes,
/// and each keeps its own address.
pub(crate) const FRAME_SEGMENT: &str = "/#frame";

thread_local! {
    /// Does the placement keep every text's frame? Off, a text costs
    /// what it always did.
    static TEXT_FRAMES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Keep every text's frame from the next pass on
/// ([`LayoutResult::text_frames`]) — a harness that tells the glyphs'
/// pixels from the rest turns it on before the first frame.
pub fn record_text_frames(on: bool) {
    TEXT_FRAMES.with(|flag| flag.set(on));
}

fn recording_text_frames() -> bool {
    TEXT_FRAMES.with(std::cell::Cell::get)
}

/// The absolute frames the placement pass produces, addressable by the
/// identity path of the boundaries.
#[derive(Default, Debug)]
pub struct Frames {
    /// A boundary lends its own name: a frame recorded costs a count, not a
    /// copy — every boundary of the page records one on every frame.
    entries: Vec<(Rc<str>, Rect)>,
}

impl Frames {
    fn record(&mut self, path: &Rc<str>, frame: Rect) {
        self.entries.push((Rc::clone(path), frame));
    }

    /// [`Self::record`] for a node whose name is not shared.
    fn record_named(&mut self, path: &str, frame: Rect) {
        self.entries.push((Rc::from(path), frame));
    }

    /// The probes' own frames — the entries a `Measured` node recorded,
    /// told apart by the segments only that node writes.
    pub(crate) fn measured(&self) -> impl Iterator<Item = (&str, &Rect)> {
        self.entries
            .iter()
            .filter(|(path, _)| path.ends_with(MEASURE_SEGMENT) || path.ends_with(FRAME_SEGMENT))
            .map(|(path, frame)| (&**path, frame))
    }


    /// The exact frame for the path (the first one, if repeated).
    pub fn get(&self, path: &str) -> Option<Rect> {
        self.entries
            .iter()
            .find(|(entry, _)| &**entry == path)
            .map(|(_, frame)| *frame)
    }

    /// The first frame whose path ends with the suffix — a short address
    /// for tests (`"CountryCell"` instead of the whole path).
    pub fn find(&self, suffix: &str) -> Option<Rect> {
        self.entries
            .iter()
            .find(|(entry, _)| entry.ends_with(suffix))
            .map(|(_, frame)| *frame)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, Rect)> {
        self.entries.iter().map(|(path, frame)| (&**path, *frame))
    }
}

/// A scrollbar's thumb taken out of the scene for the shell to show on a
/// layer of its own (`Runtime::set_thumb_layers`). A list that grows below
/// the fold changes nothing on screen but its thumb; with the thumb on a
/// layer the scene's list stays what it was, the presenter has no frame to
/// paint, and moving the layer is the whole of the change — the way the
/// platform's own scrollers move.
///
/// The rect the scene would have filled — window coordinates, top-left, in
/// points — and the colour its pixels would have had there: the thumb over
/// what it stands on, opaque.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Thumb {
    pub rect: Rect,
    pub color: Color,
    pub radius: Px,
}

/// The result of the full pass: the size the root answered, the frames,
/// the draw list and the interaction targets.
#[derive(Debug)]
pub struct LayoutResult {
    /// Every sited node the pass placed (`crate::provenance`), with its
    /// frame; empty unless the runtime recorded sites.
    pub sites: Vec<crate::provenance::SitePlacement>,
    pub(crate) focus_order: Vec<FocusStop>,
    /// The groups of `focus_order` that travel as one stop each.
    pub(crate) focus_groups: Vec<FocusGroup>,
    pub(crate) focus_floor: usize,
    pub(crate) focus_scope: Option<Rc<str>>,
    pub(crate) accessibility: Vec<crate::accessibility::Placed>,
    pub size: Size,
    pub frames: Frames,
    /// Every view a `.test_id(…)` names, with its frame in the window's
    /// coordinates — what a harness compares against another renderer.
    pub test_frames: Vec<(Rc<str>, Rect)>,
    /// Every text's frame, while [`record_text_frames`] is on — where a
    /// harness tells a glyph's pixels from the rest.
    pub text_frames: Vec<Rect>,
    pub display: DisplayList,
    pub hits: Vec<(String, Rect)>,
    pub scrolls: Vec<ScrollRegion>,
    pub fields: Vec<FieldPlacement>,
    pub splits: Vec<SplitPlacement>,
    /// The app's own boxes — the addresses an event resolves against.
    pub customs: Vec<CustomPlacement>,
    /// The native hosts — the boxes the shell mounts platform views
    /// over, each frame.
    pub hosts: Vec<HostPlacement>,
    /// Virtual windows that failed to cover the visible band this
    /// frame — the runtime re-materializes them in a follow-up pass.
    pub misses: Vec<String>,
    /// The hits whose hover changes the picture (indices into `hits`),
    /// and the groups whose hover does. A frame re-reads the pointer
    /// after its layout; it lays out again only when the target the
    /// pointer left, or the one it reached, is one of these.
    pub(crate) hover_sensitive: Vec<usize>,
    pub(crate) sensitive_groups: Vec<String>,
    /// The placed popovers, in paint order (last = topmost) — each one
    /// a suffix slice of `display`.
    pub overlays: Vec<OverlayPlacement>,
    /// The line the topmost modal layer drew — the pointer and the
    /// wheel do not look under it.
    pub modal_floor: Option<ModalFloor>,
    /// Window-drag regions — a press here with no interactive target
    /// drags the window on the desktop shell.
    pub drag_regions: Vec<Rect>,
    /// The window's own buttons on a scene-drawn bar, in paint order.
    pub control_regions: Vec<(WindowControl, Rect)>,
    /// Tooltip regions, OUTER before INNER and siblings in paint order
    /// — what the runtime's hover consults, walking back so the
    /// innermost of the topmost answers. Never a hit: a tooltip
    /// explains, it does not intercept.
    pub tooltips: Vec<TooltipRegion>,
    /// Context-menu regions, in the same order — what a right press
    /// consults.
    pub menus: Vec<MenuRegion>,
    /// Drag sources, in the same order — what a press arms.
    pub drag_sources: Vec<DragSourceRegion>,
    /// Drop targets, in the same order — what a live drag consults, by
    /// geometry, through every hover gate.
    ///
    /// The order is the one [`Placement::hits`] keeps and the only one
    /// that answers BOTH questions a pointer asks: an ancestor is
    /// recorded before the subtree it holds, so the reverse walk finds
    /// the innermost target; siblings keep paint order, so the one
    /// drawn later still wins where they overlap.
    pub drops: Vec<DropRegion>,
    /// The thumbs the shell shows on layers of its own, in paint order —
    /// empty unless it asked for them.
    pub thumbs: Vec<Thumb>,
}

/// Runs both phases from the root with the default environment — the
/// deterministic [`PixelFont`], a fresh cache, no scroll offsets (tests
/// and direct use; the `Runtime` builds the real env in
/// [`layout_with`]).
///
/// [`PixelFont`]: crate::text_engine::PixelFont
pub fn layout(root: &LayoutNode, proposal: Proposal) -> LayoutResult {
    layout_in(root, proposal, LayoutDirection::LeftToRight)
}

/// [`layout`], reading from the side `direction` says — the headless
/// door a right-to-left scene is proved through.
pub(crate) fn layout_in(
    root: &LayoutNode,
    proposal: Proposal,
    direction: LayoutDirection,
) -> LayoutResult {
    let engine = PixelFont;
    let images = RawImages::default();
    let cache = MeasureCache::default();
    let offsets = HashMap::default();
    let interaction = Interaction::default();
    let carets = HashMap::default();
    layout_with(
        root,
        proposal,
        LayoutEnv {
            text: &engine,
            images: &images,
            cache: &cache,
            scroll_offsets: &offsets,
            font: FontSpec::DEFAULT,
            line_height: None,
            line_limit: 0,
            text_align: None,
            direction,
            flips: false,
            stamp: FrameStamp::idle(&interaction, &carets),
            animator: None,
            anim: None,
            live: None,
            overlay_bounds: None,
            dialog_frames: None,
            scale: 1.0,
            touch: false,
            accessibility: false,
        },
    )
}

/// Runs both phases with the frame's environment.
pub fn layout_with(root: &LayoutNode, proposal: Proposal, env: LayoutEnv) -> LayoutResult {
    layout_with_insets(root, proposal, env, Edges::ZERO)
}

/// The window and the rect inside its safe area, for one pass.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct SafeFrame {
    pub(crate) window: Rect,
    pub(crate) safe: Rect,
}

impl SafeFrame {
    /// The frame grown back out to the window on every side where it
    /// meets the safe area's edge — the rule of `.ignores_safe_area()`.
    fn reclaim(self, frame: Rect) -> Rect {
        let touches = |a: Px, b: Px| (a - b).abs() < 0.5;
        let (left, top) = (frame.origin.x, frame.origin.y);
        let (right, bottom) = (left + frame.size.width, top + frame.size.height);
        let (safe_left, safe_top) = (self.safe.origin.x, self.safe.origin.y);
        let safe_right = safe_left + self.safe.size.width;
        let safe_bottom = safe_top + self.safe.size.height;
        let (window_left, window_top) = (self.window.origin.x, self.window.origin.y);
        let window_right = window_left + self.window.size.width;
        let window_bottom = window_top + self.window.size.height;
        let left = if touches(left, safe_left) { window_left } else { left };
        let top = if touches(top, safe_top) { window_top } else { top };
        let right = if touches(right, safe_right) { window_right } else { right };
        let bottom = if touches(bottom, safe_bottom) { window_bottom } else { bottom };
        Rect {
            origin: Point { x: left, y: top },
            size: Size { width: (right - left).max(0.0), height: (bottom - top).max(0.0) },
        }
    }
}

/// Both phases, with the window's insets: the root lays out INSIDE the
/// safe area — the proposal shrinks by the insets and the placement
/// starts at their corner — and every table the pass records stays in
/// window coordinates, so a hit-test needs no translation. Overlays
/// position inside the safe rect too. With [`Edges::ZERO`] this is
/// [`layout_with`], byte for byte.
pub fn layout_with_insets(
    root: &LayoutNode,
    proposal: Proposal,
    env: LayoutEnv,
    insets: Edges,
) -> LayoutResult {
    layout_placing(root, proposal, env, insets, true)
}

/// [`layout_with_insets`], and the choice of what the list keeps:
/// `keep_unseen` holds every draw command, what no pixel can show included
/// — a probe reads a page's words off the list. A shell's runtime drops
/// them (`Runtime::drop_unseen`).
pub(crate) fn layout_placing(
    root: &LayoutNode,
    proposal: Proposal,
    env: LayoutEnv,
    insets: Edges,
    keep_unseen: bool,
) -> LayoutResult {
    let inner = Proposal {
        width: proposal.width.map(|width| (width - insets.horizontal()).max(0.0)),
        height: proposal.height.map(|height| (height - insets.vertical()).max(0.0)),
    };
    let (size, fit) = crate::stats::time(crate::stats::Stage::Measure, || root.measure(inner, &env));
    // the root stands at the leading inset — the right one in a scene
    // that reads right to left, where a root wider than the window
    // spills LEFT, as a left-to-right one spills right
    let root_x = match inner.width {
        Some(width) if env.rtl() => insets.leading + (width - size.width),
        _ => insets.leading,
    };
    let safe = Rect { origin: Point { x: root_x, y: insets.top }, size };
    // the window: the proposal where it was proposed, the root's answer
    // plus the insets where it was open
    let window = Rect {
        origin: Point::default(),
        size: Size {
            width: proposal.width.unwrap_or(size.width + insets.horizontal()),
            height: proposal.height.unwrap_or(size.height + insets.vertical()),
        },
    };
    // popovers place AFTER the root: painted on top, hit first, free
    // of every scroll clip. Their default container is the WINDOW's
    // safe rect (the proposal), never the root's answer — a small scene
    // must not shrink the room a popover positions in.
    let container =
        Rect { origin: Point { x: insets.leading, y: insets.top }, size: insets.inset(window).size };
    let mut out = Placement {
        keep_unseen,
        accessibility_viewport: Some(window),
        thumb_layers: !keep_unseen && thumb_layers(),
        ..Placement::default()
    };
    out.safe = (insets != Edges::ZERO).then_some(SafeFrame { window, safe });
    crate::stats::time(crate::stats::Stage::Place, || root.place(safe, &fit, &env, &mut out));
    place_overlays(container, &env, &mut out);
    if crate::paranoid::on(crate::paranoid::SEEN) {
        // the claim of the cut: the list is the FULL list with what no
        // pixel can show taken out, and nothing else in the placement
        // moved. Place the opposite path too, compare the cut against the
        // full list's pure filter, and return the caller's original choice.
        let mut other = Placement {
            keep_unseen: !keep_unseen,
            accessibility_viewport: Some(window),
            thumb_layers: keep_unseen && thumb_layers(),
            safe: out.safe,
            ..Placement::default()
        };
        // the check places the scene again: its counts are nobody's
        let counted = crate::stats::snapshot();
        root.place(safe, &fit, &env, &mut other);
        place_overlays(container, &env, &mut other);
        crate::stats::restore(counted);
        let (full, cut) = if keep_unseen { (&out, &other) } else { (&other, &out) };
        assert_seen_placement(full, cut);
    }
    let thumbs = lift_thumbs(&mut out, &env);
    cover_islands(&mut out, &env);
    LayoutResult {
        size,
        accessibility: out.accessibility,
        sites: out.sites,
        focus_order: out.focus_order, focus_floor: out.focus_floor, focus_scope: out.focus_scope,
        focus_groups: out.focus_groups,
        frames: out.frames,
        test_frames: out.test_frames,
        text_frames: out.text_frames,
        display: out.display,
        hits: out.hits,
        scrolls: out.scrolls,
        fields: out.fields,
        splits: out.splits,
        customs: out.customs,
        hosts: out.hosts,
        misses: out.misses,
        hover_sensitive: out.hover_sensitive,
        sensitive_groups: out.sensitive_groups,
        overlays: out.overlays,
        modal_floor: out.modal_floor,
        drag_regions: out.drag_regions,
        control_regions: out.control_regions,
        tooltips: out.tooltips,
        menus: out.menus,
        drag_sources: out.drag_sources,
        drops: out.drops,
        thumbs,
    }
}

// A paint cut must preserve input ownership and placement geometry.
fn assert_seen_placement(full: &Placement, cut: &Placement) {
    let seen = full.display.seen_only();
    assert!(
        seen.as_slice() == cut.display.as_slice(),
        "paranoid(seen): the placement's cut and the filter of the full list differ — {} commands against {} (the full list holds {})",
        cut.display.len(),
        seen.len(),
        full.display.len(),
    );
    // a quiet child left unplaced records its own boundaries and not the
    // ones nested in it: the cut's frames are the full placement's, in
    // order, with some left out — never one moved, never one invented
    let mut all = full.frames.entries.iter();
    let frames_agree = cut.frames.entries.iter().all(|kept| all.any(|entry| entry == kept));
    // …and a hover group off the glass is not asked whether it paints a
    // hover nobody can give it
    let groups_agree = cut.sensitive_groups.iter().all(|group| full.sensitive_groups.contains(group));
    assert!(
        full.hits == cut.hits
            && frames_agree
            && groups_agree
            && full.scrolls.len() == cut.scrolls.len()
            && full.fields.len() == cut.fields.len()
            && full.focus_order == cut.focus_order
            && full.focus_groups == cut.focus_groups
            && full.focus_floor == cut.focus_floor
            && full.focus_scope == cut.focus_scope
            && full.customs.len() == cut.customs.len()
            && full.hosts.len() == cut.hosts.len()
            && full.tooltips.len() == cut.tooltips.len()
            && full.menus.len() == cut.menus.len()
            && full.drag_sources.len() == cut.drag_sources.len()
            && full.drops.len() == cut.drops.len()
            && full.overlays.len() == cut.overlays.len()
            && full.misses == cut.misses
            && full.drag_regions == cut.drag_regions
            && full.hover_sensitive == cut.hover_sensitive,
        "paranoid(seen): the cut moved something other than the draw list",
    );
}

/// The thumbs a layer of their own shows exactly as the scene would, taken
/// out of the list. A thumb qualifies when the window itself presents it
/// (before the first popover, which presents on a surface of its own), when
/// it stands whole inside the clip it was drawn under and clear of that
/// clip's rounded corners, when nothing painted after it reaches its pixels
/// — a layer sits above the whole scene, so whatever covered the thumb would
/// end up under it — and when what it stands on is ONE colour: the window's
/// floor, or fills that cover it whole. Its layer is then that colour with
/// the thumb blended over it, opaque, byte for byte the pixel the scene
/// would have painted; a translucent layer would be blended by the
/// compositor in a space of its own, a shade off the scene's. Glass painted
/// after a thumb disqualifies it (a pane samples the pixels around itself),
/// and so does any native host in the frame (its view stacks with the layers
/// by rules of its own). A thumb that does not qualify stays where it was
/// drawn.
///
/// The lifted commands leave the list, and every range kept into it — the
/// live boxes' slices, the popovers' — moves with them.
fn lift_thumbs(out: &mut Placement, env: &LayoutEnv<'_>) -> Vec<Thumb> {
    let marks = std::mem::take(&mut out.thumb_marks);
    if marks.is_empty() || !out.hosts.is_empty() {
        return Vec::new();
    }
    struct Candidate {
        at: usize,
        rect: Rect,
        color: Color,
        radius: Px,
        /// The thumb's pixels — along its length, and across it.
        along: (i64, i64),
        across: (i64, i64),
        vertical: bool,
        /// What it stands on, along its length: runs of one colour each.
        /// `None` once anything but fills across its whole width lands
        /// under it.
        ground: Option<Vec<(i64, i64, Color)>>,
        clear: bool,
    }
    // the GPU's own snap: each edge of the scaled rect rounded on its own
    let scale = env.scale.max(1.0);
    let snap = |rect: Rect| {
        (
            (rect.origin.x * scale).round() as i64,
            (rect.origin.y * scale).round() as i64,
            ((rect.origin.x + rect.size.width) * scale).round() as i64,
            ((rect.origin.y + rect.size.height) * scale).round() as i64,
        )
    };
    let end = out
        .overlays
        .first()
        .map_or(out.display.len(), |overlay| overlay.display.0)
        .min(out.display.len());
    let commands = &out.display.as_slice()[..end];
    let floor = crate::theme::canvas();
    // a lifted thumb is an OPAQUE layer, the floor with the thumb blended
    // over it. Over a canvas that is not solid, the canvas of a window
    // that stands on a blur, that layer would hide what the window lets
    // through; the thumb stays in the scene. (A knockout under a thumb
    // is not a fill, so the scan below already refuses it.)
    if floor.a != 255 {
        return Vec::new();
    }
    let mut candidates: Vec<Candidate> = marks
        .iter()
        .filter(|&&at| at < end)
        .filter_map(|&at| match &commands[at] {
            DrawCommand::FillRect { rect, color, corner_radius } => {
                let pixels = snap(*rect);
                let vertical = rect.size.height >= rect.size.width;
                let (along, across) = if vertical {
                    ((pixels.1, pixels.3), (pixels.0, pixels.2))
                } else {
                    ((pixels.0, pixels.2), (pixels.1, pixels.3))
                };
                Some(Candidate {
                    at,
                    rect: *rect,
                    color: *color,
                    radius: corner_radius.max(),
                    along,
                    across,
                    vertical,
                    ground: Some(vec![(along.0, along.1, floor)]),
                    clear: true,
                })
            }
            _ => None,
        })
        .collect();
    let customs = &out.customs;
    let carved =
        |index: usize| customs.iter().any(|custom| index >= custom.slice.0 && index < custom.slice.1);
    let mut clips: Vec<(Rect, Corners)> = Vec::new();
    for (index, command) in commands.iter().enumerate() {
        match command {
            DrawCommand::PushClip { rect, corner_radius } => {
                clips.push((*rect, *corner_radius));
                continue;
            }
            DrawCommand::PopClip => {
                clips.pop();
                continue;
            }
            _ => {}
        }
        let clip = clips.last().map(|(rect, _)| *rect);
        for candidate in candidates.iter_mut().filter(|candidate| candidate.clear) {
            let thumb = candidate.rect;
            // whole inside the clip and clear of every curve over it
            let open = || {
                clip.is_none_or(|clip| rect_within(thumb, clip))
                    && clips.iter().all(|(rect, corners)| clear_of_corners(thumb, *rect, *corners))
            };
            if index == candidate.at {
                let one = candidate.ground.as_ref().is_some_and(|runs| runs.len() == 1);
                candidate.clear = one && open() && !carved(index);
                continue;
            }
            // a pane after the thumb samples around itself
            if index > candidate.at && matches!(command, DrawCommand::Backdrop { .. }) {
                candidate.clear = false;
                continue;
            }
            let target = match clip {
                Some(clip) => match thumb.intersection(clip) {
                    Some(target) => target,
                    None => continue,
                },
                None => thumb,
            };
            if !reaches(command, target, env) {
                continue;
            }
            if index > candidate.at {
                // painted over it
                candidate.clear = false;
                continue;
            }
            // under it: a fill across its whole width paints a stretch of
            // its length; anything else mixes what it stands on
            let crossed = match command {
                DrawCommand::FillRect { rect, color, corner_radius }
                    if clips.iter().all(|(rect, corners)| clear_of_corners(thumb, *rect, *corners))
                        && clear_of_corners(thumb, *rect, *corner_radius) =>
                {
                    let fill = snap(*rect);
                    let fill = match clip.map(snap) {
                        Some(cut) => (fill.0.max(cut.0), fill.1.max(cut.1), fill.2.min(cut.2), fill.3.min(cut.3)),
                        None => fill,
                    };
                    let (along, across) = if candidate.vertical {
                        ((fill.1, fill.3), (fill.0, fill.2))
                    } else {
                        ((fill.0, fill.2), (fill.1, fill.3))
                    };
                    let touches = along.0 < candidate.along.1
                        && along.1 > candidate.along.0
                        && across.0 < candidate.across.1
                        && across.1 > candidate.across.0;
                    if !touches {
                        continue;
                    }
                    (across.0 <= candidate.across.0 && across.1 >= candidate.across.1)
                        .then_some((along, *color))
                }
                _ => None,
            };
            match (crossed, candidate.ground.as_mut()) {
                (Some(((from, to), color)), Some(runs)) => paint_runs(runs, from, to, color),
                _ => {
                    candidate.ground = None;
                    candidate.clear = false;
                }
            }
        }
    }
    candidates.retain(|candidate| candidate.clear);
    if candidates.is_empty() {
        return Vec::new();
    }
    let lifted: Vec<usize> = candidates.iter().map(|candidate| candidate.at).collect();
    out.display.remove_sorted(&lifted);
    let moved = |index: usize| index - lifted.partition_point(|&at| at < index);
    for custom in &mut out.customs {
        custom.slice = (moved(custom.slice.0), moved(custom.slice.1));
    }
    for overlay in &mut out.overlays {
        overlay.display = (moved(overlay.display.0), moved(overlay.display.1));
    }
    candidates
        .into_iter()
        .map(|candidate| Thumb {
            rect: candidate.rect,
            color: blend(
                candidate.ground.and_then(|runs| runs.first().map(|run| run.2)).unwrap_or(floor),
                candidate.color,
            ),
            radius: candidate.radius,
        })
        .collect()
}

/// Marks the live boxes and overlays that paint after them reaches. Each
/// presents on a surface of its own, and the shell stacks that surface
/// ABOVE the whole window: a sheet laid over a looping sky would sink
/// under the sky's layer, a card laid over an editor would show its caret
/// through. Such a box is `covered` and stays in the scene, where the
/// list's order is the truth; its clock steps repaint the frame.
///
/// The reach is honest, not a superset: a rect by its box (a stroke and a
/// shadow by their spread), a line of text by its measured box, each cut
/// by the clip it was drawn under. A superset would cost the common case,
/// a spinner with its label beside it, its surface. Only what the window
/// presents counts: a popover paints on a surface above the island anyway.
fn cover_islands(out: &mut Placement, env: &LayoutEnv<'_>) {
    // (the box's index, where its slice ends, what it shows)
    let mut islands: Vec<(usize, usize, Rect)> = out
        .customs
        .iter()
        .enumerate()
        .filter(|(_, custom)| custom.is_island())
        .map(|(index, custom)| (index, custom.slice.1, custom.shown()))
        .collect();
    let Some(first) = islands.iter().map(|(_, after, _)| *after).min() else { return };
    let window_end = out.overlays.first().map_or(out.display.len(), |overlay| overlay.display.0);
    let mut clips: Vec<Option<Rect>> = Vec::new();
    for (index, command) in out.display.iter().enumerate().take(window_end) {
        match command {
            DrawCommand::PushClip { rect, .. } => {
                let cut = match clips.last() {
                    Some(top) => top.and_then(|top| top.intersection(*rect)),
                    None => Some(*rect),
                };
                clips.push(cut);
            }
            DrawCommand::PopClip => {
                clips.pop();
            }
            _ if index >= first => {
                let Some(reach) = painted_reach(command, env) else { continue };
                let reach = match clips.last() {
                    Some(top) => match top.and_then(|top| top.intersection(reach)) {
                        Some(reach) => reach,
                        None => continue,
                    },
                    None => reach,
                };
                let customs = &mut out.customs;
                islands.retain(|&(owner, after, shown)| {
                    let hit = index >= after && shown.intersection(reach).is_some_and(|hit| !hit.is_empty());
                    customs[owner].covered |= hit;
                    !hit
                });
                if islands.is_empty() {
                    return;
                }
            }
            _ => {}
        }
    }
}

/// The box a command's pixels can land in, in logical points — `None`
/// for a clip, which paints nothing. Text is measured: a line's raster is
/// blitted from its origin's column rightwards, so its box starts exactly
/// at the origin (a label that abuts a spinner does not reach it), and a
/// point of slack on the other three sides covers the raster's ceilings
/// and a glyph that overhangs its advance.
fn painted_reach(command: &DrawCommand, env: &LayoutEnv<'_>) -> Option<Rect> {
    let around = |rect: &Rect, reach: Px| Rect {
        origin: Point { x: rect.origin.x - reach, y: rect.origin.y - reach },
        size: Size { width: rect.size.width + 2.0 * reach, height: rect.size.height + 2.0 * reach },
    };
    match command {
        DrawCommand::FillRect { rect, .. }
        | DrawCommand::Knockout { rect, .. }
        | DrawCommand::Gradient { rect, .. }
        | DrawCommand::Backdrop { rect, .. }
        | DrawCommand::Image { rect, .. } => Some(*rect),
        // a stroke straddles its edge and a shadow spreads; the point
        // of anti-aliasing is the floor of both, as the damage diff keeps it
        DrawCommand::StrokeRect { rect, width, .. } => Some(around(rect, (width / 2.0).max(1.0))),
        DrawCommand::Shadow { rect, radius, .. } => Some(around(rect, radius.max(1.0))),
        DrawCommand::Sprite { rect, transform, .. } => Some(around(&transform.bounds(*rect), 1.0)),
        DrawCommand::TextLine { origin, content, range, font, .. } => {
            let metrics = env.cache.get_or_measure(&content[range.0..range.1], font, env.text);
            Some(Rect {
                origin: Point { x: origin.x, y: origin.y - 1.0 },
                size: Size { width: metrics.width + 1.0, height: metrics.height() + 2.0 },
            })
        }
        // a turned line reads away from its pivot in any of three
        // directions: the point of slack goes all the way round
        DrawCommand::TurnedText { pivot, content, range, font, turn, .. } => {
            let metrics = env.cache.get_or_measure(&content[range.0..range.1], font, env.text);
            Some(around(&turn.line_box(*pivot, &metrics), 1.0))
        }
        DrawCommand::PushClip { .. } | DrawCommand::PopClip => None,
    }
}

/// A fill over the stretch `from..to` of a thumb's length: the runs under
/// it take its colour (blended, when it is translucent), and neighbours of
/// one colour merge — one run left is one ground.
fn paint_runs(runs: &mut Vec<(i64, i64, Color)>, from: i64, to: i64, ink: Color) {
    let mut painted = Vec::with_capacity(runs.len() + 2);
    for &(start, end, under) in runs.iter() {
        let (low, high) = (start.max(from), end.min(to));
        if low >= high {
            painted.push((start, end, under));
            continue;
        }
        if start < low {
            painted.push((start, low, under));
        }
        painted.push((low, high, if ink.a == 255 { ink } else { blend(under, ink) }));
        if high < end {
            painted.push((high, end, under));
        }
    }
    painted.dedup_by(|later, earlier| {
        let joins = earlier.2 == later.2 && earlier.1 == later.0;
        if joins {
            earlier.1 = later.1;
        }
        joins
    });
    *runs = painted;
}

/// Can `command` put ink inside `target`? [`DrawCommand::may_reach`], with
/// two answers made exact: a line of text reaches as far as it measures, not
/// to the window's edge, and a stroke paints its band, not the box inside it.
fn reaches(command: &DrawCommand, target: Rect, env: &LayoutEnv<'_>) -> bool {
    if !command.may_reach(target) {
        return false;
    }
    match command {
        DrawCommand::TextLine { origin, content, range, font, .. } => {
            let metrics = env.cache.get_or_measure(&content[range.0..range.1], font, env.text);
            // two points of slack each way: measure and raster round apart
            let ink = Rect {
                origin: Point { x: origin.x - 2.0, y: origin.y - 2.0 },
                size: Size { width: metrics.width + 4.0, height: metrics.height() + 4.0 },
            };
            ink.intersection(target).is_some()
        }
        DrawCommand::StrokeRect { rect, width, corner_radius, .. } => {
            let inset = width / 2.0 + 1.0;
            let inner = Rect {
                origin: Point { x: rect.origin.x + inset, y: rect.origin.y + inset },
                size: Size {
                    width: rect.size.width - 2.0 * inset,
                    height: rect.size.height - 2.0 * inset,
                },
            };
            inner.is_empty()
                || !rect_within(target, inner)
                || !clear_of_corners(target, *rect, *corner_radius)
        }
        _ => true,
    }
}

/// `over` painted on `ground` the way the GPU blends a fill: straight
/// alpha, rounded to the byte — the scene's own pixel.
fn blend(ground: Color, over: Color) -> Color {
    let alpha = over.a as u32;
    let mix = |under: u8, ink: u8| ((ink as u32 * alpha + under as u32 * (255 - alpha) + 127) / 255) as u8;
    Color { r: mix(ground.r, over.r), g: mix(ground.g, over.g), b: mix(ground.b, over.b), a: 255 }
}

/// Is `inner` whole inside `outer`?
fn rect_within(inner: Rect, outer: Rect) -> bool {
    inner.origin.x >= outer.origin.x
        && inner.origin.y >= outer.origin.y
        && inner.origin.x + inner.size.width <= outer.origin.x + outer.size.width
        && inner.origin.y + inner.size.height <= outer.origin.y + outer.size.height
}

/// Does `rect` stay out of the squares a rounded clip cuts its corners
/// from? Inside them the curve may take pixels the rect would paint.
fn clear_of_corners(rect: Rect, clip: Rect, corners: Corners) -> bool {
    if corners.is_zero() {
        return true;
    }
    let (left, top) = (clip.origin.x, clip.origin.y);
    let (right, bottom) = (left + clip.size.width, top + clip.size.height);
    let squares = [
        (corners.top_left, left, top, left + corners.top_left, top + corners.top_left),
        (corners.top_right, right - corners.top_right, top, right, top + corners.top_right),
        (
            corners.bottom_right,
            right - corners.bottom_right,
            bottom - corners.bottom_right,
            right,
            bottom,
        ),
        (corners.bottom_left, left, bottom - corners.bottom_left, left + corners.bottom_left, bottom),
    ];
    let (x0, y0) = (rect.origin.x, rect.origin.y);
    let (x1, y1) = (x0 + rect.size.width, y0 + rect.size.height);
    squares.iter().all(|&(radius, sx0, sy0, sx1, sy1)| {
        radius <= 0.0 || x1 <= sx0 || x0 >= sx1 || y1 <= sy0 || y0 >= sy1
    })
}

/// Runs both phases WITH the Dom capture on: the same walk, plus the
/// semantic scene collected on the way ([`crate::dom`]). The regular
/// [`layout_with`] never pays for the sink.
pub fn layout_dom(
    root: &LayoutNode,
    proposal: Proposal,
    env: LayoutEnv,
    collect_display: bool,
) -> (LayoutResult, crate::dom::DomNode) {
    let (size, fit) = root.measure(proposal, &env);
    let mut out = Placement {
        accessibility_viewport: Some(window_bounds(proposal, size)),
        dom: Some(crate::dom::DomCapture::new(size)),
        skip_display: !collect_display,
        keep_unseen: true,
        ..Placement::default()
    };
    root.place(Rect { origin: Point::default(), size }, &fit, &env, &mut out);
    // the capture is still open at the root here, so every popover
    // mounts as the root's LAST child — outside every scroll element,
    // stacked on top by document order: the portal, by construction
    place_overlays(window_bounds(proposal, size), &env, &mut out);
    let scene = out.dom.take().expect("the capture stays for the whole walk").finish();
    (
        LayoutResult {
            size,
            accessibility: out.accessibility,
            sites: out.sites,
        focus_order: out.focus_order, focus_floor: out.focus_floor, focus_scope: out.focus_scope,
            focus_groups: out.focus_groups,
            frames: out.frames,
            test_frames: out.test_frames,
            text_frames: out.text_frames,
            display: out.display,
            hits: out.hits,
            scrolls: out.scrolls,
            fields: out.fields,
            splits: out.splits,
            customs: out.customs,
            hosts: out.hosts,
            misses: out.misses,
                hover_sensitive: out.hover_sensitive,
            sensitive_groups: out.sensitive_groups,
            overlays: out.overlays,
            modal_floor: out.modal_floor,
            drag_regions: out.drag_regions,
            control_regions: out.control_regions,
            tooltips: out.tooltips,
            menus: out.menus,
            drag_sources: out.drag_sources,
            drops: out.drops,
            thumbs: Vec::new(),
        },
        scene,
    )
}

/// The image's answer to a proposal. Not decoded yet (`None`
/// dimensions) answers zero on every path — the layout reflows when the
/// platform reports in.
fn image_size(
    intrinsic: Option<(u32, u32)>,
    resizable: bool,
    fit: Option<ContentMode>,
    proposal: Proposal,
) -> Size {
    let Some((width, height)) = intrinsic else {
        return Size::default();
    };
    let (width, height) = (width as Px, height as Px);
    if !resizable {
        // 1 pixel = 1 point in v1 — the browser's own default contract
        return Size { width, height };
    }
    match fit {
        // contain: the largest rect with the intrinsic ratio inside the
        // proposed box; one open axis derives from the other
        Some(ContentMode::Fit) => {
            let scale = match (proposal.width, proposal.height) {
                (Some(pw), Some(ph)) => (pw / width).min(ph / height),
                (Some(pw), None) => pw / width,
                (None, Some(ph)) => ph / height,
                (None, None) => 1.0,
            }
            .max(0.0);
            Size { width: width * scale, height: height * scale }
        }
        // cover (`Fill`) and plain stretch both answer the box EXACTLY;
        // an open axis falls back to the intrinsic length
        Some(ContentMode::Fill) | None => Size {
            width: proposal.width.unwrap_or(width).max(0.0),
            height: proposal.height.unwrap_or(height).max(0.0),
        },
    }
}

/// The window rect overlays position against when no explicit bounds
/// are set: the PROPOSAL when the axis was proposed, the root's answer
/// where it was open.
fn window_bounds(proposal: Proposal, size: Size) -> Rect {
    Rect {
        origin: Point::default(),
        size: Size {
            width: proposal.width.unwrap_or(size.width),
            height: proposal.height.unwrap_or(size.height),
        },
    }
}

/// The gap between an anchor and its popover, logical px — fixed in
/// v1 (a knob waits for a real need).
const OVERLAY_GAP: Px = 6.0;

/// How many queued overlays one pass resolves — nested popovers queue
/// while their parent places; the cap is the livelock guard.
const OVERLAY_CAP: usize = 8;

/// The popover frame for one anchor: the preferred side first, the
/// FLIP when it has no room, the roomier side when neither fits — and
/// a final clamp into the container on both axes. The size never
/// shrinks here (the measure already capped it at the container).
fn anchored_frame(anchor: Rect, side: Side, size: Size, container: Rect) -> Rect {
    let origin_for = |side: Side| -> Point {
        match side {
            Side::Bottom => Point {
                x: anchor.origin.x + (anchor.size.width - size.width) / 2.0,
                y: anchor.origin.y + anchor.size.height + OVERLAY_GAP,
            },
            Side::Top => Point {
                x: anchor.origin.x + (anchor.size.width - size.width) / 2.0,
                y: anchor.origin.y - OVERLAY_GAP - size.height,
            },
            Side::Trailing => Point {
                x: anchor.origin.x + anchor.size.width + OVERLAY_GAP,
                y: anchor.origin.y + (anchor.size.height - size.height) / 2.0,
            },
            Side::Leading => Point {
                x: anchor.origin.x - OVERLAY_GAP - size.width,
                y: anchor.origin.y + (anchor.size.height - size.height) / 2.0,
            },
        }
    };
    // room on the MAIN axis only — the cross axis always clamps
    let fits = |side: Side| -> bool {
        let origin = origin_for(side);
        match side {
            Side::Top | Side::Bottom => {
                origin.y >= container.origin.y
                    && origin.y + size.height <= container.origin.y + container.size.height
            }
            Side::Leading | Side::Trailing => {
                origin.x >= container.origin.x
                    && origin.x + size.width <= container.origin.x + container.size.width
            }
        }
    };
    let chosen = if fits(side) {
        side
    } else if fits(side.opposite()) {
        side.opposite()
    } else {
        // neither fits whole: the roomier side keeps more visible
        let room = |side: Side| -> Px {
            match side {
                Side::Bottom => {
                    container.origin.y + container.size.height
                        - (anchor.origin.y + anchor.size.height)
                }
                Side::Top => anchor.origin.y - container.origin.y,
                Side::Trailing => {
                    container.origin.x + container.size.width
                        - (anchor.origin.x + anchor.size.width)
                }
                Side::Leading => anchor.origin.x - container.origin.x,
            }
        };
        if room(side) >= room(side.opposite()) { side } else { side.opposite() }
    };
    let origin = origin_for(chosen);
    let clamp = |value: Px, low: Px, high: Px| value.min(high).max(low);
    Rect {
        origin: Point {
            x: clamp(
                origin.x,
                container.origin.x,
                container.origin.x + (container.size.width - size.width).max(0.0),
            ),
            y: clamp(
                origin.y,
                container.origin.y,
                container.origin.y + (container.size.height - size.height).max(0.0),
            ),
        },
        size,
    }
}

/// Drains the overlay queue AFTER the root placed: every popover
/// measures against the container, resolves its side and lands at the
/// END of the display list — on top by paint order, hit-priority by
/// position, outside every clip (the stack is empty here), and inside
/// the still-open Dom root (the portal). A popover opened inside a
/// popover queues during its parent's place and drains in the same
/// loop.
/// The path every shell recognizes as the tooltip's — the mac child
/// panel pools by it; the dismissal doors leave it alone (a tooltip
/// never eats a click, hover-out is its whole life).
pub const TOOLTIP_PATH: &str = "bunny.tooltip";

/// The context menu's overlay path — pooled like a popover's panel,
/// but the RUNTIME owns its doors, not the reconciler.
pub const MENU_PATH: &str = "bunny.menu";

/// The drag label's overlay path — the chip that follows the cursor.
pub const DRAG_LABEL_PATH: &str = "bunny.drag";

/// The row index under a point inside an open menu's frame — `None`
/// on padding, a divider, or outside. The runtime maps a press or a
/// move through this; the panel painted THESE rows, so the two agree:
/// both walk the thread's [`crate::theme::menu_look`].
pub(crate) fn menu_row_at(
    frame: Rect,
    entries: &[Option<Arc<str>>],
    x: Px,
    y: Px,
) -> Option<usize> {
    if !frame.contains(x, y) {
        return None;
    }
    let look = crate::theme::menu_look();
    let mut top = frame.origin.y + look.padding;
    for (index, entry) in entries.iter().enumerate() {
        let height = if entry.is_some() {
            look.row_height
        } else {
            look.divider_height
        };
        if y >= top && y < top + height {
            return entry.as_ref().map(|_| index);
        }
        top += height;
    }
    None
}

/// The menu panel: a themed card of rows, shaped the platform's way
/// ([`crate::theme::MenuLook`]). The hovered row is the STAMP's (the
/// runtime tracks it, so the pixel modes highlight), and each row also
/// declares its CSS hover — the element mode gets the same highlight
/// with zero patches, its own way.
fn menu_node(open: &MenuOpen, env: &LayoutEnv<'_>) -> LayoutNode {
    let theme = crate::theme::current();
    let look = crate::theme::menu_look();
    let (lit, lit_ink) = if look.accent_highlight {
        (theme.accent, Some(Color::WHITE))
    } else {
        (theme.row_hover, None)
    };
    let mut rows: Vec<LayoutNode> = Vec::with_capacity(open.entries.len());
    for (index, entry) in open.entries.iter().enumerate() {
        match entry {
            Some(label) => {
                let hovered = open.hovered == Some(index);
                let row = LayoutNode::Styled {
                    props: VisualProps {
                        background: hovered.then_some(lit),
                        background_hovered: Some(lit),
                        foreground: if hovered {
                            lit_ink.or(Some(theme.fg))
                        } else {
                            Some(theme.fg)
                        },
                        foreground_hovered: lit_ink,
                        corner_radius: Some(Corners::all(look.highlight_radius)),
                        ..VisualProps::default()
                    }
                    .shared(),
                    child: Box::new(LayoutNode::Frame {
                        width: None,
                        height: Some(look.row_height),
                        align: CrossAlign::Center,
                        vertical: CrossAlign::Center,
                        child: Box::new(LayoutNode::Stack {
                            axis: Axis::Horizontal,
                            spacing: 0.0,
                            align: CrossAlign::Center,
                            children: vec![
                                LayoutNode::Padding {
                                    edges: Edges {
                                        top: 0.0,
                                        bottom: 0.0,
                                        leading: look.text_inset,
                                        trailing: look.text_inset,
                                    },
                                    child: Box::new(LayoutNode::Text {
                                        content: label.clone().into(),
                                        highlights: None,
                                        truncation: None,
                                        hints: ElementHints::default(),
                                        action: None,
                                    }),
                                },
                                LayoutNode::Spacer,
                            ],
                            hints: ElementHints::default(),
                            action: None,
                        }),
                    }),
                    hints: ElementHints::default(),
                    action: None,
                };
                rows.push(LayoutNode::Padding {
                    edges: Edges {
                        top: 0.0,
                        bottom: 0.0,
                        leading: look.inset,
                        trailing: look.inset,
                    },
                    child: Box::new(row),
                });
            }
            None => {
                // the quiet line between groups: a hairline, inset to the words
                let side = look.inset + look.text_inset;
                let rule = (look.divider_height - 1.0) / 2.0;
                rows.push(LayoutNode::Frame {
                    width: None,
                    height: Some(look.divider_height),
                    align: CrossAlign::Center,
                    vertical: CrossAlign::Center,
                    child: Box::new(LayoutNode::Padding {
                        edges: Edges {
                            top: rule,
                            bottom: rule,
                            leading: side,
                            trailing: side,
                        },
                        // a Rectangle in the border's ink: Fill would paint
                        // the opaque house gray over it
                        child: Box::new(LayoutNode::Styled {
                            props: VisualProps {
                                foreground: Some(theme.border),
                                ..VisualProps::default()
                            }
                            .shared(),
                            child: Box::new(LayoutNode::Rectangle),
                            hints: ElementHints::default(),
                            action: None,
                        }),
                    }),
                });
            }
        }
    }
    let _ = env;
    let glass = look.material.map(|material| {
        let canvas = theme.canvas;
        let luma =
            299 * u32::from(canvas.r) + 587 * u32::from(canvas.g) + 114 * u32::from(canvas.b);
        let dark = luma < 128_000;
        let veil = if dark {
            material.veil.1
        } else {
            material.veil.0
        };
        let glass = Glass::regular()
            .blur(material.blur)
            .tint(theme.panel.with_alpha(veil))
            .saturation(material.saturation);
        if material.lens {
            glass
        } else {
            glass
                .refraction(0.0, 0.0)
                .highlight(Color::WHITE.with_alpha(0), 0.0, 0.0)
        }
    });
    LayoutNode::Styled {
        props: VisualProps {
            background: if glass.is_some() {
                None
            } else {
                Some(theme.panel)
            },
            glass,
            border: Some((theme.border, 1.0)),
            corner_radius: Some(Corners::all(look.radius)),
            shadow: Some((
                look.shadow,
                Color {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 80,
                },
            )),
            clip: true,
            font: FontPatch {
                size: Some(13.0),
                ..FontPatch::default()
            },
            ..VisualProps::default()
        }
        .shared(),
        child: Box::new(LayoutNode::Padding {
            edges: Edges {
                top: look.padding,
                bottom: look.padding,
                leading: 0.0,
                trailing: 0.0,
            },
            child: Box::new(LayoutNode::Stack {
                axis: Axis::Vertical,
                spacing: 0.0,
                align: CrossAlign::Start,
                children: rows,
                hints: ElementHints::default(),
                action: None,
            }),
        }),
        hints: ElementHints::default(),
        action: None,
    }
}

/// The menu frame: the panel hangs down-right of the press, flips up
/// or left when the container has no room, and clamps like everything
/// anchored.
fn menu_frame(at: Point, size: Size, container: Rect, rtl: bool) -> Rect {
    // down-right of the press, or down-LEFT in a right-to-left scene;
    // either flips to the other side when its own has no room
    let mut x = if rtl { at.x - size.width } else { at.x };
    let mut y = at.y;
    if y + size.height > container.origin.y + container.size.height {
        y = at.y - size.height;
    }
    if rtl {
        if x < container.origin.x {
            x = at.x;
        }
    } else if x + size.width > container.origin.x + container.size.width {
        x = at.x - size.width;
    }
    let clamp = |value: Px, low: Px, high: Px| value.min(high).max(low);
    Rect {
        origin: Point {
            x: clamp(
                x,
                container.origin.x,
                container.origin.x + (container.size.width - size.width).max(0.0),
            ),
            y: clamp(
                y,
                container.origin.y,
                container.origin.y + (container.size.height - size.height).max(0.0),
            ),
        },
        size,
    }
}

/// The framework-drawn bubble: a small inverted label. The theme's
/// ink becomes the ground and the canvas becomes the text — legible
/// on both themes without a token of its own.
fn tooltip_node(text: Arc<str>) -> LayoutNode {
    let theme = crate::theme::current();
    LayoutNode::Styled {
        props: VisualProps {
            background: Some(Color { a: 242, ..theme.fg }),
            foreground: Some(theme.canvas),
            corner_radius: Some(Corners::all(5.0)),
            shadow: Some((10.0, Color { r: 0, g: 0, b: 0, a: 90 })),
            font: FontPatch { size: Some(11.0), ..FontPatch::default() },
            ..VisualProps::default()
        }
        .shared(),
        child: Box::new(LayoutNode::Padding {
            edges: Edges { top: 3.0, trailing: 7.0, bottom: 4.0, leading: 7.0 },
            child: Box::new(LayoutNode::Text {
                content: text.into(),
                highlights: None,
                truncation: None,
                hints: ElementHints::default(),
                action: None,
            }),
        }),
        hints: ElementHints::default(),
        action: None,
    }
}

fn place_overlays(viewport: Rect, env: &LayoutEnv<'_>, out: &mut Placement) {
    let container = env.overlay_bounds.unwrap_or(viewport);
    let mut placed = 0;
    while !out.overlay_queue.is_empty() && placed < OVERLAY_CAP {
        placed += 1;
        let queued = out.overlay_queue.remove(0);
        // the overlay reads the way its anchor did, not the way the root
        // does: a popover of a right-to-left island lays out from the
        // right inside a scene that reads from the left
        let env = &LayoutEnv { direction: queued.direction, ..*env };
        let proposal = Proposal {
            width: Some(container.size.width),
            height: Some(container.size.height),
        };
        // a sheet is measured against the WINDOW; a popover may leave it
        let room = match queued.side {
            Some(_) => container,
            None => viewport,
        };
        // a dialog rides the frame its WINDOW is at: the shell holds
        // it (`Runtime::set_dialog_frame`) and the user drags, resizes
        // or zooms it there. On the first open nothing is held and it
        // centres at its opening size — the floor, unless the spec
        // names a larger one — exactly the sheet it degrades to on
        // shells without windows. Its content is measured with the
        // frame's OWN proposal — the window drives, the content
        // follows — never the other way around.
        let window_frame = match (&queued.side, &queued.surface) {
            (None, OverlaySurface::Window(spec)) => {
                let held = env
                    .dialog_frames
                    .and_then(|frames| frames.get(&queued.path));
                Some(match held {
                    Some(frame) => Rect {
                        origin: frame.origin,
                        size: Size {
                            width: frame.size.width.max(spec.min.width),
                            height: frame.size.height.max(spec.min.height),
                        },
                    },
                    None => {
                        let open = spec.opening_size();
                        Rect {
                            origin: Point {
                                x: room.origin.x
                                    + window_offset(room.size.width, open.width, CrossAlign::Center),
                                y: room.origin.y
                                    + window_offset(
                                        room.size.height,
                                        open.height,
                                        CrossAlign::Center,
                                    ),
                            },
                            size: open,
                        }
                    }
                })
            }
            // an alert has ONE size, and it is its content's: the height
            // it asks for at the spec's width, on every pass — whatever
            // the window last reported. Only the ORIGIN is the window's
            // (the reader may drag an alert; nothing resizes one), and
            // a first open centres it like the sheet it degrades to.
            (None, OverlaySurface::Alert(spec)) => {
                let (natural, _) = queued
                    .node
                    .measure(Proposal { width: Some(spec.width), height: None }, env);
                let size = Size { width: spec.width, height: natural.height };
                let held = env
                    .dialog_frames
                    .and_then(|frames| frames.get(&queued.path));
                Some(Rect {
                    origin: held.map_or_else(
                        || Point {
                            x: room.origin.x
                                + window_offset(room.size.width, size.width, CrossAlign::Center),
                            y: room.origin.y
                                + window_offset(room.size.height, size.height, CrossAlign::Center),
                        },
                        |frame| frame.origin,
                    ),
                    size,
                })
            }
            _ => None,
        };
        let proposal = match (&window_frame, queued.side) {
            (Some(frame), _) => Proposal {
                width: Some(frame.size.width),
                height: Some(frame.size.height),
            },
            (None, Some(_)) => proposal,
            (None, None) => Proposal {
                width: Some(room.size.width),
                height: Some(room.size.height),
            },
        };
        let (size, fit) = queued.node.measure(proposal, env);
        let frame = match (&window_frame, queued.side) {
            (Some(frame), _) => *frame,
            (None, Some(side)) => anchored_frame(queued.anchor, side, size, container),
            (None, None) => Rect {
                origin: Point {
                    x: room.origin.x + window_offset(room.size.width, size.width, CrossAlign::Center),
                    y: room.origin.y
                        + window_offset(room.size.height, size.height, CrossAlign::Center),
                },
                size,
            },
        };
        let start = out.display.len();
        let (floor, scope) = (out.focus_floor, out.focus_scope.take());
        out.focus_floor = out.focus_order.len();
        out.focus_scope = Some(Rc::from(queued.path.as_str()));
        let accessibility_surface = out.accessibility_surface.replace(Rc::from(queued.path.as_str()));
        let accessibility_viewport = out.accessibility_viewport.replace(frame);
        let popover_anchor =
            std::mem::replace(&mut out.popover_anchor, queued.side.map(|_| queued.anchor));
        queued.node.place(frame, &fit, env, out);
        out.popover_anchor = popover_anchor;
        out.accessibility_viewport = accessibility_viewport;
        out.accessibility_surface = accessibility_surface;
        // a popover that placed no control is a picture beside the
        // keyboard's owner — a completion list, a preview card — not a
        // dialog: it opens no scope, the keyboard stays where it was and
        // the walk never enters it
        if queued.focus == PopoverFocus::Preserve || out.focus_order.len() == out.focus_floor {
            out.focus_floor = floor;
            out.focus_scope = scope;
        }
        let end = out.display.len();
        out.overlays.push(OverlayPlacement {
            path: queued.path,
            anchor: queued.anchor,
            frame,
            display: (start, end),
            anchor_visible: queued.anchor_visible,
            surface: queued.surface,
        });
    }
    // the menu lands above every popover — the runtime opened it, the
    // runtime will close it, and its rows highlight from the stamp
    if let Some(open) = env.stamp.interaction.menu.clone() {
        // the panel reads the way the region it opened from does
        let env = &LayoutEnv { direction: open.direction, ..*env };
        let node = menu_node(&open, env);
        // natural width, floored at the house minimum; the height is
        // the rows' own
        let (natural, _) = node.measure(
            Proposal { width: None, height: Some(container.size.height) },
            env,
        );
        let size = Size {
            width: natural.width.max(crate::theme::menu_look().min_width).min(container.size.width),
            height: natural.height.min(container.size.height),
        };
        let (_, fit) = node.measure(
            Proposal { width: Some(size.width), height: Some(size.height) },
            env,
        );
        let frame = menu_frame(open.at, size, container, env.rtl());
        let start = out.display.len();
        node.place(frame, &fit, env, out);
        let end = out.display.len();
        out.overlays.push(OverlayPlacement {
            path: MENU_PATH.to_string(),
            anchor: Rect { origin: open.at, size: Size::default() },
            frame,
            display: (start, end),
            anchor_visible: true,
            surface: OverlaySurface::Layer,
        });
    }
    // the drag label rides the cursor — the same bubble the tooltip
    // wears, hung off the pointer, above everything (on the desktop it
    // leaves the window with the pointer)
    if let Some(live) = env.stamp.interaction.drag.clone() {
        let node = tooltip_node(live.label);
        let proposal = Proposal {
            width: Some(container.size.width),
            height: Some(container.size.height),
        };
        let (size, fit) = node.measure(proposal, env);
        // off the pointer's trailing side: the right, or the left in a
        // right-to-left scene, so the hand never covers the label
        let x = if env.rtl() { live.at.x - 14.0 - size.width } else { live.at.x + 14.0 };
        let at = Point { x, y: live.at.y + 16.0 };
        let clamp = |value: Px, low: Px, high: Px| value.min(high).max(low);
        let frame = Rect {
            origin: Point {
                x: clamp(
                    at.x,
                    container.origin.x,
                    container.origin.x + (container.size.width - size.width).max(0.0),
                ),
                y: clamp(
                    at.y,
                    container.origin.y,
                    container.origin.y + (container.size.height - size.height).max(0.0),
                ),
            },
            size,
        };
        let start = out.display.len();
        node.place(frame, &fit, env, out);
        let end = out.display.len();
        out.overlays.push(OverlayPlacement {
            path: DRAG_LABEL_PATH.to_string(),
            anchor: Rect { origin: live.at, size: Size::default() },
            frame,
            display: (start, end),
            anchor_visible: true,
            surface: OverlaySurface::Layer,
        });
    }
    // the tooltip lands LAST — above every popover, outside every
    // clip, and on the desktop it leaves the window like they do
    if let Some((text, side, anchor)) = env.stamp.interaction.tooltip.clone() {
        let node = tooltip_node(text);
        let proposal = Proposal {
            width: Some(container.size.width),
            height: Some(container.size.height),
        };
        let (size, fit) = node.measure(proposal, env);
        let frame = anchored_frame(anchor, side, size, container);
        let start = out.display.len();
        node.place(frame, &fit, env, out);
        let end = out.display.len();
        out.overlays.push(OverlayPlacement {
            path: TOOLTIP_PATH.to_string(),
            anchor,
            frame,
            display: (start, end),
            anchor_visible: true,
            surface: OverlaySurface::Layer,
        });
    }
}

/// The cover rect: the smallest rect with the intrinsic ratio that
/// fills the frame completely, centered. `None` = nothing to size
/// against (undecoded, zero anywhere).
fn cover_rect(frame: Rect, intrinsic: Option<(u32, u32)>) -> Option<Rect> {
    let (width, height) = intrinsic?;
    let (width, height) = (width as Px, height as Px);
    if frame.size.width <= 0.0 || frame.size.height <= 0.0 {
        return None;
    }
    let scale = (frame.size.width / width).max(frame.size.height / height);
    let size = Size { width: width * scale, height: height * scale };
    Some(Rect {
        origin: Point {
            x: frame.origin.x + (frame.size.width - size.width) / 2.0,
            y: frame.origin.y + (frame.size.height - size.height) / 2.0,
        },
        size,
    })
}

impl LayoutNode {
    /// A boundary is as flexible as its one child — and a reference to a
    /// retained boundary answers what its tree answers, so the lowering
    /// that keeps the answer with a group asks here too.
    pub(crate) fn boundary_is_flexible(children: &[LayoutNode], axis: Axis, enclosing_main: Option<Axis>) -> bool {
        children.len() == 1 && children[0].is_flexible(axis, enclosing_main)
    }

    /// Flexible = wants the leftover space on the axis (the basis of
    /// stack distribution). Explicit priority, never a side effect of
    /// overflow.
    pub(crate) fn is_flexible(&self, axis: Axis, enclosing_main: Option<Axis>) -> bool {
        match self {
            // A spacer is flexible only on the MAIN axis of the stack that
            // holds it, never across it — so a bar of them never makes its
            // row take the leftover HEIGHT. With no stack in reach (a
            // spacer measured on its own) it keeps the old bi-axial answer.
            LayoutNode::Spacer => enclosing_main.is_none_or(|main| axis == main),
            // a fill FILLS the offer on both axes — legitimately bi-axial
            LayoutNode::Fill | LayoutNode::Rectangle | LayoutNode::Ellipse => true,
            // a split FILLS the offer on both axes — its whole job is
            // dividing the room it was given
            LayoutNode::Split { .. } => true,
            // A scrolling axis takes the offered viewport. Across it, the
            // child still decides: a horizontal region containing a table's
            // vertical list needs height, while a single text line does not.
            // Dropping that appetite makes a stack measure the entire list
            // unbounded and turns every row into a visible row.
            LayoutNode::Scroll { axes, child, .. } => {
                let travels = match axis {
                    Axis::Vertical => axes.vertical(),
                    Axis::Horizontal => axes.horizontal(),
                };
                travels || child.is_flexible(axis, enclosing_main)
            },
            // Flexible so the waterfall OFFERS it the room; it answers with
            // less when its child needs less, and the surplus goes back.
            LayoutNode::Hug { axis: hugging, child } => {
                axis == *hugging || child.is_flexible(axis, enclosing_main)
            }
            // a field takes the offered width (like the real TextField),
            // and a many-line one takes the offered HEIGHT: `.frame_height`
            // then sizes the BOX, instead of centring one line in a hole
            LayoutNode::Field { multiline, .. } => axis == Axis::Horizontal || *multiline,
            // A text that carries a truncation already knows how to be
            // narrower: it drops what does not fit and says so with an
            // ellipsis. That makes it an appetite with a CEILING — its
            // own natural — which is exactly what the waterfall serves
            // first, so a label gives way before the button beside it
            // is pushed off the row.
            //
            // Only along the row that HOLDS it. In a column its width is
            // the cross axis, and taking the leftover there would
            // stretch a short label out to the widest sibling.
            LayoutNode::Text { truncation: Some(_), .. } => {
                axis == Axis::Horizontal && enclosing_main == Some(Axis::Horizontal)
            }
            LayoutNode::MaxFrame { max_width, max_height, child, .. } => match axis {
                Axis::Horizontal => {
                    max_width.is_infinite() || child.is_flexible(axis, enclosing_main)
                }
                Axis::Vertical => {
                    max_height.is_infinite() || child.is_flexible(axis, enclosing_main)
                }
            },
            // it fills what it is proposed — flexible by definition
            LayoutNode::FlexFrame { .. } => true,
            LayoutNode::Frame { width, height, child, .. } => match axis {
                Axis::Horizontal => width.is_none() && child.is_flexible(axis, enclosing_main),
                Axis::Vertical => height.is_none() && child.is_flexible(axis, enclosing_main),
            },
            // the layer is invisible to the question: a rule wide
            // enough to cross the box must never make the box flexible
            LayoutNode::Overlay { child, .. } => child.is_flexible(axis, enclosing_main),
            // a floor hugs: as flexible as what it holds
            LayoutNode::Padding { child, .. }
            | LayoutNode::MinFrame { child, .. }
            | LayoutNode::Interactive { child, .. }
            | LayoutNode::HoverGroup { child, .. }
            | LayoutNode::Styled { child, .. }
            | LayoutNode::Animated { child, .. }
            | LayoutNode::Island { child, .. }
            | LayoutNode::Live { child, .. }
            | LayoutNode::GlassContainer { child, .. }
            | LayoutNode::Sheet { child, .. }
            | LayoutNode::Anchored { child, .. }
            | LayoutNode::DragRegion { child }
            | LayoutNode::IgnoresSafeArea { child }
            | LayoutNode::ControlRegion { child, .. }
            | LayoutNode::Tooltip { child, .. }
            | LayoutNode::ContextSource { child, .. }
            | LayoutNode::DragSource { child, .. }
            | LayoutNode::DropTarget { child, .. }
            | LayoutNode::Hinted { child, .. } => child.is_flexible(axis, enclosing_main),
            // a stack that HOLDS something flexible is itself flexible
            // (a panel with a scroll inside wants the leftover space —
            // nesting it must not freeze it at its natural extent). It
            // also RENAMES the main axis: its children answer against its
            // own axis, not the grandparent's.
            LayoutNode::Stack {
                children,
                axis: main,
                ..
            } => children
                .iter()
                .any(|child| child.placed_at().is_none() && child.is_flexible(axis, Some(*main))),
            // a flow takes the width it is offered — that is where it
            // wraps — and answers its height with its lines
            LayoutNode::Flow { .. } | LayoutNode::Grid { .. } => axis == Axis::Horizontal,
            // a layer pile has no main axis of its own — the question
            // passes through it unchanged
            LayoutNode::Layered { children, .. } => {
                children.iter().any(|child| child.is_flexible(axis, enclosing_main))
            }
            LayoutNode::Boundary { children, .. } => Self::boundary_is_flexible(children, axis, enclosing_main),
            // a probe is not a box: it answers for its child in every
            // direction, or measuring a view would change it
            LayoutNode::Spanned { child, .. }
            | LayoutNode::Placed { child, .. }
            | LayoutNode::Accessible { child, .. }
            | LayoutNode::Sited { child, .. }
            | LayoutNode::Measured { child, .. } => child.is_flexible(axis, enclosing_main),
            // the app answers for its own box, per axis (the default is
            // yes on both, the same answer a Rectangle gives)
            LayoutNode::Custom { element, .. } => element.element().flexible(axis),
            // a hosted view fills what the stack offers on both axes —
            // a page has no natural size the layout could ask;
            // `.frame(…)` around it pins it
            LayoutNode::Host { .. } => true,
            // skipped boundary: the flexibility is the retained tree's
            LayoutNode::BoundaryRef { slot, .. } => slot.with_layout(|layout| {
                layout.map(|node| node.is_flexible(axis, enclosing_main)).unwrap_or(false)
            }),
            _ => false,
        }
    }

    /// This stack child's physical position, looking through its outer wrappers.
    /// The first (outermost) position wins. Retained components read the same tree.
    ///
    /// A stack whose every child is placed is itself placed at the
    /// origin ([`LayoutNode::pins_rows`]): its boxes count from the box
    /// it is written in, which is where SwiftUI's `ForEach` puts its
    /// rows — `for_each` builds a column of its own, and the marks of a
    /// chart would otherwise count from that column, centred wherever
    /// the layers above put it.
    pub fn placed_at(&self) -> Option<Point> {
        match self {
            Self::Placed { at, .. } => Some(*at),
            Self::BoundaryRef { slot, .. } => {
                slot.with_layout(|node| node.and_then(Self::placed_at))
            }
            Self::Stack { children, .. } if Self::pins_rows(children) => Some(Point::ZERO),
            // a component's tuple of placed views is the same pile
            Self::Boundary { children, .. } if children.len() > 1 && Self::pins_rows(children) => {
                Some(Point::ZERO)
            }
            _ => self.only_child().and_then(Self::placed_at),
        }
    }

    /// Is every one of these stack children placed — a stack with no
    /// flow left, only boxes at points? It then measures as the extent of
    /// what it places and stands at its parent's origin, so the points
    /// mean the same in the stack as in the box around it.
    ///
    /// A child counts when a `.position()` is on it, through its wrappers
    /// — never because it is a pile itself. The question is asked of a
    /// stack's every child on every pass, and this keeps its answer as
    /// cheap as a wrapper chain instead of a walk down nested stacks.
    pub(crate) fn pins_rows(children: &[LayoutNode]) -> bool {
        !children.is_empty() && children.iter().all(|child| child.placed_directly().is_some())
    }

    /// [`LayoutNode::placed_at`] without the pile rule: the position on
    /// this node or on a wrapper around it.
    fn placed_directly(&self) -> Option<Point> {
        match self {
            Self::Placed { at, .. } => Some(*at),
            Self::BoundaryRef { slot, .. } => {
                slot.with_layout(|node| node.and_then(Self::placed_directly))
            }
            _ => self.only_child().and_then(Self::placed_directly),
        }
    }

    /// The outermost grid span through wrappers, or one cell by default.
    pub fn span_of(&self) -> (usize, usize) {
        match self {
            Self::Spanned { columns, rows, .. } => (*columns, *rows),
            Self::BoundaryRef { slot, .. } => {
                slot.with_layout(|node| node.map(Self::span_of).unwrap_or((1, 1)))
            }
            _ => self.only_child().map(Self::span_of).unwrap_or((1, 1)),
        }
    }

    fn only_child(&self) -> Option<&Self> {
        match self {
            Self::Measured { child, .. }
            | Self::Accessible { child, .. }
            | Self::Sited { child, .. }
            | Self::Overlay { child, .. }
            | Self::Padding { child, .. }
            | Self::Frame { child, .. }
            | Self::MaxFrame { child, .. }
            | Self::FlexFrame { child, .. }
            | Self::MinFrame { child, .. }
            | Self::Scroll { child, .. }
            | Self::Hug { child, .. }
            | Self::Styled { child, .. }
            | Self::Animated { child, .. }
            | Self::Interactive { child, .. }
            | Self::HoverGroup { child, .. }
            | Self::Island { child, .. }
            | Self::Live { child, .. }
            | Self::GlassContainer { child, .. }
            | Self::Sheet { child, .. }
            | Self::Anchored { child, .. }
            | Self::DragRegion { child, .. }
            | Self::IgnoresSafeArea { child, .. }
            | Self::ControlRegion { child, .. }
            | Self::Tooltip { child, .. }
            | Self::ContextSource { child, .. }
            | Self::DragSource { child, .. }
            | Self::DropTarget { child, .. }
            | Self::ExactLayout { child, .. }
            | Self::Turned { child, .. }
            | Self::Hinted { child, .. }
            | Self::Placed { child, .. }
            | Self::Spanned { child, .. } => Some(child),
            Self::Boundary { children, .. } if children.len() == 1 => children.first(),
            _ => None,
        }
    }

    /// The narrowest this subtree gets without breaking a word — the
    /// CSS min-content width a flex line floors a shrinking child at: a
    /// text's widest word, a frame's own width, a row's floors and its
    /// spacing side by side, a column's widest floor. What has no such
    /// floor answers its natural width: it does not shrink.
    pub(crate) fn min_content_width(&self, env: &LayoutEnv<'_>) -> Px {
        match self {
            Self::Text { content, highlights, truncation, .. } => {
                paragraph::min_content(&content.get(), highlights.as_deref(), *truncation, env)
            }
            Self::Styled { props, child, .. } => {
                let env = LayoutEnv {
                    font: props.font.apply_over(env.font),
                    line_height: props.line_height.or(env.line_height),
                    ..*env
                };
                child.min_content_width(&env)
            }
            Self::Frame { width: Some(width), .. } => *width,
            Self::FlexFrame { min_width, child, .. } | Self::MinFrame { min_width, child, .. } => {
                child.min_content_width(env).max(*min_width)
            }
            Self::Padding { edges, child } => child.min_content_width(env) + edges.leading + edges.trailing,
            Self::Stack { axis, spacing, children, .. } => {
                let floors = children.iter().filter(|child| child.placed_at().is_none()).map(|child| child.min_content_width(env));
                match axis {
                    Axis::Horizontal => floors
                        .enumerate()
                        .fold(0.0, |sum, (index, floor)| if index == 0 { floor } else { sum + *spacing + floor }),
                    Axis::Vertical => floors.fold(0.0, Px::max),
                }
            }
            _ => self.only_child().map_or_else(
                || self.measure(Proposal { width: None, height: None }, env).0.width,
                |child| child.min_content_width(env),
            ),
        }
    }

    /// The FIRST baseline of this subtree, in the node's own
    /// coordinates — text answers with its ascent, wrappers forward
    /// (padding adds its top inset, styled swaps the font first, the
    /// way measure does), and a subtree with no text answers `None`:
    /// the caller then uses the bottom edge (the rule for baselineless
    /// boxes). Only the baseline alignment walks this; everyone else
    /// pays nothing.
    fn first_baseline(&self, env: &LayoutEnv<'_>) -> Option<Px> {
        match self {
            LayoutNode::Text { content, highlights, .. } => {
                let content = content.get();
                Some(paragraph::first_baseline(&content, highlights.as_deref(), env))
            }
            LayoutNode::Field { inset, .. } => {
                let metrics = env.cache.get_or_measure("0", &env.font, env.text);
                Some(field_inset(inset.as_deref()).top + metrics.ascent)
            }
            LayoutNode::Styled { props, child, .. } => {
                let env = LayoutEnv {
                    font: props.font.apply_over(env.font),
                    line_height: props.line_height.or(env.line_height),
                    text_align: props.text_align.or(env.text_align),
                    direction: props.direction.unwrap_or(env.direction),
                    flips: props.flips.unwrap_or(env.flips),
                    ..*env
                };
                child.first_baseline(&env)
            }
            LayoutNode::Overlay { child, .. } => child.first_baseline(env),
            LayoutNode::Animated { child, .. }
            | LayoutNode::Island { child, .. }
            | LayoutNode::Live { child, .. }
            | LayoutNode::GlassContainer { child, .. }
            | LayoutNode::Interactive { child, .. }
            | LayoutNode::HoverGroup { child, .. }
            | LayoutNode::Sheet { child, .. }
            | LayoutNode::Anchored { child, .. }
            | LayoutNode::DragRegion { child }
            | LayoutNode::IgnoresSafeArea { child }
            | LayoutNode::ControlRegion { child, .. }
            | LayoutNode::Tooltip { child, .. }
            | LayoutNode::ContextSource { child, .. }
            | LayoutNode::DragSource { child, .. }
            | LayoutNode::DropTarget { child, .. }
            | LayoutNode::Hinted { child, .. }
            | LayoutNode::Frame { child, .. }
            | LayoutNode::FlexFrame { child, .. }
            | LayoutNode::MinFrame { child, .. }
            | LayoutNode::Hug { child, .. } => child.first_baseline(env),
            // lane A leads the seam — its text sets the shared line
            LayoutNode::Split { children, .. } => {
                children.first().and_then(|child| child.first_baseline(env))
            }
            LayoutNode::Padding { edges, child } => child
                .first_baseline(env)
                .map(|baseline| baseline + edges.top),
            LayoutNode::Stack { children, .. } => children
                .iter()
                .find(|child| child.placed_at().is_none())
                .and_then(|child| child.first_baseline(env)),
            LayoutNode::Flow { children, .. } | LayoutNode::Grid { children, .. } => {
                children.first().and_then(|child| child.first_baseline(env))
            }
            LayoutNode::Boundary { children, .. } => {
                children.first().and_then(|child| child.first_baseline(env))
            }
            LayoutNode::Spanned { child, .. }
            | LayoutNode::Placed { child, .. }
            | LayoutNode::Accessible { child, .. }
            | LayoutNode::Sited { child, .. }
            | LayoutNode::Measured { child, .. } => child.first_baseline(env),
            LayoutNode::BoundaryRef { slot, .. } => {
                slot.with_layout(|layout| layout.and_then(|node| node.first_baseline(env)))
            }
            _ => None,
        }
    }

    pub(crate) fn measure(&self, proposal: Proposal, env: &LayoutEnv<'_>) -> (Size, Fit) {
        match self {
            LayoutNode::Text { content, highlights, truncation, .. } => {
                // REAL word wrapping, with the engine's measurements —
                // the width goes into the cache key (probe mode);
                // truncation turns soft wrapping off: one line per hard
                // line, always
                let content = content.get();
                let size =
                    paragraph::measure_text(&content, highlights.as_deref(), *truncation, proposal, env);
                (size, Fit::Leaf)
            }

            LayoutNode::Spacer | LayoutNode::Fill | LayoutNode::Rectangle | LayoutNode::Ellipse => {
                let size = Size {
                    width: proposal.width.unwrap_or(0.0),
                    height: proposal.height.unwrap_or(0.0),
                };
                (size, Fit::Leaf)
            }

            LayoutNode::Field { path, content: held, placeholder, multiline, secret, inset, .. } => {
                let inset = field_inset(inset.as_deref());
                let (across, down) = (inset.leading + inset.trailing, inset.top + inset.bottom);
                let shown;
                let content: &str = if *secret {
                    shown = crate::text_input::masked(held);
                    &shown
                } else {
                    held
                };
                let sample: &str = if content.is_empty() { placeholder } else { content };
                // the allocation the sample lives in, when it is one: the
                // field's kept lines are then found by pointer
                let shared = if content.is_empty() {
                    Some(placeholder)
                } else {
                    (!*secret).then_some(held)
                };
                if *multiline {
                    // the box the parent gives, and the text wraps INSIDE
                    // it: a long line never widens the column, and a tall
                    // text never grows the box — it scrolls. The line
                    // height is a probe's, as the placement's is: a note
                    // is never shaped whole as one line to learn it
                    let line_h = env.line_height.unwrap_or_else(|| {
                        env.cache.get_or_measure("0", &env.font, env.text).height()
                    });
                    let width = proposal
                        .width
                        .unwrap_or_else(|| note_natural_width(sample, env) + across);
                    let height = proposal.height.unwrap_or_else(|| {
                        let inner = (width - across).max(1.0);
                        let lines =
                            env.cache.field_lines(path, sample, shared, &env.font, inner, env.text);
                        lines.len() as Px * line_h + down
                    });
                    (Size { width, height }, Fit::Leaf)
                } else {
                    let metrics = env.cache.get_or_measure(sample, &env.font, env.text);
                    let width = proposal.width.unwrap_or(metrics.width + across);
                    let line_h = env.line_height.unwrap_or(metrics.height());
                    (Size { width, height: line_h + down }, Fit::Leaf)
                }
            }

            LayoutNode::Leaf { size } => (*size, Fit::Leaf),

            // the escape hatch measures itself, with the frame's text
            // metrics in hand
            LayoutNode::Custom { element, .. } => {
                // the app's own measure can read anything — a document
                // that grew, a state it writes. It is kept only when the
                // box says its answer depends on the question alone.
                if !element.element().stable_measure() {
                    poison_measure();
                }
                let metrics = crate::custom::Metrics::new(env.text, env.cache, env.font);
                (element.element().measure(proposal, &metrics), Fit::Leaf)
            }

            // the host takes what was proposed, and zero on an axis
            // the parent left open: the platform view holds a document,
            // not a measurement, so there is no natural size to answer
            LayoutNode::Host { .. } => (
                Size {
                    width: proposal.width.unwrap_or(0.0),
                    height: proposal.height.unwrap_or(0.0),
                },
                Fit::Leaf,
            ),

            LayoutNode::Image { source, resizable, fit } => {
                let size = match source {
                    // the print-parity stub keeps the old rigid box
                    None => Size { width: 40.0, height: 40.0 },
                    Some(source) => {
                        let intrinsic = intrinsic_of(env.images, source);
                        // a size that is not known yet arrives later, with
                        // no state write to announce it
                        if intrinsic.is_none() {
                            poison_measure();
                        }
                        image_size(intrinsic, *resizable, *fit, proposal)
                    }
                };
                (size, Fit::Leaf)
            }

            LayoutNode::Icon { resizable, .. } => {
                // a synchronous square — no decode, no reflow, ever
                let side = crate::icon::natural_size(&env.font) as u32;
                (image_size(Some((side, side)), *resizable, None, proposal), Fit::Leaf)
            }

            // the child's geometry IS the node's — a sheet floats over
            // it and never enlarges what it covers
            LayoutNode::Sheet { child, .. } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            // the anchor's geometry IS the node's — the overlay never
            // participates in the measure
            LayoutNode::Anchored { child, .. } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            LayoutNode::DragRegion { child } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            LayoutNode::IgnoresSafeArea { child } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            LayoutNode::ControlRegion { child, .. } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            LayoutNode::Tooltip { child, .. } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            LayoutNode::ContextSource { child, .. } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            LayoutNode::DragSource { child, .. } | LayoutNode::DropTarget { child, .. } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            LayoutNode::Hinted { child, .. } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            LayoutNode::BoundaryHint { .. } => (Size::default(), Fit::Leaf),

            LayoutNode::ExactLayout { child } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            // the child answers upright; the box is that answer, turned
            LayoutNode::Turned { turn, child } => {
                let swaps = turn.swaps_axes();
                let inner = if swaps {
                    Proposal { width: proposal.height, height: proposal.width }
                } else {
                    proposal
                };
                let (upright, fit) = child.measure(inner, env);
                let size = if swaps {
                    Size { width: upright.height, height: upright.width }
                } else {
                    upright
                };
                (size, Fit::Wrapped(upright, Box::new(fit)))
            }

            LayoutNode::Stack { axis, spacing, align, children, .. } => {
                let (size, fit) = measure_stack(*axis, *spacing, children, proposal, env);
                // a row on a shared baseline drops each child to it, and
                // holds the lowest bottom that drop reaches
                match (&fit, axis, align) {
                    (Fit::Children(measured), Axis::Horizontal, CrossAlign::Baseline) => {
                        let height = size.height.max(baseline_extent(children, measured, env));
                        (Size { height, ..size }, fit)
                    }
                    _ => (size, fit),
                }
            }

            LayoutNode::Grid { columns, spacing, row_spacing, align, vertical, children } => {
                grid::Tracks {
                    columns: (*columns).max(1),
                    gap: *spacing,
                    row_gap: *row_spacing,
                    align: *align,
                    vertical: *vertical,
                }.measure(children, proposal, env)
            }
            LayoutNode::Flow { spacing, line_spacing, children, .. } => {
                measure_flow(*spacing, *line_spacing, children, proposal, env)
            }

            LayoutNode::VirtualStack {
                row_extent,
                count,
                children,
                heights,
                measured: cache,
            } => {
                let child_proposal = Proposal {
                    width: proposal.width,
                    height: None,
                };
                let measured: Vec<(usize, Size, Fit)> = children
                    .iter()
                    .map(|(index, child)| {
                        let (size, fit) = child.measure(child_proposal, env);
                        (*index, size, fit)
                    })
                    .collect();
                // rows that measure themselves: what the glass shows is
                // kept, so the offsets below count every row seen at
                // what it really is — and a row above the viewport that
                // changed owes the scroll its difference, so the rows on
                // the glass stay where the reader is looking
                // did this measure teach the cache a height it did not
                // know? A list whose rows confirmed what the cache held
                // answers the same total next frame for the same key — a
                // function of the key and the retained tree, like any
                // boundary's measure. One that moved a height is not: the
                // starts under it change, and the boundaries above must
                // ask again. (The transcript of an idle Trinity window
                // re-measured its whole dock chain on every caret frame
                // because every measure here poisoned, 2026-10-03.)
                let mut cache_moved = false;
                // a measure with no width is a PROBE: a row asking each
                // child what it would be before it shares the width out.
                // Prose has nothing to wrap in there, so every row answers
                // another height than the one it has on the glass — and a
                // cache that learned it moved every height twice a layout,
                // there and back, owing the scroll whatever the two
                // geometries disagreed about. Once a real width has
                // measured the list, a probe reads the cache and teaches
                // it nothing; a list that only ever stands in free width
                // is measured by it, as before
                let teaches = cache.as_ref().is_some_and(|cache| match proposal.width {
                    Some(_) => {
                        cache.sized.set(true);
                        true
                    }
                    None => !cache.sized.get(),
                });
                if let Some(cache) = cache.as_ref().filter(|_| teaches) {
                    let offset = env.scroll_offsets.get(&cache.path).map_or(0.0, |at| at.y);
                    // where each row started BEFORE this measure: a row
                    // is above the glass by the geometry the reader saw —
                    // the kept starts, which a settled list never re-sums
                    let starts = cache.offsets(*count);
                    let mut owed = 0.0;
                    for (index, size, _) in &measured {
                        let seen = cache.seen(*index);
                        let Some(before) = cache.record(*index, size.height) else { continue };
                        cache_moved = true;
                        // a row WHOLLY above the glass owes its whole
                        // difference. One the top of the glass cuts owes
                        // what moved the box the reader is looking at,
                        // and the placement answers that from the row's
                        // boxes — unless nobody ever saw the row: the
                        // reader landed in an estimate, and it is the
                        // rows under it that stay
                        let above = starts.get(*index + 1).is_some_and(|end| *end <= offset + SETTLED);
                        let landed = !seen && starts.get(*index).is_some_and(|start| *start < offset - SETTLED);
                        if above || landed {
                            owed += size.height - before;
                        }
                    }
                    if owed != 0.0 {
                        cache.shift.set(cache.shift.get() + owed);
                    }
                }
                let width = proposal.width.unwrap_or_else(|| {
                    measured
                        .iter()
                        .fold(0.0_f64, |acc, (_, size, _)| acc.max(size.width))
                });
                // variable heights: offsets are prefix sums, the total
                // is honest to every row that does not exist
                let offsets = match (cache, heights) {
                    // rows that measure themselves: the sums are the
                    // cache's, and only the starts under a row that
                    // changed add up again
                    (Some(cache), _) => Some(cache.offsets(*count)),
                    // the closure is the authority, asked for every row
                    (None, Some(heights)) => {
                        let mut offsets = Vec::with_capacity(*count + 1);
                        let mut total: Px = 0.0;
                        offsets.push(0.0);
                        for index in 0..*count {
                            total += (heights.0)(index).max(0.0);
                            offsets.push(total);
                        }
                        crate::stats::note_rows_summed(*count);
                        Some(Rc::new(offsets))
                    }
                    (None, None) => None,
                };
                match offsets {
                    Some(offsets) => {
                        // the app's closure answers each row's height by
                        // its own rules: never ours to keep. The glass's
                        // rows are kept while they confirm what the cache
                        // knew; a measure that moved a height is asked
                        // again next frame, and the one after it is kept.
                        if cache.is_none() || cache_moved {
                            poison_measure();
                        }
                        let total = *offsets.last().expect("offsets carry the total");
                        (
                            Size { width, height: total },
                            Fit::Virtual {
                                row_extent: 0.0,
                                children: measured,
                                offsets: Some(offsets),
                            },
                        )
                    }
                    None => {
                        // the first measured row is the authoritative
                        // extent — the node's field only seeded the
                        // body's window math
                        let row = measured
                            .first()
                            .map(|(_, size, _)| size.height)
                            .filter(|height| *height > 0.0)
                            .unwrap_or(*row_extent)
                            .max(0.0);
                        (
                            Size { width, height: row * *count as Px },
                            Fit::Virtual {
                                row_extent: row,
                                children: measured,
                                offsets: None,
                            },
                        )
                    }
                }
            }

            LayoutNode::Overlay { layer, child, .. } => {
                // the base answers ALONE — the layer never enters a max
                let (size, base_fit) = child.measure(proposal, env);
                // and the layer negotiates against the RESOLVED box, so
                // a `Fill` inside it takes exactly what the base took
                let (layer_size, layer_fit) = layer.measure(Proposal::exact(size), env);
                (size, Fit::Children(vec![(size, base_fit), (layer_size, layer_fit)]))
            }

            LayoutNode::Layered { children, .. } => {
                let mut measured: Vec<(Size, Fit)> = children
                    .iter()
                    .map(|child| child.measure(position_proposal(proposal, child.placed_at()), env))
                    .collect();
                let mut size = children.iter().zip(&measured).fold(
                    Size::default(),
                    |acc, (child, (size, _))| {
                        let at = child.placed_at().unwrap_or(Point::ZERO);
                        Size {
                            width: acc.width.max(at.x + size.width),
                            height: acc.height.max(at.y + size.height),
                        }
                    },
                );
                // The stack's last pass, on both axes at once: a layer too
                // big to shrink decides the box, and a layer that CAN take
                // that box was measured against a smaller one. Centring it
                // there would walk a full-bleed wash off the corner it was
                // painted for. Asked again, once.
                for (index, child) in children.iter().enumerate() {
                    let at = child.placed_at().unwrap_or(Point::ZERO);
                    let room = Size {
                        width: (size.width - at.x).max(0.0),
                        height: (size.height - at.y).max(0.0),
                    };
                    let (answered, _) = &measured[index];
                    let wider = room.width - answered.width > SETTLED
                        && child.is_flexible(Axis::Horizontal, None);
                    let taller = room.height - answered.height > SETTLED
                        && child.is_flexible(Axis::Vertical, None);
                    if !wider && !taller {
                        continue;
                    }
                    let asked = Proposal {
                        width: Some(if wider { room.width } else { answered.width }),
                        height: Some(if taller { room.height } else { answered.height }),
                    };
                    measured[index] = child.measure(asked, env);
                    size.width = size.width.max(at.x + measured[index].0.width);
                    size.height = size.height.max(at.y + measured[index].0.height);
                }
                (size, Fit::Children(measured))
            }

            LayoutNode::Padding { edges, child } => {
                let inset = |length: Option<Px>, total: Px| {
                    length.map(|length| (length - total).max(0.0))
                };
                let (child_size, fit) = child.measure(
                    Proposal {
                        width: inset(proposal.width, edges.horizontal()),
                        height: inset(proposal.height, edges.vertical()),
                    },
                    env,
                );
                let size = Size {
                    width: child_size.width + edges.horizontal(),
                    height: child_size.height + edges.vertical(),
                };
                (size, Fit::Wrapped(child_size, Box::new(fit)))
            }

            LayoutNode::Frame { width, height, child, .. } => {
                let (child_size, fit) = child.measure(
                    Proposal {
                        width: width.or(proposal.width),
                        height: height.or(proposal.height),
                    },
                    env,
                );
                let size = Size {
                    width: width.unwrap_or(child_size.width),
                    height: height.unwrap_or(child_size.height),
                };
                (size, Fit::Wrapped(child_size, Box::new(fit)))
            }

            LayoutNode::MaxFrame { max_width, max_height, child, .. } => {
                // `f64::MAX` is "no ceiling, but not open": unproposed, it
                // proposes nothing either, or a spacer inside would take it
                let cap = |proposed: Option<Px>, max: Px| match proposed {
                    Some(length) => Some(length.min(max)),
                    None if max.is_finite() && max < Px::MAX => Some(max),
                    None => None,
                };
                let (child_size, fit) = child.measure(
                    Proposal {
                        width: cap(proposal.width, *max_width),
                        height: cap(proposal.height, *max_height),
                    },
                    env,
                );
                // ∞ = fill what was proposed; finite = a ceiling over the child
                let resolve = |proposed: Option<Px>, max: Px, child_len: Px| {
                    if max.is_infinite() {
                        proposed.unwrap_or(child_len)
                    } else {
                        child_len.min(max)
                    }
                };
                let size = Size {
                    width: resolve(proposal.width, *max_width, child_size.width),
                    height: resolve(proposal.height, *max_height, child_size.height),
                };
                (size, Fit::Wrapped(child_size, Box::new(fit)))
            }

            LayoutNode::FlexFrame { min_width, min_height, child, .. } => {
                // proposed: the proposal, floored; unproposed: the floor
                // itself — a zero floor hugs the content on that axis
                let floor = |proposed: Option<Px>, min: Px| match proposed {
                    Some(length) => Some(length.max(min)),
                    None if min > 0.0 => Some(min),
                    None => None,
                };
                let offer = Proposal {
                    width: floor(proposal.width, *min_width),
                    height: floor(proposal.height, *min_height),
                };
                let (child_size, fit) = child.measure(offer, env);
                let size = Size {
                    width: offer.width.unwrap_or(child_size.width),
                    height: offer.height.unwrap_or(child_size.height),
                };
                (size, Fit::Wrapped(child_size, Box::new(fit)))
            }

            LayoutNode::MinFrame { min_width, min_height, child, .. } => {
                // the child is offered the proposal raised to the floor;
                // unproposed, it answers what it would be
                let offer = Proposal {
                    width: proposal.width.map(|length| length.max(*min_width)),
                    height: proposal.height.map(|length| length.max(*min_height)),
                };
                let (child_size, fit) = child.measure(offer, env);
                // the child's size, held between the floor and the offer: a
                // child wider than its offer overflows a box of the offer
                let hold = |offered: Option<Px>, min: Px, child_len: Px| offered.map_or(child_len, |offered| child_len.min(offered)).max(min);
                let size = Size {
                    width: hold(offer.width, *min_width, child_size.width),
                    height: hold(offer.height, *min_height, child_size.height),
                };
                (size, Fit::Wrapped(child_size, Box::new(fit)))
            }

            LayoutNode::Hug { axis, child } => {
                let vertical = matches!(axis, Axis::Vertical);
                let (child_size, fit) = child.measure(
                    Proposal {
                        width: if vertical { proposal.width } else { None },
                        height: if vertical { None } else { proposal.height },
                    },
                    env,
                );
                let clamp = |offered: Option<Px>, natural: Px| {
                    offered.map_or(natural, |offered| natural.min(offered))
                };
                let size = Size {
                    width: if vertical {
                        proposal.width.unwrap_or(child_size.width)
                    } else {
                        clamp(proposal.width, child_size.width)
                    },
                    height: if vertical {
                        clamp(proposal.height, child_size.height)
                    } else {
                        proposal.height.unwrap_or(child_size.height)
                    },
                };
                (size, Fit::Wrapped(child_size, Box::new(fit)))
            }

            LayoutNode::Scroll { axes, fill, child, .. } => {
                // the scrolling axes stay OPEN — the content takes its
                // natural extent there and the region travels through it
                let (content, fit) = child.measure(
                    Proposal {
                        width: if axes.horizontal() { None } else { proposal.width },
                        height: if axes.vertical() { None } else { proposal.height },
                    },
                    env,
                );
                let size = Size {
                    width: proposal.width.unwrap_or(content.width),
                    height: proposal.height.unwrap_or(content.height),
                };
                // Filling re-measures a SHORTER content at the region on
                // the axes it travels, so flexible content lays itself out
                // across the glass instead of merely being placed under it:
                // a table's lanes share a wide pane, and under a narrow one
                // they keep their floors and travel.
                let (content, fit) = if *fill
                    && ((axes.horizontal() && content.width < size.width)
                        || (axes.vertical() && content.height < size.height))
                {
                    let again = Proposal {
                        width: if axes.horizontal() { Some(content.width.max(size.width)) } else { proposal.width },
                        height: if axes.vertical() { Some(content.height.max(size.height)) } else { proposal.height },
                    };
                    let (grown, fit) = child.measure(again, env);
                    (Size { width: grown.width.max(content.width), height: grown.height.max(content.height) }, fit)
                } else {
                    (content, fit)
                };
                // The lane the child is PLACED in, which is not always the
                // extent it answered — the same asymmetry a split's lanes
                // have. Filling grows it to the region on the travelling
                // axes, so the glass under a short document belongs to the
                // document.
                let content = if *fill {
                    Size {
                        width: if axes.horizontal() { content.width.max(size.width) } else { content.width },
                        height: if axes.vertical() { content.height.max(size.height) } else { content.height },
                    }
                } else {
                    content
                };
                (size, Fit::ScrollContent(content, Box::new(fit)))
            }

            LayoutNode::Split { axis, unit, at, min_a, min_b, trailing, children, .. } => {
                measure_split(
                    *axis, *unit, at.value(), *min_a, *min_b, *trailing, children, proposal, env,
                )
            }

            LayoutNode::Interactive { child, .. }
            | LayoutNode::HoverGroup { child, .. } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            LayoutNode::Styled { props, child, .. } => {
                // the inherited font swaps HERE, at measure time — the
                // sanctioned VisualProps exception (font changes measure)
                let env = LayoutEnv {
                    font: props.font.apply_over(env.font),
                    line_height: props.line_height.or(env.line_height),
                    line_limit: props.line_limit.unwrap_or(env.line_limit),
                    text_align: props.text_align.or(env.text_align),
                    direction: props.direction.unwrap_or(env.direction),
                    flips: props.flips.unwrap_or(env.flips),
                    ..*env
                };
                // Styling changes the inherited environment, not the child's
                // geometry. Keep its fit directly instead of boxing a duplicate
                // handoff at every style layer and retained measurement.
                child.measure(proposal, &env)
            }

            // the animation scope never touches geometry — by type
            LayoutNode::Animated { child, .. } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            // the island claims a renderer, never a pixel of geometry
            LayoutNode::Island { child, .. } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            // the loop claims a clock, never a pixel of geometry — the
            // measure of a looping box is phase-blind by contract
            LayoutNode::Live { child, .. } | LayoutNode::GlassContainer { child, .. } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Wrapped(size, Box::new(fit)))
            }

            LayoutNode::Spanned { child, .. }
            | LayoutNode::Placed { child, .. }
            | LayoutNode::Accessible { child, .. }
            | LayoutNode::Sited { child, .. } => child.measure(proposal, env),

            LayoutNode::Measured { child, .. } => {
                let (size, fit) = child.measure(proposal, env);
                (size, Fit::Children(vec![(size, fit)]))
            }

            LayoutNode::Boundary { children, .. } => {
                // a boundary with one child is transparent; with several,
                // the children stack vertically (the implicit TupleView)
                if children.len() == 1 {
                    let (size, fit) = children[0].measure(proposal, env);
                    (size, Fit::Children(vec![(size, fit)]))
                } else {
                    let (size, fit) =
                        measure_stack(Axis::Vertical, 0.0, children, proposal, env);
                    (size, fit)
                }
            }

            // skipped boundary: measures the RETAINED tree in its place —
            // no copy stitched anywhere (the frame's layout reads the
            // retention)
            //
            // …and the answer is KEPT with the entry. A boundary that did
            // not re-run holds the same tree, so the same question has
            // the same answer; a wheel, a hover, a blink and a tick ask
            // the same question every frame. A body that re-runs makes a
            // new entry (no kept answer), and clears the answers of the
            // boundaries above it, whose size may hang on its own.
            LayoutNode::BoundaryRef { path, slot, .. } => {
                let key = MeasureKey { proposal, font: env.font, line_height: env.line_height, line_limit: env.line_limit };
                crate::reconciler::measure_retained(slot, path, key, |node| node.measure(proposal, env))
            }
        }
    }

    pub(crate) fn place(&self, frame: Rect, fit: &Fit, env: &LayoutEnv<'_>, out: &mut Placement) {
        // a landmark stands where the layout put the box: before a stick
        // carries it, and less the flight it may be in
        if let Some(trail) = out.landmarks.as_mut() {
            let flight = env.anim.map_or(0.0, |scope| scope.shift.1);
            trail.enter(frame.origin.y - flight, frame.size.height, matches!(self, LayoutNode::Scroll { .. }));
        }
        // a sticky box moves before anything reads its frame, so its focus
        // stop, its own target, its ring and its accessible frame move
        // with its paint. The engine sticks only what it paints itself:
        // an element capture hands the stick to the browser, which
        // scrolls without asking for a layout (the `Styled` arm)
        let shift = match self {
            LayoutNode::Styled { props, .. } => props
                .sticky
                .filter(|_| out.dom.as_ref().is_none_or(crate::dom::DomCapture::in_canvas))
                .map_or(0.0, |inset| out.stuck(frame, inset)),
            _ => 0.0,
        };
        let stuck = shift > 0.0;
        let frame = Rect { origin: Point { x: frame.origin.x, y: frame.origin.y + shift }, size: frame.size };
        if let Some(id) = self.test_id() {
            out.test_frames.push((Rc::clone(id), frame));
        }
        if stuck {
            // springs below anchor to the box that moved: the stick
            // carries them 1:1, as scrolling does, and never flies them
            let anchor = out.anchors.last().copied().unwrap_or_default();
            out.anchors.push(Point { x: anchor.x, y: anchor.y + shift });
        }
        let holds = self.holds_siblings();
        if holds {
            out.containing.push(frame);
        }
        // a subtree that declines hit testing opens its depth here, so the
        // style's own target declines too
        let passive = matches!(self, LayoutNode::Styled { props, .. } if props.passive);
        out.passive += u32::from(passive);
        let semantic_start = out.accessibility.len();
        let control = self.carried_hints().and_then(ElementHints::control);
        // the focus stops this node's subtree adds are one group
        let group = self.carried_hints().and_then(ElementHints::group).map(|spec| (spec, out.focus_order.len()));
        let target = self.carried_action();
        if let (Some(state), Some(path)) = (control, target)
            && state.enabled && out.can_reveal_focus(frame)
        {
            out.focus_order.push(FocusStop {
                path: Rc::clone(path), frame,
                region: out.scrolls.iter().rposition(|region| Some(&region.path) == out.region_stack.last()),
                control: Some(state),
            });
        }
        // a stack, a text or a style that carries its action is the
        // target an `Interactive` around it was, at its own frame
        match target.filter(|_| control.is_none_or(|state| state.enabled)) {
            Some(path) => {
                place_target(path, frame, env, out, |out| self.place_node(frame, fit, env, out));
            }
            None => self.place_node(frame, fit, env, out),
        }
        if let Some((spec, start)) = group
            && out.focus_order.len() > start
        {
            out.focus_groups.push(FocusGroup { start, end: out.focus_order.len(), spec, rtl: env.rtl() });
        }
        // the ring is for the reader who travels by keys: a control the
        // mouse pressed holds focus and shows none, as in a browser
        if let (Some(state), Some(path)) = (control, target)
            && state.enabled && env.stamp.focus == Some(path.as_ref()) && env.stamp.focus_visible
        {
            out.draw(DrawCommand::StrokeRect {
                rect: frame, color: crate::theme::current().focus, width: 2.0,
                corner_radius: Corners::all(6.0),
            });
        }
        if env.accessibility && let Some(semantics) = self.carried_hints().and_then(|hints| hints.semantics.as_ref()) {
            let bounds = out.accessible_bounds(frame);
            semantics.collect(semantic_start, bounds, &out.accessibility_surface, &mut out.accessibility);
        }
        out.passive -= u32::from(passive);
        if holds {
            out.containing.pop();
        }
        if stuck {
            out.anchors.pop();
        }
        if let Some(trail) = out.landmarks.as_mut() {
            trail.leave();
        }
    }

    /// Does this node lay several children out side by side — the
    /// containing block of a sticky box among them? A wrapper of ONE box
    /// (a frame, a padding, a style, an overlay's base) is that box itself
    /// and bounds nothing: a block the size of the box would hold it still.
    fn holds_siblings(&self) -> bool {
        match self {
            LayoutNode::Stack { .. }
            | LayoutNode::Flow { .. }
            | LayoutNode::Grid { .. }
            | LayoutNode::Layered { .. }
            | LayoutNode::VirtualStack { .. }
            | LayoutNode::Split { .. } => true,
            // a component's body of several views is a column of them
            LayoutNode::Boundary { children, .. } => children.len() > 1,
            _ => false,
        }
    }

    /// The node itself, its own action aside.
    fn place_node(&self, frame: Rect, fit: &Fit, env: &LayoutEnv<'_>, out: &mut Placement) {
        match (self, fit.unshared()) {
            (LayoutNode::Placed { child, .. }, _) | (LayoutNode::Spanned { child, .. }, _) => {
                child.place(frame, fit, env, out)
            }
            (LayoutNode::Accessible { semantics, child }, _) => {
                let start = out.accessibility.len();
                child.place(frame, fit, env, out);
                if env.accessibility {
                    let bounds = out.accessible_bounds(frame);
                    semantics.collect(start, bounds, &out.accessibility_surface, &mut out.accessibility);
                }
            }
            // the record is the whole job: the child is placed at exactly
            // the frame this node was given, under this site as its parent
            (LayoutNode::Sited { site, mounted, reading, kind, modifier, child }, _) => {
                let index = u32::try_from(out.sites.len()).unwrap_or(u32::MAX);
                out.sites.push(crate::provenance::SitePlacement {
                    index,
                    parent: out.site_stack.last().copied(),
                    site: *site,
                    mounted: *mounted,
                    reading: reading.clone(),
                    kind: *kind,
                    modifier: *modifier,
                    frame,
                    path: out.boundary_stack.last().cloned(),
                });
                out.site_stack.push(index);
                child.place(frame, fit, env, out);
                out.site_stack.pop();
            }
            // visual leaves: the draw list is born here
            (LayoutNode::Text { content, highlights, truncation, .. }, Fit::Leaf) => {
                if recording_text_frames() {
                    out.text_frames.push(frame);
                }
                let content = content.get();
                let color = out.foreground.last().copied().unwrap_or_else(|| crate::theme::current().fg);
                // under a ramp, a color set nearer the text wins
                let own_ink = out.ramps.last().is_some_and(|(depth, _)| *depth < out.foreground.len());
                if let Some(dom) = out.dom.as_mut() {
                    // the WHOLE content, unwrapped: the browser re-breaks
                    // lines inside the same box with the same measures
                    dom.leaf(
                        crate::dom::DomKind::Text(crate::dom::DomText {
                            content: content.clone(),
                            color,
                            // the capture decides: it knows whether a
                            // hover ink is open above this leaf
                            inherits_ink: false,
                            font: env.font,
                            line_height: env.line_height.map(|height| height as f32),
                            text_align: env.text_align,
                            highlights: highlights.clone(),
                            truncation: *truncation,
                            inherits_face: false,
                            line_limit: env.line_limit,
                        }),
                        frame,
                    );
                    if own_ink {
                        dom.own_ink();
                    }
                }
                paragraph::place_text(
                    &content,
                    highlights.as_deref(),
                    *truncation,
                    frame,
                    color,
                    env,
                    out,
                );
            }

            (LayoutNode::Fill | LayoutNode::Rectangle, Fit::Leaf) => {
                let color = if matches!(self, LayoutNode::Rectangle) {
                    out.foreground.last().copied().unwrap_or(Color::FILL)
                } else {
                    Color::FILL
                };
                if let Some(dom) = out.dom.as_mut() {
                    dom.open(crate::dom::DomKind::Box, frame, frame.origin);
                    dom.set_background(color);
                    dom.close();
                }
                out.draw(DrawCommand::FillRect {
                    rect: frame,
                    color,
                    corner_radius: Corners::ZERO,
                });
            }

            (LayoutNode::Ellipse, Fit::Leaf) => {
                let color = out.foreground.last().copied().unwrap_or(Color::FILL);
                if let Some(source) = crate::shapes::ellipse_source(frame.size, color) {
                    if let Some(dom) = out.dom.as_mut() {
                        dom.leaf(
                            crate::dom::DomKind::Image(crate::dom::DomImage {
                                key: source.key(),
                                cover: false,
                                contain: false,
                            }),
                            frame,
                        );
                    }
                    out.draw(DrawCommand::Image { rect: frame, source, placement: ImagePlacement::Pixel });
                }
            }

            (
                LayoutNode::Field {
                    path,
                    content,
                    placeholder,
                    multiline,
                    auto_focus,
                    bare,
                    inset,
                    highlights,
                    secret,
                    autocomplete,
                    label,
                },
                Fit::Leaf,
            ) => {
                if env.accessibility {
                    let bounds = out.accessible_bounds(frame);
                    if let Some(bounds) = bounds.filter(|bounds| !bounds.is_empty()) {
                        out.accessibility.push(crate::accessibility::Placed {
                            level: None,
                            inside: None,
                            enabled: true,
                            checked: None,
                            expanded: None,
                            range: None,
                            path: Rc::from(path.as_str()),
                            role: if *secret { crate::accessibility::Role::PasswordField } else { crate::accessibility::Role::TextField },
                            label: Arc::clone(label.as_ref().unwrap_or(placeholder)),
                            value: (!*secret).then(|| Arc::clone(content)),
                            bounds: Some(bounds), surface: out.accessibility_surface.clone(), multiline: *multiline,
                        });
                    }
                }
                let multiline = *multiline;
                let secret = *secret;
                // Everything below draws and measures the string the
                // field SHOWS. For a secret field that is the mask —
                // same character count, so the caret and the selection
                // land on the same character; only their byte offsets
                // move, and `masked_index` is what moves them. The real
                // string never reaches the scene.
                let held = content;
                let masked;
                let content: &Arc<str> = if secret {
                    masked = Arc::from(crate::text_input::masked(held));
                    &masked
                } else {
                    held
                };
                let highlights = if secret { &None } else { highlights };
                if out.dom.is_some() {
                    // the browser's input owns focus, caret and
                    // composition — the record carries what the input
                    // HOLDS (a secret's mask is the browser's to draw:
                    // the element is a password box, and what it holds
                    // is what the binding reads back),
                    // and the THEME chrome rides the node's style (the
                    // same tokens the pixel paint below reads)
                    let theme = crate::theme::current();
                    let color = out
                        .foreground
                        .last()
                        .copied()
                        .unwrap_or(theme.fg);
                    if let Some(dom) = out.dom.as_mut() {
                        dom.leaf_styled(
                            crate::dom::DomKind::Field(Box::new(crate::dom::DomField {
                                path: path.clone(),
                                content: held.clone(),
                                placeholder: placeholder.clone(),
                                font: env.font,
                                color,
                                multiline,
                                secret,
                                autocomplete: *autocomplete,
                                label: label.clone(),
                            })),
                            frame,
                            // a bare field carries no ground, no edge
                            // and no rounding here either — the caller's
                            // own box is what shows
                            crate::dom::DomLook {
                                background: (!*bare).then_some(theme.field),
                                border: (!*bare).then_some((theme.field_border, 1.0)),
                                corner_radius: (!*bare)
                                    .then_some(Corners::all(FIELD_RADIUS)),
                                focus_border: (!*bare).then_some(theme.focus),
                                placeholder_color: Some(theme.placeholder),
                                ..crate::dom::DomLook::default()
                            },
                        );
                    }
                }
                // focus/caret/selection read from the env's STAMP, clamped
                // to the current content (the app may have swapped the
                // string outside the editor) — the tree never carried any
                // of this
                let focused = env.stamp.focus == Some(path.as_str());
                let state =
                    env.stamp.carets.get(path.as_str()).copied().unwrap_or_default();
                // the caret and the selection index the string the app
                // HOLDS; what is drawn is the string the field SHOWS.
                // The two agree character by character, and this is the
                // step between them.
                let clamp = |index: usize| {
                    if secret {
                        crate::text_input::masked_index(held, index)
                    } else {
                        crate::text_input::clamp_index(held, index)
                    }
                };
                let caret = (focused && env.stamp.caret_visible).then(|| clamp(state.caret));
                let selection = focused
                    .then(|| state.selection())
                    .flatten()
                    .map(|(start, end)| (clamp(start), clamp(end)))
                    .filter(|(start, end)| start < end);
                let marked = focused
                    .then_some(state.marked)
                    .flatten()
                    .map(|(start, end)| (clamp(start), clamp(end)))
                    .filter(|(start, end)| start < end);
                // field chrome: tokens read at PLACEMENT — a retheme
                // repaints without re-running a single body
                let theme = crate::theme::current();
                // a bare field paints no ground of its own: the caller's
                // background is the ground, and a grid cell has none
                let radius = if *bare { Corners::ZERO } else { Corners::all(FIELD_RADIUS) };
                if !*bare {
                    out.draw(DrawCommand::FillRect {
                        rect: frame,
                        color: theme.field,
                        corner_radius: radius,
                    });
                }
                // the placeholder walks the SAME path as the real text:
                // same origin, same font, same breaks — only the ink drops
                let sample: &Arc<str> = if content.is_empty() { placeholder } else { content };
                // a many-line field asks a PROBE for the line height
                // instead of measuring a whole note as one line; a
                // one-line field measures what it draws, as it always did
                let metrics = env.cache.get_or_measure(
                    if multiline { "0" } else { sample },
                    &env.font,
                    env.text,
                );
                // The line box owns caret, selection and scroll geometry;
                // the font keeps its own raster, centred by half-leading.
                let line_h = env.line_height.unwrap_or(metrics.height());
                let leading = (line_h - metrics.height()) / 2.0;
                let inset = field_inset(inset.as_deref());
                let inner = (frame.size.width - inset.leading - inset.trailing).max(0.0);
                let inner_h = (frame.size.height - inset.top - inset.bottom).max(0.0);
                // the leading inset is on the side the scene reads from
                let inset_left = if env.rtl() { inset.trailing } else { inset.leading };
                // one shape, one loop: the one-line field is the field
                // whose list of lines has one entry
                let single = [(0usize, sample.len())];
                let broken;
                let lines: &[(usize, usize)] = if multiline {
                    broken = env.cache.field_lines(path, sample, Some(sample), &env.font, inner, env.text);
                    &broken
                } else {
                    &single
                };
                // the run scrolls UNDER the box to keep the caret in
                // sight. The offset is engine state written by the
                // runtime from the caret — the same map a scroll box
                // reads, keyed by the field's own path — and it clamps
                // against THIS frame: a field that widens never leaves
                // a gap after the last glyph. A wrapped field has
                // nothing to give sideways, so it only ever rolls down
                let overflow_x =
                    if multiline { 0.0 } else { (metrics.width - inner).max(0.0) };
                let overflow_y = (lines.len() as Px * line_h - inner_h).max(0.0);
                let scroll = env.scroll_offsets.get(path).copied().unwrap_or_default();
                let offset = Point {
                    x: scroll.x.clamp(0.0, overflow_x),
                    y: scroll.y.clamp(0.0, overflow_y),
                };
                let text_origin = Point {
                    x: frame.origin.x + inset_left - offset.x,
                    y: frame.origin.y + inset.top - offset.y,
                };
                let run = Rect {
                    origin: Point { x: frame.origin.x + inset_left, y: frame.origin.y + inset.top },
                    size: Size { width: inner, height: inner_h },
                };
                // everything the field writes is cut by its own box:
                // a string longer than the field stops at the border
                // instead of painting over the neighbour
                out.push_clip(frame, if *bare { 0.0 } else { FIELD_RADIUS });
                let width_of = |from: usize, to: usize| {
                    env.cache.get_or_measure(&sample[from..to], &env.font, env.text).width
                };
                // where a line starts and which way it reads: anchored by
                // the SCENE, read by its first letter. A left-to-right line
                // in a left-to-right scene is where it always was and
                // measures nothing new; every other line knows its width
                let anchor_rtl = env.rtl();
                let line_placement = |start: usize, end: usize| -> (Px, Px, bool) {
                    let line_rtl = crate::text_input::reads_right_to_left(&sample[start..end]);
                    if !anchor_rtl
                        && !line_rtl
                        && matches!(
                            env.text_align,
                            None | Some(motor::views::TextAlignment::Leading)
                        )
                    {
                        return (text_origin.x, 0.0, false);
                    }
                    let line_w = width_of(start, end);
                    (field_run_x(run, offset.x, line_w, env.text_align, anchor_rtl, line_rtl), line_w, line_rtl)
                };
                let color = if content.is_empty() {
                    theme.placeholder
                } else {
                    out.foreground.last().copied().unwrap_or(theme.fg)
                };
                // a note of a thousand lines pays for the ones that show —
                // the same discipline the row window keeps, and the walk
                // starts at the first of them (a line before it is checked
                // anyway, for the rounding)
                let paint_top = leading.min(0.0);
                let paint_bottom = line_h.max(leading + metrics.height());
                let first = if line_h > 0.0 {
                    let before = ((paint_bottom - line_h) / line_h).ceil().max(0.0) as usize;
                    (((frame.origin.y - text_origin.y) / line_h).floor().max(0.0) as usize)
                        .saturating_sub(1).saturating_sub(before)
                } else {
                    0
                };
                for (index, &(start, end)) in lines.iter().enumerate().skip(first) {
                    let y = text_origin.y + index as Px * line_h;
                    if y + paint_top >= frame.origin.y + frame.size.height {
                        break;
                    }
                    if y + paint_bottom <= frame.origin.y {
                        continue;
                    }
                    let (line_x, _, line_rtl) = line_placement(start, end);
                    let spans = |head: usize, tail: usize| {
                        crate::text_engine::line_spans(
                            &sample[start..end],
                            head - start..tail - start,
                            &env.font,
                            env.text,
                            env.cache,
                        )
                    };
                    // selection behind the text
                    if let Some((from, to)) = selection {
                        let head = from.clamp(start, end);
                        let tail = to.clamp(start, end);
                        // a break INSIDE the selection reads as a sliver
                        // at the end of its line — without it a selected
                        // empty line would show nothing at all
                        let over = to > end && from <= end;
                        if head < tail || over {
                            let mut bands = spans(head, tail);
                            if over {
                                // A selected paragraph separator occupies the visual
                                // end of the line, beyond its text advance.
                                let edge = if line_rtl { 0.0 } else { width_of(start, end) };
                                bands.push(if line_rtl {
                                    edge - line_h / 2.0..edge
                                } else {
                                    edge..edge + line_h / 2.0
                                });
                            }
                            for band in bands {
                                out.draw(DrawCommand::FillRect {
                                    rect: Rect {
                                        origin: Point {
                                            x: line_x + band.start,
                                            y,
                                        },
                                        size: Size {
                                            width: band.end - band.start,
                                            height: line_h,
                                        },
                                    },
                                    color: theme.selection,
                                    corner_radius: Corners::ZERO,
                                });
                            }
                        }
                    }
                    if start < end {
                        // the SAME splitter a `text(…)` uses, on the
                        // same record — the placeholder is not the
                        // content, so its ranges would name nothing
                        emit_editor_line(
                            sample,
                            (start, end),
                            highlights.as_deref().filter(|_| !content.is_empty()),
                            Point { x: line_x, y: y + leading },
                            color,
                            env,
                            out,
                        );
                    }
                    // the live composition gets the IME underline (the
                    // caret's ink — the composition's visual pair)
                    if let Some((from, to)) = marked {
                        let head = from.clamp(start, end);
                        let tail = to.clamp(start, end);
                        if head < tail {
                            for band in spans(head, tail) {
                                out.draw(DrawCommand::FillRect {
                                    rect: Rect {
                                        origin: Point {
                                            x: line_x + band.start,
                                            y: y + line_h - 1.0,
                                        },
                                        size: Size {
                                            width: band.end - band.start,
                                            height: 1.0,
                                        },
                                    },
                                    color: theme.caret,
                                    corner_radius: Corners::ZERO,
                                });
                            }
                        }
                    }
                }
                // caret on top (the blink alternates via the stamp).
                // It belongs to the EARLIER line at a break, so End on a
                // wrapped line shows it where the typing is
                if let Some(caret) = caret {
                    use crate::text_input::CaretShape;
                    let shape = crate::reconciler::field_caret_shape(path);
                    let index = caret_line(lines, caret, shape);
                    let (start, end) = lines[index];
                    let next = content
                        .get(caret..)
                        .and_then(|tail| tail.chars().next())
                        .filter(|ch| *ch != '\n' && *ch != '\r')
                        .map(|_| crate::grapheme::next(content, caret))
                        .filter(|next| *next <= end);
                    // The empty insertion point is independent of its placeholder.
                    let (line_x, _, line_rtl) = if content.is_empty() {
                        (
                            field_run_x(run, 0.0, 0.0, env.text_align, anchor_rtl, false),
                            0.0,
                            false,
                        )
                    } else {
                        line_placement(start, end)
                    };
                    let line = if content.is_empty() {
                        ""
                    } else {
                        &sample[start..end]
                    };
                    let local = caret.saturating_sub(start);
                    let boundary = crate::text_engine::line_caret_x(
                        line,
                        local,
                        state.affinity,
                        &env.font,
                        env.text,
                        env.cache,
                    );
                    let mut bands = if shape == CaretShape::Bar {
                        vec![boundary..boundary + FIELD_CARET_W]
                    } else if let Some(next) = next {
                        crate::text_engine::line_spans(
                            line,
                            local..next - start,
                            &env.font,
                            env.text,
                            env.cache,
                        )
                    } else {
                        let width = env
                            .cache
                            .get_or_measure(" ", &env.font, env.text)
                            .width
                            .max(FIELD_CARET_W);
                        vec![if line_rtl {
                            boundary - width..boundary
                        } else {
                            boundary..boundary + width
                        }]
                    };
                    let height = if shape == CaretShape::Underline {
                        FIELD_CARET_W
                    } else {
                        line_h
                    };
                    let y = text_origin.y + index as Px * line_h;
                    for band in &mut bands {
                        band.end = band.end.max(band.start + FIELD_CARET_W);
                        let rect = Rect {
                            origin: Point {
                                x: line_x + band.start,
                                y: y + line_h - height,
                            },
                            size: Size {
                                width: band.end - band.start,
                                height,
                            },
                        };
                        out.draw(DrawCommand::FillRect {
                            rect,
                            color: theme.caret,
                            corner_radius: if shape == CaretShape::Bar {
                                Corners::all(FIELD_CARET_W / 2.0)
                            } else {
                                Corners::ZERO
                            },
                        });
                        if shape == CaretShape::Block && next.is_some() {
                            // Repaint the SAME shaped line through the block's clip.
                            // Shaping a selected substring would lose ligatures,
                            // kerning and its original directional context.
                            out.push_clip(rect, 0.0);
                            paragraph::emit_text_runs(
                                content,
                                (start, end),
                                None,
                                Point {
                                    x: line_x,
                                    y: y + leading,
                                },
                                theme.field,
                                env,
                                out,
                            );
                            out.pop_clip();
                        }
                    }
                }
                out.pop_clip();
                if !*bare {
                    out.draw(DrawCommand::StrokeRect {
                        rect: frame,
                        color: if focused { theme.focus } else { theme.field_border },
                        width: 1.0,
                        corner_radius: radius,
                    });
                }
                // the field is a pointer target (clicking focuses) —
                // clipped like any hit
                if let Some(visible) = clip_of(out, frame) {
                    out.hits.push((path.to_string(), visible));
                }
                out.fields.push(FieldPlacement {
                    path: path.clone(),
                    frame,
                    run,
                    text_origin: Point {
                        x: line_placement(lines[0].0, lines[0].1).0,
                        y: text_origin.y,
                    },
                    font: env.font,
                    line_height: line_h,
                    multiline,
                    auto_focus: *auto_focus,
                    secret,
                    autocomplete: *autocomplete,
                    direction: env.direction,
                    text_align: env.text_align,
                });
                if out.can_reveal_focus(frame) {
                    out.focus_order.push(FocusStop {
                        path: Rc::from(path.as_str()), frame,
                        region: out.scrolls.iter().rposition(|region| Some(&region.path) == out.region_stack.last()),
                        control: None,
                    });
                }
            }

            (LayoutNode::Leaf { .. }, Fit::Leaf) => {
                if let Some(dom) = out.dom.as_mut() {
                    dom.open(crate::dom::DomKind::Box, frame, frame.origin);
                    dom.set_border(Color::OUTLINE, 1.0);
                    dom.close();
                }
                out.draw(DrawCommand::StrokeRect {
                    rect: frame,
                    color: Color::OUTLINE,
                    width: 1.0,
                    corner_radius: Corners::ZERO,
                });
            }

            (LayoutNode::Custom { path, element }, Fit::Leaf) => {
                if env.accessibility
                    && !path.is_empty()
                    && let Some(range) = element.element().accessibility_range()
                {
                    out.accessibility.push(crate::accessibility::Placed {
                        level: None,
                        inside: None,
                        enabled: element.element().accepts_keys(),
                        checked: None,
                        expanded: None,
                        range: Some(range),
                        path: Rc::from(path.as_str()),
                        role: element.element().accessibility_role(),
                        label: Arc::from(""),
                        value: None,
                        bounds: out.accessible_bounds(frame),
                        surface: out.accessibility_surface.clone(),
                        multiline: false,
                    });
                }
                if env.accessibility && !path.is_empty() {
                    let nodes = element.element().accessibility_nodes(frame.size);
                    if !nodes.is_empty() {
                        let owner: Rc<str> = Rc::from(path.as_str());
                        let mut placed = Vec::new();
                        crate::accessibility::place(
                            &nodes,
                            &owner,
                            frame.origin,
                            &out.accessibility_surface,
                            &|rect| out.accessible_bounds(rect),
                            &mut placed,
                        );
                        out.accessibility.extend(placed);
                    }
                }
                let focusable = !path.is_empty()
                    && out.can_reveal_focus(frame)
                    && element.element().accepts_keys()
                    && !element.element().leaves_keyboard();
                if focusable {
                    out.focus_order.push(FocusStop {
                        path: Rc::from(path.as_str()), frame,
                        region: out.scrolls.iter().rposition(|region| Some(&region.path) == out.region_stack.last()),
                        control: None,
                    });
                }
                // what the clip lets through, in the box's own
                // coordinates — the paint and the events read the SAME
                // window, and a box inside a scroll learns its viewport
                // from it. No clip above means all of the box shows;
                // a clip that misses the box means none of it does.
                let window = out.current_clip().map_or(
                    Rect { origin: Point::ZERO, size: frame.size },
                    |clip| {
                        clip.intersection(frame).map_or(
                            Rect { origin: Point::ZERO, size: Size::default() },
                            |clip| Rect {
                                origin: Point {
                                    x: clip.origin.x - frame.origin.x,
                                    y: clip.origin.y - frame.origin.y,
                                },
                                size: clip.size,
                            },
                        )
                    },
                );
                // the phase the paint reads: the loop the nearest
                // `.looping(...)` opened, resolved against the box's
                // own clock. A box outside a loop paints phase zero; a
                // box without identity holds the still frame.
                let phase = match env.live {
                    Some(spec) if !path.is_empty() => match env.animator {
                        Some(animator) => {
                            animator.borrow_mut().resolve_phase(path, spec)
                        }
                        None => spec.quantise(spec.still),
                    },
                    Some(spec) => spec.quantise(spec.still),
                    None => 0.0,
                };
                // the box answers for the whole frame: a hit here never
                // falls through to what is painted underneath, and the
                // event finds the element by this path — unless the box,
                // or a subtree around it, declines the pointer
                let pointer = out.passive == 0 && element.element().takes_pointer();
                let placed = if path.is_empty() {
                    None
                } else {
                    let visible = out.current_clip().map_or(Some(frame), |clip| {
                        frame.intersection(clip)
                    });
                    if let Some(visible) = visible.filter(|_| pointer) {
                        out.hits.push((path.to_string(), visible));
                    }
                    if visible.is_some() || focusable {
                        out.customs.push(CustomPlacement {
                            path: path.clone(),
                            frame,
                            visible: window,
                            region: out.region_stack.last().cloned(),
                            font: env.font,
                            ink: out.foreground.last().copied().unwrap_or(Color::BLACK),
                            element: element.clone(),
                            live: env.live,
                            overlay: false,
                            composited: out.compositing > 0,
                            covered: false,
                            slice: (0, 0),
                            direction: env.direction,
                            pointer,
                            anchor: out.popover_anchor,
                        });
                        Some(out.customs.len() - 1)
                    } else { None }
                };
                // what the app paints is PIXELS: on the element lowering
                // the box becomes a canvas island, and the island slices
                // exactly the commands between here and the close
                let start = out.display.len();
                if let Some(dom) = out.dom.as_mut() {
                    // the island covers what is VISIBLE, never the whole
                    // box: a box that declared four thousand points of
                    // content would otherwise mint a canvas that tall,
                    // and the paint inside it is one screen anyway
                    dom.open_canvas(
                        Rect {
                            origin: Point {
                                x: frame.origin.x + window.origin.x,
                                y: frame.origin.y + window.origin.y,
                            },
                            size: window.size,
                        },
                        start,
                        pointer,
                    );
                }
                // the box cannot paint outside itself — the clip is the
                // framework's, never the app's promise
                out.push_clip(frame, 0.0);
                let focused = env.stamp.focus == Some(path.as_str()) && !path.is_empty();
                // the overlay's island road: open when the shell can layer
                // it, for a box with a name, outside a loop, on the pixel
                // world (the element world has islands of its own)
                let layered = out.compositing == 0
                    && overlay_layers()
                    && env.live.is_none()
                    && placed.is_some()
                    && out.dom.is_none();
                let ctx = crate::custom::PaintCtx {
                    frame,
                    visible: window,
                    metrics: crate::custom::Metrics::new(env.text, env.cache, env.font),
                    focused,
                    caret_visible: focused && env.stamp.caret_visible,
                    phase,
                    scale: env.scale,
                    touch: env.touch,
                    overlay_layered: layered,
                    direction: env.direction,
                    anchor: out.popover_anchor,
                };
                let ink = out.foreground.last().copied().unwrap_or(Color::BLACK);
                // a box that asked to keep its picture is painted once for
                // each version, size and look, in its OWN coordinates, and
                // replayed at its place. Never a box that moves on its own:
                // one under a loop, one that holds the keyboard, one on the
                // element lowering.
                let kept = element.cached_version().filter(|_| {
                    let focus = !focused || element.cached_through_focus();
                    env.live.is_none() && focus && out.dom.is_none() && !path.is_empty()
                });
                // a box NO PIXEL can show — its clip came out empty. One that
                // keeps its picture promised that its paint is only a
                // picture, so there is nothing to do. Any other box may read
                // `paint` as "this frame happened" (a sensor posts its size
                // from it, a tail follows its end), so the call is still
                // made — into a list nobody reads.
                let unseen = out.muted > 0;
                let painted_from = out.display.len();
                let replayed = unseen && kept.is_some();
                let replayed = replayed || kept.is_some_and(|version| {
                    let theme = crate::theme::version();
                    let fresh = |picture: &Picture| {
                        picture.version == version
                            && picture.size == frame.size
                            && picture.scale == env.scale
                            && picture.font == env.font
                            && picture.ink == ink
                            && picture.theme == theme
                            && picture.touch == env.touch
                    };
                    let known = PICTURES.with(|pictures| {
                        pictures.borrow().get(path.as_str()).filter(|picture| fresh(picture)).map(
                            |picture| picture.commands.clone(),
                        )
                    });
                    let commands = match known {
                        Some(commands) => commands,
                        None => {
                            // painted WHOLE, at the origin: the kept picture
                            // serves every place the box is scrolled to
                            let whole = crate::custom::PaintCtx {
                                frame: Rect { origin: Point::ZERO, size: frame.size },
                                visible: Rect { origin: Point::ZERO, size: frame.size },
                                metrics: crate::custom::Metrics::new(env.text, env.cache, env.font),
                                focused: false,
                                caret_visible: false,
                                phase: 0.0,
                                scale: env.scale,
                                touch: env.touch,
                                overlay_layered: layered,
                                direction: env.direction,
                                anchor: out.popover_anchor.map(|anchor| Rect {
                                    origin: Point {
                                        x: anchor.origin.x - frame.origin.x,
                                        y: anchor.origin.y - frame.origin.y,
                                    },
                                    size: anchor.size,
                                }),
                            };
                            let mut recorded = DisplayList::default();
                            let mut painter = crate::custom::Painter::new(
                                &mut recorded,
                                Point::ZERO,
                                env.font,
                                ink,
                            );
                            crate::stats::note_paint();
                            motor::identity::begin_paint(path.as_str());
                            element.element().paint(&whole, &mut painter);
                            motor::identity::end_paint();
                            let movable =
                                recorded.iter().all(|command| command.translated(Point::ZERO).is_some());
                            let commands: Option<Rc<[DrawCommand]>> =
                                movable.then(|| recorded.commands.into());
                            PICTURES.with(|pictures| {
                                let mut pictures = pictures.borrow_mut();
                                if pictures.len() >= KEPT_PICTURES {
                                    pictures.clear();
                                }
                                pictures.insert(
                                    path.clone(),
                                    Picture {
                                        version,
                                        size: frame.size,
                                        scale: env.scale,
                                        font: env.font,
                                        ink,
                                        theme,
                                        touch: env.touch,
                                        commands: commands.clone(),
                                    },
                                );
                            });
                            commands
                        }
                    };
                    match commands {
                        Some(commands) => {
                            crate::stats::note_picture_replayed();
                            for command in commands.iter() {
                                if let Some(placed) = command.translated(frame.origin) {
                                    out.display.push(placed);
                                }
                            }
                            true
                        }
                        // it paints what cannot be moved: the old road
                        None => false,
                    }
                });
                if !replayed {
                    let mut scratch = std::mem::take(&mut out.unseen);
                    let target = if unseen { &mut scratch } else { &mut out.display };
                    let mut painter = crate::custom::Painter::new(target, frame.origin, env.font, ink);
                    crate::stats::note_paint();
                    motor::identity::begin_paint(path.as_str());
                    element.element().paint(&ctx, &mut painter);
                    motor::identity::end_paint();
                    scratch.commands.clear();
                    out.unseen = scratch;
                }
                // a box paints through its own painter, not through `draw`:
                // what it painted — or replayed — outside the clip it stands
                // under goes the same way every other command does. An editor
                // paints a line past each edge of its window, and a chart half
                // under the fold replays all of itself
                if !out.keep_unseen && !out.skip_display {
                    let clip = out.clip.last().copied();
                    out.display.cut_unseen_from(painted_from, clip);
                }
                out.pop_clip();
                let end = out.display.len();
                if let Some(dom) = out.dom.as_mut() {
                    dom.close_canvas(end);
                }
                // the retained placement remembers which commands are
                // the box's — a live box repaints exactly this slice
                if let Some(index) = placed {
                    out.customs[index].slice = (start, end);
                }
                // The box's OVERLAY — a caret, a mark that moves on its own
                // — is an island of its own when the shell can layer it:
                // what it paints is carved out of the scene and presented
                // above it, and a write that reaches only what the overlay
                // read repaints the layer, never the window. Painted in the
                // box's coordinates, under the box's clip, into the scene
                // like any command; the placement remembers the slice.
                if layered && !unseen && !out.skip_display {
                    let overlay_from = out.display.len();
                    out.push_clip(frame, 0.0);
                    let mut painter =
                        crate::custom::Painter::new(&mut out.display, frame.origin, env.font, ink);
                    let island = overlay_path(path);
                    motor::identity::begin_paint(&island);
                    let covered = element.element().paint_overlay(&ctx, &mut painter);
                    motor::identity::end_paint();
                    // a caret below the fold is painted and goes, like
                    // every command no pixel can show
                    if !out.keep_unseen {
                        let clip = out.clip.last().copied();
                        out.display.cut_unseen_from(overlay_from, clip);
                    }
                    out.pop_clip();
                    let overlay_end = out.display.len();
                    if let Some(shown) = covered.and_then(|local| local.intersection(window)) {
                        out.customs.push(CustomPlacement {
                            path: island,
                            frame: Rect {
                                origin: Point {
                                    x: frame.origin.x + shown.origin.x,
                                    y: frame.origin.y + shown.origin.y,
                                },
                                size: shown.size,
                            },
                            visible: Rect { origin: Point::ZERO, size: shown.size },
                            region: out.region_stack.last().cloned(),
                            font: env.font,
                            ink,
                            element: element.clone(),
                            live: None,
                            overlay: true,
                            composited: false,
                            covered: false,
                            slice: (overlay_from, overlay_end),
                            direction: env.direction,
                            pointer,
                            anchor: out.popover_anchor,
                        });
                    }
                }
            }

            (LayoutNode::Host { path, spec }, Fit::Leaf) => {
                // the same window a custom box reads: what the clip
                // lets through, in the box's own coordinates — the
                // shell clips the platform view by it, so a host
                // inside a scroll region never escapes it
                let window = out.current_clip().map_or(
                    Rect { origin: Point::ZERO, size: frame.size },
                    |clip| {
                        clip.intersection(frame).map_or(
                            Rect { origin: Point::ZERO, size: Size::default() },
                            |clip| Rect {
                                origin: Point {
                                    x: clip.origin.x - frame.origin.x,
                                    y: clip.origin.y - frame.origin.y,
                                },
                                size: clip.size,
                            },
                        )
                    },
                );
                // a host without identity is decoration: nothing to
                // key the platform view by, so nothing mounts
                if !path.is_empty() {
                    // the box reports its rectangle — the app decides
                    // what may cross the island and what repositions
                    out.frames.record_named(path, frame);
                    out.hosts.push(HostPlacement {
                        path: path.clone(),
                        frame,
                        visible: window,
                        region: out.region_stack.last().cloned(),
                        spec: spec.clone(),
                        mark: out.display.len(),
                    });
                }
                // no draw command: the scene keeps the ground, and the
                // platform composites the view above it
            }

            (LayoutNode::Sheet { path, content, child, surface }, Fit::Wrapped(_, fit)) => {
                child.place(frame, fit, env, out);
                // the line the modal draws: everything recorded from
                // here on is ABOVE it, and the walk back stops at the
                // mark instead of reaching under it
                out.accessibility.clear();
                out.focus_floor = out.focus_order.len();
                out.focus_scope = Some(Rc::from(path.as_str()));
                out.modal_floor = Some(ModalFloor {
                    hits: out.hits.len(),
                    scrolls: out.scrolls.len(),
                    tooltips: out.tooltips.len(),
                    menus: out.menus.len(),
                    drag_sources: out.drag_sources.len(),
                    drops: out.drops.len(),
                    hosts: out.hosts.len(),
                });
                // and out of the scene, on the popover's own road
                out.overlay_queue.push(QueuedOverlay {
                    path: path.clone(),
                    focus: PopoverFocus::Scope,
                    side: None,
                    surface: surface.clone(),
                    node: Rc::clone(content),
                    anchor: frame,
                    anchor_visible: true,
                    direction: env.direction,
                });
            }

            (LayoutNode::Anchored { path, side, focus, overlay, child }, Fit::Wrapped(_, fit)) => {
                child.place(frame, fit, env, out);
                // the REAL anchor: un-shift the in-flight animation
                // (the popover never chases a sliding row — the same
                // contract as the retained boundary frames)
                let shift = env.anim.map(|scope| scope.shift).unwrap_or((0.0, 0.0));
                let anchor = Rect {
                    origin: Point {
                        x: frame.origin.x - shift.0,
                        y: frame.origin.y - shift.1,
                    },
                    size: frame.size,
                };
                let anchor_visible = out
                    .current_clip()
                    .is_none_or(|clip| anchor.intersection(clip).is_some());
                out.overlay_queue.push(QueuedOverlay {
                    path: path.clone(),
                    focus: *focus,
                    side: Some(side.physical(env.rtl())),
                    surface: OverlaySurface::Layer,
                    node: Rc::clone(overlay),
                    anchor,
                    anchor_visible,
                    direction: env.direction,
                });
            }

            (LayoutNode::Hinted { child, .. }, Fit::Wrapped(_, fit)) => {
                child.place(frame, fit, env, out);
            }

            (LayoutNode::BoundaryHint { .. }, Fit::Leaf) => {}

            (LayoutNode::ExactLayout { child }, Fit::Wrapped(_, fit)) => {
                child.place(frame, fit, env, out);
            }

            (LayoutNode::Turned { turn, child }, Fit::Wrapped(_, fit)) => {
                // the child places upright in the box with its axes
                // swapped back, at the same corner; what it painted then
                // turns into the frame it was given
                let size = if turn.swaps_axes() {
                    Size { width: frame.size.height, height: frame.size.width }
                } else {
                    frame.size
                };
                let upright = Rect { origin: frame.origin, size };
                if let Some(dom) = out.dom.as_mut() {
                    dom.open_turned(frame, size, *turn);
                }
                let from = out.display.len();
                child.place(upright, fit, env, out);
                out.display.turn_from(from, upright, *turn, |slice, font| {
                    env.cache.get_or_measure(slice, font, env.text).ascent
                });
                if let Some(dom) = out.dom.as_mut() {
                    dom.close_turned();
                }
            }

            (LayoutNode::IgnoresSafeArea { child }, Fit::Wrapped(_, fit)) => {
                let Some(safe) = out.safe else {
                    // no inset anywhere: the node is glass
                    child.place(frame, fit, env, out);
                    return;
                };
                let grown = safe.reclaim(frame);
                if grown == frame {
                    child.place(frame, fit, env, out);
                    return;
                }
                // the child is measured once more, at the size it
                // reclaimed; nothing below it reclaims again
                let (_, fit) = child.measure(Proposal::exact(grown.size), env);
                let kept = out.safe.take();
                child.place(grown, &fit, env, out);
                out.safe = kept;
            }

            (LayoutNode::DragRegion { child }, Fit::Wrapped(_, fit)) => {
                child.place(frame, fit, env, out);
                // clipped like a hit: what is not visible cannot drag
                let region = match out.current_clip() {
                    Some(clip) => frame.intersection(clip),
                    None => Some(frame),
                };
                if let Some(region) = region {
                    out.drag_regions.push(region);
                }
            }

            (LayoutNode::ControlRegion { control, child }, Fit::Wrapped(_, fit)) => {
                child.place(frame, fit, env, out);
                // clipped like a hit: what is not visible is no button
                let region = match out.current_clip() {
                    Some(clip) => frame.intersection(clip),
                    None => Some(frame),
                };
                if let Some(region) = region {
                    out.control_regions.push((*control, region));
                }
            }

            (LayoutNode::Tooltip { text, side, child }, Fit::Wrapped(_, fit)) => {
                if let Some(dom) = out.dom.as_mut() {
                    // in element mode the browser owns the wait and the
                    // bubble — the text lands as a data attribute on
                    // the child's own element
                    dom.arm_tooltip(text.clone());
                }
                // recorded BEFORE the child, so the vector runs outer
                // to inner and the reverse walk finds the INNERMOST
                // explanation first — a tooltip on a chip inside a card
                // is the chip's. Clipped like a hit: what is not visible
                // explains nothing.
                if let Some(rect) = clip_of(out, frame) {
                    // the side as the window sees it, decided here where
                    // the direction is known; the bubble's own math is
                    // physical
                    out.tooltips.push(TooltipRegion {
                        text: text.clone(),
                        side: side.physical(env.rtl()),
                        rect,
                    });
                }
                child.place(frame, fit, env, out);
            }

            (LayoutNode::ContextSource { items, on_click, child }, Fit::Wrapped(_, fit)) => {
                // outer before inner: the innermost menu wins the press
                if let Some(rect) = clip_of(out, frame) {
                    out.menus.push(MenuRegion {
                        items: items.clone(),
                        rect,
                        on_click: on_click.clone(),
                        direction: env.direction,
                    });
                }
                child.place(frame, fit, env, out);
            }

            (LayoutNode::DragSource { payload, child }, Fit::Wrapped(_, fit)) => {
                // outer before inner: what the hand lifts is the
                // innermost thing under it, never the card around it
                if let Some(rect) = clip_of(out, frame) {
                    out.drag_sources.push(DragSourceRegion { payload: payload.clone(), rect });
                }
                child.place(frame, fit, env, out);
            }

            (LayoutNode::DropTarget { accepts, action, over, child }, Fit::Wrapped(_, fit)) => {
                let region = clip_of(out, frame);
                // the ROUTE is recorded before the descent, so the
                // vector runs outer to inner and the runtime's reverse
                // walk answers with the innermost target — a chip
                // inside a pane takes its own drop. Siblings are
                // untouched: the one placed later still enters later.
                if let Some(rect) = region {
                    out.drops.push(DropRegion {
                        accepts: *accepts,
                        action: action.clone(),
                        over: over.clone(),
                        rect,
                        frame,
                        direction: env.direction,
                    });
                }
                child.place(frame, fit, env, out);
                // the RING is paint, and paint runs the other way: it
                // has to cover the child in the draw list and be the
                // later sibling in the element tree. Routing order and
                // paint order are deliberately opposite here.
                if let Some(rect) = region {
                    // a compatible drag over THIS box: the framework
                    // rings it — the drop focus every platform draws.
                    // A box that paints its OWN preview gets no ring:
                    // one affordance per target, and the app's wins.
                    let ringed = over.is_none()
                        && env
                            .stamp
                            .interaction
                            .drag
                            .as_ref()
                            .is_some_and(|live| live.over == Some(rect));
                    if ringed {
                        let accent = crate::theme::current().accent;
                        out.draw(DrawCommand::StrokeRect {
                            rect: frame,
                            color: accent,
                            width: 2.0,
                            corner_radius: Corners::all(6.0),
                        });
                        // element mode never reads the draw list, so the
                        // ring must be an ELEMENT there — a box with a
                        // border, born with the drag and dying with it
                        if let Some(dom) = out.dom.as_mut() {
                            dom.leaf_styled(
                                crate::dom::DomKind::Box,
                                frame,
                                crate::dom::DomLook {
                                    border: Some((accent, 2.0)),
                                    corner_radius: Some(Corners::all(6.0)),
                                    ..crate::dom::DomLook::default()
                                },
                            );
                        }
                    }
                }
            }

            (LayoutNode::Image { source, fit, .. }, Fit::Leaf) => match source {
                // the print-parity stub draws the SAME outline box the
                // old Leaf did — goldens hold by construction
                None => {
                    if let Some(dom) = out.dom.as_mut() {
                        dom.open(crate::dom::DomKind::Box, frame, frame.origin);
                        dom.set_border(Color::OUTLINE, 1.0);
                        dom.close();
                    }
                    out.draw(DrawCommand::StrokeRect {
                        rect: frame,
                        color: Color::OUTLINE,
                        width: 1.0,
                        corner_radius: Corners::ZERO,
                    });
                }
                Some(source) => {
                    let cover = *fit == Some(ContentMode::Fill);
                    if let Some(dom) = out.dom.as_mut() {
                        dom.leaf(
                            crate::dom::DomKind::Image(crate::dom::DomImage {
                                key: source.key(),
                                cover,
                                contain: false,
                            }),
                            frame,
                        );
                    }
                    if cover {
                        // Fill spills over the frame on one axis — the
                        // clip is built in, never a separate modifier
                        if let Some(rect) = cover_rect(frame, intrinsic_of(env.images, source)) {
                            out.push_clip(frame, 0.0);
                            out.draw(DrawCommand::Image {
                                rect,
                                source: if env.mirrors() { source.mirrored() } else { source.clone() },
                                placement: ImagePlacement::Pixel,
                            });
                            out.pop_clip();
                        }
                    } else if frame.size.width > 0.0 && frame.size.height > 0.0 {
                        // a picture keeps its face unless its view asked
                        // to flip with the scene
                        out.draw(DrawCommand::Image {
                            rect: frame,
                            source: if env.mirrors() { source.mirrored() } else { source.clone() },
                            placement: ImagePlacement::Pixel,
                        });
                    }
                }
            },

            (LayoutNode::Icon { symbol, forced, turn, .. }, Fit::Leaf) => {
                // the ink is the INHERITED one, the same line Text
                // reads — .foreground_color and the hover/press inks
                // reach a glyph with zero new API
                let color = out
                    .foreground
                    .last()
                    .copied()
                    .unwrap_or_else(|| crate::theme::current().fg);
                if let Some(dom) = out.dom.as_mut() {
                    // the capture re-stamps the ink from its own stack
                    dom.leaf(
                        crate::dom::DomKind::Icon(crate::dom::DomIcon {
                            key: symbol.key,
                            symbol: *symbol,
                            color,
                            inherits_ink: false,
                            forced: *forced,
                            turn: *turn,
                        }),
                        frame,
                    );
                }
                let side = frame.size.width.min(frame.size.height);
                if side > 0.0 {
                    let rect = Rect {
                        origin: Point {
                            x: frame.origin.x + (frame.size.width - side) / 2.0,
                            y: frame.origin.y + (frame.size.height - side) / 2.0,
                        },
                        size: Size { width: side, height: side },
                    };
                    let glyph = match (*forced, *turn) {
                        (true, 0.0) => ImageSource::symbol_forced(*symbol, color),
                        (false, 0.0) => ImageSource::symbol(*symbol, color),
                        (forced, turn) => ImageSource::symbol_turned(
                            *symbol,
                            color,
                            forced,
                            crate::angle::Angle::radians(f64::from(turn)),
                        ),
                    };
                    // a glyph that points the way flips with the scene
                    // when its view said so; its identity carries the flip
                    out.draw(DrawCommand::Image {
                        rect,
                        source: if env.mirrors() { glyph.mirrored() } else { glyph },
                        placement: ImagePlacement::Pixel,
                    });
                }
            }

            (
                LayoutNode::Grid {
                    columns,
                    spacing,
                    row_spacing,
                    align,
                    vertical,
                    children,
                },
                fit @ Fit::Grid { .. },
            ) => {
                grid::Tracks {
                    columns: (*columns).max(1),
                    gap: *spacing,
                    row_gap: *row_spacing,
                    align: *align,
                    vertical: *vertical,
                }
                .place(children, frame, fit, env, out);
            }
            (LayoutNode::Stack { axis, spacing, align, children, .. }, Fit::Children(fits)) => {
                place_stack(*axis, *spacing, *align, children, frame, fits, env, out);
            }

            (
                LayoutNode::Flow { spacing, line_spacing, align, children },
                Fit::Lines(lines, fits),
            ) => {
                place_flow(*spacing, *line_spacing, *align, children, frame, lines, fits, env, out);
            }

            (
                LayoutNode::Split { path, axis, unit, min_a, min_b, trailing, children, .. },
                Fit::Children(fits),
            ) => {
                // the seam's metrics, read before the fits move into
                // the placing loop
                let lane_main = |index: usize| {
                    fits.get(index).map_or(0.0, |(size, _): &(Size, Fit)| match axis {
                        Axis::Horizontal => size.width,
                        Axis::Vertical => size.height,
                    })
                };
                let seam_center = lane_main(0) + lane_main(1) / 2.0;
                // what the lanes share: a fractional drag divides by
                // THIS, never by the frame (the divider is not room)
                let room = (lane_main(0) + lane_main(2)).max(0.0);
                // lanes in measure order: A, divider, B — each filling
                // the frame's cross extent, from the leading edge (the
                // right one in a right-to-left scene: lane A stands there)
                let rtl = *axis == Axis::Horizontal && env.rtl();
                let mut cursor = 0.0;
                for (child, (size, fit)) in children.iter().zip(fits) {
                    let (origin, lane) = match axis {
                        Axis::Horizontal => (
                            Point { x: leading_x(frame, cursor, size.width, rtl), y: frame.origin.y },
                            Size { width: size.width, height: frame.size.height },
                        ),
                        Axis::Vertical => (
                            Point { x: frame.origin.x, y: frame.origin.y + cursor },
                            Size { width: frame.size.width, height: size.height },
                        ),
                    };
                    child.place(Rect { origin, size: lane }, fit, env, out);
                    cursor += match axis {
                        Axis::Horizontal => size.width,
                        Axis::Vertical => size.height,
                    };
                }
                // the grip band, centered on the divider — pushed AFTER
                // the lanes so the reverse hit walk finds it first, and
                // clipped like every hit (an off-screen seam cannot drag)
                let seam = {
                    let center = seam_center;
                    match axis {
                        Axis::Horizontal => Rect {
                            origin: Point {
                                x: if rtl {
                                    frame.origin.x + frame.size.width - center - SPLIT_GRIP / 2.0
                                } else {
                                    frame.origin.x + center - SPLIT_GRIP / 2.0
                                },
                                y: frame.origin.y,
                            },
                            size: Size { width: SPLIT_GRIP, height: frame.size.height },
                        },
                        Axis::Vertical => Rect {
                            origin: Point {
                                x: frame.origin.x,
                                y: frame.origin.y + center - SPLIT_GRIP / 2.0,
                            },
                            size: Size { width: frame.size.width, height: SPLIT_GRIP },
                        },
                    }
                };
                if let Some(visible) = clip_of(out, seam) {
                    out.hits.push((format!("{path}/#split"), visible));
                }
                out.splits.push(SplitPlacement {
                    path: path.clone(),
                    frame,
                    axis: *axis,
                    unit: *unit,
                    room,
                    min_a: *min_a,
                    min_b: *min_b,
                    trailing: *trailing,
                    direction: env.direction,
                });
            }

            (LayoutNode::Overlay { at, behind, layer, child }, Fit::Children(fits)) => {
                let (base_size, base_fit) = (fits[0].0, &fits[0].1);
                let (layer_size, layer_fit) = (fits[1].0, &fits[1].1);
                // a layer that FILLED the measured box follows the real
                // frame instead: the parent may have handed the base
                // more room than it asked for, and a rule that crossed
                // the box must still cross it. A layer larger than the
                // box keeps its size and overflows it, as SwiftUI's does
                let stretch = |axis_layer: Px, axis_base: Px, axis_frame: Px| {
                    if (axis_layer - axis_base).abs() <= 1e-9 { axis_frame } else { axis_layer }
                };
                let size = Size {
                    width: stretch(layer_size.width, base_size.width, frame.size.width),
                    height: stretch(layer_size.height, base_size.height, frame.size.height),
                };
                // an anchor is named from the leading side: a badge at
                // TOP_LEADING parks in the top right of a scene that
                // reads right to left
                let at = if env.rtl() { at.flipped() } else { *at };
                let origin = Point {
                    x: frame.origin.x + (frame.size.width - size.width) * at.x,
                    y: frame.origin.y + (frame.size.height - size.height) * at.y,
                };
                let layer_frame = Rect { origin, size };
                // paint order IS the declaration: behind goes first.
                // In element mode the tree order is the paint order, so
                // the same two calls do the whole job there too — and
                // the layer scope tells the glue that what it paints
                // lets the pointer through
                let paint_layer = |out: &mut Placement| {
                    if let Some(dom) = out.dom.as_mut() {
                        dom.enter_layer();
                    }
                    layer.place(layer_frame, layer_fit, env, out);
                    if let Some(dom) = out.dom.as_mut() {
                        dom.leave_layer();
                    }
                };
                if *behind {
                    paint_layer(out);
                    child.place(frame, base_fit, env, out);
                } else {
                    child.place(frame, base_fit, env, out);
                    paint_layer(out);
                }
            }

            (LayoutNode::Layered { align, vertical, modal, children }, Fit::Children(fits)) => {
                for (index, (child, (size, fit))) in children.iter().zip(fits).enumerate() {
                    // a modal pile draws its line here: everything
                    // recorded from now on is ABOVE, and the walk back
                    // stops at this mark instead of reaching under it
                    if *modal && index > 0 {
                        out.accessibility.clear();
                        out.focus_floor = out.focus_order.len();
                        out.focus_scope = Some(Rc::from("#modal-layer"));
                        out.modal_floor = Some(ModalFloor {
                            hits: out.hits.len(),
                            scrolls: out.scrolls.len(),
                            tooltips: out.tooltips.len(),
                            menus: out.menus.len(),
                            drag_sources: out.drag_sources.len(),
                            drops: out.drops.len(),
                            hosts: out.hosts.len(),
                        });
                    }
                    // two edges: a 2pt accent bar at `.leading` hugs the
                    // leading side and still centers vertically, and a
                    // badge at `.topTrailing` takes the corner
                    let origin = child.placed_at().map_or_else(
                        || Point {
                            x: align_x(frame, size.width, *align, env.rtl()),
                            y: frame.origin.y
                                + align_offset(frame.size.height, size.height, *vertical),
                        },
                        |at| Point {
                            x: frame.origin.x + at.x,
                            y: frame.origin.y + at.y,
                        },
                    );
                    child.place(
                        Rect {
                            origin,
                            size: *size,
                        },
                        fit,
                        env,
                        out,
                    );
                }
            }

            (LayoutNode::Padding { edges, child }, Fit::Wrapped(child_size, fit)) => {
                // the leading inset is on the side the scene reads from
                let origin = Point {
                    x: leading_x(frame, edges.leading, child_size.width, env.rtl()),
                    y: frame.origin.y + edges.top,
                };
                child.place(Rect { origin, size: *child_size }, fit, env, out);
            }

            (LayoutNode::Frame { align, vertical, child, .. }, Fit::Wrapped(child_size, fit)) => {
                let origin = Point {
                    x: align_x(frame, child_size.width, *align, env.rtl()),
                    y: frame.origin.y + align_offset(frame.size.height, child_size.height, *vertical),
                };
                child.place(Rect { origin, size: *child_size }, fit, env, out);
            }

            (LayoutNode::Hug { child, .. }, Fit::Wrapped(_, fit)) => {
                // The frame, never the child's measured size: a region placed
                // smaller than what it measured is exactly what travels.
                child.place(frame, fit, env, out);
            }

            (LayoutNode::MaxFrame { align, vertical, child, .. }, Fit::Wrapped(child_size, fit))
            | (LayoutNode::FlexFrame { align, vertical, child, .. }, Fit::Wrapped(child_size, fit))
            | (LayoutNode::MinFrame { align, vertical, child, .. }, Fit::Wrapped(child_size, fit)) => {
                let x = align_x(frame, child_size.width, *align, env.rtl());
                let y = frame.origin.y + align_offset(frame.size.height, child_size.height, *vertical);
                child.place(Rect { origin: Point { x, y }, size: *child_size }, fit, env, out);
            }

            (
                LayoutNode::Scroll { path, target, axes, commanded, indicators, child, .. },
                Fit::ScrollContent(content, fit),
            ) => {
                // per-axis travel over SNAPPED values: "scrollable by
                // 0.000001px" does not exist here by construction
                let max_x = (content.width.round() - frame.size.width.round()).max(0.0);
                let max_y = (content.height.round() - frame.size.height.round()).max(0.0);
                let raw = path
                    .as_deref()
                    .and_then(|path| env.scroll_offsets.get(path))
                    .copied()
                    .unwrap_or_default();
                // content that shrank re-clamps here — the retained
                // offset never leaves the region in no man's land
                let offset =
                    Point { x: raw.x.clamp(0.0, max_x), y: raw.y.clamp(0.0, max_y) };
                out.push_clip(frame, 0.0);
                // the offset counts from the content's LEADING edge: zero
                // shows its start, which right to left is its right end
                // — the content hangs out past the frame's left edge and
                // travels right as the offset grows
                let content_origin = Point {
                    x: if env.rtl() {
                        frame.origin.x + frame.size.width - content.width + offset.x
                    } else {
                        frame.origin.x - offset.x
                    },
                    y: frame.origin.y - offset.y,
                };
                // animated origins below anchor to the content box —
                // scrolling moves them 1:1, never through a spring
                out.anchors.push(content_origin);
                // a virtual child reports misses against THIS region,
                // and its measured geometry is snapshot material
                let (row_extent, row_offsets) = match fit.unshared() {
                    Fit::Virtual { row_extent, offsets, .. } => {
                        (Some(*row_extent), offsets.clone())
                    }
                    _ => (None, None),
                };
                if let Some(path) = path {
                    let parent = out.scrolls.iter().rposition(|region| Some(&region.path) == out.region_stack.last());
                    out.region_stack.push(path.clone());
                    // BEFORE the child, which puts the regions in the
                    // paint order every other list here already keeps:
                    // a child paints over its parent and a later layer
                    // over the one it covers, so walking back finds the
                    // innermost region of the topmost layer in one pass
                    out.scrolls.push(ScrollRegion {
                        parent,
                        path: path.clone(),
                        frame,
                        content: *content,
                        target: target.clone(),
                        commanded: *commanded,
                        // a region inside an animation scope reveals its
                        // target through the spring instead of snapping
                        anim: env.anim.map(|scope| scope.spec),
                        row_extent,
                        row_offsets,
                        direction: env.direction,
                        indicators: *indicators,
                    });
                }
                if let Some(dom) = out.dom.as_mut() {
                    // viewport element + a content element sized to the
                    // FULL extent (the browser scrolls through it; a
                    // virtual list keeps the geometry honest the same
                    // way). the offset lives on the scroll node — the
                    // content and its children never move
                    dom.open(
                        crate::dom::DomKind::Scroll {
                            path: path.clone(),
                            offset: (offset.x, offset.y),
                            // the ABSOLUTE capture keeps reveal in the
                            // engine (SetScroll from measured frames) —
                            // the record stays silent here
                            target: None,
                        },
                        frame,
                        frame.origin,
                    );
                    dom.open(
                        crate::dom::DomKind::Content,
                        Rect { origin: frame.origin, size: *content },
                        content_origin,
                    );
                }
                // a sticky box inside holds its line against THIS
                // viewport when the region travels up and down, and its
                // content is the block of a box that sits in it directly
                let content_box = Rect { origin: content_origin, size: *content };
                let port = axes.vertical();
                if port {
                    out.ports.push(frame);
                }
                out.containing.push(content_box);
                child.place(content_box, fit, env, out);
                out.containing.pop();
                if port {
                    out.ports.pop();
                }
                if let Some(dom) = out.dom.as_mut() {
                    dom.close();
                    dom.close();
                }
                if path.is_some() {
                    out.region_stack.pop();
                }
                out.anchors.pop();
                // the thumb is chrome the region may keep to itself: a
                // gesture names the region it moves, a grab the one it
                // holds, and an overlay thumb shows for either
                let shows = match indicators {
                    ScrollIndicators::Visible => true,
                    ScrollIndicators::Never => false,
                    ScrollIndicators::Hidden => path.as_deref().is_some_and(|path| {
                        let interaction = env.stamp.interaction;
                        interaction.scrolling.iter().any(|moving| moving == path)
                            || interaction.thumb_drag.as_ref().is_some_and(|drag| drag.path == path)
                    }),
                };
                if shows && max_y > 0.0 && axes.vertical() {
                    draw_scrollbar(
                        path.as_deref(),
                        frame,
                        content.height,
                        offset.y,
                        max_y,
                        env.rtl(),
                        out,
                    );
                }
                if shows && max_x > 0.0 && axes.horizontal() {
                    draw_scrollbar_h(
                        path.as_deref(),
                        frame,
                        content.width,
                        offset.x,
                        max_x,
                        env.rtl(),
                        out,
                    );
                }
                out.pop_clip();
            }

            (LayoutNode::Styled { props, child, .. }, fit) => {
                // `.offset(x, y)`: the box is drawn — and found by the
                // pointer — this far from where the layout put it
                let frame = props.offset.map_or(frame, |(x, y)| Rect {
                    origin: Point { x: frame.origin.x + x, y: frame.origin.y + y },
                    size: frame.size,
                });
                // the nearest styled EATS the color scope: its colors
                // move, deeper styled nodes paint plain (no shared-key
                // thrash between siblings of one scope)
                let colors = env.anim.filter(|scope| scope.colors);
                let env = LayoutEnv {
                    font: props.font.apply_over(env.font),
                    line_height: props.line_height.or(env.line_height),
                    line_limit: props.line_limit.unwrap_or(env.line_limit),
                    text_align: props.text_align.or(env.text_align),
                    direction: props.direction.unwrap_or(env.direction),
                    flips: props.flips.unwrap_or(env.flips),
                    anim: env.anim.map(|scope| AnimScope { colors: false, ..scope }),
                    ..*env
                };
                // `.hidden()`: the box keeps its place and shows no pixel.
                // Under the pixel pipelines it places muted — its sites,
                // sensors and tails still happen, into a list nobody
                // reads. An element capture makes nothing of it: the
                // browser shows nothing of a box that is not there, and
                // the frames around it keep its place
                if props.hidden {
                    if out.dom.is_none() {
                        out.push_hidden(frame.origin);
                        child.place(frame, fit, &env, out);
                        out.pop_hidden();
                    }
                    return;
                }
                // the animator paints the value in flight, never the
                // target — it seeds, retargets and snaps behind this
                let animated = |slot, color| match (colors, env.animator) {
                    (Some(scope), Some(animator)) => animator
                        .borrow_mut()
                        .resolve_color(scope.key, scope.spec, slot, color),
                    _ => color,
                };
                // a box the BROWSER sticks stands in its containing block:
                // from its slot down to the bottom edge of the block that
                // lays it out, which is where CSS releases it
                let sticky = props
                    .sticky
                    .filter(|top| top.is_finite() && out.dom.as_ref().is_some_and(|dom| !dom.in_canvas()))
                    .map(|top| {
                        let bottom = out.containing.last().map_or(frame.origin.y + frame.size.height, |block| {
                            block.origin.y + block.size.height
                        });
                        let block = Rect {
                            origin: frame.origin,
                            size: Size { width: frame.size.width, height: (bottom - frame.origin.y).max(frame.size.height) },
                        };
                        let stick = crate::dom::DomSticky { top: top as f32, takes_pointer: out.passive == 0 };
                        (block, stick)
                    });
                if let Some(dom) = out.dom.as_mut() {
                    // base + hover + pressed side by side, never the
                    // pointer-resolved paint: the scene stays pointer-
                    // invariant and a hover frame diffs to zero patches
                    // (the capture keeps the base ink of its own)
                    match sticky {
                        Some((block, stick)) => dom.open_sticky(props, frame, block, stick),
                        None => dom.open_styled(props, frame),
                    }
                }
                // what the fade covers starts HERE: the box's own halo,
                // background and border fade with the subtree, the way
                // a layer would take them all at once
                let fade_from = out.display.len();
                #[cfg(feature = "canvas")]
                let blur = props.blur.filter(|_| out.dom.as_ref().is_none_or(|dom| dom.in_canvas()))
                    .map(|radius| BlurScope { radius, display: fade_from, customs: out.customs.len(), hosts: out.hosts.len() });
                #[cfg(not(feature = "canvas"))]
                let blur: Option<()> = None;
                // a turned box paints its subtree once, upright, and turns
                // the picture: the same compositing boundary as a blur
                #[cfg(feature = "canvas")]
                let turn = props
                    .rotation
                    .filter(|(degrees, _)| degrees.rem_euclid(360.0).abs() > 1e-9)
                    .filter(|_| out.dom.as_ref().is_none_or(crate::dom::DomCapture::in_canvas))
                    .map(|(degrees, anchor)| TurnScope {
                        degrees,
                        anchor,
                        display: fade_from,
                        tests: out.test_frames.len(),
                        texts: out.text_frames.len(),
                    });
                #[cfg(not(feature = "canvas"))]
                let turn: Option<()> = None;
                // a filtered box paints its subtree once and filters the
                // picture's colors: the same boundary again
                #[cfg(feature = "canvas")]
                let filtered = Some(props.filters)
                    .filter(|filters| !filters.is_identity())
                    .filter(|_| out.dom.as_ref().is_none_or(crate::dom::DomCapture::in_canvas))
                    .map(|filters| FilterScope { filters, display: fade_from, customs: out.customs.len() });
                #[cfg(not(feature = "canvas"))]
                let filtered: Option<()> = None;
                let old_thumbs = out.thumb_layers;
                let old_keep = out.keep_unseen;
                let old_floor = out.picture_floor;
                if turn.is_some() {
                    out.compositing += 1;
                }
                if filtered.is_some() {
                    out.compositing += 1;
                }
                if blur.is_some() {
                    out.compositing += 1;
                    out.thumb_layers = false;
                    // Paint outside an ancestor clip can blur back into it.
                    out.keep_unseen = true;
                    out.picture_floor = out.clip.len();
                }
                // the halo goes first — everything else paints over it
                if let Some((radius, color)) = props.shadow {
                    let (dx, dy) = props.shadow_offset.unwrap_or_default();
                    out.draw(DrawCommand::Shadow {
                        rect: Rect { origin: Point { x: frame.origin.x + dx, y: frame.origin.y + dy }, size: frame.size },
                        radius,
                        color: animated(crate::anim::Channel::Shadow, color),
                        corner_radius: props.corner_radius.unwrap_or_default(),
                    });
                }
                // the pane comes after the halo and before everything
                // else: it reads the scene BEHIND the box, and the
                // box's own paint must stay sharp on top of it. The
                // halo is under it and therefore inside it — hang the
                // halo on a wrapper to keep it out
                if let Some(glass) = props.glass {
                    // a spot anchored to a leading corner sits at the
                    // right one in a right-to-left scene, like a gradient
                    let glass = if env.rtl() { glass.flipped() } else { glass };
                    // a pane that REPLACES reads what the pane around it
                    // read, while that capture is still the last one
                    // taken: a pane that captured in between left a newer
                    // scene in its place, and this one then reads the
                    // scene as it stands, like any pane
                    let shares = props.blend == Some(BackgroundBlend::Replace)
                        && out.panes.last().is_some_and(|taken| *taken == out.captures);
                    out.draw_pane(
                        frame,
                        GlassPaint { shares, ..glass.resolve(frame) },
                        props.corner_radius.unwrap_or_default(),
                    );
                }
                // a box that follows a GROUP paints by the ancestor's
                // pointer, not by the target it belongs to — the mark
                // inside a chip lights when the CHIP is hovered
                let stack = if props.from_group { &out.groups } else { &out.pointer };
                let (hovered, pressed) = stack.last().copied().unwrap_or((false, false));
                // this box is WHY a hover there is a new picture: the
                // frame's pointer re-read lays out again for such a
                // target, and for no other
                if props.paints_pointer_state() {
                    if props.from_group {
                        if let Some(mark) = out.group_marks.last_mut() {
                            *mark = true;
                        }
                    } else if let Some(Some(index)) = out.pointer_hit.last() {
                        out.hover_sensitive.push(*index);
                    }
                }
                // pressed > hovered > normal; a state without its own
                // background falls back to the base one — a button with
                // no hover defined does not flicker
                let background = if pressed {
                    props.background_pressed.or(props.background)
                } else if hovered {
                    props.background_hovered.or(props.background)
                } else {
                    props.background
                };
                // a background that REPLACES returns its shape to the
                // ground first, so the fill and the ramp below land on
                // the ground alone. A pane of glass reads the scene under
                // it, and a scene taken away is nothing to read: with
                // glass the word means something else, and no knockout
                if props.blend == Some(BackgroundBlend::Replace)
                    && props.glass.is_none()
                    && (background.is_some() || props.gradient.is_some())
                {
                    out.draw(DrawCommand::Knockout {
                        rect: frame,
                        corner_radius: props.corner_radius.unwrap_or_default(),
                        opacity: 1.0,
                    });
                }
                if let Some(color) = background {
                    out.draw(DrawCommand::FillRect {
                        rect: frame,
                        color: animated(crate::anim::Channel::Background, color),
                        corner_radius: props.corner_radius.unwrap_or_default(),
                    });
                }
                // the ramp paints OVER the flat color and under the
                // child: the two compose, and the geometry resolves to
                // px here — the shaders only evaluate
                if let Some(gradient) = props.gradient {
                    // its anchors are named from the leading side
                    let gradient = if env.rtl() { gradient.flipped() } else { gradient };
                    out.draw(DrawCommand::Gradient {
                        rect: frame,
                        paint: gradient.resolve(frame),
                        corner_radius: props.corner_radius.unwrap_or_default(),
                    });
                }
                // the bands paint over both grounds, cut to the corner
                // the background takes
                if let Some(stripes) = props.stripes
                    && let Some(source) = crate::shapes::stripes_source(frame.size, &stripes)
                {
                    let corners = props.corner_radius.unwrap_or_default();
                    let rounded = corners.uniform() != Some(0.0);
                    if rounded {
                        out.push_clip(frame, corners);
                    }
                    out.draw(DrawCommand::Image { rect: frame, source, placement: ImagePlacement::Pixel });
                    if rounded {
                        out.pop_clip();
                    }
                }
                // the ink walks the same ladder as the background: a
                // state with no ink of its own falls back to the base
                let ink = if pressed {
                    props.foreground_pressed.or(props.foreground)
                } else if hovered {
                    props.foreground_hovered.or(props.foreground)
                } else {
                    props.foreground
                };
                if let Some(color) = ink {
                    let color = animated(crate::anim::Channel::Foreground, color);
                    out.foreground.push(color);
                }
                // a ramp inks the text below, laid across this box; the
                // page clips it to the text itself
                let ramp = props
                    .foreground_gradient
                    .map(|gradient| {
                        // its anchors are named from the leading side
                        let gradient = if env.rtl() { gradient.flipped() } else { gradient };
                        out.ramps.push((out.foreground.len(), gradient.resolve(frame)));
                        #[cfg(feature = "canvas")]
                        let mark = out.inked.len();
                        #[cfg(not(feature = "canvas"))]
                        let mark = 0;
                        mark
                    });
                // the background IS the shape, so it paints before the
                // cut; the border paints after, over the cut child — a
                // ring blended once, never twice
                if props.clip {
                    out.push_clip(frame, props.corner_radius.unwrap_or_default());
                }
                child.place(frame, fit, &env, out);
                if props.clip {
                    out.pop_clip();
                }
                if props.glass.is_some() {
                    out.panes.pop();
                }
                if ink.is_some() {
                    out.foreground.pop();
                }
                if let Some(mark) = ramp {
                    out.ramps.pop();
                    #[cfg(feature = "canvas")]
                    out.ink_from(mark, &env);
                    #[cfg(not(feature = "canvas"))]
                    let _ = mark;
                }
                if let Some((color, width)) = props.border {
                    let color = animated(crate::anim::Channel::Border, color);
                    let corner_radius = props.corner_radius.unwrap_or_default();
                    // a broken line is a traced path; the solid one keeps
                    // the exact ring every pipeline draws
                    match props.border_style.and_then(|style| {
                        crate::shapes::border_source(frame.size, color, width, style, corner_radius)
                    }) {
                        Some(source) => out.draw(DrawCommand::Image { rect: frame, source, placement: ImagePlacement::Pixel }),
                        None => out.draw(DrawCommand::StrokeRect { rect: frame, color, width, corner_radius }),
                    }
                }
                // the veil closes the box. In ELEMENT mode the browser
                // owns it (a real layer, on the element itself), so the
                // commands stay untouched — an island under a faded box
                // must not fade twice
                if out.dom.is_none() {
                    let opacity = if pressed {
                        props.opacity_pressed.or(props.opacity)
                    } else if hovered {
                        props.opacity_hovered.or(props.opacity)
                    } else {
                        props.opacity
                    };
                    if let Some(opacity) = opacity.filter(|value| *value < 1.0) {
                        out.display.fade_from(fade_from, opacity.max(0.0));
                    }
                }
                // the colors are filtered before a blur spreads them, as
                // the page's `filter` list writes them
                if let Some(scope) = filtered {
                    out.compositing -= 1;
                    #[cfg(feature = "canvas")]
                    out.filter_from(scope, &env);
                    #[cfg(not(feature = "canvas"))]
                    let _ = scope;
                }
                if let Some(scope) = blur {
                    out.compositing -= 1;
                    out.thumb_layers = old_thumbs;
                    out.keep_unseen = old_keep;
                    out.picture_floor = old_floor;
                    #[cfg(feature = "canvas")]
                    {
                        let viewport = env.overlay_bounds.or(out.accessibility_viewport).unwrap_or(frame);
                        out.blur_from(scope, viewport, &env);
                    }
                    #[cfg(not(feature = "canvas"))]
                    let _ = scope;
                }
                if let Some(scope) = turn {
                    out.compositing -= 1;
                    #[cfg(feature = "canvas")]
                    out.turn_from(scope, frame, &env);
                    #[cfg(not(feature = "canvas"))]
                    let _ = scope;
                }
                if let Some(dom) = out.dom.as_mut() {
                    if sticky.is_some() {
                        dom.close_sticky();
                    } else {
                        dom.close();
                    }
                }
            }

            (LayoutNode::Animated { key, spec, child }, Fit::Wrapped(_, fit)) => {
                // a keyless scope (built outside a pass) stays inert
                let Some(key) = key else {
                    child.place(frame, fit, env, out);
                    return;
                };
                // the node flies its OWN origin, anchored to the scroll
                // content box — scrolling moves content 1:1 and never
                // bends the spring. row keys carry the row identity
                // ("scope/[id]"), so sibling rows fly independently.
                let painted = match env.animator {
                    Some(animator) => {
                        let anchor = out.anchors.last().copied().unwrap_or_default();
                        let rel =
                            (frame.origin.x - anchor.x, frame.origin.y - anchor.y);
                        let (x, y) = animator
                            .borrow_mut()
                            .resolve_origin(key.as_ref(), *spec, rel);
                        Point { x: anchor.x + x, y: anchor.y + y }
                    }
                    None => frame.origin,
                };
                let shift = (painted.x - frame.origin.x, painted.y - frame.origin.y);
                let env = LayoutEnv {
                    anim: Some(AnimScope {
                        key: key.as_ref(),
                        spec: *spec,
                        colors: true,
                        shift,
                    }),
                    ..*env
                };
                if let Some(dom) = out.dom.as_mut() {
                    // in Dom the browser animates: the spec lowers to a
                    // CSS transition on the next element opened below
                    dom.arm_transition(spec.response, spec.damping);
                }
                child.place(
                    Rect { origin: painted, size: frame.size },
                    fit,
                    &env,
                    out,
                );
                if let Some(dom) = out.dom.as_mut() {
                    dom.disarm();
                }
            }

            (LayoutNode::Live { spec, child }, Fit::Wrapped(_, fit)) => {
                // the clock opens for the subtree: the custom boxes
                // below resolve their phase against it at paint time
                let env = LayoutEnv { live: Some(*spec), ..*env };
                child.place(frame, fit, &env, out);
            }

            (LayoutNode::GlassContainer { join, child }, Fit::Wrapped(_, fit)) => {
                out.fusing.push(Fusing {
                    join: *join,
                    from: out.display.len(),
                    depth: out.panes.len(),
                    clips: out.clip.len(),
                    compositing: out.compositing,
                    capture: None,
                    panes: Vec::new(),
                });
                child.place(frame, fit, env, out);
                out.fuse();
            }

            (LayoutNode::Island { child, .. }, Fit::Wrapped(_, fit)) => {
                // Dom mode: a canvas element in the flow, filled with
                // the subtree's OWN draw commands (the display range
                // between open and close). Pixel targets place through:
                // everything is the pixel pipeline there already.
                if out.dom.is_some() {
                        let start = out.display.len();
                    if let Some(dom) = out.dom.as_mut() {
                        dom.open_canvas(frame, start, true);
                    }
                    child.place(frame, fit, env, out);
                    let end = out.display.len();
                    if let Some(dom) = out.dom.as_mut() {
                        dom.close_canvas(end);
                    }
                } else {
                    child.place(frame, fit, env, out);
                }
            }

            (LayoutNode::HoverGroup { path, child }, Fit::Wrapped(_, fit)) => {
                // a descendant's path CONTAINS the group's, so the walk
                // is a prefix test — and the state survives the pointer
                // moving onto a target inside the group
                let under = |target: &Option<String>| {
                    target.as_deref().is_some_and(|target| {
                        target == path
                            || target.strip_prefix(path.as_str()).is_some_and(|rest| {
                                rest.starts_with('/')
                            })
                    })
                };
                let hovered = under(&env.stamp.interaction.hovered);
                let pressed = hovered && under(&env.stamp.interaction.pressed);
                out.groups.push((hovered, pressed));
                out.group_marks.push(false);
                if let Some(dom) = out.dom.as_mut() {
                    // element mode gets a box of its OWN: the glue hangs
                    // the descendants' state rules off its selector, and
                    // an ancestor is the one thing a selector can name
                    dom.open_group(group_key(path), frame);
                }
                child.place(frame, fit, env, out);
                if let Some(dom) = out.dom.as_mut() {
                    dom.close_group();
                }
                if out.group_marks.pop() == Some(true) {
                    out.sensitive_groups.push(path.clone());
                }
                out.groups.pop();
            }

            (LayoutNode::Interactive { path, child }, Fit::Wrapped(_, fit)) => {
                place_target(path, frame, env, out, |out| child.place(frame, fit, env, out));
            }

            (
                LayoutNode::VirtualStack { count, children, measured: cache, .. },
                Fit::Virtual { row_extent, children: fits, offsets },
            ) => {
                let start_of = |index: usize| -> Px {
                    match &offsets {
                        Some(offsets) => offsets.get(index).copied().unwrap_or(0.0),
                        None => index as Px * row_extent,
                    }
                };
                // rows that measure themselves: where the top of the
                // glass is in THESE starts — the offset, and what the
                // rows above it already owe — and the row the list kept
                // the boxes of. A row is cut by the glass when it starts
                // above it and ends under it
                let glass = cache.as_ref().map(|cache| {
                    env.scroll_offsets.get(&cache.path).map_or(0.0, |at| at.y) + cache.shift.get()
                });
                let kept_row = cache.as_ref().and_then(|cache| cache.cut.borrow().as_ref().map(|kept| kept.row));
                let cut_at = |glass: Px, index: usize, height: Px| {
                    let start = start_of(index);
                    start < glass - SETTLED && start + height > glass + SETTLED
                };
                let mut trails: Vec<RowLandmarks> = Vec::new();
                let mut materialized: Vec<usize> = Vec::with_capacity(fits.len());
                for ((index, child), (fit_index, size, fit)) in children.iter().zip(fits) {
                    debug_assert_eq!(*index, *fit_index, "window and fit walk in step");
                    materialized.push(*index);
                    // a row that measured narrower than its band hugs
                    // the leading edge, like a column's child would
                    let origin = Point {
                        x: leading_x(frame, 0.0, size.width, env.rtl()),
                        y: frame.origin.y + start_of(*index),
                    };
                    // the boxes of two rows at most are gathered: the one
                    // the list kept, to see what moved in it, and the one
                    // the glass cuts now, to keep in its turn
                    let watched = glass.is_some_and(|glass| {
                        kept_row == Some(*index) || cut_at(glass, *index, size.height)
                    });
                    if watched {
                        // a list inside a row of another has its own
                        let outer = out.landmarks.replace(LandmarkTrail::new(origin.y));
                        child.place(Rect { origin, size: *size }, fit, env, out);
                        if let Some(trail) = std::mem::replace(&mut out.landmarks, outer) {
                            trails.push(RowLandmarks { row: *index, height: size.height, marks: trail.marks });
                        }
                    } else {
                        child.place(Rect { origin, size: *size }, fit, env, out);
                    }
                }
                if let (Some(cache), Some(glass)) = (cache, glass) {
                    let mut kept = cache.cut.borrow_mut();
                    // the row the glass cut came out at another height:
                    // the measure left it alone, and its boxes say how
                    // far the one the reader was looking at moved
                    let owed = kept
                        .as_ref()
                        .zip(trails.iter().find(|now| Some(now.row) == kept_row))
                        .filter(|(before, now)| (now.height - before.height).abs() > SETTLED)
                        .filter(|(before, _)| cut_at(glass, before.row, before.height))
                        .map_or(0.0, |(before, now)| before.moved(&now.marks, glass - start_of(before.row)));
                    if owed.abs() > SETTLED {
                        cache.shift.set(cache.shift.get() + owed);
                    }
                    let glass = if owed.abs() > SETTLED { glass + owed } else { glass };
                    *kept = trails.into_iter().find(|now| cut_at(glass, now.row, now.height));
                }
                // the window miss, both directions: a VISIBLE row that
                // does not exist (the wheel outran the buffer), or a
                // window much FATTER than the band needs (the geometry-
                // blind first frame). either way the runtime invalidates
                // the enclosing boundary and the body re-materializes
                // with fresh geometry — the capped loop guards us, and
                // the 2× slack keeps the two window formulas from ever
                // arguing (no thrash)
                let geometry_known =
                    *row_extent > 0.0 || offsets.as_ref().is_some_and(|o| o.len() == count + 1);
                if *count > 0
                    && geometry_known
                    && let Some(clip) = out.current_clip()
                {
                    let clip_top = clip.origin.y - frame.origin.y;
                    let clip_bottom = clip_top + clip.size.height;
                    let (top, bottom) = match &offsets {
                        Some(offsets) => {
                            // the row containing clip_top, and one past
                            // the last row starting before clip_bottom
                            let top = offsets
                                .partition_point(|start| *start <= clip_top)
                                .saturating_sub(1);
                            let bottom = offsets
                                .partition_point(|start| *start < clip_bottom)
                                .min(*count);
                            (top, bottom)
                        }
                        None => (
                            (clip_top / row_extent).floor().max(0.0) as usize,
                            ((clip_bottom / row_extent).ceil() as usize).min(*count),
                        ),
                    };
                    let uncovered =
                        (top..bottom).any(|index| !materialized.contains(&index));
                    let rows_in_view = bottom.saturating_sub(top).max(1);
                    let fat = materialized.len() > (3 * rows_in_view + 4) * 2;
                    if (uncovered || fat)
                        && let Some(path) = out.region_stack.last()
                    {
                        out.misses.push(path.clone());
                    }
                }
            }

            (LayoutNode::Measured { path, child }, Fit::Children(fits)) => {
                // the record is the whole job: the child is placed at
                // exactly the frame this node was given
                out.frames.record_named(path, frame);
                if let Some((_, fit)) = fits.first() {
                    // the sites placed under this boundary name it as their path
                    let recording = crate::provenance::recording();
                    if recording {
                        out.boundary_stack.push(Rc::from(path.as_str()));
                    }
                    child.place(frame, fit, env, out);
                    if recording {
                        out.boundary_stack.pop();
                    }
                }
            }

            (LayoutNode::Boundary { path, children, .. }, Fit::Children(fits)) => {
                // the recorded frame is the REAL target: a flight in
                // progress above un-shifts here, so scroll-to and tests
                // never chase a moving row. crossing the boundary also
                // closes the scope (`.animated` styles its own view,
                // never a child component's).
                let real = match env.anim {
                    Some(scope) => Rect {
                        origin: Point {
                            x: frame.origin.x - scope.shift.0,
                            y: frame.origin.y - scope.shift.1,
                        },
                        size: frame.size,
                    },
                    None => frame,
                };
                out.frames.record(path, real);
                if let Some(dom) = out.dom.as_mut() {
                    // the diff matches this node by identity path; the
                    // recorded frame is the REAL one and the children
                    // measure from the same origin, so a flight above
                    // never bends the captured interior
                    dom.open(
                        crate::dom::DomKind::Group { path: Rc::clone(path) },
                        real,
                        real.origin,
                    );
                }
                // a scope is rarely open: the environment is only rebuilt
                // to close one
                let closed;
                let env = match env.anim {
                    Some(_) => {
                        closed = LayoutEnv { anim: None, ..*env };
                        &closed
                    }
                    None => env,
                };
                // the sites placed under this boundary name it as their path
                let recording = crate::provenance::recording();
                if recording {
                    out.boundary_stack.push(Rc::clone(path));
                }
                if children.len() == 1 {
                    children[0].place(frame, &fits[0].1, env, out);
                } else {
                    place_stack(
                        Axis::Vertical,
                        0.0,
                        CrossAlign::Start,
                        children,
                        frame,
                        fits,
                        env,
                        out,
                    );
                }
                if recording {
                    out.boundary_stack.pop();
                }
                if let Some(dom) = out.dom.as_mut() {
                    dom.close();
                }
            }

            // skipped boundary: places the RETAINED tree in its place
            // (measure's pair — both phases resolve the SAME retention,
            // the Fit mirrors by construction)
            (LayoutNode::BoundaryRef { path, slot, .. }, fit) => {
                // a retained boundary names the sites under it too
                let recording = crate::provenance::recording();
                if recording {
                    out.boundary_stack.push(Rc::clone(path));
                }
                slot.with_layout(|layout| {
                    if let Some(node) = layout {
                        node.place(frame, fit, env, out);
                    }
                });
                if recording {
                    out.boundary_stack.pop();
                }
            }

            (_, Fit::Leaf) => {}

            // the enum can represent the wrong pair; wiring a per-node
            // associated Fit makes that unrepresentable — here it is our
            // own bug
            _ => unreachable!("fit of one node used on another"),
        }
    }
}

/// The split's lane math: the divider child answers its own natural
/// thickness, lane A gets `at` clamped between the minimums, lane B the
/// rest. Unbounded on the main axis (a natural pass) the lanes answer
/// their naturals — the clamp only means something against a real offer.
/// A hover group's anchor for the element lowering: the path, hashed.
/// The browser needs a name to hang a selector on, never the path
/// itself — the same reason an image identity crosses as a number.
pub(crate) fn group_key(path: &str) -> u64 {
    let mut hasher = motor::hash::FxHasher::default();
    std::hash::Hasher::write(&mut hasher, path.as_bytes());
    std::hash::Hasher::finish(&hasher)
}

/// Lane A's extent in POINTS, whatever unit the seam speaks. `room` is
/// what the two lanes share — the frame's main extent minus the
/// divider — so a fraction of one half is exactly the other half, and
/// nested splits add up.
///
/// The clamp is the seam's ONLY guard: a binding may hold anything
/// (a restored window, a hand-typed number, a drag in flight), and
/// what reaches the lanes always fits between the floors.
/// Whose floor survives when the room cannot hold both of them.
///
/// A floor says *below this the lane is useless*, and a window can always be
/// dragged small enough that two of them do not fit. One has to break, and
/// which one is a policy — so it is named rather than left to the order the
/// arithmetic happens to run in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Squeeze {
    /// The seam's own lane keeps its floor; the other lane yields. The plain
    /// seam's rule: there the seam names the LEADING lane, and the leading
    /// lane is the one that was declared first for a reason.
    OwnLane,
    /// The other lane keeps its floor; the seam's own lane yields. A trailing
    /// seam names the auxiliary side — a dock, an inspector — and the lane it
    /// does NOT name is the surface the window exists to show. A workbench
    /// that crushes its editor to hold a dock at its minimum has its
    /// priorities exactly inverted.
    OtherLane,
}

pub(crate) fn resolve_seam(
    unit: SeamUnit,
    at: Px,
    min_own: Px,
    min_other: Px,
    room: Px,
    squeeze: Squeeze,
) -> Px {
    let room = room.max(0.0);
    let (want, floor, ceiling) = match unit {
        SeamUnit::Points => (at, min_own, room - min_other),
        SeamUnit::Fraction => (at * room, min_own * room, room - min_other * room),
    };
    match squeeze {
        Squeeze::OwnLane => want.clamp(floor, ceiling.max(floor)),
        // The ceiling is where the OTHER lane reaches its floor, so honouring
        // it is honouring that floor; this lane's own floor comes down to meet
        // it rather than pushing through it.
        Squeeze::OtherLane => {
            let ceiling = ceiling.max(0.0);
            want.clamp(floor.min(ceiling), ceiling)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn measure_split(
    axis: Axis,
    unit: SeamUnit,
    at: Px,
    min_a: Px,
    min_b: Px,
    trailing: bool,
    children: &[LayoutNode],
    proposal: Proposal,
    env: &LayoutEnv<'_>,
) -> (Size, Fit) {
    let lane = |main: Option<Px>| match axis {
        Axis::Horizontal => Proposal { width: main, height: proposal.height },
        Axis::Vertical => Proposal { width: proposal.width, height: main },
    };
    let main = |size: &Size| match axis {
        Axis::Horizontal => size.width,
        Axis::Vertical => size.height,
    };
    let cross = |size: &Size| match axis {
        Axis::Horizontal => size.height,
        Axis::Vertical => size.width,
    };
    let proposed_main = match axis {
        Axis::Horizontal => proposal.width,
        Axis::Vertical => proposal.height,
    };

    let (divider_size, divider_fit) = children[1].measure(lane(None), env);
    let thickness = main(&divider_size);

    let (a_main, b_main) = match proposed_main {
        Some(total) => {
            let room = total - thickness;
            if trailing {
                // The seam names B, so B is resolved against ITS own floor
                // and A takes what is left — the mirror of the plain case,
                // floors included.
                let b = resolve_seam(unit, at, min_b, min_a, room, Squeeze::OtherLane);
                (Some((room - b).max(0.0)), Some(b))
            } else {
                let a = resolve_seam(unit, at, min_a, min_b, room, Squeeze::OwnLane);
                (Some(a), Some((room - a).max(0.0)))
            }
        }
        None => (None, None),
    };
    let (a_size, a_fit) = children[0].measure(lane(a_main), env);
    let (b_size, b_fit) = children[2].measure(lane(b_main), env);

    // the Fit carries the LANES, not the children's answers: a rigid
    // child (a text) answers its natural, but its lane is still the
    // lane — the child sits inside it, the seam does not chase content
    let a_lane = a_main.unwrap_or_else(|| main(&a_size));
    let b_lane = b_main.unwrap_or_else(|| main(&b_size));
    let cross_extent = match axis {
        Axis::Horizontal => proposal.height,
        Axis::Vertical => proposal.width,
    }
    .unwrap_or_else(|| cross(&a_size).max(cross(&divider_size)).max(cross(&b_size)));
    let lane_size = |lane_main: Px| match axis {
        Axis::Horizontal => Size { width: lane_main, height: cross_extent },
        Axis::Vertical => Size { width: cross_extent, height: lane_main },
    };

    let main_sum = a_lane + thickness + b_lane;
    let size = match axis {
        Axis::Horizontal => Size {
            width: proposed_main.unwrap_or(main_sum),
            height: cross_extent,
        },
        Axis::Vertical => Size {
            width: cross_extent,
            height: proposed_main.unwrap_or(main_sum),
        },
    };
    (
        size,
        Fit::Children(vec![
            (lane_size(a_lane), a_fit),
            (lane_size(thickness), divider_fit),
            (lane_size(b_lane), b_fit),
        ]),
    )
}

/// A difference within half a device pixel is arithmetic, not appetite:
/// it must neither spin another round of a stack's waterfall nor send a
/// child back to be measured a second time.
const SETTLED: Px = 0.5;

fn position_proposal(proposal: Proposal, at: Option<Point>) -> Proposal {
    match at {
        Some(at) => Proposal {
            width: proposal.width.map(|width| (width - at.x).max(0.0)),
            height: proposal.height.map(|height| (height - at.y).max(0.0)),
        },
        None => proposal,
    }
}

/// The stack algorithm: measures everyone ONCE with no restriction on the
/// main axis (naturals + who is flexible), splits the leftover among the
/// flexibles and re-measures only those. Shrinking never happens behind
/// the scenes: rigid keeps its natural size.
///
/// The split is a waterfall, not one equal cut. A flexible child can be
/// bounded (a `frame_max` title bar over a spacer): offered its equal
/// share, it takes less. What it leaves is not lost — the pool re-splits
/// among the still-hungry and offers again. A child can also be floored
/// (a region whose content does not shrink): offered less than its floor,
/// it keeps the floor, and the ones that only fill pay for it. Every
/// round retires at least one child, so the loop is bounded by the child
/// count; shares within a round are equal, so no child's position buys
/// it space.
///
/// A last pass hands the row's OWN thickness back. A child too big to
/// shrink can make the row thicker than the box that holds it, and
/// whoever CAN take that thickness was measured against the smaller
/// number — so they are asked again, once. A rigid child keeps its size
/// and is aligned instead, which is what alignment is for.
fn measure_stack(
    axis: Axis,
    spacing: Px,
    children: &[LayoutNode],
    proposal: Proposal,
    env: &LayoutEnv<'_>,
) -> (Size, Fit) {
    let cross_proposal = |main: Option<Px>| match axis {
        Axis::Vertical => Proposal { width: proposal.width, height: main },
        Axis::Horizontal => Proposal { width: main, height: proposal.height },
    };
    let main = |size: &Size| match axis {
        Axis::Vertical => size.height,
        Axis::Horizontal => size.width,
    };
    let cross = |size: &Size| match axis {
        Axis::Vertical => size.width,
        Axis::Horizontal => size.height,
    };
    let proposed_main = match axis {
        Axis::Vertical => proposal.height,
        Axis::Horizontal => proposal.width,
    };

    // phase 1: naturals (unrestricted proposal on the main axis)
    let mut measured: Vec<(Size, Fit)> = children
        .iter()
        .map(|child| {
            child.measure(
                if child.placed_at().is_some() {
                    position_proposal(proposal, child.placed_at())
                } else {
                    cross_proposal(None)
                },
                env,
            )
        })
        .collect();

    let spacing_total = spacing
        * children
            .iter()
            .filter(|child| child.placed_at().is_none())
            .count()
            .saturating_sub(1) as Px;
    let flexible: Vec<usize> = children
        .iter()
        .enumerate()
        .filter(|(_, child)| child.placed_at().is_none() && child.is_flexible(axis, Some(axis)))
        .map(|(index, _)| index)
        .collect();

    // phase 1½: a row that does not fit shrinks what can shrink, as a
    // flex line does — text wraps, a fixed frame does not
    if axis == Axis::Horizontal
        && let Some(total) = proposed_main
    {
        shrink_row(children, &flexible, &mut measured, total - spacing_total, proposal, env);
    }

    // phase 2: only the flexibles re-measure — the waterfall. Offer equal
    // shares; a child that takes less than its offer is satisfied and its
    // leftover re-splits among the rest, until a round leaves nothing.
    if let Some(total) = proposed_main
        && !flexible.is_empty()
    {
        let rigid: Px = measured
            .iter()
            .enumerate()
            .filter(|(index, _)| {
                children[*index].placed_at().is_none() && !flexible.contains(index)
            })
            .map(|(_, (size, _))| main(size))
            .sum();
        let mut budget = (total - rigid - spacing_total).max(0.0);
        let mut pool = flexible;

        // Equal quotas, and the surplus of whoever takes less re-splits
        // among the rest until a round leaves nothing. It runs twice
        // now: once over the children that named a size, then over the
        // ones that only fill.
        //
        // The flow runs the other way too. A child that answers MORE
        // than its share has a floor it cannot go under — content that
        // does not shrink, a `frame_flex` minimum — and it keeps it. The
        // excess is taken from the children still in the pool, which
        // shrink to pay for it: a floor a filler honours by borrowing
        // from its sibling, the CSS grid's `minmax(min-content, 1fr)`.
        // Without it two equal regions either split the row or, when one
        // region's content is wider than half, push the other off its
        // end — a title bar whose wide mark sends the controls past the
        // window's edge while the region beside it still has room.
        //
        // The deficit waits for the surplus. A round in which someone
        // gives space back retires only the givers, because a floor over
        // this share may fit under the next one, which is larger; only a
        // round in which nobody gives anything back retires the floors.
        // The shares only shrink from there, so no floor is kept too
        // early. When every child in the pool is over its share there is
        // nobody left to borrow from, and the row overflows at its
        // content, as it always did.
        let waterfall = |measured: &mut Vec<(Size, Fit)>, pool: Vec<usize>, budget: Px| {
            let (mut pool, mut budget) = (pool, budget);
            while !pool.is_empty() {
                let share = budget / pool.len() as Px;
                for &index in &pool {
                    measured[index] = children[index].measure(cross_proposal(Some(share)), env);
                }
                let took = |index: &usize| main(&measured[*index].0);
                let under: Vec<usize> =
                    pool.iter().copied().filter(|index| took(index) < share - SETTLED).collect();
                let retired = if under.is_empty() {
                    pool.iter().copied().filter(|index| took(index) > share + SETTLED).collect()
                } else {
                    under
                };
                if retired.is_empty() || retired.len() == pool.len() {
                    break;
                }
                budget -= retired.iter().map(took).sum::<Px>();
                budget = budget.max(0.0);
                pool.retain(|index| !retired.contains(index));
            }
        };

        // Before the quotas: WHO here actually wants a size?
        //
        // The waterfall below hands surplus downward and lets a FLOOR
        // borrow — a child that answers more than its quota takes the
        // excess from the rest. Neither lets a child that WANTS more,
        // and would accept less, take from one that wants nothing in
        // particular, and that is the case a strip beside a spacer is:
        // the hug clamps at its quota and answers "full", the spacer
        // swallows its quota and answers "full", and the loop stops on
        // the first round with the hug pinned at half the row.
        //
        // The question that separates them is whether an appetite has a
        // CEILING, and it must be asked against the child's own natural
        // — never against the budget. A hug whose content is bigger than
        // the room clamps at the room, and clamping at the room reads
        // exactly like swallowing it; asked that way, the child that
        // needs this most looks like the one that does not need it at
        // all.
        //
        // So offer each child a hair more than its own natural, which
        // phase one already measured. One that takes less than the offer
        // has a size it wants and cannot use more. One that takes the
        // offer would have taken any offer — it fills, and its natural
        // was never an ideal. That last part is why the natural alone
        // will not do: a `.frame_max(∞)` around narrow text has a
        // natural and still wants the whole row.
        //
        // Only from TWO flexibles up, and only when someone's natural is
        // bigger than the quota it is about to be handed. An ideal below
        // the quota comes back as surplus and always did, so there is
        // nothing here to win — two panes that take whatever they are
        // given are naturals of nothing and never reach the probe.
        let quota = budget / pool.len() as Px;
        let wants_more = pool.iter().any(|&index| main(&measured[index].0) > quota + SETTLED);
        if pool.len() > 1 && wants_more {
            let (bounded, fillers): (Vec<usize>, Vec<usize>) =
                pool.iter().partition(|&&index| {
                    let offer = main(&measured[index].0) + 1.0;
                    main(&children[index].measure(cross_proposal(Some(offer)), env).0)
                        < offer - SETTLED
                });
            // The bounded contend for the whole budget among themselves,
            // and whatever they leave is the fillers'. When their ideals
            // fit, each gets what it asked for; when they do not, the
            // quota among them is the fair answer and the fillers get
            // nothing — which is right, because nothing is what they
            // asked for.
            if !bounded.is_empty() && !fillers.is_empty() {
                waterfall(&mut measured, bounded.clone(), budget);
                let taken: Px = bounded.iter().map(|&index| main(&measured[index].0)).sum();
                budget = (budget - taken).max(0.0);
                pool = fillers;
            }
        }

        waterfall(&mut measured, pool, budget);
    }

    // phase 3: the row's OWN thickness is the truth, not the box it
    // started from. A rail of rigid icons makes the row taller than the
    // window holding it, and a child measured against the smaller number
    // would then be CENTRED in a row it could have filled — which is what
    // makes a squashed window read as broken instead of as clipped: the
    // body walks away from the bar above it and the gap it opens belongs
    // to nobody. A rigid child keeps its size and its alignment, which is
    // what alignment is for; a child that says it takes the room is asked
    // again, ONCE, with the room the row really has.
    let cross_axis = match axis {
        Axis::Vertical => Axis::Horizontal,
        Axis::Horizontal => Axis::Vertical,
    };
    let mut cross_max: Px = measured
        .iter()
        .zip(children)
        .filter(|(_, child)| child.placed_at().is_none())
        .map(|((size, _), _)| cross(size))
        .fold(0.0, Px::max);
    for (index, child) in children.iter().enumerate() {
        if child.placed_at().is_some()
            || cross(&measured[index].0) >= cross_max - SETTLED
            || !child.is_flexible(cross_axis, Some(axis))
        {
            continue;
        }
        // the main axis is settled — only the thickness is news
        let settled = main(&measured[index].0);
        measured[index] = child.measure(
            match axis {
                Axis::Vertical => Proposal { width: Some(cross_max), height: Some(settled) },
                Axis::Horizontal => Proposal { width: Some(settled), height: Some(cross_max) },
            },
            env,
        );
        cross_max = cross_max.max(cross(&measured[index].0));
    }

    let main_sum: Px = measured
        .iter()
        .zip(children)
        .filter(|(_, child)| child.placed_at().is_none())
        .map(|((size, _), _)| main(size))
        .sum::<Px>()
        + spacing_total;

    // a stack with NO child in its flow is a pile of placed boxes — the
    // list a chart's marks come from. It is as big as what it places,
    // the way the layers it hands them to are ([`LayoutNode::pins_rows`])
    let size = if LayoutNode::pins_rows(children) {
        children.iter().zip(&measured).fold(Size::default(), |acc, (child, (size, _))| {
            let at = child.placed_at().unwrap_or(Point::ZERO);
            Size { width: acc.width.max(at.x + size.width), height: acc.height.max(at.y + size.height) }
        })
    } else {
        match axis {
            Axis::Vertical => Size { width: cross_max, height: main_sum },
            Axis::Horizontal => Size { width: main_sum, height: cross_max },
        }
    };
    (size, Fit::Children(measured))
}

/// A row whose children's naturals pass its width shrinks them the way
/// a CSS flex line does, so the page and the pixels agree: each child
/// that is not flexible gives up width in proportion to its natural,
/// never past its floor — what it measures offered nothing, the longest
/// word of a text, a fixed frame's own width. A child that reaches its
/// floor keeps it and the rest pay for it, round by round. Each shrunk
/// child is measured again at the width it was left, and takes that
/// width: a text wraps inside it. When the floors alone pass the width
/// the row overflows at its floors.
fn shrink_row(
    children: &[LayoutNode],
    flexible: &[usize],
    measured: &mut [(Size, Fit)],
    room: Px,
    proposal: Proposal,
    env: &LayoutEnv<'_>,
) {
    let in_line = |index: &usize| children[*index].placed_at().is_none() && !flexible.contains(index);
    let lined: Vec<usize> = (0..children.len()).filter(in_line).collect();
    let natural: Px = lined.iter().map(|&index| measured[index].0.width).sum();
    if natural <= room + SETTLED {
        return;
    }
    let offer = |width: Option<Px>| Proposal { width, height: proposal.height };
    let floors: Vec<(usize, Px, Px)> = lined
        .iter()
        .map(|&index| {
            let width = measured[index].0.width;
            (index, width, children[index].min_content_width(env).min(width))
        })
        .collect();
    let mut target: Vec<Option<Px>> = vec![None; children.len()];
    let mut open: Vec<(usize, Px, Px)> = floors.iter().copied().filter(|(_, width, floor)| floor < width).collect();
    let mut kept: Px = floors.iter().filter(|(_, width, floor)| floor >= width).map(|(_, width, _)| width).sum();
    while !open.is_empty() {
        let basis: Px = open.iter().map(|(_, width, _)| width).sum();
        let deficit = room - kept - basis;
        let mut floored = Vec::new();
        for &(index, width, floor) in &open {
            let wants = width + deficit * width / basis;
            target[index] = Some(wants.max(floor));
            if wants < floor {
                floored.push(index);
            }
        }
        if floored.is_empty() || deficit >= 0.0 {
            break;
        }
        kept += open.iter().filter(|(index, _, _)| floored.contains(index)).map(|(_, _, floor)| floor).sum::<Px>();
        open.retain(|(index, _, _)| !floored.contains(index));
    }
    for (index, width) in target.into_iter().enumerate() {
        if let Some(width) = width.filter(|width| *width < measured[index].0.width - SETTLED) {
            let (size, fit) = children[index].measure(offer(Some(width)), env);
            measured[index] = (Size { width, ..size }, fit);
        }
    }
}

/// The flow's measure: every child at its own size, lines broken where
/// the next child would pass the width offered. Unproposed, the width is
/// endless and the flow is one line, which is what a row is.
///
/// A child asks its natural size first. One wider than the whole width
/// is asked again AT that width, alone on its line: a label wraps there,
/// a chip that cannot shrink overflows by exactly itself.
fn measure_flow(
    spacing: Px,
    line_spacing: Px,
    children: &[LayoutNode],
    proposal: Proposal,
    env: &LayoutEnv<'_>,
) -> (Size, Fit) {
    let limit = proposal.width.unwrap_or(Px::INFINITY);
    let natural = Proposal { width: None, height: None };
    let measured: Vec<(Size, Fit)> = children
        .iter()
        .map(|child| {
            let (size, fit) = child.measure(natural, env);
            if size.width > limit + SETTLED {
                child.measure(Proposal { width: Some(limit), height: None }, env)
            } else {
                (size, fit)
            }
        })
        .collect();
    let mut lines = vec![0];
    let (mut line_width, mut line_height) = (0.0, 0.0);
    let (mut widest, mut height): (Px, Px) = (0.0, 0.0);
    for (index, (size, _)) in measured.iter().enumerate() {
        let next = if index == *lines.last().expect("a line") {
            size.width
        } else {
            line_width + spacing + size.width
        };
        if index > *lines.last().expect("a line") && next > limit + SETTLED {
            // the line is full: it closes at what it holds
            widest = widest.max(line_width);
            height += line_height + line_spacing;
            lines.push(index);
            line_width = size.width;
            line_height = size.height;
        } else {
            line_width = next;
            line_height = Px::max(line_height, size.height);
        }
    }
    widest = widest.max(line_width);
    height += line_height;
    if measured.is_empty() {
        lines.clear();
    }
    (Size { width: widest, height }, Fit::Lines(lines, measured))
}

/// The flow's place: the measured lines, top to bottom from the frame's
/// leading edge, each child set inside its line's height by `align`.
#[allow(clippy::too_many_arguments)]
fn place_flow(
    spacing: Px,
    line_spacing: Px,
    align: CrossAlign,
    children: &[LayoutNode],
    frame: Rect,
    lines: &[usize],
    fits: &[(Size, Fit)],
    env: &LayoutEnv<'_>,
    out: &mut Placement,
) {
    let mut top = frame.origin.y;
    for (line, &start) in lines.iter().enumerate() {
        let end = lines.get(line + 1).copied().unwrap_or(fits.len());
        let height = fits[start..end].iter().fold(0.0, |tallest: Px, (size, _)| tallest.max(size.height));
        // each line reads from the leading edge, like a row
        let mut along = 0.0;
        for index in start..end {
            let (size, fit) = &fits[index];
            // a baseline is a line's own: its children share it the way
            // a row's do; everything else is the ordinary cross offset
            let offset = match align {
                CrossAlign::Baseline => height - size.height,
                align => align_offset(height, size.height, align),
            };
            let x = leading_x(frame, along, size.width, env.rtl());
            let at = Rect { origin: Point { x, y: top + offset }, size: *size };
            let child = &children[index];
            if out.leaves_unplaced(at) && child.quiet_now() {
                child.record_unplaced(at, env, out);
                if let Some(trail) = out.landmarks.as_mut() {
                    trail.skip();
                }
                crate::stats::note_unplaced();
            } else {
                child.place(at, fit, env, out);
            }
            along += size.width + spacing;
        }
        top += height + line_spacing;
    }
}

/// Color an editable line by clipping its original shape, so highlights cannot
/// reshape substrings and invalidate caret, selection or IME coordinates.
fn emit_editor_line(
    content: &Arc<str>,
    line: (usize, usize),
    highlights: Option<&TextMarks>,
    origin: Point,
    base_color: Color,
    env: &LayoutEnv<'_>,
    out: &mut Placement,
) {
    let native = highlights.filter(|marks| !marks.inks.is_empty()).and_then(|marks| {
        let geometry = env
            .cache
            .get_or_geometry(&content[line.0..line.1], &env.font, env.text)?;
        Some((marks, geometry, out.current_clip()?))
    });
    let Some((marks, geometry, clip)) = native else {
        paragraph::emit_text_runs(content, line, highlights, origin, base_color, env, out);
        return;
    };
    let left = clip.origin.x - origin.x;
    let right = left + clip.size.width;
    // every ink's stretches on the glass, each with its own colour — a
    // stretch of a bidirectional line can be several
    let mut spans: Vec<(std::ops::Range<Px>, Color)> = Vec::new();
    for ink in &marks.inks {
        let start = crate::text_input::clamp_index(content, ink.start).clamp(line.0, line.1);
        let end = crate::text_input::clamp_index(content, ink.end).clamp(start, line.1);
        spans.extend(
            geometry
                .selection_spans(start - line.0..end - line.0)
                .into_iter()
                .map(|span| (span, ink.color)),
        );
    }
    spans.sort_by(|a, b| a.0.start.total_cmp(&b.0.start));
    let mut paint = |start: Px, end: Px, color| {
        if end <= start {
            return;
        }
        out.push_clip(
            Rect {
                origin: Point {
                    x: origin.x + start,
                    y: clip.origin.y,
                },
                size: Size {
                    width: end - start,
                    height: clip.size.height,
                },
            },
            0.0,
        );
        paragraph::emit_text_runs(content, line, None, origin, color, env, out);
        out.pop_clip();
    };
    let mut cursor = left;
    for (span, color) in spans {
        let start = span.start.clamp(cursor, right);
        let end = span.end.clamp(start, right);
        paint(cursor, start, base_color);
        paint(start, end, color);
        cursor = end;
    }
    paint(cursor, right, base_color);
}

const ELLIPSIS: &str = "…";

/// Composes the ellipsis version that fits the width — the most content
/// possible, measured for real (every candidate goes through the cache).
/// Where a child sits inside the room it was given, on one axis: its
/// share of the leftover, as CSS and SwiftUI place it. A child bigger
/// than its room leaves a negative leftover — centred, it overflows both
/// sides by half of it; at the end, the leading side. The page lays the
/// same child out the same way, so the two roads agree. A title that
/// must read from its first letter in a room too narrow asks for the
/// leading edge, or for a truncation.
fn align_offset(room: Px, child: Px, align: CrossAlign) -> Px {
    let leftover = room - child;
    match align {
        CrossAlign::Start | CrossAlign::Baseline => 0.0,
        CrossAlign::Center => leftover / 2.0,
        CrossAlign::End => leftover,
    }
}

/// [`align_offset`] for a window over the scene, which never starts
/// above or before its room: a sheet taller than the window keeps its
/// top, and its close button, in reach and overflows down.
fn window_offset(room: Px, child: Px, align: CrossAlign) -> Px {
    align_offset(room, child, align).max(0.0)
}

/// Where a child of `width` that starts `along` from the frame's LEADING
/// edge stands: left to right at `frame.x + along`; right to left the
/// leading edge is the right one, and the child ends `along` before it.
/// The one formula behind a row's cursor, a padding's inset, a flow's
/// line, a split's lanes and a virtual row — a direction is a branch
/// here, never a pass over what was placed.
fn leading_x(frame: Rect, along: Px, width: Px, rtl: bool) -> Px {
    if rtl { frame.origin.x + frame.size.width - along - width } else { frame.origin.x + along }
}

/// [`align_offset`] on the one axis where leading has a side. The RECT
/// is mirrored, not the alignment: right to left, `Start` hugs the right
/// and a child too wide spills LEFT — out past the far side of its
/// leading edge, exactly where a left-to-right one spills right; `End`
/// hugs the left; `Center` stays put while it fits.
fn align_x(frame: Rect, width: Px, align: CrossAlign, rtl: bool) -> Px {
    let offset = align_offset(frame.size.width, width, align);
    if rtl { frame.origin.x + frame.size.width - width - offset } else { frame.origin.x + offset }
}

/// How many whole lines fit in the room, of the `lines` there are.
///
/// One line always does. A box too short for even that gets a single
/// ellipsized line instead of nothing, because a row of text that
/// vanishes reads as a bug and a row that says "…" reads as a cap.
///
/// `None` room is not a small room — it is the question not asked, and
/// the answer is every line. A scrolling region proposes exactly that.
fn rows_that_fit(lines: usize, advance: Px, room: Option<Px>) -> usize {
    match room {
        Some(room) if room > 0.0 && advance > 0.0 => {
            let whole = ((room + SETTLED) / advance).floor().max(1.0) as usize;
            lines.min(whole)
        }
        _ => lines,
    }
}

fn truncate_to_width(content: &str, mode: Truncation, width: Px, env: &LayoutEnv<'_>) -> String {
    let fits = |candidate: &str| {
        env.cache.get_or_measure(candidate, &env.font, env.text).width <= width
    };
    match mode {
        Truncation::End => {
            let mut best = ELLIPSIS.to_string();
            for (boundary, _) in content.char_indices().skip(1) {
                let candidate = format!("{}{ELLIPSIS}", &content[..boundary]);
                if fits(&candidate) {
                    best = candidate;
                } else {
                    break;
                }
            }
            best
        }
        Truncation::Start => {
            let mut best = ELLIPSIS.to_string();
            let starts: Vec<usize> = content.char_indices().map(|(index, _)| index).collect();
            for &start in starts.iter().rev() {
                if start == 0 {
                    break; // the whole content did not fit back there
                }
                let candidate = format!("{ELLIPSIS}{}", &content[start..]);
                if fits(&candidate) {
                    best = candidate;
                } else {
                    break;
                }
            }
            best
        }
        Truncation::Middle => {
            let next = |index: usize| crate::text_input::boundary_after(content, index);
            let previous = |index: usize| crate::text_input::boundary_before(content, index);
            let mut head = 0usize;
            let mut tail = content.len();
            loop {
                let mut grew = false;
                let head_next = next(head);
                if head_next <= tail
                    && fits(&format!("{}{ELLIPSIS}{}", &content[..head_next], &content[tail..]))
                {
                    head = head_next;
                    grew = true;
                }
                let tail_previous = previous(tail);
                if tail_previous >= head
                    && fits(&format!(
                        "{}{ELLIPSIS}{}",
                        &content[..head],
                        &content[tail_previous..]
                    ))
                {
                    tail = tail_previous;
                    grew = true;
                }
                if !grew {
                    break;
                }
            }
            format!("{}{ELLIPSIS}{}", &content[..head], &content[tail..])
        }
    }
}

const SCROLLBAR_W: Px = 4.0;
/// How far the thumb sits from the region's edges — and, with the
/// length below, the whole geometry of the track the runtime reads
/// back when a hand drags the thumb.
pub(crate) const SCROLLBAR_INSET: Px = 6.0;
pub(crate) const SCROLLBAR_MIN: Px = 24.0;
/// The band the pointer grabs the thumb by. The painted thumb is four
/// points wide — too thin to aim at — so the target is wider than the
/// paint, the same trick the split's grip plays over its hairline.
pub const SCROLLBAR_GRAB: Px = 12.0;

const FIELD_PAD_H: Px = 8.0;
const FIELD_PAD_V: Px = 5.0;
/// The inset every field keeps between its edge and its text unless the
/// caller names another ([`crate::views::TextField::content_inset`]) —
/// the padding the browser's glue mirrors for its own `<input>`.
pub const FIELD_INSET: Edges =
    Edges { top: FIELD_PAD_V, trailing: FIELD_PAD_H, bottom: FIELD_PAD_V, leading: FIELD_PAD_H };

/// A field node's inset: its own, or the house's.
fn field_inset(inset: Option<&Edges>) -> Edges {
    inset.copied().unwrap_or(FIELD_INSET)
}
pub(crate) const FIELD_RADIUS: Px = 5.0;
const FIELD_CARET_W: Px = 1.5;

/// The region's thumb — draw-only at this stage (drag arrives with
/// pointer capture): 4px wide at 6px from the trailing edge (the right
/// one, or the left one in a right-to-left scene), track with inset 6,
/// floor of 24, proportional to the viewport — and it only exists when
/// there is overflow (short content never gets a bar).
fn draw_scrollbar(
    path: Option<&str>,
    frame: Rect,
    content_h: Px,
    offset_y: Px,
    max_y: Px,
    rtl: bool,
    out: &mut Placement,
) {
    let track = frame.size.height - 2.0 * SCROLLBAR_INSET;
    if track <= 0.0 {
        return;
    }
    let thumb_h = ((frame.size.height / content_h) * track).max(SCROLLBAR_MIN).min(track);
    let travel = track - thumb_h;
    let thumb_y = frame.origin.y + SCROLLBAR_INSET + travel * (offset_y / max_y);
    let thumb_x = if rtl {
        frame.origin.x + SCROLLBAR_INSET
    } else {
        frame.origin.x + frame.size.width - SCROLLBAR_INSET - SCROLLBAR_W
    };
    out.draw_thumb(Rect {
        origin: Point { x: thumb_x, y: thumb_y },
        size: Size { width: SCROLLBAR_W, height: thumb_h },
    });
    // the grab band, over the paint and pushed AFTER the content: the
    // reverse hit walk finds it first, and the thumb is draggable
    // wherever the pointer can plausibly aim at it
    if let Some(path) = path {
        let band = Rect {
            origin: Point {
                x: (thumb_x + SCROLLBAR_W / 2.0 - SCROLLBAR_GRAB / 2.0).max(frame.origin.x),
                y: thumb_y,
            },
            size: Size { width: SCROLLBAR_GRAB, height: thumb_h },
        };
        if let Some(visible) = clip_of(out, band) {
            out.hits.push((format!("{path}/#thumb-v"), visible));
        }
    }
}

/// What the current clip lets through of a rect — the door every
/// geometry-routed region goes through. What is not visible cannot be
/// grabbed, explained, dropped on or dragged from.
fn clip_of(out: &Placement, rect: Rect) -> Option<Rect> {
    if out.passive > 0 {
        return None;
    }
    match out.current_clip() {
        Some(clip) => rect.intersection(clip),
        None => Some(rect),
    }
}

/// The vertical thumb, turned on its side. It travels from the leading
/// end: right to left it starts at the right and moves left as the
/// offset grows — the runtime's `thumb_geometry` is the same formula
/// read back, so the two must move together.
fn draw_scrollbar_h(
    path: Option<&str>,
    frame: Rect,
    content_w: Px,
    offset_x: Px,
    max_x: Px,
    rtl: bool,
    out: &mut Placement,
) {
    let track = frame.size.width - 2.0 * SCROLLBAR_INSET;
    if track <= 0.0 {
        return;
    }
    let thumb_w = ((frame.size.width / content_w) * track).max(SCROLLBAR_MIN).min(track);
    let travel = track - thumb_w;
    let along = travel * (offset_x / max_x);
    let thumb_x = if rtl {
        frame.origin.x + frame.size.width - SCROLLBAR_INSET - thumb_w - along
    } else {
        frame.origin.x + SCROLLBAR_INSET + along
    };
    let thumb_y = frame.origin.y + frame.size.height - SCROLLBAR_INSET - SCROLLBAR_W;
    out.draw_thumb(Rect {
        origin: Point { x: thumb_x, y: thumb_y },
        size: Size { width: thumb_w, height: SCROLLBAR_W },
    });
    if let Some(path) = path {
        let band = Rect {
            origin: Point {
                x: thumb_x,
                y: (thumb_y + SCROLLBAR_W / 2.0 - SCROLLBAR_GRAB / 2.0).max(frame.origin.y),
            },
            size: Size { width: thumb_w, height: SCROLLBAR_GRAB },
        };
        if let Some(visible) = clip_of(out, band) {
            out.hits.push((format!("{path}/#thumb-h"), visible));
        }
    }
}

/// A target's placement around what it places: its frame enters the
/// hit-test, and what is painted inside reads its hover and press. An
/// `Interactive` places its child inside; a stack, a text or a style
/// that carries its action places itself.
fn place_target(
    path: &Rc<str>,
    frame: Rect,
    env: &LayoutEnv<'_>,
    out: &mut Placement,
    place: impl FnOnce(&mut Placement),
) {
    // outside the viewport the hit does NOT exist; a
    // half-visible row clicks only on its visible part (the
    // recorded rect is the intersection with the current clip)
    let visible = clip_of(out, frame);
    let hit_index = visible.map(|visible| {
        out.hits.push((path.to_string(), visible));
        out.hits.len() - 1
    });
    out.pointer_hit.push(hit_index);
    // hover/pressed from the env's STAMP; VISUAL pressed only
    // with the pointer inside the target (AppKit semantics:
    // dragging out releases, coming back re-arms)
    let hovered = env.stamp.interaction.hovered.as_deref() == Some(&**path);
    let pressed = hovered && env.stamp.interaction.pressed.as_deref() == Some(&**path);
    out.pointer.push((hovered, pressed));
    if let Some(dom) = out.dom.as_mut() {
        // the styled below takes the path: the glue posts
        // clicks with it and scopes `:hover` to the element
        dom.arm_interactive(path);
    }
    place(out);
    if let Some(dom) = out.dom.as_mut() {
        dom.disarm();
    }
    out.pointer.pop();
    out.pointer_hit.pop();
}

/// Each child's first baseline in a row on a shared one — a text by
/// its ascent, a box without one by its bottom edge, a placed box out
/// of the line. [`place_stack`] drops each child by its distance to the
/// deepest.
fn row_baselines(children: &[LayoutNode], sizes: impl Iterator<Item = Size>, env: &LayoutEnv<'_>) -> Vec<Px> {
    children
        .iter()
        .zip(sizes)
        .map(|(child, size)| {
            if child.placed_at().is_some() { 0.0 } else { child.first_baseline(env).unwrap_or(size.height) }
        })
        .collect()
}

/// The height a row on a shared baseline reaches: every child in the
/// line dropped to the deepest baseline, as [`place_stack`] places it.
fn baseline_extent(children: &[LayoutNode], measured: &[(Size, Fit)], env: &LayoutEnv<'_>) -> Px {
    let baselines = row_baselines(children, measured.iter().map(|(size, _)| *size), env);
    let shared = baselines.iter().fold(0.0_f64, |acc, baseline| acc.max(*baseline));
    children
        .iter()
        .zip(measured)
        .zip(&baselines)
        .filter(|((child, _), _)| child.placed_at().is_none())
        .map(|((_, (size, _)), baseline)| shared - baseline + size.height)
        .fold(0.0, Px::max)
}

#[allow(clippy::too_many_arguments)]
fn place_stack(
    axis: Axis,
    spacing: Px,
    align: CrossAlign,
    children: &[LayoutNode],
    frame: Rect,
    fits: &[(Size, Fit)],
    env: &LayoutEnv<'_>,
    out: &mut Placement,
) {
    // a row reads from its leading edge: the left one, or the right one
    // in a right-to-left scene, where the cursor walks back
    let rtl = axis == Axis::Horizontal && env.rtl();
    let mut cursor = match axis {
        Axis::Vertical => frame.origin.y,
        Axis::Horizontal if rtl => frame.origin.x + frame.size.width,
        Axis::Horizontal => frame.origin.x,
    };
    // baseline alignment: every child sits on the SHARED first
    // baseline — text by its ascent, a baselineless box by its bottom
    // edge (its baseline IS its bottom, the SwiftUI rule). Computed
    // only when asked; the other alignments pay nothing.
    let baselines: Option<Vec<Px>> = (align == CrossAlign::Baseline
        && axis == Axis::Horizontal)
        .then(|| row_baselines(children, fits.iter().map(|(size, _)| *size), env));
    let shared = baselines
        .as_ref()
        .map(|baselines| baselines.iter().fold(0.0_f64, |acc, b| acc.max(*b)));
    for (index, (child, (size, fit))) in children.iter().zip(fits).enumerate() {
        if child.placed_at().is_some() {
            continue;
        }
        let cross_offset = |extent: Px, len: Px| match align {
            CrossAlign::Baseline => match (&baselines, shared) {
                (Some(baselines), Some(shared)) => shared - baselines[index],
                // a vertical stack has no shared baseline: start
                _ => 0.0,
            },
            // a child wider than the stack overflows as CSS's does:
            // centred, by half on each side
            align => align_offset(extent, len, align),
        };
        let origin = match axis {
            // the column's cross axis is the one with a side: the
            // offset is mirrored inside the frame, so `Start` hugs the
            // right and a too-wide child spills left in a right-to-left
            // scene (a vertical stack has no shared baseline: start)
            Axis::Vertical => {
                let offset = cross_offset(frame.size.width, size.width);
                let x = if env.rtl() {
                    frame.origin.x + frame.size.width - size.width - offset
                } else {
                    frame.origin.x + offset
                };
                Point { x, y: cursor }
            }
            Axis::Horizontal => Point {
                x: if rtl { cursor - size.width } else { cursor },
                y: frame.origin.y + cross_offset(frame.size.height, size.height),
            },
        };
        let at = Rect { origin, size: *size };
        if out.leaves_unplaced(at) && child.quiet_now() {
            child.record_unplaced(at, env, out);
            if let Some(trail) = out.landmarks.as_mut() {
                trail.skip();
            }
            crate::stats::note_unplaced();
        } else {
            child.place(at, fit, env, out);
        }
        let step = match axis {
            Axis::Vertical => size.height,
            Axis::Horizontal => size.width,
        } + spacing;
        if rtl { cursor -= step } else { cursor += step }
    }
    for (child, (size, fit)) in children.iter().zip(fits) {
        if let Some(at) = child.placed_at() {
            child.place(
                Rect {
                    origin: Point {
                        x: frame.origin.x + at.x,
                        y: frame.origin.y + at.y,
                    },
                    size: *size,
                },
                fit,
                env,
                out,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_of_text_equals_another_that_paints_the_same_span() {
        // a keystroke elsewhere in the note gives every line a new string
        // to slice; the lines it did not touch still paint alike
        let line = |content: &Arc<str>, range: (usize, usize), y: f64| DrawCommand::TextLine {
            origin: Point { x: 8.0, y },
            content: content.clone(),
            range,
            color: Color::BLACK,
            font: FontSpec::DEFAULT,
        };
        let before: Arc<str> = Arc::from("first line\nsecond line");
        let after: Arc<str> = Arc::from("first line\nsecond linex");
        assert_eq!(line(&before, (0, 10), 0.0), line(&after, (0, 10), 0.0));
        assert_ne!(line(&before, (11, 22), 16.0), line(&after, (11, 23), 16.0));
        assert_ne!(line(&before, (0, 10), 0.0), line(&after, (0, 10), 1.0));
        // the same span found at another place in another string
        let moved: Arc<str> = Arc::from("x\nfirst line");
        assert_eq!(line(&before, (0, 10), 0.0), line(&moved, (2, 12), 0.0));
    }

    fn text(chars: usize) -> LayoutNode {
        LayoutNode::Text { content: crate::bind::TextSource::from("x".repeat(chars)), highlights: None, truncation: None, hints: ElementHints::default(), action: None }
    }

    fn boundary(path: &str, child: LayoutNode) -> LayoutNode {
        LayoutNode::Boundary { path: Rc::from(path), children: vec![child], quiet: Default::default() }
    }

    // MARK: - Right to left

    fn stack(axis: Axis, align: CrossAlign, children: Vec<LayoutNode>) -> LayoutNode {
        LayoutNode::Stack {
            axis,
            spacing: 0.0,
            align,
            children,
            hints: ElementHints::default(),
            action: None,
        }
    }

    fn fixed(path: &str, width: Px, height: Px) -> LayoutNode {
        boundary(
            path,
            LayoutNode::Frame {
                width: Some(width),
                height: Some(height),
                align: CrossAlign::Center,
                vertical: CrossAlign::Center,
                child: Box::new(LayoutNode::Spacer),
            },
        )
    }

    fn frame_of(result: &LayoutResult, path: &str) -> Rect {
        result.frames.get(path).unwrap_or_else(|| panic!("{path} is placed"))
    }

    /// A row reads from its leading edge: the right one in a right-to-left
    /// scene, so the first child stands at the right and the row walks
    /// left — and the root stands at the window's right edge too.
    #[test]
    fn an_hstack_lays_out_from_the_right_when_the_direction_is() {
        let row = stack(
            Axis::Horizontal,
            CrossAlign::Center,
            vec![boundary("a", text(2)), boundary("b", text(3))],
        );
        let proposal = Proposal { width: Some(100.0), height: Some(20.0) };
        let ltr = layout(&row, proposal);
        assert_eq!(frame_of(&ltr, "a").origin.x, 0.0);
        assert_eq!(frame_of(&ltr, "b").origin.x, 16.0);
        let rtl = layout_in(&row, proposal, LayoutDirection::RightToLeft);
        assert_eq!(frame_of(&rtl, "a").origin.x, 84.0, "the first child ends at the right edge");
        assert_eq!(frame_of(&rtl, "b").origin.x, 60.0, "and the row walks left");
        assert_eq!(frame_of(&rtl, "a").origin.y, frame_of(&ltr, "a").origin.y, "nothing moves vertically");
    }

    /// A column's leading edge is its right one in a right-to-left scene:
    /// `Start` hugs the right, and a child too wide for the window spills
    /// LEFT — the mirror of the rule that spills right.
    #[test]
    fn a_leading_column_hugs_the_right_in_rtl_and_a_wide_child_spills_left() {
        let column = stack(
            Axis::Vertical,
            CrossAlign::Start,
            vec![fixed("fits", 40.0, 10.0), fixed("wide", 140.0, 10.0)],
        );
        let proposal = Proposal { width: Some(100.0), height: Some(100.0) };
        let ltr = layout(&column, proposal);
        assert_eq!(frame_of(&ltr, "fits").origin.x, 0.0);
        assert_eq!(frame_of(&ltr, "wide").origin.x, 0.0, "a left-to-right column spills right");
        let rtl = layout_in(&column, proposal, LayoutDirection::RightToLeft);
        assert_eq!(frame_of(&rtl, "fits").origin.x, 60.0, "start hugs the right");
        assert_eq!(frame_of(&rtl, "wide").origin.x, -40.0, "and what does not fit spills left");
        let end = stack(Axis::Vertical, CrossAlign::End, vec![fixed("fits", 40.0, 10.0)]);
        assert_eq!(
            frame_of(&layout_in(&end, proposal, LayoutDirection::RightToLeft), "fits").origin.x,
            60.0,
            "a column as wide as its child has one place for it",
        );
    }

    /// The leading inset is on the side the scene reads from.
    #[test]
    fn leading_padding_sits_on_the_right_in_rtl() {
        let padded = LayoutNode::Padding {
            edges: Edges { top: 0.0, trailing: 2.0, bottom: 0.0, leading: 10.0 },
            child: Box::new(boundary("inner", text(5))),
        };
        let ltr = layout(&padded, Proposal::unspecified());
        assert_eq!(ltr.size.width, 52.0);
        assert_eq!(frame_of(&ltr, "inner").origin.x, 10.0);
        let rtl = layout_in(&padded, Proposal::unspecified(), LayoutDirection::RightToLeft);
        assert_eq!(rtl.size, ltr.size, "a direction changes no measure");
        assert_eq!(frame_of(&rtl, "inner").origin.x, 2.0, "the trailing inset is the left one");
    }

    /// A frame's horizontal alignment names a side, and the side follows
    /// the direction; the centre stays where it was.
    #[test]
    fn a_frame_puts_its_leading_edge_on_the_right_in_rtl() {
        let lane = |align: CrossAlign| LayoutNode::Frame {
            width: Some(132.0),
            height: Some(30.0),
            align,
            vertical: CrossAlign::Center,
            child: Box::new(boundary("n", text(4))),
        };
        let read = |align: CrossAlign, direction: LayoutDirection| {
            frame_of(&layout_in(&lane(align), Proposal::unspecified(), direction), "n").origin.x
        };
        use LayoutDirection::{LeftToRight, RightToLeft};
        assert_eq!(read(CrossAlign::Start, LeftToRight), 0.0);
        assert_eq!(read(CrossAlign::Start, RightToLeft), 100.0);
        assert_eq!(read(CrossAlign::End, LeftToRight), 100.0);
        assert_eq!(read(CrossAlign::End, RightToLeft), 0.0);
        assert_eq!(read(CrossAlign::Center, LeftToRight), 50.0);
        assert_eq!(read(CrossAlign::Center, RightToLeft), 50.0);
    }

    /// A pile's alignment edge is horizontal, and it follows the
    /// direction like a frame's.
    #[test]
    fn a_layered_stack_hugs_the_right_for_leading_in_rtl() {
        let pile = LayoutNode::Layered {
            align: CrossAlign::Start,
            vertical: CrossAlign::Center,
            modal: false,
            children: vec![fixed("wide", 118.0, 10.0), fixed("bar", 2.0, 10.0)],
        };
        assert_eq!(frame_of(&layout(&pile, Proposal::unspecified()), "bar").origin.x, 0.0);
        let rtl = layout_in(&pile, Proposal::unspecified(), LayoutDirection::RightToLeft);
        assert_eq!(frame_of(&rtl, "bar").origin.x, 116.0);
        assert_eq!(frame_of(&rtl, "wide").origin.x, 0.0);
    }

    /// An anchor is named from the leading side: a badge at the top
    /// leading corner parks at the top RIGHT of a right-to-left scene.
    #[test]
    fn an_overlay_at_top_leading_sits_top_right_in_rtl() {
        let badge = |at: UnitPoint| LayoutNode::Overlay {
            at,
            behind: false,
            layer: Box::new(fixed("badge", 10.0, 10.0)),
            child: Box::new(fixed("box", 100.0, 50.0)),
        };
        let read = |at: UnitPoint, direction: LayoutDirection| {
            frame_of(&layout_in(&badge(at), Proposal::unspecified(), direction), "badge").origin
        };
        use LayoutDirection::{LeftToRight, RightToLeft};
        assert_eq!(read(UnitPoint::TOP_LEADING, LeftToRight), Point { x: 0.0, y: 0.0 });
        assert_eq!(read(UnitPoint::TOP_LEADING, RightToLeft), Point { x: 90.0, y: 0.0 });
        assert_eq!(read(UnitPoint::TOP_TRAILING, RightToLeft), Point { x: 0.0, y: 0.0 });
        assert_eq!(read(UnitPoint::BOTTOM, RightToLeft), Point { x: 45.0, y: 40.0 }, "the middle stays");
    }

    /// A wrapping row starts every line at the leading edge.
    #[test]
    fn a_flow_wraps_from_the_right_in_rtl() {
        let flow = LayoutNode::Flow {
            spacing: 0.0,
            line_spacing: 0.0,
            align: CrossAlign::Start,
            children: vec![boundary("a", text(5)), boundary("b", text(5)), boundary("c", text(5))],
        };
        let proposal = Proposal { width: Some(100.0), height: Some(100.0) };
        let ltr = layout(&flow, proposal);
        assert_eq!(frame_of(&ltr, "a").origin, Point { x: 0.0, y: 0.0 });
        assert_eq!(frame_of(&ltr, "b").origin, Point { x: 40.0, y: 0.0 });
        assert_eq!(frame_of(&ltr, "c").origin, Point { x: 0.0, y: 16.0 }, "the third wraps");
        let rtl = layout_in(&flow, proposal, LayoutDirection::RightToLeft);
        assert_eq!(frame_of(&rtl, "a").origin, Point { x: 60.0, y: 0.0 }, "the first ends at the right edge");
        assert_eq!(frame_of(&rtl, "b").origin, Point { x: 20.0, y: 0.0 });
        assert_eq!(frame_of(&rtl, "c").origin, Point { x: 60.0, y: 16.0 }, "and so does the next line");
    }

    /// The mirror of `a_squashed_column_keeps_its_bar_on_the_edge_the_window_counts_from`:
    /// a right-to-left window counts from its right edge, so a root too
    /// wide to shrink loses its LEFT end, and the bar keeps its right end
    /// on the window's.
    #[test]
    fn a_root_wider_than_the_window_spills_left_in_rtl() {
        let bar = boundary(
            "bar",
            LayoutNode::Frame {
                width: None,
                height: Some(40.0),
                align: CrossAlign::Center,
                vertical: CrossAlign::Center,
                child: Box::new(LayoutNode::Fill),
            },
        );
        let column = stack(Axis::Vertical, CrossAlign::Center, vec![bar, fixed("body", 948.0, 10.0)]);
        let proposal = Proposal { width: Some(500.0), height: Some(800.0) };
        let result = layout_in(&column, proposal, LayoutDirection::RightToLeft);
        assert_eq!(result.size.width, 948.0, "the frame is as wide as the body it cannot shrink");
        let bar = frame_of(&result, "bar");
        assert_eq!(bar.origin.x + bar.size.width, 500.0, "the bar keeps its right end on the window's");
        assert_eq!(bar.origin.x, -448.0, "and loses its left end past the window");
    }

    /// The structural guard: a scene of rows, columns, paddings, frames,
    /// a wrapping row and a pile, laid out both ways, is its own mirror —
    /// every frame and every hit satisfies `x' = W − x − w` and keeps its
    /// y. What this proves is that no placement site was missed.
    #[test]
    fn a_right_to_left_scene_is_the_mirror_of_its_left_to_right_twin() {
        let scene = stack(
            Axis::Vertical,
            CrossAlign::Start,
            vec![
                stack(
                    Axis::Horizontal,
                    CrossAlign::Center,
                    vec![fixed("r1", 30.0, 10.0), boundary("r2", text(3)), fixed("r3", 50.0, 20.0)],
                ),
                boundary(
                    "pad",
                    LayoutNode::Padding {
                        edges: Edges { top: 1.0, trailing: 3.0, bottom: 1.0, leading: 7.0 },
                        child: Box::new(fixed("padded", 20.0, 10.0)),
                    },
                ),
                LayoutNode::Frame {
                    width: Some(200.0),
                    height: Some(30.0),
                    align: CrossAlign::End,
                    vertical: CrossAlign::Center,
                    child: Box::new(fixed("framed", 60.0, 10.0)),
                },
                LayoutNode::Flow {
                    spacing: 4.0,
                    line_spacing: 2.0,
                    align: CrossAlign::Start,
                    children: vec![
                        boundary("f1", text(6)),
                        boundary("f2", text(6)),
                        boundary("f3", text(6)),
                        boundary("f4", text(6)),
                    ],
                },
                LayoutNode::Layered {
                    align: CrossAlign::Start,
                    vertical: CrossAlign::Center,
                    modal: false,
                    children: vec![fixed("under", 120.0, 20.0), fixed("over", 15.0, 20.0)],
                },
                LayoutNode::Overlay {
                    at: UnitPoint::TOP_LEADING,
                    behind: false,
                    layer: Box::new(fixed("badge", 8.0, 8.0)),
                    child: Box::new(fixed("host", 80.0, 40.0)),
                },
                LayoutNode::Frame {
                    width: Some(240.0),
                    height: Some(30.0),
                    align: CrossAlign::Center,
                    vertical: CrossAlign::Center,
                    child: Box::new(LayoutNode::Scroll {
                        commanded: None,
                        axes: ScrollAxes::Horizontal,
                        fill: false,
                        indicators: crate::layout::ScrollIndicators::Visible,
                        path: Some("strip".into()),
                        target: None,
                        child: Box::new(boundary("strip_content", text(60))),
                    }),
                },
                LayoutNode::Frame {
                    width: Some(260.0),
                    height: Some(40.0),
                    align: CrossAlign::Center,
                    vertical: CrossAlign::Center,
                    child: Box::new(LayoutNode::Split {
                        path: "seam".into(),
                        axis: Axis::Horizontal,
                        unit: SeamUnit::Points,
                        at: SeamAt::Fixed(100.0),
                        min_a: 50.0,
                        min_b: 50.0,
                        trailing: false,
                        children: vec![
                            boundary("lane_a", LayoutNode::Spacer),
                            LayoutNode::Frame {
                                width: Some(1.0),
                                height: None,
                                align: CrossAlign::Center,
                                vertical: CrossAlign::Center,
                                child: Box::new(LayoutNode::Spacer),
                            },
                            boundary("lane_b", LayoutNode::Spacer),
                        ],
                    }),
                },
            ],
        );
        let width = 300.0;
        let proposal = Proposal { width: Some(width), height: Some(400.0) };
        let ltr = layout(&scene, proposal);
        let rtl = layout_in(&scene, proposal, LayoutDirection::RightToLeft);
        assert_eq!(ltr.size, rtl.size, "a direction changes no measure");
        let paths = [
            "r1", "r2", "r3", "pad", "padded", "framed", "f1", "f2", "f3", "f4", "under", "over",
            "badge", "host", "strip_content", "lane_a", "lane_b",
        ];
        for path in paths {
            let (left, right) = (frame_of(&ltr, path), frame_of(&rtl, path));
            assert_eq!(left.size, right.size, "{path} keeps its size");
            assert_eq!(left.origin.y, right.origin.y, "{path} keeps its y");
            assert!(
                (right.origin.x - (width - left.origin.x - left.size.width)).abs() < 1e-9,
                "{path}: {} is not the mirror of {}",
                right.origin.x,
                left.origin.x
            );
        }
        assert_eq!(ltr.hits.len(), rtl.hits.len());
        for ((path, left), (twin, right)) in ltr.hits.iter().zip(&rtl.hits) {
            assert_eq!(path, twin);
            assert!((right.origin.x - (width - left.origin.x - left.size.width)).abs() < 1e-9, "{path}");
        }
    }

    /// A split's first lane is its leading one — at the right in a
    /// right-to-left scene — and the grip rides the seam between them.
    #[test]
    fn a_split_puts_its_first_lane_on_the_right_and_the_grip_follows() {
        let split = LayoutNode::Split {
            path: "seam".into(),
            axis: Axis::Horizontal,
            unit: SeamUnit::Points,
            at: SeamAt::Fixed(260.0),
            min_a: 100.0,
            min_b: 100.0,
            trailing: false,
            children: vec![
                boundary("a", LayoutNode::Spacer),
                LayoutNode::Frame {
                    width: Some(1.0),
                    height: None,
                    align: CrossAlign::Center,
                    vertical: CrossAlign::Center,
                    child: Box::new(LayoutNode::Spacer),
                },
                boundary("b", LayoutNode::Spacer),
            ],
        };
        let proposal = Proposal { width: Some(1200.0), height: Some(700.0) };
        let result = layout_in(&split, proposal, LayoutDirection::RightToLeft);
        let a = frame_of(&result, "a");
        assert_eq!((a.origin.x, a.size.width), (940.0, 260.0), "lane A stands at the right");
        let b = frame_of(&result, "b");
        assert_eq!((b.origin.x, b.size.width), (0.0, 939.0), "lane B takes the rest, from the left");
        let (path, grip) = result.hits.last().expect("the seam registers a grip").clone();
        assert_eq!(path, "seam/#split");
        assert!(grip.origin.x < 939.5 && 939.5 < grip.origin.x + grip.size.width, "the grip rides the seam");
        assert_eq!(result.splits[0].direction, LayoutDirection::RightToLeft);
    }

    /// A horizontal region starts at its trailing edge in a right-to-left
    /// scene: offset zero shows the content's leading end, its right one,
    /// and the thumb stands at the right end of its track.
    #[test]
    fn horizontal_scroll_starts_at_the_trailing_edge_in_rtl() {
        let region = LayoutNode::Frame {
            width: Some(100.0),
            height: Some(50.0),
            align: CrossAlign::Center,
            vertical: CrossAlign::Center,
            child: Box::new(LayoutNode::Scroll {
                commanded: None,
                axes: ScrollAxes::Horizontal,
                fill: false,
                indicators: crate::layout::ScrollIndicators::Visible,
                path: Some("strip".into()),
                target: None,
                child: Box::new(boundary("content", text(40))),
            }),
        };
        let proposal = Proposal { width: Some(100.0), height: Some(50.0) };
        let ltr = layout(&region, proposal);
        assert_eq!(frame_of(&ltr, "content").origin.x, 0.0);
        let rtl = layout_in(&region, proposal, LayoutDirection::RightToLeft);
        let content = frame_of(&rtl, "content");
        assert_eq!(content.size.width, 320.0);
        assert_eq!(content.origin.x, -220.0, "the content hangs out past the left edge, its start at the right");
        let thumb = |result: &LayoutResult| {
            result.hits.iter().find(|(path, _)| path == "strip/#thumb-h").expect("the thumb is a target").1
        };
        assert_eq!(thumb(&ltr).origin.x, SCROLLBAR_INSET, "left to right, the thumb starts at the left");
        let mirrored = thumb(&rtl);
        assert_eq!(mirrored.origin.x + mirrored.size.width, 100.0 - SCROLLBAR_INSET, "right to left, at the right");
        assert_eq!(mirrored.size, thumb(&ltr).size);
        assert_eq!(rtl.scrolls[0].direction, LayoutDirection::RightToLeft);
    }

    /// The vertical bar sits on the trailing edge: the left one in a
    /// right-to-left scene.
    #[test]
    fn the_vertical_scrollbar_sits_on_the_left_in_rtl() {
        let rows = (0..50).map(|_| text(1)).collect();
        let region = LayoutNode::Frame {
            width: Some(100.0),
            height: Some(100.0),
            align: CrossAlign::Center,
            vertical: CrossAlign::Center,
            child: Box::new(LayoutNode::Scroll {
                commanded: None,
                axes: ScrollAxes::Vertical,
                fill: false,
                indicators: crate::layout::ScrollIndicators::Visible,
                path: Some("list".into()),
                target: None,
                child: Box::new(stack(Axis::Vertical, CrossAlign::Start, rows)),
            }),
        };
        let proposal = Proposal { width: Some(100.0), height: Some(100.0) };
        let bar_x = |result: &LayoutResult| {
            result
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::FillRect { rect, .. }
                        if rect.size.width == SCROLLBAR_W && rect.size.height > rect.size.width =>
                    {
                        Some(rect.origin.x)
                    }
                    _ => None,
                })
                .expect("the bar paints")
        };
        assert_eq!(bar_x(&layout(&region, proposal)), 100.0 - SCROLLBAR_INSET - SCROLLBAR_W);
        assert_eq!(bar_x(&layout_in(&region, proposal, LayoutDirection::RightToLeft)), SCROLLBAR_INSET);
    }

    /// A line aligned leading hugs the right in a right-to-left scene,
    /// a trailing one the left, and each wrapped line sits on its own
    /// width — the mirror of the alignment test the runtime suite keeps.
    #[test]
    fn text_aligned_leading_hugs_the_right_in_rtl() {
        use motor::views::TextAlignment;
        let words = |content: &str, align: Option<TextAlignment>| LayoutNode::Frame {
            width: Some(40.0),
            height: None,
            align: CrossAlign::Start,
            vertical: CrossAlign::Center,
            child: Box::new(LayoutNode::Styled {
                props: VisualProps { text_align: align, ..VisualProps::default() }.shared(),
                child: Box::new(LayoutNode::Text {
                    content: crate::bind::TextSource::from(content.to_string()),
                    highlights: None,
                    truncation: None,
                    hints: ElementHints::default(),
                    action: None,
                }),
                hints: ElementHints::default(),
                action: None,
            }),
        };
        let lefts = |node: &LayoutNode, direction: LayoutDirection| -> Vec<Px> {
            layout_in(node, Proposal::unspecified(), direction)
                .display
                .iter()
                .filter_map(|command| match command {
                    DrawCommand::TextLine { origin, .. } => Some(origin.x),
                    _ => None,
                })
                .collect()
        };
        use LayoutDirection::{LeftToRight, RightToLeft};
        // one line of five glyphs fills its box of forty: one place
        assert_eq!(lefts(&words("xxxxx", None), LeftToRight), [0.0]);
        assert_eq!(lefts(&words("xxxxx", None), RightToLeft), [0.0]);
        // "aa bbbb" wraps into "aa" (16) and "bbbb" (32) in a box the
        // paragraph fills: each line sits on its own width
        assert_eq!(lefts(&words("aa bbbb", None), LeftToRight), [0.0, 0.0]);
        assert_eq!(lefts(&words("aa bbbb", None), RightToLeft), [24.0, 8.0], "leading hugs the right");
        assert_eq!(lefts(&words("aa bbbb", Some(TextAlignment::Trailing)), LeftToRight), [24.0, 8.0]);
        assert_eq!(lefts(&words("aa bbbb", Some(TextAlignment::Trailing)), RightToLeft), [0.0, 0.0], "trailing hugs the left");
        assert_eq!(lefts(&words("aa bbbb", Some(TextAlignment::Center)), LeftToRight), [12.0, 4.0]);
        assert_eq!(lefts(&words("aa bbbb", Some(TextAlignment::Center)), RightToLeft), [12.0, 4.0], "the centre stays");
    }

    /// A truncated line keeps its end — the ellipsis — on the leading
    /// edge, the right one in a right-to-left scene.
    #[test]
    fn a_truncated_line_hugs_the_right_in_rtl() {
        let node = LayoutNode::Frame {
            width: Some(100.0),
            height: None,
            align: CrossAlign::Start,
            vertical: CrossAlign::Center,
            child: Box::new(LayoutNode::Text {
                content: crate::bind::TextSource::from("x".repeat(20)),
                highlights: None,
                truncation: Some(Truncation::End),
                hints: ElementHints::default(),
                action: None,
            }),
        };
        let line = |direction: LayoutDirection| {
            layout_in(&node, Proposal::unspecified(), direction)
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::TextLine { origin, content, .. } => {
                        Some((origin.x, content.chars().count() as Px * 8.0))
                    }
                    _ => None,
                })
                .expect("the line paints")
        };
        let (x, width) = line(LayoutDirection::LeftToRight);
        assert_eq!(x, 0.0);
        assert!(width <= 100.0 && width > 80.0, "cut to the box: {width}");
        let (x, mirrored) = line(LayoutDirection::RightToLeft);
        assert_eq!(mirrored, width, "the same cut");
        assert_eq!(x + width, 100.0, "its end on the right edge");
    }

    /// A gradient's anchors are named from the leading side: flipped,
    /// a leading-to-trailing ramp runs the other way, and a spot in a
    /// pane's leading corner moves to the right one.
    #[test]
    fn a_gradient_anchored_leading_flips_with_the_scene() {
        let ramp = Gradient::Linear {
            start: UnitPoint::LEADING,
            end: UnitPoint::TRAILING,
            from: Color::WHITE,
            to: Color::BLACK,
            stops: crate::layout::Stops::NONE,
        };
        let Gradient::Linear { start, end, .. } = ramp.flipped() else { panic!("a ramp stays a ramp") };
        assert_eq!((start, end), (UnitPoint::TRAILING, UnitPoint::LEADING));
        let wash = Gradient::radial(Color::WHITE, Color::BLACK);
        let Gradient::Radial { center, .. } = wash.flipped() else { panic!("a wash stays a wash") };
        assert_eq!(center, UnitPoint::CENTER, "the centre is its own mirror");
        let glass = Glass::regular().spot(UnitPoint::TOP_LEADING, 0.5, 0.3).flipped();
        assert_eq!(glass.spot.map(|(center, ..)| center), Some(UnitPoint::TOP_TRAILING));
    }

    /// A drop's fraction is physical, and its leading fraction counts from
    /// the edge the target's content starts at.
    #[test]
    fn a_drop_names_its_leading_fraction() {
        let point = |direction: LayoutDirection| DropPoint {
            local: Point { x: 20.0, y: 5.0 },
            size: Size { width: 100.0, height: 10.0 },
            direction,
        };
        assert_eq!(point(LayoutDirection::LeftToRight).fraction(), (0.2, 0.5));
        assert_eq!(point(LayoutDirection::LeftToRight).leading_fraction(), (0.2, 0.5));
        assert_eq!(point(LayoutDirection::RightToLeft).fraction(), (0.2, 0.5), "the hand is where it is");
        assert_eq!(point(LayoutDirection::RightToLeft).leading_fraction(), (0.8, 0.5), "and far from the start");
    }

    /// A highlighted segment of a right-to-left line sits where its
    /// glyphs are drawn: as far from the right as the text through its
    /// end measures.
    #[test]
    fn a_highlight_segment_sits_where_its_glyphs_are_in_a_right_to_left_line() {
        // four Hebrew letters, two bytes each, 8 px each: a run of 32,
        // the second letter lit
        let node = LayoutNode::Text {
            content: crate::bind::TextSource::from("שלום"),
            highlights: Some(Rc::new(TextMarks::of_inks([InkSpan { start: 2, end: 4, color: Color::WHITE }]))),
            truncation: None,
            hints: ElementHints::default(),
            action: None,
        };
        let segments: Vec<((usize, usize), Px)> = layout(&node, Proposal::unspecified())
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine { origin, range, .. } => Some((*range, origin.x)),
                _ => None,
            })
            .collect();
        assert_eq!(
            segments,
            [((0, 2), 24.0), ((2, 4), 16.0), ((4, 8), 0.0)],
            "the first letter at the right, the last at the left"
        );
    }

    /// The contract on the other side: left to right is what it always
    /// was, down to the last command.
    #[test]
    fn a_left_to_right_scene_is_the_one_it_always_was() {
        let scene = stack(
            Axis::Vertical,
            CrossAlign::Start,
            vec![
                stack(Axis::Horizontal, CrossAlign::Center, vec![boundary("a", text(2)), boundary("b", text(3))]),
                LayoutNode::Padding {
                    edges: Edges { top: 1.0, trailing: 3.0, bottom: 1.0, leading: 7.0 },
                    child: Box::new(boundary("c", text(4))),
                },
            ],
        );
        let proposal = Proposal { width: Some(100.0), height: Some(100.0) };
        let plain = layout(&scene, proposal);
        let spelled = layout_in(&scene, proposal, LayoutDirection::LeftToRight);
        assert_eq!(plain.display.as_slice(), spelled.display.as_slice());
        assert_eq!(plain.hits, spelled.hits);
        for path in ["a", "b", "c"] {
            assert_eq!(frame_of(&plain, path), frame_of(&spelled, path));
        }
    }

    /// The starts a list whose rows measure themselves keeps are the ones
    /// a fresh sum would give, through every way they go stale: a row
    /// measured at another height, the estimate moved, the head dropped, a
    /// list started over, a count grown or cut. And the starts a layout
    /// was handed stay what it was handed, whatever the cache does next.
    #[test]
    fn kept_row_starts_are_the_ones_a_fresh_sum_gives() {
        let fresh = |cache: &RowCache, count: usize| -> Vec<Px> {
            let mut starts = vec![0.0];
            for index in 0..count {
                let top = *starts.last().expect("row zero starts at zero");
                starts.push(top + cache.height(index));
            }
            starts
        };
        // a seeded walk, the same every run
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        let mut roll = |bound: usize| -> usize {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % bound as u64) as usize
        };
        let cache = RowCache::new("transcript".to_string());
        cache.set_estimate(30.0);
        cache.rebase(0);
        let mut count = 200;
        let mut first = 0;
        for step in 0..4000 {
            let handed = cache.offsets(count);
            let read: Vec<Px> = handed.as_ref().clone();
            match roll(12) {
                0..=5 => {
                    let _ = cache.record(roll(count), (10 * (1 + roll(6))) as Px);
                }
                6 => cache.set_estimate((20 + 10 * roll(3)) as Px),
                7 => {
                    first += roll(5);
                    cache.rebase(first);
                }
                8 => {
                    first = first.saturating_sub(roll(3));
                    cache.rebase(first);
                }
                9 => count = 150 + roll(100),
                // a layout that measured nothing new
                _ => {}
            }
            assert_eq!(*cache.offsets(count), fresh(&cache, count), "step {step}");
            assert_eq!(*handed, read, "step {step}: the starts handed out moved");
        }
        // and a settled list sums nothing to hand them out again
        let _ = crate::stats::take();
        let settled = cache.offsets(count);
        assert!(Rc::ptr_eq(&settled, &cache.offsets(count)), "the same starts, not a copy");
        assert_eq!(crate::stats::take().rows_summed, 0);
    }

    #[test]
    fn vstack_distributes_the_remainder_to_the_spacer() {
        let root = LayoutNode::Stack {
            axis: Axis::Vertical,
            spacing: 0.0,
            align: CrossAlign::Start,
            children: vec![
                boundary("top", text(10)),
                boundary("gap", LayoutNode::Spacer),
                boundary("bottom", text(5)),
            ],
            hints: ElementHints::default(),
            action: None,
        };
        let result = layout(&root, Proposal { width: Some(200.0), height: Some(100.0) });

        assert_eq!(result.size.height, 100.0);
        assert_eq!(result.frames.get("top").unwrap().origin.y, 0.0);
        assert_eq!(result.frames.get("gap").unwrap().size.height, 68.0);
        assert_eq!(result.frames.get("bottom").unwrap().origin.y, 84.0);
    }

    /// A box shorter than the rail it holds: ten rigid icons make the row
    /// 280 tall while the box offers 174. The row answers 280, which is
    /// honest — it cannot shrink an icon. What it must NOT do is leave the
    /// body at the 174 it was asked for and CENTRE it inside the 280 it
    /// became: the body walks away from the bar above it, the gap it opens
    /// belongs to nobody, and a squashed window reads as broken instead of
    /// as clipped. Whoever can take the row's own height is asked again.
    #[test]
    fn a_squashed_row_hands_its_own_height_to_whoever_can_fill_it() {
        let rail = boundary(
            "rail",
            LayoutNode::Frame {
                width: Some(48.0),
                height: Some(280.0),
                align: CrossAlign::Center,
                vertical: CrossAlign::Center,
                child: Box::new(LayoutNode::Spacer),
            },
        );
        // the body is a `Fill` — a bare spacer is flexible on the row's
        // MAIN axis only, so filling the cross thickness is a fill's job
        let row = LayoutNode::Stack {
            axis: Axis::Horizontal,
            spacing: 0.0,
            align: CrossAlign::Center,
            children: vec![rail, boundary("body", LayoutNode::Fill)],
            hints: ElementHints::default(),
            action: None,
        };
        let result = layout(&row, Proposal { width: Some(1280.0), height: Some(174.0) });

        assert_eq!(result.size.height, 280.0, "the row is as tall as the rail it cannot shrink");
        let body = result.frames.get("body").unwrap();
        assert_eq!(body.size.height, 280.0, "the body takes the row it is in");
        assert_eq!(body.origin.y, 0.0, "and starts where the row starts");
    }

    /// The same rule on the other axis, which is where it reads worst. A
    /// body too WIDE to shrink makes the frame wider than the window, and
    /// a title bar centred inside that frame walks to the right — away
    /// from the corner the window counts from, and away from the buttons
    /// the system draws there. The bar takes the frame's width instead
    /// and loses its right end to the window edge, which is what being
    /// clipped means.
    #[test]
    fn a_squashed_column_keeps_its_bar_on_the_edge_the_window_counts_from() {
        // the bar fills the frame's width with a `Fill`: a bare spacer is
        // flexible on the column's MAIN axis (vertical) only, and here the
        // bar has to take the CROSS extent the too-wide body forced
        let bar = boundary(
            "bar",
            LayoutNode::Frame {
                width: None,
                height: Some(40.0),
                align: CrossAlign::Center,
                vertical: CrossAlign::Center,
                child: Box::new(LayoutNode::Fill),
            },
        );
        let body = boundary(
            "body",
            LayoutNode::Frame {
                width: Some(948.0),
                height: None,
                align: CrossAlign::Center,
                vertical: CrossAlign::Center,
                child: Box::new(LayoutNode::Spacer),
            },
        );
        let column = LayoutNode::Stack {
            axis: Axis::Vertical,
            spacing: 0.0,
            align: CrossAlign::Center,
            children: vec![bar, body],
            hints: ElementHints::default(),
            action: None,
        };
        let result = layout(&column, Proposal { width: Some(500.0), height: Some(800.0) });

        assert_eq!(result.size.width, 948.0, "the frame is as wide as the body it cannot shrink");
        let bar = result.frames.get("bar").unwrap();
        assert_eq!(bar.origin.x, 0.0, "the bar stays on the leading edge");
        assert_eq!(bar.size.width, 948.0, "and takes the frame's own width");
    }

    /// A pile obeys the same rule, on both axes at once. The ambience
    /// under a frame taller than the window answered the window, because
    /// that is what it was asked; the frame could not shrink and answered
    /// more. Centring the wash inside the pile slides it off the corner it
    /// was painted for — it takes the box the layers ended up needing.
    #[test]
    fn a_layer_that_can_fill_the_pile_is_not_centred_in_it() {
        let pile = LayoutNode::Layered {
            modal: false,
            align: CrossAlign::Center,
            vertical: CrossAlign::Center,
            children: vec![
                boundary("wash", LayoutNode::Spacer),
                boundary(
                    "frame",
                    LayoutNode::Frame {
                        width: None,
                        height: Some(372.0),
                        align: CrossAlign::Center,
                        vertical: CrossAlign::Center,
                        child: Box::new(LayoutNode::Spacer),
                    },
                ),
            ],
        };
        let result = layout(&pile, Proposal { width: Some(1280.0), height: Some(240.0) });

        assert_eq!(result.size.height, 372.0, "the pile is as tall as the frame in it");
        let wash = result.frames.get("wash").unwrap();
        assert_eq!(wash.size.height, 372.0, "the wash takes the pile");
        assert_eq!(wash.origin.y, 0.0, "and starts where the pile starts");
    }

    #[test]
    fn the_waterfall_hands_a_capped_flexible_leftover_to_the_hungry() {
        // The workbench frame in miniature: a title bar and a footer are
        // flexible (a spacer lives in each) but bounded, the body is not.
        // One equal cut would hand every child 800/3 and lose what the
        // bars decline; the waterfall re-offers it to the body.
        let capped = |name: &str, cap: f64| {
            boundary(
                name,
                LayoutNode::MaxFrame {
                    max_width: f64::INFINITY,
                    max_height: cap,
                    align: CrossAlign::Start,
                    vertical: CrossAlign::Center,
                    child: Box::new(LayoutNode::Spacer),
                },
            )
        };
        let root = LayoutNode::Stack {
            axis: Axis::Vertical,
            spacing: 0.0,
            align: CrossAlign::Start,
            children: vec![
                capped("bar", 40.0),
                boundary("body", LayoutNode::Spacer),
                capped("foot", 26.0),
            ],
            hints: ElementHints::default(),
            action: None,
        };
        let result = layout(&root, Proposal { width: Some(1280.0), height: Some(800.0) });

        assert_eq!(result.size.height, 800.0);
        assert_eq!(result.frames.get("bar").unwrap().size.height, 40.0);
        assert_eq!(result.frames.get("body").unwrap().size.height, 734.0);
        assert_eq!(result.frames.get("foot").unwrap().origin.y, 774.0);
    }

    #[test]
    fn the_waterfall_settles_a_side_panel_against_a_hungry_editor() {
        // The other axis of the same screen: a 260-capped panel, a 1px
        // divider, an editor that wants the rest. Equal thirds would give
        // the editor 399; the waterfall gives it everything the panel and
        // the divider do not use.
        let root = LayoutNode::Stack {
            axis: Axis::Horizontal,
            spacing: 0.0,
            align: CrossAlign::Start,
            children: vec![
                boundary(
                    "panel",
                    LayoutNode::MaxFrame {
                        max_width: 260.0,
                        max_height: f64::INFINITY,
                        align: CrossAlign::Start,
                        vertical: CrossAlign::Center,
                        child: Box::new(LayoutNode::Spacer),
                    },
                ),
                boundary(
                    "line",
                    LayoutNode::Frame {
                        width: Some(1.0),
                        height: None,
                        align: CrossAlign::Center,
                        vertical: CrossAlign::Center,
                        child: Box::new(LayoutNode::Spacer),
                    },
                ),
                boundary("editor", LayoutNode::Spacer),
            ],
            hints: ElementHints::default(),
            action: None,
        };
        let result = layout(&root, Proposal { width: Some(1200.0), height: Some(700.0) });

        assert_eq!(result.frames.get("panel").unwrap().size.width, 260.0);
        assert_eq!(result.frames.get("line").unwrap().size.width, 1.0);
        assert_eq!(result.frames.get("editor").unwrap().size.width, 939.0);
        assert_eq!(result.frames.get("editor").unwrap().origin.x, 261.0);
    }

    /// The title bar of three regions: two fillers whose content does not
    /// shrink — the lights' reserve and a wide mark on the leading side,
    /// the controls on the trailing — and a rigid switcher between them.
    /// Equal fillers centre the switcher by construction; the question is
    /// the window narrower than twice the leading content.
    fn three_regions(width: Px) -> LayoutResult {
        let leaf = |width: Px| LayoutNode::Leaf { size: Size { width, height: 20.0 } };
        let row = |children: Vec<LayoutNode>| LayoutNode::Stack {
            axis: Axis::Horizontal,
            spacing: 0.0,
            align: CrossAlign::Center,
            children,
            hints: ElementHints::default(),
            action: None,
        };
        let bar = row(vec![
            boundary("lead", row(vec![leaf(300.0), LayoutNode::Spacer])),
            boundary("switcher", leaf(100.0)),
            boundary("trail", row(vec![LayoutNode::Spacer, leaf(150.0)])),
        ]);
        layout(&bar, Proposal { width: Some(width), height: Some(40.0) })
    }

    #[test]
    fn a_floor_over_its_share_borrows_from_the_filler_beside_it() {
        // wide: both halves hold their content, and the switcher sits in
        // the middle of the window
        let wide = three_regions(800.0);
        assert_eq!(wide.frames.get("lead").unwrap().size.width, 350.0);
        assert_eq!(wide.frames.get("switcher").unwrap().origin.x, 350.0);
        assert_eq!(wide.frames.get("trail").unwrap().size.width, 350.0);

        // narrow: an equal half would cut the leading content, so the
        // leading region keeps its content and the trailing one, which
        // only fills, pays for it — the row still ends at the window
        let narrow = three_regions(600.0);
        assert_eq!(narrow.frames.get("lead").unwrap().size.width, 300.0);
        assert_eq!(narrow.frames.get("switcher").unwrap().origin.x, 300.0);
        assert_eq!(narrow.frames.get("trail").unwrap().size.width, 200.0);
        assert_eq!(narrow.size.width, 600.0, "nothing is pushed past the window's edge");
    }

    #[test]
    fn two_floors_that_cannot_both_fit_overflow_at_their_content() {
        // nobody is left to borrow from: each region keeps what its
        // content needs, and the row answers more than it was offered
        let squeezed = three_regions(500.0);
        assert_eq!(squeezed.frames.get("lead").unwrap().size.width, 300.0);
        assert_eq!(squeezed.frames.get("trail").unwrap().size.width, 150.0);
        assert_eq!(squeezed.size.width, 550.0);
    }

    #[test]
    fn a_flex_frame_floor_takes_its_minimum_from_a_spacer() {
        // `frame_flex` is the same floor said with a number: a lane of
        // 300 beside a spacer in a row of 500 keeps its 300
        let root = LayoutNode::Stack {
            axis: Axis::Horizontal,
            spacing: 0.0,
            align: CrossAlign::Start,
            children: vec![
                boundary(
                    "lane",
                    LayoutNode::FlexFrame {
                        min_width: 300.0,
                        min_height: 0.0,
                        align: CrossAlign::Start,
                        vertical: CrossAlign::Center,
                        child: Box::new(LayoutNode::Spacer),
                    },
                ),
                boundary("rest", LayoutNode::Spacer),
            ],
            hints: ElementHints::default(),
            action: None,
        };
        let result = layout(&root, Proposal { width: Some(500.0), height: Some(100.0) });
        assert_eq!(result.frames.get("lane").unwrap().size.width, 300.0);
        assert_eq!(result.frames.get("rest").unwrap().size.width, 200.0);
        assert_eq!(result.size.width, 500.0);
    }

    /// Three chips in a flow — the model row of a solver rail.
    fn chips(widths: &[Px]) -> LayoutNode {
        LayoutNode::Flow {
            spacing: 6.0,
            line_spacing: 4.0,
            align: CrossAlign::Center,
            children: widths
                .iter()
                .enumerate()
                .map(|(index, width)| {
                    boundary(
                        &format!("chip{index}"),
                        LayoutNode::Leaf { size: Size { width: *width, height: 20.0 } },
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn a_flow_goes_down_a_line_when_the_next_chip_does_not_fit() {
        let result = layout(&chips(&[100.0, 80.0, 120.0]), Proposal { width: Some(250.0), height: None });
        let at = |name: &str| result.frames.get(name).unwrap().origin;
        assert_eq!(at("chip0"), Point { x: 0.0, y: 0.0 });
        assert_eq!(at("chip1"), Point { x: 106.0, y: 0.0 }, "the chips of a line stand spacing apart");
        assert_eq!(at("chip2"), Point { x: 0.0, y: 24.0 }, "and the next line the line spacing below");
        assert_eq!(result.size, Size { width: 186.0, height: 44.0 }, "the widest line, both lines tall");
    }

    #[test]
    fn a_flow_offered_nothing_is_one_line() {
        let result = layout(&chips(&[100.0, 80.0, 120.0]), Proposal { width: None, height: None });
        assert_eq!(result.size, Size { width: 312.0, height: 20.0 });
        assert_eq!(result.frames.get("chip2").unwrap().origin, Point { x: 192.0, y: 0.0 });
    }

    #[test]
    fn a_chip_wider_than_the_flow_takes_a_line_of_its_own() {
        let result = layout(&chips(&[40.0, 300.0, 40.0]), Proposal { width: Some(250.0), height: None });
        let at = |name: &str| result.frames.get(name).unwrap().origin;
        assert_eq!(at("chip0"), Point { x: 0.0, y: 0.0 });
        assert_eq!(at("chip1"), Point { x: 0.0, y: 24.0 }, "alone on its line");
        assert_eq!(at("chip2"), Point { x: 0.0, y: 48.0 }, "and nothing joins it there");
        assert_eq!(result.size.width, 300.0, "a chip that cannot shrink overflows by exactly itself");
    }

    #[test]
    fn a_flow_in_a_rail_wraps_at_the_rails_width() {
        // the solver's rail: 272 points, a heading above, the chips below
        let rail = LayoutNode::Frame {
            width: Some(272.0),
            height: None,
            align: CrossAlign::Start,
            vertical: CrossAlign::Center,
            child: Box::new(LayoutNode::Stack {
                axis: Axis::Vertical,
                spacing: 8.0,
                align: CrossAlign::Start,
                children: vec![
                    boundary("heading", LayoutNode::Leaf { size: Size { width: 90.0, height: 16.0 } }),
                    boundary("chips", chips(&[110.0, 130.0, 90.0])),
                    boundary("below", LayoutNode::Leaf { size: Size { width: 60.0, height: 16.0 } }),
                ],
                hints: ElementHints::default(),
                action: None,
            }),
        };
        let result = layout(&rail, Proposal { width: Some(800.0), height: Some(600.0) });
        let chips = result.frames.get("chips").unwrap();
        assert_eq!(chips.size.height, 44.0, "two lines inside the rail");
        assert_eq!(result.frames.get("chip2").unwrap().origin.y, chips.origin.y + 24.0);
        assert_eq!(result.frames.get("below").unwrap().origin.y, chips.origin.y + 44.0 + 8.0, "and the column makes room");
    }

    #[test]
    fn a_floor_borrows_after_the_ceilings_are_served() {
        // A lane floored at 320, a spacer, and a box capped at 100. The
        // cap is served first and whatever it leaves is the fillers'; the
        // floor then borrows only from what the fillers were handed —
        // never from the capped box, which already has what it wanted.
        let root = LayoutNode::Stack {
            axis: Axis::Horizontal,
            spacing: 0.0,
            align: CrossAlign::Start,
            children: vec![
                boundary(
                    "lane",
                    LayoutNode::FlexFrame {
                        min_width: 320.0,
                        min_height: 0.0,
                        align: CrossAlign::Start,
                        vertical: CrossAlign::Center,
                        child: Box::new(LayoutNode::Spacer),
                    },
                ),
                boundary("spacer", LayoutNode::Spacer),
                boundary(
                    "capped",
                    LayoutNode::MaxFrame {
                        max_width: 100.0,
                        max_height: f64::INFINITY,
                        align: CrossAlign::Start,
                        vertical: CrossAlign::Center,
                        child: Box::new(LayoutNode::Spacer),
                    },
                ),
            ],
            hints: ElementHints::default(),
            action: None,
        };
        let width_of = |result: &LayoutResult, name: &str| result.frames.get(name).unwrap().size.width;

        // room for everyone: the fillers split what the cap leaves
        let roomy = layout(&root, Proposal { width: Some(900.0), height: Some(100.0) });
        assert_eq!(width_of(&roomy, "capped"), 100.0);
        assert_eq!(width_of(&roomy, "lane"), 400.0);
        assert_eq!(width_of(&roomy, "spacer"), 400.0);

        // tight: the fillers' equal 200 is under the floor, so the lane
        // keeps its 320 and the spacer is what pays
        let tight = layout(&root, Proposal { width: Some(500.0), height: Some(100.0) });
        assert_eq!(width_of(&tight, "capped"), 100.0);
        assert_eq!(width_of(&tight, "lane"), 320.0);
        assert_eq!(width_of(&tight, "spacer"), 80.0);
        assert_eq!(tight.size.width, 500.0);
    }

    #[test]
    fn a_layer_is_invisible_to_flexibility() {
        // the same tree twice: as a Layered, a flexible child makes the
        // whole thing flexible; as an Overlay, the layer is not asked
        let rule = LayoutNode::Spacer;
        let chip = LayoutNode::Leaf { size: Size { width: 60.0, height: 20.0 } };
        let layered = LayoutNode::Layered {
            modal: false,
            align: CrossAlign::Center,
            vertical: CrossAlign::Center,
            children: vec![chip.clone(), rule.clone()],
        };
        assert!(
            layered.is_flexible(Axis::Horizontal, None),
            "a layered pile takes its children's flexibility"
        );
        let overlaid = LayoutNode::Overlay {
            at: UnitPoint::BOTTOM,
            behind: false,
            layer: Box::new(rule),
            child: Box::new(chip),
        };
        assert!(
            !overlaid.is_flexible(Axis::Horizontal, None),
            "an overlay answers for the BASE alone — the whole cure of the pain"
        );
    }

    #[test]
    fn a_spacer_is_flexible_only_along_its_stacks_main_axis() {
        // the cure of the title-bar pain: a bare spacer in a row pushes
        // sideways and never lets the row eat the leftover HEIGHT
        let row = |child: LayoutNode| LayoutNode::Stack {
            axis: Axis::Horizontal,
            spacing: 0.0,
            align: CrossAlign::Center,
            children: vec![
                LayoutNode::Leaf { size: Size { width: 40.0, height: 20.0 } },
                child,
            ],
            hints: ElementHints::default(),
            action: None,
        };
        let bare = row(LayoutNode::Spacer);
        assert!(bare.is_flexible(Axis::Horizontal, None), "the row spreads sideways");
        assert!(
            !bare.is_flexible(Axis::Vertical, None),
            "and never takes the leftover height — what page::push worked around"
        );
        // the same holds through a Frame that pins the other axis, the
        // way `spacer().frame_height(0.0)` used to have to
        let framed = row(LayoutNode::Frame {
            width: None,
            height: Some(0.0),
            align: CrossAlign::Center,
            vertical: CrossAlign::Center,
            child: Box::new(LayoutNode::Spacer),
        });
        assert!(!framed.is_flexible(Axis::Vertical, None));
        assert!(framed.is_flexible(Axis::Horizontal, None));
        // a column turns the axes over
        let column = LayoutNode::Stack {
            axis: Axis::Vertical,
            spacing: 0.0,
            align: CrossAlign::Center,
            children: vec![LayoutNode::Spacer],
            hints: ElementHints::default(),
            action: None,
        };
        assert!(column.is_flexible(Axis::Vertical, None));
        assert!(!column.is_flexible(Axis::Horizontal, None));
        // a spacer measured on its own — no stack in reach — keeps the
        // old bi-axial answer
        assert!(LayoutNode::Spacer.is_flexible(Axis::Horizontal, None));
        assert!(LayoutNode::Spacer.is_flexible(Axis::Vertical, None));
    }

    #[test]
    fn a_split_lays_exact_lanes_and_offers_a_grip() {
        let split = |at: f64| LayoutNode::Split {
            path: "seam".into(),
            axis: Axis::Horizontal,
            unit: SeamUnit::Points,
            at: at.into(),
            min_a: 100.0,
            min_b: 100.0,
            trailing: false,
            children: vec![
                boundary("a", LayoutNode::Spacer),
                LayoutNode::Frame {
                    width: Some(1.0),
                    height: None,
                    align: CrossAlign::Center,
                    vertical: CrossAlign::Center,
                    child: Box::new(LayoutNode::Spacer),
                },
                boundary("b", LayoutNode::Spacer),
            ],
        };
        let result = layout(&split(260.0), Proposal { width: Some(1200.0), height: Some(700.0) });

        assert_eq!(result.frames.get("a").unwrap().size.width, 260.0);
        assert_eq!(result.frames.get("b").unwrap().size.width, 939.0);
        assert_eq!(result.frames.get("b").unwrap().origin.x, 261.0);
        // the grip band rides the seam, wider than the hairline, and is
        // the TOPMOST hit there
        let (path, grip) = result.hits.last().expect("the seam registers a grip").clone();
        assert_eq!(path, "seam/#split");
        assert_eq!(grip.size.width, SPLIT_GRIP);
        assert!(grip.origin.x < 260.5 && 260.5 < grip.origin.x + grip.size.width);
        // the placement carries the drag's geometry
        assert_eq!(result.splits.len(), 1);
        assert_eq!(result.splits[0].min_b, 100.0);

        // the clamps hold at both ends
        let low = layout(&split(0.0), Proposal { width: Some(1200.0), height: Some(700.0) });
        assert_eq!(low.frames.get("a").unwrap().size.width, 100.0);
        let high = layout(&split(9999.0), Proposal { width: Some(1200.0), height: Some(700.0) });
        assert_eq!(high.frames.get("a").unwrap().size.width, 1099.0);
    }

    /// A seam that names the TRAILING lane pins that lane and feeds the
    /// leading one — the mirror, floors and all.
    ///
    /// This is what a dock on the right or along the bottom needs. Such a
    /// dock has to BE the trailing lane to sit on that side, and the
    /// trailing lane is otherwise the one that absorbs the window: without
    /// this the dock swells with the screen while the surface the user came
    /// for stays the size it was born.
    #[test]
    fn a_trailing_seam_pins_the_far_lane_and_feeds_the_near_one() {
        let split = |at: f64, width: f64| {
            layout(
                &LayoutNode::Split {
                    path: "seam".into(),
                    axis: Axis::Horizontal,
                    unit: SeamUnit::Points,
                    at: at.into(),
                    min_a: 320.0,
                    min_b: 180.0,
                    trailing: true,
                    children: vec![
                        boundary("a", LayoutNode::Spacer),
                        LayoutNode::Frame {
                            width: Some(1.0),
                            height: None,
                            align: CrossAlign::Center,
                            vertical: CrossAlign::Center,
                            child: Box::new(LayoutNode::Spacer),
                        },
                        boundary("b", LayoutNode::Spacer),
                    ],
                },
                Proposal { width: Some(width), height: Some(700.0) },
            )
        };

        // B is the seam's own number, and A takes the rest.
        let narrow = split(248.0, 1200.0);
        assert_eq!(narrow.frames.get("b").unwrap().size.width, 248.0);
        assert_eq!(narrow.frames.get("a").unwrap().size.width, 951.0);

        // Twice the window: the pinned lane does not move, and every point
        // gained goes to the lane that was never named.
        let wide = split(248.0, 2400.0);
        assert_eq!(wide.frames.get("b").unwrap().size.width, 248.0);
        assert_eq!(wide.frames.get("a").unwrap().size.width, 2151.0);

        // The floors keep naming the lanes: B cannot go under min_b, and
        // A cannot be squeezed under min_a however far the seam is pushed.
        let squeezed = split(0.0, 1200.0);
        assert_eq!(squeezed.frames.get("b").unwrap().size.width, 180.0);
        let greedy = split(9999.0, 1200.0);
        assert_eq!(greedy.frames.get("a").unwrap().size.width, 320.0);

        // …and the placement tells the drag which lane it is holding.
        assert!(narrow.splits[0].trailing);
    }

    /// When the room cannot hold both floors, which one breaks is a POLICY,
    /// and the two seams answer it in mirror.
    ///
    /// A window can always be dragged small enough that two floors do not
    /// fit. A plain seam keeps its own lane's floor, because there it names
    /// the leading lane. A trailing seam names the AUXILIARY side, so it is
    /// that side which gives — a workbench whose editor is crushed to hold a
    /// dock at its minimum has its priorities exactly inverted, and the only
    /// thing standing between those two behaviours is this choice.
    #[test]
    fn a_room_too_small_for_both_floors_breaks_the_named_one_only_when_it_leads() {
        let lanes = |trailing: bool, width: f64| {
            let result = layout(
                &LayoutNode::Split {
                    path: "seam".into(),
                    axis: Axis::Horizontal,
                    unit: SeamUnit::Points,
                    at: 248.0.into(),
                    min_a: 320.0,
                    min_b: 180.0,
                    trailing,
                    children: vec![
                        boundary("a", LayoutNode::Spacer),
                        LayoutNode::Frame {
                            width: Some(1.0),
                            height: None,
                            align: CrossAlign::Center,
                            vertical: CrossAlign::Center,
                            child: Box::new(LayoutNode::Spacer),
                        },
                        boundary("b", LayoutNode::Spacer),
                    ],
                },
                Proposal { width: Some(width), height: Some(700.0) },
            );
            (
                result.frames.get("a").unwrap().size.width,
                result.frames.get("b").unwrap().size.width,
            )
        };

        // Roomy. The trailing seam puts 248 on B, the lane it names, and A
        // takes the rest. The plain seam names A — whose floor here is 320,
        // ABOVE the seam's own number, so the floor wins: a seam is a
        // preference and a floor is a requirement.
        assert_eq!(lanes(false, 900.0), (320.0, 579.0));
        assert_eq!(lanes(true, 900.0), (651.0, 248.0));

        // 400 holds neither pair of floors (320 + 180 + 1 = 501).
        // The plain seam keeps A — the lane it names, and the leading one.
        assert_eq!(lanes(false, 400.0), (320.0, 79.0));
        // The trailing seam keeps A too — the lane it does NOT name, which is
        // the one the window exists to show. B yields all the way down.
        assert_eq!(lanes(true, 400.0), (320.0, 79.0));

        // …and past the point where even one floor fits, the yielding lane
        // reaches zero rather than pushing the other through its floor.
        assert_eq!(lanes(true, 300.0), (299.0, 0.0));
    }

    #[test]
    fn a_split_stacks_its_lanes_when_the_axis_says_so() {
        // the same seam, turned: a panel with a list on top and a
        // history below, and the grip drags up and down
        let split = LayoutNode::Split {
            path: "seam".into(),
            axis: Axis::Vertical,
            unit: SeamUnit::Points,
            at: 300.0.into(),
            min_a: 80.0,
            min_b: 80.0,
            trailing: false,
            children: vec![
                boundary("top", LayoutNode::Spacer),
                LayoutNode::Frame {
                    width: None,
                    height: Some(1.0),
                    align: CrossAlign::Center,
                    vertical: CrossAlign::Center,
                    child: Box::new(LayoutNode::Spacer),
                },
                boundary("bottom", LayoutNode::Spacer),
            ],
        };
        let result = layout(&split, Proposal { width: Some(400.0), height: Some(700.0) });

        assert_eq!(result.frames.get("top").unwrap().size.height, 300.0);
        assert_eq!(result.frames.get("bottom").unwrap().size.height, 399.0);
        assert_eq!(result.frames.get("bottom").unwrap().origin.y, 301.0);
        // both lanes take the full width — the seam only cuts one axis
        assert_eq!(result.frames.get("top").unwrap().size.width, 400.0);
        // the grip band rides the seam horizontally now
        let (path, grip) = result.hits.last().expect("the seam registers a grip").clone();
        assert_eq!(path, "seam/#split");
        assert_eq!(grip.size.height, SPLIT_GRIP);
        assert!(grip.origin.y < 300.5 && 300.5 < grip.origin.y + grip.size.height);
    }

    #[test]
    fn a_single_axis_frame_pins_one_axis_and_asks_the_other() {
        // `.frame(height: 22)` on a row: the height is EXACT — not a
        // ceiling — while the width still follows the proposal through.
        let root = LayoutNode::Frame {
            width: None,
            height: Some(22.0),
            align: CrossAlign::Center,
            vertical: CrossAlign::Center,
            child: Box::new(boundary("row", LayoutNode::Spacer)),
        };
        let result = layout(&root, Proposal { width: Some(300.0), height: Some(600.0) });

        assert_eq!(result.size.height, 22.0);
        assert_eq!(result.size.width, 300.0);
        assert_eq!(result.frames.get("row").unwrap().size.height, 22.0);
    }

    #[test]
    fn an_exact_frame_places_its_child_on_the_edge_it_was_given() {
        // A column of a grid, twice: two values of DIFFERENT widths in the
        // same 132pt lane. On the leading edge they start at the same x —
        // which is what a reading edge IS — and centred they start 24pt
        // apart, one per pair of characters they differ by.
        let lane = |path: &str, chars: usize, align: CrossAlign| LayoutNode::Frame {
            width: Some(132.0),
            height: Some(30.0),
            align,
            vertical: CrossAlign::Center,
            child: Box::new(boundary(path, text(chars))),
        };
        let read = |node: LayoutNode, path: &str| {
            layout(&node, Proposal::unspecified()).frames.get(path).unwrap().origin.x
        };

        assert_eq!(read(lane("short", 4, CrossAlign::Start), "short"), 0.0);
        assert_eq!(read(lane("long", 10, CrossAlign::Start), "long"), 0.0);

        assert_eq!(read(lane("short", 4, CrossAlign::Center), "short"), 50.0);
        assert_eq!(read(lane("long", 10, CrossAlign::Center), "long"), 26.0);

        // and the trailing edge is the number column: the last character
        // lands on the lane's right edge whatever the value measures
        let right = |chars: usize| {
            read(lane("n", chars, CrossAlign::End), "n") + chars as f64 * 8.0
        };
        assert_eq!(right(3), 132.0);
        assert_eq!(right(7), 132.0);
    }

    #[test]
    fn a_frame_still_centres_when_no_edge_is_named() {
        // The default is SwiftUI's, and the alignment is the only thing
        // the new form changes: same box, same answer, same centre.
        let root = LayoutNode::Frame {
            width: Some(100.0),
            height: Some(40.0),
            align: CrossAlign::Center,
            vertical: CrossAlign::Center,
            child: Box::new(boundary("inner", text(5))),
        };
        let result = layout(&root, Proposal::unspecified());

        assert_eq!(result.size, Size { width: 100.0, height: 40.0 });
        let inner = result.frames.get("inner").unwrap();
        assert_eq!(inner.origin, Point { x: 30.0, y: 12.0 });
    }

    #[test]
    fn a_frame_that_aligns_still_answers_the_exact_size() {
        // The difference from `MaxFrame`, which is why the alignment could
        // not simply be asked of it: a ceiling hands back what the content
        // does not use, and in a grid the returned slack is the next
        // column's misalignment. The exact box keeps it.
        let exact = LayoutNode::Frame {
            width: Some(132.0),
            height: Some(30.0),
            align: CrossAlign::Start,
            vertical: CrossAlign::Center,
            child: Box::new(text(4)),
        };
        let ceiling = LayoutNode::MaxFrame {
            max_width: 132.0,
            max_height: 30.0,
            align: CrossAlign::Start,
            vertical: CrossAlign::Center,
            child: Box::new(text(4)),
        };

        assert_eq!(layout(&exact, Proposal::unspecified()).size.width, 132.0);
        assert_eq!(layout(&ceiling, Proposal::unspecified()).size.width, 32.0);
    }

    #[test]
    fn scroll_region_never_propagates_the_content_minimum() {
        // The classic flexbox pain, dead by construction: header + scroll
        // of giant content in a 300 viewport — the header stays natural,
        // the region answers what was left and the content overflows ON
        // THE INSIDE. No min_h(0), no magic overflow.
        let root = LayoutNode::Stack {
            axis: Axis::Vertical,
            spacing: 0.0,
            align: CrossAlign::Start,
            children: vec![
                boundary("header", text(10)),
                boundary(
                    "region",
                    LayoutNode::Scroll {
                        commanded: None,
                        axes: crate::layout::ScrollAxes::Vertical,
                        fill: false,
                        indicators: crate::layout::ScrollIndicators::Visible,
                        path: None,
                        target: None,
                        child: Box::new(boundary("content", text(1000))),
                    },
                ),
            ],
            hints: ElementHints::default(),
            action: None,
        };
        let result = layout(&root, Proposal { width: Some(400.0), height: Some(300.0) });

        let header = result.frames.get("header").unwrap();
        let region = result.frames.get("region").unwrap();
        let content = result.frames.get("content").unwrap();

        assert_eq!(header.size.height, LINE_H);
        assert_eq!(region.size.height, 300.0 - LINE_H, "the region takes what was left");
        assert!(
            content.size.height > region.size.height,
            "the content overflows on the inside — that is what scrolls: {} > {}",
            content.size.height,
            region.size.height
        );
    }

    #[test]
    fn padding_shrinks_the_proposal_and_grows_the_answer() {
        let root = LayoutNode::Padding {
            edges: Edges::uniform(10.0),
            child: Box::new(boundary("inner", text(5))),
        };
        let result = layout(&root, Proposal::unspecified());

        assert_eq!(result.size, Size { width: 60.0, height: 36.0 });
        let inner = result.frames.get("inner").unwrap();
        assert_eq!(inner.origin, Point { x: 10.0, y: 10.0 });
    }

    #[test]
    fn frame_overrides_only_its_axes() {
        let root = LayoutNode::Frame {
            width: Some(100.0),
            height: None,
            align: CrossAlign::Center,
            vertical: CrossAlign::Center,
            child: Box::new(text(5)),
        };
        let result = layout(&root, Proposal::unspecified());
        assert_eq!(result.size, Size { width: 100.0, height: LINE_H });
    }

    #[test]
    fn a_gradient_resolves_against_the_box_it_paints() {
        // the declaration is proportional; what the rasterizers get is
        // px, resolved once, here
        let frame = Rect {
            origin: Point { x: 10.0, y: 20.0 },
            size: Size { width: 100.0, height: 40.0 },
        };
        let inner = Color::hex(0xFF0000);
        let outer = Color::hex(0x0000FF);
        match Gradient::radial(inner, outer).resolve(frame) {
            GradientPaint::Radial { center, start, end, .. } => {
                assert_eq!(center, Point { x: 60.0, y: 40.0 }, "the centre of the box");
                assert_eq!(start, 0.0);
                // the default reach is the farthest corner
                assert!((end - 50.0_f64.hypot(20.0)).abs() < 0.001, "reach {end}");
            }
            other => panic!("a radial gradient stays radial: {other:?}"),
        }
        // a corner centre reaches the OPPOSITE corner
        let corner = Gradient::radial(inner, outer).center(UnitPoint::TOP_LEADING);
        match corner.resolve(frame) {
            GradientPaint::Radial { center, end, .. } => {
                assert_eq!(center, frame.origin);
                assert!((end - 100.0_f64.hypot(40.0)).abs() < 0.001);
            }
            other => panic!("{other:?}"),
        }
        match Gradient::linear(inner, outer).resolve(frame) {
            GradientPaint::Linear { start, end, .. } => {
                assert_eq!(start, Point { x: 60.0, y: 20.0 });
                assert_eq!(end, Point { x: 60.0, y: 60.0 });
            }
            other => panic!("{other:?}"),
        }
    }

    /// Measures a node with the tests' default environment (PixelFont).
    fn measure_with_defaults(node: &LayoutNode, proposal: Proposal) -> Size {
        measure_fit_with_defaults(node, proposal).0
    }

    fn measure_fit_with_defaults(node: &LayoutNode, proposal: Proposal) -> (Size, Fit) {
        let engine = PixelFont;
        let images = RawImages::default();
        let cache = MeasureCache::default();
        let offsets = HashMap::default();
        let interaction = Interaction::default();
        let carets = HashMap::default();
        let env = LayoutEnv {
            text: &engine,
            images: &images,
            cache: &cache,
            scroll_offsets: &offsets,
            font: FontSpec::DEFAULT,
            line_height: None,
            line_limit: 0,
            text_align: None,
            direction: LayoutDirection::LeftToRight,
            flips: false,
            stamp: FrameStamp::idle(&interaction, &carets),
            animator: None,
            anim: None,
            live: None,
            overlay_bounds: None,
            dialog_frames: None,
            scale: 1.0,
            touch: false,
            accessibility: false,
        };
        node.measure(proposal, &env)
    }

    /// Full layout with a pointer stamped into the env — how tests drive
    /// hover/pressed now that frame state has left the tree.
    fn layout_with_pointer(
        root: &LayoutNode,
        proposal: Proposal,
        interaction: &Interaction,
    ) -> LayoutResult {
        let engine = PixelFont;
        let images = RawImages::default();
        let cache = MeasureCache::default();
        let offsets = HashMap::default();
        let carets = HashMap::default();
        layout_with(
            root,
            proposal,
            LayoutEnv {
                text: &engine,
                images: &images,
                cache: &cache,
                scroll_offsets: &offsets,
                font: FontSpec::DEFAULT,
                line_height: None,
                line_limit: 0,
                text_align: None,
                direction: LayoutDirection::LeftToRight,
                flips: false,
                stamp: FrameStamp::idle(interaction, &carets),
                animator: None,
                anim: None,
                live: None,
                overlay_bounds: None,
                dialog_frames: None,
                scale: 1.0,
                touch: false,
            accessibility: false,
            },
        )
    }

    #[test]
    fn max_frame_fills_when_infinite_and_caps_when_finite() {
        let fill = LayoutNode::MaxFrame {
            max_width: f64::INFINITY,
            max_height: 60.0,
            align: CrossAlign::Start,
            vertical: CrossAlign::Center,
            child: Box::new(text(5)),
        };
        let size =
            measure_with_defaults(&fill, Proposal { width: Some(300.0), height: Some(500.0) });
        assert_eq!(size, Size { width: 300.0, height: LINE_H });
    }

    #[test]
    fn a_flex_frame_fills_the_proposal_and_stands_at_its_floor_unproposed() {
        let lane = LayoutNode::FlexFrame {
            min_width: 150.0,
            min_height: 0.0,
            align: CrossAlign::Start,
            vertical: CrossAlign::Center,
            child: Box::new(text(5)),
        };
        let wide = measure_with_defaults(&lane, Proposal { width: Some(300.0), height: Some(50.0) });
        assert_eq!(wide.width, 300.0, "fills what is proposed");
        let narrow = measure_with_defaults(&lane, Proposal { width: Some(100.0), height: Some(50.0) });
        assert_eq!(narrow.width, 150.0, "never below the floor");
        let open = measure_with_defaults(&lane, Proposal { width: None, height: None });
        assert_eq!(open.width, 150.0, "unproposed, it IS the floor — not its content");
        assert_eq!(open.height, LINE_H, "a zero floor hugs the content on that axis");
    }

    #[test]
    fn a_filling_region_lays_its_content_out_at_the_region() {
        let engine = PixelFont;
        let images = RawImages::default();
        let cache = MeasureCache::default();
        let offsets = HashMap::default();
        let interaction = Interaction::default();
        let carets = HashMap::default();
        let env = || LayoutEnv {
            text: &engine,
            images: &images,
            cache: &cache,
            scroll_offsets: &offsets,
            font: FontSpec::DEFAULT,
            line_height: None,
            line_limit: 0,
            text_align: None,
            direction: LayoutDirection::LeftToRight,
            flips: false,
            stamp: FrameStamp::idle(&interaction, &carets),
            animator: None,
            anim: None,
            live: None,
            overlay_bounds: None,
            dialog_frames: None,
            scale: 1.0,
            touch: false,
            accessibility: false,
        };
        let region = |width: Px| LayoutNode::Scroll {
            commanded: None,
            axes: crate::layout::ScrollAxes::Horizontal,
            fill: true,
            indicators: crate::layout::ScrollIndicators::Visible,
            path: Some("table".to_string()),
            target: None,
            child: Box::new(LayoutNode::FlexFrame {
                min_width: 100.0,
                min_height: 0.0,
                align: CrossAlign::Start,
                vertical: CrossAlign::Center,
                child: Box::new(text(5)),
            }),
        }
        .measure(Proposal { width: Some(width), height: Some(50.0) }, &env());
        let (_, fit) = region(300.0);
        let Fit::ScrollContent(content, _) = fit else { panic!("a region's fit") };
        assert_eq!(content.width, 300.0, "the content was laid out AT the region, not merely placed under it");
        let (_, fit) = region(60.0);
        let Fit::ScrollContent(content, _) = fit else { panic!("a region's fit") };
        assert_eq!(content.width, 100.0, "narrower than the floor, the content keeps its floor and travels");
    }

    #[test]
    fn text_wraps_against_the_proposed_width() {
        let size =
            measure_with_defaults(&text(100), Proposal { width: Some(100.0), height: None });
        // 100 chars with no space in 100px: hard-break by whole CHAR —
        // 12 per line (96px ≤ 100) → 9 lines (real wrapping does not
        // split characters the way the old average math did)
        assert_eq!(size, Size { width: 100.0, height: 144.0 });
    }

    #[test]
    fn words_wrap_at_spaces_never_mid_word() {
        let node = LayoutNode::Text { content: crate::bind::TextSource::from("aa bb cc"), highlights: None, truncation: None, hints: ElementHints::default(), action: None };
        let result = layout(&node, Proposal { width: Some(40.0), height: None });

        // "aa bb" (40px) fits; "cc" goes down whole — never an orphan "c"
        assert_eq!(result.size.height, 2.0 * LINE_H);
        let lines: Vec<String> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine { content, range, .. } => Some(content[range.0..range.1].to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(lines, vec!["aa bb ".to_string(), "cc".to_string()]);
    }

    #[test]
    fn highlight_splits_the_line_into_colored_runs() {
        let hot = Color::hex(0xFF0000);
        let node = LayoutNode::Text {
            content: crate::bind::TextSource::from("abcdef"),
            highlights: Some(Rc::new(TextMarks::of_inks([InkSpan { start: 2, end: 4, color: hot }]))),
            truncation: None,
            hints: ElementHints::default(),
            action: None,
        };
        let result = layout(&node, Proposal::unspecified());

        let runs: Vec<(String, Color, Px)> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine { content, range, color, origin, .. } => {
                    Some((content[range.0..range.1].to_string(), *color, origin.x))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            runs,
            vec![
                ("ab".to_string(), Color::BLACK, 0.0),
                ("cd".to_string(), hot, 16.0),
                ("ef".to_string(), Color::BLACK, 32.0),
            ],
            "segments at the measured prefix positions"
        );
    }

    #[test]
    fn highlight_survives_the_word_wrap() {
        let hot = Color::hex(0xFF0000);
        // "aa bb cc" at 40px breaks into "aa bb " + "cc"; the ranges
        // cover the "bb" (line 1) and the "cc" (line 2)
        let node = LayoutNode::Text {
            content: crate::bind::TextSource::from("aa bb cc"),
            highlights: Some(Rc::new(TextMarks::of_inks([
                InkSpan { start: 3, end: 5, color: hot },
                InkSpan { start: 6, end: 8, color: hot },
            ]))),
            truncation: None,
            hints: ElementHints::default(),
            action: None,
        };
        let result = layout(&node, Proposal::exact(Size { width: 40.0, height: 100.0 }));

        let hot_runs: Vec<(String, Px, Px)> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine { content, range, color, origin, .. } if *color == hot => {
                    Some((content[range.0..range.1].to_string(), origin.x, origin.y))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            hot_runs,
            vec![
                ("bb".to_string(), 24.0, 0.0),
                ("cc".to_string(), 0.0, LINE_H),
            ],
            "each line crops the ranges that intersect it"
        );
    }

    #[test]
    fn truncation_places_the_ellipsis_where_asked() {
        let truncated = |mode: Truncation| {
            let node = LayoutNode::Text {
                content: crate::bind::TextSource::from("abcdefgh"),
                highlights: None,
                truncation: Some(mode),
                hints: ElementHints::default(),
                action: None,
            };
            let result = layout(&node, Proposal { width: Some(40.0), height: None });
            assert_eq!(result.size.height, LINE_H, "truncation never wraps a line");
            result
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::TextLine { content, range, .. } => Some(content[range.0..range.1].to_string()),
                    _ => None,
                })
                .unwrap()
        };
        // PixelFont: 8px per char, "…" too
        assert_eq!(truncated(Truncation::End), "abcd…");
        assert_eq!(truncated(Truncation::Start), "…efgh");
        assert_eq!(truncated(Truncation::Middle), "ab…gh");
    }

    #[test]
    fn a_word_longer_than_the_line_hard_breaks() {
        let node = LayoutNode::Text { content: crate::bind::TextSource::from("aaaaaaaaaa"), highlights: None, truncation: None, hints: ElementHints::default(), action: None };
        let result = layout(&node, Proposal { width: Some(40.0), height: None });

        // 10 chars of 8px in 40px: 5 per line
        assert_eq!(result.size.height, 2.0 * LINE_H);
        let lines: Vec<String> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine { content, range, .. } => Some(content[range.0..range.1].to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(lines, vec!["aaaaa".to_string(), "aaaaa".to_string()]);
    }

    fn styled(props: VisualProps, child: LayoutNode) -> LayoutNode {
        LayoutNode::Styled { props: Rc::new(props), child: Box::new(child), hints: ElementHints::default(), action: None }
    }

    fn rows(count: usize) -> LayoutNode {
        LayoutNode::Stack {
            axis: Axis::Vertical,
            spacing: 0.0,
            align: CrossAlign::Start,
            children: (0..count)
                .map(|index| boundary(&format!("row{index}"), text(4)))
                .collect(),
            hints: ElementHints::default(),
            action: None,
        }
    }

    fn host(path: &str) -> LayoutNode {
        LayoutNode::Host {
            path: path.into(),
            spec: crate::host::HostSpec::Webview {
                document: None,
                url: "https://example.test/".into(),
                scripts: Vec::new().into(),
                console: false,
                requests: false,
                full_motion: false,
            },
        }
    }

    /// A shell that owns its page pixels splices them in at the mark:
    /// the picture lands inside the clip open there, in the order of
    /// the marks whatever order it was given, and a mark past the end
    /// appends.
    #[test]
    fn host_pixels_land_at_their_marks_inside_the_clip_open_there() {
        let clip = Rect { origin: Point::ZERO, size: Size { width: 100.0, height: 100.0 } };
        let mut list = DisplayList::default();
        list.push(DrawCommand::PushClip { rect: clip, corner_radius: Corners::ZERO });
        // a host stood here (mark 1): nothing of its own is painted
        list.push(DrawCommand::PopClip);
        list.push(DrawCommand::PushClip { rect: clip, corner_radius: Corners::ZERO });
        // and another here (mark 3)
        list.push(DrawCommand::PopClip);
        let picture = |key: u64| ImageSource::Bytes { key, bytes: Rc::from(Vec::<u8>::new()) };
        let spliced = list.with_host_pixels(&[
            (9, clip, picture(3)),
            (3, clip, picture(2)),
            (1, clip, picture(1)),
        ]);
        let keys: Vec<Option<u64>> = spliced
            .iter()
            .map(|command| match command {
                DrawCommand::Image { source: ImageSource::Bytes { key, .. }, .. } => Some(*key),
                _ => None,
            })
            .collect();
        assert_eq!(keys, vec![None, Some(1), None, None, Some(2), None, Some(3)]);
        assert!(matches!(spliced.as_slice()[0], DrawCommand::PushClip { .. }));
        assert!(matches!(spliced.as_slice()[2], DrawCommand::PopClip));
    }

    /// A host under a modal layer sits below the floor: "which host is
    /// here" stops at the line, like every other walk back.
    #[test]
    fn a_host_under_a_modal_layer_sits_below_the_floor() {
        let pile = LayoutNode::Layered {
            modal: true,
            align: CrossAlign::Center,
            vertical: CrossAlign::Center,
            children: vec![
                host("page"),
                LayoutNode::Leaf { size: Size { width: 50.0, height: 50.0 } },
            ],
        };
        let result = layout(&pile, Proposal { width: Some(300.0), height: Some(200.0) });
        assert_eq!(result.hosts.len(), 1);
        let floor = result.modal_floor.expect("a modal pile draws its line");
        assert_eq!(floor.hosts, 1, "the page is below it");
    }

    /// The host is a hole the scene keeps, not a paint: the placement
    /// carries its box to the shell, and the display list stays empty
    /// — the platform view composites above whatever the scene painted
    /// around it.
    #[test]
    fn a_host_reports_its_box_and_paints_nothing() {
        let result =
            layout(&host("pane"), Proposal { width: Some(300.0), height: Some(200.0) });
        assert_eq!(result.hosts.len(), 1);
        let placed = &result.hosts[0];
        assert_eq!(placed.path, "pane");
        let full = Rect {
            origin: Point::ZERO,
            size: Size { width: 300.0, height: 200.0 },
        };
        assert_eq!(placed.frame, full);
        // no clip above: the window is the whole box, box-local
        assert_eq!(placed.visible, full);
        assert!(result.display.is_empty(), "a host paints nothing");
        // the box reports its rectangle — the app reads it to decide
        // what may cross the island and what repositions
        assert_eq!(result.frames.get("pane"), Some(full));
    }

    /// A host beside a rigid box takes the leftover, the way a filler
    /// does — a page has no natural size that could hold the lane.
    #[test]
    fn a_host_fills_the_leftover_beside_a_rigid_box() {
        let root = LayoutNode::Stack {
            axis: Axis::Horizontal,
            spacing: 0.0,
            align: CrossAlign::Start,
            children: vec![
                LayoutNode::Leaf { size: Size { width: 100.0, height: 50.0 } },
                host("pane"),
            ],
            hints: ElementHints::default(),
            action: None,
        };
        let result = layout(&root, Proposal { width: Some(300.0), height: Some(200.0) });
        let placed = &result.hosts[0];
        assert_eq!(placed.frame.origin.x, 100.0);
        assert_eq!(placed.frame.size.width, 200.0);
        assert_eq!(placed.frame.size.height, 200.0);
    }

    /// A host without identity mounts nothing — a decorative render
    /// has no address to key a platform view by. The box still holds
    /// its space.
    #[test]
    fn a_host_without_identity_mounts_nothing() {
        let result = layout(&host(""), Proposal { width: Some(10.0), height: Some(10.0) });
        assert!(result.hosts.is_empty());
    }

    /// A hugging region takes what its content needs, and no more.
    ///
    /// The plain rule — answer what you were offered — is what lets a region
    /// fill a panel, and it is why a card wrapping one in a cap is a card
    /// that is always exactly the cap. `.hugging()` is the other rule, and
    /// both have to keep working.
    #[test]
    fn a_hugging_region_takes_what_its_content_needs_and_a_plain_one_takes_the_offer() {
        let engine = PixelFont;
        let images = RawImages::default();
        let cache = MeasureCache::default();
        let offsets = HashMap::default();
        let interaction = Interaction::default();
        let carets = HashMap::default();
        let env = || LayoutEnv {
            text: &engine,
            images: &images,
            cache: &cache,
            scroll_offsets: &offsets,
            font: FontSpec::DEFAULT,
            line_height: None,
            line_limit: 0,
            text_align: None,
            direction: LayoutDirection::LeftToRight,
            flips: false,
            stamp: FrameStamp::idle(&interaction, &carets),
            animator: None,
            anim: None,
            live: None,
            overlay_bounds: None,
            dialog_frames: None,
            scale: 1.0,
            touch: false,
            accessibility: false,
        };
        let region = || LayoutNode::Scroll {
            commanded: None,
            axes: crate::layout::ScrollAxes::Vertical,
            fill: false,
            indicators: crate::layout::ScrollIndicators::Visible,
            path: Some("doc".to_string()),
            target: None,
            // 3 rows of 16 = 48, well under the 200 on offer.
            child: Box::new(rows(3)),
        };
        let offer = Proposal { width: Some(100.0), height: Some(200.0) };

        let (plain, _) = region().measure(offer, &env());
        assert_eq!(plain.height, 200.0, "a plain region fills what it was offered");

        let hugging = LayoutNode::Hug { axis: Axis::Vertical, child: Box::new(region()) };
        let (hugged, _) = hugging.measure(offer, &env());
        assert_eq!(hugged.height, 48.0, "a hugging one stops at its content");

        // …and past the offer it is the offer that wins, which is the cap.
        let tall = LayoutNode::Hug {
            axis: Axis::Vertical,
            child: Box::new(LayoutNode::Scroll {
                commanded: None,
                axes: crate::layout::ScrollAxes::Vertical,
                fill: false,
                indicators: crate::layout::ScrollIndicators::Visible,
                path: Some("doc".to_string()),
                target: None,
                child: Box::new(rows(40)),
            }),
        };
        let (capped, fit) = tall.measure(offer, &env());
        assert_eq!(capped.height, 200.0);

        // …and the region still travels, because it is PLACED at the cap
        // while it measured its whole content.
        let mut out = Placement::default();
        tall.place(
            Rect { origin: Point { x: 0.0, y: 0.0 }, size: capped },
            &fit,
            &env(),
            &mut out,
        );
        assert_eq!(out.scrolls.len(), 1);
        assert_eq!(out.scrolls[0].frame.size.height, 200.0, "the viewport is the cap");
        assert_eq!(out.scrolls[0].content.height, 640.0, "…and the content is the document");
    }

    #[test]
    fn scroll_offset_moves_content_under_the_clip() {
        let engine = PixelFont;
        let images = RawImages::default();
        let cache = MeasureCache::default();
        let mut offsets = HashMap::default();
        offsets.insert("list".to_string(), Point { x: 0.0, y: 40.0 });
        let interaction = Interaction::default();
        let carets = HashMap::default();
        let env = LayoutEnv {
            text: &engine,
            images: &images,
            cache: &cache,
            scroll_offsets: &offsets,
            font: FontSpec::DEFAULT,
            line_height: None,
            line_limit: 0,
            text_align: None,
            direction: LayoutDirection::LeftToRight,
            flips: false,
            stamp: FrameStamp::idle(&interaction, &carets),
            animator: None,
            anim: None,
            live: None,
            overlay_bounds: None,
            dialog_frames: None,
            scale: 1.0,
            touch: false,
            accessibility: false,
        };

        let root = LayoutNode::Scroll {
            commanded: None,
            axes: crate::layout::ScrollAxes::Vertical,
            fill: false,
            indicators: crate::layout::ScrollIndicators::Visible,
            path: Some("list".to_string()),
            target: None,
            child: Box::new(rows(10)),
        };
        let result = layout_with(
            &root,
            Proposal::exact(Size { width: 100.0, height: 100.0 }),
            env,
        );

        assert_eq!(result.scrolls.len(), 1);
        assert_eq!(result.scrolls[0].content.height, 160.0, "the real content stays in the region");
        assert_eq!(
            result.frames.get("row0").unwrap().origin.y,
            -40.0,
            "offset 40 pushes row 0 up above the viewport"
        );
        assert!(
            result.display.iter().any(|command| matches!(
                command,
                DrawCommand::PushClip { rect, .. } if rect.size.height == 100.0
            )),
            "the region clips at its own frame"
        );
    }

    #[test]
    fn hits_outside_the_viewport_do_not_exist() {
        let interactive = |path: &str| LayoutNode::Interactive {
            path: Rc::from(path),
            child: Box::new(text(4)),
        };
        let root = LayoutNode::Scroll {
            commanded: None,
            axes: crate::layout::ScrollAxes::Vertical,
            fill: false,
            indicators: crate::layout::ScrollIndicators::Visible,
            path: Some("list".to_string()),
            target: None,
            child: Box::new(LayoutNode::Stack {
                axis: Axis::Vertical,
                spacing: 0.0,
                align: CrossAlign::Start,
                children: vec![
                    interactive("inside"),  // y [0, 16)
                    interactive("half"),    // y [16, 32) — the viewport cuts at 24
                    interactive("outside"), // y [32, 48) — invisible
                ],
                hints: ElementHints::default(),
                action: None,
            }),
        };
        let result = layout(&root, Proposal::exact(Size { width: 100.0, height: 24.0 }));

        assert!(result.hits.iter().any(|(path, _)| path == "inside"));
        let half = result
            .hits
            .iter()
            .find(|(path, _)| path == "half")
            .map(|(_, rect)| *rect)
            .expect("the half-visible one exists");
        assert_eq!(half.size.height, 8.0, "the hit is only the visible part");
        assert!(
            !result.hits.iter().any(|(path, _)| path == "outside"),
            "outside the viewport the hit does NOT exist"
        );
    }

    #[test]
    fn scrollbar_appears_only_with_overflow() {
        let scroll = |count: usize| LayoutNode::Scroll {
            commanded: None,
            axes: crate::layout::ScrollAxes::Vertical,
            fill: false,
            indicators: crate::layout::ScrollIndicators::Visible,
            path: Some("list".to_string()),
            target: None,
            child: Box::new(rows(count)),
        };
        let viewport = Proposal::exact(Size { width: 100.0, height: 100.0 });
        let thumb_of = |result: &LayoutResult| {
            result.display.iter().find_map(|command| match command {
                DrawCommand::FillRect { rect, color, .. } if *color == Color::SCROLLBAR => {
                    Some(*rect)
                }
                _ => None,
            })
        };

        let fits = layout(&scroll(2), viewport);
        assert!(thumb_of(&fits).is_none(), "short content never gets a bar");

        let over = layout(&scroll(10), viewport);
        let thumb = thumb_of(&over).expect("overflow gets a thumb");
        // track 88 (inset 6 on both sides), proportional 100/160
        assert_eq!(thumb.size.height, (100.0 / 160.0_f64 * 88.0).max(24.0));
        assert_eq!(thumb.size.width, 4.0);
        assert_eq!(thumb.origin.x, 100.0 - 6.0 - 4.0);
    }

    #[test]
    fn styled_paints_background_behind_and_border_on_top() {
        let root = styled(
            VisualProps {
                background: Some(Color::hex(0x112233)),
                border: Some((Color::hex(0x445566), 2.0)),
                corner_radius: Some(Corners::all(4.0)),
                ..VisualProps::default()
            },
            text(3),
        );
        let result = layout(&root, Proposal::unspecified());

        let commands: Vec<_> = result.display.iter().collect();
        assert_eq!(commands.len(), 3, "background, text, border — in this order");
        assert!(matches!(
            commands[0],
            DrawCommand::FillRect { color, corner_radius, .. }
                if *color == Color::hex(0x112233) && *corner_radius == Corners::all(4.0)
        ));
        assert!(matches!(commands[1], DrawCommand::TextLine { .. }));
        assert!(matches!(
            commands[2],
            DrawCommand::StrokeRect { color, width, .. }
                if *color == Color::hex(0x445566) && *width == 2.0
        ));
    }

    #[test]
    fn nested_styles_do_not_duplicate_the_child_measure_tree() {
        let proposal = Proposal::exact(Size { width: 320.0, height: 240.0 });
        for child in [text(8), stack(Axis::Vertical, CrossAlign::Start, vec![text(3), text(7)])] {
            let (size, fit) = measure_fit_with_defaults(&child, proposal);
            let original = layout(&child, proposal);
            let mut wrapped = child;
            for _ in 0..16 {
                wrapped = styled(VisualProps::default(), wrapped);
                let (styled_size, styled_fit) = measure_fit_with_defaults(&wrapped, proposal);
                assert_eq!(styled_size, size);
                assert!(styled_fit.same_as(&fit),
                    "transparent styles must reuse the child's fit, not allocate another boxed tree");
                assert_eq!(layout(&wrapped, proposal).display.as_slice(), original.display.as_slice(),
                    "removing measure wrappers cannot change placement or pixels");
            }
        }
    }

    #[test]
    fn styled_never_changes_measurement() {
        // the LAW at node level: VisualProps is pure paint
        let plain = layout(&text(7), Proposal::unspecified());
        let dressed = layout(
            &styled(
                VisualProps {
                    background: Some(Color::BLACK),
                    border: Some((Color::WHITE, 3.0)),
                    corner_radius: Some(Corners::all(8.0)),
                    ..VisualProps::default()
                },
                text(7),
            ),
            Proposal::unspecified(),
        );
        assert_eq!(plain.size, dressed.size);
    }

    #[test]
    fn foreground_inherits_and_the_nearest_wins() {
        let outer = Color::hex(0x00AA00);
        let inner = Color::hex(0xAA0000);
        let root = styled(
            VisualProps { foreground: Some(outer), ..VisualProps::default() },
            LayoutNode::Stack {
                axis: Axis::Vertical,
                spacing: 0.0,
                align: CrossAlign::Start,
                children: vec![
                    text(3),
                    styled(
                        VisualProps { foreground: Some(inner), ..VisualProps::default() },
                        text(3),
                    ),
                ],
                hints: ElementHints::default(),
                action: None,
            },
        );
        let result = layout(&root, Proposal::unspecified());

        let colors: Vec<Color> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine { color, .. } => Some(*color),
                _ => None,
            })
            .collect();
        assert_eq!(colors, vec![outer, inner]);
    }

    #[test]
    fn hovered_swaps_paint_but_never_frames() {
        // hover lives in the ENV, never in the node: the SAME tree with
        // different stamps must give identical frames (the LAW, now by
        // type)
        let node = LayoutNode::Interactive {
            path: Rc::from("button"),
            child: Box::new(styled(
                VisualProps {
                    background: Some(Color::hex(0x111111)),
                    background_hovered: Some(Color::hex(0x222222)),
                    ..VisualProps::default()
                },
                boundary("label", text(4)),
            )),
        };
        let idle = Interaction::default();
        let hovering =
            Interaction { hovered: Some("button".to_string()), ..Interaction::default() };
        let cold = layout_with_pointer(&node, Proposal::unspecified(), &idle);
        let hot = layout_with_pointer(&node, Proposal::unspecified(), &hovering);

        assert_eq!(cold.size, hot.size);
        assert_eq!(
            cold.frames.get("label"),
            hot.frames.get("label"),
            "the LAW: hover never touches a frame"
        );
        let background = |result: &LayoutResult| {
            result
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::FillRect { color, .. } => Some(*color),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(background(&cold), Color::hex(0x111111));
        assert_eq!(background(&hot), Color::hex(0x222222));
    }

    /// A style that carries its action is the target an `Interactive`
    /// around it was: the same hit at the same frame, and the same paint
    /// idle, hovered and pressed.
    #[test]
    fn a_style_that_carries_its_action_is_the_target_around_it() {
        let props = VisualProps {
            background: Some(Color::hex(0x111111)),
            background_hovered: Some(Color::hex(0x222222)),
            background_pressed: Some(Color::hex(0x333333)),
            ..VisualProps::default()
        };
        let wrapped = LayoutNode::Interactive {
            path: Rc::from("button"),
            child: Box::new(styled(props, text(3))),
        };
        let carried = LayoutNode::Styled {
            props: Rc::new(props),
            child: Box::new(text(3)),
            hints: ElementHints::default(),
            action: Some(Rc::from("button")),
        };
        let states = [
            Interaction::default(),
            Interaction { hovered: Some("button".to_string()), ..Interaction::default() },
            Interaction {
                hovered: Some("button".to_string()),
                pressed: Some("button".to_string()),
                ..Interaction::default()
            },
        ];
        for state in &states {
            let a = layout_with_pointer(&wrapped, Proposal::unspecified(), state);
            let b = layout_with_pointer(&carried, Proposal::unspecified(), state);
            assert_eq!(a.hits, b.hits, "the same target");
            assert_eq!(format!("{:?}", a.display), format!("{:?}", b.display), "the same paint");
        }
    }

    #[test]
    fn pressed_beats_hovered() {
        let root = LayoutNode::Interactive {
            path: Rc::from("button"),
            child: Box::new(styled(
                VisualProps {
                    background: Some(Color::hex(0x111111)),
                    background_hovered: Some(Color::hex(0x222222)),
                    background_pressed: Some(Color::hex(0x333333)),
                    ..VisualProps::default()
                },
                text(2),
            )),
        };
        let pressing = Interaction {
            hovered: Some("button".to_string()),
            pressed: Some("button".to_string()),
            ..Interaction::default()
        };
        let result = layout_with_pointer(&root, Proposal::unspecified(), &pressing);

        let background = result
            .display
            .iter()
            .find_map(|command| match command {
                DrawCommand::FillRect { color, .. } => Some(*color),
                _ => None,
            })
            .unwrap();
        assert_eq!(background, Color::hex(0x333333));
    }

    #[test]
    fn an_elliptical_ramp_reaches_both_radii() {
        let wash = Gradient::radial(Color::hex(0xFF0000), Color::hex(0x0000FF))
            .radius(392.0, 560.0)
            .aspect(260.0 / 560.0);
        let frame = Rect {
            origin: Point { x: 0.0, y: 0.0 },
            size: Size { width: 1120.0, height: 520.0 },
        };
        let paint = wash.resolve(frame);
        // the far color lands at BOTH ends of the ellipse: 560 across,
        // 260 down — and the 70% stop rides both axes
        let far = Color::hex(0x0000FF);
        assert_eq!(paint.at(Point { x: 560.0 + 560.0, y: 260.0 }), far);
        assert_eq!(paint.at(Point { x: 560.0, y: 260.0 + 260.0 }), far);
        let near = Color::hex(0xFF0000);
        assert_eq!(paint.at(Point { x: 560.0 + 391.0, y: 260.0 }), near, "inside the stop");
        assert_eq!(paint.at(Point { x: 560.0, y: 260.0 + 181.0 }), near, "70% of 260 is 182");
        // aspect 1 is the circle it always was
        let circle = Gradient::radial(near, far).radius(0.0, 100.0).resolve(frame);
        match circle {
            GradientPaint::Radial { aspect, .. } => assert_eq!(aspect, 1.0),
            other => panic!("a radial, not {other:?}"),
        }
    }

    const CHECK_PATH: &[crate::icon::Verb] = &[
        crate::icon::Verb::Move(4.0, 12.0),
        crate::icon::Verb::Line(10.0, 18.0),
        crate::icon::Verb::Line(20.0, 6.0),
    ];
    const CHECK_GLYPH: crate::icon::Glyph = crate::icon::Glyph {
        draws: &[crate::icon::Draw {
            paint: crate::icon::Paint::Stroke { width: 2.0 },
            path: CHECK_PATH, tint: None,
        }],
    };
    const CHECK: crate::icon::Symbol = crate::icon::Symbol::new("test.check", &CHECK_GLYPH);

    fn icon_node(resizable: bool) -> LayoutNode {
        LayoutNode::Icon { symbol: CHECK, resizable, forced: false, turn: 0.0 }
    }

    #[test]
    fn an_icon_measures_off_the_inherited_font() {
        // 13pt body × 1.25, rounded to the whole point: sixteen — the
        // number the house wrote by hand before the symbol existed
        assert_eq!(
            layout(&icon_node(false), Proposal::unspecified()).size,
            Size { width: 16.0, height: 16.0 }
        );
        // a font patch on the way down moves it, like a character
        let big = styled(
            VisualProps {
                font: FontPatch { size: Some(20.0), ..FontPatch::default() },
                ..VisualProps::default()
            },
            icon_node(false),
        );
        assert_eq!(
            layout(&big, Proposal::unspecified()).size,
            Size { width: 25.0, height: 25.0 }
        );
        // rigid: a proposal cannot squeeze a glyph
        let squeezed = layout(
            &icon_node(false),
            Proposal { width: Some(100.0), height: Some(100.0) },
        );
        assert_eq!(squeezed.size, Size { width: 16.0, height: 16.0 });
    }

    #[test]
    fn a_resizable_icon_answers_the_frame() {
        // the file-icon idiom: .resizable().frame(w, h) is an exact box
        let node = LayoutNode::Frame {
            width: Some(24.0),
            height: Some(24.0),
            align: CrossAlign::Center,
            vertical: CrossAlign::Center,
            child: Box::new(icon_node(true)),
        };
        assert_eq!(
            layout(&node, Proposal::unspecified()).size,
            Size { width: 24.0, height: 24.0 }
        );
    }

    #[test]
    fn an_icon_takes_the_inherited_ink_in_its_key() {
        let ink = Color::hex(0x336699);
        let root = styled(
            VisualProps { foreground: Some(ink), ..VisualProps::default() },
            icon_node(false),
        );
        let result = layout(&root, Proposal::unspecified());
        let sources: Vec<ImageSource> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::Image { source, .. } => Some(source.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(sources.len(), 1);
        // the tint rides the identity — the damage diff sees an ink
        // flip without ever looking at pixels
        assert_eq!(sources[0].key(), ImageSource::symbol(CHECK, ink).key());
        assert_ne!(sources[0].key(), ImageSource::symbol(CHECK, Color::hex(0x000000)).key());
    }

    /// `.monochrome()` carries the FORCED reading down to the paint:
    /// the same inherited ink, the other identity.
    #[test]
    fn a_monochrome_icon_asks_for_the_forced_reading() {
        let ink = Color::hex(0x8957E5);
        let root = styled(
            VisualProps { foreground: Some(ink), ..VisualProps::default() },
            LayoutNode::Icon { symbol: CHECK, resizable: false, forced: true, turn: 0.0 },
        );
        let result = layout(&root, Proposal::unspecified());
        let source = result
            .display
            .iter()
            .find_map(|command| match command {
                DrawCommand::Image { source, .. } => Some(source.clone()),
                _ => None,
            })
            .expect("the glyph paints");
        assert_eq!(source.key(), ImageSource::symbol_forced(CHECK, ink).key());
        assert_ne!(source.key(), ImageSource::symbol(CHECK, ink).key());
    }

    #[test]
    fn an_icon_paints_the_largest_centred_square() {
        let node = LayoutNode::Frame {
            width: Some(40.0),
            height: Some(20.0),
            align: CrossAlign::Center,
            vertical: CrossAlign::Center,
            child: Box::new(icon_node(true)),
        };
        let result = layout(&node, Proposal::unspecified());
        let rect = result
            .display
            .iter()
            .find_map(|command| match command {
                DrawCommand::Image { rect, .. } => Some(*rect),
                _ => None,
            })
            .expect("the glyph paints");
        // the browser's centred meet, in our own paint
        assert_eq!(
            rect,
            Rect {
                origin: Point { x: 10.0, y: 0.0 },
                size: Size { width: 20.0, height: 20.0 }
            }
        );
    }

    #[test]
    fn clipped_reads_the_radius_already_on_the_box() {
        // .corner_radius + .clipped fuse into ONE node — the cut takes
        // the radius without being handed it, in either order
        let dressed = styled(
            VisualProps { clip: true, corner_radius: Some(Corners::all(6.0)), ..VisualProps::default() },
            text(3),
        );
        let result = layout(&dressed, Proposal::unspecified());
        let cut = result
            .display
            .iter()
            .find_map(|command| match command {
                DrawCommand::PushClip { rect, corner_radius } => Some((*rect, *corner_radius)),
                _ => None,
            })
            .expect("the cut is pushed");
        assert_eq!(cut.1, Corners::all(6.0));
        let pops = result
            .display
            .iter()
            .filter(|command| matches!(command, DrawCommand::PopClip))
            .count();
        assert_eq!(pops, 1, "balanced by construction");
        // without a radius: the plain rect cut of always
        let plain = styled(VisualProps { clip: true, ..VisualProps::default() }, text(3));
        let result = layout(&plain, Proposal::unspecified());
        assert!(result.display.iter().any(|command| matches!(
            command,
            DrawCommand::PushClip { corner_radius, .. } if corner_radius.is_zero()
        )));
    }

    /// The pain the front came to kill, end to end: a bordered rounded
    /// island whose child paints its own background — the child's
    /// corner dies at the curve, the border paints OVER the cut child.
    #[cfg(feature = "canvas")]
    #[test]
    fn a_box_finally_holds_its_children() {
        let island = styled(
            VisualProps {
                background: Some(Color::hex(0xF0F0F0)),
                border: Some((Color::BLACK, 1.0)),
                corner_radius: Some(Corners::all(6.0)),
                clip: true,
                ..VisualProps::default()
            },
            styled(
                VisualProps { background: Some(Color::hex(0xAA2211)), ..VisualProps::default() },
                text(3),
            ),
        );
        let result = layout(&island, Proposal { width: Some(40.0), height: Some(24.0) });
        // paint order: island fill, PUSH, child fill, POP, border
        let kinds: Vec<&str> = result
            .display
            .iter()
            .map(|command| match command {
                DrawCommand::FillRect { .. } => "fill",
                DrawCommand::PushClip { .. } => "push",
                DrawCommand::PopClip => "pop",
                DrawCommand::StrokeRect { .. } => "stroke",
                _ => "other",
            })
            .filter(|kind| *kind != "other")
            .collect();
        assert_eq!(kinds, vec!["fill", "push", "fill", "pop", "stroke"]);
        // and the pixels agree: the child corner is CUT, the island
        // border survives on top
        let bitmap = crate::raster::rasterize(&result.display, 40, 24, Color::WHITE);
        let white = 0xFFFF_FFFF_u32;
        assert_eq!(bitmap.pixel(0, 0), Some(white), "the notch stays canvas");
        let child = 0xAA22_11FF_u32;
        assert_eq!(bitmap.pixel(20, 12), Some(child), "the child body paints");
    }
}
