//! Glyph masks as Chrome on macOS draws them.
//!
//! `SkScalerContext_Mac` has CoreText fill the glyph black on white with font smoothing,
//! which flattens curves coarsely and dilates the outline; Skia then undoes CoreText's
//! smoothing gamma and applies `SkMaskGamma`'s correcting table for the text's luminance
//! (sRGB, no contrast, the luminance halved as for "some" smoothing).
//!
//! Text Blink draws unhinted (`-webkit-font-smoothing: antialiased`, `text-rendering:
//! geometricPrecision`) skips both: CoreText's plain coverage of the undilated outline, which
//! Skia keeps as it is. CoreText's vertical fit (see `fit`) applies either way.

mod dilate;
mod fit;
mod raster;
mod winding;

use std::sync::OnceLock;

pub use crate::glyph::Tone;
pub use fit::{Fit, Zones};

use crate::glyph::linear_coverage;
use dilate::Element;

use crate::render::web::vector::geometry::Point;

/// A point of a glyph's outline in pixels, y down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    #[must_use]
    pub fn midpoint(self, other: Self) -> Self {
        Self {
            x: f32::midpoint(self.x, other.x),
            y: f32::midpoint(self.y, other.y),
        }
    }

    #[must_use]
    pub const fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// How far CoreText's smoothing pushes each side of an outline, per pixel of size.
const DILATION_PER_PIXEL: f64 = 0.0058;
const DILATION_LIMIT: f32 = 0.3;

/// The CoreGraphics glyphs are drawn as. The one of macOS 27 finds where a curve turns by its own
/// coordinate and fills by the non-zero winding rule; the one before it did neither, so Chrome's
/// letters differ between the two.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CoreGraphics {
    Macos26,
    #[default]
    Macos27,
}

static DRAWN_AS: OnceLock<CoreGraphics> = OnceLock::new();

impl CoreGraphics {
    /// The one that ships with macOS `major`, or stands closest to it.
    #[must_use]
    pub const fn of_macos(major: u32) -> Self {
        if major < 27 { Self::Macos26 } else { Self::Macos27 }
    }

    /// Draws the process's glyphs as this one does, unless some were asked for before: masks
    /// already kept are not made again.
    pub fn draw_glyphs(self) {
        let _ = DRAWN_AS.set(self);
    }

    fn current() -> Self {
        *DRAWN_AS.get_or_init(Self::default)
    }
}

/// How a glyph's mask is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Rendering {
    /// The outline's exact coverage.
    Exact,
    /// As Chrome draws text with CoreText's smoothing, through the tone's table.
    Smoothed(Tone),
    /// As Chrome draws unhinted text: CoreText's plain antialiasing, neither dilated nor
    /// blended through a table.
    Antialiased,
    /// As Chrome draws a glyph a mask filter blurs, a `text-shadow`'s: CoreText's smoothing,
    /// its coverage made linear, through no tone's table, which Skia's scaler context leaves
    /// out when it filters the mask.
    Filtered,
}

impl Rendering {
    /// How Chrome draws text of the color `rgb`, smoothed by CoreText unless Blink draws
    /// it unhinted.
    #[must_use]
    pub fn chrome(smoothed: bool, rgb: [u8; 3]) -> Self {
        if smoothed {
            Self::Smoothed(Tone::of(rgb))
        } else {
            Self::Antialiased
        }
    }

    /// How far CoreText dilates the outline at `size` pixels.
    pub fn dilation(self, size: f32) -> f32 {
        match self {
            Self::Smoothed(_) | Self::Filtered => dilation(size),
            Self::Exact | Self::Antialiased => 0.0,
        }
    }

    /// The mask alpha for each coverage CoreText leaves.
    fn table(self) -> &'static [u8; 256] {
        static PLAIN: OnceLock<[u8; 256]> = OnceLock::new();
        static LINEAR: OnceLock<[u8; 256]> = OnceLock::new();
        match self {
            Self::Smoothed(tone) => tone.table(),
            Self::Filtered => LINEAR.get_or_init(|| std::array::from_fn(linear_coverage)),
            Self::Exact | Self::Antialiased => {
                PLAIN.get_or_init(|| std::array::from_fn(|i| u8::try_from(i).unwrap_or(u8::MAX)))
            }
        }
    }
}

/// How far CoreText's smoothing moves an outline's left, right and lower sides out at `size`
/// pixels; its upper sides move twice as far.
#[allow(
    clippy::cast_possible_truncation,
    reason = "CoreGraphics holds it as a float"
)]
pub fn dilation(size: f32) -> f32 {
    ((f64::from(size) * DILATION_PER_PIXEL) as f32).min(DILATION_LIMIT)
}

/// A glyph's outline in pixels, y up from the baseline, x from the pen with its subpixel
/// offset, built as CoreText builds the path it draws: a contour that starts on its last
/// point draws the line back to it, others leave that line to the close.
#[derive(Debug, Default, Clone)]
pub struct GlyphPath {
    elements: Vec<Element>,
}

impl GlyphPath {
    pub fn move_to(&mut self, to: Point) {
        self.elements.push(Element::Move(to));
    }

    pub fn line_to(&mut self, to: Point) {
        self.elements.push(Element::Line(to));
    }

    pub fn quad_to(&mut self, control: Point, to: Point) {
        self.elements.push(Element::Quad(control, to));
    }

    pub fn cubic_to(&mut self, first: Point, second: Point, to: Point) {
        self.elements.push(Element::Cubic(first, second, to));
    }

    /// Ends the contour; the line back to its start stays implicit unless it was drawn.
    pub fn close(&mut self) {
        self.elements.push(Element::Close);
    }

    /// The outline dilated by `dilation` as CoreGraphics dilates smoothed text, bent along
    /// `fit`, filled over the `width` by `height` mask whose top left pixel sits at `left`,
    /// `top` (y down) as `rendering` draws it.
    pub fn smoothed(
        &self,
        origin: (i32, i32),
        size: (usize, usize),
        dilation: f32,
        rendering: Rendering,
        fit: Option<Fit>,
    ) -> Vec<u8> {
        self.smoothed_as(CoreGraphics::current(), origin, size, dilation, rendering, fit)
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss,
        reason = "mask sides are small"
    )]
    fn smoothed_as(
        &self,
        system: CoreGraphics,
        (left, top): (i32, i32),
        (width, height): (usize, usize),
        dilation: f32,
        rendering: Rendering,
        fit: Option<Fit>,
    ) -> Vec<u8> {
        let bent = |element: &Element| match fit {
            Some(fit) => element.map(|point| Point::new(point.x, fit.y(point.y))),
            None => *element,
        };
        let outline = if dilation > 0.0 {
            dilate::flatten(dilate::dilate(&self.elements, dilation, system).iter().map(bent))
        } else {
            dilate::flatten(self.elements.iter().map(bent))
        };
        let table = rendering.table();
        let mut out = vec![0u8; width * height];
        let resolved = match system {
            CoreGraphics::Macos26 => None,
            CoreGraphics::Macos27 => winding::resolve(&outline),
        };
        let coverage = match resolved {
            Some(edges) => raster::coverage(edges.into_iter()),
            None => raster::coverage(outline.edges()),
        };
        let Some(coverage) = coverage else {
            return out;
        };
        for (index, line) in coverage.rows.chunks(coverage.width).enumerate() {
            let y = coverage.row + (coverage.height - 1 - index) as i32;
            let Ok(row) = usize::try_from(-(y + 1) - top) else {
                continue;
            };
            if row >= height {
                continue;
            }
            for (offset, &value) in line.iter().enumerate() {
                let Ok(column) = usize::try_from(coverage.column + offset as i32 - left) else {
                    continue;
                };
                if column < width {
                    out[row * width + column] = table[usize::from(value)];
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filtered_glyph_takes_coverage_made_linear_and_no_tone() {
        let table = Rendering::Filtered.table();
        assert_eq!((table[0], table[128], table[255]), (0, 192, 255));
        assert!(table[128] > Rendering::Smoothed(Tone::of([0, 0, 0])).table()[128]);
        assert_eq!(Rendering::Filtered.dilation(24.0), dilation(24.0));
    }

    #[test]
    fn dilation_grows_with_size_up_to_its_limit() {
        assert!((dilation(24.0) - 0.1392).abs() < 1.0e-4);
        assert!((dilation(96.0) - DILATION_LIMIT).abs() < f32::EPSILON);
    }

    fn square(points: [(f64, f64); 4]) -> GlyphPath {
        let mut path = GlyphPath::default();
        path.move_to(Point::new(points[0].0, points[0].1));
        for (x, y) in &points[1..] {
            path.line_to(Point::new(*x, *y));
        }
        path.close();
        path
    }

    #[test]
    fn smoothed_square_grows_twice_as_far_up() {
        let path = square([(2.0, -6.0), (6.0, -6.0), (6.0, -2.0), (2.0, -2.0)]);
        let mask = path.smoothed((0, 0), (8, 8), 0.25, Rendering::Smoothed(Tone::of([0, 0, 0])), None);
        let at = |x: usize, y: usize| mask[y * 8 + x];
        assert_eq!(at(4, 4), 255);
        assert_eq!(at(4, 6), 0);
        assert!(at(4, 1) > at(1, 4), "{} {}", at(4, 1), at(1, 4));
    }

    #[test]
    fn smoothed_outline_grows_outward_whichever_way_it_winds() {
        let draw = |points| {
            square(points).smoothed((0, 0), (8, 8), 0.25, Rendering::Smoothed(Tone::of([0, 0, 0])), None)
        };
        let clockwise = draw([(2.0, -2.0), (6.0, -2.0), (6.0, -6.0), (2.0, -6.0)]);
        let counter = draw([(2.0, -2.0), (2.0, -6.0), (6.0, -6.0), (6.0, -2.0)]);
        assert_eq!(clockwise, counter);
        assert!(clockwise[4 * 8 + 1] > 0, "the left side grew");
    }

    /// Helvetica's `j` at 15.5 pixels, as macOS 26's CoreText lays its path and draws it.
    #[test]
    fn macos_26s_helvetica_j_is_coretexts_to_the_byte() {
        let at = |x: f64, y: f64| Point::new(x, y);
        let mut path = GlyphPath::default();
        path.move_to(at(2.361_328_125, 9.543_701_171_875));
        path.line_to(at(0.999_023_437_5, 9.543_701_171_875));
        path.line_to(at(0.999_023_437_5, 11.117_919_921_875));
        path.line_to(at(2.361_328_125, 11.117_919_921_875));
        path.close();
        path.move_to(at(-0.287_597_656_25, -2.051_025_390_625));
        path.quad_to(at(0.628_173_828_125, -2.020_751_953_125), at(0.813_598_632_812_5, -1.888_305_664_062_5));
        path.quad_to(at(0.999_023_437_5, -1.755_859_375), at(0.999_023_437_5, -1.059_570_312_5));
        path.line_to(at(0.999_023_437_5, 8.067_871_093_75));
        path.line_to(at(2.361_328_125, 8.067_871_093_75));
        path.line_to(at(2.361_328_125, -1.203_369_140_625));
        path.quad_to(at(2.361_328_125, -2.088_867_187_5), at(2.073_730_468_75, -2.527_832_031_25));
        path.quad_to(at(1.596_923_828_125, -3.269_531_25), at(0.264_892_578_125, -3.269_531_25));
        path.quad_to(at(0.166_503_906_25, -3.269_531_25), at(0.056_762_695_312_5, -3.261_962_890_625));
        path.quad_to(at(-0.052_978_515_625, -3.254_394_531_25), at(-0.287_597_656_25, -3.231_689_453_125));
        path.close();
        let draw = |system| {
            path.smoothed_as(system, (-1, -12), (4, 16), dilation(15.5), Rendering::Filtered, None)
        };
        let stem = [0, 44, 255, 178];
        let mut drawn = vec![[0, 10, 129, 62], stem, [0, 18, 179, 92], [0, 8, 110, 51]];
        drawn.extend([stem; 9]);
        drawn.extend([[29, 161, 255, 158], [156, 255, 254, 60], [46, 104, 31, 0]]);
        assert_eq!(draw(CoreGraphics::Macos26), drawn.concat());
    }

    #[test]
    fn only_macos_27_counts_the_loop_of_an_inner_corner_once() {
        let mut path = GlyphPath::default();
        path.move_to(Point::new(1.0, 1.0));
        for (x, y) in [(1.0, 7.0), (3.5, 7.0), (3.5, 3.5), (7.0, 3.5), (7.0, 1.0)] {
            path.line_to(Point::new(x, y));
        }
        path.close();
        let draw = |system| {
            path.smoothed_as(system, (0, -8), (8, 8), 0.25, Rendering::Filtered, None)
        };
        assert_ne!(draw(CoreGraphics::Macos26), draw(CoreGraphics::Macos27));
    }

    #[test]
    fn a_system_older_than_27_draws_as_26_does() {
        assert_eq!(CoreGraphics::of_macos(15), CoreGraphics::Macos26);
        assert_eq!(CoreGraphics::of_macos(26), CoreGraphics::Macos26);
        assert_eq!(CoreGraphics::of_macos(27), CoreGraphics::Macos27);
        assert_eq!(CoreGraphics::of_macos(28), CoreGraphics::Macos27);
    }

    #[test]
    fn a_drawn_closing_line_starts_the_contour_reversed() {
        let mut path = GlyphPath::default();
        path.move_to(Point::new(2.0, -2.0));
        for (x, y) in [(6.0, -2.0), (6.0, -6.0), (2.0, -6.0), (2.0, -2.0)] {
            path.line_to(Point::new(x, y));
        }
        path.close();
        let implicit = square([(2.0, -2.0), (6.0, -2.0), (6.0, -6.0), (2.0, -6.0)]);
        assert_eq!(path.elements.len(), implicit.elements.len() + 1);
        assert_eq!(path.elements[4], Element::Line(Point::new(2.0, -2.0)));
    }

    #[test]
    fn arial_o_dilates_as_coregraphics_does() {
        let quads = [
            (
                0.898_769_531_249_999_9,
                4.843_876_953_125,
                1.860_507_812_5,
                5.676_601_562_5,
            ),
            (
                2.663_911_132_812_5,
                6.368_583_984_375,
                3.819_169_921_875,
                6.368_583_984_375,
            ),
            (
                5.103_442_382_812_5,
                6.368_583_984_375,
                5.918_574_218_75,
                5.527_062_988_281_25,
            ),
            (
                6.733_706_054_687_5,
                4.685_541_992_187_5,
                6.733_706_054_687_5,
                3.201_884_765_625,
            ),
            (
                6.733_706_054_687_5,
                1.999_711_914_062_5,
                6.373_054_199_218_75,
                1.310_661_621_093_75,
            ),
            (
                6.012_402_343_75,
                0.621_611_328_125,
                5.323_352_050_781_25,
                0.240_434_570_312_499_98,
            ),
            (
                4.634_301_757_812_5,
                -0.140_742_187_5,
                3.819_169_921_875,
                -0.140_742_187_5,
            ),
            (
                2.511_440_429_687_5,
                -0.140_742_187_5,
                1.705_104_980_468_75,
                0.697_846_679_687_5,
            ),
            (
                0.898_769_531_249_999_9,
                1.536_435_546_875,
                0.898_769_531_249_999_9,
                3.113_920_898_437_499_8,
            ),
        ];
        let mut path = vec![Element::Move(Point::new(
            0.898_769_531_249_999_9,
            3.113_920_898_437_499_8,
        ))];
        for (cx, cy, x, y) in quads {
            path.push(Element::Quad(Point::new(cx, cy), Point::new(x, y)));
        }
        path.push(Element::Close);
        #[allow(
            clippy::cast_possible_truncation,
            reason = "as the probe passed 12.01 px"
        )]
        let dilated = dilate::dilate(&path, (DILATION_PER_PIXEL * 12.01) as f32, CoreGraphics::Macos27);
        let kinds: String = dilated
            .iter()
            .map(|element| match element {
                Element::Move(_) => 'M',
                Element::Line(_) => 'L',
                Element::Quad(..) => 'Q',
                Element::Cubic(..) => 'C',
                Element::Close => 'Z',
            })
            .collect();
        assert_eq!(kinds, "MCLCLCLCLCLCLCLCLCLCLCLCLCLLZ");
    }
}
