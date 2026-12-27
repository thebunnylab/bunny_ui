//! Boxes of a window drawn by Metal into surfaces of their own, for a window whose app hosts
//! layers and keeps its own drawing on the GPU ([`crate::layers::set_shell_strips`]): the same
//! shaders as the window's Metal, so the same pixels, with no window-sized drawable shown. The GPU is
//! let go of once nothing has been drawn for [`IDLE`], and made again at the next box.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::*;
use crate::layers::Surface;

/// How long the GPU stays after the last box it drew.
const IDLE: Duration = Duration::from_secs(1);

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

/// How many surfaces are kept for the next boxes: the one shown, the one the compositor still
/// reads, and one to write.
const KEPT: usize = 3;

#[allow(clashing_extern_declarations)]
#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    #[link_name = "objc_msgSend"]
    fn msg_id_id_id_u64(obj: Id, sel: super::Sel, a: Id, b: Id, c: u64) -> Id;
}

/// A texture of `device` over the pixels of `surface`, retained once: a render target the
/// shaders can read too.
unsafe fn texture_over(device: Id, surface: &Surface) -> Option<Id> {
    unsafe { texture_for(device, surface, TEXTURE_USAGE_RENDER_TARGET | TEXTURE_USAGE_SHADER_READ) }
}

/// [`texture_over`], for `usage`.
pub(super) unsafe fn texture_for(device: Id, surface: &Surface, usage: u64) -> Option<Id> {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let descriptor = msg_id_u64_u64_u64_bool(
            class("MTLTextureDescriptor"),
            sel("texture2DDescriptorWithPixelFormat:width:height:mipmapped:"),
            PIXEL_FORMAT_BGRA8,
            surface.size().0 as u64,
            surface.size().1 as u64,
            0,
        );
        msg_void_u64(descriptor, sel("setUsage:"), usage);
        msg_void_u64(descriptor, sel("setStorageMode:"), STORAGE_MODE_SHARED);
        let texture = msg_id_id_id_u64(
            device,
            sel("newTextureWithDescriptor:iosurface:plane:"),
            descriptor,
            surface.raw,
            0,
        );
        objc_autoreleasePoolPop(pool);
        (!texture.is_null()).then_some(texture)
    }
}

/// The pixels of `surface` as a picture the GPU reads where they lie, all of them opaque.
pub(crate) fn picture_of(surface: &Arc<Surface>) -> Option<ImageSource> {
    unsafe {
        let device = MTLCreateSystemDefaultDevice();
        if device.is_null() {
            return None;
        }
        let texture = texture_over(device, surface);
        msg_void(device, sel("release"));
        let texture = texture?;
        let kept: Arc<dyn std::any::Any + Send + Sync> = Arc::clone(surface) as _;
        let frame = crate::surface::MetalFrame::from_texture(texture, kept).ok();
        msg_void(texture, sel("release"));
        frame.map(|frame| frame.image())
    }
}

struct Strips {
    gpu: OffscreenGpu,
    /// What draws the text and images of a box an app asks for, whose own engines are the
    /// window's.
    engines: Option<(crate::text::CoreTextEngine, crate::image::CoreGraphicsImageEngine)>,
    last: Instant,
    kept: Vec<Arc<Surface>>,
}

impl Strips {
    /// A surface of `size` that nothing holds or shows any more, or a new one.
    fn surface(&mut self, size: (usize, usize)) -> Option<Arc<Surface>> {
        let free = |surface: &Arc<Surface>| Arc::strong_count(surface) == 1 && !surface.in_use();
        if let Some(kept) = self.kept.iter().find(|kept| kept.size() == size && free(kept)) {
            return Some(Arc::clone(kept));
        }
        let surface = Arc::new(Surface::bgra(size, crate::layers::piece_tag())?);
        if self.kept.len() == KEPT {
            self.kept.remove(0);
        }
        self.kept.push(Arc::clone(&surface));
        Some(surface)
    }
}

thread_local! {
    static STRIPS: RefCell<Option<Strips>> = const { RefCell::new(None) };
}

/// The box `area` (device pixels of a window `physical` pixels large: left, top, right,
/// bottom) of `display` as the window's Metal draws it, opaque over `canvas`, in a new surface.
/// The GPU draws the whole window, as the window's Metal does, so that glass samples its pyramid
/// at the same coordinates; only the box is kept. The surface is never one a layer still shows.
#[allow(clippy::too_many_arguments, reason = "the presenter's boundary")]
pub(super) fn draw(
    display: &DisplayList,
    scale: usize,
    canvas: Color,
    text: &dyn TextEngine,
    images: &dyn ImageEngine,
    physical: (usize, usize),
    (left, top, right, bottom): (usize, usize, usize, usize),
) -> Option<Arc<Surface>> {
    if right > physical.0 || bottom > physical.1 || left >= right || top >= bottom {
        return None;
    }
    let size = (right - left, bottom - top);
    // the window's own glass reads a pyramid of the whole window
    let glass = display.iter().any(|command| matches!(command, bunny_ui::layout::DrawCommand::Backdrop { .. }));
    with_strips(|strips| {
        let surface = strips.surface(size)?;
        if !glass {
            let area = (left, top, right, bottom);
            return strips.lay(display, scale, canvas, (text, images), physical, area, &surface).then_some(surface);
        }
        if !strips.gpu.fit(physical, true) {
            return None;
        }
        strips.gpu.present_inner(display, scale, canvas, text, images, true);
        let gpu = &strips.gpu;
        let written = surface.write_with(|bytes, stride| unsafe {
            msg_void_ptr_u64_region_u64(
                gpu.target,
                gpu.stack.sels.get_bytes,
                bytes.as_mut_ptr().cast(),
                stride as u64,
                MTLRegion {
                    origin: MTLOrigin { x: left as u64, y: top as u64, z: 0 },
                    size: MTLSize { width: size.0 as u64, height: size.1 as u64, depth: 1 },
                },
                0,
            );
        });
        written.then_some(surface)
    })
}

impl Strips {
    /// Draws `area` of `display`, which holds no glass of the window's own, straight into
    /// `surface`, and waits for it.
    #[allow(clippy::too_many_arguments, reason = "the presenter's boundary")]
    fn lay(
        &mut self,
        display: &DisplayList,
        scale: usize,
        canvas: Color,
        (text, images): (&dyn TextEngine, &dyn ImageEngine),
        physical: (usize, usize),
        area: (usize, usize, usize, usize),
        surface: &Surface,
    ) -> bool {
        if !self.gpu.fit(physical, false) {
            return false;
        }
        #[cfg(feature = "web-renderer")]
        let resolved = self.gpu.resolve_web(display, scale, canvas, text, images);
        #[cfg(feature = "web-renderer")]
        let display = resolved.as_ref().unwrap_or(display);
        let Some(texture) = (unsafe { texture_over(self.gpu.stack.device, surface) }) else {
            return false;
        };
        let drawn = self.gpu.patch_onto(display, scale, canvas, text, images, area, texture);
        unsafe { msg_void(texture, sel("release")) };
        drawn
    }
}

/// Runs `with` on the GPU, made if none is held, which stays [`IDLE`] more.
fn with_strips<T>(with: impl FnOnce(&mut Strips) -> Option<T>) -> Option<T> {
    let drawn = STRIPS.with(|strips| {
        let mut strips = strips.borrow_mut();
        if strips.is_none() {
            let gpu = OffscreenGpu::with_format(1, 1, PIXEL_FORMAT_BGRA8)?;
            MADE.fetch_add(1, Ordering::Relaxed);
            *strips = Some(Strips { gpu, engines: None, last: Instant::now(), kept: Vec::new() });
        }
        let strips = strips.as_mut()?;
        let drawn = with(strips);
        strips.last = Instant::now();
        let allocated = unsafe { msg_u64(strips.gpu.stack.device, sel("currentAllocatedSize")) };
        DEVICE_BYTES.store(allocated, Ordering::Relaxed);
        drawn
    });
    later();
    drawn
}

/// The box `area` of `display`, a list of a host `physical` pixels large, drawn as the window's
/// Metal draws it, opaque over `canvas`, into `surface`; false when it cannot be.
pub(crate) fn draw_box(
    display: &DisplayList,
    scale: usize,
    canvas: Color,
    physical: (usize, usize),
    area: (usize, usize, usize, usize),
    surface: &Surface,
) -> bool {
    let (left, top, right, bottom) = area;
    if right > physical.0 || bottom > physical.1 || left >= right || top >= bottom {
        return false;
    }
    if surface.size() != (right - left, bottom - top) {
        return false;
    }
    with_strips(|strips| {
        let engines = strips.engines.take().unwrap_or_else(|| {
            (crate::text::CoreTextEngine::new(), crate::image::CoreGraphicsImageEngine::new())
        });
        let drawn = strips.lay(display, scale, canvas, (&engines.0, &engines.1), physical, area, surface);
        strips.engines = Some(engines);
        drawn.then_some(())
    })
    .is_some()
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
    static WAITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn look(_: *mut c_void) {
        WAITING.store(false, Ordering::Relaxed);
        release_if_idle(IDLE);
        if STRIPS.with(|strips| strips.borrow().is_some()) {
            later();
        }
    }
    if WAITING.swap(true, Ordering::Relaxed) {
        return;
    }
    let after = i64::try_from(IDLE.as_nanos()).unwrap_or(i64::MAX).saturating_add(100_000_000);
    unsafe {
        dispatch_after_f(dispatch_time(0, after), &raw const _dispatch_main_q, null_mut(), look);
    }
}

/// Lets go of everything `gpu` holds once its frames landed: its target, textures, pipelines,
/// queue and device.
fn retire(gpu: OffscreenGpu) {
    drop(gpu);
    RELEASED.fetch_add(1, Ordering::Relaxed);
}

static MADE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);
static DEVICE_BYTES: AtomicU64 = AtomicU64::new(0);

/// Whether the GPU is held, the bytes its device reported at its last drawing, and how many
/// times one was made and let go of.
pub(super) fn census() -> (bool, u64, u64, u64) {
    let held = MADE.load(Ordering::Relaxed) > RELEASED.load(Ordering::Relaxed);
    (held, DEVICE_BYTES.load(Ordering::Relaxed), MADE.load(Ordering::Relaxed), RELEASED.load(Ordering::Relaxed))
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
        // a surface still held is never written again, one let go of is
        let shaded = |shade| {
            let list = vec![fill(rect(0.0, 0.0, 300.0, 200.0), Color { r: shade, g: shade, b: shade, a: 255 })];
            draw(&list.into(), scale, canvas, &text, &images, (width, height), (0, 0, 600, 90)).expect("a strip")
        };
        let first = |surface: &Surface| {
            let mut pixel = [0; 4];
            assert!(surface.read_with(|bytes, _| pixel.copy_from_slice(&bytes[..4])));
            pixel
        };
        let (one, two, three, four) = (shaded(1), shaded(2), shaded(3), shaded(4));
        assert_eq!([&one, &two, &three, &four].map(|held| first(held)[0]), [1, 2, 3, 4]);
        let freed = Arc::as_ptr(&three);
        drop(three);
        let five = shaded(5);
        assert_eq!(Arc::as_ptr(&five), freed);
        assert_eq!([&one, &two, &four, &five].map(|held| first(held)[0]), [1, 2, 4, 5]);
        release_if_idle(Duration::ZERO);
        assert!(!held());
        assert!(draw(&list, scale, canvas, &text, &images, (width, height), (0, 0, 600, 192)).is_some(), "made again");
        release_if_idle(Duration::ZERO);
    }

    #[test]
    fn a_box_over_a_surface_read_where_it_lies_draws_the_pixels_the_whole_window_draws() {
        let (width, height, scale) = (120, 80, 2);
        let canvas = Color { r: 250, g: 251, b: 252, a: 255 };
        let (text, images) = (PixelFont, RawImages::default());
        let Some(mut whole) = OffscreenGpu::new(width, height) else {
            return;
        };
        let pixel = |x: usize, y: usize| [(x * 5) as u8, (y * 7) as u8, (x * y) as u8, 255];
        let tile = Arc::new(Surface::bgra((40, 30), crate::layers::Tag::None).expect("a surface"));
        assert!(tile.write_with(|bytes, stride| {
            for (y, row) in bytes.chunks_mut(stride).enumerate() {
                for (x, out) in row[..160].as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let [r, g, b, a] = pixel(x, y);
                    *out = [b, g, r, a];
                }
            }
        }));
        let copied: Vec<u8> = (0..30 * 40).flat_map(|at| pixel(at % 40, at / 40)).collect();
        let list = |source: ImageSource| -> DisplayList {
            let placement = bunny_ui::layout::ImagePlacement::Pixel;
            vec![
                fill(rect(0.0, 0.0, 60.0, 40.0), Color { r: 9, g: 80, b: 200, a: 255 }),
                DrawCommand::Image { rect: rect(5.0, 4.0, 20.0, 15.0), source, placement },
                fill(rect(10.3, 6.6, 9.0, 5.0), Color { r: 200, g: 10, b: 30, a: 120 }),
            ]
            .into()
        };
        let straight = ImageSource::rgba(7, (40, 30), std::rc::Rc::<[u8]>::from(copied));
        whole.present_wait(&list(straight), scale, canvas, &text, &images);
        let window = whole.read_rgba();
        let (left, top, right, bottom) = (6, 5, 71, 60);
        let out = Surface::bgra((right - left, bottom - top), crate::layers::Tag::None).expect("a surface");
        let picture = tile.picture().expect("a picture");
        assert!(draw_box(&list(picture), scale, canvas, (width, height), (left, top, right, bottom), &out));
        assert!(out.read_with(|bytes, stride| {
            for y in top..bottom {
                let row = &bytes[(y - top) * stride..][..(right - left) * 4];
                for (x, [b, g, r, a]) in row.as_chunks::<4>().0.iter().enumerate() {
                    let at = (y * width + left + x) * 4;
                    assert_eq!([*r, *g, *b, *a], window[at..at + 4], "{} {y}", left + x);
                }
            }
        }));
        assert!(!draw_box(&list(ImageSource::rgba(8, (1, 1), std::rc::Rc::<[u8]>::from([0; 4]))), scale, canvas, (width, height), (0, 0, 9, 9), &out), "another size");
    }
}
