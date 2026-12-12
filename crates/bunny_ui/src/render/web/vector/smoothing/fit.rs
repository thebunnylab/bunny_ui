//! CoreGraphics' vertical fit of small text (`CGFontAutohintTransformCreate`): at whole pixel
//! sizes 7 to 18 it moves the tops of the glyphs named `o` and `X` onto the pixel grid and
//! bends every outline, already dilated, along one piecewise-linear map of y.
//!
//! Each top rounds either as it is or raised by twice `min(0.3, 0.015125 px)`; when the two
//! roundings of `o` differ, the pair whose maps (with and without that raise) stretch least
//! wins. A map that would squeeze the stretch between the tops below 0.75, or stretch it 0.3
//! more than below the x-height, keeps the cap height where it is.

const SMALLEST: f64 = 7.0;
const LARGEST: f64 = 18.0;
const RAISE_PER_PIXEL: f64 = 0.015_125;
const RAISE_LIMIT: f64 = 0.3;
const BAND_OF_X_HEIGHT: f64 = 0.333;
const SHORTEST_STRETCH: f64 = 0.75;
const STRETCH_GAP: f64 = 0.3;
const TALL_X_HEIGHT: f64 = 0.85;
const SQUEEZED: f64 = 0.33;

/// The heights CoreGraphics fits, in font units: the tops of the glyphs named `o` and `X`, the
/// top of the font's bounding box, and the font's horizontal stem in thousandths of an em
/// (zero for TrueType outlines).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Zones {
    x_height: f32,
    cap_height: f32,
    top: f32,
    stem: f32,
}

impl Zones {
    #[must_use]
    pub const fn new(x_height: f32, cap_height: f32, top: f32) -> Self {
        Self {
            x_height,
            cap_height,
            top,
            stem: 0.0,
        }
    }

    /// The zones of a font whose `StdHW` is `stem` font units of an `units_per_em` em.
    #[must_use]
    pub fn with_stem(self, stem: f32, units_per_em: f32) -> Self {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a stem is a few hundred units"
        )]
        let stem = (f64::from(stem) * 1000.0 / f64::from(units_per_em)).round() as f32;
        Self { stem, ..self }
    }

    /// The map CoreGraphics bends outlines along at `size` pixels, for outlines dilated by
    /// `dilation`, when it fits that size.
    pub fn fit(self, units_per_em: f32, size: f32, dilation: f32) -> Option<Fit> {
        let ppem = f64::from(size);
        if ppem.fract() != 0.0 || !(SMALLEST..=LARGEST).contains(&ppem) {
            return None;
        }
        let (o, x) = (f64::from(self.x_height), f64::from(self.cap_height));
        if o == x {
            return None;
        }
        let scale = ppem / f64::from(units_per_em);
        let raise = (ppem * RAISE_PER_PIXEL).min(RAISE_LIMIT);
        let round = |height: f64, lift: f64| truncate(height.mul_add(scale, lift) + 0.5);
        let raised = (round(o, 2.0 * raise), round(x, 2.0 * raise));
        let plain = (
            truncate(o.mul_add(scale, 0.5)),
            truncate(x.mul_add(scale, 0.5)),
        );
        let targets = if plain.0 == raised.0 {
            raised
        } else {
            let strain = |targets| {
                let both = |lift| self.evaluate(scale, lift, targets).strain();
                both(raise) + both(0.0)
            };
            if strain(raised) > strain(plain) {
                plain
            } else {
                raised
            }
        };
        let fit = self.evaluate(scale, f64::from(dilation), targets);
        (o / x <= TALL_X_HEIGHT || fit.middle >= SQUEEZED).then_some(fit)
    }

    fn evaluate(self, scale: f64, lift: f64, (o_target, x_target): (i32, i32)) -> Fit {
        let (o, x) = (f64::from(self.x_height), f64::from(self.cap_height));
        let stem = f64::from(self.stem);
        let band = scale
            * (if stem == 0.0 { x } else { stem })
                .min(o * BAND_OF_X_HEIGHT)
                .min((x - o) * 0.5);
        let floor = lift + band;
        let x_height = o.mul_add(scale, lift);
        let cap_band = x.mul_add(scale, -band) - lift;
        let cap_height = x.mul_add(scale, lift);
        let top = f64::from(self.top).mul_add(scale, lift);
        let o_to = target(o_target) - lift;
        let mut x_to = target(x_target) - lift;
        let mut cap_band_to = lift.mul_add(-2.0, x_to - band);
        let ratio = |rise: f64, run: f64| if run == 0.0 { 0.0 } else { rise / run };
        let below = ratio(o_to - floor, x_height - floor);
        let mut middle = ratio(cap_band_to - o_to, cap_band - x_height);
        let mut above = ratio(top - x_to, top - cap_height);
        if middle < SHORTEST_STRETCH || middle - below > STRETCH_GAP {
            x_to = cap_height;
            cap_band_to = lift.mul_add(-2.0, cap_height - band);
            middle = ratio(cap_band_to - o_to, cap_band - x_height);
            above = 1.0;
        }
        Fit {
            floor,
            x_height,
            cap_band,
            cap_height,
            o_to,
            cap_band_to,
            x_to,
            below,
            middle,
            above,
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "pixel heights of small text"
)]
fn truncate(value: f64) -> i32 {
    value as i32
}

#[allow(
    clippy::cast_precision_loss,
    reason = "CoreGraphics reads the target as a float"
)]
fn target(pixels: i32) -> f64 {
    f64::from(pixels as f32)
}

/// CoreGraphics' map of y at one size, in pixels above the baseline of dilated outlines:
/// flat up to the band above the baseline, stretched to the moved x-height, on to the cap
/// band, moved whole across it, and back to the font's top.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    floor: f64,
    x_height: f64,
    cap_band: f64,
    cap_height: f64,
    o_to: f64,
    cap_band_to: f64,
    x_to: f64,
    below: f64,
    middle: f64,
    above: f64,
}

impl Fit {
    fn strain(self) -> f64 {
        (self.below - 1.0).abs() + (self.middle - 1.0).abs()
    }

    #[must_use]
    pub fn y(&self, y: f64) -> f64 {
        if y < self.floor {
            y
        } else if y <= self.x_height {
            (y - self.floor).mul_add(self.below, self.floor)
        } else if y <= self.cap_band {
            (y - self.x_height).mul_add(self.middle, self.o_to)
        } else if y <= self.cap_height {
            y + (self.cap_band_to - self.cap_band)
        } else if y > self.cap_height {
            (y - self.cap_height).mul_add(self.above, self.x_to)
        } else {
            y
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arial() -> Zones {
        Zones::new(1086.0, 1466.0, 2060.0)
    }

    #[test]
    fn fit_skips_fractional_and_large_sizes() {
        assert!(arial().fit(2048.0, 12.5, 0.0).is_none());
        assert!(arial().fit(2048.0, 19.0, 0.0).is_none());
        assert!(arial().fit(2048.0, 6.0, 0.0).is_none());
        assert!(arial().fit(2048.0, 12.0, 0.0).is_some());
    }

    #[test]
    fn arial_at_14_px_maps_as_coregraphics_does() {
        let fit = arial().fit(2048.0, 14.0, 0.0812).unwrap();
        let expected = [
            (fit.floor, 1.380_028_125),
            (fit.x_height, 7.505_028_125),
            (fit.o_to, 7.9188),
            (fit.cap_band, 8.641_456_25),
            (fit.cap_height, 10.102_684_375),
            (fit.x_to, 10.102_684_375),
            (fit.below, 1.067_554_591_836_734_6),
            (fit.middle, 0.635_901_412_594_836_5),
            (fit.above, 1.0),
        ];
        for (got, want) in expected {
            assert!((got - want).abs() < 1.0e-6, "{got} {want}");
        }
    }

    #[test]
    fn a_stem_narrows_the_band_above_the_baseline() {
        let zones = Zones::new(1102.0, 1469.0, 2100.0);
        let plain = zones.fit(2048.0, 14.0, 0.0).unwrap();
        let stemmed = zones
            .with_stem(175.0, 2048.0)
            .fit(2048.0, 14.0, 0.0)
            .unwrap();
        assert!((stemmed.floor - 85.0 * 14.0 / 2048.0).abs() < 1.0e-12);
        assert!(stemmed.floor < plain.floor);
    }

    #[test]
    fn fit_map_keeps_the_baseline_band_and_order() {
        let fit = arial().fit(2048.0, 14.0, 0.0812).unwrap();
        assert!((fit.y(-3.0) + 3.0).abs() < f64::EPSILON);
        assert!((fit.y(1.0) - 1.0).abs() < f64::EPSILON);
        let samples: Vec<f64> = (0..160u16).map(|i| fit.y(f64::from(i) * 0.1)).collect();
        assert!(samples.windows(2).all(|pair| pair[1] >= pair[0]));
    }
}
