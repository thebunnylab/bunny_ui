//! The curve evaluation `SkStroke` leans on, from `SkGeometry`: points and tangents on quads,
//! conics and cubics, their curvature maxima, inflections and cusps, and `SkConic::BuildUnitArc`.

use super::geometry::{SkiaPoint, chop_cubic_at, unit_quad_roots};

pub(crate) const NEARLY_ZERO: f32 = 1.0 / 4096.0;
pub(crate) const ROOT2_OVER2: f32 = std::f32::consts::FRAC_1_SQRT_2;

type P = SkiaPoint;

fn twice(p: P) -> P {
    p + p
}

fn eval_quad_coeff(a: P, b: P, c: P, t: f32) -> P {
    (a * t + b) * t + c
}

/// `SkEvalQuadAt`.
pub(crate) fn quad_point(src: [P; 3], t: f32) -> P {
    let c = src[0];
    let b = twice(src[1] - c);
    let a = src[2] - twice(src[1]) + c;
    eval_quad_coeff(a, b, c, t)
}

/// `SkEvalQuadTangentAt`.
pub(crate) fn quad_tangent(src: [P; 3], t: f32) -> P {
    if (t == 0.0 && src[0] == src[1]) || (t == 1.0 && src[1] == src[2]) {
        return src[2] - src[0];
    }
    let b = src[1] - src[0];
    let a = src[2] - src[1] - b;
    let t = a * t + b;
    t + t
}

/// `SkCubicCoeff::eval`.
pub(crate) fn cubic_point(src: [P; 4], t: f32) -> P {
    let [p0, p1, p2, p3] = src;
    let a = p3 + (p1 - p2) * 3.0 - p0;
    let b = (p2 - twice(p1) + p0) * 3.0;
    let c = (p1 - p0) * 3.0;
    ((a * t + b) * t + c) * t + p0
}

fn cubic_derivative(src: [P; 4], t: f32) -> P {
    let [p0, p1, p2, p3] = src;
    let a = p3 + (p1 - p2) * 3.0 - p0;
    let b = twice(p2 - twice(p1) + p0);
    let c = p1 - p0;
    eval_quad_coeff(a, b, c, t)
}

/// The tangent `SkEvalCubicAt` reports.
pub(crate) fn cubic_tangent(src: [P; 4], t: f32) -> P {
    if (t == 0.0 && src[0] == src[1]) || (t == 1.0 && src[2] == src[3]) {
        let tangent = if t == 0.0 {
            src[2] - src[0]
        } else {
            src[3] - src[1]
        };
        if tangent.is_zero() {
            return src[3] - src[0];
        }
        return tangent;
    }
    cubic_derivative(src, t)
}

/// `SkConic::evalAt`.
pub(crate) fn conic_point(src: [P; 3], w: f32, t: f32) -> P {
    let [p0, p1, p2] = src;
    let p1w = p1 * w;
    let numer = eval_quad_coeff(p2 - twice(p1w) + p0, twice(p1w - p0), p0, t);
    let denom_b = twice(SkiaPoint::new(w, w) - SkiaPoint::new(1.0, 1.0));
    let denom_a = SkiaPoint::new(0.0, 0.0) - denom_b;
    let denom = eval_quad_coeff(denom_a, denom_b, SkiaPoint::new(1.0, 1.0), t);
    SkiaPoint::new(numer.x / denom.x, numer.y / denom.y)
}

/// `SkConic::evalTangentAt`.
pub(crate) fn conic_tangent(src: [P; 3], w: f32, t: f32) -> P {
    if (t == 0.0 && src[0] == src[1]) || (t == 1.0 && src[1] == src[2]) {
        return src[2] - src[0];
    }
    let p20 = src[2] - src[0];
    let p10 = src[1] - src[0];
    let c = p10 * w;
    let a = p20 * w - p20;
    let b = p20 - c - c;
    eval_quad_coeff(a, b, c, t)
}

/// `SkFindQuadMaxCurvature`.
pub(crate) fn quad_max_curvature(src: [P; 3]) -> f32 {
    let ax = src[1].x - src[0].x;
    let ay = src[1].y - src[0].y;
    let bx = src[0].x - src[1].x - src[1].x + src[2].x;
    let by = src[0].y - src[1].y - src[1].y + src[2].y;
    let mut numer = -(ax * bx + ay * by);
    let mut denom = bx * bx + by * by;
    if denom < 0.0 {
        numer = -numer;
        denom = -denom;
    }
    if numer <= 0.0 {
        return 0.0;
    }
    if numer >= denom {
        return 1.0;
    }
    numer / denom
}

/// `SkTPin`, which sends NaN to the low end.
fn pin_to(x: f32, low: f32, high: f32) -> f32 {
    let x = if high < x { high } else { x };
    if low < x { x } else { low }
}

fn pin(x: f32) -> f32 {
    pin_to(x, 0.0, 1.0)
}

/// `solve_cubic_poly`: the roots in 0..=1, sorted and without repeats.
fn solve_cubic(coeff: [f32; 4]) -> Vec<f32> {
    if coeff[0].abs() <= NEARLY_ZERO {
        return unit_quad_roots(coeff[1], coeff[2], coeff[3]);
    }
    let inva = 1.0 / coeff[0];
    let a = coeff[1] * inva;
    let b = coeff[2] * inva;
    let c = coeff[3] * inva;
    let q = (a * a - b * 3.0) / 9.0;
    let r = (2.0 * a * a * a - 9.0 * a * b + 27.0 * c) / 54.0;
    let q3 = q * q * q;
    let r2_minus_q3 = r * r - q3;
    let adiv3 = a / 3.0;
    if r2_minus_q3 < 0.0 {
        let theta = pin_to(r / q3.sqrt(), -1.0, 1.0).acos();
        let neg2_root_q = -2.0 * q.sqrt();
        let pi = std::f32::consts::PI;
        let mut roots = vec![
            pin(neg2_root_q * (theta / 3.0).cos() - adiv3),
            pin(neg2_root_q * ((theta + 2.0 * pi) / 3.0).cos() - adiv3),
            pin(neg2_root_q * ((theta - 2.0 * pi) / 3.0).cos() - adiv3),
        ];
        for i in (1..3).rev() {
            for j in (1..=i).rev() {
                if roots[j] < roots[j - 1] {
                    roots.swap(j, j - 1);
                }
            }
        }
        roots.dedup_by(|later, earlier| later == earlier);
        roots
    } else {
        let mut big_a = (r.abs() + r2_minus_q3.sqrt()).powf(0.333_333_3);
        if r > 0.0 {
            big_a = -big_a;
        }
        if big_a != 0.0 {
            big_a += q / big_a;
        }
        vec![pin(big_a - adiv3)]
    }
}

fn f1_dot_f2(coords: [f32; 4]) -> [f32; 4] {
    let a = coords[1] - coords[0];
    let b = coords[2] - 2.0 * coords[1] + coords[0];
    let c = coords[3] + 3.0 * (coords[1] - coords[2]) - coords[0];
    [c * c, 3.0 * b * c, 2.0 * b * b + c * a, a * b]
}

/// `SkFindCubicMaxCurvature`: up to three t in 0..=1.
pub(crate) fn cubic_max_curvature(src: [P; 4]) -> Vec<f32> {
    let x = f1_dot_f2(src.map(|p| p.x));
    let y = f1_dot_f2(src.map(|p| p.y));
    solve_cubic([x[0] + y[0], x[1] + y[1], x[2] + y[2], x[3] + y[3]])
}

/// `SkFindCubicInflections`.
pub(crate) fn cubic_inflections(src: [P; 4]) -> Vec<f32> {
    let ax = src[1].x - src[0].x;
    let ay = src[1].y - src[0].y;
    let bx = src[2].x - 2.0 * src[1].x + src[0].x;
    let by = src[2].y - 2.0 * src[1].y + src[0].y;
    let cx = src[3].x + 3.0 * (src[1].x - src[2].x) - src[0].x;
    let cy = src[3].y + 3.0 * (src[1].y - src[2].y) - src[0].y;
    unit_quad_roots(bx * cy - by * cx, ax * cy - ay * cx, ax * by - ay * bx)
}

fn same_side(src: [P; 4], test: usize, line: usize) -> bool {
    let origin = src[line];
    let direction = src[line + 1] - origin;
    let first = direction.cross(src[test] - origin);
    let second = direction.cross(src[test + 1] - origin);
    first * second >= 0.0
}

/// `SkFindCubicCusp`: the t of a cusp, if the cubic has one.
pub(crate) fn cubic_cusp(src: [P; 4]) -> Option<f32> {
    if src[0] == src[1] || src[2] == src[3] {
        return None;
    }
    if same_side(src, 0, 2) || same_side(src, 2, 0) {
        return None;
    }
    let precision = ((src[1] - src[0]).length_squared()
        + (src[2] - src[1]).length_squared()
        + (src[3] - src[2]).length_squared())
        * 1e-8;
    cubic_max_curvature(src)
        .into_iter()
        .find(|&t| 0.0 < t && t < 1.0 && cubic_derivative(src, t).length_squared() < precision)
}

/// `SkChopCubicAt` at one t.
pub(crate) fn chop_cubic(src: [P; 4], t: f32) -> [P; 7] {
    chop_cubic_at(src, t)
}

/// `SkPointPriv::EqualsWithinTolerance`.
pub(crate) fn nearly_equal(a: P, b: P, tolerance: f32) -> bool {
    (a.x - b.x).abs() <= tolerance && (a.y - b.y).abs() <= tolerance
}

/// `SkConic::BuildUnitArc` from unit vector `start` to `stop`, mapped by the scale `radius`
/// and the translation to `pivot`: the conics' control points, end points and weights.
pub(crate) fn unit_arc(
    start: P,
    stop: P,
    clockwise: bool,
    radius: f32,
    pivot: P,
) -> Vec<(P, P, f32)> {
    let x = start.dot(stop);
    let mut y = start.cross(stop);
    let abs_y = y.abs();
    if abs_y <= NEARLY_ZERO && x > 0.0 && ((y >= 0.0 && clockwise) || (y <= 0.0 && !clockwise)) {
        return Vec::new();
    }
    if !clockwise {
        y = -y;
    }
    let quadrant = if y == 0.0 {
        2
    } else if x == 0.0 {
        if y > 0.0 { 1 } else { 3 }
    } else {
        usize::from(y < 0.0) * 2 + usize::from((x < 0.0) != (y < 0.0))
    };
    let points = [
        P::new(1.0, 0.0),
        P::new(1.0, 1.0),
        P::new(0.0, 1.0),
        P::new(-1.0, 1.0),
        P::new(-1.0, 0.0),
        P::new(-1.0, -1.0),
        P::new(0.0, -1.0),
        P::new(1.0, -1.0),
    ];
    let mut conics: Vec<([P; 3], f32)> = Vec::with_capacity(quadrant + 1);
    for i in 0..quadrant {
        conics.push((
            [points[i * 2], points[i * 2 + 1], points[i * 2 + 2]],
            ROOT2_OVER2,
        ));
    }
    let last = points[quadrant * 2];
    let end = P::new(x, y);
    let dot = last.dot(end);
    if dot.is_nan() {
        return Vec::new();
    }
    if dot < 1.0 {
        let cos_half = ((1.0 + dot) / 2.0).sqrt();
        let off = P::new(last.x + x, last.y + y).with_length(1.0 / cos_half);
        let off = off.unwrap_or_default();
        if !nearly_equal(last, off, NEARLY_ZERO) {
            conics.push(([last, off, end], cos_half));
        }
    }
    let (sin, cos) = (start.y, start.x);
    let (kx, sy) = if clockwise { (-sin, cos) } else { (sin, -cos) };
    let (sx, ky) = (radius * cos, radius * sin);
    let (kx, sy) = (radius * kx, radius * sy);
    let map = |p: P| P::new(p.x * sx + p.y * kx + pivot.x, p.x * ky + p.y * sy + pivot.y);
    conics
        .into_iter()
        .map(|(pts, w)| (map(pts[1]), map(pts[2]), w))
        .collect()
}
