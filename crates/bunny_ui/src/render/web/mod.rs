//! CSS geometry and Skia-compatible pixel arithmetic for embedded web content.
//! Native views retain their own corner, shadow and compositing rules.

pub mod backdrop;
mod draw;
pub mod vector;
pub use draw::*;
