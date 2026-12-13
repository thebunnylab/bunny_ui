use crate::render::web::vector::path::Path;
use crate::render::web::vector::raster::{FillRule, Gaps, IntRect, Rasterizer, Span, SpanSink};
use crate::render::web::vector::size::{self, SizeError};
use crate::render::web::vector::transform::Transform;

/// A coverage mask over a pixmap, used as a clip. It starts open and every path it intersects
/// narrows it, so successive clips combine by multiplying their coverage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mask {
    width: u32,
    height: u32,
    alpha: Vec<u8>,
    bounds: IntRect,
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "the product of two bytes over 255 fits a byte"
)]
pub(crate) const fn multiply(a: u8, b: u8) -> u8 {
    let product = a as u32 * b as u32 + 128;
    ((product + (product >> 8)) >> 8) as u8
}

impl Mask {
    pub fn new(width: u32, height: u32) -> Result<Self, SizeError> {
        let pixels = size::area(width, height)?;
        Ok(Self {
            width,
            height,
            alpha: vec![255; pixels],
            bounds: IntRect::from_size(width, height),
        })
    }

    pub const fn width(&self) -> u32 {
        self.width
    }

    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Where coverage may be nonzero; everything outside is fully clipped.
    pub const fn bounds(&self) -> IntRect {
        self.bounds
    }

    pub const fn is_empty(&self) -> bool {
        self.bounds.is_empty()
    }

    pub fn data(&self) -> &[u8] {
        &self.alpha
    }

    pub fn alpha(&self, x: i32, y: i32) -> u8 {
        self.index(x, y)
            .and_then(|index| self.alpha.get(index).copied())
            .unwrap_or(0)
    }

    /// Row `y` from `x` on, `len` pixels long; empty when the run leaves the mask.
    pub(crate) fn row(&self, x: i32, y: i32, len: usize) -> &[u8] {
        self.index(x, y)
            .and_then(|start| self.alpha.get(start..start + len))
            .unwrap_or(&[])
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        let (x, y) = (u32::try_from(x).ok()?, u32::try_from(y).ok()?);
        if x >= self.width || y >= self.height {
            return None;
        }
        usize::try_from(u64::from(y) * u64::from(self.width) + u64::from(x)).ok()
    }

    pub fn intersect_path(
        &mut self,
        rasterizer: &mut Rasterizer,
        path: &Path,
        rule: FillRule,
        transform: Transform,
    ) {
        let region = self.bounds;
        if region.is_empty() {
            return;
        }
        let mut narrow = Narrow {
            mask: self,
            covered: IntRect::EMPTY,
        };
        let mut gaps = Gaps::new(&mut narrow, region);
        rasterizer.fill(path, rule, transform, region, &mut gaps);
        gaps.finish();
        let covered = narrow.covered;
        self.bounds = covered.intersect(region);
    }

    pub fn intersect(&mut self, other: &Self) {
        let region = self.bounds.intersect(other.bounds);
        for y in self.bounds.top..self.bounds.bottom {
            for x in self.bounds.left..self.bounds.right {
                let Some(index) = self.index(x, y) else {
                    continue;
                };
                let keep = if region.contains(x, y) {
                    other.alpha(x, y)
                } else {
                    0
                };
                self.alpha[index] = multiply(self.alpha[index], keep);
            }
        }
        self.bounds = region;
    }
}

struct Narrow<'a> {
    mask: &'a mut Mask,
    covered: IntRect,
}

impl SpanSink for Narrow<'_> {
    fn span(&mut self, span: Span) {
        let Some(start) = self.mask.index(span.x, span.y) else {
            return;
        };
        let end = (start + span.len as usize).min(self.mask.alpha.len());
        let pixels = &mut self.mask.alpha[start..end];
        if span.coverage == 0 {
            pixels.fill(0);
        } else {
            for alpha in pixels {
                *alpha = multiply(*alpha, span.coverage);
            }
            let rect = IntRect::new(span.x, span.y, span.end(), span.y + 1);
            self.covered = self.covered.union(rect);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiply_rounds_like_exact_division() {
        for a in 0..=255_u8 {
            for b in [0_u8, 1, 127, 128, 200, 255] {
                let exact = (f64::from(a) * f64::from(b) / 255.0).round();
                assert_eq!(f64::from(multiply(a, b)), exact, "{a} * {b}");
            }
        }
    }

    #[test]
    fn new_masks_are_open_and_reads_outside_are_closed() {
        let mask = Mask::new(3, 2).expect("a small mask");
        assert_eq!(mask.alpha(2, 1), 255);
        assert_eq!(mask.alpha(3, 0), 0);
        assert_eq!(mask.alpha(-1, 0), 0);
        assert_eq!(mask.bounds(), IntRect::new(0, 0, 3, 2));
        assert!(Mask::new(1 << 20, 1 << 20).is_err());
    }
}
