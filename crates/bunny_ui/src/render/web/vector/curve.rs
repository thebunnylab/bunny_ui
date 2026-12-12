use crate::render::web::vector::geometry::Point;

pub(crate) const MAX_SEGMENTS: usize = 1024;

pub(crate) fn quad_point(from: Point, control: Point, to: Point, t: f64) -> Point {
    let rest = 1.0 - t;
    Point::new(
        rest * rest * from.x + 2.0 * rest * t * control.x + t * t * to.x,
        rest * rest * from.y + 2.0 * rest * t * control.y + t * t * to.y,
    )
}

pub(crate) fn cubic_point(from: Point, first: Point, second: Point, to: Point, t: f64) -> Point {
    let rest = 1.0 - t;
    let weights = [
        rest * rest * rest,
        3.0 * rest * rest * t,
        3.0 * rest * t * t,
        t * t * t,
    ];
    let [w0, w1, w2, w3] = weights;
    Point::new(
        w0 * from.x + w1 * first.x + w2 * second.x + w3 * to.x,
        w0 * from.y + w1 * first.y + w2 * second.y + w3 * to.y,
    )
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "the count is clamped to 1..=MAX_SEGMENTS before the cast"
)]
fn count(estimate: f64) -> usize {
    if estimate.is_nan() {
        1
    } else {
        estimate.ceil().clamp(1.0, MAX_SEGMENTS as f64) as usize
    }
}

fn bend(from: Point, control: Point, to: Point) -> f64 {
    Point::new(
        from.x * 0.5 - control.x + to.x * 0.5,
        from.y * 0.5 - control.y + to.y * 0.5,
    )
    .length()
        * 2.0
}

/// Wang's bound: `n` uniform steps keep every chord within `tolerance` of the curve.
pub(crate) fn quad_segments(from: Point, control: Point, to: Point, tolerance: f64) -> usize {
    count((bend(from, control, to) / (4.0 * tolerance)).sqrt())
}

pub(crate) fn cubic_segments(
    from: Point,
    first: Point,
    second: Point,
    to: Point,
    tolerance: f64,
) -> usize {
    let bend = bend(from, first, second).max(bend(first, second, to));
    count((3.0 * bend / (4.0 * tolerance)).sqrt())
}

/// The curve's unit direction at `t`, taking the limit where control points coincide.
pub(crate) fn quad_tangent(from: Point, control: Point, to: Point, t: f64) -> Option<Point> {
    let derivative = (control - from) * (1.0 - t) + (to - control) * t;
    derivative.normalized().or_else(|| {
        if t <= 0.0 || t >= 1.0 {
            (to - from).normalized()
        } else {
            None
        }
    })
}

pub(crate) fn cubic_tangent(
    from: Point,
    first: Point,
    second: Point,
    to: Point,
    t: f64,
) -> Option<Point> {
    let rest = 1.0 - t;
    let (w0, w1, w2) = (rest * rest, 2.0 * rest * t, t * t);
    let derivative = (first - from) * w0 + (second - first) * w1 + (to - second) * w2;
    derivative.normalized().or_else(|| {
        if t <= 0.0 {
            (second - from)
                .normalized()
                .or_else(|| (to - from).normalized())
        } else if t >= 1.0 {
            (to - first)
                .normalized()
                .or_else(|| (to - from).normalized())
        } else {
            None
        }
    })
}

fn inside(t: f64) -> Option<f64> {
    (t > 0.0 && t < 1.0).then_some(t)
}

fn quad_axis(from: f64, control: f64, to: f64) -> Option<f64> {
    let denominator = from - 2.0 * control + to;
    if denominator == 0.0 {
        None
    } else {
        inside((from - control) / denominator)
    }
}

pub(crate) fn quad_extrema(from: Point, control: Point, to: Point) -> [Option<f64>; 2] {
    [
        quad_axis(from.x, control.x, to.x),
        quad_axis(from.y, control.y, to.y),
    ]
}

fn cubic_axis(from: f64, first: f64, second: f64, to: f64) -> [Option<f64>; 2] {
    let a = -from + 3.0 * first - 3.0 * second + to;
    let b = 2.0 * (from - 2.0 * first + second);
    let c = first - from;
    let scale = a.abs().max(b.abs()).max(c.abs());
    if scale == 0.0 || !scale.is_finite() {
        return [None, None];
    }
    let (a, b, c) = (a / scale, b / scale, c / scale);
    if a.abs() < 1e-12 {
        return [if b == 0.0 { None } else { inside(-c / b) }, None];
    }
    let discriminant = b * b - 4.0 * a * c;
    if discriminant < 0.0 {
        return [None, None];
    }
    let root = discriminant.sqrt();
    let q = -0.5 * (b + b.signum() * root);
    let first_root = q / a;
    let second_root = if q == 0.0 { None } else { inside(c / q) };
    [inside(first_root), second_root]
}

pub(crate) fn cubic_extrema(
    from: Point,
    first: Point,
    second: Point,
    to: Point,
) -> [Option<f64>; 4] {
    let [x0, x1] = cubic_axis(from.x, first.x, second.x, to.x);
    let [y0, y1] = cubic_axis(from.y, first.y, second.y, to.y);
    [x0, x1, y0, y1]
}

pub(crate) fn split_quad(from: Point, control: Point, to: Point) -> ([Point; 3], [Point; 3]) {
    let left = from.midpoint(control);
    let right = control.midpoint(to);
    let middle = left.midpoint(right);
    ([from, left, middle], [middle, right, to])
}

pub(crate) fn split_cubic(
    from: Point,
    first: Point,
    second: Point,
    to: Point,
) -> ([Point; 4], [Point; 4]) {
    let ab = from.midpoint(first);
    let bc = first.midpoint(second);
    let cd = second.midpoint(to);
    let abc = ab.midpoint(bc);
    let bcd = bc.midpoint(cd);
    let middle = abc.midpoint(bcd);
    ([from, ab, abc, middle], [middle, bcd, cd, to])
}

#[cfg(test)]
#[allow(clippy::cast_precision_loss, reason = "test step counts are small")]
mod tests {
    use super::*;

    fn point(x: f64, y: f64) -> Point {
        Point::new(x, y)
    }

    #[test]
    fn curve_points_hit_their_endpoints() {
        let (p0, p1, p2, p3) = (
            point(0.0, 0.0),
            point(1.0, 3.0),
            point(4.0, -2.0),
            point(5.0, 1.0),
        );
        assert_eq!(quad_point(p0, p1, p2, 0.0), p0);
        assert_eq!(quad_point(p0, p1, p2, 1.0), p2);
        assert_eq!(cubic_point(p0, p1, p2, p3, 0.0), p0);
        assert_eq!(cubic_point(p0, p1, p2, p3, 1.0), p3);
    }

    #[test]
    fn straight_curves_need_one_segment() {
        let (p0, p1, p2) = (point(0.0, 0.0), point(5.0, 5.0), point(10.0, 10.0));
        assert_eq!(quad_segments(p0, p1, p2, 0.1), 1);
        let (third, two_thirds) = (point(10.0 / 3.0, 10.0 / 3.0), point(20.0 / 3.0, 20.0 / 3.0));
        assert_eq!(cubic_segments(p0, third, two_thirds, p2, 0.1), 1);
    }

    #[test]
    fn segment_counts_grow_as_tolerance_shrinks() {
        let (p0, p1, p2, p3) = (
            point(0.0, 0.0),
            point(0.0, 100.0),
            point(100.0, 100.0),
            point(100.0, 0.0),
        );
        let coarse = cubic_segments(p0, p1, p2, p3, 1.0);
        let fine = cubic_segments(p0, p1, p2, p3, 0.01);
        assert!(coarse < fine, "{coarse} vs {fine}");
        assert!((fine as f64 / coarse as f64 - 10.0).abs() < 1.0);
    }

    #[test]
    fn segment_counts_survive_garbage_input() {
        let huge = point(f64::MAX, -f64::MAX);
        assert_eq!(
            quad_segments(point(0.0, 0.0), huge, point(1.0, 1.0), 0.1),
            MAX_SEGMENTS
        );
        assert_eq!(
            quad_segments(point(0.0, 0.0), point(f64::NAN, 0.0), point(1.0, 1.0), 0.1),
            1
        );
        assert_eq!(
            quad_segments(point(0.0, 0.0), point(5.0, 9.0), point(1.0, 1.0), 0.0),
            MAX_SEGMENTS
        );
        assert_eq!(
            quad_segments(point(0.0, 0.0), point(5.0, 9.0), point(1.0, 1.0), f64::NAN),
            1
        );
    }

    #[test]
    fn uniform_steps_stay_within_tolerance() {
        let (p0, p1, p2, p3) = (
            point(0.0, 0.0),
            point(30.0, 200.0),
            point(170.0, -150.0),
            point(200.0, 40.0),
        );
        let tolerance = 0.05;
        let steps = cubic_segments(p0, p1, p2, p3, tolerance);
        for step in 0..steps {
            let (t0, t1) = (step as f64 / steps as f64, (step + 1) as f64 / steps as f64);
            let (start, end) = (
                cubic_point(p0, p1, p2, p3, t0),
                cubic_point(p0, p1, p2, p3, t1),
            );
            for sample in 1..8 {
                let t = t0 + (t1 - t0) * f64::from(sample) / 8.0;
                let on_curve = cubic_point(p0, p1, p2, p3, t);
                let chord = end - start;
                let distance = chord.cross(on_curve - start).abs() / chord.length();
                assert!(distance <= tolerance, "deviation {distance} at t = {t}");
            }
        }
    }

    #[test]
    fn tangents_take_limits_at_coincident_controls() {
        let (p0, p2, p3) = (point(0.0, 0.0), point(10.0, 0.0), point(10.0, 10.0));
        assert_eq!(cubic_tangent(p0, p0, p2, p3, 0.0), Some(point(1.0, 0.0)));
        assert_eq!(cubic_tangent(p0, p0, p3, p3, 1.0), (p3 - p0).normalized());
        assert_eq!(quad_tangent(p0, p0, p3, 0.0), (p3 - p0).normalized());
        assert_eq!(cubic_tangent(p0, p0, p0, p0, 0.5), None);
        let mid = cubic_tangent(
            p0,
            point(0.0, 10.0),
            point(10.0, 10.0),
            point(10.0, 0.0),
            0.5,
        );
        assert_eq!(mid, Some(point(1.0, 0.0)));
    }

    #[test]
    fn extrema_find_turning_points() {
        let [x, y] = quad_extrema(point(0.0, 0.0), point(5.0, 10.0), point(10.0, 0.0));
        assert_eq!(x, None);
        assert_eq!(y, Some(0.5));
        let roots = cubic_extrema(
            point(0.0, 0.0),
            point(0.0, 10.0),
            point(10.0, 10.0),
            point(10.0, 0.0),
        );
        assert_eq!(roots.iter().flatten().count(), 1);
        assert!(roots.iter().flatten().all(|t| (t - 0.5).abs() < 1e-12));
    }

    #[test]
    fn halves_meet_on_the_curve() {
        let (p0, p1, p2, p3) = (
            point(0.0, 0.0),
            point(1.0, 3.0),
            point(4.0, -2.0),
            point(5.0, 1.0),
        );
        let (left, right) = split_cubic(p0, p1, p2, p3);
        assert_eq!(left[3], right[0]);
        assert!(left[3].distance(cubic_point(p0, p1, p2, p3, 0.5)) < 1e-12);
        let (left, right) = split_quad(p0, p1, p2);
        assert!(left[2].distance(quad_point(p0, p1, p2, 0.5)) < 1e-12);
        assert_eq!(right[2], p2);
    }
}
