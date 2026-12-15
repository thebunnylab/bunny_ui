use super::{SkiaMatrix, SkiaPath, SkiaPoint, SkiaRasterizer, round_out};
use crate::render::web::vector::raster::{IntRect, SpanSink};
use crate::render::web::vector::stroke::LineCap;

/// One draw call of Skia's CPU backend, with the matrix the canvas holds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SkiaShape<'a> {
    /// `drawPath` of an anti-aliased fill; the path is already in device space.
    Path(&'a SkiaPath),
    /// `drawRect` of an anti-aliased fill.
    Rect([f32; 4], SkiaMatrix),
    /// `drawOval` of an anti-aliased fill.
    Oval([f32; 4], SkiaMatrix),
    /// `drawRect` of an aliased fill: the device rect rounded to whole pixels.
    Crisp([f32; 4], SkiaMatrix),
    /// An anti-aliased hairline along a device path with its caps, as strokes no wider than a
    /// pixel draw.
    Hair(&'a SkiaPath, LineCap),
    /// `drawRect` stroked `width` wide with miter joins; a matrix that keeps rects as rects.
    Frame([f32; 4], f32, SkiaMatrix),
    /// A [`SkiaShape::Path`] drawn `by` device pixels further, its points moved once, when drawn.
    MovedPath(&'a SkiaPath, SkiaPoint),
    /// A [`SkiaShape::Hair`] drawn `by` device pixels further, its points moved once, when drawn.
    MovedHair(&'a SkiaPath, LineCap, SkiaPoint),
}

/// `path` mapped through the translation `by`, as `SkDraw::drawPath` maps it through the matrix.
fn moved(path: &SkiaPath, by: SkiaPoint) -> SkiaPath {
    path.transformed(SkiaMatrix::translate(by.x, by.y))
}

/// The bounds of `path` moved by `by`: adding a constant keeps the order of floats, so these
/// are the bounds of the moved points.
fn moved_bounds(path: &SkiaPath, by: SkiaPoint) -> Option<[f32; 4]> {
    let [l, t, r, b] = path.bounds()?;
    Some([l + by.x, t + by.y, r + by.x, b + by.y])
}

impl SkiaShape<'_> {
    /// The device pixels the drawing can touch.
    pub fn bounds(&self) -> Option<IntRect> {
        let grown = |bounds: [f32; 4], by: f32| {
            let bounds = [
                bounds[0] - by,
                bounds[1] - by,
                bounds[2] + by,
                bounds[3] + by,
            ];
            bounds
                .iter()
                .all(|v| v.is_finite())
                .then(|| round_out(bounds))
        };
        match *self {
            Self::Path(path) => grown(path.bounds()?, 1.0),
            Self::Hair(path, _) => grown(path.bounds()?, 3.0),
            Self::MovedPath(path, by) => grown(moved_bounds(path, by)?, 1.0),
            Self::MovedHair(path, _, by) => grown(moved_bounds(path, by)?, 3.0),
            Self::Rect(rect, matrix) | Self::Oval(rect, matrix) | Self::Crisp(rect, matrix) => {
                grown(mapped_bounds(rect, matrix), 1.0)
            }
            Self::Frame(rect, width, matrix) => {
                let reach = width * matrix.sx.abs().max(matrix.sy.abs()) / 2.0 + 1.0;
                grown(mapped_bounds(rect, matrix), reach)
            }
        }
    }

    /// Sends the drawing's coverage to `sink`, inside `clip`, the whole device clip.
    pub fn draw<S: SpanSink>(&self, clip: IntRect, sink: &mut S) {
        match *self {
            Self::Path(path) => {
                SkiaRasterizer::fill_path(path, clip, sink);
            }
            Self::Rect(rect, matrix) => {
                SkiaRasterizer::draw_rect(rect, matrix, clip, sink);
            }
            Self::Oval(rect, matrix) => {
                SkiaRasterizer::draw_oval(rect, matrix, clip, sink);
            }
            Self::Crisp(rect, matrix) => crisp_rect(rect, matrix, clip, sink),
            Self::Hair(path, cap) => {
                SkiaRasterizer::capped_hair_path(path, cap, clip, sink);
            }
            Self::MovedPath(path, by) => {
                SkiaRasterizer::fill_path(&moved(path, by), clip, sink);
            }
            Self::MovedHair(path, cap, by) => {
                SkiaRasterizer::capped_hair_path(&moved(path, by), cap, clip, sink);
            }
            Self::Frame(rect, width, matrix) => {
                if SkiaRasterizer::stroke_rect(rect, width, matrix, clip, sink).is_none() {
                    let half = width / 2.0;
                    let [l, t, r, b] = rect;
                    let ring = SkiaPath::rect(l - half, t - half, r + half, b + half, 0);
                    let mut ring =
                        ring.with_rule(crate::render::web::vector::raster::FillRule::EvenOdd);
                    if r - l > width && b - t > width {
                        ring.append(&SkiaPath::rect(l + half, t + half, r - half, b - half, 0));
                    }
                    SkiaRasterizer::fill_path(&ring.transformed(matrix), clip, sink);
                }
            }
        }
    }
}

fn mapped_bounds(rect: [f32; 4], matrix: SkiaMatrix) -> [f32; 4] {
    let [l, t, r, b] = rect;
    let corners = [(l, t), (r, t), (r, b), (l, b)].map(|(x, y)| {
        let p = matrix.map(super::SkiaPoint::new(x, y));
        (p.x, p.y)
    });
    corners.iter().fold(
        [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ],
        |[l, t, r, b], &(x, y)| [l.min(x), t.min(y), r.max(x), b.max(y)],
    )
}

/// `SkScan::FillRect` of the device rect rounded side by side, as an aliased `drawRect` does;
/// a matrix that turns rects into other shapes fills the mapped corners' bounds' pixel centers.
#[allow(
    clippy::cast_sign_loss,
    reason = "the rounded rect is clipped and not empty"
)]
fn crisp_rect<S: SpanSink>(rect: [f32; 4], matrix: SkiaMatrix, clip: IntRect, sink: &mut S) {
    let device = matrix
        .map_rect(rect)
        .unwrap_or_else(|| mapped_bounds(rect, matrix));
    let round = |v: f32| (v + 0.5).floor() as i32;
    let pixels = IntRect::new(
        round(device[0]),
        round(device[1]),
        round(device[2]),
        round(device[3]),
    )
    .intersect(clip);
    if pixels.is_empty() {
        return;
    }
    let len = (pixels.right - pixels.left) as u32;
    for y in pixels.top..pixels.bottom {
        sink.blit(
            crate::render::web::vector::raster::Span {
                x: pixels.left,
                y,
                len,
                coverage: 255,
            },
            super::SkiaBlit::Run,
        );
    }
}
