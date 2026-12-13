use std::error::Error;
use std::fmt;

use crate::render::web::vector::stroke::{Vertex, same};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashError {
    NonFinite,
    Negative,
}

impl fmt::Display for DashError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NonFinite => "dash values must be finite",
            Self::Negative => "dash lengths must not be negative",
        })
    }
}

impl Error for DashError {}

/// A dash pattern with Canvas `setLineDash()` semantics: odd lists repeat once to even length.
#[derive(Debug, Clone, PartialEq)]
pub struct Dash {
    intervals: Vec<f64>,
    offset: f64,
    period: f64,
}

impl Dash {
    pub fn new(intervals: &[f64], offset: f64) -> Result<Self, DashError> {
        if !offset.is_finite() || intervals.iter().any(|length| !length.is_finite()) {
            return Err(DashError::NonFinite);
        }
        if intervals.iter().any(|length| *length < 0.0) {
            return Err(DashError::Negative);
        }
        let mut intervals = intervals.to_vec();
        if intervals.len() % 2 == 1 {
            intervals.extend_from_within(..);
        }
        let period = intervals.iter().sum();
        Ok(Self {
            intervals,
            offset,
            period,
        })
    }

    pub fn intervals(&self) -> &[f64] {
        &self.intervals
    }

    pub const fn offset(&self) -> f64 {
        self.offset
    }

    /// A pattern without length draws the line solid.
    pub fn is_solid(&self) -> bool {
        !(self.period > 0.0 && self.period.is_finite())
    }

    pub(crate) fn walk(&self) -> Walk<'_> {
        let mut phase = self.offset.rem_euclid(self.period);
        let mut index = 0;
        for _ in 0..self.intervals.len() * 2 {
            let length = self.intervals[index];
            if phase < length || phase <= 0.0 {
                break;
            }
            phase -= length;
            index = (index + 1) % self.intervals.len();
        }
        let remaining = (self.intervals[index] - phase).max(0.0);
        Walk {
            intervals: &self.intervals,
            index,
            remaining,
        }
    }
}

/// Where the pattern stands along a path: which interval and how much of it is left.
#[derive(Debug, Clone)]
pub(crate) struct Walk<'a> {
    intervals: &'a [f64],
    index: usize,
    remaining: f64,
}

impl Walk<'_> {
    pub(crate) const fn is_on(&self) -> bool {
        self.index.is_multiple_of(2)
    }

    pub(crate) const fn remaining(&self) -> f64 {
        self.remaining
    }

    pub(crate) fn advance(&mut self) {
        self.index = (self.index + 1) % self.intervals.len();
        self.remaining = self.intervals[self.index];
    }

    pub(crate) fn travel(&mut self, distance: f64) {
        self.remaining -= distance;
    }
}

/// The vertices of one dash: where it starts, every vertex it passes and where it ends.
#[derive(Debug, Default)]
pub(crate) struct Piece {
    pub(crate) vertices: Vec<Vertex>,
}

impl Piece {
    pub(crate) fn push(&mut self, vertex: Vertex) {
        if self
            .vertices
            .last()
            .is_some_and(|last| same(last.point, vertex.point))
        {
            return;
        }
        self.vertices.push(vertex);
    }

    pub(crate) fn clear(&mut self) {
        self.vertices.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.vertices.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.vertices.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_patterns_repeat_to_even_length() {
        let dash = Dash::new(&[5.0, 10.0, 15.0], 0.0).expect("a valid pattern");
        assert_eq!(dash.intervals(), [5.0, 10.0, 15.0, 5.0, 10.0, 15.0]);
        assert!(!dash.is_solid());
    }

    #[test]
    fn invalid_patterns_are_rejected() {
        assert_eq!(Dash::new(&[1.0, f64::NAN], 0.0), Err(DashError::NonFinite));
        assert_eq!(
            Dash::new(&[1.0, 2.0], f64::INFINITY),
            Err(DashError::NonFinite)
        );
        assert_eq!(Dash::new(&[1.0, -2.0], 0.0), Err(DashError::Negative));
    }

    #[test]
    fn empty_and_zero_patterns_are_solid() {
        assert!(Dash::new(&[], 0.0).expect("valid").is_solid());
        assert!(Dash::new(&[0.0, 0.0], 3.0).expect("valid").is_solid());
    }

    #[test]
    fn offset_moves_into_the_pattern() {
        let dash = Dash::new(&[4.0, 6.0], 5.0).expect("valid");
        let walk = dash.walk();
        assert!(!walk.is_on());
        assert!((walk.remaining() - 5.0).abs() < 1e-12);
        let behind = Dash::new(&[4.0, 6.0], -3.0).expect("valid");
        let behind = behind.walk();
        assert!(!behind.is_on());
        assert!((behind.remaining() - 3.0).abs() < 1e-12);
        let dotted = Dash::new(&[0.0, 2.0, 3.0, 1.0], 0.0).expect("valid");
        let dotted = dotted.walk();
        assert!(
            dotted.is_on(),
            "a zero-length dash at the start still draws"
        );
        assert!(dotted.remaining().abs() < 1e-12);
    }
}
