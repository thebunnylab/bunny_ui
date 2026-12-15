//! Blurred shadows as Chrome's software raster draws them. A rectangle's blur is analytic: a
//! profile of the integral of a piecewise cubic, sampled per row and column and multiplied
//! (Skia's `BlurRect`). Any other shape is drawn into eight-bit coverage and blurred by three
//! box passes whose window follows from sigma, summed in integers and scaled in 32.32 fixed
//! point (Skia's `SkMaskBlurFilter`); sigmas under 2 keep the float blur.
#![allow(
    clippy::suboptimal_flops,
    reason = "the float steps Skia takes, rounding as it does"
)]

/// Coverage in bytes over a pixel grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ByteMask {
    pub(crate) left: i64,
    pub(crate) top: i64,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) alpha: Vec<u8>,
}

/// The part of a Gaussian integral the cubic approximation holds beyond `x` standard
/// half-widths.
fn gaussian_integral(x: f32) -> f32 {
    if x > 1.5 {
        return 0.0;
    }
    if x < -1.5 {
        return 1.0;
    }
    let x2 = x * x;
    let x3 = x2 * x;
    if x > 0.5 {
        return 0.5625 - (x3 / 6.0 - 3.0 * x2 * 0.25 + 1.125 * x);
    }
    if x > -0.5 {
        return 0.5 - (0.75 * x - x3 / 3.0);
    }
    0.4375 + (-x3 / 6.0 - 3.0 * x2 * 0.25 - 1.125 * x)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a byte of coverage"
)]
fn byte(value: f32) -> u8 {
    value as u8
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "six sigmas, a few hundred pixels"
)]
fn profile_size(sigma: f32) -> usize {
    (6.0 * sigma).ceil().max(0.0) as usize
}

#[allow(clippy::cast_precision_loss, reason = "profile offsets are small")]
fn profile(sigma: f32) -> Vec<u8> {
    let size = profile_size(sigma);
    let center = (size >> 1) as f32;
    let inverse = 1.0 / (2.0 * sigma);
    (0..size)
        .map(|x| {
            if x == 0 {
                255
            } else {
                255 - byte(255.0 * gaussian_integral((center - x as f32 - 0.5) * inverse))
            }
        })
        .collect()
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    reason = "scanlines are short"
)]
fn scanline(width: usize, sigma: f32, profile: &[u8]) -> Vec<u8> {
    let size = profile.len();
    let sharp = width as i64 - size as i64;
    let center = (size as i64 & !1) - 1;
    let inner = sharp - center;
    (0..width)
        .map(|x| {
            if size as i64 <= sharp {
                let distance = ((((x as i64) << 1) + 1) - width as i64).abs() - inner;
                let offset = usize::try_from(distance >> 1).unwrap_or(0);
                profile.get(offset).copied().unwrap_or(0)
            } else {
                let span = sharp as f32 / (2.0 * sigma);
                let start = 1.5 - (x as f32 + 0.5) / (2.0 * sigma);
                byte(255.0 * (gaussian_integral(start) - gaussian_integral(start + span)))
            }
        })
        .collect()
}

/// Skia's rounded multiply of two bytes as fractions of 255.
pub(crate) const fn mul_div_255(a: u32, b: u32) -> u32 {
    let product = a * b + 128;
    (product + (product >> 8)) >> 8
}

/// The blur of a `width` × `height` rectangle whose top left pixel is (`left`, `top`), kept
/// where it lies inside `[left, top, right, bottom]` of `keep`.
#[allow(clippy::cast_possible_truncation, reason = "sigmas are small")]
pub(crate) fn rectangle(
    sigma: f64,
    (left, top): (i64, i64),
    (width, height): (usize, usize),
    keep: [i64; 4],
) -> ByteMask {
    let sigma = sigma as f32;
    let profile = profile(sigma);
    let pad = profile.len() / 2;
    let (full_width, full_height) = (width + 2 * pad, height + 2 * pad);
    let across = scanline(full_width, sigma, &profile);
    let down = scanline(full_height, sigma, &profile);
    let pad = i64::try_from(pad).unwrap_or(0);
    let (origin_x, origin_y) = (left - pad, top - pad);
    let span = |origin: i64, length: usize, low: i64, high: i64| {
        let length = i64::try_from(length).unwrap_or(i64::MAX);
        let start = low.saturating_sub(origin).clamp(0, length);
        let end = high.saturating_sub(origin).clamp(start, length);
        usize::try_from(start).unwrap_or(0)..usize::try_from(end).unwrap_or(0)
    };
    let columns = span(origin_x, full_width, keep[0], keep[2]);
    let rows = span(origin_y, full_height, keep[1], keep[3]);
    let mut alpha = Vec::with_capacity(columns.len() * rows.len());
    for &row in &down[rows.clone()] {
        alpha.extend(across[columns.clone()].iter().map(|&column| {
            u8::try_from(mul_div_255(u32::from(column), u32::from(row))).unwrap_or(u8::MAX)
        }));
    }
    let shift = |at: usize| i64::try_from(at).unwrap_or(0);
    ByteMask {
        left: origin_x + shift(columns.start),
        top: origin_y + shift(rows.start),
        width: columns.len(),
        height: rows.len(),
        alpha,
    }
}

/// Three box passes, the window and the rounding of Skia's mask blur.
struct Plan {
    passes: [usize; 3],
    border: usize,
    weight: u64,
}

impl Plan {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "small windows"
    )]
    fn new(sigma: f64) -> Self {
        let window = ((sigma * 3.0 * (2.0 * std::f64::consts::PI).sqrt() / 4.0 + 0.5).floor()
            as usize)
            .max(1);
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
        let window = window as u64;
        let divisor = if odd {
            window.pow(3)
        } else {
            window.pow(3) + window.pow(2)
        };
        let weight = ((1_u64 << 32) + divisor / 2) / divisor;
        Self {
            passes,
            border,
            weight,
        }
    }

    /// Blurs every column of `source` (rows `width` long) down at once: `out` holds its rows
    /// grown by the border above and below.
    fn blur_columns(&self, source: &[u8], width: usize, out: &mut Vec<u8>) {
        let widest = self.passes.iter().fold(255_u64, |most, &size| {
            most.saturating_mul(u64::try_from(size).unwrap_or(u64::MAX).saturating_add(1))
        });
        if u32::try_from(widest).is_ok() {
            self.blur_lanes::<u32>(source, width, out);
        } else {
            self.blur_lanes::<u64>(source, width, out);
        }
    }

    /// [`Plan::blur_columns`] with its sums held in `T`, which holds the widest of them.
    fn blur_lanes<T: Lane>(&self, source: &[u8], width: usize, out: &mut Vec<u8>) {
        let height = source.len().checked_div(width).unwrap_or(0);
        let length = height + 2 * self.border;
        out.clear();
        out.resize(length * width, 0);
        if width == 0 {
            return;
        }
        let mut sums: [Vec<T>; 3] = std::array::from_fn(|_| vec![T::default(); width]);
        let mut rings = self.passes.map(|size| vec![T::default(); size * width]);
        let mut cursors = [0_usize; 3];
        let blank = vec![0_u8; width];
        let weight = self.weight;
        for (at, written) in out.chunks_exact_mut(width).enumerate() {
            let leading = source.get(at * width..(at + 1) * width).unwrap_or(&blank);
            let [first, second, third] = &mut sums;
            let (first, second, third) = (
                &mut first[..width],
                &mut second[..width],
                &mut third[..width],
            );
            let (leading, written) = (&leading[..width], &mut written[..width]);
            for column in 0..width {
                first[column] += T::from(leading[column]);
                second[column] += first[column];
                third[column] += second[column];
                let scaled = (weight * third[column].into() + (1 << 31)) >> 32;
                written[column] = u8::try_from(scaled.min(255)).unwrap_or(u8::MAX);
            }
            let [inner, middle, outer] = &mut rings;
            if let Some(ring) = outer.chunks_exact_mut(width).nth(cursors[2]) {
                slide(third, ring, &*second);
                cursors[2] = (cursors[2] + 1) % self.passes[2];
            }
            if let Some(ring) = middle.chunks_exact_mut(width).nth(cursors[1]) {
                slide(second, ring, &*first);
                cursors[1] = (cursors[1] + 1) % self.passes[1];
            }
            if let Some(ring) = inner.chunks_exact_mut(width).nth(cursors[0]) {
                slide(first, ring, leading);
                cursors[0] = (cursors[0] + 1) % self.passes[0];
            }
        }
    }
}

/// Takes what leaves one box pass's window out of `sums`, keeping what `entering` brings in its
/// place for when it leaves.
fn slide<T: Lane, E: Copy + Into<T>>(sums: &mut [T], ring: &mut [T], entering: &[E]) {
    for ((sum, kept), &value) in sums.iter_mut().zip(ring.iter_mut()).zip(entering) {
        *sum -= *kept;
        *kept = value.into();
    }
}

/// What box passes sum in: four sums to a vector register while the widest fits 32 bits.
trait Lane: Copy + Default + From<u8> + Into<u64> + std::ops::AddAssign + std::ops::SubAssign {}

impl Lane for u32 {}
impl Lane for u64 {}

/// `source`, rows `width` long, with its rows and columns swapped.
fn transpose(source: &[u8], width: usize) -> Vec<u8> {
    const BLOCK: usize = 32;
    let height = source.len().checked_div(width).unwrap_or(0);
    let mut out = vec![0_u8; width * height];
    for top in (0..height).step_by(BLOCK) {
        let bottom = (top + BLOCK).min(height);
        for left in (0..width).step_by(BLOCK) {
            let right = (left + BLOCK).min(width);
            for row in top..bottom {
                let line = &source[row * width + left..row * width + right];
                for (offset, &value) in line.iter().enumerate() {
                    out[(left + offset) * height + row] = value;
                }
            }
        }
    }
    out
}

/// The sigma below which Skia blurs masks with the discrete Gaussian of `SkGaussFilter`.
const SMALL_SIGMA: f64 = 2.0;

/// `SkGaussFilter`: the discrete Gaussian kernel of a sigma below 2 (Lindeberg's, from modified
/// Bessel functions), cut once a factor reaches 0.01 and normalized as Skia normalizes it, the
/// rounding slop given to the center; then kept in 0.16 fixed point, the center factor first.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::while_float,
    reason = "factors below one; the series runs as Skia's does, until its terms are tiny"
)]
fn gauss_factors(sigma: f64) -> Vec<u32> {
    let var = sigma * sigma;
    let quarter = var * var / 4.0;
    let series = |mut factor: f64, step: fn(f64) -> f64| {
        let (mut sum, mut k) = (factor, 1.0);
        while factor > 1.0 / 1_000_000.0 {
            factor *= quarter / step(k);
            sum += factor;
            k += 1.0;
        }
        sum
    };
    let exp = var.exp();
    let mut bessel = vec![series(1.0, |k| k * k), series(var / 2.0, |k| k * (k + 1.0))];
    let mut gauss = vec![bessel[0] / exp, bessel[1] / exp];
    let mut n = 1;
    while gauss[n] > 0.01 && n < 8 {
        let next =
            -(2.0 * f64::from(u32::try_from(n).unwrap_or(0)) / var) * bessel[n] + bessel[n - 1];
        bessel.push(next);
        gauss.push(next / exp);
        n += 1;
    }
    gauss.truncate(n);
    let sides = |gauss: &[f64]| gauss[1..].iter().rev().fold(0.0, |sum, g| sum + 2.0 * g);
    let total = sides(&gauss) + gauss[0];
    gauss.iter_mut().for_each(|factor| *factor /= total);
    gauss[0] = 1.0 - sides(&gauss);
    gauss
        .iter()
        .map(|factor| u32::from((factor * 65536.0).round() as u16))
        .collect()
}

/// One tap of Skia's small blur: an 8.8 coverage times a 0.16 factor, the low half dropped.
fn tap(factor: u32, value: u8) -> u32 {
    ((u32::from(value) << 8) * factor) >> 16
}

/// Every column of `source` (rows `width` long) blurred down by `factors` at once, grown by the
/// kernel's radius above and below. Each tap is cut to 8.8 fixed point on its own and the sum
/// rounded by a half, as `SkMaskBlurFilter`'s eight-wide passes do.
fn small_columns(factors: &[u32], source: &[u8], width: usize, out: &mut Vec<u8>) {
    let height = source.len().checked_div(width).unwrap_or(0);
    let radius = factors.len() - 1;
    out.clear();
    out.resize((height + 2 * radius) * width, 0);
    if width == 0 {
        return;
    }
    let mut sums = vec![0_u32; width];
    let line = |row: Option<usize>| row.filter(|&row| row < height).map(|row| row * width);
    for (at, written) in out.chunks_exact_mut(width).enumerate() {
        sums.fill(0x80);
        for (distance, &factor) in factors.iter().enumerate() {
            let after = line((at + distance).checked_sub(radius));
            let before = line(at.checked_sub(distance + radius)).filter(|_| distance > 0);
            for start in [after, before].into_iter().flatten() {
                let taps = &source[start..start + width];
                for (sum, &value) in sums.iter_mut().zip(taps) {
                    *sum += tap(factor, value);
                }
            }
        }
        for (value, &sum) in written.iter_mut().zip(&sums) {
            *value = u8::try_from((sum >> 8).min(255)).unwrap_or(u8::MAX);
        }
    }
}

/// How far [`blur`] grows a mask on every side: the margin Skia's mask filter reports.
pub(crate) fn border(sigma: f64) -> usize {
    if sigma < SMALL_SIGMA {
        gauss_factors(sigma).len() - 1
    } else {
        Plan::new(sigma).border
    }
}

/// `mask` blurred by `sigma`, grown by the blur's reach on every side: `SkMaskBlurFilter`'s
/// discrete Gaussian below a sigma of 2, down then across; its three box passes from 2 on,
/// across then down.
pub(crate) fn blur(mask: &ByteMask, sigma: f64) -> ByteMask {
    let (width, height) = (mask.width, mask.height);
    let (mut across, mut alpha) = (Vec::new(), Vec::new());
    let border = if sigma < SMALL_SIGMA {
        let factors = gauss_factors(sigma);
        let radius = factors.len() - 1;
        let mut down = Vec::new();
        small_columns(&factors, &mask.alpha[..width * height], width, &mut down);
        let tall = height + 2 * radius;
        small_columns(&factors, &transpose(&down, width), tall, &mut across);
        alpha = transpose(&across, tall);
        radius
    } else {
        let turned = transpose(&mask.alpha[..width * height], width);
        let plan = Plan::new(sigma);
        plan.blur_columns(&turned, height, &mut across);
        plan.blur_columns(
            &transpose(&across, height),
            width + 2 * plan.border,
            &mut alpha,
        );
        plan.border
    };
    let grown = i64::try_from(border).unwrap_or(0);
    ByteMask {
        left: mask.left - grown,
        top: mask.top - grown,
        width: width + 2 * border,
        height: height + 2 * border,
        alpha,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_sigmas_blur_by_the_discrete_gaussian_chrome_uses() {
        let edge = |sigma: f64| {
            let mask = ByteMask {
                left: 0,
                top: 0,
                width: 9,
                height: 9,
                alpha: vec![255; 81],
            };
            let blurred = blur(&mask, sigma);
            let radius = usize::try_from(-blurred.top).expect("grown");
            let rows = blurred.alpha.chunks(blurred.width).take(radius);
            rows.map(|row| row[radius + 4]).collect::<Vec<_>>()
        };
        assert_eq!(edge(0.5), [25]);
        assert_eq!(edge(1.0), [13, 67]);
        assert_eq!(edge(1.5), [9, 35, 90]);
    }

    #[test]
    fn rectangle_blur_fades_from_the_middle_of_its_edge() {
        let mask = rectangle(
            4.0,
            (350, 50),
            (200, 100),
            [i64::MIN, i64::MIN, i64::MAX, i64::MAX],
        );
        let kept = rectangle(4.0, (350, 50), (200, 100), [400, 100, 420, 101]);
        assert_eq!(
            (kept.left, kept.top, kept.width, kept.height),
            (400, 100, 20, 1)
        );
        assert_eq!(kept.alpha[..], mask.alpha[62 * 224 + 62..62 * 224 + 82]);
        assert_eq!(
            (mask.left, mask.top, mask.width, mask.height),
            (338, 38, 224, 124)
        );
        let middle = &mask.alpha[62 * 224..63 * 224];
        assert_eq!(&middle[..12], [1, 1, 2, 4, 8, 14, 23, 36, 51, 71, 93, 116]);
        assert_eq!(middle[112], 255);
    }

    #[test]
    fn box_passes_keep_the_mass_and_round_in_fixed_point() {
        let plan = Plan::new(4.0);
        assert_eq!((plan.passes, plan.border), ([7, 7, 8], 11));
        let mut out = Vec::new();
        plan.blur_columns(&[255], 1, &mut out);
        assert_eq!(out.len(), 23);
        let total: u32 = out.iter().map(|&value| u32::from(value)).sum();
        assert!((250..=260).contains(&total), "{total}");
        assert_eq!(out[11], out.iter().copied().max().unwrap_or(0));
    }

    /// Skia's mask blur one line at a time, as `SkMaskBlurFilter` walks it.
    fn line_by_line(mask: &ByteMask, sigma: f64) -> ByteMask {
        let line = |values: &[u8]| -> Vec<u8> {
            if sigma < SMALL_SIGMA {
                let factors = gauss_factors(sigma);
                let radius = factors.len() - 1;
                let source = |index: usize| -> u8 {
                    index
                        .checked_sub(radius)
                        .and_then(|i| values.get(i))
                        .copied()
                        .unwrap_or(0)
                };
                return (0..values.len() + 2 * radius)
                    .map(|at| {
                        let mut sum = 0x80 + tap(factors[0], source(at));
                        for (distance, &factor) in factors.iter().enumerate().skip(1) {
                            let before = at.checked_sub(distance).map_or(0, source);
                            sum += tap(factor, before) + tap(factor, source(at + distance));
                        }
                        u8::try_from(sum >> 8).unwrap_or(u8::MAX)
                    })
                    .collect();
            }
            let plan = Plan::new(sigma);
            let mut buffers = plan.passes.map(|size| vec![0_u64; size.max(1)]);
            let (mut cursors, mut sums) = ([0_usize; 3], [0_u64; 3]);
            let mut out = Vec::new();
            for at in 0..values.len() + 2 * plan.border {
                let leading = u64::from(values.get(at).copied().unwrap_or(0));
                sums[0] += leading;
                sums[1] += sums[0];
                sums[2] += sums[1];
                out.push(
                    u8::try_from((plan.weight * sums[2] + (1 << 31)) >> 32).unwrap_or(u8::MAX),
                );
                let feeds = [leading, sums[0], sums[1]];
                for pass in (0..3).rev() {
                    let slot = &mut buffers[pass][cursors[pass]];
                    sums[pass] -= *slot;
                    *slot = feeds[pass];
                    cursors[pass] = (cursors[pass] + 1) % plan.passes[pass];
                }
            }
            out
        };
        let rows: Vec<Vec<u8>> = if sigma < SMALL_SIGMA {
            let down: Vec<Vec<u8>> = (0..mask.width)
                .map(|x| {
                    line(
                        &mask
                            .alpha
                            .chunks_exact(mask.width)
                            .map(|row| row[x])
                            .collect::<Vec<_>>(),
                    )
                })
                .collect();
            let tall = down.first().map_or(0, Vec::len);
            (0..tall)
                .map(|y| down.iter().map(|column| column[y]).collect())
                .collect()
        } else {
            mask.alpha.chunks_exact(mask.width).map(line).collect()
        };
        let rows: Vec<Vec<u8>> = if sigma < SMALL_SIGMA {
            rows.iter().map(|row| line(row)).collect()
        } else {
            rows
        };
        let width = rows.first().map_or(0, Vec::len);
        let columns: Vec<Vec<u8>> = (0..width)
            .map(|x| {
                let column = rows.iter().map(|row| row[x]).collect::<Vec<_>>();
                if sigma < SMALL_SIGMA {
                    column
                } else {
                    line(&column)
                }
            })
            .collect();
        let height = columns.first().map_or(0, Vec::len);
        let border = i64::try_from((width - mask.width) / 2).unwrap_or(0);
        ByteMask {
            left: mask.left - border,
            top: mask.top - border,
            width,
            height,
            alpha: (0..height)
                .flat_map(|y| columns.iter().map(move |column| column[y]))
                .collect(),
        }
    }

    #[test]
    fn blurring_whole_columns_at_once_gives_the_bytes_of_one_line_at_a_time() {
        let mut seed = 0x2545_f491_u32;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            [0, 0, 255, 255, 255, 17, 200][usize::try_from(seed % 7).unwrap_or(0)]
        };
        for (width, height) in [(1, 1), (37, 5), (6, 41), (64, 64), (130, 9)] {
            let alpha = (0..width * height).map(|_| noise()).collect();
            let mask = ByteMask {
                left: -3,
                top: 7,
                width,
                height,
                alpha,
            };
            for sigma in [0.5, 1.0, 1.5, 1.99, 2.0, 3.0, 4.5, 9.0, 20.0, 150.0] {
                assert_eq!(
                    blur(&mask, sigma),
                    line_by_line(&mask, sigma),
                    "{sigma} {width}"
                );
            }
        }
    }
}
