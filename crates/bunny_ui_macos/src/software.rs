//! The CPU painter's road to the glass: the view hosts a layer whose
//! contents are IOSurfaces, which Core Animation composites as they are.
//! `drawRect:` drew the whole backing through CoreGraphics instead, which
//! for a window-sized change cost more than painting it.

use std::cell::RefCell;
use std::collections::HashMap;

use super::*;

type Area = (i64, i64, i64, i64);

/// How many surfaces a view cycles through at most: one on the glass, one
/// the window server may still hold, one to write, one to spare.
const RING: usize = 4;
/// Past this many areas a surface owes, it is written whole.
const OWED: usize = 16;

struct Sheet {
    surface: Id,
    /// What changed since it was last written, in device pixels.
    owed: Vec<Area>,
}

impl Sheet {
    fn new((width, height): (usize, usize)) -> Option<Self> {
        let surface = unsafe { make_surface(width, height) };
        let whole = vec![(0, 0, width as i64, height as i64)];
        (!surface.is_null()).then_some(Self { surface, owed: whole })
    }
}

impl Drop for Sheet {
    fn drop(&mut self) {
        unsafe { msg_void(self.surface, sel("release")) };
    }
}

/// The surfaces one view shows, by turns.
#[derive(Default)]
struct Ring {
    size: (usize, usize),
    sheets: Vec<Sheet>,
    shown: Option<usize>,
}

impl Ring {
    /// A surface nothing shows, made when all are held.
    fn spare(&mut self) -> Option<usize> {
        let free = |(at, sheet): (usize, &Sheet)| {
            (self.shown != Some(at) && !unsafe { msg_bool(sheet.surface, sel("isInUse")) }.get())
                .then_some(at)
        };
        if let Some(at) = self.sheets.iter().enumerate().find_map(free) {
            return Some(at);
        }
        if self.sheets.len() < RING {
            self.sheets.push(Sheet::new(self.size)?);
            return Some(self.sheets.len() - 1);
        }
        (0..self.sheets.len()).find(|at| self.shown != Some(*at))
    }

    fn owe(&mut self, damage: &[Area]) {
        for sheet in &mut self.sheets {
            sheet.owed.extend_from_slice(damage);
            if sheet.owed.len() > OWED {
                sheet.owed = vec![(0, 0, self.size.0 as i64, self.size.1 as i64)];
            }
        }
    }
}

thread_local! {
    static RINGS: RefCell<HashMap<usize, Ring>> = RefCell::new(HashMap::new());
}

/// Has `view` host a layer for [`present`]; to be called before
/// `setWantsLayer:`, as a layer set first keeps `drawRect:` from running.
pub(super) fn install(view: Id, translucent: bool) {
    unsafe {
        let probe = make_surface(1, 1);
        if probe.is_null() {
            return;
        }
        msg_void(probe, sel("release"));
        let layer = msg_id(class("CALayer"), sel("layer"));
        if layer.is_null() {
            return;
        }
        kill_layer_actions(layer);
        msg_void_bool(layer, sel("setOpaque:"), ObjcBool::new(!translucent));
        // a window being resized keeps its picture unstretched at the top left
        let top_left = msg_id_cstr(class("NSString"), sel("stringWithUTF8String:"), c"topLeft".as_ptr());
        msg_void_id(layer, sel("setContentsGravity:"), top_left);
        msg_void_id(view, sel("setLayer:"), layer);
    }
    RINGS.with(|rings| rings.borrow_mut().insert(view as usize, Ring::default()));
}

pub(super) fn forget(view: usize) {
    RINGS.with(|rings| rings.borrow_mut().remove(&view));
}

/// Shows `pixels` (`0xRRGGBBAA`, premultiplied), of which `damage` changed
/// since the last call; whether `view` shows them this way.
pub(super) fn present(
    view: Id,
    scale: f64,
    (size, pixels): ((usize, usize), &[u32]),
    damage: &[Area],
) -> bool {
    RINGS.with(|rings| {
        let mut rings = rings.borrow_mut();
        let Some(ring) = rings.get_mut(&(view as usize)) else {
            return false;
        };
        if ring.size != size {
            *ring = Ring { size, ..Ring::default() };
        }
        ring.owe(damage);
        let Some(at) = ring.spare() else {
            return true;
        };
        let sheet = &mut ring.sheets[at];
        if unsafe { write(sheet.surface, size, pixels, &sheet.owed) } {
            sheet.owed.clear();
            ring.shown = Some(at);
            unsafe {
                let layer = msg_id(view, sel("layer"));
                without_actions(|| {
                    msg_void_f64(layer, sel("setContentsScale:"), scale);
                    msg_void_id(layer, sel("setContents:"), sheet.surface);
                });
            }
        }
        true
    })
}

/// Copies `areas` of `pixels` into `surface`, `0xRRGGBBAA` as its BGRA.
unsafe fn write(surface: Id, (width, height): (usize, usize), pixels: &[u32], areas: &[Area]) -> bool {
    unsafe {
        let mut seed = 0u32;
        if msg_i32_u32_ptr(surface, sel("lockWithOptions:seed:"), 0, &mut seed) != 0 {
            return false;
        }
        let base = msg_ptr(surface, sel("baseAddress"));
        let stride = msg_u64(surface, sel("bytesPerRow")) as usize;
        let fits = !base.is_null() && stride >= width * 4 && pixels.len() >= width * height;
        if fits {
            for &(x0, y0, x1, y1) in areas {
                let within = |at: i64, end: usize| at.clamp(0, end as i64) as usize;
                let (x0, x1) = (within(x0, width), within(x1, width));
                for y in within(y0, height)..within(y1, height) {
                    let Some(from) = pixels.get(y * width + x0..y * width + x1) else {
                        continue;
                    };
                    let to = std::slice::from_raw_parts_mut(base.add(y * stride + x0 * 4), from.len() * 4);
                    for (to, pixel) in to.as_chunks_mut::<4>().0.iter_mut().zip(from) {
                        *to = pixel.rotate_right(8).to_le_bytes();
                    }
                }
            }
        }
        let _ = msg_i32_u32_ptr(surface, sel("unlockWithOptions:seed:"), 0, &mut seed);
        fits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(surface: Id, width: usize, x: usize, y: usize) -> [u8; 4] {
        assert!(x < width);
        unsafe {
            let base = msg_ptr(surface, sel("baseAddress"));
            let stride = msg_u64(surface, sel("bytesPerRow")) as usize;
            *base.add(y * stride + x * 4).cast()
        }
    }

    #[test]
    fn every_sheet_catches_up_with_what_it_missed() {
        let view = unsafe { msg_id(msg_id(class("NSView"), sel("alloc")), sel("init")) };
        install(view, false);
        let size = (4, 3);
        let mut pixels = vec![0x1122_33FF_u32; 12];
        assert!(present(view, 2.0, (size, &pixels), &[(0, 0, 4, 3)]));
        for (at, color) in [(5, 0xAABB_CCFF_u32), (6, 0x0102_03FF), (11, 0x0A0B_0CFF)] {
            pixels[at] = color;
            let (x, y) = ((at % 4) as i64, (at / 4) as i64);
            assert!(present(view, 2.0, (size, &pixels), &[(x, y, x + 1, y + 1)]));
            let shown = RINGS.with(|rings| {
                let rings = rings.borrow();
                let ring = &rings[&(view as usize)];
                ring.sheets[ring.shown.expect("shown")].surface
            });
            for (index, pixel) in pixels.iter().enumerate() {
                let [r, g, b, a] = pixel.to_be_bytes();
                assert_eq!(read(shown, 4, index % 4, index / 4), [b, g, r, a], "pixel {index}");
            }
        }
        forget(view as usize);
        assert!(!present(view, 2.0, (size, &pixels), &[(0, 0, 1, 1)]), "let go");
        unsafe { msg_void(view, sel("release")) };
    }
}
