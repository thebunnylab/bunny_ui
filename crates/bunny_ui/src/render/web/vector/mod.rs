#![allow(
    clippy::suboptimal_flops,
    reason = "mul_add turns into a library call on targets without fused multiply-add"
)]

mod alpha;
mod arc;
mod blur;
mod color;
mod composite;
mod compositor;
mod curve;
mod dither;
mod flatten;
mod geometry;
mod mask;
mod paint;
mod painter;
mod path;
mod pixmap;
mod raster;
mod shadow;
mod size;
mod skia;
pub mod smoothing;
mod stroke;
mod transform;

pub use alpha::AlphaMap;
pub use color::{Color, Premultiplied};
pub use composite::Composite;
pub use dither::Dither;
pub use geometry::{Bounds, Point, Rect};
pub use mask::Mask;
pub use paint::{
    Filter, Gradient, GradientError, GradientKind, Paint, Pattern, Repeat, Spread, Stop,
};
pub use painter::{Draw, Painter};
pub use path::{CornerRadius, Path, PathError, Segment, Segments};
pub use pixmap::{Pixmap, PixmapError};
pub use raster::{FillRule, IntRect, Rasterizer, Span, SpanSink};
pub use shadow::Shadow;
pub use size::{MAX_PIXELS, MAX_SIDE, SizeError};
pub use skia::{
    ChromeTile, ChromeTiles, LayerTiles, SkiaBlit, SkiaClip, SkiaColor, SkiaDash, SkiaFigure,
    SkiaInk, SkiaMatrix, SkiaPath, SkiaPoint, SkiaRRect, SkiaRadii, SkiaRasterizer, SkiaRecorded,
    SkiaRecording, SkiaReport, SkiaShape, SkiaStroke, SkiaVerb,
};
pub use stroke::{Dash, DashError, LineCap, LineJoin, Stroke, ZeroLength};
pub use transform::Transform;
