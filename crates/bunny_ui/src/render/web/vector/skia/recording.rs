use super::SkiaFigure;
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
    /// Draws Skia makes under `clipRect(rect, doAA = true)`, the rect in device pixels: what
    /// an SVG viewport (a nested `svg`, a `symbol` a `use` shows) holds, cut at its edges.
    Clipped {
        rect: [f32; 4],
        draws: Vec<SkiaRecorded>,
    },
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
