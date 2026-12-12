use crate::render::web::vector::color::Color;

/// A Canvas shadow: the drawing's alpha, offset on the device, blurred and tinted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    pub color: Color,
    pub blur: f64,
    pub offset_x: f64,
    pub offset_y: f64,
}

impl Shadow {
    pub const fn new(color: Color, blur: f64, offset_x: f64, offset_y: f64) -> Self {
        Self {
            color,
            blur,
            offset_x,
            offset_y,
        }
    }

    /// Canvas draws a shadow only when its color shows and it blurs or moves.
    pub fn is_visible(&self) -> bool {
        let valid = self.blur >= 0.0
            && self.blur.is_finite()
            && self.offset_x.is_finite()
            && self.offset_y.is_finite();
        valid
            && self.color.alpha() > 0.0
            && (self.blur > 0.0 || self.offset_x != 0.0 || self.offset_y != 0.0)
    }

    /// The Gaussian deviation, half of `shadowBlur`.
    pub fn sigma(&self) -> f64 {
        self.blur / 2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadows_show_only_when_they_blur_or_move() {
        let black = Color::BLACK;
        assert!(!Shadow::new(black, 0.0, 0.0, 0.0).is_visible());
        assert!(Shadow::new(black, 3.0, 0.0, 0.0).is_visible());
        assert!(Shadow::new(black, 0.0, 0.0, -2.0).is_visible());
        assert!(!Shadow::new(Color::TRANSPARENT, 3.0, 1.0, 1.0).is_visible());
        assert!(!Shadow::new(black, f64::NAN, 1.0, 1.0).is_visible());
        assert!(!Shadow::new(black, -1.0, 1.0, 1.0).is_visible());
    }
}
