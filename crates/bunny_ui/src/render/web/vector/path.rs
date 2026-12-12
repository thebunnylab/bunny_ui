use std::error::Error;
use std::f64::consts::{FRAC_PI_2, PI};
use std::fmt;

use crate::render::web::vector::arc;
use crate::render::web::vector::curve;
use crate::render::web::vector::flatten::{self, Chord, LineSink};
use crate::render::web::vector::geometry::{Bounds, Point};
use crate::render::web::vector::transform::Transform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    Move,
    Line,
    Quad,
    Cubic,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Segment {
    Move(Point),
    Line(Point),
    Quad(Point, Point),
    Cubic(Point, Point, Point),
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathError {
    NegativeRadius,
    RadiiCount(usize),
}

impl fmt::Display for PathError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NegativeRadius => formatter.write_str("the radius is negative"),
            Self::RadiiCount(count) => write!(formatter, "expected 1 to 4 radii, got {count}"),
        }
    }
}

impl Error for PathError {}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CornerRadius {
    pub x: f64,
    pub y: f64,
}

impl CornerRadius {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub const fn circular(radius: f64) -> Self {
        Self::new(radius, radius)
    }

    const fn scaled(self, factor: f64) -> Self {
        Self::new(self.x * factor, self.y * factor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Cursor {
    #[default]
    Empty,
    Pending(Point),
    Open {
        start: Point,
        last: Point,
    },
}

/// A Canvas path: subpaths of lines and Bézier curves in user space.
///
/// Every builder method ignores calls with infinite or NaN arguments, the way Canvas does.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Path {
    verbs: Vec<Verb>,
    points: Vec<Point>,
    cursor: Cursor,
}

fn finite(values: &[f64]) -> bool {
    values.iter().all(|value| value.is_finite())
}

impl Path {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.verbs.is_empty()
    }

    pub fn segments(&self) -> Segments<'_> {
        Segments {
            verbs: self.verbs.iter(),
            points: &self.points,
        }
    }

    pub fn current_point(&self) -> Option<Point> {
        match self.cursor {
            Cursor::Empty => None,
            Cursor::Pending(point) | Cursor::Open { last: point, .. } => Some(point),
        }
    }

    pub fn move_to(&mut self, x: f64, y: f64) {
        if finite(&[x, y]) {
            self.cursor = Cursor::Pending(Point::new(x, y));
        }
    }

    pub fn line_to(&mut self, x: f64, y: f64) {
        if finite(&[x, y]) {
            let to = Point::new(x, y);
            self.ensure_subpath(to);
            self.push_line(to);
        }
    }

    pub fn quad_to(&mut self, control_x: f64, control_y: f64, x: f64, y: f64) {
        if finite(&[control_x, control_y, x, y]) {
            let control = Point::new(control_x, control_y);
            self.ensure_subpath(control);
            self.push_quad(control, Point::new(x, y));
        }
    }

    pub fn cubic_to(
        &mut self,
        first_x: f64,
        first_y: f64,
        second_x: f64,
        second_y: f64,
        x: f64,
        y: f64,
    ) {
        if finite(&[first_x, first_y, second_x, second_y, x, y]) {
            let first = Point::new(first_x, first_y);
            self.ensure_subpath(first);
            self.push_cubic(first, Point::new(second_x, second_y), Point::new(x, y));
        }
    }

    pub fn close(&mut self) {
        match self.cursor {
            Cursor::Empty => {}
            Cursor::Pending(point) => {
                self.begin(point);
                self.verbs.push(Verb::Close);
                self.cursor = Cursor::Pending(point);
            }
            Cursor::Open { start, .. } => {
                self.verbs.push(Verb::Close);
                self.cursor = Cursor::Pending(start);
            }
        }
    }

    pub fn rect(&mut self, x: f64, y: f64, width: f64, height: f64) {
        if !finite(&[x, y, width, height]) {
            return;
        }
        self.begin(Point::new(x, y));
        self.push_line(Point::new(x + width, y));
        self.push_line(Point::new(x + width, y + height));
        self.push_line(Point::new(x, y + height));
        self.verbs.push(Verb::Close);
        self.cursor = Cursor::Pending(Point::new(x, y));
    }

    pub fn round_rect(
        &mut self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        radii: &[CornerRadius],
    ) -> Result<(), PathError> {
        if !finite(&[x, y, width, height]) {
            return Ok(());
        }
        let corners = match *radii {
            [all] => [all; 4],
            [diagonal, other] => [diagonal, other, diagonal, other],
            [upper_left, other, lower_right] => [upper_left, other, lower_right, other],
            [upper_left, upper_right, lower_right, lower_left] => {
                [upper_left, upper_right, lower_right, lower_left]
            }
            _ => return Err(PathError::RadiiCount(radii.len())),
        };
        for radius in radii {
            if !finite(&[radius.x, radius.y]) {
                return Ok(());
            }
            if radius.x < 0.0 || radius.y < 0.0 {
                return Err(PathError::NegativeRadius);
            }
        }
        let (across, down) = (width.abs(), height.abs());
        let [upper_left, upper_right, lower_right, lower_left] = corners;
        let ratio = |side: f64, sum: f64| if sum > 0.0 { side / sum } else { f64::INFINITY };
        let scale = ratio(across, upper_left.x + upper_right.x)
            .min(ratio(down, upper_right.y + lower_right.y))
            .min(ratio(across, lower_right.x + lower_left.x))
            .min(ratio(down, upper_left.y + lower_left.y));
        let corners = if scale < 1.0 {
            corners.map(|corner| corner.scaled(scale))
        } else {
            corners
        };
        let [upper_left, upper_right, lower_right, lower_left] = corners;
        let mirror = |value: f64| if value < 0.0 { -1.0 } else { 1.0 };
        let frame = Transform::new(mirror(width), 0.0, 0.0, mirror(height), x, y);
        let local = |x: f64, y: f64| frame.apply(Point::new(x, y));
        self.begin(local(upper_left.x, 0.0));
        self.push_line(local(across - upper_right.x, 0.0));
        self.corner(
            frame,
            Point::new(across - upper_right.x, upper_right.y),
            upper_right,
            -FRAC_PI_2,
        );
        self.push_line(local(across, down - lower_right.y));
        self.corner(
            frame,
            Point::new(across - lower_right.x, down - lower_right.y),
            lower_right,
            0.0,
        );
        self.push_line(local(lower_left.x, down));
        self.corner(
            frame,
            Point::new(lower_left.x, down - lower_left.y),
            lower_left,
            FRAC_PI_2,
        );
        self.push_line(local(0.0, upper_left.y));
        self.corner(
            frame,
            Point::new(upper_left.x, upper_left.y),
            upper_left,
            PI,
        );
        self.verbs.push(Verb::Close);
        self.cursor = Cursor::Pending(Point::new(x, y));
        Ok(())
    }

    pub fn arc(
        &mut self,
        x: f64,
        y: f64,
        radius: f64,
        start: f64,
        end: f64,
        counterclockwise: bool,
    ) -> Result<(), PathError> {
        self.ellipse(x, y, radius, radius, 0.0, start, end, counterclockwise)
    }

    #[allow(clippy::too_many_arguments, reason = "mirrors CanvasPath.ellipse()")]
    pub fn ellipse(
        &mut self,
        x: f64,
        y: f64,
        radius_x: f64,
        radius_y: f64,
        rotation: f64,
        start: f64,
        end: f64,
        counterclockwise: bool,
    ) -> Result<(), PathError> {
        if !finite(&[x, y, radius_x, radius_y, rotation, start, end]) {
            return Ok(());
        }
        if radius_x < 0.0 || radius_y < 0.0 {
            return Err(PathError::NegativeRadius);
        }
        let frame = Transform::translation(x, y)
            .pre_rotate(rotation)
            .pre_scale(radius_x, radius_y);
        let first = arc::point(frame, start);
        if matches!(self.cursor, Cursor::Empty) {
            self.begin(first);
        } else {
            self.ensure_subpath(first);
            self.push_line(first);
        }
        let sweep = arc::sweep(start, end, counterclockwise);
        for [control, second, to] in arc::cubics(frame, start, sweep, radius_x.max(radius_y)) {
            self.push_cubic(control, second, to);
        }
        Ok(())
    }

    pub fn arc_to(
        &mut self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        radius: f64,
    ) -> Result<(), PathError> {
        if !finite(&[x1, y1, x2, y2, radius]) {
            return Ok(());
        }
        let corner = Point::new(x1, y1);
        let from = self.ensure_subpath(corner);
        if radius < 0.0 {
            return Err(PathError::NegativeRadius);
        }
        let to = Point::new(x2, y2);
        let (Some(back), Some(ahead)) = ((from - corner).normalized(), (to - corner).normalized())
        else {
            self.push_line(corner);
            return Ok(());
        };
        let sine = back.cross(ahead);
        if radius == 0.0 || sine.abs() < 1e-12 {
            self.push_line(corner);
            return Ok(());
        }
        let half = back.dot(ahead).clamp(-1.0, 1.0).acos() / 2.0;
        let reach = radius / half.tan();
        let first = corner + back * reach;
        let last = corner + ahead * reach;
        let Some(bisector) = (back + ahead).normalized() else {
            self.push_line(corner);
            return Ok(());
        };
        let center = corner + bisector * (radius / half.sin());
        let start = (first.y - center.y).atan2(first.x - center.x);
        let finish = (last.y - center.y).atan2(last.x - center.x);
        let mut sweep = (finish - start) % std::f64::consts::TAU;
        if sweep > PI {
            sweep -= std::f64::consts::TAU;
        } else if sweep < -PI {
            sweep += std::f64::consts::TAU;
        }
        self.push_line(first);
        let frame = Transform::translation(center.x, center.y).pre_scale(radius, radius);
        for [control, second, end] in arc::cubics(frame, start, sweep, radius) {
            self.push_cubic(control, second, end);
        }
        Ok(())
    }

    /// Appends `other`'s subpaths mapped by `transform`, like `Path2D.addPath()`.
    pub fn append(&mut self, other: &Self, transform: Transform) {
        for segment in other.segments() {
            match segment {
                Segment::Move(point) => self.begin(transform.apply(point)),
                Segment::Line(point) => self.push_line(transform.apply(point)),
                Segment::Quad(control, to) => {
                    self.push_quad(transform.apply(control), transform.apply(to));
                }
                Segment::Cubic(first, second, to) => {
                    let [first, second, to] =
                        [first, second, to].map(|point| transform.apply(point));
                    self.push_cubic(first, second, to);
                }
                Segment::Close => self.close(),
            }
        }
        if let Some(point) = other.current_point() {
            self.cursor = Cursor::Pending(transform.apply(point));
        }
    }

    #[must_use]
    pub fn transformed(&self, transform: Transform) -> Self {
        let cursor = match self.cursor {
            Cursor::Empty => Cursor::Empty,
            Cursor::Pending(point) => Cursor::Pending(transform.apply(point)),
            Cursor::Open { start, last } => Cursor::Open {
                start: transform.apply(start),
                last: transform.apply(last),
            },
        };
        Self {
            verbs: self.verbs.clone(),
            points: self
                .points
                .iter()
                .map(|point| transform.apply(*point))
                .collect(),
            cursor,
        }
    }

    /// The same outline with every curve replaced by chords within `tolerance`.
    #[must_use]
    pub fn flattened(&self, tolerance: f64) -> Self {
        let mut flat = Self::new();
        flatten::flatten(self, Transform::IDENTITY, tolerance, &mut Flat(&mut flat));
        flat
    }

    pub fn control_bounds(&self) -> Option<Bounds> {
        Bounds::from_points(self.points.iter().copied())
    }

    /// The tight bounds of every drawn segment, curve extrema included.
    pub fn bounds(&self) -> Option<Bounds> {
        let mut bounds: Option<Bounds> = None;
        let mut include = |point: Point| {
            bounds =
                Some(bounds.map_or_else(|| Bounds::at(point), |bounds| bounds.including(point)));
        };
        let mut last = Point::ZERO;
        for segment in self.segments() {
            match segment {
                Segment::Move(point) | Segment::Line(point) => {
                    include(point);
                    last = point;
                }
                Segment::Quad(control, to) => {
                    for t in curve::quad_extrema(last, control, to).into_iter().flatten() {
                        include(curve::quad_point(last, control, to, t));
                    }
                    include(to);
                    last = to;
                }
                Segment::Cubic(first, second, to) => {
                    for t in curve::cubic_extrema(last, first, second, to)
                        .into_iter()
                        .flatten()
                    {
                        include(curve::cubic_point(last, first, second, to, t));
                    }
                    include(to);
                    last = to;
                }
                Segment::Close => {}
            }
        }
        bounds
    }

    fn corner(&mut self, frame: Transform, center: Point, radius: CornerRadius, start: f64) {
        if radius.x == 0.0 && radius.y == 0.0 {
            return;
        }
        let local = Transform::translation(center.x, center.y).pre_scale(radius.x, radius.y);
        let frame = frame.multiply(local);
        for [control, second, to] in arc::cubics(frame, start, FRAC_PI_2, radius.x.max(radius.y)) {
            self.push_cubic(control, second, to);
        }
    }

    fn ensure_subpath(&mut self, point: Point) -> Point {
        match self.cursor {
            Cursor::Empty => {
                self.begin(point);
                point
            }
            Cursor::Pending(start) => {
                self.begin(start);
                start
            }
            Cursor::Open { last, .. } => last,
        }
    }

    pub(crate) fn begin(&mut self, point: Point) {
        self.verbs.push(Verb::Move);
        self.points.push(point);
        self.cursor = Cursor::Open {
            start: point,
            last: point,
        };
    }

    pub(crate) fn push_line(&mut self, to: Point) {
        self.ensure_subpath(to);
        self.verbs.push(Verb::Line);
        self.points.push(to);
        self.advance(to);
    }

    pub(crate) fn push_quad(&mut self, control: Point, to: Point) {
        self.ensure_subpath(control);
        self.verbs.push(Verb::Quad);
        self.points.extend([control, to]);
        self.advance(to);
    }

    pub(crate) fn push_cubic(&mut self, first: Point, second: Point, to: Point) {
        self.ensure_subpath(first);
        self.verbs.push(Verb::Cubic);
        self.points.extend([first, second, to]);
        self.advance(to);
    }

    const fn advance(&mut self, to: Point) {
        if let Cursor::Open { last, .. } = &mut self.cursor {
            *last = to;
        }
    }
}

struct Flat<'a>(&'a mut Path);

impl LineSink for Flat<'_> {
    fn move_to(&mut self, point: Point) {
        self.0.cursor = Cursor::Pending(point);
    }

    fn line_to(&mut self, point: Point, _chord: Chord) {
        self.0.push_line(point);
    }

    fn close(&mut self) {
        self.0.close();
    }
}

#[derive(Debug, Clone)]
pub struct Segments<'a> {
    verbs: std::slice::Iter<'a, Verb>,
    points: &'a [Point],
}

impl Iterator for Segments<'_> {
    type Item = Segment;

    fn next(&mut self) -> Option<Segment> {
        let verb = self.verbs.next()?;
        let (segment, used) = match (*verb, self.points) {
            (Verb::Move, [point, ..]) => (Segment::Move(*point), 1),
            (Verb::Line, [point, ..]) => (Segment::Line(*point), 1),
            (Verb::Quad, [control, to, ..]) => (Segment::Quad(*control, *to), 2),
            (Verb::Cubic, [first, second, to, ..]) => (Segment::Cubic(*first, *second, *to), 3),
            (Verb::Close, _) => (Segment::Close, 0),
            _ => return None,
        };
        self.points = &self.points[used..];
        Some(segment)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segments(path: &Path) -> Vec<Segment> {
        path.segments().collect()
    }

    fn point(x: f64, y: f64) -> Point {
        Point::new(x, y)
    }

    #[test]
    fn line_without_a_subpath_starts_one_at_its_end() {
        let mut path = Path::new();
        path.line_to(3.0, 4.0);
        assert_eq!(
            segments(&path),
            [
                Segment::Move(point(3.0, 4.0)),
                Segment::Line(point(3.0, 4.0))
            ]
        );
    }

    #[test]
    fn move_alone_draws_nothing_until_a_segment_follows() {
        let mut path = Path::new();
        path.move_to(1.0, 1.0);
        path.move_to(2.0, 2.0);
        assert!(path.is_empty());
        assert_eq!(path.current_point(), Some(point(2.0, 2.0)));
        path.line_to(5.0, 2.0);
        assert_eq!(
            segments(&path),
            [
                Segment::Move(point(2.0, 2.0)),
                Segment::Line(point(5.0, 2.0))
            ]
        );
    }

    #[test]
    fn close_restarts_at_the_subpath_start() {
        let mut path = Path::new();
        path.move_to(1.0, 1.0);
        path.line_to(4.0, 1.0);
        path.line_to(4.0, 4.0);
        path.close();
        assert_eq!(path.current_point(), Some(point(1.0, 1.0)));
        path.line_to(0.0, 9.0);
        assert_eq!(
            segments(&path)[3..],
            [
                Segment::Close,
                Segment::Move(point(1.0, 1.0)),
                Segment::Line(point(0.0, 9.0))
            ]
        );
    }

    #[test]
    fn non_finite_arguments_are_ignored() {
        let mut path = Path::new();
        path.move_to(f64::NAN, 0.0);
        path.line_to(f64::INFINITY, 0.0);
        path.quad_to(0.0, 0.0, f64::NAN, 1.0);
        path.cubic_to(0.0, 0.0, 1.0, 1.0, 2.0, f64::NEG_INFINITY);
        path.rect(0.0, 0.0, f64::NAN, 1.0);
        assert_eq!(path.arc(0.0, 0.0, f64::INFINITY, 0.0, 1.0, false), Ok(()));
        assert_eq!(path.arc(0.0, 0.0, -1.0, f64::NAN, 1.0, false), Ok(()));
        assert_eq!(path.arc_to(0.0, 0.0, 1.0, f64::NAN, -1.0), Ok(()));
        assert_eq!(
            path.round_rect(0.0, 0.0, 10.0, 10.0, &[CornerRadius::circular(f64::NAN)]),
            Ok(())
        );
        assert!(path.is_empty());
        assert_eq!(path.current_point(), None);
    }

    #[test]
    fn rect_closes_and_leaves_the_cursor_at_its_origin() {
        let mut path = Path::new();
        path.rect(1.0, 2.0, 3.0, 4.0);
        assert_eq!(
            segments(&path),
            [
                Segment::Move(point(1.0, 2.0)),
                Segment::Line(point(4.0, 2.0)),
                Segment::Line(point(4.0, 6.0)),
                Segment::Line(point(1.0, 6.0)),
                Segment::Close,
            ]
        );
        assert_eq!(path.current_point(), Some(point(1.0, 2.0)));
    }

    #[test]
    fn negative_radii_are_errors() {
        let mut path = Path::new();
        assert_eq!(
            path.arc(0.0, 0.0, -1.0, 0.0, 1.0, false),
            Err(PathError::NegativeRadius)
        );
        assert_eq!(
            path.ellipse(0.0, 0.0, 1.0, -1.0, 0.0, 0.0, 1.0, false),
            Err(PathError::NegativeRadius)
        );
        assert_eq!(
            path.round_rect(0.0, 0.0, 1.0, 1.0, &[CornerRadius::new(1.0, -1.0)]),
            Err(PathError::NegativeRadius)
        );
        assert_eq!(
            path.round_rect(0.0, 0.0, 1.0, 1.0, &[]),
            Err(PathError::RadiiCount(0))
        );
        assert_eq!(
            path.round_rect(0.0, 0.0, 1.0, 1.0, &[CornerRadius::circular(1.0); 5]),
            Err(PathError::RadiiCount(5))
        );
        assert!(path.is_empty());
        assert_eq!(
            path.arc_to(5.0, 5.0, 6.0, 6.0, -1.0),
            Err(PathError::NegativeRadius)
        );
        assert_eq!(segments(&path), [Segment::Move(point(5.0, 5.0))]);
    }

    #[test]
    fn segments_survive_truncated_storage() {
        let path = Path {
            verbs: vec![Verb::Cubic],
            points: vec![point(0.0, 0.0)],
            cursor: Cursor::Empty,
        };
        assert_eq!(path.segments().count(), 0);
    }
}
