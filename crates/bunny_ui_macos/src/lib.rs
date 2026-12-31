//! The bunny-ui macOS shell: native window, pointer events and the live
//! cycle — hover/press → repaint per event; action on up-inside → state →
//! incremental render → blit. Not a single dependency.
//!
//! The project's `unsafe` lives ONLY here (the [`ffi`] FFI), wrapped in
//! this safe API. The core and the facade keep `#![forbid(unsafe_code)]`.

#![cfg(target_os = "macos")]

pub use bunny_ui_apple::credentials;
#[cfg(feature = "web-renderer")]
pub use bunny_ui_apple::metal::web as web_renderer;
pub mod activity;
pub mod audio;
use bunny_ui_apple::trace;
pub mod dialog;
pub mod drive;
mod ffi;
mod host_wheel;
mod life;
mod menu;
mod objc_bool;
mod metal;
pub mod pictures;
pub mod webview;

use std::cell::{Cell, RefCell};

use bunny_ui::pacing::{Beat, FramePacer, Urgency, Verdict};
use std::rc::Rc;
use std::time::{Duration, Instant};

use bunny_ui::action::{Key, KeyPattern, Stroke};
use bunny_ui::layout::{Axis, Size};
use bunny_ui::prelude::{EditCommand, Locale, Runtime};
use bunny_ui::view::View;

use ffi::AppEvent;
pub use bunny_ui_apple::{CoreGraphicsImageEngine, CoreTextEngine};
pub use bunny_ui_apple::webview::HtmlPreparation;
pub use metal::OffscreenGpu;

/// Points the shell's frame driver at the pace the runtime asks for:
/// the display link for springs, one timer beat per step for loop
/// clocks alone, and nothing at all for a still scene.
///
/// …and the display link for a WARM window: one that just drew for an event
/// that could wait, and folds the events that follow into the link's beats
/// ([`bunny_ui::pacing`]). The driver is one for the app, so this window says
/// what it wants and the driver runs at the fastest pace any window wants;
/// the pacer hears back whether a display beat runs at all.
fn sync_frame_driver(runtime: &Runtime, pacer: &FramePacer, window: usize) {
    let wanted = if pacer.warm() {
        ffi::DriverPace::Full
    } else {
        match runtime.frame_pace() {
            bunny_ui::anim::FramePace::Display => ffi::DriverPace::Full,
            bunny_ui::anim::FramePace::Slow(interval) => ffi::DriverPace::Slow(interval),
            bunny_ui::anim::FramePace::Idle => ffi::DriverPace::Off,
        }
    };
    // the task alarm follows the nearest sleeper; it is no reason for
    // the display to beat
    ffi::aim_tasks(runtime.next_task_wake());
    // A covered view can lose its display link without consuming the
    // pending frame. Keep the recovery clock while the link is wanted,
    // including a spring that has no pending input frame yet.
    ffi::want_blink(
        window,
        runtime.slow_tick_needed() || pacer.pending().count > 0 || wanted == ffi::DriverPace::Full,
    );
    // parking: the presenter lets its frames go and offers its atlas back
    // to the system while the window rests
    thread_local! {
        static PARKED: Cell<bool> = const { Cell::new(false) };
    }
    let parked = wanted == ffi::DriverPace::Off;
    if PARKED.with(|last| last.replace(parked)) != parked && parked && metal::any_active() {
        metal::rest();
    }
    // the `D` line: the driver's pace, when it changes — a tape of a
    // scene at rest must end on `off`
    if trace::active() {
        thread_local! {
            static LAST_PACE: Cell<Option<ffi::DriverPace>> = const { Cell::new(None) };
        }
        if LAST_PACE.with(|last| last.replace(Some(wanted))) != Some(wanted) {
            match wanted {
                ffi::DriverPace::Full => trace::mark("D", format_args!("pace=full")),
                ffi::DriverPace::Slow(step) => {
                    trace::mark("D", format_args!("pace=slow:{:.0}ms", step * 1000.0));
                }
                ffi::DriverPace::Off => trace::mark("D", format_args!("pace=off")),
            }
        }
    }
    pacer.set_beating(ffi::want_beat(window, wanted));
}

/// How long after an input a worker's frame still answers it.
const ANSWERED_WITHIN: Duration = Duration::from_millis(250);

/// The half-second recovery clock may rescue a stopped display link, but
/// must not split a healthy beat into two presents. The clock is supplied
/// by the window so the recovery boundary can be exercised without sleeping.
fn frame_recovery_due(last_beat: Option<Duration>, now: Duration) -> bool {
    last_beat.is_none_or(|last| now.saturating_sub(last) >= Duration::from_millis(100))
}

/// Whether the display gave this window no beat for so long that nobody
/// sees it: the link of a window in view beats within a refresh of being
/// wanted.
fn beat_lost(last_beat: Option<Duration>, now: Duration) -> bool {
    now.saturating_sub(last_beat.unwrap_or_default()) >= Duration::from_secs(2)
}

/// Presents live blits on their layers — the islands' road, which the
/// window behind them never takes. The flip is into the world the boxes
/// were PLACED in: mid-resize the view is already the new size while the
/// last layout is still the old one.
fn present_live_blits(window: &ffi::WindowHandle, runtime: &Runtime, blits: Vec<bunny_ui::runtime::LiveBlit>) {
    if blits.is_empty() {
        return;
    }
    let scale = window.scale();
    let (_, measured) = window.content_size();
    let height = runtime.last_viewport().map_or(measured, |viewport| viewport.height);
    if trace::active() {
        trace::mark("L", format_args!("blits={}", blits.len()));
    }
    for blit in blits {
        window.live_layer_blit(
            &blit.path,
            blit.frame.origin.x,
            blit.frame.origin.y,
            blit.frame.size.width,
            blit.frame.size.height,
            height,
            scale,
            blit.width,
            blit.height,
            &blit.premultiplied,
        );
    }
}

/// Dresses the pointer for where it is now.
///
/// Asked after every frame and after every move of the hand — a move that
/// changes no picture can still change the answer (one box is several
/// surfaces: a gutter, then text), and both are the moment to put back a
/// cursor AppKit replaced behind the shell's back ([`ffi::wear_cursor`]).
/// A frame cannot leave that to the next move: a popover that comes in
/// under a still hand is a window AppKit dresses in the arrow, inside the
/// very frame that presents it. `insist` is false only where the cursor is
/// not the scene's to set — mid-resize, where the window's edge wears its
/// resizer.
///
/// Only the key window dresses the pointer. A window behind it repaints
/// under the point it last saw the hand at, and dressing the cursor from
/// there fought the window in front, frame after frame.
fn point_cursor(runtime: &Runtime, window: usize, insist: bool) {
    if ffi::key_window() != window {
        return;
    }
    let interaction = runtime.interaction();
    // a live divider drag keeps the resizer even while the pointer
    // runs ahead of the seam; hovering the grip announces it
    let desired = match runtime.seam_axis() {
        // lanes side by side: the seam travels left and right
        Some(Axis::Horizontal) => ffi::Cursor::ResizeLeftRight,
        // lanes stacked: it travels up and down
        Some(Axis::Vertical) => ffi::Cursor::ResizeUpDown,
        // The BOX under the pointer answers first — text wants an I-beam,
        // and the rule below cannot know that. Only where nobody answers
        // does the old rule stand: the hand over anything hoverable.
        // A box's resizer is a FRAME's, which AppKit draws unlike the
        // seam's divider.
        None => match runtime.hovered_cursor() {
            Some(bunny_ui::layout::Cursor::Text) => ffi::Cursor::Text,
            Some(bunny_ui::layout::Cursor::Pointing) => ffi::Cursor::Pointing,
            Some(bunny_ui::layout::Cursor::Cell) => ffi::Cursor::Cell,
            Some(bunny_ui::layout::Cursor::Arrow) => ffi::Cursor::Arrow,
            Some(bunny_ui::layout::Cursor::ResizeLeftRight) => ffi::Cursor::FrameLeftRight,
            Some(bunny_ui::layout::Cursor::ResizeUpDown) => ffi::Cursor::FrameUpDown,
            Some(bunny_ui::layout::Cursor::ResizeUpLeftDownRight) => {
                ffi::Cursor::FrameUpLeftDownRight
            }
            Some(bunny_ui::layout::Cursor::ResizeUpRightDownLeft) => {
                ffi::Cursor::FrameUpRightDownLeft
            }
            Some(bunny_ui::layout::Cursor::Grab) => ffi::Cursor::Grab,
            Some(bunny_ui::layout::Cursor::Grabbing) => ffi::Cursor::Grabbing,
            Some(bunny_ui::layout::Cursor::Move) => ffi::Cursor::Move,
            Some(bunny_ui::layout::Cursor::Crosshair) => ffi::Cursor::Crosshair,
            None if interaction.hovered.is_some() => ffi::Cursor::Pointing,
            None => ffi::Cursor::Arrow,
        },
    };
    // over the island with only the DEFAULT to say, the shell
    // YIELDS: the engine owns the cursor over its own page (the
    // hand over a link is the webview's to give). Yielding also
    // rearms the gate, so the first real claim off the island —
    // or on it, a toast's hand — asserts again.
    let over_host = interaction.pointer.is_some_and(|point| {
        runtime.hosts().iter().any(|host| {
            let x0 = host.frame.origin.x + host.visible.origin.x;
            let y0 = host.frame.origin.y + host.visible.origin.y;
            point.x >= x0
                && point.y >= y0
                && point.x < x0 + host.visible.size.width
                && point.y < y0 + host.visible.size.height
        })
    });
    if over_host && desired == ffi::Cursor::Arrow {
        ffi::yield_cursor();
    } else {
        // the page sets its own cursor on every move: over it the
        // shell never insists, only answers anew — and a hand the scene
        // no longer holds is another window's to dress
        let held = insist && !over_host && interaction.pointer.is_some();
        ffi::wear_cursor(window, desired, held);
    }
}

/// The window an answer is asked of: the one the event came from, else —
/// a question AppKit asks outside any event, a beat every window shares —
/// the one holding the keyboard. Not the oldest window: it answered for
/// every other, and ⌘W in a second window closed a tab of the first.
fn addressee(source: usize, key: impl FnOnce() -> usize) -> usize {
    if source == 0 { key() } else { source }
}

/// AppKit keyCode → the keymap vocabulary. Named keys come from the
/// virtual-key table; the rest becomes `Char` through the key's OWN
/// character — what it types with no modifier applied, read from the
/// user's layout — lowercased, because CapsLock is never a chord.
/// `None` = lone modifier/function key.
fn key_pattern(stroke: &ffi::KeyStroke) -> Option<KeyPattern> {
    let named = match stroke.code {
        125 => Some(Key::Down),
        126 => Some(Key::Up),
        123 => Some(Key::Left),
        124 => Some(Key::Right),
        36 | 76 => Some(Key::Enter), // Return and the numeric keypad Enter
        53 => Some(Key::Escape),
        48 => Some(Key::Tab),
        116 => Some(Key::PageUp),
        121 => Some(Key::PageDown),
        51 => Some(Key::Backspace),
        117 => Some(Key::Delete),
        115 => Some(Key::Home),
        119 => Some(Key::End),
        // kVK_Help: the key a PC keyboard labels Insert sends this code
        114 => Some(Key::Insert),
        // the function row, by the virtual-key table: its codes follow
        // the keyboard's physical layout, not the numbers on the caps
        122 => Some(Key::F(1)),
        120 => Some(Key::F(2)),
        99 => Some(Key::F(3)),
        118 => Some(Key::F(4)),
        96 => Some(Key::F(5)),
        97 => Some(Key::F(6)),
        98 => Some(Key::F(7)),
        100 => Some(Key::F(8)),
        101 => Some(Key::F(9)),
        109 => Some(Key::F(10)),
        103 => Some(Key::F(11)),
        111 => Some(Key::F(12)),
        105 => Some(Key::F(13)),
        107 => Some(Key::F(14)),
        113 => Some(Key::F(15)),
        106 => Some(Key::F(16)),
        64 => Some(Key::F(17)),
        79 => Some(Key::F(18)),
        80 => Some(Key::F(19)),
        90 => Some(Key::F(20)),
        _ => None,
    };
    let key = named.or_else(|| {
        // the KEY's own character, not the one it would type: AppKit's
        // charactersIgnoringModifiers applies shift, so a chord on
        // shifted punctuation used to arrive as its shifted twin and
        // never matched its spec (command_shift(Char('\\')) came in as
        // '|'). Reading the bare character asks the user's own layout
        // instead of assuming a US keyboard.
        let base = stroke.chars_bare.chars().next()?;
        // F21–F24 have no virtual-key code; AppKit files them, like the
        // whole row, as NSF1FunctionKey (U+F704) onwards
        if let Some(number) = function_key_number(base) {
            return Some(Key::F(number));
        }
        // PUA F700–F8FF: AppKit function keys — never text
        (!base.is_control() && !('\u{F700}'..='\u{F8FF}').contains(&base))
            .then(|| Key::Char(base.to_ascii_lowercase()))
    })?;
    Some(KeyPattern {
        key,
        shift: stroke.shift,
        command: stroke.command,
        option: stroke.option,
        control: stroke.control,
    })
}

/// NSF1FunctionKey (U+F704) onwards: the character AppKit files each
/// function key under, F1 to F24 in a row.
fn function_key_number(character: char) -> Option<u8> {
    let offset = (character as u32).checked_sub(0xF704)?;
    (offset < 24).then(|| offset as u8 + 1)
}

/// Opens the window and enters the live cycle. Returns when the app quits
/// (closing the window quits).
pub fn run_window(title: &str, size: Size, root: impl View) {
    // real text and real images: the platform engines take the place
    // of the house defaults
    let runtime = Runtime::new()
        .text_engine(Rc::new(CoreTextEngine::new()))
        .image_engine(Rc::new(CoreGraphicsImageEngine::new()));
    run_window_with(title, size, runtime, root)
}

/// Who draws the window's top edge.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Chrome {
    /// The system title bar.
    Native,
    /// The SCENE draws the bar: transparent titlebar, hidden title,
    /// native traffic lights preserved at the top-left corner (reserve
    /// roughly 78×28 logical points around them). Mark the bar with
    /// [`ViewExt::window_drag_region`] so the window drags by it.
    ///
    /// [`ViewExt::window_drag_region`]: bunny_ui::ext::ViewExt::window_drag_region
    Scene,
    /// [`Chrome::Scene`], and the app says WHERE the native buttons
    /// sit: points from the window's top-left corner.
    ///
    /// It is the one piece of the frame an app could not reach. With a
    /// transparent titlebar the system centres the buttons in the bar
    /// it WOULD have drawn — a standard 28 points — so a scene that
    /// draws a taller bar gets them sitting high, and there is no
    /// AppKit call to say otherwise. This moves them by hand, and puts
    /// them back after every resize and every trip through full screen.
    ///
    /// ```ignore
    /// // a bar of forty points wants its lights at (16, 14)
    /// run_window_chrome(title, size, Chrome::SceneAt(Lights::at(16.0, 14.0)), runtime, root)
    /// ```
    ///
    /// The spacing BETWEEN the three stays the system's own: the group
    /// moves, the buttons keep their manners.
    SceneAt(Lights),
    /// Scene-drawn controls within a native unified toolbar window.
    /// AppKit supplies the toolbar frame and its system corner geometry.
    SceneToolbar(Lights),
}

/// Where the native window buttons sit, and how big they are.
///
/// ```ignore
/// Lights::at(16.0, 15.0)              // the system's own size
/// Lights::at(16.0, 15.0).sized(12.0)  // smaller, gaps and all
/// ```
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Lights {
    x: f64,
    y: f64,
    size: Option<f64>,
}

impl Lights {
    /// Points from the window's TOP-LEFT corner, the way a designer
    /// counts. The buttons keep the size macOS draws them at.
    pub fn at(x: f64, y: f64) -> Lights {
        Lights { x, y, size: None }
    }

    /// The diameter of one light, in points — macOS draws them at
    /// fourteen. The circle IS the button's box, so this is exactly
    /// what lands on the glass, and the distance between the three
    /// scales with it: the group shrinks whole, gaps and all.
    pub fn sized(self, size: f64) -> Lights {
        Lights { size: Some(size), ..self }
    }
}

impl Chrome {
    /// Does the scene draw the bar?
    fn scene(self) -> bool {
        matches!(self, Chrome::Scene | Chrome::SceneAt(_) | Chrome::SceneToolbar(_))
    }

    /// Where the app wants the native buttons, if it said.
    fn lights(self) -> Option<(f64, f64, Option<f64>)> {
        match self {
            Chrome::SceneAt(lights) | Chrome::SceneToolbar(lights) => {
                Some((lights.x, lights.y, lights.size))
            }
            _ => None,
        }
    }
}

// =============================================================================
// The app, and the windows it holds
// =============================================================================

/// What a window is before it exists: its bar, its size, who draws its
/// top edge, and what the OS lets the reader do to it.
///
/// ```ignore
/// // the workbench: it resizes, it minimizes, the scene draws the bar
/// WindowSpec::titled("Trinity").size(1280.0, 800.0).chrome(Chrome::SceneAt(Lights::at(16.0, 14.0)))
/// // a door has ONE size
/// WindowSpec::titled("Trinity").size(1040.0, 660.0).fixed().no_minimize()
/// // a window whose chrome stops fitting under 720×480
/// WindowSpec::titled("Trinity").size(1280.0, 800.0).min_size(720.0, 480.0)
/// // a window that stands on a blur of what is behind it
/// WindowSpec::titled("Trinity").size(1280.0, 800.0).background(WindowBackground::Blurred)
/// ```
#[derive(Clone, Debug)]
pub struct WindowSpec {
    title: Rc<str>,
    size: Size,
    min: Option<Size>,
    chrome: Chrome,
    manners: ffi::Manners,
    background: WindowBackground,
}

impl WindowSpec {
    /// A window named for its bar, at the house size — the OS names it
    /// by this in Mission Control and the Dock even when the scene
    /// draws the top edge itself.
    pub fn titled(title: impl Into<Rc<str>>) -> WindowSpec {
        WindowSpec {
            title: title.into(),
            size: Size { width: 1024.0, height: 640.0 },
            min: None,
            chrome: Chrome::Native,
            manners: ffi::Manners::default(),
            background: WindowBackground::Opaque,
        }
    }

    /// The content size the window opens at, centred on the screen.
    pub fn size(mut self, width: f64, height: f64) -> WindowSpec {
        self.size = Size { width, height };
        self
    }

    /// The smallest content the reader may drag the window down to —
    /// `setContentMinSize:`, the floor a dialog's `DialogSpec::min_size`
    /// already sets. Without it AppKit lets a frame shrink until its
    /// chrome clips and its controls fall off the edge.
    pub fn min_size(mut self, width: f64, height: f64) -> WindowSpec {
        self.min = Some(Size { width, height });
        self
    }

    /// The floor [`WindowSpec::min_size`] set, if one was.
    #[must_use]
    pub fn min(&self) -> Option<Size> {
        self.min
    }

    /// The size the window opens at: [`WindowSpec::size`], raised to the
    /// floor on any axis that asked for less.
    #[must_use]
    pub fn opening_size(&self) -> Size {
        self.min.map_or(self.size, |min| Size {
            width: self.size.width.max(min.width),
            height: self.size.height.max(min.height),
        })
    }

    /// Who draws the top edge — see [`Chrome`].
    pub fn chrome(mut self, chrome: Chrome) -> WindowSpec {
        self.chrome = chrome;
        self
    }

    /// One size, and no other: the reader cannot resize it.
    pub fn fixed(mut self) -> WindowSpec {
        self.manners.resizable = false;
        self
    }

    /// It cannot be put away in the Dock — the yellow light draws dead,
    /// which is what a window that must be answered looks like.
    pub fn no_minimize(mut self) -> WindowSpec {
        self.manners.minimizable = false;
        self
    }

    /// What the window shows where its scene paints nothing — see
    /// [`WindowBackground`]. A window is opaque until this says otherwise.
    ///
    /// In a window that is not opaque the alpha of the theme's canvas is
    /// how strongly the canvas lies over what is behind the window: a
    /// solid canvas hides the blur whole.
    ///
    /// ```ignore
    /// bunny_ui::theme::install(Theme { canvas: theme.canvas.with_alpha(153), ..theme });
    /// WindowSpec::titled("Trinity").background(WindowBackground::Blurred)
    /// ```
    pub fn background(mut self, background: WindowBackground) -> WindowSpec {
        self.background = background;
        self
    }

    /// The background [`WindowSpec::background`] asked for.
    #[must_use]
    pub fn asked_background(&self) -> WindowBackground {
        self.background
    }
}

/// The background this system serves for an ask, before a window exists.
/// macOS composites every window by its own alpha and blurs behind any of
/// them, so each ask is served as asked. [`App::background`] reports the
/// background of an open window.
#[must_use]
pub fn window_background(asked: WindowBackground) -> WindowBackground {
    asked.resolve(true, true)
}

use bunny_ui::window::{Lifecycle, Relationships};
mod window_api;
mod window_fullscreen;
mod window_geometry;
pub use bunny_ui::window::{
    CloseAction, DesktopPosition, DesktopSpace, FullscreenEvent, FullscreenMode, WindowBackground, WindowError, WindowGeometry,
    WindowId, WindowParent, WindowParentKind, WindowPlacement, WindowSize, WindowVisibility,
};

/// This shell holds MORE THAN ONE window — the detachable composer,
/// the second workbench. The three shells answer this differently and
/// an app that must run on all of them asks before it detaches.
pub const MANY_WINDOWS: bool = true;

type FileDragFn = Box<dyn Fn(f64, f64, Vec<std::path::PathBuf>, ffi::FileDrag) -> bool>;

/// Everything one window owns for as long as it is open. The app holds
/// these and routes every event to the one it belongs to.
struct Slot {
    /// The background the window was given — what the system served of
    /// the spec's ask.
    background: WindowBackground,
    presentation_view: usize,
    presentation: RefCell<Option<bunny_ui::presentation::backend::PresentationSource>>,
    lifecycle: Rc<Lifecycle>,
    confirmation: bunny_ui::window::ConfirmationSlot,
    /// The `NSWindow` as an address — what an event's source is
    /// compared against.
    window: usize,
    /// The window's own scene — what a locale the app pins reaches.
    runtime: Rc<Runtime>,
    handler: RefCell<Box<dyn FnMut(AppEvent)>>,
    key_gate: RefCell<Box<dyn FnMut(&ffi::KeyStroke) -> bool>>,
    drag_gate: Box<dyn Fn(f64, f64) -> bool>,
    file_drag: FileDragFn,
    ime_index: Box<dyn Fn(f64, f64) -> Option<u64>>,
    ime_rect: Box<dyn Fn(u64) -> Option<ffi::CGRect>>,
    on_web: Box<dyn Fn(webview::WebviewEvent)>,
    /// Does this window answer a menu item now? Asked while the menu bar
    /// draws an item, and before Quit falls back to the system's.
    menu_answers: Box<dyn Fn(bunny_ui::menu::Pick) -> bool>,
    /// What the app lets go of when the system is short of memory.
    memory: RefCell<Option<Rc<dyn Fn()>>>,
}

/// The application: the run loop, and the windows on it.
///
/// [`run_window_chrome`] is one window and this is several — the sign-in
/// door that opens before the workbench, and the second workbench a
/// reader opens on another project. Every window has its own
/// [`Runtime`] (its own scene, its own keymap, its own focus) and the
/// app routes each event to the window it came from.
///
/// ```ignore
/// let app = App::new();
/// let runtime = app.runtime().text_engine(Rc::new(CoreTextEngine::new()));
/// app.open(WindowSpec::titled("Trinity").size(1040.0, 660.0).fixed(), Rc::new(runtime), gate);
/// app.run();
/// ```
///
/// The app quits when its LAST window closes, which is the single-window
/// contract said again.
///
/// **Production gotchas.** The frame beat — the display link and the
/// caret blink — is one per app and reaches every window; a window that
/// wants no frames simply does nothing with the tick. A page's own news
/// (navigation, console, an eval answer) is offered to every window and
/// answered by the one that owns the page, so hosting webviews in two
/// windows costs a walk of the list per event and nothing else. Opening
/// and closing a window from inside an event — a sign-out that raises
/// the door and takes the workbench down — is the ordinary case and is
/// safe: the AppKit ceremony runs with the scene's ears closed, because
/// its notifications are SYNCHRONOUS and would re-enter the very
/// handler that asked.
#[derive(Clone)]
pub struct App {
    inner: Rc<AppInner>,
}

/// The half the platform gates hold: they outlive any borrow of the
/// app, so what they capture is a handle and never a reference.
struct AppInner {
    relationships: Relationships,
    slots: RefCell<Vec<Rc<Slot>>>,
    routed: std::cell::Cell<bool>,
    scenes: std::cell::Cell<usize>,
    /// The bar the app set, kept to be worded again when the language
    /// the windows read moves.
    menu_bar: RefCell<Option<bunny_ui::menu::MenuBar>>,
    /// The locale the bar on the menu bar was last worded in.
    menu_locale: RefCell<Option<Locale>>,
    /// The locale the app pinned over the system's, for every window.
    pinned_locale: RefCell<Option<Locale>>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    /// An app with no windows yet.
    pub fn new() -> App {
        // the app's life outside its windows opens with the app: the
        // delegate, the workspace's sleep and wake, the notifier
        life::install();
        // the general pasteboard, for the app's own handlers too — its
        // pictures as well as its text
        bunny_ui::clipboard::install(ffi::clipboard_write, ffi::clipboard_read);
        bunny_ui::clipboard::install_image_reader(ffi::clipboard_read_image);
        App {
            inner: Rc::new(AppInner {
                relationships: Relationships::default(),
                slots: RefCell::new(Vec::new()),
                routed: std::cell::Cell::new(false),
                scenes: std::cell::Cell::new(0),
                menu_bar: RefCell::new(None),
                menu_locale: RefCell::new(None),
                pinned_locale: RefCell::new(None),
            }),
        }
    }

    /// A runtime for the next window — named for its own scene, so two
    /// windows showing the same view are two trees and not one.
    ///
    /// Dress it before handing it back ([`Runtime::text_engine`], the
    /// keymap, the host's action handlers): the app never touches it
    /// again — except for the locale it pinned ([`App::set_locale`]),
    /// which every window is born reading.
    pub fn runtime(&self) -> Runtime {
        let seq = self.inner.scenes.get();
        self.inner.scenes.set(seq + 1);
        let runtime = Runtime::scene(format!("w{seq}"));
        if let Some(locale) = self.inner.pinned_locale.borrow().as_ref() {
            runtime.set_locale(Some(locale.clone()));
        }
        runtime
    }

    /// Pins the language every window reads — over the system's, which
    /// the windows follow otherwise — or, with `None`, lets them follow
    /// it again. A window whose locale moved draws its next frame in it,
    /// a window still to open is born in it, and the menu bar is worded
    /// again when its language moved. A pin that changes nothing costs
    /// nothing.
    ///
    /// The preference itself is the app's: a settings page that offers
    /// a language writes it here, and keeps it where it keeps the rest.
    pub fn set_locale(&self, locale: Option<Locale>) {
        *self.inner.pinned_locale.borrow_mut() = locale.clone();
        let mut moved = false;
        for slot in self.inner.live() {
            moved |= slot.runtime.set_locale(locale.clone());
        }
        if moved {
            // the frame follows on the shared road: a wake draws every
            // window whose environment moved, and never re-enters the
            // handler this may have been called from
            ffi::wake_from_any_thread();
        }
        self.inner.refresh_menu_bar();
    }

    /// The locale the windows read: the app's pin, else the system's
    /// preferred languages as they stand now.
    pub fn locale(&self) -> Locale {
        self.inner.locale()
    }

    /// Raises a window on `runtime`, showing `root`.
    pub fn open(&self, spec: WindowSpec, runtime: Rc<Runtime>, root: impl View) -> WindowId {
        let slot = mount(&spec, runtime, root);
        self.inner.relationships.register(slot.lifecycle.id());
        ffi::register_geometry(slot.window, Rc::clone(slot.lifecycle.geometry_events()));
        let id = slot.lifecycle.id();
        self.inner.slots.borrow_mut().push(slot.clone());
        self.inner.clone().route();
        // Its own first frame, through its OWN handler and not the global
        // road: a window is very often opened from inside an event (a
        // sign-in that raises the workbench), and the road is busy carrying
        // that event. This is a direct call to a handler nobody is inside,
        // which is what "paint this window now" actually means.
        (slot.handler.borrow_mut())(AppEvent::Redraw);
        id
    }

    /// Observe future presentation receipts for one feed in this window.
    /// Only one observer is attached per window; replacement closes the old one.
    /// The event capacity is clamped to 1–256. Dropping the consumer disables
    /// tracking. CPU/native-compositing and unimplemented platforms explicitly
    /// report unavailable; see `bunny_ui::presentation` for timestamp limits.
    /// Returns `None` when the window is no longer open.
    #[must_use]
    pub fn observe_feed(
        &self,
        id: WindowId,
        feed: bunny_ui::image_engine::FeedKey,
        capacity: usize,
    ) -> Option<bunny_ui::presentation::FeedPresentation> {
        let slot = self.slot(id)?;
        let (observer, source) = bunny_ui::presentation::backend::channel(feed, capacity);
        metal::observe_feed(slot.presentation_view as ffi::Id, source.sender());
        *slot.presentation.borrow_mut() = Some(source);
        Some(observer)
    }

    /// Closes a window. The app stays up unless it was the last.
    pub fn close(&self, id: WindowId) {
        self.close_children(id);
        // the delegate still runs (the window leaves the registry and
        // the frame beat moves house if it lived here), but its
        // notification does NOT re-enter the scene: this is usually
        // called from inside the handler of the very window that asked
        if let Some(slot) = self.slot(id) {
            slot.presentation.borrow_mut().take();
            slot.confirmation.owner_closed();
            slot.runtime.retire_dialog_geometry();
            slot.lifecycle.geometry_events().retire();
            slot.lifecycle.fullscreen_events().retire();
            ffi::forget_geometry(slot.window, id);
            ffi::forget_fullscreen(slot.window);
            ffi::lend_hand(|| ffi::close_top_level(slot.window));
            self.inner.relationships.retire(id);
            self.inner
                .slots
                .borrow_mut()
                .retain(|live| live.lifecycle.id() != id);
        }
    }

    /// The windows the app has open, oldest first.
    pub fn windows(&self) -> Vec<WindowId> {
        self.inner
            .slots
            .borrow()
            .iter()
            .map(|slot| slot.lifecycle.id())
            .collect()
    }

    fn slot(&self, id: WindowId) -> Option<Rc<Slot>> {
        self.inner
            .slots
            .borrow()
            .iter()
            .find(|slot| slot.lifecycle.id() == id)
            .cloned()
    }

    /// Hides a live window and its descendants without destroying their scenes.
    /// Explicit child hide requests survive a later parent show. A descendant
    /// failure can leave earlier windows changed; retrying is safe.
    ///
    /// # Errors
    /// Returns `StaleWindow` for a closed or foreign ID, or a native failure.
    pub fn hide(&self, id: WindowId) -> Result<(), WindowError> {
        let slot = self.slot(id).ok_or(WindowError::StaleWindow)?;
        let previous = slot.lifecycle.set_hidden(true);
        if let Err(error) = self.refresh_window_visibility(id) {
            slot.lifecycle.set_hidden(previous);
            return Err(error);
        }
        self.refresh_child_visibility(id)
    }

    /// Shows a retained window unless an owning ancestor is hidden.
    /// Descendants preserve their own explicit hide requests. Native activation
    /// remains subject to OS policy. A descendant failure can leave earlier
    /// windows changed; retrying is safe.
    ///
    /// # Errors
    /// Returns `StaleWindow` for a closed or foreign ID, or a native failure.
    pub fn show(&self, id: WindowId) -> Result<(), WindowError> {
        let slot = self.slot(id).ok_or(WindowError::StaleWindow)?;
        let previous = slot.lifecycle.set_hidden(false);
        if let Err(error) = self.refresh_window_visibility(id) {
            slot.lifecycle.set_hidden(previous);
            return Err(error);
        }
        self.refresh_child_visibility(id)
    }

    /// Reports the background this window was given: what the system served
    /// of the ask in its spec. See [`window_background`] for the answer
    /// before a window exists.
    ///
    /// # Errors
    /// Returns [`WindowError::StaleWindow`] for a closed or foreign ID.
    pub fn background(&self, id: WindowId) -> Result<WindowBackground, WindowError> {
        self.slot(id).map(|slot| slot.background).ok_or(WindowError::StaleWindow)
    }

    /// Reports native visibility; this does not mean unobscured or focused.
    ///
    /// # Errors
    /// Returns [`WindowError::StaleWindow`] for a closed or foreign ID.
    pub fn visibility(&self, id: WindowId) -> Result<WindowVisibility, WindowError> {
        let slot = self.slot(id).ok_or(WindowError::StaleWindow)?;
        ffi::window_visibility(slot.window)
    }

    /// Replaces a window's user-close policy. Explicit [`App::close`] bypasses it.
    /// Return Cancel while an asynchronous save decision is pending. A callback
    /// may replace/remove itself or close/open windows; recursive requests for
    /// the same window fail with [`WindowError::CloseInProgress`].
    ///
    /// # Errors
    /// Returns [`WindowError::StaleWindow`] for a closed or foreign ID.
    pub fn on_close_requested(
        &self,
        id: WindowId,
        handler: impl FnMut(WindowId) -> CloseAction + 'static,
    ) -> Result<(), WindowError> {
        self.slot(id)
            .ok_or(WindowError::StaleWindow)?
            .lifecycle
            .on_close(handler);
        Ok(())
    }

    /// What the app lets go of for window `id` when the system says memory
    /// is short. The window's own caches go by themselves, before it.
    ///
    /// # Errors
    /// Returns [`WindowError::StaleWindow`] for a closed or foreign ID.
    pub fn on_memory_warning(
        &self,
        id: WindowId,
        release: impl Fn() + 'static,
    ) -> Result<(), WindowError> {
        let slot = self.slot(id).ok_or(WindowError::StaleWindow)?;
        *slot.memory.borrow_mut() = Some(Rc::new(release));
        Ok(())
    }

    /// Restores default Close handling for subsequent user-close requests.
    ///
    /// # Errors
    /// Returns [`WindowError::StaleWindow`] for a closed or foreign ID.
    pub fn clear_close_handler(&self, id: WindowId) -> Result<(), WindowError> {
        self.slot(id)
            .ok_or(WindowError::StaleWindow)?
            .lifecycle
            .clear();
        Ok(())
    }

    fn close_decision(&self, id: WindowId) -> Result<CloseAction, WindowError> {
        let action = self
            .slot(id)
            .ok_or(WindowError::StaleWindow)?
            .lifecycle
            .decide()?;
        if action == CloseAction::Hide && self.slot(id).is_some() {
            self.hide(id)?;
        } else if action == CloseAction::Close {
            self.close_children(id);
        }
        Ok(action)
    }

    /// Requests closure through the same policy as the native close button.
    ///
    /// # Errors
    /// Returns [`WindowError::StaleWindow`] for a closed or foreign ID.
    /// Same-window callback recursion returns [`WindowError::CloseInProgress`].
    pub fn request_close(&self, id: WindowId) -> Result<CloseAction, WindowError> {
        let action = self.close_decision(id)?;
        if action == CloseAction::Close {
            self.close(id);
        }
        Ok(action)
    }

    /// Explicitly tears down every window, bypassing user-close policies.
    pub fn quit(&self) {
        for id in self.windows() {
            self.close(id);
        }
    }

    /// Puts the app's menus on the mac's menu bar, replacing the bar that
    /// was there — call it again when the keys behind the items change.
    ///
    /// The bar is arranged by the mac's rules: the app menu first, with
    /// About, the app's Settings and Quit filed there beside the platform's
    /// Services, Hide and Show All; then the app's menus; then a Window menu
    /// before Help. The keymap hears every stroke before an item's key
    /// equivalent does, an item the frontmost window does not answer is
    /// drawn disabled, and the standard edits reach whoever holds the
    /// keyboard — see [`bunny_ui::menu`].
    ///
    /// One bar for the app, as the mac has one menu bar: every window's
    /// commands run in the window that is frontmost when they are chosen.
    /// The mac's own items are worded in the language the windows read
    /// ([`App::locale`], [`bunny_ui::words`]), and worded again by the
    /// app when that language moves.
    pub fn set_menu_bar(&self, bar: &bunny_ui::menu::MenuBar) {
        let locale = self.inner.locale();
        let words = bunny_ui::words::Words::for_locale(&locale);
        ffi::install_menu_bar(&menu::arrange(bar, &ffi::app_name(), &words));
        *self.inner.menu_bar.borrow_mut() = Some(bar.clone());
        *self.inner.menu_locale.borrow_mut() = Some(locale);
    }

    /// Enters the AppKit run loop. Returns when the app terminates.
    pub fn run(&self) {
        ffi::run();
    }
}

impl AppInner {
    /// Installs the one set of platform gates, routing each to the
    /// window the event came from. Idempotent — the first `open` arms
    /// it and the rest ride it.
    fn route(self: Rc<Self>) {
        if self.routed.replace(true) {
            return;
        }
        let closing = App {
            inner: Rc::clone(&self),
        };
        ffi::set_close_gate(Rc::new(move |window| {
            let id = closing
                .inner
                .live()
                .iter()
                .find(|slot| slot.window == window)
                .map(|slot| slot.lifecycle.id());
            id.is_some_and(|id| {
                closing.close_decision(id) == Ok(CloseAction::Close) && closing.slot(id).is_some()
            })
        }));
        let app = Rc::clone(&self);
        ffi::set_handler(Box::new(move |event| {
            if let AppEvent::DialogGeometryChanged(observation) = event {
                observation.deliver();
                return;
            }
            if let AppEvent::Fullscreen(change) = event {
                let source = ffi::event_source();
                if let Some(slot) = app.live().into_iter().find(|slot| slot.window == source) {
                    slot.lifecycle.fullscreen_events().observe(change);
                }
                return;
            }
            if let AppEvent::GeometryChanged(observation) = event {
                if let Some(slot) = app.live().into_iter().find(|slot| slot.lifecycle.id() == observation.id()) {
                    slot.lifecycle.geometry_events().observe_captured(&observation);
                }
                return;
            }
            if let AppEvent::AppearanceChanged(appearance) = event {
                bunny_ui::theme::observe_system_appearance(appearance);
            }
            let source = ffi::event_source();
            let gone = matches!(event, AppEvent::WindowClosed);
            let spoke = matches!(event, AppEvent::Locale);
            for slot in app.live() {
                // source 0 is a beat every window shares
                if source == 0 || slot.window == source {
                    if gone {
                        slot.confirmation.owner_closed();
                    }
                    let mut handler = slot.handler.borrow_mut();
                    handler(event.clone());
                    drop(handler);
                    if matches!(event, AppEvent::MemoryPressure) {
                        let release = slot.memory.borrow().clone();
                        if let Some(release) = release {
                            release();
                        }
                    }
                }
            }
            if gone {
                app.buried(source);
            }
            if spoke {
                // the bar is one for the app: worded again, once, after
                // every window has heard the system's new languages
                app.refresh_menu_bar();
            }
        }));
        let app = Rc::clone(&self);
        ffi::set_key_gate(Box::new(move |stroke| {
            app.addressed().is_some_and(|slot| (slot.key_gate.borrow_mut())(stroke))
        }));
        let app = Rc::clone(&self);
        ffi::set_drag_gate(Box::new(move |x, y| {
            app.addressed().is_some_and(|slot| (slot.drag_gate)(x, y))
        }));
        let app = Rc::clone(&self);
        ffi::set_file_drag(Box::new(move |source, x, y, paths, phase| {
            app.live()
                .into_iter()
                .find(|slot| slot.window == source)
                .is_some_and(|slot| (slot.file_drag)(x, y, paths, phase))
        }));
        let index_app = Rc::clone(&self);
        let rect_app = Rc::clone(&self);
        ffi::set_ime_resolvers(
            Box::new(move |x, y| {
                index_app.addressed().and_then(|slot| (slot.ime_index)(x, y))
            }),
            Box::new(move |utf16| {
                rect_app.addressed().and_then(|slot| (slot.ime_rect)(utf16))
            }),
        );
        let app = Rc::clone(&self);
        ffi::set_menu_answers(Box::new(move |window, pick| {
            app.live()
                .into_iter()
                .find(|slot| slot.window == window)
                .is_some_and(|slot| (slot.menu_answers)(pick))
        }));
        let app = Rc::clone(&self);
        webview::set_dispatch(move |event| {
            // a page belongs to ONE window and every other answers
            // "not mine" — the walk is the routing
            for slot in app.live() {
                (slot.on_web)(event.clone());
            }
        });
    }

    /// A snapshot of the open slots — taken before any handler runs, so
    /// a window that opens or closes inside one does not disturb the
    /// walk.
    fn live(&self) -> Vec<Rc<Slot>> {
        self.slots.borrow().clone()
    }

    /// The window the event now being answered belongs to ([`addressee`]).
    fn addressed(&self) -> Option<Rc<Slot>> {
        let window = addressee(ffi::event_source(), ffi::key_window);
        self.live().into_iter().find(|slot| slot.window == window)
    }

    /// Drops the slot of a window that has gone.
    fn buried(&self, window: usize) {
        if let Some(slot) = self
            .slots
            .borrow()
            .iter()
            .find(|slot| slot.window == window)
        {
            slot.presentation.borrow_mut().take();
            slot.runtime.retire_dialog_geometry();
            slot.lifecycle.geometry_events().retire();
            slot.lifecycle.fullscreen_events().retire();
            ffi::forget_geometry(slot.window, slot.lifecycle.id());
            ffi::forget_fullscreen(slot.window);
            self.relationships.retire(slot.lifecycle.id());
        }
        self.slots.borrow_mut().retain(|slot| slot.window != window);
    }

    /// The locale the windows read: the app's pin, else the system's
    /// preferred languages, read now.
    fn locale(&self) -> Locale {
        self.pinned_locale.borrow().clone().unwrap_or_else(bunny_ui_apple::ffi::preferred_locale)
    }

    /// Words the bar on the menu bar in the locale the windows read —
    /// when that moved since the bar was last arranged. A report that
    /// changes nothing leaves the bar standing.
    fn refresh_menu_bar(&self) {
        let bar = self.menu_bar.borrow();
        let Some(bar) = bar.as_ref() else { return };
        let locale = self.locale();
        if self.menu_locale.borrow().as_ref() == Some(&locale) {
            return;
        }
        let words = bunny_ui::words::Words::for_locale(&locale);
        ffi::install_menu_bar(&menu::arrange(bar, &ffi::app_name(), &words));
        *self.menu_locale.borrow_mut() = Some(locale);
    }
}

/// Like [`run_window`], but with the `Runtime` assembled by the caller —
/// the path for apps with their own environment (the text engine is still
/// the assembler's responsibility).
pub fn run_window_with(title: &str, size: Size, runtime: Runtime, root: impl View) {
    run_window_chrome(title, size, Chrome::Native, runtime, root)
}

/// Like [`run_window_with`], choosing who draws the window's top edge.
///
/// One window, and the loop: the sugar over [`App`] every single-window
/// app is.
pub fn run_window_chrome(
    title: &str,
    size: Size,
    chrome: Chrome,
    runtime: Runtime,
    root: impl View,
) {
    let app = App::new();
    app.open(WindowSpec::titled(title).size(size.width, size.height).chrome(chrome), Rc::new(runtime), root);
    app.run();
}

/// Raises the window `spec` asks for and wires everything that lives as
/// long as it does — the frame path, the pools, the gates and the event
/// handler — into a slot the [`App`] holds and routes to.
/// The reasons a wake drew a frame, as one token for the tape: `dirty+wrote`,
/// or `-` when there was none.
fn why(need: bunny_ui::runtime::FrameNeed) -> String {
    let reasons = [
        (need.asked, "asked"),
        (need.dirty, "dirty"),
        (need.wrote, "wrote"),
        (need.paints, "paints"),
        (need.theme, "theme"),
        (need.environment, "environment"),
        (need.insets, "insets"),
        (need.webview, "webview"),
    ];
    let named: Vec<&str> = reasons
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, name)| *name)
        .collect();
    if named.is_empty() {
        "-".to_string()
    } else {
        named.join("+")
    }
}

/// A layout size in AppKit's own struct — the one crossing `create_window`
/// takes. Both types are foreign here, so it is a function, not a `From`.
const fn cg_size(size: Size) -> ffi::CGSize {
    ffi::CGSize {
        width: size.width,
        height: size.height,
    }
}

/// Is this canvas a dark one? Rec. 601 luma under the midpoint — the same
/// question the Windows shell asks before it dresses a caption.
fn is_dark(canvas: bunny_ui::layout::Color) -> bool {
    let luma = canvas.r as u32 * 299 + canvas.g as u32 * 587 + canvas.b as u32 * 114;
    luma < 128 * 1000
}

fn mount(spec: &WindowSpec, runtime: Rc<Runtime>, root: impl View) -> Rc<Slot> {
    runtime.set_dialog_geometry_dispatch(ffi::queue_dialog_geometry);
    let lifecycle = Rc::new(Lifecycle::default());
    let confirmation = bunny_ui::window::ConfirmationSlot::new(
        lifecycle.id(),
        bunny_ui::window::ConfirmationKind::AppKitSheet,
    );
    // a shell presents the list and never reads it: what no pixel can show
    // is not drawn
    runtime.drop_unseen();
    let title: &str = &spec.title;
    let size = spec.opening_size();
    let chrome = spec.chrome;
    // the placement is armed before the window exists: the buttons are
    // born with it, and the first frame already has them in place
    ffi::set_traffic_lights(chrome.lights());
    // the window is raised with the scene's ears closed: AppKit's key
    // notifications are SYNCHRONOUS, and a window opened from inside an
    // event would re-enter the handler that asked for it
    let background = window_background(spec.background);
    let window = ffi::lend_hand(|| {
        ffi::create_window(
            title,
            cg_size(size),
            spec.min.map(cg_size),
            chrome,
            spec.manners,
            background,
        )
    });
    bunny_ui::theme::observe_system_appearance(ffi::os_appearance());
    bunny_ui::theme::observe_menu_look(bunny_ui::theme::MenuLook::MACOS);
    let accessibility = Rc::new(ffi::Accessibility::new(window));
    // a task that lands on a worker thread asks the main run loop for
    // one more turn; the frame it takes drains the queue on its way
    ffi::install_wake_source();
    runtime.set_wake_hook(std::sync::Arc::new(ffi::wake_from_any_thread));
    // the system's word that memory is short reaches the windows as an
    // event, and the caches go first
    ffi::install_memory_pressure();
    // the system's languages reach the scene before its first frame; a
    // locale the app pinned (`App::set_locale`) stands over them
    runtime.set_system_locale(bunny_ui_apple::ffi::preferred_locale());
    // the sleepers' clock is the wall, and their alarm is the shell's own
    // timer (`ffi::aim_tasks`): a poller thirty milliseconds away no
    // longer keeps the display link beating at full rate
    runtime.drive_tasks_by_wall();
    // a box's overlay — a caret — rides a layer of its own on the GPU
    // road: a blink repaints the layer, and the window behind it stands
    runtime.set_overlay_layers(metal::active(window.view()));
    // the cursor AppKit puts back between two of the shell's turns
    ffi::install_cursor_keeper();
    // two owners: the keyboard gate and the event handler
    let root = Rc::new(root);

    // one frame: the Runtime settles, lays out, retains the hits for
    // pointer events; the RETAINED surface repaints only the damage
    // (hover repaints one row, not the window) — the shell blits, aligns
    // the cursor and mirrors the focused field for the input system (the
    // IME's synchronous questions answer from this mirror). Resize,
    // scale or theme change retires the surface and starts a fresh one.
    let surface: Rc<RefCell<Option<(bunny_ui::raster::Surface, usize, bunny_ui::layout::Color)>>> =
        Rc::new(RefCell::new(None));
    // the open popovers' child panels, pooled by identity path
    let panels: Rc<RefCell<std::collections::HashMap<String, ffi::WindowHandle>>> =
        Rc::new(RefCell::new(std::collections::HashMap::new()));
    // the open DIALOGS' real windows, pooled the same way — a closed
    // dialog's window stays reusable-dead like a panel, and reopening
    // re-adopts it
    let dialogs: Rc<RefCell<std::collections::HashMap<String, ffi::WindowHandle>>> =
        Rc::new(RefCell::new(std::collections::HashMap::new()));
    // each dialog's retained surface — the main CPU road's discipline
    // (damage only), so hover inside a dialog repaints a row, never
    // the whole card
    type DialogSurface = (bunny_ui::raster::Surface, usize, bunny_ui::layout::Color);
    let dialog_surfaces: Rc<RefCell<std::collections::HashMap<String, DialogSurface>>> =
        Rc::new(RefCell::new(std::collections::HashMap::new()));
    // The scene a popover's MATERIAL samples, kept per panel beside the base
    // commands it was rasterized from. A card that scrolls its own text does
    // not move the window behind it, and re-rasterizing that window every
    // frame to hand the pane the same pixels is fifteen milliseconds a frame
    // spent proving nothing changed.
    type Beneath = (Vec<bunny_ui::layout::DrawCommand>, (usize, usize), bunny_ui::raster::Bitmap);
    let beneaths: Rc<RefCell<std::collections::HashMap<String, Beneath>>> =
        Rc::new(RefCell::new(std::collections::HashMap::new()));
    // The commands each host SEGMENT was last rasterized from, with
    // the content box and scale they were rasterized at — the ledger
    // that keeps a steady frame from re-proving the same pixels (the
    // beneaths' twin, for the sandwich above the island).
    type SegmentKept =
        (Vec<bunny_ui::layout::DrawCommand>, (f64, f64, f64, f64), usize);
    let segments_kept: Rc<RefCell<std::collections::HashMap<String, SegmentKept>>> =
        Rc::new(RefCell::new(std::collections::HashMap::new()));
    // present takes a READY display list to the window — the tick path
    // reuses it without paying settle, effects or the IME tail
    let present: Rc<dyn Fn(&Runtime, bunny_ui::layout::DisplayList, trace::Origin)> = Rc::new({
        let surface = Rc::clone(&surface);
        let panels = Rc::clone(&panels);
        let dialogs = Rc::clone(&dialogs);
        let dialog_surfaces = Rc::clone(&dialog_surfaces);
        let segments_kept = Rc::clone(&segments_kept);
        let beneaths = Rc::clone(&beneaths);
        let translucent = background.is_translucent();
        let blurred = background == WindowBackground::Blurred;
        // which way the blurred window was last dressed, dark or light
        let dressed = Cell::new(None::<bool>);
        move |runtime: &Runtime,
              full_display: bunny_ui::layout::DisplayList,
              via: trace::Origin| {
            let (width, height) = window.content_size();
            let scale = window.scale();
            // the alpha of the canvas is real only where the system
            // composites the window by it. An opaque window, and every
            // dialog and popover, stands on the canvas at full strength
            let solid = bunny_ui::theme::canvas().with_alpha(255);
            let canvas = if translucent { bunny_ui::theme::canvas() } else { solid };
            if blurred {
                // the system's material tints itself by the window's
                // appearance: it follows the scene, not the desktop
                let dark = is_dark(solid);
                if dressed.replace(Some(dark)) != Some(dark) {
                    window.dress(dark);
                }
            }
            let physical = ((width.round() as usize) * scale, (height.round() as usize) * scale);
            let live_resize = window.in_live_resize();
            // BUNNY_PRESENT_TRACE=1: the tape a trembling resize is
            // diagnosed from — what presented, at which size, on whose
            // ask, how long each stage took, and whether the window
            // moved under it. See the `trace` module for the format.
            let mut traced =
                trace::begin(width, height, live_resize, full_display.len(), via);
            // the window presents everything BEFORE the first popover;
            // each popover re-presents its own slice on a child panel
            // in screen coordinates — that is how it leaves the window
            // the native hosts FIRST — before the window's own
            // present, before the popover panels, before anything
            // that blocks. A hosted engine renders OUT of process:
            // the sooner it holds its frame, the sooner its relayout
            // runs — in parallel with everything below — and a live
            // resize stops reading as the page chasing the window.
            // Mounted on first sight, placed every frame, swept when
            // the subtree goes; the flip is into the LAYOUT's world,
            // like the live layers.
            let hosts = runtime.hosts();
            let placed =
                runtime.last_viewport().map_or(height, |viewport| viewport.height);
            for host in &hosts {
                let bunny_ui::host::HostSpec::Webview { document, .. } = &host.spec else {
                    // a video host is the web's: the box stays reserved
                    // and empty here, and the console says so once
                    bunny_ui::host::refuse_video_once();
                    continue;
                };
                // the stamp fingerprints the whole spec: a changed
                // url, script set or declared hook re-instructs
                let stamp = webview::stamp(&host.spec);
                window.host_place(
                    &host.path,
                    &stamp,
                    ffi::HostGeometry {
                        frame: (
                            host.frame.origin.x,
                            host.frame.origin.y,
                            host.frame.size.width,
                            host.frame.size.height,
                        ),
                        window: (
                            host.visible.origin.x,
                            host.visible.origin.y,
                            host.visible.size.width,
                            host.visible.size.height,
                        ),
                        view_height: placed,
                    },
                    |place| webview::create_placed(&host.path, &host.spec, place),
                    |child, _stamp| webview::update(&host.path, child, &host.spec),
                );
                ffi::host_scroll_policy(&host.path, document.as_ref().filter(|document| !document.editable).map_or(
                    bunny_ui::host::DocumentScroll::Document, |document| document.scroll,
                ));
            }
            let alive = hosts.iter().map(|host| host.path.clone()).collect::<Vec<_>>();
            window.host_sweep(&alive);
            traced.stage("H", format_args!("hosts={}", hosts.len()));
            let overlays = runtime.overlays();
            let display = match overlays.first() {
                Some(first) => full_display.translated_slice((0, first.display.0), 0.0, 0.0),
                None => full_display.clone(),
            };
            // the sandwich: what painted ABOVE a host leaves the
            // window's present and composites on a segment surface
            // between the platform views — paint order stays the
            // truth over the islands. A scene with nothing after its
            // hosts answers nothing here and pays nothing. Every
            // carve below cuts from the ORIGINAL list: ranges never
            // chase indices another carve already moved.
            // only what actually LANDS on an island leaves the scene —
            // command by command, each under the clips that governed
            // it. A focus ring hugging the pane lifts alone; the
            // stripe beside it and the status bar under it STAY, and a
            // scene with nothing on its islands pays exactly what it
            // paid before the sandwich existed.
            //
            // WHILE THE WINDOW CHANGES SIZE the segments come home,
            // under the law the live boxes already obey: a segment's
            // commands change on every step of a resize, and a
            // changed segment is a CPU raster of its whole box INSIDE
            // the present. A border hugging an island rasterized the
            // island — measured at ~3.3M pixels and ~165 ms per step,
            // an 18-step drag where the same gesture without it ran
            // 198 — so the drag starved and the compositor stretched
            // stale frames between rare presents, which is what a
            // trembling resize IS. Home, the commands paint in the
            // drawable and move with the window by construction; the
            // island covers its one-point overlap for the length of
            // the gesture, and the end-of-gesture Redraw mints the
            // segment back.
            let mut segment_ranges: Vec<(usize, usize)> = Vec::new();
            let segments: Vec<(String, bunny_ui::layout::DisplayList)> = if live_resize {
                Vec::new()
            } else {
                runtime
                    .host_segments(full_display.len())
                    .into_iter()
                    .filter_map(|(path, range)| {
                        let host = hosts.iter().find(|host| {
                            host.path == path
                                && host.visible.size.width > 0.0
                                && host.visible.size.height > 0.0
                        })?;
                        let island = bunny_ui::layout::Rect {
                            origin: bunny_ui::layout::Point {
                                x: host.frame.origin.x + host.visible.origin.x,
                                y: host.frame.origin.y + host.visible.origin.y,
                            },
                            size: host.visible.size,
                        };
                        let (carves, lifted) =
                            bunny_ui::raster::carve_covering(&full_display, range, island)?;
                        segment_ranges.extend(carves);
                        Some((path, lifted))
                    })
                    .collect()
            };
            {
                let mut store = panels.borrow_mut();
                let mut dead: Vec<String> = store
                    .keys()
                    .filter(|path| !overlays.iter().any(|overlay| &overlay.path == *path))
                    .cloned()
                    .collect();
                for path in dead.drain(..) {
                    if let Some(panel) = store.remove(&path) {
                        panel.close_panel(&window);
                        // forgotten by the store, it is nobody's: the
                        // panel and its view go with it
                        panel.release_panel();
                    }
                    beneaths.borrow_mut().remove(&path);
                }
                // the dialogs' own sweep, AFTER the panels': a dropdown
                // inside a closing dialog detaches from the dialog
                // first. The window stays pooled reusable-dead like a
                // panel; the ceremony runs under `lend_hand` — the
                // key-travel notifications AppKit fires synchronously
                // must not re-enter the handler mid-present.
                let mut dialog_store = dialogs.borrow_mut();
                let dead_dialogs: Vec<String> = dialog_store
                    .iter()
                    .filter(|(path, dialog)| {
                        dialog.is_visible()
                            && !overlays.iter().any(|overlay| &overlay.path == *path)
                    })
                    .map(|(path, _)| path.clone())
                    .collect();
                let mut focus_dialog = dead_dialogs.iter().any(|path| {
                    dialog_store.get(path).is_some_and(ffi::WindowHandle::is_key)
                });
                for path in &dead_dialogs {
                    if let Some(dialog) = dialog_store.get(path) {
                        ffi::lend_hand(|| dialog.close_panel(&window));
                    }
                    dialog_surfaces.borrow_mut().remove(path);
                }
                for overlay in &overlays {
                    // a dialog or an alert presents on a REAL window, not
                    // a panel — raised on first sight, held to the frame
                    // layout answered (which is the frame the window
                    // itself reported through `Runtime::set_dialog_frame`,
                    // so a steady frame is a no-op under the ε guard; an
                    // alert's SIZE is its content's, so a taller ask
                    // grows its window here)
                    let asked = match &overlay.surface {
                        bunny_ui::layout::OverlaySurface::Window(spec) => Some((
                            spec.title.as_ref(),
                            ffi::DialogManners::Workspace {
                                min: (spec.min.width, spec.min.height),
                                // scene chrome: the header owns the top
                                // edge and the native lights sit where the
                                // spec says
                                lights: match &spec.chrome {
                                    bunny_ui::layout::DialogChrome::Native => None,
                                    bunny_ui::layout::DialogChrome::Scene { lights } => {
                                        Some((lights.x, lights.y))
                                    }
                                },
                            },
                        )),
                        bunny_ui::layout::OverlaySurface::Alert(spec) => {
                            Some((spec.title.as_ref(), ffi::DialogManners::Ask))
                        }
                        bunny_ui::layout::OverlaySurface::Layer => None,
                    };
                    if let Some((title, manners)) = asked {
                        let x = overlay.frame.origin.x;
                        let y = overlay.frame.origin.y;
                        let w = overlay.frame.size.width;
                        let h = overlay.frame.size.height;
                        let created = !dialog_store.contains_key(&overlay.path);
                        let dialog =
                            *dialog_store.entry(overlay.path.clone()).or_insert_with(|| {
                                ffi::lend_hand(|| {
                                    ffi::create_dialog(&window, title, w, h, manners)
                                })
                            });
                        let opening = created || !dialog.is_visible();
                        ffi::lend_hand(|| {
                            if opening && !created {
                                // a pooled window lost its child tie on
                                // close — re-adopt before it fronts
                                dialog.attach_to(&window);
                            }
                            dialog.set_content_frame_screen(
                                window.layout_rect_to_screen(x, y, w, h),
                            );
                            if opening {
                                // Order in now; focus only after the complete
                                // stack reflects layout's modal floor.
                                dialog.order_front();
                                focus_dialog = true;
                            }
                        });
                        if dialog.bind_dialog_geometry(
                            &window,
                            runtime.dialog_geometry_session(&overlay.path),
                        ) {
                            let (x, y, width, height) = dialog.content_rect_in_layout(&window);
                            runtime.set_dialog_frame(
                                &overlay.path,
                                bunny_ui::layout::Rect {
                                    origin: bunny_ui::layout::Point { x, y },
                                    size: Size { width, height },
                                },
                            );
                        }
                        dialog.set_scene_origin(x, y);
                        if opening {
                            // the hover painted at open time froze over
                            // a parent that is now inert — clear it
                            let _ = runtime.pointer_exited();
                        }
                        // the slice presents by the main CPU road's
                        // discipline: a retained surface, damage only.
                        // No BLEED and no backdrop sampling — the
                        // chrome and the shadow are the system's own.
                        let slice = full_display.translated_slice(overlay.display, -x, -y);
                        // the GPU road first: a grafted dialog presents
                        // its slice on its own layer, and pays no
                        // Surface, no RGBA mirror and no blit — which is
                        // the whole of what a resize step used to cost
                        if metal::present_view(
                            dialog.view(),
                            &slice,
                            Size { width: w, height: h },
                            scale,
                            solid,
                            &*runtime.text(),
                            &*runtime.images(),
                            dialog.in_live_resize(),
                        ) {
                            continue;
                        }
                        let physical =
                            ((w.round() as usize) * scale, (h.round() as usize) * scale);
                        let mut kept = dialog_surfaces.borrow_mut();
                        let stale = match kept.get(&overlay.path) {
                            Some((retained, retained_scale, retained_canvas)) => {
                                retained.bitmap().width() != physical.0
                                    || retained.bitmap().height() != physical.1
                                    || *retained_scale != scale
                                    || *retained_canvas != solid
                            }
                            None => true,
                        };
                        if stale {
                            kept.insert(
                                overlay.path.clone(),
                                (
                                    bunny_ui::raster::Surface::new(
                                        physical.0, physical.1, scale, solid,
                                    ),
                                    scale,
                                    solid,
                                ),
                            );
                        }
                        let (retained, _, _) =
                            kept.get_mut(&overlay.path).expect("surface for the dialog");
                        let damage =
                            retained.frame(slice, &*runtime.text(), &*runtime.images());
                        if !damage.is_empty() {
                            dialog.present_pixels(physical, retained.bitmap().pixels(), &damage);
                        }
                        continue;
                    }
                    // the panel is BLED around the frame so the card's
                    // own shadow has room — the same pixels every
                    // target paints, no system shadow involved
                    const BLEED: f64 = 32.0;
                    let x = overlay.frame.origin.x - BLEED;
                    let y = overlay.frame.origin.y - BLEED;
                    let w = overlay.frame.size.width + 2.0 * BLEED;
                    let h = overlay.frame.size.height + 2.0 * BLEED;
                    // a popover born inside a dialog is the DIALOG's
                    // child: it stacks above the dialog and rides its
                    // moves — the identity path says whose it is
                    let host = dialog_store
                        .iter()
                        .find(|(dialog_path, dialog)| {
                            dialog.is_visible()
                                && overlay.path.starts_with(dialog_path.as_str())
                        })
                        .map_or(window, |(_, dialog)| *dialog);
                    let panel = store.entry(overlay.path.clone()).or_insert_with(|| {
                        let panel = ffi::create_panel(&host, w, h);
                        // A tooltip explains and a drag's label rides the
                        // hand: neither takes input, and the bleed puts each
                        // panel right over the box under the hand. Tracked,
                        // each would take the pointer from the window beneath
                        // it — its entry and exit read as the hand crossing
                        // windows — and AppKit would dress it in the arrow as
                        // it came and went.
                        if overlay.path == bunny_ui::layout::TOOLTIP_PATH
                            || overlay.path == bunny_ui::layout::DRAG_LABEL_PATH
                        {
                            panel.pass_pointer_through();
                        }
                        panel
                    });
                    panel.set_frame_screen(window.layout_rect_to_screen(x, y, w, h));
                    panel.set_scene_origin(x, y);
                    let slice = full_display.translated_slice(overlay.display, -x, -y);
                    let panel_physical =
                        ((w.round() as usize) * scale, (h.round() as usize) * scale);
                    // What a MATERIAL inside the popover samples. The panel
                    // carries only the popover's own commands, so a pane in
                    // one would otherwise read transparency and show nothing
                    // — which is a glass card with no glass on it. The window
                    // under the panel is rasterized into the panel's own
                    // pixels and handed over for sampling ONLY: the panel has
                    // to stay transparent everywhere the popover does not
                    // paint, so this is never drawn.
                    //
                    // Skipped when the popover asks for no material, which is
                    // every menu and every tooltip.
                    let wants_backdrop = slice.iter().any(|command| {
                        matches!(command, bunny_ui::layout::DrawCommand::Backdrop { .. })
                    });
                    if wants_backdrop {
                        let base = full_display.translated_slice(
                            (0, overlays.first().map_or(full_display.len(), |o| o.display.0)),
                            -x,
                            -y,
                        );
                        let commands: Vec<_> = base.iter().cloned().collect();
                        let mut kept = beneaths.borrow_mut();
                        let stale = kept.get(&overlay.path).is_none_or(|(was, size, _)| {
                            *size != panel_physical || *was != commands
                        });
                        if stale {
                            // a popover is a panel of its own, with nothing
                            // blurred behind it: its material reads the
                            // window as an opaque one
                            let fresh = bunny_ui::raster::rasterize_with(
                                &base,
                                panel_physical.0,
                                panel_physical.1,
                                scale,
                                solid,
                                &*runtime.text(),
                                &*runtime.images(),
                            );
                            kept.insert(overlay.path.clone(), (commands, panel_physical, fresh));
                        }
                    } else {
                        beneaths.borrow_mut().remove(&overlay.path);
                    }
                    let kept = beneaths.borrow();
                    let bitmap = bunny_ui::raster::rasterize_over(
                        &slice,
                        panel_physical.0,
                        panel_physical.1,
                        scale,
                        bunny_ui::layout::Color { r: 0, g: 0, b: 0, a: 0 },
                        &*runtime.text(),
                        &*runtime.images(),
                        kept.get(&overlay.path).map(|(_, _, bitmap)| bitmap),
                    );
                    drop(kept);

                    // a raster onto a transparent ground is ALREADY
                    // premultiplied (rgb = colour x coverage) — exactly
                    // what the panel's CGImage declares. Multiplying
                    // here again squared the alpha: card bodies are
                    // opaque and never showed it, their soft shadows
                    // were quietly half as deep as designed
                    let rgba = bitmap.to_rgba_bytes();
                    panel.blit_partial(
                        panel_physical.0,
                        panel_physical.1,
                        &rgba,
                        &[(0, 0, panel_physical.0 as i64, panel_physical.1 as i64)],
                    );
                }
                let ordered: Vec<_> = overlays
                    .iter()
                    .filter_map(|overlay| {
                        dialog_store.get(&overlay.path).filter(|dialog| dialog.is_visible()).copied()
                    })
                    .collect();
                ffi::lend_hand(|| {
                    ffi::set_window_modals(&window, &ordered);
                    // A background dismissal must not steal another scene's
                    // keyboard. Opening a dialog is an explicit focus request.
                    if focus_dialog {
                        ordered.last().unwrap_or(&window).make_key_with_view();
                    }
                });
            }
            traced.stage("O", format_args!("panels={}", overlays.len()));
            if metal::active(window.view()) {
                // GPU present: the same display list, no Surface in the
                // path — the drawable is the frame. The LIVE boxes are
                // carved out: their commands would churn the atlas on
                // every step, so each presents on its own sublayer and
                // the drawable keeps the hole (the ground behind the
                // box paints; the layer composites over it).
                //
                // WHILE THE WINDOW CHANGES SIZE they come home. A
                // sublayer is placed by us and the window frame by the
                // system, and the two land in different beats — a drag
                // makes that beat visible as a mark that trails the
                // corner it sits in. Inside the drawable there is no
                // second beat: the presenter already commits it in the
                // resize's own transaction, so the box moves with the
                // window by construction. The layers come back, seeded
                // afresh, when the hand lets go.
                let resizing = live_resize;
                if resizing {
                    window.live_layer_sweep(&[]);
                    runtime.forget_live_surfaces();
                }
                let live = if resizing { Vec::new() } else { runtime.live_slices() };
                // one carve, all ranges against the original indices
                // (a live box above a host is carved TWICE over the
                // same commands, which removes them once — its hidden
                // layer below the page is waste the segment covers)
                let mut carve = live.clone();
                carve.extend(segment_ranges.iter().copied());
                if carve.is_empty() {
                    metal::present_view(window.view(),
                        &display,
                        Size { width, height },
                        scale,
                        canvas,
                        &*runtime.text(),
                        &*runtime.images(),
                        live_resize,
                    );
                } else {
                    metal::present_view(window.view(),
                        &display.without_slices(&carve),
                        Size { width, height },
                        scale,
                        canvas,
                        &*runtime.text(),
                        &*runtime.images(),
                        live_resize,
                    );
                    // an ordinary frame repaints only the live boxes
                    // whose picture changed OR whose size did (the
                    // ledger decides), and re-places every layer so a
                    // moved bar carries its mark along for the cost of
                    // a frame set. The flip is into the LAYOUT's world,
                    // which mid-resize is not the view's.
                    let placed = runtime
                        .last_viewport()
                        .map_or(height, |viewport| viewport.height);
                    for blit in runtime.live_islands_all(scale) {
                        window.live_layer_blit(
                            &blit.path,
                            blit.frame.origin.x,
                            blit.frame.origin.y,
                            blit.frame.size.width,
                            blit.frame.size.height,
                            placed,
                            scale,
                            blit.width,
                            blit.height,
                            &blit.premultiplied,
                        );
                    }
                    for (path, frame) in runtime.live_frames() {
                        window.live_layer_place(
                            &path,
                            frame.origin.x,
                            frame.origin.y,
                            frame.size.width,
                            frame.size.height,
                            placed,
                        );
                    }
                }
                if !resizing {
                    window.live_layer_sweep(&runtime.live_paths());
                }
                // the thumbs the scene left to layers, on every frame —
                // the one the presenter skipped included: a thumb that
                // moved is all such a frame is
                window.thumb_layers(&runtime.thumbs(), placed, scale);
            } else {
                let mut slot = surface.borrow_mut();
                let stale = match &*slot {
                    Some((retained, retained_scale, retained_canvas)) => {
                        retained.bitmap().width() != physical.0
                            || retained.bitmap().height() != physical.1
                            || *retained_scale != scale
                            || *retained_canvas != canvas
                    }
                    None => true,
                };
                if stale {
                    // the backing is drawn as a premultiplied image either
                    // way; a translucent surface is the one that makes the
                    // bytes agree with that where alpha is not 255
                    let fresh = if translucent {
                        bunny_ui::raster::Surface::translucent(
                            physical.0, physical.1, scale, canvas,
                        )
                    } else {
                        bunny_ui::raster::Surface::new(physical.0, physical.1, scale, canvas)
                    };
                    *slot = Some((fresh, scale, canvas));
                }
                let (retained, _, _) = slot.as_mut().expect("surface for the frame");
                // the CPU surface keeps the same law: the segments'
                // commands leave the window and ride their surfaces
                let display = if segment_ranges.is_empty() {
                    display
                } else {
                    display.without_slices(&segment_ranges)
                };
                let damage = retained.frame(display, &*runtime.text(), &*runtime.images());
                if !damage.is_empty() {
                    // present only the wounds
                    window.present_pixels(physical, retained.bitmap().pixels(), &damage);
                }
            }
            traced.stage(
                "M",
                format_args!("sync={}", u8::from(metal::active(window.view()) && live_resize)),
            );
            // the segments themselves: rasterized only when their
            // commands changed (the ledger's answer, the beneaths'
            // discipline), blitted between the platform views, swept
            // the frame nothing paints above a host
            {
                let mut kept = segments_kept.borrow_mut();
                let mut alive: Vec<String> = Vec::new();
                let mut rastered = 0usize;
                let mut raster_px = 0usize;
                for (host, slice) in &segments {
                    // the surface is the CONTENT's box, never the
                    // window: a ring's segment rasterizes a ring —
                    // which is what keeps a live resize at the
                    // window's own pace
                    let Some(bounds) =
                        bunny_ui::raster::list_bounds(slice, &*runtime.text())
                    else {
                        continue; // nothing paints — nothing to lift
                    };
                    let pad = 2.0;
                    let x0 = (bounds.origin.x - pad).max(0.0);
                    let y0 = (bounds.origin.y - pad).max(0.0);
                    let x1 = (bounds.origin.x + bounds.size.width + pad).min(width);
                    let y1 = (bounds.origin.y + bounds.size.height + pad).min(height);
                    if x1 <= x0 || y1 <= y0 {
                        continue;
                    }
                    alive.push(host.clone());
                    let frame = (x0, y0, x1 - x0, y1 - y0);
                    let commands: Vec<_> = slice.iter().cloned().collect();
                    let stale = kept.get(host).is_none_or(|(was, box_, at)| {
                        *was != commands || *box_ != frame || *at != scale
                    });
                    if !stale {
                        // same picture — at most a new flip height
                        window.segment_place(host, frame, placed);
                        continue;
                    }
                    let box_physical = (
                        ((x1 - x0) * scale as f64).round().max(1.0) as usize,
                        ((y1 - y0) * scale as f64).round().max(1.0) as usize,
                    );
                    let local = slice.translated_slice((0, slice.len()), -x0, -y0);
                    let bitmap = bunny_ui::raster::rasterize_over(
                        &local,
                        box_physical.0,
                        box_physical.1,
                        scale,
                        bunny_ui::layout::Color { r: 0, g: 0, b: 0, a: 0 },
                        &*runtime.text(),
                        &*runtime.images(),
                        None,
                    );
                    window.segment_blit(
                        host,
                        host,
                        &bitmap.to_rgba_bytes(),
                        frame,
                        placed,
                        scale,
                        box_physical.0,
                        box_physical.1,
                    );
                    kept.insert(host.clone(), (commands, frame, scale));
                    rastered += 1;
                    raster_px += box_physical.0 * box_physical.1;
                }
                kept.retain(|key, _| alive.iter().any(|host| host == key));
                window.segment_sweep(&alive);
                traced.stage(
                    "S",
                    format_args!("n={} raster={rastered} px={raster_px}", alive.len()),
                );
            }
        }
    });
    // The semantic presenter follows EVERY pixel path, including a retained
    // GPU frame whose early return correctly painted nothing new.
    let present = Rc::new({
        let lifecycle = Rc::clone(&lifecycle);
        let paint = present;
        let accessibility = Rc::clone(&accessibility);
        let panels = Rc::clone(&panels);
        let dialogs = Rc::clone(&dialogs);
        move |runtime: &Runtime, display, via| {
            if lifecycle.is_hidden() {
                return;
            }
            paint(runtime, display, via);
            let panels = panels.borrow();
            let dialogs = dialogs.borrow();
            let surfaces: Vec<_> = runtime.overlays().iter().filter_map(|overlay| {
                panels.get(&overlay.path).or_else(|| dialogs.get(&overlay.path))
                    .map(|handle| (overlay.path.clone(), *handle, overlay.frame))
            }).collect();
            accessibility.update(runtime, window, &surfaces);
        }
    });
    // `BUNNY_FRAME_AUDIT=1`: a wake the engine says needs no frame draws
    // one anyway, and the two pictures are compared. A difference is a
    // frame the gate would have lost — `X what=missed-frame` on the tape
    // and a line on stderr. It is how the gate is proven on a real app.
    let frame_audit = std::env::var_os("BUNNY_FRAME_AUDIT").is_some();
    // the picture is the list AND the thumbs the scene left to layers
    type Picture = (bunny_ui::layout::DisplayList, Vec<bunny_ui::layout::Thumb>);
    let audit_last: Rc<RefCell<Option<Picture>>> = Rc::new(RefCell::new(None));
    let audit_expects_same = Rc::new(Cell::new(false));
    // the engine's stage timers ride the tape's clock: an `F` line for
    // each frame says where the time went BEFORE the present opened
    let frame_stats = trace::active() || std::env::var_os("BUNNY_FRAME_STATS").is_some();
    if frame_stats {
        bunny_ui::stats::set_clock(Some(trace::clock_ms));
    }
    // WHEN a frame is drawn. An event that can wait draws at once from rest
    // and folds into the display link's beat while the link runs — a wheel
    // burst is one present for each refresh, and nothing blocks inside
    // `scrollWheel:`. See `bunny_ui::pacing`.
    let pacer = Rc::new(FramePacer::new());
    let window_id = window.raw_window();
    // a live resize — the window's or a dialog's — has ONE presenter: its own
    // step. The pacer hears it on every ask and every beat.
    let resizing: Rc<dyn Fn() -> bool> = {
        let dialogs = Rc::clone(&dialogs);
        Rc::new(move || {
            window.in_live_resize()
                || dialogs.borrow().values().any(|dialog| dialog.is_visible() && dialog.in_live_resize())
        })
    };
    // the `K` line: what the engine retains, every 256 frames or ten
    // seconds, whichever comes first — a count that only grows across an
    // idle hour names a leak. (frames drawn, the clock of the last line)
    let kept_line: Rc<Cell<(u32, f64)>> = Rc::new(Cell::new((0, f64::NEG_INFINITY)));
    let unpaced = std::env::var("BUNNY_PACING").is_ok_and(|value| value == "off");
    let blit = {
        let lifecycle = Rc::clone(&lifecycle);
        let present = Rc::clone(&present);
        let dialogs = Rc::clone(&dialogs);
        let panels = Rc::clone(&panels);
        let kept_line = Rc::clone(&kept_line);
        let audit_last = Rc::clone(&audit_last);
        let audit_expects_same = Rc::clone(&audit_expects_same);
        let pacer = Rc::clone(&pacer);
        let resizing = Rc::clone(&resizing);
        move |runtime: &Runtime, root: &_, via: trace::Origin| {
            // Hidden windows retain tasks/state, but must not re-show child surfaces.
            if lifecycle.is_hidden() {
                return;
            }
            // the `B` line: the whole frame on the main thread, settle to
            // driver sync — what a frame costs the hand
            let begun = std::time::Instant::now();
            // whatever an earlier present left unclaimed is not this frame's
            let _ = metal::take_changed(window.view());

            // a sleeper due by now wakes before the settle polls
            runtime.advance_tasks_to_now();
            // the handles' commands are spent BEFORE the frame
            // renders: the state an expired eval writes lands in this
            // very layout, and a navigation the app just asked for is
            // already the engine's when the frame goes up
            for op in runtime.webview_commands() {
                use bunny_ui::host::WebviewOp;
                match op {
                    WebviewOp::Navigate { path, url } => {
                        if let Some(child) = ffi::host_child(&path) {
                            webview::navigate(child, &url);
                        }
                    }
                    WebviewOp::Back { path } => {
                        if let Some(child) = ffi::host_child(&path) {
                            webview::back(child);
                        }
                    }
                    WebviewOp::Forward { path } => {
                        if let Some(child) = ffi::host_child(&path) {
                            webview::forward(child);
                        }
                    }
                    // an eval with no page answers NOW, with a name —
                    // never silence that looks like a slow page
                    WebviewOp::Eval { path, token, js, raw } => match ffi::host_child(&path) {
                        Some(child) => webview::eval(child, token, &js, raw),
                        None => {
                            let _ = runtime.webview_eval_done(
                                token,
                                Err("the webview is not mounted".into()),
                            );
                        }
                    },
                    WebviewOp::Snapshot { path, token } => match ffi::host_child(&path) {
                        Some(child) => webview::snapshot(child, token),
                        None => {
                            let _ = runtime.webview_snapshot_done(
                                token,
                                Err("the webview is not mounted".into()),
                            );
                        }
                    },
                    // an edit on a document that left is spent on
                    // nothing, like the hand
                    WebviewOp::Edit { path, action } => {
                        if let Some(child) = ffi::host_child(&path) {
                            webview::edit(child, &action);
                        }
                    }
                    // a hand over a page that left is a hand over
                    // nothing: there is no answer to refuse in
                    WebviewOp::Input { path, event } => {
                        if let Some(child) = ffi::host_child(&path) {
                            webview::input(child, &event);
                        }
                    }
                }
            }
            let (width, height) = window.content_size();
            // a box that draws parts which TOUCH puts the shared edge
            // on a whole PIXEL — it needs the screen's scale
            runtime.set_device_scale(window.scale() as f64);
            // popovers position against the SCREEN, in layout
            // coordinates — overflow becomes plain geometry
            runtime.set_overlay_bounds(window.screen_bounds_in_layout().map(
                |(x, y, w, h)| bunny_ui::layout::Rect {
                    origin: bunny_ui::layout::Point { x, y },
                    size: Size { width: w, height: h },
                },
            ));
            // an open dialog's WINDOW is the truth of its frame: pull
            // it into the runtime before the pass, so this very layout
            // follows the user's drag, resize or zoom — the mirror
            // discipline `sync_ime` already keeps, in the other
            // direction
            for (path, dialog) in dialogs.borrow().iter() {
                if dialog.is_visible() {
                    let (x, y, w, h) = dialog.content_rect_in_layout(&window);
                    runtime.set_dialog_frame(
                        path,
                        bunny_ui::layout::Rect {
                            origin: bunny_ui::layout::Point { x, y },
                            size: Size { width: w, height: h },
                        },
                    );
                }
            }
            // a scrollbar's thumb rides a layer of its own on the GPU road:
            // a list that grew below the fold is then no frame to paint.
            // While the window changes size the thumbs come home, as the
            // live boxes do — a layer and the window frame land in
            // different beats, and a drag shows the difference
            runtime.set_thumb_layers(metal::active(window.view()) && !window.in_live_resize());
            if accessibility.requested() { runtime.set_accessibility_enabled(true); }
            let display = runtime.display_frame(root, Size { width, height });
            if frame_stats {
                let stats = bunny_ui::stats::take();
                let ms = |stage| stats.ms(stage);
                use bunny_ui::stats::Stage;
                trace::mark(
                    "F",
                    format_args!(
                        "settle={:.2} layout={:.2} pass={:.2} asm={:.2} measure={:.2} place={:.2} hover={:.2} passes={} layouts={} asm#={} hover#={} paints={} cmds={} mk={} mm={}",
                        ms(Stage::Settle),
                        ms(Stage::Layout),
                        ms(Stage::Pass),
                        ms(Stage::Assemble),
                        ms(Stage::Measure),
                        ms(Stage::Place),
                        ms(Stage::Hover),
                        stats.body_passes,
                        stats.layout_passes,
                        stats.assemblies,
                        stats.hover_relayouts,
                        stats.paints,
                        display.len(),
                        stats.measures_kept,
                        stats.measures_made,
                    ),
                );
            }
            if frame_stats {
                let (frames, last_ms) = kept_line.get();
                let now = trace::clock_ms();
                if frames % 256 == 0 || now - last_ms >= 10_000.0 {
                    let atlas = metal::retained_counts(window.view())
                        .map(|(atlas, presenters)| format!(" · atlas {atlas} · presenters {presenters}"))
                        .unwrap_or_default();
                    trace::mark(
                        "K",
                        format_args!(
                            "{}{atlas} · dialogs {} · panels {}",
                            runtime.retained_counts(),
                            dialogs.borrow().len(),
                            panels.borrow().len()
                        ),
                    );
                    kept_line.set((frames.wrapping_add(1), now));
                } else {
                    kept_line.set((frames.wrapping_add(1), last_ms));
                }
            }
            if frame_audit {
                let mut last = audit_last.borrow_mut();
                let thumbs = runtime.thumbs();
                if audit_expects_same.replace(false)
                    && last.as_ref().is_some_and(|(list, kept)| {
                        list.as_slice() != display.as_slice() || *kept != thumbs
                    })
                {
                    trace::mark("X", format_args!("what=missed-frame"));
                    eprintln!("bunny_ui: FRAME AUDIT — a wake that asked for no frame changed the picture");
                }
                *last = Some((display.clone(), thumbs));
            }
            // this frame carries every ask that waited for it
            let asked = pacer.drew();
            if asked.count > 1 && trace::active() {
                trace::mark(
                    "A",
                    format_args!("asks={} also={}", asked.count, trace::Origin::names(asked.all)),
                );
            }
            present(runtime, display, via);
            // a frame that changed the picture takes its refresh; the pacer
            // learns how long a frame takes from the decision to the glass
            let presented = Instant::now();
            pacer.spent(presented - begun);
            pacer.gpu(metal::gpu_time(window.view()));
            // a present that waited for a drawable found the line in front of
            // the display full: what comes next waits for it to drain, not
            // only the next beat
            if metal::take_congested(window.view()) && !unpaced {
                pacer.congested();
            }
            let changed = !metal::active(window.view()) || metal::take_changed(window.view());
            if changed {
                pacer.claim(presented);
                if asked.all & (1 << trace::Origin::Input.index()) != 0 {
                    pacer.led(presented);
                }
            }
            // Prepare only after the window has presented its frame.
            webview::prepare_pending_html();
        point_cursor(runtime, window_id, !resizing());
        ffi::sync_ime(runtime.ime_snapshot().map(|snapshot| {
            let rect = snapshot.caret_rect;
            (
                snapshot.text,
                ffi::NSRange {
                    location: snapshot.selected.0 as u64,
                    length: snapshot.selected.1 as u64,
                },
                snapshot.marked.map(|(location, length)| ffi::NSRange {
                    location: location as u64,
                    length: length as u64,
                }),
                window.layout_rect_to_screen(
                    rect.origin.x,
                    rect.origin.y,
                    rect.size.width,
                    rect.size.height,
                ),
            )
        }));
        ffi::sync_content_type(runtime.focus_autocomplete());
        // wake or park the frame driver — the event may have started
        // (or finished) an animation
        sync_frame_driver(runtime, &pacer, window_id);
        if trace::active() {
            trace::mark(
                "B",
                format_args!(
                    "dur={:.2} via={} new={}",
                    begun.elapsed().as_secs_f64() * 1000.0,
                    trace::Origin::names(1 << via.index()),
                    u8::from(changed)
                ),
            );
        }
        }
    };
    // The door for an event that CAN wait for the display's next beat. From
    // rest it draws at once; while a beat runs it leaves its name and the
    // beat draws one frame for all of them; mid-resize it draws nothing, and
    // the resize step shows what it changed.
    // `BUNNY_PACING=off` draws for every event, as the shell did before it
    // had a pacer, and `BUNNY_PACING=beat` folds every warm event into the
    // next beat, as it did before it knew the refresh grid: the controls of
    // an A/B on the tape. The resize law still holds — it is the same door.
    let beat_paced = std::env::var("BUNNY_PACING").is_ok_and(|value| value == "beat");
    // When the hand last spoke: a worker's frame within a moment of it is an
    // answer someone waits for, and draws as soon as its refresh is open; a
    // stream of them with nobody at the controls (an animation) keeps the
    // beat's cadence.
    let handled: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
    let soon = {
        let blit = blit.clone();
        let pacer = Rc::clone(&pacer);
        let resizing = Rc::clone(&resizing);
        let handled = Rc::clone(&handled);
        move |runtime: &Runtime, root: &_, via: trace::Origin| {
            if unpaced && !resizing() {
                blit(runtime, root, via);
                return;
            }
            // a worker's frame with nobody at the controls, or one that only
            // follows a hand still drawing, waits for the beat
            let now = Instant::now();
            if via.index() == trace::Origin::Wake.index() && pacer.answers(resizing(), now) {
                blit(runtime, root, via);
                return;
            }
            let follows = via.index() == trace::Origin::Wake.index()
                && (handled.get().is_none_or(|at| now - at >= ANSWERED_WITHIN)
                    || pacer.hand_drawing(now));
            let asked = if beat_paced || follows {
                pacer.ask(via.index(), Urgency::Soon, resizing())
            } else {
                pacer.ask_at(via.index(), Urgency::Soon, resizing(), now)
            };
            if asked == Verdict::Draw {
                blit(runtime, root, via);
            } else {
                sync_frame_driver(runtime, &pacer, window_id);
            }
        }
    };

    // the drag gate: a press on a `.window_drag_region()` (with no
    // interactive target above it) moves the window — the scene's own
    // title bar on a chrome-less window
    let drag_gate: Box<dyn Fn(f64, f64) -> bool> = Box::new({
        let runtime = Rc::clone(&runtime);
        move |x, y| runtime.window_drag_at(x, y)
    });

    // the gate: keymap BEFORE the input system — bare chars pass straight
    // through to whoever holds the keyboard AND is taking text (typing is
    // never stolen; a modal box in command mode declines and the stroke
    // walks on); a binding with no handler mounted does not consume (the
    // palette-less screen types fine)
    let key_gate: Box<dyn FnMut(&ffi::KeyStroke) -> bool> = Box::new({
        let runtime = Rc::clone(&runtime);
        let root = Rc::clone(&root);
        let blit = blit.clone();
        move |stroke: &ffi::KeyStroke| {
            let Some(pattern) = key_pattern(stroke) else {
                return false;
            };
            // the shared gate: typing first, then whoever holds the
            // keyboard, a field of many lines, and the keymap — a copy's
            // text reaches the pasteboard through the installed clipboard
            if runtime.offer_board_key(Stroke::new(pattern, stroke.typed)) {
                blit(&runtime, &*root, trace::Origin::Input);
                true
            } else {
                false
            }
        }
    });

    // the input system's questions BEYOND the mirror: index under the
    // mouse (dictionary lookup) and rect at a composition index — both
    // answered live by the runtime
    let ime_index: Box<dyn Fn(f64, f64) -> Option<u64>> = Box::new({
        let runtime = Rc::clone(&runtime);
        move |x, y| runtime.ime_index_at(x, y).map(|index| index as u64)
    });
    let ime_rect: Box<dyn Fn(u64) -> Option<ffi::CGRect>> = {
        Box::new({
            let runtime = Rc::clone(&runtime);
            move |utf16| {
                runtime.ime_rect_for(utf16 as usize).map(|rect| {
                    window.layout_rect_to_screen(
                        rect.origin.x,
                        rect.origin.y,
                        rect.size.width,
                        rect.size.height,
                    )
                })
            }
        })
    };

    // the menu bar's question — does this window answer the item now? —
    // asked synchronously while AppKit draws the item
    let menu_answers: Box<dyn Fn(bunny_ui::menu::Pick) -> bool> = Box::new({
        let runtime = Rc::clone(&runtime);
        move |pick| runtime.menu_answers(pick)
    });

    // what the pages report — navigations, the bus, eval answers —
    // lands here from WebKit's own runloop callbacks, and re-renders
    // exactly when a retained writer ran
    let on_web: Box<dyn Fn(webview::WebviewEvent)> = Box::new({
        let runtime = Rc::clone(&runtime);
        let root = Rc::clone(&root);
        // a page reports in floods (a console, a request log): its frames
        // can wait for the beat, and a flood folds into it
        let blit = soon.clone();
        move |event| {
            let root = &*root;
            match event {
                webview::WebviewEvent::Navigated { path, url } => {
                    if runtime.webview_navigated(&path, &url) {
                        blit(&runtime, root, trace::Origin::Web);
                    }
                }
                // the finish is the desk's beat (`pictures`): the app
                // hears the commit, and the page's own events after it
                webview::WebviewEvent::Loaded { .. } => {}
                webview::WebviewEvent::Linked { path, url } => {
                    if runtime.webview_linked(&path, &url) {
                        blit(&runtime, root, trace::Origin::Web);
                    }
                }
                webview::WebviewEvent::Changed { path, html } => {
                    if runtime.webview_changed(&path, &html) {
                        blit(&runtime, root, trace::Origin::Web);
                    }
                }
                webview::WebviewEvent::Pasted { path, html, text } => {
                    if runtime.webview_pasted(&path, &html, &text) {
                        blit(&runtime, root, trace::Origin::Web);
                    }
                }
                webview::WebviewEvent::NavigationFailed { path, url, why } => {
                    if runtime.webview_navigate_failed(&path, &url, &why) {
                        blit(&runtime, root, trace::Origin::Web);
                    }
                }
                webview::WebviewEvent::Posted { path, body } => {
                    if runtime.webview_posted(&path, &body) {
                        blit(&runtime, root, trace::Origin::Web);
                    }
                }
                webview::WebviewEvent::Console { path, line } => {
                    if runtime.webview_console(&path, &line) {
                        blit(&runtime, root, trace::Origin::Web);
                    }
                }
                webview::WebviewEvent::Requested { path, line } => {
                    if runtime.webview_requested(&path, &line) {
                        blit(&runtime, root, trace::Origin::Web);
                    }
                }
                webview::WebviewEvent::EvalDone { token, result } => {
                    if runtime.webview_eval_done(token, result) {
                        blit(&runtime, root, trace::Origin::Web);
                    }
                }
                webview::WebviewEvent::SnapshotDone { token, result } => {
                    let result = result.map(|(width, height, rgba)| {
                        bunny_ui::host::WebviewSnapshot { width, height, rgba }
                    });
                    if runtime.webview_snapshot_done(token, result) {
                        blit(&runtime, root, trace::Origin::Web);
                    }
                }
            }
        }
    });

    let handler_runtime = Rc::clone(&runtime);
    let handler_root = Rc::clone(&root);
    let handler_present = Rc::clone(&present);
    let handler_dialogs = Rc::clone(&dialogs);
    let handler_pacer = Rc::clone(&pacer);
    let handler_resizing = Rc::clone(&resizing);
    let handler_handled = Rc::clone(&handled);
    let soon = soon.clone();
    let file_drag = Box::new({
        let runtime = Rc::clone(&runtime);
        let root = Rc::clone(&root);
        let blit = blit.clone();
        move |x, y, paths, phase| {
            let files = bunny_ui::runtime::ExternalPaths(paths);
            let accepted = match phase {
                ffi::FileDrag::Preview => runtime.external_drag(x, y, &files),
                ffi::FileDrag::Drop => runtime.external_drop(x, y, files),
                ffi::FileDrag::Exit => {
                    runtime.external_drag_exited();
                    false
                }
            };
            blit(&runtime, &*root, trace::Origin::Input);
            accepted
        }
    });
    let frame_clock = Instant::now();
    let mut last_display_beat = None;
    let handler_lifecycle = Rc::clone(&lifecycle);
    let handler: Box<dyn FnMut(AppEvent)> = Box::new(move |event| {
        let runtime = &handler_runtime;
        let root = &*handler_root;
        // mid-drag of a DIALOG the resize steps are the only presenter,
        // the same law the main window's drag already enforces below
        let dialog_resizing = || {
            handler_dialogs
                .borrow()
                .values()
                .any(|dialog| dialog.is_visible() && dialog.in_live_resize())
        };
        if matches!(
            event,
            AppEvent::Key { .. }
                | AppEvent::Physical(_)
                | AppEvent::ImeInsert { .. }
                | AppEvent::ImeMark { .. }
                | AppEvent::ImeUnmark
                | AppEvent::Wheel { .. }
                | AppEvent::MouseDown { .. }
                | AppEvent::RightMouseDown { .. }
                | AppEvent::MiddleMouseDown { .. }
                | AppEvent::MouseUp { .. }
                | AppEvent::ButtonUp { .. }
                | AppEvent::MouseMoved { .. }
                | AppEvent::Magnify { .. }
                | AppEvent::Rotate { .. }
        ) {
            handler_handled.set(Some(Instant::now()));
        }
        // the `I` line: an input's arrival, for a tape that measures the
        // road from the hand to the glass (the `E` that follows closes it)
        if trace::active() {
            let kind = match &event {
                AppEvent::Key { .. }
                | AppEvent::ImeInsert { .. }
                | AppEvent::ImeMark { .. }
                | AppEvent::ImeUnmark => Some("key"),
                AppEvent::Wheel { .. } => Some("wheel"),
                AppEvent::MouseDown { .. }
                | AppEvent::RightMouseDown { .. }
                | AppEvent::MiddleMouseDown { .. } => Some("press"),
                AppEvent::MouseUp { .. } | AppEvent::ButtonUp { .. } => Some("release"),
                AppEvent::MouseMoved { .. } => Some("move"),
                AppEvent::Magnify { .. } | AppEvent::Rotate { .. } => Some("magnify"),
                _ => None,
            };
            if let Some(kind) = kind {
                trace::mark("I", format_args!("kind={kind}"));
            }
        }
        match event {
        AppEvent::AccessibilityEnable => {
            runtime.set_accessibility_enabled(true);
            blit(runtime, root, trace::Origin::Input);
        }
        AppEvent::AccessibilityAction { id, action } => {
            if runtime.accessibility_action(id, action).is_ok() {
                blit(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::GeometryChanged(_) | AppEvent::DialogGeometryChanged(_) | AppEvent::Fullscreen(_) => return,
        AppEvent::Redraw => blit(runtime, root, trace::Origin::Redraw),
        // the Redraw that follows presents it
        AppEvent::WindowState { maximized } => {
            let _ = runtime.set_window_state(bunny_ui::prelude::WindowState { maximized });
        }
        AppEvent::Menu(pick) => {
            // an item does what its keys do: the command's dispatch, the
            // edit's road, and the clipboard is the runtime's business
            if runtime.menu_pick(pick) {
                blit(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::WindowClosed => {
            runtime.retire_dialog_geometry();
            // Nothing to take down by hand: the popover panels and the
            // dialogs are CHILDREN of this window and AppKit closes
            // them with it, and the slot the app drops right after this
            // carries the runtime — and with it the retained tree, the
            // scene's world and every task hanging off it.
            // The platform already forgot this window's clock requests.
            // Do not put them back through the ordinary event tail.
            return;
        }
        AppEvent::DialogClose { window: which } => {
            // the red button: the window did NOT close (the delegate
            // answered NO) — the overlay's dismissal flips the app's
            // binding, and the frame this blit draws takes the window
            // down through the ordinary sweep
            let path = handler_dialogs.borrow().iter().find_map(|(path, dialog)| {
                (dialog.raw_window() == which).then(|| path.clone())
            });
            if let Some(path) = path
                && runtime.dismiss_overlay(&path)
            {
                blit(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::Wake | AppEvent::Tasks => {
            // a sleeper whose deadline passed wakes first: the alarm
            // rang for it, or a worker's knock came by
            runtime.advance_tasks_to_now();
            // Mid-drag there is exactly ONE presenter — the law the
            // tick path already obeys below. A worker's wake used to
            // present a whole scene between two steps of the resize:
            // measured on a workbench as 113 same-size presents
            // inside one 2.9 s gesture, every one via wake — a caret
            // clock and its kin racing the drag. The WORK is not held
            // back: the tasks are polled and their state lands; the
            // next step of the resize (or the end-of-gesture Redraw)
            // presents what they moved. Only the present yields.
            if window.in_live_resize() || dialog_resizing() {
                runtime.poll_tasks();
            } else {
                // The work always lands: the tasks are polled. The FRAME is
                // for a turn that changed something. Most wakes change
                // nothing — a poll that found no news, a sleeper that went
                // back to sleep — and a window with a few of those mounted
                // drew whole frames of what was already on screen, dozens
                // of times a second, at rest: measured on a product window
                // as 97 % of the main thread, and no present at all.
                let ran = runtime.poll_tasks();
                let need = runtime.frame_need();
                if trace::active() {
                    trace::mark(
                        "W",
                        format_args!(
                            "ran={} need={} why={}",
                            u8::from(ran),
                            u8::from(need.any()),
                            why(need)
                        ),
                    );
                }
                if need.any() && !need.only_paints() {
                    // a stream of results — an agent's tokens, a log — folds
                    // into the beat like a wheel does
                    soon(runtime, root, trace::Origin::Wake);
                } else if need.paints {
                    // only what some box paints was reached: an overlay
                    // repaints on its own layer and the window behind it
                    // never redraws; a plain box that read it takes the
                    // frame's road
                    let (blits, plain) = runtime.repaint_dirty_paints(window.scale());
                    if plain || !metal::active(window.view()) || window.in_live_resize() {
                        soon(runtime, root, trace::Origin::Wake);
                    } else {
                        present_live_blits(&window, runtime, blits);
                        sync_frame_driver(runtime, &handler_pacer, window_id);
                    }
                } else if frame_audit {
                    audit_expects_same.set(true);
                    blit(runtime, root, trace::Origin::Wake);
                } else {
                    // a quiet turn is the idle a pixel shell has: what fell
                    // since the last frame — entries, trees, click keys,
                    // retired bindings — is freed now, not after sixty-four
                    // more passes that a scene at rest never makes
                    if runtime.garbage_pending() {
                        runtime.collect_garbage();
                    }
                    // no frame — but a task may have gone to sleep with a
                    // new deadline, and the driver's pace follows it
                    sync_frame_driver(runtime, &handler_pacer, window_id);
                }
            }
        }
        AppEvent::AppearanceChanged(_) => {
            if runtime.needs_frame() {
                blit(runtime, root, trace::Origin::Redraw);
            }
        }
        AppEvent::Locale => {
            // the system's languages moved: the scene reads them again —
            // unless the app pinned its own, or the list came back the
            // same, and then nothing is rebuilt and nothing is drawn
            if runtime.set_system_locale(bunny_ui_apple::ffi::preferred_locale()) {
                blit(runtime, root, trace::Origin::Redraw);
            }
        }
        AppEvent::MemoryPressure => {
            // the caches are a convenience: the decoded images go (the
            // next frame decodes what it still shows), and so does what
            // fell since the last frame and waited for an idle
            runtime.images().drop_caches();
            if runtime.garbage_pending() {
                runtime.collect_garbage();
            }
        }
        AppEvent::ResignKey => {
            // the user switched away: popovers close like the
            // platform's own (their panels never take key, so this
            // only ever fires on the parent) — and the decorations
            // freeze: they animate for eyes that are on them
            runtime.set_loops_paused(true);
            // and the hand is no longer this window's: the point it was
            // last seen at lies under the window in front, and so does the
            // hover it lit
            let left = runtime.pointer_exited();
            if !handler_lifecycle.is_hidden() && (runtime.dismiss_all_overlays() || left) {
                blit(runtime, root, trace::Origin::Input);
            } else {
                sync_frame_driver(runtime, &handler_pacer, window_id);
            }
        }
        AppEvent::BecomeKey => {
            // the front returns: a frozen loop resumes mid-phase
            runtime.set_loops_paused(false);
            sync_frame_driver(runtime, &handler_pacer, window_id);
        }
        AppEvent::Physical(key) => {
            // the box holding the keyboard reads the key of the board; the
            // stroke and the text that follow are what change the scene
            if runtime.physical_key(key) {
                soon(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::Modifiers(held) => {
            // a release confirms, closes, opens — whatever the sink did,
            // the frame that shows it is not one to wait for; a modifier
            // let go alone may have been a stroke the keymap took
            if runtime.modifiers_changed(held).present {
                blit(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::MouseMoved { x, y, modifiers } => {
            // a move — and every drag is a stream of them — can wait for the
            // beat; a press and a release cannot, and stay where they were
            if runtime.pointer_moved(x, y, modifiers) {
                soon(runtime, root, trace::Origin::Input);
            }
            // the cursor cannot wait for the beat, nor for a picture: the
            // answer is the last layout's, which is what is on screen
            point_cursor(runtime, window_id, true);
        }
        AppEvent::RightMouseDown { x, y, modifiers } => {
            // the box under the pointer hears it first; what it ignores
            // opens (or closes) the context menu — the panel presents
            // like any overlay, outside the window too
            if runtime.button_pressed(x, y, bunny_ui::custom::PointerButton::Secondary, modifiers) {
                blit(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::MiddleMouseDown { x, y, modifiers } => {
            if runtime.button_pressed(x, y, bunny_ui::custom::PointerButton::Middle, modifiers) {
                blit(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::Back => {
            // a menu, the overlay on top or the page on top goes; with
            // nothing to go back from, the press does nothing
            if runtime.navigate_back() {
                blit(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::ButtonUp { x, y, button } => {
            // the end of a drag a box held with that button
            if runtime.button_released(x, y, button) {
                blit(runtime, root, trace::Origin::Input);
            }
            point_cursor(runtime, window_id, true);
        }
        AppEvent::MouseDown { x, y, clicks, modifiers } => {
            if runtime.pointer_clicked(x, y, clicks, modifiers) {
                blit(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::MouseUp { x, y } => {
            // fires on up-inside; the pressed visual always clears
            let _ = runtime.pointer_released(x, y);
            blit(runtime, root, trace::Origin::Input);
        }
        AppEvent::MouseExited => {
            if runtime.pointer_exited() {
                soon(runtime, root, trace::Origin::Input);
            }
            point_cursor(runtime, window_id, true);
        }
        AppEvent::Wheel { x, y, dx, dy, modifiers, phase } => {
            // offset is engine state: repaint without render (zero bodies).
            // The wheel speaks faster than the display shows — ninety to a
            // hundred and twenty events a second, then momentum. The offsets
            // accumulate in the runtime, so a frame on the next beat shows
            // every one of them; a frame for each blocked inside this
            // handler while the present waited for the display.
            if runtime.wheel_with(x, y, dx, dy, modifiers, phase) {
                soon(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::Magnify { x, y, scale } => {
            // the box under the pointer zooms; nothing else does
            if runtime.magnify(x, y, scale) {
                soon(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::Rotate { x, y, radians } => {
            // the box under the pointer turns; nothing else does
            if runtime.rotate(x, y, radians) {
                soon(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::Key { code, shift, command, chars } => {
            // printable keys become Insert; PUA F700–F8FF are AppKit
            // function keys — never text
            let printable = |c: char| !c.is_control() && !('\u{F700}'..='\u{F8FF}').contains(&c);
            let edit = match code {
                51 => Some(EditCommand::Backspace),
                117 => Some(EditCommand::Delete),
                123 => Some(EditCommand::Left(shift)),
                124 => Some(EditCommand::Right(shift)),
                115 => Some(EditCommand::Home(shift)),
                119 => Some(EditCommand::End(shift)),
                53 => {
                    // esc releases focus
                    if runtime.blur() {
                        blit(runtime, root, trace::Origin::Input);
                    }
                    None
                }
                0 if command => Some(EditCommand::SelectAll),
                8 if command => {
                    // cmd+C — the field's output goes to the system
                    if let Some(text) = runtime.key(EditCommand::Copy).output {
                        ffi::clipboard_write(&text);
                    }
                    None
                }
                7 if command => {
                    // cmd+X
                    let cut = runtime.key(EditCommand::Cut);
                    if let Some(text) = &cut.output {
                        ffi::clipboard_write(text);
                    }
                    if cut.output.is_some() {
                        blit(runtime, root, trace::Origin::Input);
                    }
                    None
                }
                9 if command => {
                    // cmd+V — a picture first, for the input that takes
                    // one, and the text after, as a paste always went
                    if runtime.paste() {
                        blit(runtime, root, trace::Origin::Input);
                    }
                    None
                }
                _ if !command && !chars.is_empty() && chars.chars().all(printable) => {
                    Some(EditCommand::Insert(chars))
                }
                _ => None,
            };
            if let Some(edit) = edit
                && runtime.key(edit).applied
            {
                blit(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::Blink => {
            // an idle caret blinks; without focus the tick is silence —
            // and the same slow clock ages the tooltip's wait and then
            // shows it: the delay is this tick seen twice
            let blinked = runtime.blink();
            let explained = runtime.tooltip_tick();
            // the same slow beat ages a sequence in the air: two ticks
            // and `cmd-k` lets the keyboard go
            let chorded = runtime.chord_tick();
            // and the wheel's latch: two ticks with no wheel end
            // the scroll gesture, and an overlay thumb goes with it
            let unlatched = runtime.wheel_tick();
            // …but never mid-drag: the resize steps are the only presenter
            // there. A caret blinking in a focused URL bar presented whole
            // frames between two steps and the two geometries composited
            // as a ghost of the entire chrome (the page, being the
            // engine's own surface, stayed clean — which is what named
            // this path). The clock still aged; the caret shows its next
            // phase on the step that lands — and the RESIZE path itself
            // must never be gated: holding it back leaves the compositor
            // stretching a stale drawable through the whole drag.
            //
            // The waiting door holds that law now: mid-drag it draws
            // nothing, and at rest the caret's frame is drawn at once.
            // a caret on an overlay layer blinks on its layer alone
            let layered = blinked
                && !explained
                && !chorded
                && !unlatched
                && metal::active(window.view())
                && !window.in_live_resize()
                && !dialog_resizing();
            let overlay = if layered { runtime.blink_overlay(window.scale()) } else { None };
            match overlay {
                Some(blits) => present_live_blits(&window, runtime, blits),
                None if blinked || explained || chorded || unlatched => {
                    soon(runtime, root, trace::Origin::Blink);
                }
                None => {}
            }
            // The net under the beat. The display link belongs to ONE view,
            // and the system stops it while that view is hidden; asks that
            // wait for a beat that does not come would wait for ever. This
            // timer stays armed while a frame waits. A recent display beat
            // owns the pending input; only a link silent for 100 ms needs
            // rescuing. The next half-second tick then draws the frame.
            if handler_pacer.pending().count > 0
                && !handler_resizing()
                && frame_recovery_due(last_display_beat, frame_clock.elapsed())
            {
                blit(runtime, root, trace::Origin::Blink);
            } else if handler_pacer.is_beating()
                && !handler_resizing()
                && beat_lost(last_display_beat, frame_clock.elapsed())
            {
                if metal::rest_unseen(window.view()) {
                    // decoded again by the next frame that shows them
                    runtime.images().drop_caches();
                }
            }
            // the slow clock is also the sweep's: a scene left alone frees
            // what fell within half a second
            if runtime.garbage_pending() {
                runtime.collect_garbage();
            }
        }
        AppEvent::Frame { dt } => {
            last_display_beat = Some(frame_clock.elapsed());
            // the tick path: springs advance, then layout only — zero
            // bodies on a stable tree; settle and effects belong to the
            // real-event path. A tick that moved ONLY loop clocks does
            // even less: the live boxes repaint on their own layers and
            // the scene is not touched at all.
            let moved = runtime.tick(dt);
            // Mid-drag there is exactly ONE presenter: the resize step
            // itself, arriving at display cadence. A tick present lands
            // with its own latency BETWEEN two steps, so the window
            // shows sizes out of order and the whole drag trembles — an
            // app with a blinking caret or a hover under the held
            // pointer trembles, and an example with no clocks stays
            // fluid, which is exactly the pair that found this. The
            // clocks still advanced; the next step carries what they
            // moved, and a hand held still mid-drag parks the scene
            // until it moves — the same stillness every step ends in.
            //
            // The beat is also where the events that could wait are drawn:
            // ONE settled frame for every wheel, move and wake since the
            // last beat. It carries the tick too, so the springs lose
            // nothing.
            // a present that waited for the display found the line of
            // frames in front of it full: this beat is held, and it drains
            if metal::take_congested(window.view()) && !unpaced {
                handler_pacer.congested();
            }
            if let Some(display) = bunny_ui::vsync::last() {
                handler_pacer.refresh(display.target, display.interval);
            }
            // a refresh's listeners ran just before this beat (`vsync::deliver`), and
            // the work they woke lands before the beat decides: a video picture due
            // at this refresh reaches this refresh's frame, not the next one
            if !handler_resizing() {
                runtime.advance_tasks_to_now();
                if runtime.poll_tasks() {
                    let need = runtime.frame_need();
                    if need.any() {
                        let _ = handler_pacer.ask(trace::Origin::Wake.index(), Urgency::Soon, false);
                    }
                }
            }
            let beat = if beat_paced {
                handler_pacer.beat(handler_resizing())
            } else {
                // a worker's frame after a wheel turn follows the hand
                let followers = handler_pacer.pending().all & !(1 << trace::Origin::Wake.index()) == 0;
                handler_pacer.beat_at(handler_resizing(), Instant::now(), followers)
            };
            if beat == Beat::Hold {
            } else if beat == Beat::Draw {
                blit(runtime, root, trace::Origin::Frame);
            } else if moved.scene {
                let (width, height) = window.content_size();
                runtime.set_thumb_layers(metal::active(window.view()) && !window.in_live_resize());
                let _ = metal::take_changed(window.view());
                let display = runtime.animation_frame(root, Size { width, height });
                handler_present(runtime, display, trace::Origin::Frame);
                if metal::take_changed(window.view()) {
                    handler_pacer.claim(Instant::now());
                }
                // a spring or a fling moved content under a still hand
                point_cursor(runtime, window_id, !handler_resizing());
            } else if moved.islands {
                // mid-resize the boxes are in the drawable, not on
                // layers — a step repaints the scene like any other
                if metal::active(window.view()) && !window.in_live_resize() {
                    let scale = window.scale();
                    // the flip is into the world the boxes were PLACED
                    // in, not the one the view measures — mid-resize
                    // the view is already the new size while the last
                    // layout is still the old one
                    let (_, measured) = window.content_size();
                    let height = runtime
                        .last_viewport()
                        .map_or(measured, |viewport| viewport.height);
                    for blit in runtime.live_islands(scale) {
                        window.live_layer_blit(
                            &blit.path,
                            blit.frame.origin.x,
                            blit.frame.origin.y,
                            blit.frame.size.width,
                            blit.frame.size.height,
                            height,
                            scale,
                            blit.width,
                            blit.height,
                            &blit.premultiplied,
                        );
                    }
                } else {
                    // the CPU path has no layers (the damage diff
                    // already confines the repaint to the box), and
                    // neither does a window mid-resize — there the box
                    // rides the drawable, so a step is a scene frame
                    let (width, height) = window.content_size();
                    let display = runtime.animation_frame(root, Size { width, height });
                    handler_present(runtime, display, trace::Origin::Frame);
                    point_cursor(runtime, window_id, !handler_resizing());
                }
            }
            sync_frame_driver(runtime, &handler_pacer, window_id);
        }
        AppEvent::ImeInsert { text } => {
            // the IME commit (or plain typing through the input system)
            if runtime.key(EditCommand::Insert(text)).applied {
                blit(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::ImeMark { text, location, length } => {
            let command = EditCommand::SetMarked {
                text,
                caret_utf16: (location as usize, length as usize),
            };
            if runtime.key(command).applied {
                blit(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::ImeUnmark => {
            if runtime.key(EditCommand::Unmark).applied {
                blit(runtime, root, trace::Origin::Input);
            }
        }
        AppEvent::Command { selector } => {
            let edit = match selector.as_str() {
                "deleteBackward:" => Some(EditCommand::Backspace),
                "deleteForward:" => Some(EditCommand::Delete),
                "moveLeft:" => Some(EditCommand::Left(false)),
                "moveRight:" => Some(EditCommand::Right(false)),
                "moveLeftAndModifySelection:" => Some(EditCommand::Left(true)),
                "moveRightAndModifySelection:" => Some(EditCommand::Right(true)),
                "moveWordLeft:" | "moveWordBackward:" => Some(EditCommand::WordLeft(false)),
                "moveWordRight:" | "moveWordForward:" => Some(EditCommand::WordRight(false)),
                "moveWordLeftAndModifySelection:" | "moveWordBackwardAndModifySelection:" => Some(EditCommand::WordLeft(true)),
                "moveWordRightAndModifySelection:" | "moveWordForwardAndModifySelection:" => Some(EditCommand::WordRight(true)),
                "moveToBeginningOfLine:" | "moveToLeftEndOfLine:" => Some(EditCommand::LineStart(false)),
                "moveUp:" => Some(EditCommand::Up(false)),
                "moveDown:" => Some(EditCommand::Down(false)),
                "moveToBeginningOfDocument:" => Some(EditCommand::Home(false)),
                "moveToEndOfDocument:" => Some(EditCommand::End(false)),
                "moveToBeginningOfDocumentAndModifySelection:" => Some(EditCommand::Home(true)),
                "moveToEndOfDocumentAndModifySelection:" => Some(EditCommand::End(true)),
                "moveToBeginningOfLineAndModifySelection:"
                | "moveToLeftEndOfLineAndModifySelection:" => Some(EditCommand::LineStart(true)),
                "moveToEndOfLine:" | "moveToRightEndOfLine:" => {
                    Some(EditCommand::LineEnd(false))
                }
                "moveToEndOfLineAndModifySelection:"
                | "moveToRightEndOfLineAndModifySelection:" => Some(EditCommand::LineEnd(true)),
                "selectAll:" => Some(EditCommand::SelectAll),
                "cancelOperation:" => {
                    // esc releases focus
                    if runtime.blur() {
                        blit(runtime, root, trace::Origin::Input);
                    }
                    None
                }
                // insertNewline:/insertTab: — submit/focus switch are the
                // field's next phase of typed events
                _ => None,
            };
            if let Some(edit) = edit
                && runtime.key(edit).applied
            {
                blit(runtime, root, trace::Origin::Input);
            }
        }
        }
        // EVERY event, not only the ones that repainted. An event can arm a
        // TIMER without changing a pixel — a hover that starts a settle, a
        // debounce waiting for typing to stop — and the pace those timers need
        // is exactly what `sync_frame_driver` reads. Syncing only inside
        // `blit` left the driver parked with a sleeper on the queue: the clock
        // is the frame tick, so the sleeper never woke, and the card it was
        // waiting for arrived on whatever unrelated click came next.
        sync_frame_driver(runtime, &handler_pacer, window_id);
    });

    Rc::new(Slot {
        background,
        memory: RefCell::new(None),
        presentation: RefCell::new(None),
        presentation_view: window.view() as usize,
        lifecycle,
        confirmation,
        window: window.raw_window(),
        runtime,
        handler: RefCell::new(handler),
        key_gate: RefCell::new(key_gate),
        drag_gate,
        file_drag,
        ime_index,
        ime_rect,
        on_web,
        menu_answers,
    })
}

// =============================================================================
// BUNNY_PRESENT_TRACE — the tape a trembling present is diagnosed from
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scene_toolbar_keeps_the_scenes_lights_and_the_systems_window_frame() {
        let lights = Lights::at(16.0, 18.0).sized(12.0);
        let chrome = Chrome::SceneToolbar(lights);
        assert!(chrome.scene());
        assert_eq!(chrome.lights(), Chrome::SceneAt(lights).lights());
        assert_eq!(WindowSpec::titled("Default").chrome, Chrome::Native);
    }

    #[test]
    fn a_question_outside_any_event_is_asked_of_the_key_window() {
        assert_eq!(addressee(0, || 7), 7);
        assert_eq!(addressee(3, || 7), 3, "an event's own window answers it");
    }

    #[test]
    fn recovery_does_not_split_regular_display_beats() {
        // Pending wheel input is normal between beats. Sweep every phase
        // of the recovery timer at 30, 60 and 120 Hz over twelve seconds.
        for hz in [30, 60, 120] {
            let interval = 1_000_000 / hz;
            for phase in (0..interval).step_by(1_000) {
                for tick in 1..=24 {
                    let now = tick * 500_000 + phase;
                    let last = now / interval * interval;
                    assert!(!frame_recovery_due(
                        Some(Duration::from_micros(last)),
                        Duration::from_micros(now),
                    ));
                }
            }
        }
    }

    #[test]
    fn recovery_rescues_a_missing_link_and_yields_when_it_resumes() {
        assert!(frame_recovery_due(None, Duration::from_millis(500)));
        assert!(!beat_lost(None, Duration::from_millis(1_500)));
        assert!(beat_lost(None, Duration::from_secs(2)));
        assert!(!beat_lost(Some(Duration::from_secs(5)), Duration::from_secs(6)));
        let last = Some(Duration::from_millis(500));
        assert!(!frame_recovery_due(last, Duration::from_millis(599)));
        assert!(frame_recovery_due(last, Duration::from_millis(600)));
        assert!(frame_recovery_due(last, Duration::from_millis(1_000)));
        assert!(!frame_recovery_due(
            Some(Duration::from_millis(1_010)),
            Duration::from_millis(1_015),
        ));
    }

    fn stroke(code: u16, bare: &str, shift: bool) -> ffi::KeyStroke {
        ffi::KeyStroke {
            code,
            shift,
            control: false,
            option: false,
            command: false,
            chars: bare.to_string(),
            typed: None,
            chars_bare: bare.to_string(),
        }
    }

    #[test]
    fn the_function_row_is_named_by_number() {
        // the codes follow the physical row, not the caps: F1 is 122,
        // F2 is 120, F3 is 99
        assert_eq!(key_pattern(&stroke(122, "\u{F704}", false)).unwrap().key, Key::F(1));
        assert_eq!(key_pattern(&stroke(120, "\u{F705}", false)).unwrap().key, Key::F(2));
        assert_eq!(key_pattern(&stroke(99, "\u{F706}", false)).unwrap().key, Key::F(3));
        let pattern = key_pattern(&stroke(111, "\u{F70F}", true)).unwrap();
        assert_eq!(pattern.key, Key::F(12));
        assert!(pattern.shift);
        // no virtual-key code past F20: the character names the rest
        let unknown = u16::MAX;
        assert_eq!(key_pattern(&stroke(unknown, "\u{F71B}", false)).unwrap().key, Key::F(24));
        // and the rest of AppKit's private block is still never a key
        assert!(key_pattern(&stroke(unknown, "\u{F727}", false)).is_none());
    }

    #[test]
    fn a_window_has_no_floor_until_its_spec_names_one() {
        let spec = WindowSpec::titled("Trinity").size(1280.0, 800.0);
        assert_eq!(spec.min(), None);
        assert_eq!(spec.opening_size(), Size { width: 1280.0, height: 800.0 });
    }

    #[test]
    fn a_floor_is_kept_and_the_window_opens_over_it() {
        let spec = WindowSpec::titled("Trinity").size(1280.0, 800.0).min_size(720.0, 480.0);
        assert_eq!(spec.min(), Some(Size { width: 720.0, height: 480.0 }));
        // a size over the floor opens as asked
        assert_eq!(spec.opening_size(), Size { width: 1280.0, height: 800.0 });
        // a size under it is raised on each axis that asked for less
        let narrow = WindowSpec::titled("Trinity").size(600.0, 900.0).min_size(720.0, 480.0);
        assert_eq!(narrow.opening_size(), Size { width: 720.0, height: 900.0 });
    }

    #[test]
    fn a_window_is_opaque_until_its_spec_names_a_background() {
        let spec = WindowSpec::titled("Trinity").size(1280.0, 800.0);
        assert_eq!(spec.asked_background(), WindowBackground::Opaque);
        let blurred = spec.background(WindowBackground::Blurred);
        assert_eq!(blurred.asked_background(), WindowBackground::Blurred);
        // the other options a spec carries are untouched by it
        assert_eq!(blurred.opening_size(), Size { width: 1280.0, height: 800.0 });
    }

    #[test]
    fn this_system_serves_every_background_as_asked() {
        for asked in
            [WindowBackground::Opaque, WindowBackground::Clear, WindowBackground::Blurred]
        {
            assert_eq!(window_background(asked), asked);
        }
    }

    /// The material under a blurred window is dressed by the scene's own
    /// canvas: both house canvases fall on the side their name says, and
    /// the alpha of a canvas does not move it across.
    #[test]
    fn a_window_is_dressed_by_the_luma_of_its_canvas() {
        use bunny_ui::layout::Color;
        assert!(!is_dark(Color::hex(0xF2F3F7)));
        assert!(is_dark(Color::hex(0x101014)));
        assert!(is_dark(Color::hex(0x101014).with_alpha(40).with_alpha(255)));
        assert!(!is_dark(Color::rgb(128, 128, 128)));
        assert!(is_dark(Color::rgb(127, 127, 127)));
    }

    #[test]
    fn the_floor_crosses_into_appkit_unchanged() {
        let crossed = cg_size(Size { width: 720.0, height: 480.0 });
        assert_eq!((crossed.width, crossed.height), (720.0, 480.0));
    }
}
