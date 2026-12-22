//! Images drawn at another size the way Chrome's software raster draws them: reduced first to
//! the smallest mipmap level still at least as large as shown (sides halved rounding up), then
//! sampled bilinearly with sixteenths of a texel, stepping through the image in 32.32 fixed point.
//! A level is taken from Skia's own chain, built from premultiplied pixels by a 2×2 (or 3-tap on
//! odd sizes) box that rounds down, and resampled bilinearly in floats when its sides differ.

use std::sync::Arc;

use crate::render::web::vector::ChromeTiles;

use crate::render::web::draw::area::Area;
use crate::render::web::draw::color::Rgba;

use crate::render::web::draw::part::Part;
use crate::render::web::draw::pixmap::Pixmap;

/// Skia's premultiplication: each channel times alpha over 255, rounded.
fn premultiplied(color: Rgba) -> [u32; 4] {
    let alpha = u32::from(color.a);
    let scale = |channel: u8| {
        let product = u32::from(channel) * alpha + 128;
        (product + (product >> 8)) >> 8
    };
    [scale(color.r), scale(color.g), scale(color.b), alpha]
}

/// A premultiplied color back to straight bytes, rounded.
pub(crate) fn straight([r, g, b, a]: [u32; 4]) -> Rgba {
    let byte = |value: u32| u8::try_from(value.min(255)).unwrap_or(u8::MAX);
    match a {
        0 => Rgba::TRANSPARENT,
        255 => Rgba::new(byte(r), byte(g), byte(b), 255),
        _ => {
            let scale = |channel: u32| byte((channel * 255 + a / 2) / a);
            Rgba::new(scale(r), scale(g), scale(b), byte(a))
        }
    }
}

/// A side of `pixels` at mipmap `level`: halved that many times, rounding up.
fn level_side(pixels: u32, level: u32) -> u32 {
    let level = level.min(31);
    let side = (u64::from(pixels) + (1 << level) - 1) >> level;
    u32::try_from(side).unwrap_or(u32::MAX).max(1)
}

/// Mipmap `level` of `image` as Chrome's decode cache keeps it.
///
/// Its raster reads the picture from these pixels; other drawing (a GPU stretching it the rest
/// of the way) starts from the same ones.
#[must_use]
pub fn mipmap(image: &Arc<Pixmap>, level: u32) -> Arc<Pixmap> {
    reduced(image, level)
}

/// The mipmap level Chrome's raster reads a picture of `size` pixels shown at `shown` device
/// pixels from: 0 for the picture itself.
#[must_use]
pub fn mipmap_level(size: (u32, u32), shown: (f64, f64)) -> u32 {
    level(size, shown)
}

/// The mipmap level a picture of `size` pixels shown at `shown` device pixels is drawn from:
/// the last one whose next would be smaller than shown on either axis.
pub(crate) fn level(size: (u32, u32), shown: (f64, f64)) -> u32 {
    let target = (shown.0.ceil(), shown.1.ceil());
    let axis = |pixels: u32, level: u32| f64::from(level_side(pixels, level));
    let mut level = 0;
    while level < 31 {
        let next = (axis(size.0, level + 1), axis(size.1, level + 1));
        let current = (axis(size.0, level), axis(size.1, level));
        if next.0 < target.0 || next.1 < target.1 || current == (1.0, 1.0) {
            break;
        }
        level += 1;
    }
    level
}

/// The taps one destination sample reads along an axis of `length` source pixels: two even, a
/// 1-2-1 triple when the length is odd, one when it is a single pixel; as offsets and weights.
const fn taps(length: u32) -> (&'static [(u32, u32)], u32) {
    match length {
        1 => (&[(0, 1)], 0),
        _ if length % 2 == 1 => (&[(0, 1), (1, 2), (2, 1)], 2),
        _ => (&[(0, 1), (1, 1)], 1),
    }
}

/// The next mipmap level of `image`: half its size rounded down (at least one pixel), each
/// pixel the premultiplied sum of the taps it covers shifted down.
pub(crate) fn halved(image: &Pixmap) -> Pixmap {
    let (width, height) = ((image.width / 2).max(1), (image.height / 2).max(1));
    let (across, across_shift) = taps(image.width);
    let (down, down_shift) = taps(image.height);
    let shift = across_shift + down_shift;
    let premultiplied_rows: Vec<[u32; 4]> =
        image.pixels.iter().copied().map(premultiplied).collect();
    let at = |x: u32, y: u32| {
        let index = y as usize * image.width as usize + x as usize;
        premultiplied_rows.get(index).copied().unwrap_or_default()
    };
    let mut pixels = Vec::with_capacity(width as usize * height as usize);
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0_u32; 4];
            for &(dy, row_weight) in down {
                for &(dx, column_weight) in across {
                    let texel = at(2 * x + dx, 2 * y + dy);
                    for (total, channel) in sum.iter_mut().zip(texel) {
                        *total += channel * row_weight * column_weight;
                    }
                }
            }
            pixels.push(straight(sum.map(|total| total >> shift)));
        }
    }
    Pixmap {
        width,
        height,
        pixels,
    }
}

/// The level of Skia's own chain a picture scaled by `scale` is read from: the geometric mean of
/// the two scales as a level, half a level sharper, to the nearest.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a small level"
)]
fn chain_level(scale: (f32, f32)) -> u32 {
    let mean = (scale.0 * scale.1).sqrt();
    if !(mean > 0.0 && mean < 1.0) {
        return 0;
    }
    ((-mean.log2() - 0.5).max(0.0) + 0.5).floor() as u32
}

/// The picture Chrome keeps for `image` at mipmap `level`: the level of Skia's chain that
/// scaling to the level's sides reads, resampled onto those sides when they differ.
pub(crate) fn reduced(image: &Arc<Pixmap>, level: u32) -> Arc<Pixmap> {
    if level == 0 {
        return Arc::clone(image);
    }
    let size = (
        level_side(image.width, level),
        level_side(image.height, level),
    );
    let source = (image.width, image.height);
    let mut chain = Arc::clone(image);
    for _ in 0..chain_level((ratio(size.0, source.0), ratio(size.1, source.1))) {
        if (chain.width, chain.height) == (1, 1) {
            break;
        }
        chain = Arc::new(halved(&chain));
    }
    if (chain.width, chain.height) == size {
        chain
    } else {
        Arc::new(rescaled(&chain, source, size))
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "image sides stay far below 2^24"
)]
fn ratio(numerator: u32, denominator: u32) -> f32 {
    numerator as f32 / denominator as f32
}

/// The two texels each output pixel along an axis reads, and the weight of the second, as
/// Skia's float pipeline maps a picture of `source` pixels (read from a level of `texels`)
/// onto `out` pixels.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "positions inside the image, clamped to its texels"
)]
fn float_taps(texels: u32, source: u32, out: u32) -> Vec<(usize, usize, f32)> {
    let step = ratio(texels, source) * (1.0 / ratio(out, source));
    let last = texels.saturating_sub(1) as f32;
    let texel = |at: f32| at.floor().clamp(0.0, last) as usize;
    (0..out)
        .map(|index| {
            let center = (index as f32 + 0.5) * step;
            let far = center + 0.5;
            (texel(center - 0.5), texel(far), far - far.floor())
        })
        .collect()
}

/// `level` drawn onto `size` pixels as the whole `source` picture would be, by the bilinear
/// filter of Skia's float pipeline over premultiplied channels.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to a byte"
)]
#[allow(
    clippy::suboptimal_flops,
    reason = "each product rounds before the sum, as Skia's do"
)]
fn rescaled(level: &Pixmap, source: (u32, u32), size: (u32, u32)) -> Pixmap {
    let across = float_taps(level.width, source.0, size.0);
    let down = float_taps(level.height, source.1, size.1);
    let unit = |channel: u32| f32::from(u8::try_from(channel).unwrap_or(u8::MAX)) * (1.0 / 255.0);
    let texels: Vec<[f32; 4]> = level
        .pixels
        .iter()
        .map(|pixel| premultiplied(*pixel).map(unit))
        .collect();
    let width = level.width as usize;
    let mut pixels = Vec::with_capacity(size.0 as usize * size.1 as usize);
    for &(top, bottom, fy) in &down {
        for &(left, right, fx) in &across {
            let mut sum = [0.0_f32; 4];
            for (row, wy) in [(top, 1.0 - fy), (bottom, fy)] {
                for (column, wx) in [(left, 1.0 - fx), (right, fx)] {
                    let area = wx * wy;
                    let texel = texels[row * width + column];
                    for (total, channel) in sum.iter_mut().zip(texel) {
                        *total += area * channel;
                    }
                }
            }
            pixels.push(straight(
                sum.map(|total| (total.clamp(0.0, 1.0) * 255.0 + 0.5) as u32),
            ));
        }
    }
    Pixmap {
        width: size.0,
        height: size.1,
        pixels,
    }
}

/// The raster tiles a picture is sampled in.
///
/// Each has a texel of border all around: tile `k` owns the pixels from the one past its
/// border and is drawn from its origin. Positions are mapped from that origin, and a row of
/// samples steps from where it enters the tile.
///
/// A page's tiles are 256 pixels from its corner; `cc` fits the tiles of a composited layer
/// to it, from the layer's corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tiling {
    origin: (i32, i32),
    columns: ChromeTiles,
    rows: ChromeTiles,
}

impl Tiling {
    /// The page's tiles, from the canvas's corner.
    pub const PAGE: Self = Self {
        origin: (0, 0),
        columns: ChromeTiles::SOFTWARE,
        rows: ChromeTiles::SOFTWARE,
    };

    /// The page's tiles where `tiles` are the default ones, from the canvas's corner.
    #[must_use]
    pub const fn page(tiles: ChromeTiles) -> Self {
        Self {
            origin: (0, 0),
            columns: tiles,
            rows: tiles,
        }
    }

    /// The tiles of a composited layer `width` by `height` pixels whose corner is the canvas
    /// pixel `origin`, where `tiles` are the default ones.
    #[must_use]
    pub fn layer(tiles: ChromeTiles, origin: (i32, i32), width: f64, height: f64) -> Self {
        let (columns, rows) = tiles.in_layer(width, height);
        Self {
            origin,
            columns,
            rows,
        }
    }

    /// The origin of the tile that owns canvas column `x`.
    fn column(self, x: u32) -> i64 {
        let at = i64::from(x) - i64::from(self.origin.0);
        let local = i64::from(self.columns.local(clamped(at)));
        i64::from(x) - local
    }

    /// The origin of the tile that owns canvas row `y`.
    fn row(self, y: u32) -> i64 {
        let at = i64::from(y) - i64::from(self.origin.1);
        let local = i64::from(self.rows.local(clamped(at)));
        i64::from(y) - local
    }

    /// Whether canvas column `x` is the first a tile after the first owns.
    fn starts_column(self, x: u32) -> bool {
        self.columns
            .starts(clamped(i64::from(x) - i64::from(self.origin.0)))
    }
}

fn clamped(value: i64) -> i32 {
    i32::try_from(value.clamp(i64::from(i32::MIN), i64::from(i32::MAX))).unwrap_or(0)
}

/// Samples a run of a row steps through before its position is mapped again, as Skia's bitmap
/// shader maps each buffer of them.
const RUN: u32 = 127;

/// Where device pixels along one axis sample a picture drawn over `start..start + extent`
/// device pixels from `texels` texels.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Axis {
    start: f64,
    inverse: f32,
}

/// A device pixel's two texels along an axis and the sixteenths it takes from the second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tap {
    pub(crate) near: u32,
    pub(crate) far: u32,
    pub(crate) sixteenths: u32,
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "32.32 fixed point of a float, as the image sampler keeps it"
)]
fn fractional(value: f32) -> i64 {
    (f64::from(value) * 4_294_967_296.0) as i64
}

impl Axis {
    #[allow(
        clippy::cast_possible_truncation,
        reason = "device coordinates as floats"
    )]
    pub(crate) fn new(start: f64, extent: f64, texels: f32) -> Self {
        let scale = extent as f32 / texels;
        Self {
            start,
            inverse: 1.0 / scale,
        }
    }

    /// The 32.32 position of device pixel `device`'s center, less half a texel, mapped from
    /// the origin `tile` of the tile drawing it: the first of a row in that tile, which the
    /// others step from.
    pub(crate) fn origin(self, device: u32, tile: i64) -> i64 {
        self.origin_at(i64::from(device), tile)
    }

    /// [`Axis::origin`] for a device pixel left of the canvas.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "device coordinates stay far below 2^24"
    )]
    #[allow(
        clippy::suboptimal_flops,
        reason = "the product rounds before the sum, as Skia's does"
    )]
    pub(crate) fn origin_at(self, device: i64, tile: i64) -> i64 {
        let translate = -((self.start - tile as f64) as f32) * self.inverse;
        let point = ((device - tile) as f32 + 0.5) * self.inverse + translate;
        fractional(point).wrapping_sub(0x8000 << 16)
    }

    pub(crate) fn step(self) -> i64 {
        fractional(self.inverse)
    }
}

/// The taps of the 32.32 `position` along an axis whose last texel is `last`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to texels"
)]
pub(crate) fn tap(position: i64, last: i64) -> Tap {
    let fixed = position >> 16;
    let texel = |value: i64| {
        let value = value >> 16;
        (if value < 0 {
            0
        } else if value > last {
            last
        } else {
            value
        }) as u32
    };
    Tap {
        near: texel(fixed),
        far: texel(fixed + 0x1_0000),
        sixteenths: ((fixed >> 12) & 0xF) as u32,
    }
}

/// Where Chrome's raster samples a picture drawn over whole pixels.
///
/// The mipmap level, the canvas pixels `[left, top, right, bottom]` drawn, each row's 32.32
/// position down the level, and where each tile's run of samples starts across it (the column
/// and its position), each next sample `step` further.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sampled {
    pub level: Arc<Pixmap>,
    /// The sides positions are clamped to, and the texel of them `level` starts at: its own
    /// sides and none for a whole level, those of the level it is a [`Part`] of otherwise.
    pub size: (u32, u32),
    pub corner: (i32, i32),
    pub rect: [u32; 4],
    pub rows: Arc<[i64]>,
    pub columns: Arc<[(u32, i64)]>,
    pub step: i64,
}

impl Sampled {
    /// How `image` is sampled over `area`, on whole pixels, where it shows inside `target`,
    /// in the raster tiles of `tiling`, on a canvas whose first column is `edge`: a picture cut
    /// there goes on past it in Chrome's tile, which steps to the canvas from where the
    /// picture enters the tile.
    pub(crate) fn new(
        image: &Arc<Pixmap>,
        area: Area,
        target: Area,
        (tiling, edge): (Tiling, f64),
    ) -> Self {
        let shown = (area.right - area.left, area.bottom - area.top);
        let reduction = self::level((image.width, image.height), shown);
        let level = reduced(image, reduction);
        let source = (image.width, image.height);
        let axes = Self::axes(source, reduction, (level.width, level.height), area);
        Self::stepped(level, axes, area, target, (tiling, edge))
    }

    /// How the picture `part` holds some texels of is sampled, as [`Sampled::new`] samples a
    /// whole one: `part` is of the level drawing it over `area` reads.
    pub(crate) fn part(part: &Part, area: Area, target: Area, place: (Tiling, f64)) -> Self {
        let axes = Self::axes(part.source, part.level, part.size, area);
        let sampled = Self::stepped(Arc::clone(&part.pixels), axes, area, target, place);
        sampled.within(part.size, corner(part.corner))
    }

    const fn within(mut self, size: (u32, u32), corner: (i32, i32)) -> Self {
        self.size = size;
        self.corner = corner;
        self
    }

    /// Where the texels of a level of `side` texels of a `source` picture fall over `area`.
    fn axes(source: (u32, u32), reduction: u32, side: (u32, u32), area: Area) -> (Axis, Axis) {
        let shown = (area.right - area.left, area.bottom - area.top);
        let sprite = (f64::from(side.0), f64::from(side.1)) == shown;
        #[allow(
            clippy::cast_precision_loss,
            reason = "image sides stay far below 2^24"
        )]
        let extent = |source: u32, side: u32| {
            if reduction == 0 || sprite {
                side as f32
            } else {
                source as f32 * ratio(side, source)
            }
        };
        (
            Axis::new(area.left, shown.0, extent(source.0, side.0)),
            Axis::new(area.top, shown.1, extent(source.1, side.1)),
        )
    }

    /// How the texels `source` (`[left, top, right, bottom]`) of `image` are sampled over
    /// `area`, on whole pixels, as [`Sampled::new`] samples a whole picture: as Skia's raster
    /// draws a source rect, from the subset of whole texels holding it, which it reads clamped
    /// to that subset, mapping the rect onto `area` and then moving the map to the subset's
    /// corner.
    pub(crate) fn cut(
        image: &Arc<Pixmap>,
        source: [f32; 4],
        area: Area,
        target: Area,
        (tiling, edge): (Tiling, f64),
    ) -> Self {
        let (subset, corner) = subset(image, source);
        let (reduction, axes) = Self::cut_axes((subset.width, subset.height), corner, source, area, tiling);
        let level = reduced(&subset, reduction);
        Self::stepped(level, axes, area, target, (tiling, edge))
    }

    /// [`Sampled::cut`] of the picture `part` holds some texels of, at its own size: `None` where
    /// the subset is read from a smaller level, which only the whole picture gives.
    pub(crate) fn cut_part(
        part: &Part,
        source: [f32; 4],
        area: Area,
        target: Area,
        (tiling, edge): (Tiling, f64),
    ) -> Option<Self> {
        let [x0, y0, x1, y1] = subset_texels(part.size, source);
        let size = (x1 - x0, y1 - y0);
        let start = subset_corner([x0, y0, x1, y1]);
        let (reduction, axes) = Self::cut_axes(size, start, source, area, tiling);
        if reduction > 0 || part.level > 0 {
            return None;
        }
        let sampled = Self::stepped(Arc::clone(&part.pixels), axes, area, target, (tiling, edge));
        let (from, held) = (corner((x0, y0)), corner(part.corner));
        Some(sampled.within(size, (held.0 - from.0, held.1 - from.1)))
    }

    /// The level a subset of `size` texels from `corner` holding `source` is read from over `area`,
    /// and where the texels of that level fall.
    fn cut_axes(
        size: (u32, u32),
        corner: (f32, f32),
        [left, top, right, bottom]: [f32; 4],
        area: Area,
        tiling: Tiling,
    ) -> (u32, (Axis, Axis)) {
        let shown = (area.right - area.left, area.bottom - area.top);
        let reduction = subset_level(size, [left, top, right, bottom], area);
        let held = (level_side(size.0, reduction), level_side(size.1, reduction));
        #[allow(
            clippy::cast_possible_truncation,
            clippy::suboptimal_flops,
            reason = "Skia maps a source rect onto its destination in floats"
        )]
        // the map is built where the page records the draw, its layer's corner the origin, and
        // moved to the raster tile from there
        let axis = |(start, extent, base): (f64, f64, i32), (from, to, corner), side| {
            let base = f64::from(base);
            let scale = extent as f32 / (to - from);
            let moved = scale * corner + ((start - base) as f32 - from * scale);
            let texels = if reduction == 0 {
                to - from
            } else {
                (to - from) * side
            };
            Axis::new(base + f64::from(moved), extent, texels)
        };
        let (across, down) = ((left, right, corner.0), (top, bottom, corner.1));
        let origin = tiling.origin;
        let across = axis((area.left, shown.0, origin.0), across, ratio(held.0, size.0));
        let down = axis((area.top, shown.1, origin.1), down, ratio(held.1, size.1));
        (reduction, (across, down))
    }

    fn stepped(
        level: Arc<Pixmap>,
        (across, down): (Axis, Axis),
        area: Area,
        target: Area,
        (tiling, edge): (Tiling, f64),
    ) -> Self {
        let rect = [
            pixel(target.left.floor()),
            pixel(target.top.floor()),
            pixel(target.right.ceil()),
            pixel(target.bottom.ceil()),
        ];
        let [first, top, right, bottom] = rect;
        let rows = (top..bottom)
            .map(|y| down.origin(y, tiling.row(y)))
            .collect();
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a picture's whole-pixel edge"
        )]
        let left = area.left.clamp(-1.0e9, 1.0e9) as i64;
        let cut = f64::from(first) <= edge;
        let starts: Vec<u32> = std::iter::once(first)
            .chain((first.saturating_add(1)..right).filter(|&x| tiling.starts_column(x)))
            .collect();
        let mut columns = Vec::with_capacity(starts.len());
        for (index, &x) in starts.iter().enumerate() {
            let tile = tiling.column(x);
            let at = i64::from(x);
            let entered = tiling.starts_column(x) || (index == 0 && cut);
            let begin = if entered { left.max(tile).min(at) } else { at };
            let run = begin + (at - begin) / i64::from(RUN) * i64::from(RUN);
            let steps = at - run;
            columns.push((
                x,
                across
                    .origin_at(run, tile)
                    .wrapping_add(steps * across.step()),
            ));
            let end = i64::from(starts.get(index + 1).copied().unwrap_or(right));
            let runs = (1..)
                .map(|count| begin + count * i64::from(RUN))
                .take_while(|&run| run < end);
            for run in runs.filter(|&run| run > at) {
                columns.push((u32::try_from(run).unwrap_or(x), across.origin_at(run, tile)));
            }
        }
        Self {
            size: (level.width, level.height),
            corner: (0, 0),
            level,
            rect,
            rows,
            columns: Arc::from(columns),
            step: across.step(),
        }
    }

    /// `tap` counted in the texels `level` holds, which start at `corner`.
    #[allow(clippy::unused_self, reason = "reads as the sampler's own")]
    pub(crate) fn held(&self, tap: Tap, corner: i32) -> Tap {
        let from = |texel: u32| texel.saturating_sub_signed(corner);
        Tap {
            near: from(tap.near),
            far: from(tap.far),
            sixteenths: tap.sixteenths,
        }
    }

    /// Each premultiplied sample with the canvas pixel it lands on.
    pub(crate) fn each(&self, mut sample: impl FnMut(u32, u32, [u32; 4])) {
        let [left, top, right, bottom] = self.rect;
        let last = (i64::from(self.size.0) - 1, i64::from(self.size.1) - 1);
        for (y, &row) in (top..bottom).zip(self.rows.iter()) {
            let down = self.held(tap(row, last.1), self.corner.1);
            let mut next = 0;
            let mut position = 0;
            for x in left..right {
                if let Some(&(_, start)) = self.columns.get(next).filter(|(at, _)| *at == x) {
                    (position, next) = (start, next + 1);
                }
                let across = self.held(tap(position, last.0), self.corner.0);
                sample(x, y, filter(&self.level, across, down));
                position = position.wrapping_add(self.step);
            }
        }
    }
}

/// The whole texels `[left, top, right, bottom]` of a picture of `size` holding `source`: all of
/// them where it holds none.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "clamped to the image's sides, which stay far below 2^24"
)]
fn subset_texels(size: (u32, u32), [left, top, right, bottom]: [f32; 4]) -> [u32; 4] {
    let side = |value: f32, most: u32| value.clamp(0.0, most as f32) as u32;
    let (x0, y0) = (side(left.floor(), size.0), side(top.floor(), size.1));
    let (x1, y1) = (side(right.ceil(), size.0), side(bottom.ceil(), size.1));
    if x1 <= x0 || y1 <= y0 {
        return [0, 0, size.0, size.1];
    }
    [x0, y0, x1, y1]
}

/// The level the subset of `size` texels holding `source` is read from drawn over `area`.
fn subset_level(size: (u32, u32), [left, top, right, bottom]: [f32; 4], area: Area) -> u32 {
    let shown = (area.right - area.left, area.bottom - area.top);
    #[allow(
        clippy::cast_possible_truncation,
        reason = "device extents as floats"
    )]
    let scale = (
        shown.0 as f32 / (right - left),
        shown.1 as f32 / (bottom - top),
    );
    let whole = (
        f64::from(size.0) * f64::from(scale.0),
        f64::from(size.1) * f64::from(scale.1),
    );
    level(size, whole)
}

/// Whether the texels `source` of a picture of `size` are read from the picture itself drawn over
/// `area`, no smaller level: a [`Part`] of it then draws them.
pub(crate) fn cut_from_whole(size: (u32, u32), source: [f32; 4], area: Area) -> bool {
    let area = Area {
        left: area.left.round(),
        top: area.top.round(),
        right: area.right.round(),
        bottom: area.bottom.round(),
    };
    let [x0, y0, x1, y1] = subset_texels(size, source);
    subset_level((x1 - x0, y1 - y0), source, area) == 0
}

#[allow(
    clippy::cast_precision_loss,
    reason = "image sides stay far below 2^24"
)]
const fn subset_corner([x0, y0, ..]: [u32; 4]) -> (f32, f32) {
    (x0 as f32, y0 as f32)
}

fn corner((x, y): (u32, u32)) -> (i32, i32) {
    let side = |at: u32| i32::try_from(at).unwrap_or(i32::MAX);
    (side(x), side(y))
}

/// The whole texels of `image` holding `source`, as Skia's raster cuts a source rect out of a
/// bitmap before drawing it, and the subset's corner.
fn subset(image: &Arc<Pixmap>, source: [f32; 4]) -> (Arc<Pixmap>, (f32, f32)) {
    let texels @ [x0, y0, x1, y1] = subset_texels((image.width, image.height), source);
    if (x0, y0, x1, y1) == (0, 0, image.width, image.height) {
        return (Arc::clone(image), (0.0, 0.0));
    }
    let corner = subset_corner(texels);
    let width = image.width as usize;
    let pixels = (y0 as usize..y1 as usize)
        .flat_map(|y| {
            let row = y * width;
            image.pixels[row + x0 as usize..row + x1 as usize].iter().copied()
        })
        .collect();
    let cut = Pixmap {
        width: x1 - x0,
        height: y1 - y0,
        pixels,
    };
    (Arc::new(cut), corner)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "callers clamp first"
)]
fn pixel(value: f64) -> u32 {
    value as u32
}

/// The four texels around a sample blended with weights in 256ths, rounded down, premultiplied.
pub(crate) fn filter(image: &Pixmap, across: Tap, down: Tap) -> [u32; 4] {
    let at = |x: u32, y: u32| premultiplied(image.pixel(x, y).unwrap_or(Rgba::TRANSPARENT));
    let (x, y) = (across.sixteenths, down.sixteenths);
    let both = x * y;
    let corners = [
        (at(across.near, down.near), (16 - x) * (16 - y)),
        (at(across.far, down.near), 16 * x - both),
        (at(across.near, down.far), 16 * y - both),
        (at(across.far, down.far), both),
    ];
    let mut sum = [0_u32; 4];
    for (texel, weight) in corners {
        for (total, channel) in sum.iter_mut().zip(texel) {
            *total += channel * weight;
        }
    }
    sum.map(|total| total >> 8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bitmap(width: u32, height: u32, levels: &[u8]) -> Pixmap {
        let pixels = levels
            .iter()
            .map(|&level| Rgba::opaque(level, level, level))
            .collect();
        Pixmap {
            width,
            height,
            pixels,
        }
    }

    #[test]
    fn levels_stop_before_the_next_is_smaller_than_shown() {
        assert_eq!(level((720, 404), (360.0, 202.0)), 1);
        assert_eq!(level((720, 404), (361.0, 202.0)), 0);
        assert_eq!(level((360, 202), (120.0, 68.0)), 1);
        assert_eq!(level((1000, 1000), (200.0, 200.0)), 2);
        assert_eq!(level((8, 8), (16.0, 16.0)), 0);
        assert_eq!(level((4, 4), (0.5, 0.5)), 2);
    }

    #[test]
    fn level_sides_round_up() {
        assert_eq!(level((1024, 649), (510.0, 300.0)), 1);
        assert_eq!(level((649, 649), (163.0, 163.0)), 2);
        assert_eq!(level((1024, 649), (513.0, 300.0)), 0);
    }

    #[test]
    fn chain_levels_follow_the_mean_scale_less_half_a_level() {
        assert_eq!(chain_level((0.5, 0.5)), 1);
        assert_eq!(chain_level((0.5, 0.500_770_4)), 0);
        assert_eq!(chain_level((0.25, 0.251_155_6)), 1);
        assert_eq!(chain_level((0.125, 0.125)), 3);
        assert_eq!(chain_level((1.0, 1.0)), 0);
    }

    fn noise(width: u32, height: u32, seed: u32) -> Pixmap {
        let mut state = seed;
        let mut next = || {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            u8::try_from((state >> 16) & 255).unwrap()
        };
        let pixels = (0..width * height)
            .map(|_| Rgba::opaque(next(), next(), next()))
            .collect();
        Pixmap {
            width,
            height,
            pixels,
        }
    }

    #[test]
    fn levels_of_odd_sides_are_resampled_onto_the_rounded_up_size() {
        let odd = reduced(&Arc::new(noise(1024, 649, 1)), 1);
        assert_eq!((odd.width, odd.height), (512, 325));
        let even = Arc::new(noise(720, 404, 1));
        assert_eq!(*reduced(&even, 1), halved(&even));
    }

    fn drawn(image: Pixmap, left: f64, size: (f64, f64)) -> Vec<u8> {
        let area = Area {
            left,
            top: 3.0,
            right: left + size.0,
            bottom: 3.0 + size.1,
        };
        let mut out = Vec::new();
        Sampled::new(&Arc::new(image), area, area, (Tiling::PAGE, 0.0)).each(|_, _, color| {
            let color = straight(color);
            out.extend([color.r, color.g, color.b]);
        });
        out
    }

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len() / 2)
            .map(|at| u8::from_str_radix(&hex[2 * at..2 * at + 2], 16).unwrap())
            .collect()
    }

    fn assert_near(found: &[u8], chrome: &[u8], misses: usize) {
        assert_eq!(found.len(), chrome.len());
        let off: Vec<(usize, u8, u8)> = found
            .iter()
            .zip(chrome)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(at, (a, b))| (at, *a, *b))
            .collect();
        assert!(
            off.len() <= misses && off.iter().all(|(_, a, b)| a.abs_diff(*b) == 1),
            "{off:?}"
        );
    }

    #[test]
    fn levels_between_sizes_match_chrome() {
        let chrome = bytes(
            "943a80657e8082309b923fc18c5f756c9760679e807c8292878799a1a57f908e498d6283b37a9d783d6f6c\
             6ea4905b836985917fa55a62a99c7ca07e9093a19ea3504fb946d5a5bb819891837c617d397e4e5a927d75\
             787c8cb85079729f6a97797a2e4ea945adb58052a57a8f607094487f735866704e5e9557b2a37c95bb6261\
             7a55718e98a587737e7380846b765c8587669097a2a99db0877b8e72a5867f9a6666678732a36e649b9a84\
             3c74a564688b9e9b9082cb86686fa993608d997a74a7572e5562",
        );
        assert_near(&drawn(noise(23, 13, 7), 5.0, (11.0, 6.0)), &chrome, 2);
        let chrome = bytes(
            "928f8363797b726887827b797874907e7f86877a908277836593867783729f66899c73717d5ea9658a968e\
             7f88829381968a8095817a845c8998738596736578798085849972748c818b547a6b847594837f9b9d975b\
             83777087a68a6e7568937c74a0837d837b7e8590767e868b688f7f8b7b8b8b8c5e86797e9183759b7f5c7f\
             827d8b848f869572779b737a7b887a648e747171747e76836a7289735e93838c829886748a7f8b68846973\
             756b6482757f8a6f",
        );
        assert_near(&drawn(noise(40, 26, 9), 26.0, (10.0, 6.0)), &chrome, 1);
    }

    #[test]
    fn runs_of_samples_restart_every_127_pixels() {
        let image = Arc::new(noise(300, 1, 3));
        let area = Area {
            left: 0.0,
            top: 0.0,
            right: 200.0,
            bottom: 1.0,
        };
        let sampled = Sampled::new(&image, area, area, (Tiling::PAGE, 0.0));
        let axis = Axis::new(0.0, 200.0, 300.0);
        assert_eq!(
            sampled.columns.as_ref(),
            [(0, axis.origin(0, 0)), (127, axis.origin(127, 0))]
        );
    }

    #[test]
    fn halving_rounds_the_mean_down() {
        let halved = halved(&bitmap(2, 2, &[0, 255, 255, 0]));
        assert_eq!(halved.pixels, [Rgba::opaque(127, 127, 127)]);
    }

    #[test]
    fn odd_sizes_halve_through_one_two_one_taps() {
        let halved = halved(&bitmap(3, 2, &[0, 100, 200, 0, 100, 200]));
        assert_eq!((halved.width, halved.height), (1, 1));
        assert_eq!(halved.pixels, [Rgba::opaque(100, 100, 100)]);
    }

    #[test]
    fn halving_premultiplies_so_clear_pixels_add_no_color() {
        let image = Pixmap {
            width: 2,
            height: 1,
            pixels: vec![Rgba::new(255, 0, 0, 255), Rgba::TRANSPARENT],
        };
        assert_eq!(halved(&image).pixels, [Rgba::new(255, 0, 0, 127)]);
    }

    #[test]
    fn taps_step_in_sixteenths_of_a_texel() {
        let axis = Axis::new(0.0, 64.0, 8.0);
        let taps: Vec<Tap> = (0..4).map(|x| super::tap(axis.origin(x, 0), 7)).collect();
        let tap = |near, far, sixteenths| Tap {
            near,
            far,
            sixteenths,
        };
        assert_eq!(
            taps,
            [tap(0, 0, 9), tap(0, 0, 11), tap(0, 0, 13), tap(0, 0, 15)]
        );
        assert_eq!(super::tap(axis.origin(4, 0), 7), tap(0, 1, 1));
    }

    #[test]
    fn tiles_overlap_by_a_texel_of_border() {
        let page = Tiling::PAGE;
        assert_eq!(
            [0, 254, 255, 508, 509].map(|x| page.column(x)),
            [0, 0, 254, 254, 508]
        );
        let starts = [254, 255, 508, 509].map(|x| page.starts_column(x));
        assert_eq!(starts, [false, true, false, true]);
    }

    /// Chrome's CPU raster at two device pixels a CSS pixel, against its picture with the tile
    /// size forced to either.
    #[test]
    fn a_dense_displays_tiles_are_twice_as_large() {
        let page = Tiling::page(ChromeTiles::on_display(2.0));
        assert_eq!([0, 510, 511, 1021].map(|x| page.column(x)), [0, 0, 510, 1020]);
        assert_eq!([254, 255, 510, 511].map(|x| page.starts_column(x)), [false, false, false, true]);
        assert_eq!(Tiling::page(ChromeTiles::on_display(1.5)), Tiling::PAGE);
    }

    #[test]
    fn a_composited_layers_tiles_start_at_its_corner_and_fit_it() {
        let layer = Tiling::layer(ChromeTiles::SOFTWARE, (-24, 21), 2000.0, 700.0);
        assert_eq!([0, 230, 231].map(|x| layer.column(x)), [-24, -24, 230]);
        assert!(layer.starts_column(231));
        assert_eq!([21, 275, 276].map(|y| layer.row(y)), [21, 21, 275]);
        let short = Tiling::layer(ChromeTiles::SOFTWARE, (-24, 21), 2000.0, 200.0);
        assert_eq!(
            [486, 487].map(|x| short.column(x)),
            [-24, 486],
            "512 wide when short"
        );
        assert_eq!(short.row(220), 21, "one tile down");
        let small = Tiling::layer(ChromeTiles::SOFTWARE, (10, 10), 300.0, 200.0);
        assert!(!small.starts_column(265), "a small layer is one tile");
    }

    #[test]
    fn filtering_weighs_in_256ths_and_rounds_down() {
        let image = bitmap(2, 1, &[0, 255]);
        let down = Tap {
            near: 0,
            far: 0,
            sixteenths: 0,
        };
        let across = Tap {
            near: 0,
            far: 1,
            sixteenths: 3,
        };
        assert_eq!(filter(&image, across, down), [47, 47, 47, 255]);
    }
    /// A picture 307 texels tall laid 231 pixels tall from -58 and cut by a box from 7 to 108,
    /// as Chrome for Testing 150 draws it: rows alternately dark and light, so each pixel tells
    /// the sixteenths the raster took. Row 57 lands on a texel exactly only when the map is
    /// built on the source rect and moved to the subset's corner afterwards.
    #[test]
    fn a_cut_picture_maps_its_source_rect_then_moves_to_the_subset() {
        let levels: Vec<u8> = (0..307).map(|y| if y % 2 == 1 { 255 } else { 0 }).collect();
        let image = Arc::new(bitmap(1, 307, &levels));
        let scale = 307.0_f32 / 231.0;
        let top = 65.0 * scale;
        let source = [0.0, top, 1.0, top + 101.0 * scale];
        let area = Area {
            left: 0.0,
            top: 7.0,
            right: 1.0,
            bottom: 108.0,
        };
        let mut seen = Vec::new();
        Sampled::cut(&image, source, area, area, (Tiling::PAGE, 0.0))
            .each(|_, _, color| seen.push(color[0]));
        let chrome: [u32; 101] = [
            127, 31, 207, 127, 47, 207, 127, 47, 223, 127, 47, 223, 111, 47, 223, 111, 47,
            223, 111, 63, 223, 111, 63, 239, 111, 63, 239, 95, 63, 239, 95, 79, 239, 95,
            79, 239, 95, 79, 255, 95, 79, 255, 79, 79, 255, 79, 95, 255, 79, 95, 255,
            79, 95, 239, 79, 95, 239, 63, 95, 239, 63, 111, 239, 63, 111, 223, 63, 111,
            223, 63, 111, 223, 47, 111, 223, 47, 127, 223, 47, 127, 207, 47, 127, 207, 31,
            127, 207, 31, 127, 207, 31, 143, 207, 31, 143, 191, 31, 143, 191, 15, 143,
        ];
        assert_eq!(seen, chrome);
    }
}
