mod edges;
mod sweep;

use crate::render::web::vector::geometry::Bounds;
use crate::render::web::vector::path::Path;
use crate::render::web::vector::size::MAX_SIDE;
use crate::render::web::vector::skia::SkiaBlit;
use crate::render::web::vector::transform::Transform;

use edges::{Edge, EdgeBuilder};
use sweep::Accumulator;

const DEFAULT_TOLERANCE: f64 = 0.025;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

/// A device rectangle of whole pixels, `left..right` by `top..bottom`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct IntRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "sizes are differences of i32 sides, clamped to be non-negative"
)]
impl IntRect {
    pub const EMPTY: Self = Self::new(0, 0, 0, 0);

    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn from_size(width: u32, height: u32) -> Self {
        let side = |length: u32| i32::try_from(length).unwrap_or(i32::MAX);
        Self::new(0, 0, side(width), side(height))
    }

    /// The smallest pixel rectangle holding `bounds`, or `None` when it is not finite.
    pub fn round_out(bounds: Bounds) -> Option<Self> {
        let finite = [bounds.min_x, bounds.min_y, bounds.max_x, bounds.max_y]
            .iter()
            .all(|v| v.is_finite());
        if !finite {
            return None;
        }
        let side = |value: f64| value.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        Some(Self::new(
            side(bounds.min_x.floor()),
            side(bounds.min_y.floor()),
            side(bounds.max_x.ceil()),
            side(bounds.max_y.ceil()),
        ))
    }

    pub const fn is_empty(self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub const fn width(self) -> u32 {
        if self.is_empty() {
            0
        } else {
            (self.right as i64 - self.left as i64) as u32
        }
    }

    pub const fn height(self) -> u32 {
        if self.is_empty() {
            0
        } else {
            (self.bottom as i64 - self.top as i64) as u32
        }
    }

    #[must_use]
    pub fn intersect(self, other: Self) -> Self {
        let rect = Self::new(
            self.left.max(other.left),
            self.top.max(other.top),
            self.right.min(other.right),
            self.bottom.min(other.bottom),
        );
        if rect.is_empty() { Self::EMPTY } else { rect }
    }

    #[must_use]
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self::new(
            self.left.min(other.left),
            self.top.min(other.top),
            self.right.max(other.right),
            self.bottom.max(other.bottom),
        )
    }

    pub const fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub fn to_bounds(self) -> Bounds {
        Bounds::new(
            f64::from(self.left),
            f64::from(self.top),
            f64::from(self.right),
            f64::from(self.bottom),
        )
    }
}

/// `len` pixels of row `y` from `x` on, all covered by `coverage` out of 255.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub x: i32,
    pub y: i32,
    pub len: u32,
    pub coverage: u8,
}

impl Span {
    #[allow(
        clippy::cast_possible_wrap,
        reason = "span lengths fit inside an i32 clip"
    )]
    pub const fn end(self) -> i32 {
        self.x + self.len as i32
    }
}

/// Receives spans row by row from the top, left to right inside each row.
pub trait SpanSink {
    /// Whether the sink blends a color the way Skia's blitters do, and wants [`Self::blit`]
    /// with every write in order instead of one merged coverage per pixel.
    const BLENDS: bool = false;

    /// Whether the sink sits behind `SkAAClipBlitter`, for which Skia fills every path with its
    /// coverage in runs (`forceRLE`), never in the small mask a fill alone may take.
    fn force_rle(&self) -> bool {
        false
    }

    fn span(&mut self, span: Span);

    fn blit(&mut self, span: Span, blit: SkiaBlit) {
        let _ = blit;
        self.span(span);
    }
}

impl<F: FnMut(Span)> SpanSink for F {
    fn span(&mut self, span: Span) {
        self(span);
    }
}

/// An anti-aliasing scan converter that keeps its buffers between fills.
#[derive(Debug)]
pub struct Rasterizer {
    edges: Vec<Edge>,
    sorted: Vec<Edge>,
    counts: Vec<usize>,
    accumulator: Accumulator,
    tolerance: f64,
}

impl Default for Rasterizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Rasterizer {
    pub fn new() -> Self {
        Self::with_tolerance(DEFAULT_TOLERANCE)
    }

    /// `tolerance` is how far, in device pixels, flattened curves may stray.
    pub fn with_tolerance(tolerance: f64) -> Self {
        let tolerance = if tolerance > 0.0 && tolerance.is_finite() {
            tolerance
        } else {
            DEFAULT_TOLERANCE
        };
        Self {
            edges: Vec::new(),
            sorted: Vec::new(),
            counts: Vec::new(),
            accumulator: Accumulator::default(),
            tolerance,
        }
    }

    pub const fn tolerance(&self) -> f64 {
        self.tolerance
    }

    /// Covers `path`, mapped by `transform`, with exact area coverage inside `clip`. Only the
    /// part of the clip under the path's bounds is swept, at most `MAX_SIDE` pixels a side.
    pub fn fill<S: SpanSink>(
        &mut self,
        path: &Path,
        rule: FillRule,
        transform: Transform,
        clip: IntRect,
        sink: &mut S,
    ) {
        let shape = path
            .control_bounds()
            .and_then(|bounds| IntRect::round_out(transform.map_bounds(bounds)));
        let clip = shape.map_or(clip, |shape| clip.intersect(shape));
        if clip.is_empty() {
            return;
        }
        let limit = i32::try_from(MAX_SIDE).unwrap_or(i32::MAX);
        let clip = IntRect::new(
            clip.left,
            clip.top,
            clip.right.min(clip.left.saturating_add(limit)),
            clip.bottom.min(clip.top.saturating_add(limit)),
        );
        self.edges.clear();
        EdgeBuilder {
            edges: &mut self.edges,
            clip: clip.to_bounds(),
            tolerance: self.tolerance,
        }
        .path(path, transform);
        self.order_by_band();
        let extent = (clip.width() as usize, clip.height() as usize);
        self.accumulator
            .sweep(&self.edges, extent, (clip.left, clip.top), rule, sink);
    }
}

impl Rasterizer {
    /// Orders the edges by the band of rows their tops fall in, counting from the highest top,
    /// which comes first: all the sweep needs to start them band by band.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "tops are clipped to the grid, far below usize range"
    )]
    fn order_by_band(&mut self) {
        let Some(highest) =
            (0..self.edges.len()).min_by(|&a, &b| self.edges[a].top.total_cmp(&self.edges[b].top))
        else {
            return;
        };
        self.edges.swap(0, highest);
        let origin = self.edges[0].top.floor().max(0.0);
        let band = |edge: &Edge| (edge.top.floor().max(0.0) - origin) as usize / sweep::BAND;
        let bands = self.edges.iter().map(band).max().unwrap_or(0) + 1;
        if bands == 1 {
            return;
        }
        self.counts.clear();
        self.counts.resize(bands + 1, 0);
        for edge in &self.edges {
            self.counts[band(edge) + 1] += 1;
        }
        for index in 1..self.counts.len() {
            self.counts[index] += self.counts[index - 1];
        }
        self.sorted.clear();
        self.sorted.resize(self.edges.len(), self.edges[0]);
        for edge in &self.edges {
            let slot = &mut self.counts[band(edge)];
            self.sorted[*slot] = *edge;
            *slot += 1;
        }
        std::mem::swap(&mut self.edges, &mut self.sorted);
    }
}

/// Wraps a sink so that every pixel of `region` the shape leaves out still arrives, as spans of
/// zero coverage. Operators that clear what lies outside the shape need those pixels.
pub(crate) struct Gaps<'a, S> {
    inner: &'a mut S,
    region: IntRect,
    x: i32,
    y: i32,
}

impl<'a, S: SpanSink> Gaps<'a, S> {
    pub(crate) const fn new(inner: &'a mut S, region: IntRect) -> Self {
        Self {
            inner,
            region,
            x: region.left,
            y: region.top,
        }
    }

    #[allow(
        clippy::cast_sign_loss,
        reason = "gap lengths are positive differences"
    )]
    fn fill_to(&mut self, y: i32, x: i32) {
        while self.y < y.min(self.region.bottom) {
            if self.x < self.region.right {
                let len = (self.region.right - self.x) as u32;
                self.inner.span(Span {
                    x: self.x,
                    y: self.y,
                    len,
                    coverage: 0,
                });
            }
            self.y += 1;
            self.x = self.region.left;
        }
        if self.y == y && self.x < x {
            self.inner.span(Span {
                x: self.x,
                y,
                len: (x - self.x) as u32,
                coverage: 0,
            });
            self.x = x;
        }
    }

    pub(crate) fn finish(mut self) {
        self.fill_to(self.region.bottom, self.region.left);
    }
}

impl<S: SpanSink> SpanSink for Gaps<'_, S> {
    fn span(&mut self, span: Span) {
        self.fill_to(span.y, span.x);
        self.inner.span(span);
        self.x = span.end();
    }
}
