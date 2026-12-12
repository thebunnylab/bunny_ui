use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, TAU};

use crate::render::web::vector::geometry::Point;
use crate::render::web::vector::transform::Transform;

const ERROR_TARGET: f64 = 1e-3;
const QUARTER_ERROR: f64 = 2.7e-4;
const MAX_PIECES: f64 = 64.0;

/// The signed sweep from `start` to `end`, following the angle rules of Canvas `arc()`.
pub(crate) fn sweep(start: f64, end: f64, counterclockwise: bool) -> f64 {
    if counterclockwise {
        if start - end >= TAU {
            -TAU
        } else if start < end {
            -(TAU - (end - start) % TAU)
        } else {
            end - start
        }
    } else if end - start >= TAU {
        TAU
    } else if start > end {
        TAU - (start - end) % TAU
    } else {
        end - start
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the piece count is clamped to 1..=MAX_PIECES first"
)]
fn pieces(sweep: f64, radius: f64) -> usize {
    let adaptive = FRAC_PI_2 * (ERROR_TARGET / (QUARTER_ERROR * radius)).powf(1.0 / 6.0);
    let limit = if adaptive.is_nan() {
        FRAC_PI_4
    } else {
        adaptive.min(FRAC_PI_4)
    };
    let estimate = (sweep.abs() / limit).ceil();
    if estimate.is_nan() {
        1
    } else {
        estimate.clamp(1.0, MAX_PIECES) as usize
    }
}

pub(crate) fn point(frame: Transform, angle: f64) -> Point {
    let (sin, cos) = angle.sin_cos();
    frame.apply(Point::new(cos, sin))
}

/// Cubic pieces of the unit-circle arc from `start` through `sweep`, mapped by `frame`.
#[derive(Debug, Clone)]
pub(crate) struct Cubics {
    frame: Transform,
    start: f64,
    step: f64,
    kappa: f64,
    index: usize,
    count: usize,
}

impl Iterator for Cubics {
    type Item = [Point; 3];

    #[allow(
        clippy::cast_precision_loss,
        reason = "piece indices stay below MAX_PIECES"
    )]
    fn next(&mut self) -> Option<[Point; 3]> {
        if self.index >= self.count {
            return None;
        }
        let from = self.start + self.step * self.index as f64;
        self.index += 1;
        let to = self.start + self.step * self.index as f64;
        let (sin_from, cos_from) = from.sin_cos();
        let (sin_to, cos_to) = to.sin_cos();
        let first = Point::new(
            cos_from - self.kappa * sin_from,
            sin_from + self.kappa * cos_from,
        );
        let second = Point::new(cos_to + self.kappa * sin_to, sin_to - self.kappa * cos_to);
        let end = Point::new(cos_to, sin_to);
        Some([first, second, end].map(|point| self.frame.apply(point)))
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "piece counts stay below MAX_PIECES"
)]
pub(crate) fn cubics(frame: Transform, start: f64, sweep: f64, radius: f64) -> Cubics {
    let count = if sweep == 0.0 || !sweep.is_finite() {
        0
    } else {
        pieces(sweep, radius)
    };
    let step = if count == 0 {
        0.0
    } else {
        sweep / count as f64
    };
    let kappa = 4.0 / 3.0 * (step / 4.0).tan();
    Cubics {
        frame,
        start,
        step,
        kappa,
        index: 0,
        count,
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::PI;

    use super::*;
    use crate::render::web::vector::curve::cubic_point;

    #[test]
    fn sweep_follows_canvas_angle_rules() {
        assert!((sweep(0.0, FRAC_PI_2, false) - FRAC_PI_2).abs() < 1e-12);
        assert!((sweep(FRAC_PI_2, 0.0, false) - 1.5 * PI).abs() < 1e-12);
        assert!((sweep(0.0, FRAC_PI_2, true) - -1.5 * PI).abs() < 1e-12);
        assert!((sweep(FRAC_PI_2, 0.0, true) - -FRAC_PI_2).abs() < 1e-12);
        assert!((sweep(0.0, 10.0 * PI, false) - TAU).abs() < 1e-12);
        assert!((sweep(10.0 * PI, 0.0, true) - -TAU).abs() < 1e-12);
        assert!((sweep(0.0, TAU, true) - -TAU).abs() < 1e-12);
        assert!(sweep(1.0, 1.0, false).abs() < 1e-12);
        assert!(sweep(1.0, 1.0, true).abs() < 1e-12);
    }

    #[test]
    fn cubic_pieces_stay_on_the_circle() {
        let radius = 400.0;
        let frame = Transform::scale(radius, radius);
        let mut from = point(frame, 0.3);
        let pieces: Vec<_> = cubics(frame, 0.3, TAU, radius).collect();
        assert!(pieces.len() >= 8);
        for [first, second, to] in pieces {
            for sample in 0..=16 {
                let t = f64::from(sample) / 16.0;
                let on_arc = cubic_point(from, first, second, to, t);
                assert!(
                    (on_arc.length() - radius).abs() < ERROR_TARGET,
                    "{}",
                    on_arc.length()
                );
            }
            from = to;
        }
        assert!(from.distance(point(frame, 0.3)) < 1e-9);
    }

    #[test]
    fn empty_and_garbage_sweeps_have_no_pieces() {
        assert_eq!(cubics(Transform::IDENTITY, 0.0, 0.0, 1.0).count(), 0);
        assert_eq!(cubics(Transform::IDENTITY, 0.0, f64::NAN, 1.0).count(), 0);
        assert_eq!(cubics(Transform::IDENTITY, 0.0, 1.0, f64::NAN).count(), 2);
        assert_eq!(cubics(Transform::IDENTITY, 0.0, 1.0, 0.0).count(), 2);
    }
}
