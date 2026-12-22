//! The tables and kernels Skia Graphite's `AnalyticBlurMask` blurs a box shadow with, made here
//! as it makes them.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use bunny_ui::render::web::{Pixmap, Rgba};

/// The tables and profiles some plan still holds, by a table's width or a profile's sigma and
/// radius.
static KEPT: Mutex<Vec<(u64, Weak<Pixmap>)>> = Mutex::new(Vec::new());

fn kept(key: u64, make: impl FnOnce() -> Pixmap) -> Arc<Pixmap> {
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    kept.retain(|(_, mask)| mask.strong_count() > 0);
    if let Some(mask) = kept.iter().find(|(of, _)| *of == key).and_then(|(_, mask)| mask.upgrade()) {
        return mask;
    }
    let mask = Arc::new(make());
    kept.push((key, Arc::downgrade(&mask)));
    mask
}

/// Skia's `CreateIntegralTable` for a blur six sigmas wide: the integral of the kernel from its
/// far end back.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss, reason = "a row of bytes")]
pub(super) fn integral_table(six_sigma: f32) -> Arc<Pixmap> {
    let width = (2 * six_sigma.ceil() as u32).next_power_of_two().max(32);
    kept(u64::from(width), || {
        let inverse = 1.0 / width as f32;
        let entry = |index: u32| match index {
            0 => 255,
            last if last == width - 1 => 0,
            _ => {
                let x = (-6.0 * ((index as f32 + 0.5) * inverse) + 3.0) * std::f32::consts::FRAC_1_SQRT_2;
                (255.0 * (0.5 * (erf(f64::from(x)) as f32 + 1.0)) + 0.5).floor() as u8
            }
        };
        Pixmap { width, height: 1, pixels: (0..width).map(|index| Rgba::new(0, 0, 0, entry(index))).collect() }
    })
}

/// The error function by its Maclaurin series, exact to a double's last digits within the four
/// or so the tables ask for.
fn erf(x: f64) -> f64 {
    let (mut term, mut sum, mut index) = (x, x, 0.0);
    while term.abs() > 1.0e-17 && index < 200.0 {
        index += 1.0;
        term *= -x * x / index;
        sum += term / (2.0 * index + 1.0);
    }
    sum * std::f64::consts::FRAC_2_SQRT_PI
}

/// The widest sigma `SkShaderBlurAlgorithm` blurs with; a wider one is scaled down first.
pub(super) const MOST: f32 = 4.0;

/// `downscale_step_count`: how many draws take an image down to `net` of its size.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss, reason = "a few steps")]
pub(super) fn halvings(net: f32) -> u32 {
    let steps = (1.0 / net).log2().ceil().max(0.0) as u32;
    if steps == 0 {
        return 0;
    }
    let last = net * (1u32 << (steps - 1)) as f32;
    steps - u32::from(last > if steps == 1 { 1.0 - 1.0e-3 } else { 0.8 })
}

/// How wide a circle's profile is.
const PROFILE: usize = 512;

/// What `AnalyticBlurMask::MakeCircle` derives from a circle's blur: its solid radius, the
/// radius its profile spans, and the profile's sigma and radius (both 0 when the circle is so
/// wide that its edge is as good as straight).
pub(super) fn circle(sigma: f32, radius: f32) -> [f32; 4] {
    let quantized = |length: f32| ((length * 32.0 + 0.5).floor() / 32.0).max(1.0 / 32.0);
    let (radius, sigma) = (quantized(radius), quantized(sigma));
    let ratio = (sigma / radius).min(8.0);
    if ratio <= 0.1 {
        return [radius - 3.0 * sigma, 6.0 * sigma, 0.0, 0.0];
    }
    let sigma = radius * ratio;
    [0.0, radius + 3.0 * sigma, sigma, radius]
}

fn byte(unit: f32) -> u8 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to a byte")]
    let byte = (unit.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    byte
}

/// `make_unnormalized_half_kernel`, scaled to sum to a half.
fn half_kernel(size: usize, sigma: f32) -> Vec<f32> {
    let inverse = 1.0 / sigma;
    let b = -0.5 * inverse * inverse;
    let (mut total, mut t) = (0.0f32, 0.5f32);
    let mut half: Vec<f32> = (0..size)
        .map(|_| {
            let value = (t * t * b).exp();
            total += value;
            t += 1.0;
            value
        })
        .collect();
    for value in &mut half {
        *value /= 2.0 * total;
    }
    half
}

/// `CreateCircleProfile`, or `CreateHalfPlaneProfile` for a radius of nothing: how much of a
/// blurred circle shows at each distance from its middle.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss, reason = "a row of 512 samples")]
pub(super) fn circle_profile(sigma: f32, radius: f32, texture: f32) -> Arc<Pixmap> {
    let row = |mut row: Vec<u8>| {
        row[PROFILE - 1] = 0;
        Pixmap { width: PROFILE as u32, height: 1, pixels: row.into_iter().map(|alpha| Rgba::new(0, 0, 0, alpha)).collect() }
    };
    if radius == 0.0 {
        return kept(u64::from(u32::MAX) << 32, || {
            let size = PROFILE / 2;
            let half = half_kernel(size, PROFILE as f32 / 6.0);
            let (mut sum, mut profile) = (0.0f32, vec![0u8; PROFILE]);
            for index in 0..size {
                sum += half[size - index - 1];
                profile[PROFILE - index - 1] = byte(sum);
            }
            for index in 0..size {
                sum += half[index];
                profile[size - index - 1] = byte(sum);
            }
            row(profile)
        });
    }
    kept(u64::from(sigma.to_bits()) << 32 | u64::from(radius.to_bits()), || {
        let scale = PROFILE as f32 / texture;
        let (sigma, radius) = (sigma * scale, radius * scale);
        let size = ((6.0 * sigma).ceil() as usize).div_ceil(2);
        let half = half_kernel(size, sigma);
        let mut sum = 0.0f32;
        let summed: Vec<f32> = half
            .iter()
            .map(|value| {
                sum += value;
                sum
            })
            .collect();
        let within = |x: f32| (-radius..=radius).contains(&x);
        let mut x = -(size as f32) + 0.5;
        let columns: Vec<f32> = (0..PROFILE + 2 * size)
            .map(|_| {
                let at = x;
                x += 1.0;
                if !within(at) {
                    return 0.0;
                }
                let y = (radius * radius - at * at).sqrt() - 0.5;
                let whole = y.floor();
                if y < 0.0 {
                    (y + 0.5) * summed[0]
                } else if whole as usize >= size - 1 {
                    0.5
                } else {
                    let part = y - whole;
                    (1.0 - part) * summed[whole as usize] + part * summed[whole as usize + 1]
                }
            })
            .collect();
        let profile = (0..PROFILE)
            .map(|index| {
                let (mut sum, mut x) = (0.0f32, index as f32 + 0.5 - size as f32);
                for step in 0..2 * size {
                    if within(x) {
                        sum += columns[index + step] * if step < size { half[size - step - 1] } else { half[step - size] };
                    }
                    x += 1.0;
                }
                byte(2.0 * sum)
            })
            .collect();
        row(profile)
    })
}

/// How many pixels a blur of `sigma` reaches, `SkBlurEngine::SigmaToRadius`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a sigma of at most four")]
pub(super) fn reach(sigma: f32) -> usize {
    (3.0 * sigma).ceil() as usize
}

/// Whether Skia blurs in one pass over a square of pixels, not in two over lines.
pub(super) fn is_square(far: usize) -> bool {
    (2 * far + 1) * (2 * far + 1) <= 28
}

/// `Compute1DBlurKernel`.
#[allow(clippy::cast_precision_loss, reason = "a radius of at most twelve")]
fn kernel(far: usize, sigma: f32) -> Vec<f32> {
    let inverse = 1.0 / (2.0 * sigma * sigma);
    let mut kernel: Vec<f32> = (0..=2 * far)
        .map(|index| {
            let x = index as f32 - far as f32;
            (-(x * x * inverse)).exp()
        })
        .collect();
    let scale = 1.0 / kernel.iter().sum::<f32>();
    for weight in &mut kernel {
        *weight *= scale;
    }
    kernel
}

/// `Compute1DBlurLinearKernel`: offsets and weights, each tap mixing two pixels.
#[allow(clippy::cast_precision_loss, reason = "a radius of at most twelve")]
pub(super) fn taps(far: usize, sigma: f32) -> Vec<[f32; 2]> {
    let kernel = kernel(far, sigma);
    let mix = |a: f32, b: f32| [b / (a + b), a + b];
    let mut upper = Vec::new();
    let mut index = far;
    if far % 2 == 1 {
        upper.push(mix(kernel[index] * 0.5, kernel[index + 1]));
        index += 1;
    }
    let middle = (far % 2 == 0).then(|| [0.0, kernel[far]]);
    index += 1;
    while index < 2 * far {
        let [offset, weight] = mix(kernel[index], kernel[index + 1]);
        upper.push([offset + (index - far) as f32, weight]);
        index += 2;
    }
    let lower = upper.iter().rev().map(|[offset, weight]| [-offset, *weight]);
    lower.chain(middle).chain(upper.iter().copied()).collect()
}

/// `Compute2DBlurKernel`, its weights row by row, their offsets left out.
#[allow(clippy::cast_precision_loss, reason = "a radius of at most two")]
pub(super) fn square(far: usize, sigma: f32) -> Vec<[f32; 2]> {
    let inverse = 1.0 / (2.0 * sigma * sigma);
    let width = 2 * far + 1;
    let away = |index: usize| {
        let x = index as f32 - far as f32;
        x * x * inverse
    };
    let kernel: Vec<f32> = (0..width * width).map(|index| (-(away(index % width) + away(index / width))).exp()).collect();
    let scale = 1.0 / kernel.iter().sum::<f32>();
    kernel.into_iter().map(|weight| [0.0, weight * scale]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_falls_from_all_to_nothing() {
        let table = integral_table(12.0);
        assert_eq!(table.width, 32);
        let alphas: Vec<u8> = table.pixels.iter().map(|pixel| pixel.a).collect();
        assert_eq!((alphas[0], alphas[31]), (255, 0));
        assert!(alphas.windows(2).all(|pair| pair[0] >= pair[1]));
        assert_eq!(i32::from(alphas[15]) + i32::from(alphas[16]), 255);
    }

    #[test]
    fn a_wide_blur_is_halved_down_to_four() {
        // sigma 4, 5, 8, 12, 20 and 32
        assert_eq!([1.0, 0.8, 0.5, 4.0 / 12.0, 0.2, 0.125].map(halvings), [0, 1, 1, 2, 3, 3]);
    }

    #[test]
    fn a_circle_fades_from_its_middle() {
        let [solid, texture, sigma, radius] = circle(4.0, 20.0);
        assert_eq!([solid, texture, sigma, radius], [0.0, 32.0, 4.0, 20.0]);
        let profile = circle_profile(sigma, radius, texture);
        let alphas: Vec<u8> = profile.pixels.iter().map(|pixel| pixel.a).collect();
        assert!(alphas[0] > 250 && alphas[511] == 0 && alphas.windows(2).all(|pair| pair[0] >= pair[1]));
        // an edge as good as straight
        assert_eq!(circle(1.0, 40.0), [37.0, 6.0, 0.0, 0.0]);
    }

    #[test]
    fn taps_weigh_one_and_mirror() {
        for (far, sigma) in [(3, 1.0), (6, 2.0), (12, 4.0)] {
            let taps = taps(far, sigma);
            assert_eq!(taps.len(), far + 1);
            assert!((taps.iter().map(|tap| tap[1]).sum::<f32>() - 1.0).abs() < 1e-5);
            for (low, high) in taps.iter().zip(taps.iter().rev()) {
                assert!((low[0] + high[0]).abs() < 1e-6 && (low[1] - high[1]).abs() < 1e-6);
            }
        }
    }
}
