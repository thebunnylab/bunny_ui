//! The outline CoreGraphics fills: what winds around a point twice counts once.
//!
//! CoreGraphics fills glyphs by the non-zero winding rule. Its rasterizer sums signed areas,
//! which count an overlap twice, so the outline has to lose the lines inside its own fill
//! first: the loops dilation leaves where an inner corner's joins cross, contours that overlap
//! (a cedilla on its letter) and strokes that cross themselves (San Francisco's letters).
//!
//! The edges group into runs that never turn back in x or y, so a run cannot cross itself and
//! two runs can only cross where their bounds overlap. Each crossing changes the winding on
//! the left of both edges by one; walking a contour from a point of known winding tells which
//! parts of it bound the fill. An outline that never crosses itself stays as it is.

use crate::render::web::vector::geometry::Point;

/// How far apart, in pixels, the points are moved to tell crossing edges from touching ones.
const NUDGE: f64 = 2.0e-5;

/// Closed contours of straight edges, their points one after the other.
#[derive(Debug, Default)]
pub struct Outline {
    points: Vec<Point>,
    /// Every point moved by next to nothing, each by its own amount, so that no three lie on a
    /// line: edges that only touch, or run along each other, then cross or do not, whichever
    /// way a point is looked at.
    nudged: Vec<Point>,
    /// Where each contour's points start.
    starts: Vec<usize>,
}

pub type Edge = (Point, Point);

impl Outline {
    pub fn with_capacity(points: usize) -> Self {
        Self {
            points: Vec::with_capacity(points),
            nudged: Vec::with_capacity(points),
            starts: Vec::with_capacity(4),
        }
    }

    pub fn begin(&mut self, at: Point) {
        self.starts.push(self.points.len());
        self.add(at);
    }

    pub fn push(&mut self, to: Point) {
        if self.points.last() != Some(&to) {
            self.add(to);
        }
    }

    fn add(&mut self, point: Point) {
        #[allow(clippy::cast_possible_truncation, reason = "a hash of the index")]
        let mixed = (self.points.len() as u32 + 1).wrapping_mul(0x9e37_79b9);
        let mixed = (mixed ^ (mixed >> 15)).wrapping_mul(0x85eb_ca6b);
        let part = |bits: u32| f64::from(bits & 0xffff) * (NUDGE / 65536.0) - NUDGE * 0.5;
        self.nudged.push(Point::new(
            point.x + part(mixed),
            point.y + part(mixed >> 16),
        ));
        self.points.push(point);
    }

    fn contours(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        let ends = self.starts.iter().skip(1).copied();
        self.starts
            .iter()
            .copied()
            .zip(ends.chain([self.points.len()]))
    }

    /// Every edge, each contour's last one back to its start included.
    pub fn edges(&self) -> impl Iterator<Item = Edge> + '_ {
        self.contours().flat_map(|(start, end)| {
            let points = &self.points[start..end];
            let next = points[1..].iter().chain([&points[0]]);
            points.iter().copied().zip(next.copied())
        })
    }
}

/// Edges of one contour that go on in the same quarter, `last` included, up to the point `end`.
#[derive(Debug, Clone, Copy)]
struct Run {
    first: usize,
    last: usize,
    end: usize,
    low: Point,
    high: Point,
}

impl Run {
    const EMPTY: Self = Self {
        first: 0,
        last: 0,
        end: 0,
        low: Point::ZERO,
        high: Point::ZERO,
    };

    /// The bounds `self` and `other` share, when the two can cross. Runs that follow each
    /// other and keep one direction only meet in the point between them.
    fn shared(&self, other: &Self) -> Option<(Point, Point)> {
        let low = Point::new(self.low.x.max(other.low.x), self.low.y.max(other.low.y));
        let high = Point::new(self.high.x.min(other.high.x), self.high.y.min(other.high.y));
        let apart = low.x > high.x || low.y > high.y;
        let follows = self.end == other.first || other.end == self.first;
        let corner = follows && (low.x == high.x || low.y == high.y);
        (!apart && !corner).then_some((low, high))
    }
}

/// A run's bounds rounded out to 32nds of a pixel, four sides of 15 bits to a word: its left,
/// bottom and negated right and top, and its right, top and negated left and bottom. Two runs'
/// bounds meet when no side of one's `near` passes the other's `far`.
#[derive(Debug, Clone, Copy)]
struct Reach {
    near: u64,
    far: u64,
}

impl Reach {
    const EMPTY: Self = Self { near: 0, far: 0 };
    /// The bit above each side.
    const ABOVE: u64 = 0x8000_8000_8000_8000;

    fn of(run: &Run) -> Self {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to 15 bits, which only makes far bounds meet"
        )]
        let side = |value: f64| ((value * 32.0 + 16384.0) as i32).clamp(0, 0x7fff) as u64;
        let word = |[a, b, c, d]: [f64; 4]| side(a) << 48 | side(b) << 32 | side(c) << 16 | side(d);
        let hair = 1.0 / 32.0;
        Self {
            near: word([
                run.low.x - hair,
                run.low.y - hair,
                -run.high.x - hair,
                -run.high.y - hair,
            ]),
            far: word([
                run.high.x + hair,
                run.high.y + hair,
                -run.low.x + hair,
                -run.low.y + hair,
            ]),
        }
    }

    const fn meets(self, other: Self) -> bool {
        ((other.far | Self::ABOVE) - self.near) & Self::ABOVE == Self::ABOVE
    }
}

/// Where another edge crosses `edge`, and how the winding on the edge's left changes there.
#[derive(Debug, Clone, Copy)]
struct Crossing {
    edge: usize,
    along: f64,
    at: Point,
    change: i32,
}

/// The most runs looked through without an allocation.
const USUAL_RUNS: usize = 96;
/// Room for the crossings of most outlines.
const USUAL_CROSSINGS: usize = 32;

/// The edges that bound the non-zero fill of `outline`, wound counterclockwise around it, when
/// the outline crosses itself.
pub fn resolve(outline: &Outline) -> Option<Vec<Edge>> {
    let mut usual = [Run::EMPTY; USUAL_RUNS];
    let mut many = Vec::new();
    let mut count = 0;
    runs(outline, |run| {
        if count < USUAL_RUNS {
            usual[count] = run;
        } else {
            if many.is_empty() {
                many.extend_from_slice(&usual);
            }
            many.push(run);
        }
        count += 1;
    });
    let runs = if many.is_empty() {
        &usual[..count]
    } else {
        &many[..]
    };
    let mut usual = [Reach::EMPTY; USUAL_RUNS];
    let many: Vec<Reach>;
    let reaches = if let Some(usual) = usual.get_mut(..count) {
        for (reach, run) in usual.iter_mut().zip(runs) {
            *reach = Reach::of(run);
        }
        &*usual
    } else {
        many = runs.iter().map(Reach::of).collect();
        &many[..]
    };
    let mut crossings = Vec::with_capacity(USUAL_CROSSINGS);
    for (index, run) in runs.iter().enumerate() {
        let reach = reaches[index];
        for (other, _) in (runs[index + 1..].iter().zip(&reaches[index + 1..]))
            .filter(|(_, other)| reach.meets(**other))
        {
            if let Some(shared) = run.shared(other) {
                cross(&outline.nudged, (run, other), shared, &mut crossings);
            }
        }
    }
    if crossings.is_empty() {
        return None;
    }
    crossings.sort_unstable_by(|a, b| a.edge.cmp(&b.edge).then(a.along.total_cmp(&b.along)));
    let mut out = Vec::with_capacity(outline.points.len() + crossings.len());
    let mut rest = &crossings[..];
    for contour in outline.contours() {
        let (own, later) = rest.split_at(rest.partition_point(|at| at.edge < contour.1));
        rest = later;
        walk(outline, contour, own, &mut out);
    }
    Some(out)
}

fn runs(outline: &Outline, mut each: impl FnMut(Run)) {
    for (start, end) in outline.contours() {
        let points = &outline.nudged;
        let mut run: Option<(Run, f64, f64)> = None;
        let first = points[start];
        let mut from = first;
        for edge in start..end {
            let next = if edge + 1 < end { edge + 1 } else { start };
            let to = if next == start { first } else { points[next] };
            let (dx, dy) = (to.x - from.x, to.y - from.y);
            let (low, high) = (
                Point::new(from.x.min(to.x), from.y.min(to.y)),
                Point::new(from.x.max(to.x), from.y.max(to.y)),
            );
            from = to;
            if let Some((run, across, up)) = &mut run
                && *across * dx >= 0.0
                && *up * dy >= 0.0
            {
                run.last = edge;
                run.end = next;
                run.low = Point::new(run.low.x.min(low.x), run.low.y.min(low.y));
                run.high = Point::new(run.high.x.max(high.x), run.high.y.max(high.y));
                continue;
            }
            let begun = Run {
                first: edge,
                last: edge,
                end: next,
                low,
                high,
            };
            if let Some((run, ..)) = run.replace((begun, dx, dy)) {
                each(run);
            }
        }
        if let Some((run, ..)) = run {
            each(run);
        }
    }
}

/// Whether `point` lies on the left of the line from `from` to `to`.
fn side(from: Point, to: Point, point: Point) -> f64 {
    (to - from).cross(point - from)
}

fn cross(
    points: &[Point],
    (run, other): (&Run, &Run),
    (low, high): (Point, Point),
    out: &mut Vec<Crossing>,
) {
    let outside = |from: Point, to: Point| {
        from.x.max(to.x) < low.x
            || from.x.min(to.x) > high.x
            || from.y.max(to.y) < low.y
            || from.y.min(to.y) > high.y
    };
    let after = |edge: usize, run: &Run| if edge < run.last { edge + 1 } else { run.end };
    for edge in run.first..=run.last {
        let edge_end = after(edge, run);
        let (a, b) = (points[edge], points[edge_end]);
        if outside(a, b) {
            continue;
        }
        for against in other.first..=other.last {
            let against_end = after(against, other);
            let (c, d) = (points[against], points[against_end]);
            if outside(c, d) || edge_end == against || against_end == edge {
                continue;
            }
            let (before, past) = (side(a, b, c), side(a, b, d));
            let (behind, ahead) = (side(c, d, a), side(c, d, b));
            if (before > 0.0) == (past > 0.0) || (behind > 0.0) == (ahead > 0.0) {
                continue;
            }
            let along = behind / (behind - ahead);
            let at = a + (b - a) * along;
            let change = if ahead > 0.0 { 1 } else { -1 };
            out.push(Crossing {
                edge,
                along,
                at,
                change,
            });
            out.push(Crossing {
                edge: against,
                along: before / (before - past),
                at,
                change: -change,
            });
        }
    }
}

/// Adds the parts of the contour from point `start` to `end` that bound the fill.
fn walk(
    outline: &Outline,
    (start, end): (usize, usize),
    crossings: &[Crossing],
    out: &mut Vec<Edge>,
) {
    let points = &outline.nudged;
    let next = |edge: usize| if edge + 1 < end { edge + 1 } else { start };
    let rise = |edge: usize| points[next(edge)].y - points[edge].y;
    let Some(tallest) = (start..end).max_by(|&a, &b| rise(a).abs().total_cmp(&rise(b).abs()))
    else {
        return;
    };
    let mut at = crossings.partition_point(|crossing| crossing.edge < tallest);
    let reach = match crossings.get(at) {
        Some(crossing) if crossing.edge == tallest => crossing.at,
        _ => points[next(tallest)],
    };
    let middle = (points[tallest] + reach) * 0.5;
    let mut winding = winding_right_of(outline, middle, tallest) + i32::from(rise(tallest) > 0.0);
    let mut add = |winding: i32, from: Point, to: Point| match winding {
        1 => out.push((from, to)),
        0 => out.push((to, from)),
        _ => {}
    };
    let drawn = &outline.points;
    for edge in (tallest..end).chain(start..tallest) {
        if edge == start {
            at = 0;
        }
        let mut from = drawn[edge];
        while let Some(crossing) = crossings.get(at).filter(|crossing| crossing.edge == edge) {
            add(winding, from, crossing.at);
            winding += crossing.change;
            from = crossing.at;
            at += 1;
        }
        add(winding, from, drawn[next(edge)]);
    }
}

/// The winding of the outline just right of `point`, which lies on the edge `own`.
fn winding_right_of(outline: &Outline, point: Point, own: usize) -> i32 {
    let points = &outline.nudged;
    let mut winding = 0;
    for (start, end) in outline.contours() {
        let mut from = points[start];
        let first = from;
        for edge in start..end {
            let to = if edge + 1 < end {
                points[edge + 1]
            } else {
                first
            };
            let falls = from.y > point.y;
            if edge != own && falls != (to.y > point.y) && (side(from, to, point) > 0.0) != falls {
                winding += if falls { -1 } else { 1 };
            }
            from = to;
        }
    }
    winding
}

#[cfg(test)]
mod tests {
    use super::super::CoreGraphics;
    use super::super::dilate::{Element, dilate, flatten};
    use super::*;

    fn outline(contours: &[&[(f64, f64)]]) -> Outline {
        let mut outline = Outline::default();
        for contour in contours {
            for (index, &(x, y)) in contour.iter().enumerate() {
                if index == 0 {
                    outline.begin(Point::new(x, y));
                } else {
                    outline.push(Point::new(x, y));
                }
            }
        }
        outline
    }

    fn area(edges: impl IntoIterator<Item = Edge>) -> f64 {
        let twice: f64 = edges.into_iter().map(|(from, to)| from.cross(to)).sum();
        twice * 0.5
    }

    fn resolved(outline: &Outline) -> f64 {
        area(resolve(outline).expect("the outline crosses itself"))
    }

    fn close(got: f64, want: f64) -> bool {
        (got - want).abs() < 1.0e-3
    }

    const SQUARE: [(f64, f64); 4] = [(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)];

    #[test]
    fn an_outline_that_never_crosses_itself_stays_as_it_is() {
        assert!(resolve(&outline(&[&SQUARE])).is_none());
        let hole = [(1.0, 1.0), (1.0, 3.0), (3.0, 3.0), (3.0, 1.0)];
        assert!(resolve(&outline(&[&SQUARE, &hole])).is_none());
    }

    #[test]
    fn an_inner_corners_crossed_joins_count_once() {
        let crossed = outline(&[&[
            (0.0, 0.0),
            (4.0, 0.0),
            (4.0, 2.2),
            (1.8, 2.2),
            (2.0, 2.0),
            (2.0, 4.0),
            (0.0, 4.0),
        ]]);
        let once = 2.0 * 4.0 + 2.0 * 2.2;
        assert!(area(crossed.edges()) > once + 0.01);
        assert!(close(resolved(&crossed), once));
    }

    #[test]
    fn contours_that_overlap_count_once() {
        let over = [(3.0, 1.0), (6.0, 1.0), (6.0, 3.0), (3.0, 3.0)];
        assert!(close(resolved(&outline(&[&SQUARE, &over])), 20.0));
    }

    #[test]
    fn contours_that_share_an_edge_and_a_corner_count_once() {
        let beside = [(4.0, 0.0), (6.0, 0.0), (6.0, 4.0), (4.0, 4.0)];
        let both = outline(&[&SQUARE, &beside]);
        let sum = resolve(&both).map_or_else(|| area(both.edges()), area);
        assert!(close(sum, 24.0));
        assert!(close(resolved(&outline(&[&SQUARE, &SQUARE])), 16.0));
    }

    /// A stroke that crosses itself around a counter, as Arabic heh and San Francisco's `e`
    /// draw theirs.
    const LOOPED: [(f64, f64); 10] = [
        (0.0, 0.0),
        (4.0, 0.0),
        (4.0, 4.0),
        (0.0, 4.0),
        (0.0, 2.5),
        (3.0, 2.5),
        (3.0, 1.0),
        (1.0, 1.0),
        (1.0, 3.0),
        (0.0, 3.0),
    ];

    #[test]
    fn a_counter_the_outline_draws_stays_open() {
        assert!(close(resolved(&outline(&[&LOOPED])), 16.0 - 3.0));
    }

    #[test]
    fn a_counter_small_enough_for_a_join_stays_open_when_dilated() {
        let point = |(x, y): (f64, f64)| Point::new(x * 0.25, y * 0.25);
        let mut path = vec![Element::Move(point(LOOPED[0]))];
        path.extend(LOOPED[1..].iter().map(|&at| Element::Line(point(at))));
        path.push(Element::Close);
        let drawn = flatten(dilate(&path, 0.0638, CoreGraphics::Macos27).into_iter());
        let moved = 0.0638;
        let side = 1.0 + 2.0 * moved;
        // The joins cut the four outer corners straight across.
        let corners = 2.0 * moved * moved;
        let counter = (0.5 - 2.0 * moved) * (0.375 - 2.0 * moved);
        assert!(close(resolved(&drawn), side * side - corners - counter));
    }

    #[test]
    fn many_runs_resolve_like_few() {
        let far: Vec<Vec<(f64, f64)>> = (1..60)
            .map(|step| {
                let x = 10.0 * f64::from(step);
                SQUARE.iter().map(|&(a, b)| (a + x, b)).collect()
            })
            .collect();
        let over = [(3.0, 1.0), (6.0, 1.0), (6.0, 3.0), (3.0, 3.0)];
        let mut contours: Vec<&[(f64, f64)]> = far.iter().map(Vec::as_slice).collect();
        contours.extend([&SQUARE[..], &over[..]]);
        assert!(close(resolved(&outline(&contours)), 59.0 * 16.0 + 20.0));
    }
}
