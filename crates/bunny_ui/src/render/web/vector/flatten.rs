use crate::render::web::vector::curve;
use crate::render::web::vector::geometry::Point;
use crate::render::web::vector::path::{Path, Segment};
use crate::render::web::vector::transform::Transform;

/// How a chord sits on its curve: the curve's directions where the chord leaves and arrives,
/// and whether the chord ends inside the curve rather than at a corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Chord {
    pub(crate) leaving: Option<Point>,
    pub(crate) arriving: Option<Point>,
    pub(crate) smooth: bool,
}

impl Chord {
    pub(crate) const STRAIGHT: Self = Self {
        leaving: None,
        arriving: None,
        smooth: false,
    };
}

/// Receives a flattened outline.
pub(crate) trait LineSink {
    fn move_to(&mut self, point: Point);
    fn line_to(&mut self, point: Point, chord: Chord);
    fn close(&mut self);
}

/// Maps `path` by `transform` and replaces curves by chords within `tolerance`.
///
/// Points that turn non-finite are dropped, so every subpath stays connected.
#[allow(
    clippy::cast_precision_loss,
    reason = "segment counts stay below curve::MAX_SEGMENTS"
)]
pub(crate) fn flatten<S: LineSink>(
    path: &Path,
    transform: Transform,
    tolerance: f64,
    sink: &mut S,
) {
    let mut pen = Pen { sink, last: None };
    for segment in path.segments() {
        match segment {
            Segment::Move(point) => pen.start(transform.apply(point)),
            Segment::Line(to) => pen.reach(transform.apply(to), Chord::STRAIGHT),
            Segment::Quad(control, to) => {
                let (control, to) = (transform.apply(control), transform.apply(to));
                if let Some(from) = pen.last
                    && control.is_finite()
                    && to.is_finite()
                {
                    let steps = curve::quad_segments(from, control, to, tolerance);
                    let tangent = |t: f64| curve::quad_tangent(from, control, to, t);
                    for step in 1..=steps {
                        let (start, t) =
                            ((step - 1) as f64 / steps as f64, step as f64 / steps as f64);
                        let point = if step == steps {
                            to
                        } else {
                            curve::quad_point(from, control, to, t)
                        };
                        let chord = Chord {
                            leaving: tangent(start),
                            arriving: tangent(t),
                            smooth: step < steps,
                        };
                        pen.reach(point, chord);
                    }
                } else {
                    pen.reach(to, Chord::STRAIGHT);
                }
            }
            Segment::Cubic(first, second, to) => {
                let [first, second, to] = [first, second, to].map(|point| transform.apply(point));
                if let Some(from) = pen.last
                    && first.is_finite()
                    && second.is_finite()
                    && to.is_finite()
                {
                    let steps = curve::cubic_segments(from, first, second, to, tolerance);
                    let tangent = |t: f64| curve::cubic_tangent(from, first, second, to, t);
                    for step in 1..=steps {
                        let (start, t) =
                            ((step - 1) as f64 / steps as f64, step as f64 / steps as f64);
                        let point = if step == steps {
                            to
                        } else {
                            curve::cubic_point(from, first, second, to, t)
                        };
                        let chord = Chord {
                            leaving: tangent(start),
                            arriving: tangent(t),
                            smooth: step < steps,
                        };
                        pen.reach(point, chord);
                    }
                } else {
                    pen.reach(to, Chord::STRAIGHT);
                }
            }
            Segment::Close => pen.close(),
        }
    }
}

struct Pen<'a, S> {
    sink: &'a mut S,
    last: Option<Point>,
}

impl<S: LineSink> Pen<'_, S> {
    fn start(&mut self, point: Point) {
        self.last = point.is_finite().then_some(point);
        if let Some(point) = self.last {
            self.sink.move_to(point);
        }
    }

    fn reach(&mut self, point: Point, chord: Chord) {
        if !point.is_finite() {
            return;
        }
        if self.last.is_some() {
            self.sink.line_to(point, chord);
        } else {
            self.sink.move_to(point);
        }
        self.last = Some(point);
    }

    fn close(&mut self) {
        if self.last.is_some() {
            self.sink.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder {
        events: Vec<(char, Point, bool)>,
    }

    impl LineSink for Recorder {
        fn move_to(&mut self, point: Point) {
            self.events.push(('M', point, false));
        }

        fn line_to(&mut self, point: Point, chord: Chord) {
            self.events.push(('L', point, chord.smooth));
        }

        fn close(&mut self) {
            self.events.push(('Z', Point::ZERO, false));
        }
    }

    #[test]
    fn curve_interiors_are_smooth_and_ends_are_corners() {
        let mut path = Path::new();
        path.move_to(0.0, 0.0);
        path.quad_to(50.0, 100.0, 100.0, 0.0);
        path.line_to(100.0, 50.0);
        let mut recorder = Recorder::default();
        flatten(&path, Transform::IDENTITY, 0.1, &mut recorder);
        let events = &recorder.events;
        assert!(events.len() > 4);
        assert_eq!(events[0].0, 'M');
        assert!(events[1..events.len() - 2].iter().all(|event| event.2));
        assert_eq!(
            events[events.len() - 2],
            ('L', Point::new(100.0, 0.0), false)
        );
        assert_eq!(
            events[events.len() - 1],
            ('L', Point::new(100.0, 50.0), false)
        );
    }

    #[test]
    fn chords_carry_the_curve_tangents() {
        let mut path = Path::new();
        path.move_to(0.0, 0.0);
        path.quad_to(10.0, 0.0, 10.0, 10.0);
        let mut chords = Chords::default();
        flatten(&path, Transform::IDENTITY, 0.01, &mut chords);
        let first = chords.0.first().expect("chords");
        let last = chords.0.last().expect("chords");
        assert_eq!(first.leaving, Some(Point::new(1.0, 0.0)));
        assert_eq!(last.arriving, Some(Point::new(0.0, 1.0)));
        assert!(!last.smooth);
    }

    #[derive(Default)]
    struct Chords(Vec<Chord>);

    impl LineSink for Chords {
        fn move_to(&mut self, _point: Point) {}

        fn line_to(&mut self, _point: Point, chord: Chord) {
            self.0.push(chord);
        }

        fn close(&mut self) {}
    }

    #[test]
    fn transform_applies_before_flattening() {
        let mut path = Path::new();
        path.move_to(0.0, 0.0);
        path.line_to(1.0, 1.0);
        let mut recorder = Recorder::default();
        flatten(&path, Transform::scale(10.0, 20.0), 0.1, &mut recorder);
        assert_eq!(recorder.events[1], ('L', Point::new(10.0, 20.0), false));
    }

    #[test]
    fn overflowing_points_are_dropped() {
        let mut path = Path::new();
        path.move_to(0.0, 0.0);
        path.line_to(1e300, 0.0);
        path.cubic_to(1e300, 1e300, 1.0, 1.0, 2.0, 2.0);
        path.line_to(3.0, 3.0);
        let mut recorder = Recorder::default();
        flatten(&path, Transform::scale(1e10, 1e10), 0.1, &mut recorder);
        assert!(recorder.events.iter().all(|event| event.1.is_finite()));
        assert_eq!(
            recorder.events.last().map(|event| event.1),
            Some(Point::new(3e10, 3e10))
        );
    }
}
