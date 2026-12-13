//! Anti-aliased hairlines, `SkScan::AntiHairPath` and its square and round cap variants: each
//! segment cut into lines (`SkScan_Hairline.cpp`) and each line drawn one pixel wide
//! (`SkScan_Antihair.cpp`).

use super::blit::Canvas;
use super::clip::{ClipRect, sect_with_horizontal, sect_with_vertical};
use super::geometry::{self, SkiaPoint};
use super::path::{SkiaPath, SkiaVerb};
use crate::render::web::vector::raster::IntRect;
use crate::render::web::vector::stroke::LineCap;

const MAX_QUAD_LEVEL: u32 = 5;
const FDOT6_ONE: i32 = 64;
const FIXED_HALF: i32 = 0x8000;

#[allow(clippy::cast_possible_truncation, reason = "SkScalarToFDot6 truncates")]
fn to_fdot6(v: f32) -> i32 {
    (v * 64.0) as i32
}

const fn fixed_to_alpha(f: i32) -> i32 {
    (f >> 8) & 0xFF
}

const fn scale_by_coverage(value: i32, coverage: i32) -> i32 {
    (value * coverage) >> 6
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "alphas fit a byte"
)]
const fn byte(value: i32) -> u8 {
    value as u8
}

const fn fd6_frac(x: i32) -> i32 {
    x & (FDOT6_ONE - 1)
}

const fn partial_pixel_coverage(pos: i32) -> i32 {
    fd6_frac(pos - 1) + 1
}

const fn fdot6_to_fixed(x: i32) -> i32 {
    x << 10
}

const fn fixed_floor(x: i32) -> i32 {
    x >> 16
}

const fn fixed_ceil(x: i32) -> i32 {
    (x + 0xFFFF) >> 16
}

fn fastfixdiv(a: i32, b: i32) -> i32 {
    (a << 16) / b
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hair {
    HLine,
    Horish,
    VLine,
    Vertish,
}

/// One hairline blitter: draws through the canvas, under a rect clip when `clip` is set.
struct Blit<'a> {
    canvas: &'a mut Canvas,
    clip: Option<IntRect>,
}

impl Blit<'_> {
    fn inside(&self, x: i32, y: i32) -> bool {
        self.clip.is_none_or(|clip| clip.contains(x, y))
    }

    fn anti_h(&mut self, x: i32, y: i32, alpha: i32) {
        if self.inside(x, y) {
            self.canvas.blit_anti_h(x, y, &[byte(alpha)]);
        }
    }

    fn v(&mut self, x: i32, y: i32, height: i32, alpha: i32) {
        for row in y..y + height {
            if self.inside(x, row) {
                self.canvas.blit_v(x, row, 1, byte(alpha));
            }
        }
    }

    fn anti_v2(&mut self, x: i32, y: i32, a0: i32, a1: i32) {
        if self.clip.is_some() {
            self.anti_h(x, y, a0);
            self.anti_h(x, y + 1, a1);
        } else {
            self.canvas.blit_anti_v2(x, y, byte(a0), byte(a1));
        }
    }

    fn anti_h2(&mut self, x: i32, y: i32, a0: i32, a1: i32) {
        if self.clip.is_some() {
            self.anti_h(x, y, a0);
            self.anti_h(x + 1, y, a1);
        } else {
            self.canvas.blit_anti_h2(x, y, byte(a0), byte(a1));
        }
    }

    fn cap(&mut self, hair: Hair, x: i32, f: i32, slope: i32, coverage: i32) -> i32 {
        let f = f + FIXED_HALF;
        let at = fixed_floor(f);
        let a = fixed_to_alpha(f);
        match hair {
            Hair::HLine => {
                let lower = scale_by_coverage(a, coverage);
                if lower != 0 {
                    self.anti_h(x, at, lower);
                }
                let upper = scale_by_coverage(255 - a, coverage);
                if upper != 0 {
                    self.anti_h(x, at - 1, upper);
                }
                f - FIXED_HALF
            }
            Hair::Horish => {
                let (a0, a1) = (
                    scale_by_coverage(255 - a, coverage),
                    scale_by_coverage(a, coverage),
                );
                self.anti_v2(x, at - 1, a0, a1);
                f + slope - FIXED_HALF
            }
            Hair::VLine => {
                let right = scale_by_coverage(a, coverage);
                if right != 0 {
                    self.v(at, x, 1, right);
                }
                let left = scale_by_coverage(255 - a, coverage);
                if left != 0 {
                    self.v(at - 1, x, 1, left);
                }
                f - FIXED_HALF
            }
            Hair::Vertish => {
                let (a0, a1) = (
                    scale_by_coverage(255 - a, coverage),
                    scale_by_coverage(a, coverage),
                );
                self.anti_h2(at - 1, x, a0, a1);
                f + slope - FIXED_HALF
            }
        }
    }

    fn line(&mut self, hair: Hair, start: i32, stop: i32, f: i32, slope: i32) -> i32 {
        let mut f = f + FIXED_HALF;
        match hair {
            Hair::HLine => {
                let (y, a) = (fixed_floor(f), fixed_to_alpha(f));
                for x in start..stop {
                    if a != 0 {
                        self.anti_h(x, y, a);
                    }
                    if 255 - a != 0 {
                        self.anti_h(x, y - 1, 255 - a);
                    }
                }
            }
            Hair::Horish => {
                for x in start..stop {
                    let a = fixed_to_alpha(f);
                    self.anti_v2(x, fixed_floor(f) - 1, 255 - a, a);
                    f += slope;
                }
            }
            Hair::VLine => {
                let (x, a) = (fixed_floor(f), fixed_to_alpha(f));
                if a != 0 {
                    self.v(x, start, stop - start, a);
                }
                if 255 - a != 0 {
                    self.v(x - 1, start, stop - start, 255 - a);
                }
            }
            Hair::Vertish => {
                for y in start..stop {
                    let a = fixed_to_alpha(f);
                    self.anti_h2(fixed_floor(f) - 1, y, 255 - a, a);
                    f += slope;
                }
            }
        }
        f - FIXED_HALF
    }
}

const fn any_bad(values: [i32; 4]) -> bool {
    let mut i = 0;
    while i < 4 {
        if values[i] == i32::MIN {
            return true;
        }
        i += 1;
    }
    false
}

/// `do_anti_hairline` between two 26.6 points.
#[allow(
    clippy::too_many_lines,
    reason = "one Skia function, kept whole to stay comparable"
)]
fn anti_hairline(p0: (i32, i32), p1: (i32, i32), clip: Option<IntRect>, canvas: &mut Canvas) {
    let ((mut x0, mut y0), (mut x1, mut y1)) = (p0, p1);
    if any_bad([x0, y0, x1, y1]) {
        return;
    }
    if (x1 - x0).abs() > 511 * 64 || (y1 - y0).abs() > 511 * 64 {
        let (hx, hy) = ((x0 >> 1) + (x1 >> 1), (y0 >> 1) + (y1 >> 1));
        anti_hairline((x0, y0), (hx, hy), clip, canvas);
        anti_hairline((hx, hy), (x1, y1), clip, canvas);
        return;
    }
    let mut clip = clip;
    let (hair, mut start, mut stop, mut f, slope, mut start_coverage, mut stop_coverage);
    if (x1 - x0).abs() > (y1 - y0).abs() {
        if x0 > x1 {
            (x0, x1, y0, y1) = (x1, x0, y1, y0);
        }
        start = x0 >> 6;
        stop = (x1 + 63) >> 6;
        if y0 == y1 {
            (slope, hair, f) = (0, Hair::HLine, fdot6_to_fixed(y0));
        } else {
            slope = fastfixdiv(y1 - y0, x1 - x0);
            let to_center = 32 - fd6_frac(x0);
            f = fdot6_to_fixed(y0) + ((slope * to_center + 32) >> 6);
            hair = Hair::Horish;
        }
        if stop - start == 1 {
            (start_coverage, stop_coverage) = (x1 - x0, 0);
        } else {
            (start_coverage, stop_coverage) = (FDOT6_ONE - fd6_frac(x0), fd6_frac(x1));
        }
        if let Some(rect) = clip {
            if start >= rect.right || stop <= rect.left {
                return;
            }
            if start < rect.left {
                f += slope * (rect.left - start);
                start = rect.left;
                start_coverage = FDOT6_ONE;
                if stop - start == 1 {
                    (start_coverage, stop_coverage) = (partial_pixel_coverage(x1), 0);
                }
            }
            if stop > rect.right {
                stop = rect.right;
                stop_coverage = 0;
            }
            if start == stop {
                return;
            }
            let (top, bottom) = if slope >= 0 {
                (
                    fixed_floor(f - FIXED_HALF),
                    fixed_ceil(f + (stop - start - 1) * slope + FIXED_HALF),
                )
            } else {
                (
                    fixed_floor(f + (stop - start - 1) * slope - FIXED_HALF),
                    fixed_ceil(f + FIXED_HALF),
                )
            };
            let (top, bottom) = (top - 1, bottom + 1);
            if top >= rect.bottom || bottom <= rect.top {
                return;
            }
            if rect.top <= top && rect.bottom >= bottom {
                clip = None;
            }
        }
    } else {
        if y0 > y1 {
            (x0, x1, y0, y1) = (x1, x0, y1, y0);
        }
        start = y0 >> 6;
        stop = (y1 + 63) >> 6;
        if x0 == x1 {
            if y0 == y1 {
                return;
            }
            (slope, hair, f) = (0, Hair::VLine, fdot6_to_fixed(x0));
        } else {
            slope = fastfixdiv(x1 - x0, y1 - y0);
            let to_center = 32 - fd6_frac(y0);
            f = fdot6_to_fixed(x0) + ((slope * to_center + 32) >> 6);
            hair = Hair::Vertish;
        }
        if stop - start == 1 {
            (start_coverage, stop_coverage) = (y1 - y0, 0);
        } else {
            (start_coverage, stop_coverage) = (FDOT6_ONE - fd6_frac(y0), fd6_frac(y1));
        }
        if let Some(rect) = clip {
            if start >= rect.bottom || stop <= rect.top {
                return;
            }
            if start < rect.top {
                f += slope * (rect.top - start);
                start = rect.top;
                start_coverage = FDOT6_ONE;
                if stop - start == 1 {
                    (start_coverage, stop_coverage) = (partial_pixel_coverage(y1), 0);
                }
            }
            if stop > rect.bottom {
                stop = rect.bottom;
                stop_coverage = 0;
            }
            if start == stop {
                return;
            }
            let (left, right) = if slope >= 0 {
                (
                    fixed_floor(f - FIXED_HALF),
                    fixed_ceil(f + (stop - start - 1) * slope + FIXED_HALF),
                )
            } else {
                (
                    fixed_floor(f + (stop - start - 1) * slope - FIXED_HALF),
                    fixed_ceil(f + FIXED_HALF),
                )
            };
            let (left, right) = (left - 1, right + 1);
            if left >= rect.right || right <= rect.left {
                return;
            }
            if rect.left <= left && rect.right >= right {
                clip = None;
            }
        }
    }
    let mut blit = Blit { canvas, clip };
    f = blit.cap(hair, start, f, slope, start_coverage);
    start += 1;
    let full = stop - start - i32::from(stop_coverage > 0);
    if full > 0 {
        f = blit.line(hair, start, start + full, f, slope);
    }
    if stop_coverage > 0 {
        blit.cap(hair, stop - 1, f, slope, stop_coverage);
    }
}

fn contains_no_empty_check(outer: ClipRect, a: SkiaPoint, b: SkiaPoint) -> bool {
    outer.left <= a.x.min(b.x)
        && outer.top <= a.y.min(b.y)
        && outer.right >= a.x.max(b.x)
        && outer.bottom >= a.y.max(b.y)
}

fn nested_lt(a: f32, b: f32, dim: f32) -> bool {
    a <= b && (a < b || dim > 0.0)
}

/// `SkLineClipper::IntersectLine`: the part of a line inside `clip`, edges on it included.
fn intersect_line(src: [SkiaPoint; 2], clip: ClipRect) -> Option<[SkiaPoint; 2]> {
    if contains_no_empty_check(clip, src[0], src[1]) {
        return Some(src);
    }
    let (left, right) = (src[0].x.min(src[1].x), src[0].x.max(src[1].x));
    let (top, bottom) = (src[0].y.min(src[1].y), src[0].y.max(src[1].y));
    if nested_lt(right, clip.left, right - left)
        || nested_lt(clip.right, left, right - left)
        || nested_lt(bottom, clip.top, bottom - top)
        || nested_lt(clip.bottom, top, bottom - top)
    {
        return None;
    }
    let (i0, i1) = if src[0].y < src[1].y { (0, 1) } else { (1, 0) };
    let mut tmp = src;
    if tmp[i0].y < clip.top {
        tmp[i0] = SkiaPoint::new(sect_with_horizontal(src, clip.top), clip.top);
    }
    if tmp[i1].y > clip.bottom {
        tmp[i1] = SkiaPoint::new(sect_with_horizontal(src, clip.bottom), clip.bottom);
    }
    let (i0, i1) = if tmp[0].x < tmp[1].x { (0, 1) } else { (1, 0) };
    if (tmp[i1].x <= clip.left || tmp[i0].x >= clip.right)
        && (tmp[0].x != tmp[1].x || tmp[0].x < clip.left || tmp[0].x > clip.right)
    {
        return None;
    }
    if tmp[i0].x < clip.left {
        tmp[i0] = SkiaPoint::new(clip.left, sect_with_vertical(tmp, clip.left));
    }
    if tmp[i1].x > clip.right {
        tmp[i1] = SkiaPoint::new(clip.right, sect_with_vertical(tmp, clip.right));
    }
    Some(tmp)
}

/// `SkScan::AntiHairLineRgn` over a polyline, under a rect clip when the path is not inside it:
/// a line the clip does not hold is drawn clipped to the clip's part of the line's bounds.
#[allow(clippy::cast_precision_loss, reason = "clip sides are small integers")]
fn anti_hair_lines(points: &[SkiaPoint], clip: Option<IntRect>, canvas: &mut Canvas) {
    let max = 32767.0;
    let fixed = ClipRect {
        left: -max,
        top: -max,
        right: max,
        bottom: max,
    };
    let outset = clip.map(|c| ClipRect {
        left: c.left as f32 - 1.0,
        top: c.top as f32 - 1.0,
        right: c.right as f32 + 1.0,
        bottom: c.bottom as f32 + 1.0,
    });
    for pair in points.windows(2) {
        let Some(mut line) = intersect_line([pair[0], pair[1]], fixed) else {
            continue;
        };
        if let Some(bounds) = outset {
            let Some(clipped) = intersect_line(line, bounds) else {
                continue;
            };
            line = clipped;
        }
        let (x0, y0) = (to_fdot6(line[0].x), to_fdot6(line[0].y));
        let (x1, y1) = (to_fdot6(line[1].x), to_fdot6(line[1].y));
        let rect_clip = clip.and_then(|c| {
            let ir = IntRect::new(
                (x0.min(x1) >> 6) - 1,
                (y0.min(y1) >> 6) - 1,
                ((x0.max(x1) + 63) >> 6) + 1,
                ((y0.max(y1) + 63) >> 6) + 1,
            );
            let contained = c.left <= ir.left
                && c.top <= ir.top
                && c.right >= ir.right
                && c.bottom >= ir.bottom;
            let sect = c.intersect(ir);
            (!contained).then_some((sect, sect.is_empty()))
        });
        match rect_clip {
            Some((_, true)) => {}
            Some((c, false)) => anti_hairline((x0, y0), (x1, y1), Some(c), canvas),
            None => anti_hairline((x0, y0), (x1, y1), None, canvas),
        }
    }
}

fn int_quad_dist(pts: [SkiaPoint; 3]) -> u32 {
    let dx = (((pts[0].x + pts[2].x) / 2.0) - pts[1].x).abs();
    let dy = (((pts[0].y + pts[2].y) / 2.0) - pts[1].y).abs();
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "SkScalarCeilToInt"
    )]
    let (idx, idy) = (dx.ceil() as i32 as u32, dy.ceil() as i32 as u32);
    if idx > idy {
        idx + (idy >> 1)
    } else {
        idy + (idx >> 1)
    }
}

fn quad_level(pts: [SkiaPoint; 3]) -> u32 {
    let d = int_quad_dist(pts);
    ((33 - d.leading_zeros()) >> 1).min(MAX_QUAD_LEVEL)
}

/// `hair_quad`: the quad evaluated at `2^level` even steps of t, as one polyline.
#[allow(clippy::cast_precision_loss, reason = "at most 32 steps")]
fn hair_quad(pts: [SkiaPoint; 3], level: u32, clip: Option<IntRect>, canvas: &mut Canvas) {
    let lines = 1u32 << level;
    let [c, p1, p2] = pts;
    let b = SkiaPoint::new((p1.x - c.x) * 2.0, (p1.y - c.y) * 2.0);
    let a = SkiaPoint::new(p2.x - (p1.x * 2.0) + c.x, p2.y - (p1.y * 2.0) + c.y);
    let dt = 1.0 / lines as f32;
    let mut t = 0.0f32;
    let mut out = Vec::with_capacity(lines as usize + 1);
    out.push(pts[0]);
    for _ in 1..lines {
        t += dt;
        let p = SkiaPoint::new((a.x * t + b.x) * t + c.x, (a.y * t + b.y) * t + c.y);
        if !(p.x.is_finite() && p.y.is_finite()) {
            return;
        }
        out.push(p);
    }
    out.push(pts[2]);
    anti_hair_lines(&out, clip, canvas);
}

/// Culls a quad against the clip as `hairquad` does before drawing it.
#[allow(clippy::cast_precision_loss, reason = "clip sides are small integers")]
fn hairquad(pts: [SkiaPoint; 3], level: u32, clip: Option<IntRect>, canvas: &mut Canvas) {
    let mut clip = clip;
    if let Some(c) = clip {
        let left = pts.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
        let top = pts.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
        let right = pts.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
        let bottom = pts.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
        let (cl, ct, cr, cb) = (c.left as f32, c.top as f32, c.right as f32, c.bottom as f32);
        let overlap = cl - 1.0 < right && left < cr + 1.0 && ct - 1.0 < bottom && top < cb + 1.0;
        if !overlap {
            return;
        }
        let (il, it, ir, ib) = (cl + 1.0, ct + 1.0, cr - 1.0, cb - 1.0);
        let inverted = il > ir || it > ib;
        if !inverted && right <= ir && left >= il && bottom <= ib && top >= it {
            clip = None;
        }
    }
    hair_quad(pts, level, clip, canvas);
}

const MAX_CUBIC_LEVEL: u32 = 9;

/// `compute_cubic_segs`: how many lines a cubic is cut into, from how far its control points
/// stray from the chord's thirds.
fn cubic_segs(pts: [SkiaPoint; 4]) -> u32 {
    let (one, two) = (1.0f32 / 3.0, 2.0f32 / 3.0);
    let p13 = SkiaPoint::new(
        one * pts[3].x + two * pts[0].x,
        one * pts[3].y + two * pts[0].y,
    );
    let p23 = SkiaPoint::new(
        one * pts[0].x + two * pts[3].x,
        one * pts[0].y + two * pts[3].y,
    );
    let diff = (pts[1].x - p13.x)
        .abs()
        .max((pts[2].x - p23.x).abs())
        .max((pts[1].y - p13.y).abs().max((pts[2].y - p23.y).abs()));
    let mut tolerance = 1.0f32 / 8.0;
    for level in 0..MAX_CUBIC_LEVEL {
        if diff < tolerance {
            return 1 << level;
        }
        tolerance *= 4.0;
    }
    1 << MAX_CUBIC_LEVEL
}

/// `hair_cubic`: the cubic evaluated at even steps of t, as one polyline.
#[allow(clippy::cast_precision_loss, reason = "at most 512 steps")]
fn hair_cubic(pts: [SkiaPoint; 4], clip: Option<IntRect>, canvas: &mut Canvas) {
    let lines = cubic_segs(pts);
    if lines == 1 {
        anti_hair_lines(&[pts[0], pts[3]], clip, canvas);
        return;
    }
    let [p0, p1, p2, p3] = pts;
    let coefficient = |p0: f32, p1: f32, p2: f32, p3: f32| {
        (
            p3 + 3.0 * (p1 - p2) - p0,
            3.0 * (p2 - p1 * 2.0 + p0),
            3.0 * (p1 - p0),
            p0,
        )
    };
    let (ax, bx, cx, dx) = coefficient(p0.x, p1.x, p2.x, p3.x);
    let (ay, by, cy, dy) = coefficient(p0.y, p1.y, p2.y, p3.y);
    let dt = 1.0 / lines as f32;
    let mut t = 0.0f32;
    let mut out = Vec::with_capacity(lines as usize + 1);
    out.push(p0);
    for _ in 1..lines {
        t += dt;
        let p = SkiaPoint::new(
            ((ax * t + bx) * t + cx) * t + dx,
            ((ay * t + by) * t + cy) * t + dy,
        );
        if !(p.x.is_finite() && p.y.is_finite()) {
            return;
        }
        out.push(p);
    }
    out.push(p3);
    anti_hair_lines(&out, clip, canvas);
}

/// `haircubic`: culled against the clip, then cut where it curves most unless its control
/// points lie within the right angles its ends make with the chord.
#[allow(clippy::cast_precision_loss, reason = "clip sides are small integers")]
fn haircubic(pts: [SkiaPoint; 4], clip: Option<IntRect>, canvas: &mut Canvas) {
    let mut clip = clip;
    if let Some(c) = clip {
        let left = pts.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
        let top = pts.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
        let right = pts.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
        let bottom = pts.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
        let (cl, ct, cr, cb) = (c.left as f32, c.top as f32, c.right as f32, c.bottom as f32);
        let overlap = cl - 1.0 < right && left < cr + 1.0 && ct - 1.0 < bottom && top < cb + 1.0;
        if !overlap {
            return;
        }
        let (il, it, ir, ib) = (cl + 1.0, ct + 1.0, cr - 1.0, cb - 1.0);
        let inverted = il > ir || it > ib;
        if !inverted && right <= ir && left >= il && bottom <= ib && top >= it {
            clip = None;
        }
    }
    let within = |a: SkiaPoint, pivot: SkiaPoint, b: SkiaPoint| {
        (a.x - pivot.x) * (b.x - pivot.x) + (a.y - pivot.y) * (b.y - pivot.y) >= 0.0
    };
    let [p0, p1, p2, p3] = pts;
    let nice = within(p1, p0, p3) && within(p2, p0, p3) && within(p1, p3, p0) && within(p2, p3, p0);
    if nice {
        hair_cubic(pts, clip, canvas);
        return;
    }
    let mut ts: Vec<f32> = super::curve::cubic_max_curvature(pts)
        .into_iter()
        .filter(|t| 0.0 < *t && *t < 1.0)
        .collect();
    ts.sort_by(f32::total_cmp);
    for cubic in geometry::chop_cubic_at_values(pts, &ts) {
        hair_cubic(cubic, clip, canvas);
    }
}

/// The kind of a path verb, as `hair_path` remembers the one before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Move,
    Line,
    Quad,
    Conic,
    Cubic,
    Close,
}

const fn kind(verb: &SkiaVerb) -> Kind {
    match verb {
        SkiaVerb::Move(_) => Kind::Move,
        SkiaVerb::Line(_) => Kind::Line,
        SkiaVerb::Quad(..) => Kind::Quad,
        SkiaVerb::Conic(..) => Kind::Conic,
        SkiaVerb::Cubic(..) => Kind::Cubic,
        SkiaVerb::Close => Kind::Close,
    }
}

/// `is_next_contour_closed`: whether the contour after a move ends in a close.
fn contour_closed(rest: &[SkiaVerb]) -> bool {
    for verb in rest {
        match verb {
            SkiaVerb::Close => return true,
            SkiaVerb::Move(_) => return false,
            _ => {}
        }
    }
    false
}

/// `SkPoint::normalize`: the vector scaled to unit length in double precision, or `None`.
#[allow(
    clippy::cast_possible_truncation,
    reason = "Skia narrows the scaled vector to floats"
)]
fn unit(x: f32, y: f32) -> Option<(f32, f32)> {
    let (xx, yy) = (f64::from(x), f64::from(y));
    let scale = 1.0 / (xx * xx + yy * yy).sqrt();
    let (x, y) = ((xx * scale) as f32, (yy * scale) as f32);
    (x.is_finite() && y.is_finite() && (x != 0.0 || y != 0.0)).then_some((x, y))
}

/// `extend_pts`: the segment's ends pushed out along their tangents by the cap's share of a
/// pixel, the start after a move and the end before a move, close or the path's end.
fn extend(cap: LineCap, (previous, next): (Option<Kind>, Option<Kind>), pts: &mut [SkiaPoint]) {
    let outset = if cap == LineCap::Square {
        0.5f32
    } else {
        std::f32::consts::PI / 8.0
    };
    let count = pts.len();
    if previous == Some(Kind::Move) {
        let mut controls = count - 1;
        let mut ctrl = 0;
        let mut tangent;
        loop {
            ctrl += 1;
            tangent = (pts[0].x - pts[ctrl].x, pts[0].y - pts[ctrl].y);
            if tangent != (0.0, 0.0) {
                break;
            }
            controls -= 1;
            if controls == 0 {
                break;
            }
        }
        let tangent = if tangent == (0.0, 0.0) {
            controls = count - 1;
            (1.0, 0.0)
        } else {
            unit(tangent.0, tangent.1).unwrap_or((0.0, 0.0))
        };
        let mut first = 0;
        loop {
            pts[first].x += tangent.0 * outset;
            pts[first].y += tangent.1 * outset;
            first += 1;
            controls += 1;
            if controls >= count {
                break;
            }
        }
    }
    if matches!(next, None | Some(Kind::Move | Kind::Close)) {
        let last = count - 1;
        let mut controls = count - 1;
        let mut ctrl = last;
        let mut tangent;
        loop {
            ctrl -= 1;
            tangent = (pts[last].x - pts[ctrl].x, pts[last].y - pts[ctrl].y);
            if tangent != (0.0, 0.0) {
                break;
            }
            controls -= 1;
            if controls == 0 {
                break;
            }
        }
        let tangent = if tangent == (0.0, 0.0) {
            controls = count - 1;
            (-1.0, 0.0)
        } else {
            unit(tangent.0, tangent.1).unwrap_or((0.0, 0.0))
        };
        let mut at = last;
        loop {
            pts[at].x += tangent.0 * outset;
            pts[at].y += tangent.1 * outset;
            controls += 1;
            if controls >= count {
                break;
            }
            at -= 1;
        }
    }
}

/// `hair_path`: `SkScan::AntiHairPath` with butt caps, `AntiHairSquarePath` or
/// `AntiHairRoundPath`, over the device clip `clip`.
pub(crate) fn anti_hair_path(path: &SkiaPath, cap: LineCap, clip: IntRect, canvas: &mut Canvas) {
    let Some(bounds) = path.bounds() else {
        return;
    };
    let out = if cap == LineCap::Butt { 1 } else { 2 };
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Skia rounds float bounds to ints"
    )]
    let ibounds = IntRect::new(
        bounds[0].floor() as i32 - out,
        bounds[1].floor() as i32 - out,
        bounds[2].ceil() as i32 + out,
        bounds[3].ceil() as i32 + out,
    );
    if clip.intersect(ibounds).is_empty() {
        return;
    }
    let contained = clip.left <= ibounds.left
        && clip.top <= ibounds.top
        && clip.right >= ibounds.right
        && clip.bottom >= ibounds.bottom;
    let clip = (!contained).then_some(clip);
    let butt = cap == LineCap::Butt;
    let verbs = path.verbs();
    let (mut first, mut last, mut start, mut origin) = Default::default();
    let mut closed = false;
    let mut previous: Option<Kind> = None;
    for (index, verb) in verbs.iter().enumerate() {
        let next = verbs.get(index + 1).map(kind);
        let mut pts = [SkiaPoint::default(); 4];
        let capped = |pts: &mut [SkiaPoint], degenerate: bool| {
            if !butt && (!closed || degenerate) {
                extend(cap, (previous, next), pts);
            }
        };
        let count = match *verb {
            SkiaVerb::Move(p) => {
                (first, last, start, origin) = (p, p, p, p);
                closed = !butt && contour_closed(&verbs[index + 1..]);
                0
            }
            SkiaVerb::Line(p) => {
                pts[..2].copy_from_slice(&[start, p]);
                capped(&mut pts[..2], start == p);
                anti_hair_lines(&pts[..2], clip, canvas);
                2
            }
            SkiaVerb::Quad(c, p) => {
                pts[..3].copy_from_slice(&[start, c, p]);
                capped(&mut pts[..3], start == c && c == p);
                let quad = [pts[0], pts[1], pts[2]];
                hairquad(quad, quad_level(quad), clip, canvas);
                3
            }
            SkiaVerb::Conic(c, p, w) => {
                pts[..3].copy_from_slice(&[start, c, p]);
                capped(&mut pts[..3], start == c && c == p);
                let quads = geometry::conic_to_quads([pts[0], pts[1], pts[2]], w, 0.25);
                for i in 0..quads.len() / 2 {
                    let quad = [quads[i * 2], quads[i * 2 + 1], quads[i * 2 + 2]];
                    hairquad(quad, quad_level(quad), clip, canvas);
                }
                3
            }
            SkiaVerb::Cubic(a, b, p) => {
                pts.copy_from_slice(&[start, a, b, p]);
                capped(&mut pts, start == a && a == b && b == p);
                haircubic(pts, clip, canvas);
                4
            }
            SkiaVerb::Close => {
                pts[..2].copy_from_slice(&[last, first]);
                if !butt && previous == Some(Kind::Move) {
                    extend(cap, (previous, next), &mut pts[..2]);
                }
                anti_hair_lines(&pts[..2], clip, canvas);
                start = origin;
                0
            }
        };
        if count > 0 {
            last = pts[count - 1];
            start = match *verb {
                SkiaVerb::Line(p)
                | SkiaVerb::Quad(_, p)
                | SkiaVerb::Conic(_, p, _)
                | SkiaVerb::Cubic(_, _, p) => p,
                _ => start,
            };
        }
        if !butt {
            if previous == Some(Kind::Move) && count > 0 {
                first = pts[0];
            }
            previous = Some(kind(verb));
        }
    }
}
