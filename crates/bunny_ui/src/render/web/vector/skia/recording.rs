use super::{SkiaFigure, SkiaPath, SkiaPoint};
use crate::render::web::vector::pixmap::Pixmap;

/// One recorded draw, in the device pixels of the picture it was recorded over.
#[derive(Debug, Clone, PartialEq)]
pub enum SkiaRecorded {
    /// A Skia draw call in a solid color, straight RGBA as `SkColor` holds it.
    Fill { figure: SkiaFigure, color: [u8; 4] },
    /// Premultiplied pixels laid at `opacity` from `left`, `top`, as a layer holding them is:
    /// a group drawn apart (opacity, clip, mask, filter).
    Lay {
        left: i32,
        top: i32,
        pixels: Pixmap,
        opacity: u8,
    },
    /// Draws Skia makes under an anti-aliased clip, in device pixels: what an SVG viewport (a
    /// nested `svg`, a `symbol` a `use` shows, a `marker`) holds, cut at its edges, or what a
    /// `clipPath` of one shape cuts.
    Clipped {
        clip: SkiaClip,
        draws: Vec<SkiaRecorded>,
    },
}

/// An anti-aliased clip as Skia's raster clip takes it, in device pixels.
#[derive(Debug, Clone, PartialEq)]
pub enum SkiaClip {
    /// `clipRect` under a matrix of scale and translation: left, top, right, bottom.
    Rect([f32; 4]),
    /// `clipPath`, and `clipRect` or `clipRRect` under any other matrix: the path mapped to
    /// device space, filled by its own rule.
    Path(SkiaPath),
    /// `clipRect` without anti-aliasing under a matrix that turns rects: the rect's corners
    /// in device space, whose pixels `SkRegion::setPath` keeps whole or drops.
    Aliased(Vec<SkiaPoint>),
}

/// What a drawing (an inline SVG) draws, in order, over a picture `width` by `height`: what
/// a page draws where the picture stands, as Blink paints an SVG into the page's display list.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SkiaRecording {
    width: u32,
    height: u32,
    draws: Vec<SkiaRecorded>,
}

impl SkiaRecording {
    pub const fn new(width: u32, height: u32, draws: Vec<SkiaRecorded>) -> Self {
        Self {
            width,
            height,
            draws,
        }
    }

    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn draws(&self) -> &[SkiaRecorded] {
        &self.draws
    }
}
