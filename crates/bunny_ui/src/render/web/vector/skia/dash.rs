//! `SkDashPathEffect` as Skia's raster backend applies it before stroking: `SkDashPath`
//! walks each contour with `SkContourMeasure` and cuts the "on" intervals out of it, curves
//! chopped where they end, conics kept as conics. Skia measures a curve by halving its
//! parameter range until each piece lies within half a device pixel of its chord.

use std::cmp::Ordering;

use super::curve::{conic_point, cubic_point, quad_point};
use super::geometry::{SkiaPoint, chop_cubic_at, chop_quad_at};
use super::path::{SkiaPath, SkiaVerb};
use crate::render::web::vector::raster::FillRule;

type P = SkiaPoint;

/// `SkContourMeasure`'s parameter scale: a segment's end as a fraction of this.
const MAX_T: u32 = 0x3FFF_FFFF;
#[allow(
    clippy::cast_precision_loss,
    reason = "Skia rounds the reciprocal the same way"
)]
const MAX_T_RECIPROCAL: f32 = 1.0 / MAX_T as f32;
/// The most dashes Skia cuts from one path before it gives up dashing it.
const MAX_DASH_COUNT: f32 = 1_000_000.0;

/// A dash pattern as `SkDashPathEffect::Make` keeps it: its intervals, on then off, and where
/// the phase falls in them.
#[derive(Debug, Clone, PartialEq)]
pub struct SkiaDash {
    intervals: Vec<f32>,
    length: f32,
    first_length: f32,
    first_index: usize,
}

impl SkiaDash {
    /// The pattern of `intervals` started `phase` along, as `SkDashPath::CalcDashParameters`
    /// lays it; `None` where `SkDashPath::ValidDashPath` refuses it: an odd count, a negative
    /// or infinite interval, or a pattern of no length.
    pub fn new(intervals: Vec<f32>, phase: f32) -> Option<Self> {
        if intervals.len() < 2 || !intervals.len().is_multiple_of(2) || !phase.is_finite() {
            return None;
        }
        if intervals
            .iter()
            .any(|&interval| interval < 0.0 || !interval.is_finite())
        {
            return None;
        }
        let length: f32 = intervals.iter().sum();
        if !(length > 0.0 && length.is_finite()) {
            return None;
        }
        let phase = if phase < 0.0 {
            let flipped = -phase;
            let flipped = if flipped > length {
                flipped % length
            } else {
                flipped
            };
            let phase = length - flipped;
            if phase == length { 0.0 } else { phase }
        } else if phase >= length {
            phase % length
        } else {
            phase
        };
        let (first_length, first_index) = first_interval(&intervals, phase);
        Some(Self {
            intervals,
            length,
            first_length,
            first_index,
        })
    }

    /// The "on" pieces of `path`, as `SkDashPath::InternalFilter` cuts them for a stroke whose
    /// resolution scale is `res_scale`; `None` past Skia's limit on dashes, when the stroke
    /// goes undashed.
    pub fn apply(&self, path: &SkiaPath, res_scale: f32) -> Option<SkiaPath> {
        let mut out = SkiaPath::new(FillRule::NonZero);
        let tolerance = 0.5 / res_scale;
        let count = self.intervals.len();
        let mut dashes = 0.0_f32;
        for contour in contours(path.verbs(), tolerance) {
            let mut skip_first = contour.closed;
            let mut added = false;
            let length = contour.length;
            let mut index = self.first_index;
            #[allow(clippy::cast_precision_loss, reason = "a handful of intervals")]
            let pairs = (count >> 1) as f32;
            dashes += length * pairs / self.length;
            if dashes > MAX_DASH_COUNT {
                return None;
            }
            // Skia walks in double precision so that long paths of short dashes end.
            let mut distance = 0.0_f64;
            let mut dash = f64::from(self.first_length);
            while distance < f64::from(length) {
                added = false;
                if index.is_multiple_of(2) && !skip_first {
                    added = true;
                    #[allow(clippy::cast_possible_truncation, reason = "SkDoubleToScalar")]
                    contour.segment(distance as f32, (distance + dash) as f32, true, &mut out);
                }
                distance += dash;
                skip_first = false;
                index += 1;
                if index == count {
                    index = 0;
                }
                dash = f64::from(self.intervals[index]);
            }
            if contour.closed && self.first_index.is_multiple_of(2) && self.first_length >= 0.0 {
                contour.segment(0.0, self.first_length, !added, &mut out);
            }
        }
        Some(out)
    }
}

/// `find_first_interval`: how much of the interval the phase falls in is left, and its index.
fn first_interval(intervals: &[f32], mut phase: f32) -> (f32, usize) {
    for (index, &gap) in intervals.iter().enumerate() {
        if phase > gap || (phase == gap && gap != 0.0) {
            phase -= gap;
        } else {
            return (gap - phase, index);
        }
    }
    (intervals[0], 0)
}

// =============================================================================
// SkContourMeasure
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Line,
    Quad,
    Cubic,
    Conic,
}

/// A piece of a contour as `SkContourMeasure::Segment` keeps it: the distance along the
/// contour at its end, where its curve's points start, and its end on the curve.
#[derive(Debug, Clone, Copy)]
struct Segment {
    distance: f32,
    point: usize,
    t: u32,
    kind: Kind,
}

impl Segment {
    #[allow(
        clippy::cast_precision_loss,
        reason = "Skia scales the parameter in floats"
    )]
    fn scalar_t(self) -> f32 {
        self.t as f32 * MAX_T_RECIPROCAL
    }
}

/// One contour measured: its pieces and the points of its curves, where a conic keeps its
/// weight in the point after its start, as Skia keeps it.
#[derive(Debug, Default)]
struct Contour {
    segments: Vec<Segment>,
    points: Vec<P>,
    length: f32,
    closed: bool,
}

/// The contours of `verbs` that have length, measured to `tolerance`, as
/// `SkContourMeasureIter` yields them.
fn contours(verbs: &[SkiaVerb], tolerance: f32) -> Vec<Contour> {
    let mut contours = Vec::new();
    let mut at = 0;
    while at < verbs.len() {
        let (contour, next) = measure(verbs, at, tolerance);
        at = next;
        if let Some(contour) = contour {
            contours.push(contour);
        }
    }
    contours
}

/// `SkContourMeasureIter::Impl::buildSegments` from the verb at `start`: the contour, if it
/// has length, and the verb the next one starts at.
fn measure(verbs: &[SkiaVerb], start: usize, tolerance: f32) -> (Option<Contour>, usize) {
    let mut contour = Contour::default();
    let mut index = 0_usize;
    let mut distance = 0.0_f32;
    let mut closed = false;
    let mut moved = false;
    let mut last = P::new(0.0, 0.0);
    let mut at = start;
    while at < verbs.len() {
        let verb = verbs[at];
        if moved && matches!(verb, SkiaVerb::Move(_)) {
            break;
        }
        at += 1;
        match verb {
            SkiaVerb::Move(point) => {
                if moved {
                    index += 1;
                }
                contour.points.push(point);
                moved = true;
                last = point;
            }
            SkiaVerb::Line(point) => {
                let before = distance;
                distance = contour.line(last, point, distance, index);
                if distance > before {
                    contour.points.push(point);
                    index += 1;
                }
                last = point;
            }
            SkiaVerb::Quad(control, end) => {
                let before = distance;
                let quad = [last, control, end];
                distance = contour.quad(quad, distance, (0, MAX_T), index, tolerance);
                if distance > before {
                    contour.points.extend([control, end]);
                    index += 2;
                }
                last = end;
            }
            SkiaVerb::Conic(control, end, weight) => {
                let before = distance;
                let conic = ([last, control, end], weight);
                let ends = ((0, last), (MAX_T, end));
                distance = contour.conic(conic, distance, ends, index, tolerance);
                if distance > before {
                    contour.points.extend([P::new(weight, 0.0), control, end]);
                    index += 3;
                }
                last = end;
            }
            SkiaVerb::Cubic(first, second, end) => {
                let before = distance;
                let cubic = [last, first, second, end];
                distance = contour.cubic(cubic, distance, (0, MAX_T), index, tolerance);
                if distance > before {
                    contour.points.extend([first, second, end]);
                    index += 3;
                }
                last = end;
            }
            SkiaVerb::Close => closed = true,
        }
    }
    if !distance.is_finite() || contour.segments.is_empty() {
        return (None, at);
    }
    if closed {
        let before = distance;
        let first = contour.points[0];
        distance = contour.line(contour.points[index], first, distance, index);
        if distance > before {
            contour.points.push(first);
        }
    }
    contour.length = distance;
    contour.closed = closed;
    (Some(contour), at)
}

/// `tspan_big_enough`: whether a parameter range is still wide enough to halve.
const fn big_enough(span: u32) -> bool {
    span >> 10 != 0
}

fn distance(a: P, b: P) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    (dx * dx + dy * dy).sqrt()
}

/// `cheap_dist_exceeds_limit`.
fn exceeds(point: P, x: f32, y: f32, tolerance: f32) -> bool {
    let dist = (x - point.x).abs().max((y - point.y).abs());
    dist > tolerance
}

/// `quad_too_curvy`.
fn quad_too_curvy([p0, p1, p2]: [P; 3], tolerance: f32) -> bool {
    let dx = p1.x * 0.5 - (p0.x + p2.x) * 0.25;
    let dy = p1.y * 0.5 - (p0.y + p2.y) * 0.25;
    let dist = dx.abs().max(dy.abs());
    dist > tolerance
}

/// `conic_too_curvy`.
fn conic_too_curvy(first: P, middle: P, last: P, tolerance: f32) -> bool {
    let ends = P::new((first.x + last.x) * 0.5, (first.y + last.y) * 0.5);
    let dist = (middle.x - ends.x).abs().max((middle.y - ends.y).abs());
    dist > tolerance
}

/// `cubic_too_curvy`.
fn cubic_too_curvy([p0, p1, p2, p3]: [P; 4], tolerance: f32) -> bool {
    let third = 1.0 / 3.0;
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    exceeds(
        p1,
        lerp(p0.x, p3.x, third),
        lerp(p0.y, p3.y, third),
        tolerance,
    ) || exceeds(
        p2,
        lerp(p0.x, p3.x, 2.0 * third),
        lerp(p0.y, p3.y, 2.0 * third),
        tolerance,
    )
}

#[allow(
    clippy::cast_precision_loss,
    reason = "Skia scales the parameter in floats"
)]
fn scalar(t: u32) -> f32 {
    t as f32 * MAX_T_RECIPROCAL
}

impl Contour {
    fn push(&mut self, distance: f32, point: usize, t: u32, kind: Kind) {
        self.segments.push(Segment {
            distance,
            point,
            t,
            kind,
        });
    }

    /// `compute_line_seg`.
    fn line(&mut self, from: P, to: P, mut total: f32, point: usize) -> f32 {
        let before = total;
        total += distance(from, to);
        if total > before {
            self.push(total, point, MAX_T, Kind::Line);
        }
        total
    }

    /// `compute_quad_segs`.
    fn quad(
        &mut self,
        quad: [P; 3],
        mut total: f32,
        (min, max): (u32, u32),
        point: usize,
        tolerance: f32,
    ) -> f32 {
        if big_enough(max - min) && quad_too_curvy(quad, tolerance) {
            let halves = chop_quad_at(quad, 0.5);
            let half = (min + max) >> 1;
            total = self.quad(
                [halves[0], halves[1], halves[2]],
                total,
                (min, half),
                point,
                tolerance,
            );
            total = self.quad(
                [halves[2], halves[3], halves[4]],
                total,
                (half, max),
                point,
                tolerance,
            );
        } else {
            let before = total;
            total += distance(quad[0], quad[2]);
            if total > before {
                self.push(total, point, max, Kind::Quad);
            }
        }
        total
    }

    /// `compute_conic_segs`.
    fn conic(
        &mut self,
        (conic, weight): ([P; 3], f32),
        mut total: f32,
        ((min, min_point), (max, max_point)): ((u32, P), (u32, P)),
        point: usize,
        tolerance: f32,
    ) -> f32 {
        let half = (min + max) >> 1;
        let half_point = conic_point(conic, weight, scalar(half));
        if !half_point.is_finite() {
            return total;
        }
        if big_enough(max - min) && conic_too_curvy(min_point, half_point, max_point, tolerance) {
            let low = ((min, min_point), (half, half_point));
            let high = ((half, half_point), (max, max_point));
            total = self.conic((conic, weight), total, low, point, tolerance);
            total = self.conic((conic, weight), total, high, point, tolerance);
        } else {
            let before = total;
            total += distance(min_point, max_point);
            if total > before {
                self.push(total, point, max, Kind::Conic);
            }
        }
        total
    }

    /// `compute_cubic_segs`.
    fn cubic(
        &mut self,
        cubic: [P; 4],
        mut total: f32,
        (min, max): (u32, u32),
        point: usize,
        tolerance: f32,
    ) -> f32 {
        if big_enough(max - min) && cubic_too_curvy(cubic, tolerance) {
            let halves = chop_cubic_at(cubic, 0.5);
            let half = (min + max) >> 1;
            let low = [halves[0], halves[1], halves[2], halves[3]];
            let high = [halves[3], halves[4], halves[5], halves[6]];
            total = self.cubic(low, total, (min, half), point, tolerance);
            total = self.cubic(high, total, (half, max), point, tolerance);
        } else {
            let before = total;
            total += distance(cubic[0], cubic[3]);
            if total > before {
                self.push(total, point, max, Kind::Cubic);
            }
        }
        total
    }

    /// `SkContourMeasure::distanceToSegment`: the piece `distance` falls in, and where on
    /// its curve.
    fn at(&self, distance: f32) -> (usize, f32) {
        let index = search(&self.segments, distance);
        let segment = self.segments[index];
        let (mut start_t, mut start_d) = (0.0, 0.0);
        if index > 0 {
            let before = self.segments[index - 1];
            start_d = before.distance;
            if before.point == segment.point {
                start_t = before.scalar_t();
            }
        }
        let t = start_t
            + (segment.scalar_t() - start_t) * (distance - start_d) / (segment.distance - start_d);
        (index, t)
    }

    /// `SkContourMeasure::getSegment`: the stretch from `start` to `stop` along the contour,
    /// appended to `out`, moved to first when `move_to`.
    fn segment(&self, start: f32, stop: f32, move_to: bool, out: &mut SkiaPath) {
        let start = start.max(0.0);
        let stop = stop.min(self.length);
        // a NaN end draws nothing, as Skia's `!(startD <= stopD)` returns
        if start.partial_cmp(&stop).is_none_or(Ordering::is_gt) || self.segments.is_empty() {
            return;
        }
        let (mut index, mut start_t) = self.at(start);
        let (stop_index, stop_t) = self.at(stop);
        if !start_t.is_finite() || !stop_t.is_finite() {
            return;
        }
        let stop_point = self.segments[stop_index].point;
        let mut segment = self.segments[index];
        if move_to {
            out.push(SkiaVerb::Move(position(
                &self.points[segment.point..],
                segment.kind,
                start_t,
            )));
        }
        if segment.point == stop_point {
            piece(
                &self.points[segment.point..],
                segment.kind,
                (start_t, stop_t),
                out,
            );
            return;
        }
        loop {
            piece(
                &self.points[segment.point..],
                segment.kind,
                (start_t, 1.0),
                out,
            );
            let point = segment.point;
            while self.segments[index].point == point {
                index += 1;
            }
            segment = self.segments[index];
            start_t = 0.0;
            if segment.point >= stop_point {
                break;
            }
        }
        piece(
            &self.points[segment.point..],
            segment.kind,
            (0.0, stop_t),
            out,
        );
    }
}

/// `SkTSearch` over the pieces' distances, its miss flipped back to where `key` would go.
fn search(segments: &[Segment], key: f32) -> usize {
    let (mut low, mut high) = (0, segments.len() - 1);
    while low < high {
        let middle = low + ((high - low) >> 1);
        if segments[middle].distance < key {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    if segments[high].distance < key {
        high += 1;
    }
    high.min(segments.len() - 1)
}

/// `compute_pos_tan`'s position, for the curve whose points start `points`.
fn position(points: &[P], kind: Kind, t: f32) -> P {
    match kind {
        Kind::Line => P::new(
            points[0].x + (points[1].x - points[0].x) * t,
            points[0].y + (points[1].y - points[0].y) * t,
        ),
        Kind::Quad => quad_point([points[0], points[1], points[2]], t),
        Kind::Cubic => cubic_point([points[0], points[1], points[2], points[3]], t),
        Kind::Conic => conic_point([points[0], points[2], points[3]], points[1].x, t),
    }
}

/// `SkContourMeasure_segTo`: the curve whose points start `points`, from `start` to `stop`.
fn piece(points: &[P], kind: Kind, (start, stop): (f32, f32), out: &mut SkiaPath) {
    if start == stop {
        if let Some(last) = out.points().last() {
            // A dash of no length still caps, so it stays a line of no length.
            out.push(SkiaVerb::Line(last));
        }
        return;
    }
    match kind {
        Kind::Line => {
            let end = if stop == 1.0 {
                points[1]
            } else {
                position(points, kind, stop)
            };
            out.push(SkiaVerb::Line(end));
        }
        Kind::Quad => {
            let quad = [points[0], points[1], points[2]];
            let verb = match (start == 0.0, stop == 1.0) {
                (true, true) => SkiaVerb::Quad(points[1], points[2]),
                (true, false) => {
                    let parts = chop_quad_at(quad, stop);
                    SkiaVerb::Quad(parts[1], parts[2])
                }
                (false, true) => {
                    let parts = chop_quad_at(quad, start);
                    SkiaVerb::Quad(parts[3], parts[4])
                }
                (false, false) => {
                    let parts = chop_quad_at(quad, start);
                    let rest = chop_quad_at(
                        [parts[2], parts[3], parts[4]],
                        (stop - start) / (1.0 - start),
                    );
                    SkiaVerb::Quad(rest[1], rest[2])
                }
            };
            out.push(verb);
        }
        Kind::Cubic => {
            let cubic = [points[0], points[1], points[2], points[3]];
            let verb = match (start == 0.0, stop == 1.0) {
                (true, true) => SkiaVerb::Cubic(points[1], points[2], points[3]),
                (true, false) => {
                    let parts = chop_cubic_at(cubic, stop);
                    SkiaVerb::Cubic(parts[1], parts[2], parts[3])
                }
                (false, true) => {
                    let parts = chop_cubic_at(cubic, start);
                    SkiaVerb::Cubic(parts[4], parts[5], parts[6])
                }
                (false, false) => {
                    let parts = chop_cubic_at(cubic, start);
                    let rest = chop_cubic_at(
                        [parts[3], parts[4], parts[5], parts[6]],
                        (stop - start) / (1.0 - start),
                    );
                    SkiaVerb::Cubic(rest[1], rest[2], rest[3])
                }
            };
            out.push(verb);
        }
        Kind::Conic => {
            let conic = Conic {
                points: [points[0], points[2], points[3]],
                weight: points[1].x,
            };
            let part = match (start == 0.0, stop == 1.0) {
                (true, true) => Some(conic),
                (true, false) => conic.chop_at(stop).map(|[low, _]| low),
                (false, true) => conic.chop_at(start).map(|[_, high]| high),
                (false, false) => Some(conic.chop_between(start, stop)),
            };
            if let Some(Conic { points, weight }) = part {
                out.push(SkiaVerb::Conic(points[1], points[2], weight));
            }
        }
    }
}

// =============================================================================
// SkConic chops
// =============================================================================

#[derive(Debug, Clone, Copy)]
struct Conic {
    points: [P; 3],
    weight: f32,
}

impl Conic {
    /// `SkConic::chopAt(t, dst)`: the conic split at `t` through its homogeneous points.
    fn chop_at(self, t: f32) -> Option<[Self; 2]> {
        let [p0, p1, p2] = self.points;
        let w = self.weight;
        let lift = [
            [p0.x, p0.y, 1.0],
            [p1.x * w, p1.y * w, w],
            [p2.x, p2.y, 1.0],
        ];
        let interp = |a: f32, b: f32| a + (b - a) * t;
        let mut split = [[0.0_f32; 3]; 3];
        for axis in 0..3 {
            let ab = interp(lift[0][axis], lift[1][axis]);
            let bc = interp(lift[1][axis], lift[2][axis]);
            split[0][axis] = ab;
            split[1][axis] = interp(ab, bc);
            split[2][axis] = bc;
        }
        let down = |[x, y, z]: [f32; 3]| P::new(x / z, y / z);
        let middle = down(split[1]);
        let root = split[1][2].sqrt();
        let low = Self {
            points: [p0, down(split[0]), middle],
            weight: split[0][2] / root,
        };
        let high = Self {
            points: [middle, down(split[2]), p2],
            weight: split[2][2] / root,
        };
        let finite =
            |conic: &Self| conic.weight.is_finite() && conic.points.iter().all(|p| p.is_finite());
        (finite(&low) && finite(&high)).then_some([low, high])
    }

    /// `SkConic::chopAt(t1, t2, dst)`: the part of the conic from `t1` to `t2`.
    fn chop_between(self, t1: f32, t2: f32) -> Self {
        if t1 == 0.0 || t2 == 1.0 {
            if t1 == 0.0 && t2 == 1.0 {
                return self;
            }
            if let Some(pair) = self.chop_at(if t1 == 0.0 { t2 } else { t1 }) {
                return pair[usize::from(t1 != 0.0)];
            }
        }
        let [p0, p1, p2] = self.points;
        let w = self.weight;
        let p1w = p1 * w;
        let (numer_a, numer_b, numer_c) = (p2 - (p1w + p1w) + p0, (p1w - p0) + (p1w - p0), p0);
        let denom_b = (w - 1.0) + (w - 1.0);
        let denom_a = 0.0 - denom_b;
        let numer = |t: f32| (numer_a * t + numer_b) * t + numer_c;
        let denom = |t: f32| (denom_a * t + denom_b) * t + 1.0;
        let (a_xy, a_zz) = (numer(t1), denom(t1));
        let middle = (t1 + t2) / 2.0;
        let (d_xy, d_zz) = (numer(middle), denom(middle));
        let (c_xy, c_zz) = (numer(t2), denom(t2));
        let b_xy = (d_xy + d_xy) - (a_xy + c_xy) * 0.5;
        let b_zz = (d_zz + d_zz) - (a_zz + c_zz) * 0.5;
        let over = |xy: P, zz: f32| P::new(xy.x / zz, xy.y / zz);
        Self {
            points: [over(a_xy, a_zz), over(b_xy, b_zz), over(c_xy, c_zz)],
            weight: b_zz / (a_zz * c_zz).sqrt(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn circle() -> SkiaPath {
        SkiaPath::oval(4.5, 4.5, 19.5, 19.5, 1)
    }

    #[test]
    fn a_phase_past_the_pattern_wraps_and_a_negative_one_flips() {
        let dash = SkiaDash::new(vec![14.0, 33.12], -15.7).unwrap();
        assert_eq!(dash.first_index, 1);
        assert!(
            (dash.first_length - 15.7).abs() < 1.0e-4,
            "{}",
            dash.first_length
        );
        let wrapped = SkiaDash::new(vec![14.0, 33.12], 47.12 + 3.0).unwrap();
        assert_eq!(wrapped.first_index, 0);
        assert!(
            (wrapped.first_length - 11.0).abs() < 1.0e-3,
            "{}",
            wrapped.first_length
        );
        assert_eq!(SkiaDash::new(vec![1.0], 0.0), None);
        assert_eq!(SkiaDash::new(vec![0.0, 0.0], 0.0), None);
        assert_eq!(SkiaDash::new(vec![1.0, -1.0], 0.0), None);
    }

    #[test]
    fn a_circle_measures_its_circumference_in_conics() {
        let contours = contours(circle().verbs(), 0.5);
        assert_eq!(contours.len(), 1);
        // chords within half a pixel of the arcs, as `SkContourMeasure` lays them, fall short
        let circumference = std::f32::consts::PI * 15.0;
        let length = contours[0].length;
        assert!(
            length < circumference && length > circumference - 0.5,
            "{length}"
        );
        assert!(contours[0].closed);
    }

    #[test]
    fn a_dash_of_a_circle_stays_on_the_circle_and_in_conics() {
        let dash = SkiaDash::new(vec![14.0, 33.12], 0.0).unwrap();
        let dashed = dash.apply(&circle(), 1.0).unwrap();
        let verbs = dashed.verbs();
        assert!(matches!(verbs[0], SkiaVerb::Move(_)));
        assert!(
            verbs
                .iter()
                .skip(1)
                .all(|verb| matches!(verb, SkiaVerb::Conic(..)))
        );
        for verb in verbs {
            let end = match *verb {
                SkiaVerb::Move(p) | SkiaVerb::Conic(_, p, _) => p,
                _ => continue,
            };
            let radius = distance(end, P::new(12.0, 12.0));
            assert!((radius - 7.5).abs() < 1.0e-3, "{radius}");
        }
    }
}
