use crate::render::web::draw::color::{Rgba, blit_solid, coverage_byte};

/// Straight eight-bit pixels, rows top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixmap {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<Rgba>,
}

impl Pixmap {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![Rgba::TRANSPARENT; width as usize * height as usize],
        }
    }

    fn index(&self, x: u32, y: u32) -> Option<usize> {
        (x < self.width && y < self.height).then(|| y as usize * self.width as usize + x as usize)
    }

    pub fn pixel(&self, x: u32, y: u32) -> Option<Rgba> {
        self.pixels.get(self.index(x, y)?).copied()
    }

    /// Blits `color` over the pixel at `x`, `y` at `coverage`, as Skia blits a solid color.
    pub fn blend(&mut self, x: u32, y: u32, color: Rgba, coverage: f32) {
        if let Some(pixel) = self
            .index(x, y)
            .and_then(|index| self.pixels.get_mut(index))
        {
            *pixel = blit_solid(*pixel, color, coverage_byte(f64::from(coverage)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Rgba = Rgba::opaque(255, 0, 0);

    #[test]
    fn pixmap_ignores_pixels_outside_its_bounds() {
        let mut pixmap = Pixmap::new(2, 2);
        pixmap.blend(5, 0, RED, 1.0);
        pixmap.blend(1, 1, RED, 1.0);
        assert_eq!(pixmap.pixel(1, 1), Some(RED));
        assert_eq!(pixmap.pixel(0, 1), Some(Rgba::TRANSPARENT));
        assert_eq!(pixmap.pixel(2, 0), None);
    }
}
