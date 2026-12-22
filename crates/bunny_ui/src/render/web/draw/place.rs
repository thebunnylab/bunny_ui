//! Where a canvas draws, apart from its pixels: the surface's pixels, the clips over them and
//! the tiles Chrome would draw them in. The CPU canvas and the lowering hold the same, so that
//! both decide alike how a primitive draws.

use std::sync::Arc;

use crate::render::web::vector::{
    ChromeTiles, IntRect, SkiaBlit, SkiaMatrix, SkiaPath, SkiaPoint, SkiaRasterizer,
};

use crate::render::web::draw::area::Area;
use crate::render::web::draw::color::{Rgba, mul_div_255_round};
use crate::render::web::draw::coverage::Coverage;
use crate::render::web::draw::shapes::{Polygon, Rounded};
use crate::render::web::draw::skia::{self, Grid, Run, Runs, Shape};

#[derive(Debug, Clone, PartialEq)]
struct ClipEntry {
    bounds: Area,
    shape: Option<ClipShape>,
    /// The `SkAAClip` every shaped clip active from the floor up to this one makes together,
    /// when all of them are anti-aliased masks.
    merged: Option<RoundedMask>,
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
    /// Whether the clip is a region of whole pixels, as `SkRegion::setPath` makes of a path
    /// clipped without anti-aliasing: Skia blits through `SkRgnClipBlitter` then, which does
    /// not force the runs `SkAAClip` asks for.
    aliased: bool,
}

impl RoundedMask {
    /// `shape` filled inside `bounds`, in a canvas of `extent` pixels drawn in `grid`'s tiles.
    fn of(shape: &Rounded, bounds: IntRect, extent: IntRect, grid: Option<Grid>) -> Self {
        Self::of_shape(&Shape::ClipRRect(&shape.skia()), bounds, extent, grid)
    }

    /// `shape`, a clip `SkAAClip` lays, filled inside `bounds` as [`RoundedMask::of`] fills
    /// a rounded rect.
    #[allow(
        clippy::cast_sign_loss,
        reason = "runs lie inside the bounds, which are checked non-empty"
    )]
    fn of_shape(shape: &Shape<'_>, bounds: IntRect, extent: IntRect, grid: Option<Grid>) -> Self {
        let bounds = bounds.intersect(extent);
        if bounds.is_empty() {
            return Self {
                bounds,
                bytes: Arc::from([]),
                aliased: false,
            };
        }
        let mut runs: Vec<Run> = Vec::new();
        skia::fill(
            ((&mut runs, extent), extent),
            grid,
            bounds,
            bounds,
            SkiaMatrix::IDENTITY,
            shape,
            Rgba::BLACK,
        );
        let width = (bounds.right - bounds.left) as usize;
        let height = (bounds.bottom - bounds.top) as usize;
        let mut bytes = vec![0_u8; width * height];
        // The runs come in the pixels of the canvas, which start at its extent's corner.
        for run in runs {
            let y = i64::from(run.y) + i64::from(extent.top) - i64::from(bounds.top);
            let x = i64::from(run.x) + i64::from(extent.left) - i64::from(bounds.left);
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
            aliased: false,
        }
    }

    /// The clip this one and `other` make together, as `SkAAClip` intersects two: each
    /// pixel's coverages multiplied, over the pixels both hold.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "a byte times a byte over 255 is a byte"
    )]
    fn intersect(&self, other: &Self) -> Self {
        let bounds = self.bounds.intersect(other.bounds);
        let bytes: Vec<u8> = (bounds.top..bounds.bottom)
            .flat_map(|y| (bounds.left..bounds.right).map(move |x| (i64::from(x), i64::from(y))))
            .map(|(x, y)| {
                mul_div_255_round(u32::from(self.byte(x, y)), u32::from(other.byte(x, y))) as u8
            })
            .collect();
        Self {
            bounds,
            bytes: Arc::from(bytes),
            aliased: false,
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

    /// The first row of the clip cut to `area` when it is a rect of whole pixels once its empty
    /// rows and columns are trimmed: the pixels it covers at all form one rect, each fully
    /// covered. `SkAAClip::isRect` asks more: it compares the last row, which it keeps counted
    /// from the clip's top, with the bottom counted from the device's, so it finds a rect only
    /// where the clip starts on the device's first row.
    #[allow(
        clippy::cast_sign_loss,
        reason = "rows and columns lie inside the bounds"
    )]
    fn rect_top_in(&self, area: IntRect) -> Option<i32> {
        let area = area.intersect(self.bounds);
        if area.is_empty() {
            return None;
        }
        let width = (self.bounds.right - self.bounds.left) as usize;
        let (column, count) = (
            (area.left - self.bounds.left) as usize,
            area.width() as usize,
        );
        let (mut span, mut first, mut ended) = (None, None, false);
        for y in area.top..area.bottom {
            let start = (y - self.bounds.top) as usize * width + column;
            let row = &self.bytes[start..start + count];
            let Some(left) = row.iter().position(|&byte| byte != 0) else {
                ended |= span.is_some();
                continue;
            };
            let right = row.iter().rposition(|&byte| byte != 0).unwrap_or(left);
            let solid = row[left..=right].iter().all(|&byte| byte == u8::MAX);
            if ended || !solid || span.is_some_and(|seen| seen != (left, right)) {
                return None;
            }
            span = Some((left, right));
            first = first.or(Some(y));
        }
        first
    }

    /// [`RoundedMask::coverage`] of `count` pixels of row `y` from column `first` on, into
    /// `out`.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_possible_wrap,
        reason = "the columns read are clamped to the bounds"
    )]
    fn row(&self, y: i64, first: i64, count: usize, out: &mut Vec<f64>) {
        let IntRect {
            left,
            top,
            right,
            bottom,
        } = self.bounds;
        let end = first.saturating_add(count as i64);
        if y < i64::from(top) || y >= i64::from(bottom) {
            out.resize(out.len() + count, 0.0);
            return;
        }
        let (from, to) = (
            first.clamp(i64::from(left), i64::from(right)),
            end.clamp(i64::from(left), i64::from(right)),
        );
        if from >= to {
            out.resize(out.len() + count, 0.0);
            return;
        }
        let width = (right - left) as usize;
        let start = (y - i64::from(top)) as usize * width;
        let line = &self.bytes[start + (from - i64::from(left)) as usize..][..(to - from) as usize];
        out.resize(out.len() + (from - first) as usize, 0.0);
        out.extend(line.iter().map(|&byte| f64::from(byte) / 255.0));
        out.resize(out.len() + (end - to) as usize, 0.0);
    }
}

/// A blitter behind `SkAAClipBlitter` in the tiles where the rounded clip stays anti-aliased:
/// each run's coverage merged with the clip's under it (`SkMulDiv255Round`), and pairs of
/// pixels blitted as runs, as the wrapper has no `blitAntiH2` of its own. A mask stays a mask,
/// merged the same way. Where the clip, cut to a tile, is a rect of whole pixels, Skia makes it
/// a plain clip (`SkRasterClip` converts an `SkAAClip` that `isRect` to black and white), and
/// the runs pass as they are. A region clip (`SkRgnClipBlitter`) cuts the runs the same way,
/// but does not force Skia to gather them in runs.
struct AaClipped<'a, T> {
    target: &'a mut T,
    mask: &'a RoundedMask,
    /// Where the target's first pixel lies on the canvas.
    offset: (i32, i32),
    /// Whether the tile drawn now keeps the clip anti-aliased.
    soft: bool,
}

impl<T: Runs> Runs for AaClipped<'_, T> {
    fn force_rle(&self) -> bool {
        self.soft && !self.mask.aliased
    }

    fn enter_tile(&mut self, clip: IntRect, top: i32) {
        let (dx, dy) = self.offset;
        let clip = IntRect::new(
            clip.left + dx,
            clip.top + dy,
            clip.right + dx,
            clip.bottom + dy,
        );
        self.soft = self.mask.rect_top_in(clip) != Some(top + dy);
    }

    fn run(&mut self, y: u32, (start, end): (u32, u32), coverage: u8, blit: SkiaBlit) {
        if !self.soft {
            self.target.run(y, (start, end), coverage, blit);
            return;
        }
        let blit = match blit {
            SkiaBlit::Mask => SkiaBlit::Mask,
            SkiaBlit::Run | SkiaBlit::Pair => SkiaBlit::Run,
        };
        let (dx, dy) = (i64::from(self.offset.0), i64::from(self.offset.1));
        let merged = |x: u32| {
            let clip = self.mask.byte(i64::from(x) + dx, i64::from(y) + dy);
            mul_div_255_round(u32::from(coverage), u32::from(clip))
        };
        let mut x = start;
        while x < end {
            let alpha = merged(x);
            let next = (x + 1..end).find(|&at| merged(at) != alpha).unwrap_or(end);
            if alpha > 0 {
                #[allow(
                    clippy::cast_possible_truncation,
                    reason = "a product over 255 of bytes"
                )]
                self.target.run(y, (x, next), alpha as u8, blit);
            }
            x = next;
        }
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
    /// The grids of the layers [`Place::enter_tiles`] stepped out of, innermost last.
    outer_grids: Vec<Option<Grid>>,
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
            outer_grids: Vec::new(),
        }
    }

    /// Draws from now on in the tiles of a composited layer whose pixels are the canvas pixels
    /// `layer`, as `cc` rasters what such a layer holds, until [`Place::leave_tiles`].
    pub(crate) fn enter_tiles(&mut self, layer: IntRect) {
        self.outer_grids.push(self.grid);
        let tiles = self.grid.map_or(ChromeTiles::SOFTWARE, |grid| grid.tiles);
        let size = |from: i32, to: i32| u32::try_from(to - from).unwrap_or(0);
        self.grid = Some(Grid {
            offset: (-layer.left, -layer.top),
            layer: IntRect::from_size(size(layer.left, layer.right), size(layer.top, layer.bottom)),
            tiles,
        });
    }

    /// Draws again in the tiles it drew in before the last [`Place::enter_tiles`].
    pub(crate) fn leave_tiles(&mut self) {
        if let Some(grid) = self.outer_grids.pop() {
            self.grid = grid;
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

    /// Pushes a clip, merging an anti-aliased mask into the `SkAAClip` the shaped clips
    /// active so far make, as Skia intersects each anti-aliased clip into one.
    fn push_entry(&mut self, bounds: Area, shape: Option<ClipShape>) {
        let below = self.active().iter().rev().find(|entry| entry.shape.is_some());
        let merged = match (&shape, below) {
            (Some(ClipShape::Rounded(mask)), None) => Some(mask.clone()),
            (Some(ClipShape::Rounded(mask)), Some(below)) => below
                .merged
                .as_ref()
                .filter(|so_far| !so_far.aliased && !mask.aliased)
                .map(|so_far| so_far.intersect(mask)),
            (Some(ClipShape::Polygon(_)), _) => None,
            (None, below) => below.and_then(|below| below.merged.clone()),
        };
        self.clips.push(ClipEntry {
            bounds,
            shape,
            merged,
        });
    }

    pub(crate) fn push_clip(&mut self, area: Area) {
        let bounds = self.clip().intersect(area);
        self.push_entry(bounds, None);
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
        self.push_entry(bounds, shape);
    }

    /// The coverage `shape` would clip each pixel of `bounds` to, as `SkAAClip` lays it.
    pub(crate) fn clip_mask(&self, shape: &Rounded, bounds: IntRect) -> RoundedMask {
        RoundedMask::of(shape, bounds, self.extent(), self.grid)
    }

    /// The coverage the device path `path` would clip each pixel of `bounds` to, as
    /// `SkAAClip` lays it.
    pub(crate) fn path_mask(&self, path: &SkiaPath, bounds: IntRect) -> RoundedMask {
        RoundedMask::of_shape(&Shape::ClipPath(path), bounds, self.extent(), self.grid)
    }

    pub(crate) fn push_polygon_clip(&mut self, shape: Polygon) {
        let bounds = self.clip().intersect(shape.area());
        self.push_entry(bounds, Some(ClipShape::Polygon(shape)));
    }

    /// Clips to `area` as `SkRasterClip` does a rect clipped with anti-aliasing under a black
    /// and white clip: to its rounded sides when each lies within an eighth of a pixel of a
    /// whole one, else to the coverage `SkAAClip` gives the rect's path (`SkPath::Rect`).
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Skia maps the rect to device space in single precision"
    )]
    pub(crate) fn push_antialiased_clip(&mut self, area: Area) {
        let sides = [area.left, area.top, area.right, area.bottom].map(|side| side as f32);
        let nearly_integral = |side: f32| {
            let shifted = side + 0.125;
            shifted - shifted.floor() < 0.25
        };
        if sides.iter().all(|&side| nearly_integral(side)) {
            let [left, top, right, bottom] = sides.map(|side| f64::from((side + 0.5).floor()));
            self.push_clip(Area {
                left,
                top,
                right,
                bottom,
            });
            return;
        }
        let bounds = self.clip().intersect(area);
        let reach = |v: f64| v.clamp(-1.0e9, 1.0e9) as i32;
        let pixels = IntRect::new(
            reach(bounds.left.floor()),
            reach(bounds.top.floor()),
            reach(bounds.right.ceil()),
            reach(bounds.bottom.ceil()),
        );
        let [left, top, right, bottom] = sides;
        let path = SkiaPath::rect(left, top, right, bottom, 0);
        let mask = RoundedMask::of_shape(&Shape::ClipPath(&path), pixels, self.extent(), self.grid);
        self.push_entry(bounds, Some(ClipShape::Rounded(mask)));
    }

    /// Clips to the device path `path` as `SkRasterClip` clips to an anti-aliased path: to the
    /// coverage `SkAAClip` gives the path inside the clip so far.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "bounds are clamped before narrowing"
    )]
    pub(crate) fn push_path_clip(&mut self, path: &SkiaPath) {
        let bounds = self.clip().intersect(skia::path_area(path));
        let reach = |v: f64| v.clamp(-1.0e9, 1.0e9) as i32;
        let pixels = IntRect::new(
            reach(bounds.left.floor()),
            reach(bounds.top.floor()),
            reach(bounds.right.ceil()),
            reach(bounds.bottom.ceil()),
        );
        let mask = RoundedMask::of_shape(&Shape::ClipPath(path), pixels, self.extent(), self.grid);
        self.push_entry(bounds, Some(ClipShape::Rounded(mask)));
    }

    /// Clips to the coverage `bytes` gives each pixel of `pixels`, row by row: a clip
    /// `SkAAClip` has merged from several, which cuts what draws as one.
    pub(crate) fn push_coverage_clip(&mut self, pixels: IntRect, bytes: Vec<u8>) {
        let area = Area {
            left: f64::from(pixels.left),
            top: f64::from(pixels.top),
            right: f64::from(pixels.right),
            bottom: f64::from(pixels.bottom),
        };
        let mask = RoundedMask {
            bounds: pixels,
            bytes: Arc::from(bytes),
            aliased: false,
        };
        self.push_entry(self.clip().intersect(area), Some(ClipShape::Rounded(mask)));
    }

    /// Clips to the device polygon `points` as `SkRasterClip` clips to a path that is not
    /// anti-aliased: to the pixels `SkRegion::setPath` keeps, whole, inside the clip so far.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "bounds are clamped before narrowing, and runs lie inside them"
    )]
    pub(crate) fn push_aliased_clip(&mut self, points: &[SkiaPoint]) {
        let bounds = self.clip().intersect(skia::points_area(points));
        let reach = |v: f64| v.clamp(-1.0e9, 1.0e9) as i32;
        let pixels = IntRect::new(
            reach(bounds.left.floor()),
            reach(bounds.top.floor()),
            reach(bounds.right.ceil()),
            reach(bounds.bottom.ceil()),
        )
        .intersect(self.extent());
        let width = (pixels.right - pixels.left).max(0) as usize;
        let height = (pixels.bottom - pixels.top).max(0) as usize;
        let mut bytes = vec![0_u8; width * height];
        if !pixels.is_empty() {
            for (y, left, right) in SkiaRasterizer::aliased_polygon(points, pixels) {
                let row = (y - pixels.top) as usize * width;
                bytes[row + (left - pixels.left) as usize..row + (right - pixels.left) as usize]
                    .fill(255);
            }
        }
        let mask = RoundedMask {
            bounds: pixels,
            bytes: Arc::from(bytes),
            aliased: true,
        };
        self.push_entry(bounds, Some(ClipShape::Rounded(mask)));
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
    /// pixels `frame`, when the clip allows; false otherwise. Under one rounded clip it draws
    /// only `under_aa_clip`, through the blitter `SkAAClip` wraps around Skia's, for a target
    /// that blends each run where it lands.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "bounds are clamped to the clip"
    )]
    pub(crate) fn skia<T: Runs>(
        &self,
        (target, frame): (&mut T, IntRect),
        (shape, area): (&Shape<'_>, Area),
        color: Rgba,
        under_aa_clip: bool,
    ) -> bool {
        let reach = |v: f64| v.clamp(-1.0e9, 1.0e9) as i32;
        let bounds = IntRect::new(
            reach(area.left.floor()) - 1,
            reach(area.top.floor()) - 1,
            reach(area.right.ceil()) + 1,
            reach(area.bottom.ceil()) + 1,
        );
        let extent = self.extent();
        if let Some(clip) = self.pixel_clip() {
            let held = ((target, frame), extent);
            skia::fill(
                held,
                self.grid,
                clip,
                bounds,
                SkiaMatrix::IDENTITY,
                shape,
                color,
            );
            return true;
        }
        let Some((clip, mask)) = self.rounded_clip().filter(|_| under_aa_clip) else {
            return false;
        };
        let mut clipped = AaClipped {
            target,
            mask,
            offset: (frame.left, frame.top),
            soft: true,
        };
        let held = ((&mut clipped, frame), extent);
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

    /// The device clip as `SkAAClip` holds it when one rounded clip cuts what draws now inside
    /// plain whole-pixel clips: the bounds Skia scan converts in, and the clip's coverage.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "checked to be whole and in range"
    )]
    fn rounded_clip(&self) -> Option<(IntRect, &RoundedMask)> {
        let shaped = self.active().iter().rev().find(|entry| entry.shape.is_some())?;
        let mask = shaped.merged.as_ref()?;
        let whole = |area: Area| {
            [area.left, area.top, area.right, area.bottom]
                .iter()
                .all(|side| (side - side.round()).abs() < 1.0e-6 && side.abs() < 1.0e9)
        };
        let plain = self
            .active()
            .iter()
            .filter(|entry| entry.shape.is_none())
            .all(|entry| whole(entry.bounds));
        if !plain {
            return None;
        }
        let clip = self.clip();
        let side = |value: f64, out: fn(f64) -> f64| out(value) as i32;
        let clip = IntRect::new(
            side(clip.left, f64::floor),
            side(clip.top, f64::floor),
            side(clip.right, f64::ceil),
            side(clip.bottom, f64::ceil),
        )
        .intersect(mask.bounds);
        Some((clip, mask))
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
