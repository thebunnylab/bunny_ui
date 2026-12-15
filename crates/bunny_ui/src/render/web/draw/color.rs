use crate::render::web::vector::{SkiaBlit, SkiaColor};

/// A straight (not premultiplied) eight-bit color, as pixels and paints hold it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[must_use]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const TRANSPARENT: Self = Self::new(0, 0, 0, 0);
    pub const BLACK: Self = Self::opaque(0, 0, 0);
    pub const WHITE: Self = Self::opaque(255, 255, 255);

    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn opaque(r: u8, g: u8, b: u8) -> Self {
        Self::new(r, g, b, 255)
    }

    pub const fn is_transparent(self) -> bool {
        self.a == 0
    }

    /// The premultiplied bytes a layer holds for this straight pixel.
    pub fn premultiplied(self) -> [u8; 4] {
        premultiplied(self)
    }

    /// The straight pixel premultiplied `bytes` stand for, as a finished raster hands it out.
    pub fn from_premultiplied(bytes: [u8; 4]) -> Self {
        straight(bytes)
    }
}

/// A composited layer's premultiplied pixel laid over the premultiplied pixel `under`, as
/// a layer is laid back when it is popped: what Chrome's compositor rounds per channel.
pub fn composite(under: [u8; 4], layer: [u8; 4]) -> [u8; 4] {
    match layer[3] {
        0 => under,
        255 => layer,
        _ => src_over(layer, under),
    }
}

/// `a * b / 255`, rounded: Skia's `SkMulDiv255Round`, which NEON's 8-bit lanes compute alike.
pub(crate) const fn mul_div_255_round(a: u32, b: u32) -> u32 {
    let product = a * b + 128;
    (product + (product >> 8)) >> 8
}

/// The premultiplied bytes Skia keeps for a straight pixel.
pub(crate) fn premultiplied(pixel: Rgba) -> [u8; 4] {
    let alpha = u32::from(pixel.a);
    if alpha == 255 {
        return [pixel.r, pixel.g, pixel.b, 255];
    }
    let scale = |c: u8| u8::try_from(mul_div_255_round(u32::from(c), alpha)).unwrap_or(u8::MAX);
    [scale(pixel.r), scale(pixel.g), scale(pixel.b), pixel.a]
}

/// A premultiplied pixel as straight bytes, rounded.
pub(crate) fn straight([r, g, b, a]: [u8; 4]) -> Rgba {
    if a == 255 || a == 0 {
        return Rgba::new(r, g, b, a);
    }
    let alpha = u32::from(a);
    let unscale = |c: u8| u8::try_from((u32::from(c) * 255 + alpha / 2) / alpha).unwrap_or(255);
    Rgba::new(unscale(r), unscale(g), unscale(b), a)
}

/// A pixel's four bytes.
pub(crate) const fn bytes(pixel: Rgba) -> [u8; 4] {
    [pixel.r, pixel.g, pixel.b, pixel.a]
}

/// Four bytes as a pixel.
pub(crate) const fn pixel([r, g, b, a]: [u8; 4]) -> Rgba {
    Rgba::new(r, g, b, a)
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Skia keeps the low byte of each lane"
)]
fn each(f: impl Fn(usize) -> u32) -> [u8; 4] {
    [f(0) as u8, f(1) as u8, f(2) as u8, f(3) as u8]
}

/// `SkPMSrcOver` as `blit_row_s32a_opaque` runs it on NEON: the premultiplied `source` plus
/// `under` times the source's transparency over 255, rounded, the sum saturating.
pub(crate) fn src_over(source: [u8; 4], under: [u8; 4]) -> [u8; 4] {
    let rest = 255 - u32::from(source[3]);
    each(|i| (u32::from(source[i]) + mul_div_255_round(u32::from(under[i]), rest)).min(255))
}

/// `SkBlendARGB32`: the premultiplied `source` in 256ths of `alpha` plus one, and `under` in
/// 256ths of what that leaves, summed before the shift.
pub(crate) fn blend_argb32(source: [u8; 4], under: [u8; 4], alpha: u8) -> [u8; 4] {
    let weight = u32::from(alpha) + 1;
    let product = 0xFFFF - u32::from(source[3]) * weight;
    let kept = (product + (product >> 8)) >> 8;
    each(|i| (u32::from(source[i]) * weight + u32::from(under[i]) * kept) >> 8)
}

/// A layer's premultiplied `source` laid on the premultiplied `under` at `opacity`, as
/// Skia's sprite blitter lays a layer back on restore: source-over when the layer is opaque,
/// `SkBlendARGB32` otherwise.
pub(crate) fn lay_pixel(under: Rgba, source: Rgba, opacity: u8) -> Rgba {
    let (source, below) = (bytes(source), bytes(under));
    pixel(if opacity == 255 {
        src_over(source, below)
    } else {
        blend_argb32(source, below, opacity)
    })
}

/// A premultiplied `source` over `under` at `coverage`, as Skia's raster pipeline blends a
/// shader in 8-bit lanes: the source scaled by the coverage, then source-over, each product
/// divided by 255 with NEON's rounding.
pub(crate) fn pipeline_over(source: [u8; 4], under: [u8; 4], coverage: u8) -> [u8; 4] {
    let scaled = if coverage == 255 {
        source
    } else {
        each(|i| mul_div_255_round(u32::from(source[i]), u32::from(coverage)))
    };
    let rest = 255 - u32::from(scaled[3]);
    each(|i| (u32::from(scaled[i]) + mul_div_255_round(u32::from(under[i]), rest)).min(255))
}

/// A premultiplied bitmap `texel` over the premultiplied `under` at a partial `coverage`, as
/// Skia's bitmap shader blitter blends a span (`blit_row_s32a_blend`, which an opaque texel
/// meets as `blit_row_s32_blend`): the texel scaled by the coverage in 256ths and the pixel
/// by what the scaled texel leaves, the sum floored, rather than the raster pipeline's
/// rounded division by 255.
#[allow(
    clippy::cast_possible_truncation,
    reason = "a sum of bytes scaled in 256ths over 256"
)]
pub(crate) fn bitmap_over(texel: [u8; 4], under: [u8; 4], coverage: u8) -> [u8; 4] {
    let scale = u32::from(coverage) + 1;
    let rest = 0xFFFF - u32::from(texel[3]) * scale;
    let kept = (rest + (rest >> 8)) >> 8;
    each(|i| ((u32::from(texel[i]) * scale + u32::from(under[i]) * kept) >> 8).min(255))
}

/// A straight `color` blitted over the premultiplied `under` at `coverage` as
/// `SkARGB32_Blitter::blitAntiH` blits a solid color.
pub(crate) fn blit_solid(under: Rgba, color: Rgba, coverage: u8) -> Rgba {
    let paint = SkiaColor::new(color.r, color.g, color.b, color.a);
    pixel(paint.blend(bytes(under), coverage, SkiaBlit::Run))
}

/// A premultiplied `color` of `alpha` blitted over the premultiplied `under` through a
/// blurred mask's `coverage`, as Skia blits a shadow: the color and the pixel each scaled in
/// 256ths.
pub(crate) fn blit_shadow(color: [u32; 3], alpha: u32, coverage: u8, under: Rgba) -> Rgba {
    let scale = u32::from(coverage) + 1;
    let kept = 256 - ((alpha * scale) >> 8);
    let [red, green, blue] = color;
    let source = [red, green, blue, alpha];
    let below = bytes(under);
    pixel(each(|i| {
        (((source[i] * scale) >> 8) + ((u32::from(below[i]) * kept) >> 8)).min(255)
    }))
}

/// A straight `color` written over the premultiplied `under` as `SkARGB32_Blitter` writes
/// full coverage: the premultiplied color plus the pixel in 256ths of its transparency.
pub(crate) fn write_full(under: Rgba, color: Rgba) -> Rgba {
    if color.a == 255 {
        return color;
    }
    let kept = 256 - u32::from(color.a);
    let (source, below) = (premultiplied(color), bytes(under));
    pixel(each(|i| {
        (u32::from(source[i]) + ((u32::from(below[i]) * kept) >> 8)).min(255)
    }))
}

/// A coverage between 0 and 1 as the byte Skia's blitters take, rounded.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to a byte"
)]
pub(crate) fn coverage_byte(coverage: f64) -> u8 {
    if coverage.is_nan() {
        return 0;
    }
    (coverage.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A mask byte cut by a clip's coverage, as `SkAAClipBlitter` merges them.
#[allow(
    clippy::cast_possible_truncation,
    reason = "a product of bytes over 255"
)]
pub(crate) fn clipped(mask: u8, clip: f64) -> u8 {
    if clip >= 1.0 {
        return mask;
    }
    mul_div_255_round(u32::from(mask), u32::from(coverage_byte(clip))) as u8
}

/// A layer's opacity as the byte Skia's paint keeps.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to a byte"
)]
pub(crate) fn opacity_byte(opacity: f64) -> u8 {
    if opacity.is_nan() {
        return 0;
    }
    (opacity.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Rgba = Rgba::opaque(255, 0, 0);
    const BLUE: Rgba = Rgba::opaque(0, 0, 255);

    #[test]
    fn opaque_sources_replace_what_they_cover_whole() {
        assert_eq!(blit_solid(BLUE, RED, 255), RED);
        assert_eq!(
            straight(pipeline_over(premultiplied(RED), premultiplied(BLUE), 255)),
            RED
        );
        assert_eq!(lay_pixel(BLUE, RED, 255), RED);
        assert_eq!(write_full(BLUE, RED), RED);
    }

    #[test]
    fn no_coverage_keeps_the_pixel() {
        assert_eq!(blit_solid(BLUE, RED, 0), BLUE);
        assert_eq!(
            straight(pipeline_over(premultiplied(RED), premultiplied(BLUE), 0)),
            BLUE
        );
        assert_eq!(lay_pixel(BLUE, Rgba::TRANSPARENT, 128), BLUE);
        assert_eq!(
            [
                coverage_byte(f64::NAN),
                coverage_byte(-1.0),
                coverage_byte(2.0)
            ],
            [0, 0, 255]
        );
    }

    #[test]
    fn translucent_sources_blend_in_premultiplied_bytes() {
        let shade = Rgba::new(0, 0, 0, 128);
        assert_eq!(
            blit_solid(Rgba::WHITE, shade, 255),
            Rgba::opaque(127, 127, 127)
        );
        let over = pipeline_over(premultiplied(shade), premultiplied(Rgba::WHITE), 255);
        assert_eq!(straight(over), Rgba::opaque(127, 127, 127));
        let layer = pixel(premultiplied(Rgba::new(200, 100, 50, 128)));
        assert_eq!(lay_pixel(Rgba::TRANSPARENT, layer, 255), layer);
        assert_eq!(
            lay_pixel(Rgba::WHITE, RED, 128),
            Rgba::opaque(255, 126, 126)
        );
    }

    #[test]
    fn shadow_blits_over_opaque_pixels_stay_opaque() {
        let color = [40, 0, 20];
        for coverage in [1, 77, 128, 255] {
            assert_eq!(blit_shadow(color, 90, coverage, Rgba::WHITE).a, 255);
        }
        assert_eq!(clipped(200, 1.0), 200);
        assert_eq!(clipped(200, 0.5), 100);
    }

    #[test]
    fn every_premultiplied_pixel_survives_the_trip_through_straight_bytes() {
        for alpha in 0..=255_u8 {
            for channel in 0..=alpha {
                let bytes = [channel, alpha - channel, channel / 2, alpha];
                let back = Rgba::from_premultiplied(bytes).premultiplied();
                let expected = if alpha == 0 { [0; 4] } else { bytes };
                assert_eq!(back, expected, "{bytes:?}");
            }
        }
    }

    #[test]
    fn compositing_lays_a_layer_as_popping_it_does() {
        let under = Rgba::new(18, 16, 13, 255);
        let layer = Rgba::new(0, 0, 0, 61);
        let laid = lay_pixel(under, pixel(premultiplied(layer)), 255);
        assert_eq!(composite(bytes(under), premultiplied(layer)), bytes(laid));
        assert_eq!(composite(bytes(under), [0; 4]), bytes(under));
        assert_eq!(composite(bytes(under), [1, 2, 3, 255]), [1, 2, 3, 255]);
    }
}
