use std::marker::PhantomData;

use crate::render::web::vector::alpha::AlphaMap;
use crate::render::web::vector::blur::{self, Plane};
use crate::render::web::vector::color::Premultiplied;
use crate::render::web::vector::composite::{Blend, BlendVisitor, Composite, Rgba};
use crate::render::web::vector::compositor::{
    Compositor, DitheredOver, ShadedOver, SolidOut, SolidOver,
};
use crate::render::web::vector::dither::Dither;
use crate::render::web::vector::geometry::Rect;
use crate::render::web::vector::mask::Mask;
use crate::render::web::vector::paint::{Edge, Filter, Image, Paint, Shader, ShaderVisitor};
use crate::render::web::vector::path::Path;
use crate::render::web::vector::pixmap::Pixmap;
use crate::render::web::vector::raster::{FillRule, Gaps, IntRect, Rasterizer, Span, SpanSink};
use crate::render::web::vector::shadow::Shadow;
use crate::render::web::vector::skia::{SkiaBlit, SkiaColor, SkiaShape};
use crate::render::web::vector::stroke::Stroke;
use crate::render::web::vector::transform::Transform;

const MAX_SHADOW_OFFSET: f64 = (1 << 24) as f64;

/// How a drawing lands on the pixmap: Canvas's current transform, clip, composite operation,
/// global alpha and shadow.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Draw<'a> {
    pub transform: Transform,
    pub clip: Option<&'a Mask>,
    pub composite: Composite,
    pub alpha: f32,
    pub shadow: Option<Shadow>,
}

impl Default for Draw<'_> {
    fn default() -> Self {
        Self {
            transform: Transform::IDENTITY,
            clip: None,
            composite: Composite::SourceOver,
            alpha: 1.0,
            shadow: None,
        }
    }
}

/// Draws paths and images onto pixmaps, reusing its buffers from one drawing to the next.
#[derive(Debug, Default)]
pub struct Painter {
    rasterizer: Rasterizer,
    buffers: Buffers,
    plane: Plane,
    dither: Option<Dither>,
    pipeline: bool,
    origin: (i32, i32),
}

/// Rows of shaded colors, kept between drawings.
#[derive(Debug, Default)]
struct Buffers {
    colors: Vec<Rgba>,
    bytes: Vec<Premultiplied>,
}

impl Painter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Dithers the gradients drawn from now on as Chrome does, for a pixmap that sits where
    /// `dither` says in the layer Chrome tiles; `None` stores their colors plainly.
    pub const fn set_dither(&mut self, dither: Option<Dither>) {
        self.dither = dither;
    }

    /// Shades the drawings from now on as if the pixmap's top left pixel were `origin` of the
    /// space the paint's transform maps to: a gradient cut into windows rounds each pixel as
    /// the whole of it does, wherever a window starts.
    pub const fn set_origin(&mut self, origin: (i32, i32)) {
        self.origin = origin;
    }

    /// Blends the solid colors [`Self::fill_skia`] draws from now on as
    /// `SkRasterPipelineBlitter` does, as Chrome draws into pattern tiles, instead of as the
    /// legacy `SkARGB32_Blitter` does on its raster tiles. Returns the previous setting.
    pub const fn set_pipeline(&mut self, pipeline: bool) -> bool {
        let previous = self.pipeline;
        self.pipeline = pipeline;
        previous
    }

    pub fn rasterizer(&mut self) -> &mut Rasterizer {
        &mut self.rasterizer
    }

    /// Narrows `mask` to `path`, as Canvas `clip()` does.
    pub fn clip(&mut self, mask: &mut Mask, path: &Path, rule: FillRule, transform: Transform) {
        mask.intersect_path(&mut self.rasterizer, path, rule, transform);
    }

    pub fn fill_path(
        &mut self,
        target: &mut Pixmap,
        path: &Path,
        rule: FillRule,
        paint: &Paint<'_>,
        draw: &Draw<'_>,
    ) {
        self.draw(target, path, rule, paint, draw);
    }

    /// Strokes in the path's own space, so `transform` also shapes the pen, as in Canvas.
    pub fn stroke_path(
        &mut self,
        target: &mut Pixmap,
        path: &Path,
        stroke: &Stroke,
        paint: &Paint<'_>,
        draw: &Draw<'_>,
    ) {
        let scale = draw.transform.max_scale();
        let outline = if scale > 0.0 && scale.is_finite() {
            stroke.outline(path, self.rasterizer.tolerance() / scale)
        } else {
            Path::new()
        };
        self.draw(target, &outline, FillRule::NonZero, paint, draw);
    }

    /// Draws `shape` with Skia's coverage, and with Skia's blends when `paint` is a solid
    /// color drawn source-over without a clip, as Chrome's CPU raster does. The shape is in
    /// device space already: `draw`'s transform and shadow do not apply.
    pub fn fill_skia(
        &mut self,
        target: &mut Pixmap,
        shape: &SkiaShape<'_>,
        paint: &Paint<'_>,
        draw: &Draw<'_>,
    ) {
        let mut region = target.bounds();
        if let Some(clip) = draw.clip {
            region = region.intersect(clip.bounds());
        }
        if region.is_empty() {
            return;
        }
        let alpha = if draw.alpha.is_nan() {
            0.0
        } else {
            draw.alpha.clamp(0.0, 1.0)
        };
        if let (Composite::SourceOver, Paint::Solid(color), None) =
            (draw.composite, paint, draw.clip)
        {
            let color = color.with_alpha(color.alpha() * alpha);
            let byte = crate::render::web::vector::color::byte;
            let (red, green, blue) = (byte(color.red()), byte(color.green()), byte(color.blue()));
            let color = SkiaColor::new(red, green, blue, byte(color.alpha()));
            if !color.is_transparent() {
                shape.draw(
                    region,
                    &mut SkiaOver {
                        target,
                        color,
                        pipeline: self.pipeline,
                    },
                );
            }
            return;
        }
        let layer = Layer {
            composite: draw.composite,
            clip: draw.clip,
            alpha,
            region,
            dither: self.dither,
            origin: self.origin,
        };
        layer.paint(target, Skia(shape), paint, &mut self.buffers);
    }

    /// Canvas `fillRect()`: nothing at all when a side is infinite or NaN.
    pub fn fill_rect(
        &mut self,
        target: &mut Pixmap,
        rect: Rect,
        paint: &Paint<'_>,
        draw: &Draw<'_>,
    ) {
        if !rect.is_finite() {
            return;
        }
        let mut path = Path::new();
        path.rect(rect.x, rect.y, rect.width, rect.height);
        self.draw(target, &path, FillRule::NonZero, paint, draw);
    }

    /// Canvas `drawImage()`: maps `source`, in image pixels, onto `destination`, in user space.
    /// Both rectangles are normalized; a source reaching past the image is cut back and the
    /// destination with it, and sampling never reads outside the source.
    pub fn draw_pixmap(
        &mut self,
        target: &mut Pixmap,
        image: &Pixmap,
        source: Rect,
        destination: Rect,
        filter: Filter,
        draw: &Draw<'_>,
    ) {
        let Some((source, destination)) = placement(image, source, destination) else {
            return;
        };
        let place = Transform::translation(destination.x, destination.y)
            .pre_scale(
                destination.width / source.width,
                destination.height / source.height,
            )
            .pre_translate(-source.x, -source.y);
        let edge = |start: f64, length: f64, size: u32| {
            let last = i64::from(size) - 1;
            #[allow(
                clippy::cast_possible_truncation,
                reason = "source sides are clamped to the image first"
            )]
            let (low, high) = (start.floor() as i64, (start + length).ceil() as i64 - 1);
            Edge::Clamp {
                low: low.clamp(0, last),
                high: high.clamp(0, last),
            }
        };
        let edges = (
            edge(source.x, source.width, image.width()),
            edge(source.y, source.height, image.height()),
        );
        let Some(shader) = Image::new(image, draw.transform.multiply(place), edges, filter) else {
            return;
        };
        let mut path = Path::new();
        path.rect(
            destination.x,
            destination.y,
            destination.width,
            destination.height,
        );
        self.draw(target, &path, FillRule::NonZero, &Sampled(shader), draw);
    }

    /// Paints a glyph's coverage `map` as [`Painter::fill_alpha`] does, blending a solid color
    /// drawn source-over unclipped as Skia's `blitMask` of an A8 mask blends it.
    pub fn fill_glyph(
        &mut self,
        target: &mut Pixmap,
        map: &AlphaMap,
        offset: (i32, i32),
        paint: &Paint<'_>,
        draw: &Draw<'_>,
    ) {
        let (Composite::SourceOver, Paint::Solid(color), None) = (draw.composite, paint, draw.clip)
        else {
            return self.fill_alpha(target, map, offset, paint, draw);
        };
        if draw.alpha < 1.0 {
            return self.fill_alpha(target, map, offset, paint, draw);
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "0..=255"
        )]
        let byte = |channel: f32| (channel.clamp(0.0, 1.0) * 255.0).round() as u8;
        let color = SkiaColor::new(
            byte(color.red()),
            byte(color.green()),
            byte(color.blue()),
            byte(color.alpha()),
        );
        let region = target.bounds();
        map.rows(offset, region, |x, y, alphas| {
            for (pixel, coverage) in target.row_mut(x, y, alphas.len()).iter_mut().zip(alphas) {
                let [red, green, blue, alpha] =
                    color.blend(pixel.channels(), *coverage, SkiaBlit::Mask);
                *pixel = Premultiplied::new(red, green, blue, alpha).unwrap_or(*pixel);
            }
        });
    }

    /// Paints the coverage of `map`, moved by `offset` device pixels, with `paint`: the
    /// clip, operator and alpha of `draw` apply, its transform and shadow do not.
    pub fn fill_alpha(
        &mut self,
        target: &mut Pixmap,
        map: &AlphaMap,
        offset: (i32, i32),
        paint: &Paint<'_>,
        draw: &Draw<'_>,
    ) {
        let mut region = target.bounds();
        if let Some(clip) = draw.clip {
            region = region.intersect(clip.bounds());
        }
        if region.is_empty() {
            return;
        }
        let alpha = if draw.alpha.is_nan() {
            0.0
        } else {
            draw.alpha.clamp(0.0, 1.0)
        };
        if let (Composite::SourceOver, Paint::Solid(color)) = (draw.composite, paint) {
            let mut sink = SolidOver {
                target,
                color: color.premultiplied(),
                clip: draw.clip,
                alpha,
            };
            map.rows(offset, region, |x, y, alphas| {
                sink.coverage_row(x, y, alphas)
            });
            return;
        }
        let layer = Layer {
            composite: draw.composite,
            clip: draw.clip,
            alpha,
            region,
            dither: self.dither,
            origin: self.origin,
        };
        layer.paint(target, Mapped { map, offset }, paint, &mut self.buffers);
    }

    fn draw<P: Source>(
        &mut self,
        target: &mut Pixmap,
        path: &Path,
        rule: FillRule,
        source: &P,
        draw: &Draw<'_>,
    ) {
        if !draw.transform.is_finite() {
            return;
        }
        let mut region = target.bounds();
        if let Some(clip) = draw.clip {
            region = region.intersect(clip.bounds());
        }
        if region.is_empty() {
            return;
        }
        let alpha = if draw.alpha.is_nan() {
            0.0
        } else {
            draw.alpha.clamp(0.0, 1.0)
        };
        let layer = Layer {
            composite: draw.composite,
            clip: draw.clip,
            alpha,
            region,
            dither: self.dither,
            origin: self.origin,
        };
        if let Some(shadow) = draw.shadow.filter(Shadow::is_visible) {
            self.shadow(target, path, rule, source, draw.transform, shadow, layer);
        }
        let coverage = Shape {
            rasterizer: &mut self.rasterizer,
            path,
            rule,
            transform: draw.transform,
        };
        layer.paint(target, coverage, source, &mut self.buffers);
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "a shadow needs the whole drawing"
    )]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "offsets are clamped first"
    )]
    fn shadow<P: Source>(
        &mut self,
        target: &mut Pixmap,
        path: &Path,
        rule: FillRule,
        source: &P,
        transform: Transform,
        shadow: Shadow,
        layer: Layer<'_>,
    ) {
        let sigma = shadow.sigma();
        let reach = i32::try_from(blur::reach(sigma))
            .unwrap_or(i32::MAX / 4)
            .saturating_add(1);
        let offset = |value: f64| value.round().clamp(-MAX_SHADOW_OFFSET, MAX_SHADOW_OFFSET) as i32;
        let (dx, dy) = (offset(shadow.offset_x), offset(shadow.offset_y));
        let Some(shape) = device_bounds(path, transform) else {
            return;
        };
        let seen = shift(layer.region, -dx, -dy);
        let bounds = grow(shape, reach).intersect(grow(seen, reach));
        if bounds.is_empty() && layer.composite.is_bounded() {
            return;
        }
        self.plane.reset(bounds);
        source.dispatch(Silhouette {
            plane: &mut self.plane,
            rasterizer: &mut self.rasterizer,
            path,
            rule,
            transform,
        });
        self.plane.blur(sigma);
        let color = Paint::Solid(shadow.color);
        layer.paint(
            target,
            Planar {
                plane: &self.plane,
                offset: (dx, dy),
            },
            &color,
            &mut self.buffers,
        );
    }
}

fn grow(rect: IntRect, by: i32) -> IntRect {
    IntRect::new(
        rect.left.saturating_sub(by),
        rect.top.saturating_sub(by),
        rect.right.saturating_add(by),
        rect.bottom.saturating_add(by),
    )
}

fn shift(rect: IntRect, dx: i32, dy: i32) -> IntRect {
    IntRect::new(
        rect.left.saturating_add(dx),
        rect.top.saturating_add(dy),
        rect.right.saturating_add(dx),
        rect.bottom.saturating_add(dy),
    )
}

fn device_bounds(path: &Path, transform: Transform) -> Option<IntRect> {
    path.control_bounds()
        .and_then(|bounds| IntRect::round_out(transform.map_bounds(bounds)))
}

/// Canvas `drawImage()` rectangle rules: normalize, refuse empty sources, clip to the image.
fn placement(image: &Pixmap, source: Rect, destination: Rect) -> Option<(Rect, Rect)> {
    if !source.is_finite() || !destination.is_finite() || image.width() == 0 || image.height() == 0
    {
        return None;
    }
    let (source, destination) = (source.normalized(), destination.normalized());
    if source.width == 0.0 || source.height == 0.0 {
        return None;
    }
    let (scale_x, scale_y) = (
        destination.width / source.width,
        destination.height / source.height,
    );
    let left = source.x.max(0.0);
    let top = source.y.max(0.0);
    let right = (source.x + source.width).min(f64::from(image.width()));
    let bottom = (source.y + source.height).min(f64::from(image.height()));
    if right <= left || bottom <= top {
        return None;
    }
    let clipped = Rect::new(left, top, right - left, bottom - top);
    let placed = Rect::new(
        destination.x + (left - source.x) * scale_x,
        destination.y + (top - source.y) * scale_y,
        clipped.width * scale_x,
        clipped.height * scale_y,
    );
    Some((clipped, placed))
}

/// Something that paints: a Canvas paint, or an image placed by `drawImage()`.
trait Source {
    fn dispatch<V: ShaderVisitor>(&self, visitor: V) -> V::Output;

    fn solid(&self) -> Option<Rgba>;
}

impl Source for Paint<'_> {
    fn dispatch<V: ShaderVisitor>(&self, visitor: V) -> V::Output {
        Paint::dispatch(self, visitor)
    }

    fn solid(&self) -> Option<Rgba> {
        match self {
            Self::Solid(color) => Some(color.premultiplied()),
            _ => None,
        }
    }
}

struct Sampled<'a>(Image<'a>);

impl Source for Sampled<'_> {
    fn dispatch<V: ShaderVisitor>(&self, visitor: V) -> V::Output {
        visitor.visit(&self.0)
    }

    fn solid(&self) -> Option<Rgba> {
        None
    }
}

/// Where coverage comes from: a path to rasterize, or a blurred shadow plane.
trait Coverage {
    fn bounds(&self) -> Option<IntRect>;

    fn emit<K: SpanSink>(self, region: IntRect, sink: &mut K);
}

struct Shape<'a> {
    rasterizer: &'a mut Rasterizer,
    path: &'a Path,
    rule: FillRule,
    transform: Transform,
}

impl Coverage for Shape<'_> {
    fn bounds(&self) -> Option<IntRect> {
        device_bounds(self.path, self.transform)
    }

    fn emit<K: SpanSink>(self, region: IntRect, sink: &mut K) {
        self.rasterizer
            .fill(self.path, self.rule, self.transform, region, sink);
    }
}

struct Mapped<'a> {
    map: &'a AlphaMap,
    offset: (i32, i32),
}

impl Coverage for Mapped<'_> {
    fn bounds(&self) -> Option<IntRect> {
        Some(shift(self.map.bounds(), self.offset.0, self.offset.1))
    }

    fn emit<K: SpanSink>(self, region: IntRect, sink: &mut K) {
        self.map.spans(self.offset, region, sink);
    }
}

struct Planar<'a> {
    plane: &'a Plane,
    offset: (i32, i32),
}

impl Coverage for Planar<'_> {
    fn bounds(&self) -> Option<IntRect> {
        Some(shift(self.plane.bounds, self.offset.0, self.offset.1))
    }

    fn emit<K: SpanSink>(self, region: IntRect, sink: &mut K) {
        self.plane.spans(self.offset, &mut Within { sink, region });
    }
}

struct Skia<'a, 's>(&'a SkiaShape<'s>);

impl Coverage for Skia<'_, '_> {
    fn bounds(&self) -> Option<IntRect> {
        self.0.bounds()
    }

    fn emit<K: SpanSink>(self, region: IntRect, sink: &mut K) {
        self.0.draw(region, sink);
    }
}

/// Blends a solid color into a pixmap the way `SkARGB32_Blitter` does, write by write.
struct SkiaOver<'a> {
    target: &'a mut Pixmap,
    color: SkiaColor,
    pipeline: bool,
}

impl SpanSink for SkiaOver<'_> {
    const BLENDS: bool = true;

    fn span(&mut self, span: Span) {
        self.blit(span, SkiaBlit::Run);
    }

    #[allow(clippy::cast_sign_loss, reason = "the span is cut to the pixmap first")]
    fn blit(&mut self, span: Span, blit: SkiaBlit) {
        let bounds = self.target.bounds();
        if span.y < bounds.top || span.y >= bounds.bottom {
            return;
        }
        let (start, end) = (span.x.max(bounds.left), span.end().min(bounds.right));
        if start >= end {
            return;
        }
        let (color, pipeline) = (self.color, self.pipeline);
        for pixel in self.target.row_mut(start, span.y, (end - start) as usize) {
            let [red, green, blue, alpha] = if pipeline {
                color.blend_pipeline(pixel.channels(), span.coverage)
            } else {
                color.blend(pixel.channels(), span.coverage, blit)
            };
            *pixel = Premultiplied::new(red, green, blue, alpha).unwrap_or(*pixel);
        }
    }
}

/// Cuts spans down to a region.
struct Within<'a, K> {
    sink: &'a mut K,
    region: IntRect,
}

impl<K: SpanSink> SpanSink for Within<'_, K> {
    #[allow(clippy::cast_sign_loss, reason = "the cut span has a positive length")]
    fn span(&mut self, span: Span) {
        if span.y < self.region.top || span.y >= self.region.bottom {
            return;
        }
        let (start, end) = (
            span.x.max(self.region.left),
            span.end().min(self.region.right),
        );
        if start < end {
            self.sink.span(Span {
                x: start,
                len: (end - start) as u32,
                ..span
            });
        }
    }
}

/// The compositing half of a drawing.
#[derive(Clone, Copy)]
struct Layer<'a> {
    composite: Composite,
    clip: Option<&'a Mask>,
    alpha: f32,
    region: IntRect,
    dither: Option<Dither>,
    origin: (i32, i32),
}

/// A shader seen from a pixmap whose top left pixel is `origin` of the shader's space.
struct Shifted<'a, S> {
    shader: &'a S,
    origin: (i32, i32),
}

impl<S: Shader> Shader for Shifted<'_, S> {
    fn shade(&self, x: i32, y: i32, out: &mut [Rgba]) {
        let (dx, dy) = self.origin;
        self.shader
            .shade(x.saturating_add(dx), y.saturating_add(dy), out);
    }

    fn constant(&self) -> Option<Rgba> {
        self.shader.constant()
    }

    fn dithers(&self) -> bool {
        self.shader.dithers()
    }

    fn shade_bytes(&self, x: i32, y: i32, out: &mut [Premultiplied]) -> bool {
        let (dx, dy) = self.origin;
        self.shader
            .shade_bytes(x.saturating_add(dx), y.saturating_add(dy), out)
    }
}

impl Layer<'_> {
    fn paint<C: Coverage, P: Source>(
        self,
        target: &mut Pixmap,
        coverage: C,
        source: &P,
        buffers: &mut Buffers,
    ) {
        let bounded = coverage
            .bounds()
            .map_or(IntRect::EMPTY, |bounds| bounds.intersect(self.region));
        match (self.composite, source.solid()) {
            (Composite::SourceOver, Some(color)) => {
                if !bounded.is_empty() {
                    let mut sink = SolidOver {
                        target,
                        color,
                        clip: self.clip,
                        alpha: self.alpha,
                    };
                    coverage.emit(bounded, &mut sink);
                }
            }
            (Composite::DestinationOut, Some(color)) => {
                if !bounded.is_empty() {
                    let mut sink = SolidOut {
                        target,
                        color,
                        clip: self.clip,
                        alpha: self.alpha,
                    };
                    coverage.emit(bounded, &mut sink);
                }
            }
            (Composite::SourceOver, None) => {
                source.dispatch(Over {
                    layer: self,
                    target,
                    coverage,
                    buffers,
                    bounded,
                });
            }
            _ => source.dispatch(Shading {
                layer: self,
                target,
                coverage,
                buffers,
                bounded,
            }),
        }
    }
}

struct Shading<'a, 'l, C> {
    layer: Layer<'l>,
    target: &'a mut Pixmap,
    coverage: C,
    buffers: &'a mut Buffers,
    bounded: IntRect,
}

/// Source-over with a shader, in integer math on shaded bytes.
struct Over<'a, 'l, C> {
    layer: Layer<'l>,
    target: &'a mut Pixmap,
    coverage: C,
    buffers: &'a mut Buffers,
    bounded: IntRect,
}

impl<C: Coverage> ShaderVisitor for Over<'_, '_, C> {
    type Output = ();

    fn visit<S: Shader>(self, shader: &S) {
        let Self {
            layer,
            target,
            coverage,
            buffers,
            bounded,
        } = self;
        if bounded.is_empty() {
            return;
        }
        let shader = &Shifted {
            shader,
            origin: layer.origin,
        };
        if let Some(dither) = layer.dither.filter(|_| shader.dithers()) {
            let mut sink = DitheredOver {
                target,
                shader,
                clip: layer.clip,
                alpha: layer.alpha,
                dither,
                colors: &mut buffers.colors,
            };
            coverage.emit(bounded, &mut sink);
            return;
        }
        let mut sink = ShadedOver {
            target,
            shader,
            clip: layer.clip,
            alpha: layer.alpha,
            bytes: &mut buffers.bytes,
            colors: &mut buffers.colors,
        };
        coverage.emit(bounded, &mut sink);
    }
}

impl<C: Coverage> ShaderVisitor for Shading<'_, '_, C> {
    type Output = ();

    fn visit<S: Shader>(self, shader: &S) {
        let composite = self.layer.composite;
        composite.dispatch(Blending {
            shading: self,
            shader,
        });
    }
}

struct Blending<'a, 'l, 's, C, S> {
    shading: Shading<'a, 'l, C>,
    shader: &'s S,
}

impl<C: Coverage, S: Shader> BlendVisitor for Blending<'_, '_, '_, C, S> {
    type Output = ();

    fn visit<B: Blend>(self) {
        let Shading {
            layer,
            target,
            coverage,
            buffers,
            bounded,
        } = self.shading;
        let colors = &mut buffers.colors;
        let shader = &Shifted {
            shader: self.shader,
            origin: layer.origin,
        };
        let mut compositor = Compositor::<Shifted<'_, S>, B> {
            target,
            shader,
            clip: layer.clip,
            alpha: layer.alpha,
            colors,
            blend: PhantomData,
        };
        if B::BOUNDED {
            if !bounded.is_empty() {
                coverage.emit(bounded, &mut compositor);
            }
        } else {
            let mut gaps = Gaps::new(&mut compositor, layer.region);
            coverage.emit(layer.region, &mut gaps);
            gaps.finish();
        }
    }
}

/// Renders a drawing's alpha, coverage times paint alpha, into the shadow plane.
struct Silhouette<'a> {
    plane: &'a mut Plane,
    rasterizer: &'a mut Rasterizer,
    path: &'a Path,
    rule: FillRule,
    transform: Transform,
}

impl ShaderVisitor for Silhouette<'_> {
    type Output = ();

    fn visit<S: Shader>(self, shader: &S) {
        let bounds = self.plane.bounds;
        let mut colors = Vec::new();
        let mut sink = Alpha {
            plane: self.plane,
            shader,
            colors: &mut colors,
        };
        self.rasterizer
            .fill(self.path, self.rule, self.transform, bounds, &mut sink);
    }
}

struct Alpha<'a, S> {
    plane: &'a mut Plane,
    shader: &'a S,
    colors: &'a mut Vec<Rgba>,
}

impl<S: Shader> SpanSink for Alpha<'_, S> {
    fn span(&mut self, span: Span) {
        let coverage = f32::from(span.coverage) / 255.0;
        let row = self.plane.row_mut(span);
        if let Some(color) = self.shader.constant() {
            row.fill(crate::render::web::vector::color::byte(color[3] * coverage));
            return;
        }
        self.colors.resize(row.len(), [0.0; 4]);
        self.shader.shade(span.x, span.y, self.colors);
        for (alpha, color) in row.iter_mut().zip(self.colors.iter()) {
            *alpha = crate::render::web::vector::color::byte(color[3] * coverage);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_normalizes_and_clips_in_proportion() {
        let image = Pixmap::new(10, 10).expect("an image");
        let (source, destination) = placement(
            &image,
            Rect::new(-5.0, 0.0, 10.0, 10.0),
            Rect::new(0.0, 0.0, 20.0, 20.0),
        )
        .expect("visible");
        assert_eq!(source, Rect::new(0.0, 0.0, 5.0, 10.0));
        assert_eq!(destination, Rect::new(10.0, 0.0, 10.0, 20.0));
        let flipped = placement(
            &image,
            Rect::new(10.0, 10.0, -10.0, -10.0),
            Rect::new(5.0, 5.0, -5.0, -5.0),
        );
        assert_eq!(
            flipped,
            Some((
                Rect::new(0.0, 0.0, 10.0, 10.0),
                Rect::new(0.0, 0.0, 5.0, 5.0)
            ))
        );
        assert_eq!(
            placement(
                &image,
                Rect::new(0.0, 0.0, 0.0, 5.0),
                Rect::new(0.0, 0.0, 5.0, 5.0)
            ),
            None
        );
        assert_eq!(
            placement(
                &image,
                Rect::new(20.0, 0.0, 5.0, 5.0),
                Rect::new(0.0, 0.0, 5.0, 5.0)
            ),
            None
        );
    }

    #[test]
    fn spans_are_cut_to_the_region() {
        let mut spans = Vec::new();
        let mut collect = |span: Span| spans.push(span);
        let mut within = Within {
            sink: &mut collect,
            region: IntRect::new(2, 0, 6, 2),
        };
        within.span(Span {
            x: 0,
            y: 1,
            len: 10,
            coverage: 7,
        });
        within.span(Span {
            x: 0,
            y: 2,
            len: 10,
            coverage: 7,
        });
        within.span(Span {
            x: 7,
            y: 0,
            len: 3,
            coverage: 7,
        });
        assert_eq!(
            spans,
            [Span {
                x: 2,
                y: 1,
                len: 4,
                coverage: 7
            }]
        );
    }

    #[test]
    fn shadow_offsets_shift_the_seen_region() {
        assert_eq!(
            shift(IntRect::new(0, 0, 4, 4), 2, -1),
            IntRect::new(2, -1, 6, 3)
        );
        assert_eq!(
            grow(IntRect::new(0, 0, 4, 4), 3),
            IntRect::new(-3, -3, 7, 7)
        );
        assert_eq!(
            grow(IntRect::new(i32::MIN, 0, i32::MAX, 1), 3),
            IntRect::new(i32::MIN, -3, i32::MAX, 4)
        );
    }
}
