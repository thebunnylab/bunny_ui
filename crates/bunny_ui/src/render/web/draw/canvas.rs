use std::cmp::Ordering;

use crate::render::web::draw::area::Area;
use crate::render::web::draw::color::{
    Rgba, bitmap_over, blit_shadow, blit_solid, bytes, clipped, coverage_byte, lay_pixel,
    mul_div_255_round, pipeline_over, premultiplied, straight, write_full,
};
use crate::render::web::draw::coverage::Coverage as GlyphMask;
use crate::render::web::draw::lowered::{Op, layer_frame};
use crate::render::web::draw::command::Sampling;
use crate::render::web::draw::part::Part;
use crate::render::web::draw::pixmap::Pixmap;
use crate::render::web::draw::place::Place;
use crate::render::web::draw::plane::Plane;
use std::sync::Arc;

use crate::render::web::draw::miter;
use crate::render::web::draw::place::RoundedMask;
use crate::render::web::draw::resample::{Sampled, Tiling};
use crate::render::web::draw::shadow::{ByteMask, mul_div_255};
use crate::render::web::draw::shapes::{Mask, Polygon, Rounded, box_pass, box_radii};
use crate::render::web::draw::skia::{self, Grid, Paint, Runs, Shape};
use crate::render::web::vector::{
    ChromeTiles, FillRule, IntRect, SkiaFigure, SkiaMatrix, SkiaPath, SkiaPoint, SkiaRasterizer, SkiaVerb, Span,
};

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "callers clamp to the bitmap first"
)]
fn pixel(value: f64) -> u32 {
    value as u32
}

fn overlap(low: f64, high: f64, pixel: u32) -> f64 {
    let start = f64::from(pixel);
    (high.min(start + 1.0) - low.max(start)).clamp(0.0, 1.0)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to 0..=255"
)]
fn channel(value: f64) -> u8 {
    value.round().clamp(0.0, 255.0) as u8
}

fn bilinear(image: &Pixmap, x: f64, y: f64) -> Rgba {
    let (left, top) = (pixel(x.floor()), pixel(y.floor()));
    let (right, bottom) = (
        (left + 1).min(image.width - 1),
        (top + 1).min(image.height - 1),
    );
    let texel = |column: u32, row: u32| image.pixel(column, row).unwrap_or(Rgba::TRANSPARENT);
    let texels = [
        texel(left, top),
        texel(right, top),
        texel(left, bottom),
        texel(right, bottom),
    ];
    weighed(texels, (x - x.floor(), y - y.floor()))
}

/// The bilinear mean of `texels` (top left, top right, bottom left, bottom right) weighed by their
/// alpha, `across` and `down` the sample's place between them.
fn weighed(texels: [Rgba; 4], (across, down): (f64, f64)) -> Rgba {
    if !across.is_nan()
        && !down.is_nan()
        && let Some(same) = alike(&texels)
    {
        return same;
    }
    mean(texels, (across, down))
}

/// The weighed mean [`weighed`] stands for, always worked out.
fn mean(texels: [Rgba; 4], (across, down): (f64, f64)) -> Rgba {
    let weights = [
        (1.0 - across) * (1.0 - down),
        across * (1.0 - down),
        (1.0 - across) * down,
        across * down,
    ];
    let mut sum = [0.0_f64; 4];
    for (color, weight) in texels.into_iter().zip(weights) {
        let alpha = ALPHA_FRACTIONS[usize::from(color.a)] * weight;
        sum[0] = f64::from(color.r).mul_add(alpha, sum[0]);
        sum[1] = f64::from(color.g).mul_add(alpha, sum[1]);
        sum[2] = f64::from(color.b).mul_add(alpha, sum[2]);
        sum[3] += alpha;
    }
    if sum[3] <= 0.0 {
        return Rgba::TRANSPARENT;
    }
    Rgba::new(
        channel(sum[0] / sum[3]),
        channel(sum[1] / sum[3]),
        channel(sum[2] / sum[3]),
        channel(sum[3] * 255.0),
    )
}

/// An image stretched a row at a time by the same columns, many pixels between two of its texels:
/// what [`bilinear`] makes of each, worked out side by side where every texel is opaque.
struct Stretch<'i> {
    image: &'i Pixmap,
    /// Where each column samples the image.
    columns: Vec<f64>,
    /// The texel left of each column's sample, and how far past it the sample lies.
    lefts: Vec<u32>,
    across: Vec<f64>,
    /// `across` as [`Stretch::fill`] first works with it, and how far past the row above the
    /// row taken lies.
    near: Vec<f32>,
    down: f32,
    /// Whether every texel of each row is opaque, once asked.
    opaque: Vec<Option<bool>>,
    rows: (u32, u32),
    /// The weights of the four texels of each column, top left, top right, bottom left and
    /// bottom right, and their sum.
    weights: [Vec<f64>; 5],
}

impl<'i> Stretch<'i> {
    fn new(image: &'i Pixmap, columns: impl Iterator<Item = f64>) -> Self {
        let columns: Vec<f64> = columns.collect();
        let lefts = columns.iter().map(|x| pixel(x.floor())).collect();
        let across = columns.iter().map(|x| x - x.floor()).collect();
        Self {
            columns,
            ..Self::between(image, lefts, across)
        }
    }

    /// Columns that lie `across` past the texels `lefts`.
    #[allow(clippy::cast_possible_truncation, reason = "told near enough")]
    fn between(image: &'i Pixmap, lefts: Vec<u32>, across: Vec<f64>) -> Self {
        let many = lefts.len();
        Self {
            image,
            lefts,
            near: across.iter().map(|x| *x as f32).collect(),
            down: 0.0,
            across,
            columns: Vec::new(),
            opaque: vec![None; image.height as usize],
            rows: (0, 0),
            weights: std::array::from_fn(|_| vec![0.0; many]),
        }
    }

    fn texels(&self, row: u32) -> &'i [Rgba] {
        let width = self.image.width as usize;
        &self.image.pixels[row as usize * width..(row as usize + 1) * width]
    }

    /// Takes the samples at `y` of the image; whether they lie between opaque texels.
    fn opaque_row(&mut self, y: f64) -> bool {
        if y.is_nan() || self.across.iter().any(|x| x.is_nan()) {
            return false;
        }
        self.opaque_between(pixel(y.floor()), y - y.floor())
    }

    /// Takes the samples `down` past the row `top` of the image; whether they lie between
    /// opaque texels.
    #[allow(clippy::cast_possible_truncation, reason = "told near enough")]
    fn opaque_between(&mut self, top: u32, down: f64) -> bool {
        self.rows = (top, (top + 1).min(self.image.height - 1));
        self.down = down as f32;
        let opaque = [self.rows.0, self.rows.1].into_iter().all(|row| {
            self.opaque[row as usize].unwrap_or_else(|| {
                let opaque = self.texels(row).iter().all(|texel| texel.a == u8::MAX);
                self.opaque[row as usize] = Some(opaque);
                opaque
            })
        });
        if !opaque {
            return false;
        }
        let [first, second, third, fourth, sums] = &mut self.weights;
        let weights = first.iter_mut().zip(second).zip(third).zip(fourth).zip(sums);
        for ((((first, second), third), (fourth, sum)), across) in weights
            .map(|(((pair, third), fourth), sum)| ((pair, third), (fourth, sum)))
            .zip(&self.across)
        {
            *first = (1.0 - across) * (1.0 - down);
            *second = across * (1.0 - down);
            *third = (1.0 - across) * down;
            *fourth = across * down;
            *sum = *first + *second + *third + *fourth;
        }
        true
    }

    /// Writes the columns `within` of the row taken last to `out`: each worked out in short
    /// floats, and again in long ones where those leave the rounding open.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "means of bytes"
    )]
    fn fill(&self, within: std::ops::Range<usize>, out: &mut [Rgba]) {
        /// Pixels worked out at a time.
        const LANES: usize = 8;
        /// More than short floats stray by on means of bytes.
        const CLOSE: f32 = 1.0 / 1024.0;
        let (top, bottom) = (self.texels(self.rows.0), self.texels(self.rows.1));
        let mut at = within.start;
        while at < within.end {
            let left = self.lefts[at];
            let end = at
                + self.lefts[at..within.end]
                    .iter()
                    .position(|other| *other != left)
                    .unwrap_or(within.end - at);
            let right = (left + 1).min(self.image.width - 1) as usize;
            let left = left as usize;
            let texels = [top[left], top[right], bottom[left], bottom[right]];
            let line = &mut out[at - within.start..end - within.start];
            if let Some(same) = alike(&texels) {
                line.fill(same);
                at = end;
                continue;
            }
            let channels = [|texel: Rgba| texel.r, |texel: Rgba| texel.g, |texel: Rgba| texel.b]
                .map(|of| texels.map(|texel| f64::from(of(texel))));
            let short = channels.map(|texels| texels.map(|texel| texel as f32));
            for (index, line) in line.chunks_mut(LANES).enumerate() {
                let from = at + index * LANES;
                let ahead = self.near[from..].first_chunk::<LANES>();
                if let Some(across) = ahead {
                    let mut open = false;
                    let mixed = short.map(|[first, second, third, fourth]| {
                        // the line from the mean at the texel left to the one at the right
                        let left = (third - first).mul_add(self.down, first);
                        let slope = (fourth - second).mul_add(self.down, second) - left;
                        let mut mixed = [0_u8; LANES];
                        for (across, mixed) in across.iter().zip(&mut mixed) {
                            let value = slope.mul_add(*across, left + 0.5);
                            let floor = value.floor();
                            open |= !(CLOSE..=1.0 - CLOSE).contains(&(value - floor));
                            *mixed = floor as u8;
                        }
                        mixed
                    });
                    if !open {
                        for (lane, pixel) in line.iter_mut().enumerate() {
                            *pixel = Rgba::opaque(mixed[0][lane], mixed[1][lane], mixed[2][lane]);
                        }
                        continue;
                    }
                }
                let mut weights = [[0.0_f64; LANES]; 5];
                for (lanes, held) in weights.iter_mut().zip(&self.weights) {
                    lanes[..line.len()].copy_from_slice(&held[from..from + line.len()]);
                }
                // past the line's end, no division by nothing
                weights[4][line.len()..].fill(1.0);
                let mixed = channels.map(|[first, second, third, fourth]| {
                    let mut mixed = [0_u8; LANES];
                    for (lane, mixed) in mixed.iter_mut().enumerate() {
                        let sum = first.mul_add(weights[0][lane], 0.0);
                        let sum = second.mul_add(weights[1][lane], sum);
                        let sum = third.mul_add(weights[2][lane], sum);
                        let sum = fourth.mul_add(weights[3][lane], sum);
                        *mixed = channel(sum / weights[4][lane]);
                    }
                    mixed
                });
                for (lane, pixel) in line.iter_mut().enumerate() {
                    *pixel = Rgba::opaque(mixed[0][lane], mixed[1][lane], mixed[2][lane]);
                }
            }
            at = end;
        }
    }
}

/// `image` at half its size, rounded down, each pixel the mean of the two by two it covers
/// weighed by their alpha; an odd last row or column is left out.
fn halved_smoothly(image: &Pixmap) -> Pixmap {
    let (width, height) = ((image.width / 2).max(1), (image.height / 2).max(1));
    let mut pixels = Vec::with_capacity(width as usize * height as usize);
    for y in 0..height {
        let rows = [
            (2 * y).min(image.height - 1),
            (2 * y + 1).min(image.height - 1),
        ];
        for x in 0..width {
            let columns = [
                (2 * x).min(image.width - 1),
                (2 * x + 1).min(image.width - 1),
            ];
            let mut sum = [0_u32; 4];
            for row in rows {
                for column in columns {
                    let color = image.pixel(column, row).unwrap_or(Rgba::TRANSPARENT);
                    let alpha = u32::from(color.a);
                    sum[0] += u32::from(color.r) * alpha;
                    sum[1] += u32::from(color.g) * alpha;
                    sum[2] += u32::from(color.b) * alpha;
                    sum[3] += alpha;
                }
            }
            if sum[3] == 0 {
                pixels.push(Rgba::TRANSPARENT);
                continue;
            }
            #[allow(clippy::cast_possible_truncation, reason = "means of bytes")]
            let mean = |total: u32| ((total + sum[3] / 2) / sum[3]) as u8;
            #[allow(clippy::cast_possible_truncation, reason = "a mean of bytes")]
            let alpha = ((sum[3] + 2) / 4) as u8;
            pixels.push(Rgba::new(mean(sum[0]), mean(sum[1]), mean(sum[2]), alpha));
        }
    }
    Pixmap {
        width,
        height,
        pixels,
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "texel indices are checked against the image before use"
)]
fn sample(image: Texels<'_>, u: f64, v: f64) -> Rgba {
    let (left, top) = (u.floor(), v.floor());
    let (across, down) = (u - left, v - top);
    let (ox, oy) = image.origin;
    let texel = |column: f64, row: f64| {
        if column < 0.0 || row < 0.0 {
            return Rgba::TRANSPARENT;
        }
        let (Some(column), Some(row)) = (
            (column as u32).checked_sub(ox),
            (row as u32).checked_sub(oy),
        ) else {
            return Rgba::TRANSPARENT;
        };
        image.pixels.pixel(column, row).unwrap_or(Rgba::TRANSPARENT)
    };
    let texels = [
        texel(left, top),
        texel(left + 1.0, top),
        texel(left, top + 1.0),
        texel(left + 1.0, top + 1.0),
    ];
    weighed(texels, (across, down))
}

/// An image a group drew apart: the pixels it holds, the texel the first of them is, and how
/// many texels the whole image has across and down; texels it does not hold are clear.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Texels<'a> {
    pub(crate) pixels: &'a Pixmap,
    pub(crate) origin: (u32, u32),
    pub(crate) size: (u32, u32),
}

impl<'a> Texels<'a> {
    pub(crate) const fn whole(pixels: &'a Pixmap) -> Self {
        Self {
            pixels,
            origin: (0, 0),
            size: (pixels.width, pixels.height),
        }
    }
}

/// What a bilinear sample of `texels` comes to without weighing them, when that is sure: nothing
/// when none has alpha, and the texel when all four are the one color. The weights are never
/// negative and sum to one, so the weighed mean lands within 1e-12 of that color's bytes and
/// rounds to them.
fn alike(texels: &[Rgba; 4]) -> Option<Rgba> {
    if texels.iter().all(|texel| texel.a == 0) {
        return Some(Rgba::TRANSPARENT);
    }
    let [first, rest @ ..] = texels;
    rest.iter().all(|texel| texel == first).then_some(*first)
}

/// `pixels` of a layer laid on `targets` at an `opacity` short of whole, as [`lay_pixel`] lays
/// each, many side by side; a clear one leaves what is under it.
fn lay_faded(targets: &mut [Rgba], pixels: &[Rgba], opacity: u8) {
    use crate::render::web::draw::color::{blend_argb32, bytes, pixel};
    let runs = targets.chunks_mut(CLEAR_RUN).zip(pixels.chunks(CLEAR_RUN));
    for (targets, pixels) in runs.filter(|(_, pixels)| !is_clear(pixels)) {
        for (target, over) in targets.iter_mut().zip(pixels) {
            *target = pixel(blend_argb32(bytes(*over), bytes(*target), opacity));
        }
    }
}

/// `pixels` of a layer laid on `targets` at `opacity`, the last blend worked out handed on.
fn lay(
    targets: &mut [Rgba],
    pixels: &[Rgba],
    opacity: u8,
    mut last: Option<(Rgba, Rgba, Rgba)>,
) -> Option<(Rgba, Rgba, Rgba)> {
    if opacity < 255 {
        lay_faded(targets, pixels, opacity);
        return last;
    }
    let runs = targets.chunks_mut(CLEAR_RUN).zip(pixels.chunks(CLEAR_RUN));
    for (targets, pixels) in runs.filter(|(_, pixels)| !is_clear(pixels)) {
        for (target, pixel) in targets.iter_mut().zip(pixels) {
            if pixel.a == 0 {
                continue;
            }
            if opacity == 255 && pixel.a == 255 {
                *target = *pixel;
                continue;
            }
            let blended = match last {
                Some((under, over, blended)) if under == *target && over == *pixel => blended,
                _ => lay_pixel(*target, *pixel, opacity),
            };
            last = Some((*target, *pixel, blended));
            *target = blended;
        }
    }
    last
}

/// Lays premultiplied `pixels` over `targets` at `opacity` through a clip's `coverage` of
/// each, as Skia draws a saved layer back through an anti-aliased clip: whole pixels of an
/// opaque layer as [`lay`] does, of a translucent one faded and laid source-over in the raster
/// pipeline's 8-bit lanes, and those the clip covers in part as the bitmap shader blitter
/// blends a span.
fn lay_clipped(targets: &mut [Rgba], pixels: &[Rgba], opacity: u8, coverage: &[f64]) {
    let scale = u32::from(opacity) + 1;
    for ((target, pixel), &covered) in targets.iter_mut().zip(pixels).zip(coverage) {
        let covered = coverage_byte(covered);
        if pixel.a == 0 || covered == 0 {
            continue;
        }
        if covered == u8::MAX && opacity == u8::MAX {
            *target = lay_pixel(*target, *pixel, opacity);
            continue;
        }
        if covered == u8::MAX {
            #[allow(
                clippy::cast_possible_truncation,
                reason = "a byte times a byte over 255"
            )]
            let faded = bytes(*pixel)
                .map(|channel| mul_div_255_round(u32::from(channel), u32::from(opacity)) as u8);
            *target = super::color::pixel(pipeline_over(faded, bytes(*target), u8::MAX));
            continue;
        }
        let texel = bytes(*pixel);
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a byte scaled by at most 256, shifted back to a byte"
        )]
        let texel = if opacity == u8::MAX {
            texel
        } else {
            texel.map(|channel| ((u32::from(channel) * scale) >> 8) as u8)
        };
        *target = super::color::pixel(bitmap_over(texel, bytes(*target), covered));
    }
}

/// A picture's `area` snapped to whole pixels, and where it shows inside `clip`; `None` when
/// it shows nowhere.
pub(crate) fn image_target(image: &Pixmap, area: Area, clip: Area) -> Option<(Area, Area)> {
    let area = Area {
        left: area.left.round(),
        top: area.top.round(),
        right: area.right.round(),
        bottom: area.bottom.round(),
    };
    let target = area.intersect(clip);
    (!target.is_empty() && image.width > 0 && image.height > 0).then_some((area, target))
}

/// Turns premultiplied pixels straight.
fn unpremultiply(pixmap: &mut Pixmap) {
    for pixel in &mut pixmap.pixels {
        if pixel.a != 255 && pixel.a != 0 {
            *pixel = straight(bytes(*pixel));
        }
    }
}

/// Pixels checked at once for having no alpha at all.
pub(crate) const CLEAR_RUN: usize = 16;

/// Whether no pixel of `pixels` has alpha: or-ed together, so that it runs a vector at a time.
pub(crate) fn is_clear(pixels: &[Rgba]) -> bool {
    pixels.iter().fold(0, |alpha, pixel| alpha | pixel.a) == 0
}

/// Layer pixels a thread keeps for the next layer, at most.
const SPARE_PIXELS: usize = 2 << 20;

thread_local! {
    static SPARE: std::cell::RefCell<Vec<Vec<Rgba>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A clear layer `width` by `height`, in pixels an earlier layer on this thread let go when
/// there are some.
fn spare_layer(width: u32, height: u32) -> Pixmap {
    let size = width as usize * height as usize;
    let kept = SPARE.with(|spare| spare.borrow_mut().pop());
    let Some(mut pixels) = kept.filter(|pixels| pixels.capacity() >= size) else {
        return Pixmap::new(width, height);
    };
    pixels.clear();
    pixels.resize(size, Rgba::TRANSPARENT);
    Pixmap {
        width,
        height,
        pixels,
    }
}

/// Keeps a finished layer's pixels for the next layer this thread opens.
fn keep_layer(layer: Pixmap) {
    if layer.pixels.capacity() > SPARE_PIXELS {
        return;
    }
    SPARE.with(|spare| {
        let mut spare = spare.borrow_mut();
        if spare.len() < 2 {
            spare.push(layer.pixels);
        }
    });
}

/// Each alpha byte over 255, as `f64::from(alpha) / 255.0` gives it.
const ALPHA_FRACTIONS: [f64; 256] = {
    let mut fractions = [0.0; 256];
    let mut alpha = 0;
    while alpha < 256 {
        #[allow(clippy::cast_precision_loss, reason = "a byte")]
        let value = alpha as f64;
        fractions[alpha] = value / 255.0;
        alpha += 1;
    }
    fractions
};

fn byte(value: f64) -> u8 {
    channel(value)
}

fn clip_overlap(clip: Area, x: u32, y: u32) -> f64 {
    overlap(clip.left, clip.right, x) * overlap(clip.top, clip.bottom, y)
}

pub(crate) struct ShadowMask(pub(crate) Mask);

/// The premultiplied color of a shadow and its alpha.
pub(crate) fn shadow_paint(color: Rgba) -> ([u32; 3], u32) {
    let alpha = u32::from(color.a);
    (
        [color.r, color.g, color.b].map(|c| mul_div_255(u32::from(c), alpha)),
        alpha,
    )
}

/// Rows of a shadow's coverage: from column `first` of row `y`, a byte per pixel.
pub(crate) trait ShadowRows {
    fn row(&mut self, y: u32, first: u32, coverage: &[u8]);

    /// Whether a row may come in parts, leaving out pixels of no coverage between them.
    fn in_parts(&self) -> bool {
        false
    }
}

/// A shadow blitted into a canvas's pixels, the last blit worked out handed on.
struct ShadowBlit<'a> {
    frame: &'a mut Frame,
    paint: ([u32; 3], u32),
    last: Option<(u8, Rgba, Rgba)>,
}

impl ShadowRows for ShadowBlit<'_> {
    fn in_parts(&self) -> bool {
        true
    }

    fn row(&mut self, y: u32, first: u32, coverage: &[u8]) {
        let (color, alpha) = self.paint;
        let (right, bottom) = self.frame.end();
        if y < self.frame.top || y >= bottom {
            return;
        }
        let count = u32::try_from(coverage.len()).unwrap_or(u32::MAX);
        let (from, to) = (
            first.max(self.frame.left),
            first.saturating_add(count).min(right),
        );
        if from >= to {
            return;
        }
        let coverage = &coverage[(from - first) as usize..(to - first) as usize];
        for (pixel, &coverage) in self.frame.row_mut(y, from, to).iter_mut().zip(coverage) {
            if coverage == 0 {
                continue;
            }
            let mixed = match self.last {
                Some((was, below, mixed)) if was == coverage && below == *pixel => mixed,
                _ => blit_shadow(color, alpha, coverage, *pixel),
            };
            self.last = Some((coverage, *pixel, mixed));
            *pixel = mixed;
        }
    }
}

/// The coverage a blurred shadow `mask` blits with, its pixels `shift` past the canvas's, cut
/// by the clip of `place` and by the element `cut` as `keep_inside` asks, row by row into
/// `rows`; a pixel's coverage is the mask's byte merged with what the clip and the element
/// leave of it. Rows wholly inside a plain clip and the canvas pixels `frame` leave out the
/// solid middle of an outer shadow's element.
#[allow(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "mask sizes are far below i64::MAX, and the drawn span lies inside the mask"
)]
pub(crate) fn shadow_rows<R: ShadowRows>(
    place: &Place,
    frame: IntRect,
    (mask, shift): (&ByteMask, (i64, i64)),
    cut: Option<(&Rounded, bool)>,
    rows: &mut R,
) {
    let clip = place.clip();
    let shaped = place.shaped();
    let side = |value: f64| value.clamp(-1.0e15, 1.0e15) as i64;
    let (left, top) = (mask.left - shift.0, mask.top - shift.1);
    let width = i64::try_from(mask.width).unwrap_or(i64::MAX);
    let first = left.max(side(clip.left.floor())).max(0);
    let last = (left + width)
        .min(side(clip.right.ceil()))
        .min(i64::from(u32::MAX));
    let height = i64::try_from(mask.height).unwrap_or(i64::MAX);
    let above = top.max(side(clip.top.floor())).max(0);
    let below = (top + height)
        .min(side(clip.bottom.ceil()))
        .min(i64::from(u32::MAX));
    if first >= last || above >= below {
        return;
    }
    let (skip, count) = ((first - left) as usize, (last - first) as usize);
    let whole = (side(clip.left.ceil()), side(clip.right.floor()));
    let inner = !shaped
        && whole.0 <= first
        && last <= whole.1
        && first >= i64::from(frame.left)
        && last <= i64::from(frame.right);
    let cutting = cut.map(|(shape, keep_inside)| {
        (
            crate::render::web::draw::shade::cut_coverage(
                shape,
                [first, above, last, below],
                (keep_inside, place.grid),
            ),
            keep_inside,
        )
    });
    let mut merged = vec![0; count];
    let mut clips = Vec::new();
    let lines = mask
        .alpha
        .chunks_exact(mask.width.max(1))
        .skip((above - top) as usize);
    for (y, line) in (above..below).zip(lines) {
        let row = (y - above) as usize;
        let cuts = cutting
            .as_ref()
            .map(|(cover, keep)| (&cover.alpha[row * count..][..count], *keep));
        let Ok(y) = u32::try_from(y) else {
            continue;
        };
        let vertical = overlap(clip.top, clip.bottom, y);
        if vertical <= 0.0 {
            continue;
        }
        let line = &line[skip..skip + count];
        if line.iter().all(|&coverage| coverage == 0) {
            continue;
        }
        merged.fill(0);
        if inner && vertical >= 1.0 {
            if i64::from(y) >= i64::from(frame.top) && i64::from(y) < i64::from(frame.bottom) {
                match cuts {
                    None => {
                        merged.copy_from_slice(line);
                        rows.row(y, first as u32, &merged);
                    }
                    Some((cover, keep)) => {
                        // the element leaves nothing of the shadow where it covers a pixel
                        // wholly (outer) or not at all (inset): only the parts on either side
                        // of the longest such run are blitted
                        let hidden = if keep { 0 } else { u8::MAX };
                        let (from, to) = if rows.in_parts() {
                            hidden_run(cover, hidden)
                        } else {
                            (count, count)
                        };
                        for (part, start) in [(0..from, 0), (to..count, to)] {
                            if part.is_empty() {
                                continue;
                            }
                            let out = &mut merged[part.clone()];
                            for ((out, &coverage), &cover) in
                                out.iter_mut().zip(&line[part.clone()]).zip(&cover[part])
                            {
                                *out = cut_by(coverage, Some((cover, keep)));
                            }
                            rows.row(y, (first as usize + start) as u32, out);
                        }
                    }
                }
            }
            continue;
        }
        if shaped {
            place.clip_row(y, first as u32, count, &mut clips);
        }
        for (column, &coverage) in line.iter().enumerate() {
            let coverage = cut_by(coverage, cuts.map(|(cover, keep)| (cover[column], keep)));
            if coverage == 0 {
                continue;
            }
            let at = first + column as i64;
            let x = at as u32;
            let horizontal = if (whole.0..whole.1).contains(&at) {
                1.0
            } else {
                overlap(clip.left, clip.right, x)
            };
            let mut factor = horizontal * vertical;
            if factor <= 0.0 {
                continue;
            }
            if shaped {
                factor *= clips[column];
            }
            merged[column] = clipped(coverage, factor);
        }
        rows.row(y, first as u32, &merged);
    }
}

/// The longest run of `cover` bytes equal to `hidden`, as a range; empty at the end when there
/// is none of sixteen or more.
fn hidden_run(cover: &[u8], hidden: u8) -> (usize, usize) {
    let mut best = (cover.len(), cover.len());
    let mut at = 0;
    while at < cover.len() {
        if cover[at] != hidden {
            at += 1;
            continue;
        }
        let end = at
            + cover[at..]
                .iter()
                .position(|&byte| byte != hidden)
                .unwrap_or(cover.len() - at);
        if end - at >= 16 && end - at > best.1 - best.0 {
            best = (at, end);
        }
        at = end;
    }
    best
}

/// A shadow's mask byte through the anti-aliased clip of its element: kept inside the element's
/// coverage `cover` for an inset shadow, outside it for an outer one, as `SkAAClipBlitter`
/// merges a mask with its clip.
#[allow(
    clippy::cast_possible_truncation,
    reason = "a product of bytes over 255"
)]
fn cut_by(coverage: u8, cut: Option<(u8, bool)>) -> u8 {
    match cut {
        None => coverage,
        Some((cover, keep_inside)) => {
            let alpha = if keep_inside { cover } else { 255 - cover };
            mul_div_255_round(u32::from(coverage), u32::from(alpha)) as u8
        }
    }
}

/// One clip a border side is painted through, as the raster clip keeps it: the coverage
/// `SkAAClip` lays for an anti-aliased polygon, the region `SkRegion::setPath` fills for one
/// that is not, its pixels whole.
enum SideMask {
    Soft(RoundedMask),
    Hard { bounds: IntRect, bytes: Vec<u8> },
}

impl SideMask {
    #[allow(
        clippy::cast_sign_loss,
        reason = "runs lie inside the bounds, which are checked non-empty"
    )]
    fn of(place: &Place, clip: &miter::SideClip, bounds: IntRect) -> Self {
        if clip.anti_aliased {
            let mut path = SkiaPath::new(FillRule::NonZero);
            let [first, rest @ ..] = clip.points;
            path.push(SkiaVerb::Move(first));
            for point in rest {
                path.push(SkiaVerb::Line(point));
            }
            path.push(SkiaVerb::Close);
            return Self::Soft(place.path_mask(&path, bounds));
        }
        let width = (bounds.right - bounds.left).max(0) as usize;
        let height = (bounds.bottom - bounds.top).max(0) as usize;
        let mut bytes = vec![0; width * height];
        for (y, left, right) in SkiaRasterizer::aliased_polygon(&clip.points, bounds) {
            let row = (y - bounds.top) as usize * width;
            bytes[row + (left - bounds.left) as usize..row + (right - bounds.left) as usize]
                .fill(255);
        }
        Self::Hard { bounds, bytes }
    }

    #[allow(clippy::cast_sign_loss, reason = "checked to lie inside the bounds")]
    fn byte(&self, x: i64, y: i64) -> u8 {
        match self {
            Self::Soft(mask) => mask.byte(x, y),
            Self::Hard { bounds, bytes } => {
                if x < i64::from(bounds.left)
                    || x >= i64::from(bounds.right)
                    || y < i64::from(bounds.top)
                    || y >= i64::from(bounds.bottom)
                {
                    return 0;
                }
                let width = i64::from(bounds.right - bounds.left);
                bytes[((y - i64::from(bounds.top)) * width + x - i64::from(bounds.left)) as usize]
            }
        }
    }
}

/// The pixels of `pixels` that `coverage` covers at all, as `SkAAClip` trims its bounds.
#[allow(
    clippy::cast_possible_truncation,
    reason = "pixels of a canvas fit i32"
)]
fn trimmed(pixels: IntRect, coverage: impl Fn(i64, i64) -> u8) -> IntRect {
    let (mut left, mut top, mut right, mut bottom) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for y in pixels.top..pixels.bottom {
        for x in pixels.left..pixels.right {
            if coverage(i64::from(x), i64::from(y)) > 0 {
                (left, top) = (left.min(x), top.min(y));
                (right, bottom) = (right.max(x + 1), bottom.max(y + 1));
            }
        }
    }
    if left > right {
        return IntRect::new(pixels.left, pixels.top, pixels.left, pixels.top);
    }
    IntRect::new(left, top, right, bottom)
}

/// `at` of each pixel of `pixels`, row by row.
fn per_pixel(pixels: IntRect, mut at: impl FnMut(i64, i64) -> u8) -> Vec<u8> {
    (pixels.top..pixels.bottom)
        .flat_map(|y| (pixels.left..pixels.right).map(move |x| (x, y)))
        .map(|(x, y)| at(i64::from(x), i64::from(y)))
        .collect()
}

/// Which pixels of `pixels` a ring inside `outer` that shows the sides of `widths` draws,
/// drawn through `matrix`: those whose centre maps back inside `outer`, where
/// [`Rounded::draws_side_at`] draws, whole, as a fill that is not anti-aliased keeps them.
#[allow(
    clippy::cast_possible_truncation,
    reason = "Skia maps points in single precision"
)]
fn shown_sides(outer: &Rounded, widths: [f64; 4], matrix: SkiaMatrix, pixels: IntRect) -> Vec<u8> {
    let SkiaMatrix {
        sx,
        kx,
        tx,
        ky,
        sy,
        ty,
    } = matrix;
    let [sx, kx, tx, ky, sy, ty] = [sx, kx, tx, ky, sy, ty].map(f64::from);
    let det = sx.mul_add(sy, -(kx * ky));
    let mut bytes = Vec::new();
    for y in pixels.top..pixels.bottom {
        for x in pixels.left..pixels.right {
            let (dx, dy) = (f64::from(x) + 0.5 - tx, f64::from(y) + 0.5 - ty);
            let (u, v) = (
                sy.mul_add(dx, -(kx * dy)) / det,
                sx.mul_add(dy, -(ky * dx)) / det,
            );
            let area = outer.area;
            let inside =
                (area.left..area.right).contains(&u) && (area.top..area.bottom).contains(&v);
            bytes.push(
                if det != 0.0 && inside && outer.draws_side_at(widths, u, v) {
                    255
                } else {
                    0
                },
            );
        }
    }
    bytes
}

/// The pixels a canvas holds, premultiplied as Skia's N32 pixels are: the window of its
/// surface from `left`, `top` on, addressed in the surface's pixels.
#[derive(Debug, Clone, PartialEq)]
struct Frame {
    pixels: Pixmap,
    left: u32,
    top: u32,
}

impl Frame {
    fn index(&self, x: u32, y: u32) -> Option<usize> {
        let (x, y) = (x.checked_sub(self.left)?, y.checked_sub(self.top)?);
        let (width, height) = (self.pixels.width, self.pixels.height);
        (x < width && y < height).then(|| y as usize * width as usize + x as usize)
    }

    fn pixel(&self, x: u32, y: u32) -> Option<Rgba> {
        self.pixels.pixels.get(self.index(x, y)?).copied()
    }

    fn pixel_mut(&mut self, x: u32, y: u32) -> Option<&mut Rgba> {
        let index = self.index(x, y)?;
        self.pixels.pixels.get_mut(index)
    }

    /// Blends a bitmap's premultiplied texel over the pixel at `x`, `y` at a partial `coverage`.
    fn bitmap_texel(&mut self, x: u32, y: u32, texel: [u8; 4], coverage: u8) {
        if let Some(pixel) = self.pixel_mut(x, y) {
            *pixel =
                crate::render::web::draw::color::pixel(bitmap_over(texel, bytes(*pixel), coverage));
        }
    }

    /// Blits a solid `color` over the pixel at `x`, `y` at `coverage`.
    fn blend(&mut self, x: u32, y: u32, color: Rgba, coverage: u8) {
        if let Some(pixel) = self.pixel_mut(x, y) {
            *pixel = blit_solid(*pixel, color, coverage);
        }
    }

    /// Blends a premultiplied texel over the pixel at `x`, `y` at `coverage`.
    fn texel(&mut self, x: u32, y: u32, texel: [u8; 4], coverage: u8) {
        if let Some(pixel) = self.pixel_mut(x, y) {
            *pixel = crate::render::web::draw::color::pixel(pipeline_over(
                texel,
                bytes(*pixel),
                coverage,
            ));
        }
    }

    /// Writes `color` over the pixel at `x`, `y` as a full-coverage blit does.
    fn write(&mut self, x: u32, y: u32, color: Rgba) {
        if let Some(pixel) = self.pixel_mut(x, y) {
            *pixel = write_full(*pixel, color);
        }
    }

    /// Where the window ends, right and down.
    const fn end(&self) -> (u32, u32) {
        (self.left + self.pixels.width, self.top + self.pixels.height)
    }

    fn rect(&self) -> IntRect {
        let (right, bottom) = self.end();
        let side = |value: u32| i32::try_from(value).unwrap_or(i32::MAX);
        IntRect::new(side(self.left), side(self.top), side(right), side(bottom))
    }

    /// The pixels from column `from` to `to` of row `y`, all of them inside the window.
    fn row_mut(&mut self, y: u32, from: u32, to: u32) -> &mut [Rgba] {
        let stride = self.pixels.width as usize;
        let start = (y - self.top) as usize * stride + (from - self.left) as usize;
        &mut self.pixels.pixels[start..start + (to - from) as usize]
    }

    fn row(&self, y: u32, from: u32, to: u32) -> &[Rgba] {
        let stride = self.pixels.width as usize;
        let start = (y - self.top) as usize * stride + (from - self.left) as usize;
        &self.pixels.pixels[start..start + (to - from) as usize]
    }

    /// A clear frame over this one's pixels, or over those of them inside `bound`.
    fn spare(&self, bound: Option<IntRect>) -> Self {
        Self::clear(layer_frame(self.rect(), bound))
    }

    /// A clear frame over the canvas pixels `frame`.
    #[allow(clippy::cast_sign_loss, reason = "frames lie inside the canvas")]
    fn clear(frame: IntRect) -> Self {
        let (left, top) = (frame.left as u32, frame.top as u32);
        if frame.is_empty() {
            return Self {
                pixels: Pixmap::new(0, 0),
                left,
                top,
            };
        }
        Self {
            pixels: spare_layer(frame.width(), frame.height()),
            left,
            top,
        }
    }

    /// Skia's A8 blit of `mask`, its top left pixel at `x`, `y`, over `[left, top, right,
    /// bottom]` of the canvas, every pixel of it wholly inside a plain clip, the last blend
    /// reused while it repeats.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the span is checked to lie in the canvas and the mask"
    )]
    fn blit_mask(
        &mut self,
        mask: &GlyphMask,
        (x, y): (i64, i64),
        [left, top, right, bottom]: [i64; 4],
        paint: crate::render::web::vector::SkiaColor,
    ) {
        if left >= right {
            return;
        }
        let (from, count) = ((left - x) as usize, (right - left) as usize);
        let mut last: Option<(Rgba, u8, Rgba)> = None;
        for row in top..bottom {
            let start = (row - y) as usize * mask.width + from;
            let Some(line) = mask.alpha.get(start..start + count) else {
                continue;
            };
            let pixels = self.row_mut(row as u32, left as u32, right as u32);
            for (pixel, &alpha) in pixels.iter_mut().zip(line) {
                if alpha == 0 {
                    continue;
                }
                let blended = match last {
                    Some((under, was, blended)) if under == *pixel && was == alpha => blended,
                    _ => skia::mask_blend(*pixel, paint, alpha),
                };
                last = Some((*pixel, alpha, blended));
                *pixel = blended;
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Canvas {
    bitmap: Frame,
    place: Place,
    layers: Vec<Frame>,
    /// For each open layer, the clip floor to give back to the place when it closes.
    floors: Vec<usize>,
}

impl Canvas {
    pub(super) fn pass(frame: IntRect, place: Place, pixels: Pixmap) -> Self {
        Self {
            bitmap: Frame {
                left: frame.left.max(0) as u32,
                top: frame.top.max(0) as u32,
                pixels,
            },
            place,
            layers: Vec::new(),
            floors: Vec::new(),
        }
    }
    pub(super) fn into_raw(self) -> Pixmap {
        self.bitmap.pixels
    }

    /// Whether a layer is open over the pixels the canvas started with.
    pub(super) const fn layered(&self) -> bool {
        !self.layers.is_empty()
    }

    /// Puts the premultiplied pixels of `frame` under all the canvas holds, as the layer
    /// the bottom one was opened over.
    pub(super) fn open_under(&mut self, frame: IntRect, pixels: Pixmap) {
        let below = Frame {
            pixels,
            left: frame.left.max(0) as u32,
            top: frame.top.max(0) as u32,
        };
        self.layers.insert(0, below);
    }

    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self::cropped(IntRect::from_size(width, height))
    }

    /// Where the canvas lies in the layer Chrome would tile, when it is part of one.
    pub(crate) const fn grid(&self) -> Option<crate::render::web::draw::skia::Grid> {
        self.place.grid
    }

    /// A canvas of a surface that holds only its pixels `window`, whose sides are not
    /// negative: what draws past them is lost, and what draws inside lands as it would on the
    /// whole surface.
    #[allow(clippy::cast_sign_loss, reason = "the window's sides are not negative")]
    pub(crate) fn cropped(window: IntRect) -> Self {
        let base = Area {
            left: f64::from(window.left),
            top: f64::from(window.top),
            right: f64::from(window.right),
            bottom: f64::from(window.bottom),
        };
        let pixels = Pixmap::new(window.width(), window.height());
        Self {
            bitmap: Frame {
                pixels,
                left: window.left.max(0) as u32,
                top: window.top.max(0) as u32,
            },
            place: Place::new(base, None),
            layers: Vec::new(),
            floors: Vec::new(),
        }
    }

    /// A page canvas, which Chrome rasterizes in tiles.
    pub(crate) fn page(width: u32, height: u32, tiles: ChromeTiles) -> Self {
        let mut canvas = Self::new(width, height);
        canvas.place.grid = Some(Grid::whole(width, height, tiles));
        canvas
    }

    /// The pixels `window` of a page canvas `layer` large, tiled as the whole page would be.
    pub(crate) fn page_window(window: IntRect, layer: IntRect, tiles: ChromeTiles) -> Self {
        let mut canvas = Self::new(window.width(), window.height());
        canvas.place.grid = Some(Grid {
            offset: (window.left, window.top),
            layer,
            tiles,
        });
        canvas
    }

    /// The pixels of the whole-pixel `window` as premultiplied RGBA bytes, when the canvas
    /// holds all of them: a backdrop translucent paint can be laid on and put back exactly.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the window is checked to lie in the canvas first"
    )]
    pub(crate) fn backdrop_window(&self, window: Area) -> Option<Vec<u8>> {
        let (first, last) = self.bitmap.end();
        let (start, end) = (f64::from(self.bitmap.left), f64::from(self.bitmap.top));
        if window.left < start
            || window.top < end
            || window.right > f64::from(first)
            || window.bottom > f64::from(last)
        {
            return None;
        }
        let (left, top) = (window.left as u32, window.top as u32);
        let (right, bottom) = (window.right as u32, window.bottom as u32);
        let mut bytes = Vec::with_capacity(((right - left) * (bottom - top) * 4) as usize);
        for y in top..bottom {
            for pixel in self.bitmap.row(y, left, right) {
                bytes.extend_from_slice(&crate::render::web::draw::color::bytes(*pixel));
            }
        }
        Some(bytes)
    }

    /// The columns of row `y` a picture over `target` covers whole when `vertical` is its
    /// overlap with the row, inside the canvas pixels: empty unless the row is covered whole.
    #[allow(
        clippy::cast_sign_loss,
        clippy::float_cmp,
        reason = "frames lie inside the canvas; a whole row overlaps by exactly one"
    )]
    fn solid_run(&self, target: Area, y: u32, vertical: f64) -> (u32, u32) {
        let frame = self.bitmap.rect();
        let inside = i64::from(y) >= i64::from(frame.top) && i64::from(y) < i64::from(frame.bottom);
        if vertical != 1.0 || !inside || frame.left < 0 {
            return (0, 0);
        }
        let low = pixel(target.left.ceil()).max(frame.left as u32);
        let high = pixel(target.right.floor()).min(frame.right.max(0) as u32);
        (low, high.max(low))
    }

    /// Puts premultiplied `pixels`, laid over the canvas's own already, back over the
    /// whole-pixel `window`: where the clip covers a pixel whole they replace it, elsewhere they
    /// are laid over it at the clip's coverage.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the window is whole pixels inside the canvas"
    )]
    pub(crate) fn put_back(&mut self, pixels: &[[u8; 4]], window: Area) {
        self.put(pixels, window, false);
    }

    /// Lays premultiplied `pixels` that are each opaque or clear over the whole-pixel `window`
    /// as [`Canvas::put_back`] does, leaving the canvas alone under the clear ones, as an
    /// opaque picture drawn whole leaves it.
    pub(crate) fn put_opaque(&mut self, pixels: &[[u8; 4]], window: Area) {
        self.put(pixels, window, true);
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the window is whole pixels inside the canvas"
    )]
    fn put(&mut self, pixels: &[[u8; 4]], window: Area, keep_under_clear: bool) {
        let target = window.intersect(self.clip());
        if target.is_empty() {
            return;
        }
        let width = (window.right - window.left) as usize;
        let shaped = self.place.shaped();
        let (left, top) = (window.left as u32, window.top as u32);
        let (first, last) = (pixel(target.left.floor()), pixel(target.right.ceil()));
        let mut clips = Vec::new();
        for y in pixel(target.top.floor())..pixel(target.bottom.ceil()) {
            let vertical = overlap(target.top, target.bottom, y);
            if shaped {
                let count = usize::try_from(last.saturating_sub(first)).unwrap_or(0);
                self.place.clip_row(y, first, count, &mut clips);
            }
            let (low, high) = self.solid_run(target, y, vertical);
            let start = (y - top) as usize * width;
            let (low, high) = if low < high
                && low >= left
                && (high - left) as usize <= width
                && start + width <= pixels.len()
            {
                (low, high)
            } else {
                (0, 0)
            };
            if low < high {
                let line = &pixels[start + (low - left) as usize..start + (high - left) as usize];
                let skip = (low - first) as usize;
                let row = self.bitmap.row_mut(y, low, high);
                for (index, (pixel, &texel)) in row.iter_mut().zip(line).enumerate() {
                    if (!shaped || clips[skip + index] == 1.0)
                        && !(keep_under_clear && texel[3] == 0)
                    {
                        *pixel = crate::render::web::draw::color::pixel(texel);
                    }
                }
            }
            // unclipped, the solid run is written already
            let (skip_from, skip_to) = if shaped {
                (first, first)
            } else {
                let from = low.max(first);
                (from, high.min(last).max(from))
            };
            let columns = (first..skip_from)
                .zip(0..)
                .chain((skip_to..last).zip((skip_to - first) as usize..));
            for (x, column) in columns {
                if x >= low && x < high && (!shaped || clips[column] == 1.0) {
                    continue;
                }
                let mut cut = overlap(target.left, target.right, x) * vertical;
                if shaped {
                    cut *= clips[column];
                }
                let at = (y - top) as usize * width + (x - left) as usize;
                let (Some(&texel), cut) = (pixels.get(at), coverage_byte(cut)) else {
                    continue;
                };
                if keep_under_clear && texel[3] == 0 {
                    continue;
                }
                if cut == 255 {
                    if let Some(pixel) = self.bitmap.pixel_mut(x, y) {
                        *pixel = crate::render::web::draw::color::pixel(texel);
                    }
                } else if cut > 0 && texel[3] > 0 {
                    self.bitmap.texel(x, y, texel, cut);
                }
            }
        }
    }

    /// The layer pixel the canvas pixel at `x`, `y` shows, for a canvas of a page Chrome tiles.
    pub(crate) fn layer_pixel(&self, x: f64, y: f64) -> Option<(i32, i32)> {
        self.place.layer_pixel(x, y)
    }

    /// Draws `shape` (device coordinates) through Skia when the clip allows; false otherwise.
    fn skia(&mut self, shape: &Shape<'_>, area: Area, color: Rgba) -> bool {
        let frame = self.bitmap.rect();
        let mut paint = Paint::new(&mut self.bitmap.pixels, color);
        self.place
            .skia((&mut paint, frame), (shape, area), color, true)
    }

    pub(crate) fn clip(&self) -> Area {
        self.place.clip()
    }

    /// Draws from now on in the tiles of the composited layer whose pixels are `layer`.
    pub(crate) fn enter_tiles(&mut self, layer: IntRect) {
        self.place.enter_tiles(layer);
    }

    /// Draws again in the tiles it drew in before the last [`Canvas::enter_tiles`].
    pub(crate) fn leave_tiles(&mut self) {
        self.place.leave_tiles();
    }

    pub(crate) fn push_clip(&mut self, area: Area) {
        self.place.push_clip(area);
    }

    pub(crate) fn push_rounded_clip(&mut self, shape: Rounded) {
        self.place.push_rounded_clip(shape);
    }

    pub(crate) fn push_polygon_clip(&mut self, shape: Polygon) {
        self.place.push_polygon_clip(shape);
    }

    pub(crate) fn push_antialiased_clip(&mut self, area: Area) {
        self.place.push_antialiased_clip(area);
    }

    pub(crate) fn push_path_clip(&mut self, path: &SkiaPath) {
        self.place.push_path_clip(path);
    }

    pub(crate) fn push_aliased_clip(&mut self, points: &[SkiaPoint]) {
        self.place.push_aliased_clip(points);
    }

    pub(crate) fn pop_clip(&mut self) {
        self.place.pop_clip();
    }

    /// The coverage of the pixel at `x`, `y` by `coverage` and the clip's shapes, as a byte.
    fn coverage(&self, x: u32, y: u32, coverage: f64) -> u8 {
        let coverage = if self.place.shaped() {
            coverage * self.place.clip_coverage(x, y)
        } else {
            coverage
        };
        coverage_byte(coverage)
    }

    /// Blends a premultiplied sample of a raster image as Skia's bitmap shader blitter does: a
    /// whole pixel as the raster pipeline lays it, a pixel the image or a clip covers in part
    /// as the blitter blends a span at that coverage.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "premultiplied samples are bytes"
    )]
    fn blend_premultiplied(&mut self, x: u32, y: u32, color: [u32; 4], coverage: f64) {
        let coverage = self.coverage(x, y, coverage);
        let texel = color.map(|channel| channel.min(255) as u8);
        match coverage {
            0 => {}
            255 => self.bitmap.texel(x, y, texel, coverage),
            _ => self.bitmap.bitmap_texel(x, y, texel, coverage),
        }
    }

    /// Blends a straight texel as Skia's raster pipeline does.
    fn blend_texel(&mut self, x: u32, y: u32, color: Rgba, coverage: f64) {
        let coverage = self.coverage(x, y, coverage);
        if coverage > 0 && color.a > 0 {
            self.bitmap.texel(x, y, premultiplied(color), coverage);
        }
    }

    /// Blits a solid color as Skia's solid-color blitter does.
    fn blend(&mut self, x: u32, y: u32, color: Rgba, coverage: f64) {
        let coverage = self.coverage(x, y, coverage);
        if coverage > 0 {
            self.bitmap.blend(x, y, color, coverage);
        }
    }

    /// Starts a layer; with a `bound`, one that holds only the pixels inside it, nothing
    /// drawing past it.
    pub(crate) fn push_layer(&mut self, bound: Option<IntRect>) {
        let fresh = self.bitmap.spare(bound);
        self.open_layer(fresh);
    }

    /// Draws into `fresh` from here on, the clips pushed so far bounding what draws but
    /// cutting the layer only when it is laid down, as Skia keeps them on the device under
    /// a saved layer.
    fn open_layer(&mut self, fresh: Frame) {
        self.layers.push(std::mem::replace(&mut self.bitmap, fresh));
        self.floors.push(self.place.open_layer());
    }

    /// Takes the innermost layer off the canvas, its clips cutting again: the layer, when one
    /// is open.
    fn close_layer(&mut self) -> Option<Frame> {
        let below = self.layers.pop()?;
        if let Some(floor) = self.floors.pop() {
            self.place.close_layer(floor);
        }
        Some(std::mem::replace(&mut self.bitmap, below))
    }

    /// Ends a layer, laid on what is under it at `opacity`, nothing of it at none.
    pub(crate) fn pop_layer(&mut self, opacity: u8) {
        let Some(layer) = self.close_layer() else {
            return;
        };
        if opacity == 0 {
            keep_layer(layer.pixels);
            return;
        }
        let mut last: Option<(Rgba, Rgba, Rgba)> = None;
        let (left, top) = (layer.left, layer.top);
        let (right, bottom) = layer.end();
        let width = layer.pixels.width.max(1) as usize;
        let rows = layer.pixels.pixels.chunks_exact(width);
        let shaped = self.place.shaped();
        let mut clips = Vec::new();
        for (y, pixels) in (top..bottom).zip(rows) {
            if shaped {
                self.place.clip_row(y, left, pixels.len(), &mut clips);
                let targets = self.bitmap.row_mut(y, left, right);
                lay_clipped(targets, pixels, opacity, &clips);
            } else {
                let targets = self.bitmap.row_mut(y, left, right);
                last = lay(targets, pixels, opacity, last);
            }
        }
        keep_layer(layer.pixels);
    }

    /// Ends a layer, keeping it only as far as `plane` covers.
    pub(crate) fn pop_layer_masked(&mut self, plane: &Plane) {
        let Some(layer) = self.close_layer() else {
            return;
        };
        for row in 0..plane.height {
            for column in 0..plane.width {
                let alpha = plane.alpha[(row * plane.width + column) as usize];
                let (x, y) = (plane.left + column, plane.top + row);
                if alpha <= 0.0 {
                    continue;
                }
                if let Some(pixel) = layer.pixel(x, y).filter(|pixel| pixel.a > 0) {
                    let coverage = coverage_byte(f64::from(alpha));
                    self.bitmap.texel(x, y, bytes(pixel), coverage);
                }
            }
        }
        keep_layer(layer.pixels);
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "the blurred region lies inside the bitmap, whose sides fit in u32"
    )]
    pub(crate) fn blur_layer(&mut self, region: Area, sigma: f64) {
        let area = region.intersect(self.place.base);
        if area.is_empty() {
            return;
        }
        let (left, top) = (pixel(area.left.floor()), pixel(area.top.floor()));
        let (right, bottom) = (pixel(area.right.ceil()), pixel(area.bottom.ceil()));
        let (width, height) = ((right - left) as usize, (bottom - top) as usize);
        let mut channels: [Vec<f32>; 4] = std::array::from_fn(|_| vec![0.0; width * height]);
        for row in 0..height {
            for column in 0..width {
                let color = self
                    .bitmap
                    .pixel(left + column as u32, top + row as u32)
                    .unwrap_or(Rgba::TRANSPARENT);
                let at = row * width + column;
                channels[0][at] = f32::from(color.r);
                channels[1][at] = f32::from(color.g);
                channels[2][at] = f32::from(color.b);
                channels[3][at] = f32::from(color.a) / 255.0;
            }
        }
        for radius in box_radii(sigma) {
            for channel in &mut channels {
                box_pass(channel, width, height, radius, true);
                box_pass(channel, width, height, radius, false);
            }
        }
        for row in 0..height {
            for column in 0..width {
                let at = row * width + column;
                let alpha = channels[3][at];
                let alpha = byte(f64::from(alpha) * 255.0);
                let color = if alpha == 0 {
                    Rgba::TRANSPARENT
                } else {
                    let channel = |value: f32| byte(f64::from(value)).min(alpha);
                    Rgba::new(
                        channel(channels[0][at]),
                        channel(channels[1][at]),
                        channel(channels[2][at]),
                        alpha,
                    )
                };
                if let Some(target) = self
                    .bitmap
                    .pixel_mut(left + column as u32, top + row as u32)
                {
                    *target = color;
                }
            }
        }
    }

    pub(crate) fn fill_rounded(&mut self, shape: Rounded, color: Rgba) {
        let area = shape.area.intersect(self.clip());
        if area.is_empty() || color.is_transparent() {
            return;
        }
        if self.skia(&Shape::RRect(&shape.skia()), shape.area, color) {
            return;
        }
        for y in pixel(area.top.floor())..pixel(area.bottom.ceil()) {
            for x in pixel(area.left.floor())..pixel(area.right.ceil()) {
                let coverage = shape.coverage(x, y) * clip_overlap(area, x, y);
                self.blend(x, y, color, coverage);
            }
        }
    }

    /// An inset shadow without blur as Blink paints it: clipped to the element's rounded
    /// shape, anti-aliased, it fills `outer` but `hole` (`FillRectWithRoundedHole`). `false`,
    /// drawing nothing, when the clip already holds a shape Skia could not scan convert with.
    pub(crate) fn fill_hole_clipped(
        &mut self,
        (element, hole): (&Rounded, &Rounded),
        outer: Area,
        color: Rgba,
    ) -> bool {
        self.place.push_rounded_clip(*element);
        let square = Rounded::new(outer, [(0.0, 0.0); 4]);
        let drawn = self.skia(&Shape::DRRect(&square.skia(), &hole.skia()), outer, color);
        self.place.pop_clip();
        drawn
    }

    pub(crate) fn fill_ring(
        &mut self,
        outer: Rounded,
        inner: Rounded,
        colors: [Rgba; 4],
        widths: [f64; 4],
    ) {
        let area = outer.area.intersect(self.clip());
        if area.is_empty() {
            return;
        }
        let uniform = colors.iter().all(|color| *color == colors[0]);
        let every_side = widths.iter().all(|width| *width > 0.0);
        if uniform && !every_side && !colors[0].is_transparent() && !outer.is_plain() {
            self.fill_clipped_ring((outer, inner), area, colors[0], widths);
            return;
        }
        if uniform && !colors[0].is_transparent() {
            if let Some(bounds) = self.place.inverse_outer(&outer) {
                let shape = Shape::DRRect(&bounds.skia(), &inner.skia());
                if self.skia(&shape, bounds.area, colors[0]) {
                    return;
                }
            }
            let (skia_outer, skia_inner) = (outer.skia(), inner.skia());
            #[allow(
                clippy::cast_possible_truncation,
                reason = "Skia strokes in single precision"
            )]
            let drawn = match outer.stroke_width(&inner).map(|width| width as f32) {
                Some(width) => {
                    let color = skia::hairline_color(colors[0], width);
                    self.skia(
                        &Shape::Stroke(&skia_outer, &skia_inner, width),
                        outer.area,
                        color,
                    )
                }
                None => self.skia(
                    &Shape::DRRect(&skia_outer, &skia_inner),
                    outer.area,
                    colors[0],
                ),
            };
            if drawn {
                return;
            }
        }
        let (first, last) = (pixel(area.left.floor()), pixel(area.right.ceil()));
        let count = last.saturating_sub(first) as usize;
        let (mut outside, mut hole) = (Vec::with_capacity(count), Vec::with_capacity(count));
        for y in pixel(area.top.floor())..pixel(area.bottom.ceil()) {
            let solid = inner.solid_span(i64::from(y), i64::from(first), count);
            for part in [0..solid.start, solid.end..count] {
                let start = first + u32::try_from(part.start).unwrap_or(u32::MAX);
                outside.clear();
                hole.clear();
                outer.row_coverage(i64::from(y), i64::from(start), part.len(), &mut outside);
                inner.row_coverage(i64::from(y), i64::from(start), part.len(), &mut hole);
                self.ring_part(y, (start, &outside, &hole), (outer, area), (colors, widths));
            }
        }
    }

    /// A rounded ring of one color that not every side shows, as Blink's complex border path
    /// paints it: the sides it shows fill their parts of it through a clip to `outer` with
    /// `inner` clipped out, so each of their pixels takes the coverage `SkAAClip` gives the
    /// difference of the two clips, then the solid-color blitter's blend. A corner between
    /// two sides it does not show stays bare.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "ring pixels lie inside the canvas, whose sides fit in u32"
    )]
    fn fill_clipped_ring(
        &mut self,
        (outer, inner): (Rounded, Rounded),
        area: Area,
        color: Rgba,
        widths: [f64; 4],
    ) {
        let side = |value: f64| value.clamp(-1.0e9, 1.0e9) as i32;
        let pixels = IntRect::new(
            side(area.left.floor()),
            side(area.top.floor()),
            side(area.right.ceil()),
            side(area.bottom.ceil()),
        );
        let (outside, hole) = (
            self.place.clip_mask(&outer, pixels),
            self.place.clip_mask(&inner, pixels),
        );
        if let Some(sides) = miter::side_clips(&outer, &inner, widths) {
            let drawn = IntRect::new(
                side(outer.area.left.round()),
                side(outer.area.top.round()),
                side(outer.area.right.round()),
                side(outer.area.bottom.round()),
            )
            .intersect(pixels);
            for clips in sides {
                let masks: Vec<SideMask> = clips
                    .iter()
                    .map(|clip| SideMask::of(&self.place, clip, pixels))
                    .collect();
                for y in drawn.top.max(0)..drawn.bottom {
                    for x in drawn.left.max(0)..drawn.right {
                        let (x, y) = (i64::from(x), i64::from(y));
                        let kept = 255 - u32::from(hole.byte(x, y));
                        let coverage = masks.iter().fold(
                            mul_div_255_round(u32::from(outside.byte(x, y)), kept),
                            |coverage, mask| {
                                mul_div_255_round(coverage, u32::from(mask.byte(x, y)))
                            },
                        );
                        if coverage > 0 {
                            self.blend(x as u32, y as u32, color, f64::from(coverage) / 255.0);
                        }
                    }
                }
            }
            return;
        }
        for y in pixels.top.max(0)..pixels.bottom {
            for x in pixels.left.max(0)..pixels.right {
                let (x, y) = (i64::from(x), i64::from(y));
                #[allow(
                    clippy::cast_precision_loss,
                    reason = "device pixels are far within f64"
                )]
                if !outer.draws_side_at(widths, x as f64 + 0.5, y as f64 + 0.5) {
                    continue;
                }
                let kept = 255 - u32::from(hole.byte(x, y));
                let coverage = mul_div_255_round(u32::from(outside.byte(x, y)), kept);
                if coverage > 0 {
                    self.blend(x as u32, y as u32, color, f64::from(coverage) / 255.0);
                }
            }
        }
    }

    /// [`Canvas::fill_clipped_ring`] drawn through `matrix`, as Blink's border painter paints
    /// such a ring under a transform that scales or turns it. Skia takes every clip through
    /// the matrix and merges it into one `SkAAClip`, byte by byte: the clip to `outer`, the
    /// clip out of `inner`, then for each side, top, bottom, right and left, the clips around
    /// it; through those it fills the ring's whole rect, anti-aliased. Sides of a translucent
    /// color that meet are filled opaque in a layer laid at the color's alpha: the layer
    /// starts unclipped, so only the sides' own clips cut inside it, and the ring's clip cuts
    /// it as it is laid back.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Skia draws in single precision, and pixels are clamped to the canvas first"
    )]
    pub(crate) fn fill_ring_through(
        &mut self,
        (outer, inner): (Rounded, Rounded),
        color: Rgba,
        widths: [f64; 4],
        matrix: SkiaMatrix,
    ) {
        if color.is_transparent() {
            return;
        }
        let Area {
            left,
            top,
            right,
            bottom,
        } = outer.area;
        let rect = [left as f32, top as f32, right as f32, bottom as f32];
        let figure = SkiaFigure::Rect(rect, matrix);
        let Some(area) = skia::figure_area(&figure) else {
            return;
        };
        let area = area.intersect(self.clip());
        let side = |value: f64| value.clamp(-1.0e9, 1.0e9) as i32;
        let pixels = IntRect::new(
            side(area.left.floor()),
            side(area.top.floor()),
            side(area.right.ceil()),
            side(area.bottom.ceil()),
        )
        .intersect(self.bitmap.rect());
        if area.is_empty() || pixels.is_empty() {
            return;
        }
        let through = |shape: &Rounded| shape.skia().to_path().transformed(matrix);
        // Each clip scan converts its path inside the bounds `SkAAClip` trimmed the clip so
        // far to, which may cut the path short of its own bounds.
        let outside = self.place.path_mask(&through(&outer), pixels);
        let hole = self
            .place
            .path_mask(&through(&inner), trimmed(pixels, |x, y| outside.byte(x, y)));
        let ring = per_pixel(pixels, |x, y| {
            let kept = 255 - u32::from(hole.byte(x, y));
            mul_div_255_round(u32::from(outside.byte(x, y)), kept) as u8
        });
        let width = (pixels.right - pixels.left) as usize;
        let at = |bytes: &[u8], x: i64, y: i64| {
            bytes[(y - i64::from(pixels.top)) as usize * width
                + (x - i64::from(pixels.left)) as usize]
        };
        let Some(sides) = miter::transformed_side_clips(&outer, &inner, widths) else {
            let shown = shown_sides(&outer, widths, matrix, pixels);
            // Sides that do not arc fill as polygons without anti-aliasing: a pixel takes
            // the clip's coverage where its centre falls on a side, and nothing elsewhere.
            for (at, (y, x)) in (pixels.top..pixels.bottom)
                .flat_map(|y| (pixels.left..pixels.right).map(move |x| (y, x)))
                .enumerate()
            {
                let coverage = mul_div_255_round(u32::from(ring[at]), u32::from(shown[at]));
                if coverage > 0 && x >= 0 && y >= 0 {
                    self.blend(x as u32, y as u32, color, f64::from(coverage) / 255.0);
                }
            }
            return;
        };
        let shown: Vec<usize> = (0..4).filter(|&side| widths[side] > 0.0).collect();
        let meet = shown.iter().any(|side| shown.contains(&((side + 1) % 4)));
        let layered = color.a < u8::MAX && meet;
        // A layer starts clipped to the ring's bounds alone: the ring's coverage cuts it as
        // it is laid back.
        let base = if layered {
            let bounds = trimmed(pixels, |x, y| at(&ring, x, y));
            per_pixel(pixels, |x, y| {
                let inside = (i64::from(bounds.left)..i64::from(bounds.right)).contains(&x)
                    && (i64::from(bounds.top)..i64::from(bounds.bottom)).contains(&y);
                if inside { u8::MAX } else { 0 }
            })
        } else {
            ring.clone()
        };
        let clips: Vec<(IntRect, Vec<u8>)> = sides
            .iter()
            .map(|clips| {
                clips.iter().fold(
                    (trimmed(pixels, |x, y| at(&base, x, y)), base.clone()),
                    |(bounds, so_far), clip| {
                        let moved = miter::SideClip {
                            points: clip.points.map(|point| matrix.map(point)),
                            anti_aliased: clip.anti_aliased,
                        };
                        let mask = SideMask::of(&self.place, &moved, bounds);
                        let merged = per_pixel(pixels, |x, y| {
                            mul_div_255_round(
                                u32::from(at(&so_far, x, y)),
                                u32::from(mask.byte(x, y)),
                            ) as u8
                        });
                        (trimmed(pixels, |x, y| at(&merged, x, y)), merged)
                    },
                )
            })
            .collect();
        let paint = if layered {
            self.place.push_coverage_clip(pixels, ring);
            self.push_layer(Some(pixels));
            Rgba {
                a: u8::MAX,
                ..color
            }
        } else {
            color
        };
        for (bounds, bytes) in clips {
            self.place.push_coverage_clip(pixels, bytes);
            self.place.push_clip(Area {
                left: f64::from(bounds.left),
                top: f64::from(bounds.top),
                right: f64::from(bounds.right),
                bottom: f64::from(bounds.bottom),
            });
            self.draw_figure(&figure, paint);
            self.place.pop_clip();
            self.place.pop_clip();
        }
        if layered {
            self.pop_layer(color.a);
            self.place.pop_clip();
        }
    }

    /// The pixels of row `y` from column `first` on of [`Canvas::fill_ring`], where `outside`
    /// and `hole` give the coverage of its outer and inner shapes.
    fn ring_part(
        &mut self,
        y: u32,
        (first, outside, hole): (u32, &[f64], &[f64]),
        (outer, area): (Rounded, Area),
        (colors, widths): ([Rgba; 4], [f64; 4]),
    ) {
        let uniform = colors.iter().all(|color| *color == colors[0]);
        for (x, (&outside, &hole)) in (first..).zip(outside.iter().zip(hole)) {
            let ring = (outside - hole).max(0.0);
            if ring <= 0.0 {
                continue;
            }
            let coverage = ring * clip_overlap(area, x, y);
            if coverage <= 0.0 {
                continue;
            }
            let color = if uniform {
                colors[0]
            } else {
                let (cx, cy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                let distance = |offset: f64, width: f64| {
                    if width > 0.0 {
                        offset / width
                    } else {
                        f64::INFINITY
                    }
                };
                let sides = [
                    distance(cy - outer.area.top, widths[0]),
                    distance(outer.area.right - cx, widths[1]),
                    distance(outer.area.bottom - cy, widths[2]),
                    distance(cx - outer.area.left, widths[3]),
                ];
                let nearest = (0..4)
                    .min_by(|&a, &b| sides[a].partial_cmp(&sides[b]).unwrap_or(Ordering::Equal))
                    .unwrap_or(0);
                colors[nearest]
            };
            self.blend(x, y, color, coverage);
        }
    }

    #[allow(
        clippy::cast_possible_wrap,
        reason = "mask sides are bounded by the canvas size"
    )]
    pub(crate) fn draw_alpha(
        &mut self,
        mask: &ShadowMask,
        color: Rgba,
        cut: Option<(&Rounded, bool)>,
    ) {
        let clip = self.clip();
        let mask = &mask.0;
        for row in 0..mask.height {
            for column in 0..mask.width {
                let (x, y) = (mask.left + column as i64, mask.top + row as i64);
                let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y)) else {
                    continue;
                };
                let mut alpha = f64::from(mask.alpha[row * mask.width + column]);
                if alpha <= 0.0 {
                    continue;
                }
                alpha *= clip_overlap(clip, x, y);
                if let Some((shape, keep_inside)) = cut {
                    let inside = shape.coverage(x, y);
                    alpha *= if keep_inside { inside } else { 1.0 - inside };
                }
                self.blend(x, y, color, alpha);
            }
        }
    }

    /// Draws `color` through byte coverage `mask` as Skia blits a blurred shadow, cut by the
    /// element and the clip (see [`shadow_rows`]).
    pub(crate) fn draw_coverage(
        &mut self,
        mask: (&ByteMask, (i64, i64)),
        color: Rgba,
        cut: Option<(&Rounded, bool)>,
    ) {
        let frame = self.bitmap.rect();
        let mut blit = ShadowBlit {
            frame: &mut self.bitmap,
            paint: shadow_paint(color),
            last: None,
        };
        shadow_rows(&self.place, frame, mask, cut, &mut blit);
    }

    /// The polygon through `points` (device coordinates) filled with anti-aliased edges.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Skia draws in single precision"
    )]
    pub(crate) fn fill_polygon(&mut self, points: &[(f64, f64)], color: Rgba) {
        let polygon = Polygon::new(points.to_vec(), false);
        let area = polygon.area();
        if area.intersect(self.clip()).is_empty() || color.is_transparent() {
            return;
        }
        let mut path = SkiaPath::new(FillRule::NonZero);
        for (index, &(x, y)) in points.iter().enumerate() {
            let point = SkiaPoint::new(x as f32, y as f32);
            path.push(if index == 0 {
                SkiaVerb::Move(point)
            } else {
                SkiaVerb::Line(point)
            });
        }
        path.push(SkiaVerb::Close);
        path.resolve_convexity();
        if self.skia(&Shape::Path(&path), area, color) {
            return;
        }
        self.push_polygon_clip(polygon);
        self.fill(area, color);
        self.pop_clip();
    }

    pub(crate) fn fill(&mut self, area: Area, color: Rgba) {
        if area.intersect(self.clip()).is_empty() || color.is_transparent() {
            return;
        }
        if self.fill_whole_pixels(area, color) {
            return;
        }
        #[allow(
            clippy::cast_possible_truncation,
            reason = "Skia draws in single precision"
        )]
        let rect = [
            area.left as f32,
            area.top as f32,
            area.right as f32,
            area.bottom as f32,
        ];
        if self.skia(&Shape::Rect(rect), area, color) {
            return;
        }
        let bitmap = &mut self.bitmap;
        let mut last_blend: Option<(Rgba, u8, Rgba)> = None;
        Self::fill_coverage(&self.place, area, |x, y, coverage| {
            let Some(under) = bitmap.pixel_mut(x, y) else {
                return;
            };
            let blended = match last_blend {
                Some((before, kept, after)) if before == *under && kept == coverage => after,
                _ => blit_solid(*under, color, coverage),
            };
            last_blend = Some((*under, coverage, blended));
            *under = blended;
        });
    }

    pub(super) fn fill_coverage(place: &Place, area: Area, mut sample: impl FnMut(u32, u32, u8)) {
        let area = area.intersect(place.clip());
        let (first, last) = (pixel(area.left.floor()), pixel(area.right.ceil()));
        let shaped = place.shaped();
        let mut clipped = Vec::new();
        for y in pixel(area.top.floor())..pixel(area.bottom.ceil()) {
            let vertical = overlap(area.top, area.bottom, y);
            if shaped {
                place.clip_row(y, first, last.saturating_sub(first) as usize, &mut clipped);
            }

            for (column, x) in (first..last).enumerate() {
                let mut coverage = overlap(area.left, area.right, x) * vertical;
                if shaped {
                    coverage *= clipped[column];
                }
                let coverage = coverage_byte(coverage);
                if coverage == 0 {
                    continue;
                }
                sample(x, y, coverage);
            }
        }
    }

    /// Fills an opaque rect on whole pixels inside a plain whole-pixel clip, as Skia's
    /// `AntiFillRect` does it there (see [`Place::whole_pixels`]); false otherwise.
    fn fill_whole_pixels(&mut self, area: Area, color: Rgba) -> bool {
        let Some(rows) = self.place.whole_pixels(self.bitmap.rect(), area, color) else {
            return false;
        };
        let [left, top, right, bottom] = rows;
        for y in top..bottom {
            self.bitmap.row_mut(y, left, right).fill(color);
        }
        true
    }

    /// A uniform border `width` wide around `area`, as Blink strokes it: a rect stroke down the
    /// middle of the border.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Skia draws in single precision"
    )]
    pub(crate) fn frame(&mut self, area: Area, width: f64, color: Rgba) -> bool {
        if color.is_transparent() || area.intersect(self.clip()).is_empty() {
            return true;
        }
        let half = width / 2.0;
        let rect = [
            (area.left + half) as f32,
            (area.top + half) as f32,
            (area.right - half) as f32,
            (area.bottom - half) as f32,
        ];
        self.skia(&Shape::Frame(rect, width as f32), area, color)
    }

    pub(crate) fn draw_mask(&mut self, mask: &GlyphMask, left: i64, top: i64, color: Rgba) {
        let clip = self.clip();
        if clip.is_empty() || color.is_transparent() {
            return;
        }
        let bounds = |low: f64, high: f64, start: i64, length: usize| {
            let end = start.saturating_add(i64::try_from(length).unwrap_or(i64::MAX));
            let low = i64::from(pixel(low.floor())).max(start);
            let high = i64::from(pixel(high.ceil())).min(end);
            (low, high)
        };
        let paint = skia::skia_color(color);
        if let Some(rect) = self.place.glyph_blit(self.bitmap.rect(), mask, (left, top)) {
            self.bitmap.blit_mask(mask, (left, top), rect, paint);
            return;
        }
        let (x_low, x_high) = bounds(clip.left, clip.right, left, mask.width);
        let (y_low, y_high) = bounds(clip.top, clip.bottom, top, mask.height);
        let shaped = self.place.shaped();
        let mut clips = Vec::new();
        for y in y_low..y_high {
            let (Ok(row), Ok(device_y)) = (usize::try_from(y - top), u32::try_from(y)) else {
                continue;
            };
            let vertical = overlap(clip.top, clip.bottom, device_y);
            let rows = shaped
                .then(|| u32::try_from(x_low).ok())
                .flatten()
                .inspect(|&first| {
                    let count = usize::try_from(x_high - x_low).unwrap_or(0);
                    self.place.clip_row(device_y, first, count, &mut clips);
                });
            for x in x_low..x_high {
                let (Ok(column), Ok(device_x)) = (usize::try_from(x - left), u32::try_from(x))
                else {
                    continue;
                };
                let alpha = mask.get(column, row);
                if alpha == 0 {
                    continue;
                }
                let mut factor = overlap(clip.left, clip.right, device_x) * vertical;
                if shaped {
                    factor *= match rows {
                        Some(first) => clips[(device_x - first) as usize],
                        None => self.place.clip_coverage(device_x, device_y),
                    };
                }
                let alpha = clipped(alpha, factor);
                if alpha == 0 {
                    continue;
                }
                if let Some(pixel) = self.bitmap.pixel_mut(device_x, device_y) {
                    *pixel = skia::mask_blend(*pixel, paint, alpha);
                }
            }
        }
    }

    /// Draws `image` one pixel per device pixel with its top-left corner at `left`, `top`,
    /// scaled by `alpha`.
    pub(crate) fn draw_pixels(&mut self, image: &Pixmap, left: i64, top: i64, alpha: u8) {
        let clip = self.clip();
        if clip.is_empty() || alpha == 0 {
            return;
        }
        let opacity = f64::from(alpha) / 255.0;
        for (row, line) in image.pixels.chunks(image.width as usize).enumerate() {
            let Ok(y) = u32::try_from(top.saturating_add(i64::try_from(row).unwrap_or(i64::MAX)))
            else {
                continue;
            };
            let vertical = overlap(clip.top, clip.bottom, y);
            if vertical <= 0.0 {
                continue;
            }
            for (column, color) in line.iter().enumerate() {
                let x = left.saturating_add(i64::try_from(column).unwrap_or(i64::MAX));
                let Ok(x) = u32::try_from(x) else {
                    continue;
                };
                if color.a > 0 {
                    let coverage = overlap(clip.left, clip.right, x) * vertical * opacity;
                    let coverage = self.coverage(x, y, coverage);
                    if let Some(pixel) = self.bitmap.pixel_mut(x, y).filter(|_| coverage > 0) {
                        *pixel = lay_pixel(
                            *pixel,
                            crate::render::web::draw::color::pixel(premultiplied(*color)),
                            coverage,
                        );
                    }
                }
            }
        }
    }

    /// Draws a recorded Skia draw call in `color`: through Skia in Chrome's tiles inside a plain
    /// clip, else with the clip's coverage laid over the figure's.
    pub(crate) fn draw_figure(&mut self, figure: &SkiaFigure, color: Rgba) {
        let Some(area) = skia::figure_area(figure) else {
            return;
        };
        if color.is_transparent() || area.intersect(self.clip()).is_empty() {
            return;
        }
        if self.skia(&Shape::Figure(figure), area, color) {
            return;
        }
        let clip = self.clip();
        let frame = self.bitmap.rect();
        #[allow(
            clippy::cast_possible_truncation,
            reason = "clamped to the canvas first"
        )]
        let reach = IntRect::new(
            clip.left.floor().max(f64::from(frame.left)) as i32,
            clip.top.floor().max(f64::from(frame.top)) as i32,
            clip.right.ceil().min(f64::from(frame.right)) as i32,
            clip.bottom.ceil().min(f64::from(frame.bottom)) as i32,
        );
        if reach.is_empty() {
            return;
        }
        let mut spans = Vec::new();
        figure
            .shape()
            .draw(reach, &mut |span: Span| spans.push(span));
        for span in spans {
            let Ok(y) = u32::try_from(span.y) else {
                continue;
            };
            for x in span.x..span.end() {
                let Ok(x) = u32::try_from(x) else { continue };
                let covered = f64::from(span.coverage) / 255.0 * clip_overlap(clip, x, y);
                self.blend(x, y, color, covered);
            }
        }
    }

    /// Lays premultiplied `pixels`, their top left pixel at `left`, `top`, at `opacity`, as a
    /// layer that holds them alone is laid when it ends; the clip cuts them first.
    pub(crate) fn lay_pixels(&mut self, pixels: &Pixmap, (left, top): (i64, i64), opacity: u8) {
        let clip = self.clip();
        if opacity == 0 || clip.is_empty() || pixels.width == 0 {
            return;
        }
        let frame = self.bitmap.rect();
        let side = |value: i64| i32::try_from(value).unwrap_or(i32::MAX);
        let (width, height) = (i64::from(pixels.width), i64::from(pixels.height));
        #[allow(
            clippy::cast_possible_truncation,
            reason = "clamped to the canvas first"
        )]
        let shown = IntRect::new(
            side(left),
            side(top),
            side(left + width),
            side(top + height),
        )
        .intersect(frame)
        .intersect(IntRect::new(
            clip.left.floor().max(-1.0e9) as i32,
            clip.top.floor().max(-1.0e9) as i32,
            clip.right.ceil().min(1.0e9) as i32,
            clip.bottom.ceil().min(1.0e9) as i32,
        ));
        if shown.is_empty() {
            return;
        }
        let whole = self.place.pixel_clip().is_some();
        let stride = pixels.width as usize;
        let mut last = None;
        #[allow(
            clippy::cast_sign_loss,
            clippy::cast_possible_truncation,
            reason = "the shown pixels lie in the canvas and pixels"
        )]
        for y in shown.top..shown.bottom {
            let row = (i64::from(y) - top) as usize * stride;
            let from = row + (i64::from(shown.left) - left) as usize;
            let source = &pixels.pixels[from..from + shown.width() as usize];
            let (y, first) = (y as u32, shown.left as u32);
            if whole {
                let targets = self.bitmap.row_mut(y, first, shown.right as u32);
                last = lay(targets, source, opacity, last);
                continue;
            }
            for (x, pixel) in (first..).zip(source) {
                let cut = coverage_byte(clip_overlap(clip, x, y) * self.place.clip_coverage(x, y));
                if pixel.a == 0 || cut == 0 {
                    continue;
                }
                let kept = if cut == 255 {
                    *pixel
                } else {
                    crate::render::web::draw::color::pixel(bytes(*pixel).map(|channel| {
                        u8::try_from(mul_div_255_round(u32::from(channel), u32::from(cut)))
                            .unwrap_or(u8::MAX)
                    }))
                };
                if let Some(target) = self.bitmap.pixel_mut(x, y) {
                    *target = lay_pixel(*target, kept, opacity);
                }
            }
        }
    }

    /// Draws `image` stretched over `area` snapped to whole pixels, as Chrome's software raster
    /// does: from the mipmap level it would pick (see [`resample`]), sampled bilinearly in
    /// sixteenths of a texel.
    pub(crate) fn draw_image(&mut self, image: &Arc<Pixmap>, area: Area, tiling: Tiling) {
        let Some((area, target)) = image_target(image, area, self.clip()) else {
            return;
        };
        self.sample_image(image, (area, target), tiling);
    }

    /// Draws the texels `source` of `image` over `area` snapped to whole pixels, as
    /// [`Canvas::draw_image`] draws a whole picture: see [`Sampled::cut`].
    pub(crate) fn draw_cut_image(
        &mut self,
        image: &Arc<Pixmap>,
        source: [f32; 4],
        area: Area,
        tiling: Tiling,
    ) {
        let Some((area, target)) = image_target(image, area, self.clip()) else {
            return;
        };
        let sampled = Sampled::cut(image, source, area, target, (tiling, self.place.base.left));
        self.blend_sampled(&sampled, target);
    }

    /// Draws `image` as [`Canvas::draw_image`] does over an `area` already placed, which may
    /// cover its edge pixels in part.
    pub(crate) fn draw_placed_image(&mut self, image: &Arc<Pixmap>, area: Area, tiling: Tiling) {
        let target = area.intersect(self.clip());
        if target.is_empty() || image.width == 0 || image.height == 0 {
            return;
        }
        self.sample_image(image, (area, target), tiling);
    }

    /// Draws the picture `part` holds texels of as the whole picture is drawn over `area`: on whole
    /// pixels, placed between them, or cut. One standing for vectors is never held in part.
    pub(crate) fn draw_part(&mut self, part: &Part, area: Area, sampling: Sampling) {
        if !part.sound() {
            return;
        }
        let edge = self.place.base.left;
        let snapped = image_target(&part.pixels, area, self.clip());
        let (sampled, target) = match sampling {
            Sampling::Mipmap(tiling) => {
                let Some((area, target)) = snapped else { return };
                (Sampled::part(part, area, target, (tiling, edge)), target)
            }
            Sampling::Placed(tiling) => {
                let target = area.intersect(self.clip());
                if target.is_empty() {
                    return;
                }
                (Sampled::part(part, area, target, (tiling, edge)), target)
            }
            Sampling::Cut(tiling, source) => {
                let Some((area, target)) = snapped else { return };
                let place = (tiling, edge);
                let Some(sampled) = Sampled::cut_part(part, source, area, target, place) else {
                    return;
                };
                (sampled, target)
            }
            Sampling::Smooth => return,
        };
        self.blend_sampled(&sampled, target);
    }

    fn sample_image(&mut self, image: &Arc<Pixmap>, (area, target): (Area, Area), tiling: Tiling) {
        let sampled = Sampled::new(image, area, target, (tiling, self.place.base.left));
        self.blend_sampled(&sampled, target);
    }

    fn blend_sampled(&mut self, sampled: &Sampled, target: Area) {
        sampled.each(|x, y, color| {
            let coverage =
                overlap(target.left, target.right, x) * overlap(target.top, target.bottom, y);
            self.blend_premultiplied(x, y, color, coverage);
        });
    }

    /// Draws `image` pixel for pixel when `area` holds it exactly on whole pixels, blending each
    /// premultiplied pixel over the page as `SkARGB32_Blitter` blends a full-coverage write,
    /// so that content drawn apart and laid on lands where Chrome's direct drawing does; pixels
    /// a clip covers only in part blend by that part. `false` when the image would be scaled
    /// or shifted.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::float_cmp,
        reason = "the area is checked to hold whole, non-negative pixels first"
    )]
    fn draw_whole(&mut self, image: &Pixmap, area: Area, target: Area) -> bool {
        let whole = |v: f64| v.fract() == 0.0;
        let exact = [area.left, area.top, area.right, area.bottom]
            .into_iter()
            .all(whole)
            && area.right - area.left == f64::from(image.width)
            && area.bottom - area.top == f64::from(image.height)
            && target.left >= 0.0
            && target.top >= 0.0;
        if !exact {
            return false;
        }
        let shaped = self.place.shaped();
        let (left, top) = (area.left as i64, area.top as i64);
        let (first, last) = (pixel(target.left.floor()), pixel(target.right.ceil()));
        let mut clips = Vec::new();
        for y in pixel(target.top.floor())..pixel(target.bottom.ceil()) {
            let vertical = overlap(target.top, target.bottom, y);
            if shaped {
                let count = usize::try_from(last.saturating_sub(first)).unwrap_or(0);
                self.place.clip_row(y, first, count, &mut clips);
            }
            let (low, high) = self.solid_run(target, y, vertical);
            let row_at = i64::from(y) - top;
            let (low, high) = if low < high
                && i64::from(low) >= left
                && i64::from(high) - left <= i64::from(image.width)
                && (0..i64::from(image.height)).contains(&row_at)
            {
                (low, high)
            } else {
                (0, 0)
            };
            if low < high {
                let start = row_at as usize * image.width as usize;
                let line = &image.pixels[start + (i64::from(low) - left) as usize
                    ..start + (i64::from(high) - left) as usize];
                let skip = (low - first) as usize;
                let row = self.bitmap.row_mut(y, low, high);
                if !shaped && line.iter().fold(u8::MAX, |all, color| all & color.a) == u8::MAX {
                    row.copy_from_slice(line);
                } else {
                    for (index, (pixel, &color)) in row.iter_mut().zip(line).enumerate() {
                        if color.a != 0 && (!shaped || clips[skip + index] == 1.0) {
                            *pixel = write_full(*pixel, color);
                        }
                    }
                }
            }
            // unclipped, the solid run is written already
            let (skip_from, skip_to) = if shaped {
                (first, first)
            } else {
                let from = low.max(first);
                (from, high.min(last).max(from))
            };
            let columns = (first..skip_from)
                .zip(0..)
                .chain((skip_to..last).zip((skip_to - first) as usize..));
            for (x, column) in columns {
                if x >= low && x < high && (!shaped || clips[column] == 1.0) {
                    continue;
                }
                let mut cut = overlap(target.left, target.right, x) * vertical;
                if shaped {
                    cut *= clips[column];
                }
                let source = (i64::from(x) - left, i64::from(y) - top);
                let Some(color) = u32::try_from(source.0)
                    .ok()
                    .zip(u32::try_from(source.1).ok())
                    .and_then(|(sx, sy)| image.pixel(sx, sy))
                else {
                    continue;
                };
                let cut = coverage_byte(cut);
                if color.a == 0 || cut == 0 {
                    continue;
                }
                if cut < 255 {
                    self.bitmap.texel(x, y, premultiplied(color), cut);
                } else {
                    self.bitmap.write(x, y, color);
                }
            }
        }
        true
    }

    /// Draws `image`, pixels standing for vector content (an SVG document or a canvas drawn
    /// apart), stretched over `area` with exact bilinear weights; shown at half its size or less
    /// it is first halved as often as it can be while it still holds the pixels shown.
    pub(crate) fn draw_smooth(&mut self, image: &Pixmap, area: Area) {
        let target = area.intersect(self.clip());
        if target.is_empty() || image.width == 0 || image.height == 0 {
            return;
        }
        if self.draw_whole(image, area, target) {
            return;
        }
        let shown = (area.right - area.left, area.bottom - area.top);
        let ratio = (f64::from(image.width) / shown.0.max(1.0))
            .min(f64::from(image.height) / shown.1.max(1.0));
        let mut reduced = None;
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "at most 32"
        )]
        let halvings = if ratio >= 2.0 {
            ratio.log2().floor().min(32.0) as u32
        } else {
            0
        };
        for _ in 0..halvings {
            let from = reduced.as_ref().unwrap_or(image);
            if from.width < 2 && from.height < 2 {
                break;
            }
            reduced = Some(halved_smoothly(from));
        }
        let image = reduced.as_ref().unwrap_or(image);
        let (width, height) = (f64::from(image.width), f64::from(image.height));
        let source = |device: u32, start: f64, end: f64, size: f64| {
            ((f64::from(device) + 0.5 - start) / (end - start))
                .mul_add(size, -0.5)
                .clamp(0.0, size - 1.0)
        };
        let (first, last) = (pixel(target.left.floor()), pixel(target.right.ceil()));
        let mut stretch = Stretch::new(
            image,
            (first..last).map(|x| source(x, area.left, area.right, width)),
        );
        // the columns covered whole
        let whole = |x: u32| coverage_byte(overlap(target.left, target.right, x)) == u8::MAX;
        let from = (first..last).find(|x| whole(*x)).unwrap_or(last);
        let to = (from..last).rfind(|x| whole(*x)).map_or(from, |x| x + 1);
        let (edge_right, edge_bottom) = self.bitmap.end();
        let plain = !self.place.shaped()
            && from >= self.bitmap.left
            && to <= edge_right
            && from < to
            && (from..to).all(whole);
        for y in pixel(target.top.floor())..pixel(target.bottom.ceil()) {
            let vertical = overlap(target.top, target.bottom, y);
            let row = source(y, area.top, area.bottom, height);
            let opaque = plain
                && vertical >= 1.0
                && (self.bitmap.top..edge_bottom).contains(&y)
                && stretch.opaque_row(row);
            if opaque {
                let within = (from - first) as usize..(to - first) as usize;
                stretch.fill(within, self.bitmap.row_mut(y, from, to));
            }
            for x in first..last {
                if opaque && (from..to).contains(&x) {
                    continue;
                }
                let coverage = overlap(target.left, target.right, x) * vertical;
                let color = bilinear(image, stretch.columns[(x - first) as usize], row);
                self.blend_texel(x, y, color, coverage);
            }
        }
    }

    /// [`Canvas::draw_warped`] where `source` maps rows to rows and columns to columns: the
    /// pixels inside it that lie between opaque texels are worked out a row at a time.
    pub(crate) fn draw_scaled(
        &mut self,
        image: Texels<'_>,
        (area, reach): (Area, Area),
        source: impl Fn(f64, f64) -> (f64, f64),
    ) {
        let target = area.intersect(self.clip());
        let scan = target.intersect(reach);
        let held = image.pixels;
        let (right, bottom) = self.bitmap.end();
        let columns = pixel(scan.left.floor())..pixel(scan.right.ceil());
        let rows = pixel(scan.top.floor())..pixel(scan.bottom.ceil());
        let texel = |at: f64, origin: u32, held: u32, size: u32| {
            let from = pixel(at.floor().max(0.0));
            let inside = at >= 0.0 && from >= origin && from + 1 < size.min(origin + held);
            inside.then(|| (from - origin, at - at.floor()))
        };
        // the columns covered whole between texels held on either side
        let across = |x: u32| {
            let whole = overlap(target.left, target.right, x) >= 1.0
                && (self.bitmap.left..right).contains(&x);
            whole
                .then(|| source(f64::from(x) + 0.5, 0.5).0)
                .and_then(|u| texel(u, image.origin.0, held.width, image.size.0))
        };
        let first = columns.clone().find(|x| across(*x).is_some());
        let many = first.map_or(0, |first| {
            (first..columns.end).take_while(|x| across(*x).is_some()).count()
        });
        let Some(first) = first.filter(|_| many > 0 && !scan.is_empty() && !self.place.shaped())
        else {
            self.draw_warped(image, (area, reach), source);
            return;
        };
        let (lefts, betweens) =
            (first..first + many as u32).filter_map(|x| across(x)).unzip();
        let mut stretch = Stretch::between(held, lefts, betweens);
        let last = first + many as u32;
        let mut warped = |canvas: &mut Self, rect: Area| {
            canvas.draw_warped(image, (area, reach.intersect(rect)), &source);
        };
        let row = |top: u32, bottom: u32, left: f64, right: f64| Area {
            left,
            top: f64::from(top),
            right,
            bottom: f64::from(bottom),
        };
        // rows left to the way above, gathered while they follow one another
        let mut left_out = rows.start;
        for y in rows.clone() {
            let v = source(0.5, f64::from(y) + 0.5).1;
            let whole = overlap(target.top, target.bottom, y) >= 1.0
                && (self.bitmap.top..bottom).contains(&y);
            let Some((top, down)) =
                texel(v, image.origin.1, held.height, image.size.1).filter(|_| whole)
            else {
                continue;
            };
            if !stretch.opaque_between(top, down) {
                continue;
            }
            if left_out < y {
                warped(self, row(left_out, y, scan.left, scan.right));
            }
            left_out = y + 1;
            stretch.fill(0..many, self.bitmap.row_mut(y, first, last));
            for (from, to) in [(scan.left, f64::from(first)), (f64::from(last), scan.right)] {
                if from < to {
                    warped(self, row(y, y + 1, from, to));
                }
            }
        }
        if left_out < rows.end {
            warped(self, row(left_out, rows.end, scan.left, scan.right));
        }
    }

    /// Draws `image` over `area`, each device pixel sampled where `source` maps its center;
    /// pixels outside `reach` are left alone, as their samples would be clear.
    pub(crate) fn draw_warped(
        &mut self,
        image: Texels<'_>,
        (area, reach): (Area, Area),
        source: impl Fn(f64, f64) -> (f64, f64),
    ) {
        let target = area.intersect(self.clip());
        let scan = target.intersect(reach);
        if scan.is_empty() || image.size.0 == 0 || image.size.1 == 0 {
            return;
        }
        let (width, height) = (f64::from(image.size.0), f64::from(image.size.1));
        for y in pixel(scan.top.floor())..pixel(scan.bottom.ceil()) {
            let vertical = overlap(target.top, target.bottom, y);
            for x in pixel(scan.left.floor())..pixel(scan.right.ceil()) {
                let (u, v) = source(f64::from(x) + 0.5, f64::from(y) + 0.5);
                if !(u > -1.0 && v > -1.0 && u < width && v < height) {
                    continue;
                }
                let color = sample(image, u, v);
                if color.a > 0 {
                    let coverage = overlap(target.left, target.right, x) * vertical;
                    self.blend_texel(x, y, color, coverage);
                }
            }
        }
    }

    /// Runs one primitive of a lowered stream.
    pub(crate) fn apply(&mut self, op: &Op) {
        match op {
            Op::Convolve {
                image,
                weights,
                bias,
                factor,
                vertical,
            } => {
                let width = image.width as usize;
                for (index, target) in self.bitmap.pixels.pixels.iter_mut().enumerate() {
                    let (x, y) = (index % width, index / width);
                    let mut sum = [u64::from(*bias); 4];
                    for (i, w) in weights.iter().enumerate() {
                        let at = |pos: usize| (pos + i).checked_sub(weights.len() / 2);
                        let Some((sx, sy)) = (if *vertical {
                            at(y).map(|row| (x, row))
                        } else {
                            at(x).map(|col| (col, y))
                        }) else {
                            continue;
                        };
                        if sx >= width || sy >= image.height as usize {
                            continue;
                        }
                        for (s, c) in sum.iter_mut().zip(bytes(image.pixels[sy * width + sx])) {
                            *s += u64::from(c) * u64::from(*w);
                        }
                    }
                    *target = super::color::pixel(
                        sum.map(|v| u8::try_from((v * u64::from(*factor)) >> 32).unwrap_or(255)),
                    );
                }
            }
            Op::Prepared { image, replace } => {
                for (dst, src) in self.bitmap.pixels.pixels.iter_mut().zip(&image.pixels) {
                    *dst = if *replace {
                        *src
                    } else {
                        lay_pixel(*dst, *src, 255)
                    };
                }
            }
            Op::PushLayer(frame) => self.open_layer(Frame::clear(*frame)),
            Op::PopLayer(opacity) => self.pop_layer(*opacity),
            Op::Solid {
                rows: [left, top, right, bottom],
                color,
            } => {
                for y in *top..*bottom {
                    self.bitmap.row_mut(y, *left, *right).fill(*color);
                }
            }
            Op::Runs { color, runs } => {
                let mut paint = Paint::new(&mut self.bitmap.pixels, *color);
                for run in runs.iter() {
                    paint.run(run.y, (run.x, run.x + run.len), run.coverage, run.blit);
                }
            }
            Op::Mask {
                mask,
                origin,
                rect,
                color,
            } => {
                self.bitmap
                    .blit_mask(mask, *origin, *rect, skia::skia_color(*color));
            }
            Op::Shadow {
                color,
                origin: (left, top),
                mask,
            } => {
                let frame = &mut self.bitmap;
                let mut blit = ShadowBlit {
                    frame,
                    paint: shadow_paint(*color),
                    last: None,
                };
                for (y, row) in (*top..).zip(mask.alpha.chunks_exact(mask.width.max(1))) {
                    blit.row(y, *left, row);
                }
            }
            Op::Image(sampled) => {
                sampled.each(|x, y, color| {
                    #[allow(clippy::cast_possible_truncation, reason = "premultiplied bytes")]
                    let texel = color.map(|channel| channel.min(255) as u8);
                    self.bitmap.texel(x, y, texel, 255);
                });
            }
            Op::Pixels {
                image,
                origin,
                rect: [left, top, right, bottom],
                alpha,
            } => {
                for y in *top..*bottom {
                    for x in *left..*right {
                        let at = (i64::from(x) - origin.0, i64::from(y) - origin.1);
                        let color = u32::try_from(at.0)
                            .ok()
                            .zip(u32::try_from(at.1).ok())
                            .and_then(|(column, row)| image.pixel(column, row));
                        let Some(color) = color.filter(|color| color.a > 0) else {
                            continue;
                        };
                        if let Some(pixel) = self.bitmap.pixel_mut(x, y) {
                            let color =
                                crate::render::web::draw::color::pixel(premultiplied(color));
                            *pixel = lay_pixel(*pixel, color, *alpha);
                        }
                    }
                }
            }
            Op::Picture {
                image,
                origin,
                rect: [left, top, right, bottom],
            } => {
                for y in *top..*bottom {
                    for x in *left..*right {
                        let at = (i64::from(x) - origin.0, i64::from(y) - origin.1);
                        let color = u32::try_from(at.0)
                            .ok()
                            .zip(u32::try_from(at.1).ok())
                            .and_then(|(column, row)| image.pixel(column, row));
                        if let Some(color) = color.filter(|color| color.a > 0) {
                            self.bitmap.write(x, y, color);
                        }
                    }
                }
            }
        }
    }

    /// Runs `filter` over the canvas's premultiplied pixels, as Skia's image filters run.
    pub(crate) fn premultiplied(&mut self, filter: impl FnOnce((&mut Pixmap, (u32, u32)))) {
        filter((&mut self.bitmap.pixels, (self.bitmap.left, self.bitmap.top)));
    }

    /// Filters what is painted inside `area` as `backdrop-filter` does; where a rounded clip
    /// covers a pixel only in part, the filtered pixel is laid over the one it replaces at that
    /// coverage, as the layer Chrome filters into is laid back through its clip.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the area lies inside the canvas"
    )]
    pub(crate) fn backdrop(
        &mut self,
        area: Area,
        chain: &crate::render::web::draw::filters::Chain,
    ) {
        self.backdrop_with(area, |bitmap| {
            super::filters::filter_backdrop(bitmap, area, chain)
        });
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "the area lies inside the canvas"
    )]
    pub(super) fn backdrop_with(
        &mut self,
        area: Area,
        filter: impl FnOnce((&mut Pixmap, (u32, u32))),
    ) {
        if !self.place.shaped() {
            self.premultiplied(filter);
            return;
        }
        let held = self.bitmap.rect();
        let held = Area {
            left: f64::from(held.left),
            top: f64::from(held.top),
            right: f64::from(held.right),
            bottom: f64::from(held.bottom),
        };
        let shown = area.intersect(held);
        if shown.is_empty() {
            return;
        }
        let (left, top) = (pixel(shown.left.floor()), pixel(shown.top.floor()));
        let (right, bottom) = (pixel(shown.right.ceil()), pixel(shown.bottom.ceil()));
        let mut before = Vec::with_capacity(((right - left) * (bottom - top)) as usize);
        for y in top..bottom {
            before.extend_from_slice(self.bitmap.row(y, left, right));
        }
        self.premultiplied(filter);
        let width = (right - left) as usize;
        for y in top..bottom {
            for x in left..right {
                let cut = coverage_byte(self.place.clip_coverage(x, y));
                if cut == 255 {
                    continue;
                }
                let under = before[(y - top) as usize * width + (x - left) as usize];
                if let Some(pixel) = self.bitmap.pixel_mut(x, y) {
                    let filtered = bytes(*pixel);
                    *pixel = if cut == 0 {
                        under
                    } else {
                        crate::render::web::draw::color::pixel(pipeline_over(
                            filtered,
                            bytes(under),
                            cut,
                        ))
                    };
                }
            }
        }
    }

    /// The canvas's pixels, straight.
    pub(crate) fn finish(self) -> Pixmap {
        let mut pixels = self.bitmap.pixels;
        unpremultiply(&mut pixels);
        pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INK: Rgba = Rgba::opaque(10, 20, 30);

    fn area(left: f64, top: f64, right: f64, bottom: f64) -> Area {
        Area {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn a_circle_under_two_rounded_clips_fills_through_their_intersection_as_one_aa_clip() {
        let outer = Rounded::new(area(0.0, 0.0, 60.0, 50.0), [(6.0, 6.0); 4]);
        let inner = Rounded::new(area(0.0, 0.0, 60.0, 50.0), [(8.0, 8.0); 4]);
        let circle = Rounded::new(area(10.0, 8.0, 42.0, 40.0), [(16.0, 16.0); 4]);
        let ink = Rgba::opaque(209, 209, 209);
        let mut nested = Canvas::new(60, 50);
        nested.push_rounded_clip(outer);
        nested.push_rounded_clip(inner);
        nested.fill_rounded(circle, ink);
        let pixels = IntRect::new(0, 0, 60, 50);
        let (first, second) = (
            nested.place.clip_mask(&outer, pixels),
            nested.place.clip_mask(&inner, pixels),
        );
        let merged = per_pixel(pixels, |x, y| {
            mul_div_255_round(u32::from(first.byte(x, y)), u32::from(second.byte(x, y))) as u8
        });
        let mut once = Canvas::new(60, 50);
        once.place.push_coverage_clip(pixels, merged);
        once.fill_rounded(circle, ink);
        assert_eq!(nested.bitmap.pixels, once.bitmap.pixels);
    }

    #[test]
    fn a_translucent_layer_lays_its_whole_pixels_through_a_rounded_clip_as_the_pipeline_does() {
        let mut canvas = Canvas::new(40, 40);
        let under = Rgba::opaque(58, 90, 122);
        canvas.fill(area(0.0, 0.0, 40.0, 40.0), under);
        canvas.push_rounded_clip(Rounded::new(area(4.0, 4.0, 36.0, 36.0), [(8.0, 8.0); 4]));
        canvas.push_layer(None);
        canvas.fill(area(0.0, 0.0, 40.0, 40.0), Rgba::WHITE);
        canvas.pop_layer(204);
        canvas.pop_clip();
        // Chrome's: 204 + 58 * 51 / 255 rounded, where the sprite blend floors to 215
        assert_eq!(
            canvas.bitmap.pixel(20, 20),
            Some(Rgba::opaque(216, 222, 228))
        );
    }

    fn painted(bitmap: &Pixmap) -> Vec<(u32, u32)> {
        (0..bitmap.height)
            .flat_map(|y| (0..bitmap.width).map(move |x| (x, y)))
            .filter(|(x, y)| bitmap.pixel(*x, *y) != Some(Rgba::TRANSPARENT))
            .collect()
    }

    #[test]
    fn four_texels_of_one_color_sample_to_that_color_wherever_the_sample_falls() {
        let steps = [
            0.0,
            1.0e-9,
            0.1,
            0.25,
            1.0 / 3.0,
            0.5,
            0.7,
            0.999_999,
            1.0 - f64::EPSILON,
        ];
        for alpha in [1, 2, 77, 128, 200, 254, 255] {
            for value in [0, 1, 17, 127, 128, 254, 255] {
                let color = Rgba::new(value, 255 - value, value / 2, alpha);
                for &across in &steps {
                    for &down in &steps {
                        assert_eq!(mean([color; 4], (across, down)), color, "{across} {down}");
                    }
                }
            }
        }
        let clear = Rgba::new(255, 255, 255, 0);
        assert_eq!(mean([clear; 4], (0.3, 0.6)), Rgba::TRANSPARENT);
        assert_eq!(weighed([clear; 4], (0.3, 0.6)), Rgba::TRANSPARENT);
    }

    #[test]
    fn opaque_rects_on_whole_pixels_fill_as_skia_draws_them() {
        let layer = IntRect::new(0, 0, 900, 700);
        let windows = [
            IntRect::new(0, 0, 508, 508),
            IntRect::new(253, 250, 761, 700),
        ];
        let rects = [
            area(0.0, 0.0, 900.0, 700.0),
            area(10.0, 250.0, 600.0, 260.0),
            area(253.0, 253.0, 255.0, 254.0),
            area(300.0, 100.0, 301.0, 600.0),
            area(-40.0, 3.0, 2.0, 4.0),
            area(-3.0e7, 20.0, 9.0e7, 3.5e8),
        ];
        for window in windows {
            for rect in rects {
                for clip in [None, Some(area(5.0, 7.0, 260.0, 300.0))] {
                    let mut fast = Canvas::page_window(window, layer, ChromeTiles::SOFTWARE);
                    fast.fill(area(0.0, 0.0, 508.0, 508.0), Rgba::new(90, 90, 90, 128));
                    if let Some(clip) = clip {
                        fast.push_clip(clip);
                    }
                    let mut skia = fast.clone();
                    #[allow(clippy::cast_possible_truncation, reason = "whole test pixels")]
                    let sides = [rect.left, rect.top, rect.right, rect.bottom].map(|v| v as f32);
                    assert!(skia.skia(&Shape::Rect(sides), rect, INK));
                    fast.fill(rect, INK);
                    assert_eq!(fast.bitmap, skia.bitmap, "{rect:?} in {window:?}");
                }
            }
        }
    }

    #[test]
    fn fills_under_shaped_clips_blend_each_pixel_as_alone() {
        let rounded = Rounded::new(area(3.25, 2.5, 53.25, 32.5), [(9.5, 6.0); 4]);
        let triangle = Polygon::new(vec![(0.0, 0.0), (60.0, 4.0), (10.0, 40.0)], false);
        let mut fast = Canvas::new(64, 48);
        fast.fill(area(0.0, 0.0, 64.0, 48.0), Rgba::new(200, 100, 0, 90));
        fast.push_rounded_clip(rounded);
        fast.push_polygon_clip(triangle);
        let mut alone = fast.clone();
        let fill = area(1.5, 0.25, 62.0, 47.5);
        let color = Rgba::new(10, 200, 90, 180);
        fast.fill(fill, color);
        let inside = fill.intersect(alone.clip());
        for y in pixel(inside.top.floor())..pixel(inside.bottom.ceil()) {
            for x in pixel(inside.left.floor())..pixel(inside.right.ceil()) {
                let coverage =
                    overlap(inside.left, inside.right, x) * overlap(inside.top, inside.bottom, y);
                alone.blend(x, y, color, coverage);
            }
        }
        assert_eq!(fast.bitmap, alone.bitmap);
    }

    #[test]
    fn the_alpha_table_holds_each_byte_over_255_to_the_bit() {
        for alpha in 0..=u8::MAX {
            let fraction = ALPHA_FRACTIONS[usize::from(alpha)];
            assert_eq!(fraction.to_bits(), (f64::from(alpha) / 255.0).to_bits());
        }
    }

    #[test]
    fn fill_covers_partial_pixels_proportionally() {
        let mut canvas = Canvas::new(4, 1);
        canvas.fill(area(0.5, 0.0, 2.0, 1.0), INK);
        let bitmap = canvas.finish();
        assert_eq!(bitmap.pixel(0, 0), Some(Rgba::new(10, 20, 30, 127)));
        assert_eq!(bitmap.pixel(1, 0), Some(INK));
        assert_eq!(bitmap.pixel(2, 0), Some(Rgba::TRANSPARENT));
    }

    #[test]
    fn nested_clips_intersect_and_pop() {
        let mut canvas = Canvas::new(10, 10);
        canvas.push_clip(area(2.0, 2.0, 8.0, 8.0));
        canvas.push_clip(area(5.0, 0.0, 10.0, 4.0));
        canvas.fill(area(0.0, 0.0, 10.0, 10.0), INK);
        canvas.pop_clip();
        canvas.fill(area(2.0, 7.0, 3.0, 8.0), INK);
        canvas.pop_clip();
        canvas.pop_clip();
        canvas.fill(area(9.0, 9.0, 10.0, 10.0), INK);
        let mut expected: Vec<(u32, u32)> =
            (2..4).flat_map(|y| (5..8).map(move |x| (x, y))).collect();
        expected.extend([(2, 7), (9, 9)]);
        assert_eq!(painted(&canvas.finish()), expected);
    }

    #[test]
    fn mask_draws_inside_the_clip_only() {
        let mask = GlyphMask {
            width: 3,
            height: 2,
            alpha: vec![255, 255, 255, 255, 0, 128],
        };
        let mut canvas = Canvas::new(6, 4);
        canvas.push_clip(area(0.0, 0.0, 4.0, 4.0));
        canvas.draw_mask(&mask, 2, 1, INK);
        canvas.draw_mask(&mask, -10, -10, INK);
        let bitmap = canvas.finish();
        assert_eq!(painted(&bitmap), [(2, 1), (3, 1), (2, 2)]);
    }

    #[test]
    fn mask_scales_by_fractional_clip_edges() {
        let mask = GlyphMask {
            width: 1,
            height: 1,
            alpha: vec![255],
        };
        let mut canvas = Canvas::new(2, 1);
        canvas.push_clip(area(0.0, 0.0, 0.5, 1.0));
        canvas.draw_mask(&mask, 0, 0, INK);
        assert_eq!(
            canvas.finish().pixel(0, 0),
            Some(Rgba::new(10, 20, 30, 128))
        );
    }

    #[test]
    fn image_scales_bilinearly_across_its_area() {
        let image = Pixmap {
            width: 2,
            height: 1,
            pixels: vec![Rgba::BLACK, Rgba::WHITE],
        };
        let mut canvas = Canvas::new(4, 1);
        canvas.draw_image(&Arc::new(image), area(0.0, 0.0, 4.0, 1.0), Tiling::PAGE);
        let levels: Vec<u8> = canvas.finish().pixels.iter().map(|pixel| pixel.r).collect();
        assert_eq!(levels, [0, 63, 191, 255]);
    }

    #[test]
    fn images_shown_at_a_quarter_are_halved_twice_before_sampling() {
        let pixels = (0..64).map(|i| {
            if (i % 8 + i / 8) % 2 == 0 {
                Rgba::BLACK
            } else {
                Rgba::WHITE
            }
        });
        let image = Pixmap {
            width: 8,
            height: 8,
            pixels: pixels.collect(),
        };
        let mut canvas = Canvas::new(2, 2);
        canvas.draw_image(&Arc::new(image), area(0.0, 0.0, 2.0, 2.0), Tiling::PAGE);
        let levels: Vec<u8> = canvas.finish().pixels.iter().map(|pixel| pixel.r).collect();
        assert_eq!(
            levels, [127; 4],
            "a checkerboard averages to gray instead of aliasing"
        );
    }

    #[test]
    fn translucent_images_blend_over_opaque_pixels_in_premultiplied_bytes() {
        let image = Pixmap {
            width: 1,
            height: 1,
            pixels: vec![Rgba::new(255, 0, 0, 128)],
        };
        let mut canvas = Canvas::new(1, 1);
        canvas.fill(area(0.0, 0.0, 1.0, 1.0), Rgba::WHITE);
        canvas.draw_image(&Arc::new(image), area(0.0, 0.0, 1.0, 1.0), Tiling::PAGE);
        assert_eq!(
            canvas.finish().pixel(0, 0),
            Some(Rgba::opaque(255, 127, 127))
        );
    }

    #[test]
    fn image_blends_premultiplied_alpha_inside_the_clip() {
        let image = Pixmap {
            width: 2,
            height: 1,
            pixels: vec![Rgba::new(255, 0, 0, 255), Rgba::TRANSPARENT],
        };
        let mut canvas = Canvas::new(4, 2);
        canvas.push_clip(area(0.0, 0.0, 4.0, 1.0));
        canvas.draw_image(&Arc::new(image), area(0.0, 0.0, 4.0, 2.0), Tiling::PAGE);
        let bitmap = canvas.finish();
        assert_eq!(bitmap.pixel(0, 0), Some(Rgba::new(255, 0, 0, 255)));
        assert_eq!(bitmap.pixel(1, 0), Some(Rgba::new(255, 0, 0, 191)));
        assert_eq!(bitmap.pixel(3, 0), Some(Rgba::TRANSPARENT));
        assert_eq!(bitmap.pixel(0, 1), Some(Rgba::TRANSPARENT));
    }

    fn round(left: f64, top: f64, side: f64) -> Rounded {
        let radius = side / 2.0;
        Rounded::new(
            area(left, top, left + side, top + side),
            [(radius, radius); 4],
        )
    }

    fn grey(bitmap: &Pixmap, x: u32, y: u32) -> u8 {
        bitmap.pixel(x, y).map_or(0, |pixel| pixel.r)
    }

    #[test]
    fn a_picture_cut_round_blends_its_edge_as_chrome_blends_a_bitmap() {
        let black = Pixmap {
            width: 32,
            height: 32,
            pixels: vec![Rgba::BLACK; 32 * 32],
        };
        let mut canvas = Canvas::new(40, 40);
        canvas.fill(area(0.0, 0.0, 40.0, 40.0), Rgba::WHITE);
        canvas.push_rounded_clip(round(4.0, 4.0, 32.0));
        canvas.draw_image(&Arc::new(black), area(4.0, 4.0, 36.0, 36.0), Tiling::PAGE);
        canvas.pop_clip();
        let bitmap = canvas.finish();
        let edge = [
            (12, 5, 237),
            (13, 5, 115),
            (10, 6, 248),
            (11, 6, 140),
            (9, 7, 240),
        ];
        for (x, y, chrome) in edge {
            assert_eq!(grey(&bitmap, x, y), chrome, "pixel {x}, {y}");
        }
        assert_eq!(grey(&bitmap, 20, 20), 0);
    }

    fn clipped_layer(fills: &[Rgba]) -> Pixmap {
        let mut canvas = Canvas::new(40, 40);
        canvas.fill(area(0.0, 0.0, 40.0, 40.0), Rgba::WHITE);
        canvas.push_rounded_clip(round(4.0, 4.0, 32.0));
        canvas.push_layer(None);
        for color in fills {
            canvas.fill(area(0.0, 0.0, 40.0, 40.0), *color);
        }
        canvas.pop_layer(255);
        canvas.pop_clip();
        canvas.finish()
    }

    #[test]
    fn a_layer_opened_in_a_rounded_clip_is_cut_once_as_it_is_laid_down() {
        let covered = clipped_layer(&[Rgba::new(255, 0, 0, 255), Rgba::new(0, 0, 255, 255)]);
        assert_eq!(covered, clipped_layer(&[Rgba::new(0, 0, 255, 255)]));
        let edge = covered.pixel(13, 5).map(|pixel| pixel.b);
        assert!(edge.is_some_and(|blue| blue == 255), "{edge:?}");
        assert!(
            covered
                .pixel(13, 5)
                .is_some_and(|pixel| pixel.r > 0 && pixel.r < 255)
        );
    }

    #[test]
    fn a_border_covering_all_its_clip_leaves_is_filled_as_the_outside_of_its_inner_curve() {
        let mut canvas = Canvas::new(250, 44);
        canvas.fill(area(0.0, 0.0, 250.0, 44.0), Rgba::WHITE);
        canvas.push_rounded_clip(Rounded::new(area(123.0, 5.0, 231.0, 37.0), [(6.0, 6.0); 4]));
        canvas.push_layer(None);
        canvas.fill(area(123.0, 5.0, 231.0, 37.0), Rgba::opaque(31, 136, 61));
        canvas.fill_ring(
            Rounded::new(area(119.0, 1.0, 235.0, 41.0), [(10.0, 10.0); 4]),
            Rounded::new(area(124.0, 6.0, 230.0, 36.0), [(5.0, 5.0); 4]),
            [Rgba::new(31, 35, 40, 38); 4],
            [5.0; 4],
        );
        canvas.pop_layer(255);
        canvas.pop_clip();
        let bitmap = canvas.finish();
        let chrome = [
            ((124, 8), (31, 124, 58)),
            ((229, 8), (31, 124, 58)),
            ((124, 10), (31, 135, 60)),
            ((124, 33), (31, 124, 58)),
            ((229, 33), (31, 124, 58)),
        ];
        for ((x, y), (r, g, b)) in chrome {
            let pixel = bitmap.pixel(x, y).map(|p| (p.r, p.g, p.b));
            assert_eq!(pixel, Some((r, g, b)), "pixel {x}, {y}");
        }
    }

    #[test]
    fn a_path_under_a_rounded_clip_blends_as_skia_does_in_each_tile() {
        use crate::render::web::vector::{FillRule, SkiaPath, SkiaPoint, SkiaVerb};
        let icon = |top: f32| {
            let point = |x: f32, y: f32| SkiaPoint::new(x + 33.0, y + top);
            let mut path = SkiaPath::new(FillRule::NonZero);
            for verb in [
                SkiaVerb::Move(point(2.0, 2.0)),
                SkiaVerb::Cubic(point(2.0, 1.0), point(3.0, 0.0), point(4.0, 0.0)),
                SkiaVerb::Line(point(14.0, 0.0)),
                SkiaVerb::Line(point(14.0, 16.0)),
                SkiaVerb::Line(point(2.0, 16.0)),
                SkiaVerb::Close,
                SkiaVerb::Move(point(3.5, 2.0)),
                SkiaVerb::Line(point(3.5, 14.0)),
                SkiaVerb::Line(point(12.5, 14.0)),
                SkiaVerb::Line(point(12.5, 2.0)),
                SkiaVerb::Close,
            ] {
                path.push(verb);
            }
            path.resolve_convexity();
            SkiaFigure::Path(path)
        };
        let mut canvas = Canvas::page(992, 900, ChromeTiles::SOFTWARE);
        canvas.fill(area(0.0, 0.0, 992.0, 900.0), Rgba::WHITE);
        canvas.push_rounded_clip(Rounded::new(
            area(16.0, 347.0, 712.0, 839.0),
            [(0.0, 0.0), (0.0, 0.0), (6.0, 6.0), (6.0, 6.0)],
        ));
        // the clip starts inside the second row of tiles and stays anti-aliased there; the
        // third row of tiles it covers from their first row, as a plain clip
        for top in [359.0, 607.0] {
            canvas.draw_figure(&icon(top), Rgba::opaque(89, 99, 110));
        }
        canvas.pop_clip();
        let bitmap = canvas.finish();
        for (rows, chrome) in [(361..373, (172, 177, 183)), (609..621, (171, 176, 182))] {
            for y in rows {
                for x in [36, 45] {
                    let pixel = bitmap.pixel(x, y).map(|p| (p.r, p.g, p.b));
                    assert_eq!(pixel, Some(chrome), "pixel {x}, {y}");
                }
            }
        }
    }

    #[test]
    fn the_sides_of_a_ring_missing_its_top_overlap_where_their_miters_round_alike() {
        let mut canvas = Canvas::page(992, 900, ChromeTiles::SOFTWARE);
        canvas.fill(area(0.0, 0.0, 992.0, 900.0), Rgba::WHITE);
        let outer = Rounded::new(
            area(16.0, 347.0, 712.0, 839.0),
            [(0.0, 0.0), (0.0, 0.0), (6.0, 6.0), (6.0, 6.0)],
        );
        let inner = Rounded::new(
            area(17.0, 347.0, 711.0, 838.0),
            [(0.0, 0.0), (0.0, 0.0), (5.0, 5.0), (5.0, 5.0)],
        );
        let color = Rgba::new(209, 217, 224, 255);
        canvas.fill_ring(outer, inner, [color; 4], [0.0, 1.0, 1.0, 1.0]);
        let page = canvas.finish();
        let chrome = [
            (709, 836, 220),
            (710, 837, 245),
            (708, 837, 216),
            (711, 834, 222),
            (18, 836, 233),
            (19, 837, 216),
            (17, 837, 248),
        ];
        for (x, y, grey_chrome) in chrome {
            assert_eq!(grey(&page, x, y), grey_chrome, "pixel {x}, {y}");
        }
    }

    #[test]
    fn a_rounded_ring_missing_a_side_is_cut_from_two_clips() {
        let mut canvas = Canvas::new(60, 40);
        canvas.fill(area(0.0, 0.0, 60.0, 40.0), Rgba::WHITE);
        let outer = Rounded::new(
            area(6.0, 0.0, 56.0, 30.0),
            [(0.0, 0.0), (0.0, 0.0), (6.0, 6.0), (6.0, 6.0)],
        );
        let inner = Rounded::new(
            area(7.0, 0.0, 55.0, 29.0),
            [(0.0, 0.0), (0.0, 0.0), (5.0, 5.0), (5.0, 5.0)],
        );
        let color = Rgba::new(209, 217, 224, 255);
        canvas.fill_ring(outer, inner, [color; 4], [0.0, 1.0, 1.0, 1.0]);
        let bitmap = canvas.finish();
        let chrome = [
            (6, 23, 209),
            (6, 24, 213),
            (6, 25, 222),
            (6, 26, 241),
            (7, 24, 251),
            (7, 26, 221),
            (7, 27, 222),
            (7, 28, 248),
            (8, 28, 210),
            (9, 28, 216),
            (10, 28, 237),
            (11, 28, 250),
            (9, 29, 238),
            (10, 29, 224),
            (11, 29, 213),
        ];
        for (x, y, grey_chrome) in chrome {
            assert_eq!(grey(&bitmap, x, y), grey_chrome, "pixel {x}, {y}");
        }
    }

    #[test]
    fn a_ring_missing_sides_draws_alike_on_a_canvas_cropped_off_the_corner() {
        let ring = |canvas: &mut Canvas| {
            let outer = Rounded::new(area(10.0, 10.0, 30.0, 30.0), [(3.0, 3.0); 4]);
            let inner = Rounded::new(
                area(13.0, 10.0, 30.0, 27.0),
                [(0.0, 0.0), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0)],
            );
            canvas.fill_ring(outer, inner, [Rgba::WHITE; 4], [0.0, 0.0, 3.0, 3.0]);
        };
        let mut whole = Canvas::new(40, 40);
        ring(&mut whole);
        let whole = whole.finish();
        let mut cropped = Canvas::cropped(IntRect::new(6, 6, 34, 34));
        ring(&mut cropped);
        let cropped = cropped.finish();
        assert_eq!(whole.pixel(11, 20), Some(Rgba::WHITE));
        for y in 6..34 {
            for x in 6..34 {
                assert_eq!(
                    cropped.pixel(x - 6, y - 6),
                    whole.pixel(x, y),
                    "pixel {x}, {y}"
                );
            }
        }
    }

    #[test]
    fn a_ring_shows_no_corner_between_two_sides_it_does_not_show() {
        let mut canvas = Canvas::new(240, 40);
        canvas.fill(area(0.0, 0.0, 240.0, 40.0), Rgba::WHITE);
        let round = [(6.0, 6.0), (6.0, 6.0), (0.0, 0.0), (0.0, 0.0)];
        let outer = Rounded::new(area(17.0, 6.0, 217.0, 37.0), round);
        let inner = Rounded::new(area(17.0, 6.0, 217.0, 36.0), round);
        let color = Rgba::new(209, 217, 224, 255);
        canvas.fill_ring(outer, inner, [color; 4], [0.0, 0.0, 1.0, 0.0]);
        let bitmap = canvas.finish();
        for (x, y) in [(17, 9), (18, 7), (20, 6), (213, 6), (216, 9)] {
            assert_eq!(grey(&bitmap, x, y), 255, "pixel {x}, {y}");
        }
        for x in [17, 100, 216] {
            assert_eq!(grey(&bitmap, x, 36), 209, "pixel {x}, 36");
        }
    }

    fn page_shadow_of_circle(window: IntRect) -> Pixmap {
        use crate::render::web::draw::shade::{self, BoxShadow, Cast, Keeping};
        let mut canvas = Canvas::page_window(window, IntRect::from_size(992, 900), ChromeTiles::SOFTWARE);
        canvas.fill(area(0.0, 0.0, 992.0, 900.0), Rgba::WHITE);
        let (left, top) = (f64::from(744 - window.left), f64::from(718 - window.top));
        let shadow = BoxShadow {
            element: round(left, top, 32.0),
            cast: Cast::Outer {
                shape: round(left - 1.0, top - 1.0, 34.0),
                square: false,
            },
            sigma: 0.0,
            color: Rgba::new(31, 35, 40, 38),
        };
        shade::draw(&mut canvas, &shadow, Keeping::Alone);
        canvas.finish()
    }

    #[test]
    fn an_unblurred_shadow_around_a_round_element_is_drawn_tile_by_tile_as_chrome_draws_it() {
        let page = page_shadow_of_circle(IntRect::from_size(992, 900));
        let chrome = [
            (754, 252),
            (755, 241),
            (756, 232),
            (757, 228),
            (758, 226),
            (759, 223),
            (760, 224),
            (761, 228),
            (762, 232),
            (763, 233),
            (764, 241),
            (765, 252),
        ];
        for (x, grey_chrome) in chrome {
            assert_eq!(grey(&page, x, 717), grey_chrome, "pixel {x}, 717");
        }
        let window = IntRect::new(700, 700, 800, 760);
        let part = page_shadow_of_circle(window);
        for x in 700..800 {
            for y in 700..760 {
                assert_eq!(
                    part.pixel((x - 700) as u32, (y - 700) as u32),
                    page.pixel(x as u32, y as u32),
                    "pixel {x}, {y}"
                );
            }
        }
    }

    #[test]
    fn an_unblurred_shadow_is_scanned_inside_a_clip_on_whole_pixels() {
        use crate::render::web::draw::shade::{self, BoxShadow, Cast, Keeping};
        let mut canvas = Canvas::page(992, 900, ChromeTiles::SOFTWARE);
        canvas.fill(area(0.0, 0.0, 992.0, 900.0), Rgba::WHITE);
        canvas.push_clip(area(744.0, 665.0, 968.0, 766.0));
        let shadow = BoxShadow {
            element: round(744.0, 718.0, 32.0),
            cast: Cast::Outer {
                shape: round(743.0, 717.0, 34.0),
                square: false,
            },
            sigma: 0.0,
            color: Rgba::new(31, 35, 40, 38),
        };
        shade::draw(&mut canvas, &shadow, Keeping::Alone);
        canvas.pop_clip();
        let page = canvas.finish();
        let chrome = [
            (726, 248),
            (727, 233),
            (728, 226),
            (729, 232),
            (730, 242),
            (731, 248),
            (732, 251),
            (733, 254),
            (734, 254),
            (735, 251),
            (736, 248),
            (737, 242),
            (738, 232),
            (739, 224),
            (740, 231),
            (741, 249),
        ];
        for (y, grey_chrome) in chrome {
            assert_eq!(grey(&page, 744, y), grey_chrome, "pixel 744, {y}");
        }
    }

    #[test]
    fn a_round_element_is_clipped_out_of_its_flat_shadow_with_soft_edges() {
        let mut canvas = Canvas::new(40, 40);
        canvas.fill(area(0.0, 0.0, 40.0, 40.0), Rgba::WHITE);
        let shadow = crate::render::web::draw::shade::BoxShadow {
            element: round(4.0, 4.0, 32.0),
            cast: crate::render::web::draw::shade::Cast::Outer {
                shape: round(3.0, 3.0, 34.0),
                square: false,
            },
            sigma: 0.0,
            color: Rgba::new(31, 35, 40, 38),
        };
        crate::render::web::draw::shade::draw(
            &mut canvas,
            &shadow,
            crate::render::web::draw::shade::Keeping::Alone,
        );
        let bitmap = canvas.finish();
        let chrome = [
            (17, 3, 229),
            (20, 3, 223),
            (16, 4, 243),
            (19, 4, 254),
            (20, 5, 255),
        ];
        for (x, y, grey_chrome) in chrome {
            assert_eq!(grey(&bitmap, x, y), grey_chrome, "pixel {x}, {y}");
        }
    }

    fn shadow_of_circle(left: f64, top: f64, drop: f64, sigma: f64) -> Pixmap {
        use crate::render::web::draw::shade::{self, BoxShadow, Cast, Keeping};
        let mut canvas = Canvas::new(60, 100);
        canvas.fill(area(0.0, 0.0, 60.0, 100.0), Rgba::WHITE);
        let shadow = BoxShadow {
            element: round(left, top, 32.0),
            cast: Cast::Outer {
                shape: round(left, top + drop, 32.0),
                square: false,
            },
            sigma,
            color: Rgba::new(0, 0, 0, 128),
        };
        shade::draw(&mut canvas, &shadow, Keeping::Alone);
        canvas.finish()
    }

    #[test]
    fn a_blurred_circle_is_drawn_into_its_mask_from_the_corner_skia_lays_the_mask_at() {
        let bitmap = shadow_of_circle(8.0, 4.0, 50.0, 2.0);
        let chrome = [
            (33, 77, 132),
            (37, 78, 194),
            (38, 79, 223),
            (35, 80, 186),
            (40, 80, 249),
            (36, 81, 217),
            (40, 82, 253),
            (14, 77, 132),
            (10, 80, 219),
        ];
        for (x, y, grey_chrome) in chrome {
            assert_eq!(grey(&bitmap, x, y), grey_chrome, "pixel {x}, {y}");
        }
    }

    #[test]
    fn an_unblurred_shadow_of_a_round_element_takes_the_run_based_blitter() {
        let bitmap = shadow_of_circle(8.0, 4.0, 50.0, 0.0);
        let chrome = [
            (18, 54, 255),
            (19, 54, 216),
            (23, 54, 132),
            (28, 54, 216),
            (29, 54, 255),
            (16, 55, 246),
            (17, 55, 185),
            (18, 55, 133),
            (29, 55, 135),
        ];
        for (x, y, grey_chrome) in chrome {
            assert_eq!(grey(&bitmap, x, y), grey_chrome, "pixel {x}, {y}");
        }
    }

    #[test]
    fn empty_and_inverted_areas_paint_nothing() {
        let mut canvas = Canvas::new(3, 3);
        canvas.fill(area(2.0, 2.0, 1.0, 3.0), INK);
        canvas.fill(area(f64::NAN, 0.0, 3.0, 3.0), INK);
        canvas.fill(area(-5.0, -5.0, -1.0, -1.0), INK);
        canvas.push_clip(area(0.0, f64::NAN, 3.0, 3.0));
        canvas.fill(area(0.0, 0.0, 3.0, 3.0), INK);
        assert_eq!(painted(&canvas.finish()), Vec::<(u32, u32)>::new());
    }

    #[test]
    fn an_image_scaled_a_row_at_a_time_is_what_each_pixel_samples() {
        let mut seed = 0x51_7C_C1_B7_27_22_0A_95_u64;
        let mut next = |most: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % most
        };
        for round in 0..600 {
            let (width, height) = (1 + next(30) as u32, 1 + next(30) as u32);
            let pixels: Vec<Rgba> = (0..width * height)
                .map(|_| {
                    let alpha = if round % 3 == 0 && next(40) == 0 { next(256) as u8 } else { 255 };
                    Rgba::new(next(256) as u8, (next(3) * 100) as u8, next(256) as u8, alpha)
                })
                .collect();
            let held = Pixmap { width, height, pixels };
            // the image is held in part: its texels past these are clear
            let origin = (next(3) as u32 * 4, next(3) as u32 * 4);
            let image = Texels {
                pixels: &held,
                origin,
                size: (origin.0 + width + next(5) as u32, origin.1 + height + next(5) as u32),
            };
            let mut place = |most: u64| next(most * 8) as f64 / 8.0;
            let area = Area {
                left: place(30) - 9.0,
                top: place(30) - 9.0,
                right: 20.0 + place(80),
                bottom: 15.0 + place(60),
            };
            let reach = Area { left: place(20) - 4.0, right: 30.0 + place(60), ..area };
            let (across, down) = (0.02 + place(9) / 7.0, 0.02 + place(9) / 7.0);
            let (left, top) = (place(24) - 5.0, place(24) - 5.0);
            let source = |x: f64, y: f64| (x.mul_add(across, left), y.mul_add(down, top));
            let under = Rgba::opaque(9, 80, 200);
            let mut scaled = Canvas::new(80, 60);
            scaled.fill(scaled.clip(), under);
            let mut warped = Canvas::new(80, 60);
            warped.fill(warped.clip(), under);
            scaled.draw_scaled(image, (area, reach), source);
            warped.draw_warped(image, (area, reach), source);
            assert!(scaled.finish().pixels == warped.finish().pixels, "round {round}");
        }
    }

    #[test]
    fn a_faded_layer_is_laid_side_by_side_as_each_pixel_is() {
        let level = |at: u32, step: u32| (at * step % 256) as u8;
        let under: Vec<Rgba> = (0..4096)
            .map(|at| {
                let a = level(at, 37);
                Rgba::new(level(at, 11).min(a), level(at, 5).min(a), level(at, 3).min(a), a)
            })
            .collect();
        let over: Vec<Rgba> = (0..4096)
            .map(|at| {
                let a = if at % 7 == 0 { 0 } else { level(at, 91) };
                Rgba::new(level(at, 13).min(a), level(at, 29).min(a), level(at, 53).min(a), a)
            })
            .collect();
        for opacity in [1, 40, 127, 128, 200, 254] {
            let mut laid = under.clone();
            lay(&mut laid, &over, opacity, None);
            for ((laid, under), over) in laid.iter().zip(&under).zip(&over) {
                let expected = if over.a == 0 { *under } else { lay_pixel(*under, *over, opacity) };
                assert_eq!(*laid, expected, "{under:?} {over:?} at {opacity}");
            }
        }
    }

    #[test]
    fn an_opaque_image_stretched_side_by_side_is_what_each_pixel_samples() {
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = |most: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % most
        };
        for round in 0..400 {
            let (width, height) = (1 + next(9) as u32, 1 + next(9) as u32);
            let pixels: Vec<Rgba> = (0..width * height)
                .map(|_| {
                    let alpha = if round % 4 == 0 && next(6) == 0 { next(256) as u8 } else { 255 };
                    Rgba::new(next(256) as u8, (next(3) * 100) as u8, next(256) as u8, alpha)
                })
                .collect();
            let image = Pixmap { width, height, pixels };
            let place = |next: &mut dyn FnMut(u64) -> u64| next(400) as f64 / 8.0 - 12.0;
            let (left, top) = (place(&mut next), place(&mut next));
            let area = Area {
                left,
                top,
                right: left + 1.0 + next(900) as f64 / 8.0,
                bottom: top + 1.0 + next(900) as f64 / 8.0,
            };
            let mut canvas = Canvas::new(80, 60);
            canvas.draw_smooth(&image, area);
            let drawn = canvas.finish();
            let mut plain = Canvas::new(80, 60);
            let target = area.intersect(plain.clip());
            if target.is_empty() || plain.draw_whole(&image, area, target) {
                continue;
            }
            let shown = (area.right - area.left, area.bottom - area.top);
            if f64::from(width) / shown.0 >= 2.0 && f64::from(height) / shown.1 >= 2.0 {
                continue;
            }
            let source = |device: u32, start: f64, end: f64, size: f64| {
                ((f64::from(device) + 0.5 - start) / (end - start))
                    .mul_add(size, -0.5)
                    .clamp(0.0, size - 1.0)
            };
            for y in pixel(target.top.floor())..pixel(target.bottom.ceil()) {
                let vertical = overlap(target.top, target.bottom, y);
                let row = source(y, area.top, area.bottom, f64::from(height));
                for x in pixel(target.left.floor())..pixel(target.right.ceil()) {
                    let coverage = overlap(target.left, target.right, x) * vertical;
                    let column = source(x, area.left, area.right, f64::from(width));
                    plain.blend_texel(x, y, bilinear(&image, column, row), coverage);
                }
            }
            assert!(drawn.pixels == plain.finish().pixels, "round {round}");
        }
    }
}
