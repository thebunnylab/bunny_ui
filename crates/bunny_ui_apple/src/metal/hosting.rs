//! A window whose display list holds a [`DrawCommand::Hosted`] hangs the
//! layers the app keeps under its key at that box. What is drawn around
//! the box comes from whoever draws the window: its Metal under the stack,
//! or, for a window that never took Metal, CPU pieces (the CPU glass and
//! the GPU glass differ by a few levels, so a Metal window keeps its
//! Metal). What is drawn after the command over the box comes from one CPU
//! layer above.

use super::software_patch::patch_coordinates;
use super::*;
use crate::layers::{Layer, Surface, Transaction, root_of};
use bunny_ui::layout::{DrawCommand, Hosted, ImagePlacement, Point, Rect};
use bunny_ui::raster::{Bitmap, list_bounds, rasterize_translucent, rasterize_with};

/// A box of device pixels: left, top, right, bottom.
type Area = (usize, usize, usize, usize);

/// The first hosted command of `display` whose layers exist.
pub(super) fn hosted_in(display: &DisplayList) -> Option<usize> {
    if !crate::layers::any_hosted() {
        return None;
    }
    display.iter().position(
        |command| matches!(command, DrawCommand::Hosted(hosted) if root_of(hosted.key).is_some()),
    )
}

struct Piece {
    layer: Layer,
    // Keep the pixels while the layer shows them.
    surface: Surface,
}

static PIECES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PIECE_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Drop for Piece {
    fn drop(&mut self) {
        PIECES.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        PIECE_BYTES.fetch_sub(self.surface.allocated_bytes() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The pieces alive and their bytes.
pub(super) fn census() -> (u64, u64) {
    (
        PIECES.load(std::sync::atomic::Ordering::Relaxed),
        PIECE_BYTES.load(std::sync::atomic::Ordering::Relaxed),
    )
}

pub(super) struct Hosting {
    stack: Layer,
    pieces: Vec<Piece>,
    overlay: Option<Piece>,
    /// The root hung, retained while it hangs.
    hung: Option<(u64, Id)>,
    kept: Option<(DisplayList, (usize, usize), usize, Color)>,
    /// Whether the overlay was laid over the hosted layers' own pixels.
    under_read: bool,
    /// What the GPU pieces around the box drew, for a window that keeps its drawing on the GPU.
    around: Option<(DisplayList, (usize, usize), usize, Color)>,
    boxes: MeasureCache,
    /// Whether the last present changed what the window shows.
    pub(super) changed: bool,
}

impl Hosting {
    /// A stack over everything `root` shows.
    pub(super) fn new(root: Id) -> Option<Self> {
        let stack = Layer::new()?;
        unsafe { msg_void_id(root, sel("addSublayer:"), stack.raw()) };
        Some(Self {
            stack,
            pieces: Vec::new(),
            overlay: None,
            hung: None,
            kept: None,
            under_read: false,
            around: None,
            boxes: MeasureCache::default(),
            changed: true,
        })
    }

    /// Shows `display`, whose command at `index` is hosted, with `base` the
    /// CPU pieces around the box (else what is under the stack draws them);
    /// false when it cannot, with nothing shown changed.
    #[allow(clippy::too_many_arguments, reason = "the presenter's boundary")]
    pub(super) fn present(
        &mut self,
        display: &DisplayList,
        index: usize,
        physical: (usize, usize),
        scale: usize,
        canvas: Color,
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
        base: bool,
    ) -> bool {
        let cache = &self.boxes;
        cache.begin_frame();
        let Some(DrawCommand::Hosted(hosted)) = display.as_slice().get(index) else {
            return false;
        };
        let Hosted { rect, key, .. } = **hosted;
        let Some(root) = root_of(key) else {
            return false;
        };
        let factor = scale as f64;
        let snap = |value: f64, most: usize| ((value * factor).round().max(0.0) as usize).min(most);
        let host = (
            snap(rect.origin.x, physical.0),
            snap(rect.origin.y, physical.1),
            snap(rect.origin.x + rect.size.width, physical.0),
            snap(rect.origin.y + rect.size.height, physical.1),
        );
        // an overlay laid over the hosted layers' pixels is redone when they change
        let same = self.kept.as_ref().is_some_and(|(list, p, s, c)| {
            *p == physical
                && *s == scale
                && *c == canvas
                && same_ignoring_versions(list, display)
                && (!self.under_read || same_versions(list, display))
        });
        let mut under_read = self.under_read;
        let points = |pixels: usize| pixels as f64 / factor;
        let frame = |(left, top, right, bottom): Area| {
            (points(left), points(physical.1 - bottom), points(right - left), points(bottom - top))
        };
        self.changed = true;
        if same && self.hung.is_some_and(|(k, raw)| k == key && raw == root) {
            // the app's layers change in transactions of their own; the version says they did
            self.changed = !self.kept.as_ref().is_some_and(|(list, ..)| same_versions(list, display));
            if self.changed {
                self.kept = Some((display.clone(), physical, scale, canvas));
            }
            let _transaction = Transaction::begin();
            unsafe { msg_void_rect(root, sel("setFrame:"), cg_rect(frame(host))) };
            return true;
        }
        // a window that keeps its own drawing on the GPU draws it in boxes of its own, again only
        // when what shows around the hosted box changes
        let strips = base && crate::layers::shell_strips();
        let around = strips.then(|| around(display, index));
        let around_same = around.as_ref().is_some_and(|around| {
            self.around.as_ref().is_some_and(|(list, p, s, c)| {
                *p == physical && *s == scale && *c == canvas && same_around(list, around)
            })
        });
        let pieces = if same || around_same {
            None
        } else if !base {
            Some(Vec::new())
        } else if let Some(around) = &around {
            let mut pieces = Vec::with_capacity(4);
            for area in outside(host, physical) {
                let surface = super::strip::draw(around, scale, canvas, text, images, physical, area);
                let Some(piece) = surface.and_then(|surface| shown(surface, frame(area), scale, true))
                else {
                    return false;
                };
                pieces.push(piece);
            }
            Some(pieces)
        } else {
            let base: DisplayList = display
                .iter()
                .enumerate()
                .filter(|(at, _)| *at != index)
                .map(|(_, command)| command.clone())
                .collect::<Vec<_>>()
                .into();
            let outside = outside(host, physical);
            let Some(bitmaps) = raster_pieces(&base, &outside, physical, scale, canvas, text, images, cache)
            else {
                return false;
            };
            let mut pieces = Vec::with_capacity(outside.len());
            for (area, (bitmap, crop)) in outside.iter().zip(&bitmaps) {
                let Some(piece) = piece_of(bitmap, *crop, frame(*area), scale, true) else {
                    return false;
                };
                pieces.push(piece);
            }
            Some(pieces)
        };
        let overlay = if same {
            None
        } else {
            let over = over_list(display, index);
            let reach = list_bounds(&over, text).map(|bounds| {
                (
                    ((bounds.origin.x * factor).floor().max(0.0) as usize).max(host.0),
                    ((bounds.origin.y * factor).floor().max(0.0) as usize).max(host.1),
                    ((bounds.origin.x + bounds.size.width) * factor).ceil().max(0.0) as usize,
                    ((bounds.origin.y + bounds.size.height) * factor).ceil().max(0.0) as usize,
                )
            });
            match reach.map(|(l, t, r, b)| (l, t, r.min(host.2), b.min(host.3))) {
                Some(area) if area.0 < area.2 && area.1 < area.3 => {
                    let clear = Color { r: 0, g: 0, b: 0, a: 0 };
                    let Some((bitmap, crop)) =
                        raster_area(&over, area, physical, scale, clear, true, text, images, cache)
                    else {
                        return false;
                    };
                    let alphas = cropped(&bitmap, crop).map(|pixel| pixel & 255);
                    let (mut ink, mut partial) = (false, false);
                    for alpha in alphas {
                        ink |= alpha != 0;
                        partial |= !matches!(alpha, 0 | 255);
                    }
                    let reads = over.iter().any(|command| {
                        matches!(command, DrawCommand::Backdrop { .. } | DrawCommand::WebBackdrop(_))
                    });
                    let glass = over.iter().any(|command| matches!(command, DrawCommand::Backdrop { .. }));
                    let drawn = (ink && glass && strips)
                        .then(|| gpu_over(display, (index, key, host, area), physical, scale, canvas, (text, images)))
                        .flatten();
                    let laid = if drawn.is_some() {
                        None
                    } else if ink && (partial || reads) {
                        over_under(&over, (key, host, area), physical, scale, canvas, text, images, cache)
                    } else {
                        None
                    };
                    under_read = laid.is_some() || drawn.is_some();
                    if let Some(surface) = drawn {
                        let Some(piece) = shown(surface, frame(area), scale, true) else {
                            return false;
                        };
                        Some(Some(piece))
                    } else if let Some((bitmap, crop)) = laid {
                        let Some(piece) = piece_of(&bitmap, crop, frame(area), scale, true) else {
                            return false;
                        };
                        Some(Some(piece))
                    } else if !ink {
                        Some(None)
                    } else {
                        if partial || reads {
                            crate::layers::note_blend();
                        }
                        let Some(piece) = piece_of(&bitmap, crop, frame(area), scale, false) else {
                            return false;
                        };
                        Some(Some(piece))
                    }
                }
                _ => Some(None),
            }
        };
        let _transaction = Transaction::begin();
        self.stack.set_frame((0.0, 0.0, points(physical.0), points(physical.1)));
        if let Some(pieces) = pieces {
            self.pieces = pieces;
        }
        if let Some(around) = around.filter(|_| !around_same) {
            self.around = Some((around, physical, scale, canvas));
        }
        if let Some(overlay) = overlay {
            self.overlay = overlay;
            self.under_read = under_read;
        }
        if self.hung.is_none_or(|(k, raw)| k != key || raw != root) {
            self.unhang();
            unsafe { CFRetain(root) };
            self.hung = Some((key, root));
        }
        unsafe { msg_void_rect(root, sel("setFrame:"), cg_rect(frame(host))) };
        for piece in &self.pieces {
            piece.layer.detach();
            self.stack.add(&piece.layer);
        }
        unsafe {
            msg_void(root, sel("removeFromSuperlayer"));
            msg_void_id(self.stack.raw(), sel("addSublayer:"), root);
        }
        if let Some(overlay) = &self.overlay {
            overlay.layer.detach();
            self.stack.add(&overlay.layer);
        }
        self.kept = Some((display.clone(), physical, scale, canvas));
        true
    }

    fn unhang(&mut self) {
        if let Some((_, raw)) = self.hung.take() {
            unsafe {
                msg_void(raw, sel("removeFromSuperlayer"));
                CFRelease(raw);
            }
        }
    }
}

impl Drop for Hosting {
    fn drop(&mut self) {
        let _transaction = Transaction::begin();
        self.unhang();
        self.pieces.clear();
        self.overlay = None;
    }
}

fn cg_rect((x, y, width, height): (f64, f64, f64, f64)) -> CGRect {
    CGRect { origin: CGPoint { x, y }, size: CGSize { width, height } }
}

/// Two lists that differ at most in the versions of their hosted boxes.
fn same_ignoring_versions(a: &DisplayList, b: &DisplayList) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(a, b)| match (a, b) {
            (DrawCommand::Hosted(a), DrawCommand::Hosted(b)) => a.rect == b.rect && a.key == b.key,
            (a, b) => a == b,
        })
}

/// What of `display`, whose command at `index` is hosted, can show around the hosted box: the
/// list without the runs it clips inside the box, which the hosted layers (opaque all over it) and
/// the overlay above them cover.
pub(super) fn around(display: &DisplayList, index: usize) -> DisplayList {
    let Some(DrawCommand::Hosted(hosted)) = display.as_slice().get(index) else {
        return display.clone();
    };
    let host = hosted.rect;
    let inside = |rect: &Rect| {
        rect.origin.x >= host.origin.x
            && rect.origin.y >= host.origin.y
            && rect.origin.x + rect.size.width <= host.origin.x + host.size.width
            && rect.origin.y + rect.size.height <= host.origin.y + host.size.height
    };
    let mut kept = Vec::with_capacity(display.len());
    let mut hidden = 0usize;
    for (at, command) in display.iter().enumerate() {
        match command {
            DrawCommand::PushClip { .. } if hidden > 0 => hidden += 1,
            DrawCommand::PopClip if hidden > 0 => hidden -= 1,
            DrawCommand::PushClip { rect, .. } if at > index && inside(rect) => hidden = 1,
            _ if hidden > 0 => {}
            command => kept.push(command.clone()),
        }
    }
    kept.into()
}

/// Whether two lists `around` made draw the same around their hosted boxes.
pub(super) fn same_around(a: &DisplayList, b: &DisplayList) -> bool {
    same_ignoring_versions(a, b)
}

/// Whether the hosted boxes of two lists like each other carry the same versions.
fn same_versions(a: &DisplayList, b: &DisplayList) -> bool {
    a.iter().zip(b.iter()).all(|(a, b)| match (a, b) {
        (DrawCommand::Hosted(a), DrawCommand::Hosted(b)) => a.version == b.version,
        _ => true,
    })
}

/// `over` drawn over the hosted layers of `key` as they show in `area` of the box `host`, opaque,
/// when the app can say what they show there: each pixel then blended by the raster, as the
/// window's own drawing blends it, never by the system.
#[allow(clippy::too_many_arguments, reason = "the presenter's boundary")]
fn over_under(
    over: &DisplayList,
    (key, host, area): (u64, Area, Area),
    physical: (usize, usize),
    scale: usize,
    canvas: Color,
    text: &dyn TextEngine,
    images: &dyn ImageEngine,
    cache: &MeasureCache,
) -> Option<(Bitmap, Area)> {
    let (width, height) = (area.2 - area.0, area.3 - area.1);
    let mut under = vec![0; width * height * 4];
    let inside = (area.0 - host.0, area.1 - host.1, area.2 - host.0, area.3 - host.1);
    if !crate::layers::under(key, inside, &mut under) {
        return None;
    }
    let factor = scale as f64;
    let rect = Rect {
        origin: Point { x: area.0 as f64 / factor, y: area.1 as f64 / factor },
        size: Size { width: width as f64 / factor, height: height as f64 / factor },
    };
    // a key of its own each time: nothing keeps a picture that shows once
    static PICTURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 62);
    let source = ImageSource::rgba_shared_premultiplied(
        PICTURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        (u32::try_from(width).ok()?, u32::try_from(height).ok()?),
        under.into(),
    );
    let mut list = vec![DrawCommand::Image { rect, source, placement: ImagePlacement::Pixel }];
    list.extend(over.iter().cloned());
    raster_area(&list.into(), area, physical, scale, canvas, false, text, images, cache)
}

/// `area` of `display` drawn by the GPU, as the window's Metal draws it, with the hosted command
/// at `index` replaced by what the app's layers show in the box `host`: the overlay of a window
/// that keeps its drawing on the GPU, its glass the GPU's.
fn gpu_over(
    display: &DisplayList,
    (index, key, host, area): (usize, u64, Area, Area),
    physical: (usize, usize),
    scale: usize,
    canvas: Color,
    (text, images): (&dyn TextEngine, &dyn ImageEngine),
) -> Option<Surface> {
    let (width, height) = (host.2 - host.0, host.3 - host.1);
    let mut under = vec![0; width * height * 4];
    if !crate::layers::under(key, (0, 0, width, height), &mut under) {
        return None;
    }
    let factor = scale as f64;
    let rect = Rect {
        origin: Point { x: host.0 as f64 / factor, y: host.1 as f64 / factor },
        size: Size { width: width as f64 / factor, height: height as f64 / factor },
    };
    static PICTURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(3 << 61);
    let source = ImageSource::rgba_shared_premultiplied(
        PICTURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        (u32::try_from(width).ok()?, u32::try_from(height).ok()?),
        under.into(),
    );
    let mut list: Vec<DrawCommand> = display.iter().cloned().collect();
    list[index] = DrawCommand::Image { rect, source, placement: ImagePlacement::Pixel };
    super::strip::draw(&list.into(), scale, canvas, text, images, physical, area)
}

/// The window's pixels around `host`, in at most four boxes.
fn outside(
    (left, top, right, bottom): Area,
    (width, height): (usize, usize),
) -> Vec<Area> {
    [
        (0, 0, width, top),
        (0, bottom, width, height),
        (0, top, left, bottom),
        (right, top, width, bottom),
    ]
    .into_iter()
    .filter(|(l, t, r, b)| l < r && t < b)
    .collect()
}

/// What comes after `index` in `display`, inside the clips open there.
fn over_list(display: &DisplayList, index: usize) -> DisplayList {
    let mut open = Vec::new();
    for command in &display.as_slice()[..index] {
        match command {
            DrawCommand::PushClip { .. } => open.push(command.clone()),
            DrawCommand::PopClip => {
                open.pop();
            }
            _ => {}
        }
    }
    open.extend(display.as_slice()[index + 1..].iter().cloned());
    open.into()
}

fn cropped(
    bitmap: &Bitmap,
    (left, top, right, bottom): Area,
) -> impl Iterator<Item = u32> + '_ {
    bitmap
        .pixels()
        .chunks_exact(bitmap.width().max(1))
        .skip(top)
        .take(bottom - top)
        .flat_map(move |row| row[left..right].iter().copied())
}

/// Each of `areas` of `display` as the whole window's raster draws it: a
/// pane's glass samples a pyramid of the whole window's size, so a list
/// that holds one is drawn whole once and cut.
#[allow(clippy::too_many_arguments, reason = "the presenter's boundary")]
fn raster_pieces(
    display: &DisplayList,
    areas: &[Area],
    physical: (usize, usize),
    scale: usize,
    canvas: Color,
    text: &dyn TextEngine,
    images: &dyn ImageEngine,
    cache: &MeasureCache,
) -> Option<Vec<(std::rc::Rc<Bitmap>, Area)>> {
    let glass = display
        .iter()
        .any(|command| matches!(command, DrawCommand::Backdrop { .. } | DrawCommand::WebBackdrop(_)));
    if glass {
        let whole = rasterize_with(display, physical.0, physical.1, scale, canvas, text, images);
        let whole = std::rc::Rc::new(whole);
        return Some(areas.iter().map(|area| (std::rc::Rc::clone(&whole), *area)).collect());
    }
    areas
        .iter()
        .map(|area| {
            raster_area(display, *area, physical, scale, canvas, false, text, images, cache)
                .map(|(bitmap, crop)| (std::rc::Rc::new(bitmap), crop))
        })
        .collect()
}

/// `area` of `display`, as the whole window's raster draws it there: a
/// raster of the area alone when the list can be moved there exactly,
/// else the rows from the window's top down to the area; with the box of
/// the bitmap that holds the area.
#[allow(clippy::too_many_arguments, reason = "the presenter's boundary")]
fn raster_area(
    display: &DisplayList,
    (left, top, right, bottom): Area,
    physical: (usize, usize),
    scale: usize,
    canvas: Color,
    translucent: bool,
    text: &dyn TextEngine,
    images: &dyn ImageEngine,
    cache: &MeasureCache,
) -> Option<(Bitmap, Area)> {
    let raster = |list: &DisplayList, width: usize, height: usize| {
        if translucent {
            rasterize_translucent(list, width, height, scale, canvas, text, images)
        } else {
            rasterize_with(list, width, height, scale, canvas, text, images)
        }
    };
    let (width, height) = (right - left, bottom - top);
    if left == 0 && top == 0 {
        return Some((raster(display, width, height), (0, 0, width, height)));
    }
    let rect = (left as i64, top as i64, right as i64, bottom as i64);
    if let Some(moved) = patch_coordinates(display, rect, scale, text, cache) {
        return Some((raster(&moved, width, height), (0, 0, width, height)));
    }
    let tall = raster(display, right.min(physical.0), bottom);
    Some((tall, (left, top, right, bottom)))
}

/// `crop` of `bitmap` in a layer of box `frame`.
fn piece_of(
    bitmap: &Bitmap,
    (left, top, right, bottom): Area,
    frame: (f64, f64, f64, f64),
    scale: usize,
    opaque: bool,
) -> Option<Piece> {
    let (width, height) = (right - left, bottom - top);
    if bitmap.width() < right || bitmap.height() < bottom {
        return None;
    }
    let surface = Surface::bgra((width, height), crate::layers::piece_tag())?;
    let pixels = bitmap.pixels();
    let written = surface.write_with(|bytes, stride| {
        for row in 0..height {
            let at = (top + row) * bitmap.width();
            let out = &mut bytes[row * stride..row * stride + width * 4];
            for (rgba, bgra) in pixels[at + left..at + right].iter().zip(out.as_chunks_mut::<4>().0) {
                *bgra = rgba.rotate_right(8).to_le_bytes();
            }
        }
    });
    if !written {
        return None;
    }
    shown(surface, frame, scale, opaque)
}

/// A layer of box `frame` showing `surface`.
fn shown(surface: Surface, frame: (f64, f64, f64, f64), scale: usize, opaque: bool) -> Option<Piece> {
    let layer = Layer::new()?;
    layer.set_scale(scale as f64);
    layer.set_opaque(opaque);
    layer.set_nearest();
    layer.set_frame(frame);
    layer.set_contents(Some(&surface));
    PIECES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    PIECE_BYTES.fetch_add(surface.allocated_bytes() as u64, std::sync::atomic::Ordering::Relaxed);
    Some(Piece { layer, surface })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bunny_ui::layout::{Corners, DrawCommand, Hosted, Point, Rect, Size};

    use super::{around, same_around};
    use crate::metal::Color;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect { origin: Point { x, y }, size: Size { width, height } }
    }

    fn fill(at: Rect, shade: u8) -> DrawCommand {
        DrawCommand::FillRect {
            rect: at,
            color: Color { r: shade, g: shade, b: shade, a: 255 },
            corner_radius: Corners::ZERO,
        }
    }

    #[test]
    fn what_shows_around_a_hosted_box_leaves_out_runs_clipped_inside_it() {
        let list = |version: u64, shade: u8, shell: u8| {
            vec![
                fill(rect(0.0, 0.0, 100.0, 20.0), shell),
                DrawCommand::Hosted(Arc::new(Hosted { rect: rect(0.0, 20.0, 100.0, 80.0), key: 1, version })),
                DrawCommand::PushClip { rect: rect(0.0, 20.0, 100.0, 80.0), corner_radius: Corners::ZERO },
                DrawCommand::PushClip { rect: rect(10.0, 30.0, 10.0, 10.0), corner_radius: Corners::ZERO },
                fill(rect(10.0, 30.0, 10.0, 10.0), shade),
                DrawCommand::PopClip,
                fill(rect(0.0, 20.0, 100.0, 80.0), shade),
                DrawCommand::PopClip,
                fill(rect(0.0, 90.0, 100.0, 20.0), 7),
            ]
            .into()
        };
        let first = around(&list(1, 10, 3), 1);
        assert_eq!(first.len(), 3);
        assert!(same_around(&first, &around(&list(2, 99, 3), 1)), "the page moved, the shell did not");
        assert!(!same_around(&first, &around(&list(2, 10, 4), 1)), "the shell changed");
    }
}
