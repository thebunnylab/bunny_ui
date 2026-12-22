//! The tables and kernels Skia Graphite's `AnalyticBlurMask` blurs a box shadow with, made here
//! as it makes them.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use bunny_ui::render::web::{Pixmap, Rgba};

/// The tables some plan still holds, by width.
static KEPT: Mutex<Vec<(u32, Weak<Pixmap>)>> = Mutex::new(Vec::new());

fn kept(key: u32, make: impl FnOnce() -> Pixmap) -> Arc<Pixmap> {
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
    kept(width, || {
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
