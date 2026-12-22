//! `SkStroke`: the outline Skia fills, nonzero, for a stroke wider than a hairline. Curves are
//! offset by quads that stay within a quarter of a device pixel, joins and caps come from
//! `SkStrokerPriv`, and each contour is its outer side followed by its inner side reversed.

use super::curve::{
    NEARLY_ZERO, ROOT2_OVER2, chop_cubic, conic_point, conic_tangent, cubic_cusp,
    cubic_inflections, cubic_max_curvature, cubic_point, cubic_tangent, nearly_equal,
    quad_max_curvature, quad_point, quad_tangent, unit_arc,
};
use super::dash::SkiaDash;
use super::geometry::{SkiaPoint, unit_quad_roots};
use super::path::{Round, SkiaInk, SkiaMatrix, SkiaPath, SkiaRRect, SkiaRadii, SkiaVerb, rect_contour};
use crate::render::web::vector::raster::FillRule;
use crate::render::web::vector::stroke::{LineCap, LineJoin};

type P = SkiaPoint;

const TANGENT_LIMIT: u32 = 15;
const CUBIC_LIMIT: u32 = 24;
const CONIC_LIMIT: u32 = 33;
const QUAD_LIMIT: u32 = 33;
const ONE_OVER_SQRT2: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// A stroke as `SkPaint` describes it to `SkStroke`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkiaStroke {
    pub width: f32,
    pub miter_limit: f32,
    pub cap: LineCap,
    pub join: LineJoin,
}

impl SkiaStroke {
    /// `skpathutils::FillPathWithPaint` under `matrix`, then mapped to device space: the path
    /// `drawPath` fills for a stroke wider than a hairline.
    pub fn outline(&self, path: &SkiaPath, matrix: SkiaMatrix) -> SkiaPath {
        let finite = path.points().all(SkiaPoint::is_finite);
        let mut out = SkiaPath::new(FillRule::NonZero);
        if !finite {
            return out;
        }
        let built = self.stroke_path(path.verbs(), res_scale(matrix));
        if !built.points.iter().all(|p| p.is_finite()) {
            return out;
        }
        out.verbs = built.verbs();
        out.ink = self.ink(path).map(Box::new);
        let mut out = out.transformed(matrix);
        out.rect = rect_contour(&out.verbs).map(|contour| contour.rect);
        out
    }

    /// [`SkiaStroke::outline`] of `path` cut by `dash` first, as `SkDashPathEffect` filters a
    /// path before Skia strokes it; undashed past Skia's limit on dashes.
    pub fn outline_dashed(&self, path: &SkiaPath, dash: &SkiaDash, matrix: SkiaMatrix) -> SkiaPath {
        match dash.apply(path, res_scale(matrix)) {
            Some(dashed) => {
                let mut out = self.outline(&dashed, matrix);
                // the effect leaves a path, whatever shape it cut
                let reach = self.reach(&dashed);
                out.ink = reach.map(|reach| {
                    let reach = matrix.map_bounds(reach);
                    Box::new(SkiaInk::Path { reach })
                });
                out
            }
            None => self.outline(path, matrix),
        }
    }

    /// The bounds of `path` grown by `SkStrokeRec::getInflationRadius`.
    fn reach(&self, path: &SkiaPath) -> Option<[f32; 4]> {
        let mut grown = 1.0f32;
        if self.join == LineJoin::Miter {
            grown = grown.max(self.miter_limit);
        }
        if self.cap == LineCap::Square {
            grown = grown.max(std::f32::consts::SQRT_2);
        }
        let by = self.width / 2.0 * grown;
        let [left, top, right, bottom] = path.bounds()?;
        Some([left - by, top - by, right + by, bottom + by])
    }

    /// What Graphite's `drawPath` makes of a stroke of `path`.
    fn ink(&self, path: &SkiaPath) -> Option<SkiaInk> {
        let width = self.width;
        if let [SkiaVerb::Move(from), SkiaVerb::Line(to)] = *path.verbs() {
            return Some(SkiaInk::Line {
                ends: [from, to],
                width,
                cap: self.cap,
            });
        }
        let round = |rrect| SkiaInk::Round {
            rrect,
            width,
            join: if self.join == LineJoin::Miter && self.miter_limit < std::f32::consts::SQRT_2 {
                LineJoin::Bevel
            } else {
                self.join
            },
        };
        if let Some(contour) = rect_contour(path.verbs()).filter(|contour| contour.closed) {
            return Some(round(SkiaRRect::new(contour.rect, SkiaRadii::default())));
        }
        if path.round == Round::Turned {
            return Some(SkiaInk::Turned);
        }
        // Shape::kDefaultPixelTolerance
        let circular = |radius: SkiaPoint| (radius.x - radius.y).abs() <= 0.0039;
        match path.as_rrect() {
            Some(rrect) if rrect.radii().into_iter().all(circular) => Some(round(rrect)),
            _ => self.reach(path).map(|reach| SkiaInk::Path { reach }),
        }
    }

    fn stroke_path(&self, verbs: &[SkiaVerb], res_scale: f32) -> Builder {
        let radius = self.width / 2.0;
        if radius <= 0.0 {
            return Builder::default();
        }
        if let Some(contour) = rect_contour(verbs).filter(|contour| contour.closed) {
            return self.stroke_rect(contour.rect, contour.clockwise);
        }
        let mut stroker = Stroker::new(radius, self.miter_limit, self.cap, self.join, res_scale);
        let mut iter = Iter::new(verbs);
        let mut last = Segment::Move;
        while let Some(item) = iter.next() {
            match item {
                Item::Move(p) => stroker.move_to(p),
                Item::Line(_, p) => {
                    stroker.line_to(p, Some(&iter));
                    last = Segment::Line;
                }
                Item::Quad(_, a, b) => {
                    stroker.quad_to(a, b);
                    last = Segment::Curve;
                }
                Item::Conic(_, a, b, w) => {
                    stroker.conic_to(a, b, w);
                    last = Segment::Curve;
                }
                Item::Cubic(_, a, b, c) => {
                    stroker.cubic_to(a, b, c);
                    last = Segment::Curve;
                }
                Item::Close => {
                    if self.cap != LineCap::Butt {
                        if stroker.segment_count == 0 {
                            stroker.line_to(stroker.first_pt, None);
                            last = Segment::Line;
                            continue;
                        }
                        if stroker.is_current_contour_empty() {
                            last = Segment::Line;
                            continue;
                        }
                    }
                    stroker.finish_contour(true, last == Segment::Line);
                }
            }
        }
        stroker.finish_contour(false, last == Segment::Line);
        stroker.outer
    }

    /// `SkStroke::strokeRect`.
    fn stroke_rect(&self, rect: [f32; 4], clockwise: bool) -> Builder {
        let radius = self.width / 2.0;
        let mut dst = Builder::default();
        let [left, top, right, bottom] = rect;
        let (rw, rh) = (right - left, bottom - top);
        let outer = [left - radius, top - radius, right + radius, bottom + radius];
        let join = match self.join {
            LineJoin::Miter if self.miter_limit < std::f32::consts::SQRT_2 => LineJoin::Bevel,
            join => join,
        };
        match join {
            LineJoin::Miter => dst.add_rect(outer, clockwise, 0),
            LineJoin::Bevel => {
                let [ol, ot, or, ob] = outer;
                let mut pts = [
                    P::new(left, ot),
                    P::new(right, ot),
                    P::new(or, top),
                    P::new(or, bottom),
                    P::new(right, ob),
                    P::new(left, ob),
                    P::new(ol, bottom),
                    P::new(ol, top),
                ];
                if !clockwise {
                    pts.reverse();
                }
                dst.add_polygon(&pts);
            }
            LineJoin::Round => {
                let radii = SkiaRadii([P::new(radius, radius); 4]);
                dst.add_rrect(&SkiaRRect::new(outer, radii), clockwise);
            }
        }
        if self.width < rw.min(rh) {
            let inner = [left + radius, top + radius, right - radius, bottom - radius];
            dst.add_rect(inner, !clockwise, 0);
        }
        dst
    }
}

/// `SkMatrixPriv::ComputeResScaleForStroking`.
fn res_scale(matrix: SkiaMatrix) -> f32 {
    let length = |x: f32, y: f32| (x * x + y * y).sqrt();
    let sx = length(matrix.sx, matrix.ky);
    let sy = length(matrix.kx, matrix.sy);
    if sx.is_finite() && sy.is_finite() {
        let scale = sx.max(sy);
        if scale > 0.0 {
            return scale;
        }
    }
    1.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Segment {
    Move,
    Line,
    Curve,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    Move,
    Line,
    Quad,
    Conic,
    Cubic,
    Close,
}

impl Verb {
    const fn points(self) -> isize {
        match self {
            Self::Move | Self::Line => 1,
            Self::Quad | Self::Conic => 2,
            Self::Cubic => 3,
            Self::Close => 0,
        }
    }
}

/// `SkPathBuilder`, as much of it as the stroker writes with.
#[derive(Debug, Clone, Default)]
struct Builder {
    points: Vec<P>,
    verbs: Vec<Verb>,
    weights: Vec<f32>,
    last_move: usize,
}

impl Builder {
    fn move_to(&mut self, p: P) {
        if self.verbs.last() == Some(&Verb::Move) {
            if let Some(last) = self.points.last_mut() {
                *last = p;
            }
        } else {
            self.last_move = self.points.len();
            self.points.push(p);
            self.verbs.push(Verb::Move);
        }
    }

    fn ensure_move(&mut self) {
        match self.verbs.last() {
            None => self.move_to(P::default()),
            Some(Verb::Close) => self.move_to(self.points[self.last_move]),
            Some(_) => {}
        }
    }

    fn line_to(&mut self, p: P) {
        self.ensure_move();
        self.points.push(p);
        self.verbs.push(Verb::Line);
    }

    fn quad_to(&mut self, a: P, b: P) {
        self.ensure_move();
        self.points.extend([a, b]);
        self.verbs.push(Verb::Quad);
    }

    fn conic_to(&mut self, a: P, b: P, w: f32) {
        self.ensure_move();
        if w <= 0.0 {
            self.line_to(b);
            return;
        }
        self.points.extend([a, b]);
        if w == 1.0 {
            self.verbs.push(Verb::Quad);
        } else if w.is_finite() {
            self.verbs.push(Verb::Conic);
            self.weights.push(w);
        } else {
            self.verbs.extend([Verb::Line, Verb::Line]);
        }
    }

    fn cubic_to(&mut self, a: P, b: P, c: P) {
        self.ensure_move();
        self.points.extend([a, b, c]);
        self.verbs.push(Verb::Cubic);
    }

    fn close(&mut self) {
        if self.verbs.last().is_some_and(|verb| *verb != Verb::Close) {
            self.ensure_move();
            self.verbs.push(Verb::Close);
        }
    }

    fn set_last_point(&mut self, p: P) {
        match self.points.last_mut() {
            Some(last) => *last = p,
            None => self.move_to(p),
        }
    }

    fn last_point(&self) -> Option<P> {
        self.points.last().copied()
    }

    fn is_empty(&self) -> bool {
        self.verbs.is_empty()
    }

    /// `addPath` in append mode.
    fn add_path(&mut self, src: &Self) {
        if src.is_empty() {
            return;
        }
        if self.verbs.len() <= 1 {
            *self = src.clone();
            return;
        }
        if self.verbs.last() == Some(&Verb::Move) {
            self.verbs.pop();
            self.points.pop();
        }
        self.last_move = src.last_move + self.points.len();
        self.points.extend_from_slice(&src.points);
        self.verbs.extend_from_slice(&src.verbs);
        self.weights.extend_from_slice(&src.weights);
    }

    /// `privateReversePathTo`: the last contour of `src` backwards, from where this path is.
    fn reverse_path_to(&mut self, src: &Self) {
        if src.is_empty() {
            return;
        }
        let point = |index: isize| src.points[usize::try_from(index).unwrap_or_default()];
        let mut index = isize::try_from(src.points.len()).unwrap_or_default() - 1;
        let mut weights = src.weights.len();
        for verb in src.verbs.iter().rev() {
            index -= verb.points();
            match verb {
                Verb::Move => return,
                Verb::Line => self.line_to(point(index)),
                Verb::Quad => self.quad_to(point(index + 1), point(index)),
                Verb::Conic => {
                    weights -= 1;
                    self.conic_to(point(index + 1), point(index), src.weights[weights]);
                }
                Verb::Cubic => self.cubic_to(point(index + 2), point(index + 1), point(index)),
                Verb::Close => {}
            }
        }
    }

    fn add_polygon(&mut self, pts: &[P]) {
        let Some((first, rest)) = pts.split_first() else {
            return;
        };
        self.move_to(*first);
        for p in rest {
            self.line_to(*p);
        }
        self.close();
    }

    fn add_rect(&mut self, rect: [f32; 4], clockwise: bool, start: usize) {
        let corners = rect_corners(rect);
        let mut iter = Cycle::new(4, clockwise, start);
        self.move_to(corners[iter.current]);
        for _ in 0..3 {
            self.line_to(corners[iter.next()]);
        }
        self.close();
    }

    fn add_oval(&mut self, rect: [f32; 4], clockwise: bool, start: usize) {
        let [left, top, right, bottom] = rect;
        let cx = midpoint(left, right);
        let cy = midpoint(top, bottom);
        let ends = [
            P::new(cx, top),
            P::new(right, cy),
            P::new(cx, bottom),
            P::new(left, cy),
        ];
        let corners = rect_corners(rect);
        let mut oval = Cycle::new(4, clockwise, start);
        let mut corner = Cycle::new(4, clockwise, start + usize::from(!clockwise));
        self.move_to(ends[oval.current]);
        for _ in 0..4 {
            self.conic_to(corners[corner.next()], ends[oval.next()], ROOT2_OVER2);
        }
        self.close();
    }

    /// `addRRect` from its default start: index 6 clockwise, 7 counterclockwise.
    fn add_rrect(&mut self, rrect: &SkiaRRect, clockwise: bool) {
        let index: usize = if clockwise { 6 } else { 7 };
        let rect = rrect.rect();
        if rrect.is_rect() {
            self.add_rect(rect, clockwise, index.div_ceil(2));
            return;
        }
        if rrect.is_oval() {
            self.add_oval(rect, clockwise, index / 2);
            return;
        }
        let [left, top, right, bottom] = rect;
        let r = rrect.radii();
        let points = [
            P::new(left + r[0].x, top),
            P::new(right - r[1].x, top),
            P::new(right, top + r[1].y),
            P::new(right, bottom - r[2].y),
            P::new(right - r[2].x, bottom),
            P::new(left + r[3].x, bottom),
            P::new(left, bottom - r[3].y),
            P::new(left, top + r[0].y),
        ];
        let corners = rect_corners(rect);
        let conic_first = (index & 1 == 1) == clockwise;
        let mut along = Cycle::new(8, clockwise, index);
        let mut corner = Cycle::new(4, clockwise, index / 2 + usize::from(!clockwise));
        self.move_to(points[along.current]);
        if conic_first {
            for _ in 0..3 {
                self.conic_to(corners[corner.next()], points[along.next()], ROOT2_OVER2);
                self.line_to(points[along.next()]);
            }
            self.conic_to(corners[corner.next()], points[along.next()], ROOT2_OVER2);
        } else {
            for _ in 0..4 {
                self.line_to(points[along.next()]);
                self.conic_to(corners[corner.next()], points[along.next()], ROOT2_OVER2);
            }
        }
        self.close();
    }

    fn verbs(&self) -> Vec<SkiaVerb> {
        let mut points = self.points.iter().copied();
        let mut weights = self.weights.iter().copied();
        let mut next = || points.next().unwrap_or_default();
        self.verbs
            .iter()
            .map(|verb| match verb {
                Verb::Move => SkiaVerb::Move(next()),
                Verb::Line => SkiaVerb::Line(next()),
                Verb::Quad => SkiaVerb::Quad(next(), next()),
                Verb::Conic => SkiaVerb::Conic(next(), next(), weights.next().unwrap_or(1.0)),
                Verb::Cubic => SkiaVerb::Cubic(next(), next(), next()),
                Verb::Close => SkiaVerb::Close,
            })
            .collect()
    }
}

/// `SkPath_PointIterator`.
struct Cycle {
    current: usize,
    len: usize,
    advance: usize,
}

impl Cycle {
    const fn new(len: usize, clockwise: bool, start: usize) -> Self {
        Self {
            current: start % len,
            len,
            advance: if clockwise { 1 } else { len - 1 },
        }
    }

    const fn next(&mut self) -> usize {
        self.current = (self.current + self.advance) % self.len;
        self.current
    }
}

const fn rect_corners(rect: [f32; 4]) -> [P; 4] {
    let [left, top, right, bottom] = rect;
    [
        P::new(left, top),
        P::new(right, top),
        P::new(right, bottom),
        P::new(left, bottom),
    ]
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Skia narrows the midpoint to a float"
)]
fn midpoint(a: f32, b: f32) -> f32 {
    (0.5 * (f64::from(a) + f64::from(b))) as f32
}

/// What `SkPath::Iter` without forced closing hands out: closes that leave the last point
/// draw a line back to the contour's start first.
#[derive(Debug, Clone, Copy)]
enum Item {
    Move(P),
    Line(P, P),
    Quad(P, P, P),
    Conic(P, P, P, f32),
    Cubic(P, P, P, P),
    Close,
}

#[derive(Debug, Clone)]
struct Iter<'a> {
    verbs: &'a [SkiaVerb],
    index: usize,
    move_to: P,
    last: P,
}

impl<'a> Iter<'a> {
    const fn new(verbs: &'a [SkiaVerb]) -> Self {
        Self {
            verbs,
            index: 0,
            move_to: P::new(0.0, 0.0),
            last: P::new(0.0, 0.0),
        }
    }

    fn auto_close(&mut self) -> Option<Item> {
        if self.last != self.move_to {
            let nan = |p: P| p.x.is_nan() || p.y.is_nan();
            if nan(self.last) || nan(self.move_to) {
                return None;
            }
            let line = Item::Line(self.last, self.move_to);
            self.last = self.move_to;
            return Some(line);
        }
        None
    }

    fn next(&mut self) -> Option<Item> {
        let verb = *self.verbs.get(self.index)?;
        self.index += 1;
        let start = self.last;
        Some(match verb {
            SkiaVerb::Move(p) => {
                if self.index == self.verbs.len() {
                    return None;
                }
                self.move_to = p;
                self.last = p;
                Item::Move(p)
            }
            SkiaVerb::Line(p) => {
                self.last = p;
                Item::Line(start, p)
            }
            SkiaVerb::Quad(a, b) => {
                self.last = b;
                Item::Quad(start, a, b)
            }
            SkiaVerb::Conic(a, b, w) => {
                self.last = b;
                Item::Conic(start, a, b, w)
            }
            SkiaVerb::Cubic(a, b, c) => {
                self.last = c;
                Item::Cubic(start, a, b, c)
            }
            SkiaVerb::Close => {
                if let Some(line) = self.auto_close() {
                    self.index -= 1;
                    return Some(line);
                }
                self.last = self.move_to;
                Item::Close
            }
        })
    }

    /// `has_valid_tangent`: whether a segment with direction follows in this contour.
    fn has_valid_tangent(&self) -> bool {
        let mut copy = self.clone();
        while let Some(item) = copy.next() {
            match item {
                Item::Move(_) | Item::Close => return false,
                Item::Line(a, b) if a == b => {}
                Item::Quad(a, b, c) | Item::Conic(a, b, c, _) if a == b && a == c => {}
                Item::Cubic(a, b, c, d) if a == b && a == c && a == d => {}
                _ => return true,
            }
        }
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Outer,
    Inner,
}

impl Side {
    const fn flip(self) -> f32 {
        match self {
            Self::Outer => 1.0,
            Self::Inner => -1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    Split,
    Degenerate,
    Quad,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reduction {
    Point,
    Line,
    Quad,
    Degenerate(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ray {
    Control,
    Result,
}

/// `SkQuadConstruct`.
#[derive(Debug, Clone, Copy, Default)]
struct QuadConstruct {
    quad: [P; 3],
    tangent_start: P,
    tangent_end: P,
    start_t: f32,
    mid_t: f32,
    end_t: f32,
    start_set: bool,
    end_set: bool,
    opposite_tangents: bool,
}

impl QuadConstruct {
    fn new(start: f32, end: f32) -> (Self, bool) {
        let mut quad = Self::default();
        let valid = quad.init(start, end);
        (quad, valid)
    }

    fn init(&mut self, start: f32, end: f32) -> bool {
        self.start_t = start;
        self.mid_t = (start + end) * 0.5;
        self.end_t = end;
        self.start_set = false;
        self.end_set = false;
        self.start_t < self.mid_t && self.mid_t < self.end_t
    }

    fn with_start(parent: &Self) -> (Self, bool) {
        let (mut half, valid) = Self::new(parent.start_t, parent.mid_t);
        if valid {
            half.quad[0] = parent.quad[0];
            half.tangent_start = parent.tangent_start;
            half.start_set = true;
        }
        (half, valid)
    }

    fn with_end(parent: &Self) -> (Self, bool) {
        let (mut half, valid) = Self::new(parent.mid_t, parent.end_t);
        if valid {
            half.quad[2] = parent.quad[2];
            half.tangent_end = parent.tangent_end;
            half.end_set = true;
        }
        (half, valid)
    }
}

fn degenerate(v: P) -> bool {
    !(v.is_finite() && (v.x != 0.0 || v.y != 0.0))
}

const fn rotate_ccw(v: P) -> P {
    P::new(v.y, -v.x)
}

const fn rotate_cw(v: P) -> P {
    P::new(-v.y, v.x)
}

/// The unit normal of a direction, turned counterclockwise, and that normal at `radius`.
fn normals(direction: P, radius: f32) -> Option<(P, P)> {
    let unit = rotate_ccw(direction.with_length(1.0)?);
    Some((unit * radius, unit))
}

fn distance_squared(a: P, b: P) -> f32 {
    (a - b).length_squared()
}

fn pt_to_line(pt: P, start: P, end: P) -> f32 {
    let dxy = end - start;
    let t = dxy.dot(pt - start) / dxy.dot(dxy);
    if (0.0..=1.0).contains(&t) {
        distance_squared(start * (1.0 - t) + end * t, pt)
    } else {
        distance_squared(pt, start)
    }
}

fn pt_to_tangent_line(pt: P, start: P, tangent: P) -> f32 {
    let t = tangent.dot(pt - start) / tangent.dot(tangent);
    if (0.0..=1.0).contains(&t) {
        distance_squared(start + tangent * t, pt)
    } else {
        distance_squared(pt, start)
    }
}

fn outermost<const N: usize>(pts: &[P; N]) -> (usize, usize, f32) {
    let (mut outer1, mut outer2, mut max) = (0, 1, -1.0);
    for index in 0..N - 1 {
        for inner in index + 1..N {
            let diff = pts[inner] - pts[index];
            let test = diff.x.abs().max(diff.y.abs());
            if max < test {
                (outer1, outer2, max) = (index, inner, test);
            }
        }
    }
    (outer1, outer2, max)
}

fn cubic_in_line(cubic: &[P; 4]) -> bool {
    let (outer1, outer2, max) = outermost(cubic);
    let mid1 = (1 + (2 >> outer2)) >> outer1;
    let mid2 = outer1 ^ outer2 ^ mid1;
    let slop = max * max * 0.00001;
    pt_to_line(cubic[mid1], cubic[outer1], cubic[outer2]) <= slop
        && pt_to_line(cubic[mid2], cubic[outer1], cubic[outer2]) <= slop
}

fn quad_in_line(quad: &[P; 3]) -> bool {
    let (outer1, outer2, max) = outermost(quad);
    let mid = outer1 ^ outer2 ^ 3;
    pt_to_line(quad[mid], quad[outer1], quad[outer2]) <= max * max * 0.000_005
}

fn check_quad_linear(quad: [P; 3]) -> (Reduction, P) {
    let ab = degenerate(quad[1] - quad[0]);
    let bc = degenerate(quad[2] - quad[1]);
    if ab && bc {
        return (Reduction::Point, P::default());
    }
    if ab || bc {
        return (Reduction::Line, P::default());
    }
    if !quad_in_line(&quad) {
        return (Reduction::Quad, P::default());
    }
    let t = quad_max_curvature(quad);
    if t == 0.0 || t == 1.0 {
        return (Reduction::Line, P::default());
    }
    (Reduction::Degenerate(1), quad_point(quad, t))
}

fn check_conic_linear(conic: [P; 3], w: f32) -> (Reduction, P) {
    let ab = degenerate(conic[1] - conic[0]);
    let bc = degenerate(conic[2] - conic[1]);
    if ab && bc {
        return (Reduction::Point, P::default());
    }
    if ab || bc {
        return (Reduction::Line, P::default());
    }
    if !quad_in_line(&conic) {
        return (Reduction::Quad, P::default());
    }
    let t = quad_max_curvature(conic);
    if t == 0.0 || t.is_nan() {
        return (Reduction::Line, P::default());
    }
    (Reduction::Degenerate(1), conic_point(conic, w, t))
}

fn check_cubic_linear(cubic: [P; 4]) -> (Reduction, Vec<P>, P) {
    let ab = degenerate(cubic[1] - cubic[0]);
    let bc = degenerate(cubic[2] - cubic[1]);
    let cd = degenerate(cubic[3] - cubic[2]);
    if ab && bc && cd {
        return (Reduction::Point, Vec::new(), P::default());
    }
    if usize::from(ab) + usize::from(bc) + usize::from(cd) == 2 {
        return (Reduction::Line, Vec::new(), P::default());
    }
    if !cubic_in_line(&cubic) {
        let tangent = if ab { cubic[2] } else { cubic[1] };
        return (Reduction::Quad, Vec::new(), tangent);
    }
    let reduction: Vec<P> = cubic_max_curvature(cubic)
        .into_iter()
        .filter(|&t| 0.0 < t && t < 1.0)
        .map(|t| cubic_point(cubic, t))
        .filter(|&p| p != cubic[0] && p != cubic[3])
        .collect();
    if reduction.is_empty() {
        return (Reduction::Line, reduction, P::default());
    }
    (
        Reduction::Degenerate(reduction.len()),
        reduction,
        P::default(),
    )
}

fn sharp_angle(quad: &[P; 3]) -> bool {
    let mut smaller = quad[1] - quad[0];
    let mut larger = quad[1] - quad[2];
    let smaller_len = smaller.length_squared();
    let mut larger_len = larger.length_squared();
    if smaller_len > larger_len {
        std::mem::swap(&mut smaller, &mut larger);
        larger_len = smaller_len;
    }
    smaller
        .with_length(larger_len)
        .is_some_and(|smaller| smaller.dot(larger) > 0.0)
}

fn intersect_quad_ray(line: [P; 2], quad: &[P; 3]) -> Vec<f32> {
    let vec = line[1] - line[0];
    let r = quad.map(|p| vec.cross(p - line[0]));
    let mut a = r[2];
    let mut b = r[1];
    let c = r[0];
    a += c - 2.0 * b;
    b -= c;
    unit_quad_roots(a, 2.0 * b, c)
}

/// `SkPathStroker`.
struct Stroker {
    radius: f32,
    inv_miter_limit: f32,
    res_scale: f32,
    inv_res_scale: f32,
    inv_res_scale_squared: f32,
    first_normal: P,
    prev_normal: P,
    first_unit_normal: P,
    prev_unit_normal: P,
    first_pt: P,
    prev_pt: P,
    first_outer_pt: P,
    first_outer_pt_index: usize,
    segment_count: i32,
    prev_is_line: bool,
    cap: LineCap,
    join: LineJoin,
    inner: Builder,
    outer: Builder,
    cusper: Builder,
    side: Side,
    recursion_depth: u32,
    found_tangents: bool,
    join_completed: bool,
}

impl Stroker {
    fn new(radius: f32, miter_limit: f32, cap: LineCap, join: LineJoin, res_scale: f32) -> Self {
        let mut inv_miter_limit = 0.0;
        let join = match join {
            LineJoin::Miter if miter_limit <= 1.0 => LineJoin::Bevel,
            LineJoin::Miter => {
                inv_miter_limit = 1.0 / miter_limit;
                LineJoin::Miter
            }
            join => join,
        };
        let inv_res_scale = 1.0 / (res_scale * 4.0);
        Self {
            radius,
            inv_miter_limit,
            res_scale,
            inv_res_scale,
            inv_res_scale_squared: inv_res_scale * inv_res_scale,
            first_normal: P::default(),
            prev_normal: P::default(),
            first_unit_normal: P::default(),
            prev_unit_normal: P::default(),
            first_pt: P::default(),
            prev_pt: P::default(),
            first_outer_pt: P::default(),
            first_outer_pt_index: 0,
            segment_count: -1,
            prev_is_line: false,
            cap,
            join,
            inner: Builder::default(),
            outer: Builder::default(),
            cusper: Builder::default(),
            side: Side::Outer,
            recursion_depth: 0,
            found_tangents: false,
            join_completed: false,
        }
    }

    fn is_current_contour_empty(&self) -> bool {
        let zero_since = |points: &[P], start: usize| {
            let points = points.get(start..).unwrap_or_default();
            points.len() < 2 || points[1..].iter().all(|p| *p == points[0])
        };
        zero_since(&self.inner.points, 0)
            && zero_since(&self.outer.points, self.first_outer_pt_index)
    }

    fn join(&mut self, before: P, pivot: P, after: P, curr_is_line: bool) {
        let (radius, inv_miter) = (self.radius, self.inv_miter_limit);
        let prev_is_line = self.prev_is_line;
        let (outer, inner) = (&mut self.outer, &mut self.inner);
        match self.join {
            LineJoin::Bevel => bevel_join(outer, inner, before, pivot, after, radius),
            LineJoin::Round => round_join(outer, inner, before, pivot, after, radius),
            LineJoin::Miter => miter_join(
                (outer, inner),
                (before, pivot, after),
                radius,
                inv_miter,
                (prev_is_line, curr_is_line),
            ),
        }
    }

    fn cap(&mut self, pivot: P, normal: P, stop: P, extend: bool) {
        let outer = &mut self.outer;
        let parallel = rotate_cw(normal);
        match self.cap {
            LineCap::Butt => outer.line_to(stop),
            LineCap::Round => {
                let center = pivot + parallel;
                outer.conic_to(center + normal, center, ROOT2_OVER2);
                outer.conic_to(center - normal, stop, ROOT2_OVER2);
            }
            LineCap::Square => {
                if extend {
                    outer.set_last_point(pivot + normal + parallel);
                    outer.line_to(pivot - normal + parallel);
                } else {
                    outer.line_to(pivot + normal + parallel);
                    outer.line_to(pivot - normal + parallel);
                    outer.line_to(stop);
                }
            }
        }
    }

    fn pre_join_to(&mut self, curr: P, curr_is_line: bool) -> Option<(P, P)> {
        let direction = P::new(
            (curr.x - self.prev_pt.x) * self.res_scale,
            (curr.y - self.prev_pt.y) * self.res_scale,
        );
        let (normal, unit) = match normals(direction, self.radius) {
            Some(found) => found,
            None if self.cap == LineCap::Butt => return None,
            None => (P::new(self.radius, 0.0), P::new(1.0, 0.0)),
        };
        if self.segment_count == 0 {
            self.first_normal = normal;
            self.first_unit_normal = unit;
            self.first_outer_pt = self.prev_pt + normal;
            self.outer.move_to(self.first_outer_pt);
            self.inner.move_to(self.prev_pt - normal);
        } else {
            self.join(self.prev_unit_normal, self.prev_pt, unit, curr_is_line);
        }
        self.prev_is_line = curr_is_line;
        Some((normal, unit))
    }

    fn post_join_to(&mut self, curr: P, normal: P, unit: P) {
        self.join_completed = true;
        self.prev_pt = curr;
        self.prev_unit_normal = unit;
        self.prev_normal = normal;
        self.segment_count += 1;
    }

    fn finish_contour(&mut self, close: bool, curr_is_line: bool) {
        if self.segment_count > 0 {
            if close {
                self.join(
                    self.prev_unit_normal,
                    self.prev_pt,
                    self.first_unit_normal,
                    curr_is_line,
                );
                self.outer.close();
                if let Some(pt) = self.inner.last_point() {
                    self.outer.move_to(pt);
                    let inner = std::mem::take(&mut self.inner);
                    self.outer.reverse_path_to(&inner);
                    self.outer.close();
                }
            } else if let Some(pt) = self.inner.last_point() {
                self.cap(self.prev_pt, self.prev_normal, pt, curr_is_line);
                let inner = std::mem::take(&mut self.inner);
                self.outer.reverse_path_to(&inner);
                self.cap(
                    self.first_pt,
                    -self.first_normal,
                    self.first_outer_pt,
                    self.prev_is_line,
                );
                self.outer.close();
            }
            if !self.cusper.is_empty() {
                let cusper = std::mem::take(&mut self.cusper);
                self.outer.add_path(&cusper);
            }
        }
        self.inner = Builder::default();
        self.segment_count = -1;
        self.first_outer_pt_index = self.outer.points.len();
    }

    fn move_to(&mut self, p: P) {
        if self.segment_count > 0 {
            self.finish_contour(false, false);
        }
        self.segment_count = 0;
        self.first_pt = p;
        self.prev_pt = p;
        self.join_completed = false;
    }

    fn line_to(&mut self, curr: P, iter: Option<&Iter<'_>>) {
        let teeny = nearly_equal(self.prev_pt, curr, NEARLY_ZERO * self.inv_res_scale);
        if self.cap == LineCap::Butt && teeny {
            return;
        }
        if teeny && (self.join_completed || iter.is_some_and(Iter::has_valid_tangent)) {
            return;
        }
        let Some((normal, unit)) = self.pre_join_to(curr, true) else {
            return;
        };
        self.outer.line_to(curr + normal);
        self.inner.line_to(curr - normal);
        self.post_join_to(curr, normal, unit);
    }

    /// Lines through the points where a flat curve turns back, joined round.
    fn degenerate_lines(&mut self, reduction: &[P], end: P) {
        let saved = self.join;
        for p in reduction {
            self.line_to(*p, None);
            self.join = LineJoin::Round;
        }
        self.line_to(end, None);
        self.join = saved;
    }

    fn quad_to(&mut self, a: P, b: P) {
        let quad = [self.prev_pt, a, b];
        let (reduction, point) = check_quad_linear(quad);
        match reduction {
            Reduction::Point | Reduction::Line => return self.line_to(b, None),
            Reduction::Degenerate(_) => return self.degenerate_lines(&[point], b),
            Reduction::Quad => {}
        }
        let Some((normal_ab, unit_ab)) = self.pre_join_to(a, false) else {
            return self.line_to(b, None);
        };
        for side in [Side::Outer, Side::Inner] {
            let mut quad_pts = self.init(side, 0.0, 1.0);
            self.quad_stroke(quad, &mut quad_pts);
        }
        let (normal_bc, unit_bc) = self
            .end_normal(quad[1], quad[2])
            .unwrap_or((normal_ab, unit_ab));
        self.post_join_to(b, normal_bc, unit_bc);
    }

    fn conic_to(&mut self, a: P, b: P, w: f32) {
        let conic = [self.prev_pt, a, b];
        let (reduction, point) = check_conic_linear(conic, w);
        match reduction {
            Reduction::Point | Reduction::Line => return self.line_to(b, None),
            Reduction::Degenerate(_) => return self.degenerate_lines(&[point], b),
            Reduction::Quad => {}
        }
        let Some((normal_ab, unit_ab)) = self.pre_join_to(a, false) else {
            return self.line_to(b, None);
        };
        for side in [Side::Outer, Side::Inner] {
            let mut quad_pts = self.init(side, 0.0, 1.0);
            self.conic_stroke(conic, w, &mut quad_pts);
        }
        let (normal_bc, unit_bc) = self
            .end_normal(conic[1], conic[2])
            .unwrap_or((normal_ab, unit_ab));
        self.post_join_to(b, normal_bc, unit_bc);
    }

    fn cubic_to(&mut self, a: P, b: P, c: P) {
        let cubic = [self.prev_pt, a, b, c];
        let (reduction, points, tangent) = check_cubic_linear(cubic);
        match reduction {
            Reduction::Point | Reduction::Line => return self.line_to(c, None),
            Reduction::Degenerate(_) => return self.degenerate_lines(&points, c),
            Reduction::Quad => {}
        }
        let Some((normal_ab, unit_ab)) = self.pre_join_to(tangent, false) else {
            return self.line_to(c, None);
        };
        let inflections = cubic_inflections(cubic);
        let mut last_t = 0.0;
        for index in 0..=inflections.len() {
            let next_t = inflections.get(index).copied().unwrap_or(1.0);
            for side in [Side::Outer, Side::Inner] {
                let mut quad_pts = self.init(side, last_t, next_t);
                self.cubic_stroke(cubic, &mut quad_pts);
            }
            last_t = next_t;
        }
        if let Some(cusp) = cubic_cusp(cubic).filter(|t| *t > 0.0) {
            let at = cubic_point(cubic, cusp);
            let r = self.radius;
            self.cusper
                .add_oval([at.x - r, at.y - r, at.x + r, at.y + r], true, 1);
        }
        let (normal_cd, unit_cd) = self.cubic_end_normal(cubic).unwrap_or((normal_ab, unit_ab));
        self.post_join_to(c, normal_cd, unit_cd);
    }

    fn end_normal(&self, before: P, after: P) -> Option<(P, P)> {
        let direction = P::new(
            (after.x - before.x) * self.res_scale,
            (after.y - before.y) * self.res_scale,
        );
        normals(direction, self.radius)
    }

    fn cubic_end_normal(&self, cubic: [P; 4]) -> Option<(P, P)> {
        let mut ab = cubic[1] - cubic[0];
        let mut cd = cubic[3] - cubic[2];
        let mut degenerate_ab = degenerate(ab);
        let mut degenerate_cd = degenerate(cd);
        if degenerate_ab && degenerate_cd {
            return None;
        }
        if degenerate_ab {
            ab = cubic[2] - cubic[0];
            degenerate_ab = degenerate(ab);
        }
        if degenerate_cd {
            cd = cubic[3] - cubic[1];
            degenerate_cd = degenerate(cd);
        }
        if degenerate_ab || degenerate_cd {
            return None;
        }
        normals(cd, self.radius)
    }

    fn init(&mut self, side: Side, start: f32, end: f32) -> QuadConstruct {
        self.side = side;
        self.found_tangents = false;
        QuadConstruct::new(start, end).0
    }

    fn sink(&mut self) -> &mut Builder {
        match self.side {
            Side::Outer => &mut self.outer,
            Side::Inner => &mut self.inner,
        }
    }

    fn set_ray_pts(&self, t_pt: P, dxy: P) -> (P, P) {
        let dxy = dxy
            .with_length(self.radius)
            .unwrap_or_else(|| P::new(self.radius, 0.0));
        let flip = self.side.flip();
        (P::new(t_pt.x + flip * dxy.y, t_pt.y - flip * dxy.x), dxy)
    }

    /// The curve point at `t` and the point a radius off it, with the scaled tangent.
    fn conic_perp_ray(&self, conic: [P; 3], w: f32, t: f32) -> (P, P, P) {
        let t_pt = conic_point(conic, w, t);
        let mut dxy = conic_tangent(conic, w, t);
        if dxy.is_zero() {
            dxy = conic[2] - conic[0];
        }
        let (on, tangent) = self.set_ray_pts(t_pt, dxy);
        (t_pt, on, tangent)
    }

    fn quad_perp_ray(&self, quad: [P; 3], t: f32) -> (P, P, P) {
        let t_pt = quad_point(quad, t);
        let mut dxy = quad_tangent(quad, t);
        if dxy.is_zero() {
            dxy = quad[2] - quad[0];
        }
        let (on, tangent) = self.set_ray_pts(t_pt, dxy);
        (t_pt, on, tangent)
    }

    fn cubic_perp_ray(&self, cubic: [P; 4], t: f32) -> (P, P, P) {
        let t_pt = cubic_point(cubic, t);
        let mut dxy = cubic_tangent(cubic, t);
        if dxy.is_zero() {
            let mut pts = cubic;
            if t.abs() <= NEARLY_ZERO {
                dxy = cubic[2] - cubic[0];
            } else if (1.0 - t).abs() <= NEARLY_ZERO {
                dxy = cubic[3] - cubic[1];
            } else {
                let chopped = chop_cubic(cubic, t);
                dxy = chopped[3] - chopped[2];
                if dxy.is_zero() {
                    dxy = chopped[3] - chopped[1];
                    pts = [chopped[0], chopped[1], chopped[2], chopped[3]];
                }
            }
            if dxy.is_zero() {
                dxy = pts[3] - pts[0];
            }
        }
        let (on, tangent) = self.set_ray_pts(t_pt, dxy);
        (t_pt, on, tangent)
    }

    fn cubic_quad_ends(&self, cubic: [P; 4], quad_pts: &mut QuadConstruct) {
        if !quad_pts.start_set {
            let (_, on, tangent) = self.cubic_perp_ray(cubic, quad_pts.start_t);
            quad_pts.quad[0] = on;
            quad_pts.tangent_start = tangent;
            quad_pts.start_set = true;
        }
        if !quad_pts.end_set {
            let (_, on, tangent) = self.cubic_perp_ray(cubic, quad_pts.end_t);
            quad_pts.quad[2] = on;
            quad_pts.tangent_end = tangent;
            quad_pts.end_set = true;
        }
    }

    fn intersect_ray(&self, quad_pts: &mut QuadConstruct, ray: Ray) -> Fit {
        let start = quad_pts.quad[0];
        let end = quad_pts.quad[2];
        let a_len = quad_pts.tangent_start;
        let b_len = quad_pts.tangent_end;
        let denom = a_len.cross(b_len);
        if denom == 0.0 || !denom.is_finite() {
            quad_pts.opposite_tangents = a_len.dot(b_len) < 0.0;
            return Fit::Degenerate;
        }
        quad_pts.opposite_tangents = false;
        let ab0 = start - end;
        let mut numer_a = b_len.cross(ab0);
        let numer_b = a_len.cross(ab0);
        if (numer_a >= 0.0) == (numer_b >= 0.0) {
            let dist1 = pt_to_tangent_line(start, end, quad_pts.tangent_end);
            let dist2 = pt_to_tangent_line(end, start, quad_pts.tangent_start);
            if dist1.max(dist2) <= self.inv_res_scale_squared {
                return Fit::Degenerate;
            }
            return Fit::Split;
        }
        numer_a /= denom;
        if numer_a > numer_a - 1.0 {
            if ray == Ray::Control {
                quad_pts.quad[1] = start + quad_pts.tangent_start * numer_a;
            }
            return Fit::Quad;
        }
        quad_pts.opposite_tangents = a_len.dot(b_len) < 0.0;
        Fit::Degenerate
    }

    fn pt_in_quad_bounds(&self, quad: &[P; 3], pt: P) -> bool {
        let tol = self.inv_res_scale;
        let min = |a: f32, b: f32, c: f32| a.min(b).min(c);
        let max = |a: f32, b: f32, c: f32| a.max(b).max(c);
        !(pt.x + tol < min(quad[0].x, quad[1].x, quad[2].x)
            || pt.x - tol > max(quad[0].x, quad[1].x, quad[2].x)
            || pt.y + tol < min(quad[0].y, quad[1].y, quad[2].y)
            || pt.y - tol > max(quad[0].y, quad[1].y, quad[2].y))
    }

    fn stroke_close_enough(&self, stroke: &[P; 3], ray: [P; 2], quad_pts: &QuadConstruct) -> Fit {
        let within = |a: P, b: P, limit: f32| distance_squared(a, b) <= limit * limit;
        let mid = quad_point(*stroke, 0.5);
        if within(ray[0], mid, self.inv_res_scale) {
            return if sharp_angle(&quad_pts.quad) {
                Fit::Split
            } else {
                Fit::Quad
            };
        }
        if !self.pt_in_quad_bounds(stroke, ray[0]) {
            return Fit::Split;
        }
        let roots = intersect_quad_ray(ray, stroke);
        if roots.len() != 1 {
            return Fit::Split;
        }
        let quad_pt = quad_point(*stroke, roots[0]);
        let error = self.inv_res_scale * (1.0 - (roots[0] - 0.5).abs() * 2.0);
        if within(ray[0], quad_pt, error) {
            return if sharp_angle(&quad_pts.quad) {
                Fit::Split
            } else {
                Fit::Quad
            };
        }
        Fit::Split
    }

    fn compare_quad_cubic(&self, cubic: [P; 4], quad_pts: &mut QuadConstruct) -> Fit {
        self.cubic_quad_ends(cubic, quad_pts);
        let fit = self.intersect_ray(quad_pts, Ray::Control);
        if fit != Fit::Quad {
            return fit;
        }
        let (on_curve, off, _) = self.cubic_perp_ray(cubic, quad_pts.mid_t);
        self.stroke_close_enough(&quad_pts.quad, [off, on_curve], quad_pts)
    }

    fn compare_quad_conic(&self, conic: [P; 3], w: f32, quad_pts: &mut QuadConstruct) -> Fit {
        if !quad_pts.start_set {
            let (_, on, tangent) = self.conic_perp_ray(conic, w, quad_pts.start_t);
            quad_pts.quad[0] = on;
            quad_pts.tangent_start = tangent;
            quad_pts.start_set = true;
        }
        if !quad_pts.end_set {
            let (_, on, tangent) = self.conic_perp_ray(conic, w, quad_pts.end_t);
            quad_pts.quad[2] = on;
            quad_pts.tangent_end = tangent;
            quad_pts.end_set = true;
        }
        let fit = self.intersect_ray(quad_pts, Ray::Control);
        if fit != Fit::Quad {
            return fit;
        }
        let (on_curve, off, _) = self.conic_perp_ray(conic, w, quad_pts.mid_t);
        self.stroke_close_enough(&quad_pts.quad, [off, on_curve], quad_pts)
    }

    fn compare_quad_quad(&self, quad: [P; 3], quad_pts: &mut QuadConstruct) -> Fit {
        if !quad_pts.start_set {
            let (_, on, tangent) = self.quad_perp_ray(quad, quad_pts.start_t);
            quad_pts.quad[0] = on;
            quad_pts.tangent_start = tangent;
            quad_pts.start_set = true;
        }
        if !quad_pts.end_set {
            let (_, on, tangent) = self.quad_perp_ray(quad, quad_pts.end_t);
            quad_pts.quad[2] = on;
            quad_pts.tangent_end = tangent;
            quad_pts.end_set = true;
        }
        let fit = self.intersect_ray(quad_pts, Ray::Control);
        if fit != Fit::Quad {
            return fit;
        }
        let (on_curve, off, _) = self.quad_perp_ray(quad, quad_pts.mid_t);
        self.stroke_close_enough(&quad_pts.quad, [off, on_curve], quad_pts)
    }

    fn add_degenerate_line(&mut self, quad_pts: &QuadConstruct) {
        let end = quad_pts.quad[2];
        self.sink().line_to(end);
    }

    fn add_quad(&mut self, quad_pts: &QuadConstruct) {
        let [_, control, end] = quad_pts.quad;
        self.sink().quad_to(control, end);
    }

    fn cubic_mid_on_line(&self, cubic: [P; 4], quad_pts: &QuadConstruct) -> bool {
        let (_, mid, _) = self.cubic_perp_ray(cubic, quad_pts.mid_t);
        pt_to_line(mid, quad_pts.quad[0], quad_pts.quad[2]) < self.inv_res_scale_squared
    }

    fn cubic_stroke(&mut self, cubic: [P; 4], quad_pts: &mut QuadConstruct) -> bool {
        if !self.found_tangents {
            self.cubic_quad_ends(cubic, quad_pts);
            let fit = self.intersect_ray(quad_pts, Ray::Result);
            if fit == Fit::Quad {
                self.found_tangents = true;
            } else {
                let close = distance_squared(quad_pts.quad[0], quad_pts.quad[2])
                    <= self.inv_res_scale * self.inv_res_scale;
                if (fit == Fit::Degenerate || close) && self.cubic_mid_on_line(cubic, quad_pts) {
                    self.add_degenerate_line(quad_pts);
                    return true;
                }
            }
        }
        if self.found_tangents {
            let fit = self.compare_quad_cubic(cubic, quad_pts);
            if fit == Fit::Quad {
                self.add_quad(quad_pts);
                return true;
            }
            if fit == Fit::Degenerate && !quad_pts.opposite_tangents {
                self.add_degenerate_line(quad_pts);
                return true;
            }
        }
        if !quad_pts.quad[2].is_finite() {
            return false;
        }
        self.recursion_depth += 1;
        let limit = if self.found_tangents {
            CUBIC_LIMIT
        } else {
            TANGENT_LIMIT
        };
        if self.recursion_depth > limit {
            self.add_degenerate_line(quad_pts);
            return true;
        }
        let (mut half, valid) = QuadConstruct::with_start(quad_pts);
        if !valid {
            self.add_degenerate_line(quad_pts);
            self.recursion_depth -= 1;
            return true;
        }
        if !self.cubic_stroke(cubic, &mut half) {
            return false;
        }
        let (mut half, valid) = QuadConstruct::with_end(quad_pts);
        if !valid {
            self.add_degenerate_line(quad_pts);
            self.recursion_depth -= 1;
            return true;
        }
        if !self.cubic_stroke(cubic, &mut half) {
            return false;
        }
        self.recursion_depth -= 1;
        true
    }

    fn conic_stroke(&mut self, conic: [P; 3], w: f32, quad_pts: &mut QuadConstruct) -> bool {
        match self.compare_quad_conic(conic, w, quad_pts) {
            Fit::Quad => {
                self.add_quad(quad_pts);
                return true;
            }
            Fit::Degenerate => {
                self.add_degenerate_line(quad_pts);
                return true;
            }
            Fit::Split => {}
        }
        self.recursion_depth += 1;
        if self.recursion_depth > CONIC_LIMIT {
            self.add_degenerate_line(quad_pts);
            return true;
        }
        let (mut half, _) = QuadConstruct::with_start(quad_pts);
        if !self.conic_stroke(conic, w, &mut half) {
            return false;
        }
        let (mut half, _) = QuadConstruct::with_end(quad_pts);
        if !self.conic_stroke(conic, w, &mut half) {
            return false;
        }
        self.recursion_depth -= 1;
        true
    }

    fn quad_stroke(&mut self, quad: [P; 3], quad_pts: &mut QuadConstruct) -> bool {
        match self.compare_quad_quad(quad, quad_pts) {
            Fit::Quad => {
                self.add_quad(quad_pts);
                return true;
            }
            Fit::Degenerate => {
                self.add_degenerate_line(quad_pts);
                return true;
            }
            Fit::Split => {}
        }
        self.recursion_depth += 1;
        if self.recursion_depth > QUAD_LIMIT {
            self.add_degenerate_line(quad_pts);
            return true;
        }
        let (mut half, _) = QuadConstruct::with_start(quad_pts);
        if !self.quad_stroke(quad, &mut half) {
            return false;
        }
        let (mut half, _) = QuadConstruct::with_end(quad_pts);
        if !self.quad_stroke(quad, &mut half) {
            return false;
        }
        self.recursion_depth -= 1;
        true
    }
}

fn clockwise(before: P, after: P) -> bool {
    before.x * after.y > before.y * after.x
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Angle {
    Nearly180,
    Sharp,
    Shallow,
    NearlyLine,
}

fn angle_type(dot: f32) -> Angle {
    if dot >= 0.0 {
        if (1.0 - dot).abs() <= NEARLY_ZERO {
            Angle::NearlyLine
        } else {
            Angle::Shallow
        }
    } else if (1.0 + dot).abs() <= NEARLY_ZERO {
        Angle::Nearly180
    } else {
        Angle::Sharp
    }
}

fn inner_join(inner: &mut Builder, pivot: P, after: P) {
    inner.line_to(pivot);
    inner.line_to(P::new(pivot.x - after.x, pivot.y - after.y));
}

fn bevel_join(
    outer: &mut Builder,
    inner: &mut Builder,
    before: P,
    pivot: P,
    after_unit: P,
    radius: f32,
) {
    let mut after = after_unit * radius;
    let (outer, inner) = if clockwise(before, after_unit) {
        (outer, inner)
    } else {
        after = -after;
        (inner, outer)
    };
    outer.line_to(P::new(pivot.x + after.x, pivot.y + after.y));
    inner_join(inner, pivot, after);
}

fn round_join(
    outer: &mut Builder,
    inner: &mut Builder,
    before_unit: P,
    pivot: P,
    after_unit: P,
    radius: f32,
) {
    if angle_type(before_unit.dot(after_unit)) == Angle::NearlyLine {
        return;
    }
    let cw = clockwise(before_unit, after_unit);
    let (outer, inner, before, after) = if cw {
        (outer, inner, before_unit, after_unit)
    } else {
        (inner, outer, -before_unit, -after_unit)
    };
    let conics = unit_arc(before, after, cw, radius, pivot);
    if conics.is_empty() {
        return;
    }
    for (control, end, w) in conics {
        outer.conic_to(control, end, w);
    }
    inner_join(inner, pivot, after * radius);
}

fn miter_join(
    (outer, inner): (&mut Builder, &mut Builder),
    (before_unit, pivot, after_unit): (P, P, P),
    radius: f32,
    inv_miter_limit: f32,
    (prev_is_line, mut curr_is_line): (bool, bool),
) {
    let dot = before_unit.dot(after_unit);
    let angle = angle_type(dot);
    if angle == Angle::NearlyLine {
        return;
    }
    let blunt = |outer: &mut Builder, inner: &mut Builder, after: P, curr_is_line: bool| {
        let after = after * radius;
        if !curr_is_line {
            outer.line_to(P::new(pivot.x + after.x, pivot.y + after.y));
        }
        inner_join(inner, pivot, after);
    };
    if angle == Angle::Nearly180 {
        return blunt(outer, inner, after_unit, false);
    }
    let ccw = !clockwise(before_unit, after_unit);
    let (outer, inner, before, after) = if ccw {
        (inner, outer, -before_unit, -after_unit)
    } else {
        (outer, inner, before_unit, after_unit)
    };
    let mid = if dot == 0.0 && inv_miter_limit <= ONE_OVER_SQRT2 {
        (before + after) * radius
    } else {
        let sin_half = ((1.0 + dot) / 2.0).sqrt();
        if sin_half < inv_miter_limit {
            curr_is_line = false;
            return blunt(outer, inner, after, curr_is_line);
        }
        let mid = if angle == Angle::Sharp {
            let mid = P::new(after.y - before.y, before.x - after.x);
            if ccw { -mid } else { mid }
        } else {
            before + after
        };
        mid.with_length(radius / sin_half).unwrap_or_default()
    };
    if prev_is_line {
        outer.set_last_point(pivot + mid);
    } else {
        outer.line_to(pivot + mid);
    }
    blunt(outer, inner, after, curr_is_line);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(width: f32, cap: LineCap, join: LineJoin) -> SkiaStroke {
        SkiaStroke {
            width,
            miter_limit: 4.0,
            cap,
            join,
        }
    }

    #[test]
    fn an_outline_keeps_what_was_stroked() {
        let pen = SkiaStroke { width: 2.0, miter_limit: 4.0, cap: LineCap::Butt, join: LineJoin::Miter };
        let twice = SkiaMatrix { sx: 2.0, sy: 2.0, tx: 5.0, ..SkiaMatrix::IDENTITY };
        let line = path(&[SkiaVerb::Move(P::new(1.0, 1.0)), SkiaVerb::Line(P::new(4.0, 3.0))]);
        let ends = [P::new(7.0, 2.0), P::new(13.0, 6.0)];
        assert_eq!(pen.outline(&line, twice).ink(), Some(SkiaInk::Line { ends, width: 4.0, cap: LineCap::Butt }));
        let circle = pen.outline(&SkiaPath::oval(0.0, 0.0, 8.0, 8.0, 1), twice);
        assert!(matches!(circle.ink(), Some(SkiaInk::Round { width: 4.0, .. })));
        let ellipse = pen.outline(&SkiaPath::oval(0.0, 0.0, 8.0, 6.0, 1), twice);
        // the pen's reach times the miter limit
        assert_eq!(ellipse.ink(), Some(SkiaInk::Path { reach: [-3.0, -8.0, 29.0, 20.0] }));
        let wide = SkiaMatrix { sx: 3.0, ..twice };
        assert_eq!(pen.outline(&line, wide).ink(), Some(SkiaInk::Turned));
    }

    fn path(verbs: &[SkiaVerb]) -> SkiaPath {
        let mut path = SkiaPath::new(FillRule::NonZero);
        for verb in verbs {
            path.push(*verb);
        }
        path
    }

    #[test]
    fn a_butt_capped_line_outlines_a_rect() {
        let line = path(&[
            SkiaVerb::Move(P::new(0.0, 0.0)),
            SkiaVerb::Line(P::new(10.0, 0.0)),
        ]);
        let outline =
            stroke(4.0, LineCap::Butt, LineJoin::Miter).outline(&line, SkiaMatrix::IDENTITY);
        assert_eq!(outline.rect, Some([0.0, -2.0, 10.0, 2.0]));
    }

    #[test]
    fn a_zero_length_line_with_round_caps_outlines_a_dot() {
        let dot = path(&[
            SkiaVerb::Move(P::new(5.0, 5.0)),
            SkiaVerb::Line(P::new(5.0, 5.0)),
        ]);
        let outline =
            stroke(4.0, LineCap::Round, LineJoin::Round).outline(&dot, SkiaMatrix::IDENTITY);
        assert_eq!(outline.bounds(), Some([3.0, 3.0, 7.0, 7.0]));
        let none = stroke(4.0, LineCap::Butt, LineJoin::Round).outline(&dot, SkiaMatrix::IDENTITY);
        assert!(none.bounds().is_none());
    }

    #[test]
    fn a_closed_rect_strokes_into_an_outer_and_a_reversed_inner_rect() {
        let rect = SkiaPath::rect(0.0, 0.0, 20.0, 10.0, 0);
        let outline =
            stroke(2.0, LineCap::Butt, LineJoin::Miter).outline(&rect, SkiaMatrix::IDENTITY);
        let moves: Vec<P> = outline
            .verbs()
            .iter()
            .filter_map(|verb| match verb {
                SkiaVerb::Move(p) => Some(*p),
                _ => None,
            })
            .collect();
        assert_eq!(moves, [P::new(-1.0, -1.0), P::new(1.0, 1.0)]);
        assert_eq!(outline.bounds(), Some([-1.0, -1.0, 21.0, 11.0]));
    }

    #[test]
    fn sharp_miters_past_the_limit_are_beveled() {
        let spike = path(&[
            SkiaVerb::Move(P::new(0.0, 0.0)),
            SkiaVerb::Line(P::new(50.0, 2.0)),
            SkiaVerb::Line(P::new(0.0, 4.0)),
        ]);
        let miter = stroke(2.0, LineCap::Butt, LineJoin::Miter);
        let tall = SkiaStroke {
            miter_limit: 100.0,
            ..miter
        };
        let short = miter
            .outline(&spike, SkiaMatrix::IDENTITY)
            .bounds()
            .expect("drawn");
        let long = tall
            .outline(&spike, SkiaMatrix::IDENTITY)
            .bounds()
            .expect("drawn");
        assert!(short[2] < 51.5 && long[2] > 70.0, "{short:?} {long:?}");
    }

    #[test]
    fn curves_are_offset_by_quads_within_a_quarter_pixel() {
        let curve = path(&[
            SkiaVerb::Move(P::new(0.0, 0.0)),
            SkiaVerb::Cubic(P::new(30.0, -40.0), P::new(60.0, 40.0), P::new(90.0, 0.0)),
        ]);
        let outline =
            stroke(6.0, LineCap::Butt, LineJoin::Miter).outline(&curve, SkiaMatrix::IDENTITY);
        assert!(
            outline
                .verbs()
                .iter()
                .all(|verb| !matches!(verb, SkiaVerb::Cubic(..)))
        );
        assert!(
            outline
                .verbs()
                .iter()
                .any(|verb| matches!(verb, SkiaVerb::Quad(..)))
        );
    }
}
