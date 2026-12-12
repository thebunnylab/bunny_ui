/// A straight-alpha color with every component in `0..=1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    red: f32,
    green: f32,
    blue: f32,
    alpha: f32,
}

fn unit(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

impl Color {
    pub const TRANSPARENT: Self = Self {
        red: 0.0,
        green: 0.0,
        blue: 0.0,
        alpha: 0.0,
    };
    pub const BLACK: Self = Self {
        red: 0.0,
        green: 0.0,
        blue: 0.0,
        alpha: 1.0,
    };
    pub const WHITE: Self = Self {
        red: 1.0,
        green: 1.0,
        blue: 1.0,
        alpha: 1.0,
    };

    /// Components outside `0..=1` are clamped and NaN becomes zero.
    pub fn new(red: f32, green: f32, blue: f32, alpha: f32) -> Self {
        Self {
            red: unit(red),
            green: unit(green),
            blue: unit(blue),
            alpha: unit(alpha),
        }
    }

    pub const fn from_rgba8(red: u8, green: u8, blue: u8, alpha: u8) -> Self {
        Self {
            red: red as f32 / 255.0,
            green: green as f32 / 255.0,
            blue: blue as f32 / 255.0,
            alpha: alpha as f32 / 255.0,
        }
    }

    pub const fn red(self) -> f32 {
        self.red
    }

    pub const fn green(self) -> f32 {
        self.green
    }

    pub const fn blue(self) -> f32 {
        self.blue
    }

    pub const fn alpha(self) -> f32 {
        self.alpha
    }

    #[must_use]
    pub fn with_alpha(self, alpha: f32) -> Self {
        Self {
            alpha: unit(alpha),
            ..self
        }
    }

    pub(crate) const fn components(self) -> [f32; 4] {
        [self.red, self.green, self.blue, self.alpha]
    }

    pub(crate) const fn premultiplied(self) -> [f32; 4] {
        [
            self.red * self.alpha,
            self.green * self.alpha,
            self.blue * self.alpha,
            self.alpha,
        ]
    }
}

/// A premultiplied RGBA8 pixel: no color channel exceeds the alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Premultiplied {
    red: u8,
    green: u8,
    blue: u8,
    alpha: u8,
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "channels are clamped to 0..=255 before narrowing"
)]
pub(crate) fn byte(value: f32) -> u8 {
    (value * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

impl Premultiplied {
    pub const TRANSPARENT: Self = Self {
        red: 0,
        green: 0,
        blue: 0,
        alpha: 0,
    };

    pub const fn new(red: u8, green: u8, blue: u8, alpha: u8) -> Option<Self> {
        if red > alpha || green > alpha || blue > alpha {
            return None;
        }
        Some(Self {
            red,
            green,
            blue,
            alpha,
        })
    }

    /// Clamps the color channels to the alpha.
    pub(crate) fn clamped(red: u8, green: u8, blue: u8, alpha: u8) -> Self {
        Self {
            red: red.min(alpha),
            green: green.min(alpha),
            blue: blue.min(alpha),
            alpha,
        }
    }

    pub fn from_color(color: Color) -> Self {
        Self::from_unit(color.premultiplied())
    }

    pub fn from_unpremultiplied(red: u8, green: u8, blue: u8, alpha: u8) -> Self {
        let scale = |value: u8| crate::render::web::vector::mask::multiply(value, alpha);
        Self {
            red: scale(red),
            green: scale(green),
            blue: scale(blue),
            alpha,
        }
    }

    pub(crate) fn from_unit([red, green, blue, alpha]: [f32; 4]) -> Self {
        Self::clamped(byte(red), byte(green), byte(blue), byte(alpha))
    }

    /// The four channels in the 16-bit lanes of a word, red lowest.
    pub(crate) fn lanes(self) -> u64 {
        let [red, green, blue, alpha] = self.channels().map(u64::from);
        red | green << 16 | blue << 32 | alpha << 48
    }

    /// The pixel whose channels are the low bytes of the lanes of `lanes`.
    #[allow(clippy::cast_possible_truncation, reason = "each lane holds one byte")]
    pub(crate) fn from_lanes(lanes: u64) -> Self {
        Self::clamped(
            lanes as u8,
            (lanes >> 16) as u8,
            (lanes >> 32) as u8,
            (lanes >> 48) as u8,
        )
    }

    pub(crate) fn to_unit(self) -> [f32; 4] {
        let unit = |value: u8| f32::from(value) * (1.0 / 255.0);
        [
            unit(self.red),
            unit(self.green),
            unit(self.blue),
            unit(self.alpha),
        ]
    }

    pub const fn red(self) -> u8 {
        self.red
    }

    pub const fn green(self) -> u8 {
        self.green
    }

    pub const fn blue(self) -> u8 {
        self.blue
    }

    pub const fn alpha(self) -> u8 {
        self.alpha
    }

    pub const fn channels(self) -> [u8; 4] {
        [self.red, self.green, self.blue, self.alpha]
    }

    /// Straight-alpha channels, rounded to the nearest byte.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "channel times 255 over alpha stays below 256"
    )]
    pub fn unpremultiplied(self) -> [u8; 4] {
        if self.alpha == 0 {
            return [0; 4];
        }
        let alpha = u32::from(self.alpha);
        let scale = |value: u8| ((u32::from(value) * 255 + alpha / 2) / alpha) as u8;
        [
            scale(self.red),
            scale(self.green),
            scale(self.blue),
            self.alpha,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_components_are_clamped() {
        let color = Color::new(2.0, -1.0, f32::NAN, 0.5);
        assert_eq!(
            (color.red(), color.green(), color.blue(), color.alpha()),
            (1.0, 0.0, 0.0, 0.5)
        );
    }

    #[test]
    fn premultiplied_channels_never_exceed_alpha() {
        assert_eq!(Premultiplied::new(10, 20, 30, 20), None);
        assert_eq!(
            Premultiplied::from_color(Color::new(1.0, 0.5, 0.0, 0.5)).channels(),
            [128, 64, 0, 128]
        );
        assert_eq!(
            Premultiplied::from_unpremultiplied(255, 128, 0, 128).channels(),
            [128, 64, 0, 128]
        );
    }

    #[test]
    fn unpremultiplying_rounds_back() {
        let pixel = Premultiplied::from_unpremultiplied(200, 100, 50, 77);
        let [red, green, blue, alpha] = pixel.unpremultiplied();
        assert_eq!(alpha, 77);
        assert!(red.abs_diff(200) <= 2 && green.abs_diff(100) <= 2 && blue.abs_diff(50) <= 2);
        assert_eq!(Premultiplied::TRANSPARENT.unpremultiplied(), [0; 4]);
    }
}
