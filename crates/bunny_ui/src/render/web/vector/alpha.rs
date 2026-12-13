use crate::render::web::vector::path::Path;
use crate::render::web::vector::raster::{FillRule, IntRect, Rasterizer, Span, SpanSink};
use crate::render::web::vector::transform::Transform;

/// A coverage bitmap with its own device rectangle, as a rasterized glyph is: one byte a pixel,
/// rows from the top.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AlphaMap {
    bounds: IntRect,
    alpha: Vec<u8>,
}

impl AlphaMap {
    /// The coverage of `path`, mapped by `transform`, over the pixels it reaches.
    pub fn of_path(
        rasterizer: &mut Rasterizer,
        path: &Path,
        rule: FillRule,
        transform: Transform,
    ) -> Self {
        let Some(bounds) = path
            .control_bounds()
            .and_then(|bounds| IntRect::round_out(transform.map_bounds(bounds)))
        else {
            return Self::default();
        };
        let mut map = Self {
            bounds,
            alpha: vec![0; bounds.width() as usize * bounds.height() as usize],
        };
        if map.alpha.is_empty() {
            return Self::default();
        }
        rasterizer.fill(path, rule, transform, bounds, &mut map);
        map
    }

    /// Coverage already rasterized over `bounds`, a byte a pixel, rows from the top; empty when
    /// the bytes do not fill the rectangle.
    #[must_use]
    pub fn from_coverage(bounds: IntRect, alpha: Vec<u8>) -> Self {
        let pixels = u64::from(bounds.width()) * u64::from(bounds.height());
        if alpha.is_empty() || u64::try_from(alpha.len()).ok() != Some(pixels) {
            return Self::default();
        }
        Self { bounds, alpha }
    }

    pub const fn bounds(&self) -> IntRect {
        self.bounds
    }

    pub fn data(&self) -> &[u8] {
        &self.alpha
    }

    pub fn is_empty(&self) -> bool {
        self.alpha.is_empty()
    }

    /// Hands the coverage on as spans, shifted by `offset` and cut to `region`.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "the map's sides fit its i32 rectangle"
    )]
    pub(crate) fn spans<S: SpanSink>(&self, offset: (i32, i32), region: IntRect, sink: &mut S) {
        let width = self.bounds.width() as usize;
        if width == 0 {
            return;
        }
        for (row, alphas) in self.alpha.chunks_exact(width).enumerate() {
            let y = self.bounds.top + row as i32 + offset.1;
            if y < region.top || y >= region.bottom {
                continue;
            }
            let mut start = 0;
            while start < width {
                let coverage = alphas[start];
                let mut end = start + 1;
                while end < width && alphas[end] == coverage {
                    end += 1;
                }
                let x = self.bounds.left + start as i32 + offset.0;
                let (from, to) = (
                    x.max(region.left),
                    (x + (end - start) as i32).min(region.right),
                );
                if coverage > 0 && from < to {
                    sink.span(Span {
                        x: from,
                        y,
                        len: (to - from).unsigned_abs(),
                        coverage,
                    });
                }
                start = end;
            }
        }
    }
}

impl AlphaMap {
    /// Hands the coverage on row by row, shifted by `offset` and cut to `region`.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss,
        reason = "the map's sides fit its i32 rectangle; cuts are inside the row"
    )]
    pub(crate) fn rows(
        &self,
        offset: (i32, i32),
        region: IntRect,
        mut row: impl FnMut(i32, i32, &[u8]),
    ) {
        let width = self.bounds.width() as usize;
        if width == 0 {
            return;
        }
        let left = self.bounds.left + offset.0;
        let (from, to) = (
            left.max(region.left),
            (left + width as i32).min(region.right),
        );
        if from >= to {
            return;
        }
        let (skip, take) = ((from - left) as usize, (to - from) as usize);
        for (index, alphas) in self.alpha.chunks_exact(width).enumerate() {
            let y = self.bounds.top + index as i32 + offset.1;
            if y >= region.top && y < region.bottom {
                row(from, y, &alphas[skip..skip + take]);
            }
        }
    }
}

impl SpanSink for AlphaMap {
    #[allow(
        clippy::cast_sign_loss,
        reason = "spans arrive inside the map's rectangle"
    )]
    fn span(&mut self, span: Span) {
        let width = self.bounds.width() as usize;
        let row = (span.y - self.bounds.top) as usize;
        let start = row * width + (span.x - self.bounds.left) as usize;
        if let Some(pixels) = self.alpha.get_mut(start..start + span.len as usize) {
            pixels.fill(span.coverage);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_rasterize_into_their_own_rectangle_and_spans_shift() {
        let mut path = Path::new();
        path.rect(0.5, 0.0, 2.0, 2.0);
        let mut rasterizer = Rasterizer::new();
        let map = AlphaMap::of_path(
            &mut rasterizer,
            &path,
            FillRule::NonZero,
            Transform::translation(10.0, 20.0),
        );
        assert_eq!(map.bounds(), IntRect::new(10, 20, 13, 22));
        assert_eq!(map.data(), [128, 255, 128, 128, 255, 128]);
        let mut spans = Vec::new();
        map.spans((1, 0), IntRect::new(0, 0, 13, 21), &mut |span| {
            spans.push(span)
        });
        assert_eq!(
            spans,
            [
                Span {
                    x: 11,
                    y: 20,
                    len: 1,
                    coverage: 128
                },
                Span {
                    x: 12,
                    y: 20,
                    len: 1,
                    coverage: 255
                }
            ]
        );
    }
}
