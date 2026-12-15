//! Where a canvas draws, apart from its pixels: the surface's pixels, the clips over them and
//! the tiles Chrome would draw them in. The CPU canvas and the lowering hold the same, so that
//! both decide alike how a primitive draws.

use std::sync::Arc;

use crate::render::web::vector::{IntRect, SkiaMatrix};

use crate::render::web::draw::area::Area;
use crate::render::web::draw::color::Rgba;
use crate::render::web::draw::coverage::Coverage;
use crate::render::web::draw::shapes::{Polygon, Rounded};
use crate::render::web::draw::skia::{self, Grid, Run, Runs, Shape};

#[derive(Debug, Clone, PartialEq)]
struct ClipEntry {
    bounds: Area,
    shape: Option<ClipShape>,
}

#[derive(Debug, Clone, PartialEq)]
enum ClipShape {
    Rounded(RoundedMask),
    Polygon(Polygon),
}

impl ClipShape {
    fn coverage(&self, x: u32, y: u32) -> f64 {
        match self {
            Self::Rounded(mask) => mask.coverage(i64::from(x), i64::from(y)),
            Self::Polygon(shape) => shape.coverage(x, y),
        }
    }
}

/// The coverage of a rounded clip on each pixel of its bounds, as `SkAAClip` lays it: Skia's
/// scan converter fills the rounded rect's path with its coverage in runs, which may round an
/// edge pixel a step apart from a fill of the same corners.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RoundedMask {
    bounds: IntRect,
    bytes: Arc<[u8]>,
}

impl RoundedMask {
    /// `shape` filled inside `bounds`, in a canvas of `extent` pixels drawn in `grid`'s tiles.
    #[allow(
        clippy::cast_sign_loss,
        reason = "runs lie inside the bounds, which are checked non-empty"
    )]
    fn of(shape: &Rounded, bounds: IntRect, extent: IntRect, grid: Option<Grid>) -> Self {
        let bounds = bounds.intersect(extent);
        if bounds.is_empty() {
            return Self {
                bounds,
                bytes: Arc::from([]),
            };
        }
        let mut runs: Vec<Run> = Vec::new();
        skia::fill(
            ((&mut runs, extent), extent),
            grid,
            bounds,
            bounds,
            SkiaMatrix::IDENTITY,
            &Shape::ClipRRect(&shape.skia()),
            Rgba::BLACK,
        );
        let width = (bounds.right - bounds.left) as usize;
        let height = (bounds.bottom - bounds.top) as usize;
        let mut bytes = vec![0_u8; width * height];
        for run in runs {
            let y = i64::from(run.y) - i64::from(bounds.top);
            let x = i64::from(run.x) - i64::from(bounds.left);
            let (Ok(y), Ok(x)) = (usize::try_from(y), usize::try_from(x)) else {
                continue;
            };
            if y >= height || x >= width {
                continue;
            }
            let end = (x + run.len as usize).min(width);
            bytes[y * width + x..y * width + end].fill(run.coverage);
        }
        Self {
            bounds,
            bytes: Arc::from(bytes),
        }
    }

    #[allow(clippy::cast_sign_loss, reason = "checked to lie inside the bounds")]
    pub(crate) fn byte(&self, x: i64, y: i64) -> u8 {
        let IntRect {
            left,
            top,
            right,
            bottom,
        } = self.bounds;
        let (left, top, right, bottom) = (
            i64::from(left),
            i64::from(top),
            i64::from(right),
            i64::from(bottom),
        );
        if x < left || x >= right || y < top || y >= bottom {
            return 0;
        }
        let width = (right - left) as usize;
        self.bytes[(y - top) as usize * width + (x - left) as usize]
    }

    fn coverage(&self, x: i64, y: i64) -> f64 {
        f64::from(self.byte(x, y)) / 255.0
    }

    /// [`RoundedMask::coverage`] of `count` pixels of row `y` from column `first` on, into
    /// `out`.
    fn row(&self, y: i64, first: i64, count: usize, out: &mut Vec<f64>) {
        out.extend((first..).take(count).map(|x| self.coverage(x, y)));
    }
}

/// The largest canvas whose opaque whole-pixel rects are filled directly.
const MOST_FILLED: f64 = 16_384.0;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Place {
    pub(crate) base: Area,
    clips: Vec<ClipEntry>,
    /// How many clips of the stack were pushed before the innermost open layer: as Skia keeps
    /// them on the device under the layer, they bound what draws into it but cut it only when
    /// it is laid down.
    floor: usize,
    pub(crate) grid: Option<Grid>,
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "callers clamp first"
)]
fn pixel(value: f64) -> u32 {
    value as u32
}

impl Place {
    pub(crate) const fn new(base: Area, grid: Option<Grid>) -> Self {
        Self {
            base,
            clips: Vec::new(),
            floor: 0,
            grid,
        }
    }

    pub(crate) fn clip(&self) -> Area {
        self.clips.last().map_or(self.base, |entry| entry.bounds)
    }

    pub(crate) fn shaped(&self) -> bool {
        self.active().iter().any(|entry| entry.shape.is_some())
    }

    /// The clips that cut what draws now: those pushed since the innermost open layer.
    fn active(&self) -> &[ClipEntry] {
        &self.clips[self.floor.min(self.clips.len())..]
    }

    /// Opens a layer over the clips pushed so far, which then only bound what draws into it:
    /// the floor to give back to [`Place::close_layer`].
    pub(crate) fn open_layer(&mut self) -> usize {
        std::mem::replace(&mut self.floor, self.clips.len())
    }

    /// Closes the innermost layer, whose clips cut again from here on.
    pub(crate) fn close_layer(&mut self, floor: usize) {
        self.floor = floor;
    }

    /// The layer pixel the canvas pixel at `x`, `y` shows, for a canvas of a page Chrome tiles.
    #[allow(clippy::cast_possible_truncation, reason = "canvas pixels fit i32")]
    pub(crate) fn layer_pixel(&self, x: f64, y: f64) -> Option<(i32, i32)> {
        self.grid
            .map(|grid| (x as i32 + grid.offset.0, y as i32 + grid.offset.1))
    }

    /// The clip as whole device pixels, when it is a plain rect on pixel edges: the clip Skia
    /// draws inside without anti-aliasing it.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "checked to be whole and in range"
    )]
    pub(crate) fn pixel_clip(&self) -> Option<IntRect> {
        if self.shaped() {
            return None;
        }
        let clip = self.clip();
        let sides = [clip.left, clip.top, clip.right, clip.bottom];
        let whole = sides
            .iter()
            .all(|side| (side - side.round()).abs() < 1.0e-6 && side.abs() < 1.0e9);
        let side = |value: f64| value.round() as i32;
        whole.then(|| {
            IntRect::new(
                side(clip.left),
                side(clip.top),
                side(clip.right),
                side(clip.bottom),
            )
        })
    }

    /// The outer edge Skia fills a ring along when the ring covers everything the clip leaves
    /// outside its inner curve: the clip's whole-pixel bounds. Blink fills such a border as
    /// the inverse of its inner rounded rect (`DrawBleedAdjustedDRRect`), and Skia fills an
    /// inverse path over the clip's bounds, so the clip never cuts the path and the scan
    /// converter blits its runs unwrapped, pairs of pixels and all. `None` when the ring's
    /// outer edge lies inside the clip.
    pub(crate) fn inverse_outer(&self, outer: &Rounded) -> Option<Rounded> {
        let clip = self.pixel_clip()?;
        let bounds = Area {
            left: f64::from(clip.left),
            top: f64::from(clip.top),
            right: f64::from(clip.right),
            bottom: f64::from(clip.bottom),
        };
        outer
            .holds(bounds)
            .then(|| Rounded::new(bounds, [(0.0, 0.0); 4]))
    }

    /// The canvas's pixels, whatever its layer holds of them.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "a canvas's sides are whole pixels in i32"
    )]
    pub(crate) fn extent(&self) -> IntRect {
        let Area {
            left,
            top,
            right,
            bottom,
        } = self.base;
        IntRect::new(left as i32, top as i32, right as i32, bottom as i32)
    }

    pub(crate) fn push_clip(&mut self, area: Area) {
        let bounds = self.clip().intersect(area);
        self.clips.push(ClipEntry {
            bounds,
            shape: None,
        });
    }

    pub(crate) fn push_rounded_clip(&mut self, shape: Rounded) {
        let bounds = self.clip().intersect(shape.area);
        let shape = (!shape.is_plain()).then(|| {
            let reach = |v: f64| v.clamp(-1.0e9, 1.0e9) as i32;
            let pixels = IntRect::new(
                reach(bounds.left.floor()),
                reach(bounds.top.floor()),
                reach(bounds.right.ceil()),
                reach(bounds.bottom.ceil()),
            );
            ClipShape::Rounded(RoundedMask::of(&shape, pixels, self.extent(), self.grid))
        });
        self.clips.push(ClipEntry { bounds, shape });
    }

    /// The coverage `shape` would clip each pixel of `bounds` to, as `SkAAClip` lays it.
    pub(crate) fn clip_mask(&self, shape: &Rounded, bounds: IntRect) -> RoundedMask {
        RoundedMask::of(shape, bounds, self.extent(), self.grid)
    }

    pub(crate) fn push_polygon_clip(&mut self, shape: Polygon) {
        let bounds = self.clip().intersect(shape.area());
        self.clips.push(ClipEntry {
            bounds,
            shape: Some(ClipShape::Polygon(shape)),
        });
    }

    pub(crate) fn pop_clip(&mut self) {
        self.clips.pop();
    }

    pub(crate) fn clip_coverage(&self, x: u32, y: u32) -> f64 {
        self.active()
            .iter()
            .filter_map(|entry| entry.shape.as_ref())
            .map(|shape| shape.coverage(x, y))
            .product()
    }

    /// [`Place::clip_coverage`] of `count` pixels of row `y` from column `first` on.
    pub(crate) fn clip_row(&self, y: u32, first: u32, count: usize, out: &mut Vec<f64>) {
        out.clear();
        let mut shapes = self
            .active()
            .iter()
            .filter_map(|entry| entry.shape.as_ref());
        if let (Some(ClipShape::Rounded(mask)), None) = (shapes.next(), shapes.next()) {
            mask.row(i64::from(y), i64::from(first), count, out);
            return;
        }
        out.resize(count, 1.0);
        let mut row = Vec::with_capacity(count);
        for shape in self
            .active()
            .iter()
            .filter_map(|entry| entry.shape.as_ref())
        {
            row.clear();
            match shape {
                ClipShape::Rounded(mask) => {
                    mask.row(i64::from(y), i64::from(first), count, &mut row);
                }
                ClipShape::Polygon(shape) => {
                    row.extend((first..).take(count).map(|x| shape.coverage(x, y)));
                }
            }
            for (product, coverage) in out.iter_mut().zip(&row) {
                *product *= coverage;
            }
        }
    }

    /// Draws `shape` (device coordinates) through Skia into `target`, which holds the canvas
    /// pixels `frame`, when the clip allows; false otherwise.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "bounds are clamped to the clip"
    )]
    pub(crate) fn skia<T: Runs>(
        &self,
        (target, frame): (&mut T, IntRect),
        shape: &Shape<'_>,
        area: Area,
        color: Rgba,
    ) -> bool {
        let Some(clip) = self.pixel_clip() else {
            return false;
        };
        let reach = |v: f64| v.clamp(-1.0e9, 1.0e9) as i32;
        let bounds = IntRect::new(
            reach(area.left.floor()) - 1,
            reach(area.top.floor()) - 1,
            reach(area.right.ceil()) + 1,
            reach(area.bottom.ceil()) + 1,
        );
        let held = ((target, frame), self.extent());
        skia::fill(
            held,
            self.grid,
            clip,
            bounds,
            SkiaMatrix::IDENTITY,
            shape,
            color,
        );
        true
    }

    /// The canvas rows `[left, top, right, bottom]` (maybe none) an opaque rect on whole pixels
    /// fills inside a plain whole-pixel clip, as Skia's `AntiFillRect` does there: every pixel
    /// it covers takes the color. Sides past the clip, however far, are cut to it first, so only
    /// sides inside the canvas count, and those are exact in single precision. `None` when the
    /// rect is not drawn this way.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the rect is checked to hold whole pixels, clamped to the canvas"
    )]
    pub(crate) fn whole_pixels(&self, frame: IntRect, area: Area, color: Rgba) -> Option<[u32; 4]> {
        let sides = [area.left, area.top, area.right, area.bottom];
        let whole = sides
            .iter()
            .all(|side| side.fract() == 0.0 && side.abs() < 1.0e9);
        let (width, height) = (frame.right, frame.bottom);
        if color.a != 255 || !whole || f64::from(width.max(height)) > MOST_FILLED {
            return None;
        }
        let clip = self.pixel_clip()?.intersect(frame);
        let column = |value: f64, low: i32, high: i32| (value as i32).clamp(low, high) as u32;
        let (left, right) = (
            column(area.left, clip.left, clip.right),
            column(area.right, clip.left, clip.right),
        );
        let (top, bottom) = (
            column(area.top, clip.top, clip.bottom),
            column(area.bottom, clip.top, clip.bottom),
        );
        Some([left, top, right.max(left), bottom.max(top)])
    }

    /// Where Skia's A8 blit draws a glyph `mask` whose top left pixel is at `left`, `top`, as
    /// `[left, top, right, bottom]` of the canvas, when every pixel it reaches lies wholly
    /// inside a plain clip; `None` when the clip cuts pixels or has a shape.
    pub(crate) fn glyph_blit(
        &self,
        frame: IntRect,
        mask: &Coverage,
        (left, top): (i64, i64),
    ) -> Option<[i64; 4]> {
        let clip = self.clip();
        let bounds = |low: f64, high: f64, start: i64, length: usize| {
            let end = start.saturating_add(i64::try_from(length).unwrap_or(i64::MAX));
            let low = i64::from(pixel(low.floor())).max(start);
            let high = i64::from(pixel(high.ceil())).min(end);
            (low, high)
        };
        let whole = [clip.left, clip.top, clip.right, clip.bottom]
            .iter()
            .all(|side| side.fract() == 0.0);
        if !whole || self.shaped() {
            return None;
        }
        let (x_low, x_high) = bounds(clip.left, clip.right, left, mask.width);
        let (y_low, y_high) = bounds(clip.top, clip.bottom, top, mask.height);
        let rect = [
            x_low.max(i64::from(frame.left)),
            y_low.max(i64::from(frame.top)),
            x_high.min(i64::from(frame.right)),
            y_high.min(i64::from(frame.bottom)),
        ];
        Some(rect)
    }
}
