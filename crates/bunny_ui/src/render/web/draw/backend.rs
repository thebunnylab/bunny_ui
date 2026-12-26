//! How it is drawn: backends that execute sealed streams into pixels. The CPU executor is the
//! reference every other backend must match byte for byte.

use crate::render::web::draw::area::Area;
use crate::render::web::draw::canvas::{Canvas, Texels};
use crate::render::web::draw::color::opacity_byte;
use crate::render::web::draw::command::{
    Command, GradientTile, Masks, Project, Sampling, Stream, Surface, Warp,
};
use crate::render::web::draw::filters::{filter_layer, painted_bounds};
use crate::render::web::draw::gradient::{gradient_premultiplied, gradient_window};
use crate::render::web::draw::lowered::{Lowered, lower};
use crate::render::web::draw::pixmap::Pixmap;
use crate::render::web::draw::plane::Plane;
use crate::render::web::draw::shade::{self, Keeping};
use crate::render::web::draw::warp::Matrix;

/// How far past the inked texels of a transformed group, in texels and then in device pixels,
/// its samples are taken: farther, every texel a sample weighs is clear.
const INKED_MARGIN: f64 = 2.0;

/// Draws sealed streams into pixels.
pub trait Backend {
    fn execute(&mut self, stream: &Stream) -> Pixmap;
}

/// The CPU executor: Skia's software raster, ported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cpu {
    keeping: Keeping,
}

impl Cpu {
    /// Shadow masks blurred once are kept for later tiles and frames.
    pub const fn shared() -> Self {
        Self {
            keeping: Keeping::Shared,
        }
    }

    /// Every shadow blurred where it is drawn.
    pub const fn alone() -> Self {
        Self {
            keeping: Keeping::Alone,
        }
    }

    fn canvas(surface: Surface) -> Canvas {
        match surface {
            Surface::Plain { width, height } => Canvas::new(width, height),
            Surface::Page {
                width,
                height,
                tiles,
            } => Canvas::page(width, height, tiles),
            Surface::Window {
                window,
                layer,
                tiles,
            } => Canvas::page_window(window, layer, tiles),
            Surface::Cropped { window } => Canvas::cropped(window),
        }
    }

    fn draw(self, stream: &Stream) -> Pixmap {
        let mut canvas = Self::canvas(stream.surface());
        for command in stream.commands() {
            self.run(&mut canvas, command);
        }
        canvas.finish()
    }

    pub(super) fn run(self, canvas: &mut Canvas, command: &Command) {
        match command {
            Command::PushClip(area) => canvas.push_clip(*area),
            Command::PushRoundedClip(shape) => canvas.push_rounded_clip(*shape),
            Command::PushPolygonClip(shape) => canvas.push_polygon_clip(shape.clone()),
            Command::PushAntialiasedClip(area) => canvas.push_antialiased_clip(*area),
            Command::PushPathClip(path) => canvas.push_path_clip(path),
            Command::PushAliasedClip(points) => canvas.push_aliased_clip(points),
            Command::PopClip => canvas.pop_clip(),
            Command::PushLayer => canvas.push_layer(None),
            Command::PushBoundedLayer(bound) => canvas.push_layer(Some(*bound)),
            Command::EnterTiles(layer) => canvas.enter_tiles(*layer),
            Command::LeaveTiles => canvas.leave_tiles(),
            Command::PopLayer(opacity) => canvas.pop_layer(opacity_byte(*opacity)),
            Command::PopMasked(masks) => self.pop_masked(canvas, masks),
            Command::Fill { area, color } => canvas.fill(*area, *color),
            Command::FillRounded { shape, color } => canvas.fill_rounded(*shape, *color),
            Command::FillRing {
                outer,
                inner,
                colors,
                widths,
            } => {
                canvas.fill_ring(*outer, *inner, *colors, *widths);
            }
            Command::FillRingThrough {
                outer,
                inner,
                color,
                widths,
                matrix,
            } => canvas.fill_ring_through((*outer, *inner), *color, *widths, *matrix),
            Command::FillPolygon { points, color } => canvas.fill_polygon(points, *color),
            Command::Figure { figure, color } => canvas.draw_figure(figure, *color),
            Command::Lay {
                pixels,
                left,
                top,
                opacity,
            } => {
                canvas.lay_pixels(pixels, (*left, *top), *opacity);
            }
            Command::Frame {
                area,
                width,
                color,
                sides,
            } => {
                if !canvas.frame(*area, *width, *color) {
                    for side in sides.iter() {
                        canvas.fill(*side, *color);
                    }
                }
            }
            Command::Glyph {
                mask,
                left,
                top,
                color,
            } => {
                canvas.draw_mask(mask, *left, *top, *color);
            }
            Command::Pixels {
                image,
                left,
                top,
                alpha,
            } => {
                canvas.draw_pixels(image, *left, *top, *alpha);
            }
            Command::Image {
                image,
                area,
                sampling: Sampling::Mipmap(tiling),
            } => {
                canvas.draw_image(image, *area, *tiling);
            }
            Command::Image {
                image,
                area,
                sampling: Sampling::Cut(tiling, source),
            } => {
                canvas.draw_cut_image(image, *source, *area, *tiling);
            }
            Command::Image {
                image,
                area,
                sampling: Sampling::Placed(tiling),
            } => {
                canvas.draw_placed_image(image, *area, *tiling);
            }
            Command::Image {
                image,
                area,
                sampling: Sampling::Smooth,
            } => {
                canvas.draw_smooth(image, *area);
            }
            Command::Part {
                part,
                area,
                sampling,
            } => canvas.draw_part(part, *area, *sampling),
            Command::Planes { .. } => {}
            Command::Gradient(tile) => gradient(canvas, tile),
            Command::Shadow(shadow) => shade::draw(canvas, shadow, self.keeping),
            Command::BlurLayer { area, sigma } => canvas.blur_layer(*area, *sigma),
            Command::FilterLayer(chain) => {
                let clip = canvas.clip();
                canvas.premultiplied(|bitmap| filter_layer(bitmap, clip, chain));
            }
            Command::Backdrop { area, chain } => canvas.backdrop(*area, chain),
            Command::Warp(warp) => Self::warp(canvas, warp, self.draw(&warp.stream)),
            Command::Project(project) => Self::project(canvas, project, self.draw(&project.stream)),
        }
    }

    fn pop_masked(self, canvas: &mut Canvas, masks: &Masks) {
        let [left, top, width, height] = masks.window;
        let mut plane = Plane::new(left, top, width, height);
        for (stream, luminance) in &masks.layers {
            plane.add_under(&self.draw(stream), *luminance);
        }
        canvas.pop_layer_masked(&plane);
    }

    pub(super) fn warp(canvas: &mut Canvas, warp: &Warp, pixels: Pixmap) {
        let held = warp.stream.surface().area();
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "whole pixels"
        )]
        let origin = (held.left as u32, held.top as u32);
        let Some(inked) = painted_bounds((&pixels, origin), held) else {
            return;
        };
        let image = Texels {
            pixels: &pixels,
            origin,
            size: warp.size,
        };
        let (left, top) = warp.origin;
        let resolution = warp.resolution;
        let local = Area {
            left,
            top,
            right: left + f64::from(warp.size.0) / resolution,
            bottom: top + f64::from(warp.size.1) / resolution,
        };
        let device = Matrix::scaling(warp.scale).then(warp.page);
        let reach = device.bounds(Area {
            left: left + (inked.left - INKED_MARGIN) / resolution,
            top: top + (inked.top - INKED_MARGIN) / resolution,
            right: left + (inked.right + INKED_MARGIN) / resolution,
            bottom: top + (inked.bottom + INKED_MARGIN) / resolution,
        });
        let reach = Area {
            left: reach.left - INKED_MARGIN,
            top: reach.top - INKED_MARGIN,
            right: reach.right + INKED_MARGIN,
            bottom: reach.bottom + INKED_MARGIN,
        };
        let area = device.bounds(local);
        let inverse = warp.inverse;
        let source = |x: f64, y: f64| {
            let (u, v) = inverse.apply(x, y);
            (
                (u - left).mul_add(resolution, -0.5),
                (v - top).mul_add(resolution, -0.5),
            )
        };
        if inverse.is_straight() {
            canvas.draw_scaled(image, (area, reach), source);
        } else {
            canvas.draw_warped(image, (area, reach), source);
        }
    }

    pub(super) fn project(canvas: &mut Canvas, project: &Project, image: Pixmap) {
        let (left, top) = project.origin;
        let (resolution, scale, inverse) = (project.resolution, project.scale, project.inverse);
        canvas.draw_warped(
            Texels::whole(&image),
            (project.area, project.area),
            |x, y| {
                inverse
                    .apply(x / scale, y / scale)
                    .map_or((-2.0, -2.0), |(u, v)| {
                        (
                            (u - left).mul_add(resolution, -0.5),
                            (v - top).mul_add(resolution, -0.5),
                        )
                    })
            },
        );
    }
}

fn gradient(canvas: &mut Canvas, tile: &GradientTile) {
    let windows = (tile.tile, tile.window);
    let window = tile.window;
    let whole = [window.left, window.top, window.right, window.bottom]
        .into_iter()
        .all(|side| side.fract() == 0.0 && side >= 0.0);
    if tile.ramp.is_opaque() && whole {
        let paint = (tile.dither, None);
        let Some(pixels) = gradient_premultiplied(&tile.ramp, windows, tile.scale, paint) else {
            return;
        };
        if pixels
            .iter()
            .all(|pixel| pixel[3] == 0 || pixel[3] == u8::MAX)
        {
            canvas.push_clip(tile.tile);
            canvas.put_opaque(&pixels, window);
            canvas.pop_clip();
            return;
        }
    }
    let backdrop = if tile.ramp.is_opaque() {
        None
    } else {
        canvas.backdrop_window(tile.window)
    };
    if let Some(backdrop) = backdrop {
        let paint = (tile.dither, Some(backdrop.as_slice()));
        if let Some(pixels) = gradient_premultiplied(&tile.ramp, windows, tile.scale, paint) {
            canvas.push_clip(tile.tile);
            canvas.put_back(&pixels, tile.window);
            canvas.pop_clip();
        }
        return;
    }
    if let Some(pixels) = gradient_window(&tile.ramp, windows, tile.scale, (tile.dither, None)) {
        canvas.push_clip(tile.tile);
        canvas.draw_smooth(&pixels, tile.window);
        canvas.pop_clip();
    }
}

impl Backend for Cpu {
    fn execute(&mut self, stream: &Stream) -> Pixmap {
        self.draw(stream)
    }
}

impl Cpu {
    /// Draws a lowered stream: the bytes its sealed stream draws.
    pub fn draw_lowered(self, lowered: &Lowered) -> Pixmap {
        let mut canvas = Self::canvas(lowered.surface());
        for op in lowered.ops() {
            canvas.apply(op);
        }
        if lowered.raw {
            canvas.into_raw()
        } else {
            canvas.finish()
        }
    }
}

/// The CPU executor over lowered streams: each stream lowered to integers and drawn from
/// them, or drawn as it is when a primitive keeps it on the CPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lowering {
    cpu: Cpu,
}

impl Lowering {
    pub const fn new(cpu: Cpu) -> Self {
        Self { cpu }
    }
}

impl Backend for Lowering {
    fn execute(&mut self, stream: &Stream) -> Pixmap {
        match lower(stream) {
            Ok(lowered) => self.cpu.draw_lowered(&lowered),
            Err(_) => self.cpu.draw(stream),
        }
    }
}

/// Where two backends part over the same stream: its index, and the first pixel whose bytes
/// differ, or `None` when the sizes differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mismatch {
    pub stream: usize,
    pub pixel: Option<(u32, u32)>,
}

/// Runs `reference` and `candidate` over every stream and finds the first where their bytes
/// differ.
pub fn compare<A: Backend, B: Backend>(
    reference: &mut A,
    candidate: &mut B,
    streams: &[Stream],
) -> Result<(), Mismatch> {
    for (index, stream) in streams.iter().enumerate() {
        difference(&reference.execute(stream), &candidate.execute(stream)).map_err(|pixel| {
            Mismatch {
                stream: index,
                pixel,
            }
        })?;
    }
    Ok(())
}

/// Where two pictures part: the first pixel whose bytes differ, or `None` when their sizes
/// differ.
pub(crate) fn difference(expected: &Pixmap, drawn: &Pixmap) -> Result<(), Option<(u32, u32)>> {
    if (expected.width, expected.height) != (drawn.width, drawn.height) {
        return Err(None);
    }
    let Some(at) = expected
        .pixels
        .iter()
        .zip(&drawn.pixels)
        .position(|(a, b)| a != b)
    else {
        return Ok(());
    };
    let width = expected.width.max(1) as usize;
    let (x, y) = (at % width, at / width);
    Err(u32::try_from(x).ok().zip(u32::try_from(y).ok()))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::render::web::vector::{ChromeTiles, FillRule, SkiaFigure, SkiaPath, SkiaPoint, SkiaVerb};

    use super::*;
    use crate::render::web::draw::color::Rgba;
    use crate::render::web::draw::command::Recorder;

    const INK: Rgba = Rgba {
        r: 20,
        g: 90,
        b: 200,
        a: 170,
    };
    const POINTS: [(f64, f64); 4] = [
        (230.5, 20.25),
        (290.75, 60.5),
        (250.25, 280.0),
        (200.0, 90.5),
    ];

    fn area(left: f64, top: f64, right: f64, bottom: f64) -> Area {
        Area {
            left,
            top,
            right,
            bottom,
        }
    }

    /// The bytes `tile` leaves over a backdrop through [`gradient`], and through the route an
    /// opaque gradient took before: its straight pixels laid by `draw_smooth`.
    fn gradient_routes(tile: &GradientTile) -> (Pixmap, Pixmap) {
        let backdrop = |canvas: &mut Canvas| {
            canvas.fill(area(0.0, 0.0, 40.0, 30.0), Rgba::opaque(200, 40, 90));
        };
        let mut new = Canvas::new(40, 30);
        backdrop(&mut new);
        gradient(&mut new, tile);
        let mut old = Canvas::new(40, 30);
        backdrop(&mut old);
        let windows = (tile.tile, tile.window);
        if let Some(pixels) = gradient_window(&tile.ramp, windows, tile.scale, (tile.dither, None))
        {
            old.push_clip(tile.tile);
            old.draw_smooth(&pixels, tile.window);
            old.pop_clip();
        }
        (new.finish(), old.finish())
    }

    #[test]
    fn opaque_gradients_that_paint_nothing_leave_the_backdrop_as_before() {
        use crate::render::web::draw::gradient::{Ramp, Shading};
        use crate::render::web::vector::{Dither, Spread};
        let stops = vec![
            (0.0, Rgba::opaque(10, 20, 30)),
            (1.0, Rgba::opaque(240, 200, 10)),
        ];
        let ramp = |shading, stops: &Vec<(f64, Rgba)>| Ramp {
            shading,
            stops: stops.clone(),
            spread: Spread::Pad,
        };
        let linear = Shading::Linear {
            start: (0.0, 0.0),
            end: (30.0, 0.0),
        };
        let cases = [
            ("no stops", ramp(linear, &Vec::new()), 1.0),
            (
                "start at end",
                ramp(
                    Shading::Linear {
                        start: (5.0, 5.0),
                        end: (5.0, 5.0),
                    },
                    &stops,
                ),
                1.0,
            ),
            (
                "inner circle the whole circle",
                ramp(
                    Shading::Radial {
                        center: (15.0, 12.0),
                        radii: (10.0, 10.0),
                        inner: 1.0,
                    },
                    &stops,
                ),
                1.0,
            ),
            ("scale zero", ramp(linear, &stops), 0.0),
            (
                "radial inside its window",
                ramp(
                    Shading::Radial {
                        center: (15.0, 12.0),
                        radii: (10.0, 10.0),
                        inner: 0.0,
                    },
                    &stops,
                ),
                1.0,
            ),
        ];
        let mut differing = Vec::new();
        for (name, ramp, scale) in cases {
            let tile = GradientTile {
                ramp: Arc::new(ramp),
                tile: area(2.0, 3.0, 34.0, 27.0),
                window: area(2.0, 3.0, 34.0, 27.0),
                scale,
                dither: Some(Dither::at((0, 0))),
            };
            let (new, old) = gradient_routes(&tile);
            if new != old {
                differing.push(name);
            }
        }
        assert!(
            differing.is_empty(),
            "bytes differ from the old route: {differing:?}"
        );
    }

    fn drawn(surface: Surface, commands: Vec<Command>) -> Pixmap {
        let mut recorder = Recorder::new(surface);
        recorder.push(Command::Fill {
            area: area(0.0, 0.0, 600.0, 300.0),
            color: Rgba::WHITE,
        });
        for command in commands {
            recorder.push(command);
        }
        Cpu::alone().execute(&recorder.finish())
    }

    #[test]
    fn figures_draw_as_skia_draws_the_shapes_they_record_in_every_tile() {
        let mut path = SkiaPath::new(FillRule::NonZero);
        #[allow(
            clippy::cast_possible_truncation,
            reason = "Skia draws in single precision"
        )]
        for (index, &(x, y)) in POINTS.iter().enumerate() {
            let point = SkiaPoint::new(x as f32, y as f32);
            path.push(if index == 0 {
                SkiaVerb::Move(point)
            } else {
                SkiaVerb::Line(point)
            });
        }
        path.push(SkiaVerb::Close);
        path.resolve_convexity();
        let figure = Arc::new(SkiaFigure::Path(path));
        let page = Surface::Page {
            width: 600,
            height: 300,
            tiles: ChromeTiles::SOFTWARE,
        };
        let polygon = Command::FillPolygon {
            points: Arc::from(POINTS.as_slice()),
            color: INK,
        };
        let expected = drawn(page, vec![polygon]);
        let figured = Command::Figure {
            figure: Arc::clone(&figure),
            color: INK,
        };
        assert_eq!(difference(&drawn(page, vec![figured]), &expected), Ok(()));
        let mut recorder = Recorder::new(page);
        recorder.push(Command::Figure { figure, color: INK });
        let mut lowered = Lowering::new(Cpu::alone());
        assert_eq!(
            compare(&mut Cpu::alone(), &mut lowered, &[recorder.finish()]),
            Ok(())
        );
    }

    #[test]
    fn an_anti_aliased_rect_clip_cuts_figures_as_skia_clips_a_rect_with_anti_aliasing() {
        let page = Surface::Page {
            width: 600,
            height: 300,
            tiles: ChromeTiles::SOFTWARE,
        };
        let square = SkiaPath::rect(10.3, 10.6, 30.7, 30.2, 0);
        let figure = Arc::new(SkiaFigure::Path(square));
        let clipped = |clip: Command| {
            vec![
                clip,
                Command::Figure {
                    figure: Arc::clone(&figure),
                    color: INK,
                },
                Command::PopClip,
            ]
        };
        // Sides within an eighth of a pixel of whole ones clip as their rounded pixels do.
        let nearly = drawn(
            page,
            clipped(Command::PushAntialiasedClip(area(12.1, 13.9, 27.05, 25.0))),
        );
        let whole = drawn(
            page,
            clipped(Command::PushClip(area(12.0, 14.0, 27.0, 25.0))),
        );
        assert_eq!(difference(&whole, &nearly), Ok(()));
        // Other sides cover their edge pixels in part, the inside in full.
        let soft = drawn(
            page,
            clipped(Command::PushAntialiasedClip(area(12.5, 13.25, 27.0, 25.0))),
        );
        let covered = |x: u32, y: u32| soft.pixel(x, y).map(|pixel| pixel.r);
        let inked = whole
            .pixel(20, 20)
            .map(|pixel| pixel.r)
            .expect("inside the page");
        assert_eq!(covered(20, 20), Some(inked));
        assert_eq!(covered(11, 20), Some(255));
        let edge = covered(12, 20).expect("inside the page");
        assert!(edge > inked && edge < 255, "{edge}");
        let top = covered(20, 13).expect("inside the page");
        assert!(top > inked && top < 255, "{top}");
        let mut recorder = Recorder::new(page);
        for command in clipped(Command::PushAntialiasedClip(area(12.5, 13.25, 27.0, 25.0))) {
            recorder.push(command);
        }
        let mut lowered = Lowering::new(Cpu::alone());
        assert_eq!(
            compare(&mut Cpu::alone(), &mut lowered, &[recorder.finish()]),
            Ok(())
        );
    }

    #[test]
    fn a_path_clip_cuts_figures_to_the_coverage_skia_gives_the_path() {
        let page = Surface::Page {
            width: 600,
            height: 300,
            tiles: ChromeTiles::SOFTWARE,
        };
        let square = SkiaPath::rect(10.3, 10.6, 30.7, 30.2, 0);
        let figure = Arc::new(SkiaFigure::Path(square));
        let clipped = |clip: Command| {
            vec![
                clip,
                Command::Figure {
                    figure: Arc::clone(&figure),
                    color: INK,
                },
                Command::PopClip,
            ]
        };
        // A rect's path clips as the anti-aliased rect clip does.
        let rect = SkiaPath::rect(12.5, 13.25, 27.0, 25.0, 0);
        let by_path = drawn(page, clipped(Command::PushPathClip(Arc::new(rect))));
        let by_rect = drawn(
            page,
            clipped(Command::PushAntialiasedClip(area(12.5, 13.25, 27.0, 25.0))),
        );
        assert_eq!(difference(&by_rect, &by_path), Ok(()));
        // An oval keeps the inside and drops the corners.
        let oval = Arc::new(SkiaPath::oval(11.2, 11.7, 29.4, 28.9, 1));
        let round = drawn(page, clipped(Command::PushPathClip(Arc::clone(&oval))));
        let red = |x: u32, y: u32| round.pixel(x, y).map(|pixel| pixel.r);
        let inked = by_rect
            .pixel(20, 20)
            .map(|pixel| pixel.r)
            .expect("inside the page");
        assert_eq!(red(20, 20), Some(inked));
        assert_eq!(red(12, 12), Some(255));
        let edge = red(11, 20).expect("inside the page");
        assert!(edge > inked && edge < 255, "{edge}");
        // A polygon clipped without anti-aliasing keeps each pixel whole or drops it.
        let diamond: Arc<[SkiaPoint]> = Arc::from([
            SkiaPoint::new(20.3, 10.8),
            SkiaPoint::new(29.6, 20.1),
            SkiaPoint::new(20.3, 29.4),
            SkiaPoint::new(11.0, 20.1),
        ]);
        let hard = drawn(page, clipped(Command::PushAliasedClip(diamond)));
        let reds: Vec<u8> = (8..34)
            .flat_map(|y| (8..34).map(move |x| (x, y)))
            .filter_map(|(x, y)| hard.pixel(x, y).map(|pixel| pixel.r))
            .collect();
        assert!(
            reds.iter().all(|&red| red == inked || red == 255),
            "{reds:?}"
        );
        assert!(reds.contains(&inked) && reds.contains(&255));
        let mut recorder = Recorder::new(page);
        for command in clipped(Command::PushPathClip(oval)) {
            recorder.push(command);
        }
        let mut lowered = Lowering::new(Cpu::alone());
        assert_eq!(
            compare(&mut Cpu::alone(), &mut lowered, &[recorder.finish()]),
            Ok(())
        );
    }

    #[test]
    fn a_figure_in_a_composited_layer_is_drawn_in_the_layer_tiles() {
        let mut path = SkiaPath::new(FillRule::NonZero);
        for (index, (x, y)) in [
            (240.3, 610.2),
            (271.7, 618.9),
            (262.1, 641.6),
            (236.4, 633.3),
        ]
        .into_iter()
        .enumerate()
        {
            let point = SkiaPoint::new(x, y);
            path.push(if index == 0 {
                SkiaVerb::Move(point)
            } else {
                SkiaVerb::Line(point)
            });
        }
        path.push(SkiaVerb::Close);
        path.resolve_convexity();
        let figure = SkiaFigure::Path(path);
        let layer = crate::render::web::vector::IntRect::new(230, 600, 924, 648);
        let in_page = |tiles: bool| {
            let mut commands = vec![Command::Fill {
                area: area(0.0, 0.0, 992.0, 900.0),
                color: Rgba::WHITE,
            }];
            if tiles {
                commands.push(Command::EnterTiles(layer));
            }
            commands.push(Command::Figure {
                figure: Arc::new(figure.clone()),
                color: INK,
            });
            drawn(
                Surface::Page {
                    width: 992,
                    height: 900,
                    tiles: ChromeTiles::SOFTWARE,
                },
                commands,
            )
        };
        let alone = drawn(
            Surface::Page {
                width: 694,
                height: 48,
                tiles: ChromeTiles::SOFTWARE,
            },
            vec![
                Command::Fill {
                    area: area(0.0, 0.0, 694.0, 48.0),
                    color: Rgba::WHITE,
                },
                Command::Figure {
                    figure: Arc::new(figure.moved(-230.0, -600.0)),
                    color: INK,
                },
            ],
        );
        let same = |page: &Pixmap| {
            (0..48).all(|y| (0..694).all(|x| page.pixel(x + 230, y + 600) == alone.pixel(x, y)))
        };
        assert!(same(&in_page(true)));
        assert!(!same(&in_page(false)));
    }

    #[test]
    fn laid_pixels_land_as_the_layer_that_holds_them() {
        let red = Rgba::opaque(200, 30, 0);
        let fills = vec![
            Command::Fill {
                area: area(10.0, 12.0, 300.0, 140.0),
                color: INK,
            },
            Command::Fill {
                area: area(100.0, 40.0, 420.0, 260.0),
                color: red,
            },
        ];
        let page = Surface::Page {
            width: 600,
            height: 300,
            tiles: ChromeTiles::SOFTWARE,
        };
        let mut layered = vec![Command::PushLayer];
        layered.extend(fills);
        layered.push(Command::PopLayer(0.6));
        let expected = drawn(page, layered);
        let ink = crate::render::web::draw::color::blit_solid(Rgba::TRANSPARENT, INK, 255);
        let mut pixels = Pixmap::new(420, 260);
        for y in 0..260_usize {
            for x in 0..420_usize {
                let color = if (100..420).contains(&x) && y >= 40 {
                    red
                } else if (10..300).contains(&x) && (12..140).contains(&y) {
                    ink
                } else {
                    continue;
                };
                pixels.pixels[y * 420 + x] = color;
            }
        }
        let lay = Command::Lay {
            pixels: Arc::new(pixels),
            left: 0,
            top: 0,
            opacity: 153,
        };
        assert_eq!(difference(&drawn(page, vec![lay]), &expected), Ok(()));
    }
}
