//! Glyphs: a shape, laid in a colour.
//!
//! Every line of text the engine draws is a run of these, whoever shaped
//! it: a native `text()` through its [`TextEngine`](crate::text_engine),
//! a web page through [`DrawCommand::Glyphs`](crate::layout::DrawCommand).
//! A glyph keeps its COVERAGE and the colour stays with the command, so a
//! letter is held once however many lines and colours show it. A glyph
//! with colours of its own (an emoji) is a picture instead, and so is the
//! whole line of an engine that does not place glyphs.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, Weak};

use crate::image_engine::ImageRaster;
use crate::angle::QuarterTurn;
use crate::layout::Color;
use crate::text_engine::TextRaster;

/// Eight-bit coverage over a pixel grid, rows top to bottom: a glyph's mask as its rasterizer
/// left it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Coverage {
    pub width: usize,
    pub height: usize,
    pub alpha: Vec<u8>,
}

impl Coverage {
    pub fn get(&self, x: usize, y: usize) -> u8 {
        if x >= self.width {
            return 0;
        }
        self.alpha.get(y * self.width + x).copied().unwrap_or(0)
    }
}

/// What a glyph puts down.
#[derive(Clone, Debug)]
pub enum Ink {
    /// Coverage, laid in the colour of the text.
    Mask(Arc<Coverage>),
    /// Pixels in colours of their own, straight alpha: of the text's
    /// colour they take the alpha alone.
    Picture(Arc<ImageRaster>),
}

/// An [`Ink`] whose identity is held and whose pixels are not.
#[derive(Clone, Debug)]
pub enum WeakInk {
    Mask(Weak<Coverage>),
    Picture(Weak<ImageRaster>),
}

impl PartialEq for Ink {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Ink::Mask(one), Ink::Mask(two)) => Arc::ptr_eq(one, two) || one == two,
            (Ink::Picture(one), Ink::Picture(two)) => {
                Arc::ptr_eq(one, two)
                    || (one.width, one.height, &one.rgba) == (two.width, two.height, &two.rgba)
            }
            _ => false,
        }
    }
}

impl Ink {
    pub fn size(&self) -> (usize, usize) {
        match self {
            Ink::Mask(mask) => (mask.width, mask.height),
            Ink::Picture(picture) => (picture.width, picture.height),
        }
    }

    pub fn downgrade(&self) -> WeakInk {
        match self {
            Ink::Mask(mask) => WeakInk::Mask(Arc::downgrade(mask)),
            Ink::Picture(picture) => WeakInk::Picture(Arc::downgrade(picture)),
        }
    }

    /// Tells this ink from every other one held at the same time.
    pub fn identity(&self) -> usize {
        match self {
            Ink::Mask(mask) => Arc::as_ptr(mask).addr(),
            Ink::Picture(picture) => Arc::as_ptr(picture).addr(),
        }
    }

    /// The colour its texels are multiplied by when text of `color` lays
    /// them: a mask's texels are white.
    pub fn tint(&self, color: Color) -> Color {
        match self {
            Ink::Mask(_) => color,
            Ink::Picture(_) => Color { r: 255, g: 255, b: 255, a: color.a },
        }
    }

    /// Its texels as a texture holds them, before any tint.
    pub fn texels(&self) -> Vec<u8> {
        match self {
            Ink::Mask(mask) => mask.alpha.iter().flat_map(|level| [255, 255, 255, *level]).collect(),
            Ink::Picture(picture) => picture.rgba.clone(),
        }
    }

    fn turned(&self, turn: QuarterTurn) -> Ink {
        let (width, height) = self.size();
        let out = if turn.swaps_axes() { (height, width) } else { (width, height) };
        match self {
            Ink::Mask(mask) => {
                let mut alpha = vec![0; mask.alpha.len()];
                for (index, level) in mask.alpha.iter().enumerate() {
                    let (x, y) = turn.texel((index % width, index / width), (width, height));
                    alpha[y * out.0 + x] = *level;
                }
                Ink::Mask(Arc::new(Coverage { width: out.0, height: out.1, alpha }))
            }
            Ink::Picture(picture) => {
                let mut rgba = vec![0; picture.rgba.len()];
                for (index, texel) in picture.rgba.as_chunks::<4>().0.iter().enumerate() {
                    let (x, y) = turn.texel((index % width, index / width), (width, height));
                    let to = (y * out.0 + x) * 4;
                    rgba[to..to + 4].copy_from_slice(texel);
                }
                Ink::Picture(Arc::new(ImageRaster { width: out.0, height: out.1, rgba }))
            }
        }
    }
}

/// `level` at `alpha` of its strength, on every tier: a shader rounds the
/// same product.
pub const fn scaled(level: u8, alpha: u8) -> u8 {
    ((level as u32 * alpha as u32 + 127) / 255) as u8
}

/// One glyph: its ink, and the device pixels from its line's corner to it.
#[derive(Clone, Debug, PartialEq)]
pub struct Glyph {
    pub at: (i32, i32),
    pub ink: Ink,
}

/// What a [`DrawCommand::Glyphs`](crate::layout::DrawCommand::Glyphs)
/// draws, in paint order.
#[derive(Clone, Debug, PartialEq)]
pub struct GlyphLine {
    pub glyphs: Vec<Glyph>,
}

/// A line of text shaped and placed by its engine, in device pixels.
///
/// The box is the line's own, as [`TextRaster`]'s: the glyphs stand on the
/// row under `baseline`, counted from the top, and `ascent` is the one the
/// engine's `measure_line` answers. Glyphs stand from the box's corner and
/// reach at most a pixel past its edges, which is what the bounds of a
/// text line allow for.
#[derive(Clone, Debug)]
pub struct TextGlyphs {
    pub width: usize,
    pub height: usize,
    pub baseline: usize,
    pub ascent: f64,
    pub glyphs: Vec<Glyph>,
}

impl TextGlyphs {
    /// A line already drawn whole, as one picture.
    pub fn drawn(raster: TextRaster) -> TextGlyphs {
        let TextRaster { width, height, baseline, ascent, rgba } = raster;
        let ink = Ink::Picture(Arc::new(ImageRaster { width, height, rgba }));
        TextGlyphs { width, height, baseline, ascent, glyphs: vec![Glyph { at: (0, 0), ink }] }
    }

    /// The line drawn whole in `color`, for whoever needs its pixels
    /// alone. Ink past the box is cut.
    pub fn raster(&self, color: Color) -> TextRaster {
        let mut rgba = vec![0u8; self.width * self.height * 4];
        for glyph in &self.glyphs {
            let (width, _) = glyph.ink.size();
            let tint = glyph.ink.tint(color);
            for (index, texel) in glyph.ink.texels().as_chunks::<4>().0.iter().enumerate() {
                let x = i64::from(glyph.at.0) + (index % width) as i64;
                let y = i64::from(glyph.at.1) + (index / width) as i64;
                if !(0..self.width as i64).contains(&x) || !(0..self.height as i64).contains(&y) {
                    continue;
                }
                let at = (y as usize * self.width + x as usize) * 4;
                let under = &mut rgba[at..at + 4];
                let over = scaled(texel[3], tint.a);
                let share = |own: u8, tint: u8| u32::from(scaled(own, tint));
                let (sa, da) = (u32::from(over), u32::from(under[3]));
                let kept = da * (255 - sa);
                let alpha = sa * 255 + kept;
                if sa == 0 || alpha == 0 {
                    continue;
                }
                for (channel, (own, tint)) in
                    texel[..3].iter().zip([tint.r, tint.g, tint.b]).enumerate()
                {
                    let sum = share(*own, tint) * sa * 255 + u32::from(under[channel]) * kept;
                    under[channel] = ((sum + alpha / 2) / alpha) as u8;
                }
                under[3] = ((alpha + 127) / 255) as u8;
            }
        }
        let (width, height, baseline) = (self.width, self.height, self.baseline);
        TextRaster { width, height, baseline, ascent: self.ascent, rgba }
    }

    /// The line turned: every glyph, and the box they stand in. `baseline`
    /// stays the upright row, which
    /// [`turned_corner`](crate::raster::turned_corner) places by.
    pub fn turned(&self, turn: QuarterTurn) -> TextGlyphs {
        let mut inks: HashMap<usize, Ink> = HashMap::new();
        let (across, down) = (self.width as i32, self.height as i32);
        let glyphs = self
            .glyphs
            .iter()
            .map(|glyph| {
                let (width, height) = glyph.ink.size();
                let (width, height) = (width as i32, height as i32);
                let (x, y) = glyph.at;
                let at = match turn {
                    QuarterTurn::Clockwise => (down - y - height, x),
                    QuarterTurn::Half => (across - x - width, down - y - height),
                    QuarterTurn::Counterclockwise => (y, across - x - width),
                };
                let ink = inks
                    .entry(glyph.ink.identity())
                    .or_insert_with(|| glyph.ink.turned(turn))
                    .clone();
                Glyph { at, ink }
            })
            .collect();
        let (width, height) =
            if turn.swaps_axes() { (self.height, self.width) } else { (self.width, self.height) };
        TextGlyphs { width, height, baseline: self.baseline, ascent: self.ascent, glyphs }
    }
}

// =============================================================================
// Tone
// =============================================================================

/// The luminance buckets of `SkTMaskGamma<3, 3, 3>`.
const BUCKETS: usize = 8;

/// Which of Skia's eight correcting tables a text color blends through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Tone(u8);

impl Tone {
    /// `SkScalerContextRec`'s luminance for an A8 mask of `color` on macOS.
    #[must_use]
    pub fn of([r, g, b]: [u8; 3]) -> Self {
        let canonical = |c: u8| scale255(c >> 5);
        let halved = |c: u8| canonical(canonical(c) / 2);
        let (r, g, b) = (halved(r), halved(g), halved(b));
        let luminance = (u32::from(r) * 54 + u32::from(g) * 183 + u32::from(b) * 19) >> 8;
        Self(u8::try_from(luminance >> 5).unwrap_or(7))
    }

    /// The darkest gray of this tone: one color for all those that blend
    /// through the same table.
    #[must_use]
    pub fn gray(self) -> u8 {
        (0..8).map(|step| step << 5).find(|gray| Self::of([*gray; 3]) == self).unwrap_or(255)
    }

    /// The mask alpha for each smoothed coverage CoreText leaves.
    pub fn table(self) -> &'static [u8; 256] {
        static TABLES: OnceLock<[[u8; 256]; BUCKETS]> = OnceLock::new();
        let tables = TABLES.get_or_init(|| {
            let mut tables = [[0u8; 256]; BUCKETS];
            for (bucket, table) in tables.iter_mut().enumerate() {
                let gamma = correcting_table(scale255(u8::try_from(bucket).unwrap_or(7)));
                for (coverage, alpha) in table.iter_mut().enumerate() {
                    *alpha = gamma[usize::from(linear_coverage(coverage))];
                }
            }
            tables
        });
        &tables[usize::from(self.0).min(BUCKETS - 1)]
    }
}

/// `sk_t_scale255<3>`: a 3-bit value spread over a byte.
const fn scale255(value: u8) -> u8 {
    (value << 5) | (value << 2) | (value >> 1)
}

/// `gLinearCoverageFromCGLCDValue` applied to the pixel CoreText left for `coverage`: CoreText
/// blends smoothed text with a gamma of 2.
#[allow(clippy::cast_possible_truncation, reason = "the result is at most 255")]
pub(crate) const fn linear_coverage(coverage: usize) -> u8 {
    let pixel = 255 - coverage;
    255 - ((2 * pixel * pixel + 255) / 510) as u8
}

fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn srgb_from_linear(value: f32) -> f32 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055f32.mul_add(value.powf(1.0 / 2.4), -0.055)
    }
}

/// `SkTMaskGamma_build_correcting_lut` for a source luminance, sRGB on both sides and no
/// contrast boost, which macOS's `onFilterRec` asks for.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the table holds rounded fractions of 255"
)]
fn correcting_table(source: u8) -> [u8; 256] {
    let src = f32::from(source) / 255.0;
    let dst = 1.0 - src;
    let (linear_src, linear_dst) = (srgb_to_linear(src), srgb_to_linear(dst));
    let mut table = [0u8; 256];
    for (i, entry) in table.iter_mut().enumerate() {
        let alpha = f32::from(u8::try_from(i).unwrap_or(u8::MAX)) / 255.0;
        let result = if (src - dst).abs() < 1.0 / 256.0 {
            alpha
        } else {
            let out = srgb_from_linear(linear_src.mul_add(alpha, (1.0 - alpha) * linear_dst));
            (out - dst) / (src - dst)
        };
        *entry = (255.0f32.mul_add(result, 0.5)).floor().clamp(0.0, 255.0) as u8;
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_of_text_color_picks_skias_luminance_bucket() {
        assert_eq!(Tone::of([0, 0, 0]), Tone(0));
        assert_eq!(Tone::of([255, 255, 255]), Tone(3));
        assert_eq!(Tone::of([0x77, 0x77, 0x77]), Tone(1));
        assert_eq!(Tone::of([0xff, 0xff, 0x00]), Tone(3));
    }

    #[test]
    fn table_of_black_text_undoes_coretexts_gamma_then_lightens() {
        let table = Tone(0).table();
        assert_eq!((table[0], table[255]), (0, 255));
        assert_eq!(linear_coverage(128), 192);
        assert_eq!(table[128], 119);
        assert!(table.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[test]
    fn correcting_table_matches_skias_srgb_lut() {
        let black = correcting_table(0);
        assert_eq!((black[64], black[128], black[192]), (31, 68, 119));
        let white = correcting_table(255);
        assert_eq!((white[64], white[128], white[192]), (137, 188, 225));
    }

    #[test]
    fn every_color_of_a_tone_shares_its_gray() {
        for color in [[0, 0, 0], [0x77; 3], [0xb0; 3], [255; 3], [10, 102, 194], [200, 30, 30]] {
            let tone = Tone::of(color);
            assert_eq!(Tone::of([tone.gray(); 3]), tone, "{color:?}");
        }
    }

    #[test]
    fn a_turned_line_is_its_raster_turned() {
        let mask = |width: usize, height: usize| {
            let alpha = (0..width * height).map(|level| (level * 7 + 20) as u8).collect();
            Ink::Mask(Arc::new(Coverage { width, height, alpha }))
        };
        let line = TextGlyphs {
            width: 14,
            height: 9,
            baseline: 7,
            ascent: 7.0,
            glyphs: vec![Glyph { at: (1, 2), ink: mask(4, 5) }, Glyph { at: (6, 1), ink: mask(3, 7) }],
        };
        let color = Color { r: 10, g: 200, b: 90, a: 180 };
        for turn in [QuarterTurn::Clockwise, QuarterTurn::Half, QuarterTurn::Counterclockwise] {
            let whole = crate::raster::turn_raster(&line.raster(color), turn);
            let glyphs = line.turned(turn).raster(color);
            assert_eq!((glyphs.width, glyphs.height), (whole.width, whole.height));
            assert_eq!(glyphs.rgba, whole.rgba, "{turn:?}");
        }
    }
}
