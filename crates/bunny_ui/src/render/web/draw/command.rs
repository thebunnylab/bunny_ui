//! What to draw: a stream of Skia-level primitives in device pixels, recorded against the clip
//! geometry a canvas would hold, and sealed once every clip and layer it opens is closed.

use std::sync::Arc;

use crate::render::web::vector::{
    ChromeTiles, Dither, IntRect, SkiaFigure, SkiaMatrix, SkiaPath, SkiaPoint,
};

use crate::render::web::draw::area::Area;
use crate::render::web::draw::color::Rgba;
use crate::render::web::draw::coverage::Coverage;
use crate::render::web::draw::filters::Chain;
use crate::render::web::draw::gradient::Ramp;
use crate::render::web::draw::pixmap::Pixmap;
use crate::render::web::draw::part::Part;
use crate::render::web::draw::planes::Planes;
use crate::render::web::draw::resample::Tiling;
use crate::render::web::draw::shade::BoxShadow;
use crate::render::web::draw::shapes::{Polygon, Rounded};
use crate::render::web::draw::skia::{Grid, path_area, points_area};
use crate::render::web::draw::warp::{Homography, Matrix};

/// How an image's texels reach device pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sampling {
    /// A decoded picture, as Chrome draws it: the mipmap level it picks, then bilinear taps
    /// in sixteenths of a texel stepped in 32.32 fixed point, on whole pixels, each raster
    /// tile stepping from where it starts.
    Mipmap(Tiling),
    /// A decoded picture sampled as [`Sampling::Mipmap`] samples one, over an area already
    /// placed: snapped to whole pixels where it was laid out, then moved a fraction of a pixel
    /// by a translation, so that its edges cover pixels in part.
    Placed(Tiling),
    /// A decoded picture sampled as [`Sampling::Mipmap`] samples one, from the source rect
    /// `[left, top, right, bottom]` of its texels onto an area on whole pixels, as Chrome draws
    /// a picture its box cuts: Skia reads the whole texels holding the rect, clamped to them.
    Cut(Tiling, [f32; 4]),
    /// Pixels standing for vectors: exact bilinear weights, halved first when shown small.
    Smooth,
}

/// One primitive of a stream.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    PushClip(Area),
    PushRoundedClip(Rounded),
    PushPolygonClip(Polygon),
    /// A rect clip as Skia's `clipRect(rect, doAA = true)` holds it: whole pixels when every
    /// side lies within an eighth of a pixel of one, the rect's coverage otherwise.
    PushAntialiasedClip(Area),
    /// A device path clip as Skia's raster clip holds an anti-aliased `clipPath`: the coverage
    /// `SkAAClip` gives the path inside the clip so far.
    PushPathClip(Arc<SkiaPath>),
    /// A device polygon clip as Skia's raster clip holds a `clipPath` that is not anti-aliased:
    /// the pixels `SkRegion::setPath` keeps, whole.
    PushAliasedClip(Arc<[SkiaPoint]>),
    PopClip,
    PushLayer,
    /// Starts a layer that nothing draws in past the canvas pixels `IntRect`.
    PushBoundedLayer(IntRect),
    /// Draws what follows in the raster tiles of a composited layer whose pixels are the
    /// canvas pixels `IntRect`, as `cc` tiles such a layer, until [`Command::LeaveTiles`].
    EnterTiles(IntRect),
    /// Draws again in the tiles of what holds the layer [`Command::EnterTiles`] entered.
    LeaveTiles,
    /// Ends a layer, laid on what is under it at this opacity.
    PopLayer(f64),
    /// Ends a layer, kept only as far as the masks cover.
    PopMasked(Arc<Masks>),
    Fill {
        area: Area,
        color: Rgba,
    },
    FillRounded {
        shape: Rounded,
        color: Rgba,
    },
    /// The ring between two rounded rects, each side in its color, each `widths` wide.
    FillRing {
        outer: Rounded,
        inner: Rounded,
        colors: [Rgba; 4],
        widths: [f64; 4],
    },
    /// A ring of one color that not every side shows, laid out in device pixels and drawn
    /// through `matrix`, which scales or turns it: what a border with rounded corners and a
    /// side missing paints under a transform.
    FillRingThrough {
        outer: Rounded,
        inner: Rounded,
        color: Rgba,
        widths: [f64; 4],
        matrix: SkiaMatrix,
    },
    FillPolygon {
        points: Arc<[(f64, f64)]>,
        color: Rgba,
    },
    /// One of Skia's draw calls, kept in device pixels, in `color`: what an inline SVG draws.
    Figure {
        figure: Arc<SkiaFigure>,
        color: Rgba,
    },
    /// A uniform border stroked down its middle, or its `sides` filled where Skia cannot.
    Frame {
        area: Area,
        width: f64,
        color: Rgba,
        sides: Arc<[Area]>,
    },
    /// An A8 mask blitted in `color` with its top left pixel at `left`, `top`.
    Glyph {
        mask: Arc<Coverage>,
        left: i64,
        top: i64,
        color: Rgba,
    },
    /// Pixels one per device pixel from `left`, `top`, scaled by `alpha`.
    Pixels {
        image: Arc<Pixmap>,
        left: i64,
        top: i64,
        alpha: u8,
    },
    Image {
        image: Arc<Pixmap>,
        area: Area,
        sampling: Sampling,
    },
    /// The texels a raster tile reads of a picture, sampled as [`Command::Image`] samples the whole
    /// one: on whole pixels, placed between them or cut.
    Part {
        part: Arc<Part>,
        area: Area,
        sampling: Sampling,
    },
    /// A picture kept as planes, sampled as [`Command::Image`] samples one. Only a GPU draws it:
    /// the CPU executors draw nothing for it, so a stream one refuses is recorded again from the
    /// picture's pixels.
    Planes {
        planes: Arc<Planes>,
        area: Area,
        sampling: Sampling,
    },
    /// Premultiplied pixels one per device pixel from `left`, `top`, laid at `opacity` as a
    /// layer holding them is laid when it ends.
    Lay {
        pixels: Arc<Pixmap>,
        left: i64,
        top: i64,
        opacity: u8,
    },
    /// One tile of a gradient: its pixels in the whole-pixel `window`, clipped to `tile`.
    Gradient(Arc<GradientTile>),
    Shadow(Arc<BoxShadow>),
    /// The layer's pixels in `area` blurred by `sigma`.
    BlurLayer {
        area: Area,
        sigma: f64,
    },
    /// The filters run over what the layer painted inside the clip.
    FilterLayer(Arc<Chain>),
    /// The filters run over what is painted in `area`, reading its own pixels mirrored.
    Backdrop {
        area: Area,
        chain: Arc<Chain>,
    },
    /// A group drawn apart under an affine map, then sampled onto the canvas.
    Warp(Arc<Warp>),
    /// A group drawn apart, then sampled onto the canvas through a projective map.
    Project(Arc<Project>),
}

impl Command {
    /// The command's name, for reports.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::PushClip(_) => "PushClip",
            Self::PushRoundedClip(_) => "PushRoundedClip",
            Self::PushPolygonClip(_) => "PushPolygonClip",
            Self::PushAntialiasedClip(_) => "PushAntialiasedClip",
            Self::PushPathClip(_) => "PushPathClip",
            Self::PushAliasedClip(_) => "PushAliasedClip",
            Self::PopClip => "PopClip",
            Self::PushLayer => "PushLayer",
            Self::PushBoundedLayer(_) => "PushBoundedLayer",
            Self::EnterTiles(_) => "EnterTiles",
            Self::LeaveTiles => "LeaveTiles",
            Self::PopLayer(_) => "PopLayer",
            Self::PopMasked(_) => "PopMasked",
            Self::Fill { .. } => "Fill",
            Self::FillRounded { .. } => "FillRounded",
            Self::FillRing { .. } => "FillRing",
            Self::FillRingThrough { .. } => "FillRingThrough",
            Self::FillPolygon { .. } => "FillPolygon",
            Self::Figure { .. } => "Figure",
            Self::Frame { .. } => "Frame",
            Self::Glyph { .. } => "Glyph",
            Self::Pixels { .. } => "Pixels",
            Self::Image {
                sampling: Sampling::Mipmap(_) | Sampling::Placed(_) | Sampling::Cut(..),
                ..
            } => "Image",
            Self::Image {
                sampling: Sampling::Smooth,
                ..
            } => "SmoothImage",
            Self::Part { .. } => "Part",
            Self::Planes { .. } => "Planes",
            Self::Lay { .. } => "Lay",
            Self::Gradient(_) => "Gradient",
            Self::Shadow(_) => "Shadow",
            Self::BlurLayer { .. } => "BlurLayer",
            Self::FilterLayer(_) => "FilterLayer",
            Self::Backdrop { .. } => "Backdrop",
            Self::Warp(_) => "Warp",
            Self::Project(_) => "Project",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GradientTile {
    pub ramp: Arc<Ramp>,
    pub tile: Area,
    pub window: Area,
    pub scale: f64,
    pub dither: Option<Dither>,
}

/// The coverage a masked layer keeps: the whole-pixel window `[left, top, width, height]` and
/// each mask layer drawn over it, read by alpha or by luminance, the first laid under none.
#[derive(Debug, Clone, PartialEq)]
pub struct Masks {
    pub window: [u32; 4],
    pub layers: Vec<(Stream, bool)>,
}

/// A group's offscreen: its stream, where its first texel lies in the group's own pixels and at
/// what resolution, the map from those pixels to the page, its inverse, and the device scale.
#[derive(Debug, Clone, PartialEq)]
pub struct Warp {
    pub stream: Stream,
    /// The offscreen's texels across and down, held or not by the stream's surface.
    pub size: (u32, u32),
    pub origin: (f64, f64),
    pub resolution: f64,
    pub page: Matrix,
    pub inverse: Matrix,
    pub scale: f64,
}

/// A projected group: its stream, where its first texel lies in CSS pixels and at what
/// resolution, the inverse projection from CSS pixels on the page, the device area it lands in,
/// and the device scale.
#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    pub stream: Stream,
    pub origin: (f64, f64),
    pub resolution: f64,
    pub inverse: Homography,
    pub area: Area,
    pub scale: f64,
}

/// What a stream is drawn into: a plain pixmap, a page layer Chrome tiles, a window of one, or
/// the pixels `window` (sides not negative) of a plain pixmap, drawn in that pixmap's pixels.
/// `tiles` are those Chrome cuts a layer into by default on the display it draws for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Plain { width: u32, height: u32 },
    Page {
        width: u32,
        height: u32,
        tiles: ChromeTiles,
    },
    Window {
        window: IntRect,
        layer: IntRect,
        tiles: ChromeTiles,
    },
    Cropped { window: IntRect },
}

impl Surface {
    /// The pixels the surface holds, in its own pixels.
    pub fn area(self) -> Area {
        let (left, top, right, bottom) = match self {
            Self::Plain { width, height } | Self::Page { width, height, .. } => (0, 0, width, height),
            Self::Window { window, .. } => (0, 0, window.width(), window.height()),
            #[allow(
                clippy::cast_sign_loss,
                reason = "a cropped window's sides are not negative"
            )]
            Self::Cropped { window } => (
                window.left as u32,
                window.top as u32,
                window.right as u32,
                window.bottom as u32,
            ),
        };
        Area {
            left: f64::from(left),
            top: f64::from(top),
            right: f64::from(right),
            bottom: f64::from(bottom),
        }
    }

    pub(crate) fn grid(self) -> Option<Grid> {
        match self {
            Self::Plain { .. } | Self::Cropped { .. } => None,
            Self::Page {
                width,
                height,
                tiles,
            } => Some(Grid::whole(width, height, tiles)),
            Self::Window {
                window,
                layer,
                tiles,
            } => Some(Grid {
                offset: (window.left, window.top),
                layer,
                tiles,
            }),
        }
    }
}

/// A sealed stream: every clip and layer it opens closes in it.
#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    surface: Surface,
    commands: Vec<Command>,
}

impl Stream {
    pub const fn surface(&self) -> Surface {
        self.surface
    }

    pub fn commands(&self) -> &[Command] {
        &self.commands
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Clip {
    bounds: Area,
}

/// Records a stream, keeping the clip geometry a canvas of its surface would hold so that what
/// draws can be decided as the canvas would decide it.
#[derive(Debug)]
pub struct Recorder {
    surface: Surface,
    base: Area,
    clips: Vec<Clip>,
    layers: usize,
    tiles: usize,
    commands: Vec<Command>,
}

impl Recorder {
    pub fn new(surface: Surface) -> Self {
        let base = surface.area();
        Self {
            surface,
            base,
            clips: Vec::new(),
            layers: 0,
            tiles: 0,
            commands: Vec::new(),
        }
    }

    /// Where the surface's pixels end, right and down, in its own pixels.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the sides of a surface are whole pixels in u32"
    )]
    pub fn size(&self) -> (u32, u32) {
        (self.base.right as u32, self.base.bottom as u32)
    }

    pub fn clip(&self) -> Area {
        self.clips.last().map_or(self.base, |clip| clip.bounds)
    }

    /// The layer pixel the canvas pixel at `x`, `y` shows, for a surface of a page Chrome tiles.
    #[allow(clippy::cast_possible_truncation, reason = "canvas pixels fit i32")]
    pub fn layer_pixel(&self, x: f64, y: f64) -> Option<(i32, i32)> {
        self.surface
            .grid()
            .map(|grid| (x as i32 + grid.offset.0, y as i32 + grid.offset.1))
    }

    /// Where the layer the surface shows starts, in the surface's pixels.
    pub fn layer_origin(&self) -> (f64, f64) {
        self.surface.grid().map_or((0.0, 0.0), |grid| {
            (
                f64::from(grid.layer.left - grid.offset.0),
                f64::from(grid.layer.top - grid.offset.1),
            )
        })
    }

    pub fn push(&mut self, command: Command) {
        match &command {
            Command::PushClip(area) => self.open_clip(*area),
            Command::PushRoundedClip(shape) => self.open_clip(shape.area),
            Command::PushPolygonClip(shape) => self.open_clip(shape.area()),
            Command::PushAntialiasedClip(area) => self.open_clip(*area),
            Command::PushPathClip(path) => self.open_clip(path_area(path)),
            Command::PushAliasedClip(points) => self.open_clip(points_area(points)),
            Command::PopClip => {
                if self.clips.pop().is_none() {
                    return;
                }
            }
            Command::PushLayer | Command::PushBoundedLayer(_) => self.layers += 1,
            Command::EnterTiles(_) => self.tiles += 1,
            Command::LeaveTiles => {
                if self.tiles == 0 {
                    return;
                }
                self.tiles -= 1;
            }
            Command::PopLayer(_) | Command::PopMasked(_) => {
                if self.layers == 0 {
                    return;
                }
                self.layers -= 1;
            }
            _ => {}
        }
        self.commands.push(command);
    }

    fn open_clip(&mut self, area: Area) {
        let bounds = self.clip().intersect(area);
        self.clips.push(Clip { bounds });
    }

    /// Seals the stream, closing what is still open.
    pub fn finish(mut self) -> Stream {
        while self.tiles > 0 {
            self.push(Command::LeaveTiles);
        }
        while self.layers > 0 {
            self.push(Command::PopLayer(1.0));
        }
        while !self.clips.is_empty() {
            self.push(Command::PopClip);
        }
        Stream {
            surface: self.surface,
            commands: self.commands,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(left: f64, top: f64, right: f64, bottom: f64) -> Area {
        Area {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn a_recorder_keeps_the_clip_a_canvas_would_hold() {
        let mut recorder = Recorder::new(Surface::Plain {
            width: 10,
            height: 8,
        });
        recorder.push(Command::PushClip(area(2.0, -1.0, 20.0, 5.0)));
        recorder.push(Command::PushClip(area(0.0, 1.0, 6.0, 9.0)));
        assert_eq!(recorder.clip(), area(2.0, 1.0, 6.0, 5.0));
        recorder.push(Command::PopClip);
        assert_eq!(recorder.clip(), area(2.0, 0.0, 10.0, 5.0));
    }

    #[test]
    fn sealing_closes_every_clip_and_layer_left_open() {
        let mut recorder = Recorder::new(Surface::Page {
            width: 4,
            height: 4,
            tiles: ChromeTiles::SOFTWARE,
        });
        recorder.push(Command::PopClip);
        recorder.push(Command::PushLayer);
        recorder.push(Command::PushClip(area(0.0, 0.0, 2.0, 2.0)));
        let stream = recorder.finish();
        assert_eq!(
            stream.commands(),
            [
                Command::PushLayer,
                Command::PushClip(area(0.0, 0.0, 2.0, 2.0)),
                Command::PopLayer(1.0),
                Command::PopClip
            ]
        );
    }
}
