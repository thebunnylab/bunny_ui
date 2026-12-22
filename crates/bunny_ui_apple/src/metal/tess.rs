//! Paths as Graphite's tessellating steps hand them to the GPU: each curve in the even steps of
//! its parameter Wang's formula asks for at a quarter of a pixel, each contour a fan of triangles
//! whose winding the stencil counts.

use bunny_ui::render::web::vector::{SkiaPoint, SkiaVerb};

/// Graphite's `skgpu::tess::kPrecision`: a curve lies within a quarter of a pixel of its steps.
const PRECISION: f32 = 4.0;
/// `kMaxResolveLevel`: 32 steps a patch at most, longer curves cut into patches first.
const MOST_LEVEL: u32 = 5;
const MOST_STEPS: f32 = 32.0;

fn mix(a: SkiaPoint, b: SkiaPoint, t: f32) -> SkiaPoint {
    SkiaPoint::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
}

fn squared(x: f32, y: f32) -> f32 {
    x * x + y * y
}

/// How many steps of a patch `steps` rounds up to: a power of two.
fn level(steps: f32) -> u32 {
    let mut level = 0;
    while level < MOST_LEVEL && f32::from(1u16 << level) < steps {
        level += 1;
    }
    level
}

/// How far `a - 2b + c` reaches, squared.
fn bend(a: SkiaPoint, b: SkiaPoint, c: SkiaPoint) -> f32 {
    squared(a.x - 2.0 * b.x + c.x, a.y - 2.0 * b.y + c.y)
}

/// `wangs_formula::conic_p2`: the square of the steps a conic of weight `w` takes.
fn conic_steps([a, b, c]: [SkiaPoint; 3], w: f32) -> f32 {
    let center = |a: f32, b: f32, c: f32| (a.min(b).min(c) + a.max(b).max(c)) * 0.5;
    let (x, y) = (center(a.x, b.x, c.x), center(a.y, b.y, c.y));
    let [a, b, c] = [a, b, c].map(|p| SkiaPoint::new(p.x - x, p.y - y));
    let reach = [a, b, c].iter().map(|p| squared(p.x, p.y)).fold(0.0, f32::max).sqrt();
    let dp = squared(a.x - 2.0 * w * b.x + c.x, a.y - 2.0 * w * b.y + c.y).sqrt();
    let dw = (2.0 - 2.0 * w).abs();
    let beyond = (reach * PRECISION - 1.0).max(0.0);
    (dp * PRECISION + beyond * dw) / (4.0 * w.min(1.0))
}

/// Walks a curve needing `steps` steps in patches, `at` its point at a parameter.
fn walk(steps: f32, mut to: impl FnMut(SkiaPoint), at: impl Fn(f32) -> SkiaPoint, end: SkiaPoint) {
    if !steps.is_finite() {
        to(end);
        return;
    }
    // a path as long as this is cut to the view by whoever draws it; the bound is for the rest
    let patches = (steps / MOST_STEPS).ceil().clamp(1.0, 256.0);
    let level = level(steps / patches);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "at most 256 patches")]
    let count = (patches as u32) << level;
    for step in 1..count {
        #[allow(clippy::cast_precision_loss, reason = "at most 8,192 steps")]
        to(at(step as f32 / count as f32));
    }
    to(end);
}

/// The triangles of `verbs` moved by `by`, three points each: what they wind around a pixel's
/// sample is what the path winds around it.
pub(super) fn fans(verbs: &[SkiaVerb], by: (f32, f32), out: &mut Vec<[f32; 2]>) {
    let moved = |p: SkiaPoint| SkiaPoint::new(p.x + by.0, p.y + by.1);
    let origin = moved(SkiaPoint::new(0.0, 0.0));
    let (mut anchor, mut last) = (origin, origin);
    let mut line = |anchor: SkiaPoint, last: &mut SkiaPoint, to: SkiaPoint| {
        if *last != to && *last != anchor && to != anchor {
            out.extend([anchor, *last, to].map(|p| [p.x, p.y]));
        }
        *last = to;
    };
    for verb in verbs {
        match *verb {
            SkiaVerb::Move(to) => {
                anchor = moved(to);
                last = anchor;
            }
            SkiaVerb::Line(to) => line(anchor, &mut last, moved(to)),
            SkiaVerb::Quad(b, c) => {
                let (a, b, c) = (last, moved(b), moved(c));
                let steps = (bend(a, b, c).sqrt() * PRECISION * 0.25).sqrt();
                let at = |t: f32| mix(mix(a, b, t), mix(b, c, t), t);
                walk(steps, |to| line(anchor, &mut last, to), at, c);
            }
            SkiaVerb::Conic(b, c, w) => {
                let (a, b, c) = (last, moved(b), moved(c));
                let steps = conic_steps([a, b, c], w).max(0.0).sqrt();
                let at = |t: f32| {
                    // the weighed points in homogeneous coordinates, as the shader mixes them
                    let mid = SkiaPoint::new(b.x * w, b.y * w);
                    let point = mix(mix(a, mid, t), mix(mid, c, t), t);
                    let (left, right) = (1.0 + (w - 1.0) * t, w + (1.0 - w) * t);
                    let weight = left + (right - left) * t;
                    SkiaPoint::new(point.x / weight, point.y / weight)
                };
                walk(steps, |to| line(anchor, &mut last, to), at, c);
            }
            SkiaVerb::Cubic(b, c, d) => {
                let (a, b, c, d) = (last, moved(b), moved(c), moved(d));
                let steps = (bend(a, b, c).max(bend(b, c, d)).sqrt() * PRECISION * 0.75).sqrt();
                let at = |t: f32| {
                    let (ab, bc, cd) = (mix(a, b, t), mix(b, c, t), mix(c, d, t));
                    mix(mix(ab, bc, t), mix(bc, cd, t), t)
                };
                walk(steps, |to| line(anchor, &mut last, to), at, d);
            }
            SkiaVerb::Close => last = anchor,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wound(triangles: &[[f32; 2]], x: f32, y: f32) -> i32 {
        let mut winding = 0;
        for triangle in triangles.as_chunks::<3>().0 {
            let side = |a: [f32; 2], b: [f32; 2]| (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0]);
            let [a, b, c] = *triangle;
            let sides = [side(a, b), side(b, c), side(c, a)];
            if sides.iter().all(|side| *side > 0.0) {
                winding += 1;
            } else if sides.iter().all(|side| *side < 0.0) {
                winding -= 1;
            }
        }
        winding
    }

    #[test]
    fn a_fan_winds_around_what_its_path_holds() {
        let p = SkiaPoint::new;
        // a dented square with a round side, its fan reaching past the dent
        let verbs = [
            SkiaVerb::Move(p(0.0, 0.0)),
            SkiaVerb::Line(p(50.0, 40.0)),
            SkiaVerb::Line(p(100.0, 0.0)),
            SkiaVerb::Conic(p(150.0, 50.0), p(100.0, 100.0), 0.707),
            SkiaVerb::Line(p(0.0, 100.0)),
            SkiaVerb::Close,
        ];
        let mut out = Vec::new();
        fans(&verbs, (10.0, 20.0), &mut out);
        assert_ne!(wound(&out, 60.3, 100.1), 0, "inside");
        assert_ne!(wound(&out, 125.0, 70.2), 0, "in the round side");
        assert_eq!(wound(&out, 60.3, 41.1), 0, "in the dent");
        assert_eq!(wound(&out, 145.0, 70.2), 0, "past the round side");
    }

    #[test]
    fn a_long_curve_takes_more_steps_than_a_short_one() {
        let p = SkiaPoint::new;
        let steps = |size: f32| {
            let mut out = Vec::new();
            let verbs = [SkiaVerb::Move(p(0.0, 0.0)), SkiaVerb::Cubic(p(size, 0.0), p(size, size), p(0.0, size))];
            fans(&verbs, (0.0, 0.0), &mut out);
            out.len() / 3
        };
        assert!(steps(10.0) < steps(400.0));
        assert!(steps(1.0e6) > 32, "cut into patches past what one holds");
    }
}
