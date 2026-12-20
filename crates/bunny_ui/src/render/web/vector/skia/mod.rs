//! Coverage that matches Skia's CPU rasterizer byte for byte: analytic anti-aliasing
//! (`SkScan_AAAPath`) over Skia's fixed-point edges, and its rect fast path
//! (`SkScan::AntiFillRect`). Ported from Skia (BSD-3-Clause, Copyright Google LLC).

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::float_cmp,
    clippy::imprecise_flops,
    clippy::manual_midpoint,
    clippy::while_float,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::unreadable_literal,
    reason = "a line-by-line port of Skia's float and fixed-point arithmetic, which must round and \
              wrap exactly where Skia does"
)]

mod aliased;
mod blit;
mod clip;
mod color;
mod convexity;
mod curve;
mod dash;
mod edge;
mod figure;
mod fixed;
mod frame;
mod geometry;
mod hair;
mod path;
mod recording;
mod shape;
mod stroke;
mod tiles;
mod walk;

use blit::{Blitter, Canvas};
use clip::{ClipRect, Clipped};
use edge::{Edge, Kind};
use fixed::int_to_fixed;
use path::rect_contour;
use walk::{HEAD, TAIL};

use crate::render::web::vector::raster::{FillRule, IntRect, SpanSink};
use crate::render::web::vector::stroke::{LineCap, LineJoin};

pub use color::{SkiaBlit, SkiaColor};
pub use dash::SkiaDash;
pub use figure::SkiaFigure;
pub use geometry::SkiaPoint;
pub use path::{SkiaMatrix, SkiaPath, SkiaRRect, SkiaRadii, SkiaVerb};
pub use recording::{SkiaClip, SkiaRecorded, SkiaRecording};
pub use shape::SkiaShape;
pub use stroke::SkiaStroke;
pub use tiles::{ChromeTile, ChromeTiles, LayerTiles};

const CONIC_TOLERANCE: f32 = 0.25;
const MASK_MAX_WIDTH: i32 = 32;
const MASK_MAX_STORAGE: i64 = 1024;

/// What a Skia-compatible fill did besides its coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SkiaReport {
    /// Pixels Skia would blend twice; their coverage is an estimate of the two blends.
    pub rewrites: usize,
}

/// Scan converts like Skia's CPU backend, so that edges come out as Chrome draws them.
#[derive(Debug, Clone, Copy, Default)]
pub struct SkiaRasterizer;

#[allow(
    clippy::cast_possible_truncation,
    reason = "Skia rounds float bounds to ints"
)]
fn round_out(bounds: [f32; 4]) -> IntRect {
    let side = |v: f32| v as i32;
    IntRect::new(
        side(bounds[0].floor()),
        side(bounds[1].floor()),
        side(bounds[2].ceil()),
        side(bounds[3].ceil()),
    )
}

const fn contains(outer: IntRect, inner: IntRect) -> bool {
    outer.left <= inner.left
        && outer.top <= inner.top
        && outer.right >= inner.right
        && outer.bottom >= inner.bottom
}

fn can_use_mask(bounds: IntRect) -> bool {
    let width = bounds.right - bounds.left;
    if width > MASK_MAX_WIDTH {
        return false;
    }
    let row_bytes = (i64::from(width) + 3) & !3;
    row_bytes * i64::from(bounds.bottom - bounds.top) <= MASK_MAX_STORAGE
}

impl SkiaRasterizer {
    /// `SkScan::AntiFillPath` inside `clip`, which must be the whole device clip: Skia only
    /// treats a path as unclipped when the clip holds all of it.
    pub fn fill_path<S: SpanSink>(path: &SkiaPath, clip: IntRect, sink: &mut S) -> SkiaReport {
        Self::anti_fill(path, clip, sink, false)
    }

    /// `SkScan::FillPath` without anti-aliasing of the closed polygon `points` inside `clip`,
    /// as `SkRegion::setPath` lays a clip path: its pixel runs `(y, left, right)`.
    pub fn aliased_polygon(points: &[SkiaPoint], clip: IntRect) -> Vec<(i32, i32, i32)> {
        aliased::aliased_runs(points, clip)
    }

    /// `SkAAClip::setPath`: [`SkiaRasterizer::fill_path`] with `forceRLE`, so the coverage
    /// always gathers in runs, never in the small mask a fill of the same path may take.
    pub fn clip_path<S: SpanSink>(path: &SkiaPath, clip: IntRect, sink: &mut S) -> SkiaReport {
        Self::anti_fill(path, clip, sink, true)
    }

    fn anti_fill<S: SpanSink>(
        path: &SkiaPath,
        clip: IntRect,
        sink: &mut S,
        force_rle: bool,
    ) -> SkiaReport {
        let Some(bounds) = path.bounds() else {
            return SkiaReport::default();
        };
        let ir = round_out(bounds);
        if ir.is_empty() || clip.intersect(ir).is_empty() {
            return SkiaReport::default();
        }
        let area = IntRect::new(ir.left - 1, ir.top - 1, ir.right + 1, ir.bottom + 1);
        let contained = contains(clip, ir);
        let canvas = Canvas::new(area, clip).clipped(clip.left > ir.left || clip.right < ir.right);
        let rle = force_rle || sink.force_rle();
        let canvas = if can_use_mask(ir) && !rle {
            let rect = path
                .rect
                .or_else(|| rect_contour(&path.verbs).map(|contour| contour.rect));
            match rect.map(|rect| fat_rect(rect, clip)) {
                Some(FatRect::Empty) => canvas,
                Some(FatRect::Fat(rect, bounds)) => {
                    let mut canvas = canvas;
                    canvas.blit_fat_anti_rect(rect, bounds);
                    canvas
                }
                Some(FatRect::Thin) | None => {
                    let mut blitter = Blitter::mask(canvas, ir);
                    fill(path, bounds, clip, &mut blitter, ir, (contained, rle));
                    blitter.finish()
                }
            }
        } else {
            let mut blitter = Blitter::rows(canvas, ir, !path.convex);
            fill(path, bounds, clip, &mut blitter, ir, (contained, rle));
            blitter.finish()
        };
        canvas.emit(sink);
        SkiaReport {
            rewrites: canvas.rewrites(),
        }
    }

    /// `SkCanvas::drawRect` with an anti-aliased fill under `matrix`.
    pub fn draw_rect<S: SpanSink>(
        rect: [f32; 4],
        matrix: SkiaMatrix,
        clip: IntRect,
        sink: &mut S,
    ) -> SkiaReport {
        if let Some(device) = matrix.map_rect(rect) {
            return Self::fill_rect(device, clip, sink);
        }
        let [left, top, right, bottom] = rect;
        let path = SkiaPath::rect(left, top, right, bottom, 0).transformed(matrix);
        Self::fill_path(&path, clip, sink)
    }

    /// `SkCanvas::drawOval`.
    pub fn draw_oval<S: SpanSink>(
        rect: [f32; 4],
        matrix: SkiaMatrix,
        clip: IntRect,
        sink: &mut S,
    ) -> SkiaReport {
        let [left, top, right, bottom] = rect;
        let path = SkiaPath::oval(left, top, right, bottom, 1).transformed(matrix);
        Self::fill_path(&path, clip, sink)
    }

    /// `SkCanvas::drawRRect`, which hands rects and ovals to `drawRect` and `drawOval`.
    pub fn draw_rrect<S: SpanSink>(
        rrect: &SkiaRRect,
        matrix: SkiaMatrix,
        clip: IntRect,
        sink: &mut S,
    ) -> SkiaReport {
        if rrect.is_rect() {
            Self::draw_rect(rrect.rect(), matrix, clip, sink)
        } else if rrect.is_oval() {
            Self::draw_oval(rrect.rect(), matrix, clip, sink)
        } else {
            Self::fill_path(&rrect.to_path().transformed(matrix), clip, sink)
        }
    }

    /// `SkCanvas::drawDRRect`: both rounded rects in one even-odd path.
    pub fn draw_drrect<S: SpanSink>(
        outer: &SkiaRRect,
        inner: &SkiaRRect,
        matrix: SkiaMatrix,
        clip: IntRect,
        sink: &mut S,
    ) -> SkiaReport {
        let mut path = outer.to_path().with_rule(FillRule::EvenOdd);
        path.append(&inner.to_path());
        Self::fill_path(&path.transformed(matrix), clip, sink)
    }

    /// `SkCanvas::drawRect` of a rect stroked `width` wide with miter joins, under a matrix
    /// that keeps rects as rects: Skia's frame fast path, `SkScan::AntiFrameRect`. `None` when
    /// Skia would stroke the rect as a path instead.
    pub fn stroke_rect<S: SpanSink>(
        rect: [f32; 4],
        width: f32,
        matrix: SkiaMatrix,
        clip: IntRect,
        sink: &mut S,
    ) -> Option<SkiaReport> {
        let empty = !(rect[0] < rect[2] && rect[1] < rect[3]);
        if width <= 0.0 || empty {
            return None;
        }
        let device = matrix.map_rect(rect)?;
        let size = SkiaPoint::new((width * matrix.sx).abs(), (width * matrix.sy).abs());
        let rx = size.x / 2.0;
        let ry = size.y / 2.0;
        let area = round_out([
            device[0] - rx,
            device[1] - ry,
            device[2] + rx,
            device[3] + ry,
        ]);
        let mut canvas = Canvas::new(area, clip);
        frame::anti_frame_rect(&mut canvas, device, size);
        canvas.emit(sink);
        Some(SkiaReport {
            rewrites: canvas.rewrites(),
        })
    }

    /// `SkScan::AntiHairPath`: a device path stroked one pixel wide with butt caps, as Skia
    /// draws strokes no wider than a device pixel (see [`Self::hairline_coverage`]).
    pub fn hair_path<S: SpanSink>(path: &SkiaPath, clip: IntRect, sink: &mut S) -> SkiaReport {
        Self::capped_hair_path(path, LineCap::Butt, clip, sink)
    }

    /// [`Self::hair_path`] with `cap` at the open ends: `AntiHairSquarePath` and
    /// `AntiHairRoundPath` push them out by half a pixel and by pi/8.
    pub fn capped_hair_path<S: SpanSink>(
        path: &SkiaPath,
        cap: LineCap,
        clip: IntRect,
        sink: &mut S,
    ) -> SkiaReport {
        let Some(bounds) = path.bounds() else {
            return SkiaReport::default();
        };
        let ir = round_out(bounds);
        let area = IntRect::new(ir.left - 2, ir.top - 2, ir.right + 2, ir.bottom + 2);
        if clip.intersect(area).is_empty() {
            return SkiaReport::default();
        }
        let mut canvas = Canvas::new(area, clip);
        hair::anti_hair_path(path, cap, clip, &mut canvas);
        canvas.emit(sink);
        SkiaReport {
            rewrites: canvas.rewrites(),
        }
    }

    /// `SkCanvas::drawRRect` stroked `width` wide with a paint's default miter joins and butt
    /// caps: rects as frames, ovals along `SkPath::Oval` and the rest along `SkPath::RRect`, as a
    /// hairline (whose alpha the caller scales by [`Self::hairline_coverage`]) or stroked by
    /// `SkStroke` into the path it fills. `None` for an oval wider than a hairline: Skia strokes
    /// it too, but its coverage shifts with the raster tile's origin, and the tiles of the
    /// composited layers radio buttons and avatars sit in are not known here yet.
    pub fn stroke_rrect<S: SpanSink>(
        rrect: &SkiaRRect,
        width: f32,
        matrix: SkiaMatrix,
        clip: IntRect,
        sink: &mut S,
    ) -> Option<SkiaReport> {
        if rrect.is_rect() {
            return Self::stroke_rect(rrect.rect(), width, matrix, clip, sink);
        }
        let [left, top, right, bottom] = rrect.rect();
        let path = if rrect.is_oval() {
            SkiaPath::oval(left, top, right, bottom, 1)
        } else {
            rrect.to_path()
        };
        if Self::hairline_coverage(width, matrix).is_none() {
            if rrect.is_oval() {
                return None;
            }
            let pen = SkiaStroke {
                width,
                miter_limit: 4.0,
                cap: LineCap::Butt,
                join: LineJoin::Miter,
            };
            return Some(Self::fill_path(&pen.outline(&path, matrix), clip, sink));
        }
        Some(Self::hair_path(&path.transformed(matrix), clip, sink))
    }

    /// `DrawTreatAAStrokeAsHairline`: when an anti-aliased stroke `width` wide under `matrix`
    /// is no wider than a pixel, Skia draws a hairline with its alpha scaled by this coverage.
    #[must_use]
    pub fn hairline_coverage(width: f32, matrix: SkiaMatrix) -> Option<f32> {
        if width <= 0.0 {
            return Some(1.0);
        }
        let fast_len = |x: f32, y: f32| {
            let (x, y) = (x.abs(), y.abs());
            let (x, y) = if x < y { (y, x) } else { (x, y) };
            x + y / 2.0
        };
        let len0 = fast_len(width * matrix.sx, width * matrix.ky);
        let len1 = fast_len(width * matrix.kx, width * matrix.sy);
        (len0 <= 1.0 && len1 <= 1.0).then(|| (0.5 * (f64::from(len0) + f64::from(len1))) as f32)
    }

    /// `SkScan::AntiFillRect` on a device rect: what `drawRect` does for an anti-aliased fill.
    pub fn fill_rect<S: SpanSink>(rect: [f32; 4], clip: IntRect, sink: &mut S) -> SkiaReport {
        let [left, top, right, bottom] = rect;
        let left = left.max(clip.left as f32);
        let top = top.max(clip.top as f32);
        let right = right.min(clip.right as f32);
        let bottom = bottom.min(clip.bottom as f32);
        if !(left < right && top < bottom) {
            return SkiaReport::default();
        }
        let area = round_out([left, top, right, bottom]);
        let mut canvas = Canvas::new(area, clip);
        let fdot8 = |v: f32| (fixed::trunc(v * 65536.0) + 0x80) >> 8;
        frame::anti_fill_dot8(
            &mut canvas,
            fdot8(left),
            fdot8(top),
            fdot8(right),
            fdot8(bottom),
            true,
        );
        canvas.emit(sink);
        SkiaReport {
            rewrites: canvas.rewrites(),
        }
    }
}

enum FatRect {
    Empty,
    Thin,
    Fat([f32; 4], IntRect),
}

/// `try_blit_fat_anti_rect`: a rect path at least three pixels wide skips the scan converter.
fn fat_rect(rect: [f32; 4], clip: IntRect) -> FatRect {
    let clipped = [
        rect[0].max(clip.left as f32),
        rect[1].max(clip.top as f32),
        rect[2].min(clip.right as f32),
        rect[3].min(clip.bottom as f32),
    ];
    if !(clipped[0] < clipped[2] && clipped[1] < clipped[3]) {
        return FatRect::Empty;
    }
    let bounds = round_out(clipped);
    if bounds.width() < 3 {
        FatRect::Thin
    } else {
        FatRect::Fat(clipped, bounds)
    }
}

fn fill(
    path: &SkiaPath,
    bounds: [f32; 4],
    clip: IntRect,
    blitter: &mut Blitter,
    ir: IntRect,
    (contained, force_rle): (bool, bool),
) {
    let clip_rect = (!contained).then_some(ClipRect {
        left: clip.left as f32,
        top: clip.top as f32,
        right: clip.right as f32,
        bottom: clip.bottom as f32,
    });
    let mut edges = build_edges(path, clip_rect);
    let count = edges.len() - 2;
    if count == 0 {
        return;
    }
    let mut start_y = ir.top;
    let mut stop_y = ir.bottom;
    if !contained {
        start_y = start_y.max(clip.top);
        stop_y = stop_y.min(clip.bottom);
    }
    let mut left_bound = int_to_fixed(clip.left);
    let mut right_bound = int_to_fixed(clip.right);
    if blitter.is_mask() {
        let rounded = round_out(bounds);
        left_bound = left_bound.max(int_to_fixed(rounded.left));
        right_bound = right_bound.min(int_to_fixed(rounded.right));
    }
    if path.convex && count >= 2 {
        walk::walk_convex(&mut edges, blitter, stop_y, left_bound, right_bound);
    } else {
        let points = path.points().count();
        let skip_intersect =
            i64::try_from(points).unwrap_or(i64::MAX) > i64::from(stop_y - start_y) * 2;
        walk::walk_edges(
            &mut edges,
            path.rule,
            blitter,
            start_y,
            stop_y,
            left_bound,
            right_bound,
            (skip_intersect, force_rle),
        );
    }
    blitter.flush();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Combine {
    No,
    Partial,
    Total,
}

fn combine_vertical(edge: &Edge, last: &mut Edge) -> Combine {
    let close = |a: i32, b: i32| a.wrapping_sub(b).wrapping_abs() < 0x100;
    if last.kind != Kind::Line || last.dx != 0 || edge.x != last.x {
        return Combine::No;
    }
    if edge.winding == last.winding {
        if edge.lower_y == last.upper_y {
            last.upper_y = edge.upper_y;
            last.y = last.upper_y;
            return Combine::Partial;
        }
        if close(edge.upper_y, last.lower_y) {
            last.lower_y = edge.lower_y;
            return Combine::Partial;
        }
        return Combine::No;
    }
    if close(edge.upper_y, last.upper_y) {
        if close(edge.lower_y, last.lower_y) {
            return Combine::Total;
        }
        if edge.lower_y < last.lower_y {
            last.upper_y = edge.lower_y;
            last.y = last.upper_y;
            return Combine::Partial;
        }
        last.upper_y = last.lower_y;
        last.y = last.upper_y;
        last.lower_y = edge.lower_y;
        last.winding = edge.winding;
        return Combine::Partial;
    }
    if close(edge.lower_y, last.lower_y) {
        if edge.upper_y > last.upper_y {
            last.lower_y = edge.upper_y;
            return Combine::Partial;
        }
        last.lower_y = last.upper_y;
        last.upper_y = edge.upper_y;
        last.y = last.upper_y;
        last.winding = edge.winding;
        return Combine::Partial;
    }
    Combine::No
}

struct EdgeList {
    edges: Vec<Edge>,
}

impl EdgeList {
    fn line(&mut self, p0: SkiaPoint, p1: SkiaPoint) {
        let Some(edge) = Edge::line(p0, p1) else {
            return;
        };
        let combine = if edge.dx == 0 && self.edges.len() > 2 {
            let last = self.edges.len() - 1;
            combine_vertical(&edge, &mut self.edges[last])
        } else {
            Combine::No
        };
        match combine {
            Combine::Total => {
                self.edges.pop();
            }
            Combine::Partial => {}
            Combine::No => self.edges.push(edge),
        }
    }

    fn push(&mut self, edge: Option<Edge>) {
        self.edges.extend(edge);
    }

    fn quad(&mut self, points: [SkiaPoint; 3]) {
        for quad in geometry::chop_quad_at_y_extrema(points) {
            if let Some(edge) = Edge::quadratic(quad) {
                self.edges.push(edge);
            }
        }
    }

    fn cubic(&mut self, points: [SkiaPoint; 4]) {
        for cubic in geometry::chop_cubic_at_y_extrema(points) {
            if let Some(edge) = Edge::cubic(cubic) {
                self.edges.push(edge);
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum PathEdge {
    Line(SkiaPoint, SkiaPoint),
    Quad([SkiaPoint; 3]),
    Conic([SkiaPoint; 3], f32),
    Cubic([SkiaPoint; 4]),
}

/// `SkPathEdgeIter`: every segment, with each open contour closed by a line.
fn path_edges(path: &SkiaPath) -> Vec<PathEdge> {
    let mut out = Vec::new();
    let mut start = SkiaPoint::default();
    let mut last = SkiaPoint::default();
    let mut open = false;
    for verb in &path.verbs {
        match *verb {
            SkiaVerb::Move(p) => {
                if open {
                    out.push(PathEdge::Line(last, start));
                }
                open = false;
                start = p;
                last = p;
            }
            SkiaVerb::Line(p) => {
                out.push(PathEdge::Line(last, p));
                last = p;
                open = true;
            }
            SkiaVerb::Quad(c, p) => {
                out.push(PathEdge::Quad([last, c, p]));
                last = p;
                open = true;
            }
            SkiaVerb::Conic(c, p, w) => {
                out.push(PathEdge::Conic([last, c, p], w));
                last = p;
                open = true;
            }
            SkiaVerb::Cubic(c1, c2, p) => {
                out.push(PathEdge::Cubic([last, c1, c2, p]));
                last = p;
                open = true;
            }
            SkiaVerb::Close => {
                if open {
                    out.push(PathEdge::Line(last, start));
                }
                open = false;
                last = start;
            }
        }
    }
    if open {
        out.push(PathEdge::Line(last, start));
    }
    out
}

fn conic_quads(points: [SkiaPoint; 3], weight: f32) -> impl Iterator<Item = [SkiaPoint; 3]> {
    let points = geometry::conic_to_quads(points, weight, CONIC_TOLERANCE);
    (0..points.len() / 2).map(move |i| [points[i * 2], points[i * 2 + 1], points[i * 2 + 2]])
}

fn build_edges(path: &SkiaPath, clip: Option<ClipRect>) -> Vec<Edge> {
    let mut list = EdgeList {
        edges: vec![
            Edge::sentinel(fixed::MIN_S32, fixed::MIN_S32),
            Edge::sentinel(fixed::MAX_S32, fixed::MAX_S32),
        ],
    };
    let edges = path_edges(path);
    if let Some(clip) = clip {
        let cull_right = !path.convex;
        let mut pieces = Vec::new();
        for edge in edges {
            pieces.clear();
            match edge {
                PathEdge::Line(a, b) => clip::clip_line([a, b], clip, cull_right, &mut pieces),
                PathEdge::Quad(q) => clip::clip_quad(q, clip, cull_right, &mut pieces),
                PathEdge::Conic(c, w) => {
                    for q in conic_quads(c, w) {
                        clip::clip_quad(q, clip, cull_right, &mut pieces);
                    }
                }
                PathEdge::Cubic(c) => clip::clip_cubic(c, clip, cull_right, &mut pieces),
            }
            for piece in &pieces {
                match *piece {
                    Clipped::Line(a, b) => list.line(a, b),
                    Clipped::Quad(q) => list.push(Edge::quadratic(q)),
                    Clipped::Cubic(c) => list.push(Edge::cubic(c)),
                }
            }
        }
    } else {
        for edge in edges {
            match edge {
                PathEdge::Line(a, b) => list.line(a, b),
                PathEdge::Quad(q) => list.quad(q),
                PathEdge::Conic(c, w) => {
                    for q in conic_quads(c, w) {
                        list.quad(q);
                    }
                }
                PathEdge::Cubic(c) => list.cubic(c),
            }
        }
    }
    let mut edges = list.edges;
    edges[2..].sort_by(|a, b| {
        a.upper_y
            .cmp(&b.upper_y)
            .then(a.x.cmp(&b.x))
            .then(a.dx.cmp(&b.dx))
    });
    let count = edges.len();
    let mut previous = HEAD;
    for index in 2..count {
        edges[previous].next = index;
        edges[index].prev = previous;
        previous = index;
    }
    edges[previous].next = TAIL;
    edges[TAIL].prev = previous;
    edges
}
