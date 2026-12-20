//! Boxes of a window drawn by Metal into surfaces of their own, for a window whose app hosts
//! layers and keeps its own drawing on the GPU ([`crate::layers::set_shell_strips`]): the same
//! shaders as the window's Metal, so the same pixels, with no window-sized drawable shown. The GPU is
//! let go of once nothing has been drawn for [`IDLE`], and made again at the next box.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use super::*;
use crate::layers::Surface;

/// How long the GPU stays after the last box it drew.
const IDLE: Duration = Duration::from_secs(3);

#[allow(non_upper_case_globals)]
unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(
        when: u64,
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

struct Strips {
    gpu: OffscreenGpu,
    last: Instant,
}

thread_local! {
    static STRIPS: RefCell<Option<Strips>> = const { RefCell::new(None) };
}

/// The box `area` (device pixels of a window `physical` pixels large: left, top, right,
/// bottom) of `display` as the window's Metal draws it, opaque over `canvas`, in a new surface.
/// The GPU draws the whole window, as the window's Metal does, so that glass samples its pyramid
/// at the same coordinates; only the box is kept.
#[allow(clippy::too_many_arguments, reason = "the presenter's boundary")]
pub(super) fn draw(
    display: &DisplayList,
    scale: usize,
    canvas: Color,
    text: &dyn TextEngine,
    images: &dyn ImageEngine,
    physical: (usize, usize),
    (left, top, right, bottom): (usize, usize, usize, usize),
) -> Option<Surface> {
    if right > physical.0 || bottom > physical.1 || left >= right || top >= bottom {
        return None;
    }
    let size = (right - left, bottom - top);
    let surface = Surface::bgra(size, crate::layers::piece_tag())?;
    let drawn = STRIPS.with(|strips| {
        let mut strips = strips.borrow_mut();
        if strips.as_ref().is_some_and(|held| (held.gpu.width, held.gpu.height) != physical)
            && let Some(Strips { gpu, .. }) = strips.take()
        {
            retire(gpu);
        }
        if strips.is_none() {
            let gpu = OffscreenGpu::new(physical.0, physical.1)?;
            *strips = Some(Strips { gpu, last: Instant::now() });
        }
        let strips = strips.as_mut()?;
        let gpu = &mut strips.gpu;
        gpu.present_inner(display, scale, canvas, text, images, true);
        let mut rows = vec![0u8; size.0 * size.1 * 4];
        unsafe {
            msg_void_ptr_u64_region_u64(
                gpu.target,
                gpu.stack.sels.get_bytes,
                rows.as_mut_ptr().cast(),
                (size.0 * 4) as u64,
                MTLRegion {
                    origin: MTLOrigin { x: left as u64, y: top as u64, z: 0 },
                    size: MTLSize { width: size.0 as u64, height: size.1 as u64, depth: 1 },
                },
                0,
            );
        }
        strips.last = Instant::now();
        Some(rows)
    });
    let rows = drawn?;
    later();
    let written = surface.write_with(|bytes, stride| {
        for (y, row) in rows.chunks_exact(size.0 * 4).enumerate() {
            let out = bytes[y * stride..y * stride + size.0 * 4].as_chunks_mut::<4>().0;
            for (bgra, [r, g, b, a]) in out.iter_mut().zip(row.as_chunks::<4>().0) {
                *bgra = [*b, *g, *r, *a];
            }
        }
    });
    written.then_some(surface)
}

/// Whether the GPU is held now.
#[cfg(test)]
pub(super) fn held() -> bool {
    STRIPS.with(|strips| strips.borrow().is_some())
}

/// Lets go of the GPU if it has drawn nothing for `idle`.
pub(super) fn release_if_idle(idle: Duration) {
    let gone = STRIPS.with(|strips| {
        let mut strips = strips.borrow_mut();
        if strips.as_ref().is_some_and(|held| held.last.elapsed() >= idle) { strips.take() } else { None }
    });
    if let Some(Strips { gpu, .. }) = gone {
        retire(gpu);
    }
}

/// Looks again a moment after the GPU could have gone idle.
fn later() {
    extern "C" fn look(_: *mut c_void) {
        release_if_idle(IDLE);
    }
    let after = i64::try_from(IDLE.as_nanos()).unwrap_or(i64::MAX).saturating_add(100_000_000);
    unsafe {
        dispatch_after_f(dispatch_time(0, after), &raw const _dispatch_main_q, null_mut(), look);
    }
}

unsafe fn release_glass(glass: &GlassTextures, sels: &Sels) {
    for texture in [glass.ping, glass.pong, glass.scene] {
        if !texture.is_null() {
            unsafe { msg_void(texture, sels.release) };
        }
    }
}

/// Lets go of everything `gpu` holds: its frames, textures, pipelines, queue and device.
fn retire(mut gpu: OffscreenGpu) {
    gpu.drain();
    let stack = &gpu.stack;
    unsafe {
        if let Some(glass) = gpu.glass.take() {
            release_glass(&glass, &stack.sels);
        }
        if !gpu.target.is_null() {
            msg_void(gpu.target, stack.sels.release);
        }
    }
    let OffscreenGpu { stack, slots, ground, atlas, batches, .. } = gpu;
    drop((slots, ground, atlas, batches));
    unsafe {
        for object in [
            stack.rect_pipeline,
            stack.knockout_pipeline,
            stack.sprite_pipeline,
            stack.live_pipeline,
            stack.premultiplied_pipeline,
            stack.turned_pipeline,
            stack.glass_pipeline,
            stack.blur_pipeline,
            stack.blit_pipeline,
            stack.yuv_pipeline,
            stack.queue,
            stack.device,
        ] {
            if !object.is_null() {
                msg_void(object, stack.sels.release);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bunny_ui::image_engine::RawImages;
    use bunny_ui::layout::{Corners, DrawCommand, Glass, Point, Rect, Size};
    use bunny_ui::text_engine::PixelFont;

    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect { origin: Point { x, y }, size: Size { width, height } }
    }

    fn fill(at: Rect, color: Color) -> DrawCommand {
        DrawCommand::FillRect { rect: at, color, corner_radius: Corners::ZERO }
    }

    /// A shell: a toolbar of stripes under two glass panes, one at its bottom edge, over what
    /// lies under the page.
    fn shell() -> DisplayList {
        let mut list = vec![fill(rect(0.0, 0.0, 300.0, 200.0), Color { r: 240, g: 240, b: 236, a: 255 })];
        for at in 0..30 {
            let x = f64::from(at) * 10.0;
            let shade = u8::try_from(at * 8).unwrap();
            list.push(fill(rect(x, 0.0, 5.0, 60.0), Color { r: shade, g: 90, b: 255 - shade, a: 255 }));
        }
        list.push(fill(rect(0.0, 44.0, 300.0, 3.0), Color { r: 20, g: 20, b: 20, a: 255 }));
        for pane in [rect(20.0, 8.0, 120.0, 28.0), rect(160.0, 30.0, 120.0, 22.0)] {
            list.push(DrawCommand::Backdrop {
                rect: pane,
                glass: Glass::regular().resolve(pane),
                corner_radius: Corners::all(10.0),
            });
        }
        list.into()
    }

    #[test]
    fn a_strip_draws_the_pixels_the_whole_window_draws() {
        let (width, height, scale) = (600, 400, 2);
        let canvas = Color { r: 255, g: 255, b: 255, a: 255 };
        let (text, images) = (PixelFont, RawImages::default());
        let list = shell();
        let Some(mut whole) = OffscreenGpu::new(width, height) else {
            return;
        };
        whole.present_wait(&list, scale, canvas, &text, &images);
        let window = whole.read_rgba();
        // the toolbar, 120 device px tall, drawn with room under it for the glass to read
        for (area, shown) in [((0, 0, 600, 120), 120), ((0, 40, 600, 140), 100)] {
            let surface = draw(&list, scale, canvas, &text, &images, (width, height), area).expect("a strip");
            let mut differ = 0;
            assert!(surface.read_with(|bytes, stride| {
                for y in 0..shown {
                    let strip = bytes[y * stride..y * stride + width * 4].as_chunks::<4>().0;
                    let at = (y + area.1) * width * 4;
                    let row = window[at..at + width * 4].as_chunks::<4>().0;
                    // the window reads back RGBA, the surface holds BGRA
                    differ += strip.iter().zip(row).filter(|([b, g, r, a], rgba)| [*r, *g, *b, *a] != **rgba).count();
                }
            }));
            assert_eq!(differ, 0, "strip {area:?}");
        }
        assert!(held());
        release_if_idle(Duration::ZERO);
        assert!(!held());
        assert!(draw(&list, scale, canvas, &text, &images, (width, height), (0, 0, 600, 192)).is_some(), "made again");
        release_if_idle(Duration::ZERO);
    }
}
