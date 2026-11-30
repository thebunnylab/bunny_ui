//! The bunny-ui iOS shell: the phone's one window, touches and the soft
//! keyboard, presented by Metal — the live cycle on a screen the finger
//! drives. Not a single dependency.
//!
//! The shared Apple half ([`bunny_ui_apple`]) brings the text engine
//! (CoreText), the image engine (ImageIO), the credentials (the
//! keychain), the notifications (UserNotifications) and the Metal
//! presenter; this crate is what only UIKit knows — the application
//! delegate, the view whose layer is the drawable, the touches, the
//! responder the keyboard types into, the safe area and the traits. The core hears touches through its own
//! touch doors and lays the root out inside the safe area; the shell
//! only forwards.
//!
//! The keyboard reads the focused field through `UITextInput`, answered
//! from a mirror the shell syncs after every frame: its text, where the
//! selection and a composition stand, and the caret — which is what
//! puts the QuickType bar over the keys, and with it Passwords' offer of
//! the account, the password and the one-time code. A composition is
//! marked in the field while it lasts, as on the desktops.
//!
//! What this shell does not have, said once: a second window
//! ([`MANY_WINDOWS`] is false — the screen is the window), a title bar
//! or a chrome to choose, a cursor, a live resize, a CPU road
//! (`BUNNY_PRESENT=cpu` leaves the view blank and says so), UIKit's own
//! selection handles and loupe (the field paints its selection, and the
//! kit is handed none to draw), and synthetic input into a hosted
//! page (the phone has no event constructor a page trusts — the
//! capability is not claimed). Native hosts it HAS: a webview rides
//! the shared tenant, under the same sandwich the desktops keep; and
//! a notification posts through the shared half, with the system
//! asking the person once.
//!
//! The project's `unsafe` lives ONLY in the shell crates (here, the
//! [`ffi`] FFI), wrapped in this safe API. The core and the facade
//! keep `#![forbid(unsafe_code)]`.
//!
//! ## Production gotchas
//!
//! - **The bundle must declare a scene manifest.** The window is built
//!   when a window scene connects, through the shell's own scene
//!   delegate, so the app's `Info.plist` needs `UIApplicationSceneManifest`
//!   (with `UIApplicationSupportsMultipleScenes` false — the screen is
//!   the window) and no class name. Without it, an app built with the
//!   iOS 27 SDK is trapped by UIKit at launch, before any of this crate
//!   runs; one built with an older SDK launches and the shell aborts,
//!   naming the key, instead of showing a screen that never draws.

#![cfg(target_os = "ios")]

mod ffi;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bunny_ui::action::{Key, KeyPattern, Stroke};
use bunny_ui::layout::{Edges, Size};
use bunny_ui::prelude::{EditCommand, Locale, Runtime, SizeClass};
use bunny_ui::view::Views;

pub use bunny_ui_apple::credentials;
pub use bunny_ui_apple::webview;
pub use bunny_ui_apple::{CoreGraphicsImageEngine, CoreTextEngine, OffscreenGpu};
use ffi::AppEvent;

/// HID usage → the keymap vocabulary. Named keys come from the usage
/// table (`UIKey.keyCode` is the USB HID page); the rest becomes `Char`
/// through the key's OWN character — what it types with no modifier
/// applied, read from the layout — lowercased, because CapsLock is
/// never a chord. `None` = lone modifier/function key.
fn key_pattern(stroke: &ffi::KeyStroke) -> Option<KeyPattern> {
    let named = match stroke.hid {
        0x51 => Some(Key::Down),
        0x52 => Some(Key::Up),
        0x50 => Some(Key::Left),
        0x4F => Some(Key::Right),
        0x28 | 0x58 => Some(Key::Enter), // Return and the numeric keypad Enter
        0x29 => Some(Key::Escape),
        0x2B => Some(Key::Tab),
        0x4B => Some(Key::PageUp),
        0x4E => Some(Key::PageDown),
        0x2A => Some(Key::Backspace),
        0x4C => Some(Key::Delete),
        0x4A => Some(Key::Home),
        0x4D => Some(Key::End),
        0x49 => Some(Key::Insert),
        // the HID page keeps the function row in two runs: F1 to F12,
        // and F13 to F24 far below them
        0x3A..=0x45 => Some(Key::F((stroke.hid - 0x39) as u8)),
        0x68..=0x73 => Some(Key::F((stroke.hid - 0x5B) as u8)),
        _ => None,
    };
    let key = named.or_else(|| {
        let base = stroke.chars_ignoring.chars().next()?;
        (!base.is_control()).then(|| Key::Char(base.to_ascii_lowercase()))
    })?;
    Some(KeyPattern {
        key,
        shift: stroke.shift,
        command: stroke.command,
        option: stroke.option,
        control: stroke.control,
    })
}

/// Points the shell's frame driver at the pace the runtime asks for:
/// the display link for springs, flings and a finger on the clock, one
/// timer beat per step for loop clocks alone, and nothing at all for a
/// still scene — a phone that ticks at vsync for nothing is a phone
/// that heats.
fn sync_frame_driver(runtime: &Runtime) {
    ffi::set_frame_driver(match runtime.frame_pace() {
        bunny_ui::anim::FramePace::Display => ffi::DriverPace::Full,
        bunny_ui::anim::FramePace::Slow(interval) => ffi::DriverPace::Slow(interval),
        bunny_ui::anim::FramePace::Idle => ffi::DriverPace::Off,
    });
}

/// Opens the app's window on the screen and enters UIKit's loop, which
/// never returns. `title` and `size` are the twins' vocabulary — a phone
/// shows no bar and the screen is the window — kept so an example runs
/// unchanged on every shell.
pub fn run_window(title: &str, size: Size, root: impl Views) -> ! {
    // real text and real images: the platform engines take the place
    // of the house defaults
    let images = Rc::new(CoreGraphicsImageEngine::new());
    let runtime = Runtime::new()
        .text_engine(Rc::new(CoreTextEngine::new()))
        .image_engine(Rc::clone(&images) as Rc<dyn bunny_ui::image_engine::ImageEngine>);
    let app = App::new();
    // the system asks for memory back: the caches are the first to go
    app.on_memory_warning(move || images.drop_caches());
    app.open(WindowSpec::titled(title).size(size.width, size.height), Rc::new(runtime), root);
    app.run()
}

/// Like [`run_window`], but with the `Runtime` assembled by the caller —
/// the path for apps with their own environment (the text engine is
/// still the assembler's responsibility).
pub fn run_window_with(title: &str, size: Size, runtime: Runtime, root: impl Views) -> ! {
    let app = App::new();
    app.open(WindowSpec::titled(title).size(size.width, size.height), Rc::new(runtime), root);
    app.run()
}

// =============================================================================
// The app, and the window it holds
// =============================================================================

/// What a window is before it exists — the phone's twin of the other
/// shells' spec. The title and the size are accepted and set aside:
/// the screen is the window, and its size is the system's word.
#[derive(Clone, Debug)]
pub struct WindowSpec {
    title: Rc<str>,
    size: Size,
}

impl WindowSpec {
    /// A window named for a bar the phone never shows.
    pub fn titled(title: impl Into<Rc<str>>) -> WindowSpec {
        WindowSpec { title: title.into(), size: Size { width: 390.0, height: 844.0 } }
    }

    /// The content size the twins open at — noted, not obeyed.
    pub fn size(mut self, width: f64, height: f64) -> WindowSpec {
        self.size = Size { width, height };
        self
    }

    /// The name the spec was given.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The size the spec asked for — what a desktop would open at.
    pub fn asked_size(&self) -> Size {
        self.size
    }
}

/// A window's handle in an [`App`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct WindowId(usize);

/// This shell holds ONE window: the screen. A phone app that opens a
/// second document on the other shells asks this constant first and
/// keeps its second view INSIDE the window here.
///
/// ```ignore
/// if bunny_ui_ios::MANY_WINDOWS {
///     app.open(composer_spec, runtime, composer);
/// } else {
///     shell.detach_inside(composer);   // a pane, not a window
/// }
/// ```
pub const MANY_WINDOWS: bool = false;

/// The application: UIKit's loop, and the window on it.
///
/// The same shape the other shells carry, so an app writes one boot
/// for four platforms — but this one holds a SINGLE window
/// ([`MANY_WINDOWS`] is false), and it is raised when UIKit says the
/// app has launched, not when `open` is called: `open` records the
/// scene, `run` hands the process to UIKit and never returns.
///
/// ```ignore
/// let app = App::new();
/// let runtime = app.runtime().text_engine(Rc::new(CoreTextEngine::new()));
/// app.open(WindowSpec::titled("Trinity"), Rc::new(runtime), workbench);
/// app.run();
/// ```
#[derive(Clone)]
pub struct App {
    inner: Rc<AppInner>,
}

struct AppInner {
    /// The mount, waiting for the launch.
    pending: RefCell<Option<Box<dyn FnOnce()>>>,
    opened: Cell<bool>,
    scenes: Cell<usize>,
    /// The window's scene, once `open` named it — what a locale the app
    /// pins reaches.
    runtime: RefCell<Option<Rc<Runtime>>>,
    /// What runs when the system asks for memory back.
    memory: RefCell<Option<Rc<dyn Fn()>>>,
    /// The bar the app filed, kept to be worded again when the language
    /// the window reads moves.
    menu_bar: RefCell<Option<bunny_ui::menu::MenuBar>>,
    /// The locale the filed menus were last worded in.
    menu_locale: RefCell<Option<Locale>>,
    /// The locale the app pinned over the system's.
    pinned_locale: RefCell<Option<Locale>>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    /// An app with no window yet.
    pub fn new() -> App {
        // the app's life outside its window: the notifier is the shared
        // half's, installed on the main thread — the one UIKit runs on
        bunny_ui::app::install_notifier(bunny_ui_apple::notifications::notify);
        // the saved-password sheet hangs from the app's window
        bunny_ui::autofill::install_requester(|answer| unsafe {
            bunny_ui_apple::autofill::request_saved_password(ffi::anchor_window(), answer);
        });
        // the general pasteboard, for the app's own handlers too
        bunny_ui::clipboard::install(ffi::clipboard_write, ffi::clipboard_read);
        App {
            inner: Rc::new(AppInner {
                pending: RefCell::new(None),
                opened: Cell::new(false),
                scenes: Cell::new(0),
                runtime: RefCell::new(None),
                memory: RefCell::new(None),
                menu_bar: RefCell::new(None),
                menu_locale: RefCell::new(None),
                pinned_locale: RefCell::new(None),
            }),
        }
    }

    /// A runtime for the window — named for its own scene, and born
    /// reading the locale the app pinned ([`App::set_locale`]), if any.
    pub fn runtime(&self) -> Runtime {
        let seq = self.inner.scenes.get();
        self.inner.scenes.set(seq + 1);
        let runtime = Runtime::scene(format!("w{seq}"));
        if let Some(locale) = self.inner.pinned_locale.borrow().as_ref() {
            runtime.set_locale(Some(locale.clone()));
        }
        runtime
    }

    /// Pins the language the window reads — over the system's, which it
    /// follows otherwise — or, with `None`, lets it follow the system
    /// again. The scene draws its next frame in it, and the menus filed
    /// with UIKit are worded again when their language moved. A pin that
    /// changes nothing costs nothing.
    ///
    /// The preference itself is the app's: a settings page that offers
    /// a language writes it here, and keeps it where it keeps the rest.
    pub fn set_locale(&self, locale: Option<Locale>) {
        *self.inner.pinned_locale.borrow_mut() = locale.clone();
        let moved = self
            .inner
            .runtime
            .borrow()
            .as_ref()
            .is_some_and(|runtime| runtime.set_locale(locale));
        if moved {
            // the frame follows on the wake road, which never re-enters
            // the handler this may have been called from
            bunny_ui_apple::ffi::wake_from_any_thread();
        }
        self.inner.refresh_menu_bar();
    }

    /// The locale the window reads: the app's pin, else the system's
    /// preferred languages as they stand now.
    pub fn locale(&self) -> Locale {
        self.inner.locale()
    }

    /// Records the window `run` raises on `runtime`, showing `root`.
    ///
    /// # Panics
    ///
    /// A SECOND window: this shell holds one ([`MANY_WINDOWS`]), and a
    /// silent half-window would be worse than the refusal.
    pub fn open(&self, spec: WindowSpec, runtime: Rc<Runtime>, root: impl Views) -> WindowId {
        assert!(
            !self.inner.opened.replace(true),
            "this shell holds ONE window (bunny_ui_ios::MANY_WINDOWS is false) — \
             ask the constant before opening a second"
        );
        let memory = Rc::clone(&self.inner);
        let _ = spec;
        *self.inner.runtime.borrow_mut() = Some(Rc::clone(&runtime));
        *self.inner.pending.borrow_mut() =
            Some(Box::new(move || mount(runtime, root, memory.memory.borrow().clone())));
        WindowId(1)
    }

    /// The window cannot close on a phone: the system owns the app's
    /// life. Nothing happens, by design.
    pub fn close(&self, _id: WindowId) {}

    /// The windows the app has open.
    pub fn windows(&self) -> Vec<WindowId> {
        if self.inner.opened.get() { vec![WindowId(1)] } else { Vec::new() }
    }

    /// Files the app's menus into UIKit's main menu — the iPad's menu bar,
    /// and the ⌘-hold sheet on any iPhone or iPad with a keyboard —
    /// replacing the menus filed before. Call it again when the keys behind
    /// the rows change.
    ///
    /// UIKit's own menus keep their rows and take the app's after them; a
    /// menu UIKit has not stands in the bar's order; Settings files where
    /// UIKit keeps it, Quit is the system's (`bunny_ui_apple::uikit_menu`
    /// says why, rule by rule). A row runs through the keymap first — UIKit
    /// matches a key command before the view hears the key — and a row the
    /// window does not answer is dark. UIKit's own rows are worded in the
    /// language the window reads ([`App::locale`], [`bunny_ui::words`]),
    /// and worded again by the app when that language moves.
    pub fn set_menu_bar(&self, bar: &bunny_ui::menu::MenuBar) {
        let locale = self.inner.locale();
        let words = bunny_ui::words::Words::for_locale(&locale);
        ffi::install_menu_bar(bunny_ui_apple::uikit_menu::arrange(bar, &words));
        *self.inner.menu_bar.borrow_mut() = Some(bar.clone());
        *self.inner.menu_locale.borrow_mut() = Some(locale);
    }

    /// What to let go of when the system asks for memory back — the
    /// image caches, a thumbnail store. [`run_window`] drops the engine's.
    pub fn on_memory_warning(&self, release: impl Fn() + 'static) {
        *self.inner.memory.borrow_mut() = Some(Rc::new(release));
    }

    /// Hands the process to UIKit. Never returns.
    ///
    /// # Panics
    ///
    /// Without a window to open: `open` first.
    pub fn run(&self) -> ! {
        let boot = self
            .inner
            .pending
            .borrow_mut()
            .take()
            .expect("bunny_ui ios: open a window before run");
        ffi::run(boot)
    }
}

impl AppInner {
    /// The locale the window reads: the app's pin, else the system's
    /// preferred languages, read now.
    fn locale(&self) -> Locale {
        self.pinned_locale.borrow().clone().unwrap_or_else(bunny_ui_apple::ffi::preferred_locale)
    }

    /// Words the filed menus in the locale the window reads — when that
    /// moved since they were last filed. A pin that changes nothing
    /// leaves them standing.
    fn refresh_menu_bar(&self) {
        let bar = self.menu_bar.borrow();
        let Some(bar) = bar.as_ref() else { return };
        let locale = self.locale();
        if self.menu_locale.borrow().as_ref() == Some(&locale) {
            return;
        }
        let words = bunny_ui::words::Words::for_locale(&locale);
        ffi::install_menu_bar(bunny_ui_apple::uikit_menu::arrange(bar, &words));
        *self.menu_locale.borrow_mut() = Some(locale);
    }
}

/// Wires everything that lives as long as the app does — the GPU road,
/// the mirrors, the gates and the event handler — once UIKit has built
/// the window.
fn mount(runtime: Rc<Runtime>, root: impl Views, memory: Option<Rc<dyn Fn()>>) {
    // a shell presents the list and never reads it: what no pixel can show
    // is not drawn
    runtime.drop_unseen();
    // the present backend, chosen ONCE: the GPU, or nothing
    ffi::install_gpu();
    let (dark, compact) = ffi::traits();
    bunny_ui::theme::observe_system_appearance(
        dark.map(bunny_ui::theme::Appearance::from_dark),
    );
    runtime.set_reduce_motion(ffi::reduce_motion());
    // the system's languages reach the scene before its first frame; a
    // locale the app pinned (`App::set_locale`) stands over them. There
    // is no live report to hear: a change of language relaunches the app
    runtime.set_system_locale(bunny_ui_apple::ffi::preferred_locale());
    runtime.set_size_class(size_class(compact));
    let insets = ffi::safe_area();
    runtime.set_safe_area(edges(insets.top, insets.left, insets.bottom, insets.right));
    // a task that lands on a worker thread asks the loop for one more
    // turn; the frame it takes drains the queue on its way
    runtime.set_wake_hook(std::sync::Arc::new(bunny_ui_apple::ffi::wake_from_any_thread));
    // two owners: the keyboard gate and the event handler
    let root = Rc::new(root);

    // the commands each host SEGMENT was last rasterized from, with
    // the box and scale that held them — unchanged means re-placed,
    // never re-rastered
    type SegmentKept = std::collections::HashMap<
        String,
        (Vec<bunny_ui::layout::DrawCommand>, (f64, f64, f64, f64), usize),
    >;
    let segments_kept: Rc<RefCell<SegmentKept>> =
        Rc::new(RefCell::new(std::collections::HashMap::new()));
    // present takes a READY display list to the screen — the tick path
    // reuses it without paying settle or effects
    let present: Rc<dyn Fn(&Runtime, bunny_ui::layout::DisplayList)> = Rc::new({
        let segments_kept = Rc::clone(&segments_kept);
        move |runtime: &Runtime, full_display: bunny_ui::layout::DisplayList| {
            let (width, height) = ffi::view_size();
            if width <= 0.0 || height <= 0.0 {
                return;
            }
            let scale = ffi::view_scale();
            // the native hosts FIRST — before the drawable's present: a
            // hosted engine renders OUT of process, and the sooner it
            // holds its frame the sooner its relayout runs. Mounted on
            // first sight, placed every frame, swept when the subtree
            // goes.
            let hosts = runtime.hosts();
            for host in &hosts {
                let bunny_ui::host::HostSpec::Webview {
                    url,
                    document,
                    scripts,
                    console,
                    requests,
                    full_motion,
                } = &host.spec
                else {
                    // a video host is the web's: the box stays reserved
                    // and empty here, and the console says so once
                    bunny_ui::host::refuse_video_once();
                    continue;
                };
                // the stamp fingerprints the whole spec — a change
                // re-instructs the mounted view, never re-creates it; a
                // document stamps by its fingerprint, never by its pages
                let mut stamp = String::with_capacity(url.len() + 22);
                stamp.push_str(url);
                if let Some(document) = document {
                    stamp.push('\u{3}');
                    stamp.push_str(&format!("{:016x}", document.digest));
                }
                stamp.push('\u{2}');
                stamp.push(if *console { 'c' } else { '-' });
                stamp.push(if *requests { 'r' } else { '-' });
                stamp.push(if *full_motion { 'm' } else { '-' });
                for script in scripts.iter() {
                    stamp.push('\u{1}');
                    stamp.push_str(script);
                }
                ffi::host_place(
                    &host.path,
                    &stamp,
                    (
                        host.frame.origin.x,
                        host.frame.origin.y,
                        host.frame.size.width,
                        host.frame.size.height,
                    ),
                    (
                        host.visible.origin.x,
                        host.visible.origin.y,
                        host.visible.size.width,
                        host.visible.size.height,
                    ),
                    |place| webview::create_placed(&host.path, &host.spec, place),
                    |child, _stamp| webview::update(&host.path, child, &host.spec),
                );
            }
            let alive: Vec<String> = hosts.iter().map(|host| host.path.clone()).collect();
            ffi::host_sweep(&alive);
            // the sandwich: what painted ABOVE a host leaves the
            // drawable's present and composites on a segment surface
            // over the island (the desktops' law, without the drag they
            // wrote it for — the phone never resizes under a hand)
            let mut segment_ranges: Vec<(usize, usize)> = Vec::new();
            let segments: Vec<(String, bunny_ui::layout::DisplayList)> = runtime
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
                .collect();
            {
                let mut kept = segments_kept.borrow_mut();
                let mut standing: Vec<String> = Vec::new();
                for (host, slice) in &segments {
                    // the surface is the CONTENT's box, never the window
                    let Some(bounds) = bunny_ui::raster::list_bounds(slice, &*runtime.text())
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
                    standing.push(host.clone());
                    let frame = (x0, y0, x1 - x0, y1 - y0);
                    let commands: Vec<_> = slice.iter().cloned().collect();
                    let stale = kept.get(host).is_none_or(|(was, box_, at)| {
                        *was != commands || *box_ != frame || *at != scale
                    });
                    if !stale {
                        ffi::segment_place(host, frame);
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
                    ffi::segment_blit(
                        host,
                        host,
                        &bitmap.to_rgba_bytes(),
                        frame,
                        scale,
                        box_physical.0,
                        box_physical.1,
                    );
                    kept.insert(host.clone(), (commands, frame, scale));
                }
                kept.retain(|key, _| standing.iter().any(|host| host == key));
                ffi::segment_sweep(&standing);
            }
            // the drawable presents everything ELSE — the lifted ranges
            // ride the segments now, and the ranges index the original
            let display = if segment_ranges.is_empty() {
                full_display
            } else {
                full_display.without_slices(&segment_ranges)
            };
            ffi::present(
                &display,
                Size { width, height },
                scale,
                bunny_ui::theme::canvas(),
                &*runtime.text(),
                &*runtime.images(),
            );
        }
    });
    let blit = {
        let present = Rc::clone(&present);
        move |runtime: &Runtime, root: &_| {
            // the webview commands are spent BEFORE the frame renders,
            // so the state an expired eval writes lands in THIS layout.
            // An op whose page is not mounted answers immediately —
            // never silence that looks like a slow page.
            for op in runtime.webview_commands() {
                use bunny_ui::host::WebviewOp;
                let child = |path: &str| ffi::host_child(path);
                match op {
                    WebviewOp::Navigate { path, url } => {
                        if let Some(child) = child(&path) {
                            webview::navigate(child, &url);
                        }
                    }
                    WebviewOp::Back { path } => {
                        if let Some(child) = child(&path) {
                            webview::back(child);
                        }
                    }
                    WebviewOp::Forward { path } => {
                        if let Some(child) = child(&path) {
                            webview::forward(child);
                        }
                    }
                    // the phone types nothing into a page: the
                    // capability is not claimed, and the op is dropped
                    // by name rather than half-served
                    WebviewOp::Input { .. } => {}
                    WebviewOp::Edit { path, action } => {
                        if let Some(child) = child(&path) {
                            webview::edit(child, &action);
                        }
                    }
                    WebviewOp::Eval { path, token, js, raw } => match child(&path) {
                        Some(child) => webview::eval(child, token, &js, raw),
                        None => {
                            let _ = runtime.webview_eval_done(
                                token,
                                Err(format!("no page is mounted at {path}")),
                            );
                        }
                    },
                    WebviewOp::Snapshot { path, token } => match child(&path) {
                        Some(child) => webview::snapshot(child, token),
                        None => {
                            let _ = runtime.webview_snapshot_done(
                                token,
                                Err(format!("no page is mounted at {path}")),
                            );
                        }
                    },
                }
            }
            let (width, height) = ffi::view_size();
            // a box that draws parts which TOUCH puts the shared edge
            // on a whole PIXEL — it needs the screen's scale
            runtime.set_device_scale(ffi::view_scale() as f64);
            // the WHOLE view: the safe area is the layout's, applied
            // by the core, and overlays position inside it
            let display = runtime.display_frame(root, Size { width, height });
            present(runtime, display);
            // what the keyboard reads of the focused field, as this frame
            // left it — before the keys are claimed, so a keyboard coming
            // up reads the field it comes up for
            ffi::sync_text(runtime.ime_snapshot().zip(runtime.focused()).map(|(snapshot, field)| {
                ffi::Document {
                    field,
                    text: snapshot.text,
                    selected: (snapshot.selected.0 as u64, snapshot.selected.1 as u64),
                    marked: snapshot.marked.map(|(location, length)| (location as u64, length as u64)),
                    caret: cg_rect(snapshot.caret_rect),
                }
            }));
            // the focused field's form, its other boxes as proxies, so one
            // Passwords pick fills them all — before the keys are claimed,
            // so the keyboard that comes up finds the form whole
            ffi::sync_autofill(&runtime.autofill_group(), runtime.focused().as_deref());
            // the keyboard follows the focus: a field that took it wants
            // the keys — the ones it asks for — and a scene with none
            // wants them gone
            ffi::want_keys(runtime.focus_keyboard_type());
            ffi::want_traits(runtime.focus_autocomplete(), runtime.focus_is_secret());
            ffi::want_keyboard(runtime.focus_takes_text());
            // wake or park the frame driver — the event may have
            // started (or finished) an animation, or a finger's clock
            sync_frame_driver(runtime);
        }
    };

    // the two questions the keyboard asks beyond the mirror: the offset
    // under a point and the caret at an offset. The view's points are
    // the layout's, so both pass through unconverted
    ffi::set_text_resolvers(
        Box::new({
            let runtime = Rc::clone(&runtime);
            move |x, y| runtime.ime_index_at(x, y).map(|index| index as u64)
        }),
        Box::new({
            let runtime = Rc::clone(&runtime);
            move |utf16| runtime.ime_rect_for(utf16 as usize).map(cg_rect)
        }),
    );

    // the gate: keymap BEFORE the keyboard's own road — bare chars pass
    // straight through to whoever holds the keyboard AND is taking text
    // (typing is never stolen); a binding with no handler mounted does
    // not consume
    // the break reaches a field by the keyboard's own road here, so the
    // shared gate leaves a bare Enter to it
    runtime.set_key_platform(bunny_ui::action::KeyPlatform { enter_by_text: true, ..bunny_ui::action::KeyPlatform::default() });
    let offer: Rc<dyn Fn(Stroke) -> bool> = Rc::new({
        let runtime = Rc::clone(&runtime);
        let root = Rc::clone(&root);
        let blit = blit.clone();
        move |stroke: Stroke| {
            let taken = runtime.offer_key(stroke);
            if taken {
                blit(&runtime, &*root);
            }
            taken
        }
    });
    let key_gate: Box<dyn FnMut(&ffi::KeyStroke) -> bool> = Box::new({
        let offer = Rc::clone(&offer);
        move |stroke: &ffi::KeyStroke| {
            key_pattern(stroke).is_some_and(|pattern| offer(Stroke::new(pattern, stroke.typed)))
        }
    });

    // the main menu's rows: UIKit matched the key command BEFORE the view
    // heard the key, so a row offers its own stroke to the keymap first — a
    // pending chord, a scoped binding, a rebind keep their strokes — and
    // runs only what the keymap declined; a click on the row takes the same
    // road, which is the same answer
    ffi::set_menu_gate(Box::new({
        let runtime = Rc::clone(&runtime);
        let root = Rc::clone(&root);
        let blit = blit.clone();
        let offer = Rc::clone(&offer);
        move |pick, stroke: Option<KeyPattern>| {
            if stroke.is_some_and(|stroke| offer(Stroke::from(stroke))) {
                return true;
            }
            let ran = runtime.menu_pick(pick);
            if ran {
                blit(&runtime, &*root);
            }
            ran
        }
    }));
    ffi::set_menu_answers(Box::new({
        let runtime = Rc::clone(&runtime);
        move |pick| runtime.menu_answers(pick)
    }));

    // everything a page reports lands here and runs the matching
    // runtime door; a door that ran a retained writer re-presents
    webview::set_dispatch({
        let runtime = Rc::clone(&runtime);
        let root = Rc::clone(&root);
        let blit = blit.clone();
        move |event| {
            use webview::WebviewEvent;
            let woke = match event {
                WebviewEvent::Navigated { path, url } => runtime.webview_navigated(&path, &url),
                // the finish is the Mac desk's beat (`bunny_ui_macos::pictures`):
                // the app hears the commit, and the page's own events after it
                WebviewEvent::Loaded { .. } => false,
                WebviewEvent::Linked { path, url } => runtime.webview_linked(&path, &url),
                WebviewEvent::Changed { path, html } => runtime.webview_changed(&path, &html),
                WebviewEvent::Pasted { path, html, text } => {
                    runtime.webview_pasted(&path, &html, &text)
                }
                WebviewEvent::NavigationFailed { path, url, why } => {
                    runtime.webview_navigate_failed(&path, &url, &why)
                }
                WebviewEvent::Posted { path, body } => runtime.webview_posted(&path, &body),
                WebviewEvent::Console { path, line } => runtime.webview_console(&path, &line),
                WebviewEvent::Requested { path, line } => runtime.webview_requested(&path, &line),
                WebviewEvent::EvalDone { token, result } => runtime.webview_eval_done(token, result),
                WebviewEvent::SnapshotDone { token, result } => runtime.webview_snapshot_done(
                    token,
                    result.map(|(width, height, rgba)| bunny_ui::host::WebviewSnapshot {
                        width,
                        height,
                        rgba,
                    }),
                ),
            };
            if woke {
                blit(&runtime, &*root);
            }
        }
    });

    let handler_runtime = Rc::clone(&runtime);
    let handler_root = Rc::clone(&root);
    let handler_present = Rc::clone(&present);
    // `BUNNY_IOS_TRACE=1` (through `SIMCTL_CHILD_` on the simulator):
    // every event but the clocks, one line each, on stderr
    let trace = std::env::var_os("BUNNY_IOS_TRACE").is_some();
    let handler: Box<dyn FnMut(AppEvent)> = Box::new(move |event| {
        let runtime = &handler_runtime;
        let root = &*handler_root;
        if trace && !matches!(event, AppEvent::Blink | AppEvent::Frame { .. }) {
            // what the keyboard writes into a box that hides it — a pick
            // from Passwords lands here whole — is named, never printed
            match &event {
                AppEvent::Text(text) | AppEvent::Marked { text, .. } | AppEvent::Replace { text, .. }
                    if runtime.focus_is_secret() =>
                {
                    eprintln!("bunny_ui ios: {} chars into a secret box", text.chars().count());
                }
                _ => eprintln!("bunny_ui ios: {event:?}"),
            }
        }
        match event {
            AppEvent::Redraw => blit(runtime, root),
            // The work always lands: the tasks are polled. The FRAME is for a
            // turn that changed something. Most wakes change nothing — a poll
            // that found no news, a sleeper that went back to sleep — and a
            // window with a few of those mounted drew whole frames of what
            // was already on screen, dozens of times a second, at rest. A
            // change the engine cannot see asks by hand
            // (`bunny_ui::request_frame`).
            AppEvent::Wake => {
                runtime.poll_tasks();
                if runtime.needs_frame() {
                    blit(runtime, root);
                } else {
                    // no frame — but a task may have gone to sleep with a
                    // new deadline, and the driver's pace follows it
                    sync_frame_driver(runtime);
                }
            }
            AppEvent::Background => {
                // off the screen the decorations rest, and nothing
                // presents until the app is back
                runtime.set_loops_paused(true);
                if runtime.dismiss_all_overlays() {
                    let _ = runtime.display_frame(root, {
                        let (width, height) = ffi::view_size();
                        Size { width, height }
                    });
                }
            }
            AppEvent::Foreground => {
                runtime.set_loops_paused(false);
                blit(runtime, root);
            }
            AppEvent::MemoryWarning => {
                if let Some(release) = &memory {
                    release();
                }
            }
            AppEvent::Traits { dark, compact } => {
                bunny_ui::theme::observe_system_appearance(
                    dark.map(bunny_ui::theme::Appearance::from_dark),
                );
                runtime.set_size_class(size_class(compact));
                blit(runtime, root);
            }
            AppEvent::SafeArea { top, left, bottom, right } => {
                runtime.set_safe_area(edges(top, left, bottom, right));
                blit(runtime, root);
            }
            AppEvent::Keyboard { overlap } => {
                runtime.set_keyboard_inset(overlap);
                blit(runtime, root);
            }
            // a touch that changed nothing visible may still have put
            // the finger on the clock (a hold that may become a menu) —
            // the driver syncs either way
            AppEvent::TouchBegan { id, x, y, taps } => {
                if runtime.touch_began(id, x, y, taps) {
                    blit(runtime, root);
                } else {
                    sync_frame_driver(runtime);
                }
            }
            AppEvent::TouchMoved { id, x, y } => {
                if runtime.touch_moved(id, x, y) {
                    blit(runtime, root);
                } else {
                    sync_frame_driver(runtime);
                }
            }
            AppEvent::TouchEnded { id, x, y } => {
                // the lift may fire; the pressed visual always clears
                let _ = runtime.touch_ended(id, x, y);
                blit(runtime, root);
            }
            AppEvent::TouchCancelled { id } => {
                if runtime.touch_cancelled(id) {
                    blit(runtime, root);
                } else {
                    sync_frame_driver(runtime);
                }
            }
            AppEvent::Text(text) => {
                // typing, a paste, the commit of a composition — one road.
                // A return is the break a field of many lines takes and
                // a field of one line declines
                let command = if text == "\n" {
                    EditCommand::Newline
                } else {
                    EditCommand::Insert(text)
                };
                if runtime.key(command).applied {
                    blit(runtime, root);
                }
            }
            AppEvent::DeleteBackward => {
                if runtime.key(EditCommand::Backspace).applied {
                    blit(runtime, root);
                }
            }
            AppEvent::Marked { text, location, length } => {
                let command = EditCommand::SetMarked {
                    text,
                    caret_utf16: (location as usize, length as usize),
                };
                if runtime.key(command).applied {
                    blit(runtime, root);
                }
            }
            AppEvent::Unmark => {
                if runtime.key(EditCommand::Unmark).applied {
                    blit(runtime, root);
                }
            }
            AppEvent::Select { location, length } => {
                let command = EditCommand::SetSelection { utf16: (location as usize, length as usize) };
                if runtime.key(command).applied {
                    blit(runtime, root);
                }
            }
            AppEvent::Replace { location, length, text } => {
                // the range first, then the text over it — the road a
                // selection and a paste take
                let command = EditCommand::SetSelection { utf16: (location as usize, length as usize) };
                let placed = runtime.key(command).applied;
                let replaced = runtime.key(EditCommand::Insert(text)).applied;
                if placed || replaced {
                    blit(runtime, root);
                }
            }
            // AutoFill wrote a box beside the one being typed into: the
            // box takes it by path, and the keyboard stays where it is.
            // The frame runs either way — the proxy already holds what the
            // system wrote, and a box that refused it shows it back
            AppEvent::Fill { field, text } => {
                let _ = runtime.autofill(&field, text.as_str());
                blit(runtime, root);
            }
            AppEvent::Modifiers(held) => {
                if runtime.modifiers_changed(held).present {
                    blit(runtime, root);
                }
            }
            AppEvent::Key(stroke) => {
                let shift = stroke.shift;
                let edit = match stroke.hid {
                    0x4C => Some(EditCommand::Delete),
                    0x50 => Some(EditCommand::Left(shift)),
                    0x4F => Some(EditCommand::Right(shift)),
                    0x4A => Some(EditCommand::Home(shift)),
                    0x4D => Some(EditCommand::End(shift)),
                    0x29 => {
                        // esc releases the keyboard
                        if runtime.blur() {
                            blit(runtime, root);
                        }
                        None
                    }
                    0x04 if stroke.command => Some(EditCommand::SelectAll), // ⌘A
                    0x06 if stroke.command => {
                        // ⌘C — the field's output goes to the system
                        if let Some(text) = runtime.key(EditCommand::Copy).output {
                            ffi::clipboard_write(&text);
                        }
                        None
                    }
                    0x1B if stroke.command => {
                        // ⌘X
                        let cut = runtime.key(EditCommand::Cut);
                        if let Some(text) = &cut.output {
                            ffi::clipboard_write(text);
                        }
                        if cut.output.is_some() {
                            blit(runtime, root);
                        }
                        None
                    }
                    0x19 if stroke.command => ffi::clipboard_read().map(EditCommand::Insert), // ⌘V
                    _ => None,
                };
                if let Some(edit) = edit
                    && runtime.key(edit).applied
                {
                    blit(runtime, root);
                }
            }
            AppEvent::Blink => {
                // an idle caret blinks; the same slow clock ages the
                // tooltip's wait and a sequence in the air
                let blinked = runtime.blink();
                let explained = runtime.tooltip_tick();
                let chorded = runtime.chord_tick();
                // and the wheel's latch: two ticks with no wheel end
                // the scroll gesture, and an overlay thumb goes with it
                let unlatched = runtime.wheel_tick();
                if blinked || explained || chorded || unlatched {
                    blit(runtime, root);
                }
            }
            AppEvent::Frame { dt, elapsed } => {
                // the tick path: springs and flings advance, then layout
                // only — zero bodies on a stable tree. A finger the
                // clock decided for reached the app: that frame settles.
                // A finger's hold reads the wall; the springs, the step
                let ticked = runtime.tick_clocked(dt, elapsed);
                if ticked.input {
                    blit(runtime, root);
                } else {
                    if ticked.any() {
                        let (width, height) = ffi::view_size();
                        let display = runtime.animation_frame(root, Size { width, height });
                        handler_present(runtime, display);
                    }
                    sync_frame_driver(runtime);
                }
            }
        }
    });

    ffi::set_key_gate(key_gate);
    ffi::set_handler(handler);
}

/// A layout rect as UIKit's — the same points, the same top-left origin.
fn cg_rect(rect: bunny_ui::layout::Rect) -> bunny_ui_apple::ffi::CGRect {
    use bunny_ui_apple::ffi::{CGPoint, CGRect, CGSize};
    CGRect {
        origin: CGPoint { x: rect.origin.x, y: rect.origin.y },
        size: CGSize { width: rect.size.width, height: rect.size.height },
    }
}

fn size_class(compact: bool) -> SizeClass {
    if compact { SizeClass::Compact } else { SizeClass::Regular }
}

fn edges(top: f64, left: f64, bottom: f64, right: f64) -> Edges {
    Edges { top, leading: left, bottom, trailing: right }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(hid: u64, base: &str, shift: bool, command: bool, option: bool) -> ffi::KeyStroke {
        ffi::KeyStroke {
            hid,
            shift,
            control: false,
            option,
            command,
            chars_ignoring: base.to_string(),
            typed: None,
        }
    }

    #[test]
    fn named_keys_map_to_the_vocabulary() {
        assert_eq!(key_pattern(&stroke(0x51, "", false, false, false)).unwrap().key, Key::Down);
        assert_eq!(key_pattern(&stroke(0x28, "\r", false, false, false)).unwrap().key, Key::Enter);
        assert_eq!(key_pattern(&stroke(0x58, "\r", false, false, false)).unwrap().key, Key::Enter);
        assert_eq!(key_pattern(&stroke(0x29, "\u{1b}", false, false, false)).unwrap().key, Key::Escape);
    }

    #[test]
    fn command_carries_command() {
        let pattern = key_pattern(&stroke(0x09, "f", false, true, false)).unwrap();
        assert_eq!(pattern.key, Key::Char('f'));
        assert!(pattern.command);
        assert!(!pattern.is_text_input(), "a chord is never typing");
    }

    #[test]
    fn a_bare_letter_is_text_input() {
        let pattern = key_pattern(&stroke(0x04, "a", false, false, false)).unwrap();
        assert_eq!(pattern.key, Key::Char('a'));
        assert!(pattern.is_text_input());
    }

    #[test]
    fn a_lone_modifier_is_no_pattern() {
        assert!(key_pattern(&stroke(0xE1, "", true, false, false)).is_none(), "left shift alone");
        assert!(key_pattern(&stroke(0x3D, "", false, false, false)).is_none(), "F4 is silent");
    }

    #[test]
    fn insert_is_named() {
        assert_eq!(key_pattern(&stroke(0x49, "", false, false, false)).unwrap().key, Key::Insert);
    }

    #[test]
    fn the_base_char_lowers_and_option_rides() {
        let pattern = key_pattern(&stroke(0x04, "A", true, false, true)).unwrap();
        assert_eq!(pattern.key, Key::Char('a'), "shift does not change the key's identity");
        assert!(pattern.option);
    }
}
