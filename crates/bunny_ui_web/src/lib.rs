//! The web shell — hand-written wasm FFI, no bindgen, no dependencies.
//!
//! The same premise as every other shell: the engine owns layout and
//! state; the platform delivers events and presents frames. Here the
//! platform is a small `glue.js` written by us: it forwards DOM events
//! into the exports below and applies what the imports hand back. This
//! is the CANVAS mode of the web premise — the display list rasterized
//! by the same `Surface` the desktop uses, blitted with `putImageData`
//! (the RGBA mirror is already in its byte order). The Dom lowering is
//! the next mode; the scene stays semantic either way.
//!
//! One frame driver: the glue's `requestAnimationFrame` plays the role
//! of the display link — armed only while an animation wants frames.
//!
//! Two glues speak this border. `glue/glue.js` instantiates the wasm
//! itself and IS the platform layer of a page we own whole. `glue/esm/`
//! is the same border as ES modules, for a page whose LOADER is someone
//! else's — wasm-bindgen's, say — and resolves an import module it does
//! not own as `import * as m from "<name>"`. That is why the modules
//! below are named as RELATIVE specifiers (`./bunny.js`, `./bunny_gpu.js`):
//! a bare name needs an import map, which a Web Worker never sees; a
//! relative one resolves beside the generated JS wherever the module is
//! evaluated, the workers a threaded build spawns included.
//!
//! The element mode has ONE shell, `glue/glue_dom.js`, behind both
//! loaders. A page we own whole loads it as its script and it
//! instantiates the wasm; a page whose loader is someone else's calls
//! the module glue's `attachDom`, which imports that same file and
//! forwards the wasm's imports to its border — so [`start_dom`] and
//! [`start_dom_hydrated`] run under wasm-bindgen with the patch applier
//! the classic page runs, and the ABI gate that file carries
//! (`apps/signin_web` is such a page). Deploy `glue_dom.js` beside
//! `bunny.js` and `bunny_gpu.js`.
#![cfg(target_arch = "wasm32")]

#[cfg(feature = "gpu")]
mod gpu;
#[cfg(feature = "gpu")]
use gpu as tier;

/// The tier that is not in this build: every door answers no and the
/// branches fold away, so the call sites read the same either way.
#[cfg(not(feature = "gpu"))]
mod tier {
    pub(crate) fn try_install(_kind: u32, _physical: (u32, u32)) -> bool { false }
    pub(crate) fn active() -> bool { false }
    pub(crate) fn teardown() {}
}

mod image;
mod text;

use std::cell::RefCell;
use std::rc::Rc;

use bunny_ui::layout::{Color, Size};
use bunny_ui::action::KeyMatch;
use bunny_ui::pacing::{Beat, FramePacer, Urgency, Verdict};
use bunny_ui::prelude::*;
#[cfg(feature = "canvas")]
use bunny_ui::raster::Surface;
use bunny_ui::runtime::Runtime;
#[cfg(feature = "gpu")]
use gpu::gl_now;
use bunny_ui::text_input::EditCommand;

pub use image::CanvasImageEngine;
pub use text::CanvasTextEngine;

#[link(wasm_import_module = "./bunny.js")]
unsafe extern "C" {
    /// The glue paints this RGBA buffer onto the canvas, whole.
    fn js_blit(pointer: *const u8, width: u32, height: u32);
    /// The focused box copied: the text goes to the platform's clipboard
    /// (`navigator.clipboard.writeText`, inside the stroke's own user
    /// gesture — the one moment a page may write it).
    fn js_clipboard_write(pointer: *const u8, len: usize);
    /// The cursor the scene wants under the pointer, told after every
    /// move: 0 arrow, 1 text, 2 pointing, 3 cell, 4 resize left-right,
    /// 5 resize up-down — the mac shell's table, in the order it asks.
    fn js_set_cursor(kind: u32);
    /// The glue schedules ONE requestAnimationFrame that calls
    /// `bunny_frame` back — the browser's display link.
    fn js_request_frame();
    /// A task woke and asks for one turn: the glue calls `bunny_wake`
    /// back, once, out of the current job. NOT the frame driver — the
    /// tick path never settles, and a task landing is exactly what a
    /// settle is for.
    fn js_request_wake();
    /// Dom mode: the glue walks this patch stream (the fixed
    /// little-endian ABI of `bunny_ui::dom::encode`) and mutates the
    /// element tree.
    fn js_apply_patches(pointer: *const u8, len: usize);
    /// Dom mode: the pixels of the rect that changed inside one canvas
    /// island — the island's box (physical size, the canvas's), then
    /// the rect's place and size inside it; `pointer` holds the rect's
    /// pixels, straight RGBA, row by row.
    fn js_island_rect(
        id: u32,
        pointer: *const u8,
        width: u32,
        height: u32,
        x: u32,
        y: u32,
        dirty_width: u32,
        dirty_height: u32,
    );
    /// A panic, on its way to the console. Without it a wasm abort is one
    /// line of `unreachable` and a stack of numbers.
    fn js_panic(pointer: *const u8, len: usize);
    /// The page's clock, in milliseconds (`performance.now`) — the stage
    /// timers read it when a page asks for the table (`?stats`).
    fn js_now() -> f64;
    #[cfg(feature = "canvas")]
    fn js_viewport_width() -> f64;
    #[cfg(feature = "canvas")]
    fn js_viewport_height() -> f64;
    #[cfg(feature = "canvas")]
    fn js_viewport_scale() -> f64;
    /// The host overlay, in three verbs — the mac's `host_place` and
    /// `host_sweep` discipline with the glue holding the elements
    /// (`docs/video.md`). `begin` opens a pass; `video` places one
    /// `<video>` by the host's path: the box `(x, y, width, height)`
    /// and the window the clip lets through, box-local — logical
    /// points, which on this page are CSS pixels. The element mounts
    /// on first sight, keeps its playback while the handle is the
    /// same, and hides — never unmounts — when the window is empty.
    /// `flags` is bit 0 mirrored, bit 1 cover. `end` sweeps whatever
    /// the pass did not touch: the host left the scene, its element
    /// goes with it. The canvas shell's verbs: the element lowering
    /// mounts a video as an element of its own and never speaks them.
    #[cfg(feature = "canvas")]
    fn js_host_begin();
    #[cfg(feature = "canvas")]
    fn js_host_video(
        pointer: *const u8,
        len: usize,
        stream: u32,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        window_x: f64,
        window_y: f64,
        window_width: f64,
        window_height: f64,
        flags: u32,
        radius: f64,
    );
    #[cfg(feature = "canvas")]
    fn js_host_end();
}

// MARK: - The stage table, read from the page

thread_local! {
    /// The last frame table a page took — read one number at a time
    /// through the exports below, because a struct does not cross the
    /// border.
    static LAST_STATS: std::cell::Cell<bunny_ui::stats::FrameStats> =
        const { std::cell::Cell::new(bunny_ui::stats::FrameStats::new()) };
}

fn now_ms() -> f64 {
    unsafe { js_now() }
}

/// Installs the page's clock on the stage timers. Off by default: a
/// timer without a clock is one branch.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_stats_enable() {
    bunny_ui::stats::set_clock(Some(now_ms));
}

/// Takes the table accumulated since the last take, for the stage and
/// counter reads that follow.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_stats_take() {
    LAST_STATS.with(|last| last.set(bunny_ui::stats::take()));
}

/// Milliseconds of one stage in the taken table, by the stage's index
/// in [`bunny_ui::stats::Stage`].
#[unsafe(no_mangle)]
pub extern "C" fn bunny_stats_stage(stage: u32) -> f64 {
    LAST_STATS.with(|last| last.get().stage_ms.get(stage as usize).copied().unwrap_or(0.0))
}

/// One counter of the taken table: 0 body passes, 1 layout passes, 2
/// display commands, 3 nodes built, 4 nodes visited, 5 subtrees
/// reused, 6 patches, 7 wire bytes, 8 measure hits, 9 measure misses,
/// 10 assemblies, 11 entries indexed, 12 binding updates.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_stats_counter(which: u32) -> u32 {
    LAST_STATS.with(|last| {
        let stats = last.get();
        match which {
            0 => stats.body_passes,
            1 => stats.layout_passes,
            2 => stats.display_commands,
            3 => stats.capture_nodes,
            4 => stats.diff_visited,
            5 => stats.diff_reused,
            6 => stats.patches,
            7 => stats.encode_bytes,
            8 => stats.measure_hits,
            9 => stats.measure_misses,
            10 => stats.assemblies,
            11 => stats.entries_indexed,
            12 => stats.binding_updates,
            _ => 0,
        }
    })
}

/// The hosts of the last layout, told to the page: one `<video>` per
/// video host, placed by its box and its window, and whatever the page
/// held for a host that left is swept — every present, before the
/// pixels go up, the way the desktops place their platform views
/// first. The element sits ABOVE the canvas in the page's own order, so
/// the sequence of the two never shows; a sweep that lagged a frame
/// behind the scene would. A webview host has no tenant on this road:
/// the box stays the empty hole it always was here.
#[cfg(feature = "canvas")]
fn sync_hosts(runtime: &Runtime) {
    unsafe { js_host_begin() };
    for host in runtime.hosts() {
        let HostSpec::Video { stream, mirrored, cover, corner_radius } = &host.spec else {
            continue;
        };
        let flags = u32::from(*mirrored) | (u32::from(*cover) << 1);
        unsafe {
            js_host_video(
                host.path.as_ptr(),
                host.path.len(),
                stream.0,
                host.frame.origin.x,
                host.frame.origin.y,
                host.frame.size.width,
                host.frame.size.height,
                host.visible.origin.x,
                host.visible.origin.y,
                host.visible.size.width,
                host.visible.size.height,
                flags,
                *corner_radius,
            );
        }
    }
    unsafe { js_host_end() };
}

/// Sends a panic to the console instead of the bare `unreachable` a wasm
/// abort leaves behind. Installed once at boot, before the first frame,
/// so the first failure names itself.
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        // keep the format minimal — the allocator may be poisoned
        let message = info.to_string();
        unsafe { js_panic(message.as_ptr(), message.len()) };
    }));
}

/// What the page lends the app at boot, in either mode: the panic hook,
/// and the clipboard — the app's own handlers write it the way a field's
/// copy does, inside the gesture that clicked; a page is granted no
/// reading on demand, so the read answers nothing.
fn install_platform() {
    install_panic_hook();
    bunny_ui::clipboard::install(clipboard_write, || None);
    // a probe build keeps every text's frame: a harness tells the glyphs'
    // pixels from the rest by them
    #[cfg(feature = "probe")]
    bunny_ui::layout::record_text_frames(true);
}

/// The glue's key table, mirrored: one number per named key.
fn named_key(code: u32) -> Option<bunny_ui::action::Key> {
    use bunny_ui::action::Key;
    Some(match code {
        1 => Key::Backspace,
        2 => Key::Delete,
        3 => Key::Left,
        4 => Key::Right,
        5 => Key::Home,
        6 => Key::End,
        7 => Key::Escape,
        8 => Key::Up,
        9 => Key::Down,
        10 => Key::Enter,
        11 => Key::Tab,
        12 => Key::PageUp,
        13 => Key::PageDown,
        14 => Key::Insert,
        // the function row: `F1` to `F24` as 101 to 124
        101..=124 => Key::F((code - 100) as u8),
        _ => return None,
    })
}

/// The modifier bits the glue sends: 1 shift, 2 command, 4 option, 8
/// control — the same word for a press as for a stroke, because the
/// glue reads them from the same event fields either way.
fn held(mods: u32) -> bunny_ui::action::Modifiers {
    bunny_ui::action::Modifiers {
        shift: mods & 1 != 0,
        command: mods & 2 != 0,
        option: mods & 4 != 0,
        control: mods & 8 != 0,
    }
}

/// The modifier bits the glue sends: 1 shift, 2 command, 4 option, 8
/// control.
fn pattern(key: bunny_ui::action::Key, mods: u32) -> KeyPattern {
    KeyPattern {
        key,
        shift: mods & 1 != 0,
        command: mods & 2 != 0,
        option: mods & 4 != 0,
        control: mods & 8 != 0,
    }
}

/// One stroke, in the desktop gate's order: the focused escape hatch
/// first, then the keymap, then the field's editing vocabulary. `true`
/// = something changed and the frame is worth presenting.
fn stroke(runtime: &Runtime, pattern: KeyPattern) -> bool {
    use bunny_ui::action::Key;
    let taken = runtime.key_stroke(&pattern);
    if taken.handled {
        // a copy hands the text back for the platform's clipboard — the
        // mac shell's rule, on the road the browser allows it
        if let Some(text) = taken.text {
            clipboard_write(&text);
        }
        return true;
    }
    // a field of MANY lines owns the bare break and the bare vertical
    // arrows, before any binding — and only it: a one-line field
    // declines and the stroke walks on, so the app keeps its Enter and
    // a list keeps its arrows
    let mid_chord = !runtime.pending_chord().is_empty();
    if !mid_chord
        && pattern.is_plain()
        && let Some(command) = match pattern.key {
            Key::Enter => Some(EditCommand::Newline),
            Key::Up => Some(EditCommand::Up(pattern.shift)),
            Key::Down => Some(EditCommand::Down(pattern.shift)),
            _ => None,
        }
        && runtime.key(command).applied
    {
        return true;
    }
    // typing is never stolen by a binding — but only whoever holds the
    // keyboard AND is taking text is typing (a modal box in command
    // mode declines), and MID-CHORD the keyboard belongs to the
    // keymap: the stroke that finishes `cmd-k s` is not typing
    let typing = !mid_chord && runtime.focus_takes_text() && pattern.is_text_input();
    if !typing {
        match runtime.chord(&pattern) {
            KeyMatch::Action(action) if runtime.dispatch_action(action) => return true,
            // the stroke opened (or let go of) a sequence, or a binding
            // disabled it: it is spent, and a which-key panel may have
            // just changed
            KeyMatch::Pending | KeyMatch::Disabled => return true,
            KeyMatch::Action(_) | KeyMatch::None => {}
        }
    }
    let edit = match pattern.key {
        Key::Backspace => Some(EditCommand::Backspace),
        Key::Delete => Some(EditCommand::Delete),
        Key::Left => Some(EditCommand::Left(pattern.shift)),
        Key::Right => Some(EditCommand::Right(pattern.shift)),
        Key::Home => Some(EditCommand::Home(pattern.shift)),
        Key::End => Some(EditCommand::End(pattern.shift)),
        Key::Char('a') if pattern.command => Some(EditCommand::SelectAll),
        // cmd-c / cmd-x: the field's output goes to the platform
        Key::Char('c') if pattern.command => {
            if let Some(text) = runtime.key(EditCommand::Copy).output {
                clipboard_write(&text);
            }
            return false;
        }
        Key::Char('x') if pattern.command => {
            let cut = runtime.key(EditCommand::Cut);
            if let Some(text) = &cut.output {
                clipboard_write(text);
            }
            return cut.output.is_some();
        }
        // cmd-v is NOT an edit here: a page cannot read the clipboard on a
        // keystroke, so the text arrives through the browser's own `paste`
        // event (the glue forwards it as text) — the stroke is spent
        // without inserting, or a paste would land twice
        Key::Char('v') if pattern.command => return false,
        Key::Escape => return runtime.blur(),
        _ => None,
    };
    match edit {
        Some(edit) => runtime.key(edit).applied,
        None => false,
    }
}

/// Where the keyboard is taking text, for the glue's editable: whether a
/// field or a box holds the keyboard and takes text, and the caret.
fn note_text_caret(runtime: &Runtime) {
    let takes = runtime.focus_takes_text();
    let caret = takes
        .then(|| runtime.ime_snapshot())
        .flatten()
        .map(|snapshot| {
            let rect = snapshot.caret_rect;
            (rect.origin.x, rect.origin.y, rect.size.height)
        });
    let (x, y, height) = caret.unwrap_or((0.0, 0.0, 16.0));
    let keys = keyboard_code(runtime.focus_keyboard_type());
    TEXT_CARET.with(|slot| slot.set((takes, x, y, height, keys)));
}

/// The glue's number for the keys a field asks for — the index of its
/// `inputmode` in the glue's `INPUT_MODES`.
fn keyboard_code(keyboard: bunny_ui::text_input::KeyboardType) -> u32 {
    use bunny_ui::text_input::KeyboardType;
    match keyboard {
        KeyboardType::Text => 0,
        KeyboardType::Email => 1,
        KeyboardType::Digits => 2,
        KeyboardType::Decimal => 3,
        KeyboardType::Phone => 4,
        KeyboardType::Url => 5,
        KeyboardType::Search => 6,
    }
}

/// Hands a copied text to the page's clipboard.
fn clipboard_write(text: &str) {
    unsafe { js_clipboard_write(text.as_ptr(), text.len()) };
}

/// The cursor the scene wants under the pointer, told to the page after
/// every move — the mac shell's order: a split seam being dragged first,
/// then the box under the pointer, then the hand over anything hoverable,
/// then the arrow. The number indexes the glue's `CURSORS`: a seam is
/// CSS's `col-resize`/`row-resize`, a frame's edge its `ew`/`ns`/`nwse`/
/// `nesw-resize`.
fn point_cursor(runtime: &Runtime) {
    use bunny_ui::layout::{Axis, Cursor};
    let kind = match runtime.seam_axis() {
        Some(Axis::Horizontal) => 4,
        Some(Axis::Vertical) => 5,
        None => match runtime.hovered_cursor() {
            Some(Cursor::Text) => 1,
            Some(Cursor::Pointing) => 2,
            Some(Cursor::Cell) => 3,
            Some(Cursor::Arrow) => 0,
            Some(Cursor::ResizeLeftRight) => 6,
            Some(Cursor::ResizeUpDown) => 7,
            Some(Cursor::ResizeUpLeftDownRight) => 8,
            Some(Cursor::ResizeUpRightDownLeft) => 9,
            Some(Cursor::Grab) => 10,
            Some(Cursor::Grabbing) => 11,
            Some(Cursor::Move) => 12,
            Some(Cursor::Crosshair) => 13,
            None if runtime.interaction().hovered.is_some() => 2,
            None => 0,
        },
    };
    unsafe { js_set_cursor(kind) };
}

thread_local! {
    /// Frames that reached the page — the tier's drawable or the canvas
    /// blit — since boot.
    static FRAMES_PRESENTED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Frames that reached the page since boot: the tier's drawable, or a
/// canvas blit with damage. A harness's paint proof reads this — a frame
/// the engine built but never presented does not count, and a blank
/// canvas presents none.
pub fn frames_presented() -> u32 {
    FRAMES_PRESENTED.with(|count| count.get())
}

fn note_presented() {
    FRAMES_PRESENTED.with(|count| count.set(count.get().saturating_add(1)));
}

/// Who asked the pacer for a frame — small numbers, for a tape to name.
const ORIGIN_POINTER: u8 = 1;
const ORIGIN_WHEEL: u8 = 2;
const ORIGIN_WAKE: u8 = 3;

/// What the exports feed the shell — the web twin of the mac AppEvent.
enum Event {
    PointerMove { x: f64, y: f64, modifiers: bunny_ui::action::Modifiers },
    PointerDown { x: f64, y: f64, clicks: u8, modifiers: bunny_ui::action::Modifiers },
    PointerUp { x: f64, y: f64 },
    Wheel { x: f64, y: f64, dx: f64, dy: f64, modifiers: bunny_ui::action::Modifiers },
    /// A trackpad's pinch: `ratio` is this step's change of the span —
    /// the browser's word for it is a `wheel` with control held, or
    /// Safari's gesture events.
    Magnify { x: f64, y: f64, ratio: f64 },
    /// A press of a button past the primary one (the middle one; the
    /// secondary press is the browser's `contextmenu`).
    ButtonDown { x: f64, y: f64, button: bunny_ui::custom::PointerButton, modifiers: bunny_ui::action::Modifiers },
    /// That button lifted: the end of a drag a box may hold with it.
    ButtonUp { x: f64, y: f64, button: bunny_ui::custom::PointerButton },
    Text(String),
    /// A named key from the glue's table, with the modifier bits.
    Key(u32, u32),
    /// A character stroke (the modifiers decide whether it types or
    /// commands).
    KeyChar(char, u32),
    /// The modifier keys moved: the bits of what the hand holds now.
    Modifiers(u32),
    /// A live composition: the marked text, which replaces the last one
    /// and stays marked until the commit (`Text`) or an empty mark.
    Marked(String),
    /// The glue asks where the keyboard is taking text, so its editable
    /// stands under the caret — answered into [`TEXT_CARET`].
    TextCaret,
    /// A finger, on the phones' road: the engine's recognizer decides
    /// what it meant — a tap, a pan, a hold — so a finger never arrives
    /// as a mouse that drags. `taps` is the series the landing continues.
    TouchBegan { id: u64, x: f64, y: f64, taps: u8 },
    TouchMoved { id: u64, x: f64, y: f64 },
    TouchEnded { id: u64, x: f64, y: f64 },
    /// The browser took the finger: a press in flight fires nothing.
    TouchCancelled { id: u64 },
    /// The software keyboard covers this much of the page's bottom.
    Keyboard { overlap: f64 },
    /// The reader put the software keyboard away.
    KeyboardDismissed,
    /// One display beat: `dt` is the step the springs take (clamped),
    /// `elapsed` the wall's own seconds since the last beat — the clock
    /// a finger's hold ages by.
    Frame { dt: f64, elapsed: f64 },
    /// The platform's motion preference, at boot and on every change.
    Motion { allowed: bool },
    /// The languages the reader prefers, as the browser lists them —
    /// one comma-joined BCP-47 list, the shell's report to the runtime.
    Languages(String),
    Resize { width: f64, height: f64, scale: f64 },
    /// The browser finished decoding a registered image — measure and
    /// paint can answer for real now.
    ImageReady,
    /// The page draws itself again, whole: the GPU tier came back, and
    /// what its drawable holds is the probe it ran on the way up.
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    Repaint,
    /// A task has something to run: a fetch came back, a callback fired.
    Wake,
    /// The browser is idle: free what the frames removed.
    Idle,
    /// Probe builds: the hit table of the last layout is asked for.
    #[cfg(feature = "probe")]
    Hits,
    /// Probe builds: the test-id and text frames of the last layout are
    /// asked for.
    #[cfg(feature = "probe")]
    TestFrames,
    /// The glue's slow clock beat once — the tooltip ages, then shows.
    TooltipTick,
    /// A right press (the browser's contextmenu, default prevented).
    ContextClick { x: f64, y: f64, modifiers: bunny_ui::action::Modifiers },
    /// Dom mode: the browser's scroll observer — the element scrolled
    /// and the engine mirrors the offset (the dual ownership).
    DomScroll { id: u32, x: f64, y: f64 },
    DomViewport { id: u32, width: f64, height: f64 },
    DomBox { id: u32, width: f64, height: f64 },
    /// Dom mode: Enter in a one-line `<input>`, or the chord in a field
    /// of many lines — the field's own word to the app.
    FieldSubmit { path: String },
    /// Dom mode: the browser's focus entered or left an `<input>`.
    FieldFocus { path: String, focused: bool },
    IslandPointer { id: u32, kind: u32, x: f64, y: f64, mods: u32 },
    Action { path: String, clicks: u8 },
    /// Dom mode: the browser's input edited — value + selectionStart.
    Field { path: String, value: String, caret: usize },
}

struct Shell {
    handle: Box<dyn FnMut(Event)>,
}

thread_local! {
    static SHELL: RefCell<Option<Shell>> = const { RefCell::new(None) };
    /// Did the last press arm a drag? The element mode's glue reads it
    /// right after a press and opens its pointer-move door only then.
    static DRAG_ARMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Did the named key just dispatched find a taker? `bunny_key`
    /// answers it, so the glue keeps the browser's own meaning for a key
    /// nobody here wanted.
    static KEY_TAKEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Did the pinch just dispatched find a box that zooms? `bunny_magnify`
    /// answers it, so the glue can hand a turn of the wheel nobody zoomed
    /// back to the wheel's road.
    static MAGNIFY_TAKEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether the keyboard is taking text, the caret it would type at
    /// `(x, y, height)` in layout points of the page, and the keys its
    /// field asks for ([`keyboard_code`]) — the last answer to
    /// `bunny_text_caret`.
    static TEXT_CARET: std::cell::Cell<(bool, f64, f64, f64, u32)> =
        const { std::cell::Cell::new((false, 0.0, 0.0, 0.0, 0)) };
    /// The running click count, `(when, x, y, count)`. The browser
    /// counts on `mousedown` and NOT on `pointerdown` (which reports
    /// `detail` zero), and the glue listens on `pointerdown` so touch
    /// and pen keep working — so the shell counts, exactly like the
    /// Windows one does over its own message stream.
    static CLICK_STATE: std::cell::Cell<(f64, f64, f64, u8)> =
        const { std::cell::Cell::new((f64::NEG_INFINITY, 0.0, 0.0, 0)) };
    /// The finger's tap series — the platform counts none for a touch,
    /// so the shell does, the way the Android one does.
    static TAP_SERIES: std::cell::Cell<TapSeries> = const { std::cell::Cell::new(TapSeries::NEW) };
}

/// A series of taps: the lift the next landing continues from, `(when,
/// x, y)`, and how many taps it has counted. The phone shells' rule —
/// a landing within the window and the reach of the last lift is the
/// next tap of the same series. Pure over its state, like
/// [`count_click`].
#[derive(Clone, Copy)]
struct TapSeries {
    last_up: Option<(f64, f64, f64)>,
    count: u8,
}

impl TapSeries {
    const NEW: TapSeries = TapSeries { last_up: None, count: 0 };
    /// From the last lift to the next landing.
    const WINDOW_MS: f64 = 300.0;
    /// How far the next landing may be from the last lift, in points:
    /// a fingertip is wider than a pointer, so the reach is too.
    const REACH: f64 = 25.0;

    /// A finger landed at `(x, y)`: the series it continues, and the tap
    /// it is.
    fn down(self, x: f64, y: f64, now_ms: f64) -> (TapSeries, u8) {
        let continues = self.last_up.is_some_and(|(at, last_x, last_y)| {
            now_ms - at <= Self::WINDOW_MS && (x - last_x).hypot(y - last_y) <= Self::REACH
        });
        let count = if continues { self.count.saturating_add(1) } else { 1 };
        (TapSeries { last_up: self.last_up, count }, count)
    }

    /// The finger lifted at `(x, y)`.
    fn up(self, x: f64, y: f64, now_ms: f64) -> TapSeries {
        TapSeries { last_up: Some((now_ms, x, y)), count: self.count }
    }
}

/// How long after a press a second one is still the SAME gesture. The
/// browser exposes no system preference for it; a half second is what
/// Win32 defaults to.
const DOUBLE_CLICK_MS: f64 = 500.0;
/// How far the pointer may travel and still count as the same spot.
const CLICK_TRAVEL: f64 = 4.0;

/// The platform's click count, counted here: 1, then 2 on a second
/// press inside the window and the travel box, then 3. Pure over its
/// state, so the rule is testable without a browser.
fn count_click(state: (f64, f64, f64, u8), x: f64, y: f64, now_ms: f64) -> (f64, f64, f64, u8) {
    let (last, last_x, last_y, count) = state;
    let near = (x - last_x).abs() <= CLICK_TRAVEL && (y - last_y).abs() <= CLICK_TRAVEL;
    let clicks = if now_ms - last <= DOUBLE_CLICK_MS && near {
        count.saturating_add(1)
    } else {
        1
    };
    (now_ms, x, y, clicks)
}

fn dispatch(event: Event) {
    // Take the shell OUT of the cell for the length of the event, so the
    // borrow is released before the handler runs. A `bunny_*` export that
    // fires while this one is on the stack then finds `None` and no-ops,
    // instead of a second `borrow_mut` that aborts — and, aborting, never
    // releases the first, wedging every later call. A re-entrant event is
    // dropped, not queued; the wake path already defers off the stack, so
    // nothing on the normal road re-enters.
    let taken = SHELL.with(|slot| slot.borrow_mut().take());
    if let Some(mut shell) = taken {
        (shell.handle)(event);
        // Put it back, unless the handler booted a fresh shell in place.
        SHELL.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_none() {
                *slot = Some(shell);
            }
        });
    }
}

/// Mounts the root on the page that started the app's Rust `main`.
#[cfg(feature = "canvas")]
pub fn mount(root: impl Views + 'static) {
    // The loader attaches its imports and measures the host before it
    // calls the binary's main. These imports take no pointers.
    let (width, height, scale) = unsafe {
        (js_viewport_width(), js_viewport_height(), js_viewport_scale())
    };
    start(width, height, scale, root);
}

/// Boots the shell with the app's root view. The demo crate calls this
/// from its exported `start`; everything after travels through events.
#[cfg(feature = "canvas")]
pub fn start(width: f64, height: f64, scale: f64, root: impl Views + 'static) {
    let runtime = Runtime::new()
        .text_engine(Rc::new(CanvasTextEngine::new()))
        .image_engine(Rc::new(CanvasImageEngine::new()));
    start_with(width, height, scale, Rc::new(runtime), root);
}

/// [`start`] with the `Runtime` assembled by the caller — the door for an
/// app with an environment of its own (a keymap, host handlers, engines it
/// seeded), the twin of the desktop shells' `run_window_with`. Shared,
/// because such an app holds the runtime weakly for doors of its own, and
/// a weak handle to an allocation the shell did not take over would never
/// upgrade again. The engines are the caller's responsibility; the
/// [`CanvasTextEngine`] and [`CanvasImageEngine`] are what this page can
/// shape and decode with.
#[cfg(feature = "canvas")]
pub fn start_with(
    width: f64,
    height: f64,
    scale: f64,
    runtime: Rc<Runtime>,
    root: impl Views + 'static,
) {
    install_platform();
    // the pixel lowering presents the list and never reads it: what no pixel
    // can show is not drawn. The element lowering keeps every command
    // whatever this says — a browser scrolls what was lowered by itself
    runtime.drop_unseen();
    // a task that woke asks the page for one turn — the browser's
    // answer to the desktop's run loop source
    runtime.set_wake_hook(std::sync::Arc::new(|| unsafe { js_request_wake() }));
    // the reader's languages, when the glue sent them first: the first
    // frame is already theirs, and no frame is rebuilt for a report
    if let Some(list) = reported_languages() {
        runtime.set_system_locale(Locale::parse(&list));
    }
    let mut size = Size { width, height };
    // the surface wants an INTEGER scale (the snapping contract);
    // fractional device ratios round to the nearest whole step
    let mut scale = (scale.round() as usize).max(1);
    // a box that draws parts which TOUCH puts the shared edge on a
    // whole PIXEL — it needs the screen's scale
    runtime.set_device_scale(scale as f64);
    // the tier comes up before the first frame, and the first frame is
    // already the one the page keeps
    let physical = (
        ((size.width.round() as usize) * scale).max(1) as u32,
        ((size.height.round() as usize) * scale).max(1) as u32,
    );
    tier::try_install(0, physical);
    // stays None on the GPU road: a page presenting by GPU never
    // allocates the CPU bitmap at all
    let mut surface: Option<(Surface, usize, Color)> = None;

    // WHEN the frame an event asked for is drawn ([`bunny_ui::pacing`]). A
    // page hears as many wheel and pointer events as the device sends, and
    // several can land between two animation frames: drawn in the handler,
    // each one was a whole settle, layout and raster of a picture the next
    // one replaced before the display showed it. The glue's ONE
    // `requestAnimationFrame` is the display's beat here.
    let pacer = FramePacer::new();
    // Did this turn draw? `present` raises it; the turn's end tells the pacer.
    let drew = Rc::new(std::cell::Cell::new(false));
    let drawn = Rc::clone(&drew);

    let present = move |runtime: &Runtime,
                            root: &dyn Fn(&Runtime, Size) -> bunny_ui::layout::DisplayList,
                            size: Size,
                            scale: usize,
                            surface: &mut Option<(Surface, usize, Color)>| {
        drawn.set(true);
        let canvas = bunny_ui::theme::canvas();
        let physical =
            ((size.width.round() as usize) * scale, (size.height.round() as usize) * scale);
        let display = root(runtime, size);
        // the hosts first, as the desktops do: the page's elements over
        // the canvas follow the layout the list was built from
        sync_hosts(runtime);
        // the same display list, no Surface in the path — the frame IS
        // the drawable. A tier that could not take the frame went, and
        // the CPU takes it below
        #[cfg(feature = "gpu")]
        if tier::active()
            && tier::present_window(
                None,
                &display,
                size,
                scale,
                canvas,
                &*runtime.text(),
                &*runtime.images(),
            )
        {
            note_presented();
            if runtime.wants_frame() {
                unsafe { js_request_frame() };
            }
            return;
        }
        let stale = match &*surface {
            Some((retained, kept_scale, kept_canvas)) => {
                retained.bitmap().width() != physical.0
                    || retained.bitmap().height() != physical.1
                    || *kept_scale != scale
                    || *kept_canvas != canvas
            }
            None => true,
        };
        if stale {
            *surface = Some((Surface::new(physical.0, physical.1, scale, canvas), scale, canvas));
        }
        let (retained, _, _) = surface.as_mut().expect("surface for the frame");
        let damage = retained.frame(display, &*runtime.text(), &*runtime.images());
        if !damage.is_empty() || stale {
            let (width, height) = (retained.bitmap().width(), retained.bitmap().height());
            let rgba = retained.rgba();
            unsafe { js_blit(rgba.as_ptr(), width as u32, height as u32) };
            note_presented();
        }
        if runtime.wants_frame() {
            unsafe { js_request_frame() };
        }
    };

    let handle = Box::new(move |event: Event| {
        let full =
            |runtime: &Runtime, size: Size| runtime.display_frame(&root, size);
        let tick =
            |runtime: &Runtime, size: Size| runtime.animation_frame(&root, size);
        match event {
            // A move and a wheel can WAIT for the beat: cold, the first one
            // draws at once; warm, the beat draws ONE frame for every one
            // since the last. A key, a press and a release cannot — they
            // draw before the handler returns, as they always did.
            Event::PointerMove { x, y, modifiers } => {
                if runtime.pointer_moved(x, y, modifiers)
                    && pacer.ask(ORIGIN_POINTER, Urgency::Soon, false) == Verdict::Draw
                {
                    present(&runtime, &full, size, scale, &mut surface);
                }
                point_cursor(&runtime);
            }
            // a press and a release are discrete: they draw at once and
            // close the warm period a move may have opened — no empty
            // beats follow a click
            Event::PointerDown { x, y, clicks, modifiers } => {
                if runtime.pointer_clicked(x, y, clicks, modifiers) {
                    present(&runtime, &full, size, scale, &mut surface);
                }
                pacer.rest();
            }
            Event::PointerUp { x, y } => {
                let _ = runtime.pointer_released(x, y);
                present(&runtime, &full, size, scale, &mut surface);
                pacer.rest();
            }
            Event::ButtonUp { x, y, button } => {
                if runtime.button_released(x, y, button) {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            // A landing that changed nothing visible may still have put the
            // finger on the clock — a hold that may become a menu, a press
            // that waits to see whether the finger meant to scroll. The
            // turn's end hears `wants_frame` and keeps the beat for it.
            Event::TouchBegan { id, x, y, taps } => {
                if runtime.touch_began(id, x, y, taps) {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            // a pan is the wheel's road under a finger, and it folds into
            // the beat the way the wheel does
            Event::Magnify { x, y, ratio } => {
                // the trackpad's pinch takes the door two fingers take on
                // the touch road: the box under the point zooms
                let taken = runtime.magnify(x, y, ratio);
                MAGNIFY_TAKEN.with(|slot| slot.set(taken));
                if taken && pacer.ask(ORIGIN_POINTER, Urgency::Soon, false) == Verdict::Draw {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            Event::TouchMoved { id, x, y } => {
                if runtime.touch_moved(id, x, y)
                    && pacer.ask(ORIGIN_POINTER, Urgency::Soon, false) == Verdict::Draw
                {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            Event::TouchEnded { id, x, y } => {
                // the lift may fire; the pressed visual always clears
                let _ = runtime.touch_ended(id, x, y);
                present(&runtime, &full, size, scale, &mut surface);
            }
            Event::TouchCancelled { id } => {
                if runtime.touch_cancelled(id) {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            Event::Keyboard { overlap } => {
                // the root lays itself out above the keys, as on the phones
                runtime.set_keyboard_inset(overlap);
                if runtime.needs_frame() {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            Event::KeyboardDismissed => {
                // the phones' rule: the keys going away lets the field go
                if runtime.blur() {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            Event::Wheel { x, y, dx, dy, modifiers } => {
                // browser deltas are the OPPOSITE of the engine's
                // convention (positive reveals content above) — the
                // sign flips here, once. The page says no gesture phase:
                // every turn is a step
                if runtime.wheel_with(x, y, -dx, -dy, modifiers, bunny_ui::custom::WheelPhase::Changed)
                    && pacer.ask(ORIGIN_WHEEL, Urgency::Soon, false) == Verdict::Draw
                {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            Event::Text(text) => {
                if runtime.key(EditCommand::Insert(text)).applied {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            Event::Marked(text) => {
                // the caret stands at the composition's end, the way
                // every input system leaves it while the reader types
                let caret = text.encode_utf16().count();
                if runtime.key(EditCommand::SetMarked { text, caret_utf16: (caret, 0) }).applied {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            Event::TextCaret => note_text_caret(&runtime),
            Event::KeyChar(character, mods) => {
                if stroke(&runtime, pattern(bunny_ui::action::Key::Char(character.to_ascii_lowercase()), mods)) {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            Event::Key(code, mods) => {
                let Some(key) = named_key(code) else {
                    return;
                };
                if stroke(&runtime, pattern(key, mods)) {
                    KEY_TAKEN.with(|taken| taken.set(true));
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            Event::Frame { dt, elapsed } => {
                // The beat is also where the events that could wait are
                // drawn: ONE settled frame for every wheel, move and wake
                // since the last beat. It carries the tick too, so the
                // springs lose nothing — and a finger whose meaning the
                // clock decided (a hold that became a press or a menu)
                // reached the app, so that frame settles like a press does.
                let moved = runtime.tick_clocked(dt, elapsed);
                if pacer.beat(false) == Beat::Draw || moved.input {
                    present(&runtime, &full, size, scale, &mut surface);
                } else if moved.any() {
                    present(&runtime, &tick, size, scale, &mut surface);
                }
            }
            Event::Resize { width, height, scale: ratio } => {
                size = Size { width, height };
                scale = (ratio.round() as usize).max(1);
                runtime.set_device_scale(scale as f64);
                present(&runtime, &full, size, scale, &mut surface);
            }
            Event::TooltipTick => {
                // the same slow beat ages a sequence in the air: two
                // ticks and `cmd-k` lets the keyboard go — and the
                // wheel's latch: two ticks with no wheel end the gesture,
                // and an overlay thumb goes with it
                let unlatched = runtime.wheel_tick();
                if runtime.tooltip_tick() | runtime.chord_tick() | unlatched {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            Event::ContextClick { x, y, modifiers } => {
                // the box under the pointer hears it first
                if runtime.button_pressed(x, y, bunny_ui::custom::PointerButton::Secondary, modifiers) {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            Event::ButtonDown { x, y, button, modifiers } => {
                if runtime.button_pressed(x, y, button, modifiers) {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            Event::Modifiers(mods) => {
                if runtime.modifiers_changed(held(mods)).present {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            // the canvas shell drives every animation itself, so the
            // reader's preference is the whole switch
            Event::Motion { allowed } => {
                runtime.set_reduce_motion(!allowed);
                if runtime.wants_frame() {
                    unsafe { js_request_frame() };
                }
            }
            // the reader's languages moved: the environment follows, and
            // the frame that follows rebuilds the retention once
            Event::Languages(list) => {
                if runtime.set_system_locale(Locale::parse(&list)) && runtime.wants_frame() {
                    unsafe { js_request_frame() };
                }
            }
            Event::ImageReady => {
                // the layout reflows around the fresh intrinsic size and
                // the paint asks the engine again — one full frame, settle
                // included
                present(&runtime, &full, size, scale, &mut surface);
            }
            Event::Repaint => present(&runtime, &full, size, scale, &mut surface),
            Event::Idle => {
                // the page is idle: free what the frames removed
                runtime.collect_garbage();
            }
            #[cfg(feature = "probe")]
            Event::Hits => probe_hits(&runtime),
            #[cfg(feature = "probe")]
            Event::TestFrames => probe_test_frames(&runtime),
            Event::Wake => {
                // The work always lands: the tasks are polled. The FRAME is
                // for a turn that changed something. Most wakes change
                // nothing — a poll that found no news, a sleeper that went
                // back to sleep — and a page with a few of those mounted
                // drew whole frames of what was already on screen. A turn
                // that did change something folds into the beat like a
                // wheel does: a stream of results is one frame a beat.
                runtime.poll_tasks();
                if runtime.needs_frame()
                    && pacer.ask(ORIGIN_WAKE, Urgency::Soon, false) == Verdict::Draw
                {
                    present(&runtime, &full, size, scale, &mut surface);
                }
            }
            // Dom-mode traffic — this shell rasterizes, nothing to do
            Event::DomScroll { .. }
            | Event::DomViewport { .. }
            | Event::DomBox { .. }
            | Event::IslandPointer { .. }
            | Event::Action { .. }
            | Event::Field { .. }
            | Event::FieldSubmit { .. }
            | Event::FieldFocus { .. } => {}
        }
        // A frame went up, whoever asked: the asks it carried are served.
        if drew.replace(false) {
            pacer.drew();
        }
        // The beat runs while a spring, a sleeper or a warm period wants it.
        // `present` re-arms it for the first two; a turn that did not draw —
        // an event that waits, a wake with no news — still has to, and the
        // pacer hears whether a beat is coming at all: while one is, an
        // event that can wait is never drawn cold.
        let beating = pacer.warm() || runtime.wants_frame();
        if beating {
            unsafe { js_request_frame() };
        }
        pacer.set_beating(beating);
    });
    SHELL.with(|slot| {
        *slot.borrow_mut() = Some(Shell { handle });
    });
    dispatch(Event::Resize { width, height, scale: scale as f64 });
}

/// Boots the DOM mode: the same scene lowers to element patches and
/// the browser renders at home — native text selection, momentum
/// scroll, the platform's own input. The engine never ticks springs
/// here (reduce-motion on): animation specs lower to CSS transitions
/// and programmatic scrolls ride `scroll-behavior`, so the browser
/// animates while the engine stays event-driven.
///
/// The page reaches this through an entry of its own: the export
/// `glue_dom.js` calls on a page it loads (`start_dom` unless the page
/// names another), or the closure the page hands the module glue's
/// `attachDom` where another loader made the instance.
pub fn start_dom(width: f64, height: f64, scale: f64, root: impl Views + 'static) {
    start_dom_with(width, height, scale, false, root)
}

/// [`start_dom`] over a page the BUILD already painted: the runtime
/// adopts the served elements as its retained truth, and the first
/// frame says nothing — only the islands blit their first pixels.
pub fn start_dom_hydrated(width: f64, height: f64, scale: f64, root: impl Views + 'static) {
    start_dom_with(width, height, scale, true, root)
}

fn start_dom_with(
    width: f64,
    height: f64,
    scale: f64,
    hydrate: bool,
    root: impl Views + 'static,
) {
    install_platform();
    let runtime = Runtime::new()
        .text_engine(Rc::new(CanvasTextEngine::new()))
        .image_engine(Rc::new(CanvasImageEngine::new()));
    // a task that woke asks the page for one turn — the browser's
    // answer to the desktop's run loop source
    runtime.set_wake_hook(std::sync::Arc::new(|| unsafe { js_request_wake() }));
    // the browser animates the SPRINGS (a spec lowers to a CSS
    // transition, a programmatic scroll rides `scroll-behavior`), so ours
    // stay silent. The loop clocks are the motion nothing else drives —
    // they start silent too, and the page turns them on through
    // `bunny_set_motion` once it has asked the platform whether motion is
    // welcome here.
    runtime.set_motion(true, true);
    // the languages the glue sent before the start — the served page's
    // own when it hydrates, so the adopt runs in the language the page
    // was built in; the reader's otherwise
    if let Some(list) = reported_languages() {
        runtime.set_system_locale(Locale::parse(&list));
    }
    // and the language the page itself chose before the start, over them
    settle_locale_choice(&runtime);
    // one context for every island on the page. A canvas per island
    // would hit the browser's context ceiling, and an island that
    // claimed webgl2 could never take putImageData back when the
    // context is lost — the element itself keeps its 2d road.
    tier::try_install(1, (1, 1));
    let mut size = Size { width, height };
    let scale = (scale.round() as usize).max(1);
    if hydrate {
        // the page shipped painted: adopt it, and let the first frame
        // agree in silence
        runtime.dom_adopt(&root, size);
    }

    // patches first, then any island whose pixels changed — the
    // element exists before its bitmap arrives
    fn present(runtime: &Runtime, patches: Vec<bunny_ui::dom::DomPatch>, scale: usize) {
        if !patches.is_empty() {
            let bytes = bunny_ui::dom::encode(&patches);
            unsafe { js_apply_patches(bytes.as_ptr(), bytes.len()) };
        }
        #[cfg(all(feature = "canvas", feature = "gpu"))]
        if tier::active() {
            // the dirty marks are CONSUMED by whichever road reads
            // them, so the branch is here and never inside the loop
            let mut lists = runtime.dom_island_lists(scale);
            // one backing resize per distinct SIZE, not per island
            lists.sort_by_key(|island| (island.width, island.height));
            for island in lists {
                let physical = (island.width as u32, island.height as u32);
                let size = bunny_ui::layout::Size {
                    width: island.width as f64 / scale as f64,
                    height: island.height as f64 / scale as f64,
                };
                tier::present_window(
                    Some((island.id, physical)),
                    &island.display,
                    size,
                    scale,
                    // an island sits OVER the page's own elements: it
                    // clears to nothing, never to the theme's canvas
                    Color::rgba(0, 0, 0, 0),
                    &*runtime.text(),
                    &*runtime.images(),
                );
            }
            return;
        }
        #[cfg(feature = "canvas")]
        for island in runtime.dom_islands(scale) {
            let (x, y, dirty_width, dirty_height) = island.dirty;
            unsafe {
                js_island_rect(
                    island.id,
                    island.rgba.as_ptr(),
                    island.width as u32,
                    island.height as u32,
                    x,
                    y,
                    dirty_width,
                    dirty_height,
                );
            }
        }
        #[cfg(not(feature = "canvas"))]
        let _ = scale;
    }

    let handle = Box::new(move |event: Event| {
        match event {
            Event::PointerDown { x, y, clicks, modifiers } => {
                let _ = runtime.pointer_clicked(x, y, clicks, modifiers);
                // the glue asks this next: a press on a drag source is
                // the ONLY thing that opens the move door in this mode
                DRAG_ARMED.with(|armed| armed.set(runtime.drag_armed()));
                present(&runtime, runtime.dom_frame(&root, size), scale);
            }
            Event::PointerUp { x, y } => {
                let _ = runtime.pointer_released(x, y);
                DRAG_ARMED.with(|armed| armed.set(false));
                present(&runtime, runtime.dom_frame(&root, size), scale);
            }
            Event::ButtonUp { x, y, button } => {
                if runtime.button_released(x, y, button) {
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
            }
            Event::DomScroll { id, x, y } => {
                // the browser moved: the offset folds into the engine
                // AND the retained scene (the diff meets its own echo),
                // and the region's window body re-runs
                runtime.dom_scrolled(id, x, y);
                present(&runtime, runtime.dom_frame(&root, size), scale);
            }
            Event::DomViewport { id, width, height } => {
                // stored for the next window math — no frame of its own
                runtime.set_dom_viewport(id, width, height);
            }
            Event::DomBox { id, width, height } => {
                // a flexible island's real box — news re-measures the
                // island against it; an echo costs nothing
                if runtime.dom_island_box(id, width, height) {
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
            }
            Event::IslandPointer { id, kind, x, y, mods } => {
                // the canvas's own coordinates, routed to the app's
                // box under the point — the pixels follow its answer
                if runtime.dom_island_pointer(id, kind, x, y, held(mods)) {
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
            }
            Event::Action { path, clicks } => {
                // the browser resolved the press; the engine runs the
                // handler and the frame follows
                runtime.dom_action(&path, clicks);
                present(&runtime, runtime.dom_frame(&root, size), scale);
            }
            Event::Field { path, value, caret } => {
                if runtime.sync_field(&path, &value, caret) {
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
            }
            Event::FieldSubmit { path } => {
                // the browser owns the box; the stroke that is the
                // field's word to the app crosses by the field's name
                if runtime.dom_submit(&path) {
                    KEY_TAKEN.with(|taken| taken.set(true));
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
            }
            Event::FieldFocus { path, focused } => {
                // where the keyboard is, as the browser decided it
                if runtime.dom_field_focus(&path, focused) {
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
            }
            Event::Resize { width, height, .. } => {
                size = Size { width, height };
                present(&runtime, runtime.dom_frame(&root, size), scale);
            }
            Event::TooltipTick => {
                // the same slow beat ages a sequence in the air: two
                // ticks and `cmd-k` lets the keyboard go — and the
                // wheel's latch: two ticks with no wheel end the gesture,
                // and an overlay thumb goes with it
                let unlatched = runtime.wheel_tick();
                if runtime.tooltip_tick() | runtime.chord_tick() | unlatched {
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
            }
            Event::ContextClick { x, y, modifiers } => {
                if runtime.button_pressed(x, y, bunny_ui::custom::PointerButton::Secondary, modifiers) {
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
            }
            Event::ImageReady | Event::Wake | Event::Repaint => {
                // a language the page chose since the last turn is the
                // environment's before the bodies run
                settle_locale_choice(&runtime);
                // geometry reflows around the fresh intrinsic size (or
                // around what a task just wrote); the <img> elements
                // themselves paint on their own
                present(&runtime, runtime.dom_frame(&root, size), scale);
            }
            Event::Key(code, mods) => {
                // the browser owns the <input>s here; the strokes that
                // matter to US are the focused island's and the
                // keymap's (Escape dismisses a popover through it)
                let Some(key) = named_key(code) else {
                    return;
                };
                if stroke(&runtime, pattern(key, mods)) {
                    KEY_TAKEN.with(|taken| taken.set(true));
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
            }
            Event::KeyChar(character, mods) => {
                if stroke(&runtime, pattern(bunny_ui::action::Key::Char(character.to_ascii_lowercase()), mods)) {
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
            }
            Event::Text(text) => {
                // a focused island types through the same door the
                // desktop uses; a field's text never comes this way
                // (the <input> owns it and syncs through bunny_field)
                if runtime.key(EditCommand::Insert(text)).applied {
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
            }
            Event::Marked(text) => {
                let caret = text.encode_utf16().count();
                if runtime.key(EditCommand::SetMarked { text, caret_utf16: (caret, 0) }).applied {
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
            }
            Event::TextCaret => note_text_caret(&runtime),
            // a pointer MOVE reaches us in this mode only between a
            // press that armed a drag and its release (the glue opens
            // the door and closes it) — so a drag works here too and
            // the zero-patch hover stays untouched, by construction
            Event::PointerMove { x, y, modifiers } => {
                if runtime.pointer_moved(x, y, modifiers) {
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
                DRAG_ARMED.with(|armed| armed.set(runtime.drag_armed()));
            }
            Event::Modifiers(mods) => {
                if runtime.modifiers_changed(held(mods)).present {
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
            }
            // The reader's own answer about motion. Springs stay the
            // browser's; the loops are ours, so they follow this.
            Event::Motion { allowed } => {
                runtime.set_motion(true, !allowed);
                if runtime.wants_frame() {
                    unsafe { js_request_frame() };
                }
            }
            // the reader's languages moved: the environment follows, the
            // bodies that read it run again, and the diff patches the words
            Event::Languages(list) => {
                if runtime.set_system_locale(Locale::parse(&list)) && runtime.wants_frame() {
                    unsafe { js_request_frame() };
                }
            }
            // A loop step: the clocks advance and the live boxes
            // repaint on their own canvases. The scene is untouched —
            // no body, no patch, no settle — which is what lets a
            // decoration tick beside real elements without the page
            // re-laying itself out around it.
            Event::Frame { dt, .. } => {
                let moved = runtime.tick(dt);
                if moved.islands {
                    #[cfg(feature = "canvas")]
                    for island in runtime.dom_islands(scale) {
                        let (x, y, dirty_width, dirty_height) = island.dirty;
                        unsafe {
                            js_island_rect(
                                island.id,
                                island.rgba.as_ptr(),
                                island.width as u32,
                                island.height as u32,
                                x,
                                y,
                                dirty_width,
                                dirty_height,
                            );
                        }
                    }
                }
                // a scene that moved is a real frame — but in this mode
                // only the clocks tick, so this is the rare road
                if moved.scene {
                    present(&runtime, runtime.dom_frame(&root, size), scale);
                }
                if runtime.wants_frame() {
                    unsafe { js_request_frame() };
                }
            }
            Event::Idle => {
                // the page is idle: free what the frames removed
                runtime.collect_garbage();
            }
            #[cfg(feature = "probe")]
            Event::Hits => probe_hits(&runtime),
            #[cfg(feature = "probe")]
            Event::TestFrames => probe_test_frames(&runtime),
            // hover, wheel and the rest belong to the browser in this
            // mode — nothing to do on our side of the border
            _ => {}
        }
    });
    SHELL.with(|slot| {
        *slot.borrow_mut() = Some(Shell { handle });
    });
    dispatch(Event::Resize { width, height, scale: 1.0 });
}

// MARK: - Exports (the glue's side of the border)

/// The glue asks for wasm memory to write a UTF-8 string into; the
/// receiving export takes the ownership back — no free needed.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_alloc(len: usize) -> *mut u8 {
    let mut buffer = Vec::<u8>::with_capacity(len.max(1));
    let pointer = buffer.as_mut_ptr();
    std::mem::forget(buffer);
    pointer
}

#[unsafe(no_mangle)]
pub extern "C" fn bunny_text(pointer: *mut u8, len: usize) {
    let text = unsafe { String::from_raw_parts(pointer, len, len.max(1)) };
    dispatch(Event::Text(text));
}

/// A live composition — the marked text, UTF-8 through the same
/// allocator road as `bunny_text`. An empty one cancels the mark; the
/// commit is `bunny_text`, which replaces what is marked.
///
/// The canvas owns no editable element, so without this the browser had
/// nothing to compose into: Latin typing, dead keys and AltGr arrive by
/// `keydown` as text, and an input method that commits through
/// `compositionend` — every CJK reader's — produced nothing at all.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_marked(pointer: *mut u8, len: usize) {
    let text = unsafe { String::from_raw_parts(pointer, len, len.max(1)) };
    dispatch(Event::Marked(text));
}

/// Is the keyboard taking text right now? 1 = a field or a box that
/// takes text holds it. The glue asks after the input that could move
/// the keyboard, and keeps its editable focused — and standing under the
/// caret, so the input method's candidates open there — exactly while
/// this says yes. The caret is `bunny_caret_x`, `_y` and `_height`.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_text_caret() -> u32 {
    dispatch(Event::TextCaret);
    TEXT_CARET.with(|slot| slot.get().0) as u32
}

/// The caret's left edge, layout points from the page's own box.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_caret_x() -> f64 {
    TEXT_CARET.with(|slot| slot.get().1)
}

/// The caret's top, layout points from the page's own box.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_caret_y() -> f64 {
    TEXT_CARET.with(|slot| slot.get().2)
}

/// The caret's height, layout points.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_caret_height() -> f64 {
    TEXT_CARET.with(|slot| slot.get().3)
}

/// The keys the field holding the keyboard asks a software keyboard for
/// (`TextField::keyboard_type`): 0 letters, 1 an email, 2 digits, 3 a
/// decimal, 4 a phone, 5 a web address, 6 a search — the index of the
/// editable's `inputmode` in the glue's `INPUT_MODES`. Read with the caret,
/// after `bunny_text_caret`.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_caret_keyboard() -> u32 {
    TEXT_CARET.with(|slot| slot.get().4)
}

/// `mods` is the same four bits a press and a stroke carry: 1 shift,
/// 2 command, 4 option, 8 control. A move says what the hand HOLDS, so
/// a box can offer a command-click before the hand commits to it.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_pointer_move(x: f64, y: f64, mods: u32) {
    dispatch(Event::PointerMove { x, y, modifiers: held(mods) });
}

/// One beat of the glue's slow clock: the tooltip ages, then shows.
/// The glue arms two of these after a pointer settles, and after a
/// wheel (the second one ends the scroll gesture) — the runtime no-ops
/// the strays.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_tooltip_tick() {
    dispatch(Event::TooltipTick);
}

/// Did the last press arm a drag? The element mode's glue asks this
/// to decide whether to listen for moves at all.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_drag_armed() -> u32 {
    DRAG_ARMED.with(|armed| armed.get() as u32)
}

/// The browser's contextmenu, default prevented by the glue — the
/// secondary press, with the modifier bits (an older glue sends none).
#[unsafe(no_mangle)]
pub extern "C" fn bunny_context_click(x: f64, y: f64, mods: u32) {
    dispatch(Event::ContextClick { x, y, modifiers: held(mods) });
}

#[unsafe(no_mangle)]
pub extern "C" fn bunny_pointer_down(x: f64, y: f64, time_ms: f64, button: u32, mods: u32) {
    // the glue hands the event's own timestamp and which button it was;
    // the count is the shell's to keep, because `pointerdown` carries
    // no count of its own. Only the PRIMARY button counts and presses,
    // the way AppKit and Win32 have it: a right press is no left one,
    // and a right press between two left ones must not turn the second
    // into a double.
    match button {
        0 => {
            let next = CLICK_STATE.with(|state| {
                let next = count_click(state.get(), x, y, time_ms);
                state.set(next);
                next
            });
            dispatch(Event::PointerDown { x, y, clicks: next.3, modifiers: held(mods) });
        }
        // the wheel pressed: the box's middle press, never a left one
        1 => dispatch(Event::ButtonDown {
            x,
            y,
            button: bunny_ui::custom::PointerButton::Middle,
            modifiers: held(mods),
        }),
        // the secondary press arrives by `contextmenu`, the browser's own
        // word for it; a mouse's back and forward say nothing yet
        _ => {}
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn bunny_pointer_up(x: f64, y: f64) {
    dispatch(Event::PointerUp { x, y });
}

/// A button past the primary one lifted — `button` is the event's own
/// number (1 the middle, 2 the secondary). A glue that predates this
/// door sends every lift to [`bunny_pointer_up`], as it always did.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_button_up(x: f64, y: f64, button: u32) {
    let button = match button {
        1 => bunny_ui::custom::PointerButton::Middle,
        2 => bunny_ui::custom::PointerButton::Secondary,
        _ => return,
    };
    dispatch(Event::ButtonUp { x, y, button });
}

/// One wheel event in the browser's own deltas, with the modifier bits
/// (an older glue sends none).
#[unsafe(no_mangle)]
pub extern "C" fn bunny_wheel(x: f64, y: f64, dx: f64, dy: f64, mods: u32) {
    dispatch(Event::Wheel { x, y, dx, dy, modifiers: held(mods) });
}

/// A trackpad's pinch over the page, in layout points of the page's own
/// box: `ratio` is the step's change of the span between the fingers —
/// 2 for twice as far apart, ½ for half. The box under the point hears it
/// as [`bunny_ui::custom::ElementEvent::Magnify`], as two fingers on a
/// phone's screen and a mac's trackpad are heard.
///
/// Answers 1 when a box zoomed. A browser says a trackpad's pinch as a
/// turn of the wheel with control held, and so does a control-turn of a
/// mouse's wheel: the glue hands a turn nobody zoomed to the wheel's
/// road, where it went before there was this door.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_magnify(x: f64, y: f64, ratio: f64) -> u32 {
    MAGNIFY_TAKEN.with(|taken| taken.set(false));
    if ratio.is_finite() && ratio > 0.0 {
        dispatch(Event::Magnify { x, y, ratio });
    }
    MAGNIFY_TAKEN.with(|taken| taken.get()) as u32
}

/// A finger on the page, in layout points of the page's own box —
/// `phase` 0 landed, 1 moved, 2 lifted, 3 taken by the browser; `id`
/// names the finger for its life (the pointer's own id); `time_ms` is
/// the event's timestamp; `primary` says it is the gesture's first
/// finger, the one a tap series follows (a second finger is a zoom's,
/// and counts one).
///
/// The glue sends a finger here and never down the pointer's road when
/// the wasm has this door: the recognizer the phone shells feed decides
/// what the touch meant, and the content slides under a pan and flings
/// on after the lift. A mouse and a pen keep the pointer's road.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_touch(phase: u32, id: u32, x: f64, y: f64, time_ms: f64, primary: u32) {
    let id = u64::from(id);
    let primary = primary != 0;
    match phase {
        0 => {
            let taps = if primary {
                TAP_SERIES.with(|series| {
                    let (next, taps) = series.get().down(x, y, time_ms);
                    series.set(next);
                    taps
                })
            } else {
                1
            };
            dispatch(Event::TouchBegan { id, x, y, taps });
        }
        1 => dispatch(Event::TouchMoved { id, x, y }),
        2 => {
            if primary {
                TAP_SERIES.with(|series| series.set(series.get().up(x, y, time_ms)));
            }
            dispatch(Event::TouchEnded { id, x, y });
        }
        _ => {
            // the browser took the touch back: the series ends with it
            if primary {
                TAP_SERIES.with(|series| series.set(TapSeries::NEW));
            }
            dispatch(Event::TouchCancelled { id });
        }
    }
}

/// The software keyboard covers `overlap` layout points of the page's
/// bottom, 0 when it hides — the glue reads it off the browser's visual
/// viewport, which shrinks under the keys while the page keeps its size.
/// The root lays itself out above them, the way the phone shells have it.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_keyboard(overlap: f64) {
    dispatch(Event::Keyboard { overlap });
}

/// The reader put the software keyboard away while a field held it —
/// iOS's Done, Android's back key. The field lets the keyboard go, as on
/// the phones: a field that kept it would raise the keys again at the
/// next tap anywhere.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_keyboard_dismissed() {
    dispatch(Event::KeyboardDismissed);
}

/// One named key: `code` from the glue's table (mirrored in
/// [`named_key`]), `mods` as the bit flags 1 shift, 2 command, 4
/// option, 8 control.
///
/// Answers 1 when the stroke found a taker — a binding fired, a
/// sequence moved, a focused box or field used it. The function row is
/// the browser's as much as the page's: F5 reloads, F11 fills the
/// screen, F12 opens the tools. The glue prevents those defaults only
/// for a key the app took, so a page that binds F12 keeps it and a page
/// that binds nothing still reloads.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_key(code: u32, mods: u32) -> u32 {
    KEY_TAKEN.with(|taken| taken.set(false));
    dispatch(Event::Key(code, mods));
    KEY_TAKEN.with(|taken| taken.get()) as u32
}

/// One character stroke — the code point plus the same modifier bits.
/// Plain typing does NOT come through here: it is text (`bunny_text`),
/// so a composition and a paste take the same road.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_key_char(code_point: u32, mods: u32) {
    if let Some(character) = char::from_u32(code_point) {
        dispatch(Event::KeyChar(character, mods));
    }
}

/// The modifier keys moved — `mods` in the same bits a stroke carries,
/// read from the `keydown` or `keyup` of the modifier itself. The glue
/// calls it only when this export exists, so a page and a wasm of
/// different ages still agree.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_modifiers(mods: u32) {
    dispatch(Event::Modifiers(mods));
}

/// One display beat, `dt` the seconds since the last one by the page's
/// own clock. The springs step by it clamped, so a page that stalled
/// never throws one across the screen; a finger's hold ages by it as it
/// came, so half a second of finger is half a second however slowly the
/// scene draws.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_frame(dt: f64) {
    dispatch(Event::Frame { dt: dt.clamp(0.0, 1.0 / 30.0), elapsed: dt.max(0.0) });
}

#[unsafe(no_mangle)]
pub extern "C" fn bunny_resize(width: f64, height: f64, scale: f64) {
    dispatch(Event::Resize { width, height, scale });
}

/// Dom mode: a scroll element moved (by finger, wheel or momentum) —
/// reported by element id, in logical px.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_dom_scroll(id: u32, x: f64, y: f64) {
    dispatch(Event::DomScroll { id, x, y });
}

/// The browser decoded a registered image (the async half of the
/// image engine) — the shell repaints so measure and paint see it.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_image_ready(_key_hi: u32, _key_lo: u32) {
    dispatch(Event::ImageReady);
}

/// A task is ready to run: the app's own callback (a fetch that came
/// back, a socket message) sent on a channel, and the glue delivers
/// this out of that job. The turn drains the queue on its way.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_wake() {
    dispatch(Event::Wake);
}

/// The page is idle: the glue calls this after a batch that removed
/// elements, when the browser has nothing else to do, and the engine
/// frees the subtrees it kept — off the clock between a click and its
/// paint.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_idle() {
    dispatch(Event::Idle);
}

#[cfg(feature = "probe")]
thread_local! {
    /// The probe's last answer, kept until the page reads it.
    static PROBE: RefCell<String> = const { RefCell::new(String::new()) };
}

/// The hit rectangles of the last layout and the islands' frames, as
/// JSON, for a runner that has no elements to click — the probe's
/// answer, written where [`bunny_hits_json`] reads it.
#[cfg(feature = "probe")]
fn probe_hits(runtime: &Runtime) {
    let mut json = String::from("{\"hits\":[");
    for (index, (path, rect)) in runtime.hits_snapshot().iter().enumerate() {
        if index > 0 {
            json.push(',');
        }
        json.push_str(&format!(
            "{{\"path\":\"{}\",\"x\":{},\"y\":{},\"w\":{},\"h\":{}}}",
            path.replace('\\', "\\\\").replace('"', "\\\""),
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height
        ));
    }
    json.push_str("],\"islandHits\":[");
    for (index, (island, path, rect)) in runtime.island_hits_snapshot().iter().enumerate() {
        if index > 0 {
            json.push(',');
        }
        json.push_str(&format!(
            "{{\"island\":{island},\"path\":\"{}\",\"x\":{},\"y\":{},\"w\":{},\"h\":{}}}",
            path.replace('\\', "\\\\").replace('"', "\\\""),
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height
        ));
    }
    json.push_str("],\"islands\":[");
    for (index, (id, x, y, w, h)) in runtime.island_frames().iter().enumerate() {
        if index > 0 {
            json.push(',');
        }
        json.push_str(&format!("{{\"id\":{id},\"x\":{x},\"y\":{y},\"w\":{w},\"h\":{h}}}"));
    }
    json.push_str("]}");
    PROBE.with(|probe| *probe.borrow_mut() = json);
}

/// Probe builds only: fills the hit table of the last layout as JSON
/// and returns its length; [`bunny_probe_ptr`] is where it starts.
#[cfg(feature = "probe")]
#[unsafe(no_mangle)]
pub extern "C" fn bunny_hits_json() -> u32 {
    dispatch(Event::Hits);
    PROBE.with(|probe| probe.borrow().len() as u32)
}

/// The frames of the last layout a harness compares against another
/// renderer, as JSON: every view a `.test_id(…)` names and every text,
/// in the window's coordinates — the probe's answer, written where
/// [`bunny_probe_ptr`] reads it.
#[cfg(feature = "probe")]
fn probe_test_frames(runtime: &Runtime) {
    // JSON has no infinity: a frame the layout could not bound is written
    // as null, which a reader takes for a box it lacks
    let number = |value: f64| if value.is_finite() { value.to_string() } else { String::from("null") };
    let rect = |rect: &bunny_ui::layout::Rect| {
        format!(
            "\"x\":{},\"y\":{},\"w\":{},\"h\":{}",
            number(rect.origin.x),
            number(rect.origin.y),
            number(rect.size.width),
            number(rect.size.height)
        )
    };
    let ids: Vec<String> = runtime
        .test_frames()
        .iter()
        .map(|(id, frame)| format!("{{\"id\":\"{}\",{}}}", id.replace('\\', "\\\\").replace('"', "\\\""), rect(frame)))
        .collect();
    let texts: Vec<String> = runtime.text_frames().iter().map(|frame| format!("{{{}}}", rect(frame))).collect();
    let json = format!("{{\"ids\":[{}],\"texts\":[{}]}}", ids.join(","), texts.join(","));
    PROBE.with(|probe| *probe.borrow_mut() = json);
}

/// Probe builds only: fills the test-id and text frames of the last
/// layout as JSON and returns its length; [`bunny_probe_ptr`] is where
/// it starts.
#[cfg(feature = "probe")]
#[unsafe(no_mangle)]
pub extern "C" fn bunny_test_frames_json() -> u32 {
    dispatch(Event::TestFrames);
    PROBE.with(|probe| u32::try_from(probe.borrow().len()).unwrap_or(u32::MAX))
}

/// Probe builds only: the bytes of the last probe answer.
#[cfg(feature = "probe")]
#[unsafe(no_mangle)]
pub extern "C" fn bunny_probe_ptr() -> *const u8 {
    PROBE.with(|probe| probe.borrow().as_ptr())
}

/// Dom mode: the browser resolved a click to the nearest interactive
/// path — no coordinates cross the border in this mode.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_action(pointer: *mut u8, len: usize, clicks: u32) {
    let path = unsafe { String::from_raw_parts(pointer, len, len.max(1)) };
    // the browser counted the press for us: a `click` carries its own
    // detail, so a double never needs a clock on this side
    dispatch(Event::Action { path, clicks: clicks.max(1).min(255) as u8 });
}

/// Dom mode: a scroll box resized (the glue's ResizeObserver) — the
/// window math reads the real box next frame.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_dom_viewport(id: u32, width: f64, height: f64) {
    dispatch(Event::DomViewport { id, width, height });
}

/// Dom mode: a canvas island's resize observer fired — the box the
/// browser really gave the element.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_dom_box(id: u32, width: f64, height: f64) {
    dispatch(Event::DomBox { id, width, height });
}

/// Dom mode: a pointer event on a canvas island, in the canvas's own
/// coordinates (`kind`: 0 down, 1 move, 2 up).
#[unsafe(no_mangle)]
pub extern "C" fn bunny_island_pointer(id: u32, kind: u32, x: f64, y: f64, mods: u32) {
    dispatch(Event::IslandPointer { id, kind, x, y, mods });
}

/// The wire contract this binary encodes. The glue reads it before it
/// boots and refuses a stream it was not written for — see
/// `bunny_ui::dom::ABI_VERSION` for the bump checklist.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_abi_version() -> u32 {
    bunny_ui::dom::ABI_VERSION
}

/// Is motion welcome on this page? The glue reads the PLATFORM's own
/// answer (`prefers-reduced-motion`) at boot and again whenever the
/// viewer changes it, so a decoration that loops is the reader's choice
/// and not the shell's guess.
///
/// The springs stay the browser's either way — in the element lowering
/// an animation spec is a CSS transition, and driving it here as well
/// would animate everything twice. This turns the LOOP clocks on: the
/// motion nothing else drives.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_set_motion(allowed: u32) {
    dispatch(Event::Motion { allowed: allowed != 0 });
}

thread_local! {
    /// The languages the glue reported last — kept so a report that
    /// arrives BEFORE the shell starts (the glue sends it first, so the
    /// first frame is already in the reader's language) seeds the
    /// runtime when it does.
    static SYSTEM_LANGUAGES: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The languages the reader prefers, as the glue reads them
/// (`navigator.languages`, joined by commas), through the same allocator
/// road as `bunny_text`. The glue sends them before the page starts and
/// again whenever the browser says they changed; the runtime's
/// environment follows, and a change re-runs the bodies that read it.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_set_languages(pointer: *mut u8, len: usize) {
    let list = unsafe { String::from_raw_parts(pointer, len, len.max(1)) };
    SYSTEM_LANGUAGES.with(|slot| *slot.borrow_mut() = Some(list.clone()));
    dispatch(Event::Languages(list));
}

/// The languages the glue reported before the shell started, if any.
fn reported_languages() -> Option<String> {
    SYSTEM_LANGUAGES.with(|slot| slot.borrow().clone())
}

thread_local! {
    /// The language an element page chose, waiting for the shell's next
    /// turn: `Some(None)` is "follow the reader again", which is a choice
    /// too.
    static LOCALE_CHOICE: RefCell<Option<Option<Locale>>> = const { RefCell::new(None) };
}

/// An element page's choice of language over the list the browser
/// reports: `Some` pins it — the language a person picked on the page —
/// and `None` follows the reader's list again.
///
/// [`start_dom`] makes the page's runtime itself, so a page built on it
/// has no [`Runtime::set_locale`] to call; this is that door. It may be
/// called before the start (the first frame is then already in the
/// chosen language) or from any handler: the choice is taken at the
/// shell's next turn, off the stack of whatever event is running, and
/// the frame that follows re-runs the bodies that read the locale and
/// says the mount's `lang` again. A canvas page pins on the runtime it
/// hands [`start_with`].
pub fn set_locale(locale: Option<Locale>) {
    LOCALE_CHOICE.with(|choice| *choice.borrow_mut() = Some(locale));
    unsafe { js_request_wake() };
}

/// Hands the runtime the language the page chose since the last turn, if
/// it chose one.
fn settle_locale_choice(runtime: &Runtime) {
    if let Some(choice) = LOCALE_CHOICE.with(|choice| choice.borrow_mut().take()) {
        runtime.set_locale(choice);
    }
}

/// Dom mode: the input edited. Both strings arrive through
/// `bunny_alloc` buffers (ownership comes back here); `caret` is the
/// input's `selectionStart` in UTF-16 units.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_field(
    path_pointer: *mut u8,
    path_len: usize,
    value_pointer: *mut u8,
    value_len: usize,
    caret: usize,
) {
    let path = unsafe { String::from_raw_parts(path_pointer, path_len, path_len.max(1)) };
    let value = unsafe { String::from_raw_parts(value_pointer, value_len, value_len.max(1)) };
    dispatch(Event::Field { path, value, caret });
}

/// Dom mode: Enter in the `<input>` at this path (the chord, in a field
/// of many lines). Answers 1 when the field's `.on_submit` took it — the
/// glue prevents the key's default only then, so a field that names no
/// handler keeps the browser's own Enter. The path arrives through a
/// `bunny_alloc` buffer.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_submit(pointer: *mut u8, len: usize) -> u32 {
    let path = unsafe { String::from_raw_parts(pointer, len, len.max(1)) };
    KEY_TAKEN.with(|taken| taken.set(false));
    dispatch(Event::FieldSubmit { path });
    KEY_TAKEN.with(|taken| taken.get()) as u32
}

/// Dom mode: the browser's focus entered (`focused` = 1) or left (0)
/// the `<input>` at this path. The path arrives through a `bunny_alloc`
/// buffer.
#[unsafe(no_mangle)]
pub extern "C" fn bunny_field_focus(pointer: *mut u8, len: usize, focused: u32) {
    let path = unsafe { String::from_raw_parts(pointer, len, len.max(1)) };
    dispatch(Event::FieldFocus { path, focused: focused != 0 });
}

/// The WebGL2 context died. The CPU takes the page this very turn.
#[cfg(feature = "gpu")]
#[unsafe(no_mangle)]
pub extern "C" fn bunny_gpu_lost() {
    gpu::lost();
}

/// The context came back. One silent rebuild is owed; after that the
/// CPU keeps the page for as long as it lives.
#[cfg(feature = "gpu")]
#[unsafe(no_mangle)]
pub extern "C" fn bunny_gpu_restored(width: u32, height: u32) {
    // a tier that came back holds its probe in the drawable, and a page
    // with nothing moving would show it until something did
    if gpu::restored((width.max(1), height.max(1))) {
        dispatch(Event::Repaint);
    }
}

/// `?present=gpu`: the GPU tier takes the page whatever its own probe of
/// the device says — the way a person sees what the tier draws on a
/// device it would refuse. The glue says it before `start`.
#[cfg(feature = "gpu")]
#[unsafe(no_mangle)]
pub extern "C" fn bunny_gpu_forced() {
    gpu::force();
}

/// Whether the GPU tier presents the page — what a harness asks, since
/// the element cannot say: a page taller than the device draws shows the
/// tier's bands on a 2D surface.
#[cfg(feature = "gpu")]
#[unsafe(no_mangle)]
pub extern "C" fn bunny_gpu_presenting() -> u32 {
    u32::from(gpu::active())
}

/// Clears the drawable to one colour and reads the middle pixel back,
/// packed as `0xRRGGBBAA`. The first thing a tier must be able to say,
/// and the first thing a browser can check: the clear is exact, the
/// readback is in the byte order the rasterizer writes, and the rows
/// come home the way up the raster counts them.
#[cfg(feature = "gpu")]
#[unsafe(no_mangle)]
pub extern "C" fn bunny_gpu_selftest(packed: u32) -> u32 {
    if !gpu::active() {
        return 0;
    }
    let colour = bunny_ui::layout::Color {
        r: (packed >> 24) as u8,
        g: (packed >> 16) as u8,
        b: (packed >> 8) as u8,
        a: packed as u8,
    };
    let size = bunny_ui::layout::Size { width: 4.0, height: 4.0 };
    let runtime = Runtime::new();
    gpu::present_window(
        None,
        &bunny_ui::layout::DisplayList::default(),
        size,
        1,
        colour,
        &*runtime.text(),
        &*runtime.images(),
    );
    let rgba = gpu::read_rgba((4, 4));
    let at = (1 * 4 + 1) * 4;
    ((rgba[at] as u32) << 24)
        | ((rgba[at + 1] as u32) << 16)
        | ((rgba[at + 2] as u32) << 8)
        | rgba[at + 3] as u32
}

// MARK: - Parity against the oracle

/// One scene from the catalog, drawn twice: once by this tier and once
/// by the rasterizer the tier must match. Returns the worst channel
/// delta; the detail goes to the console, where a person can read it.
///
/// This is the first GPU tier in the repo that a machine can actually
/// certify — the others compile for targets nobody here can run.
#[cfg(feature = "gpu")]
#[unsafe(no_mangle)]
pub extern "C" fn bunny_gpu_parity(scene: u32) -> u32 {
    use bunny_ui::layout::{Color, Size};

    let size = Size { width: 120.0, height: 80.0 };
    let scale = 2usize;
    let canvas = Color::rgba(242, 243, 247, 255);
    let (display, name) = bunny_ui::gpu::scenes::scene(scene);
    // a scene of its own: a runtime on the page's root would take the
    // page's views down with it when it went
    let runtime = Runtime::scene("bunny-gpu-parity");
    let physical = (
        (size.width as usize * scale) as u32,
        (size.height as usize * scale) as u32,
    );
    gpu::present_window(None, &display, size, scale, canvas, &*runtime.text(), &*runtime.images());
    let mine = gpu::read_rgba(physical);
    let theirs = bunny_ui::raster::rasterize_with(
        &display,
        physical.0 as usize,
        physical.1 as usize,
        scale,
        canvas,
        &*runtime.text(),
        &*runtime.images(),
    )
    .to_rgba_bytes();

    if mine.len() != theirs.len() {
        gpu::say(&format!("parity {name}: sizes differ"));
        return 255;
    }
    let mut worst = 0u8;
    let mut beyond_one = 0usize;
    for (a, b) in mine.iter().zip(theirs.iter()) {
        let delta = a.abs_diff(*b);
        worst = worst.max(delta);
        if delta > 1 {
            beyond_one += 1;
        }
    }
    let share = beyond_one as f64 / mine.len() as f64;
    gpu::say(&format!(
        "parity {name}: worst {worst}, {:.4}% beyond one step ({beyond_one} of {})",
        share * 100.0,
        mine.len()
    ));
    worst as u32
}

/// One world from the catalog, drawn twice: by this tier's world pass and
/// by the CPU rasterizer it must match. Returns 0 when the two agree
/// within the world's tolerance, 1 when they do not, 2 when the world
/// pass cannot stand; the spread goes to the console.
#[cfg(all(feature = "gpu", feature = "3d"))]
#[unsafe(no_mangle)]
pub extern "C" fn bunny_gpu_world_parity(index: u32) -> u32 {
    use bunny_ui::gpu::world_scenes::{Spread, world_scene};
    let scene = world_scene(index);
    // the catalog's pictures are raw pixels: no runtime is needed to read
    // them, and a runtime made here would share the page's root and take
    // the page's views down with it when it went
    let images = bunny_ui::image_engine::RawImages::default();
    let Some(mine) = gpu::world_rgba(&scene.frame, &images) else {
        gpu::say(&format!("world parity {}: the world pass did not stand", scene.name));
        return 2;
    };
    let theirs = bunny_ui::world::soft::draw_with(&scene.frame, &|at| {
        bunny_ui::world::texture::texture_of(&images, &scene.frame.textures[at])
    })
    .rgba;
    let spread = Spread::of(&mine, &theirs);
    let pass = spread.within(scene.tolerance);
    gpu::say(&format!(
        "world parity {}: {} · worst {} · >1 {} · >3 {} · >16 {} of {}",
        scene.name,
        if pass { "pass" } else { "FAIL" },
        spread.worst,
        spread.beyond[0],
        spread.beyond[1],
        spread.beyond[2],
        spread.pixels,
    ));
    u32::from(!pass)
}

/// How many world jobs the GPU's timers measured since the last ask; each
/// one goes to the console. A browser without
/// `EXT_disjoint_timer_query_webgl2` measures none.
#[cfg(all(feature = "gpu", feature = "3d"))]
#[unsafe(no_mangle)]
pub extern "C" fn bunny_gpu_world_timings() -> u32 {
    let timings = gpu::world_timings();
    for timing in &timings {
        gpu::say(&format!("world timing: {:.3} ms on the GPU", timing.seconds * 1000.0));
    }
    timings.len() as u32
}

/// One redraw from the catalog: the first frame drawn whole and the next
/// over it — slid, then drawn in its rects — against the next drawn whole,
/// both by this tier's world pass. Returns 0 when the two agree within the
/// redraw's worst, 1 when they do not, 2 when the world pass cannot stand.
#[cfg(all(feature = "gpu", feature = "3d"))]
#[unsafe(no_mangle)]
pub extern "C" fn bunny_gpu_world_redraw(index: u32) -> u32 {
    use bunny_ui::gpu::world_scenes::{Spread, world_redraw};
    let redraw = world_redraw(index);
    let images = bunny_ui::image_engine::RawImages::default();
    let over = gpu::world_over_rgba(&redraw.before, &redraw.after, redraw.shift, &redraw.rects, &images);
    let (Some(over), Some(whole)) = (over, gpu::world_rgba(&redraw.after, &images)) else {
        gpu::say(&format!("world redraw {}: the world pass did not stand", redraw.name));
        return 2;
    };
    let spread = Spread::of(&over, &whole);
    gpu::say(&format!(
        "world redraw {} slid {:?} in {:?}: {} · worst {} · >1 {} of {}",
        redraw.name,
        redraw.shift,
        redraw.rects,
        if spread.worst <= redraw.worst { "pass" } else { "FAIL" },
        spread.worst,
        spread.beyond[0],
        spread.pixels,
    ));
    u32::from(spread.worst > redraw.worst)
}

/// One timed present of a full-window scene, in milliseconds.
///
/// `road` 0 is this tier, 1 is a FRESH `Surface` each sample (the shape
/// the 2.2ms figure was taken in), 2 is the rasterizer in its damage
/// steady state — the same surface, one command moved.
///
/// What a sample INCLUDES, because the house asks every line to say so:
/// the display-list walk, the instance and atlas upload, and the draw
/// submission through `glFlush` on road 0; `Surface::frame` plus the
/// RGBA mirror on roads 1 and 2. It EXCLUDES layout and settle (the
/// list is built once, outside the clock), GPU execution, and the
/// browser's compositing.
///
/// Both roads skip an identical frame — the tier by its retained list,
/// the surface by an empty damage set — so every sample perturbs one
/// command, or the number would be the cost of the skip check.
#[cfg(feature = "gpu")]
#[unsafe(no_mangle)]
pub extern "C" fn bunny_bench_present(road: u32, width: u32, height: u32, samples: u32) -> f64 {
    use bunny_ui::layout::{Color, Size};

    let scale = 2usize;
    let logical = Size { width: width as f64 / scale as f64, height: height as f64 / scale as f64 };
    let canvas = Color::rgba(242, 243, 247, 255);
    let runtime = Runtime::new();

    let build = |nudge: f64| bunny_ui::gpu::scenes::bench_scene(logical, nudge);

    let physical = (width.max(1) as usize, height.max(1) as usize);
    let mut best: Vec<f64> = Vec::with_capacity(samples as usize);
    let mut surface = bunny_ui::raster::Surface::new(physical.0, physical.1, scale, canvas);
    for sample in 0..samples {
        // one command moves every sample: an identical frame is skipped
        // by BOTH roads, and the skip is not what is being measured
        let display = build((sample % 2) as f64 * 0.5);
        let started = unsafe { gl_now() };
        match road {
            0 => {
                gpu::present_window(
                    None, &display, logical, scale, canvas,
                    &*runtime.text(), &*runtime.images(),
                );
            }
            1 => {
                let mut fresh =
                    bunny_ui::raster::Surface::new(physical.0, physical.1, scale, canvas);
                let _ = fresh.frame(display, &*runtime.text(), &*runtime.images());
                let _ = fresh.rgba();
            }
            _ => {
                let _ = surface.frame(display, &*runtime.text(), &*runtime.images());
                let _ = surface.rgba();
            }
        }
        best.push(unsafe { gl_now() } - started);
    }
    best.sort_by(|a, b| a.partial_cmp(b).expect("no nan on a clock"));
    best[best.len() / 2]
}
