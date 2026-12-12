use crate::render::web::draw::pixmap::Pixmap;

/// Coverage kept by a mask, one value per pixel of a window of the canvas.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Plane {
    pub(crate) left: u32,
    pub(crate) top: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) alpha: Vec<f32>,
}

impl Plane {
    pub(crate) fn new(left: u32, top: u32, width: u32, height: u32) -> Self {
        Self {
            left,
            top,
            width,
            height,
            alpha: vec![0.0; width as usize * height as usize],
        }
    }

    /// Lays `layer` under what the plane already holds, as `mask-composite: add` does for
    /// layers listed later.
    pub(crate) fn add_under(&mut self, layer: &Pixmap, luminance: bool) {
        for (value, pixel) in self.alpha.iter_mut().zip(&layer.pixels) {
            let mut alpha = f32::from(pixel.a) / 255.0;
            if luminance {
                let channel = |value: u8| f32::from(value) / 255.0;
                alpha *= 0.0722f32.mul_add(
                    channel(pixel.b),
                    0.2126f32.mul_add(channel(pixel.r), 0.7152 * channel(pixel.g)),
                );
            }
            *value = alpha.mul_add(1.0 - *value, *value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::web::draw::color::Rgba;

    #[test]
    fn plane_adds_layers_and_reads_luminance() {
        let mut plane = Plane::new(0, 0, 2, 1);
        let half = Pixmap {
            width: 2,
            height: 1,
            pixels: vec![Rgba::new(0, 0, 0, 128), Rgba::WHITE],
        };
        plane.add_under(&half, false);
        assert!((plane.alpha[0] - 0.502).abs() < 0.01);
        plane.add_under(&half, false);
        assert!((plane.alpha[0] - 0.752).abs() < 0.01);
        let mut lit = Plane::new(0, 0, 2, 1);
        lit.add_under(&half, true);
        assert_eq!(lit.alpha, [0.0, 1.0]);
    }
}
