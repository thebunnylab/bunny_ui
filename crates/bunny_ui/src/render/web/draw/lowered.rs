//! A sealed stream lowered to integers: the one step where the floating point of geometry
//! becomes what any executor can reproduce bit for bit. Clips are resolved into what each
//! primitive touches, Skia's analytic coverage into runs of pixels, and every primitive that
//! still needs floats per pixel leaves the whole stream to the CPU.

use std::sync::Arc;

use crate::render::web::vector::{
    FillRule, IntRect, SkiaBlit, SkiaFigure, SkiaPath, SkiaPoint, SkiaVerb,
};

use crate::render::web::draw::area::Area;
use crate::render::web::draw::canvas::{ShadowRows, image_target, shadow_rows};
use crate::render::web::draw::color::{Rgba, opacity_byte};
use crate::render::web::draw::command::{Command, GradientTile, Sampling, Stream, Surface};
use crate::render::web::draw::coverage::Coverage;
use crate::render::web::draw::gradient::gradient_window;
use crate::render::web::draw::part::Part;
use crate::render::web::draw::pixmap::Pixmap;
use crate::render::web::draw::place::Place;
use crate::render::web::draw::resample::{Sampled, Tiling};
use crate::render::web::draw::shade::{BoxShadow, Keeping, Shadowing, shadowing};
use crate::render::web::draw::shapes::{Polygon, Rounded};
use crate::render::web::draw::skia::{self, Run, Shape, figure_area};

/// One primitive of a lowered stream: integers and fixed point only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// One axis of a separable, fixed-point convolution.
    Convolve {
        image: Arc<Pixmap>,
        weights: Arc<[u32]>,
        bias: u32,
        factor: u32,
        vertical: bool,
    },
    /// Premultiplied source samples or a snapshot from a previous pass.
    Prepared { image: Arc<Pixmap>, replace: bool },
    /// Starts a layer holding the canvas pixels `frame`.
    PushLayer(IntRect),
    /// Ends a layer, laid on what is under it at this opacity in 255ths.
    PopLayer(u8),
    /// Fills the canvas pixels `[left, top, right, bottom]` with an opaque color.
    Solid { rows: [u32; 4], color: Rgba },
    /// Skia's blits of one shape in `color`, in pixels of the layer's pixmap.
    Runs { color: Rgba, runs: Arc<[Run]> },
    /// An A8 mask whose top left pixel lies at `origin`, blitted over the canvas pixels
    /// `[left, top, right, bottom]` in `color`.
    Mask {
        mask: Arc<Coverage>,
        origin: (i64, i64),
        rect: [i64; 4],
        color: Rgba,
    },
    /// A shadow's coverage, the clip and the element merged into its blurred mask, from the
    /// canvas pixel `origin` on, blitted in `color`.
    Shadow {
        color: Rgba,
        origin: (u32, u32),
        mask: Arc<Coverage>,
    },
    /// A picture sampled as Chrome's raster samples it, every sample wholly covered.
    Image(Arc<Sampled>),
    /// Pixels one per canvas pixel from `origin`, laid over the canvas pixels `[left, top,
    /// right, bottom]` at `alpha`.
    Pixels {
        image: Arc<Pixmap>,
        origin: (i64, i64),
        rect: [u32; 4],
        alpha: u8,
    },
    /// Pixels one per canvas pixel from `origin`, written over the canvas pixels `[left, top,
    /// right, bottom]` as full-coverage blits.
    Picture {
        image: Arc<Pixmap>,
        origin: (i64, i64),
        rect: [u32; 4],
    },
}

/// A stream whose every primitive is lowered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lowered {
    pub(super) raw: bool,
    surface: Surface,
    ops: Vec<Op>,
}

impl Lowered {
    pub const fn surface(&self) -> Surface {
        self.surface
    }

    pub fn ops(&self) -> &[Op] {
        &self.ops
    }

    /// How many 32-bit words the stream takes, masks included: what an executor elsewhere
    /// uploads to draw it.
    pub fn words(&self) -> usize {
        self.integral()
    }

    /// The samples its pictures take and the taps its convolutions weigh: the work an
    /// executor elsewhere takes off the CPU, which blits alone do not repay.
    pub fn work(&self) -> u64 {
        self.ops
            .iter()
            .map(|op| match op {
                Op::Image(sampled) => {
                    let [left, top, right, bottom] = sampled.rect;
                    u64::from(right.saturating_sub(left)) * u64::from(bottom.saturating_sub(top))
                }
                Op::Convolve { image, weights, .. } => {
                    u64::from(image.width) * u64::from(image.height) * weights.len() as u64
                }
                _ => 0,
            })
            .sum()
    }
}

/// At least the [`Lowered::work`] of every draw `stream` can lead to, read from its commands
/// before anything is lowered: each picture sampled over all it covers of the surface, and
/// any backdrop blur as more than any line.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "sides clamped to the surface"
)]
pub(crate) fn most_work(stream: &Stream) -> u64 {
    let surface = stream.surface().area();
    let mut work = 0_u64;
    for command in stream.commands() {
        let more = match command {
            Command::Image {
                area,
                sampling: Sampling::Mipmap(_) | Sampling::Placed(_) | Sampling::Cut(..),
                ..
            } => {
                let shown = area.intersect(surface);
                if shown.is_empty() {
                    0
                } else {
                    let across = shown.right.ceil() as u64 - shown.left.floor() as u64;
                    let down = shown.bottom.ceil() as u64 - shown.top.floor() as u64;
                    across * down
                }
            }
            Command::Part { area, .. } => {
                let shown = area.intersect(surface);
                if shown.is_empty() {
                    0
                } else {
                    let across = shown.right.ceil() as u64 - shown.left.floor() as u64;
                    let down = shown.bottom.ceil() as u64 - shown.top.floor() as u64;
                    across * down
                }
            }
            Command::Backdrop { .. } => u64::MAX,
            Command::Warp(warp) => most_work(&warp.stream),
            Command::Project(project) => most_work(&project.stream),
            _ => 0,
        };
        work = work.saturating_add(more);
    }
    work
}

/// Why a stream stays on the CPU: the first of its commands that needs floats per pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuOnly {
    pub index: usize,
    pub kind: &'static str,
}

/// Values made of integers alone, each counted in the 32-bit words it takes. Floats have no
/// impl, and every lowered type is taken apart field by field, so a float field in any of
/// them does not compile.
pub(crate) trait Integral {
    fn integral(&self) -> usize;
}

macro_rules! words {
    ($($kind:ty => $words:expr),* $(,)?) => {
        $(impl Integral for $kind {
            fn integral(&self) -> usize {
                $words
            }
        })*
    };
}

words!(bool => 1, u8 => 1, u32 => 1, i32 => 1, i64 => 2, usize => 2);

impl<T: Integral> Integral for [T] {
    fn integral(&self) -> usize {
        self.iter().map(Integral::integral).sum()
    }
}

impl<T: Integral, const N: usize> Integral for [T; N] {
    fn integral(&self) -> usize {
        self.as_slice().integral()
    }
}

impl<T: Integral + ?Sized> Integral for Arc<T> {
    fn integral(&self) -> usize {
        T::integral(self)
    }
}

impl<T: Integral> Integral for Vec<T> {
    fn integral(&self) -> usize {
        self.as_slice().integral()
    }
}

impl<A: Integral, B: Integral> Integral for (A, B) {
    fn integral(&self) -> usize {
        self.0.integral() + self.1.integral()
    }
}

impl Integral for IntRect {
    fn integral(&self) -> usize {
        let Self {
            left,
            top,
            right,
            bottom,
        } = self;
        left.integral() + top.integral() + right.integral() + bottom.integral()
    }
}

impl Integral for Rgba {
    fn integral(&self) -> usize {
        let Self { r, g, b, a } = self;
        (r.integral() + g.integral() + b.integral() + a.integral()).div_ceil(4)
    }
}

impl Integral for SkiaBlit {
    fn integral(&self) -> usize {
        match self {
            Self::Run | Self::Pair | Self::Mask => 1,
        }
    }
}

impl Integral for Run {
    fn integral(&self) -> usize {
        let Self {
            y,
            x,
            len,
            coverage,
            blit,
        } = self;
        y.integral() + x.integral() + len.integral() + coverage.integral() + blit.integral()
    }
}

impl Integral for Coverage {
    fn integral(&self) -> usize {
        let Self {
            width,
            height,
            alpha,
        } = self;
        width.integral() + height.integral() + alpha.len().div_ceil(4)
    }
}

impl Integral for Pixmap {
    fn integral(&self) -> usize {
        let Self {
            width,
            height,
            pixels,
        } = self;
        width.integral() + height.integral() + pixels.integral()
    }
}

impl Integral for Sampled {
    fn integral(&self) -> usize {
        let Self {
            level,
            size,
            corner,
            rect,
            rows,
            columns,
            step,
        } = self;
        let place = size.integral() + corner.integral();
        level.integral() + place + rect.integral() + rows.integral() + columns.integral() + step.integral()
    }
}

impl Integral for Surface {
    fn integral(&self) -> usize {
        1 + match self {
            Self::Plain { width, height } | Self::Page { width, height, .. } => {
                width.integral() + height.integral()
            }
            Self::Window { window, layer, .. } => window.integral() + layer.integral(),
            Self::Cropped { window } => window.integral(),
        }
    }
}

impl Integral for Op {
    fn integral(&self) -> usize {
        1 + match self {
            Self::PushLayer(frame) => frame.integral(),
            Self::PopLayer(opacity) => opacity.integral(),
            Self::Solid { rows, color } => rows.integral() + color.integral(),
            Self::Runs { color, runs } => color.integral() + runs.integral(),
            Self::Mask {
                mask,
                origin,
                rect,
                color,
            } => mask.integral() + origin.integral() + rect.integral() + color.integral(),
            Self::Shadow {
                color,
                origin,
                mask,
            } => color.integral() + origin.integral() + mask.integral(),
            Self::Convolve { image, weights, .. } => image.integral() + weights.len() + 3,
            Self::Prepared { image, .. } => image.integral() + 1,
            Self::Image(sampled) => sampled.integral(),
            Self::Pixels {
                image,
                origin,
                rect,
                alpha,
            } => image.integral() + origin.integral() + rect.integral() + alpha.integral(),
            Self::Picture {
                image,
                origin,
                rect,
            } => image.integral() + origin.integral() + rect.integral(),
        }
    }
}

impl Integral for Lowered {
    fn integral(&self) -> usize {
        let Self {
            surface,
            ops,
            raw: _,
        } = self;
        surface.integral() + ops.integral()
    }
}

/// The canvas pixels a layer opened over `frame` holds: all of them, or those inside `bound`.
pub(crate) fn layer_frame(frame: IntRect, bound: Option<IntRect>) -> IntRect {
    match bound.map(|bound| bound.intersect(frame)) {
        None => frame,
        Some(within) if within.is_empty() => {
            IntRect::new(frame.left, frame.top, frame.left, frame.top)
        }
        Some(within) => within,
    }
}

/// The pixels a canvas of `surface` holds, in its own pixels.
#[allow(
    clippy::cast_sign_loss,
    reason = "a cropped window's sides are not negative"
)]
pub(crate) fn surface_frame(surface: Surface) -> IntRect {
    let (left, top, width, height) = match surface {
        Surface::Plain { width, height } | Surface::Page { width, height, .. } => (0, 0, width, height),
        Surface::Window { window, .. } => (0, 0, window.width(), window.height()),
        Surface::Cropped { window } => (
            window.left.max(0) as u32,
            window.top.max(0) as u32,
            window.width(),
            window.height(),
        ),
    };
    let side = |value: u32| i32::try_from(value).unwrap_or(i32::MAX);
    IntRect::new(
        side(left),
        side(top),
        side(left + width),
        side(top + height),
    )
}

#[path = "passes.rs"]
pub(super) mod passes;
struct Lowerer {
    place: Place,
    frames: Vec<IntRect>,
    ops: Vec<Op>,
}

impl Lowerer {
    fn frame(&self) -> IntRect {
        self.frames
            .last()
            .copied()
            .unwrap_or(IntRect::new(0, 0, 0, 0))
    }

    /// Records `shape`'s blits in `color`; false when the clip leaves it to floats.
    fn skia(&mut self, shape: &Shape<'_>, area: Area, color: Rgba) -> bool {
        let mut runs = Vec::new();
        if !self
            .place
            .skia((&mut runs, self.frame()), (shape, area), color, false)
        {
            return false;
        }
        if !runs.is_empty() {
            self.ops.push(Op::Runs {
                color,
                runs: Arc::from(runs),
            });
        }
        true
    }

    fn fill(&mut self, area: Area, color: Rgba) -> bool {
        if area.intersect(self.place.clip()).is_empty() || color.is_transparent() {
            return true;
        }
        if let Some(rows) = self.place.whole_pixels(self.frame(), area, color) {
            let [left, top, right, bottom] = rows;
            if left < right && top < bottom {
                self.ops.push(Op::Solid { rows, color });
            }
            return true;
        }
        #[allow(
            clippy::cast_possible_truncation,
            reason = "Skia draws in single precision"
        )]
        let rect = [
            area.left as f32,
            area.top as f32,
            area.right as f32,
            area.bottom as f32,
        ];
        self.skia(&Shape::Rect(rect), area, color)
    }

    /// Lowers one command; false when it needs floats per pixel.
    fn lower(&mut self, command: &Command) -> bool {
        match command {
            Command::PushClip(area) => self.place.push_clip(*area),
            Command::PushRoundedClip(shape) => self.place.push_rounded_clip(*shape),
            Command::PushPolygonClip(shape) => self.place.push_polygon_clip(shape.clone()),
            Command::PushAntialiasedClip(area) => self.place.push_antialiased_clip(*area),
            Command::PushPathClip(path) => self.place.push_path_clip(path),
            Command::PushAliasedClip(points) => self.place.push_aliased_clip(points),
            Command::PopClip => self.place.pop_clip(),
            Command::PushLayer => self.push_layer(None),
            Command::PushBoundedLayer(bound) => self.push_layer(Some(*bound)),
            Command::EnterTiles(layer) => self.place.enter_tiles(*layer),
            Command::LeaveTiles => self.place.leave_tiles(),
            Command::PopLayer(opacity) => {
                if self.frames.len() > 1 {
                    self.frames.pop();
                    self.ops.push(Op::PopLayer(opacity_byte(*opacity)));
                }
            }
            Command::Fill { area, color } => return self.fill(*area, *color),
            Command::FillRounded { shape, color } => {
                let area = shape.area.intersect(self.place.clip());
                return area.is_empty()
                    || color.is_transparent()
                    || self.skia(&Shape::RRect(&shape.skia()), shape.area, *color);
            }
            Command::FillRing {
                outer,
                inner,
                colors,
                ..
            } => {
                return self.ring(outer, inner, colors);
            }
            Command::FillPolygon { points, color } => return self.polygon(points, *color),
            Command::Figure { figure, color } => return self.figure(figure, *color),
            Command::Frame {
                area,
                width,
                color,
                sides,
            } => {
                return self.frame_border(*area, *width, *color, sides);
            }
            Command::Glyph {
                mask,
                left,
                top,
                color,
            } => {
                return self.glyph(mask, (*left, *top), *color);
            }
            Command::Shadow(shadow) => return self.shadow(shadow),
            Command::Image {
                image,
                area,
                sampling: Sampling::Mipmap(tiling),
            } => {
                return self.image(image, None, *area, *tiling);
            }
            Command::Image {
                image,
                area,
                sampling: Sampling::Cut(tiling, source),
            } => {
                return self.image(image, Some(*source), *area, *tiling);
            }
            Command::Part {
                part,
                area,
                sampling,
            } => return self.part(part, *area, *sampling),
            Command::Image {
                image,
                area,
                sampling: Sampling::Smooth,
            } => {
                return self.picture(image, *area);
            }
            Command::Pixels {
                image,
                left,
                top,
                alpha,
            } => {
                return self.pixels(image, (*left, *top), *alpha);
            }
            Command::Gradient(tile) => return self.gradient(tile),
            _ => return false,
        }
        true
    }

    fn push_layer(&mut self, bound: Option<IntRect>) {
        let frame = layer_frame(self.frame(), bound);
        self.frames.push(frame);
        self.ops.push(Op::PushLayer(frame));
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "Skia strokes in single precision"
    )]
    fn ring(&mut self, outer: &Rounded, inner: &Rounded, colors: &[Rgba; 4]) -> bool {
        if outer.area.intersect(self.place.clip()).is_empty() {
            return true;
        }
        let uniform = colors.iter().all(|color| *color == colors[0]);
        if !uniform || colors[0].is_transparent() {
            return false;
        }
        if let Some(bounds) = self.place.inverse_outer(outer) {
            let shape = Shape::DRRect(&bounds.skia(), &inner.skia());
            return self.skia(&shape, bounds.area, colors[0]);
        }
        let (skia_outer, skia_inner) = (outer.skia(), inner.skia());
        let Some(width) = outer.stroke_width(inner).map(|width| width as f32) else {
            return self.skia(
                &Shape::DRRect(&skia_outer, &skia_inner),
                outer.area,
                colors[0],
            );
        };
        let color = skia::hairline_color(colors[0], width);
        self.skia(
            &Shape::Stroke(&skia_outer, &skia_inner, width),
            outer.area,
            color,
        )
    }

    fn figure(&mut self, figure: &SkiaFigure, color: Rgba) -> bool {
        let Some(area) = figure_area(figure) else {
            return true;
        };
        if area.intersect(self.place.clip()).is_empty() || color.is_transparent() {
            return true;
        }
        self.skia(&Shape::Figure(figure), area, color)
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "Skia draws in single precision"
    )]
    fn polygon(&mut self, points: &[(f64, f64)], color: Rgba) -> bool {
        let area = Polygon::new(points.to_vec(), false).area();
        if area.intersect(self.place.clip()).is_empty() || color.is_transparent() {
            return true;
        }
        let mut path = SkiaPath::new(FillRule::NonZero);
        for (index, &(x, y)) in points.iter().enumerate() {
            let point = SkiaPoint::new(x as f32, y as f32);
            path.push(if index == 0 {
                SkiaVerb::Move(point)
            } else {
                SkiaVerb::Line(point)
            });
        }
        path.push(SkiaVerb::Close);
        path.resolve_convexity();
        self.skia(&Shape::Path(&path), area, color)
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "Skia draws in single precision"
    )]
    fn frame_border(&mut self, area: Area, width: f64, color: Rgba, sides: &[Area]) -> bool {
        if color.is_transparent() || area.intersect(self.place.clip()).is_empty() {
            return true;
        }
        let half = width / 2.0;
        let rect = [
            (area.left + half) as f32,
            (area.top + half) as f32,
            (area.right - half) as f32,
            (area.bottom - half) as f32,
        ];
        self.skia(&Shape::Frame(rect, width as f32), area, color)
            || sides.iter().all(|side| self.fill(*side, color))
    }

    fn glyph(&mut self, mask: &Arc<Coverage>, origin: (i64, i64), color: Rgba) -> bool {
        if self.place.clip().is_empty() || color.is_transparent() {
            return true;
        }
        let Some(rect) = self.place.glyph_blit(self.frame(), mask, origin) else {
            return false;
        };
        self.ops.push(Op::Mask {
            mask: Arc::clone(mask),
            origin,
            rect,
            color,
        });
        true
    }

    fn image(
        &mut self,
        image: &Arc<Pixmap>,
        source: Option<[f32; 4]>,
        area: Area,
        tiling: Tiling,
    ) -> bool {
        let Some((area, target)) = image_target(image, area, self.place.clip()) else {
            return true;
        };
        if self.place.shaped() || !whole(target) {
            return false;
        }
        let place = (tiling, self.place.base.left);
        self.ops.push(Op::Image(Arc::new(match source {
            Some(source) => Sampled::cut(image, source, area, target, place),
            None => Sampled::new(image, area, target, place),
        })));
        true
    }

    fn part(&mut self, part: &Part, area: Area, sampling: Sampling) -> bool {
        if !part.sound() {
            return true;
        }
        let Some((area, target)) = image_target(&part.pixels, area, self.place.clip()) else {
            return true;
        };
        if self.place.shaped() || !whole(target) {
            return false;
        }
        let edge = self.place.base.left;
        let sampled = match sampling {
            Sampling::Mipmap(tiling) => Some(Sampled::part(part, area, target, (tiling, edge))),
            Sampling::Cut(tiling, source) => {
                Sampled::cut_part(part, source, area, target, (tiling, edge))
            }
            Sampling::Placed(_) | Sampling::Smooth => None,
        };
        let Some(sampled) = sampled else { return false };
        self.ops.push(Op::Image(Arc::new(sampled)));
        true
    }

    /// An opaque gradient's tile, its pixels worked out here and laid as a picture.
    fn gradient(&mut self, tile: &GradientTile) -> bool {
        if !tile.ramp.is_opaque() {
            return false;
        }
        let paint = (tile.dither, None);
        let window = (tile.tile, tile.window);
        let Some(pixels) = gradient_window(&tile.ramp, window, tile.scale, paint) else {
            return true;
        };
        self.place.push_clip(tile.tile);
        let drawn = self.picture(&Arc::new(pixels), tile.window);
        self.place.pop_clip();
        drawn
    }

    fn shadow(&mut self, shadow: &BoxShadow) -> bool {
        let bounds = self.place.clip();
        let shift = self.place.layer_pixel(0.0, 0.0);
        let shift = shift.map_or((0, 0), |(x, y)| (i64::from(x), i64::from(y)));
        match shadowing(shadow, (bounds, shift, self.place.grid), Keeping::Shared) {
            Shadowing::Nothing => true,
            Shadowing::Floats { .. } => false,
            Shadowing::Bytes { shade, cut } => {
                let mut rows = MaskRows::default();
                shadow_rows(
                    &self.place,
                    self.frame(),
                    shade.mask(),
                    Some(cut),
                    &mut rows,
                );
                if let Some((origin, mask)) = rows.finish() {
                    let (color, mask) = (shadow.color, Arc::new(mask));
                    self.ops.push(Op::Shadow {
                        color,
                        origin,
                        mask,
                    });
                }
                true
            }
        }
    }

    /// A picture drawn pixel for pixel, wholly covered; false when it would be resampled or
    /// cut.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::float_cmp,
        reason = "the area is checked to hold whole pixels first"
    )]
    fn picture(&mut self, image: &Arc<Pixmap>, area: Area) -> bool {
        let target = area.intersect(self.place.clip());
        if target.is_empty() || image.width == 0 || image.height == 0 {
            return true;
        }
        let exact = whole(area)
            && area.right - area.left == f64::from(image.width)
            && area.bottom - area.top == f64::from(image.height)
            && target.left >= 0.0
            && target.top >= 0.0;
        if !exact || self.place.shaped() || !whole(target) {
            return false;
        }
        let rect = [target.left, target.top, target.right, target.bottom].map(|side| side as u32);
        let origin = (area.left as i64, area.top as i64);
        self.ops.push(Op::Picture {
            image: Arc::clone(image),
            origin,
            rect,
        });
        true
    }

    /// Pixels laid one per canvas pixel inside a clip on whole pixels; false under another.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to u32"
    )]
    fn pixels(&mut self, image: &Arc<Pixmap>, origin: (i64, i64), alpha: u8) -> bool {
        let clip = self.place.clip();
        if clip.is_empty() || alpha == 0 {
            return true;
        }
        if self.place.shaped()
            || !whole(clip)
            || [clip.right, clip.bottom].iter().any(|v| v.abs() > 1.0e15)
        {
            return false;
        }
        let span = |start: i64, length: u32, low: f64, high: f64| {
            let low = start.max(low.max(-1.0e15) as i64).max(0);
            let high = start
                .saturating_add(i64::from(length))
                .min(high as i64)
                .max(low);
            (
                low.min(i64::from(u32::MAX)) as u32,
                high.min(i64::from(u32::MAX)) as u32,
            )
        };
        let (left, right) = span(origin.0, image.width, clip.left, clip.right);
        let (top, bottom) = span(origin.1, image.height, clip.top, clip.bottom);
        if left < right && top < bottom {
            let rect = [left, top, right, bottom];
            self.ops.push(Op::Pixels {
                image: Arc::clone(image),
                origin,
                rect,
                alpha,
            });
        }
        true
    }
}

/// Whether every side of `area` lies on a pixel edge.
fn whole(area: Area) -> bool {
    [area.left, area.top, area.right, area.bottom]
        .iter()
        .all(|side| side.fract() == 0.0)
}

/// A shadow's rows of coverage gathered into one mask.
#[derive(Debug, Default)]
struct MaskRows {
    origin: Option<(u32, u32)>,
    width: usize,
    alpha: Vec<u8>,
}

impl ShadowRows for MaskRows {
    fn row(&mut self, y: u32, first: u32, coverage: &[u8]) {
        let (_, top) = *self.origin.get_or_insert((first, y));
        self.width = coverage.len();
        self.alpha.resize((y - top) as usize * self.width, 0);
        self.alpha.extend_from_slice(coverage);
    }
}

impl MaskRows {
    fn finish(self) -> Option<((u32, u32), Coverage)> {
        let origin = self.origin?;
        let height = self.alpha.len() / self.width.max(1);
        Some((
            origin,
            Coverage {
                width: self.width,
                height,
                alpha: self.alpha,
            },
        ))
    }
}

/// Lowers `stream` to integers, or names the first command that keeps it on the CPU.
pub fn lower(stream: &Stream) -> Result<Lowered, CpuOnly> {
    let surface = stream.surface();
    let place = Place::new(surface.area(), surface.grid());
    let mut lowering = Lowerer {
        place,
        frames: vec![surface_frame(surface)],
        ops: Vec::new(),
    };
    for (index, command) in stream.commands().iter().enumerate() {
        if !lowering.lower(command) {
            return Err(CpuOnly {
                index,
                kind: command.kind(),
            });
        }
    }
    Ok(Lowered {
        raw: false,
        surface,
        ops: lowering.ops,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::web::draw::backend::{Backend, Cpu, Lowering, compare};
    use crate::render::web::draw::command::Recorder;
    use crate::render::web::draw::gradient::{Ramp, Shading};
    use crate::render::web::draw::shade::Cast;
    use crate::render::web::vector::{ChromeTiles, Dither, Spread};

    fn area(left: f64, top: f64, right: f64, bottom: f64) -> Area {
        Area {
            left,
            top,
            right,
            bottom,
        }
    }

    fn glyph() -> Arc<Coverage> {
        Arc::new(Coverage {
            width: 3,
            height: 2,
            alpha: vec![255, 128, 0, 7, 200, 255],
        })
    }

    fn shapes(recorder: &mut Recorder) {
        let ink = Rgba::new(30, 90, 200, 180);
        recorder.push(Command::Fill {
            area: area(0.0, 0.0, 300.0, 300.0),
            color: Rgba::WHITE,
        });
        recorder.push(Command::Fill {
            area: area(10.25, 20.5, 290.0, 40.75),
            color: ink,
        });
        recorder.push(Command::PushClip(area(5.0, 5.0, 260.0, 270.0)));
        let round = Rounded::new(area(3.5, 60.25, 280.0, 130.0), [(12.0, 9.0); 4]);
        recorder.push(Command::FillRounded {
            shape: round,
            color: Rgba::opaque(200, 10, 40),
        });
        recorder.push(Command::PushBoundedLayer(IntRect::new(100, 100, 280, 290)));
        let inner = Rounded::new(area(52.5, 152.5, 247.5, 247.5), [(4.0, 4.0); 4]);
        let outer = Rounded::new(area(50.0, 150.0, 250.0, 250.0), [(6.5, 6.5); 4]);
        let colors = [Rgba::opaque(10, 120, 60); 4];
        recorder.push(Command::FillRing {
            outer,
            inner,
            colors,
            widths: [2.5; 4],
        });
        let points: Arc<[(f64, f64)]> = Arc::from([(20.0, 280.0), (150.5, 140.25), (260.0, 290.0)]);
        recorder.push(Command::FillPolygon { points, color: ink });
        recorder.push(Command::PopClip);
        for (left, top) in [(-1, 4), (120, 254), (253, 299), (40, 70)] {
            recorder.push(Command::Glyph {
                mask: glyph(),
                left,
                top,
                color: ink,
            });
        }
        let sides = Arc::from([area(0.0, 0.0, 1.0, 1.0)]);
        let frame = area(30.0, 30.0, 270.0, 280.0);
        recorder.push(Command::PopLayer(0.6));
        recorder.push(Command::PushLayer);
        recorder.push(Command::Frame {
            area: frame,
            width: 1.0,
            color: ink,
            sides,
        });
    }

    fn picture(width: u32, height: u32) -> Arc<Pixmap> {
        let texel = |at: u32| {
            #[allow(clippy::cast_possible_truncation, reason = "test bytes")]
            let level = |shift: u32| ((at * 37) >> shift) as u8;
            Rgba::new(
                level(0),
                level(1),
                level(2),
                if at.is_multiple_of(7) { 90 } else { 255 },
            )
        };
        let pixels = (0..width * height).map(texel).collect();
        Arc::new(Pixmap {
            width,
            height,
            pixels,
        })
    }

    fn pictures(recorder: &mut Recorder) {
        recorder.push(Command::Fill {
            area: area(0.0, 0.0, 300.0, 300.0),
            color: Rgba::WHITE,
        });
        recorder.push(Command::PushClip(area(4.0, 6.0, 290.0, 296.0)));
        let element = Rounded::new(area(30.5, 40.25, 140.0, 120.0), [(8.0, 8.0); 4]);
        let color = Rgba::new(20, 0, 60, 120);
        let outer = Cast::Outer {
            shape: element,
            square: false,
        };
        for (cast, sigma) in [
            (outer, 5.0),
            (
                Cast::Inset {
                    hole: element,
                    offset: (2.0, 3.0),
                },
                3.0,
            ),
        ] {
            let shadow = Arc::new(BoxShadow {
                element,
                cast,
                sigma,
                color,
            });
            recorder.push(Command::Shadow(shadow));
        }
        let image = picture(40, 30);
        let sampling = Sampling::Mipmap(Tiling::PAGE);
        recorder.push(Command::Image {
            image: Arc::clone(&image),
            area: area(150.3, 20.6, 290.2, 260.1),
            sampling,
        });
        recorder.push(Command::Image {
            image: picture(64, 64),
            area: area(10.0, 150.0, 40.0, 180.0),
            sampling,
        });
        recorder.push(Command::Pixels {
            image: Arc::clone(&image),
            left: -5,
            top: 200,
            alpha: 200,
        });
        let smooth = Sampling::Smooth;
        recorder.push(Command::Image {
            image,
            area: area(60.0, 230.0, 100.0, 260.0),
            sampling: smooth,
        });
        let stops = vec![
            (0.0, Rgba::opaque(80, 53, 192)),
            (1.0, Rgba::opaque(10, 7, 16)),
        ];
        let shading = Shading::Linear {
            start: (0.0, 0.0),
            end: (120.0, 90.0),
        };
        let ramp = Arc::new(Ramp {
            shading,
            stops,
            spread: Spread::Pad,
        });
        let tile = area(100.0, 130.0, 260.0, 230.0);
        let window = area(100.0, 130.0, 260.0, 230.0);
        let dither = Some(Dither::at((100, 130)));
        recorder.push(Command::Gradient(Arc::new(GradientTile {
            ramp,
            tile,
            window,
            scale: 1.0,
            dither,
        })));
    }

    fn streams() -> Vec<Stream> {
        let layer = IntRect::new(0, 0, 300, 300);
        let surfaces = [
            Surface::Plain {
                width: 300,
                height: 300,
            },
            Surface::Page {
                width: 300,
                height: 300,
                tiles: ChromeTiles::SOFTWARE,
            },
            Surface::Window {
                window: IntRect::new(250, 0, 300, 300),
                layer,
                tiles: ChromeTiles::SOFTWARE,
            },
            Surface::Cropped {
                window: IntRect::new(40, 50, 290, 260),
            },
        ];
        surfaces
            .into_iter()
            .flat_map(|surface| {
                [shapes as fn(&mut Recorder), pictures].map(|draw| {
                    let mut recorder = Recorder::new(surface);
                    draw(&mut recorder);
                    recorder.finish()
                })
            })
            .collect()
    }

    #[test]
    fn lowered_streams_draw_the_bytes_of_their_sealed_streams() {
        let streams = streams();
        for stream in &streams {
            let lowered = lower(stream).map_err(|kept| kept.kind);
            assert!(
                lowered.is_ok(),
                "{lowered:?} keeps {:?} on the CPU",
                stream.surface()
            );
        }
        assert_eq!(
            compare(
                &mut Cpu::alone(),
                &mut Lowering::new(Cpu::alone()),
                &streams
            ),
            Ok(())
        );
    }

    #[test]
    fn floats_per_pixel_keep_a_stream_on_the_cpu() {
        let mut recorder = Recorder::new(Surface::Plain {
            width: 20,
            height: 20,
        });
        recorder.push(Command::PushClip(area(0.5, 0.0, 20.0, 20.0)));
        recorder.push(Command::Fill {
            area: area(0.0, 0.0, 20.0, 20.0),
            color: Rgba::BLACK,
        });
        let stream = recorder.finish();
        assert_eq!(
            lower(&stream),
            Err(CpuOnly {
                index: 1,
                kind: "Fill"
            })
        );
        let drawn = Lowering::new(Cpu::alone()).execute(&stream);
        assert_eq!(drawn, Cpu::alone().execute(&stream));
    }

    #[test]
    fn lowered_streams_are_integers_counted_in_words() {
        let mut recorder = Recorder::new(Surface::Plain {
            width: 4,
            height: 4,
        });
        recorder.push(Command::Glyph {
            mask: glyph(),
            left: 0,
            top: 0,
            color: Rgba::BLACK,
        });
        let lowered = lower(&recorder.finish()).expect("integers only");
        let glyph = 1 + (2 + 2 + 2) + (2 + 2) + (2 * 4) + 1;
        assert_eq!(lowered.words(), (1 + 2) + glyph);
    }
}
