//! Hand-written Objective-C / CoreGraphics FFI — zero dependencies.
//!
//! This module is the project's sanctioned `unsafe` border: the
//! Objective-C runtime is called through `objc_msgSend` re-declared with
//! the concrete signature of each message. `CGRect` returns use
//! `objc_msgSend_stret` on `x86_64`; arm64 uses `objc_msgSend` for every
//! return type. `CGPoint` and `CGSize` stay in registers on both targets.
//! Two classes are born at runtime
//! via `objc_allocateClassPair`/`class_addMethod`:
//!
//! - `BunnyView` (NSView) — receives the full pointer cycle
//!   (`mouseDown:`/`mouseUp:`/`mouseMoved:`/`mouseDragged:`/enter and
//!   exit via NSTrackingArea) and converts each position to layout
//!   coordinates (AppKit counts from the bottom up; the flip happens
//!   here, once);
//! - `BunnyDelegate` (NSObject) — `windowDidResize:` repaints and
//!   `windowWillClose:` quits the app (closing the window closes the
//!   process).
//!
//! Callbacks reach the Rust world through a thread-local handler (the
//! AppKit run loop is single-thread, like the rest of the engine).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{CString, c_char, c_void};
use std::sync::Once;

// The Objective-C vocabulary both Apple shells speak — types, the
// runtime, the CoreFoundation wake source — lives in the shared half;
// this shell re-exports it under its own `ffi` so every module keeps
// one path to it.
pub(crate) use bunny_ui_apple::ffi::{
    CFRelease, CGColorSpaceCreateDeviceRGB, CGColorSpaceRelease, CGContextDrawImage,
    CGContextSetInterpolationQuality, CGImageRelease, CGPoint, CGRect, CGSize, Id, NS_NOT_FOUND,
    NSRange, NSRunLoopCommonModes, ObjcSuper, Sel, class, class_addMethod, class_addProtocol,
    kill_layer_actions, modifiers_of, ns_string, objc_allocateClassPair, objc_autoreleasePoolPop,
    objc_autoreleasePoolPush, objc_getProtocol, objc_registerClassPair, owned_provider, sel,
    sel_getName, text_argument_to_string, wake_from_any_thread,
};

use crate::objc_bool::{self, ObjcBool};

#[path = "active.rs"]
mod active;
#[path = "software.rs"]
mod software;
#[path = "appearance.rs"]
mod appearance;
#[path = "confirmation.rs"]
mod confirmation;
pub use appearance::os_appearance;
pub use confirmation::{available as confirmation_available, queue as queue_confirmation};

#[path = "accessibility.rs"]
mod accessibility;
pub(crate) use accessibility::Accessibility;

#[path = "modal.rs"]
mod modal;

#[path = "window_ops.rs"]
mod window_ops;
pub use window_ops::{focus_window, set_application_icon, set_window_parent, set_window_title};
#[path = "fullscreen_ops.rs"]
mod fullscreen_ops;
#[path = "physical_keys.rs"]
mod physical_keys;
pub use fullscreen_ops::{forget_fullscreen, set_window_fullscreen, window_fullscreen};
#[path = "geometry_ops.rs"]
mod geometry_ops;
pub use geometry_ops::{register_geometry, forget_geometry, window_geometry, restore_window_placement};

use bunny_ui::action::ActionId;
use bunny_ui::custom::{KeyPhase, PhysicalKey};
use bunny_ui::menu::Pick;
use bunny_ui::window::WindowBackground;

// Re-declaring `objc_msgSend` with the concrete signature of each message
// is the runtime's designed usage (the symbol is a trampoline that
// preserves the call ABI) — the clashing-declarations lint does not apply.
#[allow(clashing_extern_declarations)]
#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    #[link_name = "objc_msgSend"]
    fn msg_id(obj: Id, sel: Sel) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void(obj: Id, sel: Sel);
    #[link_name = "objc_msgSend"]
    fn msg_void_id(obj: Id, sel: Sel, a: Id);
    #[link_name = "objc_msgSend"]
    fn msg_void_bool(obj: Id, sel: Sel, a: ObjcBool);
    #[link_name = "objc_msgSend"]
    fn msg_void_f64(obj: Id, sel: Sel, a: f64);
    #[link_name = "objc_msgSend"]
    fn msg_id_f64(obj: Id, sel: Sel, a: f64) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void_u32(obj: Id, sel: Sel, a: u32);
    #[link_name = "objc_msgSend"]
    fn msg_f64(obj: Id, sel: Sel) -> f64;
    /// A `float` answer — `-[NSEvent rotation]` is one.
    #[link_name = "objc_msgSend"]
    fn msg_f32(obj: Id, sel: Sel) -> f32;
    #[link_name = "objc_msgSend"]
    fn msg_bool_i64(obj: Id, sel: Sel, a: i64) -> ObjcBool;
    #[link_name = "objc_msgSend"]
    fn msg_id_cstr(obj: Id, sel: Sel, a: *const c_char) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_point(obj: Id, sel: Sel) -> CGPoint;
    #[cfg_attr(target_arch = "aarch64", link_name = "objc_msgSend")]
    #[cfg_attr(target_arch = "x86_64", link_name = "objc_msgSend_stret")]
    fn msg_rect(obj: Id, sel: Sel) -> CGRect;
    #[link_name = "objc_msgSend"]
    fn msg_init_rect(obj: Id, sel: Sel, rect: CGRect) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void_rect(obj: Id, sel: Sel, rect: CGRect);
    #[link_name = "objc_msgSend"]
    fn msg_init_window(obj: Id, sel: Sel, rect: CGRect, style: u64, backing: u64, defer: ObjcBool)
    -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_init_tracking(obj: Id, sel: Sel, rect: CGRect, options: u64, owner: Id, info: Id)
    -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_bool(obj: Id, sel: Sel) -> ObjcBool;
    #[link_name = "objc_msgSend"]
    fn msg_u16(obj: Id, sel: Sel) -> u16;
    #[link_name = "objc_msgSend"]
    fn msg_u64(obj: Id, sel: Sel) -> u64;
    #[link_name = "objc_msgSend"]
    fn msg_i64(obj: Id, sel: Sel) -> i64;
    #[link_name = "objc_msgSend"]
    fn msg_id_arg(obj: Id, sel: Sel, a: Id) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_u64(obj: Id, sel: Sel, a: u64) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_u64_u64(obj: Id, sel: Sel, a: u64, b: u64) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_bool_id_id(obj: Id, sel: Sel, a: Id, b: Id) -> ObjcBool;
    #[link_name = "objc_msgSend"]
    fn msg_bool_id(obj: Id, sel: Sel, a: Id) -> ObjcBool;
    #[link_name = "objc_msgSend"]
    fn msg_id_u64_id(obj: Id, sel: Sel, a: u64, b: Id) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_timer(
        obj: Id,
        sel: Sel,
        interval: f64,
        target: Id,
        selector: Sel,
        info: Id,
        repeats: ObjcBool,
    ) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_bool_sel(obj: Id, sel: Sel, a: Sel) -> ObjcBool;
    #[cfg_attr(target_arch = "aarch64", link_name = "objc_msgSend")]
    #[cfg_attr(target_arch = "x86_64", link_name = "objc_msgSend_stret")]
    fn msg_rect_rect(obj: Id, sel: Sel, rect: CGRect) -> CGRect;
    #[link_name = "objc_msgSend"]
    fn msg_id_id_sel(obj: Id, sel: Sel, target: Id, selector: Sel) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void_id_id(obj: Id, sel: Sel, a: Id, b: Id);
    #[link_name = "objc_msgSend"]
    fn msg_ptr(obj: Id, sel: Sel) -> *mut u8;
    #[link_name = "objc_msgSend"]
    fn msg_i32_u32_ptr(obj: Id, sel: Sel, a: u32, b: *mut u32) -> i32;
    #[link_name = "objc_msgSend"]
    fn msg_point_point(obj: Id, sel: Sel, point: CGPoint) -> CGPoint;
    #[link_name = "objc_msgSend"]
    fn msg_void_id_i64(obj: Id, sel: Sel, a: Id, b: i64);
    #[link_name = "objc_msgSend"]
    fn msg_void_id_i64_id(obj: Id, sel: Sel, a: Id, b: i64, c: Id);
    #[link_name = "objc_msgSendSuper"]
    fn msg_super_bool_id(sup: *const ObjcSuper, sel: Sel, a: Id) -> ObjcBool;
    #[link_name = "objc_msgSendSuper"]
    fn msg_super_id_point(sup: *const ObjcSuper, sel: Sel, point: CGPoint) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_observe(obj: Id, sel: Sel, observer: Id, key: Id, options: usize, context: *mut c_void);
    #[link_name = "objc_msgSend"]
    fn msg_void_rect_bool(obj: Id, sel: Sel, rect: CGRect, flag: ObjcBool);
    #[link_name = "objc_msgSend"]
    fn msg_void_i64(obj: Id, sel: Sel, a: i64);
    #[link_name = "objc_msgSend"]
    fn msg_void_u64(obj: Id, sel: Sel, a: u64);
    #[link_name = "objc_msgSend"]
    fn msg_void_size(obj: Id, sel: Sel, size: CGSize);
    #[link_name = "objc_msgSend"]
    fn msg_sel(obj: Id, sel: Sel) -> Sel;
    #[link_name = "objc_msgSend"]
    fn msg_init_item(obj: Id, sel: Sel, title: Id, action: Sel, key: Id) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_i64_point_i64(obj: Id, sel: Sel, point: CGPoint, a: i64) -> i64;
}

// AppKit comes in via the ObjC runtime; the link guarantees the classes.
#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    /// The clock the display link stamps its refreshes with, in seconds.
    fn CACurrentMediaTime() -> f64;
}

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    /// The pasteboard string type (`public.utf8-plain-text`).
    static NSPasteboardTypeString: Id;
}
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGDataProviderCreateWithData(
        info: *mut c_void,
        data: *const u8,
        size: usize,
        release: *const c_void,
    ) -> *mut c_void;
    fn CGDataProviderRelease(provider: *mut c_void);
    fn CGContextSaveGState(context: Id);
    fn CGContextRestoreGState(context: Id);
    #[allow(clippy::too_many_arguments)]
    fn CGImageCreate(
        width: usize,
        height: usize,
        bits_per_component: usize,
        bits_per_pixel: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        bitmap_info: u32,
        provider: *mut c_void,
        decode: *const f64,
        should_interpolate: bool,
        intent: i32,
    ) -> Id;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRunLoopGetMain() -> Id;
    fn CFRunLoopObserverCreate(
        allocator: Id,
        activities: u64,
        repeats: u8,
        order: isize,
        callout: extern "C" fn(Id, u64, *mut c_void),
        context: *mut c_void,
    ) -> Id;
    fn CFRunLoopAddObserver(run_loop: Id, observer: Id, mode: Id);
    static kCFRunLoopDefaultMode: Id;
}

// MARK: - Events

/// What the platform delivers to the Rust world. Positions in LAYOUT
/// coordinates (origin at top-left, logical points) — the AppKit flip
/// already happened.
///
/// `Clone` because an app with several windows fans the beats out: one
/// display-link tick reaches every window that wants it.
#[derive(Clone)]
pub enum AppEvent {
    /// Deferred application-effective appearance observed by `AppKit`.
    AppearanceChanged(Option<bunny_ui::theme::Appearance>),
    /// Captured native geometry addressed to its non-recycled scene lifetime.
    GeometryChanged(bunny_ui::window::GeometryObservation),
    /// One step of a trip into or out of native full screen.
    Fullscreen(bunny_ui::window::FullscreenEvent),
    /// A native dialog fact scoped to its current presentation and subscription.
    DialogGeometryChanged(bunny_ui::window::DialogGeometryObservation),
    /// A native assistive-technology client first queried this window.
    AccessibilityEnable,
    /// A validated native element requests an action on its retained control.
    AccessibilityAction { id: bunny_ui::accessibility::NodeId, action: bunny_ui::accessibility::Action },
    MouseDown { x: f64, y: f64, clicks: u8, modifiers: bunny_ui::action::Modifiers },
    /// The right button (or a two-finger tap): the context-menu press.
    RightMouseDown { x: f64, y: f64, modifiers: bunny_ui::action::Modifiers },
    /// The middle button's press — the wheel pressed down.
    MiddleMouseDown { x: f64, y: f64, modifiers: bunny_ui::action::Modifiers },
    /// The right or the middle button lifted — the end of a drag a box
    /// may hold with it.
    ButtonUp { x: f64, y: f64, button: bunny_ui::custom::PointerButton },
    MouseUp { x: f64, y: f64 },
    MouseMoved { x: f64, y: f64, modifiers: bunny_ui::action::Modifiers },
    /// The pointer left the window — without this event the hover would
    /// stay stuck at the edge (the reason for using NSTrackingArea).
    MouseExited,
    /// A mouse's "back" button went down (button 3): the reader asks to
    /// go back (`Runtime::navigate_back`).
    Back,
    /// Scrolling: deltas in points (trackpad arrives precise and with
    /// momentum; the legacy wheel is converted from lines to points on
    /// arrival), what the hand holds, and where the step sits in the
    /// trackpad's gesture.
    Wheel {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        modifiers: bunny_ui::action::Modifiers,
        phase: bunny_ui::custom::WheelPhase,
    },
    /// The trackpad's pinch over the view: `scale` is the ratio of this
    /// step (1.0 = nothing), at the pointer.
    Magnify { x: f64, y: f64, scale: f64 },
    /// The trackpad's twist over the view: the radians of this step,
    /// counter-clockwise positive, at the pointer.
    Rotate { x: f64, y: f64, radians: f64 },
    /// The modifier keys moved (`flagsChanged:`) — what the hand holds
    /// now. A modifier going down or coming UP types nothing and makes
    /// no stroke; this is the only report of a release.
    Modifiers(bunny_ui::action::Modifiers),
    /// A key of the board went down or came up — every one, the
    /// modifiers alone included. A press arrives once its road is
    /// decided: after the gate, before the text it makes.
    Physical(bunny_ui::custom::PhysicalKey),
    /// RAW key — only arrives here when the focused field is NOT in the
    /// path (no focus, or cmd held): shortcuts and function keys. With
    /// focus, the event enters the input system (`interpretKeyEvents:`)
    /// and comes back through the IME events below.
    Key { code: u16, shift: bool, command: bool, chars: String },
    /// The IME committed final text (or plain typing via the input system).
    ImeInsert { text: String },
    /// Live composition: the marked text + the selection INSIDE it (UTF-16).
    ImeMark { text: String, location: u64, length: u64 },
    /// The composition ended by committing what was marked.
    ImeUnmark,
    /// `doCommandBySelector:` — movement/editing by selector name
    /// ("moveLeft:", "deleteBackward:", …); the policy lives in the shell.
    Command { selector: String },
    /// Half-period of the caret blink (the shell's NSTimer).
    Blink,
    /// One display-link tick: compose the next animated frame. `dt` is
    /// the interval this frame covers, in seconds, already clamped.
    Frame { dt: f64 },
    /// The window changed size (or needs the first frame).
    Redraw,
    /// The platform's word on the window itself — zoomed (the mac's
    /// maximized) or not — sent before the frame that shows it.
    WindowState { maximized: bool },
    /// The window stopped being key (the user switched apps or
    /// windows) — open popovers close, the platform's own manner.
    ResignKey,
    /// The window is key again — a frozen decoration resumes.
    BecomeKey,
    /// A DIALOG window's close button was pressed. The window itself
    /// has not closed and will not close itself: the shell answers by
    /// running the overlay's dismissal, and the flipped binding is
    /// what takes the window down — one road out, the same one the
    /// app's own Escape takes.
    DialogClose {
        /// The dialog's `NSWindow`, as an address — the shell finds
        /// the overlay path in its pool by it.
        window: usize,
    },
    /// This window is going away, and it is not the last — the app
    /// stays up, and the shell drops what it kept for it. (The last
    /// window's close terminates the app instead, so this never
    /// arrives for it.)
    WindowClosed,
    /// A task woke from somewhere else — a worker thread finished a
    /// step. The frame the shell already knows how to draw drains the
    /// queue on its way.
    Wake,
    /// The task clock's alarm: a sleeper's deadline came. The shell aims
    /// one timer at the nearest deadline after every turn, so a sleeper
    /// never asks the display link to beat for it.
    Tasks,
    /// The system says memory is short (a warning or worse): the caches
    /// go — decoded images, the fallen entries waiting for the idle.
    MemoryPressure,
    /// The system's languages or region moved
    /// (`NSCurrentLocaleDidChangeNotification`): every window reads the
    /// preferred list again, and one whose locale moved draws a frame.
    Locale,
    /// The reader chose a menu item this window answers — a command from
    /// the menu bar, or a standard edit sent to this window's view.
    Menu(Pick),
}

thread_local! {
    static HANDLER: RefCell<Option<Box<dyn FnMut(AppEvent)>>> = const { RefCell::new(None) };
    /// True while the app is lending a hosted page a synthetic hand
    /// ([`lend_hand`]).
    static LENDING: Cell<bool> = const { Cell::new(false) };
}

/// Runs `work` with the SCENE's ears closed.
///
/// A synthetic event is addressed at the platform view, and whatever
/// the engine does not consume walks up the responder chain — into
/// the app's own view, which is the one that asked for the event in
/// the first place, inside the very frame that sent it. The scene
/// must not hear a phantom press at a point it never named, and the
/// re-entered handler would be a borrow of what is already borrowed.
pub(crate) fn lend_hand<T>(work: impl FnOnce() -> T) -> T {
    let held = LENDING.with(|lending| lending.replace(true));
    let answer = work();
    LENDING.with(|lending| lending.set(held));
    answer
}

/// Registers who receives the events (the shell's loop).
pub fn set_handler(handler: Box<dyn FnMut(AppEvent)>) {
    HANDLER.with(|slot| *slot.borrow_mut() = Some(handler));
}

thread_local! {
    /// Which window the event now in the handler belongs to — `0` for
    /// the beats every window shares (the frame tick, the caret blink,
    /// a worker's wake).
    static SOURCE: Cell<usize> = const { Cell::new(0) };
    /// A handler is running: anything raised from inside it queues.
    static DISPATCHING: Cell<bool> = const { Cell::new(false) };
    /// What was raised while a handler ran, in the order it was raised.
    static PENDING: RefCell<std::collections::VecDeque<(usize, AppEvent)>> =
        const { RefCell::new(std::collections::VecDeque::new()) };
    /// Every top-level window the app has open, in the order they were
    /// created, with the view and delegate that came with it. The app
    /// quits when the LAST one closes — with one window that is the old
    /// contract, word for word.
    static WINDOWS: RefCell<Vec<(usize, Id, Id)>> = const { RefCell::new(Vec::new()) };
    /// Which window carries the app's BEAT — the caret blink and the
    /// display link are one per app, and they hang off the view of
    /// whichever window was there first. When that window closes with
    /// others still open, the beat moves house.
    static BEAT_OWNER: Cell<usize> = const { Cell::new(0) };
}

/// What the OS gives a window besides its content.
///
/// A door has one size: the sign-in window is not resizable and not
/// minimizable, and neither is expressible any other way — the style
/// mask is set once, when the window is born.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Manners {
    pub resizable: bool,
    pub minimizable: bool,
}

impl Default for Manners {
    /// The workbench's: it resizes and it minimizes.
    fn default() -> Self {
        Manners { resizable: true, minimizable: true }
    }
}

/// Drops everything keyed by a window that is going away.
///
/// While the app died with its only window, a stale entry here was
/// unreachable: nothing ticked after the close. Now windows close and the
/// app lives, so a registry that outlives its key is a pointer to a freed
/// object — and the traffic-light registry is walked by the DISPLAY LINK,
/// which is to say on the very next frame. That crash is what this
/// function exists to have already prevented.
fn forget_window(window: usize) {
    update_modal_scopes(|scopes| scopes.forget(window));
    // a window that closed wants no beat
    BEAT_WANTS.with(|wants| wants.borrow_mut().retain(|(open, _)| *open != window));
    let blinking = BLINK_WANTS.with(|wants| wants.borrow_mut().remove(window));
    set_blinking(blinking);
    let view = WINDOWS.with(|windows| {
        windows
            .borrow()
            .iter()
            .find(|(open, _, _)| *open == window)
            .map(|(_, view, _)| *view as usize)
    });
    PLACED_LIGHTS.with(|slot| slot.borrow_mut().retain(|(open, _)| *open as usize != window));
    // NOT `NATURAL_LIGHTS`: that is the SYSTEM's own geometry, read once on
    // purpose. Clearing it would let the next window read a frame we had
    // already moved, which is the compounding this file's oldest comment
    // about the lights exists to prevent.
    if let Some(view) = view {
        crate::metal::forget_view(view as Id);
        BACKING.with(|store| store.borrow_mut().remove(&view));
        software::forget(view);
        PANEL_ORIGINS.with(|origins| origins.borrow_mut().remove(&view));
    }
}

/// Closes a top-level window. AppKit runs the delegate, which is where
/// the app's own bookkeeping (and the last-window rule) happens.
pub fn close_top_level(window: usize) {
    unsafe { msg_void(window as Id, sel("close")) };
}

type CloseGate = std::rc::Rc<dyn Fn(usize) -> bool>;

thread_local! {
    static CLOSE_GATE: RefCell<Option<CloseGate>> = const { RefCell::new(None) };
}

/// Installs the owning application's user-close decision gate.
pub fn set_close_gate(gate: CloseGate) {
    CLOSE_GATE.with(|slot| *slot.borrow_mut() = Some(gate));
}

extern "C" fn bunny_window_should_close(_this: Id, _sel: Sel, sender: Id) -> ObjcBool {
    let gate = CLOSE_GATE.with(|slot| slot.borrow().clone());
    ObjcBool::new(gate.is_none_or(|gate| gate(sender as usize)))
}

/// Reads native visibility for a registered top-level window.
pub fn window_visibility(
    window: usize,
) -> Result<bunny_ui::window::WindowVisibility, bunny_ui::window::WindowError> {
    use bunny_ui::window::{WindowError, WindowVisibility};
    if !WINDOWS.with(|windows| windows.borrow().iter().any(|(live, _, _)| *live == window)) {
        return Err(WindowError::StaleWindow);
    }
    Ok(
        if unsafe { msg_bool(window as Id, sel("isVisible")) }.get() {
            WindowVisibility::Shown
        } else {
            WindowVisibility::Hidden
        },
    )
}

/// Changes native visibility without retiring the window lifetime.
pub fn set_window_visibility(
    window: usize,
    visibility: bunny_ui::window::WindowVisibility,
) -> Result<(), bunny_ui::window::WindowError> {
    if window_visibility(window)? == visibility {
        return Ok(());
    }
    let selector = match visibility {
        bunny_ui::window::WindowVisibility::Shown => "makeKeyAndOrderFront:",
        bunny_ui::window::WindowVisibility::Hidden => "orderOut:",
    };
    unsafe {
        msg_void_id(window as Id, sel(selector), std::ptr::null_mut());
    }
    Ok(())
}

/// Starts the app's beat on this window: the caret's blink half-period
/// and the display link that paces animation, both delivered by
/// selector to the window's own delegate on the main run loop.
///
/// One per APP, not one per window: a second link would tick the same
/// vsync twice and pay for every frame twice. The window it hangs off
/// is an implementation detail the close path repairs.
unsafe fn start_beat(window: Id, view: Id, delegate: Id) {
    unsafe {
        BEAT_OWNER.with(|owner| owner.set(window as usize));
        install_blink(delegate);

        // the frame driver: a display link owned by the view, delivered
        // by SELECTOR on the main run loop (macOS 14+) — no blocks, no
        // extra thread. Born PAUSED: events repaint by themselves; the
        // link runs only while something animates. An older system
        // skips it and animations snap to their target.
        if msg_bool_sel(view, sel("respondsToSelector:"), sel("displayLinkWithTarget:selector:")).get()
        {
            let link = msg_id_id_sel(
                view,
                sel("displayLinkWithTarget:selector:"),
                delegate,
                sel("bunnyFrame:"),
            );
            if !link.is_null() {
                msg_void_bool(link, sel("setPaused:"), ObjcBool::YES);
                // the link arrives unscheduled — common modes keep the
                // ticks coming during event tracking (live resize)
                msg_void_id_id(
                    link,
                    sel("addToRunLoop:forMode:"),
                    msg_id(class("NSRunLoop"), sel("mainRunLoop")),
                    NSRunLoopCommonModes,
                );
                LINK.with(|slot| slot.set(link));
            }
        } else {
            eprintln!("bunny_ui: this macOS has no view display link; animations snap");
        }
    }
}

/// The window the event being handled came from, or `0` when it came
/// from the app itself. An app with one window never asks.
pub fn event_source() -> usize {
    SOURCE.with(Cell::get)
}

/// The window holding the keyboard — the owner of a dialog or a panel
/// that holds it — or `0` while the app holds none.
pub fn key_window() -> usize {
    let key = unsafe {
        let app = msg_id(class("NSApplication"), sel("sharedApplication"));
        msg_id(app, sel("keyWindow"))
    };
    owning_window(key)
}

/// Runs `ask` as an event of the window `view` draws in. AppKit asks the
/// gates from the view itself, outside any event the shell dispatched; with
/// no window named, the shell answered from its oldest one, and ⌘W pressed
/// in a second window closed a tab of the first.
fn from_view<T>(view: Id, ask: impl FnOnce() -> T) -> T {
    let window = owning_window(unsafe { msg_id(view, sel("window")) });
    let previous = SOURCE.replace(window);
    let answer = ask();
    SOURCE.set(previous);
    answer
}

/// The window an event ANSWERS to: itself, or — for a dialog or a
/// popover panel, which hang off the window they belong to — the window
/// they hang from. A dialog's key change is its parent scene's news.
fn owning_window(window: Id) -> usize {
    let mut window = window;
    for _ in 0..8 {
        if window.is_null() {
            return 0;
        }
        if WINDOWS.with(|windows| windows.borrow().iter().any(|(live, _, _)| *live == window as usize)) {
            return window as usize;
        }
        let parent = unsafe { msg_id(window, sel("parentWindow")) };
        if parent.is_null() {
            return window as usize;
        }
        window = parent;
    }
    window as usize
}

/// Delivers an event that belongs to ONE window — the callbacks that
/// know which (a resize, a key change, a dialog's own news).
pub fn dispatch_to(window: Id, event: AppEvent) {
    dispatch_from(owning_window(window), event);
}

/// Delivers a beat every window shares — the frame tick, the blink, a
/// worker's wake. The app fans it out.
pub fn dispatch_all(event: AppEvent) {
    dispatch_from(0, event);
}

/// Preserve dialog facts even during `lend_hand`; callbacks run on a later dispatch.
pub fn queue_dialog_geometry(event: bunny_ui::window::DialogGeometryObservation) {
    PENDING.with(|queue| {
        queue
            .borrow_mut()
            .push_back((0, AppEvent::DialogGeometryChanged(event)));
    });
    wake_from_any_thread();
}

fn dispatch_from(source: usize, event: AppEvent) {
    if LENDING.with(Cell::get) {
        // the page declined it and the chain walked it back here —
        // see `lend_hand`
        return;
    }
    // An event raised from INSIDE a handler waits its turn instead of
    // re-entering one. The handler is borrowed for as long as it runs, and
    // this is an `extern "C"` frame: a borrow panic here cannot unwind, so
    // it aborts the process rather than failing a call. It happens for real
    // — a worker's Wake paints, the paint completes a sign-in, and the
    // sign-in opens the window that replaces the one being painted.
    //
    // Queued, not dropped: the second event still arrives, after the first
    // finishes, in the order it was raised. Dropping it would trade an abort
    // for a window that never draws.
    if DISPATCHING.with(Cell::get) {
        PENDING.with(|queue| hold(&mut queue.borrow_mut(), source, event));
        return;
    }
    DISPATCHING.with(|flag| flag.set(true));
    let previous = SOURCE.replace(source);
    HANDLER.with(|slot| {
        if let Some(handler) = slot.borrow_mut().as_mut() {
            handler(event);
        }
    });
    SOURCE.set(previous);
    DISPATCHING.with(|flag| flag.set(false));
    // …and whatever the handler raised while it ran, in order. Each one is a
    // full dispatch, so an event raised by one of THOSE queues behind it.
    loop {
        let next = PENDING.with(|queue| queue.borrow_mut().pop_front());
        let Some((source, event)) = next else { break };
        dispatch_from(source, event);
    }
    confirmation::drain();
}

/// Native placement can synchronously notify while `AppKit` still uses its frame.
/// Preserve those facts and let user callbacks run after the operation returns.
pub fn defer_events<T>(work: impl FnOnce() -> T) -> T {
    struct Deferred(bool);
    impl Drop for Deferred {
        fn drop(&mut self) { DISPATCHING.with(|flag| flag.set(self.0)); }
    }
    let held = DISPATCHING.with(|flag| flag.replace(true));
    let deferred = Deferred(held);
    let result = work();
    drop(deferred);
    if !held {
        loop {
            let next = PENDING.with(|queue| queue.borrow_mut().pop_front());
            let Some((source, event)) = next else { break };
            dispatch_from(source, event);
        }
    }
    result
}

/// An event that waits behind a running handler joins the line — and a
/// CLOCK that ticks again while it waits folds into its twin at the end of
/// it. A handler can run for as long as a person takes: a modal panel, a
/// menu, an alert keep their own loop inside it, and the beat, the blink and
/// every worker's wake kept arriving — thousands of them, each replayed in
/// full when the panel closed, which is a window that answers late in
/// proportion to how long the reader thought.
///
/// Only the LAST of the line is looked at, and only its own window's, so
/// nothing is ever reordered: a beat absorbs the next beat's time (capped at
/// the step a resume is capped at, so a spring never sees the whole wait as
/// one step), a wake is a wake, a blink is a blink.
fn hold(queue: &mut std::collections::VecDeque<(usize, AppEvent)>, source: usize, event: AppEvent) {
    if let Some((waiting_source, waiting)) = queue.back_mut()
        && *waiting_source == source
    {
        match (waiting, &event) {
            (AppEvent::Frame { dt: held }, AppEvent::Frame { dt }) => {
                *held = (*held + dt).min(1.0 / 30.0);
                return;
            }
            (AppEvent::Wake, AppEvent::Wake)
            | (AppEvent::Blink, AppEvent::Blink)
            | (AppEvent::Tasks, AppEvent::Tasks) => return,
            _ => {}
        }
    }
    queue.push_back((source, event));
}

/// Delivers an event to the handler — used by the callbacks and by the
/// first frame. The window is the one holding the keyboard, which is
/// the window every INPUT event comes from: a press makes its window
/// key before AppKit sends it, and the tracking area is armed
/// `ActiveInKeyWindow`, so a hover in a background window never fires.
pub fn dispatch(event: AppEvent) {
    dispatch_from(key_window(), event);
}

/// A knock from another thread lands here, on the main thread, as one
/// more beat for every window.
extern "C" fn perform_wake(_info: *mut c_void) {
    appearance::deliver();
    active::settle();
    dispatch_all(AppEvent::Wake);
    confirmation::drain();
}

/// Opens the run-loop door a background thread knocks on. Called once,
/// on the main thread, while the window is being built.
pub fn install_wake_source() {
    bunny_ui_apple::ffi::install_wake_source(perform_wake);
    appearance::install();
    active::install();
}

/// The system says memory is short: every window hears it on the main
/// thread, as an event, and lets its caches go.
extern "C" fn perform_memory_pressure(_info: *mut c_void) {
    dispatch_all(AppEvent::MemoryPressure);
}

pub fn install_memory_pressure() {
    bunny_ui_apple::ffi::install_memory_pressure(perform_memory_pressure);
}

thread_local! {
    /// The SCENE origin of every panel view — a popover's events
    /// translate back into scene coordinates here, so the runtime's
    /// hit-test never learns which surface the pointer touched.
    static PANEL_ORIGINS: RefCell<HashMap<usize, (f64, f64)>> =
        RefCell::new(HashMap::new());
}

/// The event position in layout coordinates — AppKit counts from the
/// bottom, the layout counts from the top; the flip lives here, once.
/// A panel view adds its scene origin: one translation, one place.
unsafe fn event_layout_point(this: Id, event: Id) -> (f64, f64) {
    unsafe {
        let point = msg_point(event, sel("locationInWindow"));
        let bounds = msg_rect(this, sel("bounds"));
        let (dx, dy) = PANEL_ORIGINS
            .with(|origins| origins.borrow().get(&(this as usize)).copied())
            .unwrap_or((0.0, 0.0));
        (point.x + dx, bounds.size.height - point.y + dy)
    }
}

thread_local! {
    /// The window-drag gate: `true` = this press drags the window (the
    /// scene declared a drag region there and nothing interactive won).
    static DRAG_GATE: RefCell<Option<Box<dyn Fn(f64, f64) -> bool>>> =
        const { RefCell::new(None) };
}

/// Installs the drag gate — the shell wires it to the runtime's drag
/// regions once, at boot.
pub fn set_drag_gate(gate: Box<dyn Fn(f64, f64) -> bool>) {
    DRAG_GATE.with(|slot| *slot.borrow_mut() = Some(gate));
}

/// Does a press at `(x, y)` move the window `view` draws in?
fn drags(view: Id, x: f64, y: f64) -> bool {
    from_view(view, || {
        DRAG_GATE.with(|gate| gate.borrow().as_ref().is_some_and(|gate| gate(x, y)))
    })
}

/// The lifecycle of a native file drag.
#[derive(Clone, Copy)]
pub enum FileDrag {
    Preview,
    Drop,
    Exit,
}
type FileDragHandler = Box<dyn Fn(usize, f64, f64, Vec<std::path::PathBuf>, FileDrag) -> bool>;
thread_local! {
    static FILE_DRAG: RefCell<Option<FileDragHandler>> = const { RefCell::new(None) };
}

pub fn set_file_drag(handler: FileDragHandler) {
    FILE_DRAG.with(|slot| *slot.borrow_mut() = Some(handler));
}

fn file_drag(this: Id, info: Id, phase: FileDrag) -> bool {
    // AppKit lends the pasteboard and its strings for this callback; Rust owns
    // the paths before the callback returns. No URL decoding by hand.
    unsafe {
        let board = msg_id(info, sel("draggingPasteboard"));
        let kind = msg_id_cstr(
            class("NSString"),
            sel("stringWithUTF8String:"),
            c"NSFilenamesPboardType".as_ptr(),
        );
        let names = msg_id_arg(board, sel("propertyListForType:"), kind);
        let count = if names.is_null() {
            0
        } else {
            msg_u64(names, sel("count"))
        };
        let paths = (0..count)
            .map(|i| {
                std::path::PathBuf::from(text_argument_to_string(msg_id_u64(
                    names,
                    sel("objectAtIndex:"),
                    i,
                )))
            })
            .collect();
        let point = msg_point(info, sel("draggingLocation"));
        let bounds = msg_rect(this, sel("bounds"));
        let (dx, dy) = PANEL_ORIGINS
            .with(|origins| origins.borrow().get(&(this as usize)).copied())
            .unwrap_or((0.0, 0.0));
        let source = owning_window(msg_id(this, sel("window")));
        FILE_DRAG.with(|handler| {
            handler.borrow().as_ref().is_some_and(|handler| {
                handler(
                    source,
                    point.x + dx,
                    bounds.size.height - point.y + dy,
                    paths,
                    phase,
                )
            })
        })
    }
}
extern "C" fn bunny_drag_preview(this: Id, _: Sel, info: Id) -> u64 {
    u64::from(file_drag(this, info, FileDrag::Preview))
}
extern "C" fn bunny_file_drop(this: Id, _: Sel, info: Id) -> ObjcBool {
    ObjcBool::new(file_drag(this, info, FileDrag::Drop))
}
extern "C" fn bunny_drag_exit(this: Id, _: Sel, info: Id) {
    file_drag(this, info, FileDrag::Exit);
}
unsafe fn register_file_drag(view: Id) {
    unsafe {
        let kind = msg_id_cstr(
            class("NSString"),
            sel("stringWithUTF8String:"),
            c"NSFilenamesPboardType".as_ptr(),
        );
        let kinds = msg_id_arg(class("NSArray"), sel("arrayWithObject:"), kind);
        msg_void_id(view, sel("registerForDraggedTypes:"), kinds);
    }
}

/// `flagsChanged:` — a modifier key went down or came up. AppKit sends
/// it to the key window's first responder, which is this view whenever
/// the scene holds the keyboard.
extern "C" fn bunny_flags_changed(_this: Id, _sel: Sel, event: Id) {
    let (flags, key_code) = unsafe { (msg_u64(event, sel("modifierFlags")), msg_u16(event, sel("keyCode"))) };
    let held = modifiers_of(flags);
    if let Some(down) = physical_keys::modifier_down(key_code, flags) {
        let phase = if down { KeyPhase::Down } else { KeyPhase::Up };
        dispatch(AppEvent::Physical(PhysicalKey {
            phase,
            code: physical_keys::code(key_code),
            character: None,
            dead: false,
            repeat: false,
            modifiers: held,
            composing: false,
            taken: false,
        }));
    }
    dispatch(AppEvent::Modifiers(held));
}

/// `keyUp:` — a key of the board came up.
extern "C" fn bunny_key_up(_this: Id, _sel: Sel, event: Id) {
    let key = unsafe { physical_key(event, KeyPhase::Up, false, false) };
    dispatch(AppEvent::Physical(key));
}

/// The key `event` pressed or released, as a box reads it: its place on
/// the board, what it types under shift and option, and whether it
/// repeats. Only for `keyDown:` and `keyUp:` events — AppKit refuses
/// their characters to any other.
unsafe fn physical_key(event: Id, phase: KeyPhase, composing: bool, taken: bool) -> PhysicalKey {
    unsafe {
        let key_code = msg_u16(event, sel("keyCode"));
        let flags = msg_u64(event, sel("modifierFlags"));
        let modifiers = modifiers_of(flags);
        let chord = modifiers.command || modifiers.control;
        let dead = !chord && text_argument_to_string(msg_id(event, sel("characters"))).is_empty();
        let character = if dead { None } else { typed_character(event, flags & physical_keys::TYPING_FLAGS) };
        PhysicalKey {
            phase,
            code: physical_keys::code(key_code),
            character,
            dead,
            repeat: msg_bool(event, sel("isARepeat")).get(),
            modifiers,
            composing,
            taken,
        }
    }
}

extern "C" fn bunny_right_mouse_down(this: Id, _sel: Sel, event: Id) {
    let (x, y) = unsafe { event_layout_point(this, event) };
    let modifiers = unsafe { modifiers_of(msg_u64(event, sel("modifierFlags"))) };
    dispatch(AppEvent::RightMouseDown { x, y, modifiers });
}

/// `otherMouseDown:` — every button past the first two. Number 2 is the
/// middle one and number 3 is a mouse's "back"; the rest (its forward)
/// say nothing yet.
extern "C" fn bunny_other_mouse_down(this: Id, _sel: Sel, event: Id) {
    let number = unsafe { msg_i64(event, sel("buttonNumber")) };
    if number == 3 {
        dispatch(AppEvent::Back);
        return;
    }
    if number != 2 {
        return;
    }
    let (x, y) = unsafe { event_layout_point(this, event) };
    let modifiers = unsafe { modifiers_of(msg_u64(event, sel("modifierFlags"))) };
    dispatch(AppEvent::MiddleMouseDown { x, y, modifiers });
}

/// `rightMouseUp:` — the context button lifted.
extern "C" fn bunny_right_mouse_up(this: Id, _sel: Sel, event: Id) {
    let (x, y) = unsafe { event_layout_point(this, event) };
    dispatch(AppEvent::ButtonUp { x, y, button: bunny_ui::custom::PointerButton::Secondary });
}

/// `otherMouseUp:` — the middle button lifted; the rest say nothing yet.
extern "C" fn bunny_other_mouse_up(this: Id, _sel: Sel, event: Id) {
    if unsafe { msg_i64(event, sel("buttonNumber")) } != 2 {
        return;
    }
    let (x, y) = unsafe { event_layout_point(this, event) };
    dispatch(AppEvent::ButtonUp { x, y, button: bunny_ui::custom::PointerButton::Middle });
}

extern "C" fn bunny_mouse_down(this: Id, _sel: Sel, event: Id) {
    let (x, y) = unsafe { event_layout_point(this, event) };
    // the scene's own title bar: a press on a drag region (with no
    // interactive target above it) moves the WINDOW — the event goes
    // to AppKit whole and never reaches the runtime
    let dragging = drags(this, x, y);
    if dragging {
        unsafe {
            let window = msg_id(this, sel("window"));
            msg_void_id(window, sel("performWindowDragWithEvent:"), event);
        }
        return;
    }
    // AppKit already counts: 2 is the word, 3 is the line
    let clicks = unsafe { msg_u64(event, sel("clickCount")).min(255) as u8 };
    let modifiers = unsafe { modifiers_of(msg_u64(event, sel("modifierFlags"))) };
    dispatch(AppEvent::MouseDown { x, y, clicks, modifiers });
}

extern "C" fn bunny_mouse_up(this: Id, _sel: Sel, event: Id) {
    let (x, y) = unsafe { event_layout_point(this, event) };
    dispatch(AppEvent::MouseUp { x, y });
}

/// `mouseMoved:`, `mouseDragged:` and `mouseEntered:` all land here —
/// dragged is MANDATORY: with the button held AppKit sends dragged, never
/// moved (without it the pressed visual won't release when dragging out).
extern "C" fn bunny_mouse_moved(this: Id, _sel: Sel, event: Id) {
    let (x, y) = unsafe { event_layout_point(this, event) };
    // the same flags the press reads, off the same event — what a box
    // needs to offer a command-click before the hand commits to it
    let modifiers = unsafe { modifiers_of(msg_u64(event, sel("modifierFlags"))) };
    dispatch(AppEvent::MouseMoved { x, y, modifiers });
}

/// The hand left this view. A scene presents on SEVERAL windows — its own,
/// and the popover panels and dialogs hanging from it — and leaving one of
/// them for another is not leaving the scene: the pointer is read again
/// where it now is. Only a hand over none of them has left.
///
/// The tracking areas say otherwise in two ways. A panel that comes in under
/// a still hand (the popover a press opened) takes it from the window
/// beneath, which hears an exit though the hand never moved; and a move
/// across the edge between two of the scene's windows sends one window's
/// exit and the other's entry in either order. Taken as the scene's exit,
/// either one dropped the pointer the scene still had: the hover went dark
/// and the cursor turned to the arrow until the hand moved again.
extern "C" fn bunny_mouse_exited(this: Id, _sel: Sel, event: Id) {
    match unsafe { scene_point_under_mouse(this) } {
        Some((x, y)) => {
            let modifiers = unsafe { modifiers_of(msg_u64(event, sel("modifierFlags"))) };
            dispatch(AppEvent::MouseMoved { x, y, modifiers });
        }
        None => dispatch(AppEvent::MouseExited),
    }
}

/// Where the hand is in SCENE coordinates while another of the scene's
/// windows lies under it — the window a press there would reach, so a
/// panel that lets the pointer through is never the answer. The scene is
/// the key window's, the one every input event is dispatched to; the
/// window `left` belongs to may already be detached from it (a panel
/// leaves its parent before it is ordered out).
unsafe fn scene_point_under_mouse(left: Id) -> Option<(f64, f64)> {
    unsafe {
        let app = msg_id(class("NSApplication"), sel("sharedApplication"));
        let scene = owning_window(msg_id(app, sel("keyWindow")));
        let mouse = msg_point(class("NSEvent"), sel("mouseLocation"));
        let number = msg_i64_point_i64(
            class("NSWindow"),
            sel("windowNumberAtPoint:belowWindowWithWindowNumber:"),
            mouse,
            0,
        );
        let under = msg_id_u64(app, sel("windowWithWindowNumber:"), number as u64);
        if under.is_null() || under == msg_id(left, sel("window")) || owning_window(under) != scene {
            return None;
        }
        // the scene's own window sits at its origin; a panel or a dialog
        // at the origin it was placed at, the one its events translate by
        let view = scene_view(under);
        let (dx, dy) = if owning_window(under) == under as usize {
            (0.0, 0.0)
        } else {
            PANEL_ORIGINS.with(|origins| origins.borrow().get(&(view as usize)).copied())?
        };
        let point = msg_point_point(under, sel("convertPointFromScreen:"), mouse);
        let bounds = msg_rect(view, sel("bounds"));
        let inside = point.x >= 0.0
            && point.y >= 0.0
            && point.x < bounds.size.width
            && point.y < bounds.size.height;
        inside.then(|| (point.x + dx, bounds.size.height - point.y + dy))
    }
}

/// BunnyView accepts first responder — without this, keyDown never arrives.
const extern "C" fn bunny_accepts_first_responder(_this: Id, _sel: Sel) -> ObjcBool {
    ObjcBool::YES
}

/// The raw AppKit key already extracted — the keymap gate's vocabulary.
pub struct KeyStroke {
    pub code: u16,
    pub shift: bool,
    pub control: bool,
    pub option: bool,
    pub command: bool,
    pub chars: String,
    /// The character this key TYPED, under the modifiers actually
    /// held. `charactersByApplyingModifiers:` with the event's own
    /// flags — the same selector the bare read uses, asked the other
    /// question, so one API answers both and the layout answers both
    /// the same way.
    ///
    /// NOT `charactersIgnoringModifiers`, which was here before and
    /// which nobody read: it ignores OPTION, and option is exactly the
    /// modifier that types on the layouts this framework is written
    /// for — on this machine option and the digit four make a cent
    /// sign, and that read would have answered "4".
    pub typed: Option<char>,
    /// The key's OWN character, with no modifier applied at all
    /// (`charactersByApplyingModifiers:0`) — what a `Char` pattern must
    /// match, and read through the USER'S LAYOUT, so the Brazilian
    /// keyboard this is written on needs no table of US pairs.
    pub chars_bare: String,
}

thread_local! {
    /// The shell's keyboard gate: sees keyDown BEFORE the input system.
    /// `true` = the keymap dispatched — the event dies here.
    static KEY_GATE: RefCell<Option<Box<dyn FnMut(&KeyStroke) -> bool>>> =
        const { RefCell::new(None) };
}

/// Registers the gate (the shell installs it along with the event handler).
pub fn set_key_gate(gate: Box<dyn FnMut(&KeyStroke) -> bool>) {
    KEY_GATE.with(|slot| *slot.borrow_mut() = Some(gate));
}

/// Offers `stroke` to the gate of the window `view` draws in: the keymap
/// that hears a key is the one of the window it was pressed in.
fn gate_consumed(view: Id, stroke: &KeyStroke) -> bool {
    from_view(view, || {
        KEY_GATE.with(|slot| slot.borrow_mut().as_mut().is_some_and(|gate| gate(stroke)))
    })
}

// MARK: - IME sync (the input system's SYNCHRONOUS questions)

/// The focused-field mirror that `NSTextInputClient` answers from on the
/// spot — the shell re-syncs it every frame (mutation travels through
/// events; reading travels through here). It carries the WHOLE text:
/// reconversion asks for arbitrary substrings.
#[derive(Clone)]
struct ImeMirror {
    /// The field's own text, shared — never copied for the mirror.
    text: std::sync::Arc<str>,
    selected: NSRange,
    marked: NSRange,
    caret_screen: CGRect,
}

thread_local! {
    static IME: RefCell<Option<ImeMirror>> = const { RefCell::new(None) };
    /// keyDown enters the input system (composition) only when the shell
    /// says a field is focused.
    static INTERPRET: Cell<bool> = const { Cell::new(false) };
    /// "Which UTF-16 index sits at this LAYOUT point?" — installed by
    /// the shell, capturing the runtime (zero-ivar classes: state lives
    /// beside the run loop).
    static IME_INDEX: RefCell<Option<Box<dyn Fn(f64, f64) -> Option<u64>>>> =
        const { RefCell::new(None) };
    /// "Where, on screen, is the caret rect for this UTF-16 index?" —
    /// the ranged half of firstRectForCharacterRange.
    static IME_RECT: RefCell<Option<Box<dyn Fn(u64) -> Option<CGRect>>>> =
        const { RefCell::new(None) };
    /// What the focused field holds (`TextField::autocomplete`) — kept to
    /// resolve AppKit's constant only when it changes.
    static HOLDS: Cell<Option<bunny_ui::text_input::Autocomplete>> = const { Cell::new(None) };
    /// The `NSTextContentType` constant the view answers to
    /// `contentType` — null when the focused field says nothing.
    static CONTENT_TYPE: Cell<Id> = const { Cell::new(std::ptr::null_mut()) };
}

/// The shell installs the two synchronous answers the input system may
/// ask beyond the mirror: index-at-point and rect-at-index.
pub fn set_ime_resolvers(
    index_at: Box<dyn Fn(f64, f64) -> Option<u64>>,
    rect_for: Box<dyn Fn(u64) -> Option<CGRect>>,
) {
    IME_INDEX.with(|slot| *slot.borrow_mut() = Some(index_at));
    IME_RECT.with(|slot| *slot.borrow_mut() = Some(rect_for));
}

/// The index at `(x, y)` in the field of the window `view` draws in.
fn ime_index(view: Id, x: f64, y: f64) -> Option<u64> {
    from_view(view, || {
        IME_INDEX.with(|slot| slot.borrow().as_ref().and_then(|resolve| resolve(x, y)))
    })
}

/// The screen rect at `index` in the field of the window `view` draws in.
fn ime_rect(view: Id, index: u64) -> Option<CGRect> {
    from_view(view, || {
        IME_RECT.with(|slot| slot.borrow().as_ref().and_then(|resolve| resolve(index)))
    })
}

/// The shell syncs the focused-field mirror (`None` = no focus).
pub fn sync_ime(state: Option<(std::sync::Arc<str>, NSRange, Option<NSRange>, CGRect)>) {
    INTERPRET.with(|flag| flag.set(state.is_some()));
    IME.with(|ime| {
        *ime.borrow_mut() = state.map(|(text, selected, marked, caret_screen)| ImeMirror {
            text,
            selected,
            marked: marked.unwrap_or(NSRange { location: NS_NOT_FOUND, length: 0 }),
            caret_screen,
        });
    });
}

/// The shell says what the focused field holds — the view's
/// `NSTextContent.contentType`, which the system's AutoFill reads to
/// offer the saved account to the address box, the password to the
/// password box and the one-time code to the code box.
pub fn sync_content_type(holds: Option<bunny_ui::text_input::Autocomplete>) {
    if HOLDS.with(|slot| slot.replace(holds)) == holds {
        return;
    }
    let content = bunny_ui_apple::autofill::content_type(holds, bunny_ui_apple::autofill::Kit::AppKit);
    CONTENT_TYPE.with(|slot| slot.set(content));
}

/// `contentType` — what the focused field holds, in AppKit's words; nil
/// when it says nothing.
extern "C" fn bunny_content_type(_this: Id, _sel: Sel) -> Id {
    CONTENT_TYPE.with(Cell::get)
}

/// `setContentType:` — the property is the focused FIELD's, and the
/// field says it through the scene ([`sync_content_type`]); a write
/// from outside has nothing to change.
extern "C" fn bunny_set_content_type(_this: Id, _sel: Sel, _content: Id) {}

/// The window the system's sheets hang from: the app's window that is
/// key, else the main one, else the first it opened — a `.task` that
/// asks as its view first appears runs before AppKit has made the new
/// window key. Null when the app shows no window at all.
pub fn sheet_window() -> Id {
    let ours = |window: usize| {
        WINDOWS.with(|windows| windows.borrow().iter().any(|(open, _, _)| *open == window))
    };
    unsafe {
        let app = msg_id(class("NSApplication"), sel("sharedApplication"));
        for question in ["keyWindow", "mainWindow"] {
            let owner = owning_window(msg_id(app, sel(question)));
            if owner != 0 && ours(owner) {
                return owner as Id;
            }
        }
    }
    WINDOWS.with(|windows| {
        windows.borrow().first().map_or(std::ptr::null_mut(), |(window, _, _)| *window as Id)
    })
}

#[cfg(test)]
#[path = "content_type_tests.rs"]
mod content_type_tests;

fn ime_mirror() -> Option<ImeMirror> {
    IME.with(|ime| ime.borrow().clone())
}

thread_local! {
    /// What the input system says while it reads one key: held, so the
    /// key itself is told first — see [`interpret_holding`].
    static HELD_IME: RefCell<Option<Vec<AppEvent>>> = const { RefCell::new(None) };
}

/// The input system's word: held while it reads a key, dispatched at
/// once otherwise (a candidate picked with the mouse).
fn ime_dispatch(event: AppEvent) {
    let event = HELD_IME.with(|held| match held.borrow_mut().as_mut() {
        Some(events) => {
            events.push(event);
            None
        }
        None => Some(event),
    });
    if let Some(event) = event {
        dispatch(event);
    }
}

/// Hands `event` to the input system and gives back what it said about
/// it, in order — text, marked text, commands — undelivered, so the key
/// goes first and knows whether the input method took it.
unsafe fn interpret_holding(this: Id, event: Id) -> Vec<AppEvent> {
    HELD_IME.with(|held| *held.borrow_mut() = Some(Vec::new()));
    unsafe {
        let array = msg_id_arg(class("NSArray"), sel("arrayWithObject:"), event);
        msg_void_id(this, sel("interpretKeyEvents:"), array);
    }
    HELD_IME.with(|held| held.borrow_mut().take()).unwrap_or_default()
}

extern "C" fn bunny_insert_text(_this: Id, _sel: Sel, string: Id, _replacement: NSRange) {
    let text = unsafe { text_argument_to_string(string) };
    ime_dispatch(AppEvent::ImeInsert { text });
}

extern "C" fn bunny_set_marked_text(
    _this: Id,
    _sel: Sel,
    string: Id,
    selected: NSRange,
    _replacement: NSRange,
) {
    let text = unsafe { text_argument_to_string(string) };
    ime_dispatch(AppEvent::ImeMark { text, location: selected.location, length: selected.length });
}

extern "C" fn bunny_unmark_text(_this: Id, _sel: Sel) {
    ime_dispatch(AppEvent::ImeUnmark);
}

extern "C" fn bunny_has_marked_text(_this: Id, _sel: Sel) -> ObjcBool {
    ObjcBool::new(ime_mirror().is_some_and(|ime| ime.marked.location != NS_NOT_FOUND))
}

extern "C" fn bunny_marked_range(_this: Id, _sel: Sel) -> NSRange {
    ime_mirror()
        .map(|ime| ime.marked)
        .unwrap_or(NSRange { location: NS_NOT_FOUND, length: 0 })
}

extern "C" fn bunny_selected_range(_this: Id, _sel: Sel) -> NSRange {
    ime_mirror()
        .map(|ime| ime.selected)
        .unwrap_or(NSRange { location: 0, length: 0 })
}

extern "C" fn bunny_attributed_substring(
    _this: Id,
    _sel: Sel,
    range: NSRange,
    actual: *mut NSRange,
) -> Id {
    // reconversion and candidate previews ask for arbitrary substrings
    // — answered from the mirror's full text, clamped to what exists
    let Some(ime) = ime_mirror() else {
        return std::ptr::null_mut();
    };
    let text: &str = &ime.text;
    let total = text.encode_utf16().count() as u64;
    let location = range.location.min(total);
    let length = range.length.min(total - location);
    let start = bunny_ui::text_input::utf16_to_byte(text, location as usize);
    let end = bunny_ui::text_input::utf16_to_byte(text, (location + length) as usize);
    let Ok(slice) = CString::new(&text[start..end]) else {
        return std::ptr::null_mut();
    };
    unsafe {
        if !actual.is_null() {
            *actual = NSRange { location, length };
        }
        let string =
            msg_id_cstr(class("NSString"), sel("stringWithUTF8String:"), slice.as_ptr());
        let attributed = msg_id_arg(
            msg_id(class("NSAttributedString"), sel("alloc")),
            sel("initWithString:"),
            string,
        );
        // the input system owns the answer from here
        msg_id(attributed, sel("autorelease"))
    }
}

extern "C" fn bunny_valid_attributes(_this: Id, _sel: Sel) -> Id {
    unsafe { msg_id(class("NSArray"), sel("array")) }
}

/// Where the candidate window lands: the rect at the REQUESTED index
/// (the composition's start, usually) — the caret rect as fallback.
extern "C" fn bunny_first_rect(
    this: Id,
    _sel: Sel,
    range: NSRange,
    actual: *mut NSRange,
) -> CGRect {
    if !actual.is_null() {
        unsafe { *actual = NSRange { location: range.location, length: 0 } };
    }
    let ranged = (range.location != NS_NOT_FOUND)
        .then(|| ime_rect(this, range.location))
        .flatten();
    ranged
        .or_else(|| ime_mirror().map(|ime| ime.caret_screen))
        .unwrap_or(CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 0.0, height: 0.0 },
        })
}

extern "C" fn bunny_character_index(this: Id, _sel: Sel, point: CGPoint) -> u64 {
    // dictionary lookup by mouse: screen → window → layout, then the
    // shell's resolver answers from the live field
    unsafe {
        let window = msg_id(this, sel("window"));
        if window.is_null() {
            return NS_NOT_FOUND;
        }
        let in_window = msg_point_point(window, sel("convertPointFromScreen:"), point);
        let bounds = msg_rect(this, sel("bounds"));
        // a panel (or dialog) view answers in SCENE coordinates, like
        // every other event it delivers — the same translation
        // `event_layout_point` applies
        let (dx, dy) = PANEL_ORIGINS
            .with(|origins| origins.borrow().get(&(this as usize)).copied())
            .unwrap_or((0.0, 0.0));
        let (x, y) = (in_window.x + dx, bounds.size.height - in_window.y + dy);
        ime_index(this, x, y).unwrap_or(NS_NOT_FOUND)
    }
}

extern "C" fn bunny_do_command(_this: Id, _sel: Sel, command: Sel) {
    let selector = unsafe {
        let name = sel_getName(command);
        if name.is_null() {
            return;
        }
        std::ffi::CStr::from_ptr(name).to_string_lossy().into_owned()
    };
    ime_dispatch(AppEvent::Command { selector });
}

/// The key's characters with NO modifier applied — AppKit reads the
/// user's own layout, which is why this beats any table: on a Brazilian
/// ABNT2 keyboard the physical key that types `|` under shift answers
/// its own base character here, whatever that is.
///
/// The selector arrived in macOS 10.15 (a test in this file pins that it
/// is here). Should it ever be missing, the base falls back to
/// `charactersIgnoringModifiers` — the old, shift-applied answer, which
/// is exactly today's behaviour and never a crash.
unsafe fn bare_characters(event: Id) -> String {
    unsafe {
        let selector = sel("charactersByApplyingModifiers:");
        let fallback = || text_argument_to_string(msg_id(event, sel("charactersIgnoringModifiers")));
        if !msg_bool_sel(class("NSEvent"), sel("instancesRespondToSelector:"), selector).get() {
            return fallback();
        }
        let bare = text_argument_to_string(msg_id_u64(event, selector, 0));
        // a dead key, a keypad key or a non-printing one can answer with
        // nothing at all — then the shift-applied read is still better
        // than no character, and the named-key table has already had
        // its turn anyway
        if bare.is_empty() { fallback() } else { bare }
    }
}

/// What the key put on the screen, under the modifiers held — the
/// twin of [`bare_characters`], asked with the event's own flags
/// instead of none.
///
/// A control character is not text: control and the letter A answer
/// with U+0001 here, and a box asking what was typed must not be told
/// that. The chord modifiers are dropped a level up, where the stroke
/// is made, so this only has to be honest about what it read.
unsafe fn typed_character(event: Id, flags: u64) -> Option<char> {
    unsafe {
        let selector = sel("charactersByApplyingModifiers:");
        if !msg_bool_sel(class("NSEvent"), sel("instancesRespondToSelector:"), selector).get() {
            return None;
        }
        let typed = text_argument_to_string(msg_id_u64(event, selector, flags));
        // a control character is not text, and neither is the private
        // block F700-F8FF where AppKit files its function keys — the
        // pattern already names those, by name
        typed
            .chars()
            .next()
            .filter(|char| !char.is_control() && !('\u{F700}'..='\u{F8FF}').contains(char))
    }
}

/// NSView's own `performKeyEquivalent:` — the walk into the subviews
/// this override would otherwise swallow (the page's ⌘C in a form
/// lives down there).
unsafe fn key_equivalent_super(this: Id, event: Id) -> ObjcBool {
    let sup = ObjcSuper { receiver: this, class: unsafe { class("NSView") } };
    unsafe { msg_super_bool_id(&sup, sel("performKeyEquivalent:"), event) }
}

thread_local! {
    /// The key event the gate has already heard, by its address and its
    /// timestamp's bits — see [`first_offer`].
    static OFFERED: Cell<(usize, u64)> = const { Cell::new((0, 0)) };
}

/// Is this the first time the gate is offered `event`? AppKit hands ONE
/// key event to `performKeyEquivalent:` and — when neither the views nor
/// the menu bar took it — to `keyDown:` after, and the gate must hear it
/// once: a second hearing would end a pending two-step chord with the very
/// stroke that began it. The timestamp rides with the address because an
/// event the menu consumed never reaches `keyDown:` to clear the mark, and
/// a later event may be born at the same address.
unsafe fn first_offer(event: Id) -> bool {
    let identity = unsafe { event_identity(event) };
    OFFERED.with(|offered| offered.replace(identity)) != identity
}

unsafe fn event_identity(event: Id) -> (usize, u64) {
    (event as usize, unsafe { msg_f64(event, sel("timestamp")) }.to_bits())
}

thread_local! {
    /// The key event whose press the box holding the keyboard heard — see
    /// [`tell_press`].
    static TOLD: Cell<(usize, u64)> = const { Cell::new((0, 0)) };
}

/// Tells the box holding the keyboard that `event`'s key went down, once:
/// a chord nobody bound is told before the menu bar has it, and the
/// `keyDown:` that may follow does not tell it again.
unsafe fn tell_press(event: Id, composing: bool, taken: bool) {
    let identity = unsafe { event_identity(event) };
    if TOLD.with(|told| told.replace(identity)) != identity {
        dispatch(AppEvent::Physical(unsafe { physical_key(event, KeyPhase::Down, composing, taken) }));
    }
}

/// `performKeyEquivalent:` — the keymap hears a stroke before the menu bar
/// does, and the app's chords survive the island holding the keyboard.
///
/// AppKit offers a key event to the key window's views BEFORE its main
/// menu, and this view is visited before its children. So:
/// - **while the view holds the keyboard**, every stroke the input method
///   is not composing goes to the gate here, first. A pending chord, a
///   binding scoped to a context and the reader's own rebind keep their
///   strokes, and only what the keymap declines reaches an item's key
///   equivalent — the menu is never a second keymap. `keyDown:` then does
///   not offer the same event again ([`first_offer`]).
/// - **while a hosted page holds it**, command chords only: a click on the
///   page handed it the first responder and `keyDown:` stopped arriving
///   here, and everything but a chord is the page's to type.
/// - not consumed → super, so the page keeps its own chords, and the menu
///   bar has its turn after.
extern "C" fn bunny_perform_key_equivalent(this: Id, _sel: Sel, event: Id) -> ObjcBool {
    unsafe {
        let window = msg_id(this, sel("window"));
        if window.is_null() {
            return key_equivalent_super(this, event);
        }
        let responder = msg_id(window, sel("firstResponder"));
        let holds_keyboard = std::ptr::eq(responder, this);
        let flags = msg_u64(event, sel("modifierFlags"));
        let held = modifiers_of(flags);
        let composing = ime_mirror().is_some_and(|ime| ime.marked.location != NS_NOT_FOUND);
        let offered = if holds_keyboard { !composing } else { held.command };
        if !offered || !first_offer(event) {
            return key_equivalent_super(this, event);
        }
        let code = msg_u16(event, sel("keyCode"));
        let stroke = KeyStroke {
            code,
            shift: held.shift,
            control: held.control,
            option: held.option,
            command: held.command,
            chars: text_argument_to_string(msg_id(event, sel("characters"))),
            typed: typed_character(event, flags),
            chars_bare: bare_characters(event),
        };
        if gate_consumed(this, &stroke) {
            tell_press(event, false, true);
            return ObjcBool::YES; // the keymap dispatched — the event dies here
        }
        // a chord no binding took is the box's before the menu bar's: an
        // editor hears ⌘Z go down even where the Edit menu then undoes
        if held.command {
            tell_press(event, false, false);
        }
        key_equivalent_super(this, event)
    }
}

extern "C" fn bunny_key_down(this: Id, _sel: Sel, event: Id) {
    unsafe {
        let code = msg_u16(event, sel("keyCode"));
        let flags = msg_u64(event, sel("modifierFlags"));
        let held = modifiers_of(flags);
        let stroke = KeyStroke {
            code,
            shift: held.shift,
            control: held.control,
            option: held.option,
            command: held.command,
            chars: text_argument_to_string(msg_id(event, sel("characters"))),
            typed: typed_character(event, flags),
            chars_bare: bare_characters(event),
        };

        // live IME composition: the keys belong to the IME (Esc closes
        // candidates, arrows walk the composition) — the keymap doesn't
        // steal. A stroke `performKeyEquivalent:` already offered — and the
        // gate and the menu bar both declined — is not offered twice.
        let composing = ime_mirror().is_some_and(|ime| ime.marked.location != NS_NOT_FOUND);
        if !composing && fullscreen_ops::escape_presentation(this, code) {
            return;
        }
        if !composing && first_offer(event) && gate_consumed(this, &stroke) {
            tell_press(event, false, true);
            return; // the keymap dispatched — the event dies here
        }

        // focused field without cmd: the event enters the input system —
        // IME composition comes back via insertText/setMarkedText/doCommand,
        // told after the key itself, which then knows if the IME took it
        if INTERPRET.with(|flag| flag.get()) && !stroke.command {
            let said = interpret_holding(this, event);
            let composed = composing
                || said.iter().any(|said| matches!(said, AppEvent::ImeMark { .. } | AppEvent::ImeUnmark));
            tell_press(event, composed, false);
            for said in said {
                dispatch(said);
            }
            return;
        }
        tell_press(event, false, false);
        dispatch(AppEvent::Key {
            code,
            shift: stroke.shift,
            command: stroke.command,
            chars: stroke.chars,
        });
    }
}

extern "C" fn bunny_scroll_wheel(this: Id, _sel: Sel, event: Id) {
    unsafe {
        let (x, y) = event_layout_point(this, event);
        let mut dx = msg_f64(event, sel("scrollingDeltaX"));
        let mut dy = msg_f64(event, sel("scrollingDeltaY"));
        // trackpad delivers precise points; the legacy wheel delivers line
        // TICKS — converted to points here, once
        let notched = !msg_bool(event, sel("hasPreciseScrollingDeltas")).get();
        if notched {
            dx *= bunny_ui::custom::notch();
            dy *= bunny_ui::custom::notch();
        }
        let modifiers = modifiers_of(msg_u64(event, sel("modifierFlags")));
        // NSEventPhase: MayBegin 32 and Began 1 open a gesture, Ended 8
        // and Cancelled 16 close it; the steps between, the momentum
        // after the lift (phase 0) and a notched wheel are all steps
        let phase = match msg_u64(event, sel("phase")) {
            1 | 32 => bunny_ui::custom::WheelPhase::Began,
            8 | 16 => bunny_ui::custom::WheelPhase::Ended,
            _ => bunny_ui::custom::WheelPhase::Changed,
        };
        bunny_ui::custom::deliver_wheel(notched, || {
            dispatch(AppEvent::Wheel { x, y, dx, dy, modifiers, phase });
        });
    }
}

/// The trackpad pinch. AppKit hands `magnification` as the CHANGE of
/// this step (0 = nothing, 0.5 = half again as far apart); the runtime
/// speaks in ratios, so one is added here, once.
extern "C" fn bunny_magnify(this: Id, _sel: Sel, event: Id) {
    unsafe {
        let (x, y) = event_layout_point(this, event);
        let scale = 1.0 + msg_f64(event, sel("magnification"));
        dispatch(AppEvent::Magnify { x, y, scale });
    }
}

/// `rotateWithEvent:` — two fingers twisting on the trackpad. AppKit says
/// degrees, counter-clockwise positive.
extern "C" fn bunny_rotate(this: Id, _sel: Sel, event: Id) {
    unsafe {
        let (x, y) = event_layout_point(this, event);
        let radians = f64::from(msg_f32(event, sel("rotation"))).to_radians();
        dispatch(AppEvent::Rotate { x, y, radians });
    }
}

/// AppKit's word that a drag is about to move the window's frame. It
/// comes before the first resized frame, and that is the point: the
/// presenter arms its transaction here, so the whole drag runs under
/// one contract instead of catching up on the second step.
extern "C" fn bunny_window_will_start_live_resize(_this: Id, _sel: Sel, note: Id) {
    let view = unsafe { scene_view(msg_id(note, sel("object"))) };
    crate::metal::arm_transaction_view(view, true);
}

extern "C" fn bunny_window_did_end_live_resize(_this: Id, _sel: Sel, note: Id) {
    let view = unsafe { scene_view(msg_id(note, sel("object"))) };
    crate::metal::arm_transaction_view(view, false);
    // the hand let go: one more frame NOW, so everything that held
    // back during the drag — a hosted engine's throttled size, the
    // live layers coming home — lands exact without waiting for the
    // next pointer wiggle
    dispatch_to(unsafe { msg_id(note, sel("object")) }, AppEvent::Redraw);
}

extern "C" fn bunny_window_did_resign_key(_this: Id, _sel: Sel, note: Id) {
    dispatch_to(unsafe { msg_id(note, sel("object")) }, AppEvent::ResignKey);
}

extern "C" fn bunny_window_did_become_key(_this: Id, _sel: Sel, note: Id) {
    dispatch_to(unsafe { msg_id(note, sel("object")) }, AppEvent::BecomeKey);
}

extern "C" fn bunny_slow(_this: Id, _sel: Sel, _timer: Id) {
    // the slow beat covers exactly one interval — the clocks advance by
    // the step they were promised, with no wall clock in the path
    let dt = SLOW.with(|slot| slot.get().1);
    dispatch_all(AppEvent::Frame { dt });
}

extern "C" fn bunny_tasks(_this: Id, _sel: Sel, _timer: Id) {
    dispatch_all(AppEvent::Tasks);
}

extern "C" fn bunny_window_did_resize(_this: Id, _sel: Sel, note: Id) {
    window_frame_changed(note, "resize");
}

extern "C" fn bunny_window_occlusion_changed(_this: Id, _sel: Sel, note: Id) {
    unsafe {
        let window = msg_id(note, sel("object"));
        let view = scene_view(window);
        crate::metal::observation_visibility_changed(view);
    }
}

extern "C" fn bunny_window_did_move(_this: Id, _sel: Sel, note: Id) {
    window_frame_changed(note, "move");
}

extern "C" fn bunny_window_did_change_backing(_this: Id, _sel: Sel, note: Id) {
    window_frame_changed(note, "backing");
}

// AppKit re-lays the titlebar container on every resize and on the
// way in and out of full screen, putting the buttons back where it
// wants them — so the app's placement is re-applied here. The
// notification names the window, so nothing global is needed.
//
// All three notifications answer the same way, but the tape tells
// them apart: a drag on the left or top edge moves the origin AND
// the size, so `move` and `resize` both arrive on every step.
fn window_frame_changed(note: Id, kind: &str) {
    defer_events(|| window_frame_changed_inner(note, kind));
}

fn window_frame_changed_inner(note: Id, kind: &str) {
    let window = unsafe { msg_id(note, sel("object")) };
    geometry_ops::notify(window as usize);
    if crate::trace::active() {
        unsafe {
            let view = scene_view(window);
            if !view.is_null() {
                let bounds = msg_rect(view, sel("bounds"));
                let live = msg_bool(view, sel("inLiveResize")).get();
                crate::trace::mark(
                    "R",
                    format_args!(
                        "{:.0}x{:.0} kind={kind} live={}",
                        bounds.size.width,
                        bounds.size.height,
                        u8::from(live)
                    ),
                );
            }
        }
    }
    place_traffic_lights(window);
    // the platform's word on the window itself, before the frame that
    // shows it: zoomed is the mac's maximized
    if kind == "resize" {
        let maximized = unsafe { msg_bool(window, sel("isZoomed")) }.get();
        dispatch_to(window, AppEvent::WindowState { maximized });
    }
    dispatch_to(window, AppEvent::Redraw);
}

thread_local! {
    /// Where the app asked for the native buttons, in points from the
    /// window's TOP-LEFT corner. `None` = wherever macOS puts them.
    /// Consumed by the next window BUILT — the main window's road,
    /// armed before it exists.
    static TRAFFIC_LIGHTS: Cell<Option<(f64, f64, Option<f64>)>> = const { Cell::new(None) };
    /// Every window whose buttons the app placed — the main window's
    /// scene bar, each scene-chrome DIALOG's header — with where it
    /// asked them. The frame tick walks them all, and a frame-changed
    /// notification looks its own window up here.
    static PLACED_LIGHTS: RefCell<Vec<(Id, (f64, f64, Option<f64>))>> =
        const { RefCell::new(Vec::new()) };
}

/// The app's answer to "where do the buttons sit", set once before the
/// window is built.
pub fn set_traffic_lights(at: Option<(f64, f64, Option<f64>)>) {
    TRAFFIC_LIGHTS.with(|slot| slot.set(at));
}

/// Registers one window's placement and applies it once — the window
/// is known here, unlike [`set_traffic_lights`]'s pre-build moment.
fn adopt_traffic_lights(window: Id, at: (f64, f64, Option<f64>)) {
    PLACED_LIGHTS.with(|slot| {
        let mut placed = slot.borrow_mut();
        match placed.iter_mut().find(|(held, _)| *held == window) {
            Some(entry) => entry.1 = at,
            None => placed.push((window, at)),
        }
    });
    place_traffic_lights(window);
}

/// Puts the buttons back if AppKit moved them — cheap enough to ask
/// every frame, and silent when there is nothing to do.
///
/// It has to be asked that often. `setTitle:` re-lays the titlebar
/// container, and so does a resize, a trip through full screen, and
/// every other thing that touches the window's chrome; there is no
/// notification for "the container laid out". Three frame reads and a
/// comparison per window is cheaper than being wrong.
pub fn keep_traffic_lights() {
    let windows: Vec<Id> =
        PLACED_LIGHTS.with(|slot| slot.borrow().iter().map(|(window, _)| *window).collect());
    for window in windows {
        place_traffic_lights(window);
    }
}

/// The three standard buttons, in the order they sit.
const WINDOW_BUTTONS: [u64; 3] = [0, 1, 2]; // close, miniaturize, zoom

thread_local! {
    /// The buttons as macOS made them — `(x, width, height)` each,
    /// read the FIRST time we see them and never again. Every
    /// placement measures from this, because reading a frame we
    /// already moved would compound the scale on every tick.
    static NATURAL_LIGHTS: RefCell<Vec<(f64, f64, f64)>> = const { RefCell::new(Vec::new()) };
}

/// The system's own frame for one button, remembered.
fn natural_light(index: usize, seen: CGRect) -> CGRect {
    NATURAL_LIGHTS.with(|slot| {
        let mut natural = slot.borrow_mut();
        if natural.len() <= index {
            natural.resize(index + 1, (0.0, 0.0, 0.0));
            natural[index] = (seen.origin.x, seen.size.width, seen.size.height);
        }
        let (x, width, height) = natural[index];
        CGRect {
            origin: CGPoint { x, y: seen.origin.y },
            size: CGSize { width, height },
        }
    })
}

/// One button's frame, moved. The container counts from the BOTTOM,
/// like every AppKit view, and the app counts from the top, like every
/// designer: the flip lives here, alone, where a test can reach it
/// without a window.
///
/// `shift` is how far this button sits from the first one — the
/// system's own spacing, which the placement never touches.
fn light_frame(
    container_height: f64,
    frame: CGRect,
    at: (f64, f64),
    shift: f64,
    size: Option<f64>,
) -> CGRect {
    let (x, y) = at;
    // the circle IS the button's box — a smaller frame draws a smaller
    // light — so one number scales the button AND the distance to the
    // one before it: the group shrinks whole, gaps and all
    let scale = match (size, frame.size.height) {
        (Some(size), height) if height > 0.0 => size / height,
        _ => 1.0,
    };
    let side = CGSize {
        width: frame.size.width * scale,
        height: frame.size.height * scale,
    };
    CGRect {
        origin: CGPoint {
            x: x + shift * scale,
            y: container_height - y - side.height,
        },
        size: side,
    }
}

/// Moves the traffic lights to where the app asked.
///
/// There is no AppKit call for this: with a transparent titlebar and
/// full-size content, the system leaves the buttons centred in the bar
/// it WOULD have drawn — a standard 28 points — and a scene that draws
/// a taller bar gets them sitting high. So the buttons are moved by
/// hand inside the titlebar container that holds them.
///
/// The container counts from the BOTTOM, like every AppKit view, and
/// the app counts from the top, like every designer: the flip happens
/// here, once. The horizontal spacing between the three is the
/// system's own — only the group moves.
pub fn place_traffic_lights(window: Id) {
    if window.is_null() {
        return;
    }
    // the window's own ask — a window nobody registered keeps the
    // system's placement (a Native-chrome dialog, a plain window)
    let Some((x, y, size)) = PLACED_LIGHTS.with(|slot| {
        slot.borrow().iter().find(|(held, _)| *held == window).map(|(_, at)| *at)
    }) else {
        return;
    };
    // Full screen moves the buttons into AppKit's shorter, sliding title bar.
    // Leave its geometry alone and resume scene placement on return.
    if fullscreen_ops::is_full(window) {
        return;
    }
    unsafe {
        for (index, kind) in WINDOW_BUTTONS.into_iter().enumerate() {
            let button = msg_id_u64(window, sel("standardWindowButton:"), kind);
            if button.is_null() {
                continue;
            }
            let frame = msg_rect(button, sel("frame"));
            let container = msg_id(button, sel("superview"));
            if container.is_null() {
                continue;
            }
            let bounds = msg_rect(container, sel("bounds"));
            // measured from the SYSTEM's own geometry, remembered the
            // first time we saw it: reading the current frame would
            // compound the scale a little more on every tick
            let natural = natural_light(index, frame);
            let shift = natural.origin.x - natural_light(0, frame).origin.x;
            let placed = light_frame(bounds.size.height, natural, (x, y), shift, size);
            // a no-op must cost nothing: setting the same frame every
            // frame would dirty the titlebar for no reason
            if placed.origin.x != frame.origin.x
                || placed.origin.y != frame.origin.y
                || placed.size.width != frame.size.width
            {
                msg_void_rect(button, sel("setFrame:"), placed);
            }
        }
    }
}

#[derive(Default)]
struct ModalWindows {
    scopes: modal::ModalScopes,
    disabled: HashMap<usize, [bool; 3]>,
}

thread_local! {
    // Only the parent and lower dialogs in this scene refuse key/main.
    // Native addresses stay inside the main-thread AppKit boundary.
    static MODAL_WINDOWS: RefCell<ModalWindows> = RefCell::default();
}

extern "C" fn bunny_window_can_become_key(this: Id, _sel: Sel) -> ObjcBool {
    ObjcBool::new(!MODAL_WINDOWS.with(|state| state.borrow().scopes.is_blocked(this as usize)))
}

/// Mirrors layout's modal order before making its top window key. These
/// are child windows with framework-managed modality, not `AppKit` sheets.
pub fn set_window_modals(parent: &WindowHandle, dialogs: &[WindowHandle]) {
    update_modal_scopes(|scopes| {
        scopes.set(
            parent.raw_window(),
            dialogs.iter().map(WindowHandle::raw_window).collect(),
        );
    });
}

fn update_modal_scopes(change: impl FnOnce(&mut modal::ModalScopes)) {
    let (restore, block) = MODAL_WINDOWS.with(|state| {
        let mut state = state.borrow_mut();
        change(&mut state.scopes);
        let blocked: Vec<_> = state.scopes.blocked().collect();
        let restore: Vec<_> = state
            .disabled
            .iter()
            .filter(|(window, _)| !blocked.contains(window))
            .map(|(&window, &buttons)| (window, buttons))
            .collect();
        for (window, _) in &restore {
            state.disabled.remove(window);
        }
        let block: Vec<_> = blocked
            .into_iter()
            .filter(|window| !state.disabled.contains_key(window))
            .collect();
        (restore, block)
    });
    // AppKit may synchronously ask for key eligibility during a transition.
    // No registry borrow survives an Objective-C call.
    for (window, buttons) in restore {
        set_standard_buttons(window, buttons);
    }
    for window in block {
        let buttons = WINDOW_BUTTONS.map(|kind| unsafe {
            let button = msg_id_u64(window as Id, sel("standardWindowButton:"), kind);
            !button.is_null() && msg_bool(button, sel("isEnabled")).get()
        });
        MODAL_WINDOWS.with(|state| state.borrow_mut().disabled.insert(window, buttons));
        set_standard_buttons(window, [false; 3]);
    }
}

fn set_standard_buttons(window: usize, enabled: [bool; 3]) {
    for (kind, enabled) in WINDOW_BUTTONS.into_iter().zip(enabled) {
        unsafe {
            let button = msg_id_u64(window as Id, sel("standardWindowButton:"), kind);
            if !button.is_null() {
                msg_void_bool(button, sel("setEnabled:"), ObjcBool::new(enabled));
            }
        }
    }
}

// MARK: - The dialog delegate

/// `windowShouldClose:` on a dialog — the red button. The answer is
/// always NO: the window never closes itself; the shell hears the
/// event, runs the overlay's dismissal, and the flipped binding is
/// what takes the window down (the same road the app's Escape takes).
extern "C" fn bunny_dialog_should_close(_this: Id, _sel: Sel, sender: Id) -> ObjcBool {
    dispatch_to(sender, AppEvent::DialogClose { window: sender as usize });
    ObjcBool::NO
}

/// A dialog's frame moved — a user drag, a resize step, the zoom
/// button. The dialog's OWN lights go back (AppKit re-lays the
/// titlebar container on every resize, and a scene-chrome dialog
/// placed them in its header; the registry answers per window, so a
/// Native-chrome dialog is a no-op here), then one Redraw: the blit
/// pulls the window's rect into the runtime and the pass re-lays the
/// dialog's content inside it.
extern "C" fn bunny_dialog_frame_changed(_this: Id, _sel: Sel, note: Id) {
    let window = unsafe { msg_id(note, sel("object")) };
    geometry_ops::notify_dialog(window as usize);
    place_traffic_lights(window);
    dispatch_to(window, AppEvent::Redraw);
}

/// The dialog's own word that a drag is starting — its presenter arms
/// its transaction here, for the reason the main window's does
/// ([`bunny_window_will_start_live_resize`]): the first resized frame
/// has to already run under the contract.
extern "C" fn bunny_dialog_will_start_live_resize(_this: Id, _sel: Sel, note: Id) {
    let window = unsafe { msg_id(note, sel("object")) };
    let view = unsafe { msg_id(window, sel("contentView")) };
    crate::metal::arm_transaction_view(view, true);
}

/// The hand let go of a dialog: the contract comes off and one exact
/// frame lands, like the main window's own end-of-drag.
extern "C" fn bunny_dialog_did_end_live_resize(this: Id, sel_: Sel, note: Id) {
    let window = unsafe { msg_id(note, sel("object")) };
    let view = unsafe { msg_id(window, sel("contentView")) };
    crate::metal::arm_transaction_view(view, false);
    bunny_dialog_frame_changed(this, sel_, note);
}

/// Key travels on a dialog like on the main window — cmd-tab away
/// pauses the decorations and closes the dialog's own popovers (the
/// dialog itself stands: it is a window).
extern "C" fn bunny_dialog_did_resign_key(_this: Id, _sel: Sel, note: Id) {
    dispatch_to(unsafe { msg_id(note, sel("object")) }, AppEvent::ResignKey);
}

extern "C" fn bunny_dialog_did_become_key(_this: Id, _sel: Sel, note: Id) {
    dispatch_to(unsafe { msg_id(note, sel("object")) }, AppEvent::BecomeKey);
}

extern "C" fn bunny_blink(_this: Id, _sel: Sel, _timer: Id) {
    dispatch_all(AppEvent::Blink);
}

extern "C" fn bunny_frame(_this: Id, _sel: Sel, link: Id) {
    // whatever re-laid the chrome since the last tick, the buttons go
    // back — the check is three reads and it usually does nothing
    keep_traffic_lights();
    let (dt, beat) = unsafe {
        let last = msg_f64(link, sel("timestamp"));
        let next = msg_f64(link, sel("targetTimestamp"));
        // the refresh an app drawing on its own clock aims at, on the
        // clock `Instant` reads
        let now = CACurrentMediaTime();
        let left = (next - now).clamp(0.0, 1.0);
        if bunny_ui_apple::trace::active() {
            let tape = bunny_ui_apple::trace::clock_ms();
            bunny_ui_apple::trace::mark(
                "Y",
                format_args!(
                    "vsync={:.2} target={:.2}",
                    tape + (last - now) * 1000.0,
                    tape + (next - now) * 1000.0
                ),
            );
        }
        let beat = bunny_ui::vsync::DisplayBeat {
            target: std::time::Instant::now() + std::time::Duration::from_secs_f64(left),
            interval: std::time::Duration::from_secs_f64((next - last).clamp(0.0, 1.0)),
        };
        // the first tick after a resume reports the whole pause as the
        // gap — a clamped step keeps springs continuous instead of
        // teleporting them
        ((next - last).clamp(0.0, 1.0 / 30.0), beat)
    };
    bunny_ui::vsync::deliver(beat);
    dispatch_all(AppEvent::Frame { dt });
}

extern "C" fn bunny_window_will_close(_this: Id, _sel: Sel, note: Id) {
    unsafe {
        let closing = msg_id(note, sel("object")) as usize;
        // Everything this window is the key to goes with it, and it goes
        // FIRST. A closed window's pointer is a freed object, and the
        // registries here are walked by the frame beat — which keeps
        // ticking now that closing a window no longer ends the app.
        forget_window(closing);
        let survivor = WINDOWS.with(|windows| {
            let mut windows = windows.borrow_mut();
            windows.retain(|(window, _, _)| *window != closing);
            windows.first().copied()
        });
        // the beat hangs off a window's view: when that window is the
        // one leaving, it moves to a survivor — otherwise the app that
        // opened the door and closed it would animate no more
        if let Some((window, view, delegate)) = survivor
            && BEAT_OWNER.with(Cell::get) == closing
        {
            LINK.with(|slot| {
                let link = slot.replace(std::ptr::null_mut());
                if !link.is_null() {
                    msg_void(link, sel("invalidate"));
                }
            });
            start_beat(window as Id, view, delegate);
        }
        let last = survivor.is_none();
        // the app goes down with its LAST window, not with any window:
        // a second Trinity closing is a window closing, and the one
        // still open keeps the process.
        if !last {
            dispatch_to(msg_id(note, sel("object")), AppEvent::WindowClosed);
            return;
        }
        // the link retains its target (the delegate) — break the tie
        // before the app goes down
        LINK.with(|slot| {
            let link = slot.replace(std::ptr::null_mut());
            if !link.is_null() {
                msg_void(link, sel("invalidate"));
            }
        });
        let app = msg_id(class("NSApplication"), sel("sharedApplication"));
        msg_void_id(app, sel("terminate:"), std::ptr::null_mut());
    }
}

thread_local! {
    /// One slow housekeeping timer, retained by its run loop even while
    /// parked. Replacing the beat owner invalidates the old timer first.
    static BLINK: Cell<Id> = const { Cell::new(std::ptr::null_mut()) };
    static BLINKING: Cell<bool> = const { Cell::new(false) };
    static BLINK_WANTS: RefCell<SlowTicks> = const { RefCell::new(SlowTicks(Vec::new())) };
    /// The window's display link — born paused; the shell resumes it
    /// only while animations run. Zero-ivar classes: per-window state
    /// lives beside the run loop (the backing-store pattern).
    static LINK: Cell<Id> = const { Cell::new(std::ptr::null_mut()) };
    /// The slow beat: `(timer, interval)`. Alive only while loop clocks
    /// are the sole animation — one wake per step instead of a display
    /// rate of empty ticks.
    static SLOW: Cell<(Id, f64)> = const { Cell::new((std::ptr::null_mut(), 0.0)) };
    /// The window delegate — the target the slow timer fires at.
    static DELEGATE: Cell<Id> = const { Cell::new(std::ptr::null_mut()) };
    /// The task clock's alarm: one repeating timer with a far period,
    /// re-aimed at the nearest sleeper's deadline with `setFireDate:` — a
    /// timer made and invalidated per deadline churned the run loop.
    static TASKS: Cell<Id> = const { Cell::new(std::ptr::null_mut()) };
    /// Where the alarm points now, by the wall; a re-aim within half a
    /// millisecond of it is skipped.
    static TASKS_AIM: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
}

/// The slow clock serves every window that still has work for it.
#[derive(Default)]
struct SlowTicks(Vec<(usize, bool)>);

impl SlowTicks {
    fn set(&mut self, window: usize, needed: bool) -> bool {
        match self.0.iter_mut().find(|(open, _)| *open == window) {
            Some(entry) => entry.1 = needed,
            None => self.0.push((window, needed)),
        }
        self.any()
    }

    fn remove(&mut self, window: usize) -> bool {
        self.0.retain(|(open, _)| *open != window);
        self.any()
    }

    fn any(&self) -> bool {
        self.0.iter().any(|(_, needed)| *needed)
    }
}

/// One window asks for the slow clock; an idle window cannot park it
/// under another window's caret, deadline or pending frame.
pub(crate) fn want_blink(window: usize, needed: bool) {
    let needed = BLINK_WANTS.with(|wants| wants.borrow_mut().set(window, needed));
    set_blinking(needed);
}

fn set_blinking(needed: bool) {
    let timer = BLINK.with(Cell::get);
    if timer.is_null() || BLINKING.with(|running| running.replace(needed)) == needed {
        return;
    }
    unsafe {
        let date = if needed {
            msg_id_f64(class("NSDate"), sel("dateWithTimeIntervalSinceNow:"), 0.5)
        } else {
            msg_id(class("NSDate"), sel("distantFuture"))
        };
        msg_void_id(timer, sel("setFireDate:"), date);
    }
}

unsafe fn install_blink(delegate: Id) {
    unsafe {
        let old = BLINK.with(|slot| slot.replace(std::ptr::null_mut()));
        if !old.is_null() {
            msg_void(old, sel("invalidate"));
        }
        let timer = msg_timer(
            class("NSTimer"),
            sel("scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:"),
            0.5,
            delegate,
            sel("bunnyBlink:"),
            std::ptr::null_mut(),
            ObjcBool::YES,
        );
        msg_void_id(timer, sel("setFireDate:"), msg_id(class("NSDate"), sel("distantFuture")));
        BLINK.with(|slot| slot.set(timer));
        BLINKING.with(|running| running.set(false));
        set_blinking(BLINK_WANTS.with(|wants| wants.borrow().any()));
    }
}

/// How fast the shell drives frames — the ffi twin of the runtime's
/// pace, chosen after every present.
#[derive(Clone, Copy, PartialEq)]
pub enum DriverPace {
    /// The display link runs — springs and flights are moving.
    Full,
    /// Only loop clocks live: a repeating timer beats once per step.
    Slow(f64),
    /// Nothing moves.
    Off,
}

impl DriverPace {
    /// The pace that serves both: the link serves everything, and of two
    /// slow beats the shorter step serves both clocks.
    fn faster(self, other: DriverPace) -> DriverPace {
        match (self, other) {
            (DriverPace::Full, _) | (_, DriverPace::Full) => DriverPace::Full,
            (DriverPace::Slow(a), DriverPace::Slow(b)) => DriverPace::Slow(a.min(b)),
            (DriverPace::Slow(step), DriverPace::Off) | (DriverPace::Off, DriverPace::Slow(step)) => {
                DriverPace::Slow(step)
            }
            (DriverPace::Off, DriverPace::Off) => DriverPace::Off,
        }
    }
}

thread_local! {
    /// The pace EACH window wants. The driver is one for the app, and every
    /// window's handler says its own pace at the tail of every event: with
    /// one slot, the last window to speak decided — an idle window paused
    /// the link under another window's spring, and would pause it under
    /// another window's pending frames.
    static BEAT_WANTS: RefCell<Vec<(usize, DriverPace)>> = const { RefCell::new(Vec::new()) };
}

/// One window says the pace it wants; the driver runs at the fastest pace
/// any window wants. `true` = the display link runs now.
pub fn want_beat(window: usize, pace: DriverPace) -> bool {
    let effective = BEAT_WANTS.with(|wants| {
        let mut wants = wants.borrow_mut();
        match wants.iter_mut().find(|(open, _)| *open == window) {
            Some(entry) => entry.1 = pace,
            None => wants.push((window, pace)),
        }
        wants.iter().fold(DriverPace::Off, |pace, (_, wanted)| pace.faster(*wanted))
    });
    set_frame_driver(effective);
    effective == DriverPace::Full
}

/// The far period of the task alarm: it fires only where it is aimed.
const TASKS_FAR: f64 = 3600.0;

/// Aims the task alarm at the nearest sleeper's deadline, `left` seconds
/// away — or parks it (`None`) when no task sleeps. The alarm fires
/// [`AppEvent::Tasks`]; the handler brings the task clock up to the wall,
/// polls, and asks the engine whether anything changed. A sleeper no
/// longer keeps the display link beating.
pub fn aim_tasks(left: Option<f64>) {
    let delegate = DELEGATE.with(|slot| slot.get());
    if delegate.is_null() {
        return;
    }
    // With no sleeper there is no alarm to create. A freshly scheduled
    // repeating timer would otherwise keep its first hourly fire date:
    // TASKS_AIM starts empty, so the parking branch below cannot move it.
    if left.is_none() && TASKS.with(Cell::get).is_null() {
        return;
    }
    let timer = TASKS.with(|slot| {
        let timer = slot.get();
        if !timer.is_null() {
            return timer;
        }
        let fresh = unsafe {
            msg_timer(
                class("NSTimer"),
                sel("scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:"),
                TASKS_FAR,
                delegate,
                sel("bunnyTasks:"),
                std::ptr::null_mut(),
                ObjcBool::YES,
            )
        };
        // a millisecond of tolerance lets the system fold the alarm into
        // a wake it makes anyway
        unsafe { msg_void_f64(fresh, sel("setTolerance:"), 0.001) };
        slot.set(fresh);
        fresh
    });
    match left {
        None => {
            if TASKS_AIM.with(|aim| aim.replace(None)).is_some() {
                let far = unsafe { msg_id(class("NSDate"), sel("distantFuture")) };
                unsafe { msg_void_id(timer, sel("setFireDate:"), far) };
            }
        }
        Some(left) => {
            let left = left.max(0.0005);
            let target = std::time::Instant::now() + std::time::Duration::from_secs_f64(left);
            let same = TASKS_AIM.with(|aim| aim.get()).is_some_and(|aim| {
                let apart = if aim > target { aim - target } else { target - aim };
                apart < std::time::Duration::from_micros(500)
            });
            if same {
                return;
            }
            TASKS_AIM.with(|aim| aim.set(Some(target)));
            let date = unsafe { msg_id_f64(class("NSDate"), sel("dateWithTimeIntervalSinceNow:"), left) };
            unsafe { msg_void_id(timer, sel("setFireDate:"), date) };
        }
    }
}

/// Points the frame driver at the pace the moment deserves. Without a
/// display link (an older macOS) `Full` is a no-op — animations then
/// complete instantly; the slow beat works everywhere (it is a plain
/// timer).
pub fn set_frame_driver(pace: DriverPace) {
    let full = pace == DriverPace::Full;
    LINK.with(|slot| {
        let link = slot.get();
        // sent every time, unchanged or not: AppKit pauses a view's link
        // on its own when it judges the window covered (some displays never
        // report it visible), and only this keeps the beat coming
        if !link.is_null() {
            unsafe { msg_void_bool(link, sel("setPaused:"), ObjcBool::new(!full)) };
        }
    });
    SLOW.with(|slot| {
        let (timer, interval) = slot.get();
        match pace {
            DriverPace::Slow(wanted) => {
                if !timer.is_null() && (interval - wanted).abs() < f64::EPSILON {
                    return;
                }
                if !timer.is_null() {
                    unsafe { msg_void(timer, sel("invalidate")) };
                }
                let delegate = DELEGATE.with(|slot| slot.get());
                if delegate.is_null() {
                    return;
                }
                let fresh = unsafe {
                    msg_timer(
                        class("NSTimer"),
                        sel("scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:"),
                        wanted,
                        delegate,
                        sel("bunnySlow:"),
                        std::ptr::null_mut(),
                        ObjcBool::YES,
                    )
                };
                slot.set((fresh, wanted));
            }
            DriverPace::Full | DriverPace::Off => {
                if !timer.is_null() {
                    unsafe { msg_void(timer, sel("invalidate")) };
                    slot.set((std::ptr::null_mut(), 0.0));
                }
            }
        }
    });
}


static REGISTER_CLASSES: Once = Once::new();

unsafe fn register_classes() {
    REGISTER_CLASSES.call_once(|| unsafe {
        let types = CString::new("v@:@").expect("type encoding");

        let view = objc_allocateClassPair(
            class("NSView"),
            CString::new("BunnyView").expect("name").as_ptr(),
            0,
        );
        accessibility::register_view(view);
        class_addMethod(
            view,
            sel("mouseDown:"),
            bunny_mouse_down as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(view, sel("mouseUp:"), bunny_mouse_up as *const c_void, types.as_ptr());
        class_addMethod(view, sel("draggingEntered:"), bunny_drag_preview as *const c_void, c"Q@:@".as_ptr());
        class_addMethod(view, sel("draggingUpdated:"), bunny_drag_preview as *const c_void, c"Q@:@".as_ptr());
        class_addMethod(view, sel("performDragOperation:"), bunny_file_drop as *const c_void, objc_bool::OBJECT.as_ptr());
        class_addMethod(view, sel("draggingExited:"), bunny_drag_exit as *const c_void, types.as_ptr());
        class_addMethod(view, sel("concludeDragOperation:"), bunny_drag_exit as *const c_void, types.as_ptr());

        class_addMethod(
            view,
            sel("rightMouseDown:"),
            bunny_right_mouse_down as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            view,
            sel("otherMouseDown:"),
            bunny_other_mouse_down as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            view,
            sel("mouseMoved:"),
            bunny_mouse_moved as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            view,
            sel("mouseDragged:"),
            bunny_mouse_moved as *const c_void,
            types.as_ptr(),
        );
        // with the right or the middle button held AppKit sends these,
        // never moved: a box holding the press hears every one
        for name in ["rightMouseDragged:", "otherMouseDragged:"] {
            class_addMethod(view, sel(name), bunny_mouse_moved as *const c_void, types.as_ptr());
        }
        class_addMethod(view, sel("rightMouseUp:"), bunny_right_mouse_up as *const c_void, types.as_ptr());
        class_addMethod(view, sel("otherMouseUp:"), bunny_other_mouse_up as *const c_void, types.as_ptr());
        class_addMethod(view, sel("rotateWithEvent:"), bunny_rotate as *const c_void, types.as_ptr());
        class_addMethod(
            view,
            sel("mouseEntered:"),
            bunny_mouse_moved as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            view,
            sel("mouseExited:"),
            bunny_mouse_exited as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            view,
            sel("cursorUpdate:"),
            bunny_cursor_update as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            view,
            sel("scrollWheel:"),
            bunny_scroll_wheel as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            view,
            sel("magnifyWithEvent:"),
            bunny_magnify as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            view,
            sel("keyDown:"),
            bunny_key_down as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            view,
            sel("flagsChanged:"),
            bunny_flags_changed as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(view, sel("keyUp:"), bunny_key_up as *const c_void, types.as_ptr());
        // the chord road that survives a hosted page holding the
        // first responder — see bunny_perform_key_equivalent
        let key_equivalent_types = objc_bool::OBJECT;
        class_addMethod(
            view,
            sel("performKeyEquivalent:"),
            bunny_perform_key_equivalent as *const c_void,
            key_equivalent_types.as_ptr(),
        );
        let draw_types = CString::new("v@:{CGRect={CGPoint=dd}{CGSize=dd}}").expect("type encoding");
        class_addMethod(
            view,
            sel("drawRect:"),
            bunny_draw_rect as *const c_void,
            draw_types.as_ptr(),
        );
        let bool_getter = objc_bool::GETTER;
        class_addMethod(
            view,
            sel("acceptsFirstResponder"),
            bunny_accepts_first_responder as *const c_void,
            bool_getter.as_ptr(),
        );

        // NSTextInputClient — the input system's door (real IME)
        let encode = |types: &str| CString::new(types).expect("type encoding");
        let insert_types = encode("v@:@{_NSRange=QQ}");
        class_addMethod(
            view,
            sel("insertText:replacementRange:"),
            bunny_insert_text as *const c_void,
            insert_types.as_ptr(),
        );
        let mark_types = encode("v@:@{_NSRange=QQ}{_NSRange=QQ}");
        class_addMethod(
            view,
            sel("setMarkedText:selectedRange:replacementRange:"),
            bunny_set_marked_text as *const c_void,
            mark_types.as_ptr(),
        );
        let void_types = encode("v@:");
        class_addMethod(
            view,
            sel("unmarkText"),
            bunny_unmark_text as *const c_void,
            void_types.as_ptr(),
        );
        class_addMethod(
            view,
            sel("hasMarkedText"),
            bunny_has_marked_text as *const c_void,
            bool_getter.as_ptr(),
        );
        let range_types = encode("{_NSRange=QQ}@:");
        class_addMethod(
            view,
            sel("markedRange"),
            bunny_marked_range as *const c_void,
            range_types.as_ptr(),
        );
        class_addMethod(
            view,
            sel("selectedRange"),
            bunny_selected_range as *const c_void,
            range_types.as_ptr(),
        );
        let substring_types = encode("@@:{_NSRange=QQ}^{_NSRange=QQ}");
        class_addMethod(
            view,
            sel("attributedSubstringForProposedRange:actualRange:"),
            bunny_attributed_substring as *const c_void,
            substring_types.as_ptr(),
        );
        let attrs_types = encode("@@:");
        class_addMethod(
            view,
            sel("validAttributesForMarkedText"),
            bunny_valid_attributes as *const c_void,
            attrs_types.as_ptr(),
        );
        let rect_types = encode("{CGRect={CGPoint=dd}{CGSize=dd}}@:{_NSRange=QQ}^{_NSRange=QQ}");
        class_addMethod(
            view,
            sel("firstRectForCharacterRange:actualRange:"),
            bunny_first_rect as *const c_void,
            rect_types.as_ptr(),
        );
        let index_types = encode("Q@:{CGPoint=dd}");
        class_addMethod(
            view,
            sel("characterIndexForPoint:"),
            bunny_character_index as *const c_void,
            index_types.as_ptr(),
        );
        let command_types = encode("v@::");
        class_addMethod(
            view,
            sel("doCommandBySelector:"),
            bunny_do_command as *const c_void,
            command_types.as_ptr(),
        );
        let protocol = objc_getProtocol(
            CString::new("NSTextInputClient").expect("name").as_ptr(),
        );
        if !protocol.is_null() {
            class_addProtocol(view, protocol);
        }

        // NSTextContent — what the focused field holds, for AutoFill
        let content_types = encode("@@:");
        class_addMethod(
            view,
            sel("contentType"),
            bunny_content_type as *const c_void,
            content_types.as_ptr(),
        );
        let set_content_types = encode("v@:@");
        class_addMethod(
            view,
            sel("setContentType:"),
            bunny_set_content_type as *const c_void,
            set_content_types.as_ptr(),
        );
        let protocol = objc_getProtocol(c"NSTextContent".as_ptr());
        if !protocol.is_null() {
            class_addProtocol(view, protocol);
        }

        // the Edit menu's standard selectors, sent to the first responder,
        // and the question the menu asks before it draws them enabled
        for edit in bunny_ui::menu::Edit::ALL {
            class_addMethod(
                view,
                sel(crate::menu::edit_selector(edit)),
                bunny_view_edit as *const c_void,
                types.as_ptr(),
            );
        }
        let validate_types = objc_bool::OBJECT;
        class_addMethod(
            view,
            sel("validateMenuItem:"),
            bunny_view_validate as *const c_void,
            validate_types.as_ptr(),
        );

        objc_registerClassPair(view);

        // the target every command on the menu bar is sent to
        let target = objc_allocateClassPair(
            class("NSObject"),
            CString::new("BunnyMenuTarget").expect("name").as_ptr(),
            0,
        );
        class_addMethod(target, sel("bunnyMenuPick:"), bunny_menu_pick as *const c_void, types.as_ptr());
        class_addMethod(
            target,
            sel("validateMenuItem:"),
            bunny_menu_validate as *const c_void,
            validate_types.as_ptr(),
        );
        objc_registerClassPair(target);

        let delegate = objc_allocateClassPair(
            class("NSObject"),
            CString::new("BunnyDelegate").expect("name").as_ptr(),
            0,
        );
        class_addMethod(
            delegate,
            sel("windowDidChangeOcclusionState:"),
            bunny_window_occlusion_changed as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            delegate,
            sel("windowDidResize:"),
            bunny_window_did_resize as *const c_void,
            types.as_ptr(),
        );
        // a monitor drag or scale flip must repaint NOW — without this,
        // the next pointer wiggle would be the first frame at the new
        // scale (blurry until then on a CAMetalLayer)
        class_addMethod(
            delegate,
            sel("windowDidChangeBackingProperties:"),
            bunny_window_did_change_backing as *const c_void,
            types.as_ptr(),
        );
        // a moved window re-clamps its popovers against the screen —
        // the child panels FOLLOW by AppKit's own hand; this repaint
        // only re-runs the overlay geometry
        class_addMethod(
            delegate,
            sel("windowDidMove:"),
            bunny_window_did_move as *const c_void,
            types.as_ptr(),
        );
        // the presenter's anti-tear contract is armed on AppKit's own
        // word, one beat BEFORE the frame that would show the seam
        class_addMethod(
            delegate,
            sel("windowWillStartLiveResize:"),
            bunny_window_will_start_live_resize as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            delegate,
            sel("windowDidEndLiveResize:"),
            bunny_window_did_end_live_resize as *const c_void,
            types.as_ptr(),
        );
        // switching away closes the open popovers, the platform's way
        class_addMethod(
            delegate,
            sel("windowDidResignKey:"),
            bunny_window_did_resign_key as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            delegate,
            sel("windowDidBecomeKey:"),
            bunny_window_did_become_key as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            delegate,
            sel("bunnyBlink:"),
            bunny_blink as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            delegate,
            sel("bunnySlow:"),
            bunny_slow as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            delegate,
            sel("bunnyTasks:"),
            bunny_tasks as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            delegate,
            sel("bunnyFrame:"),
            bunny_frame as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            delegate,
            sel("windowWillClose:"),
            bunny_window_will_close as *const c_void,
            types.as_ptr(),
        );
        // the trips into and out of full screen, whoever asked for them
        for (selector, method) in [
            ("windowWillEnterFullScreen:", fullscreen_ops::will_enter as extern "C" fn(Id, Sel, Id)),
            ("windowDidEnterFullScreen:", fullscreen_ops::did_enter),
            ("windowWillExitFullScreen:", fullscreen_ops::will_exit),
            ("windowDidExitFullScreen:", fullscreen_ops::did_exit),
            ("windowDidFailToEnterFullScreen:", fullscreen_ops::did_fail_enter),
            ("windowDidFailToExitFullScreen:", fullscreen_ops::did_fail_exit),
        ] {
            class_addMethod(delegate, sel(selector), method as *const c_void, types.as_ptr());
        }
        let options_types = CString::new("Q@:@Q").expect("type encoding");
        class_addMethod(
            delegate,
            sel("window:willUseFullScreenPresentationOptions:"),
            fullscreen_ops::presentation_for as *const c_void,
            options_types.as_ptr(),
        );
        let close_bool = objc_bool::OBJECT;
        class_addMethod(
            delegate,
            sel("windowShouldClose:"),
            bunny_window_should_close as *const c_void,
            close_bool.as_ptr(),
        );
        objc_registerClassPair(delegate);

        // Top levels and dialogs share eligibility: only the top modal
        // of a scene can become key while unrelated scenes stay usable.
        let bare_bool = objc_bool::GETTER;
        let window = objc_allocateClassPair(
            class("NSWindow"),
            CString::new("BunnyWindow").expect("name").as_ptr(),
            0,
        );
        class_addMethod(
            window,
            sel("canBecomeKeyWindow"),
            bunny_window_can_become_key as *const c_void,
            bare_bool.as_ptr(),
        );
        class_addMethod(
            window,
            sel("canBecomeMainWindow"),
            bunny_window_can_become_key as *const c_void,
            bare_bool.as_ptr(),
        );
        objc_registerClassPair(window);

        // the DIALOG's own delegate — the shared one would terminate
        // the app on close and re-place the parent's traffic lights on
        // every dialog resize
        let sender_bool = objc_bool::OBJECT;
        let dialog = objc_allocateClassPair(
            class("NSObject"),
            CString::new("BunnyDialogDelegate").expect("name").as_ptr(),
            0,
        );
        class_addMethod(
            dialog,
            sel("windowShouldClose:"),
            bunny_dialog_should_close as *const c_void,
            sender_bool.as_ptr(),
        );
        class_addMethod(
            dialog,
            sel("windowDidResize:"),
            bunny_dialog_frame_changed as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            dialog,
            sel("windowDidMove:"),
            bunny_dialog_frame_changed as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            dialog,
            sel("windowDidChangeBackingProperties:"),
            bunny_dialog_frame_changed as *const c_void,
            types.as_ptr(),
        );
        // the drag's two ends: the presenter's contract goes on before
        // the first resized frame and comes off with the exact final one
        class_addMethod(
            dialog,
            sel("windowWillStartLiveResize:"),
            bunny_dialog_will_start_live_resize as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            dialog,
            sel("windowDidEndLiveResize:"),
            bunny_dialog_did_end_live_resize as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            dialog,
            sel("windowDidResignKey:"),
            bunny_dialog_did_resign_key as *const c_void,
            types.as_ptr(),
        );
        class_addMethod(
            dialog,
            sel("windowDidBecomeKey:"),
            bunny_dialog_did_become_key as *const c_void,
            types.as_ptr(),
        );
        objc_registerClassPair(dialog);
    });
}

// MARK: - Window

/// Raw window handles — `Copy`, same thread, wrapped by the safe
/// operations below.
#[derive(Clone, Copy)]
pub struct WindowHandle {
    window: Id,
    view: Id,
}

impl WindowHandle {
    /// Binds this native dialog to one runtime-owned presentation.
    pub fn bind_dialog_geometry(
        &self,
        parent: &Self,
        session: Option<std::rc::Rc<bunny_ui::window::DialogGeometrySession>>,
    ) -> bool {
        geometry_ops::bind_dialog(
            self.window as usize,
            self.view,
            parent.window as usize,
            session,
        )
    }

    /// The content view — the key a grafted presenter is filed under.
    pub(crate) fn view(&self) -> Id {
        self.view
    }

    /// Logical size of the content area (the layout viewport).
    pub fn content_size(&self) -> (f64, f64) {
        unsafe {
            let bounds = msg_rect(self.view, sel("bounds"));
            (bounds.size.width, bounds.size.height)
        }
    }

    /// The screen's scale factor (retina = 2).
    pub fn scale(&self) -> usize {
        unsafe { msg_f64(self.window, sel("backingScaleFactor")).round().max(1.0) as usize }
    }

    /// The layer keeps its distance to the BOTTOM flexible, which in
    /// AppKit's world means it hangs from the TOP edge.
    const LAYER_MIN_Y_MARGIN: u32 = 1 << 3;
    /// And its distance to the RIGHT flexible, so it hangs from the
    /// LEFT edge — together, the top-left corner the layout counts
    /// from.
    const LAYER_MAX_X_MARGIN: u32 = 1 << 2;

    /// Presents one live box on its own sublayer: the window behind it
    /// never redraws. `x`/`y` are the box's LAYOUT origin (top-left,
    /// points) and `view_height` is the height of the layout that
    /// placed it — the bottom-left flip uses the SAME world the rect
    /// was computed in, never whatever the view measures mid-resize.
    /// The pixels are PREMULTIPLIED RGBA, the convention a layer's
    /// contents composite in: a raster onto a transparent ground already
    /// is (`rgb = colour x coverage`), and multiplying again darkens every
    /// soft edge. The layer is keyed by the
    /// box's identity and reused across steps; two backings alternate
    /// so the picture on screen is never the one being written.
    pub fn live_layer_blit(
        &self,
        key: &str,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        view_height: f64,
        scale: usize,
        px_width: usize,
        px_height: usize,
        premultiplied: &[u8],
    ) {
        unsafe {
            let root = msg_id(self.view, sel("layer"));
            if root.is_null() {
                // a view without a backing layer presents by damage —
                // the live path is the GPU presenter's
                return;
            }
            LIVE_LAYERS.with(|layers| {
                let mut layers = layers.borrow_mut();
                let entry = layers.entry(key.to_string()).or_insert_with(|| {
                    let layer = msg_id(class("CALayer"), sel("layer"));
                    // a raw sublayer keeps CA's default quarter-second
                    // actions — the trail and the order-in fade both
                    // die here, for every transaction that touches it
                    kill_layer_actions(layer);
                    // the sublayer composites over the drawable — where
                    // the scene left the box's hole
                    msg_void_id(root, sel("addSublayer:"), layer);
                    // The two worlds disagree: layout counts from the
                    // TOP-left, a layer from the bottom-left. So a box
                    // that never moved in the layout still needs a new
                    // layer origin every time the window's HEIGHT
                    // changes — and until we place it, the old origin is
                    // wrong by exactly how far the drag has gone.
                    //
                    // The mask makes CoreAnimation keep the distance to
                    // the TOP and to the LEFT instead, in the
                    // superlayer's own resize. A box that did not move
                    // is then already right before we say anything, and
                    // one that did is corrected by the next placement,
                    // as before.
                    msg_void_u32(
                        layer,
                        sel("setAutoresizingMask:"),
                        Self::LAYER_MIN_Y_MARGIN | Self::LAYER_MAX_X_MARGIN,
                    );
                    LiveLayer {
                        layer,
                        buffers: [Vec::new(), Vec::new()],
                        surfaces: [std::ptr::null_mut(); 2],
                        surface_size: (0, 0),
                        flip: false,
                    }
                });
                entry.flip = !entry.flip;
                // the surfaces are the picture's size; a box that grew gets new ones
                if entry.surface_size != (px_width, px_height) {
                    entry.drop_surfaces();
                    let pair = [make_surface(px_width, px_height), make_surface(px_width, px_height)];
                    if pair.iter().all(|surface| !surface.is_null()) {
                        entry.surfaces = pair;
                        entry.surface_size = (px_width, px_height);
                    } else {
                        for surface in pair {
                            if !surface.is_null() {
                                msg_void(surface, sel("release"));
                            }
                        }
                    }
                }
                let surface = entry.surfaces[entry.flip as usize];
                if !surface.is_null() && fill_surface(surface, px_width, px_height, premultiplied) {
                    without_actions(|| {
                        msg_void_rect(
                            entry.layer,
                            sel("setFrame:"),
                            CGRect {
                                origin: CGPoint { x, y: view_height - y - h },
                                size: CGSize { width: w, height: h },
                            },
                        );
                        msg_void_f64(entry.layer, sel("setContentsScale:"), scale as f64);
                        msg_void_id(entry.layer, sel("setContents:"), surface);
                    });
                    return;
                }
                // the spare backing takes the bytes as they come: the
                // image below declares them premultiplied, which they are
                let backing = &mut entry.buffers[entry.flip as usize];
                backing.clear();
                backing.extend_from_slice(premultiplied);
                let provider = owned_provider(backing.as_ptr(), backing.len());
                let space = CGColorSpaceCreateDeviceRGB();
                let image = CGImageCreate(
                    px_width,
                    px_height,
                    8,
                    32,
                    px_width * 4,
                    space,
                    ALPHA_PREMULTIPLIED_LAST,
                    provider,
                    std::ptr::null(),
                    false,
                    0,
                );
                // AppKit's ground is bottom-left; layout's is top-left
                without_actions(|| {
                    msg_void_rect(
                        entry.layer,
                        sel("setFrame:"),
                        CGRect {
                            origin: CGPoint { x, y: view_height - y - h },
                            size: CGSize { width: w, height: h },
                        },
                    );
                    msg_void_f64(entry.layer, sel("setContentsScale:"), scale as f64);
                    msg_void_id(entry.layer, sel("setContents:"), image);
                });
                CGImageRelease(image);
                CGColorSpaceRelease(space);
                CGDataProviderRelease(provider);
            });
        }
    }

    /// Re-places one live box's layer without touching its pixels —
    /// an ordinary frame carries a moved bar's mark along for the cost
    /// of a frame set. `view_height` is the placing layout's height,
    /// like [`WindowHandle::live_layer_blit`] takes. A box with no
    /// layer yet is a no-op (its first blit will place it).
    pub fn live_layer_place(&self, key: &str, x: f64, y: f64, w: f64, h: f64, view_height: f64) {
        LIVE_LAYERS.with(|layers| {
            let layers = layers.borrow();
            let Some(entry) = layers.get(key) else {
                return;
            };
            unsafe {
                without_actions(|| {
                    msg_void_rect(
                        entry.layer,
                        sel("setFrame:"),
                        CGRect {
                            origin: CGPoint { x, y: view_height - y - h },
                            size: CGSize { width: w, height: h },
                        },
                    );
                });
            }
        });
    }

    /// Is the window being dragged by an edge right now? While it is,
    /// the live boxes come HOME into the drawable: a layer of their own
    /// lands in a different beat than the window frame, and a drag is
    /// exactly what makes that beat visible.
    pub fn in_live_resize(&self) -> bool {
        unsafe { msg_bool(self.view, sel("inLiveResize")).get() }
    }

    /// Shows the thumbs the scene left to layers of their own
    /// (`Runtime::set_thumb_layers`): one plain layer each, above
    /// everything the window presents, painting nothing but its own
    /// background. A thumb that did not move costs a comparison, one that
    /// moved a frame set, and a layer with no thumb left hides. Each edge
    /// lands on the device pixel the GPU rounds the scene's rect to;
    /// `view_height` is the placing layout's height, as the live layers
    /// take it.
    pub fn thumb_layers(&self, thumbs: &[bunny_ui::layout::Thumb], view_height: f64, scale: usize) {
        unsafe {
            let root = msg_id(self.view, sel("layer"));
            if root.is_null() {
                return;
            }
            THUMB_LAYERS.with(|store| {
                let mut store = store.borrow_mut();
                let layers = store.entry(self.view as usize).or_default();
                if thumbs.is_empty() && layers.iter().all(|layer| layer.shown.is_none()) {
                    return;
                }
                without_actions(|| {
                    // a view that changed its layer took the old one's
                    // sublayers with it: these hang from the new one
                    if let Some(first) = layers.first()
                        && msg_id(first.layer, sel("superlayer")) != root
                    {
                        for entry in layers.iter() {
                            msg_void_id(root, sel("addSublayer:"), entry.layer);
                        }
                    }
                    let scale = scale.max(1) as f64;
                    for (index, thumb) in thumbs.iter().enumerate() {
                        if index == layers.len() {
                            let layer = msg_id(class("CALayer"), sel("layer"));
                            // ours until the process ends: a view that
                            // goes leaves an orphan, never a dangling id
                            msg_void(layer, sel("retain"));
                            kill_layer_actions(layer);
                            msg_void_u32(
                                layer,
                                sel("setAutoresizingMask:"),
                                Self::LAYER_MIN_Y_MARGIN | Self::LAYER_MAX_X_MARGIN,
                            );
                            // above the patches and the live boxes: the
                            // scene lifted the thumb only where nothing
                            // after it paints over its pixels
                            msg_void_f64(layer, sel("setZPosition:"), 1.0);
                            msg_void_bool(layer, sel("setHidden:"), ObjcBool::YES);
                            msg_void_id(root, sel("addSublayer:"), layer);
                            layers.push(ThumbLayer { layer, shown: None, color: None, radius: -1.0 });
                        }
                        let entry = &mut layers[index];
                        let rect = thumb.rect;
                        let x0 = (rect.origin.x * scale).round();
                        let y0 = (rect.origin.y * scale).round();
                        let x1 = ((rect.origin.x + rect.size.width) * scale).round();
                        let y1 = ((rect.origin.y + rect.size.height) * scale).round();
                        let (width, height) = ((x1 - x0) / scale, (y1 - y0) / scale);
                        let frame = CGRect {
                            origin: CGPoint { x: x0 / scale, y: view_height - y0 / scale - height },
                            size: CGSize { width, height },
                        };
                        let was = entry.shown.replace(frame);
                        if was.is_none_or(|was| {
                            was.origin.x != frame.origin.x
                                || was.origin.y != frame.origin.y
                                || was.size.width != frame.size.width
                                || was.size.height != frame.size.height
                        }) {
                            msg_void_rect(entry.layer, sel("setFrame:"), frame);
                        }
                        let radius = thumb.radius.min(width / 2.0).min(height / 2.0).max(0.0);
                        if entry.radius != radius {
                            entry.radius = radius;
                            msg_void_f64(entry.layer, sel("setCornerRadius:"), radius);
                        }
                        if entry.color != Some(thumb.color) {
                            entry.color = Some(thumb.color);
                            let color = thumb.color;
                            let space = CGColorSpaceCreateDeviceRGB();
                            let components = [
                                color.r as f64 / 255.0,
                                color.g as f64 / 255.0,
                                color.b as f64 / 255.0,
                                color.a as f64 / 255.0,
                            ];
                            let cg = CGColorCreate(space, components.as_ptr());
                            msg_void_id(entry.layer, sel("setBackgroundColor:"), cg);
                            CGColorRelease(cg);
                            CGColorSpaceRelease(space);
                        }
                        if was.is_none() {
                            msg_void_bool(entry.layer, sel("setHidden:"), ObjcBool::NO);
                        }
                    }
                    for entry in layers.iter_mut().skip(thumbs.len()) {
                        if entry.shown.take().is_some() {
                            msg_void_bool(entry.layer, sel("setHidden:"), ObjcBool::YES);
                        }
                    }
                });
            });
        }
    }

    /// Removes the layers of live boxes that left the scene.
    pub fn live_layer_sweep(&self, alive: &[String]) {
        LIVE_LAYERS.with(|layers| {
            let mut layers = layers.borrow_mut();
            layers.retain(|key, entry| {
                if alive.iter().any(|path| path == key) {
                    return true;
                }
                unsafe {
                    msg_void(entry.layer, sel("removeFromSuperlayer"));
                    entry.drop_surfaces();
                }
                false
            });
        });
    }

    /// Mounts and places one native host box — the platform view that
    /// composites ABOVE the scene, in the hole the layout keeps
    /// (`docs/webview.md`). Two views per host: a clipping container
    /// (ours) and the tenant's view inside it, so a host in a scroll
    /// region shows the window's worth and nothing escapes.
    ///
    /// `frame` is the box's LAYOUT rect (top-left, points) and
    /// `window` the rect the clip lets through, box-LOCAL — both
    /// straight from the placement. `view_height` is the placing
    /// layout's height: the bottom-left flip uses the world the rects
    /// were computed in, like [`WindowHandle::live_layer_blit`]. An
    /// empty window hides the view instead of unmounting it — a page
    /// keeps its state while it is scrolled off.
    ///
    /// `make` runs once, calls its placement continuation, and returns the
    /// tenant's view with ONE retain that [`WindowHandle::host_sweep`]
    /// releases. `update` runs when `stamp` changed — how a navigation
    /// lands without a re-mount.
    pub fn host_place(
        &self,
        key: &str,
        stamp: &str,
        geometry: HostGeometry,
        make: impl FnOnce(&dyn Fn(Id)) -> Id,
        update: impl FnOnce(Id, &str),
    ) {
        let HostGeometry {
            frame,
            window,
            view_height,
        } = geometry;
        unsafe { register_host_class() };
        HOST_VIEWS.with(|hosts| {
            let mut hosts = hosts.borrow_mut();
            let slot = hosts.entry(key.to_string()).or_insert_with(|| unsafe {
                let container = msg_id(class("BunnyHostView"), sel("alloc"));
                let container = msg_init_rect(
                    container,
                    sel("initWithFrame:"),
                    CGRect {
                        origin: CGPoint { x: 0.0, y: 0.0 },
                        size: CGSize {
                            width: 0.0,
                            height: 0.0,
                        },
                    },
                );
                // the container is the CLIP: whatever the tenant
                // draws stays inside the window the layout granted
                msg_void_bool(container, sel("setWantsLayer:"), ObjcBool::YES);
                let layer = msg_id(container, sel("layer"));
                if !layer.is_null() {
                    msg_void_bool(layer, sel("setMasksToBounds:"), ObjcBool::YES);
                }
                // width and height SIZABLE, margins fixed: during a
                // live resize APPKIT ITSELF drives both views at the
                // start of the resize cycle — the earliest beat there
                // is, the one a vanilla autoresizing app gets — and
                // the hosted engine starts its relayout before our own
                // frame has even begun. Our placement lands right
                // after as the exact truth (for the edge-anchored
                // fill pane the spring IS exact; elsewhere it is a
                // sixty-a-second approximation we correct).
                const SIZABLE: i64 = 2 | 16;
                msg_void_i64(container, sel("setAutoresizingMask:"), SIZABLE);
                let child = make(&|child| {
                    msg_void_i64(child, sel("setAutoresizingMask:"), SIZABLE);
                    msg_void_id(container, sel("addSubview:"), child);
                    msg_void_id(self.view, sel("addSubview:"), container);
                    position_host(container, child, frame, window, view_height);
                });
                HostSlot {
                    owner: self.view,
                    container,
                    child,
                    stamp: stamp.to_string(),
                    scroll: bunny_ui::host::DocumentScroll::Document,
                    wheel: crate::host_wheel::ParentWheel::default(),
                }
            });
            unsafe {
                position_host(slot.container, slot.child, frame, window, view_height);
                if slot.stamp != stamp {
                    slot.stamp = stamp.to_string();
                    update(slot.child, stamp);
                }
            }
        });
    }

    /// Removes the hosts that left the scene — the subtree went, the
    /// platform view goes with it. Releases the two holds
    /// [`WindowHandle::host_place`] took: the container's alloc and
    /// the tenant's `make`.
    pub fn host_sweep(&self, alive: &[String]) {
        HOST_VIEWS.with(|hosts| {
            let mut hosts = hosts.borrow_mut();
            hosts.retain(|key, slot| {
                if slot.owner != self.view || alive.iter().any(|path| path == key) {
                    return true;
                }
                unsafe {
                    msg_void(slot.container, sel("removeFromSuperview"));
                    crate::webview::retire(key, slot.child);
                    msg_void(slot.child, sel("release"));
                    msg_void(slot.container, sel("release"));
                }
                false
            });
        });
    }

    /// Presents what the CPU painter changed: `pixels` is its whole
    /// picture, `damage` the rects that changed, in PHYSICAL pixels,
    /// top-left origin.
    pub fn present_pixels(
        &self,
        size: (usize, usize),
        pixels: &[u32],
        damage: &[(i64, i64, i64, i64)],
    ) {
        if damage.is_empty()
            || software::present(self.view, self.scale() as f64, (size, pixels), damage)
        {
            return;
        }
        let rgba: Vec<u8> = pixels.iter().flat_map(|pixel| pixel.to_be_bytes()).collect();
        self.blit_partial(size.0, size.1, &rgba, damage);
    }

    /// Presents damaged rects only: syncs the ffi-owned backing store
    /// (partial copy — a hover copies one row of bytes) and marks each
    /// rect dirty; AppKit calls `drawRect:` with the union and the view
    /// paints from the backing through a NO-COPY CGImage. `damage` is in
    /// PHYSICAL pixels, top-left origin.
    pub fn blit_partial(
        &self,
        width: usize,
        height: usize,
        rgba: &[u8],
        damage: &[(i64, i64, i64, i64)],
    ) {
        if damage.is_empty() {
            return;
        }
        BACKING.with(|stores| {
            let mut stores = stores.borrow_mut();
            let backing = stores
                .entry(self.view as usize)
                .or_insert_with(|| Backing { width: 0, height: 0, bytes: Vec::new() });
            if backing.width != width || backing.height != height {
                // fresh surface (first frame or resize): take everything
                backing.width = width;
                backing.height = height;
                backing.bytes.clear();
                backing.bytes.extend_from_slice(rgba);
                return;
            }
            for &(x0, y0, x1, y1) in damage {
                let x0 = x0.clamp(0, width as i64) as usize;
                let x1 = x1.clamp(0, width as i64) as usize;
                let y0 = y0.clamp(0, height as i64) as usize;
                let y1 = y1.clamp(0, height as i64) as usize;
                for y in y0..y1 {
                    let from = (y * width + x0) * 4;
                    let to = (y * width + x1) * 4;
                    backing.bytes[from..to].copy_from_slice(&rgba[from..to]);
                }
            }
        });
        unsafe {
            let scale = self.scale() as f64;
            let bounds = msg_rect(self.view, sel("bounds"));
            for &(x0, y0, x1, y1) in damage {
                let x = x0 as f64 / scale;
                let w = (x1 - x0) as f64 / scale;
                let top = y0 as f64 / scale;
                let h = (y1 - y0) as f64 / scale;
                // AppKit flip: the view origin is bottom-left
                let rect = CGRect {
                    origin: CGPoint { x, y: bounds.size.height - top - h },
                    size: CGSize { width: w, height: h },
                };
                msg_void_rect(self.view, sel("setNeedsDisplayInRect:"), rect);
            }
            // present NOW: without this the dirty rects wait for a
            // future run-loop turn and every event shows the PREVIOUS
            // frame (a theme toggle looked dead on the first click and
            // flashed one frame late on the second). displayIfNeeded
            // draws synchronously and is a no-op when nothing is dirty.
            msg_void(self.view, sel("displayIfNeeded"));
        }
    }

    /// A rect in LAYOUT coordinates (top-left) converted to AppKit's
    /// SCREEN — where the IME candidate window lands.
    pub fn layout_rect_to_screen(&self, x: f64, y: f64, width: f64, height: f64) -> CGRect {
        unsafe {
            let bounds = msg_rect(self.view, sel("bounds"));
            // AppKit flip + view == contentView (window origin)
            let window_rect = CGRect {
                origin: CGPoint { x, y: bounds.size.height - y - height },
                size: CGSize { width, height },
            };
            msg_rect_rect(self.window, sel("convertRectToScreen:"), window_rect)
        }
    }

    /// A SCREEN rect (AppKit, y-up) in this window's LAYOUT
    /// coordinates — the exact inverse of [`Self::layout_rect_to_screen`].
    pub fn screen_rect_to_layout(&self, rect: CGRect) -> (f64, f64, f64, f64) {
        unsafe {
            let in_window = msg_rect_rect(self.window, sel("convertRectFromScreen:"), rect);
            let bounds = msg_rect(self.view, sel("bounds"));
            (
                in_window.origin.x,
                bounds.size.height - in_window.origin.y - in_window.size.height,
                in_window.size.width,
                in_window.size.height,
            )
        }
    }

    /// Places a DIALOG so its CONTENT box lands on the given screen
    /// rect — the frame grows the title bar around it. ε-guarded:
    /// layout hands the same rect back every frame, and re-setting it
    /// would fight the very drag it was pulled from.
    pub fn set_content_frame_screen(&self, content: CGRect) {
        unsafe {
            let frame =
                msg_rect_rect(self.window, sel("frameRectForContentRect:"), content);
            let current = msg_rect(self.window, sel("frame"));
            let same = (frame.origin.x - current.origin.x).abs() < 0.5
                && (frame.origin.y - current.origin.y).abs() < 0.5
                && (frame.size.width - current.size.width).abs() < 0.5
                && (frame.size.height - current.size.height).abs() < 0.5;
            if !same {
                msg_void_rect_bool(self.window, sel("setFrame:display:"), frame, ObjcBool::YES);
            }
        }
    }

    /// The dialog's CONTENT box in `main`'s layout coordinates — what
    /// the shell reports to the runtime every frame, so layout follows
    /// the window wherever the user takes it.
    pub fn content_rect_in_layout(&self, main: &WindowHandle) -> (f64, f64, f64, f64) {
        unsafe {
            let frame = msg_rect(self.window, sel("frame"));
            let content =
                msg_rect_rect(self.window, sel("contentRectForFrameRect:"), frame);
            main.screen_rect_to_layout(content)
        }
    }

    /// Is the window on screen (ordered in)?
    pub fn is_visible(&self) -> bool {
        unsafe { msg_bool(self.window, sel("isVisible")).get() }
    }

    /// Whether `AppKit` currently gives this window keyboard focus.
    pub fn is_key(&self) -> bool {
        unsafe { msg_bool(self.window, sel("isKeyWindow")).get() }
    }

    /// Re-adopts a pooled dialog on reopen — the child tie was cut
    /// when it closed.
    pub fn attach_to(&self, parent: &WindowHandle) {
        unsafe {
            msg_void_id_i64(parent.window, sel("addChildWindow:ordered:"), self.window, 1);
        }
    }

    /// Fronts the window and hands the keyboard to its event view.
    pub fn make_key_with_view(&self) {
        unsafe {
            msg_void_id(self.window, sel("makeKeyAndOrderFront:"), std::ptr::null_mut());
            msg_void_id(self.window, sel("makeFirstResponder:"), self.view);
        }
    }

    /// Shows a dialog while the shell assembles its scene's modal stack.
    pub fn order_front(&self) {
        unsafe { msg_void_id(self.window, sel("orderFront:"), std::ptr::null_mut()) };
    }

    /// The `NSWindow` as an address — what a delegate callback names
    /// so the shell can find this handle in a pool.
    pub fn raw_window(&self) -> usize {
        self.window as usize
    }

    /// Dresses the window for a dark scene or a light one — `NSAppearance`
    /// on this window alone. A blurred window asks for it: the system's
    /// material takes its tint from the window's appearance, and a dark
    /// scene over a light material reads as fog. The application's own
    /// appearance, which the theme may follow, is not touched.
    pub fn dress(&self, dark: bool) {
        let name = if dark { "NSAppearanceNameDarkAqua" } else { "NSAppearanceNameAqua" };
        unsafe {
            let appearance =
                msg_id_arg(class("NSAppearance"), sel("appearanceNamed:"), ns_string(name));
            msg_void_id(self.window, sel("setAppearance:"), appearance);
        }
    }
}

/// The `NSCursor` an outfit wears on this system. A frame's edge wears the
/// cursor a window's own edge shows — macOS 15's, asked for only where the
/// class answers it — and everything else, everywhere, its class property.
unsafe fn shape_of(cursor: Cursor) -> Id {
    unsafe {
        let cursors = class("NSCursor");
        let framed = frame_position(cursor).filter(|_| {
            msg_bool_sel(cursors, sel("respondsToSelector:"), sel(FRAME_RESIZE)).get()
        });
        match framed {
            Some(position) => {
                msg_id_u64_u64(cursors, sel(FRAME_RESIZE), position, FRAME_RESIZE_ALL)
            }
            None => msg_id(cursors, sel(classic_name(cursor))),
        }
    }
}

/// What the pointer wears: the hand over an interactive target, a
/// resizer over a split's grip — the one that matches the way THAT
/// seam travels — a frame's resizer over the edge a box lets the hand
/// drag, and the arrow elsewhere.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cursor {
    Arrow,
    /// The I-beam, for text a press puts a caret in.
    Text,
    Pointing,
    /// The crosshair, for a grid of cells a press selects a rectangle of.
    Cell,
    /// A split's seam between lanes side by side — a divider, not a frame.
    ResizeLeftRight,
    /// A split's seam between stacked lanes.
    ResizeUpDown,
    /// A frame's side edge, the way a window's own edge wears it.
    FrameLeftRight,
    /// A frame's top or bottom edge.
    FrameUpDown,
    /// A frame's top-left or bottom-right corner (↖↘).
    FrameUpLeftDownRight,
    /// A frame's top-right or bottom-left corner (↗↙).
    FrameUpRightDownLeft,
    /// The open hand: what is under it moves with a drag.
    Grab,
    /// The closed hand: it is moving now.
    Grabbing,
    /// A drag moves the thing under the pointer: AppKit's own word for
    /// that is the open hand.
    Move,
    /// The thin cross, for an exact point.
    Crosshair,
}

/// macOS 15's frame cursor: `+[NSCursor
/// frameResizeCursorFromPosition:inDirections:]`, the cursor a window's own
/// edges wear. Apple splits the resizers in two — a divider re-positioned
/// and a rectangular frame resized — and the older `resizeLeftRightCursor`
/// family is the divider's.
const FRAME_RESIZE: &str = "frameResizeCursorFromPosition:inDirections:";

/// `NSCursorFrameResizeDirectionsAll`: the arrow points both ways.
const FRAME_RESIZE_ALL: u64 = 0b11;

/// Where on a frame each frame outfit sits, in `NSCursorFrameResizePosition`
/// bits (top 1, left 2, bottom 4, right 8) — any position on the axis draws
/// the same two-way arrow, so each outfit names one. `None` for an outfit
/// that is not a frame's.
const fn frame_position(cursor: Cursor) -> Option<u64> {
    match cursor {
        Cursor::FrameLeftRight => Some(8),
        Cursor::FrameUpDown => Some(4),
        Cursor::FrameUpLeftDownRight => Some(4 | 8),
        Cursor::FrameUpRightDownLeft => Some(4 | 2),
        Cursor::Arrow
        | Cursor::Text
        | Cursor::Pointing
        | Cursor::Cell
        | Cursor::ResizeLeftRight
        | Cursor::ResizeUpDown
        | Cursor::Grab
        | Cursor::Grabbing
        | Cursor::Move
        | Cursor::Crosshair => None,
    }
}

/// The `NSCursor` class property each outfit wears — every outfit on a
/// system before macOS 15, where a frame's edge borrows the divider's
/// resizer and a corner, which had no public cursor there, the arrow.
const fn classic_name(cursor: Cursor) -> &'static str {
    match cursor {
        Cursor::Arrow | Cursor::FrameUpLeftDownRight | Cursor::FrameUpRightDownLeft => {
            "arrowCursor"
        }
        Cursor::Text => "IBeamCursor",
        Cursor::Pointing => "pointingHandCursor",
        Cursor::Cell | Cursor::Crosshair => "crosshairCursor",
        Cursor::Grab | Cursor::Move => "openHandCursor",
        Cursor::Grabbing => "closedHandCursor",
        Cursor::ResizeLeftRight | Cursor::FrameLeftRight => "resizeLeftRightCursor",
        Cursor::ResizeUpDown | Cursor::FrameUpDown => "resizeUpDownCursor",
    }
}

/// `kCGImageAlphaPremultipliedLast` — bytes R,G,B,A, alpha last.
const ALPHA_PREMULTIPLIED_LAST: u32 = 1;
/// `kCGInterpolationNone` — the backing is already pixel-exact.
const INTERPOLATION_NONE: i32 = 1;

/// The ffi-owned presentation backing: `drawRect:` always reads from
/// here, so the pointer handed to CoreGraphics never dangles — the
/// shell's surface can move freely. Synced by [`WindowHandle::blit_partial`]
/// with damage-only copies.
struct Backing {
    width: usize,
    height: usize,
    bytes: Vec<u8>,
}

thread_local! {
    /// One backing per VIEW — the main window and every popover panel
    /// present through the same `drawRect:`, each from its own store.
    static BACKING: RefCell<HashMap<usize, Backing>> = RefCell::new(HashMap::new());
    /// One sublayer per LIVE box, keyed by identity — the box's own
    /// presentation surface while its loop runs.
    static LIVE_LAYERS: RefCell<HashMap<String, LiveLayer>> = RefCell::new(HashMap::new());
    /// The thumb layers of each view, by the view's address — reused in
    /// paint order, hidden when the scene lifts fewer.
    static THUMB_LAYERS: RefCell<HashMap<usize, Vec<ThumbLayer>>> = RefCell::new(HashMap::new());
    /// One platform view per HOST box, keyed by identity — the native
    /// content that composites above the scene.
    static HOST_VIEWS: RefCell<HashMap<String, HostSlot>> = RefCell::new(HashMap::new());
}

/// Initial host placement in layout points and the layout's viewport height.
#[derive(Clone, Copy)]
pub struct HostGeometry {
    /// Complete tenant box: x, y, width, height.
    pub frame: (f64, f64, f64, f64),
    /// Visible cut within that box: x, y, width, height.
    pub window: (f64, f64, f64, f64),
    /// Height used to convert layout coordinates into AppKit coordinates.
    pub view_height: f64,
}

/// Position a clipped host in AppKit coordinates, before initial content or resize.
unsafe fn position_host(
    container: Id,
    child: Id,
    frame: (f64, f64, f64, f64),
    window: (f64, f64, f64, f64),
    view_height: f64,
) {
    let (x, y, w, h) = frame;
    let (vx, vy, vw, vh) = window;
    unsafe {
        if vw <= 0.0 || vh <= 0.0 {
            msg_void_bool(container, sel("setHidden:"), ObjcBool::YES);
        } else {
            msg_void_bool(container, sel("setHidden:"), ObjcBool::NO);
            // the container lands on the visible cut, flipped
            // into AppKit's bottom-left world
            msg_void_rect(
                container,
                sel("setFrame:"),
                CGRect {
                    origin: CGPoint {
                        x: x + vx,
                        y: view_height - (y + vy) - vh,
                    },
                    size: CGSize {
                        width: vw,
                        height: vh,
                    },
                },
            );
            // the tenant keeps the WHOLE box, container-local:
            // the cut shows through, the content never rewraps
            msg_void_rect(
                child,
                sel("setFrame:"),
                CGRect {
                    origin: CGPoint {
                        x: -vx,
                        y: vh + vy - h,
                    },
                    size: CGSize {
                        width: w,
                        height: h,
                    },
                },
            );
        }
    }
}

/// One mounted native host: the clipping container (ours), the
/// tenant's view inside it, and the stamp the tenant last applied — a
/// changed spec re-instructs the view, it never re-mounts it.
struct HostSlot {
    owner: Id,
    container: Id,
    child: Id,
    stamp: String,
    scroll: bunny_ui::host::DocumentScroll,
    wheel: crate::host_wheel::ParentWheel,
}

/// Set the mounted document's input policy without changing its native identity.
pub(crate) fn host_scroll_policy(key: &str, scroll: bunny_ui::host::DocumentScroll) {
    HOST_VIEWS.with(|hosts| {
        if let Some(slot) = hosts.borrow_mut().get_mut(key)
            && slot.scroll != scroll
        {
            slot.scroll = scroll;
            slot.wheel = crate::host_wheel::ParentWheel::default();
        }
    });
}

static REGISTER_HOST: Once = Once::new();

/// Only wheel events hit the opted-in host proxy. Every other event follows
/// NSView's ordinary hit test, retaining the engine's links and text selection.
extern "C" fn bunny_host_hit(this: Id, _sel: Sel, point: CGPoint) -> Id {
    unsafe {
        let sup = ObjcSuper { receiver: this, class: class("NSView") };
        let hit = msg_super_id_point(&sup, sel("hitTest:"), point);
        if hit.is_null() {
            return hit;
        }
        let application = msg_id(class("NSApplication"), sel("sharedApplication"));
        let event = msg_id(application, sel("currentEvent"));
        const SCROLL_WHEEL: u64 = 22;
        if event.is_null() || msg_u64(event, sel("type")) != SCROLL_WHEEL {
            return hit;
        }
        let parent = HOST_VIEWS.with(|hosts| {
            // Placement may reenter hit testing while updating the table.
            hosts.try_borrow().ok().is_some_and(|hosts| hosts.values().any(|slot| {
                slot.container == this && slot.scroll == bunny_ui::host::DocumentScroll::ParentVertical
            }))
        });
        if parent { this } else { hit }
    }
}

/// Forward the original native event, retaining precise deltas, modifiers,
/// momentum and phase. No DOM script or synthesized wheel enters this path.
extern "C" fn bunny_host_wheel(this: Id, cmd: Sel, event: Id) {
    unsafe {
        use crate::host_wheel::Target;
        let phase = msg_u64(event, sel("phase"));
        let momentum = msg_u64(event, sel("momentumPhase"));
        let step = match (phase, momentum) {
            (_, 8 | 16) | (8 | 16, 0) => bunny_ui::custom::WheelPhase::Ended,
            (1 | 32, 0) => bunny_ui::custom::WheelPhase::Began,
            _ => bunny_ui::custom::WheelPhase::Changed,
        };
        let dx = msg_f64(event, sel("scrollingDeltaX"));
        let dy = msg_f64(event, sel("scrollingDeltaY"));
        let destination = HOST_VIEWS.with(|hosts| {
            let mut hosts = hosts.try_borrow_mut().ok()?;
            let slot = hosts.values_mut().find(|slot| slot.container == this)?;
            let target = if slot.scroll == bunny_ui::host::DocumentScroll::ParentVertical {
                slot.wheel.route(dx, dy, step, phase != 0 || momentum != 0)
            } else {
                Target::Document
            };
            Some((slot.child, target))
        });
        if let Some((child, target)) = destination {
            if matches!(target, Target::Document | Target::Both) {
                msg_void_id(child, cmd, event);
            }
            if matches!(target, Target::Parent | Target::Both) {
                bunny_segment_forward(this, cmd, event);
            }
        } else {
            bunny_segment_forward(this, cmd, event);
        }
    }
}

unsafe fn register_host_class() {
    REGISTER_HOST.call_once(|| unsafe {
        let host = objc_allocateClassPair(class("NSView"), c"BunnyHostView".as_ptr(), 0);
        class_addMethod(host, sel("hitTest:"), bunny_host_hit as *const c_void, c"@@:{CGPoint=dd}".as_ptr());
        class_addMethod(host, sel("scrollWheel:"), bunny_host_wheel as *const c_void, c"v@:@".as_ptr());
        objc_registerClassPair(host);
    });
}

/// The tenant's view mounted under `key`, if any — where a drained
/// command is spent.
pub(crate) fn host_child(key: &str) -> Option<Id> {
    HOST_VIEWS.with(|hosts| hosts.borrow().get(key).map(|slot| slot.child))
}

/// One segment surface: the scene's commands that painted ABOVE a
/// host, composited over the platform view — the sandwich that keeps
/// paint order the truth, island or no island. The straight RGBA
/// stays here because the HIT TEST reads it: a painted pixel claims
/// the pointer, a clear one lets it fall through to the page below.
struct SegmentSlot {
    view: Id,
    rgba: Vec<u8>,
    width: usize,
    height: usize,
    scale: usize,
    /// Two premultiplied backings, alternating — the picture on
    /// screen is never the buffer being written (the live layers'
    /// discipline).
    buffers: [Vec<u8>; 2],
    flip: bool,
}

thread_local! {
    static SEGMENTS: RefCell<HashMap<String, SegmentSlot>> = RefCell::new(HashMap::new());
    /// The cursor the scene wants under the pointer — what `cursorUpdate:`
    /// puts back when AppKit asks. `None` = YIELDED: over a platform view
    /// with only the default to say, the page owns the hand.
    static WANTED: Cell<Option<Cursor>> = const { Cell::new(Some(Cursor::Arrow)) };
    /// The window whose answer was last insisted, `0` while none: the
    /// scene holds the pointer and the cursor is its own to set — what the
    /// run loop's keeper reads.
    static INSIST: Cell<usize> = const { Cell::new(0) };
}

static REGISTER_SEGMENT: Once = Once::new();

/// The segment view's whole hit policy, in one answer: alpha claims.
/// `point` arrives in the SUPERVIEW's coordinates (bottom-left); the
/// buffer's rows count from the top.
extern "C" fn bunny_segment_hit(this: Id, _sel: Sel, point: CGPoint) -> Id {
    SEGMENTS.with(|segments| {
        // AppKit asks hitTest RE-ENTRANTLY — a setFrame: invalidates
        // tracking and asks right then. While the table is being
        // written the answer is "not mine": a pointer question in the
        // middle of a blit falls through to the page for one event
        let Ok(segments) = segments.try_borrow() else {
            return std::ptr::null_mut();
        };
        let Some(slot) = segments.values().find(|slot| std::ptr::eq(slot.view, this)) else {
            return std::ptr::null_mut();
        };
        let frame = unsafe { msg_rect(this, sel("frame")) };
        let x = point.x - frame.origin.x;
        let up = point.y - frame.origin.y;
        if x < 0.0 || up < 0.0 || x >= frame.size.width || up >= frame.size.height {
            return std::ptr::null_mut();
        }
        let column = ((x * slot.scale as f64) as usize).min(slot.width.saturating_sub(1));
        let row = (((frame.size.height - up) * slot.scale as f64) as usize)
            .min(slot.height.saturating_sub(1));
        let index = (row * slot.width + column) * 4 + 3;
        match slot.rgba.get(index) {
            Some(alpha) if *alpha > 8 => this,
            _ => std::ptr::null_mut(),
        }
    })
}

/// Every pointer verb the segment view claims goes to the content
/// view unchanged — the event still carries its window coordinates,
/// so the shell's own handlers resolve it like any other.
extern "C" fn bunny_segment_forward(this: Id, cmd: Sel, event: Id) {
    unsafe {
        let superview = msg_id(this, sel("superview"));
        if !superview.is_null() {
            msg_void_id(superview, cmd, event);
        }
    }
}

unsafe fn register_segment_class() {
    REGISTER_SEGMENT.call_once(|| unsafe {
        crate::trace::mark("X", format_args!("what=segment-class"));
        let name = CString::new("BunnySegmentView").expect("class name");
        let segment = objc_allocateClassPair(class("NSView"), name.as_ptr(), 0);
        let hit_types = CString::new("@@:{CGPoint=dd}").expect("type encoding");
        class_addMethod(
            segment,
            sel("hitTest:"),
            bunny_segment_hit as *const c_void,
            hit_types.as_ptr(),
        );
        let forward_types = CString::new("v@:@").expect("type encoding");
        for verb in
            ["mouseDown:", "mouseUp:", "rightMouseDown:", "mouseDragged:", "scrollWheel:"]
        {
            class_addMethod(
                segment,
                sel(verb),
                bunny_segment_forward as *const c_void,
                forward_types.as_ptr(),
            );
        }
        objc_registerClassPair(segment);
    });
}

impl WindowHandle {
    /// Presents one segment — the commands that painted above `host`,
    /// rasterized by the caller into straight RGBA sized to the
    /// CONTENT's box, never the window (a toast's segment carries a
    /// toast). The surface mounts DIRECTLY ABOVE the host's
    /// container, so content between two hosts lands between their
    /// pages. `frame` is the content box in LAYOUT coordinates
    /// (top-left, points) and `view_height` the placing layout's
    /// height — the live layers' flip, and their hang-from-top-left
    /// masks: a stale bitmap never stretches, the next place moves it
    /// whole.
    #[expect(clippy::too_many_arguments, reason = "a presenter takes what it takes")]
    pub fn segment_blit(
        &self,
        key: &str,
        host_key: &str,
        rgba: &[u8],
        frame: (f64, f64, f64, f64),
        view_height: f64,
        scale: usize,
        px_width: usize,
        px_height: usize,
    ) {
        unsafe { register_segment_class() };
        // NOTHING Objective-C runs while the table is borrowed:
        // AppKit asks hitTest RE-ENTRANTLY from addSubview: and
        // setFrame:, and the hit answer reads this same table — a
        // borrow held across the send is the abort the first QA found
        let known = SEGMENTS.with(|segments| segments.borrow().get(key).map(|slot| slot.view));
        let view = match known {
            Some(view) => view,
            None => unsafe {
                let view = msg_id(class("BunnySegmentView"), sel("alloc"));
                let view = msg_init_rect(
                    view,
                    sel("initWithFrame:"),
                    CGRect {
                        origin: CGPoint { x: 0.0, y: 0.0 },
                        size: CGSize { width: 0.0, height: 0.0 },
                    },
                );
                msg_void_bool(view, sel("setWantsLayer:"), ObjcBool::YES);
                msg_void_i64(
                    view,
                    sel("setAutoresizingMask:"),
                    (Self::LAYER_MIN_Y_MARGIN | Self::LAYER_MAX_X_MARGIN) as i64,
                );
                match host_child_container(host_key) {
                    // NSWindowAbove = 1: directly over the page it covers
                    Some(container) => msg_void_id_i64_id(
                        self.view,
                        sel("addSubview:positioned:relativeTo:"),
                        view,
                        1,
                        container,
                    ),
                    None => msg_void_id(self.view, sel("addSubview:"), view),
                }
                SEGMENTS.with(|segments| {
                    segments.borrow_mut().insert(
                        key.to_string(),
                        SegmentSlot {
                            view,
                            rgba: Vec::new(),
                            width: 0,
                            height: 0,
                            scale,
                            buffers: [Vec::new(), Vec::new()],
                            flip: false,
                        },
                    );
                });
                view
            },
        };
        // the pixels land in the table first; the layer reads them
        // AFTER the borrow is gone. The backing stays put between the
        // two: one thread, and its only writer is this function.
        let (pointer, length) = SEGMENTS.with(|segments| {
            let mut segments = segments.borrow_mut();
            let slot = segments.get_mut(key).expect("the slot was just made");
            slot.rgba.clear();
            slot.rgba.extend_from_slice(rgba);
            slot.width = px_width;
            slot.height = px_height;
            slot.scale = scale;
            slot.flip = !slot.flip;
            // the bytes arrive ALREADY premultiplied: a raster onto a
            // transparent ground leaves rgb = colour x coverage (the
            // rasterizer's own words). Multiplying here again squared
            // the alpha — an opaque toast never showed it, and a
            // nine-percent border faded to nothing
            let backing = &mut slot.buffers[slot.flip as usize];
            backing.clear();
            backing.extend_from_slice(rgba);
            (backing.as_ptr(), backing.len())
        });
        let (x, y, w, h) = frame;
        unsafe {
            let provider = owned_provider(pointer, length);
            let space = CGColorSpaceCreateDeviceRGB();
            let image = CGImageCreate(
                px_width,
                px_height,
                8,
                32,
                px_width * 4,
                space,
                ALPHA_PREMULTIPLIED_LAST,
                provider,
                std::ptr::null(),
                false,
                0,
            );
            let layer = msg_id(view, sel("layer"));
            without_actions(|| {
                msg_void_rect(
                    view,
                    sel("setFrame:"),
                    CGRect {
                        origin: CGPoint { x, y: view_height - y - h },
                        size: CGSize { width: w, height: h },
                    },
                );
                if !layer.is_null() {
                    msg_void_f64(layer, sel("setContentsScale:"), scale as f64);
                    msg_void_id(layer, sel("setContents:"), image);
                }
            });
            CGImageRelease(image);
            CGColorSpaceRelease(space);
            CGDataProviderRelease(provider);
        }
    }

    /// Re-places one segment without touching its pixels — the same
    /// commands at a new flip height (the window grew, the content
    /// did not). A segment with no surface yet is a no-op.
    pub fn segment_place(&self, key: &str, frame: (f64, f64, f64, f64), view_height: f64) {
        // the view leaves the borrow before the send — hitTest reads
        // the table the moment a frame moves
        let Some(view) =
            SEGMENTS.with(|segments| segments.borrow().get(key).map(|slot| slot.view))
        else {
            return;
        };
        let (x, y, w, h) = frame;
        unsafe {
            without_actions(|| {
                msg_void_rect(
                    view,
                    sel("setFrame:"),
                    CGRect {
                        origin: CGPoint { x, y: view_height - y - h },
                        size: CGSize { width: w, height: h },
                    },
                );
            });
        }
    }

    /// Removes the segments that left the scene — nothing painted
    /// above the host this frame, so nothing covers it. The dead
    /// leave the table FIRST and their views after: removal asks
    /// hitTest too.
    pub fn segment_sweep(&self, alive: &[String]) {
        let dead: Vec<Id> = SEGMENTS.with(|segments| {
            let mut segments = segments.borrow_mut();
            let mut dead = Vec::new();
            segments.retain(|key, slot| {
                if alive.iter().any(|path| path == key) {
                    return true;
                }
                dead.push(slot.view);
                false
            });
            dead
        });
        for view in dead {
            unsafe {
                msg_void(view, sel("removeFromSuperview"));
                msg_void(view, sel("release"));
            }
        }
    }
}

/// The host's clipping container, for stacking a segment right above
/// its page.
fn host_child_container(key: &str) -> Option<Id> {
    HOST_VIEWS.with(|hosts| hosts.borrow().get(key).map(|slot| slot.container))
}

/// The pointer's outfit over the scene.
///
/// While the scene holds the pointer the shell `insist`s: AppKit is told
/// whenever the cursor it holds is not the scene's, not only when the
/// scene's answer changed. AppKit sets the cursor too — the arrow whenever
/// the hand leaves a cursor-update area that is not ours (the traffic
/// lights, a hosted page), and whenever one of the scene's panels comes in
/// under a still hand — and a shell that spoke only on a NEW answer
/// believed the hand it had set once was still on screen: a button wore the
/// arrow until some box said something else.
///
/// Without `insist` it speaks only for a new answer: where the cursor is
/// not the scene's to set — mid-resize the window's edge wears its resizer,
/// and a hand the scene no longer holds is another window's — and over a
/// platform view, whose page sets its own on every move (insisting there
/// would flicker against its hand over a link). An app in the background
/// insists on nothing: a file dragged in from another app wears the drag's
/// badge. `window` is the one dressing the pointer: the keeper keeps its
/// answer only while it holds the keyboard.
pub(crate) fn wear_cursor(window: usize, cursor: Cursor, insist: bool) {
    let active = unsafe {
        msg_bool(msg_id(class("NSApplication"), sel("sharedApplication")), sel("isActive")).get()
    };
    INSIST.with(|kept| kept.set(if insist { window } else { 0 }));
    wear(cursor, insist && active);
}

fn wear(cursor: Cursor, insist: bool) {
    let said = WANTED.with(|wanted| wanted.replace(Some(cursor)));
    unsafe {
        let shape = shape_of(cursor);
        let speak = match insist {
            true => msg_id(class("NSCursor"), sel("currentCursor")) != shape,
            false => said != Some(cursor),
        };
        if speak {
            msg_void(shape, sel("set"));
        }
    }
}

/// The shell steps back from the cursor: whatever owns it now (a
/// webview's own hover, mostly) keeps it, and the NEXT thing the
/// shell wants — even the arrow — asserts again.
pub(crate) fn yield_cursor() {
    WANTED.with(|wanted| wanted.set(None));
    INSIST.with(|kept| kept.set(0));
}

/// `kCFRunLoopBeforeWaiting`: the loop ran what it had and is about to sleep.
const BEFORE_WAITING: u64 = 1 << 5;

static CURSOR_KEEPER: Once = Once::new();

/// Keeps the scene's cursor between the shell's own turns.
///
/// AppKit dresses a window in the arrow when it comes in or goes out under a
/// still hand — a popover the press opened, the one it closed — and it does
/// so after the handler that ordered the window returned, without a word to
/// the view. The next frame put the hand back, a beat later, and the arrow
/// blinked on the button between the two. The keeper looks at the end of
/// every turn of the main loop, before it sleeps and before the screen is
/// composed, and puts back the scene's cursor where AppKit left another. In
/// the default mode only: a live resize, a menu or a window drag runs a
/// tracking loop of its own, and the cursor there is not the scene's.
pub fn install_cursor_keeper() {
    CURSOR_KEEPER.call_once(|| unsafe {
        // after Core Animation's commit (2 000 000) and AppKit's own work of
        // the turn, before the autorelease pool's pop (the largest order)
        let observer = CFRunLoopObserverCreate(
            std::ptr::null_mut(),
            BEFORE_WAITING,
            1,
            2_147_483_000,
            keep_cursor,
            std::ptr::null_mut(),
        );
        if !observer.is_null() {
            CFRunLoopAddObserver(CFRunLoopGetMain(), observer, kCFRunLoopDefaultMode);
        }
    });
}

extern "C" fn keep_cursor(_observer: Id, _activity: u64, _info: *mut c_void) {
    let active = || unsafe {
        msg_bool(msg_id(class("NSApplication"), sel("sharedApplication")), sel("isActive")).get()
    };
    keep(active, key_window);
}

/// The keeper's look: the answer the scene last insisted on, put back when
/// the cursor AppKit holds is another — only while the app is the active
/// one and the window that insisted holds the keyboard, asked last, because
/// the loop turns far more often than the scene insists. A window behind
/// the key one keeps nothing: it would put back what it last saw under a
/// hand that has moved on to the window in front.
fn keep(active: impl FnOnce() -> bool, key: impl FnOnce() -> usize) {
    let insisting = INSIST.with(Cell::get);
    if insisting == 0 {
        return;
    }
    let Some(cursor) = WANTED.with(Cell::get) else {
        return;
    };
    if !active() || key() != insisting {
        return;
    }
    unsafe {
        let shape = shape_of(cursor);
        if msg_id(class("NSCursor"), sel("currentCursor")) != shape {
            msg_void(shape, sel("set"));
        }
    }
}

/// `cursorUpdate:` — AppKit putting a cursor back: the hand entered the
/// view, left a cursor-update area inside it, or the window came to the
/// front. Unanswered, the message walks up the responder chain to the
/// window, whose answer is the arrow; the view answers with the scene's
/// own, the way the Windows shell answers `WM_SETCURSOR`. Yielded, it
/// says nothing and the page keeps its own.
extern "C" fn bunny_cursor_update(_this: Id, _sel: Sel, _event: Id) {
    if let Some(cursor) = WANTED.with(Cell::get) {
        unsafe { msg_void(shape_of(cursor), sel("set")) };
    }
}

/// One thumb's layer and what it holds now — the frame (`None` while
/// hidden), the colour and the radius it was last given.
struct ThumbLayer {
    layer: Id,
    shown: Option<CGRect>,
    color: Option<bunny_ui::layout::Color>,
    radius: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorCreate(space: *mut c_void, components: *const f64) -> Id;
    fn CGColorRelease(color: Id);
}

/// One live box's sublayer and its two alternating backings — the
/// picture on screen is never the buffer being written. The backings
/// are IOSurfaces: Core Animation composites one directly, where a
/// CGImage made it copy and colour-convert every picture on commit (the
/// arena's looping canvas spent two thirds of its tick there). The byte
/// buffers stay for the road without surfaces.
struct LiveLayer {
    layer: Id,
    buffers: [Vec<u8>; 2],
    surfaces: [Id; 2],
    surface_size: (usize, usize),
    flip: bool,
}

impl LiveLayer {
    /// Lets the surfaces go; the layer is the caller's.
    unsafe fn drop_surfaces(&mut self) {
        for surface in &mut self.surfaces {
            if !surface.is_null() {
                unsafe { msg_void(*surface, sel("release")) };
                *surface = std::ptr::null_mut();
            }
        }
        self.surface_size = (0, 0);
    }
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceSetValue(surface: Id, key: Id, value: Id);
    #[cfg(test)]
    fn IOSurfaceCopyValue(surface: Id, key: Id) -> Id;
    static kIOSurfaceColorSpace: Id;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCopyPropertyList(space: *mut c_void) -> Id;
}

/// A BGRA IOSurface of `width` × `height` pixels, retained; null when the
/// system refuses one (the caller falls back to a CGImage).
unsafe fn make_surface(width: usize, height: usize) -> Id {
    unsafe {
        let dict = msg_id(class("NSMutableDictionary"), sel("dictionary"));
        if dict.is_null() {
            return std::ptr::null_mut();
        }
        let number = |value: u64| msg_id_u64(class("NSNumber"), sel("numberWithUnsignedLongLong:"), value);
        let key = |name: &str| {
            let name = std::ffi::CString::new(name).expect("key");
            msg_id_arg(class("NSString"), sel("stringWithUTF8String:"), name.as_ptr() as Id)
        };
        // 'BGRA': the order Core Animation composites without conversion
        const BGRA: u64 = 0x4247_5241;
        msg_void_id_id(dict, sel("setObject:forKey:"), number(width as u64), key("IOSurfaceWidth"));
        msg_void_id_id(dict, sel("setObject:forKey:"), number(height as u64), key("IOSurfaceHeight"));
        msg_void_id_id(dict, sel("setObject:forKey:"), number(4), key("IOSurfaceBytesPerElement"));
        msg_void_id_id(dict, sel("setObject:forKey:"), number(BGRA), key("IOSurfacePixelFormat"));
        let class = class("IOSurface");
        if class.is_null() {
            return std::ptr::null_mut();
        }
        let surface = msg_id_arg(msg_id(class, sel("alloc")), sel("initWithProperties:"), dict);
        if !surface.is_null() {
            tag_device_rgb(surface);
        }
        surface
    }
}

/// Tags a live surface with the device's RGB, the space the Metal layer
/// draws in without colour matching. An untagged IOSurface takes Core
/// Animation's default profile and comes out lighter than the scene
/// around it: a soft cloud on a looping box's layer read eight to ten
/// levels brighter than the same cloud in the drawable. The software
/// patches tag their surfaces the same way, for the same reason.
unsafe fn tag_device_rgb(surface: Id) {
    unsafe {
        let space = CGColorSpaceCreateDeviceRGB();
        if space.is_null() {
            return;
        }
        let description = CGColorSpaceCopyPropertyList(space);
        CGColorSpaceRelease(space);
        if !description.is_null() {
            IOSurfaceSetValue(surface, kIOSurfaceColorSpace, description);
            CFRelease(description as *const c_void);
        }
    }
}

/// Writes premultiplied RGBA rows into a locked surface as premultiplied
/// BGRA, honouring the surface's own row stride.
unsafe fn fill_surface(surface: Id, px_width: usize, px_height: usize, premultiplied: &[u8]) -> bool {
    unsafe {
        let mut seed = 0u32;
        if msg_i32_u32_ptr(surface, sel("lockWithOptions:seed:"), 0, &mut seed) != 0 {
            return false;
        }
        let base = msg_ptr(surface, sel("baseAddress"));
        let stride = msg_u64(surface, sel("bytesPerRow")) as usize;
        if base.is_null() || stride < px_width * 4 {
            let _ = msg_i32_u32_ptr(surface, sel("unlockWithOptions:seed:"), 0, &mut seed);
            return false;
        }
        for row in 0..px_height {
            let src = &premultiplied[row * px_width * 4..(row + 1) * px_width * 4];
            let dst = std::slice::from_raw_parts_mut(base.add(row * stride), px_width * 4);
            bgra_row(src, dst);
        }
        let _ = msg_i32_u32_ptr(surface, sel("unlockWithOptions:seed:"), 0, &mut seed);
        true
    }
}

/// One row of premultiplied RGBA as the surface's BGRA: the channels
/// swap places and nothing else moves. The bytes are premultiplied on
/// both sides — a raster onto a transparent ground already is — so a
/// multiply here would square every soft edge's alpha into a dark fringe.
fn bgra_row(premultiplied: &[u8], bgra: &mut [u8]) {
    for (s, d) in premultiplied.as_chunks::<4>().0.iter().zip(bgra.as_chunks_mut::<4>().0) {
        *d = [s[2], s[1], s[0], s[3]];
    }
}

/// Mutates layers with the implicit animations OFF. Core Animation
/// otherwise wraps every `setFrame:`/`setContents:` in a quarter-second
/// implicit animation — a live-resized bar re-places its mark every
/// frame and the layer would chase the position with that lag while the
/// drawable lands instantly (the mark visibly dancing behind the
/// window). The transaction NESTS: the changes still land with the run
/// loop's outer transaction, which is the same one a live resize
/// presents the drawable in — layer and window touch down together.
unsafe fn without_actions(body: impl FnOnce()) {
    unsafe {
        let transaction = class("CATransaction");
        msg_void(transaction, sel("begin"));
        msg_void_bool(transaction, sel("setDisableActions:"), ObjcBool::YES);
        body();
        msg_void(transaction, sel("commit"));
    }
}

/// `drawRect:` — paints the dirty union from the backing through a
/// NO-COPY CGImage. The context arrives clipped to the dirty rect; the
/// CTM flip converts our top-down rows to AppKit's bottom-up world.
extern "C" fn bunny_draw_rect(this: Id, _sel: Sel, _dirty: CGRect) {
    BACKING.with(|stores| {
        let stores = stores.borrow();
        let Some(backing) = stores.get(&(this as usize)) else {
            return;
        };
        if backing.bytes.is_empty() {
            return;
        }
        unsafe {
            let graphics = msg_id(class("NSGraphicsContext"), sel("currentContext"));
            if graphics.is_null() {
                return;
            }
            let context = msg_id(graphics, sel("CGContext"));
            if context.is_null() {
                return;
            }
            let provider = CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                backing.bytes.as_ptr(),
                backing.bytes.len(),
                std::ptr::null(),
            );
            let space = CGColorSpaceCreateDeviceRGB();
            let image = CGImageCreate(
                backing.width,
                backing.height,
                8,
                32,
                backing.width * 4,
                space,
                ALPHA_PREMULTIPLIED_LAST,
                provider,
                std::ptr::null(),
                false,
                0,
            );
            let bounds = msg_rect(this, sel("bounds"));
            CGContextSaveGState(context);
            CGContextSetInterpolationQuality(context, INTERPOLATION_NONE);
            // no CTM flip: Quartz draws a CGImage upright in the y-up
            // context of a non-flipped view — flipping here would turn
            // the world on its head
            CGContextDrawImage(
                context,
                CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: bounds.size },
                image,
            );
            CGContextRestoreGState(context);
            CGImageRelease(image);
            CGColorSpaceRelease(space);
            CGDataProviderRelease(provider);
        }
    });
}

/// `NSViewWidthSizable | NSViewHeightSizable` — a subview that follows
/// every size its parent takes.
const VIEW_FILLS_ITS_PARENT: u64 = 2 | 16;

/// `NSVisualEffectMaterialFullScreenUI` — the material the system puts
/// behind a whole interface. Its tint follows the window's appearance,
/// and of the materials that do it is the thinnest: measured against
/// saturated bands it lets through about two and a half times the colour
/// `UnderWindowBackground` and `Sidebar` do, in light and in dark. The
/// strength of the tint is the scene's to say, with the alpha of its
/// canvas, so the system's own share is kept as small as it comes.
const MATERIAL_BEHIND_A_SCENE: i64 = 15;

/// The view a blurred window stands on: the system's effect view,
/// blurring what is BEHIND the window. It stays active when the window
/// is not key — a window that went flat every time the reader looked
/// away would be two different windows. Where the reader asked the
/// system to reduce transparency the view answers with a solid colour,
/// which is the system's promise to that reader and not ours to break.
///
/// Returned at +1.
unsafe fn blur_behind(frame: CGRect) -> Id {
    unsafe {
        let view = msg_id(class("NSVisualEffectView"), sel("alloc"));
        let view = msg_init_rect(view, sel("initWithFrame:"), frame);
        // NSVisualEffectBlendingModeBehindWindow
        msg_void_i64(view, sel("setBlendingMode:"), 0);
        // NSVisualEffectStateActive
        msg_void_i64(view, sel("setState:"), 1);
        msg_void_i64(view, sel("setMaterial:"), MATERIAL_BEHIND_A_SCENE);
        view
    }
}

/// The event view of a window — the view its scene presents on. It is
/// the content view, except in a blurred window, whose content view is
/// the system's effect view with the event view as its one child.
unsafe fn scene_view(window: Id) -> Id {
    unsafe {
        let content = msg_id(window, sel("contentView"));
        if content.is_null()
            || !msg_bool_id(content, sel("isKindOfClass:"), class("NSVisualEffectView")).get()
        {
            return content;
        }
        msg_id(msg_id(content, sel("subviews")), sel("firstObject"))
    }
}

/// Creates the app + the window with the event view, ready for blit.
/// Scene chrome hides the system title bar: full-size content, a
/// transparent titlebar and no title text — the native traffic lights
/// stay at the corner and the SCENE draws the bar. `min`, when given, is
/// the content floor a drag cannot go under — the same
/// `setContentMinSize:` a dialog is born with.
///
/// `background` is what the window shows where its scene paints
/// nothing, already resolved. A window that is not opaque is composited
/// by the alpha its scene leaves; a blurred one stands on the system's
/// own effect view, which blurs what is behind the window.
pub fn create_window(
    title: &str,
    size: CGSize,
    min: Option<CGSize>,
    chrome: crate::Chrome,
    manners: Manners,
    background: WindowBackground,
) -> WindowHandle {
    let scene_chrome = chrome.scene();
    unsafe {
        let pool = objc_autoreleasePoolPush();
        register_classes();

        let app = msg_id(class("NSApplication"), sel("sharedApplication"));
        // Regular: a terminal app gets a window, the Dock and focus
        let _ = msg_bool_i64(app, sel("setActivationPolicy:"), 0);

        let rect = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size };
        // titled | closable (+ miniaturizable, + resizable, + full-size
        // content when the scene owns the chrome). A mask without
        // Miniaturizable draws the yellow light dead, which is exactly
        // what a door that may not be put away should look like.
        let mut style: u64 = 1 | 2;
        if manners.minimizable {
            style |= 4;
        }
        if manners.resizable {
            style |= 8;
        }
        if scene_chrome {
            style |= 1 << 15;
        }
        // the subclass answers ONE question (key, under a dialog) and
        // inherits everything else
        let window = msg_id(class("BunnyWindow"), sel("alloc"));
        let window = msg_init_window(
            window,
            sel("initWithContentRect:styleMask:backing:defer:"),
            rect,
            style,
            2, // buffered
            ObjcBool::NO,
        );
        if scene_chrome {
            msg_void_bool(window, sel("setTitlebarAppearsTransparent:"), ObjcBool::YES);
            // NSWindowTitleHidden = 1 — the title still names the
            // window in Mission Control and the Dock
            msg_void_i64(window, sel("setTitleVisibility:"), 1);
        }
        if matches!(chrome, crate::Chrome::SceneToolbar(_)) {
            let toolbar = msg_id_arg(
                msg_id(class("NSToolbar"), sel("alloc")),
                sel("initWithIdentifier:"),
                ns_string("bunny.scene-toolbar"),
            );
            msg_void_bool(toolbar, sel("setShowsBaselineSeparator:"), ObjcBool::NO);
            msg_void_id(window, sel("setToolbar:"), toolbar);
            msg_void_i64(window, sel("setToolbarStyle:"), 3);
            msg_void_bool(window, sel("setShowsToolbarButton:"), ObjcBool::NO);
            msg_void(toolbar, sel("release"));
        }
        if let Some(min) = min {
            msg_void_size(window, sel("setContentMinSize:"), min);
        }
        let translucent = background.is_translucent();
        if translucent {
            // the window server composites the window by the alpha its
            // scene leaves; an opaque window would paint its own
            // background colour under every pixel
            msg_void_bool(window, sel("setOpaque:"), ObjcBool::NO);
            msg_void_id(
                window,
                sel("setBackgroundColor:"),
                msg_id(class("NSColor"), sel("clearColor")),
            );
        }

        let title = CString::new(title).expect("title without NUL");
        let ns_title = msg_id_cstr(
            class("NSString"),
            sel("stringWithUTF8String:"),
            title.as_ptr(),
        );
        msg_void_id(window, sel("setTitle:"), ns_title);
        msg_void(window, sel("center"));

        // the event view becomes the content view, with its own layer
        let view = msg_id(class("BunnyView"), sel("alloc"));
        let view = msg_init_rect(view, sel("initWithFrame:"), rect);
        register_file_drag(view);
        // the GPU graft goes BEFORE setWantsLayer: — a layer set first
        // makes the view layer-HOSTING (drawRect: never runs) and the
        // window presents by Metal, or from the CPU painter's surfaces
        if !crate::metal::try_install(
            view,
            msg_f64(window, sel("backingScaleFactor")),
            size.width,
            size.height,
            translucent,
        ) {
            software::install(view, translucent);
        }
        msg_void_bool(view, sel("setWantsLayer:"), ObjcBool::YES);
        if background == WindowBackground::Blurred {
            // the blur is the SYSTEM's: its effect view is the content
            // view, and the event view fills it. The scene composites
            // over the blur by the alpha it leaves, like any subview
            let behind = blur_behind(rect);
            msg_void_u64(view, sel("setAutoresizingMask:"), VIEW_FILLS_ITS_PARENT);
            msg_void_id(behind, sel("addSubview:"), view);
            msg_void_id(window, sel("setContentView:"), behind);
            // the window holds it now; the +1 of the alloc goes
            msg_void(behind, sel("release"));
        } else {
            msg_void_id(window, sel("setContentView:"), view);
        }

        // moved/entered/exited arrive via the tracking area — no first
        // responder dance, and InVisibleRect tracks the resize by itself
        // (the rect passed in is ignored). CursorUpdate makes the view the
        // one AppKit asks when it puts a cursor back (`bunny_cursor_update`)
        // instead of the window's arrow. 0x227 = MouseEnteredAndExited |
        // MouseMoved | CursorUpdate | ActiveInKeyWindow | InVisibleRect.
        let area = msg_id(class("NSTrackingArea"), sel("alloc"));
        let area = msg_init_tracking(
            area,
            sel("initWithRect:options:owner:userInfo:"),
            CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize { width: 0.0, height: 0.0 },
            },
            0x227,
            view,
            std::ptr::null_mut(),
        );
        msg_void_id(view, sel("addTrackingArea:"), area);
        // the view holds the area now; the +1 of the alloc goes
        msg_void(area, sel("release"));

        // delegate: resize repaints, and the last one out quits
        let delegate = msg_id(msg_id(class("BunnyDelegate"), sel("alloc")), sel("init"));
        msg_void_id(window, sel("setDelegate:"), delegate);
        // the slow frame beat fires at the delegate too
        DELEGATE.with(|slot| slot.set(delegate));

        let first = WINDOWS.with(|windows| {
            let mut windows = windows.borrow_mut();
            windows.push((window as usize, view, delegate));
            windows.len() == 1
        });
        if first {
            start_beat(window, view, delegate);
        }

        // `BUNNY_WINDOW_FLOATING`: the window rides above every normal
        // window. A measuring run asks for it, so the window it times is
        // seen and not covered — a covered window is a different workload.
        if std::env::var_os("BUNNY_WINDOW_FLOATING").is_some() {
            const NS_FLOATING_WINDOW_LEVEL: i64 = 3;
            msg_void_i64(window, sel("setLevel:"), NS_FLOATING_WINDOW_LEVEL);
        }
        msg_void_id(window, sel("makeKeyAndOrderFront:"), std::ptr::null_mut());
        // the keyboard is born pointing at the event view
        msg_void_id(window, sel("makeFirstResponder:"), view);
        msg_void_bool(app, sel("activateIgnoringOtherApps:"), ObjcBool::YES);
        // LAST: the traffic lights are placed after everything that
        // touches the chrome. `setTitle:` alone puts them back where
        // the system wants them, and it runs above.
        if let Some(at) = TRAFFIC_LIGHTS.with(Cell::get) {
            adopt_traffic_lights(window, at);
        }
        objc_autoreleasePoolPop(pool);

        WindowHandle { window, view }
    }
}

/// `NSWindowStyleMaskNonactivatingPanel` — borderless, and NEVER key:
/// the keyboard and the IME stay with the parent window.
const PANEL_STYLE: u64 = 1 << 7;

/// Creates a borderless, transparent child panel over `parent` — the
/// popover's own surface. It follows the parent on move by AppKit's
/// child-window contract; it carries NO delegate (closing it must
/// never terminate), no timer and no display link — the parent drives
/// every frame. The panel's chrome (background, border, shadow) is the
/// scene's own paint on a clear backdrop.
pub fn create_panel(parent: &WindowHandle, width: f64, height: f64) -> WindowHandle {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        register_classes();

        let rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width, height },
        };
        let panel = msg_id(class("NSPanel"), sel("alloc"));
        let panel = msg_init_window(
            panel,
            sel("initWithContentRect:styleMask:backing:defer:"),
            rect,
            PANEL_STYLE,
            2, // buffered
            ObjcBool::NO,
        );
        // the panel is a transparent sheet of glass: our scene paints
        // the popover's card, shadow included — the system shadow
        // would double it (and borderless panels default it ON)
        msg_void_bool(panel, sel("setOpaque:"), ObjcBool::NO);
        msg_void_id(panel, sel("setBackgroundColor:"), msg_id(class("NSColor"), sel("clearColor")));
        msg_void_bool(panel, sel("setHasShadow:"), ObjcBool::NO);
        // the store manages the lifetime — never AppKit's release
        msg_void_bool(panel, sel("setReleasedWhenClosed:"), ObjcBool::NO);

        let view = msg_id(class("BunnyView"), sel("alloc"));
        let view = msg_init_rect(view, sel("initWithFrame:"), rect);
        register_file_drag(view);
        // CPU present only: no metal graft on panels (v1)
        msg_void_bool(view, sel("setWantsLayer:"), ObjcBool::YES);
        msg_void_id(panel, sel("setContentView:"), view);

        // hover and exit work inside the panel like anywhere else — but
        // ActiveInKeyWindow does NOT, because a popover panel never takes
        // key (that is the whole point of a panel: the window behind it
        // keeps the keyboard). With the window's own 0x227 the tracking
        // area is simply inactive and the panel receives no moves at all:
        // the rows of a menu never light, a submenu never opens, and a
        // tooltip inside a popover never appears.
        //
        // 0x247 = MouseEnteredAndExited | MouseMoved | CursorUpdate |
        // **ActiveInActiveApp** | InVisibleRect. ActiveInActiveApp rather
        // than ActiveAlways: a popover belonging to an app that is not
        // frontmost should not be tracking the pointer, and the shell
        // already dismisses on an app switch. CursorUpdate as in the
        // window's: a panel that appears under the hand puts back the
        // scene's cursor, not the arrow.
        let area = msg_id(class("NSTrackingArea"), sel("alloc"));
        let area = msg_init_tracking(
            area,
            sel("initWithRect:options:owner:userInfo:"),
            CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize { width: 0.0, height: 0.0 },
            },
            0x247,
            view,
            std::ptr::null_mut(),
        );
        msg_void_id(view, sel("addTrackingArea:"), area);
        // the view holds the area now; the +1 of the alloc goes
        msg_void(area, sel("release"));

        // the child contract: the panel rides every parent move
        msg_void_id_i64(parent.window, sel("addChildWindow:ordered:"), panel, 1);

        objc_autoreleasePoolPop(pool);
        WindowHandle { window: panel, view }
    }
}

/// Which manners a dialog's window is born with — the two real windows a
/// scene can ask for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DialogManners {
    /// `OverlaySurface::Window`: a place the reader works in (Settings).
    /// `min` is the content's floor, `lights` the scene-chrome point.
    Workspace { min: (f64, f64), lights: Option<(f64, f64)> },
    /// `OverlaySurface::Alert`: a question — one size, no bar, no lights.
    Ask,
}

/// Creates a DIALOG window over `parent` — the real titled window an
/// overlay with `OverlaySurface::Window` asked for. Sized by its
/// CONTENT rect; the caller places it with
/// [`WindowHandle::set_content_frame_screen`].
///
/// The dialog manners, each pinned to its AppKit lever:
/// - titled | closable | resizable and NO miniaturizable — the yellow
///   button renders disabled, the JetBrains dialog's own bar;
/// - `NSWindowCollectionBehaviorFullScreenAuxiliary` — strips the
///   implicit fullscreen-primary every resizable window gets, so the
///   green button ZOOMS in place instead of going fullscreen, and lets
///   the window join a fullscreen parent's space instead of switching
///   away from it;
/// - a child of `parent` (`addChildWindow:ordered:` above) — floats
///   over it and rides its moves;
/// - its own delegate (`BunnyDialogDelegate`) — closing flips the
///   app's binding, never terminates, and a dialog resize never
///   re-places the PARENT's traffic lights;
/// - no timer, no display link, no Metal graft — the parent drives
///   every frame and the content arrives by CPU blit, the child
///   panel's own discipline.
///
/// `lights` = scene chrome: no system bar (full-size content, a
/// transparent titlebar, the title hidden but still naming the window
/// to the OS), and the native traffic lights placed at that point
/// from the window's top-left — the app's own header carries them,
/// the main window's `Chrome::SceneAt` road for a dialog.
///
/// An ALERT ([`DialogManners::Ask`]) is the same window with the
/// system's own alerts' shape instead: no bar and no lights at all.
pub fn create_dialog(
    parent: &WindowHandle,
    title: &str,
    width: f64,
    height: f64,
    manners: DialogManners,
) -> WindowHandle {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        register_classes();

        let rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width, height },
        };
        let (style, lights, bare): (u64, Option<(f64, f64)>, bool) = match manners {
            // titled | closable | resizable — miniaturizable stays OFF,
            // so the yellow light is born disabled (+ full-size content
            // when the dialog's own header owns the top edge)
            DialogManners::Workspace { lights: Some(lights), .. } => {
                (1 | 2 | 8 | (1 << 15), Some(lights), true)
            }
            DialogManners::Workspace { lights: None, .. } => (1 | 2 | 8, None, false),
            // titled ONLY for what a title brings — the system's shadow,
            // its rounded corners, a window that can take key — over
            // full-size content with the bar made invisible. Not
            // closable, not resizable, not miniaturizable: an alert's
            // answers are its buttons, Escape and ⌘., and its size is
            // its content's (the shell sets the frame layout fitted)
            DialogManners::Ask => (1 | (1 << 15), None, true),
        };
        let window = msg_id(class("BunnyWindow"), sel("alloc"));
        let window = msg_init_window(
            window,
            sel("initWithContentRect:styleMask:backing:defer:"),
            rect,
            style,
            2, // buffered
            ObjcBool::NO,
        );
        if bare {
            msg_void_bool(window, sel("setTitlebarAppearsTransparent:"), ObjcBool::YES);
            // NSWindowTitleHidden = 1 — the title still names the
            // window in Mission Control
            msg_void_i64(window, sel("setTitleVisibility:"), 1);
        }
        if matches!(manners, DialogManners::Ask) {
            // the three lights would stand disabled in the invisible
            // bar: an alert has none, so they go (hidden, not removed —
            // AppKit keeps its own buttons)
            for kind in WINDOW_BUTTONS {
                let button = msg_id_u64(window, sel("standardWindowButton:"), kind);
                if !button.is_null() {
                    msg_void_bool(button, sel("setHidden:"), ObjcBool::YES);
                }
            }
        }
        // NSWindowCollectionBehaviorFullScreenAuxiliary (1 << 8)
        msg_void_u64(window, sel("setCollectionBehavior:"), 1 << 8);
        if let DialogManners::Workspace { min: (min_width, min_height), .. } = manners {
            msg_void_size(
                window,
                sel("setContentMinSize:"),
                CGSize { width: min_width, height: min_height },
            );
        }
        let title = CString::new(title).expect("title without NUL");
        let ns_title = msg_id_cstr(
            class("NSString"),
            sel("stringWithUTF8String:"),
            title.as_ptr(),
        );
        msg_void_id(window, sel("setTitle:"), ns_title);
        // the store manages the lifetime — never AppKit's release
        msg_void_bool(window, sel("setReleasedWhenClosed:"), ObjcBool::NO);

        let view = msg_id(class("BunnyView"), sel("alloc"));
        let view = msg_init_rect(view, sel("initWithFrame:"), rect);
        register_file_drag(view);
        // the GPU graft, BEFORE setWantsLayer: — the main window's own
        // discipline. A dialog is a real window that the reader
        // resizes, and a CPU raster of its whole content on every step
        // of the drag is what made one lag its own corner. Refused or
        // failed, the view takes the CPU road (present_pixels).
        if !crate::metal::try_install(
            view,
            msg_f64(parent.window, sel("backingScaleFactor")),
            width,
            height,
            false,
        ) {
            software::install(view, false);
        }
        msg_void_bool(view, sel("setWantsLayer:"), ObjcBool::YES);
        msg_void_id(window, sel("setContentView:"), view);

        // hover must work while EITHER of our windows is key — the
        // panel's reasoning, spelled out above `PANEL_STYLE`. 0x247 =
        // MouseEnteredAndExited | MouseMoved | CursorUpdate |
        // ActiveInActiveApp | InVisibleRect.
        let area = msg_id(class("NSTrackingArea"), sel("alloc"));
        let area = msg_init_tracking(
            area,
            sel("initWithRect:options:owner:userInfo:"),
            CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize { width: 0.0, height: 0.0 },
            },
            0x247,
            view,
            std::ptr::null_mut(),
        );
        msg_void_id(view, sel("addTrackingArea:"), area);
        // the view holds the area now; the +1 of the alloc goes
        msg_void(area, sel("release"));

        let delegate = msg_id(msg_id(class("BunnyDialogDelegate"), sel("alloc")), sel("init"));
        msg_void_id(window, sel("setDelegate:"), delegate);

        // the child contract: floats above the parent, rides its
        // moves, and joins the space the parent is on — a fullscreen
        // space included
        msg_void_id_i64(parent.window, sel("addChildWindow:ordered:"), window, 1);

        // LAST, the main window's own discipline: the lights are
        // placed after everything that touches the chrome
        if let Some((x, y)) = lights {
            adopt_traffic_lights(window, (x, y, None));
        }

        objc_autoreleasePoolPop(pool);
        WindowHandle { window, view }
    }
}

impl WindowHandle {
    /// Places the panel at a SCREEN rect (AppKit coordinates, y-up) —
    /// the parent's `layout_rect_to_screen` produces it.
    pub fn set_frame_screen(&self, rect: CGRect) {
        unsafe { msg_void_rect_bool(self.window, sel("setFrame:display:"), rect, ObjcBool::YES) };
    }

    /// The panel lets the pointer through to the window under it: no
    /// press, no move, no entry or exit and no cursor of its own. For a
    /// surface that takes no input — and whose bleed lies over the very
    /// box it stands beside.
    pub fn pass_pointer_through(&self) {
        unsafe { msg_void_bool(self.window, sel("setIgnoresMouseEvents:"), ObjcBool::YES) };
    }

    /// Registers where this panel's view sits in SCENE coordinates —
    /// its pointer events translate back through it.
    pub fn set_scene_origin(&self, x: f64, y: f64) {
        PANEL_ORIGINS.with(|origins| {
            origins.borrow_mut().insert(self.view as usize, (x, y));
        });
    }

    /// Detaches and hides a child panel, and forgets its stores. The
    /// panel object stays reusable-dead (released when the process
    /// goes) — panels are few and pooled by path.
    pub fn close_panel(&self, parent: &WindowHandle) {
        update_modal_scopes(|scopes| scopes.end(self.raw_window()));
        unsafe {
            // the ACTUAL holder, not the caller's guess: a dropdown
            // born inside a dialog is the DIALOG's child, and the
            // dialog itself is the main window's
            let holder = msg_id(self.window, sel("parentWindow"));
            let holder = if holder.is_null() { parent.window } else { holder };
            msg_void_id(holder, sel("removeChildWindow:"), self.window);
            msg_void_id(self.window, sel("orderOut:"), std::ptr::null_mut());
        }
        PANEL_ORIGINS.with(|origins| {
            origins.borrow_mut().remove(&(self.view as usize));
        });
        BACKING.with(|stores| {
            stores.borrow_mut().remove(&(self.view as usize));
        });
        software::forget(self.view as usize);
    }

    /// Lets a closed POPOVER panel go: the panel and its view were made
    /// with a +1 each (`setReleasedWhenClosed:NO` keeps AppKit's hands
    /// off), and a store that forgot the handle after `close_panel`
    /// leaked both — a window for every tooltip ever shown. Never for a
    /// dialog, which the shell pools and shows again.
    pub fn release_panel(self) {
        unsafe {
            msg_void_id(self.window, sel("setContentView:"), std::ptr::null_mut());
            msg_void(self.view, sel("release"));
            msg_void(self.window, sel("release"));
        }
    }

    /// The screen's visible frame in this window's LAYOUT coordinates
    /// (top-left origin; left/above the window comes out negative).
    /// `None` when the window is off every screen.
    pub fn screen_bounds_in_layout(&self) -> Option<(f64, f64, f64, f64)> {
        unsafe {
            let screen = msg_id(self.window, sel("screen"));
            if screen.is_null() {
                return None;
            }
            // asked every frame, and it moves only with the window, its
            // screen or the screen's own furniture (the Dock, the menu
            // bar): the answer is kept for the window's frame and its
            // screen, and asked again at least once a second
            let frame = msg_rect(self.window, sel("frame"));
            let bounds = msg_rect(self.view, sel("bounds"));
            let key = (screen as usize, rect_bits(frame), rect_bits(bounds));
            let now = std::time::Instant::now();
            if let Some(kept) = SCREEN_BOUNDS.with(|slot| {
                slot.get().filter(|(at, kept_key, _)| {
                    *kept_key == key && now.duration_since(*at) < SCREEN_BOUNDS_KEPT
                })
            }) {
                return Some(kept.2);
            }
            let visible = msg_rect(screen, sel("visibleFrame"));
            let in_window = msg_rect_rect(self.window, sel("convertRectFromScreen:"), visible);
            // AppKit flip: y-up window coords → top-left layout coords
            let top = bounds.size.height - in_window.origin.y - in_window.size.height;
            let answer = (in_window.origin.x, top, in_window.size.width, in_window.size.height);
            SCREEN_BOUNDS.with(|slot| slot.set(Some((now, key, answer))));
            Some(answer)
        }
    }
}

/// The screen's usable bounds as the main window last read them, keyed by
/// its screen, its frame and its view's bounds.
type ScreenBoundsKey = (usize, [u64; 4], [u64; 4]);

thread_local! {
    static SCREEN_BOUNDS: Cell<Option<(std::time::Instant, ScreenBoundsKey, (f64, f64, f64, f64))>> =
        const { Cell::new(None) };
}

/// How long the screen's bounds are trusted for the same window frame.
const SCREEN_BOUNDS_KEPT: std::time::Duration = std::time::Duration::from_secs(1);

fn rect_bits(rect: CGRect) -> [u64; 4] {
    [rect.origin.x.to_bits(), rect.origin.y.to_bits(), rect.size.width.to_bits(), rect.size.height.to_bits()]
}

// MARK: - The menu bar

/// What an item on the shell's own target stands for, by the item's `tag`.
/// The standard edits and the platform's items carry no entry: AppKit
/// sends them by selector, up the responder chain.
#[derive(Clone, Copy)]
enum MenuEntry {
    /// A command the menu's window runs.
    Command(ActionId),
    /// Quit: the app's command while the window answers it, and the
    /// system's `terminate:` otherwise.
    Quit(Option<ActionId>),
}

thread_local! {
    /// The items of the bar now on screen, indexed by tag. A new bar
    /// replaces the table whole.
    static MENU_ENTRIES: RefCell<Vec<MenuEntry>> = const { RefCell::new(Vec::new()) };
    /// The one `BunnyMenuTarget` the bar's commands are sent to, as an
    /// address. Born with the first bar and never released: an item holds
    /// its target weakly, and this outlives every item.
    static MENU_TARGET: Cell<usize> = const { Cell::new(0) };
    /// "Does this window answer this item?" — installed by the app, which
    /// knows which runtime a window belongs to.
    static MENU_ANSWERS: RefCell<Option<Box<dyn Fn(usize, Pick) -> bool>>> =
        const { RefCell::new(None) };
}

/// Registers who says whether a window answers a menu item: the app's
/// windows by their address, the item by what it asks.
pub fn set_menu_answers(answers: Box<dyn Fn(usize, Pick) -> bool>) {
    MENU_ANSWERS.with(|slot| *slot.borrow_mut() = Some(answers));
}

fn menu_answers(window: usize, pick: Pick) -> bool {
    MENU_ANSWERS.with(|slot| slot.borrow().as_ref().is_some_and(|answers| answers(window, pick)))
}

/// The window a menu command acts on: the key window's owner (a dialog
/// or a popover panel answers for the window it hangs from), else the
/// main window's, else the oldest open window. A window that is not the
/// app's — the About panel, a system sheet — is passed over.
fn menu_window() -> usize {
    let ours = |window: usize| {
        WINDOWS.with(|windows| windows.borrow().iter().any(|(open, _, _)| *open == window))
    };
    unsafe {
        let app = msg_id(class("NSApplication"), sel("sharedApplication"));
        for question in ["keyWindow", "mainWindow"] {
            let owner = owning_window(msg_id(app, sel(question)));
            if owner != 0 && ours(owner) {
                return owner;
            }
        }
    }
    WINDOWS.with(|windows| windows.borrow().first().map_or(0, |(window, _, _)| *window))
}

fn menu_entry(item: Id) -> Option<MenuEntry> {
    let tag = unsafe { msg_i64(item, sel("tag")) };
    let index = usize::try_from(tag).ok()?;
    MENU_ENTRIES.with(|entries| entries.borrow().get(index).copied())
}

unsafe fn terminate() {
    unsafe {
        let app = msg_id(class("NSApplication"), sel("sharedApplication"));
        msg_void_id(app, sel("terminate:"), std::ptr::null_mut());
    }
}

/// `bunnyMenuPick:` — a command chosen from the bar, by click or by its
/// key equivalent, travels to its window as an event like any other.
extern "C" fn bunny_menu_pick(_this: Id, _sel: Sel, item: Id) {
    let Some(entry) = menu_entry(item) else {
        return;
    };
    let window = menu_window();
    match entry {
        MenuEntry::Command(action) => dispatch_from(window, AppEvent::Menu(Pick::Command(action))),
        MenuEntry::Quit(Some(action)) if menu_answers(window, Pick::Command(action)) => {
            dispatch_from(window, AppEvent::Menu(Pick::Command(action)));
        }
        MenuEntry::Quit(_) => unsafe { terminate() },
    }
}

/// `validateMenuItem:` on the target: a command is enabled while its
/// window answers it, and Quit always is.
extern "C" fn bunny_menu_validate(_this: Id, _sel: Sel, item: Id) -> ObjcBool {
    ObjcBool::new(match menu_entry(item) {
        Some(MenuEntry::Command(action)) => menu_answers(menu_window(), Pick::Command(action)),
        Some(MenuEntry::Quit(_)) => true,
        None => false,
    })
}

/// The name of a selector, when it has one.
unsafe fn selector_name(selector: Sel) -> Option<String> {
    let name = unsafe { sel_getName(selector) };
    (!name.is_null())
        .then(|| unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy().into_owned())
}

/// `cut:`, `copy:`, `paste:`, `selectAll:`, `undo:` and `redo:` on the
/// framework's view — Edit's items, sent to the first responder, reach the
/// window this view draws. A hosted page that holds the keyboard answers
/// its own and never sends them here.
extern "C" fn bunny_view_edit(this: Id, selector: Sel, _sender: Id) {
    let Some(edit) = (unsafe { selector_name(selector) })
        .as_deref()
        .and_then(crate::menu::edit_of_selector)
    else {
        return;
    };
    let window = unsafe { msg_id(this, sel("window")) };
    dispatch_to(window, AppEvent::Menu(Pick::Edit(edit)));
}

/// `validateMenuItem:` on the view: an edit is enabled while this window's
/// keyboard is held by someone who can take it.
extern "C" fn bunny_view_validate(this: Id, _sel: Sel, item: Id) -> ObjcBool {
    let edit = unsafe { selector_name(msg_sel(item, sel("action"))) }
        .as_deref()
        .and_then(crate::menu::edit_of_selector);
    match edit {
        Some(edit) => {
            let window = owning_window(unsafe { msg_id(this, sel("window")) });
            ObjcBool::new(menu_answers(window, Pick::Edit(edit)))
        }
        None => ObjcBool::YES,
    }
}

/// The app's name as the menu bar shows it: the bundle's, or the process's
/// when there is no bundle.
pub fn app_name() -> String {
    unsafe {
        let running = msg_id(class("NSRunningApplication"), sel("currentApplication"));
        let name = msg_id(running, sel("localizedName"));
        let name = if name.is_null() {
            msg_id(msg_id(class("NSProcessInfo"), sel("processInfo")), sel("processName"))
        } else {
            name
        };
        text_argument_to_string(name)
    }
}

/// Puts `menus` on the menu bar, replacing the bar that was there.
pub(crate) fn install_menu_bar(menus: &[crate::menu::NativeMenu]) {
    use crate::menu::MenuKind;

    unsafe {
        register_classes();
        let pool = objc_autoreleasePoolPush();
        MENU_ENTRIES.with(|entries| entries.borrow_mut().clear());
        let app = msg_id(class("NSApplication"), sel("sharedApplication"));
        let bar = new_menu("");
        for menu in menus {
            let item = new_item(&menu.title, None, None);
            let submenu = build_menu(menu);
            msg_void_id(item, sel("setSubmenu:"), submenu);
            match menu.kind {
                MenuKind::Window => msg_void_id(app, sel("setWindowsMenu:"), submenu),
                MenuKind::Help => msg_void_id(app, sel("setHelpMenu:"), submenu),
                MenuKind::App | MenuKind::Plain => {}
            }
            msg_void(submenu, sel("release"));
            msg_void_id(bar, sel("addItem:"), item);
            msg_void(item, sel("release"));
        }
        msg_void_id(app, sel("setMainMenu:"), bar);
        msg_void(bar, sel("release"));
        objc_autoreleasePoolPop(pool);
    }
}

/// One `NSMenu`, owned by the caller (+1).
unsafe fn build_menu(menu: &crate::menu::NativeMenu) -> Id {
    use crate::menu::Line;

    unsafe {
        let native = new_menu(&menu.title);
        for line in &menu.lines {
            let item = match line {
                Line::Command { title, action, key } => {
                    targeted(new_item(title, Some("bunnyMenuPick:"), key.as_ref()), MenuEntry::Command(*action))
                }
                Line::Quit { title, action, key } => {
                    targeted(new_item(title, Some("bunnyMenuPick:"), key.as_ref()), MenuEntry::Quit(*action))
                }
                Line::Edit { edit, title, key } => {
                    new_item(title, Some(crate::menu::edit_selector(*edit)), key.as_ref())
                }
                Line::System { title, selector, key } => new_item(title, Some(selector), key.as_ref()),
                Line::Services { title } => {
                    let item = new_item(title, None, None);
                    let services = new_menu(title);
                    msg_void_id(item, sel("setSubmenu:"), services);
                    let app = msg_id(class("NSApplication"), sel("sharedApplication"));
                    msg_void_id(app, sel("setServicesMenu:"), services);
                    msg_void(services, sel("release"));
                    item
                }
                Line::Submenu(submenu) => {
                    let item = new_item(&submenu.title, None, None);
                    let built = build_menu(submenu);
                    msg_void_id(item, sel("setSubmenu:"), built);
                    msg_void(built, sel("release"));
                    item
                }
                Line::Separator => {
                    // autoreleased, and the menu keeps it
                    msg_void_id(native, sel("addItem:"), msg_id(class("NSMenuItem"), sel("separatorItem")));
                    continue;
                }
            };
            msg_void_id(native, sel("addItem:"), item);
            msg_void(item, sel("release"));
        }
        native
    }
}

/// An empty `NSMenu`, owned by the caller (+1).
unsafe fn new_menu(title: &str) -> Id {
    unsafe { msg_id_arg(msg_id(class("NSMenu"), sel("alloc")), sel("initWithTitle:"), ns_string(title)) }
}

/// An `NSMenuItem`, owned by the caller (+1): `action` sent up the
/// responder chain unless a target is set, and the key equivalent with its
/// mask exactly as given.
unsafe fn new_item(title: &str, action: Option<&str>, key: Option<&crate::menu::KeyEquivalent>) -> Id {
    unsafe {
        let equivalent = key.map_or_else(String::new, |key| key.key.to_string());
        let item = msg_init_item(
            msg_id(class("NSMenuItem"), sel("alloc")),
            sel("initWithTitle:action:keyEquivalent:"),
            ns_string(title),
            action.map_or(std::ptr::null_mut(), |action| sel(action)),
            ns_string(&equivalent),
        );
        if let Some(key) = key {
            msg_void_u64(item, sel("setKeyEquivalentModifierMask:"), key.mask);
        }
        item
    }
}

/// Points an item at the shell's target, tagged with what it stands for.
unsafe fn targeted(item: Id, entry: MenuEntry) -> Id {
    let tag = MENU_ENTRIES.with(|entries| {
        let mut entries = entries.borrow_mut();
        entries.push(entry);
        entries.len() - 1
    });
    unsafe {
        msg_void_id(item, sel("setTarget:"), menu_target());
        msg_void_i64(item, sel("setTag:"), i64::try_from(tag).unwrap_or(i64::MAX));
    }
    item
}

/// The shell's one menu target — see [`MENU_TARGET`].
unsafe fn menu_target() -> Id {
    MENU_TARGET.with(|slot| {
        if slot.get() == 0 {
            let target = unsafe { msg_id(msg_id(class("BunnyMenuTarget"), sel("alloc")), sel("init")) };
            slot.set(target as usize);
        }
        slot.get() as Id
    })
}

/// Enters the AppKit run loop — returns when the app terminates.
pub fn run() {
    unsafe {
        let app = msg_id(class("NSApplication"), sel("sharedApplication"));
        msg_void(app, sel("run"));
    }
}

// MARK: - Clipboard

/// Writes text to the system's general pasteboard.
pub fn clipboard_write(text: &str) {
    unsafe {
        let pasteboard = msg_id(class("NSPasteboard"), sel("generalPasteboard"));
        let _ = msg_i64(pasteboard, sel("clearContents"));
        let Ok(text) = CString::new(text) else { return };
        let string = msg_id_cstr(class("NSString"), sel("stringWithUTF8String:"), text.as_ptr());
        let _ = msg_bool_id_id(
            pasteboard,
            sel("setString:forType:"),
            string,
            NSPasteboardTypeString,
        );
    }
}

/// Reads the general pasteboard's text (`None` = empty or non-text).
pub fn clipboard_read() -> Option<String> {
    unsafe {
        let pasteboard = msg_id(class("NSPasteboard"), sel("generalPasteboard"));
        let string = msg_id_arg(pasteboard, sel("stringForType:"), NSPasteboardTypeString);
        if string.is_null() {
            return None;
        }
        let utf8 = msg_id(string, sel("UTF8String")) as *const c_char;
        if utf8.is_null() {
            return None;
        }
        Some(std::ffi::CStr::from_ptr(utf8).to_string_lossy().into_owned())
    }
}

/// `NSBitmapImageFileTypePNG`.
const BITMAP_FILE_TYPE_PNG: u64 = 4;

/// Reads a picture off the general pasteboard: PNG first, TIFF after (the
/// order the system itself offers a screenshot and an image copied from a
/// page), the TIFF re-encoded as PNG — the one of the two a receiver
/// takes, the way the Windows twin re-encodes its DIB. `None` when neither
/// is there, and `None` when the copy also carries text, by the rule every
/// shell shares ([`bunny_ui::clipboard::picture_to_read`]): Office and
/// iWork put a rendering of every selection beside its text, and a pasted
/// paragraph must stay a paragraph.
///
/// The pasteboard's TYPES are asked first, so a text copy never makes the
/// source app render the picture it will not be asked for.
pub fn clipboard_read_image() -> Option<bunny_ui::clipboard::ClipboardImage> {
    use bunny_ui::clipboard::{ClipboardImage, Picture, picture_to_read};
    unsafe {
        let pasteboard = msg_id(class("NSPasteboard"), sel("generalPasteboard"));
        let png = msg_id_cstr(
            class("NSString"),
            sel("stringWithUTF8String:"),
            c"public.png".as_ptr(),
        );
        let tiff = msg_id_cstr(
            class("NSString"),
            sel("stringWithUTF8String:"),
            c"public.tiff".as_ptr(),
        );
        let types = msg_id(pasteboard, sel("types"));
        let has =
            |kind: Id| !types.is_null() && msg_bool_id(types, sel("containsObject:"), kind).get();
        let picture = picture_to_read(has(NSPasteboardTypeString), has(png), has(tiff))?;
        let bytes = match picture {
            Picture::Png => data_bytes(msg_id_arg(pasteboard, sel("dataForType:"), png))?,
            Picture::Native => tiff_to_png(msg_id_arg(pasteboard, sel("dataForType:"), tiff))?,
        };
        Some(ClipboardImage {
            media_type: "image/png".to_owned(),
            bytes,
        })
    }
}

/// An `NSData`'s bytes, copied out; `None` for a nil or empty one.
///
/// # Safety
///
/// `data` is nil or an `NSData`.
unsafe fn data_bytes(data: Id) -> Option<Vec<u8>> {
    if data.is_null() {
        return None;
    }
    unsafe {
        let length = msg_u64(data, sel("length")) as usize;
        let bytes = msg_id(data, sel("bytes")) as *const u8;
        (length > 0 && !bytes.is_null()).then(|| std::slice::from_raw_parts(bytes, length).to_vec())
    }
}

/// A TIFF's bytes re-encoded as PNG through `NSBitmapImageRep` — the
/// system's own codec, so any TIFF the pasteboard can hold, it can read.
/// `None` when the data is not a bitmap it can decode.
///
/// # Safety
///
/// `tiff` is nil or an `NSData`.
unsafe fn tiff_to_png(tiff: Id) -> Option<Vec<u8>> {
    if tiff.is_null() {
        return None;
    }
    unsafe {
        let rep = msg_id_arg(class("NSBitmapImageRep"), sel("imageRepWithData:"), tiff);
        if rep.is_null() {
            return None;
        }
        let properties = msg_id(class("NSDictionary"), sel("dictionary"));
        data_bytes(msg_id_u64_id(
            rep,
            sel("representationUsingType:properties:"),
            BITMAP_FILE_TYPE_PNG,
            properties,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_surface_is_tagged_with_the_drawables_colour_space() {
        let surface = unsafe { make_surface(4, 4) };
        assert!(!surface.is_null(), "the system gives a 4×4 surface");
        let tagged = unsafe { IOSurfaceCopyValue(surface, kIOSurfaceColorSpace) };
        assert!(!tagged.is_null(), "untagged, Core Animation colour-matches it lighter than the scene");
        unsafe {
            CFRelease(tagged as *const c_void);
            msg_void(surface, sel("release"));
        }
    }

    #[test]
    fn a_live_surface_takes_premultiplied_bytes_as_they_are() {
        // a soft edge, rastered onto a transparent ground: half an orange
        // ink is (100, 50, 25) at alpha 128 — already premultiplied
        let soft = [100, 50, 25, 128, 200, 100, 50, 255, 0, 0, 0, 0];
        let mut bgra = [0u8; 12];
        bgra_row(&soft, &mut bgra);
        assert_eq!(
            bgra,
            [25, 50, 100, 128, 50, 100, 200, 255, 0, 0, 0, 0],
            "a second multiply would darken the edge to (50, 25, 12)"
        );
    }

    #[test]
    fn a_still_window_cannot_park_another_windows_slow_clock() {
        let mut ticks = SlowTicks::default();
        assert!(!ticks.set(1, false));
        assert!(ticks.set(2, true));
        assert!(ticks.set(1, false));
        assert!(ticks.remove(1));
        assert!(!ticks.remove(2));
        assert!(!ticks.set(2, false), "a reused window identity has no old request");
    }

    #[test]
    fn the_blink_timer_parks_and_leaves_with_its_owner() {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let delegate = msg_id(msg_id(class("NSObject"), sel("alloc")), sel("init"));
            BLINK_WANTS.with(|wants| wants.borrow_mut().0.clear());
            install_blink(delegate);
            let first = BLINK.with(Cell::get);
            msg_id(first, sel("retain"));
            let fire_at = |timer| msg_f64(msg_id(timer, sel("fireDate")), sel("timeIntervalSinceReferenceDate"));
            let parked = fire_at(first);
            want_blink(1, true);
            let armed = fire_at(first);
            assert!(armed < parked, "work brings the parked clock back");
            want_blink(2, false);
            assert_eq!(fire_at(first).to_bits(), armed.to_bits(), "another event preserves the armed cadence");
            install_blink(delegate);
            let second = BLINK.with(Cell::get);
            assert_ne!(first, second);
            assert!(!msg_bool(first, sel("isValid")).get(), "the former owner leaves no timer behind");
            assert!(msg_bool(second, sel("isValid")).get());
            assert!(fire_at(second) < parked, "the surviving window's request follows the owner");
            want_blink(1, false);
            assert_eq!(fire_at(second).to_bits(), parked.to_bits(), "the last request parks the timer");
            BLINK.with(|slot| slot.set(std::ptr::null_mut()));
            msg_void(second, sel("invalidate"));
            BLINK_WANTS.with(|wants| wants.borrow_mut().0.clear());
            BLINKING.with(|running| running.set(false));
            msg_void(first, sel("release"));
            msg_void(delegate, sel("release"));
            objc_autoreleasePoolPop(pool);
        }
    }

    #[test]
    fn an_empty_task_queue_never_arms_an_unused_alarm() {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let delegate = msg_id(msg_id(class("NSObject"), sel("alloc")), sel("init"));
            let old_delegate = DELEGATE.with(|slot| slot.replace(delegate));
            assert!(TASKS.with(Cell::get).is_null());
            assert!(TASKS_AIM.with(Cell::get).is_none());
            aim_tasks(None);
            assert!(TASKS.with(Cell::get).is_null(), "no deadline must create no hourly wake");

            aim_tasks(Some(60.0));
            let timer = TASKS.with(Cell::get);
            assert!(!timer.is_null(), "a sleeping task still gets an alarm");
            let fire_at = |timer| msg_f64(msg_id(timer, sel("fireDate")), sel("timeIntervalSinceReferenceDate"));
            let armed = fire_at(timer);
            aim_tasks(None);
            let parked = fire_at(timer);
            assert!(parked > armed + TASKS_FAR, "an emptied queue parks its existing alarm");
            aim_tasks(None);
            assert_eq!(fire_at(timer).to_bits(), parked.to_bits());
            aim_tasks(Some(120.0));
            assert_eq!(TASKS.with(Cell::get), timer, "a later task reuses the alarm");
            assert!(fire_at(timer) < parked);

            TASKS.with(|slot| slot.set(std::ptr::null_mut()));
            TASKS_AIM.with(|aim| aim.set(None));
            msg_void(timer, sel("invalidate"));
            DELEGATE.with(|slot| slot.set(old_delegate));
            msg_void(delegate, sel("release"));
            objc_autoreleasePoolPop(pool);
        }
    }

    /// A frame's four outfits reach macOS 15's frame cursor at a position on
    /// their own axis, in the SDK's bits (`NSCursor.h`: top 1, left 2,
    /// bottom 4, right 8), and a seam never does — a divider is not a frame.
    /// Before macOS 15 the edges borrow the divider's resizer and a corner,
    /// which had no public cursor, wears the arrow. And on this machine each
    /// of the ten names a real cursor.
    #[test]
    fn a_frame_edge_wears_the_resizer_a_window_edge_wears() {
        assert_eq!(frame_position(Cursor::FrameLeftRight), Some(8), "right");
        assert_eq!(frame_position(Cursor::FrameUpDown), Some(4), "bottom");
        assert_eq!(frame_position(Cursor::FrameUpLeftDownRight), Some(12), "bottom-right");
        assert_eq!(frame_position(Cursor::FrameUpRightDownLeft), Some(6), "bottom-left");
        assert_eq!(frame_position(Cursor::ResizeLeftRight), None, "a seam is a divider");
        assert_eq!(frame_position(Cursor::ResizeUpDown), None);
        assert_eq!(classic_name(Cursor::FrameLeftRight), "resizeLeftRightCursor");
        assert_eq!(classic_name(Cursor::FrameUpDown), "resizeUpDownCursor");
        assert_eq!(classic_name(Cursor::FrameUpRightDownLeft), "arrowCursor");
        // AppKit answers no cursor at all before the application exists —
        // the shell always runs inside one
        let cursors = unsafe {
            msg_id(class("NSApplication"), sel("sharedApplication"));
            class("NSCursor")
        };
        let framed = unsafe {
            msg_bool_sel(cursors, sel("respondsToSelector:"), sel(FRAME_RESIZE)).get()
        };
        if framed {
            // where the frame cursor exists the shell asks for it, and a
            // frame's edge stops wearing the divider's resizer
            let divider = unsafe { msg_id(cursors, sel("resizeUpDownCursor")) };
            assert_ne!(unsafe { shape_of(Cursor::FrameUpDown) }, divider);
        }
        for outfit in [
            Cursor::Arrow,
            Cursor::Text,
            Cursor::Pointing,
            Cursor::Cell,
            Cursor::ResizeLeftRight,
            Cursor::ResizeUpDown,
            Cursor::FrameLeftRight,
            Cursor::FrameUpDown,
            Cursor::FrameUpLeftDownRight,
            Cursor::FrameUpRightDownLeft,
            Cursor::Grab,
            Cursor::Grabbing,
            Cursor::Move,
            Cursor::Crosshair,
        ] {
            assert!(!unsafe { shape_of(outfit) }.is_null(), "{outfit:?} names no cursor");
        }
    }

    /// The shell puts back a cursor AppKit replaced behind its back.
    ///
    /// AppKit sets the cursor too: the arrow, whenever the hand leaves a
    /// cursor-update area that is not the scene's — the traffic lights, a
    /// hosted page. The shell used to speak only when its ANSWER changed, so
    /// it believed the hand it had set once was still on screen, and a button
    /// wore the arrow until some box said something else. The pointer's next
    /// move puts the hand back, and so does AppKit's own question.
    #[test]
    fn the_pointer_puts_back_a_cursor_appkit_replaced() {
        // AppKit answers no cursor at all before the application exists
        let current = || unsafe {
            msg_id(class("NSApplication"), sel("sharedApplication"));
            msg_id(class("NSCursor"), sel("currentCursor"))
        };
        current();
        let (arrow, hand, beam) =
            unsafe { (shape_of(Cursor::Arrow), shape_of(Cursor::Pointing), shape_of(Cursor::Text)) };
        let appkit_sets = |shape: Id| unsafe { msg_void(shape, sel("set")) };
        let update = unsafe { sel("cursorUpdate:") };
        let appkit_asks = || bunny_cursor_update(std::ptr::null_mut(), update, std::ptr::null_mut());

        wear(Cursor::Pointing, true);
        assert_eq!(current(), hand, "the hand over a button");
        appkit_sets(arrow);
        wear(Cursor::Pointing, false);
        assert_eq!(current(), arrow, "without insisting, only a new answer speaks");
        wear(Cursor::Pointing, true);
        assert_eq!(current(), hand, "the pointer's next move puts the hand back");

        appkit_sets(arrow);
        appkit_asks();
        assert_eq!(current(), hand, "asked, the view answers with the scene's cursor, not the arrow");

        // over a page with only the default to say, the shell steps back:
        // asked, it says nothing, and the page's own cursor stays
        yield_cursor();
        appkit_sets(beam);
        appkit_asks();
        assert_eq!(current(), beam, "the page keeps its own");
        wear(Cursor::Arrow, true);
        assert_eq!(current(), arrow, "and off the page the scene speaks again");

        // between two turns of the shell — a popover ordered in under the
        // still hand — the run loop's keeper puts the scene's cursor back
        INSIST.with(|kept| kept.set(1));
        wear(Cursor::Pointing, true);
        appkit_sets(arrow);
        keep(|| true, || 1);
        assert_eq!(current(), hand, "the keeper puts the hand back");
        appkit_sets(arrow);
        keep(|| false, || 1);
        assert_eq!(current(), arrow, "an app in the background keeps nothing");
        keep(|| true, || 2);
        assert_eq!(current(), arrow, "nor a window behind the key one");
        INSIST.with(|kept| kept.set(0));
        keep(|| true, || 1);
        assert_eq!(current(), arrow, "nor does a scene that let the hand go");
        INSIST.with(|kept| kept.set(1));
        yield_cursor();
        keep(|| true, || 1);
        assert_eq!(current(), arrow, "and a yielded scene leaves the page its own");
    }

    /// An event raised from INSIDE a handler waits its turn.
    ///
    /// This aborted a running app, and the shape it aborted in is the app's
    /// own: a worker's `Wake` paints a window, the paint completes a sign-in,
    /// and the sign-in opens the window that replaces the one being painted.
    /// The handler is borrowed for as long as it runs and this is an
    /// `extern "C"` frame, so the borrow panic could not unwind — it took the
    /// process with it.
    ///
    /// Queued, and never dropped: dropping would trade the abort for a window
    /// that silently never draws.
    #[test]
    fn an_event_raised_inside_a_handler_waits_its_turn() {
        use std::cell::RefCell;
        use std::rc::Rc;

        fn name(event: &AppEvent) -> &'static str {
            match event {
                AppEvent::Redraw => "redraw",
                AppEvent::Wake => "wake",
                AppEvent::Blink => "blink",
                _ => "other",
            }
        }

        let seen: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
        let armed = Rc::new(std::cell::Cell::new(true));
        set_handler(Box::new({
            let (seen, armed) = (Rc::clone(&seen), Rc::clone(&armed));
            move |event| {
                seen.borrow_mut().push(name(&event));
                // the re-entrant raise, once — the sign-in's own move
                if matches!(event, AppEvent::Wake) && armed.replace(false) {
                    dispatch_all(AppEvent::Redraw);
                    // …and it has NOT run yet: the queue holds it until this
                    // handler returns, so the order stays the order
                    seen.borrow_mut().push("still inside");
                }
            }
        }));

        dispatch_all(AppEvent::Wake);
        assert_eq!(
            *seen.borrow(),
            vec!["wake", "still inside", "redraw"],
            "the raised event arrives AFTER the handler that raised it, and it arrives",
        );
    }

    /// The selector pain 34's fix stands on. `charactersIgnoringModifiers`
    /// only ignores command and option — it APPLIES shift, so a chord on
    /// shifted punctuation arrives as the shifted character and never
    /// matches its spec. `charactersByApplyingModifiers:` asks for the
    /// characters under a chosen set of modifiers, so ZERO gives the
    /// key's own base character IN THE USER'S LAYOUT — no table of US
    /// pairs, which would be wrong on the Brazilian keyboard this is
    /// written on.
    ///
    /// It arrived in macOS 10.15. This test is the proof that it is
    /// here, and the alarm if a build target ever predates it.
    #[test]
    fn the_lights_flip_from_the_top_into_the_container() {
        // the numbers of the pain: a bar of forty points wants its
        // lights at (16, 14) from the window's top-left corner
        let button = CGRect {
            origin: CGPoint { x: 7.0, y: 6.0 },
            size: CGSize { width: 14.0, height: 14.0 },
        };
        let placed = light_frame(40.0, button, (16.0, 14.0), 0.0, None);
        assert_eq!(placed.origin.x, 16.0, "sixteen from the leading edge");
        // AppKit counts up from the bottom: 40 - 14 - 14
        assert_eq!(placed.origin.y, 12.0, "and fourteen from the top, flipped");
        assert_eq!(
            (placed.size.width, placed.size.height),
            (button.size.width, button.size.height),
            "the button never changes size"
        );
    }

    #[test]
    fn the_group_keeps_the_systems_own_spacing() {
        let button = CGRect {
            origin: CGPoint { x: 7.0, y: 6.0 },
            size: CGSize { width: 14.0, height: 14.0 },
        };
        // the second and third buttons carry their distance from the
        // first: only the GROUP moves
        let first = light_frame(40.0, button, (16.0, 14.0), 0.0, None);
        let second = light_frame(40.0, button, (16.0, 14.0), 20.0, None);
        assert_eq!(second.origin.x - first.origin.x, 20.0);
        assert_eq!(second.origin.y, first.origin.y, "and they stay on one line");
    }

    #[test]
    fn a_smaller_light_takes_its_gap_with_it() {
        // the circle IS the button's box, so one number is the whole
        // look: the button shrinks and so does the distance to the one
        // before it — the group stays a group
        let button = CGRect {
            origin: CGPoint { x: 7.0, y: 6.0 },
            size: CGSize { width: 14.0, height: 14.0 },
        };
        let first = light_frame(40.0, button, (16.0, 14.0), 0.0, Some(7.0));
        let second = light_frame(40.0, button, (16.0, 14.0), 20.0, Some(7.0));
        assert_eq!(first.size.width, 7.0, "half the diameter");
        assert_eq!(first.size.height, 7.0);
        assert_eq!(second.origin.x - first.origin.x, 10.0, "and half the gap");
        // the top edge is still where the app asked: what changes is
        // the size, never the anchor
        assert_eq!(first.origin.y, 40.0 - 14.0 - 7.0);
    }

    #[test]
    fn appkit_still_hands_out_the_window_buttons() {
        // the one thing that could rot under us: the selector the
        // placement rides on
        unsafe {
            let responds = msg_bool_sel(
                class("NSWindow"),
                sel("instancesRespondToSelector:"),
                sel("standardWindowButton:"),
            );
            assert!(responds.get(), "NSWindow has no standardWindowButton:");
        }
    }

    #[test]
    fn the_pasteboard_answers_the_pictures_reader() {
        // the image reader's messages, asked of the real AppKit — reading
        // the pasteboard here would be reading the person's own clipboard
        unsafe {
            let responds = |class_name: &str, name: &str| {
                msg_bool_sel(class(class_name), sel("instancesRespondToSelector:"), sel(name))
            };
            assert!(responds("NSPasteboard", "dataForType:").get(), "NSPasteboard has no dataForType:");
            assert!(responds("NSData", "length").get(), "NSData has no length");
            assert!(responds("NSData", "bytes").get(), "NSData has no bytes");
        }
    }

    #[test]
    fn appkit_still_speaks_the_dialogs_selectors() {
        // every selector the dialog window rides on, pinned — the same
        // alarm the window buttons keep above
        unsafe {
            for name in [
                "setCollectionBehavior:",
                "setContentMinSize:",
                "frameRectForContentRect:",
                "contentRectForFrameRect:",
                "convertRectFromScreen:",
                "parentWindow",
                "isVisible",
            ] {
                let responds = msg_bool_sel(
                    class("NSWindow"),
                    sel("instancesRespondToSelector:"),
                    sel(name),
                );
                assert!(responds.get(), "NSWindow has no {name}");
            }
            // the parent's lights go dark through the button itself
            let responds = msg_bool_sel(
                class("NSButton"),
                sel("instancesRespondToSelector:"),
                sel("setEnabled:"),
            );
            assert!(responds.get(), "NSButton has no setEnabled:");
        }
    }

    #[test]
    fn appkit_can_report_a_key_without_its_modifiers() {
        unsafe {
            let responds = msg_bool_sel(
                class("NSEvent"),
                sel("instancesRespondToSelector:"),
                sel("charactersByApplyingModifiers:"),
            );
            assert!(responds.get(), "NSEvent has no charactersByApplyingModifiers:");
        }
    }
}

#[cfg(test)]
mod the_line_behind_a_handler {
    use super::{AppEvent, hold};
    use std::collections::VecDeque;

    /// A clock that ticks again behind a running handler folds into its
    /// twin; nothing else does, and nothing is reordered.
    #[test]
    fn a_clock_that_waits_folds_into_its_twin() {
        let mut line = VecDeque::new();
        for _ in 0..1000 {
            hold(&mut line, 7, AppEvent::Frame { dt: 1.0 / 120.0 });
            hold(&mut line, 7, AppEvent::Frame { dt: 1.0 / 120.0 });
        }
        assert_eq!(line.len(), 1, "two thousand beats wait as one");
        assert!(
            matches!(line[0], (7, AppEvent::Frame { dt }) if (dt - 1.0 / 30.0).abs() < 1e-9),
            "and carry a step a spring can take, not the whole wait"
        );
        hold(&mut line, 7, AppEvent::Wake);
        hold(&mut line, 7, AppEvent::Wake);
        hold(&mut line, 7, AppEvent::Blink);
        hold(&mut line, 7, AppEvent::Blink);
        assert_eq!(line.len(), 3, "a wake is a wake, a blink is a blink");

        // an event between two clocks keeps them apart: the order stands
        hold(&mut line, 7, AppEvent::MouseExited);
        hold(&mut line, 7, AppEvent::Blink);
        assert_eq!(line.len(), 5);
        // another window's clock is another clock
        hold(&mut line, 9, AppEvent::Blink);
        assert_eq!(line.len(), 6);
        // and an event that is not a clock never folds
        hold(&mut line, 9, AppEvent::MouseExited);
        hold(&mut line, 9, AppEvent::MouseExited);
        assert_eq!(line.len(), 8);
    }
}
