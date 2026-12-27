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

/// The three passes as one convolution along an axis: a pixel is the sum of those around it by
/// `weights` (the middle one its own), plus `bias`, times `factor`, its high 32 bits kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kernel {
    pub weights: Vec<u32>,
    pub bias: u32,
    pub factor: u32,
}

impl Kernel {
    /// The one a blur of `sigma` device pixels runs, `None` when it changes nothing or is wider
    /// than the passes hold.
    pub fn new(sigma: f64) -> Option<Self> {
        let (weights, bias, factor) = Gauss::new(sigma)?.kernel()?;
        Some(Self { weights, bias, factor })
    }
}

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

    /// How far on each side of a pixel the ones it is blurred from lie.
    pub(crate) const fn border(&self) -> usize {
        self.border
    }

    /// Blurs `pixels`, rows `width` long, across and then down; what lies past them is clear.
    pub(crate) fn blur(&self, pixels: &mut [[u8; 4]], width: usize) {
        if width == 0 {
            return;
        }
        self.across(pixels, width);
        let rows: Vec<Option<usize>> = (0..pixels.len() / width).map(Some).collect();
        let mut blurred = vec![[0; 4]; pixels.len()];
        self.down((pixels, width), &rows, 0..width, |y, x, line| {
            blurred[y * width + x..][..line.len()].copy_from_slice(line);
        });
        pixels.copy_from_slice(&blurred);
    }

    /// Blurs each of the rows `pixels` holds, `width` long, along itself.
    pub(crate) fn across(&self, pixels: &mut [[u8; 4]], width: usize) {
        let mut passes = Passes::new(self);
        let mut lines = vec![[[0; 4]; LINES]; width];
        for block in pixels.chunks_mut(width * LINES) {
            for (line, row) in block.chunks_exact(width).enumerate() {
                for (held, pixel) in lines.iter_mut().zip(row) {
                    held[line] = *pixel;
                }
            }
            passes.run(self, &mut lines);
            for (line, row) in block.chunks_exact_mut(width).enumerate() {
                for (held, pixel) in lines.iter().zip(row) {
                    *pixel = held[line];
                }
            }
        }
    }

    /// Blurs down the `columns` of a picture whose rows are those of `pixels`, `width` long,
    /// that `rows` names, and clear where it names none. Hands `put` each piece of a row:
    /// which row, how far from the first of the columns, and its pixels.
    pub(crate) fn down(
        &self,
        (pixels, width): (&[[u8; 4]], usize),
        rows: &[Option<usize>],
        columns: std::ops::Range<usize>,
        mut put: impl FnMut(usize, usize, &[[u8; 4]]),
    ) {
        let mut passes = Passes::new(self);
        let mut lines = vec![[[0; 4]; LINES]; rows.len()];
        for left in columns.clone().step_by(LINES) {
            let many = LINES.min(columns.end - left);
            for (held, row) in lines.iter_mut().zip(rows) {
                match row {
                    Some(row) => {
                        held[..many].copy_from_slice(&pixels[row * width + left..][..many]);
                    }
                    None => *held = [[0; 4]; LINES],
                }
            }
            passes.run(self, &mut lines);
            for (y, held) in lines.iter().enumerate() {
                put(y, left - columns.start, &held[..many]);
            }
        }
    }
}

/// How many lines are blurred side by side.
const LINES: usize = 16;

/// The four channels of as many pixels, one of each line.
type Lanes = [u32; LINES * 4];

/// The windows of the three passes over [`LINES`] lines.
struct Passes {
    rings: [Vec<Lanes>; 3],
}

impl Passes {
    fn new(gauss: &Gauss) -> Self {
        Self {
            rings: gauss.passes.map(|size| vec![[0; LINES * 4]; size]),
        }
    }

    /// Blurs `lines` along them, each output centered on its own input. The sums fit 32 bits up
    /// to [`WIDEST`].
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the factor of a window of two or more, and the high half of a product, fit"
    )]
    fn run(&mut self, gauss: &Gauss, lines: &mut [[[u8; 4]; LINES]]) {
        for ring in &mut self.rings {
            ring.fill([0; LINES * 4]);
        }
        let half = gauss.half as u32;
        let factor = gauss.factor as u32;
        let (mut first, mut second): (Lanes, Lanes) = ([0; LINES * 4], [0; LINES * 4]);
        let mut third: Lanes = [half; LINES * 4];
        let mut cursors = [0_usize; 3];
        for at in 0..lines.len() + gauss.border {
            let mut leading: Lanes = [0; LINES * 4];
            if let Some(entering) = lines.get(at) {
                for (lane, value) in leading.iter_mut().zip(entering.as_flattened()) {
                    *lane = u32::from(*value);
                }
            }
            let [inner, middle, outer] = &mut self.rings;
            let [near, mid, far] = &mut cursors;
            let (inner, middle, outer) = (&mut inner[*near], &mut middle[*mid], &mut outer[*far]);
            let mut blurred = [[0_u8; 4]; LINES];
            for (lane, out) in blurred.as_flattened_mut().iter_mut().enumerate() {
                let one = first[lane] + leading[lane];
                let two = second[lane] + one;
                let three = third[lane] + two;
                *out = ((u64::from(three) * u64::from(factor)) >> 32).min(255) as u8;
                third[lane] = three - outer[lane];
                second[lane] = two - middle[lane];
                first[lane] = one - inner[lane];
                outer[lane] = two;
                middle[lane] = one;
                inner[lane] = leading[lane];
            }
            if let Some(target) = at.checked_sub(gauss.border) {
                lines[target] = blurred;
            }
            for (cursor, ring) in cursors.iter_mut().zip(&self.rings) {
                *cursor += 1;
                if *cursor == ring.len() {
                    *cursor = 0;
                }
            }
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
