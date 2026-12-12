use crate::render::web::vector::curve;
use crate::render::web::vector::geometry::{Bounds, Point};
use crate::render::web::vector::path::{Path, Segment};
use crate::render::web::vector::transform::Transform;

const MAX_DEPTH: u32 = 16;
const UNIFORM_LIMIT: usize = 64;

/// A line piece inside the clip, relative to its corner, with `top < bottom`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Edge {
    pub(crate) top_x: f32,
    pub(crate) top: f32,
    pub(crate) bottom_x: f32,
    pub(crate) bottom: f32,
    pub(crate) winding: f32,
}

/// Turns a path into clipped edges. Pieces left of the clip collapse onto its left side, which
/// keeps their winding; pieces above, below or right of it cannot change any coverage inside.
pub(crate) struct EdgeBuilder<'a> {
    pub(crate) edges: &'a mut Vec<Edge>,
    pub(crate) clip: Bounds,
    pub(crate) tolerance: f64,
}

fn halves_ratio(value: f64, from: f64, to: f64) -> f64 {
    let ratio = (value * 0.5 - from * 0.5) / (to * 0.5 - from * 0.5);
    if ratio.is_nan() {
        0.0
    } else {
        ratio.clamp(0.0, 1.0)
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "edges are clipped to a region far below f32 range"
)]
const fn narrow(value: f64) -> f32 {
    value as f32
}

impl EdgeBuilder<'_> {
    pub(crate) fn path(&mut self, path: &Path, transform: Transform) {
        let mut start: Option<Point> = None;
        let mut last: Option<Point> = None;
        let finite = |point: Point| Some(transform.apply(point)).filter(|point| point.is_finite());
        for segment in path.segments() {
            match segment {
                Segment::Move(point) => {
                    self.close(start, last);
                    start = finite(point);
                    last = start;
                }
                Segment::Line(to) => {
                    if let Some(to) = finite(to) {
                        self.reach(&mut start, &mut last, to, |builder, from| {
                            builder.line(from, to);
                        });
                    }
                }
                Segment::Quad(control, to) => {
                    let Some(to) = finite(to) else {
                        continue;
                    };
                    let control = finite(control);
                    self.reach(&mut start, &mut last, to, |builder, from| match control {
                        Some(control) => builder.quad(from, control, to, 0),
                        None => builder.line(from, to),
                    });
                }
                Segment::Cubic(first, second, to) => {
                    let Some(to) = finite(to) else {
                        continue;
                    };
                    let controls = finite(first).zip(finite(second));
                    self.reach(&mut start, &mut last, to, |builder, from| match controls {
                        Some((first, second)) => builder.cubic(from, first, second, to, 0),
                        None => builder.line(from, to),
                    });
                }
                Segment::Close => {
                    self.close(start, last);
                    last = start;
                }
            }
        }
        self.close(start, last);
    }

    fn reach(
        &mut self,
        start: &mut Option<Point>,
        last: &mut Option<Point>,
        to: Point,
        draw: impl FnOnce(&mut Self, Point),
    ) {
        match *last {
            Some(from) => draw(self, from),
            None => *start = Some(to),
        }
        *last = Some(to);
    }

    fn close(&mut self, start: Option<Point>, last: Option<Point>) {
        if let (Some(start), Some(last)) = (start, last) {
            self.line(last, start);
        }
    }

    fn cull(&self, points: &[Point]) -> Culled {
        let Some(bounds) = Bounds::from_points(points.iter().copied()) else {
            return Culled::Hidden;
        };
        if bounds.min_y >= self.clip.max_y
            || bounds.max_y <= self.clip.min_y
            || bounds.min_x >= self.clip.max_x
        {
            Culled::Hidden
        } else if bounds.max_x <= self.clip.min_x {
            Culled::Left
        } else {
            Culled::Visible
        }
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "segment counts stay below UNIFORM_LIMIT"
    )]
    fn quad(&mut self, from: Point, control: Point, to: Point, depth: u32) {
        match self.cull(&[from, control, to]) {
            Culled::Hidden => {}
            Culled::Left => self.line(from, to),
            Culled::Visible => {
                let steps = curve::quad_segments(from, control, to, self.tolerance);
                if steps > UNIFORM_LIMIT && depth < MAX_DEPTH {
                    let (left, right) = curve::split_quad(from, control, to);
                    self.quad(left[0], left[1], left[2], depth + 1);
                    self.quad(right[0], right[1], right[2], depth + 1);
                    return;
                }
                let steps = steps.min(UNIFORM_LIMIT);
                let mut previous = from;
                for step in 1..steps {
                    let point = curve::quad_point(from, control, to, step as f64 / steps as f64);
                    self.line(previous, point);
                    previous = point;
                }
                self.line(previous, to);
            }
        }
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "segment counts stay below UNIFORM_LIMIT"
    )]
    fn cubic(&mut self, from: Point, first: Point, second: Point, to: Point, depth: u32) {
        match self.cull(&[from, first, second, to]) {
            Culled::Hidden => {}
            Culled::Left => self.line(from, to),
            Culled::Visible => {
                let steps = curve::cubic_segments(from, first, second, to, self.tolerance);
                if steps > UNIFORM_LIMIT && depth < MAX_DEPTH {
                    let (left, right) = curve::split_cubic(from, first, second, to);
                    self.cubic(left[0], left[1], left[2], left[3], depth + 1);
                    self.cubic(right[0], right[1], right[2], right[3], depth + 1);
                    return;
                }
                let steps = steps.min(UNIFORM_LIMIT);
                let mut previous = from;
                for step in 1..steps {
                    let t = step as f64 / steps as f64;
                    let point = curve::cubic_point(from, first, second, to, t);
                    self.line(previous, point);
                    previous = point;
                }
                self.line(previous, to);
            }
        }
    }

    pub(crate) fn line(&mut self, from: Point, to: Point) {
        let flat = from.y.total_cmp(&to.y).is_eq();
        if flat || !from.is_finite() || !to.is_finite() {
            return;
        }
        let (top, bottom, winding) = if from.y < to.y {
            (from, to, 1.0)
        } else {
            (to, from, -1.0)
        };
        let clip = self.clip;
        if bottom.y <= clip.min_y || top.y >= clip.max_y {
            return;
        }
        let at = |y: f64| {
            let t = halves_ratio(y, top.y, bottom.y);
            Point::new(top.x * (1.0 - t) + bottom.x * t, y)
        };
        let upper = if top.y < clip.min_y {
            at(clip.min_y)
        } else {
            top
        };
        let lower = if bottom.y > clip.max_y {
            at(clip.max_y)
        } else {
            bottom
        };
        self.split(upper, lower, winding);
    }

    /// Cuts a downward piece where it crosses the clip's left and right sides.
    fn split(&mut self, upper: Point, lower: Point, winding: f32) {
        let (left, right) = (self.clip.min_x, self.clip.max_x);
        if upper.x >= right && lower.x >= right {
            return;
        }
        let crossing = |x: f64| {
            let inside = (upper.x < x) != (lower.x < x);
            inside.then(|| halves_ratio(x, upper.x, lower.x))
        };
        let mut cuts = [0.0, 1.0, 1.0, 1.0];
        let mut count = 1;
        for t in [crossing(left), crossing(right)].into_iter().flatten() {
            cuts[count] = t;
            count += 1;
        }
        cuts[count] = 1.0;
        let cuts = &mut cuts[..=count];
        cuts.sort_by(f64::total_cmp);
        let point = |t: f64| {
            if t <= 0.0 {
                upper
            } else if t >= 1.0 {
                lower
            } else {
                Point::new(
                    upper.x * (1.0 - t) + lower.x * t,
                    upper.y * (1.0 - t) + lower.y * t,
                )
            }
        };
        for pair in cuts.windows(2) {
            let (start, end) = (point(pair[0]), point(pair[1]));
            if end.y <= start.y {
                continue;
            }
            let middle = f64::midpoint(start.x, end.x);
            if middle >= right {
                continue;
            }
            let (start_x, end_x) = if middle <= left {
                (left, left)
            } else {
                (start.x.clamp(left, right), end.x.clamp(left, right))
            };
            self.edges.push(Edge {
                top_x: narrow(start_x - left),
                top: narrow(start.y - self.clip.min_y),
                bottom_x: narrow(end_x - left),
                bottom: narrow(end.y - self.clip.min_y),
                winding,
            });
        }
    }
}

enum Culled {
    Hidden,
    Left,
    Visible,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(from: Point, to: Point) -> Vec<Edge> {
        let mut edges = Vec::new();
        let mut builder = EdgeBuilder {
            edges: &mut edges,
            clip: Bounds::new(10.0, 10.0, 20.0, 20.0),
            tolerance: 0.1,
        };
        builder.line(from, to);
        edges
    }

    #[test]
    fn lines_outside_vertically_or_to_the_right_vanish() {
        assert_eq!(build(Point::new(0.0, 0.0), Point::new(30.0, 5.0)), []);
        assert_eq!(build(Point::new(25.0, 0.0), Point::new(30.0, 30.0)), []);
        assert_eq!(build(Point::new(0.0, 15.0), Point::new(30.0, 15.0)), []);
    }

    #[test]
    fn lines_left_of_the_clip_collapse_onto_its_side() {
        let edges = build(Point::new(0.0, 30.0), Point::new(5.0, 0.0));
        assert_eq!(
            edges,
            [Edge {
                top_x: 0.0,
                top: 0.0,
                bottom_x: 0.0,
                bottom: 10.0,
                winding: -1.0
            }]
        );
    }

    #[test]
    fn crossing_lines_split_at_both_sides() {
        let edges = build(Point::new(0.0, 10.0), Point::new(30.0, 20.0));
        assert_eq!(edges.len(), 2);
        assert!((edges[0].bottom - 10.0 / 3.0).abs() < 1e-6 && edges[0].bottom_x == 0.0);
        assert!(
            (edges[1].bottom - 20.0 / 3.0).abs() < 1e-6 && (edges[1].bottom_x - 10.0).abs() < 1e-6
        );
    }

    #[test]
    fn huge_lines_keep_their_slope() {
        let edges = build(Point::new(-1e12, 5.0 - 1e12), Point::new(1e12, 5.0 + 1e12));
        assert_eq!(edges.len(), 2);
        let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
        let (left, inside) = (edges[0], edges[1]);
        assert!(
            close(left.top_x, 0.0) && close(left.bottom_x, 0.0) && close(left.bottom, 5.0),
            "{left:?}"
        );
        assert!(
            close(inside.top, 5.0) && close(inside.bottom_x, 5.0) && close(inside.bottom, 10.0),
            "{inside:?}"
        );
    }
}
