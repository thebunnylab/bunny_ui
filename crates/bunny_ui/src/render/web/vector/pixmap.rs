use std::error::Error;
use std::fmt;

use crate::render::web::vector::color::{Color, Premultiplied};
use crate::render::web::vector::raster::IntRect;
use crate::render::web::vector::size::{self, SizeError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixmapError {
    Size(SizeError),
    Length { expected: usize, actual: usize },
}

impl fmt::Display for PixmapError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Size(error) => error.fmt(formatter),
            Self::Length { expected, actual } => {
                write!(
                    formatter,
                    "expected {expected} bytes of pixels, got {actual}"
                )
            }
        }
    }
}

impl Error for PixmapError {}

impl From<SizeError> for PixmapError {
    fn from(error: SizeError) -> Self {
        Self::Size(error)
    }
}

/// A premultiplied RGBA8 image, rows from the top.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixmap {
    width: u32,
    height: u32,
    pixels: Vec<Premultiplied>,
}

impl Pixmap {
    pub fn new(width: u32, height: u32) -> Result<Self, SizeError> {
        let pixels = size::area(width, height)?;
        Ok(Self {
            width,
            height,
            pixels: vec![Premultiplied::TRANSPARENT; pixels],
        })
    }

    /// Reads straight-alpha RGBA bytes, four per pixel, as `ImageData` holds them.
    pub fn from_unpremultiplied(
        width: u32,
        height: u32,
        bytes: &[u8],
    ) -> Result<Self, PixmapError> {
        let pixels = size::area(width, height)?;
        if bytes.len() != pixels * 4 {
            return Err(PixmapError::Length {
                expected: pixels * 4,
                actual: bytes.len(),
            });
        }
        let pixels = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[red, green, blue, alpha]| {
                Premultiplied::from_unpremultiplied(red, green, blue, alpha)
            })
            .collect();
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    pub const fn width(&self) -> u32 {
        self.width
    }

    pub const fn height(&self) -> u32 {
        self.height
    }

    pub fn bounds(&self) -> IntRect {
        IntRect::from_size(self.width, self.height)
    }

    pub fn pixels(&self) -> &[Premultiplied] {
        &self.pixels
    }

    pub fn pixels_mut(&mut self) -> &mut [Premultiplied] {
        &mut self.pixels
    }

    pub fn pixel(&self, x: i32, y: i32) -> Option<Premultiplied> {
        self.index(x, y).map(|index| self.pixels[index])
    }

    pub fn set_pixel(&mut self, x: i32, y: i32, pixel: Premultiplied) {
        if let Some(index) = self.index(x, y) {
            self.pixels[index] = pixel;
        }
    }

    pub fn fill(&mut self, color: Color) {
        self.pixels.fill(Premultiplied::from_color(color));
    }

    /// Straight-alpha RGBA bytes, four per pixel.
    pub fn to_unpremultiplied(&self) -> Vec<u8> {
        self.pixels
            .iter()
            .flat_map(|pixel| pixel.unpremultiplied())
            .collect()
    }

    /// `len` pixels of row `y` from `x` on; empty when the run leaves the pixmap.
    pub(crate) fn row_mut(&mut self, x: i32, y: i32, len: usize) -> &mut [Premultiplied] {
        match self.index(x, y) {
            Some(start) if start + len <= self.pixels.len() => &mut self.pixels[start..start + len],
            _ => &mut [],
        }
    }

    pub(crate) fn index(&self, x: i32, y: i32) -> Option<usize> {
        let (x, y) = (u32::try_from(x).ok()?, u32::try_from(y).ok()?);
        if x >= self.width || y >= self.height {
            return None;
        }
        usize::try_from(u64::from(y) * u64::from(self.width) + u64::from(x)).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_pixmaps_are_transparent_and_bounded() {
        let pixmap = Pixmap::new(4, 3).expect("a small pixmap");
        assert_eq!(pixmap.pixels().len(), 12);
        assert_eq!(pixmap.pixel(3, 2), Some(Premultiplied::TRANSPARENT));
        assert_eq!(pixmap.pixel(4, 0), None);
        assert_eq!(pixmap.pixel(-1, 0), None);
        assert!(Pixmap::new(u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn unpremultiplied_bytes_round_trip() {
        let bytes = [255, 0, 0, 255, 0, 255, 0, 128, 9, 9, 9, 0];
        let pixmap = Pixmap::from_unpremultiplied(3, 1, &bytes).expect("matching length");
        assert_eq!(
            pixmap.pixel(1, 0).map(Premultiplied::channels),
            Some([0, 128, 0, 128])
        );
        assert_eq!(
            pixmap.to_unpremultiplied(),
            [255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 0, 0]
        );
        assert_eq!(
            Pixmap::from_unpremultiplied(2, 1, &bytes),
            Err(PixmapError::Length {
                expected: 8,
                actual: 12
            })
        );
    }

    #[test]
    fn rows_outside_the_pixmap_are_empty() {
        let mut pixmap = Pixmap::new(4, 2).expect("a small pixmap");
        assert_eq!(pixmap.row_mut(1, 1, 3).len(), 3);
        assert_eq!(pixmap.row_mut(2, 1, 3).len(), 0);
        assert_eq!(pixmap.row_mut(0, 2, 1).len(), 0);
    }
}
