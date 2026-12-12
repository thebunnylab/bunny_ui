use std::cmp::Ordering;

/// A rect in device pixels, its sides anywhere between pixel edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl Area {
    pub const NOTHING: Self = Self {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };

    #[must_use]
    pub fn intersect(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::NOTHING;
        }
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }

    pub fn overlaps(self, other: Self) -> bool {
        !self.intersect(other).is_empty()
    }

    pub fn is_empty(self) -> bool {
        let positive = |length: f64| length.partial_cmp(&0.0) == Some(Ordering::Greater);
        !positive(self.right - self.left) || !positive(self.bottom - self.top)
    }
}
