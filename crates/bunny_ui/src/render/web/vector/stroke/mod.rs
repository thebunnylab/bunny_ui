mod collect;
mod dash;
mod outline;

use crate::render::web::vector::flatten;
use crate::render::web::vector::geometry::Point;
use crate::render::web::vector::path::Path;
use crate::render::web::vector::transform::Transform;

pub use dash::{Dash, DashError};

use collect::Collector;
use outline::Outliner;

const FALLBACK_TOLERANCE: f64 = 0.1;

/// A polyline vertex. `arriving` and `leaving` are curve directions that replace the chord
/// directions at caps and corners; `smooth` marks a vertex inside a curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Vertex {
    pub(crate) point: Point,
    pub(crate) smooth: bool,
    pub(crate) arriving: Option<Point>,
    pub(crate) leaving: Option<Point>,
}

impl Vertex {
    pub(crate) const fn corner(point: Point) -> Self {
        Self {
            point,
            smooth: false,
            arriving: None,
            leaving: None,
        }
    }
}

/// Whether two points are one for stroking: closer than the rounding noise of their size.
pub(crate) fn same(a: Point, b: Point) -> bool {
    let scale = a.x.abs().max(a.y.abs()).max(1.0);
    a.distance(b) <= scale * 1e-12
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineJoin {
    #[default]
    Miter,
    Round,
    Bevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineCap {
    #[default]
    Butt,
    Round,
    Square,
}

/// What a subpath without length becomes: Canvas drops it, SVG paints its caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ZeroLength {
    #[default]
    Skip,
    Caps,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stroke {
    pub width: f64,
    pub join: LineJoin,
    pub cap: LineCap,
    pub miter_limit: f64,
    pub dash: Option<Dash>,
    pub zero_length: ZeroLength,
}

impl Default for Stroke {
    fn default() -> Self {
        Self {
            width: 1.0,
            join: LineJoin::Miter,
            cap: LineCap::Butt,
            miter_limit: 10.0,
            dash: None,
            zero_length: ZeroLength::Skip,
        }
    }
}

impl Stroke {
    pub fn new(width: f64) -> Self {
        Self {
            width,
            ..Self::default()
        }
    }

    /// The area `path` covers when stroked in its own space, as a path to fill with the
    /// nonzero rule. Curves, round joins and round caps stay within `tolerance`.
    pub fn outline(&self, path: &Path, tolerance: f64) -> Path {
        let mut out = Path::new();
        if !(self.width > 0.0 && self.width.is_finite()) {
            return out;
        }
        let tolerance = if tolerance > 0.0 {
            tolerance
        } else {
            FALLBACK_TOLERANCE
        };
        let outliner = Outliner {
            out: &mut out,
            half: self.width / 2.0,
            join: self.join,
            cap: self.cap,
            miter_limit: self.miter_limit,
            tolerance,
        };
        let mut collector = Collector::new(outliner, self.dash.as_ref(), self.zero_length);
        flatten::flatten(path, Transform::IDENTITY, tolerance, &mut collector);
        collector.finish(false);
        out
    }
}
