//! CoreGraphics' glyph dilation, as `CGGlyphBitmapCreateWithPathAndDilation` runs it.
//!
//! The outline first turns to one orientation (the whole path reversed when its signed area
//! is positive). Each quadratic then becomes a cubic, each cubic splits where x and then y
//! turn, and every monotonic piece moves by the corner of the dilation box its direction
//! picks, joined to the piece before by a straight line. The rasterizer flattens the cubics
//! by halving them until both second differences are small on both axes.
//!
//! The arithmetic follows CoreGraphics to the bit where it decides anything: current points
//! held as `f32` and the cubic's first control in `f32`.
//!
//! The joins of an inner corner cross each other. CoreGraphics counts the loop between them
//! once, so the polygon loses it at the crossing before the rasterizer sums signed areas.

use crate::render::web::vector::geometry::Point;

const EDGE: f64 = 1.0e-10;
const NEARLY_ONE: f64 = 0.999_999_999_9;
const FLATNESS: f64 = 0.071_111_111_111_111_11;
const DEEPEST: u32 = 22;
/// The most points a join's loop runs through, and twice the most area it holds, in pixels.
const LONGEST_LOOP: usize = 38;
const WIDEST_LOOP: f64 = 8.0;
/// Twice the most area a join's loop holds when it winds against its contour, in squares of the
/// dilation.
const WIDEST_BACKWARD: f64 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Element {
    Move(Point),
    Line(Point),
    Quad(Point, Point),
    Cubic(Point, Point, Point),
    Close,
}

impl Element {
    fn end(self) -> Option<Point> {
        match self {
            Self::Move(to) | Self::Line(to) | Self::Quad(_, to) | Self::Cubic(_, _, to) => Some(to),
            Self::Close => None,
        }
    }

    pub fn map(self, place: impl Fn(Point) -> Point) -> Self {
        match self {
            Self::Move(to) => Self::Move(place(to)),
            Self::Line(to) => Self::Line(place(to)),
            Self::Quad(control, to) => Self::Quad(place(control), place(to)),
            Self::Cubic(first, second, to) => Self::Cubic(place(first), place(second), place(to)),
            Self::Close => Self::Close,
        }
    }
}

fn fma(a: f64, b: f64, c: f64) -> f64 {
    a.mul_add(b, c)
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "CoreGraphics keeps these in floats"
)]
fn single(value: f64) -> f64 {
    f64::from(value as f32)
}

/// The path dilated by `dilation` on each side across and twice that upward, y up.
pub fn dilate(path: &[Element], dilation: f32) -> Vec<Element> {
    let reversed;
    let path = if area(path) > 0.0 {
        reversed = reverse(path);
        &reversed
    } else {
        path
    };
    let mut dilator = Dilator::new(f64::from(dilation));
    for element in path {
        match *element {
            Element::Move(to) => dilator.move_to(to),
            Element::Line(to) => dilator.line(to),
            Element::Quad(control, to) => dilator.quad(control, to),
            Element::Cubic(first, second, to) => {
                let from = dilator.current();
                dilator.cubic(from, first, second, to);
            }
            Element::Close => dilator.close(),
        }
    }
    dilator.close();
    dilator.out
}

fn area(path: &[Element]) -> f64 {
    let trapezoid = |from: Point, to: Point| (to.x - from.x) * (from.y + to.y) * 0.5;
    let mut total = 0.0;
    let (mut start, mut current) = (Point::ZERO, Point::ZERO);
    let mut open = false;
    for element in path {
        match *element {
            Element::Move(to) => {
                if open {
                    total += trapezoid(current, start);
                }
                (start, current, open) = (to, to, false);
            }
            Element::Line(to) => {
                total += trapezoid(current, to);
                (current, open) = (to, true);
            }
            Element::Quad(control, to) => {
                let first = Point::new(
                    fma(control.x, 2.0, current.x) / 3.0,
                    fma(control.y, 2.0, current.y) / 3.0,
                );
                let second = Point::new(
                    fma(control.x, 2.0, to.x) / 3.0,
                    fma(control.y, 2.0, to.y) / 3.0,
                );
                total += cubic_area(current, first, second, to);
                (current, open) = (to, true);
            }
            Element::Cubic(first, second, to) => {
                total += cubic_area(current, first, second, to);
                (current, open) = (to, true);
            }
            Element::Close => {
                total += trapezoid(current, start);
                (current, open) = (start, false);
            }
        }
    }
    if open {
        total += trapezoid(current, start);
    }
    total
}

fn cubic_area(p0: Point, p1: Point, p2: Point, p3: Point) -> f64 {
    let mut extra = 0.0;
    if p0 == p1 && (p0 == p2 || p2 == p3) {
        extra = (p3.x - p0.x) * (p0.y + p3.y) * 0.5;
    } else if p0 != p1 && p1 == p3 && p2 == p3 {
        return (p3.x - p0.x) * (p0.y + p3.y) * 0.5;
    }
    let late = fma(p1.y, 3.0, fma(p3.y, 10.0, p2.y * 6.0)) + p0.y;
    let early = fma(p2.y, 3.0, fma(p0.y, 10.0, p1.y * 6.0)) + p3.y;
    let mut sum = fma(p3.x, late, -(early * p0.x));
    sum = fma(p1.x * 3.0, (p0.y * 2.0 - p2.y) - p3.y, sum);
    sum = fma(p2.x * -3.0, (p3.y * 2.0 - p1.y) - p0.y, sum);
    extra + sum / 20.0
}

/// Every contour run backward from where its last segment ended; the edge that closed it
/// stays implicit.
fn reverse(path: &[Element]) -> Vec<Element> {
    let mut out = Vec::with_capacity(path.len());
    let mut index = 0;
    while index < path.len() {
        let Element::Move(start) = path[index] else {
            index += 1;
            continue;
        };
        let mut end = index + 1;
        while end < path.len() && !matches!(path[end], Element::Move(_)) {
            end += 1;
        }
        let mut from = start;
        let mut segments = Vec::with_capacity(end - index);
        for element in &path[index + 1..end] {
            if let Some(to) = element.end() {
                segments.push((*element, from));
                from = to;
            }
        }
        out.push(Element::Move(from));
        for (element, from) in segments.into_iter().rev() {
            out.push(match element {
                Element::Quad(control, _) => Element::Quad(control, from),
                Element::Cubic(first, second, _) => Element::Cubic(second, first, from),
                _ => Element::Line(from),
            });
        }
        out.push(Element::Close);
        index = end;
    }
    out
}

struct Dilator {
    across: f64,
    up: f64,
    current: (f64, f64),
    start: (f64, f64),
    fresh: bool,
    out: Vec<Element>,
}

impl Dilator {
    fn new(dilation: f64) -> Self {
        let dilation = single(dilation);
        Self {
            across: dilation,
            up: dilation,
            current: (0.0, 0.0),
            start: (0.0, 0.0),
            fresh: true,
            out: Vec::new(),
        }
    }

    const fn current(&self) -> Point {
        Point::new(self.current.0, self.current.1)
    }

    fn move_to(&mut self, to: Point) {
        if !self.fresh {
            self.close();
        }
        self.current = (single(to.x), single(to.y));
        self.start = self.current;
    }

    fn corner(&self, to: Point) -> (f64, f64) {
        let dx = single(to.x - self.current.0);
        let dy = single(to.y - self.current.1);
        let x = if dy < 0.0 {
            -self.across
        } else if dy > 0.0 {
            self.across
        } else {
            0.0
        };
        let y = if dx < 0.0 {
            self.up
        } else if dx > 0.0 {
            -self.up
        } else {
            0.0
        };
        (x, y)
    }

    fn join(&mut self, (x, y): (f64, f64)) {
        let at = Point::new(
            single(self.current.0 + x),
            single(single(self.current.1 + y) + self.up),
        );
        self.out.push(if self.fresh {
            Element::Move(at)
        } else {
            Element::Line(at)
        });
        self.fresh = false;
    }

    fn line(&mut self, to: Point) {
        let corner = self.corner(to);
        self.join(corner);
        self.out.push(Element::Line(Point::new(
            to.x + corner.0,
            (to.y + corner.1) + self.up,
        )));
        self.current = (single(to.x), single(to.y));
    }

    fn close(&mut self) {
        if self.fresh {
            return;
        }
        self.line(Point::new(self.start.0, self.start.1));
        self.out.push(Element::Close);
        self.fresh = true;
    }

    fn quad(&mut self, control: Point, to: Point) {
        let twice_x = single((control.x + control.x) / 3.0);
        let twice_y = single((control.y + control.y) / 3.0);
        let first = Point::new(
            single(single(self.current.0 / 3.0) + twice_x),
            single(single(self.current.1 / 3.0) + twice_y),
        );
        let second = Point::new(to.x / 3.0 + twice_x, to.y / 3.0 + twice_y);
        let from = self.current();
        self.cubic(from, first, second, to);
    }

    fn cubic(&mut self, from: Point, first: Point, second: Point, to: Point) {
        let turns = turns(from.x, first.x, second.x, to.x);
        self.split(turns, [from, first, second, to], Self::cubic_across);
    }

    fn cubic_across(&mut self, first: Point, second: Point, to: Point) {
        let from = self.current();
        let turns = turns(from.y, first.y, second.y, to.y);
        self.split(turns, [from, first, second, to], Self::monotonic);
    }

    fn split(
        &mut self,
        turns: Option<(f64, Option<f64>)>,
        [p0, p1, p2, p3]: [Point; 4],
        then: fn(&mut Self, Point, Point, Point),
    ) {
        let Some((t, later)) = turns else {
            then(self, p1, p2, p3);
            return;
        };
        let (a1, a2, a3) = head([p0, p1, p2, p3], t);
        let (b1, b2) = tail([p1, p2, p3], 1.0 - t);
        then(self, a1, a2, a3);
        let Some(later) = later else {
            then(self, b1, b2, p3);
            return;
        };
        let u = (later - t) / (1.0 - t);
        let (c1, c2, c3) = head([a3, b1, b2, p3], u);
        let (e1, e2) = tail([b1, b2, p3], 1.0 - u);
        then(self, c1, c2, c3);
        then(self, e1, e2, p3);
    }

    fn monotonic(&mut self, first: Point, second: Point, to: Point) {
        let corner = self.corner(to);
        self.join(corner);
        let moved = |point: Point| Point::new(point.x + corner.0, (point.y + corner.1) + self.up);
        self.out
            .push(Element::Cubic(moved(first), moved(second), moved(to)));
        self.current = (single(to.x), single(to.y));
    }
}

/// Where a cubic's coordinate turns: the first cut and, when there is one, the second.
fn turns(v0: f64, v1: f64, v2: f64, v3: f64) -> Option<(f64, Option<f64>)> {
    let discriminant = fma(v3, v0 - v1, fma(v2, v2 - v0, v1 * (v1 - v2)));
    if discriminant < 0.0 {
        return None;
    }
    let a = fma(v1 - v2, 3.0, v3 - v0);
    let b = fma(v1, -2.0, v2 + v0);
    let (low, high) = if a == 0.0 {
        if b == 0.0 {
            return None;
        }
        ((0.5 * (v0 - v1)) / b, 2.0)
    } else if b == 0.0 && discriminant == 0.0 {
        (0.0, 0.0)
    } else {
        let sign = if b < 0.0 { -1.0 } else { 1.0 };
        let q = -b - sign * discriminant.sqrt();
        let (r1, r2) = (q / a, (v1 - v0) / q);
        (if r1 < r2 { r1 } else { r2 }, if r1 > r2 { r1 } else { r2 })
    };
    let (first, second) = if low < EDGE { (high, 2.0) } else { (low, high) };
    if first < EDGE || first > NEARLY_ONE {
        return None;
    }
    Some((first, (1.0 - second >= EDGE).then_some(second)))
}

fn head([p0, p1, p2, p3]: [Point; 4], t: f64) -> (Point, Point, Point) {
    let axis = |v0: f64, v1: f64, v2: f64, v3: f64| {
        let rise = v1 - v0;
        let bend = v2 + fma(v1, -2.0, v0);
        let first = fma(rise, t, v0);
        let second = fma(fma(rise, 2.0, bend * t), t, v0);
        let mut third = (fma(v2 - v1, -3.0, v3) - v0) * t;
        third = t * fma(bend, 3.0, third);
        (first, second, fma(fma(rise, 3.0, third), t, v0))
    };
    let (x1, x2, x3) = axis(p0.x, p1.x, p2.x, p3.x);
    let (y1, y2, y3) = axis(p0.y, p1.y, p2.y, p3.y);
    (Point::new(x1, y1), Point::new(x2, y2), Point::new(x3, y3))
}

fn tail([p1, p2, p3]: [Point; 3], s: f64) -> (Point, Point) {
    let axis = |v1: f64, v2: f64, v3: f64| {
        let last = v3 - v2;
        let first = fma(fma(last, -2.0, (v1 + fma(v2, -2.0, v3)) * s), s, v3);
        (first, v3 - last * s)
    };
    let (x1, x2) = axis(p1.x, p2.x, p3.x);
    let (y1, y2) = axis(p1.y, p2.y, p3.y);
    (Point::new(x1, y1), Point::new(x2, y2))
}

/// The contours as polygons, curves halved as CoreGraphics' rasterizer halves them, on the
/// coordinates it receives as floats.
pub fn flatten(path: &[Element]) -> Vec<Vec<Point>> {
    let float = |point: Point| Point::new(single(point.x), single(point.y));
    let mut contours: Vec<Vec<Point>> = Vec::new();
    let mut current = Point::ZERO;
    for element in path {
        match element.map(float) {
            Element::Move(to) => {
                contours.push(vec![to]);
                current = to;
            }
            Element::Line(to) => {
                if let Some(contour) = contours.last_mut() {
                    contour.push(to);
                }
                current = to;
            }
            Element::Quad(control, to) => {
                if let Some(contour) = contours.last_mut() {
                    halve_quad(contour, current, control, to);
                }
                current = to;
            }
            Element::Cubic(first, second, to) => {
                if let Some(contour) = contours.last_mut() {
                    halve_cubic(contour, [current, first, second, to]);
                }
                current = to;
            }
            Element::Close => {}
        }
    }
    contours
}

/// The contours without the small loops they make where they cross themselves, each cut at its
/// crossing.
pub fn uncross(mut contours: Vec<Vec<Point>>, dilation: f32) -> Vec<Vec<Point>> {
    let backward = WIDEST_BACKWARD * f64::from(dilation) * f64::from(dilation);
    for contour in &mut contours {
        contour.dedup();
        while contour.len() > 1 && contour.first() == contour.last() {
            contour.pop();
        }
        let mut index = 0;
        while index < contour.len() {
            if !cut_loop(contour, index, backward) {
                index += 1;
            }
        }
    }
    contours
}

/// Cuts the longest small loop that starts on the edge from point `index`, when there is one: it
/// holds less than the rest of the contour and, where it winds the other way, no more than
/// `backward`. A wider one is a hole the outline draws, as San Francisco's `e` draws its eye.
fn cut_loop(contour: &mut Vec<Point>, index: usize, backward: f64) -> bool {
    let count = contour.len();
    if count < 4 {
        return false;
    }
    let at = |step: usize| contour[(index + step) % count];
    let (from, to) = (at(0), at(1));
    let along = to - from;
    for length in (2..=LONGEST_LOOP.min(count - 2)).rev() {
        let (start, end) = (at(length), at(length + 1));
        if start.x.min(end.x) > from.x.max(to.x)
            || start.x.max(end.x) < from.x.min(to.x)
            || start.y.min(end.y) > from.y.max(to.y)
            || start.y.max(end.y) < from.y.min(to.y)
        {
            continue;
        }
        let other = end - start;
        let slant = along.cross(other);
        if slant == 0.0 {
            continue;
        }
        let (t, u) = (
            (start - from).cross(other) / slant,
            (start - from).cross(along) / slant,
        );
        if !(t > 0.0 && t < 1.0 && u > 0.0 && u < 1.0) {
            continue;
        }
        let crossing = Point::new(from.x + along.x * t, from.y + along.y * t);
        let mut area = 0.0;
        let mut last = Point::ZERO;
        for point in (1..=length).map(|step| at(step) - crossing) {
            area += last.cross(point);
            last = point;
        }
        let whole: f64 = (0..count)
            .map(|step| (at(step) - crossing).cross(at(step + 1) - crossing))
            .sum();
        let rest = whole - area;
        let widest = if area * rest < 0.0 { backward } else { WIDEST_LOOP };
        if area.abs() > widest.min(rest.abs()) {
            continue;
        }
        let past = index + length + 1;
        contour.splice(index + 1..past.min(count), [crossing]);
        contour.drain(..past.saturating_sub(count));
        return true;
    }
    false
}

fn flat(from: Point, control: Point, to: Point, limit: f64) -> bool {
    let (x, y) = (
        from.x + to.x - 2.0 * control.x,
        from.y + to.y - 2.0 * control.y,
    );
    x * x <= limit && y * y <= limit
}

fn halve_cubic(contour: &mut Vec<Point>, curve: [Point; 4]) {
    let mut pending = vec![(curve, 0)];
    while let Some(([p0, p1, p2, p3], depth)) = pending.pop() {
        if depth > DEEPEST || (flat(p0, p1, p2, FLATNESS) && flat(p1, p2, p3, FLATNESS)) {
            contour.push(p3);
            continue;
        }
        let half = |a: Point, b: Point| Point::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
        let (a, b, c) = (half(p0, p1), half(p1, p2), half(p2, p3));
        let (d, e) = (half(a, b), half(b, c));
        let middle = half(d, e);
        pending.push(([middle, e, c, p3], depth + 1));
        pending.push(([p0, a, d, middle], depth + 1));
    }
}

/// Quadratics, which only unhinted glyphs keep, halve until their second difference is at
/// most 0.8 on both axes.
fn halve_quad(contour: &mut Vec<Point>, from: Point, control: Point, to: Point) {
    let mut pending = vec![(from, control, to, 0)];
    while let Some((p0, p1, p2, depth)) = pending.pop() {
        if depth > DEEPEST || flat(p0, p1, p2, 0.64) {
            contour.push(p2);
            continue;
        }
        let half = |a: Point, b: Point| Point::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
        let (a, b) = (half(p0, p1), half(p1, p2));
        let middle = half(a, b);
        pending.push((middle, b, p2, depth + 1));
        pending.push((p0, a, middle, depth + 1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contour(points: &[(f64, f64)]) -> Vec<Point> {
        points.iter().map(|&(x, y)| Point::new(x, y)).collect()
    }

    fn area(contour: &[Point]) -> f64 {
        let next = contour.iter().cycle().skip(1);
        contour
            .iter()
            .zip(next)
            .map(|(from, to)| from.cross(*to))
            .sum::<f64>()
            * 0.5
    }

    #[test]
    fn an_inner_corners_crossed_joins_are_cut_at_the_crossing() {
        let crossed = contour(&[
            (0.0, 0.0),
            (4.0, 0.0),
            (4.0, 2.2),
            (1.8, 2.2),
            (2.0, 2.0),
            (2.0, 4.0),
            (0.0, 4.0),
        ]);
        let cut = uncross(vec![crossed.clone()], 0.1).remove(0);
        assert_eq!(cut.len(), 6);
        assert!(cut.contains(&Point::new(2.0, 2.2)));
        assert!((area(&crossed) - area(&cut)).abs() > 0.01);
        assert!((area(&cut) - (2.0 * 4.0 + 2.0 * 2.2)).abs() < 1.0e-12);
    }

    #[test]
    fn a_small_counter_keeps_its_eye_and_loses_the_loop() {
        let eye = contour(&[(0.0, 0.0), (0.1, -0.1), (0.1, 1.0), (1.0, 1.0), (1.0, 0.0)]);
        let cut = uncross(vec![eye], 0.1).remove(0);
        assert!((area(&cut).abs() - 0.9).abs() < 1.0e-12);
    }

    #[test]
    fn a_loop_wound_the_other_way_stays_a_hole() {
        let holed = contour(&[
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
        ]);
        assert_eq!(uncross(vec![holed.clone()], 0.1), vec![holed]);
    }

    #[test]
    fn an_outline_that_never_crosses_itself_stays_as_it_is() {
        let square = contour(&[(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)]);
        assert_eq!(uncross(vec![square.clone()], 0.1), vec![square]);
    }
}
