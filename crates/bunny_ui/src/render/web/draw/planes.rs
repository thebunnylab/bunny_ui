//! A picture kept as the Y, Cb and Cr planes its file holds, for a GPU to sample each on its own
//! and convert after, as Chrome's GPU raster draws a JPEG or an opaque lossy WebP.

use std::sync::Arc;

/// BT.601 planes, a byte a sample, rows with no padding.
#[derive(Debug, Clone, PartialEq)]
pub struct Planes {
    /// The whole picture's sides.
    pub size: (u32, u32),
    /// The mipmap level the planes hold: at 0 the chroma planes may be half as wide, or half as
    /// wide and tall, as the picture (rounded up); at any other every plane is as large.
    pub level: u32,
    /// The sides of each plane.
    pub sides: [(u32, u32); 3],
    pub samples: [Arc<[u8]>; 3],
    /// Whether the samples span the range of video, as a WebP's do, rather than a byte's whole one.
    pub limited: bool,
    /// How the picture's colors convert to sRGB; `None` when they are sRGB.
    pub gamut: Option<Gamut>,
}

/// A color space as Skia keeps it: the curve its channels share, `[g, a, b, c, d, e, f]`, and the
/// matrix from its linear colors to linear sRGB, by rows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gamut {
    pub curve: [f32; 7],
    pub matrix: [[f32; 3]; 3],
}

impl Planes {
    /// The sides of the picture the planes hold: the whole one's, or its level's.
    #[must_use]
    pub const fn held(&self) -> (u32, u32) {
        if self.level == 0 { self.size } else { self.sides[0] }
    }

    /// Whether the planes are laid out as their sides say, with none empty.
    #[must_use]
    pub fn sound(&self) -> bool {
        let fits = |(side, samples): (&(u32, u32), &Arc<[u8]>)| {
            side.0 > 0 && side.1 > 0 && samples.len() as u64 == u64::from(side.0) * u64::from(side.1)
        };
        let [y, cb, cr] = self.sides;
        let half = |side: u32| side.div_ceil(2);
        y == self.held()
            && cb == cr
            && (cb == y || self.level == 0 && (cb == (half(y.0), y.1) || cb == (half(y.0), half(y.1))))
            && self.sides.iter().zip(&self.samples).all(fits)
    }
}
