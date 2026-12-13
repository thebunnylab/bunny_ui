use crate::render::web::vector::raster::{IntRect, Span, SpanSink};

/// The widest box, which keeps a shadow's reach near a thousand pixels.
const MAX_BOX: f64 = 682.0;

/// One box filter: `size` pixels wide, reaching `left` pixels before the output pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pass {
    size: usize,
    left: usize,
}

/// Three box filters that together approximate a Gaussian of deviation `sigma`, sized the way
/// Filter Effects specifies for `feGaussianBlur`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the box size is clamped to a sane range before the cast"
)]
fn passes(sigma: f64) -> Option<[Pass; 3]> {
    if sigma.is_nan() || sigma <= 0.0 {
        return None;
    }
    let width = (sigma * 3.0 * (2.0 * std::f64::consts::PI).sqrt() / 4.0 + 0.5).floor();
    let size = width.clamp(0.0, MAX_BOX) as usize;
    if size < 2 {
        return None;
    }
    let half = size / 2;
    Some(if size % 2 == 1 {
        [Pass { size, left: half }; 3]
    } else {
        [
            Pass { size, left: half },
            Pass {
                size,
                left: half - 1,
            },
            Pass {
                size: size + 1,
                left: half,
            },
        ]
    })
}

/// How far the blur of deviation `sigma` spreads a pixel in each direction.
pub(crate) fn reach(sigma: f64) -> usize {
    passes(sigma).map_or(0, |passes| {
        passes
            .iter()
            .map(|pass| pass.left.max(pass.size - 1 - pass.left))
            .sum()
    })
}

/// An alpha plane placed on the device, as shadows are drawn.
#[derive(Debug, Default)]
pub(crate) struct Plane {
    pub(crate) bounds: IntRect,
    pub(crate) alpha: Vec<u8>,
    line: Vec<u8>,
    blurred: Vec<u8>,
}

impl Plane {
    pub(crate) fn reset(&mut self, bounds: IntRect) {
        self.bounds = bounds;
        self.alpha.clear();
        self.alpha
            .resize(bounds.width() as usize * bounds.height() as usize, 0);
    }

    pub(crate) fn blur(&mut self, sigma: f64) {
        let Some(passes) = passes(sigma) else {
            return;
        };
        let (width, height) = (self.bounds.width() as usize, self.bounds.height() as usize);
        for pass in passes {
            for row in 0..height {
                self.line.clear();
                self.line
                    .extend_from_slice(&self.alpha[row * width..(row + 1) * width]);
                box_line(&self.line, &mut self.blurred, pass);
                self.alpha[row * width..(row + 1) * width].copy_from_slice(&self.blurred);
            }
        }
        for pass in passes {
            for column in 0..width {
                self.line.clear();
                self.line
                    .extend((0..height).map(|row| self.alpha[row * width + column]));
                box_line(&self.line, &mut self.blurred, pass);
                for (row, alpha) in self.blurred.iter().enumerate() {
                    self.alpha[row * width + column] = *alpha;
                }
            }
        }
    }

    /// Emits the plane as spans of equal alpha, shifted by `offset`.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "planes stay far below i32 sides"
    )]
    pub(crate) fn spans<S: SpanSink>(&self, offset: (i32, i32), sink: &mut S) {
        let width = self.bounds.width() as usize;
        if width == 0 {
            return;
        }
        for (row, alphas) in self.alpha.chunks_exact(width).enumerate() {
            let y = self.bounds.top + row as i32 + offset.1;
            let mut start = 0;
            while start < width {
                let coverage = alphas[start];
                let mut end = start + 1;
                while end < width && alphas[end] == coverage {
                    end += 1;
                }
                if coverage > 0 {
                    let x = self.bounds.left + start as i32 + offset.0;
                    sink.span(Span {
                        x,
                        y,
                        len: (end - start) as u32,
                        coverage,
                    });
                }
                start = end;
            }
        }
    }
}

impl Plane {
    /// The plane pixels under `span`, cut to the plane.
    #[allow(
        clippy::cast_sign_loss,
        reason = "the span is checked to start inside the plane"
    )]
    pub(crate) fn row_mut(&mut self, span: Span) -> &mut [u8] {
        if !self.bounds.contains(span.x, span.y) {
            return &mut [];
        }
        let width = self.bounds.width() as usize;
        let start =
            (span.y - self.bounds.top) as usize * width + (span.x - self.bounds.left) as usize;
        let end = (start + span.len as usize).min((start / width + 1) * width);
        &mut self.alpha[start..end]
    }
}

impl SpanSink for Plane {
    #[allow(
        clippy::cast_sign_loss,
        reason = "spans inside the plane have non-negative offsets"
    )]
    fn span(&mut self, span: Span) {
        if !self.bounds.contains(span.x, span.y) {
            return;
        }
        let width = self.bounds.width() as usize;
        let start =
            (span.y - self.bounds.top) as usize * width + (span.x - self.bounds.left) as usize;
        let end = (start + span.len as usize).min((start / width + 1) * width);
        self.alpha[start..end].fill(span.coverage);
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "a box average of bytes is a byte"
)]
fn box_line(input: &[u8], output: &mut Vec<u8>, pass: Pass) {
    output.clear();
    output.resize(input.len(), 0);
    let value = |index: usize| input.get(index).map_or(0, |value| u32::from(*value));
    let Pass { size, left } = pass;
    let mut sum: u32 = (0..size - left).map(value).sum();
    let divisor = size as u32;
    for (index, out) in output.iter_mut().enumerate() {
        *out = ((sum + divisor / 2) / divisor) as u8;
        sum += value(index + size - left);
        if index >= left {
            sum -= value(index - left);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_sizes_follow_filter_effects() {
        assert_eq!(passes(0.0), None);
        assert_eq!(passes(f64::NAN), None);
        assert_eq!(passes(0.5), None);
        assert_eq!(
            passes(2.0),
            Some([
                Pass { size: 4, left: 2 },
                Pass { size: 4, left: 1 },
                Pass { size: 5, left: 2 }
            ])
        );
        assert_eq!(
            passes(3.0),
            Some([
                Pass { size: 6, left: 3 },
                Pass { size: 6, left: 2 },
                Pass { size: 7, left: 3 }
            ])
        );
        assert_eq!(
            passes(4.0),
            Some([
                Pass { size: 8, left: 4 },
                Pass { size: 8, left: 3 },
                Pass { size: 9, left: 4 }
            ])
        );
        assert_eq!(passes(1.6), Some([Pass { size: 3, left: 1 }; 3]));
        assert_eq!(reach(2.0), 2 + 2 + 2);
    }

    #[test]
    fn blur_keeps_mass_and_spreads_symmetrically() {
        let mut plane = Plane::default();
        plane.reset(IntRect::new(0, 0, 41, 41));
        plane.alpha[20 * 41 + 20] = 255;
        plane.alpha[20 * 41 + 19] = 255;
        plane.alpha[20 * 41 + 21] = 255;
        plane.blur(1.6);
        let total: u32 = plane.alpha.iter().map(|alpha| u32::from(*alpha)).sum();
        assert!(total.abs_diff(3 * 255) < 40, "mass {total}");
        for row in 0..41 {
            for column in 0..41 {
                let here = plane.alpha[row * 41 + column];
                let mirrored = plane.alpha[(40 - row) * 41 + (40 - column)];
                assert_eq!(here, mirrored, "({column}, {row})");
            }
        }
        assert_eq!(plane.alpha[0], 0);
        assert!(plane.alpha[20 * 41 + 20] > plane.alpha[20 * 41 + 23]);
    }

    #[test]
    fn blur_approximates_a_gaussian_edge() {
        let (width, height) = (80, 61);
        let mut plane = Plane::default();
        plane.reset(IntRect::new(0, 0, width, height));
        for row in 0..61 {
            plane.alpha[row * 80 + 40..(row + 1) * 80].fill(255);
        }
        let sigma = 4.0;
        plane.blur(sigma);
        let middle = &plane.alpha[30 * 80..31 * 80];
        for (column, alpha) in (0_u8..).zip(middle).take(60).skip(20) {
            let distance = (f64::from(column) + 0.5 - 40.0) / sigma;
            let expected = 255.0 * 0.5 * (1.0 + erf(distance / 2.0_f64.sqrt()));
            let got = f64::from(*alpha);
            assert!(
                (got - expected).abs() < 8.0,
                "column {column}: {got} vs {expected:.1}"
            );
        }
    }

    fn erf(x: f64) -> f64 {
        let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
        let poly = t
            * (0.254_829_592
                + t * (-0.284_496_736
                    + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
        let value = 1.0 - poly * (-x * x).exp();
        if x < 0.0 { -value } else { value }
    }

    #[test]
    fn spans_round_trip_through_the_plane() {
        let mut plane = Plane::default();
        plane.reset(IntRect::new(10, 5, 14, 7));
        plane.span(Span {
            x: 11,
            y: 6,
            len: 2,
            coverage: 90,
        });
        plane.span(Span {
            x: 30,
            y: 6,
            len: 2,
            coverage: 90,
        });
        let mut spans = Vec::new();
        plane.spans((1, -1), &mut |span| spans.push(span));
        assert_eq!(
            spans,
            [Span {
                x: 12,
                y: 5,
                len: 2,
                coverage: 90
            }]
        );
    }
}
