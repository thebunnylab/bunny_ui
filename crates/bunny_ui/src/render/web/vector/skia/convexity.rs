use super::geometry::SkiaPoint;
use super::path::{SkiaPath, SkiaVerb};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    Unknown,
    Left,
    Right,
    Straight,
    Backwards,
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Unknown,
    Clockwise,
    CounterClockwise,
}

#[derive(Debug)]
struct Convexicator {
    first_point: SkiaPoint,
    first_vector: SkiaPoint,
    last_point: SkiaPoint,
    last_vector: SkiaPoint,
    expected: Turn,
    direction: Direction,
    reversals: u32,
}

const fn sub(a: SkiaPoint, b: SkiaPoint) -> SkiaPoint {
    SkiaPoint::new(a.x - b.x, a.y - b.y)
}

impl Convexicator {
    const fn new() -> Self {
        Self {
            first_point: SkiaPoint::new(0.0, 0.0),
            first_vector: SkiaPoint::new(0.0, 0.0),
            last_point: SkiaPoint::new(0.0, 0.0),
            last_vector: SkiaPoint::new(0.0, 0.0),
            expected: Turn::Invalid,
            direction: Direction::Unknown,
            reversals: 0,
        }
    }

    const fn set_move(&mut self, point: SkiaPoint) {
        self.first_point = point;
        self.last_point = point;
        self.expected = Turn::Invalid;
    }

    fn add_point(&mut self, point: SkiaPoint) -> bool {
        if self.last_point == point {
            return true;
        }
        if self.first_point == self.last_point
            && self.expected == Turn::Invalid
            && self.last_vector.x == 0.0
            && self.last_vector.y == 0.0
        {
            self.last_vector = sub(point, self.last_point);
            self.first_vector = self.last_vector;
        } else if !self.add_vector(sub(point, self.last_point)) {
            return false;
        }
        self.last_point = point;
        true
    }

    fn close(&mut self) -> bool {
        self.add_point(self.first_point) && self.add_vector(self.first_vector)
    }

    fn turn(&self, vector: SkiaPoint) -> Turn {
        let cross = self.last_vector.x * vector.y - self.last_vector.y * vector.x;
        if !cross.is_finite() {
            return Turn::Unknown;
        }
        if cross == 0.0 {
            let dot = self.last_vector.x * vector.x + self.last_vector.y * vector.y;
            return if dot < 0.0 {
                Turn::Backwards
            } else {
                Turn::Straight
            };
        }
        if cross > 0.0 { Turn::Right } else { Turn::Left }
    }

    fn add_vector(&mut self, vector: SkiaPoint) -> bool {
        match self.turn(vector) {
            turn @ (Turn::Left | Turn::Right) => {
                if self.expected == Turn::Invalid {
                    self.expected = turn;
                    self.direction = if turn == Turn::Right {
                        Direction::Clockwise
                    } else {
                        Direction::CounterClockwise
                    };
                } else if turn != self.expected {
                    self.direction = Direction::Unknown;
                    return false;
                }
                self.last_vector = vector;
                true
            }
            Turn::Straight => true,
            Turn::Backwards => {
                self.last_vector = vector;
                self.reversals += 1;
                self.reversals < 3
            }
            Turn::Unknown | Turn::Invalid => false,
        }
    }
}

fn concave_by_sign(points: &[SkiaPoint]) -> bool {
    if points.len() <= 3 {
        return false;
    }
    let sign = |v: f32| i32::from(v < 0.0);
    let mut current = points[0];
    let mut dxes = 0;
    let mut dyes = 0;
    let mut last_sx = 2;
    let mut last_sy = 2;
    let mut visit = |point: SkiaPoint, current: &mut SkiaPoint| {
        let vector = sub(point, *current);
        if vector.x != 0.0 || vector.y != 0.0 {
            if !vector.x.is_finite() || !vector.y.is_finite() {
                return true;
            }
            let (sx, sy) = (sign(vector.x), sign(vector.y));
            dxes += i32::from(sx != last_sx);
            dyes += i32::from(sy != last_sy);
            if dxes > 3 || dyes > 3 {
                return true;
            }
            last_sx = sx;
            last_sy = sy;
        }
        *current = point;
        false
    };
    for &point in &points[1..] {
        if visit(point, &mut current) {
            return true;
        }
    }
    visit(points[0], &mut current)
}

/// `SkPathPriv::ComputeConvexity`: a single contour that always turns the same way.
pub(crate) fn is_convex(path: &SkiaPath) -> bool {
    let mut verbs = path.verbs.as_slice();
    while let Some(SkiaVerb::Move(_)) = verbs.last() {
        verbs = &verbs[..verbs.len() - 1];
    }
    if verbs.is_empty() {
        return true;
    }
    let trimmed = SkiaPath {
        verbs: verbs.to_vec(),
        ..SkiaPath::default()
    };
    let points: Vec<SkiaPoint> = trimmed.points().collect();
    if concave_by_sign(&points) {
        return false;
    }
    let mut contours = 0;
    let mut needs_close = false;
    let mut state = Convexicator::new();
    for verb in verbs {
        if contours == 0 {
            if let SkiaVerb::Move(point) = verb {
                state.set_move(*point);
            } else {
                contours += 1;
                needs_close = true;
            }
        }
        if contours == 1 {
            match *verb {
                SkiaVerb::Close | SkiaVerb::Move(_) => {
                    if !state.close() {
                        return false;
                    }
                    needs_close = false;
                    contours += 1;
                }
                SkiaVerb::Line(p) => {
                    if !state.add_point(p) {
                        return false;
                    }
                }
                SkiaVerb::Quad(a, b) | SkiaVerb::Conic(a, b, _) => {
                    if !state.add_point(a) || !state.add_point(b) {
                        return false;
                    }
                }
                SkiaVerb::Cubic(a, b, c) => {
                    if !state.add_point(a) || !state.add_point(b) || !state.add_point(c) {
                        return false;
                    }
                }
            }
        } else if contours > 1 && !matches!(verb, SkiaVerb::Move(_)) {
            return false;
        }
    }
    if needs_close && !state.close() {
        return false;
    }
    !(state.direction == Direction::Unknown && state.reversals >= 3)
}
