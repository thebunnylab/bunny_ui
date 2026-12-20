//! The escape hatch: a box the app paints itself.
//!
//! Every other view in the framework is semantic — the scene says what a
//! thing IS and each target lowers it. Some content has no UI vocabulary
//! at all: a code editor, a terminal grid, a waveform, a chart. Those get
//! a box of their own:
//!
//! ```ignore
//! // just paint (the Canvas of SwiftUI)
//! canvas(|ctx, p| p.fill(Rect { origin: Point::ZERO, size: ctx.size() }, ink))
//!
//! // the full element: it measures, paints and (later) listens
//! custom(CodeSurface { document, state })
//! ```
//!
//! The app paints with the SAME vocabulary the built-ins emit — rects,
//! text lines, images, ramps, glyphs, paths and clips — so nothing
//! forks: the desktop rasterizes it on the GPU, the web canvas mode
//! rasterizes it on the CPU, the web element mode turns the box into a
//! canvas island, and the damage diff keeps working because the
//! commands compare by value.
//!
//! **When NOT to use it.** The hatch is for content outside the
//! vocabulary, never a shortcut around a missing modifier. A rounded
//! background, a hover state or a gradient belongs in the framework —
//! ask for it and the built-ins grow. What you paint here is invisible
//! to the element lowering (it becomes pixels), so a screen that could
//! have been views loses the browser's text selection, its accessibility
//! and its zero-patch hover.

/// A context menu anchored at its logical position.
type ContextMenu = (Point, Rc<[crate::views::MenuItem]>);
#[cfg(test)]
type PaintObservation = Rc<std::cell::Cell<Option<(Rect, FontSpec, Color)>>>;
#[cfg(test)]
type KeyObservation = Rc<std::cell::RefCell<Vec<(crate::action::Key, Option<char>)>>>;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use motor::state::{Context, LayoutDirection};
use motor::view::RenderNode;

use crate::image_engine::ImageSource;
use crate::layout::{
    Color, Corners, DisplayList, DrawCommand, ImagePlacement, LayoutNode, Point, Proposal, Px,
    Rect, Size,
};
use crate::text_engine::{FontSpec, LineMetrics, MeasureCache, TextEngine};
use crate::view::{NodeList, Single, View};

#[cfg(test)]
#[path = "custom_geometry_tests.rs"]
mod geometry_tests;

/// What the app implements to own a box.
///
/// Only [`paint`] is required: the default measure fills the proposal
/// (the box behaves like a `Rectangle`) and the default name is what the
/// printed tree shows.
///
/// The element is a SNAPSHOT of what the body captured when it rendered.
/// A retained subtree keeps painting from the element it was built with
/// — the same contract the retained click actions have: state changes,
/// the body runs again, a new element arrives.
///
/// [`paint`]: CustomElement::paint
pub trait CustomElement: 'static {
    /// Paints the box, in LOCAL coordinates: the origin is the box's own
    /// top-left corner. Everything outside the box is clipped away by
    /// construction — and `ctx.visible` says which part of it the clip
    /// stack lets through, so a long document paints one screen.
    fn paint(&self, ctx: &PaintCtx, painter: &mut Painter);

    /// The box's OVERLAY: what it paints over its own picture and moves
    /// on its own — a caret, a blinking mark. Painted in LOCAL
    /// coordinates like `paint`, and answered with the rect it covers
    /// (local too), or `None` for a box with none. A shell that can show
    /// the overlay on a layer of its own places it as an island: its
    /// commands are carved out of the scene and presented above it, and a
    /// write that reaches only what the overlay read repaints the layer —
    /// the window behind it never redraws. Then `ctx.overlay_layered` is
    /// true in `paint`, which leaves the overlay out, since the layer
    /// shows it. Where no layer can, the box paints as it always did.
    fn paint_overlay(&self, _ctx: &PaintCtx, _painter: &mut Painter) -> Option<Rect> {
        None
    }

    /// The answer to the parent's proposal. The default takes what was
    /// proposed (and zero on an axis the parent left open).
    ///
    /// An axis the parent left OPEN is a question: *how much do you
    /// hold?* Inside a scroll region, both are the same question — and
    /// a box that answers the extent of its CONTENT gets the whole
    /// region for free: the thumb (draggable), the wheel, the travel,
    /// the clamps, and [`CustomElement::reveal`]. It never has to paint
    /// more than a screen, because `ctx.visible` says which screen; on
    /// the element lowering the island is that screen too, never the
    /// content.
    ///
    /// ```ignore
    /// fn measure(&self, proposal: Proposal, metrics: &Metrics) -> Size {
    ///     Size {
    ///         width: proposal.width.unwrap_or(0.0),
    ///         // the document, not the window
    ///         height: self.lines as f64 * metrics.line_height(),
    ///     }
    /// }
    /// ```
    fn measure(&self, proposal: Proposal, metrics: &Metrics) -> Size {
        let _ = metrics;
        Size {
            width: proposal.width.unwrap_or(0.0),
            height: proposal.height.unwrap_or(0.0),
        }
    }

    /// Does [`CustomElement::measure`] depend only on what it is given —
    /// the proposal and the metrics? The layout keeps the measure of a
    /// boundary from one frame to the next, and a box whose answer can
    /// move on its own (a document that grew, a measure that reads or
    /// writes a state) stands in the way: nothing above it is kept.
    ///
    /// The default is `false`, which is always correct. Answer `true` for
    /// a box that takes what it is proposed, or sizes itself from the
    /// text metrics alone — and the boundaries above it stop being
    /// measured on every frame.
    fn stable_measure(&self) -> bool {
        false
    }

    /// One event, in LOCAL coordinates. The default ignores everything:
    /// a box that only paints answers nothing, and what it ignores goes
    /// back to the scene (an ignored wheel scrolls the region around
    /// it).
    ///
    /// A press on the box takes the POINTER until the release: the
    /// moves keep arriving even when the pointer leaves the frame,
    /// which is what dragging a selection needs.
    fn event(&self, event: &ElementEvent, ctx: &EventCtx) -> Response {
        let _ = (event, ctx);
        Response::ignored()
    }

    /// Optional bounded-range semantics, read only when native accessibility is
    /// enabled. The retained placement supplies identity, clipping and label.
    /// A range that declines keyboard focus is exposed as disabled.
    fn accessibility_range(&self) -> Option<crate::accessibility::RangeValue> {
        None
    }

    /// The role a box with [`CustomElement::accessibility_range`] has for
    /// assistive technology: a slider, unless the box says it is another
    /// bounded numeric control.
    fn accessibility_role(&self) -> crate::accessibility::Role {
        crate::accessibility::Role::Slider
    }

    /// Applies a supported numeric action to the same binding used by input.
    /// The runtime checks exposure and enabled state before calling this hook;
    /// the element must still validate the requested value against its domain.
    ///
    /// # Errors
    /// Returns unsupported by default, or a validation error from the control.
    fn accessibility_action(
        &self,
        action: &crate::accessibility::Action,
    ) -> Result<(), crate::accessibility::ActionError> {
        let _ = action;
        Err(crate::accessibility::ActionError::Unsupported)
    }

    /// What the box holds, for assistive technology: the links, headings,
    /// texts and controls it paints, each with its bounds in LOCAL
    /// coordinates and a key of the element's own. Read only while native
    /// accessibility is enabled, once a frame; the default is nothing, and
    /// the box is then heard only by its own semantics.
    ///
    /// ```ignore
    /// fn accessibility_nodes(&self, _size: Size) -> Vec<AccessibleNode> {
    ///     self.page.links().map(|link| {
    ///         AccessibleNode::new(link.id, Role::Link, link.bounds).label(link.text)
    ///     }).collect()
    /// }
    /// ```
    ///
    /// A node that the clip hides is left out, as a control would be. See
    /// [`crate::accessibility::AccessibleNode`].
    fn accessibility_nodes(&self, size: Size) -> Vec<crate::accessibility::AccessibleNode> {
        let _ = size;
        Vec::new()
    }

    /// Applies an assistive-technology request to the node `key` of
    /// [`CustomElement::accessibility_nodes`]: `Activate` follows a link or
    /// presses a button, `Focus` moves the element's own focus to it (the
    /// box takes the keyboard first, when it can), `SetText` replaces a
    /// field's value. The runtime checks that the node is still exposed,
    /// enabled and of a role that supports the action.
    ///
    /// # Errors
    /// Returns unsupported by default, or the element's own refusal.
    fn accessibility_node_action(
        &self,
        key: u64,
        action: &crate::accessibility::Action,
    ) -> Result<(), crate::accessibility::ActionError> {
        let _ = (key, action);
        Err(crate::accessibility::ActionError::Unsupported)
    }

    /// What the pointer should look like at `at`, in LOCAL coordinates.
    ///
    /// `None` — the default — leaves the shell's own rule standing: the hand
    /// over anything hoverable, the arrow elsewhere. That rule is right for a
    /// scene of rows and buttons and wrong for text, which under a hand reads
    /// as a link.
    ///
    /// `visible` comes along because one box is often several surfaces and the
    /// boundary between them can MOVE: an editor's gutter is pinned to the
    /// viewport, so "am I over the gutter" is a question about how far the
    /// region has travelled, not about the box's own x.
    fn cursor(
        &self,
        at: crate::layout::Point,
        visible: crate::layout::Rect,
    ) -> Option<crate::layout::Cursor> {
        let _ = (at, visible);
        None
    }

    /// Does the box want the leftover space of the stack that holds it,
    /// on the given axis? The default is yes on both — the same answer a
    /// `Rectangle` gives. A `.frame(…)` around it always wins. Answer per
    /// axis to take one direction and decline the other: a paragraph
    /// takes the column's WIDTH (else the stack measures it unbounded and
    /// it answers with the whole text on one line) but never leftover
    /// HEIGHT.
    fn flexible(&self, axis: crate::layout::Axis) -> bool {
        let _ = axis;
        true
    }

    /// Does the box take the keyboard? A `true` here makes a click
    /// FOCUS it: the strokes, the typed text and the composition
    /// arrive as events, and the caret blink runs for it.
    fn accepts_keys(&self) -> bool {
        false
    }

    /// Does a press on the box leave the keyboard where it is?
    ///
    /// The default is no: a box that takes keys takes them on the click
    /// ([`CustomElement::accepts_keys`]), and one that does not drops them,
    /// the way a click on a page leaves a field. A box that is CHROME answers
    /// yes — a grip that resizes a frame, a handle of the app's own. The
    /// press is about the frame, not the content, so the reader who was
    /// typing keeps typing when the hand lets go: the manners the
    /// framework's own chrome already has, where a seam or a scroll thumb
    /// moves no focus. A box that answers yes is never focused by a press,
    /// whatever [`CustomElement::accepts_keys`] says.
    fn leaves_keyboard(&self) -> bool {
        false
    }

    /// Does the box want the DRAG on a touch surface? `true` makes a
    /// finger that lands on the box a press at once — `PointerDown`,
    /// then `PointerMoved { pressed: true }` for every move — even
    /// inside a scroll region: a sketch canvas, a map. The default is
    /// `false`: a finger dragged over the box scrolls the region around
    /// it, and a tap still reaches the box as a click. A mouse never
    /// Does a finger landing HERE take the drag at once, when
    /// [`CustomElement::takes_drag`] answers for the box as a whole?
    ///
    /// A box that scrolls AND carries handles needs both answers: the
    /// editor pans under a finger everywhere except the squares of its
    /// selection pins, where the finger is on a handle and a pan would
    /// take the gesture away from it. `at` is the box's own point, like
    /// every other point a box is given.
    ///
    /// The default is the box's one answer, so a box with no handles
    /// says nothing new.
    fn grabs_at(&self, _at: crate::layout::Point) -> bool {
        self.takes_drag()
    }

    /// asks; only a finger has to choose.
    fn takes_drag(&self) -> bool {
        false
    }

    /// Is the box taking TEXT right now? The default is yes — the
    /// answer a field gives, and the one a box that types wants.
    ///
    /// A bare character reaching a box that holds the keyboard is
    /// TYPING, and typing is never stolen by a binding: the key gate
    /// hands it straight to the box without consulting the keymap. For
    /// a box that types, that rule is the whole point.
    ///
    /// A MODAL box is the exception, and it is the only one that knows:
    /// in a command mode `d` is a command, not a letter. Answer `false`
    /// while the mode is on and the bare stroke walks the ordinary road
    /// — the box's own `event` first, then the keymap — so a binding
    /// can name it and a person can rebind it.
    ///
    /// ```ignore
    /// fn takes_text(&self) -> bool {
    ///     self.mode.get() == Mode::Insert
    /// }
    /// ```
    ///
    /// The answer is read per stroke, so it can change with the mode
    /// without anything being re-focused.
    fn takes_text(&self) -> bool {
        true
    }

    /// Does the box take the POINTER? The default is yes: a press on the
    /// box is the box's, and so are the moves, the wheel, the hover and
    /// the cursor over it.
    ///
    /// A box that only DECORATES answers `false` — a glyph drawn inside a
    /// button, marks painted over a chart. It still measures and paints,
    /// and it can still take the keyboard. But the hit test skips it:
    /// presses, hover, the wheel and the cursor reach what lies under it,
    /// as if the box were glass. A button around the glyph hears its own
    /// click.
    ///
    /// ```ignore
    /// fn takes_pointer(&self) -> bool {
    ///     false
    /// }
    /// ```
    ///
    /// It is the box's own `.allows_hit_testing(false)`, which a
    /// `canvas(…)` wears from outside. The answer is read when the box is
    /// placed, so a change shows on the next layout.
    fn takes_pointer(&self) -> bool {
        true
    }

    /// What the platform's input system sees while the box is focused —
    /// the text around the caret, the selection, the live composition
    /// and the caret rect in LOCAL coordinates. `None` = no composition
    /// is offered (the box still types).
    ///
    /// A document answers with the CONTEXT it wants the input system to
    /// know, not with its whole content: the current line is a good
    /// answer, as long as the indices below agree with it.
    fn ime(&self, metrics: &Metrics) -> Option<ImeContext> {
        let _ = metrics;
        None
    }

    /// The UTF-16 index under a LOCAL point — the input system asks
    /// this to look a word up under the mouse.
    fn ime_index_at(&self, local: Point, metrics: &Metrics) -> Option<usize> {
        let _ = (local, metrics);
        None
    }

    /// The caret-shaped rect at a UTF-16 index of [`CustomElement::ime`],
    /// in LOCAL coordinates — where the candidate window lands.
    fn ime_rect_for(&self, utf16: usize, metrics: &Metrics) -> Option<Rect> {
        let _ = (utf16, metrics);
        None
    }

    /// A rect, in LOCAL coordinates, that the box wants BROUGHT INTO
    /// VIEW — the caret of a document, the selected cell of a grid.
    /// The enclosing scroll region travels the shortest distance that
    /// shows it, exactly as `.scroll_target(id)` does for a row, and
    /// only when the answer CHANGES: the wheel is never fought.
    ///
    /// It is the other half of the contract a scrolling box signs. On
    /// an OPEN axis, [`CustomElement::measure`] answers the extent of
    /// the CONTENT (not of the window), and the framework's region then
    /// owns the whole affair — the thumb, the wheel, the travel, and
    /// this. The box keeps painting one screen: `ctx.visible` says
    /// which one.
    fn reveal(&self) -> Option<Rect> {
        None
    }

    /// The name in the printed tree: `Custom(editor)`.
    fn name(&self) -> &str {
        "custom"
    }
}

/// The app's element inside the layout tree — a cheap handle (one `Rc`
/// clone) that keeps the tree `Debug` without asking the app for it.
#[derive(Clone)]
pub struct Custom {
    element: Rc<dyn CustomElement>,
    /// The focus beat the app last stamped on this box, if any — see
    /// [`CustomView::auto_focus`].
    auto_focus: Option<u64>,
    /// The beat BORROWS the keyboard — see [`CustomView::borrow_focus`].
    borrows: bool,
    /// The version of the picture the app vouches for, if any — see
    /// [`CustomView::cached`].
    cached: Option<u64>,
    /// Does the kept picture hold while the box has the keyboard? See
    /// [`CustomView::cached_while_focused`].
    focus_blind: bool,
}

impl Custom {
    pub fn new(element: impl CustomElement) -> Custom {
        Custom {
            element: Rc::new(element),
            auto_focus: None,
            borrows: false,
            cached: None,
            focus_blind: false,
        }
    }

    /// The picture's version, when the app asked for it to be kept.
    pub(crate) fn cached_version(&self) -> Option<u64> {
        self.cached
    }

    /// Is the kept picture good while the box holds the keyboard?
    pub(crate) fn cached_through_focus(&self) -> bool {
        self.focus_blind
    }

    pub fn element(&self) -> &dyn CustomElement {
        &*self.element
    }

    /// The beat riding this box, for the runtime's focus pass.
    pub(crate) fn auto_focus_beat(&self) -> Option<u64> {
        self.auto_focus
    }

    /// Does the beat borrow the keyboard, to hand it home when the box goes?
    pub(crate) fn borrows_focus(&self) -> bool {
        self.borrows
    }
}

impl std::fmt::Debug for Custom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "custom({})", self.element.name())
    }
}

// MARK: - What the app reads while it measures and paints

/// Text measurement for the app's own layout — the frame's engine, with
/// the same cache the built-ins use (a repeated line costs a lookup).
#[derive(Clone, Copy)]
pub struct Metrics<'a> {
    text: &'a dyn TextEngine,
    cache: &'a MeasureCache,
    /// The font this box inherited from the scope above it.
    pub font: FontSpec,
}

impl<'a> Metrics<'a> {
    pub(crate) fn new(
        text: &'a dyn TextEngine,
        cache: &'a MeasureCache,
        font: FontSpec,
    ) -> Metrics<'a> {
        Metrics { text, cache, font }
    }

    /// One line measured with the inherited font.
    pub fn line(&self, text: &str) -> LineMetrics {
        self.cache.get_or_measure(text, &self.font, self.text)
    }

    /// One line measured with another font (a bold keyword, a small
    /// gutter number).
    pub fn line_in(&self, text: &str, font: &FontSpec) -> LineMetrics {
        self.cache.get_or_measure(text, font, self.text)
    }

    /// The complete line's shaped caret, hit-test and selection geometry,
    /// with the inherited font. Coordinates are relative to the line's
    /// visual left origin and ranges use UTF-8 bytes.
    ///
    /// Shares the built-in editors' text/font cache. `None` means the text
    /// engine does not provide geometry; no approximate cells are invented.
    pub fn line_geometry(&self, text: &str) -> Option<Rc<crate::text_geometry::LineGeometry>> {
        self.line_geometry_in(text, &self.font)
    }

    /// The complete line's shaped geometry with an explicit font.
    /// Measure and paint the same complete text with this font so its
    /// coordinates agree with the glyphs, including fallback fonts and BiDi.
    pub fn line_geometry_in(
        &self,
        text: &str,
        font: &FontSpec,
    ) -> Option<Rc<crate::text_geometry::LineGeometry>> {
        self.cache.get_or_geometry(text, font, self.text)
    }

    /// The width of one line with the inherited font.
    pub fn width(&self, text: &str) -> Px {
        self.line(text).width
    }

    /// The height of one line of the inherited font — the row step of a
    /// document.
    pub fn line_height(&self) -> Px {
        self.line("0").height()
    }
}

/// The box's state while it paints.
pub struct PaintCtx<'a> {
    /// The box, in LAYOUT coordinates — its size is what measure
    /// answered, its origin is where the parent put it.
    pub frame: Rect,
    /// What the clip stack lets through, in LOCAL coordinates: paint
    /// this and nothing else. An empty rect means the box is off screen.
    pub visible: Rect,
    /// Text measurement, cached.
    pub metrics: Metrics<'a>,
    /// Does the box hold the keyboard right now?
    pub focused: bool,
    /// Did the last pointer input come from a FINGER?
    ///
    /// The chrome a modality wants, and nothing else: selection pins a
    /// thumb can grab, a bar of actions over them, an affordance that a
    /// hover would otherwise reveal to a pointer that never hovers. A
    /// box that paints the same under both hands never reads it.
    pub touch: bool,
    /// The blink phase the caret follows — the box paints its own
    /// caret, the runtime only says when it shows.
    pub caret_visible: bool,
    /// Is the box's overlay ([`CustomElement::paint_overlay`]) shown on
    /// a layer of its own? Then `paint` leaves it out.
    pub overlay_layered: bool,
    /// Where the enclosing `.looping(...)` clock is in its cycle
    /// (0..1), snapped onto the loop's step grid. Zero outside a loop.
    /// The paint must be a pure function of it — the geometry the
    /// measure answered never depends on the phase.
    pub phase: f64,
    /// How many PHYSICAL pixels one point covers on this screen — `2.0`
    /// on a retina display, `1.0` everywhere the shell says nothing.
    ///
    /// A box that draws parts which TOUCH needs it. Two neighbor bands
    /// share one edge: if that edge falls in the middle of a pixel,
    /// both sides cover half of it and a translucent color blends
    /// twice — a darker thread down the seam. [`Self::snap`] puts the
    /// edge on a whole pixel and the thread goes away.
    pub scale: Px,
    /// Which way the scene around the box reads. The box's own
    /// coordinates stay left-origin either way — a document's columns
    /// are the document's — but a box that draws chrome with a side (a
    /// gutter, a disclosure, a scrollbar of its own) puts it on the
    /// leading edge with [`Self::leading_x`].
    pub direction: LayoutDirection,
    /// The rect the popover holding the box hangs from, in the same
    /// coordinates as `frame` — what a bubble's arrow points at. `None`
    /// outside a popover.
    pub anchor: Option<Rect>,
}

impl PaintCtx<'_> {
    /// The box's size — the usual start of a paint.
    pub fn size(&self) -> Size {
        self.frame.size
    }

    /// Where the middle of the popover's anchor falls on the box's own
    /// horizontal axis, or `None` outside a popover. It may lie past
    /// either edge when the popover was pushed aside to stay on screen.
    pub fn anchor_x(&self) -> Option<Px> {
        self.anchor
            .map(|anchor| anchor.origin.x + anchor.size.width / 2.0 - self.frame.origin.x)
    }

    /// Does the scene around the box read right to left?
    pub fn rtl(&self) -> bool {
        self.direction.is_rtl()
    }

    /// Where a part of `width` that starts `along` from the box's
    /// LEADING edge stands, in the box's own coordinates: `along` from
    /// the left, or ending `along` before the right edge in a
    /// right-to-left scene — the layout's own rule, offered to a box
    /// that mirrors its chrome by hand.
    pub fn leading_x(&self, along: Px, width: Px) -> Px {
        if self.rtl() {
            self.frame.size.width - along - width
        } else {
            along
        }
    }

    /// The whole box in LOCAL coordinates — what a background fills.
    pub fn bounds(&self) -> Rect {
        Rect {
            origin: Point::ZERO,
            size: self.frame.size,
        }
    }

    /// Moves one length onto the screen's pixel grid — the cure for the
    /// seam between two parts that touch.
    ///
    /// ```ignore
    /// let split = ctx.snap(row.y + row.height);
    /// painter.fill(Rect::new(x, top, w, split - top), tint);
    /// painter.fill(Rect::new(x, split, w, bottom - split), tint);
    /// ```
    ///
    /// Both bands now end and start on the SAME whole pixel, so the
    /// tint covers it once.
    pub fn snap(&self, value: Px) -> Px {
        (value * self.scale).round() / self.scale
    }

    /// [`Self::snap`] on the four edges of a box — origin and far edge,
    /// never origin and size (a snapped size added to a snapped origin
    /// lands off the grid again).
    pub fn snap_rect(&self, rect: Rect) -> Rect {
        let x = self.snap(rect.origin.x);
        let y = self.snap(rect.origin.y);
        Rect {
            origin: Point { x, y },
            size: Size {
                width: self.snap(rect.origin.x + rect.size.width) - x,
                height: self.snap(rect.origin.y + rect.size.height) - y,
            },
        }
    }
}

/// The paint vocabulary, in LOCAL coordinates.
///
/// Every call becomes one of the same draw commands the built-in views
/// emit, so the app inherits the whole pipeline: anti-aliased corners,
/// the glyph atlas, the damage diff, the GPU and CPU parity.
pub struct Painter<'a> {
    display: &'a mut DisplayList,
    origin: Point,
    font: FontSpec,
    ink: Color,
}

impl<'a> Painter<'a> {
    pub(crate) fn new(
        display: &'a mut DisplayList,
        origin: Point,
        font: FontSpec,
        ink: Color,
    ) -> Painter<'a> {
        Painter {
            display,
            origin,
            font,
            ink,
        }
    }

    fn shift(&self, rect: Rect) -> Rect {
        Rect {
            origin: self.at(rect.origin),
            size: rect.size,
        }
    }

    fn at(&self, point: Point) -> Point {
        Point {
            x: point.x + self.origin.x,
            y: point.y + self.origin.y,
        }
    }

    fn moved(&self, transform: crate::layout::Affine) -> crate::layout::Affine {
        crate::layout::Affine::translation(self.origin.x, self.origin.y).then(&transform)
    }

    /// The font the box inherited — the default of the text calls.
    pub fn font(&self) -> FontSpec {
        self.font
    }

    /// The foreground the box inherited: `.foreground_color(…)` above it
    /// reaches the app's own text, the way it reaches a `text(…)`.
    pub fn ink(&self) -> Color {
        self.ink
    }

    /// A plain rectangle.
    pub fn fill(&mut self, rect: Rect, color: Color) {
        self.fill_rounded(rect, color, 0.0);
    }

    /// A painter that records into `display` at the origin, with this
    /// painter's font and ink: a picture the element keeps and paints
    /// again with [`Painter::draw_list`] while what it shows is the same.
    pub fn recorder<'b>(&self, display: &'b mut DisplayList) -> Painter<'b> {
        Painter {
            display,
            origin: Point { x: 0.0, y: 0.0 },
            font: self.font,
            ink: self.ink,
        }
    }

    /// Paints a whole display list here, every command shifted to this
    /// painter's origin — what a tool that shows frames another process
    /// rendered calls, with the list it decoded off the wire.
    pub fn draw_list(&mut self, display: &DisplayList) {
        self.draw_list_swapping(display, |_| None);
    }

    /// [`Painter::draw_list`], with each image `swap` answers for drawn
    /// from the source it gives instead: a kept picture of a page whose
    /// video moved on to its next frame, and nothing else changed.
    pub fn draw_list_swapping(
        &mut self,
        display: &DisplayList,
        swap: impl Fn(&ImageSource) -> Option<ImageSource>,
    ) {
        for command in display.iter() {
            let shifted = match command.clone() {
                DrawCommand::FillRect {
                    rect,
                    color,
                    corner_radius,
                } => DrawCommand::FillRect {
                    rect: self.shift(rect),
                    color,
                    corner_radius,
                },
                DrawCommand::Knockout {
                    rect,
                    corner_radius,
                    opacity,
                } => DrawCommand::Knockout {
                    rect: self.shift(rect),
                    corner_radius,
                    opacity,
                },
                DrawCommand::Gradient {
                    rect,
                    paint,
                    corner_radius,
                } => DrawCommand::Gradient {
                    rect: self.shift(rect),
                    paint: match paint {
                        crate::layout::GradientPaint::Radial {
                            center,
                            start,
                            end,
                            aspect,
                            inner,
                            outer,
                        } => crate::layout::GradientPaint::Radial {
                            center: self.at(center),
                            start,
                            end,
                            aspect,
                            inner,
                            outer,
                        },
                        crate::layout::GradientPaint::Linear {
                            start,
                            end,
                            from,
                            to,
                        } => crate::layout::GradientPaint::Linear {
                            start: self.at(start),
                            end: self.at(end),
                            from,
                            to,
                        },
                    },
                    corner_radius,
                },
                DrawCommand::Backdrop {
                    rect,
                    mut glass,
                    corner_radius,
                } => {
                    glass.spot_center = self.at(glass.spot_center);
                    DrawCommand::Backdrop {
                        rect: self.shift(rect),
                        glass,
                        corner_radius,
                    }
                }
                DrawCommand::WebBackdrop(web) => {
                    let to = self.shift(web.rect);
                    let (dx, dy) = (
                        to.origin.x - web.rect.origin.x,
                        to.origin.y - web.rect.origin.y,
                    );
                    DrawCommand::WebBackdrop(std::sync::Arc::new(web.moved(dx, dy)))
                }
                DrawCommand::Shadow {
                    rect,
                    radius,
                    color,
                    corner_radius,
                } => DrawCommand::Shadow {
                    rect: self.shift(rect),
                    radius,
                    color,
                    corner_radius,
                },
                DrawCommand::StrokeRect {
                    rect,
                    color,
                    width,
                    corner_radius,
                } => DrawCommand::StrokeRect {
                    rect: self.shift(rect),
                    color,
                    width,
                    corner_radius,
                },
                DrawCommand::TextLine {
                    origin,
                    content,
                    range,
                    color,
                    font,
                } => DrawCommand::TextLine {
                    origin: self.at(origin),
                    content,
                    range,
                    color,
                    font,
                },
                DrawCommand::TurnedText {
                    pivot,
                    content,
                    range,
                    color,
                    font,
                    turn,
                } => DrawCommand::TurnedText {
                    pivot: self.at(pivot),
                    content,
                    range,
                    color,
                    font,
                    turn,
                },
                DrawCommand::Image {
                    rect,
                    source,
                    placement,
                } => {
                    let source = swap(&source).unwrap_or(source);
                    DrawCommand::Image {
                        rect: self.shift(rect),
                        source,
                        placement,
                    }
                }
                DrawCommand::PushClip {
                    rect,
                    corner_radius,
                } => DrawCommand::PushClip {
                    rect: self.shift(rect),
                    corner_radius,
                },
                DrawCommand::PopClip => DrawCommand::PopClip,
                DrawCommand::Sprite {
                    rect,
                    source,
                    transform,
                    opacity,
                } => {
                    let source = swap(&source).unwrap_or(source);
                    DrawCommand::Sprite {
                        rect,
                        source,
                        transform: self.moved(transform),
                        opacity,
                    }
                }
            };
            self.display.push(shifted);
        }
    }

    /// A rectangle with rounded corners (anti-aliased, like every
    /// background in the framework).
    ///
    /// One number rounds all four; a [`Corners`] rounds the ones it
    /// names — `Corners::top(4.0)` for the first band of a figure that
    /// continues below.
    pub fn fill_rounded(&mut self, rect: Rect, color: Color, corner_radius: impl Into<Corners>) {
        self.display.push(DrawCommand::FillRect {
            rect: self.shift(rect),
            color,
            corner_radius: corner_radius.into(),
        });
    }

    /// A filled ellipse inscribed in `rect`, using the shared vector pipeline.
    pub fn fill_ellipse(&mut self, rect: Rect, color: Color) {
        if let Some(source) = crate::shapes::ellipse_source(rect.size, color) {
            self.display.push(DrawCommand::Image {
                rect: self.shift(rect),
                source,
                placement: ImagePlacement::Pixel,
            });
        }
    }

    /// A border painted INWARD from the edge.
    pub fn stroke(
        &mut self,
        rect: Rect,
        color: Color,
        width: Px,
        corner_radius: impl Into<Corners>,
    ) {
        self.display.push(DrawCommand::StrokeRect {
            rect: self.shift(rect),
            color,
            width,
            corner_radius: corner_radius.into(),
        });
    }

    /// A soft halo outside the rect — the quadratic falloff of
    /// `.shadow()`.
    pub fn shadow(
        &mut self,
        rect: Rect,
        radius: Px,
        color: Color,
        corner_radius: impl Into<Corners>,
    ) {
        self.display.push(DrawCommand::Shadow {
            rect: self.shift(rect),
            radius,
            color,
            corner_radius: corner_radius.into(),
        });
    }

    /// One line of text with the inherited font. `origin` is the TOP-left
    /// of the line box; the app breaks its own lines (this paints what it
    /// gets, with no wrapping).
    pub fn text(&mut self, origin: Point, content: impl Into<Arc<str>>, color: Color) {
        let font = self.font;
        self.text_in(origin, content, color, font);
    }

    /// [`Painter::text`] with another font.
    pub fn text_in(
        &mut self,
        origin: Point,
        content: impl Into<Arc<str>>,
        color: Color,
        font: FontSpec,
    ) {
        let content = content.into();
        let range = (0, content.len());
        self.text_slice(origin, content, range, color, font);
    }

    /// A SLICE of one string — how a syntax-colored line paints without
    /// allocating a `String` per token: the whole line arrives once and
    /// every token names its byte range.
    pub fn text_slice(
        &mut self,
        origin: Point,
        content: Arc<str>,
        range: (usize, usize),
        color: Color,
        font: FontSpec,
    ) {
        if range.0 >= range.1 {
            return;
        }
        self.display.push(DrawCommand::TextLine {
            origin: self.at(origin),
            content,
            range,
            color,
            font,
        });
    }

    /// One line of text TURNED — the label on a chart's vertical axis.
    /// The engine shapes and rasterizes it upright, through the caches
    /// every line shares, and the raster turns without resampling.
    ///
    /// `pivot` is where the line STARTS ON ITS BASELINE: the point an
    /// upright line and its turned twin share, and the one the baseline
    /// snaps at. From the turned box's top-left corner, ask the turn:
    ///
    /// ```ignore
    /// let line = ctx.line("Maturity (%)");
    /// let turn = QuarterTurn::Counterclockwise;
    /// // centred down the left edge of the plot
    /// let origin = Point { x: 4.0, y: (plot.height - line.width) / 2.0 };
    /// p.text_turned(turn.pivot_in(origin, &line), "Maturity (%)", p.ink(), turn);
    /// ```
    pub fn text_turned(
        &mut self,
        pivot: Point,
        content: impl Into<Arc<str>>,
        color: Color,
        turn: crate::angle::QuarterTurn,
    ) {
        let content = content.into();
        if content.is_empty() {
            return;
        }
        self.display.push(DrawCommand::TurnedText {
            pivot: self.at(pivot),
            range: (0, content.len()),
            content,
            color,
            font: self.font,
            turn,
        });
    }

    /// One image, at the platform's own decode of the destination size.
    /// A feed (`&ImageFeed`) goes through the same door: the GPU scales
    /// its newest frame into `rect`. The origin snaps to the nearest
    /// device pixel, so a picture stays crisp wherever the layout puts it
    /// ([`ImagePlacement::Pixel`]).
    ///
    /// The picture is rastered at the size it is drawn, and each size is
    /// a raster (and a texture) of its own. A rect whose SIZE changes every
    /// frame resamples and uploads the whole picture every frame: a
    /// full-window sky grown 3% over a few seconds held a present at
    /// 27 ms while the GPU idled. Move a picture by its origin, and keep
    /// its size while it moves.
    pub fn image(&mut self, rect: Rect, source: impl Into<ImageSource>) {
        self.display.push(DrawCommand::Image {
            rect: self.shift(rect),
            source: source.into(),
            placement: ImagePlacement::Pixel,
        });
    }

    /// One picture under an affine map and a group opacity
    /// ([`DrawCommand::Sprite`]): `rect` is the picture's box in its own
    /// coordinates and `transform` lays them onto the box's. The GPU turns,
    /// scales and fades the texture it already holds, so a picture that
    /// spins draws no new pixels, frame after frame.
    ///
    /// ```ignore
    /// let spin = Affine { a: cos, b: sin, c: -sin, d: cos, e: x, f: y };
    /// painter.sprite(card_box, card_pixels.clone(), spin, 0.8);
    /// ```
    pub fn sprite(
        &mut self,
        rect: Rect,
        source: impl Into<ImageSource>,
        transform: crate::layout::Affine,
        opacity: f64,
    ) {
        self.display.push(DrawCommand::Sprite {
            rect,
            source: source.into(),
            transform: self.moved(transform),
            opacity,
        });
    }

    /// One image at the rect's EXACT origin, between device pixels when it
    /// falls there ([`ImagePlacement::Subpixel`]) — what a browser does for
    /// an image under a `transform`. A picture that drifts a point a second
    /// glides instead of stepping a whole pixel at a time, and layers that
    /// drift at different speeds (parallax) each glide on their own.
    ///
    /// ```ignore
    /// // a cloud bank drifting 1.2 pt/s, smooth at any refresh rate
    /// p.image_subpixel(bank.offset(1.2 * seconds, 0.0), clouds.clone());
    /// ```
    ///
    /// A picture at rest on the grid looks no different, so reach for this
    /// for what moves. At a fractional origin the edge pixels are shared
    /// with the neighbours, which reads a touch softer than a snapped icon.
    ///
    /// Let the shell pace the drift. A `.looping(…)` box is stepped by the
    /// display's own clock. A task that writes the position should write
    /// more often than the display refreshes (every few milliseconds):
    /// the shell folds the writes into each beat. A task asleep 16 ms at a
    /// time drifts against a 75 Hz display and shows every other position
    /// twice.
    pub fn image_subpixel(&mut self, rect: Rect, source: impl Into<ImageSource>) {
        self.display.push(DrawCommand::Image {
            rect: self.shift(rect),
            source: source.into(),
            placement: ImagePlacement::Subpixel,
        });
    }

    /// A two-stop ramp inside the rounded rect — the same value
    /// `.background_gradient(…)` takes, resolved against THIS rect.
    /// The declaration is proportional, so the ramp an app paints in
    /// its box matches the one the framework paints on a background.
    pub fn gradient(
        &mut self,
        rect: Rect,
        gradient: crate::layout::Gradient,
        corner_radius: impl Into<Corners>,
    ) {
        let shifted = self.shift(rect);
        self.display.push(DrawCommand::Gradient {
            rect: shifted,
            paint: gradient.resolve(shifted),
            corner_radius: corner_radius.into(),
        });
    }

    /// One vector glyph, tinted, on the largest CENTRED square of
    /// `rect` — the same bytes the built-in `icon(…)` paints. Pass
    /// `painter.ink()` to take the inherited ink.
    pub fn icon(&mut self, rect: Rect, symbol: crate::icon::Symbol, color: Color) {
        let side = rect.size.width.min(rect.size.height);
        if side <= 0.0 {
            return;
        }
        let square = Rect {
            origin: Point {
                x: rect.origin.x + (rect.size.width - side) / 2.0,
                y: rect.origin.y + (rect.size.height - side) / 2.0,
            },
            size: Size {
                width: side,
                height: side,
            },
        };
        self.display.push(DrawCommand::Image {
            rect: self.shift(square),
            source: ImageSource::symbol(symbol, color),
            placement: ImagePlacement::Pixel,
        });
    }

    /// [`Painter::icon`] turned about the square's centre — clockwise,
    /// at any angle. Inside a `.looping(…)` box the phase is the loader:
    ///
    /// ```ignore
    /// p.icon_turned(rect, symbol::LOADER, p.ink(), Angle::radians(ctx.phase * TAU))
    /// ```
    ///
    /// Each angle is its own tile, and the traced cache keeps a cycle's
    /// worth of them warm without crowding out the still icons.
    pub fn icon_turned(
        &mut self,
        rect: Rect,
        symbol: crate::icon::Symbol,
        color: Color,
        angle: crate::angle::Angle,
    ) {
        let side = rect.size.width.min(rect.size.height);
        if side <= 0.0 {
            return;
        }
        let square = Rect {
            origin: Point {
                x: rect.origin.x + (rect.size.width - side) / 2.0,
                y: rect.origin.y + (rect.size.height - side) / 2.0,
            },
            size: Size {
                width: side,
                height: side,
            },
        };
        self.display.push(DrawCommand::Image {
            rect: self.shift(square),
            source: ImageSource::symbol_turned(symbol, color, false, angle),
            placement: ImagePlacement::Pixel,
        });
    }

    /// [`Painter::path`] turned about the centre of the path's own box —
    /// a mark drawn upright in the table, shown at an angle. The pen
    /// keeps its width and a dash its rhythm.
    pub fn path_turned(
        &mut self,
        verbs: &[crate::icon::Verb],
        paint: crate::icon::Paint,
        ink: impl Into<crate::icon::Ink>,
        angle: crate::angle::Angle,
    ) {
        if angle.is_zero() {
            self.path(verbs, paint, ink);
            return;
        }
        let Some((min_x, min_y, max_x, max_y)) = crate::icon::bounds(verbs) else {
            return;
        };
        let centre = ((min_x + max_x) / 2.0, (min_y + max_y) / 2.0);
        let turned = crate::icon::turned(verbs, angle.as_radians(), centre);
        self.path(&turned, paint, ink);
    }

    /// A border in a [`BorderStyle`](crate::shapes::BorderStyle) — the
    /// same line `.border(…).border_style(…)` draws, for a box the app
    /// paints itself. A solid one is [`Painter::stroke`].
    pub fn border(
        &mut self,
        rect: Rect,
        color: Color,
        width: Px,
        style: crate::shapes::BorderStyle,
        corner_radius: impl Into<Corners>,
    ) {
        let corner_radius = corner_radius.into();
        match crate::shapes::border_source(rect.size, color, width, style, corner_radius) {
            Some(source) => self.display.push(DrawCommand::Image {
                rect: self.shift(rect),
                source,
                placement: ImagePlacement::Pixel,
            }),
            None => self.stroke(rect, color, width, corner_radius),
        }
    }

    /// Bands of one ink over `rect`, cut to its corners — the same
    /// [`Stripes`](crate::shapes::Stripes) `.background_stripes(…)` lays
    /// behind a box, resolved against THIS rect.
    pub fn stripes(
        &mut self,
        rect: Rect,
        stripes: crate::shapes::Stripes,
        corner_radius: impl Into<Corners>,
    ) {
        let Some(source) = crate::shapes::stripes_source(rect.size, &stripes) else {
            return;
        };
        let corner_radius = corner_radius.into();
        let image = DrawCommand::Image {
            rect: self.shift(rect),
            source,
            placement: ImagePlacement::Pixel,
        };
        if corner_radius.uniform() == Some(0.0) {
            self.display.push(image);
        } else {
            self.clipped_rounded(rect, corner_radius, |painter| painter.display.push(image));
        }
    }

    /// A path the app builds THIS frame, in LOCAL points — the door
    /// for geometry that comes from data and can never be a table: the
    /// squiggle under a misspelled word, the curved lane of a commit
    /// graph, the connector of a diagram, the line of a sparkline.
    ///
    /// The verbs are the ones a glyph carries ([`Verb::Move`],
    /// `Line`, `Quad`, `Cubic`, `Close`) and the paint is the same
    /// [`Paint`]: a fill under one of the two winding rules, or a pen
    /// of a given width with ROUND caps and joins. The house
    /// rasterizes it, so the CPU compositor, the GPU atlas and the
    /// browser canvas consume literally the same pixels.
    ///
    /// The ink is a `Color` or a [`Gradient`] — the same ramp a box
    /// paints behind itself, declared in the PATH's own proportions, so
    /// it survives every size the mark is drawn at. The house resolves
    /// and samples it while it rasterizes, which is why a ramped path
    /// asks nothing new of any rendering:
    ///
    /// ```ignore
    /// painter.path(&verbs, Paint::Stroke { width: 3.0 }, Color::WHITE);
    /// painter.path(
    ///     &verbs,
    ///     Paint::Fill(Rule::NonZero),
    ///     Gradient::linear(dawn, dusk)
    ///         .direction(UnitPoint::TOP_LEADING, UnitPoint::BOTTOM_TRAILING),
    /// );
    /// ```
    ///
    /// The cost is a raster: a table that changes every frame pays one
    /// every frame (and, on the GPU, one upload). The ink is part of
    /// the identity, so a mark repainted through another ramp is
    /// another tile. Build paths from data that moves at human speed,
    /// and a warm cache answers.
    ///
    /// [`Verb::Move`]: crate::icon::Verb::Move
    /// [`Paint`]: crate::icon::Paint
    /// [`Gradient`]: crate::layout::Gradient
    pub fn path(
        &mut self,
        verbs: &[crate::icon::Verb],
        paint: crate::icon::Paint,
        ink: impl Into<crate::icon::Ink>,
    ) {
        let Some((min_x, min_y, max_x, max_y)) = crate::icon::bounds(verbs) else {
            return;
        };
        // the box grows by half a pen (the ink rides OUTSIDE the
        // contour) plus one point for the anti-aliased edge
        let pad = match paint {
            crate::icon::Paint::Stroke { width } => width as f64 / 2.0 + 1.0,
            // a square end reaches half a pen past the line, both ways
            crate::icon::Paint::Dashed { width, dash } => match dash.cap {
                crate::icon::Cap::Square => width as f64 * std::f64::consts::FRAC_1_SQRT_2 + 1.0,
                _ => width as f64 / 2.0 + 1.0,
            },
            crate::icon::Paint::Fill(_) => 1.0,
        };
        let origin = Point {
            x: min_x - pad,
            y: min_y - pad,
        };
        let size = Size {
            width: (max_x - min_x) + 2.0 * pad,
            height: (max_y - min_y) + 2.0 * pad,
        };
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let local = crate::icon::shifted(verbs, -origin.x as f32, -origin.y as f32);
        let source = ImageSource::path(
            local,
            paint,
            ink.into(),
            (size.width as f32, size.height as f32),
        );
        self.display.push(DrawCommand::Image {
            rect: self.shift(Rect { origin, size }),
            source,
            placement: ImagePlacement::Pixel,
        });
    }

    /// Everything `body` paints is cut to `rect` — balanced by
    /// construction, so a clip can never leak out of the box.
    pub fn clipped(&mut self, rect: Rect, body: impl FnOnce(&mut Painter)) {
        self.clipped_rounded(rect, 0.0, body);
    }

    /// [`Painter::clipped`] with a corner — the same cut `.clipped()`
    /// gives a box, for an app that draws its own.
    pub fn clipped_rounded(
        &mut self,
        rect: Rect,
        corner_radius: impl Into<Corners>,
        body: impl FnOnce(&mut Painter),
    ) {
        self.display.push(DrawCommand::PushClip {
            rect: self.shift(rect),
            corner_radius: corner_radius.into(),
        });
        body(self);
        self.display.push(DrawCommand::PopClip);
    }
}

// MARK: - What reaches the box

/// The pointer's buttons past the primary one. The primary press — the
/// left button, a finger, a pen's tip — is [`ElementEvent::PointerDown`],
/// as it always was.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum PointerButton {
    /// The context button: the right one, or a two-finger tap on a
    /// trackpad — the platform's own answer to which is which, so a
    /// left-handed mouse still says what its owner means.
    Secondary,
    /// The wheel's own press.
    Middle,
}

/// Where one turn of the wheel sits in the gesture that made it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum WheelPhase {
    /// The first step of a trackpad gesture: the fingers just began to
    /// travel.
    Began,
    /// Any other step — the gesture's own, the momentum after the
    /// fingers lift, or a notch of a wheel, which has no gesture at all.
    #[default]
    Changed,
    /// The fingers lifted. Momentum may still follow, as `Changed`.
    Ended,
}

/// Whether a key went down or came up.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum KeyPhase {
    /// Down — and down again while it is held, with `repeat` set.
    Down,
    Up,
}

/// One key of the board going down or coming up, as the platform saw
/// it: what a stroke cannot say — WHICH key it was, a modifier pressed
/// on its own, a release, a repeat.
///
/// It rides beside the stroke and the text, never instead of them: the
/// keymap still hears the stroke and the input method still makes the
/// text, so composition and dead keys keep working.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PhysicalKey {
    pub phase: KeyPhase,
    /// The key's place on the board in the W3C UI Events `code`
    /// vocabulary — `KeyA`, `Digit1`, `ShiftLeft`, `Numpad0` — the names
    /// of a US board's positions, whatever the layout prints on them.
    /// Empty for a key that vocabulary has no name for.
    pub code: &'static str,
    /// What the key types under shift and option, command and control
    /// set aside: `a`, `A`, `¢`. `None` for a key that types nothing (an
    /// arrow, a modifier) and for a dead key.
    pub character: Option<char>,
    /// A dead key: it types nothing yet and marks the next one — the
    /// acute and then `e` make `é`.
    pub dead: bool,
    /// The platform's own repeat of a key held down.
    pub repeat: bool,
    /// What the hand holds once this key moved: a shift going down
    /// holds shift, and one coming up no longer does.
    pub modifiers: crate::action::Modifiers,
    /// The input method took the key: it composes, and what it makes
    /// arrives as marked text or text after this.
    pub composing: bool,
    /// The app used the stroke before the platform's text road had it:
    /// a key binding, or the box's own answer to the
    /// [`ElementEvent::Key`] that came first.
    pub taken: bool,
}

/// One event for the app's box, in LOCAL coordinates: the origin is the
/// box's own top-left corner.
///
/// The list grows as the shells learn to say more — match with a `_`
/// arm.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ElementEvent {
    /// The pointer moved. `pressed` = the box owns the drag (the press
    /// started here), so the point can be outside the frame.
    ///
    /// `modifiers` is what the hand is holding WHILE it moves, the same
    /// field the press carries and spent by the framework in the same
    /// way — not at all. It is how a box offers before it acts: a
    /// symbol under a held command underlines and the pointer becomes a
    /// hand, which is how a reader learns a word is a door before
    /// pressing it.
    PointerMoved {
        at: Point,
        pressed: bool,
        modifiers: crate::action::Modifiers,
    },
    /// `clicks` is the platform's own count — 2 selects a word, 3 a
    /// line, and the box never needs a clock of its own.
    ///
    /// `modifiers` is what the hand was holding. The framework spends
    /// none of them: what command and a click MEAN over this box's
    /// content is the box's own answer, and no gate above it could
    /// give one.
    PointerDown {
        at: Point,
        clicks: u8,
        modifiers: crate::action::Modifiers,
    },
    PointerUp {
        at: Point,
    },
    /// The press this box held was taken back before it lifted: a second
    /// finger made it a pinch, the system claimed the touch, the window
    /// lost the hand. Nothing should act on it — a map that walks where
    /// a press is released must not walk here.
    ///
    /// Answer it handled and no `PointerUp` follows. Ignore it and the
    /// box hears the end of its press as `PointerUp`, as it always did,
    /// so a box that ends its drag on the release still ends it.
    PointerCancelled {
        at: Point,
    },
    /// A press of a button past the primary one: the context button or
    /// the middle one. The left press is `PointerDown`, and a box that
    /// never looks at this arm hears none of them — a secondary press it
    /// ignores goes on to the `.context_menu` around it, as it always did.
    ///
    /// The press does not move the keyboard. A terminal opens its copy
    /// menu at the point without disturbing the selection the menu acts
    /// on ([`EventCtx::open_menu`]); an editor pastes the primary
    /// selection where the middle button landed. A box that answers the
    /// press handled holds the pointer until that button lifts: it hears
    /// every move as [`ElementEvent::ButtonMoved`], wherever the hand
    /// runs, and the lift as [`ElementEvent::ButtonUp`] — the middle
    /// button's drag that turns a world. A press that opened a menu
    /// leaves the hand to the menu.
    ButtonDown {
        at: Point,
        button: PointerButton,
        modifiers: crate::action::Modifiers,
    },
    /// The pointer moved while a button past the primary one is held,
    /// for the box that took its press.
    ButtonMoved {
        at: Point,
        button: PointerButton,
        modifiers: crate::action::Modifiers,
    },
    /// That button lifted (or the press was taken back): the drag ends.
    ButtonUp {
        at: Point,
        button: PointerButton,
    },
    /// The wheel turned over the box. Ignore it and the scroll region
    /// around the box takes the turn instead.
    ///
    /// `modifiers` is what the hand holds while it turns — shift is how
    /// a vertical wheel scrolls sideways — and `phase` is where the turn
    /// sits in a trackpad's gesture, which is what an axis lock needs:
    /// choose the axis on `Began`, keep it through `Changed`, let it go
    /// at `Ended`.
    Wheel {
        at: Point,
        dx: Px,
        dy: Px,
        modifiers: crate::action::Modifiers,
        phase: WheelPhase,
    },
    /// The pointer left the box: for another target, for bare glass, or
    /// out of the window. A box that keeps a hover of its own ends it here.
    PointerExited,
    /// A keystroke, while the box has focus — arrows, Enter, Tab and
    /// the shortcuts, exactly as the keymap spells them. Escape also reaches
    /// a box that currently captures the pointer, before the focused box;
    /// handling it ends that capture without a release action. What the box
    /// ignores goes on to the app's key bindings.
    ///
    /// The stroke carries BOTH questions: `pattern` names the key, and
    /// `typed` is the character that key put on the screen. A box that
    /// refuses text still hears what a stroke would have typed, which
    /// is the only way to know that shift and the bracket key made a
    /// `{` — the layout knows, and no table in an app does.
    Key(crate::action::Stroke),
    /// A key of the board went down or came up while the box holds the
    /// keyboard — every one, modifiers alone included, where the shell
    /// can tell (the mac today). A press arrives once the stroke's road
    /// is decided: after the box's own [`ElementEvent::Key`] for it, and
    /// before the text or the marked text it made. The answer changes
    /// nothing.
    Physical(PhysicalKey),
    /// Text to insert: typing, a paste, or the commit of a
    /// composition. The framework opens no clipboard — the shell reads
    /// it and the text arrives here.
    Text(String),
    /// A live composition: the marked text replaces the previous mark
    /// (or the selection) and stays MARKED — underlined, not
    /// committed. `caret_utf16` is (location, length) INSIDE the marked
    /// text, the platform's own vocabulary.
    Marked {
        text: String,
        caret_utf16: (usize, usize),
    },
    /// The composition ended: what is marked stands as typed.
    Unmark,
    /// A paste that carries a PICTURE — a screenshot, an image copied
    /// from a page — offered before the paste's text. Answer it handled
    /// and the text does not follow; ignore it and the text arrives as
    /// [`ElementEvent::Text`], as a paste always did. Only where the
    /// shell can read pictures off its clipboard (the mac today).
    PasteImage(crate::clipboard::ClipboardImage),
    /// Answer with [`Response::text`] and the shell writes the
    /// clipboard.
    Copy,
    /// The same, and the box removes what it handed over.
    Cut,
    /// The box took the keyboard (or lost it).
    Focused(bool),
    /// Two fingers (or a trackpad) changed their distance over the box:
    /// `scale` is the RATIO of this step — 1.0 for none, 2.0 for twice
    /// as far apart — at the point between them, in LOCAL coordinates.
    /// A map zooms around `at`; ignore it and nothing else zooms.
    Magnify {
        at: Point,
        scale: f64,
    },
    /// Two fingers on a touch screen moved together: the point between
    /// them travelled `(dx, dy)` in this step, and `at` is where it is
    /// now. A map slides with them; ignore it and nothing else moves. (A
    /// trackpad's two fingers scroll, as [`ElementEvent::Wheel`].)
    Pan {
        at: Point,
        dx: Px,
        dy: Px,
    },
    /// Two fingers turned around the point between them: `radians` of
    /// this step, counter-clockwise on the screen positive — the sense a
    /// trackpad reports. A map turns with them; ignore it and nothing
    /// else turns.
    Rotate {
        at: Point,
        radians: f64,
    },
}

/// What the platform's input system reads from a focused box.
///
/// The indices are UTF-16 — the vocabulary of the input systems — and
/// they index [`ImeContext::text`], which is the editing CONTEXT the
/// box chose to expose.
#[derive(Clone, Debug, PartialEq)]
pub struct ImeContext {
    pub text: String,
    /// (location, length) of the selection, in UTF-16.
    pub selected: (usize, usize),
    /// The marked range while a composition is live.
    pub marked: Option<(usize, usize)>,
    /// The caret, in LOCAL coordinates.
    pub caret_rect: Rect,
}

/// What the app answers.
///
/// `handled` decides whether the event stops here; `text` is what a
/// copy or a cut hands back to the platform's clipboard.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Response {
    pub handled: bool,
    pub text: Option<String>,
    /// Handled AND the gesture still rises: the enclosing pane's
    /// `.on_click` fires, a card can still select. The box keeps its
    /// caret; the ancestors keep their affordances.
    pub rises: bool,
}

impl Response {
    /// The box used the event: it stops here.
    pub fn handled() -> Response {
        Response {
            handled: true,
            text: None,
            rises: false,
        }
    }

    /// The box used the event — and lets it RISE: the nearest
    /// interactive ancestor still arms and can fire on the release.
    /// A press that positions a caret while the pane takes focus is
    /// one click, not a stolen one.
    pub fn handled_rising() -> Response {
        Response {
            handled: true,
            text: None,
            rises: true,
        }
    }

    /// The box did not use it: the scene takes over.
    pub fn ignored() -> Response {
        Response::default()
    }

    /// Handled, with text for the clipboard.
    pub fn text(text: impl Into<String>) -> Response {
        Response {
            handled: true,
            text: Some(text.into()),
            rises: false,
        }
    }
}

/// What the app reads while it answers an event — and the one thing it
/// can ASK for while it is there.
pub struct EventCtx<'a> {
    /// The box, in LAYOUT coordinates — its size is what measure
    /// answered.
    pub frame: Rect,
    /// What the clip stack lets through, in LOCAL coordinates — the
    /// SAME window the paint was given. A box that declared its
    /// content extent reads its viewport here: the origin is how far
    /// the region has travelled, the size is what fits, and a page key
    /// needs nothing else.
    pub visible: Rect,
    /// Text measurement, cached: how a click becomes a column.
    pub metrics: Metrics<'a>,
    /// Did THIS event come from a finger? A box answers a tap and a
    /// click differently where the two mean different things — a tap
    /// that lands on a selection pin grabs it, a click at the same
    /// point puts the caret there.
    pub touch: bool,
    /// How long the press being spent had been held when it was decided,
    /// in milliseconds — [`crate::runtime::Runtime::press_held_ms`].
    ///
    /// A press over something that pans waits to see whether the finger
    /// meant to scroll, so the press a box receives can be the lift of a
    /// finger that was down for half a second. A box that answers a HOLD
    /// differently from a tap has only this to tell them apart.
    pub held_ms: u128,
    /// Where an [`EventCtx::open_menu`] lands. The runtime reads it
    /// AFTER the box has answered — nothing of the scene is borrowed
    /// while the app is talking, which is the rule every door into a
    /// box already lives by.
    pub(crate) menu: &'a RefCell<Option<ContextMenu>>,
    /// Which way the scene around the box reads — the same answer its
    /// paint was given ([`PaintCtx::direction`]), so a box that put a
    /// gutter on the leading edge hit-tests it on the same side.
    pub direction: LayoutDirection,
    /// The [`ElementEvent::Key`] being answered is a key of the board
    /// whose [`ElementEvent::Physical`] follows
    /// ([`Runtime::offer_board_key`]); a stroke a menu or a replay makes
    /// has none.
    ///
    /// [`Runtime::offer_board_key`]: crate::runtime::Runtime::offer_board_key
    pub board: bool,
}

impl EventCtx<'_> {
    pub fn size(&self) -> Size {
        self.frame.size
    }

    /// Open a menu at a POINT of this box — `at` in the same local
    /// coordinates the event arrived in, so `ev.position` goes straight
    /// through.
    ///
    /// `.context_menu(…)` anchors on the VIEW, because a view is the
    /// unit it can find. A painted scene has no views inside it: a
    /// canvas is ONE box that draws its own cards and does its own
    /// hit-testing, and there is nothing in there to hang a menu on.
    /// Yet the choice a canvas asks for is always about a POINT — what
    /// to mint HERE, what to link THIS to, what to do with the card
    /// under the pointer — and the only place that question can appear
    /// is where the hand touched.
    ///
    /// The menu that opens is the scene's own: the same rows, the same
    /// press-outside-to-close, the same row firing on the down. The
    /// items' actions run after the menu is gone, so one can open
    /// another.
    ///
    /// Asked twice while answering one event, the last one wins — a box
    /// opens one menu per gesture, as a hand does.
    pub fn open_menu(&self, at: Point, items: Vec<crate::views::MenuItem>) {
        *self.menu.borrow_mut() = Some((at, items.into()));
    }
}

// MARK: - The two doors

/// The view a [`CustomElement`] enters the scene as.
#[derive(Clone)]
pub struct CustomView {
    element: Custom,
}

impl CustomView {
    /// Hand this box the keyboard when `beat` moves — the app's door for
    /// "opening X focuses Y": opening a file must put the keyboard in the
    /// editor, and no pointer gesture is there to do it.
    ///
    /// Each distinct `(box, beat)` fires ONCE, and unlike a field's
    /// [`auto_focus`](crate::ext::ViewExt::auto_focus) it TAKES the
    /// keyboard from whoever holds it: the beat only moves on an explicit
    /// app intent, and the tree row that opened the file is exactly who
    /// must lose the keys. A box that never calls this never asks.
    #[must_use]
    pub fn auto_focus(mut self, beat: u64) -> Self {
        self.element.auto_focus = Some(beat);
        self
    }

    /// [`Self::auto_focus`] that BORROWS: the box takes the keyboard on each
    /// new beat, and when it leaves the scene still holding it, the keys go
    /// back to whoever held them before — if that input is still on screen
    /// (`crate::loans`, the rule a field's beat keeps).
    ///
    /// For a box that holds the keyboard for a moment: a menu that walks by
    /// the arrows while it is open, over the editor that will want its keys
    /// back. An editor opened from a tree row TAKES the keyboard instead — the
    /// row is exactly who must not get it back — which is [`Self::auto_focus`].
    pub fn borrow_focus(mut self, beat: u64) -> Self {
        self.element.auto_focus = Some(beat);
        self.element.borrows = true;
        self
    }

    /// Keep this box's picture, and paint it again only when it CHANGES.
    ///
    /// A box is painted on every frame it is placed, and a chart's paint
    /// is not small: it walks its data, builds its paths, and the house
    /// hashes every one of them to find the raster it already has. A page
    /// that scrolls places every box again on every frame, with the same
    /// data at the same size.
    ///
    /// With `cached`, `paint` runs ONCE for each distinct set of: this
    /// `version`, the size of the box, the screen scale, the inherited
    /// font and ink, the theme, and the input modality. The frames between
    /// replay the recorded commands at the box's new place. `version` is
    /// the app's word for "what I draw from has not changed" — a hash of
    /// the data, a revision counter.
    ///
    /// ```ignore
    /// canvas(move |ctx, p| plot(&series, ctx, p)).cached(series_revision)
    /// ```
    ///
    /// The promise the app makes: the picture depends on nothing else. A
    /// box that reads `ctx.visible` to paint one screen of a long document
    /// must not ask for this — a kept picture is painted whole. A box
    /// under `.looping(…)`, a box that holds the keyboard, and a box that
    /// paints a gradient or a glass pane are painted every frame as
    /// before, whatever they ask.
    #[must_use]
    pub fn cached(mut self, version: u64) -> Self {
        self.element.cached = Some(version);
        self
    }

    /// [`CustomView::cached`], kept even while the box holds the keyboard.
    ///
    /// For a box that draws its own caret and selection from its own state
    /// (a web page, a terminal grid) and never reads `focused`,
    /// `caret_visible` or `phase`: having the keyboard changes nothing it
    /// paints, so the frames it does not change replay its picture too.
    #[must_use]
    pub fn cached_while_focused(mut self, version: u64) -> Self {
        self.element.cached = Some(version);
        self.element.focus_blind = true;
        self
    }
}

impl View for CustomView {
    type Arity = Single;

    fn render_into(&self, _ctx: &Context, out: &mut NodeList) {
        out.push(RenderNode::leaf(if crate::view::print_enabled() {
            format!("Custom({})", self.element.element().name())
        } else {
            String::new()
        }));
        // outside a pass (a decorative render) there is no identity to
        // key events on — the box still paints, it just answers nothing
        let path = motor::identity::cursor_scope().unwrap_or_default();
        if !path.is_empty() {
            // the registration says "this box is on screen": a focused
            // hatch keeps the keyboard while it is, and loses it the
            // pass it leaves (the same truth the fields live by)
            crate::reconciler::attribute_custom(
                path.clone(),
                self.element.element().accepts_keys(),
            );
        }
        out.push_layout(LayoutNode::Custom {
            path,
            element: self.element.clone(),
        });
    }
}

/// A box the app owns: it measures, paints and (with the trait's other
/// answers) listens.
///
/// ```ignore
/// custom(CodeSurface { document: doc.clone(), state })
/// ```
#[cfg(feature = "canvas")]
pub fn custom(element: impl CustomElement) -> CustomView {
    CustomView {
        element: Custom::new(element),
    }
}

/// A box the app only PAINTS — the short door, for a chart, a sparkline,
/// a badge no modifier can express. It fills what the parent proposes;
/// `.frame(…)` pins it.
///
/// ```ignore
/// canvas(|ctx, p| {
///     let size = ctx.size();
///     p.fill_rounded(Rect { origin: Point::ZERO, size }, ink, 6.0);
/// })
/// ```
#[cfg(feature = "canvas")]
pub fn canvas(paint: impl Fn(&PaintCtx, &mut Painter) + 'static) -> CustomView {
    custom(Painting(paint))
}

/// The closure adapter behind [`canvas`].
struct Painting<F>(F);

impl<F: Fn(&PaintCtx, &mut Painter) + 'static> CustomElement for Painting<F> {
    fn paint(&self, ctx: &PaintCtx, painter: &mut Painter) {
        (self.0)(ctx, painter);
    }

    // a canvas has no measure of its own: it takes what it is proposed
    fn stable_measure(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "canvas"
    }
}

#[cfg(all(test, feature = "canvas"))]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::layout::{Axis, CrossAlign, DrawCommand, LayoutNode, Proposal};
    use crate::runtime::Runtime;
    use crate::state_ext::StateExt;
    use crate::text_input::EditCommand;
    use crate::view::{Component, Either};
    use motor::state::State;

    /// A surface that fills itself and remembers what it was told.
    struct Bar {
        color: Color,
        seen: Rc<Cell<Option<(Rect, FontSpec, Color)>>>,
    }

    impl Bar {
        fn new(color: Color) -> (Bar, PaintObservation) {
            let seen = Rc::new(Cell::new(None));
            (
                Bar {
                    color,
                    seen: Rc::clone(&seen),
                },
                seen,
            )
        }
    }

    impl CustomElement for Bar {
        fn paint(&self, ctx: &PaintCtx, painter: &mut Painter) {
            self.seen
                .set(Some((ctx.visible, painter.font(), painter.ink())));
            painter.fill(ctx.bounds(), self.color);
        }

        fn name(&self) -> &str {
            "bar"
        }
    }

    fn node(element: impl CustomElement) -> LayoutNode {
        LayoutNode::Custom {
            path: "surface".into(),
            element: Custom::new(element),
        }
    }

    fn fills(display: &crate::layout::DisplayList) -> Vec<Rect> {
        display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::FillRect { rect, .. } => Some(*rect),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_surface_takes_the_room_it_is_offered() {
        let (bar, _) = Bar::new(Color::FILL);
        let result = layout_root(&node(bar), 200.0, 90.0);
        assert_eq!(
            result.size,
            Size {
                width: 200.0,
                height: 90.0
            }
        );
        assert_eq!(
            fills(&result.display),
            vec![Rect {
                origin: Point::ZERO,
                size: Size {
                    width: 200.0,
                    height: 90.0
                }
            }],
            "the default measure answers the whole proposal"
        );
    }

    #[test]
    fn a_surface_measures_itself_when_it_wants_to() {
        // a document knows its own extent: lines times the row step
        struct Document;
        impl CustomElement for Document {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn measure(&self, proposal: Proposal, metrics: &Metrics) -> Size {
                Size {
                    width: proposal.width.unwrap_or(0.0),
                    height: metrics.line_height() * 12.0,
                }
            }
        }
        let result = layout_root(&node(Document), 300.0, 900.0);
        assert_eq!(result.size.height, crate::layout::LINE_H * 12.0);
    }

    #[test]
    fn a_kept_picture_paints_again_with_the_newest_frame_of_its_feed() {
        // an element records its picture once, then replays it at its
        // box for every new frame of a video, the frame swapped in
        let key = crate::image_engine::FeedKey::new(7);
        let frame = |generation: u64| ImageSource::feed(key, generation, (1, 1), vec![0u8; 4]);
        let generations = |display: &DisplayList| -> Vec<(Rect, u64)> {
            display
                .iter()
                .filter_map(|command| match command {
                    DrawCommand::Image {
                        rect,
                        source: ImageSource::Feed { generation, .. },
                        ..
                    } => Some((*rect, *generation)),
                    _ => None,
                })
                .collect()
        };
        let size = Size {
            width: 40.0,
            height: 30.0,
        };
        let bounds = Rect {
            origin: Point::ZERO,
            size,
        };
        let at = Rect {
            origin: Point { x: 10.0, y: 20.0 },
            size,
        };
        let mut display = DisplayList::default();
        let mut kept = DisplayList::default();
        let mut painter = Painter::new(&mut display, at.origin, FontSpec::DEFAULT, Color::FILL);
        {
            let mut recorder = painter.recorder(&mut kept);
            recorder.fill(bounds, Color::FILL);
            recorder.image(bounds, frame(1));
        }
        painter.draw_list_swapping(&kept, |source| {
            matches!(source, ImageSource::Feed { .. }).then(|| frame(5))
        });
        assert_eq!(
            generations(&kept),
            vec![(bounds, 1)],
            "the kept picture is recorded at the origin"
        );
        assert_eq!(
            generations(&display),
            vec![(at, 5)],
            "and painted at the box with the newest frame"
        );
        assert_eq!(fills(&display), vec![at]);
    }

    #[test]
    fn the_paint_lands_where_the_parent_put_the_box() {
        // local coordinates go in, layout coordinates come out
        let (bar, _) = Bar::new(Color::FILL);
        let stack = LayoutNode::Stack {
            axis: Axis::Vertical,
            spacing: 0.0,
            align: CrossAlign::Start,
            children: vec![
                LayoutNode::Frame {
                    width: None,
                    height: Some(30.0),
                    align: CrossAlign::Center,
                    vertical: CrossAlign::Center,
                    child: Box::new(LayoutNode::Spacer),
                },
                node(bar),
            ],
            hints: Default::default(),
            action: None,
        };
        let result = layout_root(&stack, 120.0, 100.0);
        assert_eq!(fills(&result.display)[0].origin, Point { x: 0.0, y: 30.0 });
    }

    #[test]
    fn a_surface_cannot_paint_outside_its_box() {
        // whatever the app draws, the clip pair around it is the
        // framework's — an overflowing element damages nobody
        struct Overflow;
        impl CustomElement for Overflow {
            fn paint(&self, _ctx: &PaintCtx, painter: &mut Painter) {
                painter.fill(
                    Rect {
                        origin: Point { x: -50.0, y: -50.0 },
                        size: Size {
                            width: 500.0,
                            height: 500.0,
                        },
                    },
                    Color::FILL,
                );
            }
        }
        let result = layout_root(&node(Overflow), 80.0, 40.0);
        let commands: Vec<_> = result.display.iter().cloned().collect();
        assert!(
            matches!(
                commands.first(),
                Some(DrawCommand::PushClip { rect, .. }) if *rect == Rect {
                    origin: Point::ZERO,
                    size: Size { width: 80.0, height: 40.0 },
                }
            ),
            "the box clips itself: {commands:?}"
        );
        assert!(
            matches!(commands.last(), Some(DrawCommand::PopClip)),
            "and closes what it opened: {commands:?}"
        );
    }

    #[test]
    fn the_visible_rect_is_what_the_clip_lets_through() {
        // a tall surface inside a scroll region hears how much of it
        // shows — the contract that keeps a long document cheap
        let (bar, seen) = Bar::new(Color::FILL);
        let scroll = LayoutNode::Scroll {
            commanded: None,
            axes: crate::layout::ScrollAxes::Vertical,
            fill: false,
            indicators: crate::layout::ScrollIndicators::Visible,
            path: None,
            target: None,
            child: Box::new(LayoutNode::Frame {
                width: None,
                height: Some(400.0),
                align: CrossAlign::Center,
                vertical: CrossAlign::Center,
                child: Box::new(node(bar)),
            }),
        };
        layout_root(&scroll, 100.0, 60.0);
        let (visible, _, _) = seen.get().expect("the surface painted");
        assert_eq!(visible.origin, Point::ZERO);
        assert_eq!(visible.size.height, 60.0, "one viewport of the 400");
    }

    #[test]
    fn the_box_inherits_the_ink_and_the_font() {
        // `.foreground_color` and `.font_size` above the box reach the
        // app's own text, exactly as they reach a text(…)
        #[derive(Clone)]
        struct Screen {
            seen: Rc<Cell<Option<(Rect, FontSpec, Color)>>>,
            color: Color,
        }
        impl Component for Screen {
            fn body(self) -> impl View {
                use crate::ext::ViewExt;
                custom(Bar {
                    color: Color::FILL,
                    seen: self.seen,
                })
                .foreground_color(self.color)
                .font_size(9.0)
            }
        }
        let seen = Rc::new(Cell::new(None));
        let ink = Color::hex(0x3B82F6);
        let runtime = Runtime::new();
        let view = Screen {
            seen: Rc::clone(&seen),
            color: ink,
        };
        runtime.layout(
            &view,
            Proposal {
                width: Some(50.0),
                height: Some(20.0),
            },
        );
        let (_, font, painted) = seen.get().expect("the surface painted");
        assert_eq!(font.size, 9.0);
        assert_eq!(painted, ink);
    }

    #[test]
    fn the_printed_tree_names_the_element() {
        #[derive(Clone)]
        struct Screen;
        impl Component for Screen {
            fn body(self) -> impl View {
                canvas(|ctx, painter| painter.fill(ctx.bounds(), Color::FILL))
            }
        }
        let runtime = Runtime::new();
        assert!(
            runtime.render(&Screen).contains("Custom(canvas)"),
            "{}",
            runtime.render(&Screen)
        );
    }

    #[test]
    fn a_surface_lowers_to_one_canvas_island() {
        // the element mode cannot express what the app paints: the box
        // becomes a canvas, and the subtree under it is PIXELS
        #[derive(Clone)]
        struct Screen;
        impl Component for Screen {
            fn body(self) -> impl View {
                use crate::ext::ViewExt;
                canvas(|ctx, painter| painter.fill(ctx.bounds(), Color::hex(0x3B82F6)))
                    .frame(40.0, 20.0)
            }
        }
        let runtime = Runtime::new();
        let size = Size {
            width: 60.0,
            height: 40.0,
        };
        let mount = runtime.dom_frame(&Screen, size);
        let canvases = mount
            .iter()
            .filter(|patch| {
                matches!(
                    patch,
                    crate::dom::DomPatch::Create {
                        kind: crate::dom::CreateKind::Canvas,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(canvases, 1, "one surface, one canvas: {mount:?}");
        let islands = runtime.dom_islands(1);
        assert_eq!(islands.len(), 1);
        assert!(
            islands[0]
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] > 0),
            "the island carries the app's ink"
        );
        // a second frame with nothing changed asks for no pixels
        assert!(runtime.dom_frame(&Screen, size).is_empty());
        assert!(
            runtime.dom_islands(1).is_empty(),
            "unchanged pixels never re-raster"
        );
    }

    /// A surface that writes down every event it is told about.
    struct Recorder {
        log: Rc<std::cell::RefCell<Vec<ElementEvent>>>,
        takes_wheel: Rc<Cell<bool>>,
    }

    impl Recorder {
        fn new(log: &Rc<std::cell::RefCell<Vec<ElementEvent>>>) -> Recorder {
            Recorder {
                log: Rc::clone(log),
                takes_wheel: Rc::new(Cell::new(false)),
            }
        }
    }

    impl CustomElement for Recorder {
        fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}

        fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> Response {
            self.log.borrow_mut().push(event.clone());
            match event {
                ElementEvent::Wheel { .. } if !self.takes_wheel.get() => Response::ignored(),
                _ => Response::handled(),
            }
        }
    }

    #[test]
    fn a_press_hands_the_box_the_pointer_until_the_release() {
        // the drag leaves the frame and keeps arriving: selecting text
        // past the edge is ONE gesture
        #[derive(Clone)]
        struct Screen {
            log: Rc<std::cell::RefCell<Vec<ElementEvent>>>,
        }
        impl Component for Screen {
            fn body(self) -> impl View {
                use crate::ext::ViewExt;
                custom(Recorder::new(&self.log))
                    .frame(80.0, 40.0)
                    .padding_length(10.0)
            }
        }
        let log = Rc::new(std::cell::RefCell::new(Vec::new()));
        let runtime = Runtime::new();
        let view = Screen {
            log: Rc::clone(&log),
        };
        runtime.layout(
            &view,
            Proposal {
                width: Some(200.0),
                height: Some(100.0),
            },
        );

        assert!(
            runtime.pointer_pressed(20.0, 20.0),
            "the press lands in the box"
        );
        runtime.pointer_moved(300.0, 300.0, false);
        assert_eq!(
            runtime.pointer_released(300.0, 300.0),
            None,
            "no action fires under it"
        );
        let seen = log.borrow().clone();
        assert_eq!(
            seen,
            vec![
                ElementEvent::PointerDown {
                    at: Point { x: 10.0, y: 10.0 },
                    clicks: 1,
                    modifiers: crate::action::Modifiers::NONE,
                },
                ElementEvent::PointerMoved {
                    at: Point { x: 290.0, y: 290.0 },
                    pressed: true,
                    modifiers: crate::action::Modifiers::NONE,
                },
                ElementEvent::PointerUp {
                    at: Point { x: 290.0, y: 290.0 }
                },
            ],
            "local coordinates, and the drag survives leaving the box"
        );
    }

    #[test]
    fn a_press_on_the_box_never_reaches_what_is_under_it() {
        #[derive(Clone)]
        struct Screen {
            fired: Rc<Cell<bool>>,
        }
        impl Component for Screen {
            fn body(self) -> impl View {
                let fired = Rc::clone(&self.fired);
                crate::zstack!(
                    crate::views::button(crate::views::text("under"), move || fired.set(true)),
                    canvas(|ctx, painter| painter.fill(ctx.bounds(), Color::FILL)),
                )
            }
        }
        let fired = Rc::new(Cell::new(false));
        let runtime = Runtime::new();
        let view = Screen {
            fired: Rc::clone(&fired),
        };
        runtime.layout(
            &view,
            Proposal {
                width: Some(120.0),
                height: Some(60.0),
            },
        );
        runtime.pointer_pressed(60.0, 30.0);
        runtime.pointer_released(60.0, 30.0);
        assert!(!fired.get(), "the box owns its own frame");
    }

    #[test]
    fn an_ignored_wheel_falls_through_to_the_region() {
        #[derive(Clone)]
        struct Scrolled {
            log: Rc<std::cell::RefCell<Vec<ElementEvent>>>,
            takes_wheel: Rc<Cell<bool>>,
        }
        impl Component for Scrolled {
            fn body(self) -> impl View {
                use crate::ext::ViewExt;
                let (log, takes_wheel) = (self.log, self.takes_wheel);
                crate::views::list(
                    vec![0usize],
                    |row| row.to_string(),
                    move |_| {
                        custom(Recorder {
                            log: Rc::clone(&log),
                            takes_wheel: Rc::clone(&takes_wheel),
                        })
                        .frame(60.0, 400.0)
                    },
                )
            }
        }
        let log = Rc::new(std::cell::RefCell::new(Vec::new()));
        let takes_wheel = Rc::new(Cell::new(false));
        let runtime = Runtime::new();
        let view = Scrolled {
            log: Rc::clone(&log),
            takes_wheel: Rc::clone(&takes_wheel),
        };
        runtime.layout(
            &view,
            Proposal {
                width: Some(60.0),
                height: Some(80.0),
            },
        );

        // the box ignores the wheel: the list around it scrolls
        assert!(
            runtime.wheel(30.0, 40.0, 0.0, -20.0),
            "the region took the turn"
        );
        assert!(matches!(
            log.borrow().last(),
            Some(ElementEvent::Wheel { .. })
        ));
        assert_eq!(runtime.scroll_offset("Scrolled").y, 20.0);

        // the box that takes it stops it there
        takes_wheel.set(true);
        assert!(runtime.wheel(30.0, 40.0, 0.0, -20.0));
        assert_eq!(
            runtime.scroll_offset("Scrolled").y,
            20.0,
            "what the box takes never reaches the region"
        );
    }

    #[test]
    fn a_box_that_slides_under_the_pointer_does_not_take_the_wheel() {
        #[derive(Clone)]
        struct Page {
            log: Rc<std::cell::RefCell<Vec<ElementEvent>>>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                use crate::ext::ViewExt;
                let log = self.log;
                crate::views::scroll(crate::vstack!(
                    crate::views::text("above").frame(60.0, 100.0),
                    custom(Recorder {
                        log,
                        takes_wheel: Rc::new(Cell::new(true))
                    })
                    .frame(60.0, 100.0),
                    crate::views::text("below").frame(60.0, 1000.0),
                ))
            }
        }
        let log = Rc::new(std::cell::RefCell::new(Vec::new()));
        let runtime = Runtime::new();
        let view = Page {
            log: Rc::clone(&log),
        };
        let proposal = Proposal {
            width: Some(60.0),
            height: Some(80.0),
        };
        runtime.layout(&view, proposal);

        // the page scrolls a box that takes the wheel under the pointer
        assert!(runtime.wheel(30.0, 40.0, 0.0, -100.0));
        runtime.layout(&view, proposal);
        assert!(runtime.wheel(30.0, 40.0, 0.0, -20.0));
        assert!(
            log.borrow().is_empty(),
            "the gesture is the page's: the box hears nothing"
        );
        assert_eq!(runtime.scroll_offset("Page").y, 120.0);

        // the gesture ends, the page comes back, and the box under the
        // pointer has the first turn again
        runtime.wheel_tick();
        runtime.wheel_tick();
        runtime.set_scroll_offset("Page", Point { x: 0.0, y: 100.0 });
        runtime.layout(&view, proposal);
        assert!(runtime.wheel(30.0, 40.0, 0.0, -20.0));
        assert!(matches!(
            log.borrow().last(),
            Some(ElementEvent::Wheel { .. })
        ));
        assert_eq!(runtime.scroll_offset("Page").y, 100.0, "the box took it");
    }

    #[test]
    fn a_free_move_reaches_the_box_unpressed() {
        #[derive(Clone)]
        struct Screen {
            log: Rc<std::cell::RefCell<Vec<ElementEvent>>>,
        }
        impl Component for Screen {
            fn body(self) -> impl View {
                custom(Recorder::new(&self.log))
            }
        }
        let log = Rc::new(std::cell::RefCell::new(Vec::new()));
        let runtime = Runtime::new();
        let view = Screen {
            log: Rc::clone(&log),
        };
        runtime.layout(
            &view,
            Proposal {
                width: Some(40.0),
                height: Some(40.0),
            },
        );
        runtime.pointer_moved(12.0, 8.0, false);
        assert_eq!(
            log.borrow().last(),
            Some(&ElementEvent::PointerMoved {
                at: Point { x: 12.0, y: 8.0 },
                pressed: false,
                modifiers: crate::action::Modifiers::NONE,
            })
        );
        runtime.pointer_exited();
        assert_eq!(log.borrow().last(), Some(&ElementEvent::PointerExited));
    }

    /// A box hears the pointer leave for ANOTHER view, not only for the
    /// window's edge: a hover it keeps for itself would otherwise stay lit
    /// after the hand moved on to a neighbour. Once per departure, and the
    /// way back in is an ordinary move.
    #[test]
    fn a_move_onto_a_neighbour_tells_the_box_the_pointer_left() {
        #[derive(Clone)]
        struct Screen {
            log: Rc<std::cell::RefCell<Vec<ElementEvent>>>,
        }
        impl Component for Screen {
            fn body(self) -> impl View {
                use crate::ext::ViewExt;
                crate::hstack!(
                    custom(Recorder::new(&self.log)).frame(40.0, 40.0),
                    crate::views::text("next").frame(40.0, 40.0).on_click(|| {}),
                    crate::views::spacer().frame(40.0, 40.0),
                )
                .spacing(0.0)
            }
        }
        let log = Rc::new(std::cell::RefCell::new(Vec::new()));
        let runtime = Runtime::new();
        let view = Screen {
            log: Rc::clone(&log),
        };
        runtime.layout(
            &view,
            Proposal {
                width: Some(120.0),
                height: Some(40.0),
            },
        );
        let exits = || {
            log.borrow()
                .iter()
                .filter(|event| **event == ElementEvent::PointerExited)
                .count()
        };
        runtime.pointer_moved(12.0, 8.0, false);
        assert!(matches!(
            log.borrow().last(),
            Some(ElementEvent::PointerMoved { .. })
        ));
        // onto the neighbour target
        runtime.pointer_moved(52.0, 8.0, false);
        assert_eq!(log.borrow().last(), Some(&ElementEvent::PointerExited));
        assert_eq!(exits(), 1);
        // moving about on the neighbour tells the box nothing more
        runtime.pointer_moved(60.0, 20.0, false);
        assert_eq!(exits(), 1, "once per departure");
        // back in, and out again onto bare glass
        runtime.pointer_moved(12.0, 8.0, false);
        assert!(matches!(
            log.borrow().last(),
            Some(ElementEvent::PointerMoved { .. })
        ));
        runtime.pointer_moved(100.0, 8.0, false);
        assert_eq!(log.borrow().last(), Some(&ElementEvent::PointerExited));
        assert_eq!(exits(), 2);
    }

    /// PAIN-88: a painted scene has no views inside it, and the choice
    /// it asks for is always about a POINT. The box opens the menu
    /// itself, in its own coordinates, and what opens is the scene's
    /// own menu — same rows, same dismiss, same row firing on the down.
    #[test]
    fn a_painted_box_opens_a_menu_at_the_point_it_was_touched() {
        #[derive(Clone)]
        struct Canvas {
            minted: Rc<std::cell::RefCell<Vec<&'static str>>>,
        }

        impl CustomElement for Canvas {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}

            fn name(&self) -> &str {
                "canvas"
            }

            fn event(&self, event: &ElementEvent, ctx: &EventCtx) -> Response {
                let ElementEvent::PointerDown { at, .. } = event else {
                    return Response::ignored();
                };
                let concept = Rc::clone(&self.minted);
                let instance = Rc::clone(&self.minted);
                ctx.open_menu(
                    *at,
                    vec![
                        crate::views::menu_item("Concept", move || {
                            concept.borrow_mut().push("concept")
                        }),
                        crate::views::menu_divider(),
                        crate::views::menu_item("Instance", move || {
                            instance.borrow_mut().push("instance")
                        }),
                    ],
                );
                Response::handled()
            }
        }

        #[derive(Clone)]
        struct Screen {
            minted: Rc<std::cell::RefCell<Vec<&'static str>>>,
        }

        impl Component for Screen {
            fn body(self) -> impl View {
                // inset, so the box's own point is NOT the scene's
                use crate::ext::ViewExt as _;
                custom(Canvas {
                    minted: Rc::clone(&self.minted),
                })
                .padding_length(20.0)
            }
        }

        let minted = Rc::new(std::cell::RefCell::new(Vec::new()));
        let screen = Screen {
            minted: Rc::clone(&minted),
        };
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let runtime = Runtime::new();
        let rows = |display: &crate::layout::DisplayList| {
            display
                .iter()
                .filter_map(|command| match command {
                    DrawCommand::TextLine {
                        content, origin, ..
                    } => Some((content.to_string(), *origin)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        assert!(
            rows(&runtime.display_frame(&screen, size)).is_empty(),
            "nothing is open"
        );

        // a press at (50, 40) of the scene is (30, 20) of the box
        runtime.pointer_clicked(50.0, 40.0, 1, false);
        runtime.pointer_released(50.0, 40.0);
        let open = rows(&runtime.display_frame(&screen, size));
        let first = open
            .iter()
            .find(|(label, _)| label == "Concept")
            .expect("the menu paints its rows")
            .1;
        assert!(open.iter().any(|(label, _)| label == "Instance"));
        assert!(
            first.x > 50.0 && first.y > 40.0,
            "the rows sit inside a menu that begins at the point: {first:?}",
        );

        // a press ANYWHERE while it is open closes it, and the box under
        // it never hears that press — AppKit's own manners
        runtime.pointer_clicked(250.0, 170.0, 1, false);
        runtime.pointer_released(250.0, 170.0);
        assert!(
            rows(&runtime.display_frame(&screen, size)).is_empty(),
            "closed"
        );
        assert!(minted.borrow().is_empty(), "and nothing fired");

        // the same gesture 30pt to the right opens the menu 30pt to the
        // right: the point the box handed over was its OWN, and it
        // landed where the hand was in the SCENE
        runtime.pointer_clicked(80.0, 40.0, 1, false);
        runtime.pointer_released(80.0, 40.0);
        let moved = rows(&runtime.display_frame(&screen, size));
        let second = moved
            .iter()
            .find(|(label, _)| label == "Concept")
            .expect("the second menu paints")
            .1;
        assert_eq!(second.x - first.x, 30.0);
        assert_eq!(second.y, first.y);

        // a press on the row fires it — on the DOWN, as a menu does
        runtime.pointer_clicked(second.x + 2.0, second.y + 2.0, 1, false);
        assert_eq!(&*minted.borrow(), &["concept"]);
        assert!(
            rows(&runtime.display_frame(&screen, size)).is_empty(),
            "and the menu is gone with it",
        );
    }

    /// The pointer's fourth sentence: over a grid of cells it is the fat
    /// cross, and one box is still several surfaces — the sheet's own
    /// gutter is not its cells.
    #[test]
    fn a_grid_of_cells_answers_the_cross_and_its_gutter_the_arrow() {
        struct Sheet;
        impl CustomElement for Sheet {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn name(&self) -> &str {
                "sheet"
            }
            fn cursor(&self, at: Point, _visible: Rect) -> Option<crate::layout::Cursor> {
                Some(if at.x < 40.0 {
                    crate::layout::Cursor::Arrow
                } else {
                    crate::layout::Cursor::Cell
                })
            }
        }

        #[derive(Clone, Copy)]
        struct Screen;
        impl Component for Screen {
            fn body(self) -> impl View {
                custom(Sheet)
            }
        }

        let runtime = Runtime::new();
        runtime.layout(
            &Screen,
            Proposal {
                width: Some(200.0),
                height: Some(100.0),
            },
        );

        runtime.pointer_moved(120.0, 50.0, false);
        assert_eq!(runtime.hovered_cursor(), Some(crate::layout::Cursor::Cell));

        runtime.pointer_moved(12.0, 50.0, false);
        assert_eq!(
            runtime.hovered_cursor(),
            Some(crate::layout::Cursor::Arrow),
            "the row numbers are chrome, and they are in the same box",
        );
    }

    /// A frame's grip holds the pointer from the press to the release, and
    /// it names the cursor the whole way — past its own edge too. The edge a
    /// grip drags trails the hand: a clamp stops the frame, and the next
    /// layout moves it a beat later. A resizer that turned into whatever lay
    /// under the hand the moment the hand outran the grip would say the drag
    /// had let go while it had not; the split's seam has always kept its
    /// resizer, and a box's grip now keeps its own. A box that says nothing
    /// there leaves the question to the box under the hand.
    #[test]
    fn a_box_holding_the_pointer_names_the_cursor_past_its_edge() {
        /// A 12pt grip; `reach` says whether it answers past its frame.
        struct Grip {
            reach: bool,
        }
        impl CustomElement for Grip {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn name(&self) -> &str {
                "grip"
            }
            fn event(&self, _event: &ElementEvent, _ctx: &EventCtx) -> Response {
                Response::handled()
            }
            fn cursor(&self, at: Point, _visible: Rect) -> Option<crate::layout::Cursor> {
                let inside = (0.0..=12.0).contains(&at.x) && (0.0..=12.0).contains(&at.y);
                (inside || self.reach).then_some(crate::layout::Cursor::ResizeUpLeftDownRight)
            }
        }
        struct Cells;
        impl CustomElement for Cells {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn name(&self) -> &str {
                "cells"
            }
            fn cursor(&self, _at: Point, _visible: Rect) -> Option<crate::layout::Cursor> {
                Some(crate::layout::Cursor::Cell)
            }
        }
        #[derive(Clone, Copy)]
        struct Screen {
            reach: bool,
        }
        impl Component for Screen {
            fn body(self) -> impl View {
                use crate::ext::ViewExt;
                // the grip over the middle of the cells: (94, 44) to (106, 56)
                crate::zstack!(
                    custom(Cells),
                    custom(Grip { reach: self.reach }).frame(12.0, 12.0)
                )
            }
        }
        use crate::layout::Cursor::{Cell, ResizeUpLeftDownRight as Corner};

        for reach in [true, false] {
            let runtime = Runtime::new();
            let screen = Screen { reach };
            runtime.layout(
                &screen,
                Proposal {
                    width: Some(200.0),
                    height: Some(100.0),
                },
            );

            runtime.pointer_moved(100.0, 50.0, false);
            assert_eq!(runtime.hovered_cursor(), Some(Corner), "over the grip");
            runtime.pointer_moved(150.0, 80.0, false);
            assert_eq!(
                runtime.hovered_cursor(),
                Some(Cell),
                "a free hand: the box under it"
            );

            runtime.pointer_moved(100.0, 50.0, false);
            runtime.pointer_pressed(100.0, 50.0);
            runtime.pointer_moved(150.0, 80.0, false);
            let held = if reach { Corner } else { Cell };
            assert_eq!(
                runtime.hovered_cursor(),
                Some(held),
                "held past the edge (reach: {reach})"
            );

            runtime.pointer_released(150.0, 80.0);
            assert_eq!(
                runtime.hovered_cursor(),
                Some(Cell),
                "let go: the box under the hand again"
            );
        }
    }

    /// Only the box the hand REACHES names the cursor. A frame says nothing of
    /// what covers it — a button floating over a text box, the header a
    /// scrolled page slides under, a menu opened over the text — and the box
    /// under each of them answered for it: the same button wore the hand beside
    /// the text and the I-beam on top of it.
    #[test]
    fn only_the_box_the_hand_reaches_names_the_cursor() {
        /// Text wherever it is asked; a press opens a menu on it.
        struct Prose;
        impl CustomElement for Prose {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn name(&self) -> &str {
                "prose"
            }
            fn cursor(&self, _at: Point, _visible: Rect) -> Option<crate::layout::Cursor> {
                Some(crate::layout::Cursor::Text)
            }
            fn event(&self, event: &ElementEvent, ctx: &EventCtx) -> Response {
                let ElementEvent::PointerDown { at, .. } = event else {
                    return Response::ignored();
                };
                ctx.open_menu(*at, vec![crate::views::menu_item("Copy", || {})]);
                Response::handled()
            }
        }
        #[derive(Clone, Copy)]
        struct Screen;
        impl Component for Screen {
            fn body(self) -> impl View {
                use crate::ext::ViewExt;
                use crate::views::{button, text};
                let button = |label: &'static str| button(text(label), || {});
                crate::vstack!(
                    button("Header").id("header").frame(200.0, 40.0),
                    crate::views::scroll(custom(Prose).frame(200.0, 400.0).overlay(
                        crate::layout::UnitPoint::TOP,
                        button("Copy").id("copy").frame(60.0, 30.0),
                    )),
                )
            }
        }
        use crate::layout::Cursor::Text;
        let center = |rect: Rect| {
            (
                rect.origin.x + rect.size.width / 2.0,
                rect.origin.y + rect.size.height / 2.0,
            )
        };
        let hit = |laid: &crate::layout::LayoutResult, name: &str| {
            let found = laid.hits.iter().find(|(path, _)| path.contains(name));
            found.map(|(_, rect)| *rect).expect(name)
        };

        let runtime = Runtime::new();
        let size = Size {
            width: 200.0,
            height: 200.0,
        };
        let laid = runtime.layout(&Screen, Proposal::exact(size));
        let prose = laid.customs[0].frame;

        let (x, y) = center(hit(&laid, "copy"));
        runtime.pointer_moved(x, y, false);
        assert!(prose.contains(x, y), "the button floats over the text");
        assert_eq!(
            runtime.hovered_cursor(),
            None,
            "the button's own rule, not the text's"
        );
        assert!(
            runtime.interaction().hovered.is_some(),
            "and that rule is the hand"
        );
        runtime.pointer_moved(x, y + 40.0, false);
        assert_eq!(
            runtime.hovered_cursor(),
            Some(Text),
            "beside the button: the text"
        );

        // the page slides under the header, and the text's frame with it
        let region = laid.scrolls[0].path.clone();
        runtime.set_scroll_offset(&region, Point { x: 0.0, y: 100.0 });
        let laid = runtime.layout(&Screen, Proposal::exact(size));
        let (x, y) = center(hit(&laid, "header"));
        assert!(
            laid.customs[0].frame.contains(x, y),
            "the text's frame runs under the header"
        );
        runtime.pointer_moved(x, y, false);
        assert_eq!(
            runtime.hovered_cursor(),
            None,
            "the scroller clipped the text away from it"
        );

        // a menu opened over the text covers it
        let (x, y) = (40.0, 150.0);
        runtime.pointer_moved(x, y, false);
        assert_eq!(runtime.hovered_cursor(), Some(Text));
        runtime.pointer_clicked(x, y, 1, false);
        runtime.pointer_released(x, y);
        let laid = runtime.layout(&Screen, Proposal::exact(size));
        let menu = laid
            .overlays
            .iter()
            .find(|overlay| overlay.path == crate::layout::MENU_PATH)
            .expect("the menu is open")
            .frame;
        let (x, y) = center(menu);
        assert!(
            laid.customs[0].frame.contains(x, y),
            "the menu lies over the text"
        );
        runtime.pointer_moved(x, y, false);
        assert_eq!(
            runtime.hovered_cursor(),
            None,
            "over the menu the text says nothing"
        );
    }

    /// A box that is chrome leaves the keyboard where it was: a grip is
    /// pressed, dragged and let go beside the field the reader is typing
    /// into, and the field keeps the keys — the manners the framework's own
    /// seam and scroll thumb have. A plain box still drops them, the way a
    /// click on a page leaves a field.
    #[test]
    fn a_press_on_chrome_leaves_the_keyboard_where_it_was() {
        struct Grip {
            chrome: bool,
        }
        impl CustomElement for Grip {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn name(&self) -> &str {
                "grip"
            }
            fn event(&self, _event: &ElementEvent, _ctx: &EventCtx) -> Response {
                Response::handled()
            }
            fn leaves_keyboard(&self) -> bool {
                self.chrome
            }
        }
        #[derive(Clone)]
        struct Screen {
            editor: MiniEditor,
        }
        impl Component for Screen {
            fn body(self) -> impl View {
                use crate::ext::ViewExt;
                // the editor on 0..40, the chrome on 40..46, a plain box on 46..52
                crate::vstack!(
                    custom(self.editor).frame(200.0, 40.0),
                    custom(Grip { chrome: true }).frame(200.0, 6.0),
                    custom(Grip { chrome: false }).frame(200.0, 6.0),
                )
                .spacing(0.0)
            }
        }
        let editor = MiniEditor::default();
        let runtime = Runtime::new();
        let screen = Screen {
            editor: editor.clone(),
        };
        runtime.layout(
            &screen,
            Proposal {
                width: Some(200.0),
                height: Some(80.0),
            },
        );
        runtime.pointer_pressed(10.0, 20.0);
        runtime.pointer_released(10.0, 20.0);
        let typing = runtime
            .focused()
            .expect("the click handed the editor the keys");
        assert!(runtime.key(EditCommand::Insert("ab".into())).applied);

        runtime.pointer_pressed(100.0, 43.0);
        runtime.pointer_moved(100.0, 70.0, false);
        runtime.pointer_released(100.0, 70.0);
        assert_eq!(
            runtime.focused(),
            Some(typing),
            "the grip let go, the editor kept the keys"
        );
        assert!(
            runtime.key(EditCommand::Insert("c".into())).applied,
            "and the typing goes on"
        );
        assert_eq!(&*editor.text.borrow(), "abc");
        assert_eq!(
            editor.focus_log.borrow().as_slice(),
            &[true],
            "nothing told it the keys left"
        );

        runtime.pointer_pressed(100.0, 49.0);
        runtime.pointer_released(100.0, 49.0);
        assert_eq!(
            runtime.focused(),
            None,
            "a plain box drops them, as a page does"
        );
    }

    /// A move says what the hand HOLDS, so a box can offer before the
    /// hand commits: a symbol under a held command underlines, and the
    /// reader learns the word is a door before pressing it.
    #[test]
    fn a_move_carries_what_the_hand_is_holding() {
        #[derive(Clone)]
        struct Screen {
            log: Rc<std::cell::RefCell<Vec<ElementEvent>>>,
        }
        impl Component for Screen {
            fn body(self) -> impl View {
                custom(Recorder::new(&self.log))
            }
        }
        let held = crate::action::Modifiers {
            command: true,
            ..crate::action::Modifiers::NONE
        };
        let log = Rc::new(std::cell::RefCell::new(Vec::new()));
        let runtime = Runtime::new();
        let view = Screen {
            log: Rc::clone(&log),
        };
        runtime.layout(
            &view,
            Proposal {
                width: Some(40.0),
                height: Some(40.0),
            },
        );
        runtime.pointer_moved(12.0, 8.0, held);
        assert_eq!(
            log.borrow().last(),
            Some(&ElementEvent::PointerMoved {
                at: Point { x: 12.0, y: 8.0 },
                pressed: false,
                modifiers: held,
            })
        );

        // a press keeps the grab, and the drag's moves say it too
        runtime.pointer_clicked(12.0, 8.0, 1, held);
        runtime.pointer_moved(90.0, 90.0, held);
        assert_eq!(
            log.borrow().last(),
            Some(&ElementEvent::PointerMoved {
                at: Point { x: 90.0, y: 90.0 },
                pressed: true,
                modifiers: held,
            }),
            "the grabbed box hears the modifiers outside its own frame"
        );

        // letting go of the key is a move like any other
        runtime.pointer_moved(90.0, 90.0, false);
        assert_eq!(
            log.borrow().last(),
            Some(&ElementEvent::PointerMoved {
                at: Point { x: 90.0, y: 90.0 },
                pressed: true,
                modifiers: crate::action::Modifiers::NONE,
            })
        );
    }

    // MARK: - The keyboard

    /// A box in COMMAND mode: it refuses text, so every bare stroke
    /// walks the ordinary road — and it writes down what each one typed.
    #[derive(Clone, Default)]
    struct Commander {
        seen: KeyObservation,
        pressed: Rc<std::cell::RefCell<Vec<crate::action::Modifiers>>>,
    }

    impl CustomElement for Commander {
        fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}

        fn accepts_keys(&self) -> bool {
            true
        }

        fn takes_text(&self) -> bool {
            false
        }

        fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> Response {
            match event {
                ElementEvent::Key(stroke) => {
                    self.seen
                        .borrow_mut()
                        .push((stroke.pattern.key, stroke.typed));
                    Response::handled()
                }
                ElementEvent::PointerDown { modifiers, .. } => {
                    self.pressed.borrow_mut().push(*modifiers);
                    Response::handled()
                }
                _ => Response::ignored(),
            }
        }
    }

    #[derive(Clone)]
    struct Commanding {
        box_: Commander,
    }

    impl Component for Commanding {
        fn body(self) -> impl View {
            use crate::ext::ViewExt;
            custom(self.box_).frame(200.0, 40.0)
        }
    }

    #[test]
    fn a_press_says_what_the_hand_was_holding() {
        use crate::action::Modifiers;

        let commander = Commander::default();
        let runtime = Runtime::new();
        let view = Commanding {
            box_: commander.clone(),
        };
        runtime.layout(
            &view,
            Proposal {
                width: Some(200.0),
                height: Some(40.0),
            },
        );

        // a plain press: nothing held, and the box can say so in one
        // question instead of four
        runtime.pointer_clicked(10.0, 20.0, 1, Modifiers::NONE);
        assert_eq!(commander.pressed.borrow()[0], Modifiers::NONE);
        assert!(!commander.pressed.borrow()[0].any());

        // command and a click is a jump to a definition in one box and
        // nothing at all in the next: the framework spends none of it
        let command = Modifiers {
            command: true,
            ..Modifiers::NONE
        };
        runtime.pointer_clicked(10.0, 20.0, 1, command);
        assert_eq!(commander.pressed.borrow()[1], command);
        assert!(commander.pressed.borrow()[1].any());

        // shift extends a selection from the caret — the one the
        // framework DOES read, and it still reaches the box
        runtime.pointer_clicked(10.0, 20.0, 1, Modifiers::SHIFT);
        assert_eq!(commander.pressed.borrow()[2], Modifiers::SHIFT);

        // the door the press road carried before it could carry the
        // rest: a bare bool still means shift, and nothing else
        runtime.pointer_clicked(10.0, 20.0, 1, true);
        assert_eq!(commander.pressed.borrow()[3], Modifiers::SHIFT);
        runtime.pointer_clicked(10.0, 20.0, 1, false);
        assert_eq!(commander.pressed.borrow()[4], Modifiers::NONE);
    }

    #[test]
    fn a_box_that_refuses_text_still_hears_what_the_key_typed() {
        use crate::action::{Key, KeyPattern, Stroke};

        let commander = Commander::default();
        let runtime = Runtime::new();
        let view = Commanding {
            box_: commander.clone(),
        };
        runtime.layout(
            &view,
            Proposal {
                width: Some(200.0),
                height: Some(40.0),
            },
        );
        runtime.pointer_pressed(10.0, 20.0);
        runtime.pointer_released(10.0, 20.0);
        assert!(runtime.focused().is_some(), "the box took the keyboard");

        // shift and the digit four. The PATTERN names the key — a four,
        // with shift — and that is what a chord has to match. What it
        // TYPED is a dollar sign, and no table in the app could know
        // that: on another layout a dollar comes off another key.
        let four = KeyPattern {
            shift: true,
            ..KeyPattern::key(Key::Char('4'))
        };
        assert!(runtime.key_stroke(Stroke::new(four, Some('$'))).handled);
        assert_eq!(
            commander.seen.borrow().as_slice(),
            &[(Key::Char('4'), Some('$'))],
            "the key is the key, and the character is the character"
        );

        // a chord types nothing, and the law lives in ONE place: a shell
        // may hand over whatever its platform said under command, and
        // every platform asked under command answers with the key's own
        // character, which would be a lie about what reached the screen
        let chord = KeyPattern {
            shift: true,
            ..KeyPattern::command(Key::Char('4'))
        };
        assert!(runtime.key_stroke(Stroke::new(chord, Some('$'))).handled);
        assert_eq!(
            commander.seen.borrow()[1],
            (Key::Char('4'), None),
            "a chord types nothing"
        );
        let ctrl = KeyPattern {
            shift: true,
            ..KeyPattern::control(Key::Char('4'))
        };
        assert!(runtime.key_stroke(Stroke::new(ctrl, Some('$'))).handled);
        assert_eq!(commander.seen.borrow()[2], (Key::Char('4'), None));

        // and a key the platform gave no character for says so plainly
        assert!(runtime.key_stroke(KeyPattern::key(Key::Down)).handled);
        assert_eq!(commander.seen.borrow()[3], (Key::Down, None));
    }

    /// A one-line editor built from the app's own parts — enough to
    /// prove the keyboard, the clipboard and the input system reach a
    /// box the framework knows nothing about.
    #[derive(Clone, Default)]
    struct MiniEditor {
        text: Rc<std::cell::RefCell<String>>,
        marked: Rc<Cell<Option<(usize, usize)>>>,
        focus_log: Rc<std::cell::RefCell<Vec<bool>>>,
        caret_shown: Rc<Cell<bool>>,
    }

    /// One monospaced column of the deterministic test font.
    const COLUMN: Px = 8.0;

    impl CustomElement for MiniEditor {
        fn paint(&self, ctx: &PaintCtx, _painter: &mut Painter) {
            self.caret_shown.set(ctx.caret_visible);
        }

        fn accepts_keys(&self) -> bool {
            true
        }

        fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> Response {
            match event {
                ElementEvent::Text(text) => {
                    self.marked.set(None);
                    self.text.borrow_mut().push_str(text);
                    Response::handled()
                }
                ElementEvent::Marked { text, .. } => {
                    let start = self.text.borrow().len();
                    self.text.borrow_mut().push_str(text);
                    self.marked.set(Some((start, start + text.len())));
                    Response::handled()
                }
                ElementEvent::Unmark => {
                    self.marked.set(None);
                    Response::handled()
                }
                ElementEvent::Copy => Response::text(self.text.borrow().clone()),
                ElementEvent::Cut => {
                    let text = self.text.replace(String::new());
                    Response::text(text)
                }
                ElementEvent::Key(stroke)
                    if stroke.pattern.key == crate::action::Key::Backspace =>
                {
                    self.text.borrow_mut().pop();
                    Response::handled()
                }
                ElementEvent::Focused(on) => {
                    self.focus_log.borrow_mut().push(*on);
                    Response::handled()
                }
                _ => Response::ignored(),
            }
        }

        fn ime(&self, _metrics: &Metrics) -> Option<ImeContext> {
            let text = self.text.borrow().clone();
            let caret = text.chars().count();
            Some(ImeContext {
                selected: (caret, 0),
                marked: self.marked.get().map(|(start, end)| (start, end - start)),
                caret_rect: Rect {
                    origin: Point {
                        x: caret as Px * COLUMN,
                        y: 0.0,
                    },
                    size: Size {
                        width: 1.5,
                        height: 16.0,
                    },
                },
                text,
            })
        }

        fn ime_index_at(&self, local: Point, _metrics: &Metrics) -> Option<usize> {
            Some((local.x / COLUMN).round().max(0.0) as usize)
        }

        fn ime_rect_for(&self, utf16: usize, _metrics: &Metrics) -> Option<Rect> {
            Some(Rect {
                origin: Point {
                    x: utf16 as Px * COLUMN,
                    y: 0.0,
                },
                size: Size {
                    width: 1.5,
                    height: 16.0,
                },
            })
        }
    }

    #[derive(Clone)]
    struct Editing {
        editor: MiniEditor,
    }

    impl Component for Editing {
        fn body(self) -> impl View {
            use crate::ext::ViewExt;
            crate::vstack!(
                crate::views::text("above"),
                custom(self.editor).frame(200.0, 40.0),
            )
        }
    }

    /// A focused editor at (0, 16) — the click that focused it included.
    fn focused_editor() -> (Runtime, MiniEditor) {
        let editor = MiniEditor::default();
        let runtime = Runtime::new();
        let view = Editing {
            editor: editor.clone(),
        };
        runtime.layout(
            &view,
            Proposal {
                width: Some(200.0),
                height: Some(80.0),
            },
        );
        runtime.pointer_pressed(10.0, 30.0);
        runtime.pointer_released(10.0, 30.0);
        (runtime, editor)
    }

    #[test]
    fn the_keyboard_reaches_the_box_that_asked_for_it() {
        let (runtime, editor) = focused_editor();
        assert_eq!(runtime.focused().as_deref(), Some("Editing/#1"));
        assert_eq!(editor.focus_log.borrow().as_slice(), &[true]);

        // typing, pasting and the commit of a composition are all Text
        assert!(runtime.key(EditCommand::Insert("let ".into())).applied);
        assert!(runtime.key(EditCommand::Insert("x".into())).applied);
        assert_eq!(&*editor.text.borrow(), "let x");

        // the strokes come through the gate's door
        assert!(
            runtime
                .key_stroke(crate::action::KeyPattern::key(
                    crate::action::Key::Backspace
                ))
                .handled
        );
        assert_eq!(&*editor.text.borrow(), "let ");
    }

    #[test]
    fn one_key_has_one_door() {
        // what the box took at the gate never arrives again as an edit,
        // and what the box ignores is the keymap's
        let (runtime, editor) = focused_editor();
        assert!(
            !runtime.key(EditCommand::Backspace).applied,
            "the gate owns the strokes"
        );
        assert!(!runtime.key(EditCommand::Left(false)).applied);
        assert!(editor.text.borrow().is_empty());

        const NEXT: crate::action::ActionId = crate::action::ActionId("test.next");
        let pattern = crate::action::KeyPattern::key(crate::action::Key::Down);
        runtime.bind(pattern, NEXT);
        assert!(
            !runtime.key_stroke(pattern).handled,
            "the editor ignores Down"
        );
        assert_eq!(
            runtime.match_key(&pattern),
            Some(NEXT),
            "so the keymap answers"
        );
    }

    #[test]
    fn the_box_answers_the_input_system() {
        let (runtime, editor) = focused_editor();
        runtime.key(EditCommand::Insert("ab".into()));

        // a live composition, and the marked range comes back
        assert!(
            runtime
                .key(EditCommand::SetMarked {
                    text: "に".into(),
                    caret_utf16: (0, 1)
                })
                .applied
        );
        let snapshot = runtime.ime_snapshot().expect("the box answers");
        assert_eq!(&*snapshot.text, "abに");
        assert!(snapshot.marked.is_some(), "the composition is live");
        // the caret rect crossed from the box's coordinates into the
        // scene's: the box sits under one line of text
        assert_eq!(
            snapshot.caret_rect.origin,
            Point {
                x: 3.0 * COLUMN,
                y: crate::layout::LINE_H
            }
        );
        assert!(runtime.key(EditCommand::Unmark).applied);
        assert!(runtime.ime_snapshot().unwrap().marked.is_none());

        // the questions the input system asks about geometry
        assert_eq!(runtime.ime_index_at(2.0 * COLUMN, 20.0), Some(2));
        assert_eq!(
            runtime.ime_index_at(2.0 * COLUMN, 400.0),
            None,
            "outside the box"
        );
        assert_eq!(
            runtime.ime_rect_for(1).map(|rect| rect.origin),
            Some(Point {
                x: COLUMN,
                y: crate::layout::LINE_H
            })
        );
        assert_eq!(&*editor.text.borrow(), "abに");
    }

    #[test]
    fn a_copy_hands_the_selection_to_the_shell() {
        let (runtime, _) = focused_editor();
        runtime.key(EditCommand::Insert("copy me".into()));
        assert_eq!(
            runtime.key(EditCommand::Copy).output.as_deref(),
            Some("copy me")
        );
        assert_eq!(
            runtime.key(EditCommand::Cut).output.as_deref(),
            Some("copy me")
        );
        assert_eq!(runtime.key(EditCommand::Copy).output.as_deref(), Some(""));
    }

    #[test]
    fn the_caret_blinks_for_the_box_and_the_focus_leaves_with_a_click() {
        let editor = MiniEditor::default();
        let runtime = Runtime::new();
        let view = Editing {
            editor: editor.clone(),
        };
        let proposal = Proposal {
            width: Some(200.0),
            height: Some(80.0),
        };
        runtime.layout(&view, proposal);
        runtime.pointer_pressed(10.0, 30.0);
        runtime.pointer_released(10.0, 30.0);

        assert!(runtime.blink(), "a focused box blinks");
        runtime.layout(&view, proposal);
        assert!(
            !editor.caret_shown.get(),
            "the box paints the phase it was told"
        );
        assert!(runtime.blink());
        runtime.layout(&view, proposal);
        assert!(editor.caret_shown.get());

        // a click above the box (on plain text) drops the keyboard
        runtime.pointer_pressed(10.0, 5.0);
        runtime.pointer_released(10.0, 5.0);
        assert_eq!(runtime.focused(), None);
        assert_eq!(editor.focus_log.borrow().as_slice(), &[true, false]);
    }

    /// The keyboard handed over by an `.auto_focus` beat is heard the way
    /// a click's is: the box that takes it hears `Focused(true)`, and when
    /// the keyboard moves on by the same road the box hears it leave. An
    /// editor starts its caret clock on that word — with the beat road
    /// silent, a file opened from the explorer stood with a still caret
    /// until the first click (2026-09-27).
    #[test]
    fn an_auto_focus_beat_is_heard_by_the_box_it_hands_the_keyboard_to() {
        #[derive(Clone)]
        struct Beating {
            editor: MiniEditor,
        }
        impl Component for Beating {
            fn body(self) -> impl View {
                use crate::ext::ViewExt;
                crate::vstack!(
                    crate::views::text("above"),
                    custom(self.editor).auto_focus(1).frame(200.0, 40.0),
                )
            }
        }
        let editor = MiniEditor::default();
        let runtime = Runtime::new();
        let view = Beating {
            editor: editor.clone(),
        };
        let proposal = Proposal {
            width: Some(200.0),
            height: Some(80.0),
        };
        runtime.layout(&view, proposal);
        let taken = runtime
            .focused()
            .expect("the beat handed the box the keyboard");
        assert_eq!(
            editor.focus_log.borrow().as_slice(),
            &[true],
            "and the box heard it arrive"
        );

        // a re-layout is not a second arrival
        runtime.layout(&view, proposal);
        assert_eq!(editor.focus_log.borrow().as_slice(), &[true]);

        // the keyboard moving on by the focus road is heard leaving too
        runtime.focus("elsewhere");
        assert_ne!(runtime.focused().as_deref(), Some(taken.as_str()));
        assert_eq!(editor.focus_log.borrow().as_slice(), &[true, false]);
    }

    #[test]
    fn a_box_that_does_not_ask_never_takes_the_keyboard() {
        #[derive(Clone)]
        struct Screen {
            log: Rc<std::cell::RefCell<Vec<ElementEvent>>>,
        }
        impl Component for Screen {
            fn body(self) -> impl View {
                custom(Recorder::new(&self.log))
            }
        }
        let log = Rc::new(std::cell::RefCell::new(Vec::new()));
        let runtime = Runtime::new();
        let view = Screen {
            log: Rc::clone(&log),
        };
        runtime.layout(
            &view,
            Proposal {
                width: Some(40.0),
                height: Some(40.0),
            },
        );
        runtime.pointer_pressed(10.0, 10.0);
        runtime.pointer_released(10.0, 10.0);
        assert_eq!(runtime.focused(), None);
        assert!(
            !runtime
                .key_stroke(crate::action::KeyPattern::key(crate::action::Key::Enter))
                .handled,
            "no focus, no keys"
        );
    }

    #[test]
    fn the_keyboard_survives_the_frames_that_follow_the_click() {
        // the shells settle after every event, and the settle releases
        // the input of whatever left the scene. A box the app paints
        // registers no field editor, so the sweep used to take its
        // keyboard on the very next frame — it now says it is here.
        let (runtime, editor) = focused_editor();
        let view = Editing {
            editor: editor.clone(),
        };
        runtime.settle(&view);
        runtime.layout(
            &view,
            Proposal {
                width: Some(200.0),
                height: Some(80.0),
            },
        );
        assert_eq!(runtime.focused().as_deref(), Some("Editing/#1"));
        assert!(
            runtime
                .key(EditCommand::Insert("still here".into()))
                .applied
        );
        assert_eq!(&*editor.text.borrow(), "still here");
    }

    #[test]
    fn a_box_that_leaves_the_scene_gives_the_keyboard_back() {
        #[derive(Clone)]
        struct Screen {
            editor: MiniEditor,
            gone: State<bool>,
        }
        impl Component for Screen {
            fn body(self) -> impl View {
                use crate::ext::ViewExt;
                if self.gone.get() {
                    Either::Second(crate::views::text("the box left"))
                } else {
                    Either::First(custom(self.editor).frame(200.0, 40.0))
                }
            }
        }
        let runtime = Runtime::new();
        let view = Screen {
            editor: MiniEditor::default(),
            gone: State::new(false),
        };
        let proposal = Proposal {
            width: Some(200.0),
            height: Some(80.0),
        };
        runtime.layout(&view, proposal);
        runtime.pointer_pressed(10.0, 10.0);
        runtime.pointer_released(10.0, 10.0);
        assert!(runtime.focused().is_some());

        view.gone.set(true);
        runtime.settle(&view);
        assert_eq!(runtime.focused(), None, "the keyboard goes with the box");
    }

    /// Lays a node out at an exact proposal.
    fn layout_root(root: &LayoutNode, width: Px, height: Px) -> crate::layout::LayoutResult {
        crate::layout::layout(
            root,
            Proposal {
                width: Some(width),
                height: Some(height),
            },
        )
    }

    /// The painter's ramp resolves against the SHIFTED rect: what an
    /// app declares proportionally lands where the box actually is.
    #[test]
    fn the_painter_ramp_lands_in_layout_coords() {
        struct Ramp;
        impl CustomElement for Ramp {
            fn paint(&self, ctx: &PaintCtx, painter: &mut Painter) {
                painter.gradient(
                    ctx.bounds(),
                    crate::layout::Gradient::linear(Color::hex(0x000000), Color::hex(0xFFFFFF)),
                    0.0,
                );
            }
            fn name(&self) -> &str {
                "ramp"
            }
        }
        let result = crate::layout::layout(
            &crate::layout::LayoutNode::Padding {
                edges: crate::layout::Edges::uniform(10.0),
                child: Box::new(node(Ramp)),
            },
            Proposal {
                width: Some(120.0),
                height: Some(60.0),
            },
        );
        let (rect, paint) = result
            .display
            .iter()
            .find_map(|command| match command {
                DrawCommand::Gradient { rect, paint, .. } => Some((*rect, *paint)),
                _ => None,
            })
            .expect("the ramp painted");
        assert_eq!(rect.origin.x, 10.0);
        assert_eq!(rect.origin.y, 10.0);
        // the line runs down the box: the resolved start sits on the
        // box's top edge, in LAYOUT coordinates
        match paint {
            crate::layout::GradientPaint::Linear { start, end, .. } => {
                assert_eq!(start.y, 10.0);
                assert_eq!(end.y, 50.0);
            }
            other => panic!("a linear ramp, not {other:?}"),
        }
    }

    /// The painter's glyph is the same bytes the built-in paints —
    /// proven by the source key alone.
    #[test]
    fn the_painter_glyph_carries_the_tinted_key() {
        const DOT_PATH: &[crate::icon::Verb] = &[
            crate::icon::Verb::Move(4.0, 12.0),
            crate::icon::Verb::Line(20.0, 12.0),
        ];
        const DOT_GLYPH: crate::icon::Glyph = crate::icon::Glyph {
            draws: &[crate::icon::Draw {
                paint: crate::icon::Paint::Stroke { width: 2.0 },
                path: DOT_PATH,
                tint: None,
            }],
        };
        const DOT: crate::icon::Symbol = crate::icon::Symbol::new("test.dot", &DOT_GLYPH);
        struct Badge;
        impl CustomElement for Badge {
            fn paint(&self, ctx: &PaintCtx, painter: &mut Painter) {
                let ink = painter.ink();
                painter.icon(ctx.bounds(), DOT, ink);
            }
            fn name(&self) -> &str {
                "badge"
            }
        }
        let result = crate::layout::layout(
            &node(Badge),
            Proposal {
                width: Some(40.0),
                height: Some(20.0),
            },
        );
        let source = result
            .display
            .iter()
            .find_map(|command| match command {
                DrawCommand::Image { source, .. } => Some(source.clone()),
                _ => None,
            })
            .expect("the glyph painted");
        let ink = crate::theme::current().fg;
        assert_eq!(
            source.key(),
            crate::image_engine::ImageSource::symbol(DOT, ink).key()
        );
    }

    // MARK: - The traced path (dor 28)

    /// A box that draws ONE curve the app assembled.
    struct Squiggle {
        verbs: Vec<crate::icon::Verb>,
        paint: crate::icon::Paint,
    }

    impl CustomElement for Squiggle {
        fn paint(&self, _ctx: &PaintCtx, painter: &mut Painter) {
            painter.path(&self.verbs, self.paint, Color::BLACK);
        }
    }

    fn images(
        display: &crate::layout::DisplayList,
    ) -> Vec<(Rect, crate::image_engine::ImageSource)> {
        display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::Image { rect, source, .. } => Some((*rect, source.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_traced_path_lands_in_the_boxs_own_coordinates() {
        use crate::icon::{Paint, Verb};
        // a pen of 2 across a line from (10,20) to (60,20): the box is
        // the geometry plus half a pen plus the anti-aliased point
        let element = Squiggle {
            verbs: vec![Verb::Move(10.0, 20.0), Verb::Line(60.0, 20.0)],
            paint: Paint::Stroke { width: 2.0 },
        };
        let result = layout_root(&node(element), 200.0, 90.0);
        let drawn = images(&result.display);
        assert_eq!(drawn.len(), 1);
        let (rect, _) = drawn[0];
        assert_eq!(rect.origin, Point { x: 8.0, y: 18.0 });
        assert_eq!(
            rect.size,
            Size {
                width: 54.0,
                height: 4.0
            }
        );
    }

    #[test]
    fn an_empty_table_paints_nothing() {
        use crate::icon::{Paint, Rule};
        let element = Squiggle {
            verbs: Vec::new(),
            paint: Paint::Fill(Rule::NonZero),
        };
        let result = layout_root(&node(element), 60.0, 40.0);
        assert!(images(&result.display).is_empty());
    }

    #[test]
    fn a_traced_path_survives_the_damage_diff() {
        use crate::icon::{Paint, Verb};
        // the identity compares by VALUE: the same table twice is the
        // same image, one moved point is a different one
        let table = |y: f32| vec![Verb::Move(4.0, y), Verb::Quad(20.0, 0.0, 36.0, y)];
        let pen = Paint::Stroke { width: 1.5 };
        let draw = |y: f32| {
            let element = Squiggle {
                verbs: table(y),
                paint: pen,
            };
            images(&layout_root(&node(element), 60.0, 40.0).display)
        };
        assert_eq!(draw(20.0), draw(20.0));
        assert_ne!(draw(20.0), draw(21.0));
    }
}
