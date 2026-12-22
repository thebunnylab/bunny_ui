//! Shapes drawn with Skia's CPU coverage and blends, in Chrome's raster tiles, so that
//! boxes, rounded boxes and borders come out as Chrome draws them.

use crate::render::web::draw::area::Area;
use crate::render::web::draw::color::{Rgba, bytes, pixel};
use crate::render::web::vector::{
    ChromeTiles, IntRect, LayerTiles, SkiaBlit, SkiaColor, SkiaFigure, SkiaMatrix, SkiaPath, SkiaPoint,
    SkiaRRect, SkiaRasterizer, Span, SpanSink,
};

use crate::render::web::draw::pixmap::Pixmap;

pub(crate) const fn skia_color(color: Rgba) -> SkiaColor {
    SkiaColor::new(color.r, color.g, color.b, color.a)
}

/// `pixel` after Skia blits `color` through an A8 glyph mask's `alpha`.
pub(crate) fn mask_blend(under: Rgba, color: SkiaColor, alpha: u8) -> Rgba {
    pixel(color.blend(bytes(under), alpha, SkiaBlit::Mask))
}

/// The paint of a stroke `width` wide that Skia draws as a hairline: its alpha scaled in
/// 256ths by the stroke's coverage of a pixel, as `modifyPaintForHairlines` does.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the coverage lies in 0..=1"
)]
pub(crate) fn hairline_color(color: Rgba, width: f32) -> Rgba {
    match SkiaRasterizer::hairline_coverage(width, SkiaMatrix::IDENTITY) {
        Some(coverage) if coverage < 1.0 => {
            let scale = (coverage * 256.0) as u32;
            Rgba {
                a: u8::try_from((u32::from(color.a) * scale) >> 8).unwrap_or(0),
                ..color
            }
        }
        _ => color,
    }
}

/// Where Skia's blits of one shape go: runs of pixels of a row of the pixmap that holds the
/// canvas, each at one coverage through one blitter entry point.
pub(crate) trait Runs {
    /// Whether the runs pass through `SkAAClipBlitter`: see [`SpanSink::force_rle`].
    fn force_rle(&self) -> bool {
        false
    }

    /// The tile drawn next: its clip, what Skia's device clips to, and where its device's
    /// first row lies, both in the target's pixels.
    fn enter_tile(&mut self, clip: IntRect, top: i32) {
        let _ = (clip, top);
    }

    fn run(&mut self, y: u32, span: (u32, u32), coverage: u8, blit: SkiaBlit);
}

/// A run of one row of a pixmap at one coverage, as a blitter wrote it: what the lowering keeps
/// of a shape Skia fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub y: u32,
    pub x: u32,
    pub len: u32,
    pub coverage: u8,
    pub blit: SkiaBlit,
}

impl Runs for Vec<Run> {
    fn run(&mut self, y: u32, (start, end): (u32, u32), coverage: u8, blit: SkiaBlit) {
        self.push(Run {
            y,
            x: start,
            len: end - start,
            coverage,
            blit,
        });
    }
}

/// A color blitted into a pixmap.
pub(crate) struct Paint<'a> {
    pixmap: &'a mut Pixmap,
    color: SkiaColor,
    /// The color itself, when it is opaque: what a full-coverage blit leaves.
    solid: Option<Rgba>,
}

impl<'a> Paint<'a> {
    pub(crate) fn new(pixmap: &'a mut Pixmap, color: Rgba) -> Self {
        Self {
            pixmap,
            color: skia_color(color),
            solid: (color.a == 255).then_some(color),
        }
    }
}

impl Runs for Paint<'_> {
    fn run(&mut self, y: u32, (start, end): (u32, u32), coverage: u8, blit: SkiaBlit) {
        let row = y as usize * self.pixmap.width as usize;
        let Some(pixels) = self
            .pixmap
            .pixels
            .get_mut(row + start as usize..row + end as usize)
        else {
            return;
        };
        if let Some(solid) = self.solid.filter(|_| coverage == 255) {
            pixels.fill(solid);
            return;
        }
        let mut last: Option<(Rgba, Rgba)> = None;
        for under in pixels {
            let blended = match last {
                Some((was, over)) if was == *under => over,
                _ => pixel(self.color.blend(bytes(*under), coverage, blit)),
            };
            last = Some((*under, blended));
            *under = blended;
        }
    }
}

/// The pixels one tile owns, which a shape drawn in that tile's coordinates blits into.
struct Owned<'a, T> {
    target: &'a mut T,
    pixels: IntRect,
    offset: (i32, i32),
}

impl<T: Runs> SpanSink for Owned<'_, T> {
    const BLENDS: bool = true;

    fn force_rle(&self) -> bool {
        self.target.force_rle()
    }

    fn span(&mut self, span: Span) {
        self.blit(span, SkiaBlit::Run);
    }

    #[allow(clippy::cast_sign_loss, reason = "owned pixels lie inside the pixmap")]
    fn blit(&mut self, span: Span, blit: SkiaBlit) {
        let y = span.y + self.offset.1;
        if y < self.pixels.top || y >= self.pixels.bottom {
            return;
        }
        let start = (span.x + self.offset.0).max(self.pixels.left);
        let end = (span.end() + self.offset.0).min(self.pixels.right);
        if start >= end {
            return;
        }
        self.target
            .run(y as u32, (start as u32, end as u32), span.coverage, blit);
    }
}

/// One Skia draw: the device matrix, the device clip and where its coverage goes.
pub(crate) enum Shape<'a> {
    Rect([f32; 4]),
    RRect(&'a SkiaRRect),
    DRRect(&'a SkiaRRect, &'a SkiaRRect),
    /// A border Blink strokes down its middle, `width` wide; drawn as the ring when Skia
    /// would stroke it into a path first.
    Stroke(&'a SkiaRRect, &'a SkiaRRect, f32),
    Frame([f32; 4], f32),
    /// A path filled with anti-aliased edges, as Skia fills a clip path.
    Path(&'a SkiaPath),
    /// A rounded rect as `SkAAClip` lays it when a canvas clips to it: `SkPath::addRRect`
    /// filled with its coverage in runs.
    ClipRRect(&'a SkiaRRect),
    /// A path as `SkAAClip` lays it when a canvas clips to it: filled with its coverage in runs.
    ClipPath(&'a SkiaPath),
    /// A draw call recorded elsewhere, in the canvas's device pixels.
    Figure(&'a SkiaFigure),
}

impl Shape<'_> {
    fn draw<S: SpanSink>(&self, matrix: SkiaMatrix, clip: IntRect, sink: &mut S) {
        match *self {
            Self::Rect(rect) => {
                SkiaRasterizer::draw_rect(rect, matrix, clip, sink);
            }
            Self::RRect(rrect) => {
                SkiaRasterizer::draw_rrect(rrect, matrix, clip, sink);
            }
            Self::DRRect(outer, inner) => {
                SkiaRasterizer::draw_drrect(outer, inner, matrix, clip, sink);
            }
            Self::Stroke(outer, inner, width) => {
                let middle = outer.inset(width / 2.0, width / 2.0);
                if SkiaRasterizer::stroke_rrect(&middle, width, matrix, clip, sink).is_none() {
                    SkiaRasterizer::draw_drrect(outer, inner, matrix, clip, sink);
                }
            }
            Self::Path(path) => {
                SkiaRasterizer::fill_path(&path.transformed(matrix), clip, sink);
            }
            Self::ClipRRect(rrect) => {
                SkiaRasterizer::clip_path(&rrect.to_path().transformed(matrix), clip, sink);
            }
            Self::ClipPath(path) => {
                SkiaRasterizer::clip_path(&path.transformed(matrix), clip, sink);
            }
            Self::Figure(figure) if matrix == SkiaMatrix::IDENTITY => {
                figure.shape().draw(clip, sink);
            }
            Self::Figure(figure) => figure.moved(matrix.tx, matrix.ty).shape().draw(clip, sink),
            Self::Frame(rect, width) => {
                if SkiaRasterizer::stroke_rect(rect, width, matrix, clip, sink).is_none() {
                    let half = width / 2.0;
                    let [l, t, r, b] = rect;
                    let sides = [
                        [l - half, t - half, r + half, t + half],
                        [l - half, b - half, r + half, b + half],
                        [l - half, t + half, l + half, b - half],
                        [r - half, t + half, r + half, b - half],
                    ];
                    for side in sides {
                        SkiaRasterizer::draw_rect(side, matrix, clip, sink);
                    }
                }
            }
        }
    }
}

/// The device area a path's points span, empty for a path with none.
pub(crate) fn path_area(path: &SkiaPath) -> Area {
    path.bounds().map_or(
        Area {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        },
        |[left, top, right, bottom]| Area {
            left: f64::from(left),
            top: f64::from(top),
            right: f64::from(right),
            bottom: f64::from(bottom),
        },
    )
}

/// The device area a polygon's corners span.
pub(crate) fn points_area(points: &[SkiaPoint]) -> Area {
    points.iter().fold(
        Area {
            left: f64::INFINITY,
            top: f64::INFINITY,
            right: f64::NEG_INFINITY,
            bottom: f64::NEG_INFINITY,
        },
        |area, point| Area {
            left: area.left.min(f64::from(point.x)),
            top: area.top.min(f64::from(point.y)),
            right: area.right.max(f64::from(point.x)),
            bottom: area.bottom.max(f64::from(point.y)),
        },
    )
}

/// The device pixels a recorded draw call can touch.
pub(crate) fn figure_area(figure: &SkiaFigure) -> Option<Area> {
    let bounds = figure.shape().bounds()?;
    Some(Area {
        left: f64::from(bounds.left),
        top: f64::from(bounds.top),
        right: f64::from(bounds.right),
        bottom: f64::from(bounds.bottom),
    })
}

/// Where a canvas lies in a layer Chrome tiles: the layer pixel its first pixel shows, and the
/// layer's pixels. Tiles follow the layer, wherever a canvas cuts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Grid {
    pub(crate) offset: (i32, i32),
    pub(crate) layer: IntRect,
    /// The tiles Chrome cuts a layer into by default.
    pub(crate) tiles: ChromeTiles,
}

impl Grid {
    /// A canvas that is its whole layer.
    pub(crate) fn whole(width: u32, height: u32, tiles: ChromeTiles) -> Self {
        Self {
            offset: (0, 0),
            layer: IntRect::from_size(width, height),
            tiles,
        }
    }
}

const fn moved(rect: IntRect, (dx, dy): (i32, i32)) -> IntRect {
    IntRect::new(
        rect.left + dx,
        rect.top + dy,
        rect.right + dx,
        rect.bottom + dy,
    )
}

/// Draws `shape` in `color` under `matrix` clipped to `clip` and the canvas `extent`, tile by
/// tile when the canvas is part of a page Chrome would tile, into `target`, which holds the
/// canvas pixels `frame`.
pub(crate) fn fill<T: Runs>(
    ((target, frame), extent): ((&mut T, IntRect), IntRect),
    grid: Option<Grid>,
    clip: IntRect,
    bounds: IntRect,
    matrix: SkiaMatrix,
    shape: &Shape<'_>,
    color: Rgba,
) {
    if color.a == 0 {
        return;
    }
    let clip = clip.intersect(extent);
    let bounds = bounds.intersect(clip).intersect(frame);
    if bounds.is_empty() {
        return;
    }
    let held = (-frame.left, -frame.top);
    let Some(Grid {
        offset,
        layer,
        tiles,
    }) = grid
    else {
        let owned = moved(clip.intersect(frame), held);
        target.enter_tile(moved(clip, held), held.1);
        let mut sink = Owned {
            target,
            pixels: owned,
            offset: held,
        };
        shape.draw(matrix, clip, &mut sink);
        return;
    };
    let back = (-offset.0, -offset.1);
    let clip = moved(clip, offset);
    for tile in LayerTiles::of(layer, tiles).covering(moved(bounds, offset)) {
        let (ox, oy) = tile.origin;
        let tile_clip = tile.clip.intersect(moved(clip, (-ox, -oy)));
        if tile_clip.is_empty() {
            continue;
        }
        let shift = (ox - offset.0, oy - offset.1);
        #[allow(
            clippy::cast_precision_loss,
            reason = "tile origins are small integers"
        )]
        let matrix = matrix.then_translate(-shift.0 as f32, -shift.1 as f32);
        let owned = moved(
            moved(tile.owned.intersect(clip), back).intersect(frame),
            held,
        );
        let offset = (shift.0 + held.0, shift.1 + held.1);
        target.enter_tile(moved(tile_clip, offset), offset.1);
        let mut sink = Owned {
            target: &mut *target,
            pixels: owned,
            offset,
        };
        shape.draw(matrix, tile_clip, &mut sink);
    }
}
