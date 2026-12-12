use std::f64::consts::{PI, TAU};

use crate::render::web::vector::arc;
use crate::render::web::vector::geometry::Point;
use crate::render::web::vector::path::Path;
use crate::render::web::vector::stroke::{LineCap, LineJoin, Vertex};
use crate::render::web::vector::transform::Transform;

/// Emits a stroke as a union of positively wound pieces: one quad per segment plus every join
/// and cap. Filling the result with the nonzero rule paints exactly the swept area.
pub(crate) struct Outliner<'a> {
    pub(crate) out: &'a mut Path,
    pub(crate) half: f64,
    pub(crate) join: LineJoin,
    pub(crate) cap: LineCap,
    pub(crate) miter_limit: f64,
    pub(crate) tolerance: f64,
}

fn direction(from: Point, to: Point) -> Option<Point> {
    (to - from).normalized()
}

const fn perpendicular(vector: Point) -> Point {
    Point::new(-vector.y, vector.x)
}

impl Outliner<'_> {
    pub(crate) fn open(&mut self, vertices: &[Vertex]) {
        let [first, second, ..] = *vertices else {
            return;
        };
        let [.., before_last, last] = *vertices else {
            return;
        };
        let (Some(head), Some(tail)) = (
            direction(first.point, second.point),
            direction(before_last.point, last.point),
        ) else {
            return;
        };
        for pair in vertices.windows(2) {
            self.piece(pair[0], pair[1]);
        }
        for window in vertices.windows(3) {
            self.vertex(window[0].point, window[1], window[2].point);
        }
        self.cap(first.point, -first.leaving.unwrap_or(head));
        self.cap(last.point, last.arriving.unwrap_or(tail));
    }

    pub(crate) fn closed(&mut self, vertices: &[Vertex]) {
        let count = vertices.len();
        if count < 2 {
            return;
        }
        for index in 0..count {
            self.piece(vertices[index], vertices[(index + 1) % count]);
        }
        for index in 0..count {
            let previous = vertices[(index + count - 1) % count].point;
            self.vertex(
                previous,
                vertices[index],
                vertices[(index + 1) % count].point,
            );
        }
    }

    /// Both caps of a zero-length line, back to back, facing `along`.
    pub(crate) fn dot(&mut self, at: Point, along: Point) {
        let half = self.half;
        match self.cap {
            LineCap::Butt => {}
            LineCap::Round => {
                self.out.begin(at + Point::new(half, 0.0));
                self.arc(at, 0.0, TAU);
                self.out.close();
            }
            LineCap::Square => {
                let (ahead, side) = (along * half, perpendicular(along) * half);
                self.polygon(&[
                    at - side - ahead,
                    at - side + ahead,
                    at + side + ahead,
                    at + side - ahead,
                ]);
            }
        }
    }

    /// The area one chord sweeps. On the side a curve turns towards, its ends stand square to
    /// the curve, so a stroke wider than a tight curve does not spill past the centre; on the
    /// other side they stand square to the chord inside a curve, where round turns complete
    /// them. Both halves meet at the chord, and every part is wound the same way.
    fn piece(&mut self, from: Vertex, to: Vertex) {
        let Some(along) = direction(from.point, to.point) else {
            return;
        };
        let normal =
            |direction: Option<Point>| perpendicular(direction.unwrap_or(along)) * self.half;
        let chord = perpendicular(along) * self.half;
        let (start, end) = (normal(from.leaving), normal(to.arriving));
        let start_outer = if from.smooth { chord } else { start };
        let end_outer = if to.smooth { chord } else { end };
        let turn = from
            .leaving
            .unwrap_or(along)
            .cross(to.arriving.unwrap_or(along));
        let (inner, outer) = if turn > 0.0 {
            ((start, end), (-start_outer, -end_outer))
        } else {
            ((-start, -end), (start_outer, end_outer))
        };
        let (from, to) = (from.point, to.point);
        if inner.0 == -outer.0 && inner.1 == -outer.1 {
            let corners = [from + inner.0, from + outer.0, to + outer.1, to + inner.1];
            match crossing(corners[0], corners[1], corners[3], corners[2]) {
                Some(cross) => {
                    self.positive(&[corners[0], cross, corners[3]]);
                    self.positive(&[cross, corners[1], corners[2]]);
                }
                None => self.positive(&corners),
            }
            return;
        }
        self.half_piece(from, to, inner);
        self.half_piece(from, to, outer);
    }

    /// The part of a piece on one side of its chord: out along `sides` from each end.
    fn half_piece(&mut self, from: Point, to: Point, (start, end): (Point, Point)) {
        let (far_start, far_end) = (from + start, to + end);
        match crossing(from, far_start, to, far_end) {
            Some(cross) => {
                self.positive(&[from, to, cross]);
                self.positive(&[cross, far_start, far_end]);
            }
            None => self.positive(&[from, to, far_end, far_start]),
        }
    }

    fn vertex(&mut self, previous: Point, vertex: Vertex, next: Point) {
        let at = vertex.point;
        let (Some(incoming), Some(outgoing)) = (direction(previous, at), direction(at, next))
        else {
            return;
        };
        if vertex.smooth {
            self.turn(at, incoming, outgoing, LineJoin::Round);
            return;
        }
        let arriving = vertex.arriving.unwrap_or(incoming);
        let leaving = vertex.leaving.unwrap_or(outgoing);
        self.turn(at, arriving, leaving, self.join);
    }

    fn cap(&mut self, at: Point, outward: Point) {
        let half = self.half;
        let side = perpendicular(outward) * half;
        match self.cap {
            LineCap::Butt => {}
            LineCap::Square => {
                let ahead = outward * half;
                self.polygon(&[at - side, at - side + ahead, at + side + ahead, at + side]);
            }
            LineCap::Round => {
                let start = (-side.y).atan2(-side.x);
                self.out.begin(at - side);
                self.arc(at, start, PI);
                self.out.close();
            }
        }
    }

    /// Fills the wedge outside a turn from `incoming` to `outgoing` at `at`.
    fn turn(&mut self, at: Point, incoming: Point, outgoing: Point, join: LineJoin) {
        let cross = incoming.cross(outgoing);
        let dot = incoming.dot(outgoing).clamp(-1.0, 1.0);
        if cross.abs() <= 1e-12 && dot > 0.0 {
            return;
        }
        let turn = if cross > 0.0 { 1.0 } else { -1.0 };
        let first = perpendicular(incoming) * -turn;
        let second = perpendicular(outgoing) * -turn;
        let (low, high) = if turn > 0.0 {
            (first, second)
        } else {
            (second, first)
        };
        let half = self.half;
        let bevel = [at, at + low * half, at + high * half];
        match join {
            LineJoin::Bevel => self.polygon(&bevel),
            LineJoin::Miter => {
                if dot > -1.0 && (1.0 + dot) * self.miter_limit * self.miter_limit >= 2.0 {
                    let tip = at + (first + second) * (half / (1.0 + dot));
                    self.polygon(&[at, at + low * half, tip, at + high * half]);
                } else {
                    self.polygon(&bevel);
                }
            }
            LineJoin::Round => {
                let angle = dot.acos();
                if half * (1.0 - (angle / 2.0).cos()) <= self.tolerance {
                    self.polygon(&bevel);
                } else {
                    self.out.begin(at);
                    self.out.push_line(at + low * half);
                    self.arc(at, low.y.atan2(low.x), angle);
                    self.out.close();
                }
            }
        }
    }

    fn arc(&mut self, center: Point, start: f64, sweep: f64) {
        let frame = Transform::translation(center.x, center.y).pre_scale(self.half, self.half);
        for [first, second, to] in arc::cubics(frame, start, sweep, self.half) {
            self.out.push_cubic(first, second, to);
        }
    }

    fn polygon(&mut self, points: &[Point]) {
        let [first, rest @ ..] = points else {
            return;
        };
        self.out.begin(*first);
        for point in rest {
            self.out.push_line(*point);
        }
        self.out.close();
    }

    /// A polygon wound the way every other piece is, so the nonzero union stays exact.
    fn positive(&mut self, points: &[Point]) {
        if area(points) >= 0.0 {
            self.polygon(points);
        } else {
            let mut reversed = points.to_vec();
            reversed.reverse();
            self.polygon(&reversed);
        }
    }
}

/// Twice the signed area of a polygon.
fn area(points: &[Point]) -> f64 {
    let count = points.len();
    (0..count)
        .map(|index| points[index].cross(points[(index + 1) % count]))
        .sum()
}

/// Where segment `start`-`end` crosses segment `other_start`-`other_end`, strictly inside both.
fn crossing(start: Point, end: Point, other_start: Point, other_end: Point) -> Option<Point> {
    let (first, second) = (end - start, other_end - other_start);
    let denominator = first.cross(second);
    if denominator.abs() <= f64::EPSILON * first.dot(first).max(second.dot(second)) {
        return None;
    }
    let offset = other_start - start;
    let along_first = offset.cross(second) / denominator;
    let along_second = offset.cross(first) / denominator;
    let inside = |value: f64| value > 1e-9 && value < 1.0 - 1e-9;
    (inside(along_first) && inside(along_second)).then(|| start + first * along_first)
}
