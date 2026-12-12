//! Rendering profiles are selected by the commands recorded, never by global state.

#[cfg(feature = "canvas")]
pub use crate::raster as native;
#[cfg(feature = "web-renderer")]
pub mod web;
