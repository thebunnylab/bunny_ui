//! Web streams drawn by Metal as Chrome's GPU raster draws them (Skia Graphite over Metal), for
//! an app that asks for it: fills on whole pixels, glyph masks and pictures, blended by the GPU
//! in float. A stream holding anything else is left to the CPU, whole. The device and queue are
//! the process's one ([`super::channel`]); the pipeline and the device are let go of once nothing
//! has drawn for [`IDLE`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bunny_ui::render::web::{Command, Coverage, Pixmap, Rgba, Sampling, Stream, Surface as Drawn};

use super::channel::{self, Channel};
use super::*;
use crate::layers::Surface;

/// How long the pipeline and the device stay after the last draw.
const IDLE: Duration = Duration::from_secs(2);

/// The widest glyph atlas a draw packs its masks into, and the tallest.
const ATLAS_WIDTH: u32 = 1024;
const ATLAS_HEIGHT: u32 = 4096;

const PIXEL_FORMAT_R8: u64 = 10;
const FILTER_LINEAR: u64 = 1;
const MIP_FILTER_LINEAR: u64 = 2;
const ADDRESS_CLAMP_TO_EDGE: u64 = 0;

const KIND_SOLID: u32 = 0;
const KIND_MASK: u32 = 1;
const KIND_TEXELS: u32 = 2;
const KIND_SAMPLED: u32 = 3;
/// A blurred shape: `uv` its rect, inset by three sigmas (or grown by its nine-patch's reach),
/// `pad` 1 and one over six sigmas (or 2 and the nine-patch's edge).
const KIND_BLUR: u32 = 4;
/// One pass of a nine-patch's blur over the layer under it: `uv` the step of its taps, `pad`
/// how many they are and where they start; a step of nothing is a square of weights.
const KIND_TAPS: u32 = 5;

/// A shape's paint: its color, or a picture sampled through its local coordinates.
const PAINT_COLOR: u32 = 0;
const PAINT_PICTURE: u32 = 1;
const PAINT_GRADIENT: u32 = 2;
/// The height of the tiles Chrome's GPU raster draws a layer in, a one-pixel border included;
/// the dither table restarts at each (columns are as wide as the layers here).
const GPU_TILE_ROWS: i32 = 256;
/// The most stops Graphite's gradient shaders hold in their uniforms.
const RAMP_STOPS: usize = 8;

/// A picture index that names a layer of the plan instead.
const LAYER_BIT: u32 = 1 << 31;

/// How far a side may lie from a whole pixel and still be drawn as on it, as Graphite's
/// `Shape::kDefaultPixelTolerance` lets it.
const PIXEL_TOLERANCE: f64 = 0.0039;

/// Graphite's center weights: a solid interior, a stroke's hollow one, and a stroke whose
/// insets cross.
const SOLID_INTERIOR: f32 = 1.0;
const STROKE_INTERIOR: f32 = 0.0;
const FILLED_STROKE_INTERIOR: f32 = -1.0;
/// The local AA radius that asks the vertex shader to work out insets that cross.
const COMPLEX_AA_INSETS: f32 = -1.0;

#[allow(clashing_extern_declarations)]
#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    #[link_name = "objc_msgSend"]
    fn msg_id_id_id_u64(obj: Id, sel: Sel, a: Id, b: Id, c: u64) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_ptr_u64_u64(obj: Id, sel: Sel, a: *const c_void, b: u64, c: u64) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_draw_indexed(obj: Id, sel: Sel, kind: u64, count: u64, index_type: u64, buffer: Id, offset: u64, instances: u64, base_vertex: i64, base_instance: u64);
}

/// One box drawn: a color, a glyph's coverage from the atlas, or a picture's texels.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
struct Quad {
    /// Left, top, right, bottom, in the target's pixels.
    rect: [f32; 4],
    /// A mask's or exact picture's texel at the box's top left (x, y); a sampled picture's
    /// normalized coordinates at the box's left, top, right and bottom.
    uv: [f32; 4],
    /// Premultiplied, as Skia premultiplies a paint's color in float; a picture's opacity in
    /// all four.
    color: [f32; 4],
    kind: u32,
    picture: u32,
    pad: [u32; 2],
    /// The rounded clip Graphite's `sk_analytic_clip` applies, an index into the plan's;
    /// 0 for none.
    analytic: u32,
    spare: [u32; 3],
}

/// One instance of Graphite's `AnalyticRRectRenderStep` or `PerEdgeAAQuadRenderStep`: its
/// instance attributes as Graphite writes them, the translation to the layer's pixels, the
/// paint, and the whole-pixel clip it is scissored to.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
struct Shape {
    flags: [f32; 4],
    radii: [f32; 4],
    ltrb: [f32; 4],
    /// Center x, y, center weight, local AA radius.
    center: [f32; 4],
    offset: [f32; 4],
    color: [f32; 4],
    clip: [f32; 4],
    /// A picture paint's local to texel matrix: scale x, scale y, translate x, translate y.
    map: [f32; 4],
    /// One over the picture's width and height.
    inv: [f32; 4],
    kind: u32,
    picture: u32,
    level: u32,
    pad: u32,
    /// As [`Quad::analytic`].
    analytic: u32,
    spare: [u32; 3],
}

/// A gradient as Graphite's `sk_linear_grad_8_shader` and `sk_radial_grad_8_shader` paint it:
/// premultiplied stops, the map from the stream's pixels to the gradient's unit space, and
/// where its dither starts.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct RampGpu {
    colors: [[f32; 4]; RAMP_STOPS],
    offsets: [f32; RAMP_STOPS],
    /// Unit x from the pixel: x, y and constant terms; then unit y's x term.
    across: [f32; 4],
    /// Unit y's y and constant terms, unused, unused.
    down: [f32; 4],
    /// Added to a stream pixel for its pixel in the layer Chrome tiles: x, y; then the GPU
    /// raster tiles' width and height, each with a one-pixel border, 0 for none.
    dither: [i32; 4],
    count: u32,
    spread: u32,
    radial: u32,
    dithered: u32,
}

/// Graphite's analytic clip uniforms for one rounded clip: the rect outset by half a pixel,
/// in the layer's pixels, the radius plus a half and its inverse, and which edges are round.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct AnalyticGpu {
    rect: [f32; 4],
    pair: [f32; 4],
    edges: [f32; 4],
}

/// A rounded clip as Graphite's clip stack keeps it: its rect and corner radii, upper left
/// first and clockwise.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RoundClip {
    rect: [f32; 4],
    radii: [(f32, f32); 4],
    oval: bool,
}

impl RoundClip {
    /// Makes `shape` this clip's filled rounded rect, its paint kept.
    fn shape(&self, shape: &mut Shape) {
        let ltrb = self.rect;
        let (xs, ys) = if self.oval {
            let (x, y) = ((ltrb[2] - ltrb[0]) * 0.5, (ltrb[3] - ltrb[1]) * 0.5);
            ([x; 4], [y; 4])
        } else {
            (self.radii.map(|radius| radius.0), self.radii.map(|radius| radius.1))
        };
        let aa = if rrect_insets_cross(ltrb, xs, ys, 0.0, 1.0) { COMPLEX_AA_INSETS } else { 1.0 };
        shape.flags = xs;
        shape.radii = ys;
        shape.ltrb = ltrb;
        shape.center = [(ltrb[0] + ltrb[2]) * 0.5, (ltrb[1] + ltrb[3]) * 0.5, SOLID_INTERIOR, aa];
    }

    /// `SkRRect::checkCornerContainment`.
    fn corner_holds(&self, x: f32, y: f32) -> bool {
        let [left, top, right, bottom] = self.rect;
        let r = self.radii;
        let (index, point) = if self.oval {
            (0, (x - (left + right) * 0.5, y - (top + bottom) * 0.5))
        } else if x < left + r[0].0 && y < top + r[0].1 {
            (0, (x - (left + r[0].0), y - (top + r[0].1)))
        } else if x < left + r[3].0 && y > bottom - r[3].1 {
            (3, (x - (left + r[3].0), y - (bottom - r[3].1)))
        } else if x > right - r[1].0 && y < top + r[1].1 {
            (1, (x - (right - r[1].0), y - (top + r[1].1)))
        } else if x > right - r[2].0 && y > bottom - r[2].1 {
            (2, (x - (right - r[2].0), y - (bottom - r[2].1)))
        } else {
            return true;
        };
        let (rx, ry) = r[index];
        point.0 * point.0 * (ry * ry) + point.1 * point.1 * (rx * rx) <= (rx * ry) * (rx * ry)
    }

    /// `SkRRect::contains` of a rect.
    #[allow(clippy::cast_possible_truncation, reason = "Skia tests in single precision")]
    fn contains(&self, rect: Box4) -> bool {
        let [l, t, r, b] = rect.map(|side| side as f32);
        let [left, top, right, bottom] = self.rect;
        l >= left && t >= top && r <= right && b <= bottom
            && self.corner_holds(l, t)
            && self.corner_holds(r, t)
            && self.corner_holds(r, b)
            && self.corner_holds(l, b)
    }

    /// What this clip and `rect` share when it is a rounded rect itself, as
    /// `SkRRectPriv::ConservativeIntersect` tells; none also for a sliver, as Graphite's
    /// `intersect_shape`.
    fn shared(&self, rect: [f32; 4]) -> Option<Self> {
        if self.oval {
            return None;
        }
        let own = self.rect;
        let both = [own[0].max(rect[0]), own[1].max(rect[1]), own[2].min(rect[2]), own[3].min(rect[3])];
        let (width, height) = (both[2] - both[0], both[3] - both[1]);
        if width <= 1.0 || height <= 1.0 {
            return None;
        }
        let corner = |rect: [f32; 4], index: usize| (if index == 0 || index == 3 { rect[0] } else { rect[2] }, if index < 2 { rect[1] } else { rect[3] });
        let mut radii = [(0.0, 0.0); 4];
        for (index, radius) in radii.iter_mut().enumerate() {
            let at = corner(both, index);
            if at == corner(own, index) {
                *radius = self.radii[index];
            } else if !self.corner_holds(at.0, at.1) {
                return None;
            }
        }
        let fits = radii[0].0 + radii[1].0 <= width
            && radii[3].0 + radii[2].0 <= width
            && radii[0].1 + radii[3].1 <= height
            && radii[1].1 + radii[2].1 <= height;
        fits.then_some(Self { rect: both, radii, oval: false })
    }

    /// Graphite's `can_apply_analytic_clip` and `handleClipping` for an intersecting clip, in
    /// the pixels of a layer at `target`; none for corners it hands to the clip atlas.
    #[allow(clippy::cast_possible_truncation, reason = "a layer's origin")]
    fn analytic(&self, target: Box4) -> Option<AnalyticGpu> {
        const RADIUS_MIN: f32 = 0.5;
        let circular = |rx: f32, ry: f32| (rx - ry).abs() <= PIXEL_TOLERANCE as f32 * rx.max(ry);
        let simple = self.oval || self.radii.iter().all(|radius| *radius == self.radii[0]);
        let (radius, edges) = if simple {
            let (rx, ry) = if self.oval { ((self.rect[2] - self.rect[0]) * 0.5, (self.rect[3] - self.rect[1]) * 0.5) } else { self.radii[0] };
            if rx < RADIUS_MIN || ry < RADIUS_MIN {
                (RADIUS_MIN, [0.0; 4])
            } else if circular(rx, ry) {
                (rx, [1.0; 4])
            } else {
                return None;
            }
        } else {
            // left, top, right, bottom per corner
            const FLAGS: [[bool; 4]; 4] = [[true, true, false, false], [false, true, true, false], [false, false, true, true], [true, false, false, true]];
            let (mut radius, mut edges, mut squares, mut any) = (0.0f32, [false; 4], 0, false);
            for (corner, (rx, ry)) in self.radii.iter().copied().enumerate() {
                if !circular(rx, ry) {
                    return None;
                }
                if rx < RADIUS_MIN || ry < RADIUS_MIN {
                    squares += 1;
                    continue;
                }
                if !any {
                    radius = rx;
                    any = true;
                } else if !circular(rx, radius) {
                    return None;
                }
                for (edge, set) in edges.iter_mut().zip(FLAGS[corner]) {
                    *edge |= set;
                }
            }
            if !any {
                (RADIUS_MIN, [0.0; 4])
            } else if edges.iter().all(|edge| *edge) && squares != 0 {
                return None;
            } else {
                (radius, edges.map(|edge| if edge { 1.0 } else { 0.0 }))
            }
        };
        let plus = radius + 0.5;
        let (x, y) = (target[0] as f32, target[1] as f32);
        Some(AnalyticGpu {
            rect: [self.rect[0] - 0.5 - x, self.rect[1] - 0.5 - y, self.rect[2] + 0.5 - x, self.rect[3] + 0.5 - y],
            pair: [plus, 1.0 / plus, 0.0, 0.0],
            edges,
        })
    }
}

/// What the rounded clips are asked to cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    /// A plain rect, filled.
    Rect,
    /// A rounded rect, filled.
    Round,
    /// Coverage of its own: a glyph, a stroke, a shadow.
    Mask,
}

/// What the rounded clips do to a draw.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Cut {
    /// Cut by the analytic clip at this index, 0 for none.
    Analytic(u32),
    /// Drawn as this clip's rounded rect instead.
    Replace(RoundClip),
}

/// Which pipeline a run of draws goes through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Quads,
    RRect,
    EdgeQuad,
}

/// A run of draws through one pipeline reading one picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Batch {
    step: Step,
    start: usize,
    end: usize,
    picture: Option<u32>,
}

/// One render target: the root's or a layer's, whole pixels of the stream's, with what it
/// draws in paint order.
#[derive(Debug, Default)]
struct Layer {
    /// Left, top, right, bottom in the stream's pixels.
    bounds: [i64; 4],
    quads: Vec<Quad>,
    shapes: Vec<Shape>,
    batches: Vec<Batch>,
}

impl Layer {
    fn size(&self) -> (u32, u32) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a layer's sides, checked small")]
        ((self.bounds[2] - self.bounds[0]) as u32, (self.bounds[3] - self.bounds[1]) as u32)
    }

    #[allow(clippy::cast_precision_loss, reason = "a layer's sides, checked small")]
    fn target(&self) -> Box4 {
        self.bounds.map(|side| side as f64)
    }

    fn batch(&mut self, step: Step, index: usize, picture: Option<u32>) {
        match self.batches.last_mut() {
            Some(last) if last.step == step && last.end == index && (picture.is_none() || last.picture.is_none() || last.picture == picture) => {
                last.end = index + 1;
                last.picture = last.picture.or(picture);
            }
            _ => self.batches.push(Batch { step, start: index, end: index + 1, picture }),
        }
    }

    fn quad(&mut self, quad: Quad) {
        let picture = matches!(quad.kind, KIND_TEXELS | KIND_SAMPLED | KIND_BLUR | KIND_TAPS).then_some(quad.picture);
        self.quads.push(quad);
        self.batch(Step::Quads, self.quads.len() - 1, picture);
    }

    fn shape(&mut self, step: Step, shape: Shape) {
        let picture = (shape.kind == PAINT_PICTURE).then_some(shape.picture);
        self.shapes.push(shape);
        self.batch(step, self.shapes.len() - 1, picture);
    }
}

/// What a draw needs: its layers, the root first and each drawn before what shows it, its
/// glyph masks packed into one atlas, and its pictures.
#[derive(Debug, Default)]
struct Plan {
    layers: Vec<Layer>,
    /// The order the layers are drawn in: each before the one that shows it, the root last.
    order: Vec<usize>,
    masks: Vec<(Arc<Coverage>, (u32, u32))>,
    atlas: (u32, u32),
    /// Each with whether a box shows it smaller than it is, and samples its mipmaps.
    pictures: Vec<(Arc<Pixmap>, bool)>,
    ramps: Vec<RampGpu>,
    /// The rounded clips draws are cut by, the first none.
    analytics: Vec<AnalyticGpu>,
    /// The blurs' taps, each its offset and weight.
    taps: Vec<[f32; 2]>,
}

/// A box of pixels: left, top, right, bottom.
type Box4 = [f64; 4];

fn meet(a: Box4, b: Box4) -> Box4 {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}

fn empty(rect: Box4) -> bool {
    !(rect[0] < rect[2] && rect[1] < rect[3])
}

fn whole(rect: Box4) -> bool {
    rect.iter().all(|side| side.fract() == 0.0 && side.abs() < f64::from(1 << 24))
}

/// `rect` on whole pixels when each side lies within Graphite's tolerance of one.
fn aligned(rect: Box4) -> Option<Box4> {
    let rounded = rect.map(f64::round);
    rect.iter().zip(&rounded).all(|(side, round)| (side - round).abs() <= PIXEL_TOLERANCE && round.abs() < f64::from(1 << 24)).then_some(rounded)
}

/// The LOD bias Graphite's Metal shaders sample every texture with (SkSL's
/// `kSharpenTexturesBias`).
const fn mip_bias() -> f32 {
    -0.475
}

/// A straight color premultiplied as Skia's `SkColor4f::premul` does, from bytes scaled by
/// `1/255` in single precision.
#[allow(clippy::cast_lossless, reason = "bytes to single precision")]
fn premultiplied(color: Rgba, opacity: f32) -> [f32; 4] {
    let scale = 1.0f32 / 255.0;
    let alpha = color.a as f32 * scale * opacity;
    [color.r as f32 * scale * alpha, color.g as f32 * scale * alpha, color.b as f32 * scale * alpha, alpha]
}

#[allow(clippy::cast_possible_truncation, reason = "Skia draws in single precision")]
fn single(rect: Box4) -> [f32; 4] {
    rect.map(|side| side as f32)
}

/// Graphite's `opposite_insets_intersect` for a rect.
fn rect_insets_cross(ltrb: [f32; 4], stroke: f32, aa: f32) -> bool {
    ltrb[2] - ltrb[0] <= 2.0 * (stroke + aa) || ltrb[3] - ltrb[1] <= 2.0 * (stroke + aa)
}

/// Graphite's `opposite_insets_intersect` for a rounded rect, radii x then y from the upper
/// left, clockwise.
fn rrect_insets_cross(ltrb: [f32; 4], xs: [f32; 4], ys: [f32; 4], stroke: f32, aa: f32) -> bool {
    let most = stroke + 2.0 * aa;
    let (width, height) = (ltrb[2] - ltrb[0], ltrb[3] - ltrb[1]);
    xs.iter().any(|x| most >= width - x) || ys.iter().any(|y| most >= height - y)
}

/// The stream's pixels a plan draws, the clip each draw is scissored to, and the open layers.
struct Builder {
    plan: Plan,
    clips: Vec<Box4>,
    /// Beside each clip, the rounded clip it came from.
    rounds: Vec<Option<RoundClip>>,
    /// Why a draw under a rounded clip is left to the CPU.
    refused: Option<&'static str>,
    /// The open layers' indices, the root first; a layer that shows nothing is `None`, and
    /// so is everything inside it.
    open: Vec<Option<usize>>,
    shelf: (u32, u32, u32),
    /// The nine-patches made so far: radius, reach and blur, then the picture.
    patches: Vec<([f32; 3], u32)>,
}

impl Builder {
    fn layer(&mut self) -> Option<&mut Layer> {
        let index = (*self.open.last()?)?;
        self.plan.layers.get_mut(index)
    }

    /// The clip and the open layer's pixels, or none when the open layer shows nothing.
    fn place(&self) -> Option<(Box4, Box4)> {
        let index = (*self.open.last()?)?;
        Some((*self.clips.last()?, self.plan.layers[index].target()))
    }

    /// The scissor of a shape: the clip within the layer, in the layer's pixels; none when
    /// it falls between pixels.
    #[allow(clippy::cast_possible_truncation, reason = "whole pixels of a layer")]
    fn scissor(clip: Box4, target: Box4) -> Option<[f32; 4]> {
        let shown = meet(clip, target);
        whole(shown).then(|| [shown[0] - target[0], shown[1] - target[1], shown[2] - target[0], shown[3] - target[1]].map(|side| side as f32))
    }

    #[allow(clippy::cast_possible_truncation, reason = "a layer's origin")]
    fn offset(target: Box4) -> [f32; 4] {
        [-target[0] as f32, -target[1] as f32, 0.0, 0.0]
    }

    /// How the rounded clips cut a draw within `bounds`, as Graphite's clip stack decides:
    /// not at all where a clip contains it; a fill takes the clip's rounded rect when it holds
    /// it, and a plain rect what the two share when that is a rounded rect too; other cuts go to
    /// `sk_analytic_clip`, one clip at most. A rounded fill cut otherwise is left to the CPU.
    fn cut(&mut self, mut bounds: Box4, form: Form, target: Box4) -> Cut {
        let mut cut = Cut::Analytic(0);
        for round in self.rounds.iter().rev().flatten().copied() {
            if round.contains(bounds) {
                continue;
            }
            if cut != Cut::Analytic(0) {
                self.refused = Some("PushRoundedClip twice");
                return Cut::Analytic(0);
            }
            if form != Form::Mask {
                let rect = round.rect.map(f64::from);
                let shared = if bounds[0] <= rect[0] && bounds[1] <= rect[1] && bounds[2] >= rect[2] && bounds[3] >= rect[3] {
                    Some(round)
                } else if form == Form::Rect {
                    round.shared(single(bounds))
                } else {
                    self.refused = Some("PushRoundedClip cutting a rounded fill");
                    return Cut::Analytic(0);
                };
                if let Some(shared) = shared {
                    if shared.radii.iter().all(|radius| *radius == (0.0, 0.0)) {
                        // a clip's straight side only, which its scissor cuts
                        if !whole(rect) {
                            self.refused = Some("PushRoundedClip between pixels");
                            return Cut::Analytic(0);
                        }
                        continue;
                    }
                    bounds = shared.rect.map(f64::from);
                    cut = Cut::Replace(shared);
                    continue;
                }
            }
            let Some(gpu) = round.analytic(target) else {
                self.refused = Some("PushRoundedClip of uneven corners");
                return Cut::Analytic(0);
            };
            if self.plan.analytics.is_empty() {
                self.plan.analytics.push(AnalyticGpu::default());
            }
            cut = Cut::Analytic(u32::try_from(self.plan.analytics.len()).unwrap_or(0));
            self.plan.analytics.push(gpu);
        }
        cut
    }

    fn put_shape(&mut self, step: Step, mut shape: Shape, bounds: Box4, fill: bool, target: Box4) {
        let form = if !fill {
            Form::Mask
        } else if shape.flags == [-1.0; 4] {
            Form::Rect
        } else {
            Form::Round
        };
        match self.cut(bounds, form, target) {
            Cut::Analytic(index) => shape.analytic = index,
            Cut::Replace(round) => {
                round.shape(&mut shape);
                if let Some(layer) = self.layer() {
                    layer.shape(Step::RRect, shape);
                }
                return;
            }
        }
        if let Some(layer) = self.layer() {
            layer.shape(step, shape);
        }
    }

    /// A box drawn over `rect` of a draw whose whole geometry is `bounds`.
    #[allow(clippy::too_many_arguments, reason = "a quad's fields")]
    fn push_quad(&mut self, (rect, bounds): (Box4, Box4), target: Box4, uv: [f32; 4], color: [f32; 4], kind: u32, picture: u32, level: u32) {
        #[allow(clippy::cast_possible_truncation, reason = "whole pixels of a tile")]
        let rect = [
            (rect[0] - target[0]) as f32,
            (rect[1] - target[1]) as f32,
            (rect[2] - target[0]) as f32,
            (rect[3] - target[1]) as f32,
        ];
        let analytic = match self.cut(bounds, if kind == KIND_MASK { Form::Mask } else { Form::Rect }, target) {
            Cut::Analytic(index) => index,
            Cut::Replace(round) => {
                if kind != KIND_SOLID {
                    self.refused = Some("PushRoundedClip around a picture");
                    return;
                }
                let scissor = Self::scissor(*self.clips.last().unwrap_or(&target), target);
                let Some(scissor) = scissor else {
                    self.refused = Some("PushRoundedClip between pixels");
                    return;
                };
                let mut shape = Shape {
                    flags: [0.0; 4],
                    radii: [0.0; 4],
                    ltrb: [0.0; 4],
                    center: [0.0; 4],
                    offset: Self::offset(target),
                    color,
                    clip: scissor,
                    map: [0.0; 4],
                    inv: [0.0; 4],
                    kind: PAINT_COLOR,
                    picture: 0,
                    level: 0,
                    pad: 0,
                    analytic: 0,
                    spare: [0; 3],
                };
                round.shape(&mut shape);
                if let Some(layer) = self.layer() {
                    layer.shape(Step::RRect, shape);
                }
                return;
            }
        };
        if let Some(layer) = self.layer() {
            layer.quad(Quad { rect, uv, color, kind, picture, pad: [level, mip_bias().to_bits()], analytic, spare: [0; 3] });
        }
    }

    fn picture(&mut self, image: &Arc<Pixmap>) -> u32 {
        let pictures = &mut self.plan.pictures;
        let index = match pictures.iter().position(|(kept, _)| Arc::ptr_eq(kept, image)) {
            Some(index) => index,
            None => {
                pictures.push((Arc::clone(image), false));
                pictures.len() - 1
            }
        };
        u32::try_from(index).unwrap_or(u32::MAX)
    }

    /// A rect filled with `color`: on whole pixels as Graphite's `CoverBoundsRenderStep`
    /// draws it, otherwise antialiased through `AnalyticRRectRenderStep`.
    fn fill(&mut self, rect: Box4, color: Rgba) -> Result<(), &'static str> {
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        if color.a == 0 || empty(meet(meet(rect, clip), target)) {
            return Ok(());
        }
        let paint = premultiplied(color, 1.0);
        if let Some(rect) = aligned(rect) {
            let shown = meet(meet(rect, clip), target);
            if empty(shown) {
                return Ok(());
            }
            if !whole(shown) {
                return Err("Fill clipped between pixels");
            }
            self.push_quad((shown, rect), target, [0.0; 4], paint, KIND_SOLID, 0, 0);
            return Ok(());
        }
        let scissor = Self::scissor(clip, target).ok_or("Fill clipped between pixels")?;
        let ltrb = single(rect);
        let aa = if rect_insets_cross(ltrb, 0.0, 1.0) { COMPLEX_AA_INSETS } else { 1.0 };
        let shape = Shape {
            flags: [-1.0; 4],
            radii: [ltrb[0], ltrb[2], ltrb[2], ltrb[0]],
            ltrb: [ltrb[1], ltrb[1], ltrb[3], ltrb[3]],
            center: [(ltrb[0] + ltrb[2]) * 0.5, (ltrb[1] + ltrb[3]) * 0.5, SOLID_INTERIOR, aa],
            offset: Self::offset(target),
            color: paint,
            clip: scissor,
            map: [0.0; 4],
            inv: [0.0; 4],
            kind: PAINT_COLOR,
            picture: 0,
            level: 0,
            pad: 0,
            analytic: 0,
            spare: [0; 3],
        };
        self.put_shape(Step::RRect, shape, rect, true, target);
        Ok(())
    }

    /// A gradient's tile, drawn as Blink hands it to Graphite: its tile's rect, antialiased,
    /// painted by the gradient within the window.
    #[allow(clippy::cast_possible_truncation, reason = "Skia maps in single precision")]
    fn gradient(&mut self, tile: &bunny_ui::render::web::GradientTile) -> Result<(), &'static str> {
        use bunny_ui::render::web::{Shading, Spread};
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        let rect = [tile.tile.left, tile.tile.top, tile.tile.right, tile.tile.bottom];
        let window = [tile.window.left, tile.window.top, tile.window.right, tile.window.bottom];
        let shown = meet(meet(meet(rect, window), clip), target);
        if empty(shown) || tile.scale <= 0.0 {
            return Ok(());
        }
        if !whole(window) {
            return Err("Gradient between pixels");
        }
        let scissor = Self::scissor(meet(clip, window), target).ok_or("Gradient clipped between pixels")?;
        let ramp = &tile.ramp;
        let mut stops: Vec<(f64, Rgba)> = ramp.stops.iter().map(|&(offset, color)| (offset.clamp(0.0, 1.0), color)).collect();
        let (Some(&first), Some(&last)) = (stops.first(), stops.last()) else {
            return Ok(());
        };
        if first.0 > 0.0 {
            stops.insert(0, (0.0, first.1));
        }
        if last.0 < 1.0 {
            stops.push((1.0, last.1));
        }
        if stops.len() > RAMP_STOPS {
            return Err("Gradient of many stops");
        }
        let mut gpu = RampGpu::default();
        for (index, (offset, color)) in stops.iter().enumerate() {
            gpu.colors[index] = premultiplied(*color, 1.0);
            gpu.offsets[index] = *offset as f32;
        }
        gpu.count = u32::try_from(stops.len()).unwrap_or(0);
        gpu.spread = match ramp.spread {
            Spread::Pad => 0,
            Spread::Repeat => 1,
            Spread::Reflect => 2,
        };
        // pixel to the tile's CSS pixels: (x - left) / scale
        let (left, top, scale) = (tile.tile.left, tile.tile.top, tile.scale);
        match ramp.shading {
            Shading::Linear { start, end } => {
                let (vx, vy) = (end.0 - start.0, end.1 - start.1);
                let squared = vx * vx + vy * vy;
                if squared == 0.0 {
                    return Err("Gradient of no length");
                }
                let (ax, ay) = (vx / squared / scale, vy / squared / scale);
                let constant = -(vx * (left / scale + start.0) + vy * (top / scale + start.1)) / squared;
                gpu.across = [ax as f32, ay as f32, constant as f32, 0.0];
            }
            Shading::Radial { center, radii, inner } => {
                if inner != 0.0 || radii.0 <= 0.0 || radii.1 <= 0.0 {
                    return Err("Gradient radial with a focus");
                }
                let (sx, sy) = (1.0 / (scale * radii.0), 1.0 / (scale * radii.1));
                gpu.across = [sx as f32, 0.0, (-(left / scale + center.0) / radii.0) as f32, 0.0];
                gpu.down = [sy as f32, (-(top / scale + center.1) / radii.1) as f32, 0.0, 0.0];
                gpu.radial = 1;
            }
            Shading::Conic { .. } => return Err("Gradient conic"),
        }
        if let Some(dither) = tile.dither {
            let origin = dither.origin();
            gpu.dither = [origin.0 - window[0] as i32, origin.1 - window[1] as i32, 0, GPU_TILE_ROWS];
            gpu.dithered = 1;
        }
        let index = u32::try_from(self.plan.ramps.len()).unwrap_or(u32::MAX);
        self.plan.ramps.push(gpu);
        let ltrb = single(rect);
        let aa = if rect_insets_cross(ltrb, 0.0, 1.0) { COMPLEX_AA_INSETS } else { 1.0 };
        let shape = Shape {
            flags: [-1.0; 4],
            radii: [ltrb[0], ltrb[2], ltrb[2], ltrb[0]],
            ltrb: [ltrb[1], ltrb[1], ltrb[3], ltrb[3]],
            center: [(ltrb[0] + ltrb[2]) * 0.5, (ltrb[1] + ltrb[3]) * 0.5, SOLID_INTERIOR, aa],
            offset: Self::offset(target),
            color: [1.0; 4],
            clip: scissor,
            map: [0.0; 4],
            inv: [0.0; 4],
            kind: PAINT_GRADIENT,
            picture: index,
            level: 0,
            pad: 0,
            analytic: 0,
            spare: [0; 3],
        };
        self.put_shape(Step::RRect, shape, rect, true, target);
        Ok(())
    }

    /// `AnalyticBlurMask::MakeRRect`'s nine-patch: the smallest rounded rect of `radius` corners
    /// that a blur reaching `reach` pixels leaves one untouched pixel in, drawn into a layer of
    /// its own and blurred by `SkShaderBlurAlgorithm` in layers after it.
    #[allow(clippy::cast_possible_truncation, reason = "a mask some hundred pixels wide")]
    fn nine_patch(&mut self, radius: f32, reach: f32, sigma: f32) -> u32 {
        let key = [radius, reach, sigma];
        if let Some((_, picture)) = self.patches.iter().find(|(kept, _)| *kept == key) {
            return *picture;
        }
        let drawn = 2.0 * (reach + radius) + 1.0;
        let side = drawn + 2.0 * reach;
        let ltrb = [reach, reach, reach + drawn, reach + drawn];
        let whole = [0.0, 0.0, side, side];
        let aa = if rrect_insets_cross(ltrb, [radius; 4], [radius; 4], 0.0, 1.0) { COMPLEX_AA_INSETS } else { 1.0 };
        let shape = Shape {
            flags: [radius; 4],
            radii: [radius; 4],
            ltrb,
            center: [side * 0.5, side * 0.5, SOLID_INTERIOR, aa],
            offset: [0.0; 4],
            color: [0.0, 0.0, 0.0, 1.0],
            clip: whole,
            map: [0.0; 4],
            inv: [0.0; 4],
            kind: PAINT_COLOR,
            picture: 0,
            level: 0,
            pad: 0,
            analytic: 0,
            spare: [0; 3],
        };
        let bounds = [0, 0, side as i64, side as i64];
        let mut layer = Layer { bounds, ..Layer::default() };
        layer.shape(Step::RRect, shape);
        let mut last = self.finished(layer);
        let far = blur::reach(sigma);
        let passes: &[[f32; 4]] = if blur::is_square(far) { &[[0.0; 4]] } else { &[[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0]] };
        let start = self.plan.taps.len();
        self.plan.taps.extend(if blur::is_square(far) { blur::square(far, sigma) } else { blur::taps(far, sigma) });
        let count = self.plan.taps.len() - start;
        for step in passes {
            let mut layer = Layer { bounds, ..Layer::default() };
            layer.quad(Quad {
                rect: whole,
                uv: *step,
                color: [1.0; 4],
                kind: KIND_TAPS,
                picture: last,
                pad: [count as u32, start as u32],
                analytic: 0,
                spare: [0; 3],
            });
            last = self.finished(layer);
        }
        self.patches.push((key, last));
        last
    }

    /// A layer drawn before the open one, as the picture it is read as.
    fn finished(&mut self, layer: Layer) -> u32 {
        let index = self.plan.layers.len();
        self.plan.layers.push(layer);
        self.plan.order.push(index);
        LAYER_BIT | u32::try_from(index).unwrap_or(0)
    }

    /// A shadow outside its element, which Blink clips out: on whole pixels, a square one filled
    /// or blurred by Graphite's `AnalyticBlurMask` table, or an evenly rounded one blurred by its
    /// nine-patch. A square element leaves the four boxes around it, a rounded one the inverse of
    /// `sk_analytic_clip`.
    #[allow(clippy::cast_possible_truncation, reason = "Skia draws in single precision")]
    fn outer_shadow(&mut self, element: &bunny_ui::render::web::Rounded, shape: &bunny_ui::render::web::Rounded, sigma: f64, color: Rgba) -> Result<(), &'static str> {
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        let (element, shape) = (element.skia(), shape.skia());
        let (inner, cast) = (element.rect().map(f64::from), shape.rect().map(f64::from));
        if !whole(inner) || !whole(cast) {
            return Err("Shadow outer between pixels");
        }
        let sigma = sigma as f32;
        let grown = if sigma > 0.0 {
            let reach = f64::from(3.0 * sigma);
            [(cast[0] - reach).floor(), (cast[1] - reach).floor(), (cast[2] + reach).ceil(), (cast[3] + reach).ceil()]
        } else {
            cast
        };
        let shown = meet(meet(grown, clip), target);
        if empty(shown) {
            return Ok(());
        }
        if !whole(shown) {
            return Err("Shadow clipped between pixels");
        }
        let place = |rect: Box4| [rect[0] - target[0], rect[1] - target[1], rect[2] - target[0], rect[3] - target[1]].map(|side| side as f32);
        let grow = |rect: [f32; 4], by: f32| [rect[0] - by, rect[1] - by, rect[2] + by, rect[3] + by];
        let (uv, kind, picture, pad) = if !shape.is_rect() {
            let radius = shape.radii()[0];
            let even = shape.radii().iter().all(|corner| corner.x == radius.x && corner.y == radius.x);
            if !even || shape.is_oval() || radius.x.fract() != 0.0 {
                return Err("Shadow outer of uneven corners");
            }
            if sigma <= 0.03 {
                return Err("Shadow outer round without blur");
            }
            // Skia scales a wider blur down first
            if sigma > 4.0 {
                return Err("Shadow outer round and wide");
            }
            let reach = 3.0 * (sigma - 1.0 / 6.0).ceil();
            let corner = f64::from(radius.x + reach);
            if cast[0] + corner >= cast[2] - corner || cast[1] + corner >= cast[3] - corner {
                return Err("Shadow outer round and small");
            }
            let edge = 2.0 * reach + radius.x + 0.5;
            let picture = self.nine_patch(radius.x, reach, sigma);
            (grow(place(cast), reach), KIND_BLUR, picture, [2, edge.to_bits()])
        } else if sigma > 0.0 {
            let six = 6.0 * sigma;
            let uv = grow(place(cast), -3.0 * sigma);
            // a shape narrower than its blur sums both edges, which rounds with where Chrome's
            // raster tile starts
            if uv[0] > uv[2] || uv[1] > uv[3] {
                return Err("Shadow outer narrower than its blur");
            }
            (uv, KIND_BLUR, self.picture(&blur::integral_table(six)), [1, (1.0 / six).to_bits()])
        } else {
            ([0.0; 4], KIND_SOLID, 0, [0; 2])
        };
        let Cut::Analytic(mut analytic) = self.cut(grown, Form::Mask, target) else {
            return Err("Shadow in a rounded clip");
        };
        let parts = if element.is_rect() {
            let (top, bottom) = (inner[1].clamp(shown[1], shown[3]), inner[3].clamp(shown[1], shown[3]));
            [
                [shown[0], shown[1], shown[2], top],
                [shown[0], top, inner[0].min(shown[2]), bottom],
                [inner[2].max(shown[0]), top, shown[2], bottom],
                [shown[0], bottom, shown[2], shown[3]],
            ]
        } else {
            if analytic != 0 {
                return Err("Shadow of a rounded element in a rounded clip");
            }
            let round = RoundClip { rect: element.rect(), radii: element.radii().map(|radius| (radius.x, radius.y)), oval: element.is_oval() };
            let mut gpu = round.analytic(target).ok_or("Shadow outer of an uneven element")?;
            gpu.pair[0] = -gpu.pair[0];
            if self.plan.analytics.is_empty() {
                self.plan.analytics.push(AnalyticGpu::default());
            }
            analytic = u32::try_from(self.plan.analytics.len()).unwrap_or(0);
            self.plan.analytics.push(gpu);
            [shown, [0.0; 4], [0.0; 4], [0.0; 4]]
        };
        let color = premultiplied(color, 1.0);
        for part in parts.into_iter().filter(|part| !empty(*part)) {
            if let Some(layer) = self.layer() {
                layer.quad(Quad { rect: place(part), uv, color, kind, picture, pad, analytic, spare: [0; 3] });
            }
        }
        Ok(())
    }

    /// A box shadow Graphite draws without a blur: an inset one without blur is Blink's
    /// `FillRectWithRoundedHole`, the element's enclosing pixels grown against the offset with
    /// the hole cut out, clipped to the element; a ring when the hole sits evenly inside.
    fn shadow(&mut self, shadow: &bunny_ui::render::web::BoxShadow) -> Result<(), &'static str> {
        use bunny_ui::render::web::{Area, Cast, Rounded};
        if shadow.color.a == 0 {
            return Ok(());
        }
        let (hole, dx, dy) = match &shadow.cast {
            Cast::Inset { hole, offset: (dx, dy) } => (hole, dx, dy),
            Cast::Outer { shape, .. } => return self.outer_shadow(&shadow.element, shape, shadow.sigma, shadow.color),
        };
        if shadow.sigma != 0.0 {
            return Err("Shadow inset blurred");
        }
        let element = shadow.element.area;
        let bound = [element.left, element.top, element.right, element.bottom];
        if !shadow.element.is_plain() || !whole(bound) {
            return Err("Shadow inset in a rounded element");
        }
        // Blink's AreaCastingShadowInHole without blur
        let outer = Area {
            left: element.left.floor() - dx.max(0.0).ceil(),
            top: element.top.floor() - dy.max(0.0).ceil(),
            right: element.right.ceil() - dx.min(0.0).floor(),
            bottom: element.bottom.ceil() - dy.min(0.0).floor(),
        };
        let clip = *self.clips.last().ok_or("Shadow")?;
        self.clips.push(meet(clip, bound));
        self.rounds.push(None);
        let drawn = self.ring(&Rounded::new(outer, [(0.0, 0.0); 4]), hole, shadow.color);
        self.clips.pop();
        self.rounds.pop();
        drawn
    }

    /// A rounded rect: a rect when Skia reduced it to one, else `AnalyticRRectRenderStep`'s
    /// filled round rect.
    fn fill_rounded(&mut self, shape: &bunny_ui::render::web::Rounded, color: Rgba) -> Result<(), &'static str> {
        let rrect = shape.skia();
        let ltrb = rrect.rect();
        if rrect.is_rect() {
            return self.fill(ltrb.map(f64::from), color);
        }
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        if color.a == 0 || empty(meet(meet(ltrb.map(f64::from), clip), target)) {
            return Ok(());
        }
        let scissor = Self::scissor(clip, target).ok_or("FillRounded clipped between pixels")?;
        let (xs, ys) = if rrect.is_oval() {
            let (x, y) = ((ltrb[2] - ltrb[0]) * 0.5, (ltrb[3] - ltrb[1]) * 0.5);
            ([x; 4], [y; 4])
        } else {
            let radii = rrect.radii();
            (radii.map(|radius| radius.x), radii.map(|radius| radius.y))
        };
        let aa = if rrect_insets_cross(ltrb, xs, ys, 0.0, 1.0) { COMPLEX_AA_INSETS } else { 1.0 };
        let instance = Shape {
            flags: xs,
            radii: ys,
            ltrb,
            center: [(ltrb[0] + ltrb[2]) * 0.5, (ltrb[1] + ltrb[3]) * 0.5, SOLID_INTERIOR, aa],
            offset: Self::offset(target),
            color: premultiplied(color, 1.0),
            clip: scissor,
            map: [0.0; 4],
            inv: [0.0; 4],
            kind: PAINT_COLOR,
            picture: 0,
            level: 0,
            pad: 0,
            analytic: 0,
            spare: [0; 3],
        };
        self.put_shape(Step::RRect, instance, ltrb.map(f64::from), true, target);
        Ok(())
    }

    /// A rect or rounded rect stroked down the middle of a ring `width` wide, as Graphite's
    /// `drawDRRect` and `drawRect` with a stroke hand it to `AnalyticRRectRenderStep`: `rect`
    /// is the stroke's middle and `radii` its corners' (zero for mitered ones), `round` when
    /// a corner is rounded to exactly the stroke's half width.
    fn stroke(&mut self, rect: [f32; 4], radii: [f32; 4], width: f32, round: bool, color: Rgba) -> Result<(), &'static str> {
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        let radius = width * 0.5;
        let outer = [rect[0] - radius, rect[1] - radius, rect[2] + radius, rect[3] + radius].map(f64::from);
        if color.a == 0 || empty(meet(meet(outer, clip), target)) {
            return Ok(());
        }
        let scissor = Self::scissor(clip, target).ok_or("stroke clipped between pixels")?;
        let size = (rect[2] - rect[0], rect[3] - rect[1]);
        let (mut weight, inset) =
            if (size.0 - 2.0 * radius <= 0.0 || size.1 - 2.0 * radius <= 0.0) && radius > 0.0 { (SOLID_INTERIOR, -radius) } else { (STROKE_INTERIOR, radius) };
        let join = if round { -1.0 } else if size.0 == 0.0 || size.1 == 0.0 { 0.0 } else { 1.0 };
        let rounded = radii.iter().any(|radius| *radius > 0.0);
        let cross = if rounded { rrect_insets_cross(rect, radii, radii, inset, 1.0) } else { rect_insets_cross(rect, inset, 1.0) };
        let mut aa = 1.0;
        if cross {
            aa = COMPLEX_AA_INSETS;
            if weight == STROKE_INTERIOR {
                weight = FILLED_STROKE_INTERIOR;
            }
        }
        let instance = Shape {
            flags: [-2.0, 0.0, radius, join],
            radii,
            ltrb: rect,
            center: [(rect[0] + rect[2]) * 0.5, (rect[1] + rect[3]) * 0.5, weight, aa],
            offset: Self::offset(target),
            color: premultiplied(color, 1.0),
            clip: scissor,
            map: [0.0; 4],
            inv: [0.0; 4],
            kind: PAINT_COLOR,
            picture: 0,
            level: 0,
            pad: 0,
            analytic: 0,
            spare: [0; 3],
        };
        self.put_shape(Step::RRect, instance, outer, false, target);
        Ok(())
    }

    /// A ring of one color: Graphite strokes it when it is one width all round with circular
    /// corners that match; anything else it clips, which this module leaves to the CPU.
    fn ring(&mut self, outer: &bunny_ui::render::web::Rounded, inner: &bunny_ui::render::web::Rounded, color: Rgba) -> Result<(), &'static str> {
        let (outer, inner) = (outer.skia(), inner.skia());
        let (o, i) = (outer.rect(), inner.rect());
        let gap = [i[0] - o[0], i[1] - o[1], o[2] - i[2], o[3] - i[3]];
        let tolerance = 0.0039f32;
        let width = gap[0];
        if !gap.iter().all(|side| *side > tolerance && (side - width).abs() <= tolerance) {
            return Err("FillRing of uneven widths");
        }
        let radius = 0.5 * width;
        let rect = [o[0] + radius, o[1] + radius, o[2] - radius, o[3] - radius];
        let circular = |x: f32, y: f32| (x - y).abs() <= tolerance;
        let (outer_radii, inner_radii) = (outer.radii(), inner.radii());
        let mut corners = [0.0f32; 4];
        let mut join: Option<bool> = None;
        for (at, (o, i)) in outer_radii.iter().zip(&inner_radii).enumerate() {
            if !circular(o.x, o.y) {
                return Err("FillRing of elliptical corners");
            }
            let corner = if o.x.abs() <= tolerance {
                if join == Some(true) {
                    return Err("FillRing of mixed corners");
                }
                join = Some(false);
                0.0
            } else {
                let corner = o.x - radius;
                if corner < -tolerance {
                    return Err("FillRing of tight corners");
                }
                if corner <= tolerance {
                    if join == Some(false) {
                        return Err("FillRing of mixed corners");
                    }
                    join = Some(true);
                    0.0
                } else {
                    corner
                }
            };
            let expected = (corner - radius).max(0.0);
            if !circular(i.x, expected) || !circular(i.y, expected) {
                return Err("FillRing of unmatched corners");
            }
            corners[at] = corner;
        }
        self.stroke(rect, corners, width, join.unwrap_or(true), color)
    }

    /// A picture shown in `rect` (sides between pixels), as Graphite's `drawImageRect` hands
    /// it to `PerEdgeAAQuadRenderStep` with an image shader.
    #[allow(clippy::cast_possible_truncation, reason = "Skia maps in single precision")]
    #[allow(dead_code, reason = "pictures between pixels, for the cut and placed samplings")]
    fn image_quad(&mut self, image: &Arc<Pixmap>, rect: Box4, level: u32) -> Result<(), &'static str> {
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        if empty(meet(meet(rect, clip), target)) {
            return Ok(());
        }
        let scissor = Self::scissor(clip, target).ok_or("Image clipped between pixels")?;
        let ltrb = single(rect);
        let (width, height) = (image.width as f32, image.height as f32);
        // SkMatrix::RectToRect(dst, src): local to texels
        let (sx, sy) = (width / (ltrb[2] - ltrb[0]), height / (ltrb[3] - ltrb[1]));
        let map = [sx, sy, -ltrb[0] * sx, -ltrb[1] * sy];
        let index = self.picture(image);
        if level > 0 {
            self.plan.pictures[index as usize].1 = true;
        }
        let instance = Shape {
            flags: [1.0; 4],
            radii: [ltrb[0], ltrb[2], ltrb[2], ltrb[0]],
            ltrb: [ltrb[1], ltrb[1], ltrb[3], ltrb[3]],
            center: [0.0; 4],
            offset: Self::offset(target),
            color: [1.0; 4],
            clip: scissor,
            map,
            inv: [1.0 / width, 1.0 / height, 0.0, 0.0],
            kind: PAINT_PICTURE,
            picture: index,
            level,
            pad: mip_bias().to_bits(),
            analytic: 0,
            spare: [0; 3],
        };
        self.put_shape(Step::EdgeQuad, instance, rect, true, target);
        Ok(())
    }

    /// A picture laid one texel a pixel over `rect`, none when a side it shows falls between
    /// pixels.
    #[allow(clippy::cast_possible_truncation, reason = "whole texels of a picture")]
    fn texels(&mut self, image: &Arc<Pixmap>, rect: Box4, opacity: f32) -> Option<()> {
        let (clip, target) = self.place()?;
        let shown = meet(meet(rect, clip), target);
        if empty(shown) || opacity == 0.0 {
            return Some(());
        }
        if !whole(shown) || !whole(rect) {
            return None;
        }
        let index = self.picture(image);
        let texel = [(shown[0] - rect[0]) as f32, (shown[1] - rect[1]) as f32, 0.0, 0.0];
        self.push_quad((shown, rect), target, texel, [opacity; 4], KIND_TEXELS, index, 0);
        Some(())
    }

    fn glyph(&mut self, mask: &Arc<Coverage>, left: i64, top: i64, color: Rgba) -> Result<(), &'static str> {
        let refused = "Glyph";
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        let (width, height) = (u32::try_from(mask.width).map_err(|_| refused)?, u32::try_from(mask.height).map_err(|_| refused)?);
        #[allow(clippy::cast_precision_loss, reason = "glyph origins are small")]
        let (left, top) = (left as f64, top as f64);
        let rect = meet(meet([left, top, left + f64::from(width), top + f64::from(height)], clip), target);
        if empty(rect) || color.a == 0 {
            return Ok(());
        }
        if !whole(rect) {
            return Err(refused);
        }
        let at = match self.plan.masks.iter().find(|(kept, _)| Arc::ptr_eq(kept, mask)) {
            Some((_, at)) => *at,
            None => {
                if self.shelf.0 + width > ATLAS_WIDTH {
                    self.shelf = (0, self.shelf.1 + self.shelf.2, 0);
                }
                if width > ATLAS_WIDTH || self.shelf.1 + height > ATLAS_HEIGHT {
                    return Err(refused);
                }
                let at = (self.shelf.0, self.shelf.1);
                self.shelf = (self.shelf.0 + width, self.shelf.1, self.shelf.2.max(height));
                self.plan.atlas = (self.plan.atlas.0.max(at.0 + width), self.plan.atlas.1.max(at.1 + height));
                self.plan.masks.push((Arc::clone(mask), at));
                at
            }
        };
        #[allow(clippy::cast_possible_truncation, reason = "texels of the atlas")]
        let texel = [(f64::from(at.0) + rect[0] - left) as f32, (f64::from(at.1) + rect[1] - top) as f32, 0.0, 0.0];
        self.push_quad((rect, rect), target, texel, premultiplied(color, 1.0), KIND_MASK, 0, 0);
        Ok(())
    }

    /// A picture drawn by `Sampling::Mipmap` into `area`: snapped to whole pixels as the CPU
    /// snaps it, sampled through the image shader's inverted local matrix, from its mipmaps when
    /// shown smaller than Skia's `CanDisableMipmap` lets go of them.
    #[allow(clippy::cast_possible_truncation, reason = "Skia maps in single precision")]
    fn image(&mut self, image: &Arc<Pixmap>, area: Box4) -> Result<(), &'static str> {
        let rect = area.map(f64::round);
        let size = (rect[2] - rect[0], rect[3] - rect[1]);
        let (width, height) = (f64::from(image.width), f64::from(image.height));
        if size.0 <= 0.0 || size.1 <= 0.0 || image.width == 0 || image.height == 0 {
            return Ok(());
        }
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        if size == (width, height) {
            return self.texels(image, rect, 1.0).ok_or("Image clipped between pixels");
        }
        let shown = meet(meet(rect, clip), target);
        if empty(shown) {
            return Ok(());
        }
        if !whole(shown) || !whole(rect) {
            return Err("Image clipped between pixels");
        }
        let index = self.picture(image);
        let mipmapped = (size.0 / width).min(size.1 / height) < f64::from(std::f32::consts::FRAC_1_SQRT_2);
        if mipmapped {
            self.plan.pictures[index as usize].1 = true;
        }
        // SkMatrix::RectToRect(src, dst), inverted
        let (left, top) = (rect[0] as f32, rect[1] as f32);
        let (sx, sy) = (size.0 as f32 / width as f32, size.1 as f32 / height as f32);
        let (ix, iy) = (1.0 / sx, 1.0 / sy);
        let uv = [ix, iy, -left * ix, -top * iy];
        #[allow(clippy::cast_possible_truncation, reason = "a layer's origin")]
        let color = [target[0] as f32, target[1] as f32, f32::from(u8::from(mipmapped)), 1.0];
        self.push_quad((shown, rect), target, uv, color, KIND_SAMPLED, index, 0);
        Ok(())
    }

    /// Opens a layer over `bound` (the clip's pixels when none): its pixels are those of the
    /// bound within the clip and the open layer, rounded out.
    #[allow(clippy::cast_possible_truncation, reason = "whole pixels, checked small")]
    fn push_layer(&mut self, bound: Option<[i64; 4]>) {
        let Some((clip, target)) = self.place() else {
            self.open.push(None);
            return;
        };
        let mut shown = meet(clip, target);
        if let Some(bound) = bound {
            #[allow(clippy::cast_precision_loss, reason = "a layer's bound")]
            let bound = bound.map(|side| side as f64);
            shown = meet(shown, bound);
        }
        if empty(shown) {
            self.open.push(None);
            return;
        }
        let bounds = [shown[0].floor() as i64, shown[1].floor() as i64, shown[2].ceil() as i64, shown[3].ceil() as i64];
        self.plan.layers.push(Layer { bounds, ..Layer::default() });
        self.open.push(Some(self.plan.layers.len() - 1));
    }

    /// Closes the open layer and shows it in the one under it at `opacity`.
    #[allow(clippy::cast_possible_truncation, reason = "opacity in single precision")]
    fn pop_layer(&mut self, opacity: f64) -> Result<(), &'static str> {
        if self.open.len() < 2 {
            return Ok(());
        }
        let Some(closed) = self.open.pop().flatten() else {
            return Ok(());
        };
        let bounds = self.plan.layers[closed].target();
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        let opacity = opacity.clamp(0.0, 1.0) as f32;
        self.plan.order.push(closed);
        let shown = meet(meet(bounds, clip), target);
        if empty(shown) || opacity == 0.0 {
            return Ok(());
        }
        if !whole(shown) {
            return Err("PopLayer clipped between pixels");
        }
        let texel = [(shown[0] - bounds[0]) as f32, (shown[1] - bounds[1]) as f32, 0.0, 0.0];
        let picture = LAYER_BIT | u32::try_from(closed).unwrap_or(0);
        self.push_quad((shown, bounds), target, texel, [opacity; 4], KIND_TEXELS, picture, 0);
        Ok(())
    }
}


impl Plan {
    /// What `stream` draws into a target `size` pixels large whose top left lies at `origin`
    /// in the stream's pixels; the kind of what it cannot draw when it holds one.
    fn of(stream: &Stream, origin: (i64, i64), size: (u32, u32)) -> Result<Self, &'static str> {
        let surface = stream.surface();
        let (shift_x, shift_y) = match surface {
            Drawn::Cropped { window } => (i64::from(window.left), i64::from(window.top)),
            _ => (0, 0),
        };
        if size.0 > 1 << 14 || size.1 > 1 << 14 {
            return Err("target too large");
        }
        let area = surface.area();
        let (left, top) = (origin.0 + shift_x, origin.1 + shift_y);
        let root = Layer { bounds: [left, top, left + i64::from(size.0), top + i64::from(size.1)], ..Layer::default() };
        let mut builder = Builder {
            plan: Self { layers: vec![root], ..Self::default() },
            clips: vec![[area.left, area.top, area.right, area.bottom]],
            rounds: vec![None],
            refused: None,
            open: vec![Some(0)],
            shelf: (0, 0, 0),
            patches: Vec::new(),
        };
        for command in stream.commands() {
            let clip = *builder.clips.last().ok_or("PopClip")?;
            let refused = command.kind();
            match command {
                Command::PushClip(area) => {
                    builder.clips.push(meet(clip, [area.left, area.top, area.right, area.bottom]));
                    builder.rounds.push(None);
                }
                Command::PushRoundedClip(shape) => {
                    let rrect = shape.skia();
                    let rect = rrect.rect();
                    let round = (!rrect.is_rect()).then(|| RoundClip { rect, radii: rrect.radii().map(|radius| (radius.x, radius.y)), oval: rrect.is_oval() });
                    // Graphite scissors to the clip's bounds rounded out
                    let bound = rect.map(f64::from);
                    let out = [bound[0].floor(), bound[1].floor(), bound[2].ceil(), bound[3].ceil()];
                    builder.clips.push(meet(clip, if round.is_some() { out } else { bound }));
                    builder.rounds.push(round);
                }
                Command::PopClip => {
                    builder.clips.pop();
                    builder.rounds.pop();
                    if builder.clips.is_empty() {
                        return Err(refused);
                    }
                }
                Command::EnterTiles(_) | Command::LeaveTiles => {}
                Command::PushLayer => builder.push_layer(None),
                Command::PushBoundedLayer(bound) => {
                    builder.push_layer(Some([bound.left, bound.top, bound.right, bound.bottom].map(i64::from)));
                }
                Command::PopLayer(opacity) => builder.pop_layer(*opacity)?,
                Command::Fill { area, color } => builder.fill([area.left, area.top, area.right, area.bottom], *color)?,
                Command::FillRounded { shape, color } => builder.fill_rounded(shape, *color)?,
                Command::FillRing { outer, inner, colors, .. } => {
                    if colors.iter().any(|color| *color != colors[0]) {
                        return Err("FillRing of many colors");
                    }
                    builder.ring(outer, inner, colors[0])?;
                }
                Command::Frame { area, width, color, .. } => {
                    let half = width / 2.0;
                    #[allow(clippy::cast_possible_truncation, reason = "Skia draws in single precision")]
                    let rect = [(area.left + half) as f32, (area.top + half) as f32, (area.right - half) as f32, (area.bottom - half) as f32];
                    #[allow(clippy::cast_possible_truncation, reason = "Skia draws in single precision")]
                    builder.stroke(rect, [0.0; 4], *width as f32, false, *color)?;
                }
                Command::Glyph { mask, left, top, color } => builder.glyph(mask, *left, *top, *color)?,
                Command::Gradient(tile) => builder.gradient(tile)?,
                Command::Shadow(shadow) => builder.shadow(shadow)?,
                // an underline, or a box moved by part of a pixel: a rect to Skia
                Command::FillPolygon { points, color } => {
                    let [a, b, c, d] = **points else {
                        return Err("FillPolygon of slanted sides");
                    };
                    if a.1 != b.1 || b.0 != c.0 || c.1 != d.1 || d.0 != a.0 || a.0 > c.0 || a.1 > c.1 {
                        return Err("FillPolygon of slanted sides");
                    }
                    builder.fill([a.0, a.1, c.0, c.1], *color)?;
                }
                Command::Pixels { image, left, top, alpha } => {
                    #[allow(clippy::cast_precision_loss, reason = "picture origins are small")]
                    let (left, top) = (*left as f64, *top as f64);
                    let rect = [left, top, left + f64::from(image.width), top + f64::from(image.height)];
                    builder.texels(image, rect, f32::from(*alpha) / 255.0).ok_or(refused)?;
                }
                Command::Image { image, area, sampling: Sampling::Mipmap(_) } => {
                    builder.image(image, [area.left, area.top, area.right, area.bottom])?;
                }
                // a canvas, a video or a drawing at its own size
                Command::Image { image, area, sampling: Sampling::Smooth } => {
                    let rect = [area.left, area.top, area.right, area.bottom];
                    if !whole(rect) || (rect[2] - rect[0], rect[3] - rect[1]) != (f64::from(image.width), f64::from(image.height)) {
                        return Err("SmoothImage scaled");
                    }
                    builder.texels(image, rect, 1.0).ok_or("SmoothImage clipped between pixels")?;
                }
                Command::Image { sampling: Sampling::Placed(_), .. } => return Err("Image placed"),
                Command::Image { sampling: Sampling::Cut(..), .. } => return Err("Image cut"),
                _ => return Err(refused),
            }
            if let Some(refused) = builder.refused {
                return Err(refused);
            }
        }
        let mut plan = builder.plan;
        plan.order.push(0);
        Ok(plan)
    }
}

/// Whether `stream` can be drawn on the GPU, whole.
pub fn draws(stream: &Stream) -> bool {
    refusal(stream).is_none()
}

/// The kind of the first command that keeps `stream` on the CPU, if one does.
pub fn refusal(stream: &Stream) -> Option<&'static str> {
    let area = stream.surface().area();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a surface's size")]
    let size = ((area.right - area.left) as u32, (area.bottom - area.top) as u32);
    Plan::of(stream, (0, 0), size).err()
}

const SHADERS: &str = r"
#include <metal_stdlib>
using namespace metal;

struct Quad { float4 rect; float4 uv; float4 color; uint kind; uint picture; uint2 pad; uint analytic; uint spare0; uint spare1; uint spare2; };

struct Analytic { float4 rect; float4 pair; float4 edges; };

// sk_analytic_clip
static float analytic_clip(const device Analytic* analytics, uint index, float2 coords) {
    if (index == 0) { return 1.0; }
    Analytic clip = analytics[index];
    float4 rect = clip.rect;
    float2 radiusPlusHalf = clip.pair.xy;
    float4 edgeSelect = clip.edges;
    float2 radius = float2(abs(radiusPlusHalf.x));
    float2 dxy0 = edgeSelect.xy * ((rect.xy + radius) - coords);
    float2 dxy1 = edgeSelect.zw * (coords - (rect.zw - radius));
    float2 dxy = max(max(dxy0, dxy1), 0.0);
    float circleCornerAlpha = saturate(radius.x * (1.0 - length(dxy * radiusPlusHalf.y)));
    float4 rectEdgeAlphas = saturate(float4(coords - rect.xy, rect.zw - coords));
    rectEdgeAlphas = mix(rectEdgeAlphas, float4(1), edgeSelect);
    float alpha = circleCornerAlpha * rectEdgeAlphas.x * rectEdgeAlphas.y * rectEdgeAlphas.z * rectEdgeAlphas.w;
    return radiusPlusHalf.x < 0 ? (1 - alpha) : alpha;
}

struct Out {
    float4 position [[position]];
    float2 uv;
    float4 color [[flat]];
    float4 rect [[flat]];
    float4 texel [[flat]];
    uint kind [[flat]];
    uint level [[flat]];
    float bias [[flat]];
    uint analytic [[flat]];
};

vertex Out tile_vertex(uint vertex_id [[vertex_id]], uint instance [[instance_id]],
                       const device Quad* quads [[buffer(0)]], constant float2& size [[buffer(1)]]) {
    Quad quad = quads[instance];
    float2 corner = float2(vertex_id == 1 || vertex_id == 2 || vertex_id == 4 ? 1.0 : 0.0,
                           vertex_id == 2 || vertex_id == 4 || vertex_id == 5 ? 1.0 : 0.0);
    float2 at = mix(quad.rect.xy, quad.rect.zw, corner);
    Out out;
    out.position = float4(at.x / size.x * 2.0 - 1.0, 1.0 - at.y / size.y * 2.0, 0.0, 1.0);
    out.uv = mix(quad.uv.xy, quad.uv.zw, corner);
    out.color = quad.color;
    out.rect = quad.rect;
    out.texel = quad.uv;
    out.kind = quad.kind;
    out.level = quad.pad.x;
    out.bias = as_type<float>(quad.pad.y);
    out.analytic = quad.analytic;
    return out;
}

static float4 tile_paint(Out in, texture2d<float> atlas,
                              texture2d<float> picture, sampler smooth, const device float2* taps) {
    uint2 texel = uint2(in.position.xy - in.rect.xy + in.texel.xy);
    switch (in.kind) {
        case 0: return in.color;
        case 1: return in.color * atlas.read(texel).r;
        case 2: return picture.read(texel) * in.color.a;
        case 5: {
            // make_blur_1D_shader and make_blur_2D_shader
            float2 inv = float2(1.0 / float(picture.get_width()), 1.0 / float(picture.get_height()));
            const device float2* tap = taps + as_type<uint>(in.bias);
            float4 sum = float4(0.0);
            if (in.texel.x + in.texel.y == 0.0) {
                int wide = in.level == 9 ? 3 : 5;
                for (int at = 0; at < int(in.level); ++at) {
                    float2 away = float2(at % wide - wide / 2, at / wide - wide / 2);
                    sum += tap[at].y * picture.sample(smooth, (in.position.xy + away) * inv, level(0.0));
                }
            } else {
                for (uint at = 0; at < in.level; ++at) {
                    sum += tap[at].y * picture.sample(smooth, (in.position.xy + tap[at].x * in.texel.xy) * inv, level(0.0));
                }
            }
            return sum;
        }
        case 4: {
            // rect_blur_coverage_fn
            float2 coords = in.position.xy;
            float inverse = in.bias;
            float4 sides = float4(in.texel.xy - coords, coords - in.texel.zw);
            float2 coverage;
            if (in.level == 2) {
                // rrect_blur_coverage_fn, its edge size in the inverse's place
                float2 center = (in.texel.zw - in.texel.xy) * 0.5;
                float2 from = coords - in.texel.xy - center;
                float2 side = sign(from);
                float2 at = max(abs(from) - (center - inverse), 0.0) * side + inverse;
                return in.color * picture.read(uint2(at)).a;
            }
            float2 pos = max(sides.xy, sides.zw);
            coverage.x = picture.sample(smooth, float2(inverse * pos.x, 0.5), level(0.0)).a;
            coverage.y = picture.sample(smooth, float2(inverse * pos.y, 0.5), level(0.0)).a;
            return in.color * (coverage.x * coverage.y);
        }
        default: {
            float2 local = in.position.xy + in.color.xy;
            float2 coords = local * in.texel.xy + in.texel.zw;
            float2 inv = float2(1.0 / float(picture.get_width()), 1.0 / float(picture.get_height()));
            float4 texel = in.color.z != 0.0 ? picture.sample(smooth, coords * inv, bias(in.bias)) : picture.sample(smooth, coords * inv, level(0.0));
            return texel * in.color.a;
        }
    }
}
fragment float4 tile_fragment(Out in [[stage_in]], texture2d<float> atlas [[texture(0)]],
                              texture2d<float> picture [[texture(1)]], sampler smooth [[sampler(0)]],
                              const device Analytic* analytics [[buffer(2)]],
                              const device float2* taps [[buffer(3)]]) {
    float4 color = tile_paint(in, atlas, picture, smooth, taps);
    return in.analytic == 0 ? color : color * analytic_clip(analytics, in.analytic, in.position.xy);
}
// Skia Graphite's AnalyticRRectRenderStep (sksl_graphite_vert.sksl analytic_rrect_vertex_fn and
// sksl_graphite_frag.sksl analytic_rrect_coverage_fn), line for line in Metal.

struct Shape {
    float4 flags; float4 radii; float4 ltrb; float4 center; float4 offset;
    float4 color; float4 clip; float4 map; float4 inv;
    uint kind; uint picture; uint level; uint pad;
    uint analytic; uint spare0; uint spare1; uint spare2;
};

struct CornerVertex { float2 position; float2 normal; float normalScale; float centerWeight; };

constant float kHR2 = 0.70710678118654752440f;
constant CornerVertex kCorner[9] = {
    { float2(1.0, 0.0), float2(1.0, 0.0), 1.0, 0.0 },
    { float2(1.0, 0.0), float2(kHR2, kHR2), 1.0, 0.0 },
    { float2(0.0, 1.0), float2(kHR2, kHR2), 1.0, 0.0 },
    { float2(0.0, 1.0), float2(0.0, 1.0), 1.0, 0.0 },
    { float2(1.0, 0.0), float2(kHR2, kHR2), 0.0, 0.0 },
    { float2(0.0, 1.0), float2(kHR2, kHR2), 0.0, 0.0 },
    { float2(1.0, 0.0), float2(1.0, 0.0), -1.0, 0.0 },
    { float2(0.0, 1.0), float2(0.0, 1.0), -1.0, 0.0 },
    { float2(1.0, 0.0), float2(1.0, 0.0), -1.0, 1.0 },
};

struct ShapeOut {
    float4 position [[position]];
    float4 jacobian;
    float4 edgeDistances;
    float4 xRadii;
    float4 yRadii;
    float2 strokeParams;
    float2 perPixelControl;
    float2 local;
    uint instance [[flat]];
};

static float2 perp2(float2 v) { return float2(-v.y, v.x); }
static float cross_length_2d(float2 a, float2 b) { return determinant(float2x2(a, b)); }

static float3x3 inverse3(float3x3 m) {
    float a00 = m[0][0], a01 = m[0][1], a02 = m[0][2];
    float a10 = m[1][0], a11 = m[1][1], a12 = m[1][2];
    float a20 = m[2][0], a21 = m[2][1], a22 = m[2][2];
    float b01 = a22 * a11 - a12 * a21;
    float b11 = -a22 * a10 + a12 * a20;
    float b21 = a21 * a10 - a11 * a20;
    float det = a00 * b01 + a01 * b11 + a02 * b21;
    return float3x3(b01, (-a22 * a01 + a02 * a21), (a12 * a01 - a02 * a11),
                    b11, (a22 * a00 - a02 * a20), (-a12 * a00 + a02 * a10),
                    b21, (-a21 * a00 + a01 * a20), (a11 * a00 - a01 * a10)) * (1.0 / det);
}

vertex ShapeOut shape_vertex(uint vertexID [[vertex_id]], uint instance [[instance_id]],
                             const device Shape* shapes [[buffer(0)]], constant float2& size [[buffer(1)]]) {
    Shape shape = shapes[instance];
    uint cornerID = vertexID / 9;
    CornerVertex corner = kCorner[vertexID % 9];
    float2 position = corner.position;
    float2 normal = corner.normal;
    float normalScale = corner.normalScale;
    float centerWeight = corner.centerWeight;
    float4 xRadiiOrFlags = shape.flags;
    float4 radiiOrQuadXs = shape.radii;
    float4 ltrbOrQuadYs = shape.ltrb;
    float4 center = shape.center;
    float3x3 localToDevice = float3x3(float3(1.0, 0.0, 0.0), float3(0.0, 1.0, 0.0), float3(shape.offset.x, shape.offset.y, 1.0));

    ShapeOut out;
    float4 jacobian; float4 edgeDistances; float4 xRadii; float4 yRadii; float2 strokeParams; float2 perPixelControl;

    const float kMiterScale = 1.0;
    const float kBevelScale = 0.0;
    const float kRoundScale = 0.41421356237;
    const float kEpsilon = 0.00024;
    float joinScale = kMiterScale;
    uint nextID = (cornerID + 1) % 4;

    bool bidirectionalCoverage = center.z <= 0.0;
    bool deviceSpaceDistances = false;
    float4 xs, ys;
    float4 edgeAA = float4(1.0);
    bool strokedLine = false;
    if (xRadiiOrFlags.x < -1.0) {
        strokedLine = xRadiiOrFlags.y > 0.0;
        xs = strokedLine ? ltrbOrQuadYs.xxzz : ltrbOrQuadYs.xzzx;
        ys = ltrbOrQuadYs.yyww;
        if (xRadiiOrFlags.y < 0.0) {
            xRadii = -xRadiiOrFlags - 2.0;
            yRadii = radiiOrQuadXs;
            strokeParams = float2(0.0, 1.0);
        } else {
            xRadii = radiiOrQuadXs;
            yRadii = xRadii;
            strokeParams = xRadiiOrFlags.zw;
            joinScale = (strokeParams.y < 0.0) ? kRoundScale : sign(strokeParams.y);
        }
    } else if (any(xRadiiOrFlags > float4(0.0))) {
        xs = ltrbOrQuadYs.xzzx;
        ys = ltrbOrQuadYs.yyww;
        xRadii = xRadiiOrFlags;
        yRadii = radiiOrQuadXs;
        strokeParams = float2(0.0, -1.0);
    } else {
        xs = radiiOrQuadXs;
        ys = ltrbOrQuadYs;
        edgeAA = -xRadiiOrFlags;
        xRadii = float4(0.0);
        yRadii = float4(0.0);
        strokeParams = float2(0.0, 1.0);
        deviceSpaceDistances = true;
    }

    float2 cornerRadii = float2(xRadii[cornerID], yRadii[cornerID]);
    if (cornerID % 2 != 0) {
        cornerRadii = cornerRadii.yx;
    }
    float2 cornerAspectRatio = float2(1.0);
    if (all(cornerRadii > float2(0.0))) {
        joinScale = kRoundScale;
        cornerAspectRatio = cornerRadii.yx;
    }

    float4 dx = xs - xs.wxyz;
    float4 dy = ys - ys.wxyz;
    float4 invMag = 1.0 / max(abs(dx), max(abs(dy), float4(1.0)));
    dx *= invMag;
    dy *= invMag;
    float4 edgeSquaredLen = dx*dx + dy*dy;

    float4 edgeMask = sign(edgeSquaredLen);
    float4 edgeBias = float4(0.0);
    float2 strokeRadius = float2(strokeParams.x);
    if (any(edgeMask == float4(0.0))) {
        if (all(edgeMask == float4(0.0))) {
            dx = float4( 0.0, 1.0, 0.0, -1.0);
            dy = float4(-1.0, 0.0, 1.0,  0.0);
            edgeSquaredLen = float4(1.0);
        } else {
            bool triangle = (edgeMask[0] + edgeMask[1] + edgeMask[2] + edgeMask[3]) > 2.5;
            float4 edgeX = triangle ? dx.yzwx :  dy.yzwx;
            float4 edgeY = triangle ? dy.yzwx : -dx.yzwx;
            dx = mix(edgeX, dx, edgeMask);
            dy = mix(edgeY, dy, edgeMask);
            edgeSquaredLen = mix(edgeSquaredLen.yzwx, edgeSquaredLen, edgeMask);
            edgeAA = mix(edgeAA.yzwx, edgeAA, edgeMask);
            if (!triangle && joinScale == kBevelScale) {
                strokeRadius *= float2(edgeMask[cornerID], edgeMask[nextID]);
                edgeBias = (edgeMask - 1.0) * strokeParams.x;
                strokeParams.y = 1.0;
                joinScale = kMiterScale;
            }
        }
    }

    float4 inverseEdgeLen = rsqrt(edgeSquaredLen);
    dx *= inverseEdgeLen;
    dy *= inverseEdgeLen;

    float2 xAxis = -float2(dx[nextID], dy[nextID]);
    float2 yAxis =  float2(dx[cornerID], dy[cornerID]);
    float2 localPos;
    bool snapToCenter = false;
    if (normalScale < 0.0) {
        if (center.w < 0.0 || centerWeight * center.z != 0.0) {
            snapToCenter = true;
        } else {
            float localAARadius = center.w;
            float2 insetRadii = cornerRadii + (bidirectionalCoverage ? -strokeRadius : strokeRadius);
            if (joinScale == kMiterScale || any(insetRadii <= float2(localAARadius))) {
                localPos = (insetRadii - localAARadius);
            } else {
                localPos = insetRadii*position - localAARadius*normal;
            }
        }
    } else {
        localPos = (cornerRadii + strokeRadius) * (position + joinScale*position.yx);
    }

    if (snapToCenter) {
        localPos = center.xy;
    } else {
        localPos -= cornerRadii;
        localPos = float2(xs[cornerID], ys[cornerID]) + xAxis*localPos.x + yAxis*localPos.y;
    }

    edgeDistances = dy*(xs - localPos.x) - dx*(ys - localPos.y) + edgeBias;

    float3x3 deviceToLocal = inverse3(localToDevice);
    float3 devPos = localToDevice * float3(localPos, 1.0);
    jacobian = float4(deviceToLocal[0].xy - deviceToLocal[0].z*localPos,
                      deviceToLocal[1].xy - deviceToLocal[1].z*localPos);

    if (deviceSpaceDistances) {
        float4 gx = -dy*(deviceToLocal[0].x - deviceToLocal[0].z*xs) +
                     dx*(deviceToLocal[0].y - deviceToLocal[0].z*ys);
        float4 gy = -dy*(deviceToLocal[1].x - deviceToLocal[1].z*xs) +
                     dx*(deviceToLocal[1].y - deviceToLocal[1].z*ys);
        edgeDistances *= rsqrt(gx*gx + gy*gy);
        edgeDistances += (1 - edgeAA)*abs(devPos.z);
        bool subpixelCoverage = all(edgeAA == float4(1.0)) &&
                                dot(abs(dx*dx.yzwx + dy*dy.yzwx), float4(1.0)) < kEpsilon;
        if (subpixelCoverage) {
            float2 dim = edgeDistances.xy + edgeDistances.zw;
            perPixelControl.y = 1.0 + min(min(dim.x, dim.y), abs(devPos.z));
        } else {
            perPixelControl.y = 1.0 + abs(devPos.z);
        }
    }

    if (normalScale > 0.0 && devPos.z > 0.0) {
        float2x2 J = float2x2(jacobian.xy, jacobian.zw);
        float2 edgeAANormal = float2(edgeAA[cornerID], edgeAA[nextID]) * normal;
        float2 nx = cornerAspectRatio.x * edgeAANormal.x * perp2(-yAxis) * J;
        float2 ny = cornerAspectRatio.y * edgeAANormal.y * perp2( xAxis) * J;
        bool isMidVertex = all(edgeAANormal != float2(0));
        if (joinScale == kMiterScale && isMidVertex) {
            nx = normalize(nx);
            ny = normalize(ny);
            if (dot(nx, ny) < -0.8) {
                float s = sign(cross_length_2d(nx, ny));
                nx =  s*perp2(nx);
                ny = -s*perp2(ny);
            }
        }
        devPos.xy += devPos.z * normalize(nx + ny);
        if (deviceSpaceDistances) {
            edgeDistances -= devPos.z;
        } else {
            perPixelControl.y = -devPos.z;
        }
    } else if (!deviceSpaceDistances) {
        perPixelControl.y = 0.0;
    }

    perPixelControl.x = (centerWeight != 0.0) ? 1.0 : bidirectionalCoverage ? -1.0 : 0.0;

    if (strokedLine) {
        float2x2 m = float2x2(float2(dy[0], -dy[1]), float2(-dx[0], dx[1])) * float2x2(jacobian.xy, jacobian.zw);
        jacobian = float4(m[0], m[1]);
    }

    out.position = float4(devPos.x / size.x * 2.0 - 1.0, 1.0 - devPos.y / size.y * 2.0, 0.0, devPos.z);
    out.jacobian = jacobian;
    out.edgeDistances = edgeDistances;
    out.xRadii = xRadii;
    out.yRadii = yRadii;
    out.strokeParams = strokeParams;
    out.perPixelControl = perPixelControl;
    out.local = localPos;
    out.instance = instance;
    return out;
}

static float coverage_bias(float scale) { return 1.0 - 0.5 * scale; }

static float inverse_grad_len(float2 localGrad, float2x2 jacobian) {
    float2 devGrad = localGrad * jacobian;
    return rsqrt(dot(devGrad, devGrad));
}

static float2 elliptical_distance(float2 uv, float2 radii, float strokeRadius, float2x2 jacobian) {
    float2 invR2 = 1.0 / (radii * radii + strokeRadius*strokeRadius);
    float2 normUV = invR2 * uv;
    float invGradLength = inverse_grad_len(normUV, jacobian);
    float f = 0.5 * invGradLength * (dot(uv, normUV) - 1.0);
    float width = radii.x * strokeRadius * invR2.x * invGradLength;
    return float2(width - f, width + f);
}

static void corner_distance(thread float2& dist, float2x2 jacobian, float2 strokeParams,
                            float2 cornerEdgeDist, float2 xyFlip, float2 radii) {
    float2 uv = radii - cornerEdgeDist;
    if (all(uv > float2(0.0))) {
        if (all(radii > float2(0.0)) || (strokeParams.x > 0.0 && strokeParams.y < 0.0)) {
            float2 d = elliptical_distance(uv * xyFlip, radii, strokeParams.x, jacobian);
            d.y = (radii.x - strokeParams.x <= 0.0) ? 1.0 : -d.y;
            dist = min(dist, d);
        } else if (strokeParams.y == 0.0) {
            float bevelDist = (strokeParams.x - uv.x - uv.y) * inverse_grad_len(xyFlip, jacobian);
            dist.x = min(dist.x, bevelDist);
        }
    }
}

static void corner_distances(thread float2& d, float2x2 J, float2 stroke, float4 edgeDists, float4 xRadii, float4 yRadii) {
    corner_distance(d, J, stroke, edgeDists.xy, float2(-1.0, -1.0), float2(xRadii[0], yRadii[0]));
    corner_distance(d, J, stroke, edgeDists.zy, float2( 1.0, -1.0), float2(xRadii[1], yRadii[1]));
    corner_distance(d, J, stroke, edgeDists.zw, float2( 1.0,  1.0), float2(xRadii[2], yRadii[2]));
    corner_distance(d, J, stroke, edgeDists.xw, float2(-1.0,  1.0), float2(xRadii[3], yRadii[3]));
}

static float analytic_rrect_coverage(float4 coords, float4 jacobian, float4 edgeDistances, float4 xRadii,
                                     float4 yRadii, float2 strokeParams, float2 perPixelControl) {
    if (perPixelControl.x > 0.0) {
        return 1.0;
    } else if (perPixelControl.y > 1.0) {
        float2 outerDist = min(edgeDistances.xy, edgeDistances.zw);
        float c = min(outerDist.x, outerDist.y) * coords.w;
        float scale = (perPixelControl.y - 1.0) * coords.w;
        float bias = coverage_bias(scale);
        return saturate(scale * (c + bias));
    } else {
        float2x2 J = float2x2(jacobian.xy, jacobian.zw) * (1.0 / coords.w);
        float2 invGradLen = float2(inverse_grad_len(float2(1.0, 0.0), J), inverse_grad_len(float2(0.0, 1.0), J));
        float2 outerDist = invGradLen * (strokeParams.x + min(edgeDistances.xy, edgeDistances.zw));
        float2 d = float2(min(outerDist.x, outerDist.y), -1.0);
        float scale, bias;
        if (perPixelControl.x > -0.95) {
            float2 dim = invGradLen * (edgeDistances.xy + edgeDistances.zw + 2*strokeParams.xx);
            scale = min(min(dim.x, dim.y), 1.0);
            bias = coverage_bias(scale);
        } else {
            float2 strokeWidth = 2.0 * strokeParams.x * invGradLen;
            float2 innerDist = strokeWidth - outerDist;
            d.y = -max(innerDist.x, innerDist.y);
            if (strokeParams.x > 0.0) {
                float narrowStroke = min(strokeWidth.x, strokeWidth.y);
                float2 strokeDim = select(float2(narrowStroke), strokeWidth, innerDist >= float2(-0.5));
                scale = saturate(max(strokeDim.x, strokeDim.y));
                bias = coverage_bias(scale);
            } else {
                scale = bias = 1.0;
            }
        }
        corner_distances(d, J, strokeParams, edgeDistances, xRadii, yRadii);
        float outsetDist = min(perPixelControl.y, 0.0) * coords.w;
        float finalCoverage = scale * (min(d.x + outsetDist, -d.y) + bias);
        return saturate(finalCoverage);
    }
}


struct EdgeOut {
    float4 position [[position]];
    float4 edgeDistances;
    float2 local;
    uint instance [[flat]];
};

constant float2 kEdgeNormal[4] = { float2(1.0, 0.0), float2(kHR2, kHR2), float2(0.0, 1.0), float2(0.0, 0.0) };

vertex EdgeOut edge_vertex(uint vertexID [[vertex_id]], uint instance [[instance_id]],
                           const device Shape* shapes [[buffer(0)]], constant float2& size [[buffer(1)]]) {
    Shape shape = shapes[instance];
    uint cornerID = vertexID / 4;
    float2 normal = kEdgeNormal[vertexID % 4];
    float4 edgeAA = shape.flags;
    float4 xs = shape.radii;
    float4 ys = shape.ltrb;
    float3x3 localToDevice = float3x3(float3(1.0, 0.0, 0.0), float3(0.0, 1.0, 0.0), float3(shape.offset.x, shape.offset.y, 1.0));
    float4 edgeDistances;
    uint nextID = (cornerID + 1) % 4;
    float4 dx = xs - xs.wxyz;
    float4 dy = ys - ys.wxyz;
    float4 invMag = 1.0 / max(abs(dx), max(abs(dy), float4(1.0)));
    dx *= invMag;
    dy *= invMag;
    float4 edgeSquaredLen = dx*dx + dy*dy;
    float4 edgeMask = sign(edgeSquaredLen);
    if (any(edgeMask == float4(0.0))) {
        if (all(edgeMask == float4(0.0))) {
            dx = float4( 0.0, 1.0, 0.0, -1.0);
            dy = float4(-1.0, 0.0, 1.0,  0.0);
            edgeSquaredLen = float4(1.0);
        } else {
            bool triangle = (edgeMask[0] + edgeMask[1] + edgeMask[2] + edgeMask[3]) > 2.5;
            float4 edgeX = triangle ? dx.yzwx :  dy.yzwx;
            float4 edgeY = triangle ? dy.yzwx : -dx.yzwx;
            dx = mix(edgeX, dx, edgeMask);
            dy = mix(edgeY, dy, edgeMask);
            edgeSquaredLen = mix(edgeSquaredLen.yzwx, edgeSquaredLen, edgeMask);
            edgeAA = mix(edgeAA.yzwx, edgeAA, edgeMask);
        }
    }
    float4 inverseEdgeLen = rsqrt(edgeSquaredLen);
    dx *= inverseEdgeLen;
    dy *= inverseEdgeLen;
    float2 xAxis = -float2(dx[nextID], dy[nextID]);
    float2 yAxis =  float2(dx[cornerID], dy[cornerID]);
    float2 localPos = float2(xs[cornerID], ys[cornerID]);
    edgeDistances = dy*(xs - localPos.x) - dx*(ys - localPos.y);
    float3x3 deviceToLocal = inverse3(localToDevice);
    float3 devPos = localToDevice * float3(localPos, 1.0);
    float4 gx = -dy*(deviceToLocal[0].x - deviceToLocal[0].z*xs) +
                 dx*(deviceToLocal[0].y - deviceToLocal[0].z*ys);
    float4 gy = -dy*(deviceToLocal[1].x - deviceToLocal[1].z*xs) +
                 dx*(deviceToLocal[1].y - deviceToLocal[1].z*ys);
    edgeDistances *= rsqrt(gx*gx + gy*gy);
    edgeDistances += (1.5 - edgeAA)*abs(devPos.z);
    if (any(normal != float2(0.0)) && devPos.z > 0.0) {
        float2x2 J = float2x2(deviceToLocal[0].xy - deviceToLocal[0].z*localPos,
                              deviceToLocal[1].xy - deviceToLocal[1].z*localPos);
        float2 edgeAANormal = float2(edgeAA[cornerID], edgeAA[nextID]) * normal;
        float2 nx = edgeAANormal.x * perp2(-yAxis) * J;
        float2 ny = edgeAANormal.y * perp2( xAxis) * J;
        bool isMidVertex = all(edgeAANormal != float2(0));
        if (isMidVertex) {
            nx = normalize(nx);
            ny = normalize(ny);
            if (dot(nx, ny) < -0.8) {
                float s = sign(cross_length_2d(nx, ny));
                nx =  s*perp2(nx);
                ny = -s*perp2(ny);
            }
        }
        devPos.xy += devPos.z * normalize(nx + ny);
        edgeDistances -= devPos.z;
    }
    EdgeOut out;
    out.position = float4(devPos.x / size.x * 2.0 - 1.0, 1.0 - devPos.y / size.y * 2.0, 0.0, devPos.z);
    out.edgeDistances = edgeDistances;
    out.local = localPos;
    out.instance = instance;
    return out;
}

struct Ramp {
    float4 colors[8]; float4 offsets[2]; float4 across; float4 down; int4 dither;
    uint count; uint spread; uint radial; uint dithered;
};

// Skia's 8x8 dither table (DitherUtils.cpp MakeDitherLUT), row by row.
static uchar dither_entry(uint x, uint y) {
    uint m = (y & 1) << 5 | (x & 1) << 4 | (y & 2) << 2 | (x & 2) << 1 | (y & 4) >> 1 | (x & 4) >> 2;
    float value = float(m) * (1.0f / 64.0f) - (63.0f / 128.0f);
    return uchar((value + 0.5f) * 255.f + 0.5f);
}

static int tile_local(int v, int size, int border) {
    if (size <= 0) { return v; }
    int inner = size - 2 * border;
    int index = v < border ? 0 : (v - border) / inner;
    return v - index * inner;
}

// sk_linear_grad_8_shader / sk_radial_grad_8_shader with clamp, repeat or mirror, then sk_dither.
static float4 ramp_paint(const device Ramp& ramp, float2 at) {
    float2 t;
    float ux = ramp.across.x * at.x + ramp.across.y * at.y + ramp.across.z;
    if (ramp.radial != 0) {
        float uy = ramp.down.x * at.y + ramp.down.y;
        t = float2(length(float2(ux, uy)), 1);
    } else {
        t = float2(ux + 0.00001, 1);
    }
    if (ramp.spread == 0) {
        t.x = saturate(t.x);
    } else if (ramp.spread == 1) {
        t.x = fract(t.x);
    } else {
        float t_1 = t.x - 1;
        t.x = abs(t_1 - 2 * floor(t_1 * 0.5) - 1);
    }
    uint count = ramp.count;
    float4 color;
    float o0 = ramp.offsets[0][0];
    if (t.x <= o0) {
        color = float4(ramp.colors[0]);
    } else {
        color = float4(ramp.colors[count - 1]);
        for (uint i = 1; i < count; i++) {
            float lo = ramp.offsets[(i - 1) / 4][(i - 1) % 4];
            float hi = ramp.offsets[i / 4][i % 4];
            if (t.x < hi) {
                color = float4(mix(ramp.colors[i - 1], ramp.colors[i], (t.x - lo) / (hi - lo)));
                break;
            }
        }
    }
    if (ramp.dithered != 0) {
        int x = tile_local(int(floor(at.x)) + ramp.dither.x, ramp.dither.z, 1);
        int y = tile_local(int(floor(at.y)) + ramp.dither.y, ramp.dither.w, 1);
        float value = float(dither_entry(uint(x) & 7, uint(y) & 7)) / 255.0f - 0.5f;
        float range = 1.0f / 255.0f;
        color = float4(clamp(color.rgb + value * range, 0.0f, color.a), color.a);
    }
    return color;
}

static float4 shape_paint(Shape shape, float2 local, texture2d<float> picture, sampler smooth) {
    if (shape.kind == 1) {
        float2 coords = local * shape.map.xy + shape.map.zw;
        return (shape.level != 0 ? picture.sample(smooth, coords * shape.inv.xy, bias(as_type<float>(shape.pad))) : picture.sample(smooth, coords * shape.inv.xy, level(0.0))) * shape.color.a;
    }
    return shape.color;
}

static bool clipped(Shape shape, float2 at) {
    return at.x < shape.clip.x || at.y < shape.clip.y || at.x >= shape.clip.z || at.y >= shape.clip.w;
}

fragment float4 shape_fragment(ShapeOut in [[stage_in]], const device Shape* shapes [[buffer(0)]],
                               const device Ramp* ramps [[buffer(1)]], const device Analytic* analytics [[buffer(2)]],
                               texture2d<float> picture [[texture(1)]], sampler smooth [[sampler(0)]]) {
    Shape shape = shapes[in.instance];
    if (clipped(shape, in.position.xy)) {
        discard_fragment();
    }
    float coverage = analytic_rrect_coverage(in.position, in.jacobian, in.edgeDistances, in.xRadii, in.yRadii,
                                             in.strokeParams, in.perPixelControl);
    if (shape.analytic != 0) {
        coverage *= analytic_clip(analytics, shape.analytic, in.position.xy);
    }
    if (shape.kind == 2) {
        return ramp_paint(ramps[shape.picture], in.position.xy - shape.offset.xy) * coverage;
    }
    return shape_paint(shape, in.local, picture, smooth) * coverage;
}

fragment float4 edge_fragment(EdgeOut in [[stage_in]], const device Shape* shapes [[buffer(0)]],
                              const device Analytic* analytics [[buffer(2)]],
                              texture2d<float> picture [[texture(1)]], sampler smooth [[sampler(0)]]) {
    Shape shape = shapes[in.instance];
    if (clipped(shape, in.position.xy)) {
        discard_fragment();
    }
    float2 outerDist = min(in.edgeDistances.xy, in.edgeDistances.zw);
    float coverage = saturate(min(outerDist.x, outerDist.y) * in.position.w);
    if (shape.analytic != 0) {
        coverage *= analytic_clip(analytics, shape.analytic, in.position.xy);
    }
    return shape_paint(shape, in.local, picture, smooth) * coverage;
}

";

/// What every draw of the process uses, made at the first and let go of [`IDLE`] after the last.
struct Kit {
    channel: Arc<Channel>,
    pipeline: Id,
    rrect: Id,
    edge: Id,
    rrect_indices: Id,
    edge_indices: Id,
    sampler: Id,
}

unsafe impl Send for Kit {}
unsafe impl Sync for Kit {}

impl Drop for Kit {
    fn drop(&mut self) {
        unsafe {
            for made in [self.sampler, self.pipeline, self.rrect, self.edge, self.rrect_indices, self.edge_indices] {
                msg_void(made, sel("release"));
            }
        }
        RELEASED.fetch_add(1, Ordering::Relaxed);
    }
}

static KIT: Mutex<Option<(Arc<Kit>, Instant)>> = Mutex::new(None);
static MADE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);
static DRAWN: AtomicU64 = AtomicU64::new(0);

/// Whether the GPU is held for tiles, how many times it was made and let go of, and how many
/// draws it made.
pub fn census() -> (bool, u64, u64, u64) {
    let (made, released) = (MADE.load(Ordering::Relaxed), RELEASED.load(Ordering::Relaxed));
    (made > released, made, released, DRAWN.load(Ordering::Relaxed))
}

/// Has the window's Metal, its strips and the tiles draw through one device and queue.
pub fn share_device() {
    channel::share();
}

impl Kit {
    fn get() -> Option<Arc<Self>> {
        let mut kept = KIT.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((kit, last)) = kept.as_mut() {
            *last = Instant::now();
            return Some(Arc::clone(kit));
        }
        let kit = Arc::new(unsafe { Self::make() }?);
        MADE.fetch_add(1, Ordering::Relaxed);
        *kept = Some((Arc::clone(&kit), Instant::now()));
        std::thread::Builder::new().name("bunny-gpu-idle".into()).spawn(watch).ok()?;
        Some(kit)
    }

    unsafe fn make() -> Option<Self> {
        let channel = channel::open()?;
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let made = Self::build(channel.device);
            objc_autoreleasePoolPop(pool);
            let [pipeline, rrect, edge, rrect_indices, edge_indices, sampler] =
                made.inspect_err(|reason| eprintln!("bunny_ui tiles: {reason}")).ok()?;
            Some(Self { channel, pipeline, rrect, edge, rrect_indices, edge_indices, sampler })
        }
    }

    unsafe fn build(device: Id) -> Result<[Id; 6], String> {
        unsafe {
            let mut error: Id = null_mut();
            let options = msg_id(msg_id(class("MTLCompileOptions"), sel("alloc")), sel("init"));
            // as Dawn compiles Chrome's shaders
            msg_void_bool(options, sel("setFastMathEnabled:"), 1);
            let library = msg_id_id_id_ptr(
                device,
                sel("newLibraryWithSource:options:error:"),
                ns_string(SHADERS),
                options,
                &mut error,
            );
            msg_void(options, sel("release"));
            if library.is_null() {
                return Err(format!("shader compile failed: {}", error_message(error)));
            }
            let made = [("tile_vertex", "tile_fragment"), ("shape_vertex", "shape_fragment"), ("edge_vertex", "edge_fragment")]
                .map(|(vertex, fragment)| build_pipeline(device, library, vertex, fragment, PIXEL_FORMAT_BGRA8, PassBlend::Premultiplied));
            msg_void(library, sel("release"));
            let mut pipelines = Vec::with_capacity(3);
            let mut failure = None;
            for pipeline in made {
                match pipeline {
                    Ok(pipeline) => pipelines.push(pipeline),
                    Err(reason) => failure = Some(reason),
                }
            }
            let rrect_indices = buffer(device, &RRECT_INDICES);
            let edge_indices = buffer(device, &EDGE_INDICES);
            let descriptor = msg_id(msg_id(class("MTLSamplerDescriptor"), sel("alloc")), sel("init"));
            msg_void_u64(descriptor, sel("setMinFilter:"), FILTER_LINEAR);
            msg_void_u64(descriptor, sel("setMagFilter:"), FILTER_LINEAR);
            msg_void_u64(descriptor, sel("setMipFilter:"), MIP_FILTER_LINEAR);
            msg_void_u64(descriptor, sel("setSAddressMode:"), ADDRESS_CLAMP_TO_EDGE);
            msg_void_u64(descriptor, sel("setTAddressMode:"), ADDRESS_CLAMP_TO_EDGE);
            let sampler = Owned(msg_id_arg(device, sel("newSamplerStateWithDescriptor:"), descriptor));
            msg_void(descriptor, sel("release"));
            let pipelines: Vec<Owned> = pipelines.into_iter().map(Owned).collect();
            if let Some(reason) = failure {
                return Err(reason);
            }
            let (Some(rrect_indices), Some(edge_indices)) = (rrect_indices, edge_indices) else {
                return Err("no index buffers".to_string());
            };
            if sampler.0.is_null() {
                return Err("no sampler".to_string());
            }
            let [pipeline, rrect, edge] = <[Owned; 3]>::try_from(pipelines).map_err(|_| "missing pipelines".to_string())?;
            Ok([pipeline, rrect, edge, rrect_indices, edge_indices, sampler].map(Owned::into_raw))
        }
    }
}

/// Lets go of the kit once it has gone [`IDLE`] without a draw; draws under way keep theirs.
fn watch() {
    loop {
        std::thread::sleep(IDLE / 2);
        let mut kept = KIT.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.as_ref().is_none_or(|(_, last)| last.elapsed() >= IDLE) {
            let gone = kept.take();
            drop(kept);
            drop(gone);
            return;
        }
    }
}

/// An object this module made and lets go of.
struct Owned(Id);

impl Owned {
    /// The object, no longer let go of here.
    fn into_raw(self) -> Id {
        let raw = self.0;
        std::mem::forget(self);
        raw
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { msg_void(self.0, sel("release")) };
        }
    }
}

/// A shared-storage texture of `format` holding `bytes`, rows `per_row` bytes apart.
unsafe fn texture(device: Id, format: u64, (width, height): (u32, u32), bytes: &[u8], per_row: u32) -> Option<Owned> {
    unsafe { texture_levels(device, format, (width, height), bytes, per_row, false) }
}

/// [`texture`], with room for its mipmaps when `mipmapped`.
unsafe fn texture_levels(
    device: Id,
    format: u64,
    (width, height): (u32, u32),
    bytes: &[u8],
    per_row: u32,
    mipmapped: bool,
) -> Option<Owned> {
    unsafe {
        let descriptor = msg_id_u64_u64_u64_bool(
            class("MTLTextureDescriptor"),
            sel("texture2DDescriptorWithPixelFormat:width:height:mipmapped:"),
            format,
            u64::from(width.max(1)),
            u64::from(height.max(1)),
            i8::from(mipmapped),
        );
        msg_void_u64(descriptor, sel("setUsage:"), TEXTURE_USAGE_SHADER_READ);
        msg_void_u64(descriptor, sel("setStorageMode:"), STORAGE_MODE_SHARED);
        let texture = Owned(msg_id_arg(device, sel("newTextureWithDescriptor:"), descriptor));
        if texture.0.is_null() {
            return None;
        }
        if width > 0 && height > 0 {
            msg_void_region_u64_ptr_u64(
                texture.0,
                sel("replaceRegion:mipmapLevel:withBytes:bytesPerRow:"),
                MTLRegion {
                    origin: MTLOrigin { x: 0, y: 0, z: 0 },
                    size: MTLSize { width: u64::from(width), height: u64::from(height), depth: 1 },
                },
                0,
                bytes.as_ptr().cast(),
                u64::from(per_row),
            );
        }
        Some(texture)
    }
}

/// `AnalyticRRectRenderStep`'s triangle strip over its 36 vertices, nine a corner.
const RRECT_INDICES: [u16; 69] = {
    const TL: u16 = 0;
    const TR: u16 = 9;
    const BR: u16 = 18;
    const BL: u16 = 27;
    [
        TL, TL + 4, TL + 1, TL + 5, TL + 2, TL + 3, TL + 5,
        TR, TR + 4, TR + 1, TR + 5, TR + 2, TR + 3, TR + 5,
        BR, BR + 4, BR + 1, BR + 5, BR + 2, BR + 3, BR + 5,
        BL, BL + 4, BL + 1, BL + 5, BL + 2, BL + 3, BL + 5,
        TL, TL + 4,
        TL + 4, TL + 6, TL + 5, TL + 7,
        TR + 4, TR + 6, TR + 5, TR + 7,
        BR + 4, BR + 6, BR + 5, BR + 7,
        BL + 4, BL + 6, BL + 5, BL + 7,
        TL + 4, TL + 6,
        TL + 6, TL + 8, TL + 7, TL + 7, TR + 8,
        TR + 6, TR + 8, TR + 7, TR + 7, BR + 8,
        BR + 6, BR + 8, BR + 7, BR + 7, BL + 8,
        BL + 6, BL + 8, BL + 7, BL + 7, TL + 8,
        TL + 6,
    ]
};

/// `PerEdgeAAQuadRenderStep`'s triangle strip over its 16 vertices, four a corner.
const EDGE_INDICES: [u16; 29] = {
    const TL: u16 = 0;
    const TR: u16 = 4;
    const BR: u16 = 8;
    const BL: u16 = 12;
    [
        TL + 1, TL + 2, TL + 3, TR, TR + 3, TR + 1,
        TR + 1, TR + 2, TR + 3, BR, BR + 3, BR + 1,
        BR + 1, BR + 2, BR + 3, BL, BL + 3, BL + 1,
        BL + 1, BL + 2, BL + 3, TL, TL + 3, TL + 1,
        TL + 3,
        TL + 3, TR + 3, BL + 3, BR + 3,
    ]
};

const PRIMITIVE_TRIANGLE_STRIP: u64 = 4;
const INDEX_TYPE_U16: u64 = 0;

/// A buffer holding `items`, none when empty or the device has no room.
unsafe fn buffer<T>(device: Id, items: &[T]) -> Option<Owned> {
    let length = std::mem::size_of_val(items);
    let spare = [0u8; 16];
    let bytes: *const c_void = if length < 16 { spare.as_ptr().cast() } else { items.as_ptr().cast() };
    let made = unsafe { Owned(msg_id_ptr_u64_u64(device, sel("newBufferWithBytes:length:options:"), bytes, if length < 16 { 16 } else { length as u64 }, 0)) };
    (!made.0.is_null()).then_some(made)
}

/// A private BGRA texture a layer draws into and the one under it reads.
unsafe fn layer_texture(device: Id, (width, height): (u32, u32)) -> Option<Owned> {
    unsafe {
        let descriptor = msg_id_u64_u64_u64_bool(
            class("MTLTextureDescriptor"),
            sel("texture2DDescriptorWithPixelFormat:width:height:mipmapped:"),
            PIXEL_FORMAT_BGRA8,
            u64::from(width.max(1)),
            u64::from(height.max(1)),
            0,
        );
        msg_void_u64(descriptor, sel("setUsage:"), TEXTURE_USAGE_RENDER_TARGET | TEXTURE_USAGE_SHADER_READ);
        msg_void_u64(descriptor, sel("setStorageMode:"), STORAGE_MODE_PRIVATE);
        let texture = Owned(msg_id_arg(device, sel("newTextureWithDescriptor:"), descriptor));
        (!texture.0.is_null()).then_some(texture)
    }
}

/// Held while a tile is drawn: the driver keeps working memory for every command buffer open at
/// once, some 5 MB each, and a tile takes the GPU about a millisecond.
static DRAWING: Mutex<()> = Mutex::new(());

/// Draws `plan` into `target`, a BGRA texture `size` pixels large, cleared first; its layers
/// into textures of their own first.
unsafe fn encode(kit: &Kit, plan: &Plan, target: Id, size: (u32, u32)) -> bool {
    let device = kit.channel.device;
    let _alone = DRAWING.lock().unwrap_or_else(PoisonError::into_inner);
    unsafe {
        let (width, height) = plan.atlas;
        let mut atlas_bytes = vec![0u8; width as usize * height as usize];
        for (mask, (x, y)) in plan.masks.iter().map(|(mask, at)| (mask, *at)) {
            for row in 0..mask.height {
                let to = (y as usize + row) * width as usize + x as usize;
                atlas_bytes[to..to + mask.width].copy_from_slice(&mask.alpha[row * mask.width..(row + 1) * mask.width]);
            }
        }
        let Some(atlas) = texture(device, PIXEL_FORMAT_R8, plan.atlas, &atlas_bytes, width.max(1)) else {
            return false;
        };
        let mut pictures = Vec::with_capacity(plan.pictures.len());
        let mut mipmapped = Vec::new();
        for (picture, smaller) in &plan.pictures {
            let bytes: Vec<u8> = picture.pixels.iter().flat_map(|pixel| pixel.premultiplied()).collect();
            let size = (picture.width, picture.height);
            let Some(made) = texture_levels(device, PIXEL_FORMAT_RGBA8, size, &bytes, picture.width * 4, *smaller)
            else {
                return false;
            };
            if *smaller {
                mipmapped.push(made.0);
            }
            pictures.push(made);
        }
        let Some(blank) = texture(device, PIXEL_FORMAT_RGBA8, (1, 1), &[0; 4], 4) else {
            return false;
        };
        let mut layers: Vec<Option<Owned>> = Vec::with_capacity(plan.layers.len());
        for (index, layer) in plan.layers.iter().enumerate() {
            if index == 0 || !plan.order.contains(&index) {
                layers.push(None);
                continue;
            }
            let Some(made) = layer_texture(device, layer.size()) else {
                return false;
            };
            layers.push(Some(made));
        }
        let Some(ramps) = buffer(device, &plan.ramps) else {
            return false;
        };
        let Some(analytics) = buffer(device, &plan.analytics) else {
            return false;
        };
        let Some(taps) = buffer(device, &plan.taps) else {
            return false;
        };
        let command = msg_id(kit.channel.queue, sel("commandBuffer"));
        if command.is_null() {
            return false;
        }
        if !mipmapped.is_empty() {
            let blit = msg_id(command, sel("blitCommandEncoder"));
            if blit.is_null() {
                return false;
            }
            for texture in mipmapped {
                msg_void_id(blit, sel("generateMipmapsForTexture:"), texture);
            }
            msg_void(blit, sel("endEncoding"));
        }
        for &index in &plan.order {
            let layer = &plan.layers[index];
            let (into, extent) = match &layers[index] {
                Some(made) => (made.0, layer.size()),
                None => (target, size),
            };
            let (Some(quads), Some(shapes)) = (buffer(device, &layer.quads), buffer(device, &layer.shapes)) else {
                return false;
            };
            let pass = msg_id(class("MTLRenderPassDescriptor"), sel("renderPassDescriptor"));
            let attachment = msg_id_u64(msg_id(pass, sel("colorAttachments")), sel("objectAtIndexedSubscript:"), 0);
            msg_void_id(attachment, sel("setTexture:"), into);
            msg_void_u64(attachment, sel("setLoadAction:"), LOAD_ACTION_CLEAR);
            msg_void_clear_color(attachment, sel("setClearColor:"), MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 0.0 });
            msg_void_u64(attachment, sel("setStoreAction:"), STORE_ACTION_STORE);
            let encoder = msg_id_arg(command, sel("renderCommandEncoderWithDescriptor:"), pass);
            if encoder.is_null() {
                return false;
            }
            #[allow(clippy::cast_precision_loss, reason = "a tile's size")]
            let extent = [extent.0 as f32, extent.1 as f32];
            msg_void_ptr_u64_u64(encoder, sel("setVertexBytes:length:atIndex:"), extent.as_ptr().cast(), 8, 1);
            msg_void_id_u64(encoder, sel("setFragmentTexture:atIndex:"), atlas.0, 0);
            msg_void_id_u64(encoder, sel("setFragmentSamplerState:atIndex:"), kit.sampler, 0);
            msg_void_id_u64_u64(encoder, sel("setFragmentBuffer:offset:atIndex:"), analytics.0, 0, 2);
            msg_void_id_u64_u64(encoder, sel("setFragmentBuffer:offset:atIndex:"), taps.0, 0, 3);
            for batch in &layer.batches {
                let bound = match batch.picture {
                    Some(picture) if picture & LAYER_BIT != 0 => {
                        layers.get((picture & !LAYER_BIT) as usize).and_then(Option::as_ref).map_or(blank.0, |made| made.0)
                    }
                    Some(picture) => pictures.get(picture as usize).map_or(blank.0, |made| made.0),
                    None => blank.0,
                };
                msg_void_id_u64(encoder, sel("setFragmentTexture:atIndex:"), bound, 1);
                let count = (batch.end - batch.start) as u64;
                match batch.step {
                    Step::Quads => {
                        msg_void_id(encoder, sel("setRenderPipelineState:"), kit.pipeline);
                        msg_void_id_u64_u64(encoder, sel("setVertexBuffer:offset:atIndex:"), quads.0, 0, 0);
                        msg_void_u64x5(
                            encoder,
                            sel("drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"),
                            PRIMITIVE_TRIANGLE,
                            0,
                            6,
                            count,
                            batch.start as u64,
                        );
                    }
                    Step::RRect | Step::EdgeQuad => {
                        let (pipeline, indices, length) = if batch.step == Step::RRect {
                            (kit.rrect, kit.rrect_indices, RRECT_INDICES.len())
                        } else {
                            (kit.edge, kit.edge_indices, EDGE_INDICES.len())
                        };
                        msg_void_id(encoder, sel("setRenderPipelineState:"), pipeline);
                        msg_void_id_u64_u64(encoder, sel("setVertexBuffer:offset:atIndex:"), shapes.0, 0, 0);
                        msg_void_id_u64_u64(encoder, sel("setFragmentBuffer:offset:atIndex:"), shapes.0, 0, 0);
                        msg_void_id_u64_u64(encoder, sel("setFragmentBuffer:offset:atIndex:"), ramps.0, 0, 1);
                        msg_draw_indexed(
                            encoder,
                            sel("drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:baseVertex:baseInstance:"),
                            PRIMITIVE_TRIANGLE_STRIP,
                            length as u64,
                            INDEX_TYPE_U16,
                            indices,
                            0,
                            count,
                            0,
                            batch.start as u64,
                        );
                    }
                }
            }
            msg_void(encoder, sel("endEncoding"));
        }
        msg_void(command, sel("commit"));
        msg_void(command, sel("waitUntilCompleted"));
        let done = msg_u64(command, sel("status")) == STATUS_COMPLETED;
        if done {
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        done
    }
}

/// What a tile of a stream draws on the GPU, ready to draw into its surface.
pub struct Prepared {
    plan: Plan,
    size: (u32, u32),
}

/// The part of `stream` that `cut` holds (left, top, width, height of its pixels), ready to
/// draw; none when the stream holds what this module does not draw.
pub fn prepare(stream: &Stream, cut: [u32; 4]) -> Option<Prepared> {
    let size = (cut[2], cut[3]);
    let plan = Plan::of(stream, (i64::from(cut[0]), i64::from(cut[1])), size).ok()?;
    Some(Prepared { plan, size })
}

impl Prepared {
    /// Draws into `surface`, premultiplied BGRA of the cut's size: false when the GPU failed,
    /// and the surface is then to be written otherwise.
    pub fn draw_into(&self, surface: &Surface) -> bool {
        let size = self.size;
        if surface.size() != (size.0 as usize, size.1 as usize) {
            return false;
        }
        let Some(kit) = Kit::get() else {
            return false;
        };
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let descriptor = msg_id_u64_u64_u64_bool(
                class("MTLTextureDescriptor"),
                sel("texture2DDescriptorWithPixelFormat:width:height:mipmapped:"),
                PIXEL_FORMAT_BGRA8,
                u64::from(size.0),
                u64::from(size.1),
                0,
            );
            msg_void_u64(descriptor, sel("setUsage:"), TEXTURE_USAGE_RENDER_TARGET);
            msg_void_u64(descriptor, sel("setStorageMode:"), STORAGE_MODE_SHARED);
            let target = Owned(msg_id_id_id_u64(
                kit.channel.device,
                sel("newTextureWithDescriptor:iosurface:plane:"),
                descriptor,
                surface.raw,
                0,
            ));
            let drawn = !target.0.is_null() && encode(&kit, &self.plan, target.0, size);
            drop(target);
            objc_autoreleasePoolPop(pool);
            drawn
        }
    }
}

/// `stream` drawn whole on the GPU and read back, straight; none when it holds what this module
/// does not draw.
pub fn draw(stream: &Stream) -> Option<Pixmap> {
    let area = stream.surface().area();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a surface's size")]
    let size = ((area.right - area.left) as u32, (area.bottom - area.top) as u32);
    if size.0 == 0 || size.1 == 0 {
        return None;
    }
    let plan = Plan::of(stream, (0, 0), size).ok()?;
    let kit = Kit::get()?;
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let descriptor = msg_id_u64_u64_u64_bool(
            class("MTLTextureDescriptor"),
            sel("texture2DDescriptorWithPixelFormat:width:height:mipmapped:"),
            PIXEL_FORMAT_BGRA8,
            u64::from(size.0),
            u64::from(size.1),
            0,
        );
        msg_void_u64(descriptor, sel("setUsage:"), TEXTURE_USAGE_RENDER_TARGET);
        msg_void_u64(descriptor, sel("setStorageMode:"), STORAGE_MODE_SHARED);
        let target = Owned(msg_id_arg(kit.channel.device, sel("newTextureWithDescriptor:"), descriptor));
        let mut bytes = vec![0u8; size.0 as usize * size.1 as usize * 4];
        let drawn = !target.0.is_null() && encode(&kit, &plan, target.0, size);
        if drawn {
            msg_void_ptr_u64_region_u64(
                target.0,
                sel("getBytes:bytesPerRow:fromRegion:mipmapLevel:"),
                bytes.as_mut_ptr().cast(),
                u64::from(size.0) * 4,
                MTLRegion {
                    origin: MTLOrigin { x: 0, y: 0, z: 0 },
                    size: MTLSize { width: u64::from(size.0), height: u64::from(size.1), depth: 1 },
                },
                0,
            );
        }
        drop(target);
        objc_autoreleasePoolPop(pool);
        drawn.then(|| Pixmap {
            width: size.0,
            height: size.1,
            pixels: bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|[b, g, r, a]| Rgba::from_premultiplied([*r, *g, *b, *a]))
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use bunny_ui::render::web::{Area, Cpu, Recorder, Backend};

    use super::*;

    fn page(width: u32, height: u32) -> Recorder {
        Recorder::new(Drawn::Page { width, height })
    }

    fn area(left: f64, top: f64, right: f64, bottom: f64) -> Area {
        Area { left, top, right, bottom }
    }

    #[test]
    fn opaque_fills_on_whole_pixels_draw_what_the_cpu_draws() {
        let mut recorder = page(64, 48);
        recorder.push(Command::Fill { area: area(0.0, 0.0, 64.0, 48.0), color: Rgba::WHITE });
        recorder.push(Command::Fill { area: area(3.0, 5.0, 40.0, 30.0), color: Rgba::opaque(10, 200, 30) });
        recorder.push(Command::PushClip(area(10.0, 10.0, 20.0, 20.0)));
        recorder.push(Command::Fill { area: area(0.0, 0.0, 64.0, 48.0), color: Rgba::opaque(200, 0, 90) });
        recorder.push(Command::PopClip);
        let stream = recorder.finish();
        if channel::open().is_none() {
            return;
        }
        let drawn = draw(&stream).expect("drawn on the GPU");
        assert_eq!(drawn, Cpu::alone().execute(&stream));
    }

    #[test]
    fn translucent_fills_blend_in_float() {
        let mut recorder = page(8, 1);
        recorder.push(Command::Fill { area: area(0.0, 0.0, 8.0, 1.0), color: Rgba::opaque(0x12, 0x34, 0x56) });
        recorder.push(Command::Fill { area: area(0.0, 0.0, 8.0, 1.0), color: Rgba::new(201, 17, 99, 99) });
        if channel::open().is_none() {
            return;
        }
        let drawn = draw(&recorder.finish()).expect("drawn on the GPU");
        let blend = |source: f64, under: f64| (source * 99.0 / 255.0 + under * (1.0 - 99.0 / 255.0) + 0.5).floor();
        let pixel = drawn.pixels[0];
        assert_eq!(
            [f64::from(pixel.r), f64::from(pixel.g), f64::from(pixel.b)],
            [blend(201.0, 18.0), blend(17.0, 52.0), blend(99.0, 86.0)]
        );
    }

    #[test]
    fn a_fill_between_pixels_is_drawn_with_coverage() {
        let mut recorder = page(8, 8);
        recorder.push(Command::Fill { area: area(0.0, 0.0, 8.0, 8.0), color: Rgba::WHITE });
        recorder.push(Command::Fill { area: area(0.5, 0.0, 8.0, 8.0), color: Rgba::BLACK });
        let stream = recorder.finish();
        assert!(draws(&stream));
        if channel::open().is_none() {
            return;
        }
        let drawn = draw(&stream).expect("drawn on the GPU");
        assert_eq!(drawn.pixels[0], Rgba::opaque(128, 128, 128));
        assert_eq!(drawn.pixels[1], Rgba::BLACK);
    }

    #[test]
    fn a_rounded_clip_cuts_glyphs_and_turns_a_covering_fill_into_its_shape() {
        use bunny_ui::render::web::Rounded;
        let shape = Rounded::new(area(2.0, 2.0, 30.0, 30.0), [(8.0, 8.0); 4]);
        let mut recorder = page(32, 32);
        recorder.push(Command::Fill { area: area(0.0, 0.0, 32.0, 32.0), color: Rgba::WHITE });
        recorder.push(Command::PushRoundedClip(shape));
        recorder.push(Command::Fill { area: area(0.0, 0.0, 32.0, 32.0), color: Rgba::BLACK });
        let mask = Arc::new(Coverage { width: 4, height: 4, alpha: vec![255; 16] });
        recorder.push(Command::Glyph { mask, left: 0, top: 0, color: Rgba::opaque(200, 0, 0) });
        recorder.push(Command::PopClip);
        let stream = recorder.finish();
        assert_eq!(refusal(&stream), None);
        if channel::open().is_none() {
            return;
        }
        let drawn = draw(&stream).expect("drawn on the GPU");
        let at = |x: u32, y: u32| drawn.pixels[(y * 32 + x) as usize];
        assert_eq!(at(16, 16), Rgba::BLACK);
        assert_eq!(at(2, 2), Rgba::WHITE);
        assert_eq!(at(0, 16), Rgba::WHITE);
        assert_eq!(at(3, 3), Rgba::WHITE);
    }

    #[test]
    fn a_rect_and_a_rounded_clip_share_a_rounded_rect_where_they_can() {
        let clip = RoundClip { rect: [0.0, 0.0, 40.0, 60.0], radii: [(8.0, 8.0); 4], oval: false };
        let (round, plain) = ((8.0, 8.0), (0.0, 0.0));
        // a card's picture, over its upper corners
        let top = clip.shared([0.0, 0.0, 40.0, 30.0]).expect("a rounded rect");
        assert_eq!((top.rect, top.radii), ([0.0, 0.0, 40.0, 30.0], [round, round, plain, plain]));
        // past the clip on three sides
        let left = clip.shared([-5.0, -5.0, 20.0, 90.0]).expect("a rounded rect");
        assert_eq!((left.rect, left.radii), ([0.0, 0.0, 20.0, 60.0], [round, plain, plain, round]));
        // a corner of the rect's within the clip's corner, and a side through its arc
        assert_eq!(clip.shared([1.0, 1.0, 40.0, 30.0]), None);
        assert_eq!(clip.shared([0.0, 0.0, 40.0, 5.0]), None);
    }

    #[test]
    fn a_fill_through_a_rounded_corner_is_cut_by_the_analytic_clip() {
        use bunny_ui::render::web::Rounded;
        let shape = Rounded::new(area(2.0, 2.0, 30.0, 30.0), [(8.0, 8.0); 4]);
        let mut recorder = page(32, 32);
        recorder.push(Command::Fill { area: area(0.0, 0.0, 32.0, 32.0), color: Rgba::WHITE });
        recorder.push(Command::PushRoundedClip(shape));
        recorder.push(Command::Fill { area: area(3.0, 3.0, 16.0, 16.0), color: Rgba::BLACK });
        recorder.push(Command::PopClip);
        let stream = recorder.finish();
        assert_eq!(refusal(&stream), None);
        if channel::open().is_none() {
            return;
        }
        let drawn = draw(&stream).expect("drawn on the GPU");
        let at = |x: u32, y: u32| drawn.pixels[(y * 32 + x) as usize];
        assert_eq!((at(3, 3), at(12, 12), at(17, 12)), (Rgba::WHITE, Rgba::BLACK, Rgba::WHITE));
        assert!(at(4, 4) != Rgba::WHITE && at(4, 4) != Rgba::BLACK);
    }

    #[test]
    fn a_layer_draws_at_its_opacity() {
        let mut recorder = page(8, 8);
        recorder.push(Command::Fill { area: area(0.0, 0.0, 8.0, 8.0), color: Rgba::WHITE });
        recorder.push(Command::PushLayer);
        recorder.push(Command::Fill { area: area(0.0, 0.0, 4.0, 8.0), color: Rgba::BLACK });
        recorder.push(Command::Fill { area: area(4.0, 0.0, 8.0, 8.0), color: Rgba::opaque(0, 0, 255) });
        recorder.push(Command::PopLayer(0.5));
        let stream = recorder.finish();
        assert_eq!(refusal(&stream), None);
        if channel::open().is_none() {
            return;
        }
        let drawn = draw(&stream).expect("drawn on the GPU");
        assert_eq!(drawn.pixels[0], Rgba::opaque(128, 128, 128));
        assert_eq!(drawn.pixels[7], Rgba::opaque(128, 128, 255));
    }

    #[test]
    fn glyphs_and_pictures_land_on_their_texels() {
        let mut recorder = page(32, 32);
        recorder.push(Command::Fill { area: area(0.0, 0.0, 32.0, 32.0), color: Rgba::WHITE });
        let mask = Arc::new(Coverage { width: 3, height: 2, alpha: vec![0, 128, 255, 64, 255, 0] });
        recorder.push(Command::Glyph { mask: Arc::clone(&mask), left: 4, top: 6, color: Rgba::BLACK });
        recorder.push(Command::Glyph { mask, left: 20, top: 6, color: Rgba::BLACK });
        let mut picture = Pixmap::new(4, 3);
        for (at, pixel) in picture.pixels.iter_mut().enumerate() {
            *pixel = Rgba::opaque(u8::try_from(at * 20).unwrap(), 7, 99);
        }
        recorder.push(Command::Pixels { image: Arc::new(picture), left: 10, top: 20, alpha: 255 });
        let stream = recorder.finish();
        if channel::open().is_none() {
            return;
        }
        let drawn = draw(&stream).expect("drawn on the GPU");
        let at = |x: u32, y: u32| drawn.pixels[(y * 32 + x) as usize];
        assert_eq!(at(6, 6), Rgba::BLACK);
        assert_eq!(at(21, 6), Rgba::opaque(127, 127, 127));
        assert_eq!(at(4, 6), Rgba::WHITE);
        assert_eq!(at(11, 21), Rgba::opaque(100, 7, 99));
        assert_eq!(at(13, 22), Rgba::opaque(220, 7, 99));
    }
}
