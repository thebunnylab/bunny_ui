//! `Runtime` — the fake main-thread of this layer: it renders the typed
//! tree, pumps effects, and settles (re-render until the printed tree
//! stops changing — the stand-in for the frame loop).
//!
//! Each `render` is an identity pass ([`motor::identity`]) driven by the
//! reconciler: clean, retained boundaries SKIP the body (the cache
//! answers), dirty ones re-run — even behind a skipped parent (isolated
//! re-run from the retained value). The effect queue is reassembled from
//! the retention, the sweep unmounts what left the tree, and the final
//! assembly expands the references. `set()` marks dirty whoever READ —
//! the fine invalidation joins the stability condition and is visible in
//! [`Runtime::take_dirty`] and [`Runtime::body_runs`].

type IslandHits = HashMap<Rc<str>, Vec<(String, Rect)>>;
type ChordObserver = Rc<dyn Fn(&[KeyPattern])>;

use motor::hash::FxHashMap as HashMap;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use motor::state::{Context, EnvironmentValues, LayoutDirection, Locale, SizeClass};

use crate::action::{
    ALERT_CANCEL, ALERT_CONTEXT, ALERT_DEFAULT, ActionId, ContextStack, Fallback, KeyMatch,
    KeyPattern, KeyResolution, OVERLAY_CONTEXT, OVERLAY_DISMISS, Stroke,
};
mod dialog_geometry;

use crate::effects;
use crate::image_engine::{ImageEngine, RawImages};
use crate::layout::{
    FieldPlacement, Interaction, LayoutEnv, OverlayPlacement, Point, Px, Rect, ScrollRegion,
};
use crate::menu::{Edit, Pick};
use crate::reconciler;
use crate::text_engine::{FontSpec, MeasureCache, PixelFont, TextEngine, line_caret_x, line_hit};
use crate::text_geometry::{CaretAffinity, CaretHit};
use crate::text_input::{CaretState, EditCommand, word_around};
use crate::view::{NodeList, View};

/// The result of an edit command: `applied` = a focused field was there
/// to receive it (the shell repaints); `output` = the text that `Read`/
/// `Copy`/`Cut` extract (the bridge for the clipboard and for IME sync).
pub struct Edited {
    pub applied: bool,
    pub output: Option<String>,
}

/// What the platform asks the focused field (NSTextInputClient and
/// friends): text, selection, and composition in UTF-16 — its
/// vocabulary — and the caret rect in LAYOUT coordinates (the shell
/// converts to screen; it is where the IME candidate window lands).
pub struct ImeSnapshot {
    /// The field's text, shared with the field: a note of a megabyte
    /// reaches the platform's input method without a copy.
    pub text: std::sync::Arc<str>,
    /// (location, length) in UTF-16.
    pub selected: (usize, usize),
    /// Marked range in UTF-16, if a composition is live.
    pub marked: Option<(usize, usize)>,
    pub caret_rect: Rect,
}

/// One box of the focused field's form, as a platform's AutoFill needs
/// it ([`Runtime::autofill_group`]): which box, what it holds, whether it
/// hides it, where it stands and what it holds now.
#[derive(Clone, Debug, PartialEq)]
pub struct AutofillBox {
    /// The box's path — what a fill names it by ([`Runtime::autofill`]).
    pub path: String,
    /// What the box says it holds (`TextField::autocomplete`); `None` for
    /// a secret box that named nothing.
    pub holds: Option<crate::text_input::Autocomplete>,
    /// The box hides what it holds (`TextField::secret`).
    pub secret: bool,
    /// The box's frame, in LAYOUT coordinates.
    pub frame: Rect,
    /// The box's text, shared with the field.
    pub text: std::sync::Arc<str>,
}

/// One live box whose picture changed on a clock step: where it sits
/// and the fresh pixels. The shell presents it on the box's OWN
/// surface — the window behind it never redraws.
pub struct LiveBlit {
    /// The box's identity — stable across steps; a shell keys the
    /// box's layer on it.
    pub path: String,
    /// The rect the pixels cover, in LAYOUT coordinates (the visible
    /// window of the box, possibly cropped to its opaque ink).
    pub frame: Rect,
    /// Physical pixel size of `premultiplied`.
    pub width: usize,
    pub height: usize,
    /// PREMULTIPLIED RGBA rows, top-down: the box is rastered onto a
    /// transparent ground, where every blend leaves `rgb = colour x
    /// coverage`. It is the convention a layer composites in, so a shell
    /// hands the bytes over as they are; premultiplying them again squares
    /// the alpha of every soft edge into a dark fringe.
    pub premultiplied: Vec<u8>,
}

/// What one live box left on its own surface: the picture, full physical
/// canvas and device scale. Its cropped paint also follows layout-only moves.
/// A step is dropped only while the picture and raster geometry still match.
struct LiveCell {
    display: Vec<crate::layout::DrawCommand>,
    physical: (usize, usize),
    scale: usize,
    aligned: bool,
    /// Painted region relative to the visible box; retained for layout-only moves.
    paint: Rect,
}

/// The wait between a hover and its bubble — armed by the pointer,
/// aged by one shell tick, shown on the next. No clock in sight.
#[derive(Default)]
struct TooltipLife {
    pending: Option<crate::layout::TooltipRegion>,
    aged: bool,
}

/// The wheel's latch: the regions that took a scroll gesture, one per
/// axis, and the point the gesture started at. While it holds, the
/// wheel goes to these regions and not to what slid under the pointer.
struct WheelLatch {
    anchor: Point,
    x: Option<String>,
    y: Option<String>,
    /// The app's box that had the first turn of the gesture and let it
    /// go. It was under the pointer from the start, so it keeps its
    /// turn: a chart that pans sideways and ignores the rest still pans.
    offered: Option<String>,
    /// One slow tick went by with no wheel. The second one releases.
    aged: bool,
}

/// How far the pointer can move before the wheel is a new gesture. A
/// hand that turns a mouse wheel moves the mouse a little.
const WHEEL_LATCH_SLOP: Px = 10.0;

/// One binding that takes a sequence of strokes. `context` is `None`
/// for the global layer — the same two shelves single strokes have.
struct Chord {
    strokes: Box<[KeyPattern]>,
    action: ActionId,
    context: Option<&'static str>,
}

/// One stroke of a sequence in the air: the stroke, whether the
/// platform would have typed it (so a replay types what the platform
/// would have), and what the strokes up to it mean on their own.
#[derive(Clone, Copy, Debug)]
struct Held {
    stroke: Stroke,
    typing: bool,
    fallback: Fallback,
}

/// Who offered a stroke to the gate — and so who types it when nobody
/// takes it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Door {
    /// The shell: declined, the platform's own road goes on.
    Platform,
    /// The runtime, replaying a sequence: declined, the runtime types it.
    Replay,
}

/// The keymap's reading of one stroke.
enum Reading {
    Answered(KeyMatch),
    /// The stroke ended a sequence leading nowhere, which unwound and
    /// offered the stroke again: it was answered there.
    Unwound,
}

/// How a binding's strokes match the strokes typed: `None` when they do
/// not, else how many positions matched only by the character a stroke
/// typed — the fewer, the closer the binding was spelled.
fn spelled_by_character(binding: &[KeyPattern], strokes: &[Stroke]) -> Option<usize> {
    if binding.len() != strokes.len() {
        return None;
    }
    binding
        .iter()
        .zip(strokes)
        .try_fold(0, |typed, (bound, stroke)| {
            if *bound == stroke.pattern {
                Some(typed)
            } else if stroke.typed_pattern() == Some(*bound) {
                Some(typed + 1)
            } else {
                None
            }
        })
}

/// Who hears the modifier keys move ([`Runtime::observe_modifiers`]).
type ModifierSink = Rc<dyn Fn(crate::action::Modifiers, crate::action::Modifiers)>;
/// Who answers the platform's menu keys ([`Runtime::on_menu_key`]).
type MenuKeys = Rc<dyn Fn(crate::menu::MenuKey) -> bool>;

/// Who hears every stroke the keymap resolves ([`Runtime::observe_keys`]).
type KeySink = Rc<dyn Fn(&crate::action::KeyReport)>;
/// The field that last heard it holds the keyboard (its path), and the word
/// it gave for that (`TextField::on_focus`).
type FocusHeard = (Option<String>, Option<Rc<dyn Fn(bool)>>);

// A field that heard input stays solid through the next slow beat. Once
// that beat observes quiet, the existing half-period alternation resumes.
#[derive(Clone, Copy)]
enum CaretPhase {
    Held,
    Visible,
    Hidden,
}

impl CaretPhase {
    fn visible(self) -> bool {
        !matches!(self, Self::Hidden)
    }

    fn beat(self) -> Self {
        match self {
            Self::Held | Self::Hidden => Self::Visible,
            Self::Visible => Self::Hidden,
        }
    }
}

pub struct Runtime {
    accessibility: RefCell<crate::accessibility::State>,
    /// The environment every body reads. Behind a cell because the
    /// shell moves it at runtime — a rotation flips the size class —
    /// and a moved environment rebuilds the retention on the next pass,
    /// the way a new theme does.
    ctx: RefCell<Context>,
    /// Set by `set_environment`, spent by the next pass.
    env_moved: Cell<bool>,
    /// The scene this runtime renders, when the thread has more than
    /// one — pushed as the FIRST identity segment of every pass, so two
    /// windows showing the same root view are two trees and not one.
    /// `None` is the single-window world every app and every probe has
    /// had, where the root view's own name is the root of the pass.
    scene: Option<Rc<str>>,
    /// The root of the last pass — scopes `take_dirty` so it does not
    /// drain dirt from another tree mounted on the same thread.
    last_root: RefCell<Option<String>>,
    /// The TYPE of the root view the last pass rendered: a runtime handed
    /// another root — a probe laying out one surface, then another — is
    /// quiet for neither, and the stable frame is only the same root's.
    last_root_type: Cell<Option<std::any::TypeId>>,
    /// The targets of the last layout, OUTER before INNER with siblings
    /// in paint order — the hit-test
    /// map for pointer events.
    last_hits: RefCell<Vec<(String, Rect)>>,
    /// The sited nodes of the last layout (`crate::provenance`) — empty
    /// unless [`Runtime::record_sites`] turned recording on.
    last_sites: RefCell<Vec<crate::provenance::SitePlacement>>,
    /// Exported read observations cannot outlive this runtime or recording session.
    observation_lifetime: RefCell<Rc<()>>,
    /// Which of those hits paint a pointer state (indices into
    /// `last_hits`), and which hover groups do — the last layout's
    /// answer to "would a hover HERE change the picture?".
    last_hover_sensitive: RefCell<Vec<usize>>,
    last_sensitive_groups: RefCell<Vec<String>>,
    /// What the last pointer move did besides changing the hovered
    /// target: a box used it, a tooltip moved. A frame's re-read asks.
    hover_move_had_more: Cell<bool>,
    /// Drop the draw commands no pixel can show ([`Runtime::drop_unseen`]).
    drops_unseen: Cell<bool>,
    /// Handlers the HOST mounted, outside any view. The tree's own
    /// handlers are the reconciler's and are rebuilt every pass; these
    /// stand until the host takes them down, and they are the OUTERMOST
    /// registration there is — any mounted view claiming the same id
    /// shadows them.
    hosted_handlers: RefCell<HashMap<ActionId, Rc<dyn Fn()>>>,
    /// Pointer state for the frame — resolved BEFORE layout (the LAW:
    /// hover swaps paint, never measurement) and stamped at expansion.
    interaction: RefCell<Interaction>,
    /// What the hand was holding on the last move. It sits OUTSIDE the
    /// interaction record on purpose: the framework spends none of it,
    /// so it is not scene vocabulary and must not enter the layout the
    /// way a hovered path does. It is remembered for one reason — a
    /// hover that re-resolves after a layout has no shell to ask.
    pointer_modifiers: std::cell::Cell<crate::action::Modifiers>,
    /// The text edge of the frame — PixelFont by default (headless,
    /// byte-stable); the shell installs the platform engine.
    text: Rc<dyn TextEngine>,
    /// The image edge — RawImages by default (the house raw format +
    /// deterministic file-icon checkers); the shell installs the
    /// platform decoder.
    images: Rc<dyn ImageEngine>,
    /// Double-buffered measure cache, swapped on every layout pass.
    cache: MeasureCache,
    /// Scroll offsets by identity — engine-owned (the premise's dual
    /// ownership: on the DOM the backend will own them and we will
    /// observe). DELIBERATELY not pruned when the identity goes away:
    /// a remounted list RESTORES the position, and the map is bounded
    /// by region SITES, never by rows. The other input maps (carets,
    /// targets, auto-focus) release on the sweep.
    scroll_offsets: RefCell<HashMap<String, Point>>,
    /// Scroll viewports the BROWSER reported (`bunny_dom_viewport`,
    /// from a ResizeObserver) — the flow frame's window math reads
    /// them; the pixel targets never fill them.
    dom_viewports: RefCell<HashMap<String, (f64, f64)>>,
    /// Browser-reported boxes by island path — a FLEXIBLE island
    /// measures against its real box, not against a guess.
    island_boxes: RefCell<HashMap<Rc<str>, (f64, f64)>>,
    /// Dom mode: the targets drawn inside each island, by the island's
    /// identity — target path and frame in the island's own
    /// coordinates, from the last walk that lowered the island. A
    /// canvas click is routed by them.
    island_hits: RefCell<IslandHits>,
    /// Dom mode: one retained paint target per island, by element id —
    /// a frame repaints what changed inside the island and ships that
    /// rect, where it once rasterized the whole box into a fresh bitmap.
    #[cfg(feature = "canvas")]
    island_surfaces: RefCell<HashMap<u32, crate::raster::Surface>>,
    /// The app's boxes inside each island, frames ISLAND-LOCAL — the
    /// canvas pointer door routes the browser's coordinates by them.
    dom_customs: RefCell<Vec<(Rc<str>, crate::layout::CustomPlacement)>>,
    /// The scroll regions of the last layout — the wheel map.
    last_scrolls: RefCell<Vec<ScrollRegion>>,
    /// The line the topmost modal layer drew this frame — nothing the
    /// scene placed under it answers the pointer or the wheel.
    last_modal_floor: std::cell::Cell<Option<crate::layout::ModalFloor>>,
    /// The focused field (identity path) — owner of the keyboard.
    focus: RefCell<Option<String>>,
    /// Did focus last move by the keyboard? Pointer input lowers it, a
    /// key raises it; a control's ring follows (`:focus-visible`).
    focus_visible: Cell<bool>,
    /// Retain the old policy so an unmounted field can still hear blur.
    focused_policy: RefCell<Option<Rc<dyn crate::text_input::EditingStrategy>>>,
    /// The field that last heard it holds the keyboard, and the word it
    /// gave for it (`TextField::on_focus`) — kept by PATH, because the app's
    /// closure is minted again every render.
    focus_heard: RefCell<FocusHeard>,
    /// Caret + selection per field — they survive blur/refocus and
    /// remount (restored by identity, like scroll).
    carets: RefCell<HashMap<String, CaretState>>,
    /// Blink phase: the caret goes and comes back on the shell tick;
    /// typing or focusing returns it to solid (an idle caret blinks,
    /// an active one does not).
    caret_phase: Cell<CaretPhase>,
    /// The last UTF-16 count the input method was given: the text, a byte
    /// and the units before it. The next count starts there, and it
    /// carries over the field's own edits up to the first byte they
    /// touched — a caret at the end of a megabyte is not walked to again.
    utf16_memo: RefCell<Option<(std::sync::Arc<str>, usize, usize)>>,
    /// The column a vertical walk keeps while it crosses short lines.
    /// Any other caret move clears it — the walk starts fresh from
    /// wherever the caret now stands.
    goal_column: Cell<Option<Px>>,
    /// The fields of the last layout (geometry + effective font) —
    /// click-to-position and IME sync measure through here.
    last_fields: RefCell<Vec<FieldPlacement>>,
    last_focus_order: RefCell<Vec<crate::layout::FocusStop>>,
    /// The groups of that order that travel as one Tab stop each.
    last_focus_groups: RefCell<Vec<crate::layout::FocusGroup>>,
    /// The group whose member died holding the keyboard, by the path its
    /// members stand under, from the render that found it dead to the
    /// layout after it.
    group_orphan: RefCell<Option<String>>,
    /// A layout gave the keyboard to the heir of a group; the layout is
    /// run again so its frames show it.
    keyboard_inherited: Cell<bool>,
    last_focus_floor: Cell<usize>,
    navigation_scopes: RefCell<Vec<(Rc<str>, Option<String>)>>,
    /// The splits of the last layout — a divider drag maps the pointer
    /// back to a lane extent through this geometry.
    last_splits: RefCell<Vec<crate::layout::SplitPlacement>>,
    /// The app's own boxes from the last layout — an event resolves its
    /// element and its local coordinates through here.
    last_customs: RefCell<Vec<crate::layout::CustomPlacement>>,
    /// The native hosts of the last layout — the boxes the shell
    /// mounts platform views over, each frame.
    last_hosts: RefCell<Vec<crate::layout::HostPlacement>>,
    /// Eval answers still owed: the app's `then`, keyed by the token
    /// the drain stamped on the op. The shell answers through
    /// [`Runtime::webview_eval_done`]; a swept page answers late or
    /// never, and the entry waits — bounded by evals in flight.
    webview_evals: RefCell<HashMap<u64, crate::host::EvalSink>>,
    /// Snapshot answers still owed — the eval ledger's twin.
    webview_snaps: RefCell<HashMap<u64, crate::host::SnapshotSink>>,
    /// The next eval or snapshot token — ONE counter for the whole
    /// runtime, so a late answer can never land on another question.
    webview_eval_next: Cell<u64>,
    /// What each live box painted on its last step, in LOCAL
    /// coordinates, and the PHYSICAL size it was rasterized at — a
    /// step that paints the same picture at the same size blits
    /// nothing. Swept against the live boxes still placed.
    ///
    /// The size belongs here as much as the picture. A live box owns a
    /// surface of its own, and a surface holds the pixels it was given:
    /// hand it a new frame without new pixels and it STRETCHES the old
    /// ones. A box whose picture does not depend on its width would do
    /// exactly that through a window resize.
    live_ledger: RefCell<motor::hash::FxHashMap<Rc<str>, LiveCell>>,
    /// The theme version the last pass saw — switching themes rebuilds
    /// the retention ONCE (tokens read in a body are baked into the
    /// scene).
    theme_version: Cell<u64>,
    /// The theme THIS runtime renders under when it has one of its own
    /// ([`Runtime::theme`]) — a preview scene beside its light twin.
    /// `None` renders under the installed theme, like every app.
    theme: RefCell<Option<crate::theme::Theme>>,
    /// [`Runtime::set_theme`] moved the runtime's own theme: the next
    /// pass rebuilds the retention once, the way an installed theme does
    /// for every runtime.
    theme_moved: Cell<bool>,
    /// The code version the last pass saw ([`code_changed`]): new code
    /// rebuilds the retention once, the way a new theme does.
    code_version: Cell<u64>,
    /// The overrides version the last pass saw
    /// ([`crate::provenance::set_overrides`]): a moved table rebuilds the
    /// retention once, the way a new theme does — the nodes baked the
    /// modifiers they were built with.
    overrides_version: Cell<u64>,
    /// The app keymap: key pattern → action. Runtime config (like the
    /// text engine), not retention — bind is a declaration of intent.
    keymap: RefCell<HashMap<KeyPattern, ActionId>>,
    /// Context-scoped bindings (`bind_in`): active only while a mounted
    /// view declares the context (`.key_context(name)`).
    scoped_keymap: RefCell<HashMap<&'static str, HashMap<KeyPattern, ActionId>>>,
    /// The bindings that take MORE than one stroke. A flat list, walked
    /// on a keystroke: a product carries dozens of these beside
    /// hundreds of single strokes, and comparing a two-element prefix
    /// costs nothing next to the frame it precedes.
    chords: RefCell<Vec<Chord>>,
    /// The strokes of a sequence still in the air. Empty means the
    /// keyboard is free.
    pending: RefCell<Vec<Held>>,
    /// The Strategy that resolves strokes ([`Runtime::set_key_resolver`]);
    /// the tables above answer alone without one.
    key_resolver: RefCell<Option<Rc<dyn crate::action::KeyResolver>>>,
    /// How this platform types ([`Runtime::set_key_platform`]).
    key_platform: Cell<crate::action::KeyPlatform>,
    /// A key of the board is being offered ([`Runtime::offer_board_key`]).
    board_key: Cell<bool>,
    /// A modifier pressed with nothing else held, while nothing has come
    /// between: let go, it is a stroke of its own.
    modifier_tap: Cell<Option<crate::action::Key>>,
    /// A pending prefix that has seen one slow tick. The second one
    /// drops it — the tooltip's own idiom, and the reason `cmd-k` can
    /// never hold the keyboard for good.
    pending_aged: Cell<bool>,
    /// The scroll gesture in flight. A page that scrolls moves its
    /// inner regions under a pointer that did not move; without the
    /// latch each of them takes the wheel when it arrives, and the
    /// page stops. CLOCKLESS, the tooltip's own idiom: the wheel arms
    /// it and the second slow tick releases it.
    wheel_latch: RefCell<Option<WheelLatch>>,
    /// Who hears the sequence move — a which-key panel's door. Called
    /// with the strokes in the air after every change: a stroke that
    /// opened or lengthened a sequence, and the end of one, however it
    /// ended (an action, a dead end, Escape, the slow tick).
    chord_sink: RefCell<Option<ChordObserver>>,
    /// Whether the sink has heard the sequence now in the air — so its
    /// end is announced exactly when its start was, and a plain stroke
    /// (pushed and resolved in one breath) says nothing at all.
    chord_announced: Cell<bool>,
    /// The modifier keys the hand holds, as the shell last reported
    /// them — the state a RELEASE is measured against.
    held: Cell<crate::action::Modifiers>,
    /// Who hears the modifier keys move: what was held, and what is
    /// held now.
    modifier_sink: RefCell<Option<ModifierSink>>,
    /// Who answers the platform's menu keys ([`Runtime::menu_key`]).
    menu_keys: RefCell<Option<MenuKeys>>,
    /// Who hears every stroke the keymap resolves — a key-context
    /// debugger's door.
    key_sink: RefCell<Option<KeySink>>,
    /// A finger landed since the last beat: that beat's gap may be from
    /// before it, and the hand's clock counts at most one step of it.
    touch_fresh: Cell<bool>,
    /// The shell drives the task clock by the wall ([`Runtime::drive_tasks_by_wall`]):
    /// a sleeper's deadline is the shell's own alarm, never a reason to
    /// run the display link. The executor owns the shared wall anchor;
    /// opening another scene must never restart or multiply that clock.
    task_driver: RefCell<Option<motor::task::WallClock>>,
    /// Can the shell show a box's overlay on a layer of its own?
    overlay_layers: Cell<bool>,
    /// Can the shell show a scrollbar's thumb on a layer of its own?
    thumb_layers: Cell<bool>,
    /// What was last HANDED to each measurement probe: the size, at a
    /// zero origin, for `.on_measure`; the frame for `.on_frame`. A probe
    /// fires on change and only on change: a view at rest costs nothing,
    /// and a handler that writes state cannot spin against its own report.
    measures: RefCell<HashMap<String, Rect>>,
    /// The offset last PUBLISHED to each region's binding. It is what
    /// tells a value the app WROTE apart from the value the region
    /// itself landed on and reported: only one of the two can differ
    /// from this, and whichever does is the one that moved.
    scroll_commands: RefCell<HashMap<String, Point>>,
    /// The last APPLIED `.scroll_target` per region — the follow fires
    /// only when the target changes; in between, the wheel is sovereign.
    scroll_targets: RefCell<HashMap<String, String>>,
    /// The last APPLIED reveal per app box — the same "only on change"
    /// door the targets above keep, so the wheel is never fought.
    element_reveals: RefCell<HashMap<String, crate::layout::Rect>>,
    /// What each input already answered — a first appearance, a beat,
    /// an alert's opening — so each takes the keyboard once ([`Answered`]).
    answered: RefCell<Answered>,
    /// Who lent the keyboard to a field's beat — the road home when the
    /// field leaves still holding it (`crate::loans`).
    loans: RefCell<crate::loans::Loans>,
    focus_returns: RefCell<crate::loans::Returns>,
    /// The retained animations — springs keyed by identity, resolved
    /// at place through the env, advanced by the shell's tick.
    animator: RefCell<crate::anim::Animator>,
    /// The proposal of the last layout pass — a pass with a DIFFERENT
    /// one is a resize, and a resize snaps animated retargets (the
    /// window tracks the mouse; nothing wobbles after it).
    last_proposal: Cell<Option<crate::layout::Proposal>>,
    /// The popovers of the last layout, in paint order (last =
    /// topmost) — the outside-press dismissal and the shells' second
    /// surfaces read from here.
    last_overlays: RefCell<Vec<OverlayPlacement>>,
    /// The `.tooltip(…)` regions of the last layout, in paint order.
    last_tooltips: RefCell<Vec<crate::layout::TooltipRegion>>,
    /// The `.context_menu(…)` regions of the last layout.
    last_menus: RefCell<Vec<crate::layout::MenuRegion>>,
    /// The open menu's ACTIONS, by row index — the stamp carries only
    /// the labels; the closures stay here and fire on the pick.
    menu_items: RefCell<Option<std::rc::Rc<[crate::views::MenuItem]>>>,
    /// The `.on_drag(…)` regions of the last layout.
    last_drag_sources: RefCell<Vec<crate::layout::DragSourceRegion>>,
    /// The `.on_drop(…)` regions of the last layout.
    last_drops: RefCell<Vec<crate::layout::DropRegion>>,
    /// The rings the element tree currently shows — a drag moves
    /// between targets without running one body, so the reuse
    /// shortcut has to hear about it from here.
    last_drop_rings: RefCell<Vec<bool>>,
    /// The pressed-but-not-lifted drag: its builder and where the
    /// press landed. Past the threshold it becomes the live value.
    drag_armed: RefCell<Option<(crate::layout::DragBuilder, Point)>>,
    /// The click count of the press that ARMED the pressed target. The
    /// platform counts (AppKit's `clickCount`, the Win32 counter, the
    /// web shell's) — the framework holds no clock. One press arms at a
    /// time, so the number needs no key: it belongs to whatever
    /// `interaction.pressed` names, and the release takes it.
    pressed_clicks: Cell<u8>,
    pressed_modifiers: Cell<crate::action::Modifiers>,
    /// Original word/line selected by a field press. Held motion extends
    /// from this entire unit, never from a partially swept caret.
    field_unit_anchor: Cell<Option<(usize, usize)>>,
    /// The press's field was selected whole while the button was down (a
    /// selecting beat answering the focus it brought): the rest of the
    /// sweep keeps the pointer and leaves the selection as it is.
    field_sweep_held: Cell<bool>,
    /// The finger's state machine — what a touch means is decided here
    /// and performed through the pointer's own doors ([`crate::touch`]).
    touch: RefCell<crate::touch::Recognizer>,
    /// Did the last pointer input come from a FINGER?
    ///
    /// A touch surface and a mouse want different chrome for the same
    /// state: a selection under a finger needs pins big enough to grab
    /// and a bar of actions, and the same pins under a cursor are two
    /// dots nobody asked for. The recognizer already speaks the
    /// pointer's vocabulary so that a box never has two roads to
    /// maintain — this is the one thing a box still has to ask.
    ///
    /// It is the LAST input and not the device: a tablet with a
    /// keyboard, a phone with a mouse and a laptop with a touch screen
    /// are all one machine that answers differently minute to minute.
    touch_modality: Cell<bool>,
    /// Set while [`Runtime::perform_touch`] is spending a gesture, so
    /// the pointer doors it calls do not read as a mouse.
    in_touch: Cell<bool>,
    /// How long the finger of the press being spent had been down when
    /// the press was DECIDED, in seconds — see
    /// [`crate::touch::Gesture::Press`]. Zero for a mouse.
    press_held: Cell<f64>,
    /// The lifted drag's VALUE — the stamp carries only label and
    /// geometry; the typed value stays here and lands on the drop.
    drag_value: RefCell<Option<std::rc::Rc<dyn std::any::Any>>>,
    /// The target that last heard a preview, and the closure to tell
    /// when the drag leaves it. Exactly ONE box is ever previewing, so
    /// the leaving `None` has one address and can never be lost.
    drag_preview: RefCell<Option<(Rect, crate::layout::DragOverAction)>>,
    /// The tooltip's whole life — the runtime owns it, the scene only
    /// declares. CLOCKLESS: the delay is the shell's tick seen twice,
    /// so no Instant crosses into wasm and the tests drive it by hand.
    tooltip: RefCell<TooltipLife>,
    /// Window-drag regions of the last layout — the desktop shell's
    /// press gate consults them.
    last_drag_regions: RefCell<Vec<Rect>>,
    last_control_regions: RefCell<Vec<(crate::layout::WindowControl, Rect)>>,
    /// The thumbs the last layout took out of the scene for the shell's
    /// layers.
    last_thumbs: RefCell<Vec<crate::layout::Thumb>>,
    /// Where popovers may live, in layout coordinates. `None` = the
    /// viewport; the desktop shell sets the SCREEN — overflow becomes
    /// plain geometry.
    overlay_bounds: Cell<Option<Rect>>,
    /// Where the shell is holding each open DIALOG's window, by
    /// overlay path — a `.dialog(…)` presented as a real window
    /// reports the window's travels here and the next pass lays its
    /// content out inside them. Entries survive a close on purpose:
    /// reopening lands where the reader left the window (the session's
    /// memory — a fresh runtime starts centered again).
    dialog_frames: RefCell<HashMap<String, Rect>>,
    dialog_geometry: dialog_geometry::Registry,
    /// The alerts the last layout placed, by overlay path. An alert's
    /// window reports its travels into `dialog_frames` like a dialog's,
    /// but an alert remembers no spot: the pass it closes, its entry
    /// goes, and the next ask opens centred.
    open_alerts: RefCell<Vec<String>>,
    /// How many PHYSICAL pixels one layout point is worth on this
    /// screen. The shell installs it; everyone else keeps `1.0`.
    device_scale: Cell<Px>,
    /// The window's safe area, in layout points — the bands a phone's
    /// notch, home indicator and rounded corners take. The root lays out
    /// inside it; `.ignores_safe_area()` reclaims it. Zero on a desktop.
    safe_area: Cell<crate::layout::Edges>,
    /// The software keyboard's height over the window, 0 when hidden.
    /// It joins the bottom inset: content shrinks above the keys.
    keyboard_inset: Cell<Px>,
    /// The languages the SHELL reports — the system's list. `None`
    /// headless, or before the shell spoke.
    system_locale: RefCell<Option<Locale>>,
    /// The locale the APP pinned ([`Runtime::set_locale`]), over the
    /// system's.
    pinned_locale: RefCell<Option<Locale>>,
    /// The direction the app pinned; `None` derives it from the locale
    /// in effect.
    pinned_direction: Cell<Option<LayoutDirection>>,
    /// The insets of the last layout — an inset change is a resize.
    last_insets: Cell<crate::layout::Edges>,
    /// The Dom mode's retained scene — [`Runtime::dom_frame`] diffs
    /// each new capture against it. Empty (and free) in every other
    /// mode.
    dom: RefCell<crate::dom::DomLowering>,
    /// The path of the ONE boundary the last pass saw at the root
    /// (`Boundary`/ref). Only then can the stable frame synthesize the
    /// reference without a pass — a boundary-less root comes fresh
    /// from the walk on every frame.
    ///
    /// It is not `last_root`. Under a named scene the pass root is the
    /// scene's own segment (`w0`), which no boundary ever is; the
    /// boundary is below it (`w0/Workbench`). `last_root` scopes the
    /// dirt, this names what the stable frame lays out.
    root_boundary: RefCell<Option<String>>,
    /// The retention can hold entries WITHOUT print lines (built on the
    /// frame path, which does not format) — printing again rebuilds
    /// once, and the full == incremental oracle stays byte-for-byte.
    printless: Cell<bool>,
    /// Something outside the read-tracking changed what the next frame
    /// shows: a programmatic scroll, a focus move, a new overlay bound.
    /// [`Runtime::settle`] lowers it; see [`Runtime::frame_need`].
    frame_asked: Cell<bool>,
    /// The write epoch the last settle saw. A different number now means
    /// a `State` or a `Store` was written since.
    settled_epoch: Cell<u64>,
    /// The next pump is a settle's first: the effects' filing starts afresh.
    pump_fresh: Cell<bool>,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(scene) = self.scene.as_deref() {
            reconciler::forget_root_inputs(scene);
        }
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Runtime {
    /// A runtime with the deterministic house font.
    ///
    /// A runtime opens its own world: retention and identity are
    /// thread state, and they reset when a runtime is born — a second
    /// runtime on the same thread starts from nothing instead of
    /// adopting the first one's retained bodies (whose recorded reads
    /// would point at dead state slots and kill invalidation
    /// silently). State declared OUTSIDE any pass — the app-scope
    /// pattern every harness uses — has no owner and survives the
    /// hand-over; state anchored inside the old world's bodies dies
    /// with it, and so do its tasks. One runtime at a time per thread
    /// is still the law: two runtimes ALTERNATING frames on one
    /// thread would fight over one world.
    pub fn new() -> Self {
        Self::with_parts(Context::default(), Rc::new(PixelFont))
    }

    pub fn with_environment(values: EnvironmentValues) -> Self {
        let mut ctx = Context::default();
        ctx.values = Rc::new(values);
        Self::with_parts(ctx, Rc::new(PixelFont))
    }

    /// A runtime that renders ONE NAMED SCENE of a thread that holds
    /// several — the window road.
    ///
    /// [`Runtime::new`] opens its world by closing every other: a second
    /// runtime on the thread inherits nothing, which is right when it
    /// REPLACES the first and fatal when it stands beside it. A named
    /// scene keeps the same promise inside its own subtree and leaves the
    /// neighbours alone: `name` becomes the first segment of every
    /// identity under it (`w1/Workbench/…`), so the sweep, the dirty set
    /// and the retention — all already scoped by root — separate on their
    /// own, and only this scene's world is reset when the runtime is born.
    ///
    /// The name must be unique on the thread for as long as the runtime
    /// lives; the shell mints `w0`, `w1`, … per window.
    pub fn scene(name: impl Into<Rc<str>>) -> Self {
        Self::scene_with_parts(name.into(), Context::default(), Rc::new(PixelFont))
    }

    /// Swaps the text engine (builder — composes with `with_environment`):
    /// `Runtime::new().text_engine(Rc::new(CoreTextEngine::new()))`.
    pub fn text_engine(mut self, engine: Rc<dyn TextEngine>) -> Self {
        self.text = engine;
        self.cache = MeasureCache::default();
        self
    }

    /// Swaps the image engine (builder, mirror of [`Self::text_engine`]).
    pub fn image_engine(mut self, engine: Rc<dyn ImageEngine>) -> Self {
        self.images = engine;
        self
    }

    /// The frame's image edge — the shell hands it to its presenters
    /// (the GPU atlas and the CPU surface resolve pixels through it).
    pub fn images(&self) -> Rc<dyn ImageEngine> {
        Rc::clone(&self.images)
    }

    /// Moves the keyboard to the field or focusable control named with `.id(…)`.
    ///
    /// A field's identity path is structural — the scene's prefix, then every
    /// wrapper down to it — so an app that wants to put the caret somewhere
    /// (a form's Tab walk, a screen that opens with one box already live)
    /// would have to spell a path it does not own. It owns the NAME, and this
    /// resolves it against the last layout's eligible controls.
    /// An exact field name wins. Otherwise, the name must contain exactly one
    /// eligible control. Native scroll regions reveal an offscreen target.
    ///
    /// `false` when no eligible control, or several controls, match the
    /// name. Before the first frame there are no controls to reach.
    pub fn focus_named(&self, id: &str) -> bool {
        self.enter_scene();
        let tail = format!("[{id}]");
        let stop = {
            let order = self.last_focus_order.borrow();
            let available = &order[self.last_focus_floor.get()..];
            let exact = available
                .iter()
                .find(|stop| stop.path.ends_with(&tail) && reconciler::has_editor(&stop.path));
            if let Some(stop) = exact {
                Some(stop.clone())
            } else {
                let mut matches = available
                    .iter()
                    .filter(|stop| stop.path.split('/').any(|segment| segment == tail));
                let first = matches.next();
                if matches.next().is_some() {
                    return false;
                }
                first.cloned()
            }
        };
        if let Some(stop) = stop {
            self.focus_stop(&stop);
            return true;
        }
        // Flow-DOM custom islands are placed by the browser, outside the
        // native layout walk. Preserve their named-focus door.
        let path = {
            let customs = self.dom_customs.borrow();
            let mut matches = customs
                .iter()
                .map(|(_, placement)| placement)
                .filter(|placement| {
                    placement.path.split('/').any(|segment| segment == tail)
                        && !placement.visible.is_empty()
                        && placement.element.element().accepts_keys()
                        && !placement.element.element().leaves_keyboard()
                });
            let first = matches.next();
            if matches.next().is_some() {
                return false;
            }
            first.map(|placement| placement.path.clone())
        };
        path.is_some_and(|path| {
            self.focus(&path);
            true
        })
    }

    fn focus_stop(&self, stop: &crate::layout::FocusStop) {
        self.focus(&stop.path);
        let mut region = stop.region;
        let mut wanted = stop.frame;
        while let Some(placed) =
            region.and_then(|index| self.last_scrolls.borrow().get(index).cloned())
        {
            let before = self.scroll_offset(&placed.path);
            self.reveal_in(&placed, wanted);
            let after = self.scroll_offset(&placed.path);
            if placed.direction.is_rtl() {
                wanted.origin.x += after.x - before.x;
            } else {
                wanted.origin.x -= after.x - before.x;
            }
            wanted.origin.y -= after.y - before.y;
            region = placed.parent;
        }
    }

    /// Tab and Shift+Tab. A group of controls ([`crate::layout::GroupSpec`])
    /// is ONE stop: Tab leaves it whole, and lands in one on its selected
    /// member — the segment that is chosen, the tab that is shown — or on
    /// its first.
    fn traverse_focus(&self, backwards: bool) -> bool {
        let stop = {
            let order = self.last_focus_order.borrow();
            let floor = self.last_focus_floor.get();
            if order.len() <= floor {
                return false;
            }
            let groups = self.last_focus_groups.borrow();
            let group_of = |index: usize| groups.iter().find(|group| group.holds(index)).copied();
            let held = self.focus.borrow();
            let current = (floor..order.len())
                .find(|&index| Some(order[index].path.as_ref()) == held.as_deref());
            let (first, last) = (floor, order.len() - 1);
            let next = match current {
                None if backwards => last,
                None => first,
                Some(index) => {
                    // the stop under the keyboard, as wide as its group
                    let (from, to) = group_of(index).map_or((index, index), |group| {
                        (group.start.max(first), (group.end - 1).min(last))
                    });
                    match backwards {
                        true if from == first => last,
                        true => from - 1,
                        false if to == last => first,
                        false => to + 1,
                    }
                }
            };
            let next = group_of(next).map_or(next, |group| group_entry(&order, group));
            order[next].clone()
        };
        self.focus_stop(&stop);
        true
    }

    /// An arrow, Home or End with the keyboard inside a group: the member
    /// the key moves to, and whether moving there activates it.
    ///
    /// The horizontal arrows move by one member, mirrored where the group
    /// reads right to left. The vertical arrows move by one row. A group
    /// of one row or of one column goes round at its ends, as a set of
    /// radio buttons does; a grid stops at its edges. A list of one
    /// column leaves the horizontal arrows alone.
    fn group_move(&self, key: crate::action::Key) -> Option<(crate::layout::FocusStop, bool)> {
        use crate::action::Key;
        let order = self.last_focus_order.borrow();
        let floor = self.last_focus_floor.get();
        let held = self.focus.borrow();
        let index = (floor..order.len())
            .find(|&index| Some(order[index].path.as_ref()) == held.as_deref())?;
        let group = self
            .last_focus_groups
            .borrow()
            .iter()
            .find(|group| group.holds(index))
            .copied()?;
        let (start, end) = (group.start.max(floor), group.end.min(order.len()));
        let len = end - start;
        let at = index - start;
        let columns = usize::from(group.spec.columns.max(1));
        let line = group.spec.round && (len <= columns || columns == 1);
        // one row of a line is one member; one row of a grid is its columns
        let row = if line && len <= columns { 1 } else { columns };
        // a step of `by` members: round the ends of a line, never past the edge of a grid
        let step = |by: usize, forward: bool| -> Option<usize> {
            if line {
                Some(if forward {
                    (at + by) % len
                } else {
                    (at + len - by % len) % len
                })
            } else if forward {
                (at + by < len).then_some(at + by)
            } else {
                at.checked_sub(by)
            }
        };
        let target = match key {
            Key::Home => Some(0),
            Key::End => Some(len - 1),
            Key::Left | Key::Right if columns == 1 && len > 1 => return None,
            Key::Right => step(1, !group.rtl),
            Key::Left => step(1, group.rtl),
            Key::Down => step(row, true),
            Key::Up => step(row, false),
            _ => return None,
        }?;
        (target != at).then(|| (order[start + target].clone(), group.spec.selects))
    }

    /// The name of the group `path` was a member of in the layout before
    /// ([`group_root`]). Read while that layout's tables are still in
    /// place.
    fn group_root_of(&self, path: &str) -> Option<String> {
        let order = self.last_focus_order.borrow();
        let index = order.iter().position(|stop| stop.path.as_ref() == path)?;
        let group = self
            .last_focus_groups
            .borrow()
            .iter()
            .find(|group| group.holds(index))
            .copied()?;
        group_root(&order, group).map(str::to_string)
    }

    /// In a group where arriving selects, the keyboard and the selection
    /// are one thing. When the selection moved and the keyboard did not —
    /// the app wrote the value, or a key at the edge of a month chose a
    /// day of the next one — the keyboard goes to the selected member.
    /// Only while it is inside the group: a selection never takes the
    /// keyboard from another control. `true` when it moved.
    fn follow_selection(&self, result: &crate::layout::LayoutResult) -> bool {
        let Some(held) = self.focused() else {
            return false;
        };
        let order = &result.focus_order;
        let Some(index) =
            (result.focus_floor..order.len()).find(|&index| order[index].path.as_ref() == held)
        else {
            return false;
        };
        let Some(group) = result
            .focus_groups
            .iter()
            .find(|group| group.spec.selects && group.holds(index))
        else {
            return false;
        };
        let selected = (group.start..group.end.min(order.len())).find(|&member| {
            order[member]
                .control
                .is_some_and(|state| state.checked == Some(true))
        });
        match selected {
            Some(selected) if selected != index => {
                self.focus_stop(&order[selected]);
                true
            }
            _ => false,
        }
    }

    /// A popup or modal layer owns its controls until it closes. Remember the
    /// previous owner independently of individual popup controls, so Tab can
    /// move inside the popup without losing the return address.
    fn sync_navigation_scope(&self, result: &crate::layout::LayoutResult) -> bool {
        let held = self.focused();
        let (changed, restore) = {
            let mut scopes = self.navigation_scopes.borrow_mut();
            if scopes.last().map(|(scope, _)| scope) == result.focus_scope.as_ref() {
                (false, None)
            } else {
                let mut restore = None;
                let returning = result.focus_scope.is_none()
                    || scopes
                        .iter()
                        .any(|(scope, _)| Some(scope) == result.focus_scope.as_ref());
                if returning {
                    while scopes.last().map(|(scope, _)| scope) != result.focus_scope.as_ref() {
                        if let Some((_, lender)) = scopes.pop() {
                            restore = lender;
                        } else {
                            break;
                        }
                    }
                } else if let Some(scope) = &result.focus_scope {
                    scopes.push((Rc::clone(scope), held.clone()));
                }
                (true, restore)
            }
        };
        let available = &result.focus_order[result.focus_floor..];
        if let Some(stop) =
            restore.and_then(|path| available.iter().find(|stop| stop.path.as_ref() == path))
        {
            self.focus_stop(stop);
            return true;
        }
        if result.focus_scope.is_some()
            && !available
                .iter()
                .any(|stop| Some(stop.path.as_ref()) == held.as_deref())
            && !held
                .as_deref()
                .is_some_and(|path| reconciler::declares(path, ALERT_CONTEXT))
        {
            // a layer that opens on a group opens on its selected member:
            // a list of choices shows the keyboard where the choice is. A
            // group that leads takes the keyboard from the controls
            // before it: the days of a calendar, under its two buttons
            let first = result.focus_floor;
            let entry = result
                .focus_groups
                .iter()
                .find(|group| group.holds(first) || (group.spec.leads && group.start >= first))
                .map_or(first, |group| group_entry(&result.focus_order, *group));
            if let Some(stop) = result.focus_order.get(entry) {
                self.focus_stop(stop);
            } else if held.is_some() {
                self.blur();
            }
        }
        changed || self.focused() != held
    }

    /// The identity path `rel` has inside this scene — what an app hands
    /// [`Runtime::focus`] when it wants a field by name and the window's
    /// own prefix is not its to guess.
    ///
    /// ```ignore
    /// runtime.focus(&runtime.scene_path("Gate/password"));
    /// ```
    pub fn scene_path(&self, rel: &str) -> String {
        match &self.scene {
            Some(name) => format!("{name}/{rel}"),
            None => rel.to_string(),
        }
    }

    /// Rebuilds everything a finished pass leaves standing: the tables the
    /// input doors read, and the effect queue.
    fn assemble_scene(&self, root: &str) {
        // The effect queue belongs to the PASS that produced it, and only to
        // it: `pump` TAKES the queue and runs what is in it, so refilling it
        // outside a pass re-arms every `.task` under the root — a fresh
        // thread each, on every refill. Which is why `enter_scene` rebuilds
        // the input tables and never this.
        crate::stats::time(crate::stats::Stage::Assemble, || {
            // a pass that ran no body and swept nothing left the
            // retention as it was: the queue and the tables the last
            // assembly built are still the truth. The queue is handed
            // over again, because the pump TAKES it; the tables stay.
            // Each has its own key — the tables are also rebuilt when a
            // scene becomes current again, and that makes no queue.
            let had_root_region = reconciler::pass_has_root_region();
            let queue = match reconciler::assembled_effects(root) {
                Some(queue) => queue,
                None => {
                    let queue: Rc<[motor::state::EffectFn]> =
                        reconciler::assemble_effects(root).into();
                    reconciler::keep_assembled_effects(root, &queue, had_root_region);
                    queue
                }
            };
            effects::set_queue(queue);
            let replaced_root = reconciler::refresh_root_region(root);
            if had_root_region || replaced_root || !reconciler::assembly_is_current(root) {
                crate::stats::note_assembly();
                self.assemble_input(root, had_root_region);
            } else if crate::paranoid::on(crate::paranoid::ASSEMBLE) {
                self.assemble_input_again(root);
            }
        });
    }

    /// Rebuilds this scene's derived input tables from retained entries and
    /// its last rendered root region. Switching scenes never replaces root
    /// registrations or refills the effect queue.
    fn assemble_input(&self, root: &str, had_root_region: bool) {
        // the contexts first: they hold the marks of the pages a
        // navigation stack covers, and the handlers under a covered page
        // are left out by them
        reconciler::assemble_contexts(root);
        reconciler::assemble_handlers(root);
        reconciler::set_assembled_root(root, had_root_region);
    }

    /// The paranoid cross-check of a skipped assembly: build the derived
    /// tables again and see that nothing moved — and that the live tables
    /// still say what the whole retention says.
    fn assemble_input_again(&self, root: &str) {
        let before = reconciler::input_fingerprint();
        self.assemble_input(root, false);
        assert_eq!(
            before,
            reconciler::input_fingerprint(),
            "a skipped assembly left tables that a full one would have changed"
        );
        assert!(
            reconciler::live_tables_match_retention(),
            "the live tables drifted from the retention they follow"
        );
    }

    /// Makes THIS scene the one the thread's assembled tables answer for.
    ///
    /// A window's event arrives long after its frame, and on a thread
    /// with two windows the frame in between may have been the other
    /// one's — which would leave the click map, the handlers and the
    /// editors belonging to the window the hand is NOT in. The retention
    /// holds every scene at once, so the fix is to rebuild this root's
    /// view of it; a single-window app never pays, because the marker
    /// already names its root.
    fn enter_scene(&self) {
        self.enter_theme();
        let Some(root) = self.last_root.borrow().clone() else {
            return;
        };
        if reconciler::assembled_root().as_deref() == Some(root.as_str()) {
            return;
        }
        // The INPUT tables only. The effect queue is the pass's, not the
        // door's: refilling it here re-arms every task under this root, and a
        // thread with it — which two windows alternating frames turn into
        // thousands within seconds.
        crate::stats::note_assembly();
        self.assemble_input(&root, false);
    }

    /// The popovers of the last layout, in paint order — a shell that
    /// presents them on their own surfaces re-slices the display list
    /// by each placement.
    pub fn overlays(&self) -> Vec<OverlayPlacement> {
        self.last_overlays.borrow().clone()
    }

    /// Where popovers may live, in LAYOUT coordinates. The desktop
    /// shell sets the screen's visible frame (an origin left of or
    /// above the window is negative); everyone else leaves the
    /// default — the viewport.
    pub fn set_overlay_bounds(&self, bounds: Option<Rect>) {
        // the shell says this on every frame: only a NEW answer asks
        // for one
        if self.overlay_bounds.get() != bounds {
            self.frame_asked.set(true);
        }
        self.overlay_bounds.set(bounds);
    }

    /// Where the shell is holding an open dialog's WINDOW — content
    /// origin and size, in layout coordinates. The next pass lays the
    /// dialog's content out inside exactly this frame: the window
    /// drives, the content follows. The entry survives a close, so a
    /// reopen lands where the reader left it.
    pub fn set_dialog_frame(&self, path: &str, frame: Rect) {
        let previous = self
            .dialog_frames
            .borrow_mut()
            .insert(path.to_string(), frame);
        if previous != Some(frame) {
            self.frame_asked.set(true);
        }
    }

    /// Runs ONE overlay's dismissal — the road a dialog window's own
    /// close button arrives by (the shell hears `windowShouldClose`,
    /// fires this, and the flipped binding is what closes the window).
    /// An alert's dismissal is its cancel answer. `true` = the overlay
    /// answered and the shell repaints.
    pub fn dismiss_overlay(&self, path: &str) -> bool {
        reconciler::run_action(&format!("{path}/#dismiss"), 1)
    }

    /// An alert that left the scene forgets the spot its window was
    /// dragged to — a dialog keeps its spot, an ask opens centred.
    fn forget_answered_alerts(&self, placed: &[OverlayPlacement]) {
        let mut open = self.open_alerts.borrow_mut();
        let alerts = || {
            placed
                .iter()
                .filter(|overlay| {
                    matches!(overlay.surface, crate::layout::OverlaySurface::Alert(_))
                })
                .map(|overlay| overlay.path.as_str())
        };
        let mut frames = self.dialog_frames.borrow_mut();
        open.retain(|path| {
            let stands = alerts().any(|alert| alert == path);
            if !stands {
                frames.remove(path);
            }
            stands
        });
        for alert in alerts() {
            if !open.iter().any(|path| path == alert) {
                open.push(alert.to_owned());
            }
        }
    }

    /// Moves the environment every body reads — the general door for
    /// what the platform decides at runtime. The next pass rebuilds the
    /// retention once (bodies baked the old values into the scene) and
    /// runs incremental again — whether or not the closure changed
    /// anything, because the door cannot see inside it. The typed doors
    /// ([`Runtime::set_size_class`], [`Runtime::set_system_locale`],
    /// [`Runtime::set_safe_area`], …) compare first, so a report that
    /// changes nothing costs nothing: prefer them.
    ///
    /// ```ignore
    /// runtime.set_environment(|values| values.horizontalSizeClass = SizeClass::Compact);
    /// ```
    pub fn set_environment(&self, update: impl FnOnce(&mut motor::state::EnvironmentValues)) {
        // the values the retained entries share are copied once, here,
        // and every entry keeps the ones it ran in
        update(Rc::make_mut(&mut self.ctx.borrow_mut().values));
        self.env_moved.set(true);
    }

    /// The window's horizontal size class, as the shell reads it from
    /// the platform's traits. Compared first: a rotation that keeps the
    /// class rebuilds nothing. The answer says whether it moved.
    /// Renders this runtime under `theme` instead of the installed one
    /// (builder): the preview road, where a dark scene stands beside a
    /// light one on the same thread. The theme is entered before every
    /// pass and every layout, quietly — the installed theme's version does
    /// not move, so neither scene rebuilds the other.
    pub fn theme(self, theme: crate::theme::Theme) -> Self {
        self.theme.replace(Some(theme));
        self
    }

    /// Moves the runtime's own theme between frames (`None` goes back to
    /// the installed one). Answers whether it moved; when it did, the
    /// next pass rebuilds the retention once, as an installed theme would.
    pub fn set_theme(&self, theme: Option<crate::theme::Theme>) -> bool {
        if *self.theme.borrow() == theme {
            return false;
        }
        self.theme.replace(theme);
        self.theme_moved.set(true);
        self.frame_asked.set(true);
        true
    }

    /// The theme this runtime renders under when it has one of its own.
    pub fn scene_theme(&self) -> Option<crate::theme::Theme> {
        *self.theme.borrow()
    }

    /// Makes this runtime's theme the thread's: its own, or the installed
    /// one when it has none. Every pass, layout and input door enters it.
    fn enter_theme(&self) {
        match *self.theme.borrow() {
            Some(theme) => crate::theme::set_quiet(theme),
            None => crate::theme::restore_installed(),
        }
    }

    pub fn size_class(&self) -> SizeClass {
        self.ctx.borrow().values.horizontalSizeClass
    }

    pub fn set_size_class(&self, class: SizeClass) -> bool {
        if self.ctx.borrow().values.horizontalSizeClass == class {
            return false;
        }
        self.set_environment(|values| values.horizontalSizeClass = class);
        true
    }

    /// The languages the system prefers, as the SHELL reports them —
    /// the door every shell opens at mount, and again when the system's
    /// list moves. The environment follows unless the app pinned a
    /// locale ([`Runtime::set_locale`]); the direction follows the
    /// locale unless pinned ([`Runtime::set_layout_direction`]). A
    /// report that changes nothing costs nothing, and the answer says
    /// whether anything moved — the shell's cue to present a frame.
    pub fn set_system_locale(&self, locale: Locale) -> bool {
        if self.system_locale.borrow().as_ref() == Some(&locale) {
            return false;
        }
        *self.system_locale.borrow_mut() = Some(locale);
        self.settle_locale()
    }

    /// The APP's choice: `Some` pins a locale over whatever the shell
    /// reports — the language a person chose inside the app, or a seed
    /// an example wants kept once a shell speaks — and `None` follows
    /// the system again. The answer says whether the environment moved.
    pub fn set_locale(&self, locale: Option<Locale>) -> bool {
        if *self.pinned_locale.borrow() == locale {
            return false;
        }
        *self.pinned_locale.borrow_mut() = locale;
        self.settle_locale()
    }

    /// The locale in effect — the app's pin, else the system's report,
    /// else what the environment was seeded with. A count, not a copy.
    pub fn locale(&self) -> Locale {
        self.ctx.borrow().values.locale.clone()
    }

    /// Pins the layout direction (`Some`), or lets the locale decide
    /// again (`None`) — the knob a developer turns to see a scene
    /// mirrored without changing its language. The answer says whether
    /// the environment moved.
    pub fn set_layout_direction(&self, direction: Option<LayoutDirection>) -> bool {
        if self.pinned_direction.get() == direction {
            return false;
        }
        self.pinned_direction.set(direction);
        self.settle_locale()
    }

    /// The direction in effect — the pin, else the locale's own. What
    /// every layout pass reads.
    pub fn layout_direction(&self) -> LayoutDirection {
        self.ctx.borrow().values.layoutDirection
    }

    /// Writes the locale and the direction in effect into the
    /// environment — ONCE, together, and only when one of them moved.
    fn settle_locale(&self) -> bool {
        let wanted = {
            let pinned = self.pinned_locale.borrow();
            let system = self.system_locale.borrow();
            pinned.clone().or_else(|| system.clone())
        };
        let mut ctx = self.ctx.borrow_mut();
        // no pin and no report: the seed stands
        let locale = wanted.unwrap_or_else(|| ctx.values.locale.clone());
        let direction = self
            .pinned_direction
            .get()
            .unwrap_or_else(|| locale.direction());
        if ctx.values.locale == locale && ctx.values.layoutDirection == direction {
            return false;
        }
        let values = Rc::make_mut(&mut ctx.values);
        values.locale = locale;
        values.layoutDirection = direction;
        drop(ctx);
        self.env_moved.set(true);
        true
    }

    /// The window's safe area, in layout points: the shell mirrors the
    /// platform's insets (`safeAreaInsets` on a phone) and the next
    /// layout lays the root out inside them. The insets are the window's
    /// as it sees them — `leading` is the LEFT band; a body reading them
    /// through the environment gets them in its own direction.
    pub fn set_safe_area(&self, insets: crate::layout::Edges) {
        if self.safe_area.get() == insets {
            return;
        }
        self.safe_area.set(insets);
        // …and into the environment, so a body can READ them. The root is
        // laid out inside them either way; what needs the numbers is a view
        // that paints THROUGH the band and holds its own content clear — an
        // ambient wash under the status bar, a sheet whose foot lands on the
        // display's own edge. Mirrored rather than exposed only on the
        // runtime because a body reads its environment without a runtime handle.
        self.set_environment(|values| {
            values.safeAreaInsets = motor::state::SafeAreaInsets {
                top: insets.top,
                trailing: insets.trailing,
                bottom: insets.bottom,
                leading: insets.leading,
            };
        });
    }

    pub fn safe_area(&self) -> crate::layout::Edges {
        self.safe_area.get()
    }

    /// The size the window lays its root out at, written where a body
    /// reads it (`environment::<Viewport>()`). A move dirties exactly
    /// the bodies that read it; the frame writing it is the frame that
    /// serves them, so a quiet scene stays quiet to a shell that asks.
    fn note_viewport(&self, proposal: crate::layout::Proposal) {
        let viewport = motor::state::Viewport {
            width: proposal.width.unwrap_or(0.0),
            height: proposal.height.unwrap_or(0.0),
        };
        let quiet = motor::identity::scene_epoch() == self.settled_epoch.get();
        if self.ctx.borrow().values.window.set_viewport(viewport) && quiet {
            self.settled_epoch.set(motor::identity::scene_epoch());
        }
    }

    /// The shell's door for what the platform says about the window —
    /// maximized or not. A body reads it as
    /// `environment::<WindowState>()`, and only the bodies that read
    /// it re-run when it moves. `true` when it moved: the shell presents.
    pub fn set_window_state(&self, state: motor::state::WindowState) -> bool {
        let moved = self.ctx.borrow().values.window.set_state(state);
        if moved {
            self.frame_asked.set(true);
        }
        moved
    }

    /// The software keyboard's height over the window, 0 when it hides.
    /// The bottom inset becomes the larger of the safe area's and this,
    /// so the content stands above the keys instead of under them.
    pub fn set_keyboard_inset(&self, bottom: Px) {
        let bottom = bottom.max(0.0);
        if self.keyboard_inset.get() == bottom {
            return;
        }
        self.keyboard_inset.set(bottom);
        // Its own environment value, and NOT folded into the safe area's:
        // the two bands mean opposite things to a surface that reaches the
        // screen's edge (see `motor::state::KeyboardInset`).
        self.set_environment(|values| values.keyboardInset = motor::state::KeyboardInset(bottom));
    }

    /// The four insets the next layout lays the root inside.
    fn frame_insets(&self) -> crate::layout::Edges {
        let mut insets = self.safe_area.get();
        insets.bottom = insets.bottom.max(self.keyboard_inset.get());
        insets
    }

    /// How many PHYSICAL pixels one layout point covers — what the
    /// shell reads from the screen (`2.0` on a retina display). It
    /// reaches the app through [`crate::custom::PaintCtx::scale`], so
    /// a box that draws parts which TOUCH can put the shared edge on
    /// a whole pixel. The default is `1.0`.
    pub fn set_device_scale(&self, scale: Px) {
        let scale = scale.max(1.0);
        if self.device_scale.get() != scale {
            self.frame_asked.set(true);
        }
        self.device_scale.set(scale);
    }

    /// The screen's scale, as the shell last told it.
    pub fn device_scale(&self) -> Px {
        self.device_scale.get()
    }

    /// "Back", where the platform has a way to ask for it: the Android
    /// button, a swipe from the leading edge, a mouse's side button, the
    /// browser's own arrow.
    ///
    /// ONE thing goes back, the nearest to the reader: an open menu; else
    /// the overlay on top — a popover, an alert (its cancel answer), a
    /// dialog or a sheet; else the navigation stack with a page to leave.
    /// `false` when there was nothing to go back from: the shell then
    /// lets the platform do what it does by default, which on Android is
    /// to leave the app.
    ///
    /// Escape is not this. Escape closes a popover and answers an alert,
    /// and it never closes a sheet or leaves a page.
    pub fn navigate_back(&self) -> bool {
        self.enter_scene();
        if self.close_menu() {
            self.frame_asked.set(true);
            return true;
        }
        // the overlays in the order they were placed: the last is on top
        let top = self
            .last_overlays
            .borrow()
            .last()
            .map(|overlay| overlay.path.clone());
        if let Some(path) = top {
            // a sheet answers `#back`; the others close by the road their
            // own close button and their outside press already take
            let closed = reconciler::run_action(&format!("{path}/#back"), 1)
                || reconciler::run_action(&format!("{path}/#dismiss"), 1);
            if closed {
                self.frame_asked.set(true);
            }
            // an overlay that cannot close still stands between the
            // reader and the pages under it: "back" stops here
            return closed;
        }
        self.dispatch_action(crate::action::NAV_BACK)
    }

    /// Closes every open popover, outermost last — the app-switch
    /// behavior (the desktop shell calls it when the window resigns
    /// key). `true` = something closed and the shell repaints.
    pub fn dismiss_all_overlays(&self) -> bool {
        let paths: Vec<String> = self
            .last_overlays
            .borrow()
            .iter()
            .rev()
            // a dialog is a WINDOW, and windows survive an app switch
            // (its own popovers still close) — without this skip the
            // dialog would dismiss itself on the very key-swap that
            // opens it
            .filter(|overlay| matches!(overlay.surface, crate::layout::OverlaySurface::Layer))
            .map(|overlay| overlay.path.clone())
            .collect();
        let mut closed = false;
        for path in paths {
            closed |= reconciler::run_action(&format!("{path}/#dismiss"), 1);
        }
        // the app switched away: the explanation and the menu go too
        closed | self.clear_tooltip() | self.close_menu()
    }

    /// One beat of the shell's slow clock (the caret-blink timer, a
    /// browser timeout). The delay is this tick seen TWICE over an
    /// unmoved hover: the first beat ages the wait, the second shows.
    /// `true` = the bubble appeared — repaint.
    pub fn tooltip_tick(&self) -> bool {
        let mut life = self.tooltip.borrow_mut();
        let Some(pending) = life.pending.clone() else {
            return false;
        };
        if !life.aged {
            life.aged = true;
            return false;
        }
        life.pending = None;
        life.aged = false;
        drop(life);
        self.interaction.borrow_mut().tooltip = Some((pending.text, pending.side, pending.rect));
        true
    }

    /// Is a tooltip waiting on the clock? The shell uses the answer to
    /// keep its slow clock alive until the bubble has appeared.
    pub fn tooltip_waiting(&self) -> bool {
        self.tooltip.borrow().pending.is_some()
    }

    /// Drops the bubble and the wait. `true` = a bubble was showing —
    /// repaint.
    fn clear_tooltip(&self) -> bool {
        let mut life = self.tooltip.borrow_mut();
        life.pending = None;
        life.aged = false;
        drop(life);
        self.interaction.borrow_mut().tooltip.take().is_some()
    }

    /// A right press (a two-finger tap, a long press): the topmost
    /// `.context_menu(…)` region under it opens its items at the
    /// pointer. A press outside every region closes whatever is open.
    /// `true` = repaint.
    pub fn context_click(&self, x: Px, y: Px) -> bool {
        self.button_pressed(
            x,
            y,
            crate::custom::PointerButton::Secondary,
            self.held.get(),
        )
    }

    /// A press of a button past the primary one — the shell's door for
    /// the context button and the middle one, with what the hand holds.
    ///
    /// The app's box under the pointer hears it first
    /// ([`ElementEvent::ButtonDown`]): a terminal answers the secondary
    /// press with its own menu, an editor the middle one with a paste.
    /// What the box ignores walks on — the secondary press to the
    /// `.context_menu(…)` region under the point, exactly as before; the
    /// middle one to nobody. Whatever answers, an open menu and a tooltip
    /// close first, the platform's manner for any press.
    ///
    /// `true` = something changed and the frame is worth presenting.
    ///
    /// [`ElementEvent::ButtonDown`]: crate::custom::ElementEvent::ButtonDown
    pub fn button_pressed(
        &self,
        x: Px,
        y: Px,
        button: crate::custom::PointerButton,
        modifiers: crate::action::Modifiers,
    ) -> bool {
        self.enter_scene();
        self.note_pointer_source();
        let was_open = self.close_menu();
        let cleared = self.clear_tooltip();
        let over = self
            .hover_target(x, y)
            .and_then(|path| self.pointer_custom_at(&path));
        if let Some(placement) = over {
            let at = Self::local(&placement, x, y);
            let event = crate::custom::ElementEvent::ButtonDown {
                at,
                button,
                modifiers,
            };
            if self.deliver(&placement, event).handled {
                // the box that took the press holds the pointer until the
                // button lifts: a middle drag turns a world wherever the
                // hand runs. A press that opened a menu leaves the hand to
                // the menu, which a held drag picks a row in
                let mut interaction = self.interaction.borrow_mut();
                if interaction.menu.is_none() {
                    interaction.button_grab = Some((placement.path.clone(), button));
                    interaction.pointer = Some(Point { x, y });
                }
                return true;
            }
        }
        match button {
            crate::custom::PointerButton::Secondary => {
                self.context_menu_at(x, y) || was_open || cleared
            }
            crate::custom::PointerButton::Middle => was_open || cleared,
        }
    }

    /// A button past the primary one lifted. The box that took its press
    /// hears [`crate::custom::ElementEvent::ButtonUp`] wherever the hand
    /// is, and lets the pointer go; `true` = it took the lift.
    pub fn button_released(&self, x: Px, y: Px, button: crate::custom::PointerButton) -> bool {
        self.enter_scene();
        let held = self.interaction.borrow().button_grab.clone();
        let Some((path, holding)) = held else {
            return false;
        };
        if holding != button {
            return false;
        }
        self.interaction.borrow_mut().button_grab = None;
        let Some(placement) = self.pointer_custom_at(&path) else {
            return false;
        };
        let at = Self::local(&placement, x, y);
        self.deliver(
            &placement,
            crate::custom::ElementEvent::ButtonUp { at, button },
        )
        .handled
    }

    /// The `.context_menu(…)` region under a secondary press: its handler
    /// hears the point, or its items open there. `false` = no region.
    fn context_menu_at(&self, x: Px, y: Px) -> bool {
        let menus = self.last_menus.borrow();
        let region = self
            .reachable(&menus, |floor| floor.menus)
            .iter()
            .rev()
            .find(|region| region.rect.contains(x, y))
            .cloned();
        let Some(region) = region else {
            return false;
        };
        drop(menus);
        // The app asked to hear this one: it gets the point and answers it
        // however it likes, and the runtime opens nothing. Whichever region is
        // INNER wins the press, which is the same precedence a menu of items
        // has — the two doors are one gesture with two answers.
        if let Some(handler) = region.on_click {
            handler.0(Point { x, y });
            return true;
        }
        self.open_menu(Point { x, y }, region.items, region.direction);
        true
    }

    /// Opens `items` at `at`, a point of the scene, outside any event: the
    /// door for a menu whose items are known only later — a page in another
    /// thread that first asks its own script whether to show one. The same
    /// menu a box opens from inside an event, with the same manners.
    pub fn open_menu_at(&self, at: Point, items: Vec<crate::views::MenuItem>) {
        self.open_menu(at, items.into(), self.layout_direction());
        self.request_frame();
    }

    /// Opens `items` AT a point of the scene — the one road, whether the
    /// right press found a `.context_menu(…)` region or the app's own
    /// box asked from inside an event ([`crate::custom::EventCtx::open_menu`]).
    /// One road, so the dismiss, the outside press and the row that
    /// fires on the down are the same for both.
    fn open_menu(
        &self,
        at: Point,
        items: std::rc::Rc<[crate::views::MenuItem]>,
        direction: LayoutDirection,
    ) {
        let entries: Vec<Option<std::sync::Arc<str>>> = items
            .iter()
            .map(|item| match item {
                crate::views::MenuItem::Action { label, .. } => Some(label.clone()),
                crate::views::MenuItem::Divider => None,
            })
            .collect();
        *self.menu_items.borrow_mut() = Some(items);
        self.interaction.borrow_mut().menu = Some(crate::layout::MenuOpen {
            at,
            entries,
            hovered: None,
            direction,
        });
    }

    /// Closes the open menu without firing anything. `true` = one was
    /// open — repaint.
    fn close_menu(&self) -> bool {
        self.menu_items.borrow_mut().take();
        self.interaction.borrow_mut().menu.take().is_some()
    }

    /// How far a pressed pointer travels before the press becomes a
    /// lift — under it, a click stays a click.
    const DRAG_THRESHOLD: Px = 4.0;

    /// The room the run keeps after the caret when it scrolls to the
    /// right edge — the caret's own width, so the bar stays whole.
    const CARET_ROOM: Px = 2.0;

    /// The compatible drop region under a point — the INNERMOST of the
    /// topmost, by GEOMETRY: a drag lands through every opaque hover
    /// gate, which is the transparent catcher the dock wanted.
    ///
    /// The reverse walk is load-bearing twice. The regions are recorded
    /// outer before inner, so walking back answers with the innermost
    /// accepting target; and overlays are drained AFTER the root, so
    /// walking back is also the only reason a target inside a popover
    /// beats the one on the page underneath it.
    fn drop_at(
        &self,
        x: Px,
        y: Px,
        value: &dyn std::any::Any,
    ) -> Option<crate::layout::DropRegion> {
        let drops = self.last_drops.borrow();
        self.reachable(&drops, |floor| floor.drops)
            .iter()
            .rev()
            .find(|region| region.rect.contains(x, y) && region.accepts == value.type_id())
            .cloned()
    }

    /// Where a point sits inside a target's OWN box — never the
    /// visible slice, so a half-scrolled target keeps honest quadrants.
    fn drop_point(region: &crate::layout::DropRegion, x: Px, y: Px) -> crate::layout::DropPoint {
        crate::layout::DropPoint {
            local: Point {
                x: x - region.frame.origin.x,
                y: y - region.frame.origin.y,
            },
            size: region.frame.size,
            direction: region.direction,
        }
    }

    /// Tells the box under the drag where the hand is, and the box the
    /// drag just LEFT that it is over — one enter, one leave, in that
    /// order, so an app that writes state from both never sees two
    /// live previews. `true` = a closure ran (the state it wrote will
    /// repaint on its own).
    fn note_drag_preview(&self, region: Option<&crate::layout::DropRegion>, x: Px, y: Px) -> bool {
        let entering =
            region.and_then(|region| region.over.as_ref().map(|over| (region.rect, over.clone())));
        let leaving = {
            let current = self.drag_preview.borrow();
            match (&*current, &entering) {
                // the same box, still under the hand: only the point moved
                (Some((rect, _)), Some((next, _))) if rect == next => None,
                (Some((_, over)), _) => Some(over.clone()),
                (None, _) => None,
            }
        };
        let mut ran = false;
        if let Some(over) = leaving {
            (over.0)(None);
            ran = true;
        }
        if let Some((rect, over)) = entering {
            let at = region.map(|region| Self::drop_point(region, x, y));
            (over.0)(at);
            *self.drag_preview.borrow_mut() = Some((rect, over));
            ran = true;
        } else {
            *self.drag_preview.borrow_mut() = None;
        }
        ran
    }

    /// The drag ends: whoever was previewing hears `None`, once.
    fn clear_drag_preview(&self) -> bool {
        let previous = self.drag_preview.borrow_mut().take();
        match previous {
            Some((_, over)) => {
                (over.0)(None);
                true
            }
            None => false,
        }
    }

    /// A live drag follows the pointer: the label chip moves, the
    /// compatible target under it rings, the scene's hover stays
    /// quiet. `Some(repaint)` when a drag owns the move.
    fn note_drag_move(&self, x: Px, y: Px) -> Option<bool> {
        // past the threshold, the armed press lifts
        let lift = {
            let armed = self.drag_armed.borrow();
            armed.as_ref().and_then(|(builder, pressed_at)| {
                let far = (x - pressed_at.x).hypot(y - pressed_at.y) >= Self::DRAG_THRESHOLD;
                (far && self.drag_value.borrow().is_none()).then(|| builder.clone())
            })
        };
        if let Some(builder) = lift {
            let payload = (builder.0)();
            let region = self.drop_at(x, y, &*payload.value);
            let over = region.as_ref().map(|region| region.rect);
            self.note_drag_preview(region.as_ref(), x, y);
            *self.drag_value.borrow_mut() = Some(payload.value);
            let mut interaction = self.interaction.borrow_mut();
            // the click dies at the lift: nothing fires on the release
            interaction.pressed = None;
            interaction.hovered = None;
            interaction.pointer = Some(Point { x, y });
            interaction.drag = Some(crate::layout::DragLive {
                label: payload.label,
                at: Point { x, y },
                over,
            });
            drop(interaction);
            let _ = self.clear_tooltip();
            return Some(true);
        }
        let value = self.drag_value.borrow().clone()?;
        let region = self.drop_at(x, y, &*value);
        let over = region.as_ref().map(|region| region.rect);
        // the app hears the place first: the state it writes and the
        // stamp below land in the SAME frame, never a step apart
        let previewed = self.note_drag_preview(region.as_ref(), x, y);
        let mut interaction = self.interaction.borrow_mut();
        let live = interaction.drag.as_mut()?;
        let moved = live.at != (Point { x, y }) || live.over != over;
        live.at = Point { x, y };
        live.over = over;
        interaction.pointer = Some(Point { x, y });
        Some(moved || previewed)
    }

    /// Did the last press land on a drag source? The web's element
    /// mode asks right after a press, and opens its pointer-move door
    /// ONLY when the answer is yes — a hover with no button down can
    /// never reach the engine there, which is how that mode keeps its
    /// zero-patch hover by construction instead of by policy.
    pub fn drag_armed(&self) -> bool {
        self.drag_armed.borrow().is_some() || self.drag_value.borrow().is_some()
    }

    /// Ends the drag without landing it. `true` = one was live.
    fn cancel_drag(&self) -> bool {
        self.drag_armed.borrow_mut().take();
        self.drag_value.borrow_mut().take();
        let previewed = self.clear_drag_preview();
        self.interaction.borrow_mut().drag.take().is_some() || previewed
    }

    /// The row under a point of the OPEN menu — the same walk the
    /// panel painted, shared in the layout module.
    fn menu_row_at(&self, x: Px, y: Px) -> Option<(Option<usize>, bool)> {
        let interaction = self.interaction.borrow();
        let open = interaction.menu.as_ref()?;
        let frame = self
            .last_overlays
            .borrow()
            .iter()
            .find(|overlay| overlay.path == crate::layout::MENU_PATH)
            .map(|overlay| overlay.frame)?;
        let inside = frame.contains(x, y);
        Some((
            crate::layout::menu_row_at(frame, &open.entries, x, y),
            inside,
        ))
    }

    /// The nearest interactive hit under the point that is NOT the
    /// box's own — the ancestor a RISING press arms. Only the TOPMOST
    /// entry of the box's path is skipped: a `.on_click` wrapped
    /// straight around the box shares its identity scope, and that
    /// wrapper is exactly the affordance the rise exists to reach.
    fn hit_above(&self, own: &str, x: Px, y: Px) -> Option<String> {
        let hits = self.last_hits.borrow();
        let mut skipped_own = false;
        for (path, rect) in self.reachable(&hits, |floor| floor.hits).iter().rev() {
            if !rect.contains(x, y) {
                continue;
            }
            if !skipped_own && path == own {
                skipped_own = true;
                continue;
            }
            return Some(path.clone());
        }
        None
    }

    /// The topmost tooltip region under the pointer — paint order, so
    /// the last one wins, mirroring the hits.
    fn tooltip_at(&self, x: Px, y: Px) -> Option<crate::layout::TooltipRegion> {
        let tooltips = self.last_tooltips.borrow();
        self.reachable(&tooltips, |floor| floor.tooltips)
            .iter()
            .rev()
            .find(|region| region.rect.contains(x, y))
            .cloned()
    }

    /// Follows the hover: a region under the pointer arms the wait, a
    /// bare stretch clears it, and the shown bubble lives exactly as
    /// long as the pointer stays inside ITS anchor. `true` = repaint.
    fn note_tooltip_hover(&self, x: Px, y: Px) -> bool {
        let region = self.tooltip_at(x, y);
        let mut interaction = self.interaction.borrow_mut();
        if let Some((_, _, anchor)) = &interaction.tooltip {
            match &region {
                Some(hovered) if hovered.rect == *anchor => return false,
                _ => {
                    interaction.tooltip = None;
                    let mut life = self.tooltip.borrow_mut();
                    life.pending = region.filter(|_| interaction.pressed.is_none());
                    life.aged = false;
                    return true;
                }
            }
        }
        let pressed = interaction.pressed.is_some();
        drop(interaction);
        let mut life = self.tooltip.borrow_mut();
        match region {
            Some(region) if !pressed => {
                let same = life
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.rect == region.rect);
                if !same {
                    life.pending = Some(region);
                    life.aged = false;
                }
            }
            _ => {
                life.pending = None;
                life.aged = false;
            }
        }
        false
    }

    /// Should a press at this point drag the WINDOW? True inside a
    /// `.window_drag_region()` where no interactive target wins — a
    /// button on the scene's own title bar still clicks.
    pub fn window_drag_at(&self, x: Px, y: Px) -> bool {
        let blocked = {
            let hits = self.last_hits.borrow();
            crate::layout::hit_test(self.reachable(&hits, |floor| floor.hits), x, y).is_some()
        };
        if blocked {
            return false;
        }
        self.last_drag_regions
            .borrow()
            .iter()
            .any(|region| region.contains(x, y))
    }

    /// Which native host sits under this point — for a shell that OWNS
    /// its page pixels and routes the hand to the page itself (the
    /// Linux shell; a shell with platform views never asks, the view
    /// takes the event on its own). The topmost host whose box, cut to
    /// what its clip lets through, holds the point — unless an
    /// interactive target wins there, the rule the drag handle keeps: a
    /// button floating over a page still clicks. A host under a modal
    /// is out of reach with everything else the floor covers.
    pub fn host_at(&self, x: Px, y: Px) -> Option<String> {
        let taken = {
            let hits = self.last_hits.borrow();
            crate::layout::hit_test(self.reachable(&hits, |floor| floor.hits), x, y).is_some()
        };
        if taken {
            return None;
        }
        let hosts = self.last_hosts.borrow();
        self.reachable(&hosts, |floor| floor.hosts)
            .iter()
            .rev()
            .find(|host| {
                let window = Rect {
                    origin: Point {
                        x: host.frame.origin.x + host.visible.origin.x,
                        y: host.frame.origin.y + host.visible.origin.y,
                    },
                    size: host.visible.size,
                };
                window.contains(x, y)
            })
            .map(|host| host.path.clone())
    }

    /// Which of the window's own buttons sits at this point, topmost
    /// first. Unlike the drag handle, the control WINS by design: it
    /// IS the button, and the platform (not the scene) activates it.
    pub fn window_control_at(&self, x: Px, y: Px) -> Option<crate::layout::WindowControl> {
        self.last_control_regions
            .borrow()
            .iter()
            .rev()
            .find(|(_, region)| region.contains(x, y))
            .map(|(control, _)| *control)
    }

    fn with_parts(ctx: Context, text: Rc<dyn TextEngine>) -> Self {
        // a runtime is born into its OWN world: whatever a previous
        // runtime retained on this thread dies here — path identity
        // means nothing across two runtimes, and stale reads pointing
        // at old state slots would kill invalidation silently. App
        // state declared outside any pass has no owner and survives.
        crate::reconciler::reset_world();
        crate::effects::reset();
        crate::viewport::reset();
        motor::identity::reset_world();
        Self::assembled(None, ctx, text)
    }

    /// [`Self::with_parts`] for a named scene: the same fresh world, cut
    /// to this scene's own subtree so the thread's other windows keep
    /// theirs.
    fn scene_with_parts(name: Rc<str>, ctx: Context, text: Rc<dyn TextEngine>) -> Self {
        crate::reconciler::forget_under(&name);
        motor::identity::reset_scene(&name);
        Self::assembled(Some(name), ctx, text)
    }

    fn assembled(scene: Option<Rc<str>>, mut ctx: Context, text: Rc<dyn TextEngine>) -> Self {
        // a seed that names only a locale takes the locale's direction;
        // one that names a direction keeps it (nothing is shared yet, so
        // the write copies nothing and moves no environment)
        if ctx.values.layoutDirection == LayoutDirection::LeftToRight {
            let direction = ctx.values.locale.direction();
            if direction != ctx.values.layoutDirection {
                Rc::make_mut(&mut ctx.values).layoutDirection = direction;
            }
        }
        let runtime = Runtime {
            ctx: RefCell::new(ctx),
            env_moved: Cell::new(false),
            scene,
            last_root: RefCell::new(None),
            last_root_type: Cell::new(None),
            last_hits: RefCell::new(Vec::new()),
            last_sites: RefCell::new(Vec::new()),
            observation_lifetime: RefCell::new(Rc::new(())),
            last_hover_sensitive: RefCell::new(Vec::new()),
            last_sensitive_groups: RefCell::new(Vec::new()),
            hover_move_had_more: Cell::new(false),
            drops_unseen: Cell::new(false),
            hosted_handlers: RefCell::new(HashMap::default()),
            menu_keys: RefCell::new(None),
            interaction: RefCell::new(Interaction::default()),
            pointer_modifiers: std::cell::Cell::new(crate::action::Modifiers::NONE),
            text,
            images: Rc::new(RawImages::default()),
            cache: MeasureCache::default(),
            scroll_offsets: RefCell::new(HashMap::default()),
            dom_viewports: RefCell::new(HashMap::default()),
            island_boxes: RefCell::new(HashMap::default()),
            island_hits: RefCell::new(HashMap::default()),
            #[cfg(feature = "canvas")]
            island_surfaces: RefCell::new(HashMap::default()),
            dom_customs: RefCell::new(Vec::new()),
            last_scrolls: RefCell::new(Vec::new()),
            last_modal_floor: std::cell::Cell::new(None),
            focus: RefCell::new(None),
            focus_visible: Cell::new(true),
            focused_policy: RefCell::new(None),
            focus_heard: RefCell::new((None, None)),
            carets: RefCell::new(HashMap::default()),
            caret_phase: Cell::new(CaretPhase::Visible),
            utf16_memo: RefCell::new(None),
            goal_column: Cell::new(None),
            accessibility: RefCell::new(crate::accessibility::State::default()),
            last_fields: RefCell::new(Vec::new()),
            last_focus_order: RefCell::new(Vec::new()),
            last_focus_groups: RefCell::new(Vec::new()),
            group_orphan: RefCell::new(None),
            keyboard_inherited: Cell::new(false),
            last_focus_floor: Cell::new(0),
            navigation_scopes: RefCell::new(Vec::new()),
            last_splits: RefCell::new(Vec::new()),
            last_customs: RefCell::new(Vec::new()),
            last_hosts: RefCell::new(Vec::new()),
            webview_evals: RefCell::new(HashMap::default()),
            webview_snaps: RefCell::new(HashMap::default()),
            webview_eval_next: Cell::new(0),
            live_ledger: RefCell::new(motor::hash::FxHashMap::default()),
            theme_version: Cell::new(crate::theme::version()),
            theme: RefCell::new(None),
            theme_moved: Cell::new(false),
            code_version: Cell::new(code_version()),
            overrides_version: Cell::new(crate::provenance::overrides_version()),
            keymap: RefCell::new(HashMap::default()),
            scoped_keymap: RefCell::new(HashMap::default()),
            chords: RefCell::new(Vec::new()),
            pending: RefCell::new(Vec::new()),
            key_resolver: RefCell::new(None),
            key_platform: Cell::new(crate::action::KeyPlatform::default()),
            board_key: Cell::new(false),
            modifier_tap: Cell::new(None),
            chord_sink: RefCell::new(None),
            chord_announced: Cell::new(false),
            held: Cell::new(crate::action::Modifiers::NONE),
            modifier_sink: RefCell::new(None),
            key_sink: RefCell::new(None),
            touch_fresh: Cell::new(false),
            task_driver: RefCell::new(None),
            overlay_layers: Cell::new(false),
            thumb_layers: Cell::new(false),
            pending_aged: Cell::new(false),
            wheel_latch: RefCell::new(None),
            measures: RefCell::new(HashMap::default()),
            scroll_commands: RefCell::new(HashMap::default()),
            scroll_targets: RefCell::new(HashMap::default()),
            element_reveals: RefCell::new(HashMap::default()),
            answered: RefCell::new(Answered::default()),
            loans: RefCell::new(crate::loans::Loans::default()),
            focus_returns: RefCell::new(crate::loans::Returns::default()),
            animator: RefCell::new(crate::anim::Animator::default()),
            last_proposal: Cell::new(None),
            last_overlays: RefCell::new(Vec::new()),
            last_tooltips: RefCell::new(Vec::new()),
            last_menus: RefCell::new(Vec::new()),
            menu_items: RefCell::new(None),
            last_drag_sources: RefCell::new(Vec::new()),
            last_drops: RefCell::new(Vec::new()),
            last_drop_rings: RefCell::new(Vec::new()),
            drag_armed: RefCell::new(None),
            pressed_clicks: Cell::new(1),
            pressed_modifiers: Cell::new(crate::action::Modifiers::NONE),
            field_unit_anchor: Cell::new(None),
            field_sweep_held: Cell::new(false),
            touch: RefCell::new(crate::touch::Recognizer::new()),
            touch_modality: Cell::new(false),
            in_touch: Cell::new(false),
            press_held: Cell::new(0.0),
            drag_value: RefCell::new(None),
            drag_preview: RefCell::new(None),
            tooltip: RefCell::new(TooltipLife::default()),
            last_drag_regions: RefCell::new(Vec::new()),
            last_control_regions: RefCell::new(Vec::new()),
            last_thumbs: RefCell::new(Vec::new()),
            overlay_bounds: Cell::new(None),
            dialog_frames: RefCell::new(HashMap::default()),
            dialog_geometry: dialog_geometry::Registry::default(),
            open_alerts: RefCell::new(Vec::new()),
            device_scale: Cell::new(1.0),
            safe_area: Cell::new(crate::layout::Edges::ZERO),
            keyboard_inset: Cell::new(0.0),
            system_locale: RefCell::new(None),
            pinned_locale: RefCell::new(None),
            pinned_direction: Cell::new(None),
            last_insets: Cell::new(crate::layout::Edges::ZERO),
            dom: RefCell::new(crate::dom::DomLowering::default()),
            root_boundary: RefCell::new(None),
            frame_asked: Cell::new(true),
            settled_epoch: Cell::new(u64::MAX),
            pump_fresh: Cell::new(true),
            printless: Cell::new(false),
        };
        // Escape closes the innermost popover — pre-bound in the
        // reserved context so apps never wire it (and never lose it)
        runtime
            .scoped_keymap
            .borrow_mut()
            .entry(OVERLAY_CONTEXT)
            .or_default()
            .insert(KeyPattern::key(crate::action::Key::Escape), OVERLAY_DISMISS);
        // an alert's answers, pre-bound the same way: Escape and the
        // mac's ⌘. are its cancel, Return its default button
        {
            use crate::action::Key;
            let mut scoped = runtime.scoped_keymap.borrow_mut();
            let alert = scoped.entry(ALERT_CONTEXT).or_default();
            alert.insert(KeyPattern::key(Key::Escape), ALERT_CANCEL);
            alert.insert(KeyPattern::command(Key::Char('.')), ALERT_CANCEL);
            alert.insert(KeyPattern::key(Key::Enter), ALERT_DEFAULT);
            // the keys that leave the month a calendar shows. The days are
            // a group, and the group takes an arrow first: one reaches the
            // keymap only from the edge of the days
            let calendar = scoped.entry(crate::action::CALENDAR_CONTEXT).or_default();
            calendar.insert(KeyPattern::key(Key::Up), crate::action::CALENDAR_UP);
            calendar.insert(KeyPattern::key(Key::Down), crate::action::CALENDAR_DOWN);
            calendar.insert(KeyPattern::key(Key::Left), crate::action::CALENDAR_LEFT);
            calendar.insert(KeyPattern::key(Key::Right), crate::action::CALENDAR_RIGHT);
            calendar.insert(
                KeyPattern::key(Key::PageUp),
                crate::action::CALENDAR_PREVIOUS_MONTH,
            );
            calendar.insert(
                KeyPattern::key(Key::PageDown),
                crate::action::CALENDAR_NEXT_MONTH,
            );
            // "back" by the keyboard, while a navigation stack has a page
            // to leave: the accelerator with `[`, and Alt with the left
            // arrow. Never Escape
            let nav = scoped.entry(crate::action::NAV_CONTEXT).or_default();
            nav.insert(KeyPattern::command(Key::Char('[')), crate::action::NAV_BACK);
            let mut alt_left = KeyPattern::key(Key::Left);
            alt_left.option = true;
            nav.insert(alt_left, crate::action::NAV_BACK);
            // "find", while the page on top of a stack has a search field
            scoped
                .entry(crate::action::NAV_FIND_CONTEXT)
                .or_default()
                .insert(KeyPattern::command(Key::Char('f')), crate::action::NAV_FIND);
            // "refresh", while the page on top of a stack can load again
            scoped
                .entry(crate::action::NAV_REFRESH_CONTEXT)
                .or_default()
                .insert(
                    KeyPattern::command(Key::Char('r')),
                    crate::action::NAV_REFRESH,
                );
        }
        runtime
    }

    pub fn context(&self) -> Context {
        self.ctx.borrow().clone()
    }

    /// Environment, theme and code rebuild only this runtime's retained scene.
    /// Other windows may receive input before their next frame and must keep
    /// the callbacks corresponding to the picture they still display.
    fn invalidate_scene(&self) {
        match self.scene.as_deref() {
            Some(scene) => reconciler::clear_under(scene),
            None => reconciler::clear(),
        }
    }

    /// One incremental pass: walk with skips, isolated re-runs of dirty
    /// views the walk missed, effect-queue reassembly, and the sweep.
    /// Returns both outputs (print and layout) still holding references.
    fn render_pass<R: View>(&self, root: &R) -> NodeList {
        // the tokens the bodies read are this runtime's, not the last scene's
        self.enter_theme();
        let _accessibility =
            crate::accessibility::CaptureScope::enter(self.accessibility.borrow().enabled);
        // virtualized bodies read LAST frame's region geometry (offset
        // taken NOW — a wheel that just moved it must reach the window
        // math) — published fresh before every pass
        {
            let offsets = self.scroll_offsets.borrow();
            let applied = self.scroll_targets.borrow();
            let last_scrolls = self.last_scrolls.borrow();
            if last_scrolls.is_empty() {
                // the FLOW frame never lays out, so no measured region
                // exists — the browser's own reports stand in: offset
                // from the scroll events, viewport from the observer,
                // extents from the app (the window math's authority)
                let viewports = self.dom_viewports.borrow();
                crate::viewport::publish(offsets.keys().map(|path| {
                    (
                        path.clone(),
                        crate::viewport::RegionSnapshot {
                            offset_y: offsets.get(path).copied().unwrap_or_default().y,
                            viewport: viewports.get(path).map(|box_| box_.1).unwrap_or(
                                self.last_proposal
                                    .get()
                                    .and_then(|p| p.height)
                                    .unwrap_or(600.0),
                            ),
                            row_extent: 0.0,
                            offsets: None,
                            applied: applied.get(path).cloned(),
                        },
                    )
                }));
            } else {
                crate::viewport::publish(last_scrolls.iter().filter_map(|region| {
                    let row_extent = region.row_extent?;
                    Some((
                        region.path.clone(),
                        crate::viewport::RegionSnapshot {
                            offset_y: offsets.get(&region.path).copied().unwrap_or_default().y,
                            viewport: region.frame.size.height,
                            row_extent,
                            offsets: region.row_offsets.clone(),
                            applied: applied.get(&region.path).cloned(),
                        },
                    ))
                }));
            }
        }
        // new theme = stale retention (bodies baked old tokens into
        // the scene): rebuild once and continue incremental
        let theme_version = crate::theme::version();
        if self.theme_version.get() != theme_version {
            self.theme_version.set(theme_version);
            self.invalidate_scene();
        }
        // new code: every body runs again, the new code in place of the
        // old — the state stays where it is
        let code_version = code_version();
        if self.code_version.get() != code_version {
            self.code_version.set(code_version);
            self.invalidate_scene();
        }
        // the same for a moved override table: the retained nodes carry
        // the modifiers of the last table
        let overrides_version = crate::provenance::overrides_version();
        if self.overrides_version.get() != overrides_version {
            self.overrides_version.set(overrides_version);
            self.invalidate_scene();
        }
        // the same for a moved environment: a body that read the size
        // class baked its answer into the scene it retained
        if self.env_moved.replace(false) {
            self.invalidate_scene();
        }
        // …and a theme of the runtime's own that moved: the bodies baked
        // the old tokens, as they do for an installed theme
        if self.theme_moved.replace(false) {
            self.invalidate_scene();
        }
        effects::reset();
        // the dirt this pass serves leaves the registry now: what a body
        // writes DURING the pass stays for the next one, and another
        // scene's dirt stays queued for that scene. The first pass does
        // not know its root yet — it reads everything and consumes under
        // the root it finds
        let (dirty, snapshot) = match self.last_root.borrow().as_deref() {
            Some(root) => (motor::identity::take_dirty_under(root), None),
            None => {
                let snapshot = motor::identity::dirty_snapshot();
                (snapshot.clone(), Some(snapshot))
            }
        };
        reconciler::begin_pass(dirty);
        motor::identity::begin_pass();

        let mut nodes = NodeList::new();
        {
            // the scene's own segment goes down FIRST, so it is the root
            // the sweep, the dirty drain and the retention all scope by
            let _scene = self
                .scene
                .as_ref()
                .map(|name| motor::identity::enter(name.to_string()));
            let ctx = self.ctx.borrow().clone();
            root.render_into(&ctx, &mut nodes);
        }

        let pass_root = motor::identity::current_pass_root();
        if let Some(pass_root) = &pass_root {
            reconciler::run_isolated(pass_root);
        }

        crate::stats::time(crate::stats::Stage::Sweep, || {
            let dead = motor::identity::end_pass();
            reconciler::forget(&dead);
            if let Some(pass_root) = &pass_root {
                // the twin of the sweep above, for views with no state of their own
                reconciler::sweep_stale(pass_root);
            }
        });

        if let Some(pass_root) = &pass_root {
            self.assemble_scene(pass_root);
            // with the editors of THIS pass assembled, dead fields
            // release their carets, auto-focus memory and the focus
            self.release_dead_input();
            if let Some(snapshot) = &snapshot {
                motor::identity::consume_dirty(pass_root, snapshot);
            }
            *self.last_root.borrow_mut() = Some(pass_root.clone());
        }
        self.last_root_type.set(Some(std::any::TypeId::of::<R>()));
        reconciler::end_pass();
        // every pass teaches the stable frame its boundary — a print, a
        // settle and a frame pass alike, and a runtime handed another
        // root view learns the new one here
        *self.root_boundary.borrow_mut() = nodes.root_boundary().map(str::to_string);
        nodes
    }

    /// Fires the interactive target's action (the key comes from the
    /// hit-test over `LayoutResult::hits`). `false` = target not
    /// registered.
    pub fn activate(&self, path: &str) -> bool {
        self.activate_clicks(path, 1)
    }

    /// The same fire, carrying the platform's click count — what a
    /// press that arrived through [`Runtime::pointer_clicked`] hands
    /// the app.
    pub fn activate_clicks(&self, path: &str, clicks: u8) -> bool {
        self.enter_scene();
        reconciler::run_action(path, clicks)
    }

    // MARK: - Pointer (resolved BEFORE layout — the LAW)

    /// Runs a pointer road and then tells the views the pointer left
    /// one and arrived at another.
    ///
    /// EVERY road that can move the hover comes through here, instead
    /// of each of the seven places that assign it — a law spread over
    /// seven sites is a law with six chances to be forgotten, and the
    /// last one that happened cost a whole round.
    ///
    /// It fires OUTSIDE every borrow this file holds: an app's closure
    /// may come straight back in through the front door, and a hover
    /// that fired mid-borrow would meet a runtime busy with itself.
    fn watching_hover<T>(&self, road: impl FnOnce() -> T) -> (T, bool) {
        // nobody asked: the road runs and not one path is copied
        if !reconciler::hover_watched() {
            return (road(), false);
        }
        let before = self.interaction.borrow().hovered.clone();
        let out = road();
        let after = self.interaction.borrow().hovered.clone();
        if before == after {
            return (out, false);
        }
        let told = |path: Option<&str>, inside: u8| match path {
            Some(path) => {
                reconciler::run_action(&format!("{path}/{}", reconciler::HOVER_KEY), inside)
            }
            None => false,
        };
        // left first, then arrived: a view that hands its state to the
        // next one must not be told it is gone AFTER the next one was
        // told it is here
        let left = told(before.as_deref(), 0);
        let arrived = told(after.as_deref(), 1);
        (out, left || arrived)
    }

    /// The target under the point, against the last layout's hits.
    fn hover_target(&self, x: Px, y: Px) -> Option<String> {
        let hits = self.last_hits.borrow();
        crate::layout::hit_test(self.reachable(&hits, |floor| floor.hits), x, y).map(str::to_string)
    }

    /// The tail of a placed list the pointer may still reach: a modal
    /// layer draws ONE line across every list, and nothing recorded
    /// under it answers — not where the layer paints and not beside
    /// it either, because a modal owns what it covers whole. `mark` is
    /// that layer's own count on THIS list.
    ///
    /// One line across ALL of them: a layer that eats the wheel but
    /// not the right press is a modal with holes, and the holes are
    /// where the bugs live.
    ///
    /// The line is drawn HERE and not inside `hit_test`, because the
    /// window's own buttons ask that function directly, and a modal
    /// must not swallow the traffic lights of the window it sits in.
    fn reachable<'a, T>(
        &self,
        items: &'a [T],
        mark: fn(&crate::layout::ModalFloor) -> usize,
    ) -> &'a [T] {
        let floor = self.last_modal_floor.get().map_or(0, |floor| mark(&floor));
        &items[floor.min(items.len())..]
    }

    /// Pointer moved. `true` = the visible state changed (the shell
    /// repaints). During a press, hover only re-resolves against the
    /// pressed target: dragging out drops the visual, coming back
    /// re-arms it (AppKit).
    ///
    /// The move carries what the hand is HOLDING, the same as the
    /// press. The framework spends none of it: a box under the pointer
    /// is the only one that knows whether a held command makes its
    /// content a door, and it wants to say so BEFORE the press.
    ///
    /// The runtime remembers them, so a hover that re-resolves after a
    /// layout — content sliding under a still hand — replays the move
    /// the way it really was.
    pub fn pointer_moved(
        &self,
        x: Px,
        y: Px,
        modifiers: impl Into<crate::action::Modifiers>,
    ) -> bool {
        self.enter_scene();
        self.note_pointer_source();
        let modifiers = modifiers.into();
        self.pointer_modifiers.set(modifiers);
        let (repaint, told) = self.watching_hover(|| self.pointer_moved_road(x, y, modifiers));
        repaint || told
    }

    fn pointer_moved_road(&self, x: Px, y: Px, modifiers: crate::action::Modifiers) -> bool {
        // a box holding the press of a button past the primary one hears
        // the move as that button's
        let held = self.interaction.borrow().button_grab.clone();
        if let Some((path, button)) = held {
            self.interaction.borrow_mut().pointer = Some(Point { x, y });
            if let Some(placement) = self.pointer_custom_at(&path) {
                let at = Self::local(&placement, x, y);
                let event = crate::custom::ElementEvent::ButtonMoved {
                    at,
                    button,
                    modifiers,
                };
                return self.deliver(&placement, event).handled;
            }
            // the box left the scene mid-drag: the gesture ends with it
            self.interaction.borrow_mut().button_grab = None;
            return false;
        }
        // a live divider drag owns the pointer: the move becomes a lane
        // extent, the retained writer reaches the binding, and the app's
        // state change re-lays the frame — hover stays untouched
        let dragging = self.interaction.borrow().split_drag.clone();
        if let Some(path) = dragging {
            self.interaction.borrow_mut().pointer = Some(Point { x, y });
            return self.drag_split(&path, x, y);
        }
        // a thumb under the hand owns the pointer the same way
        let thumb = self.interaction.borrow().thumb_drag.clone();
        if let Some(thumb) = thumb {
            self.interaction.borrow_mut().pointer = Some(Point { x, y });
            return self.drag_thumb(&thumb, x, y);
        }
        // a field under a sweeping hand owns the pointer the same way:
        // the anchor stays where the press dropped it and the caret
        // follows the x. Past the border the caret lands on whatever
        // that x names in TEXT space, so the run rolls with the hand —
        // a hand held perfectly still does not roll on, because no
        // clock lives in here
        let swept = self.interaction.borrow().field_drag.clone();
        if let Some(path) = swept {
            self.interaction.borrow_mut().pointer = Some(Point { x, y });
            if self.field_sweep_held.get() {
                return false;
            }
            return self.sweep_to(&path, x, y);
        }
        // a box that took the press owns every move until the release —
        // dragging a selection past the frame is one gesture, not two
        let grabbed = self.interaction.borrow().element_grab.clone();
        if let Some(path) = grabbed {
            self.interaction.borrow_mut().pointer = Some(Point { x, y });
            if let Some(placement) = self.pointer_custom_at(&path) {
                let at = Self::local(&placement, x, y);
                let event = crate::custom::ElementEvent::PointerMoved {
                    at,
                    pressed: true,
                    modifiers,
                };
                return self.deliver(&placement, event).handled;
            }
            // the box left the scene mid-drag: the gesture ends with it
            self.interaction.borrow_mut().element_grab = None;
            return false;
        }
        // a live (or lifting) drag owns the move whole
        if let Some(repaint) = self.note_drag_move(x, y) {
            return repaint;
        }
        // an open menu sits above the scene: a move inside it moves
        // the row highlight and nothing underneath hears a thing
        if let Some(repaint) = self.note_menu_hover(x, y) {
            return repaint;
        }
        let target = self.hover_target(x, y);
        let mut interaction = self.interaction.borrow_mut();
        let hovered = match &interaction.pressed {
            Some(pressed) => target.filter(|candidate| candidate == pressed),
            None => target,
        };
        let changed = interaction.hovered != hovered;
        interaction.pointer = Some(Point { x, y });
        let left = std::mem::replace(&mut interaction.hovered, hovered.clone());
        drop(interaction);
        // the box the pointer just left hears it go, whatever it went to —
        // another target, bare glass — exactly as it does when the pointer
        // leaves the window: a hover a box keeps for itself (a lifted row, a
        // column of chevrons) otherwise outlives the hand that made it
        if changed
            && let Some(placement) = left
                .as_deref()
                .and_then(|path| self.pointer_custom_at(path))
        {
            self.deliver(&placement, crate::custom::ElementEvent::PointerExited);
        }
        // a free move over a box still reaches it: a cursor over code
        // wants the column under it
        let over = hovered
            .as_deref()
            .and_then(|path| self.pointer_custom_at(path));
        let used = match over {
            Some(placement) => {
                let at = Self::local(&placement, x, y);
                let event = crate::custom::ElementEvent::PointerMoved {
                    at,
                    pressed: false,
                    modifiers,
                };
                self.deliver(&placement, event).handled
            }
            None => false,
        };
        // the tooltip's hover walks beside the interactive one and
        // never touches it — a region explains, it does not intercept
        let explained = self.note_tooltip_hover(x, y);
        self.hover_move_had_more.set(used || explained);
        changed || used || explained
    }

    /// The pointer over an OPEN menu: the row under it highlights and
    /// the scene's own hover goes quiet — the panel is above it all.
    /// `Some(repaint)` when the menu swallowed the move.
    fn note_menu_hover(&self, x: Px, y: Px) -> Option<bool> {
        let (row, inside) = self.menu_row_at(x, y)?;
        let mut interaction = self.interaction.borrow_mut();
        let open = interaction.menu.as_mut()?;
        if !inside {
            // outside the panel the scene hovers as ever (macOS keeps
            // the menu up until a press) — only the row quiets
            let changed = open.hovered.take().is_some();
            return if changed { Some(true) } else { None };
        }
        let changed = open.hovered != row;
        open.hovered = row;
        let hovered_scene = interaction.hovered.take().is_some();
        interaction.pointer = Some(Point { x, y });
        Some(changed || hovered_scene)
    }

    /// One divider move: clamp the pointer into the split's lane range
    /// and hand it to the retained writer. `true` = the position writer
    /// ran (the state write re-renders; a clamped no-move still repaints
    /// cheaply — the frame is stable and the pass settles at zero).
    fn drag_split(&self, path: &str, x: Px, y: Px) -> bool {
        let placement = self
            .last_splits
            .borrow()
            .iter()
            .find(|split| split.path == path)
            .cloned();
        let Some(split) = placement else {
            return false;
        };
        // the pointer names lane A's extent in POINTS — counted from the
        // frame's leading edge, which is its right one in a right-to-left
        // scene, where lane A stands at the right; what the binding
        // holds is whatever unit the seam speaks, so the clamp runs in
        // that unit and the write-back is already in it
        //
        // …unless the seam names the TRAILING lane, in which case the
        // pointer still lands where it lands and the app is holding the
        // OTHER side of it: the reach is mirrored across the room, and
        // the floors swap with it.
        let reached = match split.axis {
            crate::layout::Axis::Horizontal if split.direction.is_rtl() => {
                split.frame.origin.x + split.frame.size.width - x
            }
            crate::layout::Axis::Horizontal => x - split.frame.origin.x,
            crate::layout::Axis::Vertical => y - split.frame.origin.y,
        };
        let (reached, near, far) = if split.trailing {
            ((split.room - reached).max(0.0), split.min_b, split.min_a)
        } else {
            (reached, split.min_a, split.min_b)
        };
        let at = match split.unit {
            crate::layout::SeamUnit::Points => reached.clamp(near, (split.room - far).max(near)),
            crate::layout::SeamUnit::Fraction => {
                if split.room <= 0.0 {
                    return false;
                }
                (reached / split.room).clamp(near, (1.0 - far).max(near))
            }
        };
        reconciler::run_split(path, at)
    }

    /// The thumb's geometry, in the axis it travels: `(the thumb's head
    /// at offset zero, thumb length, travel, max offset, sign)` — the
    /// head is `start + sign × travel × offset / max`. The sign is `-1`
    /// for a horizontal thumb in a right-to-left region, where the thumb
    /// starts at the right end and travels left. The mirror of
    /// `draw_scrollbar` — one formula, written twice on purpose would
    /// be a bug waiting, so this reads the SAME constants.
    fn thumb_geometry(
        region: &crate::layout::ScrollRegion,
        horizontal: bool,
    ) -> Option<(Px, Px, Px, Px, Px)> {
        let (extent, content) = match horizontal {
            true => (region.frame.size.width, region.content.width),
            false => (region.frame.size.height, region.content.height),
        };
        let max = (content.round() - extent.round()).max(0.0);
        if max <= 0.0 {
            return None;
        }
        let track = extent - 2.0 * crate::layout::SCROLLBAR_INSET;
        if track <= 0.0 {
            return None;
        }
        let thumb = ((extent / content) * track)
            .max(crate::layout::SCROLLBAR_MIN)
            .min(track);
        let mirrored = horizontal && region.direction.is_rtl();
        let start = match (horizontal, mirrored) {
            (true, true) => {
                region.frame.origin.x + region.frame.size.width
                    - crate::layout::SCROLLBAR_INSET
                    - thumb
            }
            (true, false) => region.frame.origin.x + crate::layout::SCROLLBAR_INSET,
            (false, _) => region.frame.origin.y + crate::layout::SCROLLBAR_INSET,
        };
        let sign = if mirrored { -1.0 } else { 1.0 };
        Some((start, thumb, (track - thumb).max(0.0), max, sign))
    }

    fn region_at(&self, path: &str) -> Option<crate::layout::ScrollRegion> {
        self.last_scrolls
            .borrow()
            .iter()
            .find(|region| region.path == path)
            .cloned()
    }

    /// A press on a thumb's grab band: which region, which axis, and
    /// how far into the thumb the pointer landed.
    fn grab_thumb(&self, target: &str, x: Px, y: Px) -> Option<crate::layout::ThumbDrag> {
        let (path, horizontal) = match target.strip_suffix("/#thumb-v") {
            Some(path) => (path, false),
            None => (target.strip_suffix("/#thumb-h")?, true),
        };
        let region = self.region_at(path)?;
        let (start, thumb, travel, max, sign) = Self::thumb_geometry(&region, horizontal)?;
        let offset = self.scroll_offset(path);
        let along = match horizontal {
            true => offset.x,
            false => offset.y,
        };
        let head = start + sign * travel * (along / max);
        let pointer = if horizontal { x } else { y };
        Some(crate::layout::ThumbDrag {
            path: path.to_string(),
            horizontal,
            grab: (pointer - head).clamp(0.0, thumb),
        })
    }

    /// The thumb travels with the hand: the band's head follows the
    /// pointer minus where it was grabbed, and the region's offset is
    /// that head read back through the track.
    fn drag_thumb(&self, drag: &crate::layout::ThumbDrag, x: Px, y: Px) -> bool {
        let Some(region) = self.region_at(&drag.path) else {
            return false;
        };
        let Some((start, _, travel, max, sign)) = Self::thumb_geometry(&region, drag.horizontal)
        else {
            return false;
        };
        if travel <= 0.0 {
            return false;
        }
        let pointer = if drag.horizontal { x } else { y };
        let along = (sign * ((pointer - drag.grab) - start) / travel * max).clamp(0.0, max);
        let current = self.scroll_offset(&drag.path);
        let next = match drag.horizontal {
            true => Point {
                x: along,
                y: current.y,
            },
            false => Point {
                x: current.x,
                y: along,
            },
        };
        if next == current {
            return false;
        }
        // the wheel's own door: an offset written by hand cancels a
        // reveal in flight, or the spring would fight the hand
        self.animator.borrow_mut().cancel_scroll(&drag.path);
        self.set_scroll_offset(&drag.path, next);
        true
    }

    // MARK: - The app's own boxes (the escape hatch)

    /// The app's box registered at `path` in the last layout — the
    /// pixel pass's ledger first, then the flow's (island-local
    /// frames; keys and text carry no point, and the box's own world
    /// is exactly what the ctx should say).
    fn custom_at(&self, path: &str) -> Option<crate::layout::CustomPlacement> {
        self.custom_where(path, |_| true)
    }

    /// [`Self::custom_at`] for the pointer's roads: only a box that takes
    /// the pointer. A box that declines it — its own
    /// [`crate::custom::CustomElement::takes_pointer`], or a subtree's
    /// `.allows_hit_testing(false)` — often has the path of the control
    /// around it (a glyph inside a button), and the press it does not
    /// want is that control's.
    fn pointer_custom_at(&self, path: &str) -> Option<crate::layout::CustomPlacement> {
        self.custom_where(path, |placement| placement.pointer)
    }

    /// The first box at `path` that `wanted` keeps, in the order
    /// [`Self::custom_at`] reads the two ledgers.
    fn custom_where(
        &self,
        path: &str,
        wanted: fn(&crate::layout::CustomPlacement) -> bool,
    ) -> Option<crate::layout::CustomPlacement> {
        self.last_customs
            .borrow()
            .iter()
            .find(|placement| placement.path == path && wanted(placement))
            .cloned()
            .or_else(|| {
                self.dom_customs
                    .borrow()
                    .iter()
                    .find(|(_, placement)| placement.path == path && wanted(placement))
                    .map(|(_, placement)| placement.clone())
            })
    }

    /// Hands one event to the app's box — the point arrives in the
    /// box's OWN coordinates, and the answer says whether the scene
    /// still gets a turn.
    fn deliver(
        &self,
        placement: &crate::layout::CustomPlacement,
        event: crate::custom::ElementEvent,
    ) -> crate::custom::Response {
        // the box may ASK for a menu while it answers; nothing of the
        // scene is borrowed while it talks, so the ask parks here and
        // is read once the box is done
        let asked = std::cell::RefCell::new(None);
        let ctx = crate::custom::EventCtx {
            frame: placement.frame,
            visible: placement.visible,
            metrics: crate::custom::Metrics::new(&*self.text, &self.cache, placement.font),
            menu: &asked,
            touch: self.touch_modality.get(),
            held_ms: self.press_held_ms(),
            direction: placement.direction,
            board: self.board_key.get(),
        };
        let answer = placement.element.element().event(&event, &ctx);
        if let Some((at, items)) = asked.into_inner() {
            // the point is the box's own, and a menu lives in the scene —
            // and hangs the way the box's scene reads
            let at = Point {
                x: at.x + placement.frame.origin.x,
                y: at.y + placement.frame.origin.y,
            };
            self.open_menu(at, items, placement.direction);
        }
        answer
    }

    /// A rect of the box's own coordinates, in the scene's.
    fn to_layout(placement: &crate::layout::CustomPlacement, rect: Rect) -> Rect {
        Rect {
            origin: Point {
                x: rect.origin.x + placement.frame.origin.x,
                y: rect.origin.y + placement.frame.origin.y,
            },
            size: rect.size,
        }
    }

    /// A point in the box's own coordinates.
    fn local(placement: &crate::layout::CustomPlacement, x: Px, y: Px) -> Point {
        Point {
            x: x - placement.frame.origin.x,
            y: y - placement.frame.origin.y,
        }
    }

    /// The app's box that holds the keyboard, if the focus is on one.
    fn focused_custom(&self) -> Option<crate::layout::CustomPlacement> {
        let path = self.focus.borrow().clone()?;
        self.custom_at(&path)
    }

    /// Hands the keyboard to the app's box (no caret state: the caret
    /// belongs to the app).
    fn focus_element(&self, path: &str) {
        if self.focus.borrow().as_deref() == Some(path) {
            return;
        }
        self.blur();
        self.caret_phase.set(CaretPhase::Visible);
        *self.focus.borrow_mut() = Some(path.to_string());
        if let Some(placement) = self.custom_at(path) {
            self.deliver(&placement, crate::custom::ElementEvent::Focused(true));
            self.dirty_island_of(&placement.path);
        }
    }

    /// A key of the board went down or came up: the app's box that holds
    /// the keyboard hears it, and nobody else — the keymap reads strokes,
    /// and a field reads text. Whether the box answered it handled.
    pub fn physical_key(&self, key: crate::custom::PhysicalKey) -> bool {
        self.enter_scene();
        let Some(placement) = self.focused_custom() else {
            return false;
        };
        let response = self.deliver(&placement, crate::custom::ElementEvent::Physical(key));
        if response.handled {
            self.dirty_island_of(&placement.path);
        }
        response.handled
    }

    /// One keystroke offered to whoever holds the keyboard BEFORE the
    /// keymap: an editor owns its arrows, its Enter and its Tab while
    /// it has focus, and a field of many lines owns the `⌘↵` its
    /// `.on_submit` asked for. The answer's `text` is what a copy
    /// hands the platform's clipboard; `handled: false` sends the
    /// stroke on to the app's bindings.
    pub fn key_stroke(&self, stroke: impl Into<crate::action::Stroke>) -> crate::custom::Response {
        self.enter_scene();
        // the hand is on the keys: the focus it moves wears its ring
        self.focus_visible.set(true);
        let stroke = stroke.into();
        let pattern = &stroke.pattern;
        // an open menu takes Escape before anyone — its owner is the
        // runtime, so no reconciler handler could; a live drag is next
        if *pattern == KeyPattern::key(crate::action::Key::Escape)
            && (self.close_menu() || self.cancel_drag())
        {
            return crate::custom::Response::handled();
        }
        // A captured custom gesture can be cancelled before it takes focus:
        // custom boxes normally borrow the keyboard on release. Give Escape
        // to the hand's owner before the previously focused box or keymap.
        if *pattern == KeyPattern::key(crate::action::Key::Escape) {
            let grabbed = self.interaction.borrow().element_grab.clone();
            if let Some(placement) = grabbed
                .as_deref()
                .and_then(|path| self.pointer_custom_at(path))
            {
                let response = self.deliver(&placement, crate::custom::ElementEvent::Key(stroke));
                if response.handled {
                    {
                        let mut interaction = self.interaction.borrow_mut();
                        interaction.element_grab = None;
                        interaction.pressed = None;
                    }
                    self.dirty_island_of(&placement.path);
                    self.frame_asked.set(true);
                    return response;
                }
                if self.focus.borrow().as_deref() == Some(placement.path.as_str()) {
                    return response; // Do not deliver one ignored Escape twice.
                }
            }
        }
        // a field of MANY lines owns `⌘↵`: the bare break is its
        // newline, so its submit has to be the chord — and the app
        // only loses that chord where the field named a handler
        if *pattern == KeyPattern::command(crate::action::Key::Enter) {
            let focused = self.focus.borrow().clone();
            if let Some(path) = focused
                && self.field_at(&path).is_some_and(|field| field.multiline)
                && self.submit(&path).applied
            {
                return crate::custom::Response::handled();
            }
        }
        if let Some(path) = self.focused() {
            let mut state = self.carets.borrow().get(&path).copied().unwrap_or_default();
            if reconciler::field_key(&path, &stroke, &mut state) {
                self.carets.borrow_mut().insert(path.clone(), state);
                self.caret_phase.set(CaretPhase::Held);
                self.frame_asked.set(true);
                self.goal_column.set(None);
                self.reveal_caret(&path);
                return crate::custom::Response::handled();
            }
        }
        if let Some(path) = self.focused()
            && self.field_at(&path).is_some()
        {
            use crate::action::Key;
            let edit = match pattern.key {
                Key::Enter if pattern.is_plain() && pattern.shift => {
                    Some(EditCommand::Insert("\n".into()))
                }
                Key::Enter if pattern.is_plain() && reconciler::field_submits_on_enter(&path) => {
                    Some(EditCommand::Submit)
                }
                Key::Left if pattern.command && !pattern.control && !pattern.option => {
                    Some(EditCommand::LineStart(pattern.shift))
                }
                Key::Right if pattern.command && !pattern.control && !pattern.option => {
                    Some(EditCommand::LineEnd(pattern.shift))
                }
                Key::Up if pattern.command && !pattern.control && !pattern.option => {
                    Some(EditCommand::Home(pattern.shift))
                }
                Key::Down if pattern.command && !pattern.control && !pattern.option => {
                    Some(EditCommand::End(pattern.shift))
                }
                Key::Left if pattern.option && !pattern.command && !pattern.control => {
                    Some(EditCommand::WordLeft(pattern.shift))
                }
                Key::Right if pattern.option && !pattern.command && !pattern.control => {
                    Some(EditCommand::WordRight(pattern.shift))
                }
                _ => None,
            };
            if let Some(edit) = edit {
                // A one-line field must not consume Shift+Enter as text.
                let multiline = self.field_at(&path).is_some_and(|field| field.multiline);
                if (!matches!(edit, EditCommand::Insert(_)) || multiline) && self.key(edit).applied
                {
                    return crate::custom::Response::handled();
                }
            }
        }
        if let Some(edit) = [Edit::Undo, Edit::Redo]
            .into_iter()
            .find(|edit| edit.stroke() == *pattern)
            && let Some(path) = self.focused()
            && self.field_at(&path).is_some()
            && let Some(history) = reconciler::editor_history(&path)
        {
            let mut caret = self.carets.borrow().get(&path).copied().unwrap_or_default();
            if history.restore(edit, &mut caret) {
                self.carets.borrow_mut().insert(path.clone(), caret);
                self.caret_phase.set(CaretPhase::Held);
                self.frame_asked.set(true);
                self.goal_column.set(None);
                self.reveal_caret(&path);
                return crate::custom::Response::handled();
            }
        }
        if let Some(placement) = self.focused_custom() {
            let response = self.deliver(&placement, crate::custom::ElementEvent::Key(stroke));
            if response.handled {
                self.caret_phase.set(CaretPhase::Visible);
                self.dirty_island_of(&placement.path);
                return response;
            }
        }
        if let Some(edit) = Edit::ALL.into_iter().find(|edit| edit.stroke() == *pattern)
            && let Some(path) = self.edit_responder_focus(edit)
            && reconciler::run_edit_handler(&path, edit)
        {
            self.frame_asked.set(true);
            return crate::custom::Response::handled();
        }
        self.control_key(pattern)
    }

    fn control_key(&self, pattern: &KeyPattern) -> crate::custom::Response {
        if pattern.is_plain()
            && pattern.key == crate::action::Key::Tab
            && self.traverse_focus(pattern.shift)
        {
            return crate::custom::Response::handled();
        }
        if pattern.is_plain() && !pattern.shift {
            // inside a group the arrows, Home and End travel between its
            // members; where the group says so, arriving selects
            if let Some((stop, selects)) = self.group_move(pattern.key) {
                self.focus_stop(&stop);
                if selects {
                    reconciler::run_action(&stop.path, 1);
                }
                self.frame_asked.set(true);
                return crate::custom::Response::handled();
            }
            let control = {
                let order = self.last_focus_order.borrow();
                let held = self.focus.borrow();
                order[self.last_focus_floor.get()..]
                    .iter()
                    .find(|stop| Some(stop.path.as_ref()) == held.as_deref())
                    .and_then(|stop| stop.control.map(|state| (Rc::clone(&stop.path), state)))
            };
            if let Some((path, state)) = control
                && (pattern.key == crate::action::Key::Char(' ')
                    || (pattern.key == crate::action::Key::Enter && state.kind.enter_activates())
                    || (matches!(
                        pattern.key,
                        crate::action::Key::Down | crate::action::Key::Up
                    ) && state.kind.arrows_activate()))
                && reconciler::run_action(&path, 1)
            {
                self.frame_asked.set(true);
                return crate::custom::Response::handled();
            }
        }
        crate::custom::Response::ignored()
    }

    /// Button down: ARMS pressed on the target under the point — no
    /// action fires here (up-inside is button semantics). `true` =
    /// repaint.
    pub fn pointer_pressed(&self, x: Px, y: Px) -> bool {
        self.enter_scene();
        self.pointer_clicked(x, y, 1, false)
    }

    /// [`Self::pointer_pressed`] with the platform's click count — the
    /// shells pass it through and the runtime never needs a clock.
    /// AppKit counts (`clickCount`); Win32 hands a message kind and its
    /// shell counts; the browser counts on `mousedown` and NOT on
    /// `pointerdown`, which reports `detail` zero, so the web shell
    /// counts too. A box hears the number in `PointerDown`, and a view
    /// through `.on_click_count`.
    ///
    /// The press carries what the hand was HOLDING, and all of it. The
    /// framework itself only ever reads the shift — over a field it
    /// extends the selection instead of replacing it — but the rest is
    /// not the framework's to spend: command and a click is a jump to a
    /// definition in one box and nothing in the next, and only the box
    /// under the pointer knows which.
    pub fn pointer_clicked(
        &self,
        x: Px,
        y: Px,
        clicks: u8,
        modifiers: impl Into<crate::action::Modifiers>,
    ) -> bool {
        self.enter_scene();
        self.note_pointer_source();
        // a press is a new intent: the scroll gesture is over
        self.wheel_latch.borrow_mut().take();
        let modifiers = modifiers.into();
        let (repaint, told) =
            self.watching_hover(|| self.pointer_clicked_road(x, y, clicks, modifiers));
        repaint || told
    }

    fn pointer_clicked_road(
        &self,
        x: Px,
        y: Px,
        clicks: u8,
        modifiers: crate::action::Modifiers,
    ) -> bool {
        let shift = modifiers.shift;
        // the hand left the keyboard: a sequence in the air goes with
        // it, the way it does in every editor that has chords — and a
        // modifier held for the click is no tap
        self.cancel_chord();
        self.modifier_tap.set(None);
        // an open menu owns the press whole: a row fires ON THE DOWN
        // (menu semantics, not button semantics) and a press outside
        // closes and consumes — AppKit's own manners
        if self.interaction.borrow().menu.is_some() {
            let picked = self.menu_row_at(x, y).and_then(|(row, _)| row);
            let action = picked.and_then(|index| {
                self.menu_items
                    .borrow()
                    .as_ref()
                    .and_then(|items| match items.get(index) {
                        Some(crate::views::MenuItem::Action { action, .. }) => Some(action.clone()),
                        _ => None,
                    })
            });
            self.close_menu();
            if let Some(action) = action {
                // outside the borrows: the action writes state and the
                // next layout sees a world without the menu
                action();
            }
            return true;
        }
        // a press on a drag source ARMS the lift — and the press goes
        // on: a click that never moves stays a click
        let sources = self.last_drag_sources.borrow();
        let source = self
            .reachable(&sources, |floor| floor.drag_sources)
            .iter()
            .rev()
            .find(|region| region.rect.contains(x, y))
            .map(|region| region.payload.clone());
        *self.drag_armed.borrow_mut() = source.map(|payload| (payload, Point { x, y }));
        // a press ends any explanation, and never the other way round:
        // the tooltip is not a popover — it cannot eat a click
        let explained = self.clear_tooltip();
        // an open popover eats the press outside its frame: the
        // TOPMOST one closes and nothing underneath arms (the press
        // is consumed — AppKit semantics, no accidental activation)
        let outside = {
            let overlays = self.last_overlays.borrow();
            overlays
                .iter()
                .rev()
                .find(|top| {
                    top.path != crate::layout::TOOLTIP_PATH
                        && top.path != crate::layout::DRAG_LABEL_PATH
                        // a dialog WINDOW never dismisses from outside:
                        // outside is the inert parent, and a press
                        // there answers to the modal floor (nothing)
                        && matches!(top.surface, crate::layout::OverlaySurface::Layer)
                })
                .filter(|top| !top.frame.contains(x, y))
                .map(|top| top.path.clone())
        };
        if let Some(path) = outside {
            reconciler::run_action(&format!("{path}/#dismiss"), 1);
            return true;
        }
        // ONE write, above every branch that can arm a target — the
        // risen press of a box, the thumb, the seam and the ordinary
        // tail all take their count from here, and the release takes it
        self.pressed_clicks.set(clicks);
        self.pressed_modifiers.set(modifiers);
        self.field_unit_anchor.set(None);
        self.field_sweep_held.set(false);
        let target = self.hover_target(x, y);
        // a press inside the app's box hands it the pointer: nothing
        // arms by default (a box has no up-inside action to mis-fire)
        // and the moves keep coming until the release — unless the box
        // answers that the gesture RISES, and then the nearest
        // interactive ancestor arms too, exactly as if the box were
        // glass for that one purpose
        if let Some(placement) = target
            .as_deref()
            .and_then(|path| self.pointer_custom_at(path))
        {
            {
                let mut interaction = self.interaction.borrow_mut();
                interaction.pointer = Some(Point { x, y });
                interaction.hovered = Some(placement.path.clone());
                interaction.pressed = None;
                interaction.element_grab = Some(placement.path.clone());
            }
            let at = Self::local(&placement, x, y);
            let response = self.deliver(
                &placement,
                crate::custom::ElementEvent::PointerDown {
                    at,
                    clicks,
                    modifiers,
                },
            );
            if response.rises {
                let above = self.hit_above(&placement.path, x, y);
                self.interaction.borrow_mut().pressed = above;
            }
            return true;
        }
        // a press on a thumb takes the pointer until the release: the
        // region travels with the hand, and nothing arms (a thumb has
        // no up-inside action to mis-fire)
        if let Some(drag) = target.as_deref().and_then(|t| self.grab_thumb(t, x, y)) {
            let mut interaction = self.interaction.borrow_mut();
            interaction.pointer = Some(Point { x, y });
            interaction.thumb_drag = Some(drag);
            interaction.pressed = None;
            return true;
        }
        // a press on a grip band starts the divider drag — nothing arms
        // (a divider has no up-inside action to mis-fire)
        if let Some(grip) = target.as_deref().and_then(|t| t.strip_suffix("/#split")) {
            let mut interaction = self.interaction.borrow_mut();
            interaction.pointer = Some(Point { x, y });
            interaction.split_drag = Some(grip.to_string());
            interaction.pressed = None;
            return true;
        }
        // a press on a field takes the keyboard AND opens a selection.
        // The field is the one target that acts on the DOWN: first
        // responder follows the press everywhere, and a sweep cannot
        // begin on an up. Nothing arms — a field has no up-inside
        // action to mis-fire — and every move comes here until the
        // release, so a sweep that leaves the box stays one gesture
        if let Some(path) = target
            .as_deref()
            .filter(|path| reconciler::has_editor(path))
        {
            let path = path.to_string();
            self.select_at(&path, x, y, clicks, shift);
            let mut interaction = self.interaction.borrow_mut();
            interaction.pointer = Some(Point { x, y });
            interaction.hovered = Some(path.clone());
            interaction.pressed = None;
            interaction.field_drag = Some(path);
            return true;
        }
        let mut interaction = self.interaction.borrow_mut();
        interaction.pointer = Some(Point { x, y });
        let changed = interaction.pressed != target || interaction.hovered != target;
        interaction.hovered = target.clone();
        interaction.pressed = target;
        changed || explained
    }

    /// Button up: fires the action IF released inside the pressed
    /// target — or FOCUSES, if the target is a text field. Releasing
    /// outside any field drops focus (first responder follows the
    /// click). Returns the fired/focused path; the pressed visual
    /// always clears.
    pub fn pointer_released(&self, x: Px, y: Px) -> Option<String> {
        self.enter_scene();
        self.watching_hover(|| self.pointer_released_road(x, y)).0
    }

    fn pointer_released_road(&self, x: Px, y: Px) -> Option<String> {
        // taken at the TOP so it cannot leak: every release resets it,
        // including the ones that end a drag, a grab, a seam or a thumb
        // and fire no action at all, so the next gesture starts at one
        let clicks = self.pressed_clicks.replace(1);
        let modifiers = self
            .pressed_modifiers
            .replace(crate::action::Modifiers::NONE);
        self.field_unit_anchor.set(None);
        // a live drag ends here: over a compatible target the value
        // lands (the drag clears FIRST — the action writes state into
        // a world without it); anywhere else it just goes home
        self.drag_armed.borrow_mut().take();
        if let Some(value) = self.drag_value.borrow_mut().take() {
            let target = self.drop_at(x, y, &*value);
            self.interaction.borrow_mut().drag = None;
            // the preview closes FIRST — the landing action writes its
            // state into a world with no drag and no leftover preview
            self.clear_drag_preview();
            if let Some(region) = target {
                let at = Self::drop_point(&region, x, y);
                (region.action.0)(&*value, at);
            }
            return None;
        }
        // the box that owns the pointer hears the release and the
        // gesture ends there: no action fires under it
        let grabbed = self.interaction.borrow().element_grab.clone();
        if let Some(path) = grabbed {
            let risen = {
                let mut interaction = self.interaction.borrow_mut();
                interaction.element_grab = None;
                interaction.pointer = Some(Point { x, y });
                interaction.pressed.take()
            };
            if let Some(placement) = self.pointer_custom_at(&path) {
                let at = Self::local(&placement, x, y);
                self.deliver(&placement, crate::custom::ElementEvent::PointerUp { at });
                // a box that takes the keyboard takes it on the click,
                // the way a field does — the caret is the app's, so
                // nothing here measures a column. Chrome moves no
                // keyboard at all, the way a seam or a thumb does not
                let element = placement.element.element();
                match (element.leaves_keyboard(), element.accepts_keys()) {
                    (true, _) => {}
                    (false, true) => self.focus_element(&placement.path),
                    (false, false) => {
                        self.blur();
                    }
                }
            }
            // the RISEN press fires like any button: released inside
            // the same target — the pane focuses while the box keeps
            // its caret, one click doing both jobs
            if let Some(above) = risen {
                let inside = self
                    .last_hits
                    .borrow()
                    .iter()
                    .any(|(path, rect)| *path == above && rect.contains(x, y));
                if inside && reconciler::run_action_with_modifiers(&above, clicks, modifiers) {
                    return Some(above);
                }
            }
            return None;
        }
        // a field's sweep ends with the button and what it selected
        // STAYS — focus and caret both moved on the press, so there is
        // nothing left for the release to decide
        let swept = {
            let mut interaction = self.interaction.borrow_mut();
            let swept = interaction.field_drag.take();
            if swept.is_some() {
                interaction.pointer = Some(Point { x, y });
            }
            swept
        };
        if let Some(path) = swept {
            return Some(path);
        }
        // a divider or a thumb ends its drag on release — no action
        // fires, no focus moves
        if self.interaction.borrow().split_drag.is_some()
            || self.interaction.borrow().thumb_drag.is_some()
        {
            let mut interaction = self.interaction.borrow_mut();
            interaction.split_drag = None;
            interaction.thumb_drag = None;
            interaction.pointer = Some(Point { x, y });
            return None;
        }
        let target = self.hover_target(x, y);
        let fired = {
            let mut interaction = self.interaction.borrow_mut();
            let pressed = interaction.pressed.take();
            interaction.pointer = Some(Point { x, y });
            interaction.hovered = target.clone();
            match (pressed, target) {
                (Some(pressed), Some(target)) if pressed == target => Some(pressed),
                _ => None,
            }
        };
        // outside the borrow: the action can write state and re-enter here
        let activated = fired
            .as_deref()
            .is_some_and(|path| reconciler::run_action_with_modifiers(path, clicks, modifiers));
        self.focus_after_activation(fired.as_deref());
        fired.filter(|_| activated)
    }

    /// Pointer and accessibility invocation leave the same keyboard owner.
    fn focus_after_activation(&self, fired: Option<&str>) {
        // the keyboard follows the click: to the view that answers a copy
        // for what was clicked (the row's table), and away from every
        // field otherwise — first responder follows the click. Chrome is
        // the exception (`.leaves_keyboard()`): a menu's row, a toolbar
        // button, and the keyboard stays where it was
        if !fired.is_some_and(reconciler::leaves_keyboard) {
            let control = fired.and_then(|path| {
                self.last_focus_order
                    .borrow()
                    .iter()
                    .find(|stop| stop.path.as_ref() == path && stop.control.is_some())
                    .cloned()
            });
            match control {
                Some(stop) => self.focus_stop(&stop),
                None => match fired.and_then(reconciler::copy_owner) {
                    Some(owner) => self.focus_element(&owner),
                    None => {
                        self.blur();
                    }
                },
            }
        }
    }

    /// What the pointer should look like where it is — the box under it
    /// answers, or `None` and the shell's own rule stands.
    ///
    /// The box under the hand is the one the HIT TEST hands the pointer to at
    /// that point, never a box whose frame merely holds it. A frame says
    /// nothing of what covers it: a button floating over an editor, the
    /// header a scrolled page slides under, a modal, an open menu. Asked by
    /// frame, the box beneath answered for all of them, and one button wore
    /// the hand beside the text and the I-beam on top of it. The point
    /// reaches the box in ITS coordinates, with the viewport beside it: a
    /// surface whose regions move with the scroll (a pinned gutter) cannot
    /// answer from an x alone.
    ///
    /// A box that took the press holds the pointer until the release, and
    /// while it holds it, it answers first — wherever the hand has run. The
    /// edge a grip drags trails the hand (a clamp stops the frame, the next
    /// layout moves it a beat later), and a resizer that became whatever lay
    /// under the hand would say the drag had let go while it had not; the
    /// seam keeps its resizer the same way ([`Self::seam_axis`]). A holding
    /// box that says nothing at that point leaves the question to the box
    /// under the hand.
    pub fn hovered_cursor(&self) -> Option<crate::layout::Cursor> {
        let interaction = self.interaction.borrow();
        let at = interaction.pointer?;
        let holding = interaction.element_grab.clone();
        // Use the winning hit target, not only field rectangles: a button or
        // overlay in front of an input must retain its own cursor.
        let over_text = interaction
            .hovered
            .as_deref()
            .is_some_and(reconciler::has_editor);
        drop(interaction);
        let held = holding
            .and_then(|path| self.pointer_custom_at(&path))
            .and_then(|placement| {
                let local = Self::local(&placement, at.x, at.y);
                placement.element.element().cursor(local, placement.visible)
            });
        if held.is_some() {
            return held;
        }
        if over_text {
            return Some(crate::layout::Cursor::Text);
        }
        // an open menu lies over every box the scene placed
        if self
            .menu_row_at(at.x, at.y)
            .is_some_and(|(_, inside)| inside)
        {
            return None;
        }
        // the hit test asked again, not the hover read back: a press, a
        // grab or a sweep stops the hover from following the hand, and the
        // question is the box under the hand NOW
        let under = self.hover_target(at.x, at.y)?;
        let placement = self.pointer_custom_at(&under)?;
        let local = Self::local(&placement, at.x, at.y);
        placement.element.element().cursor(local, placement.visible)
    }

    /// The seam the pointer is on, by the AXIS it resizes — `None` when
    /// the pointer is not on one. It answers for the grip under the
    /// hand and for a drag already under way, because a seam keeps the
    /// pointer while the hand runs ahead of it.
    ///
    /// The shell dresses the pointer from this: a seam between lanes
    /// side by side travels left and right; one between stacked lanes
    /// travels up and down. Without the axis a workbench wears the same
    /// arrow on every seam, and the cursor is the only thing that says
    /// which way a seam moves before the hand pulls it.
    pub fn seam_axis(&self) -> Option<crate::layout::Axis> {
        let interaction = self.interaction.borrow();
        let path = match interaction.split_drag.as_deref() {
            Some(path) => path.to_string(),
            None => interaction
                .hovered
                .as_deref()
                .and_then(|target| target.strip_suffix("/#split"))?
                .to_string(),
        };
        drop(interaction);
        self.last_splits
            .borrow()
            .iter()
            .find(|split| split.path == path)
            .map(|split| split.axis)
    }

    /// The pointer left the window: clears hover (an in-flight press
    /// already had its visual dropped by the drag's `pointer_moved`).
    pub fn pointer_exited(&self) -> bool {
        self.enter_scene();
        let (repaint, told) = self.watching_hover(|| self.pointer_exited_road());
        repaint || told
    }

    fn pointer_exited_road(&self) -> bool {
        let explained = self.clear_tooltip();
        let _ = explained;
        let hovered = {
            let mut interaction = self.interaction.borrow_mut();
            let hovered = interaction.hovered.take();
            interaction.pointer = None;
            hovered
        };
        // the box under the pointer hears it leave (a hovered column,
        // a hovered row of the app's own drawing, goes quiet)
        if let Some(placement) = hovered
            .as_deref()
            .and_then(|path| self.pointer_custom_at(path))
        {
            self.deliver(&placement, crate::custom::ElementEvent::PointerExited);
        }
        hovered.is_some()
    }

    /// Snapshot of the pointer state — the shell cursor and the asserts.
    pub fn interaction(&self) -> Interaction {
        self.interaction.borrow().clone()
    }

    /// Did the last pointer input come from a finger?
    ///
    /// A box asks this to choose the chrome a modality wants — selection
    /// pins big enough to grab, a bar of actions, a hover affordance that
    /// a touch surface can never reveal. The answer is the LAST input's
    /// and not the machine's: one device is a mouse this minute and a
    /// finger the next, and the chrome follows the hand.
    #[must_use]
    pub fn last_input_was_touch(&self) -> bool {
        self.touch_modality.get()
    }

    /// A pointer door was entered from OUTSIDE a touch spend, so the
    /// hand on the machine is a mouse.
    fn note_pointer_source(&self) {
        // the hand is on the pointer: focus it moves shows no ring
        self.focus_visible.set(false);
        if !self.in_touch.get() {
            self.touch_modality.set(false);
            self.press_held.set(0.0);
        }
    }

    /// How long the press being delivered had been held when it was
    /// decided, in MILLISECONDS.
    ///
    /// A press over something that pans waits to see whether the finger
    /// meant to scroll, so a box can receive the press of a finger that
    /// was down for half a second. Zero for a mouse, and for a press
    /// nothing had to wait on.
    #[must_use]
    pub fn press_held_ms(&self) -> u128 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a hold is seconds, small and non-negative; the millis fit a u128 far past that"
        )]
        {
            (self.press_held.get() * 1000.0) as u128
        }
    }

    // MARK: - Touch (the finger speaks the pointer's vocabulary)

    /// A finger landed. `id` names the finger for its lifetime (the
    /// platform's touch object is a fine name), `taps` is the platform's
    /// own count for it — the click count a press will carry. `true` =
    /// repaint. What the touch MEANS is decided by [`crate::touch`] and
    /// performed through the pointer's own doors; the shell only
    /// forwards.
    pub fn touch_began(&self, id: u64, x: Px, y: Px, taps: u8) -> bool {
        // a new finger is a new gesture: the pan asks again what is
        // under its anchor
        self.wheel_latch.borrow_mut().take();
        self.touch_fresh.set(true);
        let gestures = self
            .touch
            .borrow_mut()
            .began(id, Point { x, y }, taps, self);
        self.perform_touch(gestures).0
    }

    /// A finger moved.
    pub fn touch_moved(&self, id: u64, x: Px, y: Px) -> bool {
        let gestures = self.touch.borrow_mut().moved(id, Point { x, y });
        self.perform_touch(gestures).0
    }

    /// A finger lifted.
    pub fn touch_ended(&self, id: u64, x: Px, y: Px) -> bool {
        let gestures = self.touch.borrow_mut().ended(id, Point { x, y });
        self.perform_touch(gestures).0
    }

    /// The system took the finger: a press in flight is cancelled and
    /// fires nothing, a pan never flings.
    pub fn touch_cancelled(&self, id: u64) -> bool {
        let gestures = self.touch.borrow_mut().cancelled(id);
        self.perform_touch(gestures).0
    }

    /// Performs what the recognizer said, with the recognizer
    /// UNBORROWED: a press runs the app's closure, and the app may come
    /// straight back in through any door. Answers (repaint, input) —
    /// `input` says a gesture reached the app and a settled frame is due.
    ///
    /// The modality is set for the whole spend, BEFORE the app's own
    /// closure runs: a box asks "was this a finger?" from inside the
    /// event it is handling, which is the one moment the answer has to
    /// be right. The guard is what keeps the pointer doors below from
    /// reading their own call as a mouse.
    fn perform_touch(&self, gestures: Vec<crate::touch::Gesture>) -> (bool, bool) {
        self.touch_modality.set(true);
        self.in_touch.set(true);
        let answer = self.perform_touch_inner(gestures);
        self.in_touch.set(false);
        answer
    }

    fn perform_touch_inner(&self, gestures: Vec<crate::touch::Gesture>) -> (bool, bool) {
        use crate::touch::Gesture;
        let mut repaint = false;
        let mut input = false;
        for gesture in gestures {
            match gesture {
                Gesture::Press { at, taps, held } => {
                    self.press_held.set(held);
                    repaint |=
                        self.pointer_clicked(at.x, at.y, taps, crate::action::Modifiers::NONE);
                    input = true;
                }
                Gesture::Move { at } => {
                    repaint |= self.pointer_moved(at.x, at.y, crate::action::Modifiers::NONE);
                }
                Gesture::Release { at } => {
                    self.pointer_released(at.x, at.y);
                    // a lifted finger is not still there: nothing hovers
                    // between gestures on a touch surface
                    self.pointer_exited();
                    repaint = true;
                    input = true;
                }
                Gesture::Menu { at } => {
                    repaint |= self.context_click(at.x, at.y);
                    input = true;
                }
                Gesture::Scroll { anchor, dx, dy } => {
                    // the wheel's road, whole: the tooltip and the menu die
                    // the same way, and the region under the ANCHOR takes
                    // the whole gesture
                    let moved = self.wheel(anchor.x, anchor.y, dx, dy);
                    repaint |= moved;
                    if !moved {
                        // the content hit its edge: a fling dies here
                        self.touch.borrow_mut().stop_fling();
                    }
                }
                Gesture::Cancel => repaint |= self.pointer_cancelled(),
                Gesture::Magnify { at, scale } => repaint |= self.magnify(at.x, at.y, scale),
                Gesture::Pan { at, dx, dy } => repaint |= self.two_finger_pan(at.x, at.y, dx, dy),
                Gesture::Rotate { at, radians } => repaint |= self.rotate(at.x, at.y, radians),
            }
        }
        (repaint, input)
    }

    /// A press that ends without a release — the system took the
    /// pointer (a touch the OS claimed, a window that lost the hand, a
    /// second finger that made the press a pinch). The pressed visual
    /// clears, a drag in flight goes home, a grabbed box hears
    /// [`crate::custom::ElementEvent::PointerCancelled`] (or the
    /// `PointerUp` it always heard, when it has no word for that);
    /// nothing fires and the focus stays. `true` = repaint.
    pub fn pointer_cancelled(&self) -> bool {
        self.enter_scene();
        let (repaint, told) = self.watching_hover(|| self.pointer_cancelled_road());
        repaint || told
    }

    fn pointer_cancelled_road(&self) -> bool {
        self.pressed_clicks.set(1);
        self.pressed_modifiers.set(crate::action::Modifiers::NONE);
        self.field_unit_anchor.set(None);
        self.drag_armed.borrow_mut().take();
        let dragged = self.drag_value.borrow_mut().take().is_some();
        if dragged {
            self.interaction.borrow_mut().drag = None;
            self.clear_drag_preview();
        }
        let (grabbed, at, changed) = {
            let mut interaction = self.interaction.borrow_mut();
            let changed = interaction.pressed.take().is_some()
                | interaction.split_drag.take().is_some()
                | interaction.thumb_drag.take().is_some()
                | interaction.field_drag.take().is_some()
                | interaction.hovered.take().is_some();
            let at = interaction.pointer.take().unwrap_or(Point::ZERO);
            (interaction.element_grab.take(), at, changed)
        };
        if let Some(placement) = grabbed
            .as_deref()
            .and_then(|path| self.pointer_custom_at(path))
        {
            let at = Self::local(&placement, at.x, at.y);
            // the box hears its press taken back; one with no word for that
            // hears the release it always heard, so its drag still ends
            let heard = self
                .deliver(
                    &placement,
                    crate::custom::ElementEvent::PointerCancelled { at },
                )
                .handled;
            if !heard {
                self.deliver(&placement, crate::custom::ElementEvent::PointerUp { at });
            }
        }
        // a button past the primary one, held by a box: the lift it will
        // never see comes now
        let held = self.interaction.borrow_mut().button_grab.take();
        if let Some((path, button)) = &held
            && let Some(placement) = self.pointer_custom_at(path)
        {
            let at = Self::local(&placement, at.x, at.y);
            self.deliver(
                &placement,
                crate::custom::ElementEvent::ButtonUp {
                    at,
                    button: *button,
                },
            );
        }
        changed || dragged || grabbed.is_some() || held.is_some()
    }

    /// Two fingers — or a trackpad — changed their distance over the
    /// scene: the app's box under the point hears
    /// [`crate::custom::ElementEvent::Magnify`] with the ratio of this
    /// step. Nothing else zooms; `true` = the box took it.
    pub fn magnify(&self, x: Px, y: Px, scale: f64) -> bool {
        self.enter_scene();
        let over = self
            .hover_target(x, y)
            .and_then(|path| self.pointer_custom_at(&path));
        let Some(placement) = over else {
            return false;
        };
        let at = Self::local(&placement, x, y);
        self.deliver(
            &placement,
            crate::custom::ElementEvent::Magnify { at, scale },
        )
        .handled
    }

    /// Two fingers on a touch screen moved together over the scene: the
    /// app's box under the point between them hears
    /// [`crate::custom::ElementEvent::Pan`]. Nothing else moves; `true` =
    /// the box took it.
    pub fn two_finger_pan(&self, x: Px, y: Px, dx: Px, dy: Px) -> bool {
        self.enter_scene();
        let over = self
            .hover_target(x, y)
            .and_then(|path| self.pointer_custom_at(&path));
        let Some(placement) = over else {
            return false;
        };
        let at = Self::local(&placement, x, y);
        self.deliver(&placement, crate::custom::ElementEvent::Pan { at, dx, dy })
            .handled
    }

    /// Two fingers — or a trackpad — turned over the scene: the app's
    /// box under the point hears [`crate::custom::ElementEvent::Rotate`]
    /// with the radians of this step, counter-clockwise positive. Nothing
    /// else turns; `true` = the box took it.
    pub fn rotate(&self, x: Px, y: Px, radians: f64) -> bool {
        self.enter_scene();
        let over = self
            .hover_target(x, y)
            .and_then(|path| self.pointer_custom_at(&path));
        let Some(placement) = over else {
            return false;
        };
        let at = Self::local(&placement, x, y);
        self.deliver(
            &placement,
            crate::custom::ElementEvent::Rotate { at, radians },
        )
        .handled
    }

    /// The scroll regions under a point with travel, per axis —
    /// `wheel`'s routing question asked without the wheel's answer.
    fn scroll_travel_at(&self, x: Px, y: Px) -> (bool, bool) {
        let scrolls = self.last_scrolls.borrow();
        let reachable = self.reachable(&scrolls, |floor| floor.scrolls);
        let mut travels = (false, false);
        for region in reachable
            .iter()
            .filter(|region| region.frame.contains(x, y))
        {
            let (max_x, max_y) = scroll_travel(region);
            travels.0 |= max_x > 0.0;
            travels.1 |= max_y > 0.0;
        }
        travels
    }

    // MARK: - Scrolling (offset is ENGINE state: no view invalidates)

    /// Routes the wheel to the region that paints LAST among those
    /// under the point WITH travel on the delta's axis — the innermost
    /// one of the topmost layer, which is the pointer's own rule. A
    /// modal layer's line stops the walk: what it covers does not
    /// answer. AppKit convention: positive delta reveals content above
    /// — the offset shrinks. `true` = something changed and the shell
    /// repaints (no render: zero bodies).
    ///
    /// The answer LATCHES: the region that took the first step of a
    /// gesture takes the rest of it. A page that scrolls moves a legend
    /// under a pointer that did not move, and the legend must not take
    /// the wheel from the page. A new gesture starts when the pointer
    /// moves away from where the wheel started, when a press or a
    /// finger lands, or when [`Runtime::wheel_tick`] has aged the latch
    /// out.
    pub fn wheel(&self, x: Px, y: Px, dx: Px, dy: Px) -> bool {
        self.wheel_with(
            x,
            y,
            dx,
            dy,
            self.held.get(),
            crate::custom::WheelPhase::Changed,
        )
    }

    /// [`Runtime::wheel`] with what the hand holds while it turns and where
    /// the turn sits in a trackpad's gesture — the door a shell uses when
    /// its platform says both. The app's box hears the two
    /// ([`ElementEvent::Wheel`]); the scroll regions read neither.
    ///
    /// [`ElementEvent::Wheel`]: crate::custom::ElementEvent::Wheel
    pub fn wheel_with(
        &self,
        x: Px,
        y: Px,
        dx: Px,
        dy: Px,
        modifiers: crate::action::Modifiers,
        phase: crate::custom::WheelPhase,
    ) -> bool {
        self.enter_scene();
        // the content is about to slide under a still pointer — the
        // explanation dies and so does the menu, rather than pointing
        // at the wrong row
        // the tooltip and the menu die here, and that DEATH is a
        // repaint: a wheel that moves nothing still took a bubble off
        // the screen, and a shell told "nothing happened" leaves it
        // painted over a scene that no longer explains it
        let explained = self.clear_tooltip() | self.close_menu();
        // the latch comes OUT of its cell: the app's box runs a closure,
        // and the app may come straight back in through any door
        let latch = self.wheel_latch.borrow_mut().take().filter(|latch| {
            (latch.anchor.x - x).abs() <= WHEEL_LATCH_SLOP
                && (latch.anchor.y - y).abs() <= WHEEL_LATCH_SLOP
        });
        // the app's box gets the turn first: an editor scrolls itself.
        // What it ignores falls through to the region around it. A
        // gesture in flight asks only the box it asked first: one that
        // slid under the pointer is a legend by another name.
        let over = match &latch {
            Some(WheelLatch { offered: None, .. }) => None,
            Some(WheelLatch { offered, .. }) => self
                .hover_target(x, y)
                .filter(|path| Some(path) == offered.as_ref()),
            None => self.hover_target(x, y),
        };
        let over = over.and_then(|path| Some((self.pointer_custom_at(&path)?, path)));
        let mut offered = None;
        if let Some((placement, path)) = over {
            offered = Some(path);
            let at = Self::local(&placement, x, y);
            let event = crate::custom::ElementEvent::Wheel {
                at,
                dx,
                dy,
                modifiers,
                phase,
            };
            if self.deliver(&placement, event).handled {
                return true;
            }
        }
        let scrolls = self.last_scrolls.borrow();
        // each AXIS routes to the region that paints LAST among those
        // under the point that travel that way — the pointer's own
        // rule, walking the list back. A child paints over its parent
        // and a layer over what it covers, so one comparison answers
        // both "innermost" and "on top": a panel over a document takes
        // the wheel, and the document behind it stays where it is.
        //
        // Per AXIS, because a diagonal gesture over a table scrolls the
        // rows AND slides the columns, instead of losing half of itself
        // inside the inner list.
        // the same line the pointer stops at, on the regions' list:
        // what a modal covers is out of reach while it is up, which is
        // what makes a settings sheet a sheet and not a picture of one
        let reachable = self.reachable(&scrolls, |floor| floor.scrolls);
        let topmost = |axis: fn((Px, Px)) -> Px| {
            reachable
                .iter()
                .rev()
                .find(|region| region.frame.contains(x, y) && axis(scroll_travel(region)) > 0.0)
        };
        // the latched region answers while it is in reach and still
        // travels; a region that left the scene lets its axis go
        let pick = |held: Option<&str>, axis: fn((Px, Px)) -> Px| {
            held.and_then(|path| {
                reachable
                    .iter()
                    .find(|region| region.path == path && axis(scroll_travel(region)) > 0.0)
            })
            .or_else(|| topmost(axis))
        };
        let (held_x, held_y) = match &latch {
            Some(latch) => (latch.x.as_deref(), latch.y.as_deref()),
            None => (None, None),
        };
        let region_y = (dy != 0.0).then(|| pick(held_y, |(_, y)| y)).flatten();
        let region_x = (dx != 0.0).then(|| pick(held_x, |(x, _)| x)).flatten();
        // an axis that said nothing in this step keeps its region, and
        // a path that did not change is not cloned: a gesture in flight
        // allocates nothing
        let keep = |held: Option<String>, region: Option<&ScrollRegion>| match (held, region) {
            (Some(path), Some(region)) if path == region.path => Some(path),
            (held, None) => held,
            (_, Some(region)) => Some(region.path.clone()),
        };
        let (anchor, held_x, held_y, offered) = match latch {
            Some(latch) => (latch.anchor, latch.x, latch.y, latch.offered),
            None => (Point { x, y }, None, None, offered),
        };
        let (held_x, held_y) = (keep(held_x, region_x), keep(held_y, region_y));
        if held_x.is_some() || held_y.is_some() {
            // the regions the gesture moves are frame state: an overlay
            // thumb shows while its region is named here. Written only
            // when the set changes, so a gesture in flight allocates
            // nothing past its first step
            let moving = [held_x.as_deref(), held_y.as_deref()];
            let mut interaction = self.interaction.borrow_mut();
            let same = interaction.scrolling.len() == moving.iter().flatten().count()
                && moving
                    .iter()
                    .flatten()
                    .all(|path| interaction.scrolling.iter().any(|held| held == path));
            if !same {
                interaction.scrolling = moving
                    .iter()
                    .flatten()
                    .map(|path| (*path).to_owned())
                    .collect();
                interaction.scrolling.dedup();
            }
            drop(interaction);
            *self.wheel_latch.borrow_mut() = Some(WheelLatch {
                anchor,
                x: held_x,
                y: held_y,
                offered,
                aged: false,
            });
        }
        if region_x.is_none() && region_y.is_none() {
            return explained;
        }
        let mut moved = false;
        let mut offsets = self.scroll_offsets.borrow_mut();
        let mut apply = |region: &ScrollRegion, dx: Px, dy: Px| {
            let (max_x, max_y) = scroll_travel(region);
            // the wheel is sovereign: a reveal in flight dies here
            self.animator.borrow_mut().cancel_scroll(&region.path);
            let current = offsets.get(&region.path).copied().unwrap_or_default();
            // the hand's turn is physical and the offset is logical: a
            // turn that reveals what lies to the right reveals EARLIER
            // content in a right-to-left region, so the offset shrinks
            let dx = if region.direction.is_rtl() { -dx } else { dx };
            let next = Point {
                x: (current.x - dx).clamp(0.0, max_x),
                y: (current.y - dy).clamp(0.0, max_y),
            };
            if next != current {
                offsets.insert(region.path.clone(), next);
                moved = true;
            }
        };
        match (region_x, region_y) {
            (Some(rx), Some(ry)) if rx.path == ry.path => apply(rx, dx, dy),
            (rx, ry) => {
                if let Some(region) = ry {
                    apply(region, 0.0, dy);
                }
                if let Some(region) = rx {
                    apply(region, dx, 0.0);
                }
            }
        }
        moved || explained
    }

    /// The slow clock, aging the wheel's latch: the SECOND tick with no
    /// wheel between releases it, and the next wheel asks again what is
    /// under the pointer. The tooltip's own idiom.
    ///
    /// The release ends the gesture, and an overlay thumb
    /// ([`crate::layout::ScrollIndicators::Hidden`]) that showed for it
    /// goes with it: `true` = a region the gesture moved shows its thumb
    /// only mid-gesture, and the shell owes the scene a frame. Every
    /// other release changes nothing on screen.
    pub fn wheel_tick(&self) -> bool {
        let mut latch = self.wheel_latch.borrow_mut();
        match latch.as_mut() {
            Some(held) if !held.aged => {
                held.aged = true;
                false
            }
            _ => {
                *latch = None;
                drop(latch);
                let moving = std::mem::take(&mut self.interaction.borrow_mut().scrolling);
                !moving.is_empty()
                    && self.last_scrolls.borrow().iter().any(|region| {
                        region.indicators == crate::layout::ScrollIndicators::Hidden
                            && moving.contains(&region.path)
                    })
            }
        }
    }

    /// Programmatic scrolling — the NEXT layout (same frame) already
    /// applies it, clamped at place.
    pub fn set_scroll_offset(&self, path: &str, offset: Point) {
        self.scroll_offsets
            .borrow_mut()
            .insert(path.to_string(), offset);
        self.frame_asked.set(true);
    }

    pub fn scroll_offset(&self, path: &str) -> Point {
        self.scroll_offsets
            .borrow()
            .get(path)
            .copied()
            .unwrap_or_default()
    }

    // MARK: - Named actions + keymap

    /// Binds a key pattern to an action — rebind overwrites. No
    /// defaults: the app declares the map (the field editing shortcuts
    /// stay with the shell). Modifier matching is EXACT.
    pub fn bind(&self, pattern: KeyPattern, action: ActionId) {
        self.keymap.borrow_mut().insert(pattern, action);
    }

    /// Binds a SEQUENCE of strokes — `cmd-k cmd-s`, the shape a
    /// product's keymaps carry. Press the first and nothing fires: the
    /// keyboard is held (the match answers [`KeyMatch::Pending`]) until
    /// the next stroke completes the chord or lets it go.
    ///
    /// A sequence beats a single stroke on the same first key, and it
    /// has to: a `cmd-k` that fired on its own could never be the start
    /// of anything. One stroke here is just a [`Runtime::bind`].
    ///
    /// [`KeyMatch::Pending`]: crate::action::KeyMatch::Pending
    pub fn bind_sequence(&self, strokes: &[KeyPattern], action: ActionId) {
        self.push_chord(strokes, action, None);
    }

    /// [`Runtime::bind_sequence`] inside a key context — the scoped twin.
    pub fn bind_sequence_in(
        &self,
        context: &'static str,
        strokes: &[KeyPattern],
        action: ActionId,
    ) {
        self.push_chord(strokes, action, Some(context));
    }

    fn push_chord(&self, strokes: &[KeyPattern], action: ActionId, context: Option<&'static str>) {
        debug_assert!(!strokes.is_empty(), "a chord is at least one stroke");
        if strokes.is_empty() {
            return;
        }
        // one stroke is the plain table's business, and putting it here
        // would hide it from `match_key`
        if strokes.len() == 1 {
            match context {
                Some(context) => self.bind_in(context, strokes[0], action),
                None => self.bind(strokes[0], action),
            }
            return;
        }
        let mut chords = self.chords.borrow_mut();
        // a rebind overwrites, exactly like the single-stroke table
        if let Some(chord) = chords
            .iter_mut()
            .find(|c| *c.strokes == *strokes && c.context == context)
        {
            chord.action = action;
            return;
        }
        chords.push(Chord {
            strokes: strokes.into(),
            action,
            context,
        });
    }

    /// Binds the pattern INSIDE a key context: the binding only answers
    /// while some mounted view declares `.key_context(context)`. Scoped
    /// bindings beat global ones on the same pattern, and among two
    /// contexts binding it the declaration nearest the keyboard wins
    /// ([`Runtime::context_stack`]'s order).
    pub fn bind_in(&self, context: &'static str, pattern: KeyPattern, action: ActionId) {
        self.scoped_keymap
            .borrow_mut()
            .entry(context)
            .or_default()
            .insert(pattern, action);
    }

    /// Empties the app's key table, so a cascade can be RE-INSTALLED
    /// instead of piled onto. Overwriting a pattern is not enough: a
    /// binding the user DELETED from their keymap has nothing to
    /// overwrite it, and would outlive the edit that removed it.
    ///
    /// The house's own contexts stand — [`RESERVED_PREFIX`] is not the
    /// app's to empty, and a popover that could no longer be dismissed
    /// with Escape would be a strange price for reloading a keymap.
    ///
    /// [`RESERVED_PREFIX`]: crate::action::RESERVED_PREFIX
    pub fn clear_bindings(&self) {
        self.keymap.borrow_mut().clear();
        self.scoped_keymap
            .borrow_mut()
            .retain(|context, _| context.starts_with(crate::action::RESERVED_PREFIX));
        self.chords.borrow_mut().retain(|chord| {
            chord
                .context
                .is_some_and(|name| name.starts_with(crate::action::RESERVED_PREFIX))
        });
        self.cancel_chord();
    }

    /// Empties ONE context — the layer-sized twin, for a cascade that
    /// re-stacks a single scope. A reserved context is not the app's to
    /// empty and the call does nothing.
    pub fn clear_bindings_in(&self, context: &str) {
        debug_assert!(
            !context.starts_with(crate::action::RESERVED_PREFIX),
            "the `{}` prefix is the framework's own",
            crate::action::RESERVED_PREFIX,
        );
        if context.starts_with(crate::action::RESERVED_PREFIX) {
            return;
        }
        self.scoped_keymap.borrow_mut().remove(context);
        self.chords
            .borrow_mut()
            .retain(|chord| chord.context != Some(context));
    }

    /// The action the pattern means ON ITS OWN, right now: while an alert
    /// is up, its reserved context alone; the popover's reserved keys
    /// next; then the installed [`KeyResolver`] — what it would run for
    /// this one stroke, or `None` for a key it disabled or holds only as
    /// the start of a sequence; and beneath it the tables, the contexts in
    /// force INNERMOST first (a mounted `.key_context` turns its bindings
    /// on, and the declaration nearest the keyboard wins a key two of them
    /// bind), the global map last.
    ///
    /// The pure lookup of one pattern: no sequence is opened, nothing is
    /// held and nothing runs. [`Runtime::chord`] is the door that does.
    ///
    /// [`KeyResolver`]: crate::action::KeyResolver
    pub fn match_key(&self, pattern: &KeyPattern) -> Option<ActionId> {
        let focus = self.focus.borrow().clone();
        let focus = focus.as_deref();
        // an open alert answers ALONE: its own keys, and nothing of the
        // page's under it. Modal to the keyboard as to the pointer — a
        // ⌘W that reached the page past an unsaved-work ask would close
        // the very tab the ask is about, without asking.
        //
        // Nothing inside an alert takes Escape from it either, a popover
        // included: an ask holds words and buttons, not menus.
        if reconciler::context_active(ALERT_CONTEXT, focus) {
            let scoped = self.scoped_keymap.borrow();
            return scoped
                .get(ALERT_CONTEXT)
                .and_then(|map| map.get(pattern))
                .copied();
        }
        if let Some(action) = self.popover_key(pattern, focus) {
            return Some(action);
        }
        let stack = reconciler::context_stack(focus);
        let resolver = self.key_resolver.borrow().clone();
        if let Some(resolver) = resolver {
            match resolver.resolve(&[Stroke::from(*pattern)], &stack) {
                KeyResolution::Action(action) | KeyResolution::Pending(Fallback::Fire(action)) => {
                    return Some(action);
                }
                // disabled, or only the start of a sequence: alone it means
                // nothing, and the tables beneath are not asked — the same
                // reading a pressed key gets
                KeyResolution::Disabled
                | KeyResolution::Pending(Fallback::Swallow | Fallback::Replay) => return None,
                KeyResolution::None => {}
            }
        }
        self.table_single(pattern, &stack)
    }

    /// The reserved popover's own binding for the pattern — ahead of every
    /// context and every resolver, so an app binding Escape somewhere
    /// nearer the keyboard can never shadow the dismiss.
    fn popover_key(&self, pattern: &KeyPattern, focus: Option<&str>) -> Option<ActionId> {
        if !reconciler::context_active(OVERLAY_CONTEXT, focus) {
            return None;
        }
        self.scoped_keymap
            .borrow()
            .get(OVERLAY_CONTEXT)
            .and_then(|map| map.get(pattern))
            .copied()
    }

    /// One pattern in the single-stroke tables: the contexts in stack
    /// order, innermost first, then the global map.
    fn table_single(&self, pattern: &KeyPattern, stack: &ContextStack) -> Option<ActionId> {
        let scoped = self.scoped_keymap.borrow();
        stack
            .levels()
            .iter()
            .flat_map(|level| level.frame().idents().iter())
            .find_map(|ident| scoped.get(ident).and_then(|map| map.get(pattern)).copied())
            .or_else(|| self.keymap.borrow().get(pattern).copied())
    }

    /// The tables' reading of the strokes in the air — the runtime's own
    /// resolver, and the floor beneath an installed one.
    ///
    /// One stroke reads the single-stroke tables, first by the KEY it is
    /// and then by the character it TYPED: a keymap written by a hand
    /// spells `>` and `$` and `?`, never `shift-.`, and which key makes a
    /// `?` is the layout's answer, so only the second reading can find
    /// it. A sequence reads the chords the same way, stroke by stroke —
    /// `g ~` completes on a layout where `~` is shift and a key. The key's
    /// own spelling wins a tie, so an app that wrote both gets the one it
    /// was more precise about; among equals the innermost context wins.
    fn table_resolution(&self, strokes: &[Stroke], stack: &ContextStack) -> KeyResolution {
        let Some(first) = strokes.first() else {
            return KeyResolution::None;
        };
        let rank = |context: Option<&'static str>| match context {
            Some(name) => stack
                .levels()
                .iter()
                .position(|level| level.frame().has_ident(name)),
            None => Some(usize::MAX),
        };
        let chords = self.chords.borrow();
        let exact = if strokes.len() == 1 {
            self.table_single(&first.pattern, stack).or_else(|| {
                first
                    .typed_pattern()
                    .and_then(|typed| self.table_single(&typed, stack))
            })
        } else {
            chords
                .iter()
                .filter(|chord| chord.strokes.len() == strokes.len())
                .filter_map(|chord| {
                    let typed = spelled_by_character(&chord.strokes, strokes)?;
                    Some(((typed, rank(chord.context)?), chord.action))
                })
                .min_by_key(|(order, _)| *order)
                .map(|(_, action)| action)
        };
        let ahead = chords.iter().any(|chord| {
            chord.strokes.len() > strokes.len()
                && rank(chord.context).is_some()
                && spelled_by_character(&chord.strokes[..strokes.len()], strokes).is_some()
        });
        match (exact, ahead) {
            (Some(action), false) => KeyResolution::Action(action),
            // a longer chord is still reachable: hold the keyboard, and
            // remember what these strokes mean if it never completes
            (Some(action), true) => KeyResolution::Pending(Fallback::Fire(action)),
            (None, true) => KeyResolution::Pending(Fallback::Replay),
            (None, false) => KeyResolution::None,
        }
    }

    /// Installs the Strategy that turns strokes into intent (D435): from
    /// now on every stroke the keymap reads is asked of `resolver` first,
    /// against the live [`ContextStack`] — and the runtime's own tables
    /// answer only what it leaves unbound. One resolver; installing
    /// another replaces it, and a sequence in the air is let go.
    ///
    /// [`ContextStack`]: crate::action::ContextStack
    pub fn set_key_resolver(&self, resolver: impl crate::action::KeyResolver + 'static) {
        *self.key_resolver.borrow_mut() = Some(Rc::new(resolver));
        self.cancel_chord();
    }

    /// Takes the resolver down: the tables answer alone again.
    pub fn clear_key_resolver(&self) {
        self.key_resolver.borrow_mut().take();
        self.cancel_chord();
    }

    /// Tells the gate how this platform types ([`KeyPlatform`]) — the
    /// shell's half, said once when the app is made.
    ///
    /// [`KeyPlatform`]: crate::action::KeyPlatform
    pub fn set_key_platform(&self, platform: crate::action::KeyPlatform) {
        self.key_platform.set(platform);
    }

    /// How the gate believes this platform types.
    pub fn key_platform(&self) -> crate::action::KeyPlatform {
        self.key_platform.get()
    }

    /// The key contexts in force right now, INNERMOST first, with their
    /// facts and their parents — what a resolver reads, and what a
    /// key-context debugger shows.
    pub fn context_stack(&self) -> ContextStack {
        self.enter_scene();
        let focus = self.focus.borrow().clone();
        reconciler::context_stack(focus.as_deref())
    }

    /// What the strokes mean: the resolver's answer, or the tables' when
    /// it has none.
    fn resolution(&self, strokes: &[Stroke], stack: &ContextStack) -> KeyResolution {
        // out of the borrow before it runs: a resolver may read the runtime
        let resolver = self.key_resolver.borrow().clone();
        if let Some(resolver) = resolver {
            let answer = resolver.resolve(strokes, stack);
            if answer != KeyResolution::None {
                return answer;
            }
        }
        self.table_resolution(strokes, stack)
    }

    /// One stroke offered to the WHOLE gate, in the order every shell
    /// owes its platform — the shell's door for a key. `true` = taken:
    /// the shell presents a frame and the platform never sees the key;
    /// `false` = the platform's own road goes on, and its input system
    /// types what the key types.
    ///
    /// 1. Typing is never stolen: with nothing in the air, a stroke the
    ///    platform types ([`KeyPlatform::types`]) goes straight to a
    ///    field or box that takes text, bound or not.
    /// 2. Whoever holds the keyboard hears it next ([`Runtime::key_stroke`]):
    ///    an editor owns its arrows, its Enter and its Tab, and a copy
    ///    hands its text to the clipboard here.
    /// 3. A field of many lines owns the bare break and the bare vertical
    ///    arrows, before any binding — and only it: a one-line field
    ///    declines, so the app keeps its Enter and a list its arrows.
    /// 4. The keymap ([`Runtime::chord`]): an action runs if a handler
    ///    answers it; a sequence, a dead end it unwound, or a disabled
    ///    key is spent; a binding nobody answers does NOT consume, and
    ///    the stroke walks on as if unbound.
    ///
    /// MID-CHORD the keyboard belongs to the keymap: steps 1 and 3 stand
    /// aside, because the stroke that finishes `cmd-k s` is not typing.
    ///
    /// [`KeyPlatform::types`]: crate::action::KeyPlatform::types
    pub fn offer_key(&self, stroke: impl Into<Stroke>) -> bool {
        self.enter_scene();
        let stroke = stroke.into();
        let typing = self.key_platform.get().types(&stroke.pattern);
        self.gate(
            Held {
                stroke,
                typing,
                fallback: Fallback::Replay,
            },
            Door::Platform,
        )
    }

    /// [`Runtime::offer_key`] for a key of the board the shell reports
    /// on its own right after: the box that hears the stroke reads
    /// [`EventCtx::board`](crate::custom::EventCtx::board), and knows its
    /// [`ElementEvent::Physical`](crate::custom::ElementEvent::Physical)
    /// follows — a stroke a menu or a replay makes has none.
    pub fn offer_board_key(&self, stroke: impl Into<Stroke>) -> bool {
        let was = self.board_key.replace(true);
        let taken = self.offer_key(stroke);
        self.board_key.set(was);
        taken
    }

    fn gate(&self, held: Held, door: Door) -> bool {
        let pattern = held.stroke.pattern;
        // a lone modifier is the keymap's word alone: no box hears it as a
        // key, and it types nothing
        if pattern.key.is_modifier() {
            return match self.read_and_report(held) {
                KeyMatch::Action(action) => self.dispatch_action(action),
                KeyMatch::Pending | KeyMatch::Disabled => true,
                KeyMatch::None => false,
            };
        }
        let in_air = !self.pending.borrow().is_empty();
        if !in_air && held.typing && self.focus_takes_text() {
            return self.walk_on(held, door);
        }
        let taken = self.key_stroke(held.stroke);
        if taken.handled {
            if let Some(text) = taken.text {
                crate::clipboard::write(&text);
            }
            return true;
        }
        let enter_by_text = self.key_platform.get().enter_by_text;
        if !in_air
            && pattern.is_plain()
            && let Some(command) = match pattern.key {
                crate::action::Key::Enter if !enter_by_text => Some(EditCommand::Newline),
                crate::action::Key::Up => Some(EditCommand::Up(pattern.shift)),
                crate::action::Key::Down => Some(EditCommand::Down(pattern.shift)),
                _ => None,
            }
            && self.key(command).applied
        {
            return true;
        }
        match self.read_and_report(held) {
            KeyMatch::Action(action) => self.dispatch_action(action) || self.walk_on(held, door),
            // the stroke opened, continued or unwound a sequence, or a
            // binding disabled it: it is spent
            KeyMatch::Pending | KeyMatch::Disabled => true,
            KeyMatch::None => self.walk_on(held, door),
        }
    }

    /// Nobody took the stroke. Offered by the platform, the platform's
    /// own road goes on; replayed by the runtime, the runtime IS the
    /// platform, and the stroke types what it typed.
    fn walk_on(&self, held: Held, door: Door) -> bool {
        match door {
            Door::Platform => false,
            Door::Replay => {
                self.type_held(&held);
                true
            }
        }
    }

    /// The text door for a held stroke: what it typed reaches whoever
    /// holds the keyboard, as the platform's input system would have
    /// delivered it — a field inserts it, a box hears it as text.
    fn type_held(&self, held: &Held) {
        if let Some(typed) = held.stroke.typed {
            let _ = self.key(EditCommand::Insert(typed.to_string()));
        }
    }

    /// One stroke offered to the keymap, which may be MID-CHORD — the
    /// keymap step of [`Runtime::offer_key`], and the door a shell that
    /// runs its own gate uses. [`Runtime::match_key`] stays the pure
    /// lookup of a single pattern in the tables.
    ///
    /// Four answers, and the middle ones are why this exists: a stroke
    /// that opens a sequence fires nothing and is SPENT — it belongs to
    /// the chord, not to the field and not to the app — and so is a
    /// stroke a resolver disabled.
    ///
    /// The prefix cannot hold the keyboard for good. Escape lets it go
    /// and is spent; a press of the pointer lets it go. A stroke that
    /// leads nowhere, and the shell's slow clock ([`Runtime::chord_tick`]),
    /// UNWIND it: the longest run of the held strokes bound on its own
    /// fires, or — bound to nothing — the first goes to the text door as
    /// if no binding had ever seen it, and what came after is offered
    /// to the whole gate again. That is how a `g` an editor's keymap held
    /// for `g g` still reaches the editor's own `g` when the next key is
    /// one no binding names.
    pub fn chord(&self, stroke: impl Into<Stroke>) -> KeyMatch {
        self.enter_scene();
        let stroke = stroke.into();
        let typing = self.key_platform.get().types(&stroke.pattern);
        self.read_and_report(Held {
            stroke,
            typing,
            fallback: Fallback::Replay,
        })
    }

    /// The keymap's reading of a stroke, reported to the key sink. A
    /// stroke that unwound a sequence is not reported here: it was
    /// offered again, and that offer reports what it became.
    fn read_and_report(&self, held: Held) -> KeyMatch {
        self.modifier_tap.set(None);
        match self.read_stroke(held) {
            Reading::Answered(matched) => {
                // out of every borrow: the sink writes the app's state
                let sink = self.key_sink.borrow().clone();
                if let Some(sink) = sink {
                    let contexts = self.active_contexts();
                    sink(&crate::action::KeyReport {
                        stroke: held.stroke,
                        contexts,
                        matched,
                    });
                }
                matched
            }
            Reading::Unwound => KeyMatch::Pending,
        }
    }

    /// The keymap's reading of one stroke — the mechanics the runtime
    /// keeps whoever resolves: the alert, Escape out of a sequence, the
    /// popover's reserved keys, the strokes in the air.
    fn read_stroke(&self, mut held: Held) -> Reading {
        let pattern = held.stroke.pattern;
        let focus = self.focus.borrow().clone();
        // under an open alert nothing is held in the air: a sequence the
        // page began before the ask cannot finish beneath it, and only
        // the alert's own single strokes answer (`match_key`)
        if reconciler::context_active(ALERT_CONTEXT, focus.as_deref()) {
            self.cancel_chord();
            return Reading::Answered(
                self.match_key(&pattern)
                    .map_or(KeyMatch::None, KeyMatch::Action),
            );
        }
        let in_air = !self.pending.borrow().is_empty();
        // the explicit way out, and it consumes: a chord abandoned with
        // Escape must not also close the app's palette behind it
        if in_air && pattern == KeyPattern::key(crate::action::Key::Escape) {
            self.cancel_chord();
            return Reading::Answered(KeyMatch::Pending);
        }
        if !in_air && let Some(action) = self.popover_key(&pattern, focus.as_deref()) {
            return Reading::Answered(KeyMatch::Action(action));
        }
        let strokes: Vec<Stroke> = self
            .pending
            .borrow()
            .iter()
            .map(|held| held.stroke)
            .chain([held.stroke])
            .collect();
        let stack = reconciler::context_stack(focus.as_deref());
        match self.resolution(&strokes, &stack) {
            KeyResolution::Pending(fallback) => {
                held.fallback = fallback;
                self.pending.borrow_mut().push(held);
                self.pending_aged.set(false);
                // the sequence is in the air: a which-key panel hears it now
                self.announce_chord();
                Reading::Answered(KeyMatch::Pending)
            }
            resolved => {
                let earlier = self.take_pending();
                match resolved {
                    KeyResolution::Action(action) => Reading::Answered(KeyMatch::Action(action)),
                    KeyResolution::Disabled => Reading::Answered(KeyMatch::Disabled),
                    // a plain stroke that started nothing: nothing is bound
                    _ if earlier.is_empty() => Reading::Answered(KeyMatch::None),
                    // a sequence that leads nowhere: the held strokes get
                    // their meaning, and this one is offered again
                    _ => {
                        let mut held_strokes = earlier;
                        held_strokes.push(held);
                        self.unwind(held_strokes);
                        Reading::Unwound
                    }
                }
            }
        }
    }

    /// Gives the strokes of a sequence their meaning once the wait for
    /// more is over: the longest run of them bound on its own runs (or,
    /// disabled, is spent), and what came after is offered to the whole
    /// gate again; bound to nothing at any length, the first goes to the
    /// text door and the rest are offered again.
    ///
    /// The first stroke is always given a meaning before anything is
    /// offered again, so the replay ends: each turn spends one.
    fn unwind(&self, held: Vec<Held>) {
        let meant = held
            .iter()
            .rposition(|stroke| stroke.fallback != Fallback::Replay);
        let rest = match meant.map(|at| (at, held[at].fallback)) {
            Some((at, Fallback::Fire(action))) if self.dispatch_action(action) => &held[at + 1..],
            Some((at, Fallback::Swallow)) => &held[at + 1..],
            // bound to nothing — or bound to an action nobody answers,
            // which does not consume: the first is typing
            _ => {
                self.type_held(&held[0]);
                &held[1..]
            }
        };
        for stroke in rest {
            self.gate(
                Held {
                    fallback: Fallback::Replay,
                    ..*stroke
                },
                Door::Replay,
            );
        }
    }

    /// The sequence in the air, taken out of it — announced to the
    /// which-key door as over.
    fn take_pending(&self) -> Vec<Held> {
        self.pending_aged.set(false);
        let held = std::mem::take(&mut *self.pending.borrow_mut());
        if self.chord_announced.replace(false) {
            self.announce_chord();
        }
        held
    }

    /// The key contexts in force right now, OUTERMOST first, each named
    /// once: the ones mounted views declare, and the focused ones whose
    /// view holds the keyboard. The names a key-context debugger lists,
    /// read the same way the keymap reads them —
    /// [`Runtime::context_stack`] is the same set as frames, innermost
    /// first.
    pub fn active_contexts(&self) -> Vec<&'static str> {
        self.enter_scene();
        let focus = self.focus.borrow().clone();
        reconciler::active_contexts(focus.as_deref())
    }

    /// Installs who hears every stroke the keymap resolves: the sink is
    /// called with the stroke, the contexts in force when it arrived and
    /// the keymap's answer — [`KeyReport`] — after each
    /// [`Runtime::chord`]. The door a key-context debugger reads
    /// through, since the app's bodies never see a stroke.
    ///
    /// A stroke the focused box or field took BEFORE the keymap is not
    /// the keymap's, and is not reported. One sink; installing another
    /// replaces it.
    ///
    /// [`KeyReport`]: crate::action::KeyReport
    pub fn observe_keys(&self, sink: impl Fn(&crate::action::KeyReport) + 'static) {
        *self.key_sink.borrow_mut() = Some(Rc::new(sink));
    }

    /// The keys of a sequence still in the air — what a which-key panel
    /// draws. Empty means the keyboard is free.
    pub fn pending_chord(&self) -> Vec<KeyPattern> {
        self.pending
            .borrow()
            .iter()
            .map(|held| held.stroke.pattern)
            .collect()
    }

    /// The strokes of a sequence still in the air, with what each typed —
    /// [`Runtime::pending_chord`] for a panel that reads the characters.
    pub fn pending_strokes(&self) -> Vec<Stroke> {
        self.pending
            .borrow()
            .iter()
            .map(|held| held.stroke)
            .collect()
    }

    /// Drops a sequence in the air, unread. `true` = one was held.
    pub fn cancel_chord(&self) -> bool {
        !self.take_pending().is_empty()
    }

    /// Installs who hears the sequence move: the sink is called with the
    /// keys in the air after every change — the door a which-key panel
    /// reads through, since the app's bodies never see a stroke. One sink;
    /// installing another replaces it.
    pub fn observe_chord(&self, sink: impl Fn(&[KeyPattern]) + 'static) {
        *self.chord_sink.borrow_mut() = Some(Rc::new(sink));
    }

    fn announce_chord(&self) {
        let sink = self.chord_sink.borrow().clone();
        let Some(sink) = sink else { return };
        let pending = self.pending_chord();
        self.chord_announced.set(!pending.is_empty());
        sink(&pending);
    }

    /// The modifier keys the hand holds, as the shell last reported them.
    pub fn held_modifiers(&self) -> crate::action::Modifiers {
        self.held.get()
    }

    /// The shell's door for the modifier keys: shift, command, option or
    /// control went down or came UP — `held` is what the hand holds now.
    ///
    /// A stroke carries its modifiers, and that is enough for a chord.
    /// It is not enough for a gesture that ENDS when a key is let go:
    /// ⌘P opens a file finder, ⌘P again walks down its list while the
    /// command key stays down, and letting the key go opens the line
    /// the walk stopped on — one touch for "the file before this one".
    /// The release types nothing and makes no stroke, so it arrives
    /// here, from the platform's own report of the modifier state
    /// (`flagsChanged:` on the mac, the key-up of a modifier on Windows,
    /// the keyboard's modifier state on Linux, `keyup` in a browser).
    ///
    /// It is also where a LONE modifier becomes a stroke: one pressed
    /// with nothing else held and let go with no key, no text and no
    /// click in between is offered to the keymap as [`Key::Shift`] (and
    /// its three siblings) — how `shift shift` opens a search. Chorded
    /// with another modifier it is no tap.
    ///
    /// Reporting the same modifiers twice is not a change.
    ///
    /// [`Key::Shift`]: crate::action::Key::Shift
    pub fn modifiers_changed(
        &self,
        held: crate::action::Modifiers,
    ) -> crate::action::ModifierChange {
        let was = self.held.replace(held);
        if was == held {
            return crate::action::ModifierChange::default();
        }
        self.enter_scene();
        let tap = self.lone_modifier(was, held);
        // out of the borrow before it runs: the sink writes state, and
        // may install another sink
        let sink = self.modifier_sink.borrow().clone();
        let heard = sink.is_some_and(|sink| {
            sink(was, held);
            true
        });
        let tap_taken = tap.is_some_and(|key| {
            let stroke = Stroke::from(KeyPattern::key(key));
            self.gate(
                Held {
                    stroke,
                    typing: false,
                    fallback: Fallback::Replay,
                },
                Door::Platform,
            )
        });
        crate::action::ModifierChange {
            present: heard || tap_taken,
            tap_taken,
        }
    }

    /// Follows a lone modifier through one report: the key it names when
    /// this report let it go alone, after nothing came between.
    fn lone_modifier(
        &self,
        was: crate::action::Modifiers,
        now: crate::action::Modifiers,
    ) -> Option<crate::action::Key> {
        use crate::action::Key;
        let lone = |held: crate::action::Modifiers| match (
            held.shift,
            held.command,
            held.option,
            held.control,
        ) {
            (true, false, false, false) => Some(Key::Shift),
            (false, true, false, false) => Some(Key::Command),
            (false, false, true, false) => Some(Key::Option),
            (false, false, false, true) => Some(Key::Control),
            _ => None,
        };
        if was == crate::action::Modifiers::NONE {
            self.modifier_tap.set(lone(now));
            return None;
        }
        if now == crate::action::Modifiers::NONE {
            return self
                .modifier_tap
                .take()
                .filter(|key| lone(was) == Some(*key));
        }
        // a second modifier joined, or one of two let go: no lone tap
        self.modifier_tap.set(None);
        None
    }

    /// Installs who hears the modifier keys move: the sink is called
    /// with what was held and what is held now, on every change the
    /// shell reports — [`Runtime::modifiers_changed`]. The door a
    /// cycling finder confirms through: `was.command && !now.command`
    /// is the release. One sink; installing another replaces it.
    pub fn observe_modifiers(
        &self,
        sink: impl Fn(crate::action::Modifiers, crate::action::Modifiers) + 'static,
    ) {
        *self.modifier_sink.borrow_mut() = Some(Rc::new(sink));
    }

    /// The slow clock, aging a pending prefix: the SECOND tick ends the
    /// wait. Same shape as the tooltip's wait — a delay is this tick
    /// seen twice, and no clock ever enters the engine.
    ///
    /// The wait ending is not the strokes being lost: they UNWIND as a
    /// dead end does ([`Runtime::chord`]) — the longest run bound on its
    /// own fires, or the first goes to the text door and the rest are
    /// offered again — so a lone `g` an editor's keymap held for `g g`
    /// still reaches the editor.
    ///
    /// `true` = something changed and the frame is worth painting.
    pub fn chord_tick(&self) -> bool {
        if self.pending.borrow().is_empty() {
            return false;
        }
        if !self.pending_aged.get() {
            self.pending_aged.set(true);
            return false;
        }
        self.enter_scene();
        let held = self.take_pending();
        self.unwind(held);
        true
    }

    /// Mounts an action's handler OUTSIDE the view tree — the door for
    /// a TABLE.
    ///
    /// `.on_action(id, f)` is a view, and a view is the right shape for
    /// the ten actions an app writes by hand. It is the wrong shape for
    /// ninety of them coming from a shared `const`: a table does not
    /// expand into a chain of modifiers, and the ones that could be
    /// written out would still be a screen of plumbing between the
    /// table and the tree.
    ///
    /// ```ignore
    /// for (id, verb) in VIM_VERBS {          // a const, shared with the
    ///     let doc = doc.clone();             // other renderer
    ///     runtime.on_action(*id, move || doc.run(*verb));
    /// }
    /// ```
    ///
    /// A host handler is the OUTERMOST there is: any mounted view that
    /// claims the same id shadows it, which is the same law the tree
    /// keeps among its own — the innermost wins. Registering an id
    /// twice replaces it, exactly as a rebind does.
    ///
    /// Unlike a view's, this handler does not die with a subtree. The
    /// host mounted it and the host takes it down —
    /// [`Runtime::clear_action_handlers`].
    pub fn on_action(&self, id: ActionId, handler: impl Fn() + 'static) {
        self.hosted_handlers
            .borrow_mut()
            .insert(id, Rc::new(handler));
    }

    /// Takes the host's whole table down, so a cascade can be
    /// RE-INSTALLED instead of piled onto — the twin of
    /// [`Runtime::clear_bindings`], for the other end of the bridge.
    ///
    /// The tree's own handlers are untouched: they are not the host's
    /// to remove, and they come back with the next pass anyway.
    pub fn clear_action_handlers(&self) {
        self.hosted_handlers.borrow_mut().clear();
    }

    /// Fires the innermost live handler. `false` = nobody answered —
    /// the caller decides the fallback (the gate lets the key continue
    /// on to the field).
    ///
    /// The tree answers first, whatever depth it is at, and the host's
    /// table is the floor beneath it.
    pub fn dispatch_action(&self, id: ActionId) -> bool {
        self.enter_scene();
        if reconciler::run_handler(id) {
            return true;
        }
        // out of the borrow before it runs: a handler writes state, and
        // may mount another one
        let hosted = self.hosted_handlers.borrow().get(&id).cloned();
        match hosted {
            Some(handler) => {
                handler();
                true
            }
            None => false,
        }
    }

    // MARK: - Menus (what a chosen item asks of the window)

    /// Can the window answer this menu item now? What every shell asks
    /// before it draws an item enabled, so an item is dark on the mac
    /// exactly when it is dark on a PC.
    ///
    /// A command answers while a handler for its action is live, the
    /// tree's or the host's: the same condition under which its binding
    /// consumes a key. While an alert asks, no command answers. The alert
    /// is modal to the menus as it is to the keys, and a Save chosen from
    /// the bar under an unsaved-work ask would decide it behind its back.
    ///
    /// An edit answers while the keyboard is held by someone who can take
    /// it. A copy needs anyone who can hand text back: a field that is not
    /// secret, a box, or a read-only view with `.on_copy`. A cut, a paste
    /// and a select-all need a field or a box. Undo and Redo use a box's
    /// own commands or the focused field's available history. A non-text control
    /// can instead use its nearest ancestor's `.on_edit` responder.
    pub fn menu_answers(&self, pick: Pick) -> bool {
        self.enter_scene();
        match pick {
            Pick::Command(action) => {
                !self.alert_asks()
                    && (reconciler::has_handler(action)
                        || self.hosted_handlers.borrow().contains_key(&action))
            }
            Pick::Edit(edit) => {
                let Some(path) = self.focused() else {
                    return false;
                };
                let boxed = self.custom_at(&path).is_some();
                let field = self.field_at(&path);
                let open_field = field.as_ref().is_some_and(|field| !field.secret);
                let local = match edit {
                    Edit::Copy => boxed || open_field || reconciler::answers_copy(&path),
                    Edit::Cut => boxed || open_field,
                    Edit::Paste | Edit::SelectAll => boxed || field.is_some(),
                    Edit::Undo | Edit::Redo => {
                        boxed
                            || reconciler::editor_history(&path).is_some_and(|history| {
                                let caret =
                                    self.carets.borrow().get(&path).copied().unwrap_or_default();
                                history.available(edit, caret)
                            })
                    }
                };
                local
                    || self
                        .edit_responder_focus(edit)
                        .is_some_and(|focus| reconciler::has_edit_handler(&focus, edit))
            }
        }
    }

    /// Runs a chosen item: a command through the dispatch its binding
    /// takes, and an edit along the road its stroke takes. `true` means
    /// something ran, and the shell repaints.
    ///
    /// An item the window does not answer ([`Runtime::menu_answers`]) runs
    /// nothing, whichever way it was chosen.
    ///
    /// An edit is first offered, as its stroke ([`Edit::stroke`]), to a
    /// focused box that reads strokes, so the editor's undo, select-all and
    /// copy answer the menu exactly as they answer the keys. Only then does
    /// it run as the field's own command. The clipboard is handled here: a
    /// copy or a cut writes it and a paste reads it, so a shell has no half
    /// of its own to add.
    pub fn menu_pick(&self, pick: Pick) -> bool {
        if !self.menu_answers(pick) {
            return false;
        }
        match pick {
            Pick::Command(action) => self.dispatch_action(action),
            Pick::Edit(edit) => self.menu_edit(edit),
        }
    }

    /// Ordinary controls may ask their containing editor. Fields and custom
    /// editors own their command even when they cannot currently answer it.
    fn edit_responder_focus(&self, edit: Edit) -> Option<String> {
        if self.alert_asks() {
            return None;
        }
        let path = self.focused()?;
        if self.field_at(&path).is_some()
            || self.custom_at(&path).is_some()
            || (edit == Edit::Copy && reconciler::answers_copy(&path))
        {
            return None;
        }
        Some(path)
    }

    /// [`Runtime::menu_pick`] for an edit the window answers.
    fn menu_edit(&self, edit: Edit) -> bool {
        let taken = self.key_stroke(edit.stroke());
        if taken.handled {
            if let Some(text) = taken.text {
                crate::clipboard::write(&text);
            }
            return true;
        }
        let handed = |command: EditCommand| match self.key(command).output {
            Some(text) => {
                crate::clipboard::write(&text);
                true
            }
            None => false,
        };
        match edit {
            Edit::Copy => handed(EditCommand::Copy),
            Edit::Cut => handed(EditCommand::Cut),
            Edit::Paste => self.paste(),
            Edit::SelectAll => self.key(EditCommand::SelectAll).applied,
            Edit::Undo | Edit::Redo => false,
        }
    }

    /// Is an alert asking in this window? While one is, the keymap answers
    /// from its context alone and the menus answer no command.
    fn alert_asks(&self) -> bool {
        reconciler::context_active(ALERT_CONTEXT, self.focus.borrow().as_deref())
    }

    /// Gives a borrowed keyboard back NOW: when what holds it took it on a
    /// beat that borrows (`CustomView::borrow_focus`, a field's
    /// `.auto_focus_beat`), the keys go to the first lender still on screen
    /// — the editor under the menu that borrowed them. `true` when they
    /// moved.
    ///
    /// For a menu's pick: the reader chose Edit ▸ Copy for the selection in
    /// the editor, and the menu still holds the keys it walked with. Handed
    /// back first, the copy reaches the editor; the menu leaves the scene
    /// right after, holding nothing.
    pub fn give_back_keyboard(&self) -> bool {
        self.enter_scene();
        let Some(borrower) = self.focused() else {
            return false;
        };
        let heir = self
            .loans
            .borrow()
            .heir(&borrower, input_lives)
            .map(str::to_owned);
        heir.is_some_and(|heir| {
            self.hand_keyboard(&heir, None);
            true
        })
    }

    /// Installs who answers the platform's menu keys — Alt let go alone, F10,
    /// Alt and a letter — on a platform whose menu bar the scene draws. One
    /// handler; installing another replaces it. It answers `true` when the
    /// bar took the key.
    pub fn on_menu_key(&self, handler: impl Fn(crate::menu::MenuKey) -> bool + 'static) {
        *self.menu_keys.borrow_mut() = Some(Rc::new(handler));
    }

    /// A menu key the shell read, after the keymap declined it. `true` when
    /// the app's bar took it: the shell swallows the key and presents a frame.
    /// `false` with no handler installed, or when the bar had no use for it —
    /// an access key no menu wears — and the platform's own road runs.
    pub fn menu_key(&self, key: crate::menu::MenuKey) -> bool {
        self.enter_scene();
        // out of the borrow before it runs: the handler writes state
        let handler = self.menu_keys.borrow().clone();
        handler.is_some_and(|handler| handler(key))
    }

    // MARK: - Focus and keyboard (the focused field owns the keyboard)

    pub fn focused(&self) -> Option<String> {
        self.focus.borrow().clone()
    }

    /// Forgets what the live boxes left on their own surfaces — the
    /// next present re-seeds every one of them.
    ///
    /// A shell calls this when the surfaces THEMSELVES went away: a
    /// window that dissolves its layers while it changes size, a
    /// presenter that was rebuilt. Without it the ledger would answer
    /// "nothing changed" about a surface that no longer holds a
    /// picture, and the box would come back empty.
    pub fn forget_live_surfaces(&self) {
        self.live_ledger.borrow_mut().clear();
    }

    /// The viewport the last layout ran at — the world every retained
    /// frame was computed in.
    ///
    /// A shell that presents a box on its OWN surface flips into this
    /// height, never the one the view measures: mid-resize the two
    /// disagree, and a layer placed in the wrong world lands in the
    /// wrong place. `None` before the first layout.
    pub fn last_viewport(&self) -> Option<crate::layout::Size> {
        let proposal = self.last_proposal.get()?;
        Some(crate::layout::Size {
            width: proposal.width?,
            height: proposal.height?,
        })
    }

    /// Is the keyboard's owner taking TEXT right now? The key gate of
    /// every shell asks this before it lets a bare character through
    /// as typing: `false` and the stroke walks on to the box, then to
    /// the keymap.
    ///
    /// Nothing focused answers `false` — there is no one to type. A
    /// field always answers `true`. A box the app owns answers for
    /// itself through [`crate::custom::CustomElement::takes_text`],
    /// which is how a modal editor keeps its command mode.
    pub fn focus_takes_text(&self) -> bool {
        self.enter_scene();
        let Some(path) = self.focused() else {
            return false;
        };
        match self.custom_at(&path) {
            Some(placement) => placement.element.element().takes_text(),
            None => reconciler::field_takes_text(&path),
        }
    }

    /// The keys a software keyboard should lay out for whatever holds the
    /// keyboard now — the focused field's `keyboard_type`, and the letters
    /// for a box the app owns or for no focus at all. A shell asks it when it
    /// raises the keys, and again when the focus moves between fields.
    pub fn focus_keyboard_type(&self) -> crate::text_input::KeyboardType {
        self.enter_scene();
        match self.focused() {
            Some(path) if self.custom_at(&path).is_none() => reconciler::field_keyboard(&path),
            _ => crate::text_input::KeyboardType::Text,
        }
    }

    /// What the field holding the keyboard says it holds, for the
    /// platform's autofill (`TextField::autocomplete`) — `None` for a
    /// field that said nothing, for a box the app owns, and for no focus.
    /// A native shell hands it to its input system with the focus, so a
    /// password manager offers the saved address to the address box and
    /// the one-time code to the code box.
    pub fn focus_autocomplete(&self) -> Option<crate::text_input::Autocomplete> {
        self.enter_scene();
        let path = self.focused()?;
        if self.custom_at(&path).is_some() {
            return None;
        }
        self.field_at(&path)?.autocomplete
    }

    /// Does the field holding the keyboard hide what it holds
    /// (`TextField::secret`)? A native shell says so to its input
    /// system: a secure box is never learned from or dictated into, and
    /// it is the box the system's password AutoFill looks for. A box the
    /// app owns and no focus answer `false`.
    pub fn focus_is_secret(&self) -> bool {
        self.enter_scene();
        self.focused()
            .filter(|path| self.custom_at(path).is_none())
            .and_then(|path| self.field_at(&path))
            .is_some_and(|field| field.secret)
    }

    /// The boxes of the focused field's form, in layout order, for a
    /// platform whose AutoFill fills a whole form from one pick: the name
    /// and the password of a saved account land in their two boxes
    /// together. A shell whose fields all answer through one view mirrors
    /// each box as a view of its own, because the system pairs boxes only
    /// across separate views, and routes what the system writes into one
    /// back by its path ([`Self::autofill`]).
    ///
    /// The form is the scene, as the window is for the platform's own
    /// text fields: every box the keyboard can reach (above a modal's
    /// floor) that says what it holds, or hides it. A box that asked for
    /// no suggestion (`Autocomplete::Off`) stays out. The group is empty
    /// unless the focused field is a member, so a search box holding the
    /// keyboard mounts nothing, and so does no focus at all.
    pub fn autofill_group(&self) -> Vec<AutofillBox> {
        use crate::text_input::Autocomplete;
        self.enter_scene();
        let Some(focused) = self.focused() else {
            return Vec::new();
        };
        // the geometry first, out of the borrows: reading a text runs the
        // field's own closure
        let members: Vec<_> = {
            let order = self.last_focus_order.borrow();
            let reachable = &order[self.last_focus_floor.get().min(order.len())..];
            self.last_fields
                .borrow()
                .iter()
                .filter(|field| match field.autocomplete {
                    Some(Autocomplete::Off) => false,
                    Some(_) => true,
                    None => field.secret,
                })
                .filter(|field| reachable.iter().any(|stop| *stop.path == *field.path))
                .map(|field| {
                    (
                        field.path.clone(),
                        field.autocomplete,
                        field.secret,
                        field.frame,
                    )
                })
                .collect()
        };
        if !members.iter().any(|(path, ..)| *path == focused) {
            return Vec::new();
        }
        members
            .into_iter()
            .filter_map(|(path, holds, secret, frame)| {
                let text = reconciler::read_editor(&path, &mut CaretState::default())?;
                Some(AutofillBox {
                    path,
                    holds,
                    secret,
                    frame,
                    text,
                })
            })
            .collect()
    }

    /// The platform's AutoFill wrote a box of the form: its whole text,
    /// by the box's path ([`Self::autofill_group`]). The text replaces
    /// what the box held, through the box's own editor — the binding, the
    /// filters and the undo typing uses, the fill one step of its own — and
    /// the caret stands where the text ended. The keyboard stays where it
    /// is: the system fills the boxes beside the one being typed into.
    ///
    /// `true` when the box's text changed. A path that holds no field, a
    /// box not taking text, and a text the box already holds answer
    /// `false`.
    pub fn autofill(&self, path: &str, text: &str) -> bool {
        self.enter_scene();
        if !reconciler::field_takes_text(path) {
            return false;
        }
        let mut state = self.carets.borrow().get(path).copied().unwrap_or_default();
        match reconciler::read_editor(path, &mut state) {
            Some(current) if *current != *text => {}
            _ => return false,
        }
        if let Some(history) = reconciler::editor_history(path) {
            history.separate();
        }
        let _ = reconciler::run_editor(path, EditCommand::SelectAll, &mut state);
        let _ = reconciler::run_editor(path, EditCommand::Insert(text.to_owned()), &mut state);
        state.anchor = None;
        state.marked = None;
        self.carets.borrow_mut().insert(path.to_owned(), state);
        // the box changed with no keystroke of its own
        self.frame_asked.set(true);
        true
    }

    /// Focuses a field. The caret goes to the END the first time (the
    /// stamp's clamp resolves the `usize::MAX`); refocusing restores
    /// the retained position.
    pub fn focus(&self, path: &str) {
        self.focus_via(path, None);
    }

    /// [`Self::focus`], with the box's placement in hand when the caller
    /// has it: the auto-focus pass runs on a layout whose boxes are not
    /// retained yet, so the lookup by path would miss the very box it is
    /// focusing.
    ///
    /// The keyboard moving between boxes is heard on both ends by this
    /// road too, the way the click road ([`Self::focus_element`]) has it:
    /// the box it left hears `Focused(false)` and closes what only meant
    /// something while focused, and the box that takes it hears
    /// `Focused(true)`. An editor starts its caret clock on that word —
    /// with this road silent, a file opened from the explorer stood with a
    /// still caret until the first click (2026-09-27).
    fn focus_via(&self, path: &str, placement: Option<&crate::layout::CustomPlacement>) {
        self.enter_scene();
        self.hand_keyboard(path, placement);
    }

    /// [`Self::focus_via`] for a pass that has already assembled its own
    /// input tables. The loans' road home runs at the end of a render,
    /// where re-entering the scene would lay the PREVIOUS root's tables
    /// over the ones this pass just built.
    fn hand_keyboard(&self, path: &str, placement: Option<&crate::layout::CustomPlacement>) {
        self.frame_asked.set(true);
        let moved = self.focus.borrow().as_deref() != Some(path);
        if moved {
            if let Some(history) = reconciler::editor_history(path) {
                history.separate();
            }
            self.blur();
        }
        self.caret_phase
            .set(if placement.is_some() || self.custom_at(path).is_some() {
                CaretPhase::Visible
            } else {
                CaretPhase::Held
            });
        *self.focus.borrow_mut() = Some(path.to_string());
        self.sync_field_focus();
        if reconciler::has_editor(path) {
            self.carets
                .borrow_mut()
                .entry(path.to_string())
                .or_insert(CaretState {
                    affinity: CaretAffinity::Downstream,
                    caret: usize::MAX,
                    anchor: None,
                    marked: None,
                });
        }
        if !moved {
            return;
        }
        if let Some(placement) = placement.cloned().or_else(|| self.custom_at(path)) {
            self.deliver(&placement, crate::custom::ElementEvent::Focused(true));
            self.dirty_island_of(&placement.path);
        }
    }

    /// The press that opens a selection: focuses, puts the caret under
    /// the pointer's X in the shaped line retained by the cache, using
    /// the field's effective font, and DROPS THE ANCHOR there
    /// — the sweep that follows extends from it.
    ///
    /// The count picks the unit, the way every text field does it: two
    /// clicks take the word under the pointer, three take the line. And
    /// `shift` keeps the anchor where it already was, which is the
    /// keyboard's own extend done with the mouse.
    fn select_at(&self, path: &str, x: Px, y: Px, clicks: u8, shift: bool) {
        if let Some(history) = reconciler::editor_history(path) {
            history.separate();
        }
        self.caret_phase.set(CaretPhase::Held);
        self.goal_column.set(None);
        let held = self.focus.borrow().as_deref() == Some(path);
        *self.focus.borrow_mut() = Some(path.to_string());
        self.sync_field_focus();
        let Some((text, hit, line)) = self.caret_under(path, x, y) else {
            self.carets
                .borrow_mut()
                .entry(path.to_string())
                .or_insert(CaretState {
                    affinity: CaretAffinity::Downstream,
                    caret: usize::MAX,
                    anchor: None,
                    marked: None,
                });
            return;
        };
        let caret = hit.byte;
        let previous = self.carets.borrow().get(path).copied().unwrap_or_default();
        let state = match clicks {
            // the third click takes the line under the hand — and a
            // one-line field IS the line
            3.. => CaretState {
                affinity: CaretAffinity::Upstream,
                caret: line.1,
                anchor: Some(line.0),
                marked: None,
            },
            2 => {
                let (start, end) = word_around(&text, caret);
                CaretState {
                    affinity: CaretAffinity::Upstream,
                    caret: end,
                    anchor: Some(start),
                    marked: None,
                }
            }
            // shift extends from where the selection already stood (or
            // from the caret, when there was no selection to extend)
            _ if shift && held => CaretState {
                affinity: hit.affinity,
                caret,
                anchor: Some(previous.anchor.unwrap_or(previous.caret)),
                marked: None,
            },
            // the plain press collapses and arms: anchor == caret is no
            // selection at all, and the next move gives it width
            _ => CaretState {
                affinity: hit.affinity,
                caret,
                anchor: Some(caret),
                marked: None,
            },
        };
        self.field_unit_anchor
            .set((clicks >= 2).then_some((state.anchor.unwrap_or(state.caret), state.caret)));
        self.carets.borrow_mut().insert(path.to_string(), state);
        self.reveal_caret(path);
    }

    /// A move with the button down: the caret walks to the pointer and
    /// the anchor stays put. `true` = the selection moved and the frame
    /// must repaint.
    fn sweep_to(&self, path: &str, x: Px, y: Px) -> bool {
        self.goal_column.set(None);
        let Some((text, hit, line)) = self.caret_under(path, x, y) else {
            return false;
        };
        let mut state = self.carets.borrow().get(path).copied().unwrap_or_default();
        let caret = hit.byte;
        let (anchor, caret) = if let Some((start, end)) = self.field_unit_anchor.get() {
            let target = if self.pressed_clicks.get() == 2 {
                word_around(&text, caret)
            } else {
                line
            };
            if target.0 < start {
                (end, target.0)
            } else {
                (start, target.1.max(end))
            }
        } else {
            (state.anchor.unwrap_or(state.caret), caret)
        };
        let affinity = if self.field_unit_anchor.get().is_some() {
            if caret < anchor {
                CaretAffinity::Downstream
            } else {
                CaretAffinity::Upstream
            }
        } else {
            hit.affinity
        };
        if state.caret == caret && state.anchor == Some(anchor) && state.affinity == affinity {
            return false;
        }
        state.anchor = Some(anchor);
        state.caret = caret;
        state.affinity = affinity;
        self.carets.borrow_mut().insert(path.to_string(), state);
        self.caret_phase.set(CaretPhase::Held);
        self.reveal_caret(path);
        true
    }

    /// What the pointer names inside a field: its text, the byte under
    /// the point, and the VISUAL LINE the point landed on — `None` when
    /// the path holds no editor. In a many-line field the Y picks the
    /// line and the X the byte inside it; a one-line field is one line,
    /// and the Y is nothing at all.
    ///
    /// The line comes from the pointer, never from the byte: a caret
    /// sitting exactly on a break belongs to the line it was typed on,
    /// and a third click there must still take the line under the hand.
    fn caret_under(
        &self,
        path: &str,
        x: Px,
        y: Px,
    ) -> Option<(std::sync::Arc<str>, CaretHit, (usize, usize))> {
        let mut probe = CaretState::default();
        let text = reconciler::read_editor(path, &mut probe)?;
        let placement = self.field_at(path);
        // a secret field draws bullets, and a bullet is not as wide as
        // the character it stands for: the pointer has to be resolved
        // against what the eye sees, then carried back to the string
        // the app holds. Same character, both ways.
        let secret = placement.as_ref().is_some_and(|field| field.secret);
        let shown = if secret {
            crate::text_input::masked(&text)
        } else {
            String::new()
        };
        let seen: &str = if secret { &shown } else { &text };
        let home = |index: usize| {
            if secret {
                crate::text_input::unmasked_index(&text, index)
            } else {
                index
            }
        };
        let whole = (0, text.len());
        let (caret, line) = match placement {
            Some(field) if field.multiline => {
                let lines = self.wrap(seen, (!secret).then_some(&text), &field);
                let row = ((y - field.text_origin.y) / field.line_height).floor();
                let row = (row.max(0.0) as usize).min(lines.len().saturating_sub(1));
                let (start, end) = lines[row];
                let along = self.field_line_x(&field, path, &seen[start..end], x);
                let hit = line_hit(
                    &seen[start..end],
                    along,
                    &field.font,
                    &*self.text,
                    &self.cache,
                );
                (
                    CaretHit {
                        byte: home(start + hit.byte),
                        ..hit
                    },
                    (home(start), home(end)),
                )
            }
            Some(field) => {
                let along = self.field_line_x(&field, path, seen, x);
                let hit = line_hit(seen, along, &field.font, &*self.text, &self.cache);
                (
                    CaretHit {
                        byte: home(hit.byte),
                        ..hit
                    },
                    whole,
                )
            }
            // before the first layout there is no run to measure
            // against: the caret goes to the end, as it always did
            None => (
                CaretHit {
                    byte: text.len(),
                    affinity: CaretAffinity::Upstream,
                },
                whole,
            ),
        };
        Some((text, caret, line))
    }

    /// Where one visual line of a field starts, how wide it is and which
    /// way it reads — the placement's own formulas, read back.
    fn field_line(
        &self,
        field: &crate::layout::FieldPlacement,
        path: &str,
        line: &str,
    ) -> (Px, Px, bool) {
        let anchor_rtl = field.direction.is_rtl();
        let line_rtl = crate::text_input::reads_right_to_left(line);
        let width = self
            .cache
            .get_or_measure(line, &field.font, &*self.text)
            .width;
        // a wrapped field never rolls sideways; a one-line one does
        let offset_x = if field.multiline {
            0.0
        } else {
            self.scroll_offsets
                .borrow()
                .get(path)
                .map_or(0.0, |offset| offset.x)
        };
        (
            crate::layout::field_run_x(
                field.run,
                offset_x,
                width,
                field.text_align,
                anchor_rtl,
                line_rtl,
            ),
            width,
            line_rtl,
        )
    }

    /// The pointer's distance from the visual left origin of the shaped line.
    fn field_line_x(
        &self,
        field: &crate::layout::FieldPlacement,
        path: &str,
        line: &str,
        x: Px,
    ) -> Px {
        let (line_x, _, _) = self.field_line(field, path, line);
        x - line_x
    }

    /// The geometry the last layout recorded for a field.
    fn field_at(&self, path: &str) -> Option<crate::layout::FieldPlacement> {
        self.last_fields
            .borrow()
            .iter()
            .find(|field| field.path == path)
            .cloned()
    }

    /// The field's visual lines — the SAME break the placement drew,
    /// because it is the same call against the same cache.
    fn wrap(
        &self,
        text: &str,
        shared: Option<&std::sync::Arc<str>>,
        field: &crate::layout::FieldPlacement,
    ) -> std::rc::Rc<Vec<(usize, usize)>> {
        if field.multiline {
            // the field's own lines, kept between its edits — the same
            // state the placement reads and writes; the shared text finds
            // them by pointer, never by comparing the note
            self.cache.field_lines(
                &field.path,
                text,
                shared,
                &field.font,
                field.run.size.width,
                &*self.text,
            )
        } else {
            self.cache
                .get_or_break(text, &field.font, field.run.size.width, &*self.text)
        }
    }

    /// Where a byte of a field's text stands, as a caret-wide rect in the
    /// scene: the input method places its window by it. The complete
    /// displayed line supplies the scalar position and directional affinity;
    /// masked fields map that position back to the original text.
    fn field_byte_rect(
        &self,
        field: &crate::layout::FieldPlacement,
        text: &std::sync::Arc<str>,
        byte: usize,
        affinity: CaretAffinity,
    ) -> Rect {
        let byte = crate::text_input::clamp_index(text, byte);
        // Native ranges name the real string, but their rectangles follow
        // the displayed bullets, just like pointer placement and painting.
        let masked;
        let (text, byte) = if field.secret {
            masked = std::sync::Arc::from(crate::text_input::masked(text));
            (&masked, crate::text_input::masked_index(text, byte))
        } else {
            (text, byte)
        };
        let (start, end, row) = if field.multiline {
            let lines = self.wrap(text, (!field.secret).then_some(text), field);
            let row = crate::layout::line_of(&lines, byte);
            let (start, end) = lines.get(row).copied().unwrap_or((0, text.len()));
            (start.min(byte), end.max(byte), row)
        } else {
            (0, text.len(), 0)
        };
        let line = &text[start..end];
        let head = line_caret_x(
            line,
            byte - start,
            affinity,
            &field.font,
            &*self.text,
            &self.cache,
        );
        let (line_x, _, _) = self.field_line(field, &field.path, line);
        Rect {
            origin: Point {
                x: line_x + head,
                y: field.text_origin.y + row as Px * field.line_height,
            },
            size: crate::layout::Size {
                width: 1.5,
                height: field.line_height,
            },
        }
    }

    /// The run follows the caret: the field scrolls its own text so the
    /// caret never hides behind a border. The offset is DERIVED — from
    /// the caret, the string, and the geometry of the last layout — and
    /// it lands where a scroll box keeps its own, under the field's
    /// path. The app writes nothing and reads nothing.
    ///
    /// A one-line field rolls sideways; a wrapped one has nothing to
    /// give sideways and rolls DOWN, one visual line at a time.
    fn reveal_caret(&self, path: &str) {
        // before the first layout there is no box to scroll inside
        let Some(field) = self.field_at(path) else {
            return;
        };
        let mut probe = CaretState::default();
        let Some(lent) = reconciler::read_editor(path, &mut probe) else {
            return;
        };
        let state = self.carets.borrow().get(path).copied().unwrap_or_default();
        let caret = crate::text_input::clamp_index(&lent, state.caret);
        // what scrolls is what is drawn: bullets for a secret field
        let shown = if field.secret {
            crate::text_input::masked(&lent)
        } else {
            String::new()
        };
        let (text, caret) = if field.secret {
            let caret = crate::text_input::masked_index(&lent, caret);
            (shown.as_str(), caret)
        } else {
            (&*lent, caret)
        };
        let mut offset = self
            .scroll_offsets
            .borrow()
            .get(path)
            .copied()
            .unwrap_or_default();
        // the caret leaving through one edge pulls the run back; through
        // the other it pushes — with the caret's own width of room, so
        // the bar itself is never half eaten by the border. And it never
        // rolls past the text: deleting the tail brings the run home
        // instead of leaving a gap after the last glyph
        let follow = |at: Px, extent: Px, room: Px, box_extent: Px, full: Px| {
            let mut at_offset = extent;
            if at < at_offset {
                at_offset = at;
            } else if at + room > at_offset + box_extent {
                at_offset = at + room - box_extent;
            }
            at_offset.clamp(0.0, (full - box_extent).max(0.0))
        };
        if field.multiline {
            let lines = self.wrap(text, (!field.secret).then_some(&lent), &field);
            let row = crate::layout::caret_line(&lines, caret, reconciler::field_caret_shape(path));
            offset.x = 0.0;
            offset.y = follow(
                row as Px * field.line_height,
                offset.y,
                field.line_height,
                field.run.size.height,
                lines.len() as Px * field.line_height,
            );
        } else {
            let visual = line_caret_x(
                text,
                caret,
                state.affinity,
                &field.font,
                &*self.text,
                &self.cache,
            );
            let full = self
                .cache
                .get_or_measure(text, &field.font, &*self.text)
                .width;
            let caret_x = if crate::text_input::reads_right_to_left(text) {
                full - visual
            } else {
                visual
            };
            offset.x = follow(
                caret_x,
                offset.x,
                Self::CARET_ROOM,
                field.run.size.width,
                full,
            );
        }
        self.scroll_offsets
            .borrow_mut()
            .insert(path.to_string(), offset);
    }

    /// Enter, offered to the focused field. A many-line field takes it
    /// as a break; a one-line one declines, and the stroke goes on to
    /// the app's bindings — which is why `⌘↵` still commits.
    fn insert_break(&self, path: &str) -> Edited {
        if reconciler::field_submits_on_enter(path) {
            return self.submit(path);
        }
        match self.field_at(path).is_some_and(|field| field.multiline) {
            true => self.key(EditCommand::Insert("\n".into())),
            // a one-line field has no break to take, so the bare
            // stroke is its SUBMIT — and where the app named none it
            // still declines, the way it always did
            false => self.submit(path),
        }
    }

    /// The field's own key, offered to `.on_submit`. A field that
    /// named no handler declines and the stroke walks on to the app's
    /// keys, which is what the bare Enter did before the door existed.
    fn submit(&self, path: &str) -> Edited {
        let mut state = self.carets.borrow().get(path).copied().unwrap_or_default();
        // the empty answer is the field saying the stroke is spent
        let taken = matches!(
            reconciler::run_editor(path, EditCommand::Submit, &mut state),
            Some(Some(_))
        );
        // commit-and-go (`TextField::yield_on_submit`): the keys a beat lent
        // the field go home, so the next stroke reaches the input under it
        if taken && reconciler::field_yields_on_submit(path) {
            let _ = self.give_back_keyboard();
        }
        Edited {
            applied: taken,
            output: None,
        }
    }

    /// A vertical arrow, offered to the focused field. The caret walks
    /// ONE visual line and keeps the column it started from — off the
    /// top it goes home, off the bottom to the end, the way a text view
    /// does everywhere. A one-line field declines, so a list under a
    /// search box still navigates with the arrows.
    fn walk_line(&self, path: &str, down: bool, select: bool) -> Edited {
        if let Some(history) = reconciler::editor_history(path) {
            history.separate();
        }
        let declined = Edited {
            applied: false,
            output: None,
        };
        let Some(field) = self.field_at(path).filter(|field| field.multiline) else {
            return declined;
        };
        let mut probe = CaretState::default();
        let Some(text) = reconciler::read_editor(path, &mut probe) else {
            return declined;
        };
        let lines = self.wrap(&text, Some(&text), &field);
        let mut state = self.carets.borrow().get(path).copied().unwrap_or_default();
        let caret = crate::text_input::clamp_index(&text, state.caret);
        let row = crate::layout::line_of(&lines, caret);
        // the column the walk keeps: taken from where the caret stands
        // and RETAINED, so crossing a short line does not lose it
        let column = self.goal_column.get().unwrap_or_else(|| {
            let (start, end) = lines[row];
            let line = &text[start..end];
            self.field_line(&field, path, line).0
                + line_caret_x(
                    line,
                    caret - start,
                    state.affinity,
                    &field.font,
                    &*self.text,
                    &self.cache,
                )
        });
        let target = match (down, row) {
            (true, row) => row + 1,
            (false, 0) => usize::MAX,
            (false, row) => row - 1,
        };
        let landed = match lines.get(target) {
            Some(&(start, end)) => {
                let line = &text[start..end];
                let local = column - self.field_line(&field, path, line).0;
                let hit = line_hit(line, local, &field.font, &*self.text, &self.cache);
                CaretHit {
                    byte: start + hit.byte,
                    ..hit
                }
            }
            None if down => CaretHit {
                byte: text.len(),
                affinity: CaretAffinity::Upstream,
            },
            None => CaretHit::default(),
        };
        // the same rule the arrows already follow: shift arms the anchor
        // and keeps it, a bare walk drops the selection
        if select {
            state.anchor = Some(state.anchor.unwrap_or(caret));
        } else {
            state.anchor = None;
        }
        state.caret = landed.byte;
        state.affinity = landed.affinity;
        state.marked = None;
        self.carets.borrow_mut().insert(path.to_string(), state);
        self.caret_phase.set(CaretPhase::Held);
        self.reveal_caret(path);
        self.goal_column.set(Some(column));
        Edited {
            applied: true,
            output: None,
        }
    }

    /// Publish focus transitions once, after dropping every runtime borrow.
    fn sync_field_focus(&self) {
        let next = self
            .focus
            .borrow()
            .as_deref()
            .and_then(reconciler::field_policy);
        let same = match (&*self.focused_policy.borrow(), &next) {
            (Some(old), Some(new)) => Rc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        if !same {
            let old = self.focused_policy.replace(next.clone());
            if let Some(old) = old {
                old.focus_changed(false);
            }
            if let Some(next) = next {
                next.focus_changed(true);
            }
        }
        self.tell_field_focus();
    }

    /// The app's own word for a move of the keyboard
    /// (`TextField::on_focus`): the field it left hears `false`, the one it
    /// reached `true`. Read off the focus as it stands NOW — a policy above
    /// may have moved it again — and delivered on the next turn, never
    /// inside the press or the pass that moved the keyboard: an auto-focus
    /// moves it in the middle of a layout, and the handler may move it
    /// again.
    fn tell_field_focus(&self) {
        let path = self.focus.borrow().clone();
        if self.focus_heard.borrow().0 == path {
            return;
        }
        let reached = path.as_deref().and_then(reconciler::field_focus_hook);
        let (_, left) = self.focus_heard.replace((path, reached.clone()));
        if left.is_none() && reached.is_none() {
            return;
        }
        motor::task::spawn(async move {
            if let Some(left) = left {
                left(false);
            }
            if let Some(reached) = reached {
                reached(true);
            }
        })
        .detach();
    }

    pub fn blur(&self) -> bool {
        let dropped = self.focus.borrow_mut().take();
        if let Some(history) = dropped.as_deref().and_then(reconciler::editor_history) {
            history.separate();
        }
        self.sync_field_focus();
        // the box hears the keyboard leave — a selection that only
        // means something while focused goes quiet
        if let Some(placement) = dropped.as_deref().and_then(|path| self.custom_at(path)) {
            self.deliver(&placement, crate::custom::ElementEvent::Focused(false));
            self.dirty_island_of(&placement.path);
        }
        if dropped.is_some() {
            self.frame_asked.set(true);
        }
        dropped.is_some()
    }

    /// Whether the shell's slow clock still has work: a caret, a delayed
    /// tooltip, a pending key sequence, a wheel gesture or deferred garbage.
    /// The shell also keeps that clock alive while it needs the display
    /// link or a frame awaits a beat, preserving covered-window recovery.
    pub fn slow_tick_needed(&self) -> bool {
        self.caret_blinks()
            || self.tooltip_waiting()
            || !self.pending.borrow().is_empty()
            || self.wheel_latch.borrow().is_some()
            || self.garbage_pending()
    }

    fn caret_blinks(&self) -> bool {
        self.focus.borrow().as_deref().is_some_and(|path| {
            !self
                .last_focus_order
                .borrow()
                .iter()
                .any(|stop| stop.path.as_ref() == path && stop.control.is_some())
                && (!reconciler::answers_copy(path) || self.custom_at(path).is_some())
        })
    }

    /// One slow-clock half-period. A built-in field stays solid through
    /// the first beat after input; subsequent quiet beats alternate its
    /// visibility. Custom elements retain their own blink behavior.
    /// `true` means the visible phase changed and needs a repaint.
    /// A view that holds the keyboard only to answer a copy has no caret,
    /// so it asks for no repaint: a focused table is not redrawn twice a
    /// second for nothing.
    pub fn blink(&self) -> bool {
        if !self.caret_blinks() {
            self.caret_phase.set(CaretPhase::Visible);
            return false;
        }
        let previous = self.caret_phase.get();
        let next = previous.beat();
        self.caret_phase.set(next);
        previous.visible() != next.visible()
    }

    /// The IME snapshot of the focused field — `None` without focus.
    /// Indices already in UTF-16 at the framework edge; the caret rect
    /// comes from the geometry retained from the last layout.
    pub fn ime_snapshot(&self) -> Option<ImeSnapshot> {
        let path = self.focus.borrow().clone()?;
        // the app's box answers for itself; only the caret rect
        // changes hands, from the box's coordinates into the scene's
        if let Some(placement) = self.custom_at(&path) {
            let metrics = crate::custom::Metrics::new(&*self.text, &self.cache, placement.font);
            let context = placement.element.element().ime(&metrics)?;
            return Some(ImeSnapshot {
                text: context.text.into(),
                selected: context.selected,
                marked: context.marked,
                caret_rect: Self::to_layout(&placement, context.caret_rect),
            });
        }
        let mut probe = CaretState::default();
        let text = reconciler::read_editor(&path, &mut probe)?;
        let state = self.carets.borrow().get(&path).copied().unwrap_or_default();

        let caret = crate::text_input::clamp_index(&text, state.caret);
        let (start, end) = state.selection().unwrap_or((caret, caret));
        // each span counted from where the last count stood: nothing but
        // the distance walked, never the text from its start
        let span = |start: usize, end: usize| {
            let head = self.utf16_before(&path, &text, start);
            let start = crate::text_input::clamp_to_boundary(&text, start);
            let end = crate::text_input::clamp_to_boundary(&text, end.max(start));
            (
                head,
                crate::text_input::utf16_len(&text.as_bytes()[start..end]),
            )
        };
        let selected = span(start, end);
        let marked = state.marked.map(|(start, end)| span(start, end));

        let field = self
            .last_fields
            .borrow()
            .iter()
            .find(|field| field.path == path)
            .cloned()?;
        let caret_rect = self.field_byte_rect(&field, &text, caret, state.affinity);

        Some(ImeSnapshot {
            text,
            selected,
            marked,
            caret_rect,
        })
    }

    /// A field's caret, for tests that check what the input method is told.
    #[cfg(test)]
    pub(crate) fn caret_for(&self, path: &str) -> CaretState {
        self.carets.borrow().get(path).copied().unwrap_or_default()
    }

    /// UTF-16 units before `byte` of a field's text, counted from the last
    /// count: over the same text only the distance between the two bytes,
    /// and over a text the field's own edits made from it, the same — up to
    /// the first byte those edits touched, which both texts share.
    fn utf16_before(&self, path: &str, text: &std::sync::Arc<str>, byte: usize) -> usize {
        let byte = crate::text_input::clamp_to_boundary(text, byte);
        let mut memo = self.utf16_memo.borrow_mut();
        let from = match memo.as_ref() {
            Some((kept, at, units)) if std::sync::Arc::ptr_eq(kept, text) => Some((*at, *units)),
            _ => reconciler::editor_text(path).and_then(|cell| {
                let mut cell = cell.borrow_mut();
                let lent = cell.as_mut()?;
                if !std::sync::Arc::ptr_eq(&lent.text, text) {
                    return None;
                }
                // This read installs the current version in the memo below.
                // Its predecessor is a one-use bridge, not editing history;
                // consume it even when no old memo can accelerate the count.
                let (old, shared) = lent.from.take()?;
                let (kept, at, units) = memo.as_ref()?;
                (std::sync::Arc::ptr_eq(&old, kept) && *at <= shared).then_some((*at, *units))
            }),
        };
        let bytes = text.as_bytes();
        let units = match from {
            Some((at, units)) if at <= byte => {
                units + crate::text_input::utf16_len(&bytes[at..byte])
            }
            Some((at, units)) => units - crate::text_input::utf16_len(&bytes[byte..at]),
            None => crate::text_input::utf16_len(&bytes[..byte]),
        };
        *memo = Some((text.clone(), byte, units));
        units
    }

    /// The UTF-16 index in the FOCUSED field at a layout point — `None`
    /// off the field or without focus. The input system's
    /// characterIndexForPoint (dictionary lookup by mouse) answers
    /// through this.
    pub fn ime_index_at(&self, x: Px, y: Px) -> Option<usize> {
        let path = self.focus.borrow().clone()?;
        if let Some(placement) = self.custom_at(&path) {
            if !placement.frame.contains(x, y) {
                return None;
            }
            let local = Self::local(&placement, x, y);
            let metrics = crate::custom::Metrics::new(&*self.text, &self.cache, placement.font);
            return placement.element.element().ime_index_at(local, &metrics);
        }
        let field = self
            .last_fields
            .borrow()
            .iter()
            .find(|field| field.path == path)
            .cloned()?;
        if !field.frame.contains(x, y) {
            return None;
        }
        // Use the pointer's visual row and the same aligned (or masked) run
        // as ordinary clicking, including wrapped and vertically scrolled text.
        let (text, hit, _) = self.caret_under(&path, x, y)?;
        Some(crate::text_input::byte_to_utf16(&text, hit.byte))
    }

    /// The caret-shaped rect at a UTF-16 index of the focused field, in
    /// LAYOUT coordinates — the real answer for a ranged
    /// firstRectForCharacterRange (the candidate window placed at the
    /// COMPOSITION's start, not always at the caret).
    pub fn ime_rect_for(&self, utf16: usize) -> Option<Rect> {
        let path = self.focus.borrow().clone()?;
        if let Some(placement) = self.custom_at(&path) {
            let metrics = crate::custom::Metrics::new(&*self.text, &self.cache, placement.font);
            let rect = placement.element.element().ime_rect_for(utf16, &metrics)?;
            return Some(Self::to_layout(&placement, rect));
        }
        let field = self
            .last_fields
            .borrow()
            .iter()
            .find(|field| field.path == path)
            .cloned()?;
        let mut probe = CaretState::default();
        let text = reconciler::read_editor(&path, &mut probe)?;
        let byte = crate::text_input::utf16_to_byte(&text, utf16);
        let affinity = self
            .carets
            .borrow()
            .get(&path)
            .filter(|state| state.caret == byte)
            .map_or(CaretAffinity::Downstream, |state| state.affinity);
        Some(self.field_byte_rect(&field, &text, byte, affinity))
    }

    /// Dom mode's sync door: the BROWSER's input owns the editing there,
    /// and this mirrors its value back into the binding. Focus follows
    /// the input; a changed value replaces the whole content in one
    /// binding write; `caret_utf16` is the input's `selectionStart`
    /// (UTF-16 units, the browser's vocabulary). Never called during a
    /// live composition — the glue guards that boundary.
    pub fn sync_field(&self, path: &str, content: &str, caret_utf16: usize) -> bool {
        if !reconciler::has_editor(path) {
            return false;
        }
        if self.focus.borrow().as_deref() != Some(path) {
            self.focus(path);
        }
        let mut state = self.carets.borrow().get(path).copied().unwrap_or_default();
        let current = reconciler::read_editor(path, &mut state).unwrap_or_default();
        if &*current != content {
            let _ = reconciler::run_editor(path, EditCommand::SelectAll, &mut state);
            let _ =
                reconciler::run_editor(path, EditCommand::Insert(content.to_string()), &mut state);
        }
        state.caret = crate::text_input::utf16_to_byte(content, caret_utf16);
        state.affinity = CaretAffinity::Downstream;
        state.anchor = None;
        state.marked = None;
        self.carets.borrow_mut().insert(path.to_string(), state);
        // the caret moved with no state write of its own
        self.frame_asked.set(true);
        true
    }

    /// Applies an edit command to the focused field. The binding write
    /// already dirtied whoever reads; typing returns the caret to solid.
    pub fn key(&self, command: EditCommand) -> Edited {
        self.enter_scene();
        // text arriving is a key pressed: a modifier held around it is no tap
        self.modifier_tap.set(None);
        let Some(path) = self.focus.borrow().clone() else {
            return Edited {
                applied: false,
                output: None,
            };
        };
        // a secret field is refused the two commands that would carry
        // what it holds out of it. A cut is refused WHOLE — it does not
        // take a copy and it does not delete, because half a cut is
        // worse than none. A paste is untouched: the secret is what
        // leaves the box, never what enters it.
        if matches!(command, EditCommand::Copy | EditCommand::Cut)
            && self.field_at(&path).is_some_and(|field| field.secret)
        {
            return Edited {
                applied: false,
                output: None,
            };
        }
        // a read-only view that answers a copy (`.on_copy`) holds the
        // keyboard with no caret, and Copy is the one command it takes:
        // the rest fall through to nobody, a Cut included
        if matches!(command, EditCommand::Copy)
            && let Some(answer) = reconciler::run_copy(&path)
        {
            return Edited {
                applied: answer.is_some(),
                output: answer,
            };
        }
        // the same three, handed to the app's navigation while it asks:
        // a completion open over a composer walks and accepts with them
        if matches!(
            command,
            EditCommand::Newline | EditCommand::Up(false) | EditCommand::Down(false)
        ) && reconciler::field_intercepts_nav(&path)
        {
            return Edited {
                applied: false,
                output: None,
            };
        }
        // three commands a headless model cannot answer: they need the
        // wrap, and the wrap is geometry. A field that declines lets
        // the stroke through to the app, which is the whole point of
        // Enter and of the vertical arrows
        match command {
            EditCommand::Newline => return self.insert_break(&path),
            EditCommand::Submit => return self.submit(&path),
            EditCommand::Up(select) => return self.walk_line(&path, false, select),
            EditCommand::Down(select) => return self.walk_line(&path, true, select),
            // any other command is a fresh start for the walk's column
            _ => self.goal_column.set(None),
        }
        // the app's box speaks its own vocabulary: what the shell means
        // by "insert this text" or "this is the marked text" arrives as
        // an event, and the box owns the rest (a document's caret is
        // not a field's)
        if let Some(placement) = self.custom_at(&path) {
            let event = match command {
                EditCommand::Insert(text) => crate::custom::ElementEvent::Text(text),
                EditCommand::SetMarked { text, caret_utf16 } => {
                    crate::custom::ElementEvent::Marked { text, caret_utf16 }
                }
                EditCommand::Unmark => crate::custom::ElementEvent::Unmark,
                EditCommand::Copy => crate::custom::ElementEvent::Copy,
                EditCommand::Cut => crate::custom::ElementEvent::Cut,
                // everything else is a stroke, and a stroke has one
                // door: the gate offered it before the keymap
                other => {
                    let _ = other;
                    return Edited {
                        applied: false,
                        output: None,
                    };
                }
            };
            let response = self.deliver(&placement, event);
            if response.handled {
                self.caret_phase.set(CaretPhase::Visible);
                self.dirty_island_of(&placement.path);
            }
            return Edited {
                applied: response.handled,
                output: response.text,
            };
        }
        let mut state = self.carets.borrow().get(&path).copied().unwrap_or_default();
        // outside the map borrow: the editor writes to the binding and
        // can re-enter the runtime
        let observational = matches!(command, EditCommand::Read | EditCommand::Copy);
        match reconciler::run_editor(&path, command, &mut state) {
            Some(output) => {
                self.carets.borrow_mut().insert(path.clone(), state);
                if !observational {
                    self.caret_phase.set(CaretPhase::Held);
                }
                self.reveal_caret(&path);
                Edited {
                    applied: true,
                    output,
                }
            }
            None => Edited {
                applied: false,
                output: None,
            },
        }
    }

    /// The shell's door for a paste — ⌘V, Ctrl+V — into whoever holds the
    /// keyboard: a picture first, for the input that takes one, then the
    /// clipboard's text, the way a paste always went.
    ///
    /// The picture is read only for a box (it hears
    /// [`ElementEvent::PasteImage`] and may decline it) or a field that
    /// opened [`crate::views::TextField::on_paste_image`]; everyone else
    /// never pays for reading an image. `true` = the paste landed.
    ///
    /// [`ElementEvent::PasteImage`]: crate::custom::ElementEvent::PasteImage
    pub fn paste(&self) -> bool {
        self.enter_scene();
        let Some(path) = self.focus.borrow().clone() else {
            return false;
        };
        if let Some(history) = reconciler::editor_history(&path) {
            history.separate();
        }
        if let Some(placement) = self.custom_at(&path) {
            if let Some(image) = crate::clipboard::read_image() {
                let response =
                    self.deliver(&placement, crate::custom::ElementEvent::PasteImage(image));
                if response.handled {
                    self.caret_phase.set(CaretPhase::Visible);
                    self.dirty_island_of(&placement.path);
                    return true;
                }
            }
        } else if let Some(take) = reconciler::field_paste_image(&path)
            && let Some(image) = crate::clipboard::read_image()
        {
            take(image);
            self.frame_asked.set(true);
            return true;
        }
        crate::clipboard::read().is_some_and(|text| self.paste_text(text))
    }

    /// Commit text captured by a shell as one paste, without reading a clipboard.
    ///
    /// The shell offers the originating shortcut to `key_stroke` first. Paste
    /// boundaries keep this complete commit separate from surrounding typing
    /// and other pastes in the focused field's existing history.
    pub fn paste_text(&self, text: String) -> bool {
        self.enter_scene();
        let Some(path) = self.focus.borrow().clone() else {
            return false;
        };
        let history = reconciler::editor_history(&path);
        if let Some(history) = &history {
            history.separate();
        }
        let applied = self.key(EditCommand::Insert(text)).applied;
        if let Some(history) = history {
            history.separate();
        }
        applied
    }

    /// A full frame for the shell: settle, layout at the viewport,
    /// raster at the scale — the hits stay retained for the events. If
    /// content moved under a still pointer (an action inserted/removed),
    /// hover re-resolves against the new hits and runs ONE extra pass —
    /// interaction always resolved BEFORE the pass that paints it.
    #[cfg(feature = "canvas")]
    pub fn frame(
        &self,
        root: &impl View,
        size: crate::layout::Size,
        scale: usize,
        background: crate::layout::Color,
    ) -> crate::raster::Bitmap {
        let display = self.display_frame(root, size);
        crate::raster::rasterize_with(
            &display,
            (size.width.round() as usize) * scale,
            (size.height.round() as usize) * scale,
            scale,
            background,
            &*self.text,
            &*self.images,
        )
    }

    /// The frame up to the display list — settle, layout, and the
    /// bounded hover re-resolve (content may have moved under an idle
    /// pointer). The incremental-repaint path: the shell hands this to
    /// its retained [`Surface`] and blits only the damage.
    ///
    /// [`Surface`]: crate::raster::Surface
    pub fn display_frame<R: View>(
        &self,
        root: &R,
        size: crate::layout::Size,
    ) -> crate::layout::DisplayList {
        // the size is known before the settle: the settle's own pass reads
        // it, and a reader runs once for a resize and never with a stale one
        self.note_viewport(crate::layout::Proposal::exact(size));
        // a binding a write reached reads again when the layout meets it
        // a bound text that read a new value is sized anew above it: the
        // boundaries over it kept a measure by the old one
        for key in crate::bind::settle_dirty() {
            reconciler::clear_measures_above(&key);
        }
        self.settle(root);
        let mut result = self.layout(root, crate::layout::Proposal::exact(size));
        if let Some(again) = self.reread_hover(root, size, &result) {
            result = again;
        }
        // every box painted with the values as they stand: what a write
        // reached since the last frame is shown
        let _ = motor::identity::take_dirty_paints();
        result.display
    }

    /// The pointer re-read of a frame, and the second layout when the
    /// re-read asks for one.
    ///
    /// Content can move under a still pointer, so a frame reads the
    /// pointer again after its layout: the hovered target, the
    /// `.on_hover` arrivals, the cursor, the tooltip and the app's box all
    /// stay honest. A SECOND layout is for a new picture only. A hover
    /// that moved between two targets that paint no pointer state changed
    /// nothing a layout draws — and while a page scrolls under a pointer
    /// at rest, that is nearly every frame.
    fn reread_hover(
        &self,
        root: &impl View,
        size: crate::layout::Size,
        first: &crate::layout::LayoutResult,
    ) -> Option<crate::layout::LayoutResult> {
        crate::stats::time(crate::stats::Stage::Hover, || {
            let point = self.hover_reread()?;
            let before = self.interaction.borrow().hovered.clone();
            self.hover_move_had_more.set(true);
            let modifiers = self.pointer_modifiers.get();
            // `pointer_moved`, with the two halves of its answer apart
            self.enter_scene();
            let (repaint, told) =
                self.watching_hover(|| self.pointer_moved_road(point.x, point.y, modifiers));
            if !repaint && !told {
                return None;
            }
            // a box that used the move, a tooltip that moved, an
            // `.on_hover` that fired, a road that never reached the hover
            // at all (a drag, a menu): all of those are the old answer
            let only_the_target_changed = !told && !self.hover_move_had_more.get();
            let after = self.interaction.borrow().hovered.clone();
            if only_the_target_changed
                && !self.hover_paints(before.as_deref())
                && !self.hover_paints(after.as_deref())
            {
                if crate::paranoid::on(crate::paranoid::HOVER) {
                    let again = self.layout(root, crate::layout::Proposal::exact(size));
                    assert!(
                        again.display.as_slice() == first.display.as_slice(),
                        "a hover that no box paints changed the picture: {before:?} -> {after:?}"
                    );
                }
                return None;
            }
            crate::stats::note_hover_relayout();
            let again = self.layout(root, crate::layout::Proposal::exact(size));
            Some(again)
        })
    }

    /// Would a hover on this target change the picture the last layout
    /// drew? It does when a box under the target paints a pointer state,
    /// or when the target sits in a hover group whose descendants do.
    fn hover_paints(&self, target: Option<&str>) -> bool {
        let Some(target) = target else { return false };
        let hits = self.last_hits.borrow();
        let sensitive = self.last_hover_sensitive.borrow();
        if sensitive
            .iter()
            .any(|index| hits.get(*index).is_some_and(|(path, _)| path == target))
        {
            return true;
        }
        self.last_sensitive_groups.borrow().iter().any(|group| {
            target == group
                || target
                    .strip_prefix(group.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    /// The point a frame re-reads to keep hover honest — `None` when the
    /// hand on the machine is a finger.
    ///
    /// A frame re-reads the pointer because content can move under a STILL
    /// MOUSE: an action inserted a row, and the thing under the cursor is
    /// no longer the thing that is lit. A finger has no part in that. It
    /// does not hover (this framework's first rule about touch), and it is
    /// never still while it matters — every point it visits arrives as its
    /// own gesture.
    ///
    /// Entering the pointer's door here on a touch surface is not merely
    /// pointless, it is a LIE: `note_pointer_source` reads a pointer door
    /// entered outside a touch spend as a mouse arriving, so the frame that
    /// followed a finger's press would announce a mouse. Everything a box
    /// paints for the hand then changes under a gesture that is still
    /// running — the selection pins, the action bar — and a view that
    /// reshapes on the modality moves the box the press GRABBED to another
    /// path, which ends the drag mid-air (the phone's selection pins,
    /// owner-reported 2026-09-12).
    fn hover_reread(&self) -> Option<Point> {
        self.interaction
            .borrow()
            .pointer
            .filter(|_| !self.touch_modality.get())
    }

    /// Advances the retained animations by `dt` seconds and says what
    /// moved: `scene` asks for a layout frame, `islands` only repaints
    /// the looping boxes. With nothing animating the call is free — the
    /// shell pauses its frame driver while both stay false.
    pub fn tick(&self, dt: f64) -> crate::anim::Ticked {
        self.tick_clocked(dt, dt)
    }

    /// [`Runtime::tick`], with the seconds the beat really took on the
    /// wall. `dt` is the step every animation takes — the shell clamps it,
    /// so a stalled display never throws a spring across the screen — and
    /// `elapsed` is the time since the last beat by the wall clock,
    /// unclamped. The clocks that measure the HAND read the second: a
    /// hold becomes a long press after half a second of finger, however
    /// slowly the scene draws, and a pan's speed is its real speed.
    ///
    /// The first beat after a finger lands counts at most one step of
    /// its gap: the beat before it may be from before the finger, and a
    /// driver that slept through a quiet scene must not hand a fresh
    /// touch the whole nap as holding.
    pub fn tick_clocked(&self, dt: f64, elapsed: f64) -> crate::anim::Ticked {
        // the engine's clock moves with the frames: a sleeping task
        // wakes here, and its waker asks the shell for a settled turn
        // (this path only repaints, and a task needs the bodies)
        if self.task_driver.borrow().is_some() {
            // the wall is the task clock: a beat brings it up to now
            self.advance_tasks_to_now();
        } else {
            motor::task::advance(dt);
        }
        let (moved, offsets) = self.animator.borrow_mut().tick(dt);
        // scroll flights write their in-flight value back into the
        // offsets the place consumes; a settled flight delivered its
        // final (snapped) value and already left the animator
        for (path, (x, y)) in offsets {
            self.scroll_offsets
                .borrow_mut()
                .insert(path.as_ref().to_string(), Point { x, y });
        }
        // the finger's clock: a hold ages into a menu or a press by the
        // hand's own time, a fling slides the content one more step
        let hand = if self.touch_fresh.replace(false) {
            elapsed.min(dt)
        } else {
            elapsed
        };
        let gestures = self.touch.borrow_mut().tick_timed(dt, hand.max(0.0), self);
        let mut moved = moved;
        if moved.islands
            && self
                .last_customs
                .borrow()
                .iter()
                .any(|custom| custom.live.is_some() && !custom.is_island())
        {
            moved.scene = true;
        }
        if !gestures.is_empty() {
            let (repaint, input) = self.perform_touch(gestures);
            moved.scene |= repaint;
            moved.input |= input;
        }
        moved
    }

    /// Why the scene needs a frame, reason by reason — the question a
    /// shell asks after a turn of tasks (a wake from a worker, a timer
    /// that fell due). Most wakes change nothing: a poll that found no
    /// news, a sleeper that went back to sleep. A shell that draws for
    /// each of them computes whole frames that show what is already on
    /// screen, and with a few pollers mounted that is most of a core,
    /// at rest.
    ///
    /// Every reason is something the engine can see. What it cannot see
    /// is data outside the read-tracking — a shared cell a task changed
    /// and an app box's `paint` reads. For that, the task says so:
    /// [`crate::request_frame`].
    ///
    /// The tick road is not asked here. Springs, loops and flings answer
    /// through [`Runtime::tick`] and [`Runtime::frame_pace`].
    pub fn frame_need(&self) -> FrameNeed {
        FrameNeed {
            asked: self.frame_asked.get() || FRAME_REQUESTED.with(Cell::get),
            dirty: self.has_pending_dirty(),
            wrote: motor::identity::scene_epoch() != self.settled_epoch.get(),
            paints: motor::identity::has_dirty_paints(),
            theme: crate::theme::version() != self.theme_version.get(),
            code: code_version() != self.code_version.get(),
            overrides: crate::provenance::overrides_version() != self.overrides_version.get(),
            environment: self.env_moved.get(),
            insets: self.last_insets.get() != self.frame_insets(),
            webview: reconciler::has_webview_commands(),
            bindings: crate::bind::has_dirty(),
        }
    }

    /// Does the scene need a frame? [`Runtime::frame_need`], folded.
    pub fn needs_frame(&self) -> bool {
        self.frame_need().any()
    }

    /// Asks for a frame by hand — the door for a change the engine
    /// cannot see. The next settle lowers the flag.
    pub fn request_frame(&self) {
        self.frame_asked.set(true);
    }

    /// Does any animation still want a next frame? The shell syncs its
    /// frame driver (display link, rAF) with this after every present.
    pub fn wants_frame(&self) -> bool {
        // a sleeping task needs the clock to keep moving, and the
        // clock is the frame tick — the shell's driver stays awake; so
        // does a finger whose meaning the clock decides, and a fling
        self.animator.borrow().wants_frame()
            || crate::vsync::requested()
            || (self.task_driver.borrow().is_none() && motor::task::has_timers())
            || self.touch.borrow().alive()
    }

    /// The frame rate the moment deserves. A shell with a slow timer
    /// serves a loop-only scene with one frame per step instead of a
    /// display-rate driver — the difference between a decoration and a
    /// busy app. A sleeping task is a step like any other: its waker
    /// rides the frame clock, so the driver beats at the sleeper's own
    /// deadline and a poll every 33 ms costs its own 30 frames instead
    /// of the display's 120. A sleeper nearer than one display frame
    /// keeps the link, which is the one thing the link does better —
    /// and so does a finger on the glass, whose meaning the clock is
    /// what decides.
    pub fn frame_pace(&self) -> crate::anim::FramePace {
        use crate::anim::FramePace;

        /// One frame of a 60 Hz screen: the floor under a timer's beat.
        /// A task that waits less than this asks for nothing the
        /// display link does not already give it.
        const DISPLAY_STEP: f64 = 1.0 / 60.0;

        let pace = self.animator.borrow().pace();
        // A live finger keeps the link whatever else is true: the clock
        // is what decides what the touch MEANS — a fling from a hold —
        // and a beat of its own would decide it late.
        // so does an app waiting for the next refresh (`vsync::request`)
        if pace == FramePace::Display || self.touch.borrow().alive() || crate::vsync::requested() {
            return FramePace::Display;
        }
        // a shell with an alarm of its own for the sleepers asks the
        // display for nothing on their account
        if self.task_driver.borrow().is_some() {
            return pace;
        }
        let Some(left) = motor::task::next_timer_in() else {
            return pace;
        };
        if left < DISPLAY_STEP {
            return FramePace::Display;
        }
        // two clocks, and the shortest step is the one both are served
        // by: a loop that draws every 250 ms and a task that wakes in
        // 33 ms need 33 ms
        FramePace::Slow(match pace {
            FramePace::Slow(step) => step.min(left),
            FramePace::Display | FramePace::Idle => left,
        })
    }

    /// The shell takes the task clock: from here on the clock follows
    /// the WALL, brought up to now at every turn the shell makes
    /// ([`Runtime::advance_tasks_to_now`]) and at every beat, and a
    /// sleeper's deadline is the shell's own alarm
    /// ([`Runtime::next_task_wake`]) — never a reason to run the display
    /// link, which used to beat at full rate for a poller thirty
    /// milliseconds away, and to wake every other sleeper with it.
    /// All wall-driven scenes on the thread share one executor clock.
    /// Registering another scene synchronizes it without resetting sleepers.
    pub fn drive_tasks_by_wall(&self) {
        self.drive_tasks_at(std::time::Instant::now());
    }

    fn drive_tasks_at(&self, now: std::time::Instant) {
        if self.task_driver.borrow().is_some() {
            self.advance_tasks_at(now);
        } else {
            self.task_driver
                .replace(Some(motor::task::WallClock::new(now)));
        }
    }

    /// Brings the task clock up to the wall: every sleeper whose deadline
    /// passed wakes. `true` when one did — the turn should poll. A shell
    /// that does not drive the clock ([`Runtime::drive_tasks_by_wall`])
    /// gets `false` and nothing moves; its beats move the clock.
    pub fn advance_tasks_to_now(&self) -> bool {
        self.advance_tasks_at(std::time::Instant::now())
    }

    fn advance_tasks_at(&self, now: std::time::Instant) -> bool {
        self.task_driver
            .borrow()
            .as_ref()
            .is_some_and(|clock| clock.advance_to(now))
    }

    /// Seconds until the nearest sleeper's deadline, by the task clock —
    /// what the shell aims its alarm at after each turn. `None` when no
    /// task sleeps. Ask it after [`Runtime::advance_tasks_to_now`], so the
    /// answer is by the wall.
    pub fn next_task_wake(&self) -> Option<f64> {
        motor::task::next_timer_in()
    }

    /// Freezes (or resumes) the loop clocks — the shell calls it when
    /// the window leaves or reaches the front. A decoration animates
    /// for eyes that are on it; springs keep flying either way.
    pub fn set_loops_paused(&self, paused: bool) {
        self.animator.borrow_mut().set_loops_paused(paused);
    }

    /// Accessibility: on, every animation completes instantly. The
    /// shell mirrors the system setting; an app may also set it.
    pub fn set_reduce_motion(&self, on: bool) {
        self.animator.borrow_mut().set_reduce_motion(on);
    }

    /// The two halves of motion, set apart. A shell that delegates its
    /// SPRINGS to the platform — the browser, where an animation spec
    /// lowers to a CSS transition — silences ours and keeps the loop
    /// clocks, which nothing else drives. `set_reduce_motion` is still
    /// the coarse accessibility switch, and it silences both.
    pub fn set_motion(&self, springs_reduced: bool, loops_reduced: bool) {
        self.animator
            .borrow_mut()
            .set_motion(springs_reduced, loops_reduced);
    }

    /// The frame a TICK drives: layout only — no settle, no effect
    /// pump. A tick moves animated values, never state, so the pass
    /// runs zero bodies on a stable tree; settle and effects stay on
    /// the real-event path (the documented contract). Hover still
    /// re-resolves: content slides under a still pointer while
    /// something animates.
    pub fn animation_frame<R: View>(
        &self,
        root: &R,
        size: crate::layout::Size,
    ) -> crate::layout::DisplayList {
        // a tick reads a binding a write reached, like any frame
        // a bound text that read a new value is sized anew above it: the
        // boundaries over it kept a measure by the old one
        for key in crate::bind::settle_dirty() {
            reconciler::clear_measures_above(&key);
        }
        let mut result = self.layout(root, crate::layout::Proposal::exact(size));
        if let Some(again) = self.reread_hover(root, size, &result) {
            result = again;
        }
        let _ = motor::identity::take_dirty_paints();
        result.display
    }

    /// The frame in DOM mode: settle, then the same convergence loop
    /// as [`Runtime::layout`] — with the capture riding EVERY round,
    /// so the settled round's scene is the one lowered and no second
    /// walk ever runs. The result is the patch list that brings the
    /// element tree up to date — empty when nothing observable
    /// changed (a caret blink).
    ///
    /// Two idle costs of the pixel path stay out on purpose: the
    /// engine never ticks springs here (animation specs lower into
    /// the patches as CSS transitions and the browser animates), and
    /// hover never re-resolves (the glue sends no pointer moves —
    /// `:hover` belongs to the browser, and the scene is pointer-
    /// invariant by construction).
    pub fn dom_frame<R: View>(
        &self,
        root: &R,
        size: crate::layout::Size,
    ) -> Vec<crate::dom::DomPatch> {
        // the bodies this frame runs are lowered to elements: the names
        // and voices their views carry stay in the tree for the flow
        let _speaking = crate::dom::SpeakScope::enter();
        self.note_viewport(crate::layout::Proposal::exact(size));
        // the bindings a write reached go stale before anything reads
        // them: a walk that meets one reads it again, and the ones no
        // walk meets are patched by key once the diff is done
        let dirty_bindings = crate::bind::settle_dirty();
        for key in &dirty_bindings {
            reconciler::clear_measures_above(key);
        }
        self.settle(root);
        // everything that ran while settling — the reuse decision's
        // whole evidence (a theme change already cleared retention,
        // which re-runs every body and empties no promise wrongly)
        let mut changed = reconciler::take_frame_runs();
        // what the last frame let go leaves the group records and the
        // bindings at the idle — now, when no idle came between: the
        // walk reads the one table and this frame the other
        self.dom.borrow_mut().unpick_buried();
        // the retained groups stay where they are: the walk reads them
        // through this borrow, which ends before the diff takes the
        // lowering for itself
        let dom = self.dom.borrow();
        // a binding that reads inside an island has no element to
        // patch: its subtree is lowered again, so the island's pixels
        // follow the reading — the scope counts as a run under its row
        for key in &dirty_bindings {
            if !dom.has_binding(key)
                && let Some((scope, _)) = key.rsplit_once('/')
            {
                changed.push(Rc::from(scope));
            }
        }
        let retained_groups = dom.group_paths();
        // the tree, stable-root shortcut included — the flow twin of
        // the pixel path's pass assembly
        // a drag crossing targets runs no body at all, so the ring is
        // news the reuse shortcut can only hear from the interaction
        let rings = self.drop_rings();
        let rings_held = *self.last_drop_rings.borrow() == rings;
        *self.last_drop_rings.borrow_mut() = rings.clone();
        let stable_root = rings_held
            .then(|| self.stable_boundary(std::any::TypeId::of::<R>()))
            .flatten();
        let tree = match stable_root {
            Some(path) => {
                reconciler::note_stable_frame();
                {
                    let slot = reconciler::slot_of(&path);
                    crate::layout::LayoutNode::BoundaryRef {
                        path: Rc::from(path.as_str()),
                        slot,
                        hints: Default::default(),
                    }
                }
            }
            None => {
                let mut nodes = self.frame_pass(root);
                let mut roots = nodes.take_layout();
                if roots.len() == 1 {
                    roots.remove(0)
                } else {
                    crate::layout::LayoutNode::Stack {
                        axis: crate::layout::Axis::Vertical,
                        spacing: 0.0,
                        align: crate::layout::CrossAlign::Start,
                        children: roots,
                        hints: Default::default(),
                        action: None,
                    }
                }
            }
        };
        // the island door: only an island's own subtree may measure
        // and place, locally — the flow walk itself never does
        let interaction = self.interaction.borrow().clone();
        let focus = self.focus.borrow().clone();
        let carets = self.carets.borrow();
        let stamp = crate::layout::FrameStamp {
            interaction: &interaction,
            focus: focus.as_deref(),
            carets: &carets,
            caret_visible: self.caret_phase.get().visible(),
            focus_visible: self.focus_visible.get(),
        };
        self.cache.begin_frame();
        self.last_proposal
            .set(Some(crate::layout::Proposal::exact(size)));
        let offsets = self.scroll_offsets.borrow();
        let dialogs = self.dialog_frames.borrow();
        let env = LayoutEnv {
            text: &*self.text,
            images: &*self.images,
            cache: &self.cache,
            scroll_offsets: &offsets,
            font: FontSpec::DEFAULT,
            line_height: None,
            text_align: None,
            direction: self.layout_direction(),
            flips: false,
            stamp,
            animator: Some(&self.animator),
            live: None,
            scale: self.device_scale.get(),
            touch: self.touch_modality.get(),
            accessibility: self.accessibility.borrow().enabled,
            anim: None,
            overlay_bounds: self.overlay_bounds.get(),
            dialog_frames: Some(&dialogs),
        };
        let no_promises = motor::hash::FxHashMap::default();
        let boxes = self.island_boxes.borrow();
        let flow = crate::dom_flow::FlowEnv {
            scroll_offsets: &offsets,
            direction: self.layout_direction(),
            size: (size.width, size.height),
            layout: Some(env),
            changed: &changed,
            retained_groups: match rings_held {
                true => retained_groups,
                // the ring moved: no boundary may promise this frame,
                // or the walk never reaches the target that wears it
                false => &no_promises,
            },
            island_boxes: &boxes,
            drop_rings: &rings,
        };
        let output = crate::stats::time(crate::stats::Stage::Capture, || {
            crate::dom_flow::lower(&tree, &flow)
        });
        drop(boxes);
        drop(dom);
        self.dialog_geometry.sync(
            output
                .dialogs
                .iter()
                .map(|(path, controller)| (path.as_str(), controller)),
        );
        self.seed_island_boxes(&output.scene, &output.islands_walked);
        *self.dom_customs.borrow_mut() = output.customs.clone();
        drop(offsets);
        drop(carets);
        // a field that asks for the keyboard takes it by the one rule
        let mut summoned = None;
        for (path, ask) in &output.fields {
            if self.claim_auto_focus(path, *ask) {
                summoned = Some((
                    path.clone(),
                    matches!(ask, crate::layout::AutoFocus::Selecting(_)),
                ));
                break;
            }
        }
        self.note_island_hits(&output.islands_walked, output.hits);
        let mut dom = self.dom.borrow_mut();
        dom.note_groups(output.groups);
        let mut patches = dom.lower(output.scene, &output.display);
        if !dirty_bindings.is_empty() {
            patches.extend(dom.refresh_bindings(&dirty_bindings));
        }
        // the browser owns every `<input>` here, so the keyboard the
        // engine just gave a field is the browser's focus to move: said
        // after the scene's own patches, when the element stands
        if let Some((path, select)) = summoned
            && let Some(id) = dom.field_id(&path)
        {
            patches.push(crate::dom::DomPatch::Focus { id, select });
        }
        // the mount's language and direction, after everything else: the
        // first frame always says them, a still frame never
        let locale = self.locale();
        if let Some(patch) = dom.note_language(locale.identifier(), self.layout_direction()) {
            patches.push(patch);
        }
        patches
    }

    /// Hydration's engine half: run the same frame the build ran and
    /// ADOPT its scene as the retained truth — the browser already
    /// holds these elements, ids assigned by the same pre-order. The
    /// next [`Runtime::dom_frame`] diffs against a page that is
    /// already true and says nothing.
    pub fn dom_adopt<R: View>(&self, root: &R, size: crate::layout::Size) {
        // the build's frame knew its window: a body that bends with the
        // width must see the same one here, or it adopts another scene
        self.note_viewport(crate::layout::Proposal::exact(size));
        self.settle(root);
        let _ = reconciler::take_frame_runs();
        self.dom.borrow_mut().unpick_buried();
        let dom = self.dom.borrow();
        let retained_groups = dom.group_paths();
        // a drag crossing targets runs no body at all, so the ring is
        // news the reuse shortcut can only hear from the interaction
        let rings = self.drop_rings();
        let rings_held = *self.last_drop_rings.borrow() == rings;
        *self.last_drop_rings.borrow_mut() = rings.clone();
        let stable_root = rings_held
            .then(|| self.stable_boundary(std::any::TypeId::of::<R>()))
            .flatten();
        let tree = match stable_root {
            Some(path) => {
                reconciler::note_stable_frame();
                {
                    let slot = reconciler::slot_of(&path);
                    crate::layout::LayoutNode::BoundaryRef {
                        path: Rc::from(path.as_str()),
                        slot,
                        hints: Default::default(),
                    }
                }
            }
            None => {
                let mut nodes = self.frame_pass(root);
                let mut roots = nodes.take_layout();
                if roots.len() == 1 {
                    roots.remove(0)
                } else {
                    crate::layout::LayoutNode::Stack {
                        axis: crate::layout::Axis::Vertical,
                        spacing: 0.0,
                        align: crate::layout::CrossAlign::Start,
                        children: roots,
                        hints: Default::default(),
                        action: None,
                    }
                }
            }
        };
        let interaction = self.interaction.borrow().clone();
        let focus = self.focus.borrow().clone();
        let carets = self.carets.borrow();
        let stamp = crate::layout::FrameStamp {
            interaction: &interaction,
            focus: focus.as_deref(),
            carets: &carets,
            caret_visible: self.caret_phase.get().visible(),
            focus_visible: self.focus_visible.get(),
        };
        self.cache.begin_frame();
        self.last_proposal
            .set(Some(crate::layout::Proposal::exact(size)));
        let offsets = self.scroll_offsets.borrow();
        let dialogs = self.dialog_frames.borrow();
        let env = LayoutEnv {
            text: &*self.text,
            images: &*self.images,
            cache: &self.cache,
            scroll_offsets: &offsets,
            font: FontSpec::DEFAULT,
            line_height: None,
            text_align: None,
            direction: self.layout_direction(),
            flips: false,
            stamp,
            animator: Some(&self.animator),
            live: None,
            scale: self.device_scale.get(),
            touch: self.touch_modality.get(),
            accessibility: self.accessibility.borrow().enabled,
            anim: None,
            overlay_bounds: self.overlay_bounds.get(),
            dialog_frames: Some(&dialogs),
        };
        let changed: Vec<Rc<str>> = Vec::new();
        let no_promises = motor::hash::FxHashMap::default();
        let boxes = self.island_boxes.borrow();
        let flow = crate::dom_flow::FlowEnv {
            scroll_offsets: &offsets,
            direction: self.layout_direction(),
            size: (size.width, size.height),
            layout: Some(env),
            changed: &changed,
            retained_groups: match rings_held {
                true => retained_groups,
                // the ring moved: no boundary may promise this frame,
                // or the walk never reaches the target that wears it
                false => &no_promises,
            },
            island_boxes: &boxes,
            drop_rings: &rings,
        };
        let output = crate::dom_flow::lower(&tree, &flow);
        drop(boxes);
        drop(dom);
        self.seed_island_boxes(&output.scene, &output.islands_walked);
        *self.dom_customs.borrow_mut() = output.customs.clone();
        drop(offsets);
        drop(carets);
        let mut dom = self.dom.borrow_mut();
        self.note_island_hits(&output.islands_walked, output.hits);
        dom.note_groups(output.groups);
        dom.adopt(output.scene, &output.display);
        // the served mount already wears its language: noted, not sent,
        // so the first frame says nothing about it either
        let locale = self.locale();
        let _ = dom.note_language(locale.identifier(), self.layout_direction());
    }

    /// Dom mode: Enter in the `<input>` the engine knows by `path` — the
    /// chord, in a field of many lines, where the bare key is a break.
    /// The browser owns the box and its keys, so the one stroke that is
    /// the field's own word to the app crosses by name: the field takes
    /// the keyboard if it did not hold it, and its `.on_submit` runs.
    /// `false` for a field that named no handler — the key stays the
    /// browser's.
    pub fn dom_submit(&self, path: &str) -> bool {
        if !reconciler::has_editor(path) {
            return false;
        }
        if self.focus.borrow().as_deref() != Some(path) {
            self.focus(path);
        }
        self.submit(path).applied
    }

    /// Dom mode: the browser's focus entered or left the `<input>` the
    /// engine knows by `path`. The browser decides where the keyboard is
    /// there — a click, a Tab, a password manager — and the engine hears
    /// it, so "nobody holds the keyboard" is true when it is true on the
    /// page: a field that left with the focus does not keep the next
    /// page's `.auto_focus()` from answering. Answers whether the
    /// keyboard moved.
    pub fn dom_field_focus(&self, path: &str, focused: bool) -> bool {
        let holds = self.focus.borrow().as_deref() == Some(path);
        match (focused, holds) {
            (true, false) if reconciler::has_editor(path) => {
                self.focus(path);
                true
            }
            (false, true) => self.blur(),
            _ => false,
        }
    }

    /// A click resolved by the BROWSER: the glue walked up from the
    /// event target to the nearest `[data-path]` and hands the path
    /// straight to the action door — no engine hit test, no geometry.
    pub fn dom_action(&self, path: &str, clicks: u8) -> bool {
        reconciler::run_action(path, clicks)
    }

    /// Browser-resolved click with the initiating event's modifier keys.
    /// The existing `dom_action` remains the modifier-free compatibility door.
    pub fn dom_action_with_modifiers(
        &self,
        path: &str,
        clicks: u8,
        modifiers: crate::action::Modifiers,
    ) -> bool {
        reconciler::run_action_with_modifiers(path, clicks, modifiers)
    }

    /// The canvas islands whose CONTENT changed since the last call —
    /// each one's display list and its physical size, with no pixels.
    /// A tier that paints its own islands takes this road;
    /// [`Runtime::dom_islands`] is the CPU twin and is built on it.
    ///
    /// The dirty marks are CONSUMED, so a frame calls one of the two
    /// and never both.
    #[cfg(feature = "canvas")]
    /// The hit rectangles of the last layout — path and frame, in the
    /// window's logical px. What a probe reads to find a target on a
    /// page that has no elements to query.
    pub fn hits_snapshot(&self) -> Vec<(String, Rect)> {
        self.last_hits.borrow().clone()
    }

    /// Record where every node was written (`crate::provenance`): from the
    /// next pass on, each builder and modifier wraps its node in its site
    /// and the layout keeps a placement per site. Turn it on BEFORE the
    /// first pass — a boundary the reconciler already retained keeps the
    /// nodes it built until its body runs again. Off, a pass is the pass
    /// it always was.
    pub fn record_sites(&self, on: bool) {
        crate::provenance::set_recording(on);
        if !on {
            self.last_sites.borrow_mut().clear();
            *self.observation_lifetime.borrow_mut() = Rc::new(());
        }
    }

    /// Every sited node the last layout placed, with its frame in the
    /// scene's coordinates — the table a tool maps a click or a caret
    /// through. Empty unless [`Runtime::record_sites`] is on.
    pub fn sites(&self) -> Vec<crate::provenance::SitePlacement> {
        let mut sites = self.last_sites.borrow().clone();
        let owner = self.observation_lifetime.borrow();
        for site in &mut sites {
            if let Some(reading) = &mut site.reading {
                reading.attach(&owner);
            }
        }
        sites
    }

    /// Dom mode: every island's element id, origin and size in the
    /// layout's frame — the probe's way from a hit to a canvas point.
    pub fn island_frames(&self) -> Vec<(u32, Px, Px, Px, Px)> {
        self.dom.borrow().island_frames()
    }

    /// Dom mode: every element that answers a click or an edit, by id,
    /// with its path whole — what a click on it must send, however the
    /// page spells it ([`crate::ssr::Replay::action_paths`] reads the
    /// spelling back).
    pub fn dom_action_paths(&self) -> std::collections::BTreeMap<u32, String> {
        self.dom.borrow().action_paths()
    }

    /// Dom mode: the targets drawn inside the islands — the island's
    /// element id, the target's path, its frame on the island's own
    /// canvas. What a probe clicks a row on a canvas by.
    pub fn island_hits_snapshot(&self) -> Vec<(u32, String, Rect)> {
        let dom = self.dom.borrow();
        let mut out = Vec::new();
        for (island, hits) in self.island_hits.borrow().iter() {
            if let Some(id) = dom.island_id(island) {
                out.extend(hits.iter().map(|(path, rect)| (id, path.clone(), *rect)));
            }
        }
        out
    }

    /// The islands a walk lowered take the walk's hits; the ones a
    /// reuse promise kept stand on their last walk's.
    fn note_island_hits(&self, walked: &[Rc<str>], hits: Vec<(Rc<str>, String, Rect)>) {
        if walked.is_empty() {
            return;
        }
        let mut table = self.island_hits.borrow_mut();
        for island in walked {
            table.insert(Rc::clone(island), Vec::new());
        }
        for (island, path, rect) in hits {
            if let Some(entry) = table.get_mut(&island) {
                entry.push((path, rect));
            }
        }
    }

    /// Diagnostics: the sizes of what the engine retains — every table
    /// that outlives a frame, counted ([`RetainedCounts`]). A probe that
    /// watches a leak reads it on a tape every few seconds: a count that
    /// only grows names the table.
    pub fn retained_counts(&self) -> RetainedCounts {
        let dom = self.dom.borrow();
        let identity = motor::identity::registry_counts();
        let more = motor::identity::registry_more_counts();
        let (bindings_waiting, groups_waiting) = dom.unpicked_len();
        let live = reconciler::live_counts();
        let (anim_entries, anim_scrolls, anim_loops) = self.animator.borrow().counts();
        let (icon_rasters, icon_traces) = crate::icon::cache_counts();
        RetainedCounts {
            boundaries: reconciler::retained_len(),
            graveyard: reconciler::graveyard_len(),
            replaced: reconciler::replaced_len(),
            buried_actions: reconciler::buried_actions(),
            bindings_live: crate::bind::live_count(),
            bindings_retired: motor::identity::retired_count(),
            dom_nodes: dom.retained_len(),
            dom_bindings: dom.bindings_len() - bindings_waiting,
            dom_bindings_waiting: bindings_waiting,
            dom_groups: dom.groups_len() - groups_waiting,
            dom_groups_waiting: groups_waiting,
            dom_template_members: dom.template_members_len(),
            dom_graveyard: dom.graveyard_len(),
            identity_owners: identity[0],
            identity_reads: identity[1],
            identity_readers: identity[2],
            identity_view_bindings: identity[3],
            identity_binding_reads: identity[4],
            identity_dirty: identity[5],
            identity_dirty_bindings: identity[6],
            identity_anchors: more[0],
            identity_effect_cells: more[1],
            identity_leaving: more[2],
            identity_retired: more[3],
            identity_seqs: more[4],
            identity_effect_readers: more[5],
            identity_paint_readers: more[6],
            identity_dirty_paints: more[7],
            unreached_writes: motor::identity::unreached_writes(),
            frame_runs: reconciler::frame_runs_len(),
            pictures: crate::layout::pictures_len(),
            measures: self.cache.len(),
            live_actions: live.actions,
            live_copies: live.copies,
            live_editors: live.editors,
            live_scrolls: live.scrolls,
            live_customs: live.customs,
            live_slots: live.slots,
            tasks: crate::effects::tasks_len(),
            tasks_pending: motor::task::pending(),
            timers: motor::task::timers_len(),
            anim_entries,
            anim_scrolls,
            anim_loops,
            live_ledger: self.live_ledger.borrow().len(),
            scroll_offsets: self.scroll_offsets.borrow().len(),
            scroll_targets: self.scroll_targets.borrow().len(),
            carets: self.carets.borrow().len(),
            icon_rasters,
            icon_traces,
        }
    }

    /// Dom mode: frees what the frames since the last call removed. The
    /// shell calls this off the frame — on an idle callback — so a
    /// clear of a thousand rows pays its freeing when nobody is waiting.
    /// Returns how many subtrees were freed.
    pub fn collect_garbage(&self) -> usize {
        self.dom.borrow_mut().collect_garbage() + reconciler::collect_garbage()
    }

    /// The element lowering's two path-keyed tables, as they stand: the
    /// bindings it patches by key, and the groups a walk may promise.
    #[cfg(test)]
    pub(crate) fn dom_tables(&self) -> (usize, usize) {
        let dom = self.dom.borrow();
        (dom.bindings_len(), dom.groups_len())
    }

    /// Is there anything for [`Runtime::collect_garbage`]? Every kind the
    /// frames leave for it counts: the subtrees and the entries that left,
    /// the trees re-runs replaced, the bindings of views that left.
    pub fn garbage_pending(&self) -> bool {
        self.dom.borrow().garbage_pending() || reconciler::garbage_pending()
    }

    pub fn dom_island_lists(&self, scale: usize) -> Vec<crate::dom::IslandList> {
        self.dom
            .borrow_mut()
            .take_dirty_islands()
            .into_iter()
            .map(|(id, width, height, commands)| {
                let mut display = crate::layout::DisplayList::default();
                for command in commands {
                    display.push(command);
                }
                let physical = (
                    ((width.round() as usize) * scale).max(1),
                    ((height.round() as usize) * scale).max(1),
                );
                crate::dom::IslandList {
                    id,
                    width: physical.0,
                    height: physical.1,
                    display,
                }
            })
            .collect()
    }

    /// The canvas islands whose pixels changed since the last call —
    /// rasterized at `scale` and ready to blit. Empty when the scene
    /// has no islands or nothing inside one moved.
    #[cfg(feature = "canvas")]
    pub fn dom_islands(&self, scale: usize) -> Vec<crate::dom::IslandFrame> {
        let lists = self.dom_island_lists(scale);
        let mut surfaces = self.island_surfaces.borrow_mut();
        // an island that left takes its surface along
        {
            let dom = self.dom.borrow();
            surfaces.retain(|id, _| dom.has_island(*id));
        }
        let mut frames = Vec::with_capacity(lists.len());
        for island in lists {
            // the retained target, born or reborn at the island's box:
            // a new surface damages everything on its first frame
            let stale = surfaces.get(&island.id).is_none_or(|surface| {
                surface.bitmap().width() != island.width
                    || surface.bitmap().height() != island.height
            });
            if stale {
                surfaces.insert(
                    island.id,
                    crate::raster::Surface::new(
                        island.width,
                        island.height,
                        scale,
                        crate::layout::Color::rgba(0, 0, 0, 0),
                    ),
                );
            }
            let surface = surfaces
                .get_mut(&island.id)
                .expect("the surface just placed");
            let damage = surface.frame(island.display, &*self.text, &*self.images);
            let Some((x0, y0, x1, y1)) = crate::raster::damage_union(&damage) else {
                continue;
            };
            let x0 = x0.clamp(0, island.width as i64) as usize;
            let x1 = x1.clamp(0, island.width as i64) as usize;
            let y0 = y0.clamp(0, island.height as i64) as usize;
            let y1 = y1.clamp(0, island.height as i64) as usize;
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            // the island cleared to NOTHING, so the blend left the colour
            // multiplied by its own coverage — `putImageData` reads
            // straight, and the mirror is kept that way
            let mirror = surface.rgba_straight();
            let mut rgba = Vec::with_capacity((x1 - x0) * (y1 - y0) * 4);
            for row in y0..y1 {
                let from = (row * island.width + x0) * 4;
                rgba.extend_from_slice(&mirror[from..from + (x1 - x0) * 4]);
            }
            frames.push(crate::dom::IslandFrame {
                id: island.id,
                width: island.width,
                height: island.height,
                rgba,
                dirty: (x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32),
            });
        }
        frames
    }

    /// Which drop targets a live drag rings, in walk order — the flow
    /// lowering holds no geometry, so the comparison happens here,
    /// against the regions the last layout recorded. A target that
    /// paints its OWN preview takes no ring: one affordance per
    /// target, and the app's wins.
    fn drop_rings(&self) -> Vec<bool> {
        let over = self
            .interaction
            .borrow()
            .drag
            .as_ref()
            .and_then(|live| live.over);
        let Some(over) = over else { return Vec::new() };
        self.last_drops
            .borrow()
            .iter()
            .map(|region| region.over.is_none() && region.rect == over)
            .collect()
    }

    /// The scroll region path behind a Dom element id — the glue's
    /// scroll observer reports by id, the runtime scrolls by path.
    pub fn dom_scroll_path(&self, id: u32) -> Option<String> {
        self.dom.borrow().scroll_path(id)
    }

    /// The live boxes whose picture changed on the latest clock steps —
    /// repainted at their new phase and rasterized at `scale`, ready to
    /// blit. The scene is NEVER touched: no body runs, no layout runs,
    /// the retained display list stays byte-identical. A step whose
    /// paint lands on the same commands is dropped by the ledger.
    ///
    /// The shell calls this when a tick reports `islands` and presents
    /// each blit on the box's own surface (a layer on macOS, the
    /// island canvas on the web) — the window behind it never redraws.
    /// The shell says whether it can show a box's overlay
    /// ([`crate::custom::CustomElement::paint_overlay`]) on a layer of its
    /// own. On, the layout places each overlay as an island; a write that
    /// reaches only what the overlay read is answered by
    /// [`Runtime::repaint_dirty_paints`] — the layer alone, no frame.
    pub fn set_overlay_layers(&self, on: bool) {
        self.overlay_layers.set(on);
    }

    /// The shell says whether it can show a scrollbar's thumb on a layer
    /// of its own, above the whole scene. On, a thumb that nothing covers
    /// leaves the display list and [`Runtime::thumbs`] carries it instead:
    /// a list that grew below the fold is then the same list, and the
    /// frame is the layer moving. Read at the next layout.
    pub fn set_thumb_layers(&self, on: bool) {
        self.thumb_layers.set(on);
    }

    /// The thumbs the last layout left to the shell's layers, in paint
    /// order — empty unless [`Runtime::set_thumb_layers`] is on.
    pub fn thumbs(&self) -> Vec<crate::layout::Thumb> {
        self.last_thumbs.borrow().clone()
    }

    /// The boxes a write reached since the last frame, repainted on their
    /// own surfaces — the islands among them. The second answer says
    /// whether a box that is NO island was reached: that one needs the
    /// frame's road, and the shell draws a frame. The dirty paints are
    /// taken either way: the frame repaints everything.
    #[cfg(feature = "canvas")]
    pub fn repaint_dirty_paints(&self, scale: usize) -> (Vec<LiveBlit>, bool) {
        let dirty = motor::identity::take_dirty_paints();
        if dirty.is_empty() {
            return (Vec::new(), false);
        }
        let (islands, plain): (Vec<Rc<str>>, Vec<Rc<str>>) = {
            let customs = self.last_customs.borrow();
            dirty.into_iter().partition(|path| {
                customs
                    .iter()
                    .any(|placement| placement.is_island() && *placement.path == **path)
            })
        };
        let blits = if islands.is_empty() {
            Vec::new()
        } else {
            self.live_repaint(scale, &islands)
        };
        (blits, !plain.is_empty())
    }

    /// The focused box's overlay, repainted at the caret's new phase —
    /// the blink's road when the box has an overlay island. `None` when
    /// it has none: the shell draws a frame, as it always did.
    #[cfg(feature = "canvas")]
    pub fn blink_overlay(&self, scale: usize) -> Option<Vec<LiveBlit>> {
        let island: Rc<str> = {
            let focus = self.focus.borrow();
            let focus = focus.as_deref()?;
            let customs = self.last_customs.borrow();
            let island = format!("{focus}/overlay");
            if !customs.iter().any(|placement| {
                placement.is_island() && placement.overlay && placement.path == island
            }) {
                return None;
            }
            Rc::from(island.as_str())
        };
        Some(self.live_repaint(scale, std::slice::from_ref(&island)))
    }

    #[cfg(feature = "canvas")]
    pub fn live_islands(&self, scale: usize) -> Vec<LiveBlit> {
        let dirty = self.animator.borrow_mut().take_dirty_loops();
        if dirty.is_empty() {
            return Vec::new();
        }
        self.live_repaint(scale, &dirty)
    }

    /// Every live box, repainted at its current phase — the presenter
    /// calls it on an ordinary frame to seed (or refresh) the boxes'
    /// own surfaces. The ledger stays in charge: a box whose picture
    /// did not change costs one paint pass and NO raster, so an app
    /// that wakes often (a file watch, a poll) never pays the mark
    /// again for a frame that left it alone.
    #[cfg(feature = "canvas")]
    pub fn live_islands_all(&self, scale: usize) -> Vec<LiveBlit> {
        let paths: Vec<Rc<str>> = self
            .last_customs
            .borrow()
            .iter()
            .filter(|placement| placement.is_island())
            .map(|placement| Rc::from(placement.path.as_str()))
            .collect();
        if paths.is_empty() {
            return Vec::new();
        }
        self.live_repaint(scale, &paths)
    }

    /// Where every live box sits right now — the presenter re-places
    /// the boxes' surfaces on an ordinary frame (a moved bar carries
    /// its mark along) without repainting a pixel.
    #[cfg(feature = "canvas")]
    pub fn live_frames(&self) -> Vec<(String, crate::layout::Rect)> {
        let ledger = self.live_ledger.borrow();
        self.last_customs
            .borrow()
            .iter()
            .filter(|placement| placement.is_island())
            .map(|placement| {
                let paint = ledger.get(placement.path.as_str()).map_or(
                    Rect {
                        origin: Point::ZERO,
                        size: placement.visible.size,
                    },
                    |cell| cell.paint,
                );
                (
                    placement.path.clone(),
                    crate::layout::Rect {
                        origin: crate::layout::Point {
                            x: placement.frame.origin.x
                                + placement.visible.origin.x
                                + paint.origin.x,
                            y: placement.frame.origin.y
                                + placement.visible.origin.y
                                + paint.origin.y,
                        },
                        size: paint.size,
                    },
                )
            })
            .collect()
    }

    /// The display-list ranges owned by the live boxes of the last
    /// layout — what a GPU presenter carves out of the scene (each box
    /// presents on its own layer instead).
    #[cfg(feature = "canvas")]
    pub fn live_slices(&self) -> Vec<(usize, usize)> {
        self.last_customs
            .borrow()
            .iter()
            .filter(|placement| placement.is_island())
            .map(|placement| placement.slice)
            .collect()
    }

    /// The identities of the live boxes still placed — the presenter
    /// sweeps dead layers against this list.
    #[cfg(feature = "canvas")]
    pub fn live_paths(&self) -> Vec<String> {
        self.last_customs
            .borrow()
            .iter()
            .filter(|placement| placement.is_island())
            .map(|placement| placement.path.clone())
            .collect()
    }

    /// The native hosts placed by the last layout — the shell mounts,
    /// places and sweeps the platform views by these boxes, each
    /// frame.
    pub fn hosts(&self) -> Vec<crate::layout::HostPlacement> {
        self.last_hosts.borrow().clone()
    }

    /// The display-list ranges that painted ABOVE each host — the
    /// scene interleaved with the islands. Each entry names the host
    /// the range covers: the commands from that host's mark to the
    /// next host's (the tail is capped at the first overlay, which
    /// presents on its own surface already). A shell carves these out
    /// of the window's present and composites each on a surface of
    /// its own, between the platform views — paint order stays the
    /// truth, island or no island. A layout with nothing painted
    /// after its hosts answers nothing here, and costs nothing.
    pub fn host_segments(&self, display_len: usize) -> Vec<(String, (usize, usize))> {
        let hosts = self.last_hosts.borrow();
        if hosts.is_empty() {
            return Vec::new();
        }
        let cap = self
            .last_overlays
            .borrow()
            .first()
            .map_or(display_len, |overlay| overlay.display.0)
            .min(display_len);
        let mut segments = Vec::new();
        for (index, host) in hosts.iter().enumerate() {
            let end = hosts.get(index + 1).map_or(cap, |next| next.mark).min(cap);
            if host.mark < end {
                segments.push((host.path.clone(), (host.mark, end)));
            }
        }
        segments
    }

    /// The shell reports: a link in a DOCUMENT was activated — the
    /// engine did not follow it. Routed to the retained `on_link`;
    /// `false` = nothing listening, and the link goes nowhere.
    pub fn webview_linked(&self, path: &str, url: &str) -> bool {
        reconciler::run_webview_linked(path, url)
    }

    /// The shell reports: an editable document's body changed under
    /// the person's hand. Routed to the retained `on_html_change`;
    /// `false` = nothing listening.
    pub fn webview_changed(&self, path: &str, html: &str) -> bool {
        reconciler::run_webview_changed(path, html)
    }

    /// The shell reports: a paste the app owns arrived, as the
    /// clipboard's html and text. Routed to the retained `on_paste`;
    /// `false` = nothing listening (and nothing was inserted).
    pub fn webview_pasted(&self, path: &str, html: &str, text: &str) -> bool {
        reconciler::run_webview_pasted(path, html, text)
    }

    /// The shell reports: the engine committed a navigation. Routed to
    /// the page's retained `on_navigate`; `false` = nothing listening.
    pub fn webview_navigated(&self, path: &str, url: &str) -> bool {
        reconciler::run_webview_navigated(path, url)
    }

    /// The shell reports: the engine REFUSED a load — a dead host, a
    /// bad certificate, a server that is down. Routed to the page's
    /// retained `on_navigate_failed`, with the url it tried and the
    /// engine's own words; `false` = nothing listening.
    pub fn webview_navigate_failed(&self, path: &str, url: &str, why: &str) -> bool {
        reconciler::run_webview_failed(path, url, why)
    }

    /// The shell reports: the page posted on the bus
    /// (`window.bunny.post(…)`). Routed to the retained `on_message`;
    /// `false` = nothing listening.
    pub fn webview_posted(&self, path: &str, body: &str) -> bool {
        reconciler::run_webview_posted(path, body)
    }

    /// The shell reports: the page's console spoke. Routed to the
    /// retained `on_console`; `false` = nothing listening.
    pub fn webview_console(&self, path: &str, line: &str) -> bool {
        reconciler::run_webview_console(path, line)
    }

    /// The shell reports: a request of the page's completed. Routed to
    /// the retained `on_request`; `false` = nothing listening.
    pub fn webview_requested(&self, path: &str, line: &str) -> bool {
        reconciler::run_webview_requested(path, line)
    }

    /// Drains what the app queued on its webview handles, addressed by
    /// the path each handle is bound to — the shell spends these on
    /// the mounted engines, once per frame. An Eval keeps its `then`
    /// here, keyed by the stamped token, until
    /// [`Runtime::webview_eval_done`] answers it.
    pub fn webview_commands(&self) -> Vec<crate::host::WebviewOp> {
        use crate::host::{WebviewCommand, WebviewOp};
        let mut ops = Vec::new();
        for (path, commands) in reconciler::drain_webview_commands() {
            for command in commands {
                ops.push(match command {
                    WebviewCommand::Navigate(url) => WebviewOp::Navigate {
                        path: path.clone(),
                        url,
                    },
                    WebviewCommand::Back => WebviewOp::Back { path: path.clone() },
                    WebviewCommand::Forward => WebviewOp::Forward { path: path.clone() },
                    WebviewCommand::Eval { js, raw, then } => {
                        let token = self.webview_eval_next.get();
                        self.webview_eval_next.set(token + 1);
                        self.webview_evals.borrow_mut().insert(token, then);
                        WebviewOp::Eval {
                            path: path.clone(),
                            token,
                            js,
                            raw,
                        }
                    }
                    WebviewCommand::Edit(action) => WebviewOp::Edit {
                        path: path.clone(),
                        action,
                    },
                    WebviewCommand::Snapshot { then } => {
                        let token = self.webview_eval_next.get();
                        self.webview_eval_next.set(token + 1);
                        self.webview_snaps.borrow_mut().insert(token, then);
                        WebviewOp::Snapshot {
                            path: path.clone(),
                            token,
                        }
                    }
                    // no token: nothing comes back from a hand
                    WebviewCommand::Input(event) => WebviewOp::Input {
                        path: path.clone(),
                        event,
                    },
                });
            }
        }
        ops
    }

    /// The shell's answer to an Eval op — fires the app's `then`,
    /// outside the borrow (the callback writes state). An unknown
    /// token answers `false` and nothing runs: the question was
    /// already answered, or never asked.
    pub fn webview_eval_done(&self, token: u64, result: crate::host::EvalResult) -> bool {
        let then = self.webview_evals.borrow_mut().remove(&token);
        match then {
            Some(then) => {
                then(result);
                true
            }
            None => false,
        }
    }

    /// The shell's answer to a Snapshot op — the eval door's twin.
    pub fn webview_snapshot_done(&self, token: u64, result: crate::host::SnapshotResult) -> bool {
        let then = self.webview_snaps.borrow_mut().remove(&token);
        match then {
            Some(then) => {
                then(result);
                true
            }
            None => false,
        }
    }

    #[cfg(feature = "canvas")]
    fn live_repaint(&self, scale: usize, dirty: &[Rc<str>]) -> Vec<LiveBlit> {
        let customs = self.last_customs.borrow();
        let mut ledger = self.live_ledger.borrow_mut();
        // the ledger lives exactly as long as the placed live boxes
        ledger.retain(|path, _| {
            customs
                .iter()
                .any(|placement| placement.is_island() && *placement.path == **path)
        });
        let focus = self.focus.borrow().clone();
        let mut blits = Vec::new();
        for path in dirty {
            let Some(placement) = customs
                .iter()
                .find(|placement| placement.is_island() && *placement.path == **path)
            else {
                continue;
            };
            let phase = match placement.live {
                Some(spec) => self
                    .animator
                    .borrow_mut()
                    .resolve_phase(&placement.path, spec),
                None => 0.0,
            };
            let mut display = crate::layout::DisplayList::default();
            if placement.overlay {
                // an overlay paints in its BOX's coordinates: the painter's
                // origin puts the box's top-left where it stands relative to
                // the overlay's own pixels
                let box_path = placement
                    .path
                    .strip_suffix("/overlay")
                    .unwrap_or(&placement.path);
                let Some(owner) = customs.iter().find(|owner| owner.path == box_path) else {
                    continue;
                };
                let focused = focus.as_deref() == Some(owner.path.as_str());
                let ctx = crate::custom::PaintCtx {
                    frame: owner.frame,
                    visible: owner.visible,
                    metrics: crate::custom::Metrics::new(&*self.text, &self.cache, placement.font),
                    focused,
                    caret_visible: focused && self.caret_phase.get().visible(),
                    phase: 0.0,
                    scale: self.device_scale.get(),
                    touch: self.touch_modality.get(),
                    overlay_layered: true,
                    direction: placement.direction,
                    anchor: owner.anchor,
                };
                let origin = crate::layout::Point {
                    x: owner.frame.origin.x - placement.frame.origin.x,
                    y: owner.frame.origin.y - placement.frame.origin.y,
                };
                let mut painter = crate::custom::Painter::new(
                    &mut display,
                    origin,
                    placement.font,
                    placement.ink,
                );
                motor::identity::begin_paint(&placement.path);
                let _ = owner.element.element().paint_overlay(&ctx, &mut painter);
                motor::identity::end_paint();
            } else {
                // repaint in LOCAL coordinates: the painter's origin undoes
                // the visible window, so the pixels cover exactly what the
                // screen shows of the box
                let focused = focus.as_deref() == Some(placement.path.as_str());
                let ctx = crate::custom::PaintCtx {
                    frame: placement.frame,
                    visible: placement.visible,
                    metrics: crate::custom::Metrics::new(&*self.text, &self.cache, placement.font),
                    focused,
                    caret_visible: focused && self.caret_phase.get().visible(),
                    phase,
                    scale: self.device_scale.get(),
                    touch: self.touch_modality.get(),
                    overlay_layered: false,
                    direction: placement.direction,
                    anchor: placement.anchor,
                };
                let origin = crate::layout::Point {
                    x: -placement.visible.origin.x,
                    y: -placement.visible.origin.y,
                };
                let mut painter = crate::custom::Painter::new(
                    &mut display,
                    origin,
                    placement.font,
                    placement.ink,
                );
                motor::identity::begin_paint(&placement.path);
                placement.element.element().paint(&ctx, &mut painter);
                motor::identity::end_paint();
            }
            let physical = (
                ((placement.visible.size.width.round() as usize) * scale).max(1),
                ((placement.visible.size.height.round() as usize) * scale).max(1),
            );
            let origin = Point {
                x: placement.frame.origin.x + placement.visible.origin.x,
                y: placement.frame.origin.y + placement.visible.origin.y,
            };
            let factor = scale as f64;
            // A crop must not change texture filtering at a fractional layer
            // edge. Only pixel-aligned, unstretched boxes take this path.
            let aligned = scale != 0
                && [origin.x * factor, origin.y * factor]
                    .iter()
                    .all(|edge| edge.is_finite() && *edge == edge.round())
                && placement.visible.size.width * factor == physical.0 as f64
                && placement.visible.size.height * factor == physical.1 as f64;
            // the SIZE counts as much as the picture: a box that grew
            // without changing what it draws still owes its surface new
            // pixels, or the surface stretches the old ones
            if ledger.get(path).is_some_and(|last| {
                last.display == display.as_slice()
                    && last.physical == physical
                    && last.scale == scale
                    && last.aligned == aligned
            }) {
                continue;
            }
            let compact = if aligned {
                crate::raster::compact_live_fill(&display, physical, scale)
            } else {
                None
            };
            let (paint, bitmap) = if let Some((offset, bitmap)) = compact {
                (
                    Rect {
                        origin: offset,
                        size: crate::layout::Size {
                            width: bitmap.width() as f64 / factor,
                            height: bitmap.height() as f64 / factor,
                        },
                    },
                    bitmap,
                )
            } else {
                (
                    Rect {
                        origin: Point::ZERO,
                        size: placement.visible.size,
                    },
                    crate::raster::rasterize_with(
                        &display,
                        physical.0,
                        physical.1,
                        scale,
                        crate::layout::Color::rgba(0, 0, 0, 0),
                        &*self.text,
                        &*self.images,
                    ),
                )
            };
            ledger.insert(
                Rc::clone(path),
                LiveCell {
                    display: display.as_slice().to_vec(),
                    physical,
                    scale,
                    aligned,
                    paint,
                },
            );
            blits.push(LiveBlit {
                path: placement.path.clone(),
                frame: crate::layout::Rect {
                    origin: crate::layout::Point {
                        x: origin.x + paint.origin.x,
                        y: origin.y + paint.origin.y,
                    },
                    size: paint.size,
                },
                width: bitmap.width(),
                height: bitmap.height(),
                premultiplied: bitmap.to_rgba_bytes(),
            });
        }
        blits
    }

    /// The browser scrolled: the offset lands in the engine AND in
    /// the retained scene, so the next diff meets its own echo and
    /// emits nothing — the browser already moved.
    pub fn dom_scrolled(&self, id: u32, x: f64, y: f64) {
        let Some(path) = self.dom_scroll_path(id) else {
            return;
        };
        let landed = crate::layout::Point { x, y };
        self.set_scroll_offset(&path, landed);
        self.dom.borrow_mut().note_scroll(id, x, y);
        // a region the app holds in a binding hears where the browser
        // put it — the same report the wheel makes on the pixel path
        if reconciler::run_scroll(&path, landed) {
            self.scroll_commands
                .borrow_mut()
                .insert(path.clone(), landed);
        }
        // the region's body IS the window function here — the fresh
        // offset re-runs it (nearest retained boundary up the path)
        let mut probe = path.as_str();
        loop {
            if reconciler::is_retained(probe) {
                motor::identity::invalidate(probe);
                break;
            }
            match probe.rfind('/') {
                Some(cut) => probe = &probe[..cut],
                None => break,
            }
        }
    }

    /// The browser reported a scroll element's box (a ResizeObserver
    /// fired) — the flow frame's window math reads it next pass.
    pub fn set_dom_viewport(&self, id: u32, width: f64, height: f64) {
        let Some(path) = self.dom_scroll_path(id) else {
            return;
        };
        self.dom_viewports
            .borrow_mut()
            .insert(path, (width, height));
    }

    /// The browser reported a canvas island's box (its resize
    /// observer fired). News re-runs the island's body so the next
    /// frame measures against the REAL box; an echo of what the
    /// engine already said returns false and costs nothing.
    pub fn dom_island_box(&self, id: u32, width: f64, height: f64) -> bool {
        let Some(path) = self.dom.borrow().island_path(id) else {
            return false;
        };
        if let Some((w, h)) = self.island_boxes.borrow().get(path.as_ref())
            && (w - width).abs() < 0.5
            && (h - height).abs() < 0.5
        {
            return false;
        }
        self.island_boxes
            .borrow_mut()
            .insert(Rc::clone(&path), (width, height));
        // the island lives under a body — the fresh box re-runs it
        // (nearest retained boundary up the path, the scroll's walk)
        let mut probe: &str = path.as_ref();
        loop {
            if reconciler::is_retained(probe) {
                motor::identity::invalidate(probe);
                break;
            }
            match probe.rfind('/') {
                Some(cut) => probe = &probe[..cut],
                None => break,
            }
        }
        true
    }

    /// A pointer event ON a canvas island, in the canvas's own
    /// coordinates (`kind`: 0 down, 1 move, 2 up). The box under the
    /// point hears it; a press GRABS the box until the release, the
    /// way the desktop's pointer does; the release hands the keyboard
    /// to a box that takes keys — first responder follows the click.
    pub fn dom_island_pointer(
        &self,
        id: u32,
        kind: u32,
        x: f64,
        y: f64,
        modifiers: impl Into<crate::action::Modifiers>,
    ) -> bool {
        let modifiers = modifiers.into();
        let Some(island) = self.dom.borrow().island_path(id) else {
            return false;
        };
        // a target drawn INSIDE the island — a row's link, a chip —
        // hears the pointer the way the pixel road's targets do: the
        // press arms it, a release inside fires it. The island placed
        // its subtree at its own origin, so the canvas point IS the
        // frame's point
        if !self.dom_customs.borrow().iter().any(|(home, custom)| {
            home.as_ref() == island.as_ref() && custom.pointer && custom.frame.contains(x, y)
        }) {
            let under = self.island_hits.borrow().get(&island).and_then(|hits| {
                hits.iter()
                    .rev()
                    .find_map(|(path, rect)| rect.contains(x, y).then(|| path.clone()))
            });
            match kind {
                0 => {
                    let mut interaction = self.interaction.borrow_mut();
                    interaction.pointer = Some(Point { x, y });
                    interaction.hovered = under.clone();
                    interaction.pressed = under.clone();
                    return under.is_some();
                }
                2 => {
                    let pressed = self.interaction.borrow_mut().pressed.take();
                    if let Some(path) = pressed
                        && under.as_deref() == Some(path.as_str())
                    {
                        self.activate_clicks(&path, 1);
                        return true;
                    }
                    return false;
                }
                _ => {
                    if self.interaction.borrow().element_grab.is_none() {
                        return false;
                    }
                }
            }
        }
        let grabbed = self.interaction.borrow().element_grab.clone();
        let placement = match (kind, grabbed) {
            // the grabbed box hears every move and the release,
            // wherever the pointer went — dragging needs it
            (1 | 2, Some(path)) => self
                .dom_customs
                .borrow()
                .iter()
                .find(|(_, custom)| custom.path == path && custom.pointer)
                .map(|(_, custom)| custom.clone()),
            // a box that declines the pointer is glass here too: the
            // point reaches the targets and the boxes under it
            _ => self
                .dom_customs
                .borrow()
                .iter()
                .rev()
                .find(|(home, custom)| {
                    home.as_ref() == island.as_ref()
                        && custom.pointer
                        && custom.frame.contains(x, y)
                })
                .map(|(_, custom)| custom.clone()),
        };
        let Some(placement) = placement else {
            return false;
        };
        let at = Self::local(&placement, x, y);
        match kind {
            0 => {
                self.interaction.borrow_mut().element_grab = Some(placement.path.clone());
                self.deliver(
                    &placement,
                    crate::custom::ElementEvent::PointerDown {
                        at,
                        clicks: 1,
                        modifiers,
                    },
                );
            }
            1 => {
                let pressed = self.interaction.borrow().element_grab.is_some();
                self.deliver(
                    &placement,
                    crate::custom::ElementEvent::PointerMoved {
                        at,
                        pressed,
                        modifiers,
                    },
                );
            }
            2 => {
                self.interaction.borrow_mut().element_grab = None;
                self.deliver(&placement, crate::custom::ElementEvent::PointerUp { at });
                if placement.element.element().accepts_keys() {
                    self.focus_element(&placement.path);
                } else {
                    self.blur();
                }
            }
            _ => return false,
        }
        self.dirty_island_of(&placement.path);
        true
    }

    /// The paint of an app's box reads state OUTSIDE any body — no
    /// boundary hears its changes. After an event reaches a box that
    /// lives in an island, the island's body re-runs so the pixels
    /// can follow; identical paint output still blits nothing (the
    /// island ledger compares commands). A box from the pixel pass
    /// is not in this ledger — the call is a no-op there.
    fn dirty_island_of(&self, custom_path: &str) {
        let island = self
            .dom_customs
            .borrow()
            .iter()
            .find(|(_, custom)| custom.path == custom_path)
            .map(|(island, _)| Rc::clone(island));
        let Some(island) = island else {
            return;
        };
        let mut probe: &str = island.as_ref();
        loop {
            if reconciler::is_retained(probe) {
                motor::identity::invalidate(probe);
                break;
            }
            match probe.rfind('/') {
                Some(cut) => probe = &probe[..cut],
                None => break,
            }
        }
    }

    /// Every island the scene holds seeds its measured box once — so
    /// the observer's FIRST report (which only echoes the mount) does
    /// not buy a frame. Later reports that disagree are real news.
    fn seed_island_boxes(&self, scene: &crate::dom::DomNode, walked: &[Rc<str>]) {
        // only an island the walk measured has a path and a box: a page
        // that lowered none — a page of elements, a list of a thousand
        // rows — has nothing to seed, and its scene is not walked at
        // all. (The walk is the scene's, not the island's own record: a
        // split sizes the lane an island stands in after it is made.)
        if walked.is_empty() {
            return;
        }
        /// A pin is the wire's `f32`; the node's own box is the `f64`
        /// the walk sized the pixels at. Where the pin is that box, the
        /// seed is the box itself — the next walk measures against the
        /// number this one did. A pin a split lane wrote over the box
        /// is the lane's.
        fn seed(pin: f32, own: f64) -> f64 {
            if own as f32 == pin { own } else { pin.into() }
        }
        fn walk(node: &crate::dom::DomNode, boxes: &mut HashMap<Rc<str>, (f64, f64)>) {
            if let crate::dom::DomKind::Canvas {
                path: Some(path), ..
            } = &node.kind
                && let Some(layout) = &node.layout
                && let (Some(w), Some(h)) = (layout.width, layout.height)
            {
                boxes
                    .entry(Rc::clone(path))
                    .or_insert((seed(w, node.width), seed(h, node.height)));
            }
            for child in &node.children {
                walk(child, boxes);
            }
        }
        walk(scene, &mut self.island_boxes.borrow_mut());
    }

    /// The text engine of this runtime — the shell pairs it with its
    /// retained paint surface.
    pub fn text(&self) -> Rc<dyn TextEngine> {
        Rc::clone(&self.text)
    }

    /// Read text metrics between frames, through the same engine and cache as
    /// custom paint and input. The borrow stays within `read`; an application
    /// can refresh geometry during a command sequence without a second cache
    /// or a synthetic frame. `font` is the caller's effective text style.
    pub fn with_metrics<R>(
        &self,
        font: FontSpec,
        read: impl FnOnce(&crate::custom::Metrics<'_>) -> R,
    ) -> R {
        read(&crate::custom::Metrics::new(&*self.text, &self.cache, font))
    }

    /// The font families this runtime's engine can shape — sorted, and
    /// without the system's own face, which every scene already has.
    /// A scene offering the reader a choice of face fills its list
    /// from here and writes the answer with `.font_family(…)`.
    ///
    /// The roster is the PLATFORM's, so it is read once and not on
    /// every body: the headless engine answers nothing, and a browser
    /// answers only what the page is allowed to see.
    pub fn font_families(&self) -> Vec<std::sync::Arc<str>> {
        self.text.families()
    }

    pub fn render(&self, root: &impl View) -> String {
        // retention built without print has no line to expand —
        // rebuild once and go back to normal incremental
        if self.printless.get() {
            reconciler::clear();
            self.printless.set(false);
        }
        // a print is a frame too: a binding a write reached reads again
        // a bound text that read a new value is sized anew above it: the
        // boundaries over it kept a measure by the old one
        for key in crate::bind::settle_dirty() {
            reconciler::clear_measures_above(&key);
        }
        crate::view::set_print(true);
        self.render_pass(root)
            .into_nodes()
            .iter()
            .map(|node| reconciler::expand(node).print())
            .collect()
    }

    /// Applies the reveals the app's own boxes ask for: a box inside a
    /// region answers a LOCAL rect and the region travels the shortest
    /// distance that shows it — the same arithmetic `.scroll_target`
    /// runs for a row, on both axes.
    ///
    /// Only a CHANGED answer moves anything: a caret that stayed put
    /// while the hand turned the wheel must not be dragged back.
    fn apply_element_reveals(&self, result: &crate::layout::LayoutResult) -> bool {
        let mut moved = false;
        for placement in &result.customs {
            // an overlay island shares its box's element: the box's reveal
            // is the box's, asked once, at the box's own frame
            if placement.overlay {
                continue;
            }
            let Some(path) = &placement.region else {
                continue;
            };
            let Some(local) = placement.element.element().reveal() else {
                continue;
            };
            // the memory is the LOCAL rect: the box's frame travels
            // with the region, so a layout rect would look new after
            // every wheel turn and the reveal would fight the hand
            if self.element_reveals.borrow().get(&placement.path) == Some(&local) {
                continue;
            }
            self.element_reveals
                .borrow_mut()
                .insert(placement.path.clone(), local);
            let wanted = crate::layout::Rect {
                origin: Point {
                    x: placement.frame.origin.x + local.origin.x,
                    y: placement.frame.origin.y + local.origin.y,
                },
                size: local.size,
            };
            let Some(region) = result.scrolls.iter().find(|region| &region.path == path) else {
                continue;
            };
            moved |= self.reveal_in(region, wanted);
        }
        moved
    }

    /// Moves ONE region the shortest way that shows `wanted`, on both
    /// axes. `true` = an offset changed on the spot (an animated region
    /// flies there instead, and answers `false`).
    fn reveal_in(&self, region: &crate::layout::ScrollRegion, wanted: crate::layout::Rect) -> bool {
        // the shortest travel that shows an edge: nothing when it
        // already fits, the near edge when it sits before the window,
        // the far edge when it sits after
        let shift = |low: Px, high: Px, window_low: Px, window_high: Px| -> Px {
            if low < window_low {
                low - window_low
            } else if high > window_high {
                (high - window_high).min(low - window_low)
            } else {
                0.0
            }
        };
        let dx = shift(
            wanted.origin.x,
            wanted.origin.x + wanted.size.width,
            region.frame.origin.x,
            region.frame.origin.x + region.frame.size.width,
        );
        let dy = shift(
            wanted.origin.y,
            wanted.origin.y + wanted.size.height,
            region.frame.origin.y,
            region.frame.origin.y + region.frame.size.height,
        );
        if dx == 0.0 && dy == 0.0 {
            return false;
        }
        let current = self.scroll_offset(&region.path);
        let travel_x = (region.content.width.round() - region.frame.size.width.round()).max(0.0);
        let travel_y = (region.content.height.round() - region.frame.size.height.round()).max(0.0);
        // the shift is physical (the content moves left by `dx`) and the
        // offset is logical: right to left, the content moves left as
        // the offset SHRINKS
        let dx = if region.direction.is_rtl() { -dx } else { dx };
        let next = Point {
            x: (current.x + dx).clamp(0.0, travel_x),
            y: (current.y + dy).clamp(0.0, travel_y),
        };
        if next == current {
            return false;
        }
        let mut animator = self.animator.borrow_mut();
        match region.anim.filter(|_| !animator.reduce_motion()) {
            Some(spring) => {
                animator.animate_scroll(
                    &region.path,
                    (current.x, current.y),
                    (next.x, next.y),
                    spring,
                );
                false
            }
            None => {
                drop(animator);
                self.set_scroll_offset(&region.path, next);
                true
            }
        }
    }

    /// Applies `.scroll_target(id)` requests: for each region whose
    /// declared target CHANGED since the last application, scrolls just
    /// enough to reveal the row (top-aligns when above, bottom-aligns
    /// when below), or brings the row's anchor to the window's when the
    /// target names one (`.scroll_target_anchored`). Returns whether any offset moved. A target whose row
    /// is not mounted this frame (filtered out) stays pending — it
    /// applies when the row appears. The row is found by
    /// [`scroll_target_frame`]: a list's keyed row, or a keyed component
    /// anywhere in the region's content.
    fn apply_scroll_targets(&self, result: &crate::layout::LayoutResult) -> bool {
        let mut moved = false;
        for region in &result.scrolls {
            let Some(target) = &region.target else {
                continue;
            };
            if self.scroll_targets.borrow().get(&region.path) == Some(&target.id) {
                continue;
            }
            let Some(row) = scroll_target_frame(result, region, &target.id) else {
                continue;
            };
            self.scroll_targets
                .borrow_mut()
                .insert(region.path.clone(), target.id.clone());
            // Unanchored targets follow the region on both axes, including
            // horizontal tab strips and right-to-left content. Use the same
            // shortest-distance geometry and animation as element reveals.
            let Some(anchor) = target.anchor else {
                moved |= self.reveal_in(region, row);
                continue;
            };
            let region_top = region.frame.origin.y;
            let row_top = row.origin.y;
            // A named point of the row meets the same point of the window.
            let delta = (row_top + anchor * row.size.height)
                - (region_top + anchor * region.frame.size.height);
            if delta != 0.0 {
                let current = self.scroll_offset(&region.path);
                let travel =
                    (region.content.height.round() - region.frame.size.height.round()).max(0.0);
                let next = (current.y + delta).clamp(0.0, travel);
                if next != current.y {
                    let mut animator = self.animator.borrow_mut();
                    match region.anim.filter(|_| !animator.reduce_motion()) {
                        // an animated region REVEALS: the offset flies
                        // there over the next ticks (the wheel cancels)
                        Some(spring) => animator.animate_scroll(
                            &region.path,
                            (current.x, current.y),
                            (current.x, next),
                            spring,
                        ),
                        None => {
                            drop(animator);
                            self.set_scroll_offset(
                                &region.path,
                                Point {
                                    x: current.x,
                                    y: next,
                                },
                            );
                            moved = true;
                        }
                    }
                }
            }
        }
        moved
    }

    /// Hands every probe what its view resolved to — the size, or the
    /// frame — when that CHANGED since the last time it heard.
    ///
    /// `true` = a probe fired, so the caller relayouts — which is what
    /// puts the report and the reaction to it in the SAME frame. A body
    /// that turns a measured height into a frame gets to run before
    /// anything is painted, instead of showing one frame at the wrong
    /// size and correcting it on the next.
    ///
    /// A probe whose view left the tree keeps no entry: the ledger is
    /// swept against the frames this layout actually recorded, so a
    /// view that comes back reports again rather than staying silent
    /// on a stale match.
    fn apply_measures(&self, result: &crate::layout::LayoutResult) -> bool {
        // the cheap question first: a scene that never asked to be
        // measured must not pay a walk of the frame record to find out
        if !reconciler::has_measures() && self.measures.borrow().is_empty() {
            return false;
        }
        let mut fired = false;
        let mut seen: Vec<String> = Vec::new();
        for (path, rect) in result.frames.measured() {
            seen.push(path.to_string());
            // a size probe hears the size alone: a view that moved and
            // kept its size has nothing new to tell it
            let heard = if path.ends_with(crate::layout::FRAME_SEGMENT) {
                *rect
            } else {
                Rect {
                    origin: Point::ZERO,
                    size: rect.size,
                }
            };
            let last = self.measures.borrow().get(path).copied();
            if last == Some(heard) {
                continue;
            }
            self.measures.borrow_mut().insert(path.to_string(), heard);
            // outside the borrow: the handler writes state, and the
            // write is the whole point
            fired |= reconciler::run_measure(path, heard);
        }
        self.measures
            .borrow_mut()
            .retain(|path, _| seen.iter().any(|kept| kept == path));
        fired
    }

    /// Settles each region that holds its offset in a BINDING, both
    /// ways, in one pass.
    ///
    /// One value is compared against what was last published to the
    /// binding, and that is the whole rule: whichever side differs from
    /// it is the side that moved.
    ///
    /// - The app wrote: the region goes there, clamped to the travel it
    ///   actually has, and the clamped value goes back — the app's
    ///   state and the region never disagree about where it is.
    /// - Nobody wrote: the wheel, a thumb or a reveal may have moved
    ///   the region, and the binding is told where it landed.
    ///
    /// `true` = an offset moved and the caller relayouts.
    /// A list whose rows measure themselves found a row ABOVE the glass
    /// at another height than it was counted at: the offset moves by the
    /// difference, so the rows the reader is looking at stay where they
    /// are while the geometry above them heals. `true` = an offset moved.
    fn apply_row_anchors(&self) -> bool {
        let mut moved = false;
        for cache in crate::viewport::row_caches() {
            let shift = cache.take_shift();
            if shift == 0.0 {
                continue;
            }
            let at = self.scroll_offset(&cache.path);
            self.set_scroll_offset(
                &cache.path,
                Point {
                    x: at.x,
                    y: (at.y + shift).max(0.0),
                },
            );
            moved = true;
        }
        moved
    }

    /// The lists that follow their tail: kept at the END while following,
    /// and told where the reader is. A region found where the list left
    /// it (or at the end) follows on to the new end as the content grows;
    /// one the reader scrolled away ends the follow, and its binding hears
    /// false; one the reader brought back to the end resumes it.
    fn apply_tail_follow(&self, result: &crate::layout::LayoutResult) -> bool {
        /// Within this of the end is at the end: a reader who scrolled
        /// back to the bottom by hand lands within a line of it.
        const AT_END: Px = 4.0;
        let mut moved = false;
        for region in &result.scrolls {
            let cache = crate::viewport::row_cache_if_any(&region.path);
            let Some(cache) = cache else { continue };
            let Some(following) = cache.follow.borrow().clone() else {
                continue;
            };
            let end = (region.content.height.round() - region.frame.size.height.round()).max(0.0);
            let at = self.scroll_offset(&region.path);
            let at_end = at.y >= end - AT_END;
            if following.wrappedValue() {
                let left_there = cache
                    .followed_to
                    .get()
                    .is_none_or(|left| (left - at.y).abs() < 0.5);
                if left_there || at_end {
                    if (at.y - end).abs() >= 0.5 {
                        self.set_scroll_offset(&region.path, Point { x: at.x, y: end });
                        moved = true;
                    }
                    cache.followed_to.set(Some(end));
                } else {
                    // the reader moved it: the tail is theirs to leave
                    cache.followed_to.set(None);
                    following.set(false);
                }
            } else if at_end {
                // back at the end by hand: the follow resumes
                cache.followed_to.set(Some(at.y));
                following.set(true);
            }
        }
        moved
    }

    fn apply_scroll_offsets(&self, result: &crate::layout::LayoutResult) -> bool {
        let mut moved = false;
        for region in &result.scrolls {
            let Some(commanded) = region.commanded else {
                continue;
            };
            let travel = |content: Px, extent: Px| (content.round() - extent.round()).max(0.0);
            let max_x = travel(region.content.width, region.frame.size.width);
            let max_y = travel(region.content.height, region.frame.size.height);
            let published = self.scroll_commands.borrow().get(&region.path).copied();
            let current = self.scroll_offset(&region.path);
            if published == Some(commanded) {
                // the app is holding a stale reading: the region moved
                // under it, and the binding hears where it landed
                if current != commanded {
                    self.scroll_commands
                        .borrow_mut()
                        .insert(region.path.clone(), current);
                    reconciler::run_scroll(&region.path, current);
                }
                continue;
            }
            // the app WROTE. A write is sovereign over anything still
            // in flight, exactly as the wheel is
            self.animator.borrow_mut().cancel_scroll(&region.path);
            let wanted = Point {
                x: commanded.x.clamp(0.0, max_x),
                y: commanded.y.clamp(0.0, max_y),
            };
            self.scroll_commands
                .borrow_mut()
                .insert(region.path.clone(), wanted);
            if wanted != current {
                self.set_scroll_offset(&region.path, wanted);
                moved = true;
            }
            // a value past the end comes home already clamped
            if wanted != commanded {
                reconciler::run_scroll(&region.path, wanted);
            }
        }
        moved
    }

    /// The FRAME-path pass: identical to the print one, but the printed
    /// tree's lines are not even formatted (printing is for people;
    /// frames are for pixels).
    fn frame_pass(&self, root: &impl View) -> NodeList {
        crate::stats::note_body_pass();
        crate::view::set_print(false);
        self.printless.set(true);
        let nodes = crate::stats::time(crate::stats::Stage::Pass, || self.render_pass(root));
        crate::view::set_print(true);
        nodes
    }

    /// Settle, then lay out — the headless twin of
    /// [`Runtime::display_frame`], for a probe or a test that wants the
    /// frames instead of the pixels.
    ///
    /// [`Runtime::layout`] alone does NOT run effects or tasks: it lays
    /// out what the last pass built. A screen whose data arrives through
    /// `.task` stays empty forever under a bare `layout` loop, which is
    /// exactly what a headless probe writes first.
    pub fn settled_layout(
        &self,
        root: &impl View,
        proposal: crate::layout::Proposal,
    ) -> crate::layout::LayoutResult {
        self.settle(root);
        self.layout(root, proposal)
    }

    /// Layout of the current frame: runs one pass (incremental — stable
    /// tree = zero bodies), expands the retained layout tree, and
    /// answers the proposal with the frames by identity.
    ///
    /// It lays out; it does not settle. Effects and tasks belong to
    /// [`Runtime::settle`] — see [`Runtime::settled_layout`] for the
    /// pair a probe wants.
    pub fn layout(
        &self,
        root: &impl View,
        proposal: crate::layout::Proposal,
    ) -> crate::layout::LayoutResult {
        let mut result = self.layout_once(root, proposal);
        // follow-ups, capped: a scroll target that CHANGED moves its
        // region's offset; a field's first `.auto_focus()` takes the
        // keyboard; a virtualized window that missed re-materializes
        // (its boundary re-runs on the next round). The cap is the
        // livelock guard — a broken row extent degrades to a blank
        // strip for a frame, never a hang. The wheel and a user blur
        // are never fought.
        for _ in 0..2 {
            let moved = self.apply_scroll_targets(&result)
                | self.apply_element_reveals(&result)
                | self.apply_scroll_offsets(&result)
                | self.apply_measures(&result)
                | self.apply_row_anchors()
                | self.apply_tail_follow(&result);
            // a member of a group that took the keyboard from one that
            // left did it INSIDE the layout: the frames it placed drew
            // the ring where the keyboard was
            let focused = self.sync_navigation_scope(&result)
                | self.apply_auto_focus(&result)
                | self.follow_selection(&result)
                | self.keyboard_inherited.take();
            // a miss measured on the round a target just moved is
            // spurious — it audited the PRE-jump offset; the relayout
            // below re-audits against the real one
            let missed = if moved {
                false
            } else {
                self.invalidate_window_misses(&result)
            };
            // a popover whose anchor scrolled out of view closes here
            // — one dismissal, one relayout, converged
            let orphaned = self.dismiss_orphaned_overlays(&result);
            if !moved && !focused && !missed && !orphaned {
                break;
            }
            result = self.layout_once(root, proposal);
        }
        result
    }

    /// Closes every popover whose anchor no longer intersects its clip
    /// (the row scrolled away). `true` = something closed and the
    /// caller relayouts.
    fn dismiss_orphaned_overlays(&self, result: &crate::layout::LayoutResult) -> bool {
        let mut closed = false;
        for overlay in &result.overlays {
            if !overlay.anchor_visible {
                closed |= reconciler::run_action(&format!("{}/#dismiss", overlay.path), 1);
            }
        }
        closed
    }

    /// A virtual window that failed to cover the visible band asks its
    /// nearest RETAINED boundary to re-run — walking prefixes of the
    /// region path finds it. `true` = something was invalidated and the
    /// next layout embeds a fresh pass.
    fn invalidate_window_misses(&self, result: &crate::layout::LayoutResult) -> bool {
        let mut any = false;
        for path in &result.misses {
            let mut probe = path.as_str();
            loop {
                if reconciler::is_retained(probe) {
                    motor::identity::invalidate(probe);
                    any = true;
                    break;
                }
                match probe.rfind('/') {
                    Some(cut) => probe = &probe[..cut],
                    None => break,
                }
            }
        }
        any
    }

    /// A dead field releases its input state. The EDITOR map is the
    /// truth: fields re-register on every pass they exist, so a caret,
    /// an auto-focus memory or the focus itself whose path has no
    /// editor belongs to an unmounted field. (The identity sweeps
    /// cannot see these — a field row owns no state and is no
    /// component boundary.) A field that left and came back is a first
    /// appearance again, and its `.auto_focus()` fires again: the
    /// memory left with it, deliberately.
    fn release_dead_input(&self) {
        // FIRST the migration, then the sweep: an input that moved must
        // take its caret and its once-per-identity memory with it, and
        // the retains below would have thrown both away
        self.follow_named_inputs();
        let restore = self.focus_returns.borrow_mut().sync(
            &reconciler::focus_returns(),
            self.focus.borrow().as_deref(),
            input_lives,
        );
        if let Some(path) = restore {
            self.hand_keyboard(&path, None);
        }
        self.carets
            .borrow_mut()
            .retain(|path, _| reconciler::has_editor(path));
        self.answered.borrow_mut().release_dead();
        // the app's own box counts as a live input too: it registers
        // itself every pass it renders, exactly like a field's editor
        let died = self
            .focus
            .borrow()
            .clone()
            .filter(|path| !input_lives(path));
        if let Some(dead) = died {
            *self.focus.borrow_mut() = None;
            // the keys a beat borrowed go home (`crate::loans`): a picker
            // that closed holding them hands them back to where they were
            let heir = self
                .loans
                .borrow()
                .heir(&dead, input_lives)
                .map(str::to_owned);
            if let Some(heir) = heir {
                self.hand_keyboard(&heir, None);
            } else {
                // a member of a group: the layout that comes next gives
                // the keyboard to the group, when the group is still there
                *self.group_orphan.borrow_mut() = self.group_root_of(&dead);
            }
        }
        self.loans.borrow_mut().settle(input_lives);
        self.sync_field_focus();
    }

    /// An input whose PATH died but whose NAME is still on screen moves
    /// house: the keyboard, the caret and the auto-focus memory follow
    /// it to wherever the tree put it.
    ///
    /// This is what makes a caret survive `⌘\`. A path carries
    /// positions — `#0`, `@First` — and wrapping a pane in a split
    /// shifts every one of them below it; the names an app wrote with
    /// `.id(…)` do not move. So when the held path is gone, the named
    /// projection of it is asked for the ONE live input that still
    /// wears that name, and the hold re-points there, in the same pass,
    /// before the frame is stamped. The box hears no focus event: as
    /// far as it knows it never lost the keyboard, which is the truth.
    ///
    /// What it cannot do, and no framework of this shape can: the
    /// component's own `State` below a re-parented branch is FRESH.
    /// Identity is the path, so a subtree that moves is a subtree that
    /// re-mounts (the SwiftUI rule for an `if` that swaps branches).
    /// Keep what must survive a re-parent ABOVE the branch that moves.
    fn follow_named_inputs(&self) {
        let held = self.focus.borrow().clone();
        if let Some(path) = held {
            // an open alert holding the keys is alive too, and must not
            // be "followed" into a field that happens to wear its name
            if !input_lives(&path) {
                let chain = motor::identity::named_chain(&path);
                if let Some(moved) = reconciler::input_by_chain(&chain, false) {
                    *self.focus.borrow_mut() = Some(moved.clone());
                    // the same field at a new path: it never lost the
                    // keyboard, so it hears no word of it either
                    let mut heard = self.focus_heard.borrow_mut();
                    if heard.0.as_deref() == Some(path.as_str()) {
                        heard.0 = Some(moved.clone());
                    }
                    drop(heard);
                    self.follow_caret(&path, &moved);
                }
            }
        }
        // a field that moved keeps its caret even when it is not the
        // one holding the keyboard — the column is the field's memory,
        // not the focus's
        let orphans: Vec<String> = self
            .carets
            .borrow()
            .keys()
            .filter(|path| !reconciler::has_editor(path))
            .cloned()
            .collect();
        for path in orphans {
            let chain = motor::identity::named_chain(&path);
            if let Some(moved) = reconciler::input_by_chain(&chain, true) {
                self.follow_caret(&path, &moved);
            }
        }
    }

    /// Moves one input's retained memory from a dead path to a live
    /// one. The destination wins if it already has some: a field that
    /// is really on screen is more truthful than a ghost.
    fn follow_caret(&self, from: &str, to: &str) {
        if from == to {
            return;
        }
        let mut carets = self.carets.borrow_mut();
        if let Some(state) = carets.remove(from) {
            carets.entry(to.to_string()).or_insert(state);
        }
        drop(carets);
        self.answered.borrow_mut().follow(from, to);
        self.loans.borrow_mut().follow(from, to);
    }

    /// A field's own ask for the keyboard, answered once. The first
    /// appearance takes it only when nobody holds it; a beat is an intent
    /// of the app's and takes it from whoever does — the box's rule, the
    /// same words — and BORROWS it: whoever held the keys gets them back
    /// when the field leaves still holding them (`crate::loans`). `true`
    /// when the keyboard moved.
    fn claim_auto_focus(&self, path: &str, ask: crate::layout::AutoFocus) -> bool {
        use crate::layout::AutoFocus;
        let fresh = match ask {
            AutoFocus::Off => return false,
            AutoFocus::First => self.answered.borrow_mut().first(path),
            AutoFocus::Beat(beat) | AutoFocus::Selecting(beat) => {
                self.answered.borrow_mut().beat(path, beat)
            }
        };
        if !fresh {
            return false;
        }
        // a field that wears a `Beat` asks the beat too: the newest ring
        // answered is kept THERE, so a field that left and came back —
        // new to this memory — does not answer a ring again, and two
        // fields that wear one beat answer a ring once between them
        if let AutoFocus::Beat(ring) | AutoFocus::Selecting(ring) = ask
            && let Some(answered) = reconciler::field_answered(path)
        {
            if answered.get() >= ring {
                return false;
            }
            answered.set(ring);
        }
        let beat = matches!(ask, AutoFocus::Beat(_) | AutoFocus::Selecting(_));
        let free = if beat {
            self.focus.borrow().as_deref() != Some(path)
        } else {
            self.focus.borrow().is_none()
        };
        if free {
            let lender = self.focus.borrow().clone();
            if let (true, Some(lender)) = (beat, lender) {
                self.loans.borrow_mut().lend(path, &lender);
            }
            self.focus(path);
        }
        // a selecting beat selects whether it moved the keys or found them
        // here: the summon means "replace what the field holds"
        if matches!(ask, AutoFocus::Selecting(_)) && self.focus.borrow().as_deref() == Some(path) {
            self.select_all_in(path);
            return true;
        }
        free
    }

    /// Selects the whole text of the field at `path` — the caret state the
    /// field keeps, moved by the field's own editor.
    fn select_all_in(&self, path: &str) {
        let mut state = self.carets.borrow().get(path).copied().unwrap_or_default();
        let _ = reconciler::run_editor(path, EditCommand::SelectAll, &mut state);
        self.carets.borrow_mut().insert(path.to_string(), state);
        // a press still sweeping this field would pull the caret back to
        // the hand and keep only the text before it: the sweep holds still
        if self.interaction.borrow().field_drag.as_deref() == Some(path) {
            self.field_sweep_held.set(true);
        }
        self.frame_asked.set(true);
    }

    /// Focuses the first field whose ask is new — once per appearance for
    /// `.auto_focus()` (a blur is final while the field stays), once per
    /// beat for `.auto_focus_beat` — then the boxes' beats. An alert that
    /// just opened comes before all of them.
    fn apply_auto_focus(&self, result: &crate::layout::LayoutResult) -> bool {
        // An alert takes the keyboard the pass it opens, from whoever
        // holds it, and on LOAN (`crate::loans`): answering it gives the
        // keys back, so the editor that held them before the ask holds
        // them after, caret and all, without a click. It holds them
        // ITSELF — its content is words and buttons — which is what keeps
        // a stroke from typing into the file under an unsaved-work ask.
        // Once per opening: the memory lives as long as the alert does.
        for overlay in &result.overlays {
            if !matches!(overlay.surface, crate::layout::OverlaySurface::Alert(_)) {
                continue;
            }
            if !self.answered.borrow_mut().alert(&overlay.path) {
                continue;
            }
            let lender = self.focus.borrow().clone();
            let inside = lender.as_deref().is_some_and(|held| {
                held.strip_prefix(overlay.path.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            });
            if inside {
                continue;
            }
            // a modal question also closes what floated over the page — a
            // palette, a dropdown, a menu, a tooltip — the way a system
            // alert closes the menus: nothing transient stands beside the
            // ask, or stays clickable above its floor. Their own dismissal
            // runs (a previewed theme is restored), and the keys a closing
            // query held go home through the loan chain below
            self.dismiss_all_overlays();
            if let Some(lender) = lender {
                self.loans.borrow_mut().lend(&overlay.path, &lender);
            }
            self.focus(&overlay.path);
            return true;
        }
        for field in &result.fields {
            if result.focus_scope.is_some()
                && !result.focus_order[result.focus_floor..]
                    .iter()
                    .any(|stop| stop.path.as_ref() == field.path)
            {
                continue;
            }
            if self.claim_auto_focus(&field.path, field.auto_focus) {
                // This layout has retained the field's geometry. Reveal the
                // focused caret now, before the first frame or keystroke.
                self.reveal_caret(&field.path);
                return true;
            }
        }
        // A custom box's auto-focus is KEYED: each new beat is one explicit
        // app intent — "opening a file hands the editor the keyboard" — so
        // unlike a field's it TAKES the keyboard from whoever holds it (the
        // tree row that opened the file is exactly who must lose the keys).
        // Each (box, beat) fires once, so the user can focus away and stay
        // away until the app beats again.
        for placement in &result.customs {
            if result.focus_scope.is_some()
                && !result.focus_order[result.focus_floor..]
                    .iter()
                    .any(|stop| stop.path.as_ref() == placement.path)
            {
                continue;
            }
            // an overlay island shares its box's element: the keyboard goes
            // to the box, never to the island
            if placement.overlay {
                continue;
            }
            let Some(beat) = placement.element.auto_focus_beat() else {
                continue;
            };
            if !self.answered.borrow_mut().beat(&placement.path, beat) {
                continue;
            }
            if self.focus.borrow().as_deref() != Some(placement.path.as_str()) {
                // a box that BORROWS (`CustomView::borrow_focus`) — a menu's
                // keys, a picker's — hands them home when it leaves still
                // holding them, as a field's beat does (`crate::loans`)
                let lender = self.focus.borrow().clone();
                if placement.element.borrows_focus()
                    && let Some(lender) = lender
                {
                    self.loans.borrow_mut().lend(&placement.path, &lender);
                }
                self.focus_via(&placement.path, Some(placement));
                return true;
            }
        }
        false
    }

    fn layout_once(
        &self,
        root: &impl View,
        proposal: crate::layout::Proposal,
    ) -> crate::layout::LayoutResult {
        self.layout_once_with(root, proposal, false, true).0
    }

    /// One layout pass, optionally with the Dom capture riding it.
    fn layout_once_with<R: View>(
        &self,
        root: &R,
        proposal: crate::layout::Proposal,
        dom: bool,
        collect_display: bool,
    ) -> (crate::layout::LayoutResult, Option<crate::dom::DomNode>) {
        // the chrome reads its tokens at placement: this runtime's theme
        // must be the thread's before the walk
        self.enter_theme();
        // every call walks measure+place (the stable-root shortcut
        // skips BODIES, not geometry) — so every call counts
        crate::stats::note_layout_pass();
        // the window's size, BEFORE the pass: a body that reads it is due
        // in this very frame, not in the one after — no body lays out a
        // window it has never seen
        self.note_viewport(proposal);
        // a binding a write reached — a bound text, a split's seam — is
        // read again where the layout meets it, and the measures kept
        // above it were by the old value: every layout clears them, not
        // only a frame's, so a probe's bare `layout` after a drag sees
        // the seam where the hand left it
        for key in crate::bind::settle_dirty() {
            reconciler::clear_measures_above(&key);
        }
        // STABLE boundary-root frame (hover, wheel, blink, the
        // post-settle layout): nothing dirty, same theme, retained
        // root — the walk would be all-skip and emit exactly ONE
        // reference; synthesize the reference and skip the whole pass.
        // Any other situation walks the real pass.
        let stable_root = self.stable_boundary(std::any::TypeId::of::<R>());
        let tree = match stable_root {
            Some(path) => {
                // the observable contract holds: THIS frame ran zero bodies
                reconciler::note_stable_frame();
                {
                    let slot = reconciler::slot_of(&path);
                    crate::layout::LayoutNode::BoundaryRef {
                        path: Rc::from(path.as_str()),
                        slot,
                        hints: Default::default(),
                    }
                }
            }
            None => {
                let mut nodes = self.frame_pass(root);
                let mut roots = nodes.take_layout();
                if roots.len() == 1 {
                    roots.remove(0)
                } else {
                    crate::layout::LayoutNode::Stack {
                        axis: crate::layout::Axis::Vertical,
                        spacing: 0.0,
                        align: crate::layout::CrossAlign::Start,
                        children: roots,
                        hints: Default::default(),
                        action: None,
                    }
                }
            }
        };
        // layout walks the retention IN PLACE (`BoundaryRef` resolves
        // on-the-fly) and frame state rides in the ENV — no frame
        // clones any tree
        let interaction = self.interaction.borrow().clone();
        let focus = self.focus.borrow().clone();
        let carets = self.carets.borrow();
        let stamp = crate::layout::FrameStamp {
            interaction: &interaction,
            focus: focus.as_deref(),
            carets: &carets,
            caret_visible: self.caret_phase.get().visible(),
            focus_visible: self.focus_visible.get(),
        };
        self.cache.begin_frame();
        crate::layout::set_overlay_layers(self.overlay_layers.get());
        crate::layout::set_thumb_layers(self.thumb_layers.get());
        // the animator's sweep clock follows PLACES, not ticks — this
        // pass's touches mark who is still mounted. A pass whose
        // proposal CHANGED is a resize: geometry moved because the
        // window did, and that is not an animation — retargets snap.
        // an inset change is a resize too: the keyboard rising moves
        // geometry because the window did, and nothing wobbles for it
        let insets = self.frame_insets();
        let resized =
            self.last_proposal.get() != Some(proposal) || self.last_insets.get() != insets;
        self.last_proposal.set(Some(proposal));
        self.last_insets.set(insets);
        {
            let mut animator = self.animator.borrow_mut();
            animator.note_place();
            animator.set_snap_retargets(resized);
        }
        let offsets = self.scroll_offsets.borrow();
        let dialogs = self.dialog_frames.borrow();
        let env = LayoutEnv {
            text: &*self.text,
            images: &*self.images,
            cache: &self.cache,
            scroll_offsets: &offsets,
            font: FontSpec::DEFAULT,
            line_height: None,
            text_align: None,
            direction: self.layout_direction(),
            flips: false,
            stamp,
            animator: Some(&self.animator),
            anim: None,
            live: None,
            overlay_bounds: self.overlay_bounds.get(),
            dialog_frames: Some(&dialogs),
            scale: self.device_scale.get(),
            touch: self.touch_modality.get(),
            accessibility: self.accessibility.borrow().enabled,
        };
        let stage = if dom {
            crate::stats::Stage::Capture
        } else {
            crate::stats::Stage::Layout
        };
        let (result, scene) = crate::stats::time(stage, || {
            if dom {
                let (result, scene) =
                    crate::layout::layout_dom(&tree, proposal, env, collect_display);
                (result, Some(scene))
            } else {
                // Paranoid cross-checks preserve the runtime's public choice:
                // probes keep offscreen words; shells request the cut.
                let drop = self.drops_unseen.get();
                (
                    crate::layout::layout_placing(&tree, proposal, env, insets, !drop),
                    None,
                )
            }
        });
        crate::stats::note_display(result.display.len());
        drop(offsets);
        drop(dialogs);
        drop(carets);
        // `clone_from`, not a fresh clone: the tables keep their capacity
        // from frame to frame, and the paths inside keep their buffers
        self.last_hits.borrow_mut().clone_from(&result.hits);
        self.last_sites.borrow_mut().clone_from(&result.sites);
        self.last_hover_sensitive
            .borrow_mut()
            .clone_from(&result.hover_sensitive);
        self.last_sensitive_groups
            .borrow_mut()
            .clone_from(&result.sensitive_groups);
        self.last_scrolls.borrow_mut().clone_from(&result.scrolls);
        self.last_modal_floor.set(result.modal_floor);
        let held = self.focused();
        let lost_control = held.as_deref().is_some_and(|path| {
            self.last_focus_order
                .borrow()
                .iter()
                .any(|stop| stop.path.as_ref() == path)
                && !result
                    .focus_order
                    .iter()
                    .any(|stop| stop.path.as_ref() == path)
        });
        if lost_control {
            // a group is ONE stop: when the member under the keyboard goes
            // and the group stays, the keyboard stays in the group
            let heir = held
                .as_deref()
                .and_then(|path| self.group_root_of(path))
                .and_then(|root| group_heir(&root, &result));
            match heir {
                Some(path) => {
                    self.focus(&path);
                    self.keyboard_inherited.set(true);
                }
                None => {
                    self.blur();
                }
            }
        }
        // the member that died in the render before this layout — a day
        // that can no longer be chosen is no input at all — left the name
        // of its group behind
        let orphan = self.group_orphan.borrow_mut().take();
        if self.focus.borrow().is_none()
            && let Some(path) = orphan.and_then(|root| group_heir(&root, &result))
        {
            self.focus(&path);
            self.keyboard_inherited.set(true);
        }
        self.last_fields.borrow_mut().clone_from(&result.fields);
        self.last_focus_order
            .borrow_mut()
            .clone_from(&result.focus_order);
        self.last_focus_groups
            .borrow_mut()
            .clone_from(&result.focus_groups);
        self.last_focus_floor.set(result.focus_floor);
        self.accessibility
            .borrow_mut()
            .update(&result.accessibility);
        self.last_splits.borrow_mut().clone_from(&result.splits);
        self.last_customs.borrow_mut().clone_from(&result.customs);
        self.last_hosts.borrow_mut().clone_from(&result.hosts);
        self.last_overlays.borrow_mut().clone_from(&result.overlays);
        self.forget_answered_alerts(&result.overlays);
        self.dialog_geometry
            .sync(result.overlays.iter().filter_map(|overlay| {
                if let crate::layout::OverlaySurface::Window(spec) = &overlay.surface {
                    spec.geometry
                        .as_ref()
                        .map(|controller| (overlay.path.as_str(), controller))
                } else {
                    None
                }
            }));
        self.last_tooltips.borrow_mut().clone_from(&result.tooltips);
        self.last_menus.borrow_mut().clone_from(&result.menus);
        self.last_drag_sources
            .borrow_mut()
            .clone_from(&result.drag_sources);
        self.last_drops.borrow_mut().clone_from(&result.drops);
        self.last_drag_regions
            .borrow_mut()
            .clone_from(&result.drag_regions);
        self.last_control_regions
            .borrow_mut()
            .clone_from(&result.control_regions);
        self.last_thumbs.borrow_mut().clone_from(&result.thumbs);
        // an applied-target memory whose region left the scene goes
        // with it — live regions keep theirs (the wheel stays sovereign)
        self.scroll_targets
            .borrow_mut()
            .retain(|path, _| result.scrolls.iter().any(|region| region.path == *path));
        (result, scene)
    }

    /// Forces every body (drops the retention before the pass) — the
    /// test oracle: incremental must print byte-for-byte what full
    /// prints.
    pub fn render_full(&self, root: &impl View) -> String {
        reconciler::clear();
        self.render(root)
    }

    /// A full frame down to the bitmap: layout at the viewport's exact
    /// proposal and rasterization of the display list — what the
    /// platform backend blits to the window.
    #[cfg(feature = "canvas")]
    pub fn paint(&self, root: &impl View, size: crate::layout::Size) -> crate::raster::Bitmap {
        self.paint_at_scale(root, size, 1)
    }

    /// [`Runtime::paint`] at retina: layout in logical points, bitmap
    /// in physical pixels (`size × scale`).
    #[cfg(feature = "canvas")]
    pub fn paint_at_scale(
        &self,
        root: &impl View,
        size: crate::layout::Size,
        scale: usize,
    ) -> crate::raster::Bitmap {
        // the pass paints for THIS screen: a box that snaps to the
        // pixel grid reads the same number the rasterizer will use
        self.set_device_scale(scale as Px);
        let result = self.layout(root, crate::layout::Proposal::exact(size));
        crate::raster::rasterize_with(
            &result.display,
            (size.width.round() as usize) * scale,
            (size.height.round() as usize) * scale,
            scale,
            crate::layout::Color::WHITE,
            &*self.text,
            &*self.images,
        )
    }

    /// Drains registered effects (`onReceive`, `onChange`, `query`).
    /// Returns whether any of them observed a change.
    pub fn pump(&self) -> bool {
        let ctx = self.ctx.borrow().clone();
        // what the effects read while asked is filed as theirs: a write
        // to it is a reason to ask them again, and a write to anything
        // else is not
        motor::identity::begin_effects(self.pump_fresh.replace(false));
        // Every mounted effect must observe this pass. Short-circuiting after
        // the first change can starve later mounts/tasks once the tree is quiet.
        let mut changed = false;
        for effect in &*effects::take() {
            changed |= effect(&ctx);
        }
        motor::identity::end_effects();
        changed
    }

    /// Puts a future on the engine's queue. It runs on the next turn —
    /// never inside this call — and whatever it writes into `State`
    /// reaches the scene through the ordinary invalidation.
    ///
    /// The handle OWNS the task: drop it and the task is cancelled.
    /// `.task()` on a view is the front door; this is the raw one, for
    /// a shell or an app that owns the lifetime itself.
    #[must_use = "a dropped Spawned cancels its task — call detach() to let it run alone"]
    pub fn spawn(
        &self,
        future: impl std::future::Future<Output = ()> + 'static,
    ) -> motor::task::Spawned {
        motor::task::spawn(future)
    }

    /// Polls every task that is ready. The frame path calls it at the
    /// top of each cycle, so a result that landed since the last turn
    /// is already state by the time the bodies run.
    pub fn poll_tasks(&self) -> bool {
        motor::task::poll_ready()
    }

    /// Installs how the shell asks itself for a turn when a task wakes
    /// from somewhere else — another thread on the desktop, a browser
    /// callback on the web. Without it a resolved task waits for the
    /// next event.
    pub fn set_wake_hook(&self, hook: std::sync::Arc<dyn Fn() + Send + Sync>) {
        motor::task::set_wake_hook(hook);
    }

    /// The views `set()` dirtied since the last drain — the fine
    /// invalidation (whoever READ the written dependency), by identity
    /// path, scoped to this runtime's root.
    pub fn take_dirty(&self) -> Vec<String> {
        match self.last_root.borrow().as_deref() {
            Some(root) => motor::identity::take_dirty_matching(root),
            None => motor::identity::take_dirty(),
        }
    }

    /// Drop the draw commands no pixel can show — what a SHELL asks for.
    ///
    /// A page that scrolls places every row it holds, and a list of two
    /// hundred rows shows ten. With this on, a command outside the clip it
    /// stands under is not drawn: the list holds what the glass can show,
    /// and the rows under the fold stay in the geometry
    /// ([`LayoutResult::scrolls`], [`LayoutResult::frames`]). A shell
    /// presents the list and never reads it, so every shell of the house
    /// turns this on for the runtime it mounts.
    ///
    /// Off — the default — the list holds every command. That is what a
    /// PROBE wants: a test that asks "does this page say X" reads the words
    /// off the list, whatever the height of the window it laid out in.
    ///
    /// [`LayoutResult::scrolls`]: crate::layout::LayoutResult::scrolls
    /// [`LayoutResult::frames`]: crate::layout::LayoutResult::frames
    pub fn drop_unseen(&self) {
        self.drops_unseen.set(true);
    }

    /// Instrumentation: the bodies the last [`Runtime::render`] ran —
    /// the proof of incrementality (the rest came from the cache).
    pub fn body_runs(&self) -> Vec<String> {
        reconciler::last_body_runs()
    }

    /// Render → pump → re-render until the tree is stable (max 8 cycles).
    /// Stable = printed tree still, no effect observed a change, and no
    /// view dirty. The dirt check PEEKS without draining — pending dirt
    /// is input for the next pass, not for the loop.
    pub fn render_stable(&self, root: &impl View) -> String {
        let mut previous = String::new();
        self.pump_fresh.set(true);
        for _ in 0..8 {
            // what a task resolved since the last turn is state BEFORE
            // the bodies read it
            self.poll_tasks();
            let printed = self.render(root);
            // pump first: side effects fired by THIS render's onAppear
            // nodes must be observed before declaring the tree stable
            let observed_change = crate::stats::time(crate::stats::Stage::Pump, || self.pump());
            // whoever stopped being declared stops running
            self.sweep_tasks();
            if printed == previous
                && !observed_change
                && !self.has_pending_dirty()
                && !motor::task::has_ready()
            {
                return printed;
            }
            previous = printed;
        }
        previous
    }

    /// The FRAME-path [`Runtime::render_stable`]: settles WITHOUT
    /// building the printed tree (printing is for people; frames are
    /// for pixels). Stable = the pass left NOTHING behind: no effect
    /// observed a change and no view is dirty — bodies having run asks
    /// for no confirmation (a pass with no new dirt produced a
    /// consistent tree by definition; the next pass would be all-skip).
    pub fn settle<R: View>(&self, root: &R) {
        crate::stats::time(crate::stats::Stage::Settle, || {
            // the frame that was asked for is this one. A request made
            // DURING the settle — a pump that scrolls, a task that asks —
            // raises the flag again, and costs one more frame, never one
            // less.
            let asked = self.frame_asked.replace(false);
            let asked = FRAME_REQUESTED.with(|flag| flag.replace(false)) || asked;
            self.pump_fresh.set(true);
            // the tasks land first, whatever follows: a wake made one
            // ready, and what it writes is a reason below
            self.poll_tasks();
            if !asked && self.settle_is_quiet(std::any::TypeId::of::<R>()) {
                // Nothing could have moved a body: no write since the last
                // settled pass, nothing dirty, no task ready, the theme and
                // the environment still, the insets where they were. A
                // blink, a pointer, a wheel and a window callback land
                // here — and a pass over a quiet tree is all-skip, zero
                // bodies, yet it swept every owner and asked every effect.
                // The frame still lays out: the stamp (hover, focus, caret)
                // and the scroll offsets are the layout's, not a body's.
                crate::stats::note_settle_skipped();
                if crate::paranoid::on(crate::paranoid::SETTLE) {
                    self.assert_quiet_settle(root);
                }
                return;
            }
            for _ in 0..8 {
                self.settled_epoch.set(motor::identity::scene_epoch());
                // the same order as the print path: a task that resolved
                // writes its state, then the pass reads it
                self.poll_tasks();
                self.frame_pass(root);
                let observed_change = crate::stats::time(crate::stats::Stage::Pump, || self.pump());
                self.sweep_tasks();
                if !observed_change && !self.has_pending_dirty() && !motor::task::has_ready() {
                    return;
                }
            }
        })
    }

    /// Could a pass change anything? False when something was written
    /// since the last settled pass, a view is dirty, a task is ready, the
    /// theme or the environment moved, the insets moved, no pass ever ran,
    /// the last pass rendered ANOTHER root view (a probe's second surface
    /// has bodies of its own to run), or the root is no retained boundary
    /// at all — a root of plain views is rebuilt by every pass, its tasks
    /// and effects declared anew each time, and only a pass can see what
    /// the new value declares — the reasons a body re-runs for, read
    /// without a walk.
    fn settle_is_quiet(&self, root: std::any::TypeId) -> bool {
        self.last_root.borrow().is_some()
            && self.last_root_type.get() == Some(root)
            && self
                .root_boundary
                .borrow()
                .as_deref()
                .is_some_and(reconciler::is_retained)
            && motor::identity::scene_epoch() == self.settled_epoch.get()
            && !motor::task::has_ready()
            && crate::theme::version() == self.theme_version.get()
            && code_version() == self.code_version.get()
            && crate::provenance::overrides_version() == self.overrides_version.get()
            && !self.env_moved.get()
            && self.last_insets.get() == self.frame_insets()
            && !self.has_pending_dirty()
    }

    /// `BUNNY_PARANOID=settle`: the round the quiet settle skipped is run
    /// anyway, and must come out empty — no body ran, no effect observed a
    /// change, nothing dirty, nothing fell.
    fn assert_quiet_settle(&self, root: &impl View) {
        let retained = reconciler::retained_snapshot();
        // the check's own pass counts for nobody
        let counted = crate::stats::snapshot();
        self.frame_pass(root);
        crate::stats::restore(counted);
        let ran = reconciler::last_body_runs();
        assert!(
            ran.is_empty(),
            "a quiet settle skipped a pass that ran bodies: {ran:?}"
        );
        let observed_change = self.pump();
        assert!(
            !observed_change,
            "a quiet settle skipped a pump that observed a change"
        );
        self.sweep_tasks();
        assert!(
            !self.has_pending_dirty(),
            "a quiet settle left a view dirty"
        );
        assert!(
            retained.is_current(),
            "a quiet settle changed the live entries"
        );
    }

    /// Whoever stopped being declared stops running — the `.task` cells of
    /// views that left this pass's root.
    fn sweep_tasks(&self) {
        let root = self.last_root.borrow();
        effects::sweep_tasks(root.as_deref().unwrap_or(""));
    }

    /// The boundary a stable frame lays out with no pass: nothing is
    /// dirty, the theme and the environment did not move, and the root
    /// boundary of the last pass is still retained. Such a pass would
    /// skip the root, run no body and produce exactly this reference.
    fn stable_boundary(&self, root: std::any::TypeId) -> Option<String> {
        (self.last_root_type.get() == Some(root)
            && crate::theme::version() == self.theme_version.get()
            && code_version() == self.code_version.get()
            && crate::provenance::overrides_version() == self.overrides_version.get()
            && !self.env_moved.get()
            && !self.has_pending_dirty())
        .then(|| self.root_boundary.borrow().clone())
        .flatten()
        .filter(|path| reconciler::is_retained(path))
    }

    fn has_pending_dirty(&self) -> bool {
        match self.last_root.borrow().as_deref() {
            Some(root) => motor::identity::has_dirty_matching(root),
            None => false,
        }
    }
}

thread_local! {
    /// A task asked for a frame ([`request_frame`]). A task holds no
    /// runtime, so the flag is the thread's; the next settle lowers it.
    static FRAME_REQUESTED: Cell<bool> = const { Cell::new(false) };
}

/// Asks the scene on this thread for a frame. A task calls it after it
/// changed something the engine cannot see: data in a shared cell that an
/// app box reads when it paints. A `State` or a `Store` write never needs
/// it.
pub fn request_frame() {
    FRAME_REQUESTED.with(|flag| flag.set(true));
}

thread_local! {
    /// How many times the code of the views changed on this thread.
    static CODE_VERSION: Cell<u64> = const { Cell::new(0) };
}

/// Says that the code of the views changed while the app runs — a hot
/// reload loaded a new build of the app next to the old one. The next
/// pass of every runtime on this thread runs every body again, with the
/// new code, and the state stays: a `State` keeps its value, a
/// `view_model` its model, a `.task` keeps running. An edit that moved
/// lines keeps the `.task` and `.on_change` slots too.
///
/// What the old code already started keeps the old code: a running
/// task, a closure a state holds.
pub fn code_changed() {
    CODE_VERSION.with(|version| version.set(version.get() + 1));
    motor::identity::code_changed();
}

fn code_version() -> u64 {
    CODE_VERSION.with(Cell::get)
}

/// What the engine retains, counted — the sizes of every table that
/// outlives a frame. [`Runtime::retained_counts`] fills it; a shell
/// prints it on its tape every few seconds (`K` lines), and a soak test
/// asserts that nothing in it grows while the scene stands still.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RetainedCounts {
    /// Boundaries the reconciler retains.
    pub boundaries: usize,
    /// Trees waiting for the idle to be freed.
    pub graveyard: usize,
    /// Trees a re-run replaced, waiting with them.
    pub replaced: usize,
    /// Click keys of entries that left, waiting to be taken out.
    pub buried_actions: usize,
    /// Bindings that read for themselves, alive.
    pub bindings_live: usize,
    /// Bindings retired, waiting to be taken out.
    pub bindings_retired: usize,
    pub dom_nodes: usize,
    pub dom_bindings: usize,
    pub dom_bindings_waiting: usize,
    pub dom_groups: usize,
    pub dom_groups_waiting: usize,
    pub dom_template_members: usize,
    pub dom_graveyard: usize,
    /// The identity register's tables.
    pub identity_owners: usize,
    pub identity_reads: usize,
    pub identity_readers: usize,
    pub identity_view_bindings: usize,
    pub identity_binding_reads: usize,
    pub identity_dirty: usize,
    pub identity_dirty_bindings: usize,
    pub identity_anchors: usize,
    pub identity_effect_cells: usize,
    pub identity_leaving: usize,
    pub identity_retired: usize,
    pub identity_seqs: usize,
    /// Dependencies the effects read on the last settle.
    pub identity_effect_readers: usize,
    /// Dependencies some box reads when it paints.
    pub identity_paint_readers: usize,
    /// Boxes a write reached since the last frame.
    pub identity_dirty_paints: usize,
    /// Writes since launch that reached nothing — a poller landing the
    /// same answer, a value nobody shows.
    pub unreached_writes: usize,
    /// Body runs waiting for a drain — the Dom frame takes them; a
    /// pixel shell must drain them too, or they stand for ever.
    pub frame_runs: usize,
    /// Kept pictures of `.cached` boxes.
    pub pictures: usize,
    /// Text measurements the cache holds.
    pub measures: usize,
    /// The live tables: the doors the last placements registered.
    pub live_actions: usize,
    pub live_copies: usize,
    pub live_editors: usize,
    pub live_scrolls: usize,
    pub live_customs: usize,
    pub live_slots: usize,
    /// `.task` cells the effects watch.
    pub tasks: usize,
    /// Futures on the engine's queue.
    pub tasks_pending: usize,
    /// Sleepers with a deadline.
    pub timers: usize,
    pub anim_entries: usize,
    pub anim_scrolls: usize,
    pub anim_loops: usize,
    pub live_ledger: usize,
    pub scroll_offsets: usize,
    pub scroll_targets: usize,
    pub carets: usize,
    pub icon_rasters: usize,
    pub icon_traces: usize,
}

impl std::fmt::Display for RetainedCounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "boundaries {} (+{} to free, +{} trees replaced, +{} click keys) · bindings live {} ({} retired) · dom nodes {} · dom bindings {} (+{} to unpick) · groups {} (+{} to unpick) · template members {} · graveyard {} · identity owners {} reads {} readers {} view-bindings {} binding-reads {} dirty {} dirty-bindings {} anchors {} effect-cells {} leaving {} retired {} seqs {} effect-readers {} paint-readers {} dirty-paints {} unreached-writes {} · frame runs {} · pictures {} · measures {} · live actions {} copies {} editors {} scrolls {} customs {} slots {} · tasks {} pending {} timers {} · anim {} scrolls {} loops {} · ledger {} · scroll offsets {} targets {} · carets {} · icons {} traces {}",
            self.boundaries,
            self.graveyard,
            self.replaced,
            self.buried_actions,
            self.bindings_live,
            self.bindings_retired,
            self.dom_nodes,
            self.dom_bindings,
            self.dom_bindings_waiting,
            self.dom_groups,
            self.dom_groups_waiting,
            self.dom_template_members,
            self.dom_graveyard,
            self.identity_owners,
            self.identity_reads,
            self.identity_readers,
            self.identity_view_bindings,
            self.identity_binding_reads,
            self.identity_dirty,
            self.identity_dirty_bindings,
            self.identity_anchors,
            self.identity_effect_cells,
            self.identity_leaving,
            self.identity_retired,
            self.identity_seqs,
            self.identity_effect_readers,
            self.identity_paint_readers,
            self.identity_dirty_paints,
            self.unreached_writes,
            self.frame_runs,
            self.pictures,
            self.measures,
            self.live_actions,
            self.live_copies,
            self.live_editors,
            self.live_scrolls,
            self.live_customs,
            self.live_slots,
            self.tasks,
            self.tasks_pending,
            self.timers,
            self.anim_entries,
            self.anim_scrolls,
            self.anim_loops,
            self.live_ledger,
            self.scroll_offsets,
            self.scroll_targets,
            self.carets,
            self.icon_rasters,
            self.icon_traces,
        )
    }
}

/// Why a scene needs a frame. See [`Runtime::frame_need`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameNeed {
    /// [`Runtime::request_frame`], [`request_frame`], or an engine door
    /// that moves what the frame shows: a programmatic scroll, a focus
    /// move, new overlay bounds, a dialog frame, a device scale.
    pub asked: bool,
    /// A view read a value that was written.
    pub dirty: bool,
    /// A `State` or a `Store` was written and the write REACHED the scene:
    /// a view, a binding or an effect read it. A write nobody read is no
    /// reason — the same value landed by a poller, a number nobody shows.
    pub wrote: bool,
    /// A write reached a value an app box reads when it paints: the box
    /// shows something new, the scene around it does not.
    pub paints: bool,
    /// The theme moved.
    pub theme: bool,
    /// The code of the views changed ([`code_changed`]).
    pub code: bool,
    /// The override table moved ([`crate::provenance::set_overrides`]).
    pub overrides: bool,
    /// The environment moved.
    pub environment: bool,
    /// The safe area or the keyboard inset moved.
    pub insets: bool,
    /// A webview handle holds a command the shell did not spend.
    pub webview: bool,
    /// A write reached a node that reads for itself ([`crate::bind`]).
    pub bindings: bool,
}

impl FrameNeed {
    /// Is a box's paint the ONLY reason? Then a shell that layers overlays
    /// repaints them alone, and draws no frame.
    pub fn only_paints(self) -> bool {
        self.paints
            && !FrameNeed {
                paints: false,
                ..self
            }
            .any()
    }

    pub fn any(self) -> bool {
        self.asked
            || self.dirty
            || self.wrote
            || self.paints
            || self.theme
            || self.code
            || self.overrides
            || self.environment
            || self.insets
            || self.webview
            || self.bindings
    }
}

/// The member of `group` the keyboard enters on: the checked one — the
/// segment that is chosen, the tab that is shown, the row of the current
/// choice — or the first.
fn group_entry(order: &[crate::layout::FocusStop], group: crate::layout::FocusGroup) -> usize {
    let end = group.end.min(order.len());
    (group.start..end)
        .find(|&index| {
            order[index]
                .control
                .is_some_and(|state| state.checked == Some(true))
        })
        .unwrap_or(group.start)
}

/// What the members of `group` stand under: the path they share, cut at
/// the end of a segment. It names the group from one layout to the next,
/// while its members come and go. A group of one member is named by what
/// that member stands under.
fn group_root(
    order: &[crate::layout::FocusStop],
    group: crate::layout::FocusGroup,
) -> Option<&str> {
    let end = group.end.min(order.len());
    if group.start >= end {
        return None;
    }
    let (first, last) = (
        order[group.start].path.as_ref(),
        order[end - 1].path.as_ref(),
    );
    let shared = first
        .bytes()
        .zip(last.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    // the cut is at a `/`, which is one byte: it never falls inside a character
    let cut = first.as_bytes()[..shared]
        .iter()
        .rposition(|byte| *byte == b'/')?;
    Some(&first[..cut])
}

/// The member that takes the keyboard when the one that held it left and
/// its group did not: the selected member of the group named `root`, or
/// its first. `None` when the group left too.
///
/// A group is ONE stop. When its member under the keyboard goes — the
/// 31st, in a month that has thirty days — the keyboard stays in the
/// group.
fn group_heir(root: &str, result: &crate::layout::LayoutResult) -> Option<Rc<str>> {
    let order = &result.focus_order;
    result
        .focus_groups
        .iter()
        .filter(|group| group.start >= result.focus_floor)
        .find(|group| group_root(order, **group) == Some(root))
        .and_then(|group| order.get(group_entry(order, *group)))
        .map(|stop| Rc::clone(&stop.path))
}

/// What each input has already answered, so that it takes the keyboard
/// once: a field's first appearance, the beats a field or a box was
/// handed, an alert's opening.
///
/// The three are kept apart, each under the input's own path. They were
/// one set of strings — `path`, `path#beat`, `path#alert` — read back by
/// splitting at the last `#`. A path also ends in `#` and digits when the
/// input stands at a position (`Form/#0`), so a first appearance there
/// was read as a beat of `Form/`, found no such input, and was forgotten
/// on every pass: the field took a free keyboard again after a blur.
/// Nothing is parsed now, and a pass that asks about a beat already
/// answered builds no string to ask it.
#[derive(Default)]
struct Answered {
    /// Fields whose first appearance took (or declined) the keyboard.
    first: std::collections::HashSet<String>,
    /// The beats each field or box has answered.
    beats: HashMap<String, Vec<u64>>,
    /// Alerts that took the keyboard for this opening.
    alerts: std::collections::HashSet<String>,
}

impl Answered {
    /// Is this the field's first appearance? Asked once, it is not again.
    fn first(&mut self, path: &str) -> bool {
        !self.first.contains(path) && self.first.insert(path.to_string())
    }

    /// Is `beat` new to the input at `path`? Asked once, it is not again.
    fn beat(&mut self, path: &str, beat: u64) -> bool {
        match self.beats.get_mut(path) {
            Some(beats) if beats.contains(&beat) => false,
            Some(beats) => {
                beats.push(beat);
                true
            }
            None => {
                self.beats.insert(path.to_string(), vec![beat]);
                true
            }
        }
    }

    /// Is this the alert's opening? Asked once, it is not again.
    fn alert(&mut self, path: &str) -> bool {
        !self.alerts.contains(path) && self.alerts.insert(path.to_string())
    }

    /// Forgets what an input that left had answered. A memory is kept
    /// while its input lives: forgetting a beat sooner would arm it again
    /// on every pass, and the input would take the keyboard forever. An
    /// alert's memory lasts as long as the alert stands: a reopening is a
    /// new question.
    fn release_dead(&mut self) {
        self.first.retain(|path| reconciler::has_editor(path));
        self.beats
            .retain(|path, _| reconciler::has_custom(path) || reconciler::has_editor(path));
        self.alerts
            .retain(|path| reconciler::declares(path, ALERT_CONTEXT));
    }

    /// An input moved house: what it answered moves with it, or the new
    /// house would answer it all again.
    fn follow(&mut self, from: &str, to: &str) {
        if self.first.remove(from) {
            self.first.insert(to.to_string());
        }
        if let Some(moved) = self.beats.remove(from) {
            let beats = self.beats.entry(to.to_string()).or_default();
            for beat in moved {
                if !beats.contains(&beat) {
                    beats.push(beat);
                }
            }
        }
    }
}

/// Is the input at `path` on screen THIS pass? A field re-registers its
/// editor and an app's box itself on every pass they render, so both
/// tables together are the truth — and an open alert holds the keyboard
/// itself, known by the context its sub-root declares, as a read-only
/// view that answers a copy holds it by its `.on_copy`.
fn input_lives(path: &str) -> bool {
    reconciler::has_editor(path)
        || reconciler::has_action(path)
        || reconciler::has_custom(path)
        || reconciler::declares(path, ALERT_CONTEXT)
        || reconciler::answers_copy(path)
}

/// How far a region can scroll on each axis — its content past its
/// frame, in whole points, never negative.
fn scroll_travel(region: &ScrollRegion) -> (Px, Px) {
    let max_x = (region.content.width.round() - region.frame.size.width.round()).max(0.0);
    let max_y = (region.content.height.round() - region.frame.size.height.round()).max(0.0);
    (max_x, max_y)
}

/// The scene the finger asks: the tables of the last layout answer,
/// under the same modal line the pointer stops at.
impl crate::touch::TouchScene for Runtime {
    fn pans_at(&self, at: Point) -> bool {
        let (horizontal, vertical) = self.scroll_travel_at(at.x, at.y);
        horizontal
            || vertical
            || self
                .hover_target(at.x, at.y)
                .and_then(|path| self.pointer_custom_at(&path))
                .is_some()
    }

    fn grabs_at(&self, at: Point) -> bool {
        let Some(target) = self.hover_target(at.x, at.y) else {
            return false;
        };
        if target.ends_with("/#split") || self.grab_thumb(&target, at.x, at.y).is_some() {
            return true;
        }
        // the box's OWN point: a handle's square is where the box drew it
        self.pointer_custom_at(&target).is_some_and(|placement| {
            let local = Point {
                x: at.x - placement.frame.origin.x,
                y: at.y - placement.frame.origin.y,
            };
            placement.element.element().grabs_at(local)
        })
    }

    fn menu_at(&self, at: Point) -> bool {
        let menus = self.last_menus.borrow();
        self.reachable(&menus, |floor| floor.menus)
            .iter()
            .any(|region| region.rect.contains(at.x, at.y))
    }
}

/// Files offered by the operating system, distinct from an internal drag.
#[derive(Clone, Debug)]
pub struct ExternalPaths(pub Vec<std::path::PathBuf>);

impl Runtime {
    /// Preview a native file drag using the same clipped drop targets as an internal drag.
    pub fn external_drag(&self, x: Px, y: Px, files: &ExternalPaths) -> bool {
        self.enter_scene();
        let region = self.drop_at(x, y, files);
        self.note_drag_preview(region.as_ref(), x, y);
        region.is_some() && !files.0.is_empty()
    }

    /// Deliver native files only to the accepting target under the pointer.
    pub fn external_drop(&self, x: Px, y: Px, files: ExternalPaths) -> bool {
        self.enter_scene();
        let region = self.drop_at(x, y, &files);
        self.note_drag_preview(None, x, y);
        if files.0.is_empty() {
            return false;
        }
        let Some(region) = region else { return false };
        (region.action.0)(&files, Self::drop_point(&region, x, y));
        self.frame_asked.set(true);
        true
    }

    /// Clear a native drag preview when the pointer leaves the window.
    pub fn external_drag_exited(&self) {
        self.enter_scene();
        self.note_drag_preview(None, 0.0, 0.0);
    }
}

impl Runtime {
    /// Enables collection for a native accessibility adapter. The next frame
    /// publishes the tree; disabling immediately retires its exposed handles.
    pub fn set_accessibility_enabled(&self, enabled: bool) {
        let mut state = self.accessibility.borrow_mut();
        if state.enabled == enabled {
            return;
        }
        state.enabled = enabled;
        // The retained scene must gain or release its optional metadata.
        // This uses the same state-preserving rebuild as an environment change.
        self.env_moved.set(true);
        if !enabled {
            state.clear();
        }
        self.frame_asked.set(true);
    }

    /// The last placed semantic tree, with the current keyboard focus.
    pub fn accessibility_tree(&self) -> crate::accessibility::Tree {
        self.accessibility
            .borrow()
            .snapshot(self.focus.borrow().as_deref())
    }

    /// Applies an assistive-technology request through the control's existing
    /// input path. Stale handles and unsupported role/action pairs are rejected.
    pub fn accessibility_action(
        &self,
        id: crate::accessibility::NodeId,
        action: crate::accessibility::Action,
    ) -> Result<(), crate::accessibility::ActionError> {
        use crate::accessibility::{Action, ActionError};
        let tree = self.accessibility_tree();
        let node = tree.node(id).ok_or(ActionError::Unavailable)?;
        if !node.supports(&action) {
            return Err(ActionError::Unsupported);
        }
        self.enter_scene();
        if let Some((owner, key)) = crate::accessibility::inside_of(&node.path) {
            let placement = self.custom_at(owner).ok_or(ActionError::Unavailable)?;
            if action == Action::Focus {
                let stop = self
                    .last_focus_order
                    .borrow()
                    .iter()
                    .skip(self.last_focus_floor.get())
                    .find(|stop| stop.path.as_ref() == owner)
                    .cloned();
                if let Some(stop) = stop {
                    self.focus_stop(&stop);
                }
            }
            placement
                .element
                .element()
                .accessibility_node_action(key, &action)?;
            self.frame_asked.set(true);
            return Ok(());
        }
        let applied = match action {
            Action::Activate => {
                let applied = reconciler::run_action(&node.path, 1);
                if applied {
                    self.focus_after_activation(Some(&node.path));
                }
                applied
            }
            Action::Focus => {
                let stop = self
                    .last_focus_order
                    .borrow()
                    .iter()
                    .skip(self.last_focus_floor.get())
                    .find(|stop| stop.path == node.path)
                    .cloned()
                    .ok_or(ActionError::Unavailable)?;
                self.focus_stop(&stop);
                true
            }
            Action::Increment | Action::Decrement | Action::SetValue(_) => {
                let placement = self.custom_at(&node.path).ok_or(ActionError::Unavailable)?;
                placement.element.element().accessibility_action(&action)?;
                true
            }
            Action::SetText(text) => {
                if self.field_at(&node.path).is_none() {
                    return Err(ActionError::Unavailable);
                }
                self.focus(&node.path);
                self.key(EditCommand::SelectAll);
                self.key(EditCommand::Insert(text)).applied
            }
        };
        if applied {
            self.frame_asked.set(true);
            Ok(())
        } else {
            Err(ActionError::Unavailable)
        }
    }
}

/// Where a region's scroll target stands. A list's keyed row is recorded
/// right under the region (`region/[id]`) and wins. Otherwise the target
/// is the outermost boundary — a component — whose path carries the
/// `[id]` segment somewhere in the region's content, as SwiftUI's
/// `scrollTo(id)` finds any view with that id inside the scroll view, and
/// the browser's `scrollIntoView` any element. A boundary a nearer region
/// inside holds belongs to that region: the outer one does not move for
/// it. Only boundaries record frames, so a plain view keyed `.id(id)`
/// is not found — key the component that draws it.
fn scroll_target_frame(
    result: &crate::layout::LayoutResult,
    region: &crate::layout::ScrollRegion,
    id: &str,
) -> Option<Rect> {
    let segment = format!("/[{id}]");
    if let Some(row) = result.frames.get(&format!("{}{segment}", region.path)) {
        return Some(row);
    }
    let inside = |outer: &str, path: &str| {
        path.len() > outer.len() && path.starts_with(outer) && path.as_bytes()[outer.len()] == b'/'
    };
    let nearer = |keyed: &str| {
        result
            .scrolls
            .iter()
            .any(|inner| inside(&region.path, &inner.path) && inside(&inner.path, keyed))
    };
    result
        .frames
        .iter()
        .filter(|(path, _)| inside(&region.path, path))
        .filter_map(|(path, frame)| {
            // the keyed segment, whole: `[id]` ends the path or a segment
            let at = path
                .match_indices(segment.as_str())
                .map(|(at, _)| at + segment.len())
                .find(|&end| path[end..].is_empty() || path[end..].starts_with('/'))?;
            Some((&path[..at], frame))
        })
        .filter(|(keyed, _)| !nearer(keyed))
        .min_by_key(|(keyed, _)| keyed.len())
        .map(|(_, frame)| frame)
}

#[cfg(test)]
#[path = "runtime_clock_tests.rs"]
mod clock_tests;

#[cfg(test)]
#[path = "runtime_metrics_tests.rs"]
mod metrics_tests;

#[cfg(test)]
#[path = "key_resolution_tests.rs"]
mod key_resolution_tests;

#[cfg(test)]
#[path = "runtime_menu_tests.rs"]
mod menu_tests;
