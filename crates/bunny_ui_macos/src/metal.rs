//! The Mac's layer presenter: native opaque bands until a scene needs
//! Metal, and the existing GPU backend after that one-way promotion.
//! This module owns where each window's presenter lives and how its
//! native root layer reaches an `NSView`.
//!
//! The presenter itself — the stack, the shaders, the atlas, the frame
//! — is the shared Apple half ([`bunny_ui_apple::metal`]). This module
//! is the part only AppKit knows: a view has no ivars, so the presenter
//! sits in a thread-local next to the run loop, keyed by the view; the
//! layer is grafted with `setLayer:` BEFORE `setWantsLayer:`, so the
//! view becomes layer-HOSTING and `drawRect:` never runs; and the
//! window's delegate is the one who says a live resize started.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use bunny_ui::image_engine::ImageEngine;
use bunny_ui::layout::{Color, DisplayList, Size};
use bunny_ui::text_engine::TextEngine;
pub use bunny_ui_apple::metal::OffscreenGpu;
use bunny_ui_apple::metal::WindowPresenter as MetalPresenter;

use crate::ffi::{Id, Sel, class, sel};

#[allow(clashing_extern_declarations)]
#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    #[link_name = "objc_msgSend"]
    fn msg_id(obj: Id, sel: Sel) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void(obj: Id, sel: Sel);
    #[link_name = "objc_msgSend"]
    fn msg_void_id(obj: Id, sel: Sel, a: Id);
}

/// Rendering and pacing belong to the same view. A second top-level window
/// must never replace the first window's layer or consume its back-pressure.
struct Presenter {
    renderer: MetalPresenter,
    congested: bool,
    changed: bool,
    /// When it last painted, until it settles.
    painted: Option<Instant>,
}

thread_local! {
    /// Every top-level and pooled dialog view owns one presenter.
    static VIEW_PRESENTERS: RefCell<HashMap<usize, Presenter>> =
        RefCell::new(HashMap::new());
    // Independent from the renderer's mutable borrow: synchronous AppKit
    // occlusion notifications must invalidate a ticket even during encoding.
    static FEED_OBSERVERS: RefCell<HashMap<usize, bunny_ui::presentation::backend::PresentationSender>> =
        RefCell::new(HashMap::new());
}

/// A present that waited this long for a drawable, in milliseconds, found
/// the line of frames in front of the display full. A drawable that is
/// free is handed over in well under a tenth of this; one that is not is
/// freed by the display's own refresh, milliseconds away.
const CONGESTED_MS: f64 = 1.5;

/// Grafts the native root layer onto the view — called by `create_window`
/// BEFORE `setWantsLayer:`, so the view becomes layer-HOSTING and
/// `drawRect:` never runs. Returns false (and touches nothing) when the
/// layer path is explicitly refused or cannot come up; the caller
/// proceeds with the CPU path. Metal itself initializes on demand.
///
/// `translucent` is a window the system composites by its own alpha: the
/// root layer is then not opaque and no opaque native road is taken.
pub(crate) fn try_install(
    view: Id,
    scale: f64,
    width: f64,
    height: f64,
    translucent: bool,
) -> bool {
    match graft(view, scale, width, height, translucent) {
        Some(renderer) => {
            VIEW_PRESENTERS.with(|slot| {
                slot.borrow_mut().insert(
                    view as usize,
                    Presenter {
                        renderer,
                        congested: false,
                        changed: false,
                        painted: None,
                    },
                );
            });
            true
        }
        None => false,
    }
}

/// A closed top-level view releases only its own presenter. Pooled dialog
/// views remain registered while reusable, just as their native windows do.
pub fn forget_view(view: Id) {
    FEED_OBSERVERS.with(|observers| {
        if let Some(sender) = observers.borrow_mut().remove(&(view as usize)) {
            sender.suspend();
        }
    });
    VIEW_PRESENTERS.with(|slot| {
        slot.borrow_mut().remove(&(view as usize));
    });
}

/// Builds a presenter over a fresh CALayer on `view`, or answers
/// `None` when the GPU road is refused or cannot come up. Touches the
/// view only on `Some`: the layer is configured first, grafted second,
/// and primed (the anti-flash clear) once it hangs from the view.
fn graft(
    view: Id,
    scale: f64,
    width: f64,
    height: f64,
    translucent: bool,
) -> Option<MetalPresenter> {
    // the CPU painter on request, to see or to time it beside the GPU
    if std::env::var_os("BUNNY_CPU_PAINT").is_some_and(|value| value == "1") {
        return None;
    }
    unsafe {
        let layer = msg_id(msg_id(class("CALayer"), sel("alloc")), sel("init"));
        if layer.is_null() {
            return None;
        }
        let Some(mut presenter) = MetalPresenter::attach_with(layer, scale, translucent) else {
            msg_void(layer, sel("release"));
            return None;
        };
        msg_void_id(view, sel("setLayer:"), layer);
        presenter.prime(width, height, scale.round().max(1.0) as usize);
        Some(presenter)
    }
}

/// Attach a weak observer to this view only. The owning Slot keeps the close guard.
pub fn observe_feed(view: Id, sender: bunny_ui::presentation::backend::PresentationSender) {
    VIEW_PRESENTERS.with(|slot| {
        if let Some(presenter) = slot.borrow_mut().get_mut(&(view as usize)) {
            FEED_OBSERVERS.with(|observers| {
                observers.borrow_mut().insert(view as usize, sender.clone());
            });
            presenter.renderer.observe_feed(sender);
            refresh_observation_visibility(view, &mut presenter.renderer);
        } else {
            sender.unavailable(bunny_ui::presentation::Unavailable::Cpu);
        }
    });
}

#[allow(clashing_extern_declarations)]
#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    #[link_name = "objc_msgSend"]
    fn observation_bool(object: Id, selector: Sel) -> i8;
    #[link_name = "objc_msgSend"]
    fn observation_u64(object: Id, selector: Sel) -> u64;
}

fn refresh_observation_visibility(view: Id, renderer: &mut MetalPresenter) {
    if !renderer.observing_feed() {
        return;
    }
    renderer.observation_visibility(in_view(view));
}

pub fn observation_visibility_changed(view: Id) {
    let sender = FEED_OBSERVERS.with(|observers| observers.borrow().get(&(view as usize)).cloned());
    if let Some(sender) = sender
        && sender.feed().is_some()
    {
        if !in_view(view) {
            sender.suspend();
        }
    }
}

/// Diagnostics: this view's atlas counts and the total live presenter count.
/// `None` when this particular view uses the CPU road.
pub fn retained_counts(view: Id) -> Option<(bunny_ui_apple::metal::AtlasCounts, usize)> {
    VIEW_PRESENTERS.with(|slot| {
        let presenters = slot.borrow();
        presenters
            .get(&(view as usize))
            .map(|presenter| (presenter.renderer.atlas_counts(), presenters.len()))
    })
}

/// Every window's presenter rests — its frames in flight let go, its atlas
/// and its drawables off screen offered back to the system — when the
/// shell's frame driver parks (see [`MetalPresenter::rest`]).
pub(crate) fn rest() {
    if !each_presenter(MetalPresenter::rest) {
        offer_later(0);
    }
    long_rest_later();
}

/// Counts to the long rest of the windows that rest now.
fn long_rest_later() {
    let rests = RESTS.with(|rests| {
        rests.set(rests.get().wrapping_add(1));
        rests.get()
    });
    unsafe {
        dispatch_after_f(
            dispatch_time(0, LONG_REST_NS),
            &raw const _dispatch_main_q,
            rests as *mut std::ffi::c_void,
            rest_long,
        );
    }
}

/// How long a window paints nothing before it settles.
const SETTLES_AFTER: Duration = Duration::from_secs(1);

thread_local! {
    /// Whether the look at which windows settled is already on its way.
    static SETTLING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Looks a second from now which windows settled: one look at a time,
/// however many frames ask for it.
fn settle_later() {
    if SETTLING.with(|settling| settling.replace(true)) {
        return;
    }
    let after = i64::try_from(SETTLES_AFTER.as_nanos()).unwrap_or(i64::MAX);
    unsafe {
        dispatch_after_f(dispatch_time(0, after), &raw const _dispatch_main_q, std::ptr::null_mut(), settle);
    }
}

/// Has every window that painted nothing for a second let go of what only
/// its next frame would write again. A frame painted for an event while the
/// driver is parked is followed by no park, and would keep its drawables
/// and its buffers for as long as the window stays still.
extern "C" fn settle(_: *mut std::ffi::c_void) {
    SETTLING.with(|settling| settling.set(false));
    let (mut settled, mut landed, mut waits) = (false, true, false);
    VIEW_PRESENTERS.with(|slot| {
        let Ok(mut presenters) = slot.try_borrow_mut() else {
            waits = true;
            return;
        };
        for presenter in presenters.values_mut() {
            let Some(painted) = presenter.painted else { continue };
            if painted.elapsed() < SETTLES_AFTER {
                waits = true;
                continue;
            }
            presenter.painted = None;
            settled = true;
            landed &= presenter.renderer.settle();
        }
    });
    if !landed {
        offer_later(0);
    }
    if settled {
        long_rest_later();
    }
    if waits {
        settle_later();
    }
}

thread_local! {
    /// How many times the shell parked.
    static RESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How long the windows rest before they keep what they show alone.
const LONG_REST_NS: i64 = 10_000_000_000;

extern "C" fn rest_long(rests: *mut std::ffi::c_void) {
    // parked again since: that rest has a wait of its own
    if RESTS.with(std::cell::Cell::get) == rests as usize {
        each_presenter(|presenter| {
            presenter.rest_long();
            true
        });
    }
}

/// The presenter of `view` rests, unless it does: what a window the display
/// stopped beating for asks — covered, minimised, behind a locked screen —
/// since its driver never parks while it waits for that beat. Whether it
/// did not rest yet.
pub(crate) fn rest_unseen(view: Id) -> bool {
    let landed = VIEW_PRESENTERS.with(|slot| {
        let mut presenters = slot.try_borrow_mut().ok()?;
        let presenter = presenters.get_mut(&(view as usize))?;
        (!presenter.renderer.is_resting()).then(|| presenter.renderer.rest_unseen())
    });
    if landed == Some(false) {
        offer_later(0);
    }
    landed.is_some()
}

/// Runs `f` on every window's presenter; true when every one answered true.
fn each_presenter(f: impl Fn(&mut MetalPresenter) -> bool) -> bool {
    let mut all = true;
    VIEW_PRESENTERS.with(|slot| {
        if let Ok(mut presenters) = slot.try_borrow_mut() {
            for presenter in presenters.values_mut() {
                all &= f(&mut presenter.renderer);
            }
        }
    });
    all
}

#[allow(non_upper_case_globals)]
unsafe extern "C" {
    static _dispatch_main_q: std::ffi::c_void;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(
        when: u64,
        queue: *const std::ffi::c_void,
        context: *mut std::ffi::c_void,
        work: extern "C" fn(*mut std::ffi::c_void),
    );
}

/// How long after a park the drawables are offered again when the last
/// present had not landed: past the time a present takes to land.
const OFFER_AGAIN_NS: i64 = 120_000_000;

/// Asks the presenters to offer their drawables a moment from now, on the
/// main queue — the window never waits for its last present to land.
fn offer_later(attempt: usize) {
    unsafe {
        dispatch_after_f(
            dispatch_time(0, OFFER_AGAIN_NS),
            &raw const _dispatch_main_q,
            attempt as *mut std::ffi::c_void,
            offer_again,
        );
    }
}

extern "C" fn offer_again(context: *mut std::ffi::c_void) {
    let attempt = context as usize;
    // a presenter that painted since it rested has nothing to offer
    if each_presenter(MetalPresenter::offer_drawables) {
        return;
    }
    if attempt < 4 {
        offer_later(attempt + 1);
    } else {
        rest_out_of_view();
    }
}

/// Rests as unseen the windows that rested and that the system shows
/// nothing of: the display says no frame of theirs landed.
fn rest_out_of_view() {
    VIEW_PRESENTERS.with(|slot| {
        let Ok(mut presenters) = slot.try_borrow_mut() else { return };
        for (view, presenter) in presenters.iter_mut() {
            if presenter.renderer.is_resting() && !in_view(*view as Id) {
                presenter.renderer.rest_unseen();
            }
        }
    });
}

/// Whether the system shows any of the window of `view`.
fn in_view(view: Id) -> bool {
    unsafe {
        let window = msg_id(view, sel("window"));
        !window.is_null()
            && observation_bool(window, sel("isVisible")) != 0
            && observation_u64(window, sel("occlusionState")) & 2 != 0
    }
}

/// True when this window presents by GPU — the shell branches ONCE per
/// frame on this, never mid-flight.
pub fn active(view: Id) -> bool {
    VIEW_PRESENTERS.with(|slot| slot.borrow().contains_key(&(view as usize)))
}

/// Whether any view owns a presenter, for the application-wide rest timer.
pub fn any_active() -> bool {
    VIEW_PRESENTERS.with(|slot| !slot.borrow().is_empty())
}

/// Presents one frame on a grafted top-level or dialog view. False when it was
/// never grafted, and the caller takes the CPU road for it. `live` is
/// the addressed window's own word on its resize.
#[allow(
    clippy::too_many_arguments,
    reason = "one native frame carries its view, geometry, engines and resize state"
)]
pub(crate) fn present_view(
    view: Id,
    display: &DisplayList,
    size: Size,
    scale: usize,
    canvas: Color,
    text: &dyn TextEngine,
    images: &dyn ImageEngine,
    live: bool,
) -> bool {
    VIEW_PRESENTERS.with(|slot| {
        let mut presenters = slot.borrow_mut();
        let Some(presenter) = presenters.get_mut(&(view as usize)) else {
            return false;
        };
        refresh_observation_visibility(view, &mut presenter.renderer);
        presenter
            .renderer
            .present(display, size, scale, canvas, text, images, live);
        if presenter.renderer.changed() {
            presenter.changed = true;
            presenter.painted = Some(Instant::now());
            settle_later();
        }
        let waited = presenter.renderer.drawable_wait_ms();
        if !live && waited > CONGESTED_MS {
            presenter.congested = true;
            bunny_ui_apple::trace::mark("X", format_args!("what=line-full wait={waited:.1}"));
        }
        true
    })
}

/// Arms the addressed view's transaction before its first resize frame.
/// A CPU view is a no-op; a dialog or another top-level view stays untouched.
pub(crate) fn arm_transaction_view(view: Id, live: bool) {
    VIEW_PRESENTERS.with(|slot| {
        if let Some(presenter) = slot.borrow_mut().get_mut(&(view as usize)) {
            presenter.renderer.set_transactional(live);
        }
    });
}

/// The GPU time of this view's last frame known to have completed.
pub fn gpu_time(view: Id) -> std::time::Duration {
    VIEW_PRESENTERS.with(|slot| {
        slot.borrow().get(&(view as usize)).map_or(std::time::Duration::ZERO, |presenter| {
            std::time::Duration::from_secs_f64(presenter.renderer.gpu_ms().max(0.0) / 1000.0)
        })
    })
}

/// Did a present change what this view shows since its pacer last asked?
pub fn take_changed(view: Id) -> bool {
    VIEW_PRESENTERS.with(|slot| {
        slot.borrow_mut()
            .get_mut(&(view as usize))
            .is_some_and(|presenter| std::mem::take(&mut presenter.changed))
    })
}

/// Did this view wait for a drawable since its pacer last asked? A sibling's
/// traffic must not consume or introduce back-pressure for this window.
pub fn take_congested(view: Id) -> bool {
    VIEW_PRESENTERS.with(|slot| {
        slot.borrow_mut()
            .get_mut(&(view as usize))
            .is_some_and(|presenter| std::mem::take(&mut presenter.congested))
    })
}
