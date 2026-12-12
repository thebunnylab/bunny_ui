//! `SkLineClipper` and `SkEdgeClipper`: what Skia does to edges when the clip does not hold
//! the whole path, as at the borders of Chrome's raster tiles.

use super::geometry::{self, SkiaPoint};

/// A clip rect in float device space, left, top, right, bottom.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ClipRect {
    pub(crate) left: f32,
    pub(crate) top: f32,
    pub(crate) right: f32,
    pub(crate) bottom: f32,
}

/// One edge out of the clipper: a line, or a quad or cubic monotonic in y.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Clipped {
    Line(SkiaPoint, SkiaPoint),
    Quad([SkiaPoint; 3]),
    Cubic([SkiaPoint; 4]),
}

const NEARLY_ZERO: f32 = 1.0 / 4096.0;

fn pin_unsorted(value: f64, limit0: f64, limit1: f64) -> f64 {
    let (low, high) = if limit1 < limit0 {
        (limit1, limit0)
    } else {
        (limit0, limit1)
    };
    if value < low {
        low
    } else if value > high {
        high
    } else {
        value
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Skia narrows the midpoint to a float"
)]
fn midpoint(a: f32, b: f32) -> f32 {
    (0.5 * (f64::from(a) + f64::from(b))) as f32
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Skia narrows the intercept to a float"
)]
pub(crate) fn sect_with_horizontal(src: [SkiaPoint; 2], y: f32) -> f32 {
    let dy = src[1].y - src[0].y;
    if dy.abs() <= NEARLY_ZERO {
        return midpoint(src[0].x, src[1].x);
    }
    let (x0, y0, x1, y1) = (
        f64::from(src[0].x),
        f64::from(src[0].y),
        f64::from(src[1].x),
        f64::from(src[1].y),
    );
    let result = x0 + (f64::from(y) - y0) * (x1 - x0) / (y1 - y0);
    pin_unsorted(result, x0, x1) as f32
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Skia narrows the intercept to a float"
)]
pub(crate) fn sect_with_vertical(src: [SkiaPoint; 2], x: f32) -> f32 {
    let dx = src[1].x - src[0].x;
    if dx.abs() <= NEARLY_ZERO {
        return midpoint(src[0].y, src[1].y);
    }
    let (x0, y0, x1, y1) = (
        f64::from(src[0].x),
        f64::from(src[0].y),
        f64::from(src[1].x),
        f64::from(src[1].y),
    );
    (y0 + (f64::from(x) - x0) * (y1 - y0) / (x1 - x0)) as f32
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "pinning between two floats"
)]
fn sect_clamp_with_vertical(src: [SkiaPoint; 2], x: f32) -> f32 {
    let y = sect_with_vertical(src, x);
    pin_unsorted(f64::from(y), f64::from(src[0].y), f64::from(src[1].y)) as f32
}

/// `SkLineClipper::ClipLine`: up to three lines, pieces outside left or right turned vertical.
pub(crate) fn clip_line(
    pts: [SkiaPoint; 2],
    clip: ClipRect,
    cull_right: bool,
    out: &mut Vec<Clipped>,
) {
    let (i0, i1) = if pts[0].y < pts[1].y { (0, 1) } else { (1, 0) };
    if pts[i1].y <= clip.top || pts[i0].y >= clip.bottom {
        return;
    }
    let mut tmp = pts;
    if pts[i0].y < clip.top {
        tmp[i0] = SkiaPoint::new(sect_with_horizontal(pts, clip.top), clip.top);
    }
    if tmp[i1].y > clip.bottom {
        tmp[i1] = SkiaPoint::new(sect_with_horizontal(pts, clip.bottom), clip.bottom);
    }
    let (i0, i1, mut reverse) = if pts[0].x < pts[1].x {
        (0, 1, false)
    } else {
        (1, 0, true)
    };
    let mut result: Vec<SkiaPoint> = Vec::with_capacity(4);
    if tmp[i1].x <= clip.left {
        tmp[0].x = clip.left;
        tmp[1].x = clip.left;
        result.extend(tmp);
        reverse = false;
    } else if tmp[i0].x >= clip.right {
        if cull_right {
            return;
        }
        tmp[0].x = clip.right;
        tmp[1].x = clip.right;
        result.extend(tmp);
        reverse = false;
    } else {
        if tmp[i0].x < clip.left {
            result.push(SkiaPoint::new(clip.left, tmp[i0].y));
            result.push(SkiaPoint::new(
                clip.left,
                sect_clamp_with_vertical(tmp, clip.left),
            ));
        } else {
            result.push(tmp[i0]);
        }
        if tmp[i1].x > clip.right {
            result.push(SkiaPoint::new(
                clip.right,
                sect_clamp_with_vertical(tmp, clip.right),
            ));
            result.push(SkiaPoint::new(clip.right, tmp[i1].y));
        } else {
            result.push(tmp[i1]);
        }
    }
    if reverse {
        result.reverse();
    }
    for pair in result.windows(2) {
        out.push(Clipped::Line(pair[0], pair[1]));
    }
}

fn chop_mono_quad_at(c0: f32, c1: f32, c2: f32, target: f32) -> Option<f32> {
    let a = c0 - c1 - c1 + c2;
    let b = 2.0 * (c1 - c0);
    let c = c0 - target;
    geometry::unit_quad_roots(a, b, c).first().copied()
}

fn chop_quad_in_y(pts: &mut [SkiaPoint; 3], clip: ClipRect) {
    if pts[0].y < clip.top {
        if let Some(t) = chop_mono_quad_at(pts[0].y, pts[1].y, pts[2].y, clip.top) {
            let mut tmp = geometry::chop_quad_at(*pts, t);
            tmp[2].y = clip.top;
            tmp[3].y = tmp[3].y.max(clip.top);
            pts[0] = tmp[2];
            pts[1] = tmp[3];
        } else {
            for p in pts.iter_mut() {
                p.y = p.y.max(clip.top);
            }
        }
    }
    if pts[2].y > clip.bottom {
        if let Some(t) = chop_mono_quad_at(pts[0].y, pts[1].y, pts[2].y, clip.bottom) {
            let mut tmp = geometry::chop_quad_at(*pts, t);
            tmp[1].y = tmp[1].y.min(clip.bottom);
            tmp[2].y = clip.bottom;
            pts[1] = tmp[1];
            pts[2] = tmp[2];
        } else {
            for p in pts.iter_mut() {
                p.y = p.y.min(clip.bottom);
            }
        }
    }
}

fn vertical(x: f32, y0: f32, y1: f32, reverse: bool, out: &mut Vec<Clipped>) {
    let (y0, y1) = if reverse { (y1, y0) } else { (y0, y1) };
    out.push(Clipped::Line(SkiaPoint::new(x, y0), SkiaPoint::new(x, y1)));
}

fn quad(pts: [SkiaPoint; 3], reverse: bool, out: &mut Vec<Clipped>) {
    out.push(Clipped::Quad(if reverse {
        [pts[2], pts[1], pts[0]]
    } else {
        pts
    }));
}

fn clip_mono_quad(src: [SkiaPoint; 3], clip: ClipRect, cull_right: bool, out: &mut Vec<Clipped>) {
    let mut reverse = src[0].y > src[2].y;
    let mut pts = if reverse {
        [src[2], src[1], src[0]]
    } else {
        src
    };
    if pts[2].y <= clip.top || pts[0].y >= clip.bottom {
        return;
    }
    chop_quad_in_y(&mut pts, clip);
    if pts[0].x > pts[2].x {
        pts.swap(0, 2);
        reverse = !reverse;
    }
    if pts[2].x <= clip.left {
        vertical(clip.left, pts[0].y, pts[2].y, reverse, out);
        return;
    }
    if pts[0].x >= clip.right {
        if !cull_right {
            vertical(clip.right, pts[0].y, pts[2].y, reverse, out);
        }
        return;
    }
    if pts[0].x < clip.left {
        if let Some(t) = chop_mono_quad_at(pts[0].x, pts[1].x, pts[2].x, clip.left) {
            let mut tmp = geometry::chop_quad_at(pts, t);
            vertical(clip.left, tmp[0].y, tmp[2].y, reverse, out);
            tmp[2].x = clip.left;
            tmp[3].x = tmp[3].x.max(clip.left);
            pts[0] = tmp[2];
            pts[1] = tmp[3];
        } else {
            vertical(clip.left, pts[0].y, pts[2].y, reverse, out);
            return;
        }
    }
    if pts[2].x > clip.right {
        if let Some(t) = chop_mono_quad_at(pts[0].x, pts[1].x, pts[2].x, clip.right) {
            let mut tmp = geometry::chop_quad_at(pts, t);
            tmp[1].x = tmp[1].x.min(clip.right);
            tmp[2].x = clip.right;
            quad([tmp[0], tmp[1], tmp[2]], reverse, out);
            vertical(clip.right, tmp[2].y, tmp[4].y, reverse, out);
        } else {
            pts[1].x = pts[1].x.min(clip.right);
            pts[2].x = pts[2].x.min(clip.right);
            quad(pts, reverse, out);
        }
    } else {
        quad(pts, reverse, out);
    }
}

/// `SkEdgeClipper::clipQuad`.
pub(crate) fn clip_quad(
    src: [SkiaPoint; 3],
    clip: ClipRect,
    cull_right: bool,
    out: &mut Vec<Clipped>,
) {
    let top = src[0].y.min(src[1].y).min(src[2].y);
    let bottom = src[0].y.max(src[1].y).max(src[2].y);
    if top >= clip.bottom || bottom <= clip.top {
        return;
    }
    for mono_y in geometry::chop_quad_at_y_extrema(src) {
        for mono_x in geometry::chop_quad_at_x_extrema(mono_y) {
            clip_mono_quad(mono_x, clip, cull_right, out);
        }
    }
}

fn mono_cubic_closest_t(src: [f32; 4], x: f32) -> f32 {
    let mut t = 0.5f32;
    let mut best = t;
    let mut step = 0.25f32;
    let d = src[0];
    let a = src[3] + 3.0 * (src[1] - src[2]) - d;
    let b = 3.0 * (src[2] - src[1] - src[1] + d);
    let c = 3.0 * (src[1] - d);
    let x = x - d;
    let mut closest = f32::MAX;
    loop {
        let loc = ((a * t + b) * t + c) * t;
        let distance = (loc - x).abs();
        if closest > distance {
            closest = distance;
            best = t;
        }
        let last = t;
        t += if loc < x { step } else { -step };
        step *= 0.5;
        if !(closest > 0.25 && last != t) {
            break;
        }
    }
    best
}

fn chop_mono_cubic_at(src: [SkiaPoint; 4], target: f32, horizontal: bool) -> [SkiaPoint; 7] {
    let coords = if horizontal {
        [src[0].y, src[1].y, src[2].y, src[3].y]
    } else {
        [src[0].x, src[1].x, src[2].x, src[3].x]
    };
    let t = geometry::mono_cubic_root(coords, target)
        .unwrap_or_else(|| mono_cubic_closest_t(coords, target));
    geometry::chop_cubic_at(src, t)
}

fn cubic(pts: [SkiaPoint; 4], reverse: bool, out: &mut Vec<Clipped>) {
    out.push(Clipped::Cubic(if reverse {
        [pts[3], pts[2], pts[1], pts[0]]
    } else {
        pts
    }));
}

fn clip_mono_cubic(src: [SkiaPoint; 4], clip: ClipRect, cull_right: bool, out: &mut Vec<Clipped>) {
    let mut reverse = src[0].y > src[3].y;
    let mut pts = if reverse {
        [src[3], src[2], src[1], src[0]]
    } else {
        src
    };
    if pts[3].y <= clip.top || pts[0].y >= clip.bottom {
        return;
    }
    if pts[0].y < clip.top {
        let mut tmp = chop_mono_cubic_at(pts, clip.top, true);
        if tmp[3].y < clip.top && tmp[4].y < clip.top && tmp[5].y < clip.top {
            tmp = chop_mono_cubic_at([tmp[3], tmp[4], tmp[5], tmp[6]], clip.top, true);
        }
        tmp[3].y = clip.top;
        tmp[4].y = tmp[4].y.max(clip.top);
        pts = [tmp[3], tmp[4], tmp[5], pts[3]];
    }
    if pts[3].y > clip.bottom {
        let mut tmp = chop_mono_cubic_at(pts, clip.bottom, true);
        tmp[3].y = clip.bottom;
        tmp[2].y = tmp[2].y.min(clip.bottom);
        pts = [pts[0], tmp[1], tmp[2], tmp[3]];
    }
    if pts[0].x > pts[3].x {
        pts = [pts[3], pts[2], pts[1], pts[0]];
        reverse = !reverse;
    }
    if pts[3].x <= clip.left {
        vertical(clip.left, pts[0].y, pts[3].y, reverse, out);
        return;
    }
    if pts[0].x >= clip.right {
        if !cull_right {
            vertical(clip.right, pts[0].y, pts[3].y, reverse, out);
        }
        return;
    }
    if pts[0].x < clip.left {
        let mut tmp = chop_mono_cubic_at(pts, clip.left, false);
        vertical(clip.left, tmp[0].y, tmp[3].y, reverse, out);
        tmp[3].x = clip.left;
        tmp[4].x = tmp[4].x.max(clip.left);
        pts = [tmp[3], tmp[4], tmp[5], pts[3]];
    }
    if pts[3].x > clip.right {
        let mut tmp = chop_mono_cubic_at(pts, clip.right, false);
        tmp[3].x = clip.right;
        tmp[2].x = tmp[2].x.min(clip.right);
        cubic([tmp[0], tmp[1], tmp[2], tmp[3]], reverse, out);
        vertical(clip.right, tmp[3].y, tmp[6].y, reverse, out);
    } else {
        cubic(pts, reverse, out);
    }
}

/// `SkEdgeClipper::clipCubic`.
pub(crate) fn clip_cubic(
    src: [SkiaPoint; 4],
    clip: ClipRect,
    cull_right: bool,
    out: &mut Vec<Clipped>,
) {
    let top = src.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
    let bottom = src.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
    if !(bottom > clip.top && top < clip.bottom) {
        return;
    }
    let limit = (1 << 22) as f32;
    let too_big = src
        .iter()
        .any(|p| p.x < -limit || p.y < -limit || p.x > limit || p.y > limit);
    if too_big {
        clip_line([src[0], src[3]], clip, cull_right, out);
        return;
    }
    for mono_y in geometry::chop_cubic_at_y_extrema(src) {
        for mono_x in geometry::chop_cubic_at_x_extrema(mono_y) {
            clip_mono_cubic(mono_x, clip, cull_right, out);
        }
    }
}
