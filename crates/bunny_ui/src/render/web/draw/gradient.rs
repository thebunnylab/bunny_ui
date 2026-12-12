use crate::render::web::vector::{Color, Dither, Draw, Paint, Painter, Spread, Transform};

use crate::render::web::draw::area::Area;
use crate::render::web::draw::color::Rgba;
use crate::render::web::draw::pixmap::Pixmap;

/// Where a gradient's colors run, in CSS pixels of its tile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shading {
    /// Along the line from `start` to `end`.
    Linear { start: (f64, f64), end: (f64, f64) },
    /// Out from `center` over an ellipse of `radii`, the `inner` fraction of it at the first stop.
    Radial {
        center: (f64, f64),
        radii: (f64, f64),
        inner: f64,
    },
    /// Around `center` from `angle` radians.
    Conic { center: (f64, f64), angle: f64 },
}

/// A gradient: where it runs, its stops at offsets in 0..=1, and how it goes on past them.
#[derive(Debug, Clone, PartialEq)]
pub struct Ramp {
    pub shading: Shading,
    pub stops: Vec<(f64, Rgba)>,
    pub spread: Spread,
}

impl Ramp {
    pub fn is_opaque(&self) -> bool {
        self.stops.iter().all(|(_, color)| color.a == 255)
    }
}

/// The pixels of `ramp` laid in the tile at `tile` (device pixels) that fall inside the
/// whole-pixel `window`, dithered as Chrome does where `dither` puts the window in its layer,
/// and laid over the premultiplied `backdrop` when there is one: Skia blends a translucent
/// gradient in one step, rounding once.
pub(crate) fn gradient_window(
    ramp: &Ramp,
    windows: (Area, Area),
    scale: f64,
    paint: (Option<Dither>, Option<&[u8]>),
) -> Option<Pixmap> {
    let pixmap = shaded(ramp, windows, scale, paint)?;
    let bytes = pixmap.to_unpremultiplied();
    let pixels = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[r, g, b, a]| Rgba::new(r, g, b, a))
        .collect();
    Some(Pixmap {
        width: pixmap.width(),
        height: pixmap.height(),
        pixels,
    })
}

/// [`gradient_window`] as premultiplied pixels, rows `window` wide.
pub(crate) fn gradient_premultiplied(
    ramp: &Ramp,
    windows: (Area, Area),
    scale: f64,
    paint: (Option<Dither>, Option<&[u8]>),
) -> Option<Vec<[u8; 4]>> {
    let pixmap = shaded(ramp, windows, scale, paint)?;
    Some(
        pixmap
            .pixels()
            .iter()
            .map(|pixel| pixel.channels())
            .collect(),
    )
}

/// The gradient's pixels over the window's, the backdrop's premultiplied bytes when given.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the window is clamped to the canvas, whose sides fit in u32"
)]
fn shaded(
    ramp: &Ramp,
    (tile, window): (Area, Area),
    scale: f64,
    (dither, backdrop): (Option<Dither>, Option<&[u8]>),
) -> Option<crate::render::web::vector::Pixmap> {
    let (width, height) = (
        (window.right - window.left) as u32,
        (window.bottom - window.top) as u32,
    );
    let mut pixmap = crate::render::web::vector::Pixmap::new(width, height).ok()?;
    if let Some(bytes) = backdrop {
        let (pixels, _) = bytes.as_chunks::<4>();
        if pixels.len() != pixmap.pixels().len() {
            return None;
        }
        for (target, &[r, g, b, a]) in pixmap.pixels_mut().iter_mut().zip(pixels) {
            *target =
                crate::render::web::vector::Premultiplied::new(r.min(a), g.min(a), b.min(a), a)?;
        }
    }
    let shaded = vector_gradient(ramp)?
        .premultiplied()
        .with_spread(ramp.spread);
    let anchor = (tile.left.floor(), tile.top.floor());
    let place =
        Transform::translation(tile.left - anchor.0, tile.top - anchor.1).pre_scale(scale, scale);
    let transform = match ramp.shading {
        Shading::Radial {
            center: (x, y),
            radii: (width, height),
            ..
        } => place
            .pre_translate(x, y)
            .pre_scale(width.max(1.0e-6), height.max(1.0e-6)),
        Shading::Linear { .. } | Shading::Conic { .. } => place,
    };
    let rect = crate::render::web::vector::Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
    let mut painter = Painter::new();
    painter.set_dither(dither);
    painter.set_origin((
        pixel_i32(window.left - anchor.0),
        pixel_i32(window.top - anchor.1),
    ));
    painter.fill_rect(
        &mut pixmap,
        rect,
        &Paint::Gradient(&shaded, transform),
        &Draw::default(),
    );
    Some(pixmap)
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "offsets inside a canvas fit i32"
)]
fn pixel_i32(value: f64) -> i32 {
    value.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

fn vector_gradient(ramp: &Ramp) -> Option<crate::render::web::vector::Gradient> {
    let mut shaded = match ramp.shading {
        Shading::Linear {
            start: (x0, y0),
            end: (x1, y1),
        } => crate::render::web::vector::Gradient::linear(x0, y0, x1, y1),
        Shading::Radial { inner, .. } => crate::render::web::vector::Gradient::radial(
            0.0,
            0.0,
            inner.clamp(0.0, 1.0),
            0.0,
            0.0,
            1.0,
        ),
        Shading::Conic {
            center: (x, y),
            angle,
        } => crate::render::web::vector::Gradient::conic(angle - std::f64::consts::FRAC_PI_2, x, y),
    }
    .ok()?;
    for &(offset, color) in &ramp.stops {
        let channel = |value: u8| f32::from(value) / 255.0;
        let color = Color::new(
            channel(color.r),
            channel(color.g),
            channel(color.b),
            channel(color.a),
        );
        shaded.add_stop(offset.clamp(0.0, 1.0), color).ok()?;
    }
    Some(shaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(left: f64, top: f64, right: f64, bottom: f64) -> Area {
        Area {
            left,
            top,
            right,
            bottom,
        }
    }

    fn black_to_white(shading: Shading, spread: Spread) -> Ramp {
        Ramp {
            shading,
            stops: vec![(0.0, Rgba::BLACK), (1.0, Rgba::WHITE)],
            spread,
        }
    }

    #[test]
    fn linear_window_shades_along_the_line() {
        let gradient = black_to_white(
            Shading::Linear {
                start: (0.0, 0.0),
                end: (10.0, 0.0),
            },
            Spread::Pad,
        );
        let pixmap = gradient_window(
            &gradient,
            (area(0.0, 0.0, 10.0, 2.0), area(0.0, 0.0, 10.0, 2.0)),
            1.0,
            (None, None),
        )
        .expect("a pixmap");
        assert_eq!((pixmap.width, pixmap.height), (10, 2));
        let reds: Vec<u8> = pixmap.pixels[..10].iter().map(|pixel| pixel.r).collect();
        assert!(reds.windows(2).all(|pair| pair[0] < pair[1]), "{reds:?}");
        let shifted = gradient_window(
            &gradient,
            (area(0.0, 0.0, 10.0, 2.0), area(5.0, 0.0, 10.0, 1.0)),
            1.0,
            (None, None),
        )
        .expect("a pixmap");
        assert_eq!(shifted.pixels[0].r, reds[5]);
    }

    #[test]
    fn windows_round_each_pixel_as_their_whole_tile_does() {
        let stops = vec![
            (0.0, Rgba::opaque(80, 53, 192)),
            (0.45, Rgba::opaque(19, 11, 36)),
        ];
        let shading = Shading::Linear {
            start: (0.3, 0.7),
            end: (1500.1, 9.3),
        };
        let gradient = Ramp {
            shading,
            stops,
            spread: Spread::Pad,
        };
        let tile = area(0.0, 0.0, 2400.0, 40.0);
        let dither = |left: i32, top: i32| Some(Dither::at((left, top)));
        let whole =
            gradient_window(&gradient, (tile, tile), 1.6, (dither(0, 0), None)).expect("a pixmap");
        let windows = (0..40).map(|step| (step * 61 % 2300, step % 11, 2400, 40 - step % 13));
        for (left, top, right, bottom) in windows {
            let window = area(
                f64::from(left),
                f64::from(top),
                f64::from(right),
                f64::from(bottom),
            );
            let cut = gradient_window(&gradient, (tile, window), 1.6, (dither(left, top), None))
                .expect("a pixmap");
            for (row, line) in cut.pixels.chunks(cut.width as usize).enumerate() {
                let at = |value: i32| usize::try_from(value).unwrap_or(0);
                let start = (at(top) + row) * whole.width as usize + at(left);
                assert_eq!(
                    line,
                    &whole.pixels[start..start + line.len()],
                    "{left} {top} {row}"
                );
            }
        }
    }

    #[test]
    fn translucent_windows_blend_over_their_backdrop_once() {
        let shade = Rgba::new(0, 0, 0, 128);
        let gradient = Ramp {
            shading: Shading::Linear {
                start: (0.0, 0.0),
                end: (4.0, 0.0),
            },
            stops: vec![(0.0, shade), (1.0, shade)],
            spread: Spread::Pad,
        };
        let white = [255_u8; 16];
        let window = area(0.0, 0.0, 4.0, 1.0);
        let pixmap = gradient_window(&gradient, (window, window), 1.0, (None, Some(&white)))
            .expect("a pixmap");
        assert!(
            pixmap
                .pixels
                .iter()
                .all(|pixel| pixel.a == 255 && pixel.r == 127),
            "{pixmap:?}"
        );
        let dithered = Some(Dither::at((0, 0)));
        let pixmap = gradient_window(&gradient, (window, window), 1.0, (dithered, Some(&white)))
            .expect("a pixmap");
        assert!(
            pixmap
                .pixels
                .iter()
                .all(|pixel| pixel.a == 255 && (126..=128).contains(&pixel.r))
        );
    }

    #[test]
    fn radial_window_repeats_rings() {
        let gradient = black_to_white(
            Shading::Radial {
                center: (0.0, 0.0),
                radii: (4.0, 4.0),
                inner: 0.0,
            },
            Spread::Repeat,
        );
        let pixmap = gradient_window(
            &gradient,
            (area(0.0, 0.0, 12.0, 1.0), area(0.0, 0.0, 12.0, 1.0)),
            1.0,
            (None, None),
        )
        .expect("a pixmap");
        assert!(
            pixmap.pixels[3].r > 150 && pixmap.pixels[4].r < 60,
            "{:?}",
            &pixmap.pixels[..6]
        );
    }
}
