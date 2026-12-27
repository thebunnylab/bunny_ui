//! Byte-exact drawing as Chrome's Skia CPU raster draws: a stream of primitives in device
//! pixels (what to draw), and backends that execute it (how), the CPU executor first.

mod area;
mod backend;
mod blurs;
mod canvas;
mod check;
mod color;
mod command;
mod coverage;
mod filters;
mod gauss;
mod gradient;
mod lowered;
mod miter;
mod part;
mod pixmap;
mod place;
mod plane;
mod planes;
mod program;
mod resample;
mod shade;
mod shadow;
mod shapes;
mod skia;
mod warp;

pub use crate::render::web::vector::{Dither, IntRect, Spread};
pub use area::Area;
pub use backend::{Backend, Cpu, Lowering, Mismatch, compare};
pub use check::{Executor, Tally, route_below};
pub use color::{Rgba, composite};
pub use command::{
    Command, GradientTile, Masks, Project, Recorder, Sampling, Stream, Surface, Warp,
};
pub use coverage::Coverage;
pub use filters::{Chain, Filter, filter};
pub use gauss::Kernel;
pub use gradient::{Ramp, Shading};
pub use lowered::{CpuOnly, Lowered, Op, lower};
pub use part::Part;
pub use pixmap::Pixmap;
pub use planes::{Gamut, Planes};
pub use program::{PICTURE_WORDS, Program};
pub use resample::{Sampled, Tiling, mipmap, mipmap_level};
pub use shade::{BoxShadow, Cast};
pub use shapes::{Polygon, Rounded};
pub use skia::Run;
pub use warp::{Homography, Matrix, Offscreen, offscreen};
