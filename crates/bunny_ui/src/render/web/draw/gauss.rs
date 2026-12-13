//! Skia's raster blur of premultiplied 8888 pixels, which `filter: blur()`, `backdrop-filter`
//! and `drop-shadow()` run: three box passes run as one, their window following from sigma,
//! the sums kept in integers and divided in 32.32 fixed point; across, then down.

/// The passes of one sigma, `None` when its window is one pixel and the blur changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Gauss {
    passes: [usize; 3],
    border: usize,
    factor: u64,
    half: u64,
}

/// The widest window the passes sum without overflowing Skia's 32-bit sums.
const WIDEST: usize = 254;

impl Gauss {
    /// The passes of `sigma`, or `None` when its window is one pixel (nothing to blur) or wider
    /// than the passes hold.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "windows are checked to lie in 2..=254 first"
    )]
    pub(crate) fn new(sigma: f64) -> Option<Self> {
        let window = (sigma * 3.0 * (2.0 * std::f64::consts::PI).sqrt() / 4.0 + 0.5).floor();
        if !(2.0..=WIDEST as f64).contains(&window) {
            return None;
        }
        let window = window as usize;
        let odd = window % 2 == 1;
        let passes = [
            window - 1,
            window - 1,
            if odd { window - 1 } else { window },
        ];
        let border = if odd {
            3 * ((window - 1) / 2)
        } else {
            3 * (window / 2) - 1
        };
        let wide = window as u64;
        let divisor = if odd {
            wide.pow(3)
        } else {
            wide.pow(3) + wide.pow(2)
        };
        let factor = ((1.0 / divisor as f64) * (1_u64 << 32) as f64).round() as u64;
        Some(Self {
            passes,
            border,
            factor,
            half: divisor.div_ceil(2),
        })
    }

    /// Discrete convolution equivalent to the three sliding sums, with the
    /// same single rounding step at the end of each axis.
    pub(super) fn kernel(&self) -> Option<(Vec<u32>, u32, u32)> {
        let mut weights = vec![1u32];
        for radius in self.passes {
            let mut next = vec![0; weights.len() + radius];
            for (i, weight) in weights.into_iter().enumerate() {
                for value in &mut next[i..=i + radius] {
                    *value += weight;
                }
            }
            weights = next;
        }
        Some((
            weights,
            u32::try_from(self.half).ok()?,
            u32::try_from(self.factor).ok()?,
        ))
    }

    /// Whether `sigma` changes nothing: its window is one pixel.
    pub(crate) fn is_identity(sigma: f64) -> bool {
        (sigma * 3.0 * (2.0 * std::f64::consts::PI).sqrt() / 4.0 + 0.5).floor() < 2.0
    }

    /// Blurs `pixels`, rows `width` long, across and then down; what lies past them is clear.
    pub(crate) fn blur(&self, pixels: &mut [[u8; 4]], width: usize) {
        let height = pixels.len().checked_div(width).unwrap_or(0);
        let mut line = Vec::with_capacity(width.max(height));
        let mut rings = self.passes.map(|size| vec![[0_u64; 4]; size]);
        for row in pixels.chunks_exact_mut(width) {
            line.clear();
            line.extend_from_slice(row);
            self.line(&line, row.iter_mut(), &mut rings);
        }
        for column in 0..width {
            line.clear();
            line.extend(pixels.iter().skip(column).step_by(width).copied());
            self.line(
                &line,
                pixels.iter_mut().skip(column).step_by(width),
                &mut rings,
            );
            debug_assert_eq!(line.len(), height);
        }
    }

    /// One line blurred into `out`, each output centered on its own input.
    fn line<'p>(
        &self,
        source: &[[u8; 4]],
        out: impl Iterator<Item = &'p mut [u8; 4]>,
        rings: &mut [Vec<[u64; 4]>; 3],
    ) {
        for ring in rings.iter_mut() {
            ring.fill([0; 4]);
        }
        let mut sums = [[0_u64; 4], [0_u64; 4], [self.half; 4]];
        let mut cursors = [0_usize; 3];
        let mut step = |leading: [u8; 4]| {
            let [first, second, third] = &mut sums;
            let mut blurred = [0_u8; 4];
            for channel in 0..4 {
                first[channel] += u64::from(leading[channel]);
                second[channel] += first[channel];
                third[channel] += second[channel];
                let value = (third[channel] * self.factor) >> 32;
                blurred[channel] = u8::try_from(value.min(255)).unwrap_or(u8::MAX);
            }
            let [inner, middle, outer] = &mut *rings;
            let [near, mid, far] = &mut cursors;
            let leading = leading.map(u64::from);
            for (sum, ring, cursor, entering) in [
                (&mut *third, outer, far, *second),
                (&mut *second, middle, mid, *first),
                (&mut *first, inner, near, leading),
            ] {
                let kept = &mut ring[*cursor];
                for channel in 0..4 {
                    sum[channel] -= kept[channel];
                }
                *kept = entering;
                *cursor = (*cursor + 1) % ring.len();
            }
            blurred
        };
        let mut entering = source.iter().copied().chain(std::iter::repeat([0; 4]));
        for _ in 0..self.border {
            step(entering.next().unwrap_or([0; 4]));
        }
        for (target, leading) in out.zip(entering) {
            *target = step(leading);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gauss_window_follows_sigma_as_skia_sizes_it() {
        let twelve = Gauss::new(12.0).unwrap_or_else(|| unreachable!());
        assert_eq!(
            (twelve.passes, twelve.border, twelve.half),
            ([22, 22, 22], 33, 6084)
        );
        let one = Gauss::new(1.0).unwrap_or_else(|| unreachable!());
        assert_eq!((one.passes, one.border), ([1, 1, 2], 2));
        assert!(Gauss::new(0.5).is_none() && Gauss::is_identity(0.5));
    }

    #[test]
    fn gauss_blur_keeps_flat_color_and_spreads_a_spike() {
        let mut flat = vec![[90, 40, 20, 255]; 24 * 24];
        Gauss::new(3.0)
            .unwrap_or_else(|| unreachable!())
            .blur(&mut flat, 24);
        assert_eq!(flat[12 * 24 + 12], [90, 40, 20, 255]);
        let mut spike = vec![[0; 4]; 9 * 9];
        spike[4 * 9 + 4] = [255; 4];
        Gauss::new(1.0)
            .unwrap_or_else(|| unreachable!())
            .blur(&mut spike, 9);
        assert!(spike[4 * 9 + 4][3] > spike[4 * 9 + 5][3]);
        assert_eq!(
            spike[4 * 9 + 5],
            spike[4 * 9 + 3],
            "the window of an even size is centered"
        );
    }
}
