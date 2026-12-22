use super::geometry::SkiaPoint;
use crate::render::web::vector::raster::FillRule;
use crate::render::web::vector::stroke::{LineCap, LineJoin};

const ROOT2_OVER2: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// One verb of a single-precision path, conics included, as `SkPath` records them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SkiaVerb {
    Move(SkiaPoint),
    Line(SkiaPoint),
    Quad(SkiaPoint, SkiaPoint),
    Conic(SkiaPoint, SkiaPoint, f32),
    Cubic(SkiaPoint, SkiaPoint, SkiaPoint),
    Close,
}

/// Corner radii of a rounded rect, upper left first and clockwise, as `SkRRect` keeps them.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SkiaRadii(pub [SkiaPoint; 4]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Rect,
    Oval,
    Other,
}

/// `SkRRect` after `setRectRadii`: radii clamped and scaled to fit, and the kind it reduced to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkiaRRect {
    rect: [f32; 4],
    radii: [SkiaPoint; 4],
    shape: Shape,
}

impl SkiaRRect {
    pub fn new(rect: [f32; 4], radii: SkiaRadii) -> Self {
        let [left, top, right, bottom] = rect;
        let (left, right) = if left > right {
            (right, left)
        } else {
            (left, right)
        };
        let (top, bottom) = if top > bottom {
            (bottom, top)
        } else {
            (top, bottom)
        };
        let rect = [left, top, right, bottom];
        if !(left < right && top < bottom) {
            return Self {
                rect,
                radii: [SkiaPoint::default(); 4],
                shape: Shape::Rect,
            };
        }
        let (shape, radii) = rrect_radii(left, top, right, bottom, radii);
        Self { rect, radii, shape }
    }

    /// `SkRRect::inset`: the rect moved in, each nonzero radius shrunk by the same amount.
    #[must_use]
    pub fn inset(&self, dx: f32, dy: f32) -> Self {
        let [left, top, right, bottom] = self.rect;
        let (mut l, mut t, mut r, mut b) = (left + dx, top + dy, right - dx, bottom - dy);
        let mut degenerate = false;
        if r <= l {
            degenerate = true;
            l = (l + r) * 0.5;
            r = l;
        }
        if b <= t {
            degenerate = true;
            t = (t + b) * 0.5;
            b = t;
        }
        if degenerate {
            return Self {
                rect: [l, t, r, b],
                radii: [SkiaPoint::default(); 4],
                shape: Shape::Rect,
            };
        }
        let radii = self.radii.map(|radius| {
            SkiaPoint::new(
                if radius.x == 0.0 { 0.0 } else { radius.x - dx },
                if radius.y == 0.0 { 0.0 } else { radius.y - dy },
            )
        });
        Self::new([l, t, r, b], SkiaRadii(radii))
    }

    pub const fn rect(&self) -> [f32; 4] {
        self.rect
    }

    /// The radii as `setRectRadii` left them: upper left, upper right, lower right, lower left.
    pub const fn radii(&self) -> [SkiaPoint; 4] {
        self.radii
    }

    pub fn is_rect(&self) -> bool {
        self.shape == Shape::Rect
    }

    pub fn is_oval(&self) -> bool {
        self.shape == Shape::Oval
    }

    /// The path `SkCanvas::drawRRect` fills when it cannot draw the shape directly: an oval
    /// goes through `drawOval`, whose `SkPath::Oval` starts at index 1, not at the 3 that
    /// [`Self::to_path`] gives it.
    pub fn to_drawn_path(&self) -> SkiaPath {
        let [left, top, right, bottom] = self.rect;
        match self.shape {
            Shape::Oval => SkiaPath::oval(left, top, right, bottom, 1),
            Shape::Rect | Shape::Other => self.to_path(),
        }
    }

    /// `SkPath::RRect(rrect)` and `SkPathBuilder::addRRect`: clockwise from index 6.
    pub fn to_path(&self) -> SkiaPath {
        self.to_path_from(6)
    }

    /// `SkPathBuilder::addRRect(rrect, kCW, start)`: clockwise from point `start` of the eight
    /// where its edges meet its corners, 0 being the top edge's left end, as Blink's
    /// `Path::AddRoundedRect` starts an SVG rect there.
    pub fn to_path_from(&self, start: usize) -> SkiaPath {
        let [left, top, right, bottom] = self.rect;
        match self.shape {
            Shape::Rect => SkiaPath::rect(left, top, right, bottom, start.div_ceil(2)),
            Shape::Oval => SkiaPath::oval(left, top, right, bottom, start / 2),
            Shape::Other => rrect_path(left, top, right, bottom, &self.radii, start % 8),
        }
    }
}

/// An affine `SkMatrix`: `x' = x * sx + y * kx + tx`, `y' = x * ky + y * sy + ty`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkiaMatrix {
    pub sx: f32,
    pub kx: f32,
    pub tx: f32,
    pub ky: f32,
    pub sy: f32,
    pub ty: f32,
}

impl SkiaMatrix {
    pub const IDENTITY: Self = Self::translate(0.0, 0.0);

    pub const fn translate(tx: f32, ty: f32) -> Self {
        Self {
            sx: 1.0,
            kx: 0.0,
            tx,
            ky: 0.0,
            sy: 1.0,
            ty,
        }
    }

    /// This matrix followed by a translation, as a raster tile's canvas applies its origin.
    #[must_use]
    pub fn then_translate(self, dx: f32, dy: f32) -> Self {
        Self {
            tx: self.tx + dx,
            ty: self.ty + dy,
            ..self
        }
    }

    /// `SkMatrix::mapPoints`, which evaluates `x * sx + y * kx + tx` in that order.
    pub fn map(&self, p: SkiaPoint) -> SkiaPoint {
        SkiaPoint::new(
            p.x * self.sx + p.y * self.kx + self.tx,
            p.x * self.ky + p.y * self.sy + self.ty,
        )
    }

    pub fn is_scale_translate(&self) -> bool {
        self.kx == 0.0 && self.ky == 0.0
    }

    /// The bounds of `rect` mapped through any matrix.
    pub fn map_bounds(&self, [left, top, right, bottom]: [f32; 4]) -> [f32; 4] {
        let corners = rect_corners(left, top, right, bottom).map(|corner| self.map(corner));
        corners.iter().fold(
            [f32::MAX, f32::MAX, f32::MIN, f32::MIN],
            |[l, t, r, b], p| [l.min(p.x), t.min(p.y), r.max(p.x), b.max(p.y)],
        )
    }

    /// The device rect a rect maps to, when the matrix keeps rects as rects.
    pub fn map_rect(&self, rect: [f32; 4]) -> Option<[f32; 4]> {
        if !self.is_scale_translate() {
            return None;
        }
        let a = self.map(SkiaPoint::new(rect[0], rect[1]));
        let b = self.map(SkiaPoint::new(rect[2], rect[3]));
        Some([a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y)])
    }
}

/// Whether a path is what `SkPath::RRect` or `SkPath::Oval` made, which Skia knows again and draws
/// as that shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Round {
    #[default]
    No,
    Yes,
    /// It was one, before a matrix that does not keep rects upright.
    Turned,
}

/// What an outline is the stroke of: Skia's GPU raster strokes the simple shapes itself, and
/// chooses how to draw any other stroke by the bounds its pen may reach.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SkiaInk {
    Line {
        ends: [SkiaPoint; 2],
        width: f32,
        cap: LineCap,
    },
    /// A rounded rect of circular corners, or a rect.
    Round {
        rrect: SkiaRRect,
        width: f32,
        join: LineJoin,
    },
    /// Any other path, with the bounds `SkStrokeRec::getInflationRadius` gives its stroke.
    Path { reach: [f32; 4] },
    /// A simple shape under a matrix that stretches or turns it.
    Turned,
}

impl SkiaInk {
    fn transformed(self, matrix: SkiaMatrix) -> Self {
        let even = matrix.is_scale_translate() && matrix.sx > 0.0 && matrix.sx == matrix.sy;
        match self {
            Self::Path { reach } => Self::Path {
                reach: matrix.map_bounds(reach),
            },
            Self::Line { ends, width, cap } if even => Self::Line {
                ends: ends.map(|end| matrix.map(end)),
                width: width * matrix.sx,
                cap,
            },
            Self::Round { rrect, width, join } if even => {
                matrix.map_rect(rrect.rect).map_or(Self::Turned, |rect| {
                    let radii = rrect.radii.map(|radius| {
                        SkiaPoint::new(radius.x * matrix.sx, radius.y * matrix.sx)
                    });
                    Self::Round {
                        rrect: SkiaRRect::new(rect, SkiaRadii(radii)),
                        width: width * matrix.sx,
                        join,
                    }
                })
            }
            _ => Self::Turned,
        }
    }
}

/// A path in device space with Skia's geometry: f32 points, conics, and the shape it came from.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SkiaPath {
    pub(crate) verbs: Vec<SkiaVerb>,
    pub(crate) rule: FillRule,
    pub(crate) rect: Option<[f32; 4]>,
    pub(crate) convex: bool,
    pub(crate) round: Round,
    pub(crate) ink: Option<Box<SkiaInk>>,
}

const fn midpoint(a: f32, b: f32) -> f32 {
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Skia narrows the midpoint to a float"
    )]
    let middle = (0.5 * (a as f64 + b as f64)) as f32;
    middle
}

impl SkiaPath {
    pub fn new(rule: FillRule) -> Self {
        Self {
            verbs: Vec::new(),
            rule,
            rect: None,
            convex: false,
            round: Round::No,
            ink: None,
        }
    }

    /// What this outline is the stroke of, as [`super::SkiaStroke`] left it.
    pub fn ink(&self) -> Option<SkiaInk> {
        self.ink.as_deref().copied()
    }

    /// Whether a rounded rect was turned or skewed into this path.
    pub fn is_turned(&self) -> bool {
        self.round == Round::Turned
    }

    /// The rounded rect or oval this path was made as, as `SkPath::isRRect` finds it again.
    pub fn as_rrect(&self) -> Option<SkiaRRect> {
        if self.round != Round::Yes {
            return None;
        }
        let rect = self.bounds()?;
        let mut radii = [SkiaPoint::default(); 4];
        let mut from = SkiaPoint::default();
        for verb in &self.verbs {
            match *verb {
                SkiaVerb::Move(to) | SkiaVerb::Line(to) => from = to,
                SkiaVerb::Conic(corner, to, _) => {
                    let index = match (corner.x == rect[0], corner.y == rect[1]) {
                        (true, true) => 0,
                        (false, true) => 1,
                        (false, false) => 2,
                        (true, false) => 3,
                    };
                    radii[index] = SkiaPoint::new(
                        (corner.x - from.x).abs().max((corner.x - to.x).abs()),
                        (corner.y - from.y).abs().max((corner.y - to.y).abs()),
                    );
                    from = to;
                }
                _ => {}
            }
        }
        Some(SkiaRRect::new(rect, SkiaRadii(radii)))
    }

    fn reshaped(&mut self) {
        self.rect = None;
        self.round = Round::No;
        self.ink = None;
    }

    pub fn push(&mut self, verb: SkiaVerb) {
        self.verbs.push(verb);
        self.reshaped();
    }

    pub const fn rule(&self) -> FillRule {
        self.rule
    }

    pub fn verbs(&self) -> &[SkiaVerb] {
        &self.verbs
    }

    /// Rect points from corner `start` (0 = top left), clockwise, as `SkPath::Rect`.
    pub fn rect(left: f32, top: f32, right: f32, bottom: f32, start: usize) -> Self {
        let corners = rect_corners(left, top, right, bottom);
        let mut path = Self::new(FillRule::NonZero);
        path.verbs.push(SkiaVerb::Move(corners[start % 4]));
        for i in 1..4 {
            path.verbs.push(SkiaVerb::Line(corners[(start + i) % 4]));
        }
        path.verbs.push(SkiaVerb::Close);
        path.rect = Some([left, top, right, bottom]);
        path.convex = true;
        path
    }

    /// The oval inside the rect from quadrant point `start` (0 = top), clockwise, as `SkPath::Oval`.
    pub fn oval(left: f32, top: f32, right: f32, bottom: f32, start: usize) -> Self {
        let (cx, cy) = (midpoint(left, right), midpoint(top, bottom));
        let ends = [
            SkiaPoint::new(cx, top),
            SkiaPoint::new(right, cy),
            SkiaPoint::new(cx, bottom),
            SkiaPoint::new(left, cy),
        ];
        let corners = rect_corners(left, top, right, bottom);
        let mut path = Self::new(FillRule::NonZero);
        path.verbs.push(SkiaVerb::Move(ends[start % 4]));
        for i in 1..=4 {
            path.verbs.push(SkiaVerb::Conic(
                corners[(start + i) % 4],
                ends[(start + i) % 4],
                ROOT2_OVER2,
            ));
        }
        path.verbs.push(SkiaVerb::Close);
        path.convex = true;
        path.round = Round::Yes;
        path
    }

    /// Adds the contours of `other`, as `SkPathBuilder::addPath` would, keeping this fill rule.
    pub fn append(&mut self, other: &Self) {
        self.verbs.extend_from_slice(&other.verbs);
        self.reshaped();
        self.resolve_convexity();
    }

    pub(crate) fn points(&self) -> impl Iterator<Item = SkiaPoint> + '_ {
        self.verbs.iter().flat_map(|verb| {
            let (points, count): ([SkiaPoint; 3], usize) = match *verb {
                SkiaVerb::Move(p) | SkiaVerb::Line(p) => ([p, p, p], 1),
                SkiaVerb::Quad(a, b) | SkiaVerb::Conic(a, b, _) => ([a, b, b], 2),
                SkiaVerb::Cubic(a, b, c) => ([a, b, c], 3),
                SkiaVerb::Close => ([SkiaPoint::default(); 3], 0),
            };
            points.into_iter().take(count)
        })
    }

    /// The bounds of the path's points, left, top, right, bottom; `None` for a path with none.
    pub fn bounds(&self) -> Option<[f32; 4]> {
        let mut points = self.points();
        let first = points.next()?;
        let mut bounds = [first.x, first.y, first.x, first.y];
        for p in points {
            bounds[0] = bounds[0].min(p.x);
            bounds[1] = bounds[1].min(p.y);
            bounds[2] = bounds[2].max(p.x);
            bounds[3] = bounds[3].max(p.y);
        }
        bounds.iter().all(|v| v.is_finite()).then_some(bounds)
    }

    /// Recomputes convexity the way `SkPathPriv::ComputeConvexity` does.
    pub fn resolve_convexity(&mut self) {
        self.convex = super::convexity::is_convex(self);
    }

    /// The path mapped through `matrix` as `SkPathData::MakeTransform` maps it: points in
    /// single precision, convexity kept under scale and translation of axis-aligned points.
    #[must_use]
    pub fn transformed(&self, matrix: SkiaMatrix) -> Self {
        let map = |p: SkiaPoint| matrix.map(p);
        let verbs = self
            .verbs
            .iter()
            .map(|verb| match *verb {
                SkiaVerb::Move(p) => SkiaVerb::Move(map(p)),
                SkiaVerb::Line(p) => SkiaVerb::Line(map(p)),
                SkiaVerb::Quad(a, b) => SkiaVerb::Quad(map(a), map(b)),
                SkiaVerb::Conic(a, b, w) => SkiaVerb::Conic(map(a), map(b), w),
                SkiaVerb::Cubic(a, b, c) => SkiaVerb::Cubic(map(a), map(b), map(c)),
                SkiaVerb::Close => SkiaVerb::Close,
            })
            .collect();
        let rect = self.rect.and_then(|rect| matrix.map_rect(rect));
        let mut path = Self {
            verbs,
            rule: self.rule,
            rect,
            convex: self.convex,
            round: match self.round {
                Round::Yes if !(matrix.is_scale_translate() && matrix.sx > 0.0 && matrix.sy > 0.0) => {
                    Round::Turned
                }
                round => round,
            },
            ink: self.ink.as_deref().map(|ink| Box::new(ink.transformed(matrix))),
        };
        if !(self.convex && matrix.is_scale_translate() && self.is_axis_aligned()) {
            path.resolve_convexity();
        }
        path
    }

    fn is_axis_aligned(&self) -> bool {
        let points: Vec<SkiaPoint> = self.points().collect();
        points
            .windows(2)
            .all(|pair| pair[0].x == pair[1].x || pair[0].y == pair[1].y)
    }

    #[must_use]
    pub fn with_rule(mut self, rule: FillRule) -> Self {
        self.rule = rule;
        self
    }
}

const fn rect_corners(left: f32, top: f32, right: f32, bottom: f32) -> [SkiaPoint; 4] {
    [
        SkiaPoint::new(left, top),
        SkiaPoint::new(right, top),
        SkiaPoint::new(right, bottom),
        SkiaPoint::new(left, bottom),
    ]
}

fn clamp_to_zero(radii: &mut [SkiaPoint; 4]) -> bool {
    let mut square = true;
    for r in radii {
        if r.x <= 0.0 || r.y <= 0.0 {
            *r = SkiaPoint::default();
        } else {
            square = false;
        }
    }
    square
}

fn flush_to_zero(a: &mut f32, b: &mut f32) {
    if *a + *b == *a {
        *b = 0.0;
    } else if *a + *b == *b {
        *a = 0.0;
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Skia narrows scaled radii to floats"
)]
fn adjust_radii(limit: f64, scale: f64, a: &mut f32, b: &mut f32) {
    *a = (f64::from(*a) * scale) as f32;
    *b = (f64::from(*b) * scale) as f32;
    if f64::from(*a + *b) > limit {
        let (min, max) = if *a > *b { (b, a) } else { (a, b) };
        let mut new_max = (limit - f64::from(*min)) as f32;
        while f64::from(new_max + *min) > limit {
            new_max = f32::from_bits(new_max.to_bits() - 1);
        }
        *max = new_max;
    }
}

fn rrect_radii(
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radii: SkiaRadii,
) -> (Shape, [SkiaPoint; 4]) {
    let mut r = radii.0;
    if r.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) || clamp_to_zero(&mut r) {
        return (Shape::Rect, [SkiaPoint::default(); 4]);
    }
    let width = f64::from(right) - f64::from(left);
    let height = f64::from(bottom) - f64::from(top);
    let min_scale = |a: f32, b: f32, limit: f64, current: f64| {
        let sum = f64::from(a) + f64::from(b);
        if sum > limit {
            current.min(limit / sum)
        } else {
            current
        }
    };
    let mut scale = 1.0;
    scale = min_scale(r[0].x, r[1].x, width, scale);
    scale = min_scale(r[1].y, r[2].y, height, scale);
    scale = min_scale(r[2].x, r[3].x, width, scale);
    scale = min_scale(r[3].y, r[0].y, height, scale);
    {
        let [a, b, c, d] = &mut r;
        flush_to_zero(&mut a.x, &mut b.x);
        flush_to_zero(&mut b.y, &mut c.y);
        flush_to_zero(&mut c.x, &mut d.x);
        flush_to_zero(&mut d.y, &mut a.y);
        if scale < 1.0 {
            adjust_radii(width, scale, &mut a.x, &mut b.x);
            adjust_radii(height, scale, &mut b.y, &mut c.y);
            adjust_radii(width, scale, &mut c.x, &mut d.x);
            adjust_radii(height, scale, &mut d.y, &mut a.y);
        }
    }
    clamp_to_zero(&mut r);
    let square =
        (r[0].x == 0.0 || r[0].y == 0.0) && r[1..].iter().all(|p| p.x == 0.0 || p.y == 0.0);
    if square {
        return (Shape::Rect, r);
    }
    let equal = r.windows(2).all(|pair| pair[0] == pair[1]);
    if equal && r[0].x >= (right - left) / 2.0 && r[0].y >= (bottom - top) / 2.0 {
        return (Shape::Oval, r);
    }
    (Shape::Other, r)
}

fn rrect_path(
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    r: &[SkiaPoint; 4],
    start: usize,
) -> SkiaPath {
    let points = [
        SkiaPoint::new(left + r[0].x, top),
        SkiaPoint::new(right - r[1].x, top),
        SkiaPoint::new(right, top + r[1].y),
        SkiaPoint::new(right, bottom - r[2].y),
        SkiaPoint::new(right - r[2].x, bottom),
        SkiaPoint::new(left + r[3].x, bottom),
        SkiaPoint::new(left, bottom - r[3].y),
        SkiaPoint::new(left, top + r[0].y),
    ];
    let corners = rect_corners(left, top, right, bottom);
    let mut path = SkiaPath::new(FillRule::NonZero);
    path.verbs.push(SkiaVerb::Move(points[start]));
    // an even point ends a corner, so its edge comes next; an odd one ends an edge
    for index in (start + 1..=start + 8).map(|index| index % 8) {
        path.verbs.push(if index % 2 == 1 {
            SkiaVerb::Line(points[index])
        } else {
            SkiaVerb::Conic(corners[index / 2], points[index], ROOT2_OVER2)
        });
    }
    path.verbs.push(SkiaVerb::Close);
    path.convex = true;
    path.round = Round::Yes;
    path
}

/// A path that is one rect, as `SkPathPriv::IsRectContour` finds it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RectContour {
    pub(crate) rect: [f32; 4],
    pub(crate) closed: bool,
    pub(crate) clockwise: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Move,
    Line,
    Close,
}

const fn rect_direction(dx: f32, dy: f32) -> i32 {
    (dx != 0.0) as i32 | (((dx > 0.0 || dy > 0.0) as i32) << 1)
}

fn sorted(a: SkiaPoint, b: SkiaPoint) -> [f32; 4] {
    [a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y)]
}

/// `trivial_rect`: four points moved to and lined through, then closed.
fn trivial_rect(pts: &[SkiaPoint], kinds: &[Kind]) -> Option<RectContour> {
    let trivial = [Kind::Move, Kind::Line, Kind::Line, Kind::Line, Kind::Close];
    if pts.len() != 4 || kinds != trivial {
        return None;
    }
    let vector = |a: usize, b: usize| SkiaPoint::new(pts[b].x - pts[a].x, pts[b].y - pts[a].y);
    let (v0, v1, v2, v3) = (vector(0, 1), vector(1, 2), vector(2, 3), vector(3, 0));
    let orthogonal =
        |a: SkiaPoint, b: SkiaPoint| ((a.x == 0.0) ^ (b.x == 0.0)) && ((a.y == 0.0) ^ (b.y == 0.0));
    if !(((v0.x == 0.0) ^ (v0.y == 0.0))
        & orthogonal(v0, v1)
        & orthogonal(v1, v2)
        & orthogonal(v2, v3))
    {
        return None;
    }
    let clockwise = v0.x * v1.y - v0.y * v1.x > 0.0;
    Some(RectContour {
        rect: sorted(pts[0], pts[2]),
        closed: true,
        clockwise,
    })
}

/// `SkPathPriv::IsRectContour` without partial contours: the rect a line-only path outlines,
/// whether it closes, and which way it turns.
#[allow(
    clippy::too_many_lines,
    reason = "a line-by-line port of Skia's contour walk"
)]
pub(crate) fn rect_contour(verbs: &[SkiaVerb]) -> Option<RectContour> {
    let mut pts = Vec::with_capacity(verbs.len());
    let mut kinds = Vec::with_capacity(verbs.len());
    let mut lines = false;
    for verb in verbs {
        match *verb {
            SkiaVerb::Move(p) => {
                pts.push(p);
                kinds.push(Kind::Move);
            }
            SkiaVerb::Line(p) => {
                pts.push(p);
                kinds.push(Kind::Line);
                lines = true;
            }
            SkiaVerb::Close => kinds.push(Kind::Close),
            _ => return None,
        }
    }
    if !lines || pts.len() < 4 || kinds.len() < 4 {
        return None;
    }
    if let Some(rect) = trivial_rect(&pts, &kinds) {
        return Some(rect);
    }
    let mut corners = 0;
    let mut line_start = SkiaPoint::new(0.0, 0.0);
    let mut first: Option<usize> = None;
    let mut last: Option<usize> = None;
    let mut first_corner = SkiaPoint::default();
    let mut third_corner = SkiaPoint::default();
    let mut directions = [-1i32; 5];
    let mut closed_or_moved = false;
    let mut auto_close = false;
    let mut index = 0;
    for kind in &kinds {
        match kind {
            Kind::Close | Kind::Line => {
                if *kind == Kind::Close {
                    auto_close = true;
                } else {
                    last = Some(index);
                }
                let line_end = if *kind == Kind::Close {
                    pts[first?]
                } else {
                    index += 1;
                    pts[index - 1]
                };
                let delta = SkiaPoint::new(line_end.x - line_start.x, line_end.y - line_start.y);
                if delta.x != 0.0 && delta.y != 0.0 {
                    return None;
                }
                if !(delta.x.is_finite() && delta.y.is_finite()) {
                    return None;
                }
                if line_start == line_end {
                    continue;
                }
                let next = rect_direction(delta.x, delta.y);
                if corners == 0 {
                    directions[0] = next;
                    corners = 1;
                    closed_or_moved = false;
                    line_start = line_end;
                    continue;
                }
                if closed_or_moved {
                    return None;
                }
                if auto_close && next == directions[0] {
                    continue;
                }
                closed_or_moved = auto_close;
                if directions[corners - 1] == next {
                    if corners == 3 && *kind == Kind::Line {
                        third_corner = line_end;
                    }
                    line_start = line_end;
                    continue;
                }
                directions[corners] = next;
                corners += 1;
                match corners {
                    2 => first_corner = line_start,
                    3 => {
                        if directions[0] ^ directions[2] != 2 {
                            return None;
                        }
                        third_corner = line_end;
                    }
                    4 => {
                        if directions[1] ^ directions[3] != 2 {
                            return None;
                        }
                    }
                    _ => return None,
                }
                line_start = line_end;
            }
            Kind::Move => {
                if corners == 0 {
                    first = Some(index);
                } else {
                    let (f, l) = (pts[first?], pts[last?]);
                    if f.x != l.x && f.y != l.y {
                        return None;
                    }
                }
                line_start = pts[index];
                index += 1;
                closed_or_moved = true;
            }
        }
    }
    if !(3..=4).contains(&corners) {
        return None;
    }
    let (f, l) = (pts[first?], pts[last?]);
    if f.x != l.x && f.y != l.y {
        return None;
    }
    let clockwise = directions[0] == ((directions[1] + 1) & 3);
    Some(RectContour {
        rect: sorted(first_corner, third_corner),
        closed: auto_close,
        clockwise,
    })
}

/// `SkScalarSinSnapToZero` and `SkScalarCosSnapToZero`: values within 1/4096 of zero are zero.
fn snapped_sin_cos(radians: f32) -> (f32, f32) {
    let snap = |v: f32| if v.abs() <= 1.0 / 4096.0 { 0.0 } else { v };
    (snap(radians.sin()), snap(radians.cos()))
}

/// `SkMatrix::setRotate`: the turn by `degrees`, sine and cosine snapped to zero.
fn rotation(degrees: f32) -> (f32, f32) {
    snapped_sin_cos(degrees * (std::f32::consts::PI / 180.0))
}

/// `SkPathBuilder::conicTo`: a weight of one is a quad.
fn conic(control: SkiaPoint, end: SkiaPoint, w: f32) -> SkiaVerb {
    if w <= 0.0 {
        SkiaVerb::Line(end)
    } else if w == 1.0 {
        SkiaVerb::Quad(control, end)
    } else {
        SkiaVerb::Conic(control, end, w)
    }
}

impl SkiaPath {
    /// `SkPathBuilder::arcTo` with SVG's arc parameters from `from`, the point the path is at:
    /// conics of at most a third of a turn, or a line where the arc degenerates.
    pub fn svg_arc(
        &mut self,
        from: SkiaPoint,
        radii: SkiaPoint,
        angle: f32,
        (large, sweep): (bool, bool),
        end: SkiaPoint,
    ) {
        let pi = std::f32::consts::PI;
        if radii.x == 0.0 || radii.y == 0.0 || from == end {
            self.push(SkiaVerb::Line(end));
            return;
        }
        let (mut rx, mut ry) = (radii.x.abs(), radii.y.abs());
        let middle = SkiaPoint::new((from.x - end.x) * 0.5, (from.y - end.y) * 0.5);
        let (sin, cos) = rotation(-angle);
        let unrotate = SkiaMatrix {
            sx: cos,
            kx: -sin,
            tx: 0.0,
            ky: sin,
            sy: cos,
            ty: 0.0,
        };
        let mid = unrotate.map(middle);
        let scale = mid.x * mid.x / (rx * rx) + mid.y * mid.y / (ry * ry);
        if scale > 1.0 {
            let scale = scale.sqrt();
            rx *= scale;
            ry *= scale;
        }
        let (ix, iy) = (1.0 / rx, 1.0 / ry);
        let to_unit = SkiaMatrix {
            sx: ix * cos,
            kx: ix * -sin,
            tx: 0.0,
            ky: iy * sin,
            sy: iy * cos,
            ty: 0.0,
        };
        let (u0, u1) = (to_unit.map(from), to_unit.map(end));
        let delta = SkiaPoint::new(u1.x - u0.x, u1.y - u0.y);
        let d = delta.x * delta.x + delta.y * delta.y;
        let mut factor = (1.0 / d - 0.25).max(0.0).sqrt();
        if sweep == large {
            factor = -factor;
        }
        let delta = SkiaPoint::new(delta.x * factor, delta.y * factor);
        let center = SkiaPoint::new(
            (u0.x + u1.x) * 0.5 + -delta.y,
            (u0.y + u1.y) * 0.5 + delta.x,
        );
        let theta1 = (u0.y - center.y).atan2(u0.x - center.x);
        let theta2 = (u1.y - center.y).atan2(u1.x - center.x);
        let mut theta = theta2 - theta1;
        if theta < 0.0 && sweep {
            theta += pi * 2.0;
        } else if theta > 0.0 && !sweep {
            theta -= pi * 2.0;
        }
        if theta.abs() < pi / 1_000_000.0 {
            self.push(SkiaVerb::Line(end));
            return;
        }
        let (sin, cos) = rotation(angle);
        let to_ellipse = SkiaMatrix {
            sx: cos * rx,
            kx: -sin * ry,
            tx: 0.0,
            ky: sin * rx,
            sy: cos * ry,
            ty: 0.0,
        };
        let segments = (theta / (2.0 * pi / 3.0)).abs().ceil();
        if segments.is_nan() || segments < 1.0 {
            return;
        }
        let width = theta / segments;
        let t = (0.5 * width).tan();
        if !t.is_finite() {
            return;
        }
        let w = (0.5 + width.cos() * 0.5).sqrt();
        let integer = |v: f32| v == v.floor();
        let integers = (pi / 2.0 - width.abs()).abs() <= 1.0 / 4096.0
            && integer(rx)
            && integer(ry)
            && integer(end.x)
            && integer(end.y);
        #[allow(clippy::cast_sign_loss, reason = "at least one, checked above")]
        let count = segments as u32;
        let mut start = theta1;
        for i in 0..count {
            let stop = start + width;
            let (sin, cos) = snapped_sin_cos(stop);
            let on = SkiaPoint::new(cos + center.x, sin + center.y);
            let off = SkiaPoint::new(on.x + t * sin, on.y + -t * cos);
            let mut mapped = [to_ellipse.map(off), to_ellipse.map(on)];
            if integers {
                for point in &mut mapped {
                    *point = SkiaPoint::new((point.x + 0.5).floor(), (point.y + 0.5).floor());
                }
            }
            if i + 1 == count {
                mapped[1] = end;
            }
            self.push(conic(mapped[0], mapped[1], w));
            start = stop;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rounded_rect_path_starts_at_the_point_asked_and_runs_clockwise() {
        let radii = SkiaRadii([SkiaPoint::new(8.0, 8.0); 4]);
        let rrect = SkiaRRect::new([5.0, 5.0, 65.0, 45.0], radii);
        let from_top = rrect.to_path_from(0);
        assert_eq!(
            from_top.verbs()[..3],
            [
                SkiaVerb::Move(SkiaPoint::new(13.0, 5.0)),
                SkiaVerb::Line(SkiaPoint::new(57.0, 5.0)),
                SkiaVerb::Conic(
                    SkiaPoint::new(65.0, 5.0),
                    SkiaPoint::new(65.0, 13.0),
                    ROOT2_OVER2
                ),
            ]
        );
        assert_eq!(from_top.verbs().len(), 10);
        let default = rrect.to_path();
        assert_eq!(
            default.verbs()[0],
            SkiaVerb::Move(SkiaPoint::new(5.0, 37.0))
        );
        assert_eq!(
            default.verbs()[1],
            SkiaVerb::Line(SkiaPoint::new(5.0, 13.0))
        );
        assert_eq!(
            default.verbs()[8],
            SkiaVerb::Conic(
                SkiaPoint::new(5.0, 45.0),
                SkiaPoint::new(5.0, 37.0),
                ROOT2_OVER2
            )
        );
    }

    #[test]
    fn a_half_circle_arc_is_two_quarter_conics_on_whole_pixels() {
        let mut path = SkiaPath::new(FillRule::NonZero);
        path.push(SkiaVerb::Move(SkiaPoint::new(0.0, 0.0)));
        let (from, end) = (SkiaPoint::new(0.0, 0.0), SkiaPoint::new(20.0, 0.0));
        path.svg_arc(from, SkiaPoint::new(10.0, 10.0), 0.0, (false, true), end);
        let points: Vec<(SkiaPoint, SkiaPoint)> = path.verbs()[1..]
            .iter()
            .map(|verb| match *verb {
                SkiaVerb::Conic(control, end, w) => {
                    assert!((w - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6, "{w}");
                    (control, end)
                }
                other => panic!("{other:?}"),
            })
            .collect();
        let point = SkiaPoint::new;
        assert_eq!(
            points,
            [
                (point(0.0, -10.0), point(10.0, -10.0)),
                (point(20.0, -10.0), point(20.0, 0.0))
            ]
        );
    }

    #[test]
    fn a_flat_arc_is_a_line() {
        let mut path = SkiaPath::new(FillRule::NonZero);
        let point = SkiaPoint::new(3.0, 4.0);
        let end = SkiaPoint::new(9.0, 9.0);
        path.svg_arc(point, SkiaPoint::new(0.0, 5.0), 0.0, (false, false), end);
        path.svg_arc(point, SkiaPoint::new(5.0, 5.0), 0.0, (false, false), point);
        assert_eq!(path.verbs(), [SkiaVerb::Line(end), SkiaVerb::Line(point)]);
    }

    #[test]
    fn a_path_knows_the_rounded_rect_it_was_made_as() {
        let radii = [(1.0, 2.0), (3.0, 3.0), (4.0, 5.0), (0.0, 0.0)];
        let radii = SkiaRadii(radii.map(|(x, y)| SkiaPoint::new(x, y)));
        let rrect = SkiaRRect::new([2.0, 3.0, 40.0, 30.0], radii);
        for start in 0..8 {
            assert_eq!(rrect.to_path_from(start).as_rrect(), Some(rrect));
        }
        let oval = SkiaPath::oval(0.0, 0.0, 10.0, 6.0, 1);
        assert!(oval.as_rrect().is_some_and(|rrect| rrect.is_oval()));
        let turned = SkiaMatrix { sx: 0.0, kx: -1.0, ky: 1.0, sy: 0.0, ..SkiaMatrix::IDENTITY };
        assert!(oval.transformed(turned).is_turned());
        let mut changed = oval;
        changed.push(SkiaVerb::Close);
        assert_eq!(changed.as_rrect(), None);
    }

    #[test]
    fn rect_contours_find_rects_drawn_as_lines() {
        let line = |x, y| SkiaVerb::Line(SkiaPoint::new(x, y));
        let verbs = [
            SkiaVerb::Move(SkiaPoint::new(1.0, 1.0)),
            line(9.0, 1.0),
            line(9.0, 5.0),
            line(1.0, 5.0),
            line(1.0, 1.0),
            SkiaVerb::Close,
        ];
        let contour = rect_contour(&verbs).expect("a rect");
        assert_eq!(contour.rect, [1.0, 1.0, 9.0, 5.0]);
        assert!(contour.closed && contour.clockwise);
        assert!(rect_contour(&verbs[..3]).is_none());
    }
}
