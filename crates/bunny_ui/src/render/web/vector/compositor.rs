use std::marker::PhantomData;

use crate::render::web::vector::color::Premultiplied;
use crate::render::web::vector::composite::{Blend, Rgba};
use crate::render::web::vector::dither::Dither;
use crate::render::web::vector::mask::{self, Mask};
use crate::render::web::vector::paint::Shader;
use crate::render::web::vector::pixmap::Pixmap;
use crate::render::web::vector::raster::{Span, SpanSink};

fn scaled(color: Rgba, weight: f32) -> Rgba {
    color.map(|channel| channel * weight)
}

fn lerp(from: Rgba, to: Rgba, amount: f32) -> Rgba {
    std::array::from_fn(|channel| from[channel] + (to[channel] - from[channel]) * amount)
}

/// Paints spans of shader colors onto a pixmap through any operator. The shape's coverage and
/// global alpha scale the source; the clip scales it too for operators that leave a transparent
/// source's backdrop alone, and otherwise blends the result back towards the backdrop.
pub(crate) struct Compositor<'a, S, B> {
    pub(crate) target: &'a mut Pixmap,
    pub(crate) shader: &'a S,
    pub(crate) clip: Option<&'a Mask>,
    pub(crate) alpha: f32,
    pub(crate) colors: &'a mut Vec<Rgba>,
    pub(crate) blend: PhantomData<B>,
}

impl<S: Shader, B: Blend> SpanSink for Compositor<'_, S, B> {
    fn span(&mut self, span: Span) {
        let len = span.len as usize;
        let row = self.target.row_mut(span.x, span.y, len);
        if row.is_empty() {
            return;
        }
        let clip = self.clip.map(|mask| mask.row(span.x, span.y, len));
        let coverage = f32::from(span.coverage) / 255.0 * self.alpha;
        let constant = self.shader.constant();
        if coverage > 0.0 && constant.is_none() {
            if self.colors.len() < len {
                self.colors.resize(len, [0.0; 4]);
            }
            self.shader.shade(span.x, span.y, &mut self.colors[..len]);
        }
        for (index, pixel) in row.iter_mut().enumerate() {
            let clipped = clip.map_or(1.0, |row| {
                row.get(index)
                    .map_or(0.0, |alpha| f32::from(*alpha) / 255.0)
            });
            let weight = if B::BOUNDED {
                coverage * clipped
            } else {
                coverage
            };
            if B::BOUNDED && weight <= 0.0 {
                continue;
            }
            let color = match constant {
                Some(color) => color,
                None => self.colors.get(index).copied().unwrap_or([0.0; 4]),
            };
            let source = if weight > 0.0 {
                scaled(color, weight)
            } else {
                [0.0; 4]
            };
            let backdrop = pixel.to_unit();
            let mut out = B::blend(source, backdrop);
            if !B::BOUNDED && clipped < 1.0 {
                out = lerp(backdrop, out, clipped);
            }
            *pixel = Premultiplied::from_unit(out);
        }
    }
}

/// A solid color painted source-over in integer math: the common case of every fill.
pub(crate) struct SolidOver<'a> {
    pub(crate) target: &'a mut Pixmap,
    pub(crate) color: Rgba,
    pub(crate) clip: Option<&'a Mask>,
    pub(crate) alpha: f32,
}

const LANES: u64 = 0x00ff_00ff_00ff_00ff;

/// Every lane of `lanes` times `by` over 255, rounded as `mask::multiply` rounds.
const fn scale_lanes(lanes: u64, by: u64) -> u64 {
    let product = lanes * by + 0x0080_0080_0080_0080;
    ((product + ((product >> 8) & LANES)) >> 8) & LANES
}

fn over(source: Premultiplied, backdrop: Premultiplied) -> Premultiplied {
    let rest = u64::from(255 - source.alpha());
    Premultiplied::from_lanes(source.lanes() + scale_lanes(backdrop.lanes(), rest))
}

impl SolidOver<'_> {
    /// Paints a row of per-pixel coverage starting at `(x, y)`.
    pub(crate) fn coverage_row(&mut self, x: i32, y: i32, alphas: &[u8]) {
        let source = Premultiplied::from_unit(scaled(self.color, self.alpha));
        if source.alpha() == 0 {
            return;
        }
        let len = alphas.len();
        let clip = self.clip.map(|mask| mask.row(x, y, len));
        let row = self.target.row_mut(x, y, len);
        for (index, (pixel, coverage)) in row.iter_mut().zip(alphas).enumerate() {
            let coverage = match clip {
                Some(clip) => mask::multiply(*coverage, clip.get(index).copied().unwrap_or(0)),
                None => *coverage,
            };
            let painted = match coverage {
                0 => continue,
                255 => source,
                _ => fade(source, coverage),
            };
            *pixel = if painted.alpha() == 255 {
                painted
            } else {
                over(painted, *pixel)
            };
        }
    }
}

impl SpanSink for SolidOver<'_> {
    fn span(&mut self, span: Span) {
        let len = span.len as usize;
        let weight = f32::from(span.coverage) / 255.0 * self.alpha;
        let source = Premultiplied::from_unit(scaled(self.color, weight));
        if source.alpha() == 0 {
            return;
        }
        let clip = self.clip.map(|mask| mask.row(span.x, span.y, len));
        let row = self.target.row_mut(span.x, span.y, len);
        match clip {
            None if source.alpha() == 255 => row.fill(source),
            None => {
                for pixel in row {
                    *pixel = over(source, *pixel);
                }
            }
            Some(clip) => {
                for (pixel, alpha) in row.iter_mut().zip(clip) {
                    match *alpha {
                        0 => {}
                        255 => *pixel = over(source, *pixel),
                        alpha => {
                            let channels = source
                                .channels()
                                .map(|channel| mask::multiply(channel, alpha));
                            let [red, green, blue, alpha] = channels;
                            *pixel = over(Premultiplied::clamped(red, green, blue, alpha), *pixel);
                        }
                    }
                }
            }
        }
    }
}

/// A solid color painted destination-out: the backdrop fades by the source's alpha, as
/// `clearRect()` does.
pub(crate) struct SolidOut<'a> {
    pub(crate) target: &'a mut Pixmap,
    pub(crate) color: Rgba,
    pub(crate) clip: Option<&'a Mask>,
    pub(crate) alpha: f32,
}

fn fade(pixel: Premultiplied, keep: u8) -> Premultiplied {
    Premultiplied::from_lanes(scale_lanes(pixel.lanes(), u64::from(keep)))
}

impl SpanSink for SolidOut<'_> {
    fn span(&mut self, span: Span) {
        let len = span.len as usize;
        let weight = f32::from(span.coverage) / 255.0 * self.alpha;
        let erase = crate::render::web::vector::color::byte(self.color[3] * weight);
        if erase == 0 {
            return;
        }
        let clip = self.clip.map(|mask| mask.row(span.x, span.y, len));
        let row = self.target.row_mut(span.x, span.y, len);
        match clip {
            None if erase == 255 => row.fill(Premultiplied::TRANSPARENT),
            None => {
                for pixel in row {
                    *pixel = fade(*pixel, 255 - erase);
                }
            }
            Some(clip) => {
                for (pixel, alpha) in row.iter_mut().zip(clip) {
                    let erase = mask::multiply(erase, *alpha);
                    if erase > 0 {
                        *pixel = fade(*pixel, 255 - erase);
                    }
                }
            }
        }
    }
}

/// A shader painted source-over in integer math, from the bytes the shader makes or its
/// colors rounded to bytes.
pub(crate) struct ShadedOver<'a, S> {
    pub(crate) target: &'a mut Pixmap,
    pub(crate) shader: &'a S,
    pub(crate) clip: Option<&'a Mask>,
    pub(crate) alpha: f32,
    pub(crate) bytes: &'a mut Vec<Premultiplied>,
    pub(crate) colors: &'a mut Vec<Rgba>,
}

impl<S: Shader> SpanSink for ShadedOver<'_, S> {
    fn span(&mut self, span: Span) {
        let len = span.len as usize;
        let weight =
            crate::render::web::vector::color::byte(f32::from(span.coverage) / 255.0 * self.alpha);
        if weight == 0 {
            return;
        }
        let row = self.target.row_mut(span.x, span.y, len);
        if row.is_empty() {
            return;
        }
        if self.bytes.len() < len {
            self.bytes.resize(len, Premultiplied::TRANSPARENT);
        }
        let bytes = &mut self.bytes[..len];
        if !self.shader.shade_bytes(span.x, span.y, bytes) {
            if self.colors.len() < len {
                self.colors.resize(len, [0.0; 4]);
            }
            let colors = &mut self.colors[..len];
            self.shader.shade(span.x, span.y, colors);
            for (byte, color) in bytes.iter_mut().zip(colors.iter()) {
                *byte = Premultiplied::from_unit(*color);
            }
        }
        let clip = self.clip.map(|mask| mask.row(span.x, span.y, len));
        if clip.is_none() && weight == 255 {
            for (pixel, source) in row.iter_mut().zip(bytes.iter()) {
                match source.alpha() {
                    0 => {}
                    255 => *pixel = *source,
                    _ => *pixel = over(*source, *pixel),
                }
            }
            return;
        }
        for (index, (pixel, source)) in row.iter_mut().zip(bytes.iter()).enumerate() {
            let weight = match clip {
                Some(clip) => mask::multiply(weight, clip.get(index).copied().unwrap_or(0)),
                None => weight,
            };
            let source = match weight {
                0 => continue,
                255 => *source,
                _ => fade(*source, weight),
            };
            match source.alpha() {
                0 => {}
                255 => *pixel = source,
                _ => *pixel = over(source, *pixel),
            }
        }
    }
}

/// Source-over with a dithered shader in single precision, as Skia's float pipeline draws a
/// gradient: global alpha scales the color, the dither nudges it and it is clamped to its
/// alpha, coverage scales it, then it lands over the backdrop and rounds to the nearest byte.
pub(crate) struct DitheredOver<'a, S> {
    pub(crate) target: &'a mut Pixmap,
    pub(crate) shader: &'a S,
    pub(crate) clip: Option<&'a Mask>,
    pub(crate) alpha: f32,
    pub(crate) dither: Dither,
    pub(crate) colors: &'a mut Vec<Rgba>,
}

impl<S: Shader> SpanSink for DitheredOver<'_, S> {
    fn span(&mut self, span: Span) {
        let len = span.len as usize;
        let row = self.target.row_mut(span.x, span.y, len);
        if row.is_empty() {
            return;
        }
        if self.colors.len() < len {
            self.colors.resize(len, [0.0; 4]);
        }
        let colors = &mut self.colors[..len];
        self.shader.shade(span.x, span.y, colors);
        let coverage = f32::from(span.coverage) * (1.0 / 255.0);
        let clip = self.clip.map(|mask| mask.row(span.x, span.y, len));
        let mut nudges = [0.0_f32; 64];
        if clip.is_none() && span.coverage == 255 {
            lay_dithered((span, row), colors, (self.alpha, coverage), self.dither);
            return;
        }
        for (index, (pixel, color)) in row.iter_mut().zip(colors.iter()).enumerate() {
            let slot = index % nudges.len();
            if slot == 0 {
                let x = span
                    .x
                    .saturating_add(i32::try_from(index).unwrap_or(i32::MAX));
                let count = (len - index).min(nudges.len());
                self.dither.nudges(x, span.y, &mut nudges[..count]);
            }
            let weight = match clip {
                Some(clip) => {
                    coverage * f32::from(clip.get(index).copied().unwrap_or(0)) * (1.0 / 255.0)
                }
                None => coverage,
            };
            if weight <= 0.0 {
                continue;
            }
            let nudge = nudges[slot];
            let alpha = color[3] * self.alpha;
            let nudged = |channel: f32| {
                nudge
                    .mul_add(1.0 / 255.0, channel * self.alpha)
                    .min(alpha)
                    .max(0.0)
                    * weight
            };
            let source = [
                nudged(color[0]),
                nudged(color[1]),
                nudged(color[2]),
                alpha * weight,
            ];
            if source[3] == 1.0 {
                *pixel = Premultiplied::clamped(
                    stored(source[0]),
                    stored(source[1]),
                    stored(source[2]),
                    255,
                );
                continue;
            }
            let backdrop = pixel.channels();
            let keep = 1.0 - source[3];
            let out: [u8; 4] = std::array::from_fn(|channel| {
                let below = f32::from(backdrop[channel]) * (1.0 / 255.0);
                stored(below.mul_add(keep, source[channel]))
            });
            *pixel = Premultiplied::clamped(out[0], out[1], out[2], out[3]);
        }
    }
}

/// [`SpanSink::span`] over a run neither clipped nor cut by coverage, as the pixels of a
/// gradient's tile are: the nudges of each part of the run found once, and the parts whose
/// every pixel lays opaque stored in one tight pass.
fn lay_dithered(
    (span, row): (Span, &mut [Premultiplied]),
    colors: &[Rgba],
    (global, coverage): (f32, f32),
    dither: Dither,
) {
    const PART: usize = 64;
    let colors = &colors[..row.len().min(colors.len())];
    let mut nudges = [0.0_f32; PART];
    for (part, (pixels, colors)) in row.chunks_mut(PART).zip(colors.chunks(PART)).enumerate() {
        let x = span
            .x
            .saturating_add(i32::try_from(part * PART).unwrap_or(i32::MAX));
        let nudges = &mut nudges[..colors.len()];
        dither.nudges(x, span.y, nudges);
        #[allow(clippy::float_cmp, reason = "the same test as the pixel by pixel blend")]
        let opaque = colors
            .iter()
            .all(|color| color[3] * global * coverage == 1.0);
        if opaque {
            for ((pixel, color), &nudge) in pixels.iter_mut().zip(colors).zip(nudges.iter()) {
                let alpha = color[3] * global;
                let nudged = |channel: f32| {
                    stored(
                        nudge
                            .mul_add(1.0 / 255.0, channel * global)
                            .min(alpha)
                            .max(0.0)
                            * coverage,
                    )
                };
                *pixel = Premultiplied::clamped(
                    nudged(color[0]),
                    nudged(color[1]),
                    nudged(color[2]),
                    255,
                );
            }
            continue;
        }
        for ((pixel, color), &nudge) in pixels.iter_mut().zip(colors).zip(nudges.iter()) {
            let alpha = color[3] * global;
            let nudged = |channel: f32| {
                nudge
                    .mul_add(1.0 / 255.0, channel * global)
                    .min(alpha)
                    .max(0.0)
                    * coverage
            };
            let source = [
                nudged(color[0]),
                nudged(color[1]),
                nudged(color[2]),
                alpha * coverage,
            ];
            #[allow(clippy::float_cmp, reason = "as the pixel by pixel blend")]
            if source[3] == 1.0 {
                *pixel = Premultiplied::clamped(
                    stored(source[0]),
                    stored(source[1]),
                    stored(source[2]),
                    255,
                );
                continue;
            }
            let backdrop = pixel.channels();
            let keep = 1.0 - source[3];
            let out: [u8; 4] = std::array::from_fn(|channel| {
                let below = f32::from(backdrop[channel]) * (1.0 / 255.0);
                stored(below.mul_add(keep, source[channel]))
            });
            *pixel = Premultiplied::clamped(out[0], out[1], out[2], out[3]);
        }
    }
}

/// A unit value as Skia stores it in a byte: clamped, then rounded to the nearest, ties to even.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to 0..=255 first"
)]
fn stored(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round_ties_even() as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::web::vector::color::Color;
    use crate::render::web::vector::composite::{BlendVisitor, Composite};
    use crate::render::web::vector::paint::Solid;

    struct Paint<'a> {
        target: &'a mut Pixmap,
        color: Rgba,
        clip: Option<&'a Mask>,
        spans: &'a [Span],
    }

    impl BlendVisitor for Paint<'_> {
        type Output = ();

        fn visit<B: Blend>(self) {
            let mut colors = Vec::new();
            let shader = Solid(self.color);
            let mut compositor = Compositor::<Solid, B> {
                target: self.target,
                shader: &shader,
                clip: self.clip,
                alpha: 1.0,
                colors: &mut colors,
                blend: PhantomData,
            };
            for span in self.spans {
                compositor.span(*span);
            }
        }
    }

    fn backdrop() -> Pixmap {
        let mut pixmap = Pixmap::new(4, 1).expect("a tiny pixmap");
        pixmap.fill(Color::new(0.0, 0.0, 1.0, 1.0));
        pixmap
    }

    #[test]
    fn integer_source_over_matches_the_float_operator() {
        for coverage in [0_u8, 1, 64, 128, 200, 255] {
            for alpha in [0.0_f32, 0.3, 1.0] {
                let span = Span {
                    x: 0,
                    y: 0,
                    len: 4,
                    coverage,
                };
                let color = Color::new(1.0, 0.5, 0.25, alpha).premultiplied();
                let mut fast = backdrop();
                SolidOver {
                    target: &mut fast,
                    color,
                    clip: None,
                    alpha: 0.8,
                }
                .span(span);
                let mut slow = backdrop();
                let mut colors = Vec::new();
                let shader = Solid(color);
                Compositor::<Solid, crate::render::web::vector::composite::SourceOver> {
                    target: &mut slow,
                    shader: &shader,
                    clip: None,
                    alpha: 0.8,
                    colors: &mut colors,
                    blend: PhantomData,
                }
                .span(span);
                for (fast, slow) in fast.pixels().iter().zip(slow.pixels()) {
                    let differ = fast
                        .channels()
                        .iter()
                        .zip(slow.channels())
                        .any(|(a, b)| a.abs_diff(b) > 1);
                    assert!(
                        !differ,
                        "coverage {coverage}, alpha {alpha}: {fast:?} vs {slow:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn unbounded_operators_clear_uncovered_pixels_inside_the_clip() {
        let mut clip = Mask::new(4, 1).expect("a tiny mask");
        let mut rasterizer = crate::render::web::vector::raster::Rasterizer::new();
        let mut path = crate::render::web::vector::path::Path::new();
        path.rect(0.0, 0.0, 2.5, 1.0);
        clip.intersect_path(
            &mut rasterizer,
            &path,
            crate::render::web::vector::raster::FillRule::NonZero,
            crate::render::web::vector::Transform::IDENTITY,
        );
        let mut target = backdrop();
        let spans = [
            Span {
                x: 0,
                y: 0,
                len: 1,
                coverage: 255,
            },
            Span {
                x: 1,
                y: 0,
                len: 3,
                coverage: 0,
            },
        ];
        let red = Color::new(1.0, 0.0, 0.0, 1.0).premultiplied();
        Composite::Copy.dispatch(Paint {
            target: &mut target,
            color: red,
            clip: Some(&clip),
            spans: &spans,
        });
        let pixels: Vec<[u8; 4]> = target
            .pixels()
            .iter()
            .map(|pixel| pixel.channels())
            .collect();
        assert_eq!(
            pixels,
            [
                [255, 0, 0, 255],
                [0, 0, 0, 0],
                [0, 0, 127, 127],
                [0, 0, 255, 255]
            ]
        );
    }

    #[test]
    fn bounded_operators_scale_the_source_by_the_clip() {
        let mut clip = Mask::new(4, 1).expect("a tiny mask");
        let mut rasterizer = crate::render::web::vector::raster::Rasterizer::new();
        let mut path = crate::render::web::vector::path::Path::new();
        path.rect(0.0, 0.0, 1.5, 1.0);
        clip.intersect_path(
            &mut rasterizer,
            &path,
            crate::render::web::vector::raster::FillRule::NonZero,
            crate::render::web::vector::Transform::IDENTITY,
        );
        let mut target = backdrop();
        let spans = [Span {
            x: 0,
            y: 0,
            len: 4,
            coverage: 255,
        }];
        let red = Color::new(1.0, 0.0, 0.0, 1.0).premultiplied();
        Composite::Xor.dispatch(Paint {
            target: &mut target,
            color: red,
            clip: Some(&clip),
            spans: &spans,
        });
        let pixels: Vec<[u8; 4]> = target
            .pixels()
            .iter()
            .map(|pixel| pixel.channels())
            .collect();
        assert_eq!(
            pixels,
            [
                [0, 0, 0, 0],
                [0, 0, 127, 127],
                [0, 0, 255, 255],
                [0, 0, 255, 255]
            ]
        );
    }
}
