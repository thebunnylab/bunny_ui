use crate::render::web::vector::flatten::{Chord, LineSink};
use crate::render::web::vector::geometry::Point;
use crate::render::web::vector::stroke::dash::{Dash, Piece, Walk};
use crate::render::web::vector::stroke::outline::Outliner;
use crate::render::web::vector::stroke::{Vertex, ZeroLength, same};

const MAX_DASHES: f64 = 1e6;

/// How much longer than its chord a circular arc is that turns from `start` to `end`.
fn arc_factor(start: Point, end: Point) -> f64 {
    let half = start.dot(end).clamp(-1.0, 1.0).acos() / 2.0;
    if half < 1e-4 {
        1.0 + half * half / 6.0
    } else {
        half / half.sin()
    }
}

/// Gathers each flattened subpath, prunes zero-length segments and hands it to the outliner.
pub(crate) struct Collector<'s, 'o> {
    outliner: Outliner<'o>,
    dash: Option<&'s Dash>,
    zero_length: ZeroLength,
    vertices: Vec<Vertex>,
    segments: usize,
    piece: Piece,
    first: Piece,
}

impl LineSink for Collector<'_, '_> {
    fn move_to(&mut self, point: Point) {
        self.finish(false);
        self.vertices.push(Vertex::corner(point));
    }

    fn line_to(&mut self, point: Point, chord: Chord) {
        self.segments += 1;
        let Some(last) = self.vertices.last_mut() else {
            self.vertices.push(Vertex::corner(point));
            return;
        };
        if same(last.point, point) {
            last.smooth &= chord.smooth;
            if !chord.smooth && chord.arriving.is_some() {
                last.arriving = chord.arriving;
            }
            return;
        }
        if chord.leaving.is_some() {
            last.leaving = chord.leaving;
        }
        let leaving = if chord.smooth { chord.arriving } else { None };
        self.vertices.push(Vertex {
            point,
            smooth: chord.smooth,
            arriving: chord.arriving,
            leaving,
        });
    }

    fn close(&mut self) {
        self.finish(true);
    }
}

impl<'s, 'o> Collector<'s, 'o> {
    pub(crate) fn new(
        outliner: Outliner<'o>,
        dash: Option<&'s Dash>,
        zero_length: ZeroLength,
    ) -> Self {
        Self {
            outliner,
            dash: dash.filter(|dash| !dash.is_solid()),
            zero_length,
            vertices: Vec::new(),
            segments: 0,
            piece: Piece::default(),
            first: Piece::default(),
        }
    }

    pub(crate) fn finish(&mut self, closed: bool) {
        if closed
            && self.vertices.len() > 1
            && let Some(last) = self.vertices.last().copied()
            && same(self.vertices[0].point, last.point)
        {
            self.vertices.pop();
            self.vertices[0].arriving = last.arriving;
        }
        if let Some(first) = self.vertices.first_mut() {
            first.smooth = false;
        }
        match self.vertices.len() {
            0 => {}
            1 => {
                if self.zero_length == ZeroLength::Caps && (self.segments > 0 || closed) {
                    self.outliner
                        .dot(self.vertices[0].point, Point::new(1.0, 0.0));
                }
            }
            _ => match self.dash {
                Some(dash) if self.dash_count(dash, closed) <= MAX_DASHES => {
                    self.dashed(dash, closed);
                }
                _ if closed => self.outliner.closed(&self.vertices),
                _ => self.outliner.open(&self.vertices),
            },
        }
        self.vertices.clear();
        self.segments = 0;
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "the interval count only bounds the work"
    )]
    fn dash_count(&self, dash: &Dash, closed: bool) -> f64 {
        let open: f64 = self
            .vertices
            .windows(2)
            .map(|pair| pair[0].point.distance(pair[1].point))
            .sum();
        let closing = match (closed, self.vertices.first(), self.vertices.last()) {
            (true, Some(first), Some(last)) => last.point.distance(first.point),
            _ => 0.0,
        };
        let periods = (open + closing) / dash.intervals().iter().sum::<f64>() + 1.0;
        let count = periods * dash.intervals().len() as f64;
        if count.is_nan() { f64::INFINITY } else { count }
    }

    fn dashed(&mut self, dash: &Dash, closed: bool) {
        let mut walk = dash.walk();
        let count = self.vertices.len();
        let segments = if closed { count } else { count - 1 };
        self.piece.clear();
        self.first.clear();
        let mut wrapping = closed && walk.is_on() && walk.remaining() > 0.0;
        if walk.is_on() {
            let start = self.vertices[0];
            self.piece.push(Vertex {
                arriving: None,
                ..start
            });
        }
        for index in 0..segments {
            let from = self.vertices[index];
            let to = self.vertices[(index + 1) % count];
            self.dash_segment(&mut walk, from, to, &mut wrapping);
        }
        let tail = walk.is_on() && !self.piece.is_empty();
        if closed && wrapping && tail {
            self.outliner.closed(&self.vertices);
        } else if closed && !self.first.is_empty() {
            if tail {
                self.piece
                    .vertices
                    .extend_from_slice(&self.first.vertices[1..]);
            } else {
                std::mem::swap(&mut self.piece, &mut self.first);
            }
            self.outliner.open(&self.piece.vertices);
        } else if tail && self.piece.len() > 1 {
            self.outliner.open(&self.piece.vertices);
        }
        self.piece.clear();
        self.first.clear();
    }

    fn dash_segment(&mut self, walk: &mut Walk<'_>, from: Vertex, to: Vertex, wrapping: &mut bool) {
        let Some(chord) = (to.point - from.point).normalized() else {
            return;
        };
        let start = from.leaving.unwrap_or(chord);
        let end = to.arriving.unwrap_or(chord);
        let length = from.point.distance(to.point) * arc_factor(start, end);
        let along = |fraction: f64| {
            (start * (1.0 - fraction) + end * fraction)
                .normalized()
                .unwrap_or(chord)
        };
        let mut travelled = 0.0;
        loop {
            let left = length - travelled;
            if walk.remaining() > left {
                walk.travel(left);
                if walk.is_on() {
                    self.piece.push(to);
                }
                return;
            }
            travelled += walk.remaining();
            let fraction = (travelled / length).min(1.0);
            let at = from.point.lerp(to.point, fraction);
            let direction = along(fraction);
            if walk.is_on() {
                self.piece.push(Vertex {
                    arriving: Some(direction),
                    ..Vertex::corner(at)
                });
                self.end_piece(direction, wrapping);
            }
            walk.advance();
            if walk.is_on() {
                let leaving = if fraction >= 1.0 {
                    to.leaving
                } else {
                    Some(direction)
                };
                self.piece.push(Vertex {
                    leaving,
                    ..Vertex::corner(at)
                });
            }
        }
    }

    fn end_piece(&mut self, along: Point, wrapping: &mut bool) {
        if std::mem::take(wrapping) && self.piece.len() > 1 {
            std::mem::swap(&mut self.piece, &mut self.first);
        } else if let [single] = *self.piece.vertices {
            self.outliner.dot(single.point, along);
        } else {
            self.outliner.open(&self.piece.vertices);
        }
        self.piece.clear();
    }
}
