//! The solid-color blends of `SkBlitter_ARGB32.cpp`, `SkBlitRow::Color32` and
//! `SkBlitMask_opts`, on premultiplied bytes. Each blitter entry point rounds its own way.

/// The `SkARGB32_Blitter` entry point that wrote a pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkiaBlit {
    /// `blitH`, `blitRect`, `blitV` and `blitAntiH`: the color scaled by the coverage plus one,
    /// plus the pixel scaled by the inverse of that alpha plus one.
    Run,
    /// `blitAntiH2` and `blitAntiV2`: `SkFourByteInterp` for opaque colors, the pixel moved
    /// toward the color by the coverage in 256ths; `SkBlendARGB32` otherwise.
    Pair,
    /// `blitMask` of an A8 mask: `approxMulDiv255` on both sides.
    Mask,
}

/// A paint color as `SkARGB32_Blitter` holds it: premultiplied, and whether it is opaque. Opaque
/// black has a blitter of its own, which scales the pixel by the inverse coverage plus one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkiaColor {
    premultiplied: [u8; 4],
    opaque: bool,
}

const fn mul_div_255_round(a: u32, b: u32) -> u32 {
    let product = a * b + 128;
    (product + (product >> 8)) >> 8
}

const fn scale(value: u8, scale: u32) -> u32 {
    (value as u32 * scale) >> 8
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "every blend stays within a byte"
)]
const fn byte(value: u32) -> u8 {
    value as u8
}

const fn premultiply(c: u8, a: u8) -> u8 {
    if a == 255 {
        c
    } else {
        byte(mul_div_255_round(c as u32, a as u32))
    }
}

fn each(f: impl Fn(usize) -> u32) -> [u8; 4] {
    [byte(f(0)), byte(f(1)), byte(f(2)), byte(f(3))]
}

impl SkiaColor {
    /// `SkPreMultiplyColor` of a straight RGBA color.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            premultiplied: [premultiply(r, a), premultiply(g, a), premultiply(b, a), a],
            opaque: a == 255,
        }
    }

    #[must_use]
    pub const fn is_transparent(self) -> bool {
        self.premultiplied[3] == 0
    }

    /// The premultiplied pixel after `SkRasterPipelineBlitter` blends this color at
    /// `coverage` in 8-bit lanes: source-over, then a lerp toward it by the coverage, each
    /// product divided by 255 with rounding as the NEON lowp stages do.
    #[must_use]
    pub fn blend_pipeline(self, under: [u8; 4], coverage: u8) -> [u8; 4] {
        if coverage == 0 || self.is_transparent() {
            return under;
        }
        let div255 = |v: u32| (v + ((v + 128) >> 8) + 128) >> 8;
        let color = self.premultiplied;
        let rest = 255 - u32::from(color[3]);
        let over = each(|i| u32::from(color[i]) + div255(u32::from(under[i]) * rest));
        if coverage == 255 {
            return over;
        }
        let (aa, kept) = (u32::from(coverage), 255 - u32::from(coverage));
        each(|i| div255(u32::from(under[i]) * kept + u32::from(over[i]) * aa))
    }

    /// The premultiplied pixel after Skia blends this color at `coverage` through `blit`.
    #[must_use]
    pub fn blend(self, under: [u8; 4], coverage: u8, blit: SkiaBlit) -> [u8; 4] {
        if coverage == 0 || self.is_transparent() {
            return under;
        }
        let color = self.premultiplied;
        let aa = u32::from(coverage);
        if self.opaque && coverage == 255 {
            return color;
        }
        if color == [0, 0, 0, 255] {
            let kept = 256 - aa;
            let [r, g, b, a] = under;
            return [
                byte(scale(r, kept)),
                byte(scale(g, kept)),
                byte(scale(b, kept)),
                byte(aa + scale(a, kept)),
            ];
        }
        match blit {
            SkiaBlit::Run => {
                let source = if coverage == 255 {
                    color
                } else {
                    each(|i| scale(color[i], aa + 1))
                };
                let kept = 256 - u32::from(source[3]);
                each(|i| u32::from(source[i]) + scale(under[i], kept))
            }
            SkiaBlit::Pair if self.opaque => {
                let weight = i32::from(coverage) + i32::from(coverage >> 7);
                each(|i| {
                    let (source, below) = (i32::from(color[i]), i32::from(under[i]));
                    (below + (((source - below) * weight) >> 8)).cast_unsigned()
                })
            }
            SkiaBlit::Pair => {
                let weight = aa + 1;
                let product = 0xFFFF - u32::from(color[3]) * weight;
                let kept = (product + (product >> 8)) >> 8;
                each(|i| (u32::from(color[i]) * weight + u32::from(under[i]) * kept) >> 8)
            }
            SkiaBlit::Mask => {
                let approx = |a: u8, b: u32| (u32::from(a) * b + u32::from(a)) >> 8;
                if self.opaque {
                    each(|i| approx(color[i], aa) + approx(under[i], 255 - aa))
                } else {
                    let left = each(|i| approx(color[i], aa));
                    let kept = 255 - u32::from(left[3]);
                    each(|i| u32::from(left[i]) + approx(under[i], kept))
                }
            }
        }
    }
}
