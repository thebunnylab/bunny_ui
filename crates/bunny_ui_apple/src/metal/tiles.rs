//! Web streams drawn by Metal as Chrome's GPU raster draws them (Skia Graphite over Metal), for
//! an app that asks for it: fills on whole pixels, glyph masks and pictures, blended by the GPU
//! in float. Larger paths and clips by paths go through a stencil in 4x MSAA, as Graphite draws
//! them; what it warps, projects or masks is drawn by the CPU into a picture of its own. Filters of
//! what is painted run in layers that take the filtered one's place. The device and queue are
//! the process's one ([`super::channel`]); the pipeline and the device are let go of once nothing
//! has drawn for [`IDLE`].

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use bunny_ui::render::web::vector::{FillRule, LineCap, LineJoin, SkiaFigure, SkiaInk, SkiaPath, SkiaPoint, SkiaVerb};
use bunny_ui::render::web::{Backend, Command, Coverage, Cpu, Filter, IntRect, Part, Pixmap, Planes, Recorder, Rgba, Sampling, Stream, Surface as Drawn, mipmap, mipmap_level};

use super::channel::{self, Channel};
use super::*;
use crate::layers::Surface;

/// How long the pipeline and the device stay after the last draw.
const IDLE: Duration = Duration::from_secs(1);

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
/// A blurred shape: `uv` its rect, inset by three sigmas (or grown by its nine-patch's reach),
/// `pad` 1 and one over six sigmas (or 2 and the nine-patch's edge).
const KIND_BLUR: u32 = 4;
/// One pass of a nine-patch's blur over the layer under it: `uv` the step of its taps, `pad`
/// how many they are and where they start; a step of nothing is a square of weights.
const KIND_TAPS: u32 = 5;
/// A layer's texels where the atlas's mask covers them: `uv` the first texel of each.
const KIND_MASKED: u32 = 6;
/// The box a counted path is covered over, in its color.
const KIND_COVER: u32 = 7;
/// A layer's texels within `uv` (left, top, right, bottom) and past them their mirror images: the
/// quad starts `pad` texels up and left of them.
const KIND_MIRROR: u32 = 8;
/// A layer's texels through a color matrix, its rows of five in the plan's taps from `pad` on.
const KIND_MATRIX: u32 = 9;

const PIXEL_FORMAT_STENCIL8: u64 = 253;
const STORAGE_MODE_MEMORYLESS: u64 = 3;
const STORE_ACTION_DONT_CARE: u64 = 0;
const STORE_ACTION_RESOLVE: u64 = 2;
const TEXTURE_TYPE_2D_MULTISAMPLE: u64 = 4;
/// Graphite's sample count for what it draws in MSAA on Apple's GPUs.
const SAMPLES: u64 = 4;

const COMPARE_EQUAL: u64 = 2;
const COMPARE_NOT_EQUAL: u64 = 5;
const COMPARE_ALWAYS: u64 = 7;
const STENCIL_KEEP: u64 = 0;
const STENCIL_ZERO: u64 = 1;
const STENCIL_REPLACE: u64 = 2;
const STENCIL_INVERT: u64 = 5;
const STENCIL_UP: u64 = 6;
const STENCIL_DOWN: u64 = 7;

/// The stencil's bit that says a sample lies in every path clipped to; the rest counts winding.
const STENCIL_CLIP: u64 = 0x80;
const STENCIL_COUNT: u64 = 0x7F;

/// A shape's paint: its color, or a picture sampled through its local coordinates.
const PAINT_COLOR: u32 = 0;
const PAINT_PICTURE: u32 = 1;
const PAINT_GRADIENT: u32 = 2;
/// A picture sampled as its Y, Cb and Cr planes, three textures in a row.
const PAINT_PLANES: u32 = 3;
/// A picture paint's `level` when it is laid one texel a pixel, which Graphite reads unfiltered.
const LEVEL_TEXELS: u32 = 2;
/// Added to a picture paint's `level` when it is read within [`Shape::bound`].
const LEVEL_CUT: u32 = 4;
/// The least height of the tiles Chrome's GPU raster draws a layer in, a one-pixel border
/// included; the dither table restarts at each (columns are as wide as the layers here).
const GPU_TILE_ROWS: u32 = 256;
/// What `cc` rounds the sides of those tiles up to.
const GPU_TILE_STEP: u32 = 32;

/// The device pixels of the view the tiles are drawn for, width and height; 0 until told.
static BASE: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];

/// Tells the size of the view, in device pixels, `cc` works its GPU raster's tiles out from.
pub fn set_base((width, height): (u32, u32)) {
    BASE[0].store(width, Ordering::Relaxed);
    BASE[1].store(height, Ordering::Relaxed);
}

/// The height of the tiles of a layer `wide` pixels wide, as `cc` picks it for GPU raster: a
/// quarter of the view's, a half or the whole for a layer that takes at most a half or a quarter
/// of its width.
fn tile_rows(wide: u32) -> i32 {
    let [across, down] = [&BASE[0], &BASE[1]].map(|side| side.load(Ordering::Relaxed));
    let parts = if wide <= across / 4 { 1 } else if wide <= across / 2 { 2 } else { 4 };
    let rows = (down.div_ceil(parts) + 2).next_multiple_of(GPU_TILE_STEP).max(GPU_TILE_ROWS);
    i32::try_from(rows).unwrap_or(i32::MAX)
}
/// The most stops Graphite's gradient shaders hold in their uniforms.
const RAMP_STOPS: usize = 8;

/// A picture index that names a layer of the plan instead.
const LAYER_BIT: u32 = 1 << 31;

/// The most pixels a shadow's mask may take.
const MOST_MASK: f64 = 1024.0 * 1024.0;

/// The widest and tallest path Chrome has Graphite draw on the CPU into its atlas.
const SMALL_PATH: f64 = 32.0;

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
    fn msg_void_u32(obj: Id, sel: Sel, a: u32);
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
    /// The texels a cut picture is read within, half a texel in from its source's sides.
    bound: [f32; 4],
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

/// The outer and inner rects of a path that is a rect with another cut out of it, as
/// `SkPathPriv::IsNestedFillRects` finds them, each with whether it turns clockwise.
fn nested_rects(path: &SkiaPath) -> Option<[([f32; 4], bool); 2]> {
    let verbs = path.verbs();
    let second = verbs.iter().skip(1).position(|verb| matches!(verb, SkiaVerb::Move(_)))? + 1;
    let none = SkiaPoint::new(0.0, 0.0);
    let (a, b) = (verbs_rect(&verbs[..second], none)?, verbs_rect(&verbs[second..], none)?);
    let holds = |a: [f32; 4], b: [f32; 4]| a[0] <= b[0] && a[1] <= b[1] && a[2] >= b[2] && a[3] >= b[3];
    let (a, b) = ((a, clockwise(&verbs[..second])), (b, clockwise(&verbs[second..])));
    if holds(a.0, b.0) { Some([a, b]) } else { holds(b.0, a.0).then_some([b, a]) }
}

/// Which way the first corner of a rect's contour turns.
fn clockwise(verbs: &[SkiaVerb]) -> bool {
    let [SkiaVerb::Move(a), SkiaVerb::Line(b), SkiaVerb::Line(c), ..] = *verbs else {
        return false;
    };
    (b.x - a.x) * (c.y - b.y) - (b.y - a.y) * (c.x - b.x) > 0.0
}

/// The rect `path` traces when it is one, closed or not, as `SkPath::isRect` finds it.
fn path_rect(path: &SkiaPath, by: SkiaPoint) -> Option<[f32; 4]> {
    verbs_rect(path.verbs(), by)
}

fn verbs_rect(verbs: &[SkiaVerb], by: SkiaPoint) -> Option<[f32; 4]> {
    let mut points = Vec::with_capacity(5);
    for (at, verb) in verbs.iter().enumerate() {
        match verb {
            SkiaVerb::Move(point) if at == 0 => points.push(*point),
            SkiaVerb::Line(point) if at > 0 => points.push(*point),
            SkiaVerb::Close if at + 1 == verbs.len() => {}
            _ => return None,
        }
    }
    if points.len() == 5 && points[4] == points[0] {
        points.pop();
    }
    let [a, b, c, d] = *points.as_slice() else {
        return None;
    };
    let across = a.y == b.y && b.x == c.x && c.y == d.y && d.x == a.x;
    let down = a.x == b.x && b.y == c.y && c.x == d.x && d.y == a.y;
    (across || down).then(|| [a.x.min(c.x) + by.x, a.y.min(c.y) + by.y, a.x.max(c.x) + by.x, a.y.max(c.y) + by.y])
}

impl RoundClip {
    fn of(rrect: &bunny_ui::render::web::vector::SkiaRRect) -> Self {
        Self { rect: rrect.rect(), radii: rrect.radii().map(|radius| (radius.x, radius.y)), oval: rrect.is_oval() }
    }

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
    /// The rect a cut picture's own clip leaves, which no rounded clip is taken to lie in.
    Part,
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
    /// `CoverBoundsRenderStep`: a rect on whole pixels, its paint's coordinates interpolated.
    Cover,
    RRect,
    EdgeQuad,
    /// Triangles that only count in the stencil, three of the plan's points each.
    Fan,
}

/// What a run of draws asks of the stencil, and leaves in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Test {
    /// Nothing: no path clips it.
    Free,
    /// Only where the paths clipped to hold.
    Clipped,
    /// Counts the winding of a path, by its parity when `even`, within the paths clipped to.
    Wind { even: bool, clipped: bool },
    /// Only where the path just counted holds, forgetting the count.
    Cover,
    /// Narrows the clip to the path just counted.
    Narrow,
}

impl Test {
    const ALL: [Self; 8] = [
        Self::Free,
        Self::Clipped,
        Self::Wind { even: false, clipped: false },
        Self::Wind { even: false, clipped: true },
        Self::Wind { even: true, clipped: false },
        Self::Wind { even: true, clipped: true },
        Self::Cover,
        Self::Narrow,
    ];

    /// The comparison, the bits it reads and writes, what a failed one does, and what a passed
    /// one does to a triangle facing front and back.
    const fn state(self) -> (u64, u64, u64, u64, [u64; 2]) {
        match self {
            Self::Free => (COMPARE_ALWAYS, 0, 0, STENCIL_KEEP, [STENCIL_KEEP; 2]),
            Self::Clipped => (COMPARE_EQUAL, STENCIL_CLIP, 0, STENCIL_KEEP, [STENCIL_KEEP; 2]),
            Self::Wind { even, clipped } => (
                if clipped { COMPARE_EQUAL } else { COMPARE_ALWAYS },
                STENCIL_CLIP,
                STENCIL_COUNT,
                STENCIL_KEEP,
                if even { [STENCIL_INVERT; 2] } else { [STENCIL_UP, STENCIL_DOWN] },
            ),
            Self::Cover => (COMPARE_NOT_EQUAL, STENCIL_COUNT, STENCIL_COUNT, STENCIL_KEEP, [STENCIL_ZERO; 2]),
            Self::Narrow => (COMPARE_NOT_EQUAL, STENCIL_COUNT, 0xFF, STENCIL_ZERO, [STENCIL_REPLACE; 2]),
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|test| *test == self).unwrap_or(0)
    }
}

/// A run of draws through one pipeline reading one picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Batch {
    step: Step,
    test: Test,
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
    /// The paths its stencil is clipped to, by the order they were pushed in.
    clipped: Vec<u32>,
    /// Whether it counts paths in a stencil, and so is drawn in 4x MSAA.
    stencil: bool,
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
        let test = if self.clipped.is_empty() { Test::Free } else { Test::Clipped };
        match self.batches.last_mut() {
            Some(last) if last.step == step && last.test == test && last.end == index && (picture.is_none() || last.picture.is_none() || last.picture == picture) => {
                last.end = index + 1;
                last.picture = last.picture.or(picture);
            }
            _ => self.batches.push(Batch { step, test, start: index, end: index + 1, picture }),
        }
    }

    /// Triangles `start` to `end` of the plan's points, for the stencil.
    fn fan(&mut self, (start, end): (usize, usize), test: Test) {
        self.stencil = true;
        self.batches.push(Batch { step: Step::Fan, test, start, end, picture: None });
    }

    fn quad(&mut self, quad: Quad) {
        let picture = matches!(quad.kind, KIND_TEXELS | KIND_BLUR | KIND_TAPS | KIND_MASKED | KIND_MIRROR | KIND_MATRIX).then_some(quad.picture);
        self.quads.push(quad);
        self.batch(Step::Quads, self.quads.len() - 1, picture);
    }

    /// Lays the pixels of the layer `picture` names, which lies at `of`, as they are.
    fn lay(&mut self, picture: u32, of: [i64; 4], within: [i64; 4]) {
        let part = [of[0].max(within[0]), of[1].max(within[1]), of[2].min(within[2]), of[3].min(within[3])];
        self.lay_part(picture, of, part);
    }

    #[allow(clippy::cast_precision_loss, reason = "a layer's sides, checked small")]
    fn lay_part(&mut self, picture: u32, of: [i64; 4], part: [i64; 4]) {
        if part[0] >= part[2] || part[1] >= part[3] {
            return;
        }
        let [left, top, ..] = self.bounds;
        self.quad(Quad {
            rect: [part[0] - left, part[1] - top, part[2] - left, part[3] - top].map(|side| side as f32),
            uv: [(part[0] - of[0]) as f32, (part[1] - of[1]) as f32, 0.0, 0.0],
            color: [1.0; 4],
            kind: KIND_TEXELS,
            picture,
            pad: [0; 2],
            analytic: 0,
            spare: [0; 3],
        });
    }

    fn shape(&mut self, step: Step, shape: Shape) {
        let picture = matches!(shape.kind, PAINT_PICTURE | PAINT_PLANES).then_some(shape.picture);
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
    /// The layer drawn into the target itself.
    root: usize,
    masks: Vec<(Arc<Coverage>, (u32, u32))>,
    atlas: (u32, u32),
    /// Each with whether a box shows it smaller than it is, and samples its mipmaps.
    pictures: Vec<(Source, bool)>,
    ramps: Vec<RampGpu>,
    /// The rounded clips draws are cut by, the first none.
    analytics: Vec<AnalyticGpu>,
    /// The blurs' taps, each its offset and weight, and what the planes' shader reads of each
    /// picture ([`Builder::planes`]).
    taps: Vec<[f32; 2]>,
    /// The corners of the triangles the stencils count, in the pixels of the layer that does.
    points: Vec<[f32; 2]>,
}

/// What a texture of the plan holds.
#[derive(Debug, Clone)]
enum Source {
    Pixels(Arc<Pixmap>),
    /// One of the picture's planes.
    Plane(Arc<Planes>, usize),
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

/// A straight color premultiplied as Skia's `SkColor4f::premul` does, from bytes scaled by
/// `1/255` in single precision.
#[allow(clippy::cast_lossless, reason = "bytes to single precision")]
fn premultiplied(color: Rgba, opacity: f32) -> [f32; 4] {
    let scale = 1.0f32 / 255.0;
    let alpha = color.a as f32 * scale * opacity;
    [color.r as f32 * scale * alpha, color.g as f32 * scale * alpha, color.b as f32 * scale * alpha, alpha]
}

#[allow(clippy::cast_possible_truncation, reason = "Skia draws in single precision")]
/// The whole pixel an edge snaps to, halves up as Blink rounds them: a square further down the page
/// snaps a picture where the first one does.
fn nearest(side: f64) -> f64 {
    (side + 0.5).floor()
}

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

/// The shape of a clip that is no plain rect.
#[derive(Clone)]
enum Outline {
    /// Cut in the shaders.
    Round(RoundClip),
    /// Any other, cut by the stencil: which of the stream's it is, and its triangles in the
    /// stream's pixels.
    Path { number: u32, even: bool, points: Arc<[[f32; 2]]> },
}

/// The verbs of the rounded rect `round`.
fn rounded_verbs(round: &RoundClip) -> Vec<SkiaVerb> {
    let [left, top, right, bottom] = round.rect;
    let radii = if round.oval { [((right - left) * 0.5, (bottom - top) * 0.5); 4] } else { round.radii };
    let point = SkiaPoint::new;
    let [a, b, c, d] = radii;
    let weight = std::f32::consts::FRAC_1_SQRT_2;
    vec![
        SkiaVerb::Move(point(left + a.0, top)),
        SkiaVerb::Line(point(right - b.0, top)),
        SkiaVerb::Conic(point(right, top), point(right, top + b.1), weight),
        SkiaVerb::Line(point(right, bottom - c.1)),
        SkiaVerb::Conic(point(right, bottom), point(right - c.0, bottom), weight),
        SkiaVerb::Line(point(left + d.0, bottom)),
        SkiaVerb::Conic(point(left, bottom), point(left, bottom - d.1), weight),
        SkiaVerb::Line(point(left, top + a.1)),
        SkiaVerb::Conic(point(left, top), point(left + a.0, top), weight),
        SkiaVerb::Close,
    ]
}

/// The verbs of the polygon through `points`.
fn polygon_verbs(points: impl Iterator<Item = SkiaPoint>) -> Vec<SkiaVerb> {
    let mut verbs: Vec<SkiaVerb> =
        points.enumerate().map(|(at, point)| if at == 0 { SkiaVerb::Move(point) } else { SkiaVerb::Line(point) }).collect();
    verbs.push(SkiaVerb::Close);
    verbs
}

#[allow(clippy::cast_possible_truncation, reason = "Skia draws in single precision")]
fn point_of((x, y): (f64, f64)) -> SkiaPoint {
    SkiaPoint::new(x as f32, y as f32)
}

/// Whether what `command` draws holds a picture kept as planes, which the CPU does not draw.
fn holds_planes(command: &Command) -> bool {
    let held = |stream: &Stream| stream.commands().iter().any(holds_planes);
    match command {
        Command::Planes { .. } => true,
        Command::Warp(warp) => held(&warp.stream),
        Command::Project(project) => held(&project.stream),
        Command::PopMasked(masks) => masks.layers.iter().any(|(stream, _)| held(stream)),
        _ => false,
    }
}

/// The stream's pixels a plan draws, the clip each draw is scissored to, and the open layers.
struct Builder {
    plan: Plan,
    clips: Vec<Box4>,
    /// Beside each clip, the shape it came from when that is no plain rect, and how many layers
    /// were open: it cuts what is drawn in the innermost of them only, layers above it whole as
    /// they are laid down.
    rounds: Vec<Option<(Outline, usize)>>,
    /// How many paths were clipped to so far.
    paths: u32,
    /// Why a draw under a rounded clip is left to the CPU.
    refused: Option<&'static str>,
    /// The open layers' indices, the root first; a layer that shows nothing is `None`, and
    /// so is everything inside it.
    open: Vec<Option<usize>>,
    shelf: (u32, u32, u32),
    /// The nine-patches made so far: radius, reach and blur, then the picture.
    patches: Vec<([f32; 3], u32)>,
    /// The picture last placed and where, to know one that repeats.
    laid: Option<(Arc<Pixmap>, Box4)>,
    /// The pictures scaled down to a mipmap level so far.
    levels: Vec<(Arc<Pixmap>, u32, Arc<Pixmap>)>,
    /// The level of each picture Chrome's cache would hold so far.
    held: Vec<(Arc<Pixmap>, u32)>,
    /// The height of the tiles Chrome would draw the stream's layer in.
    rows: i32,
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
    /// `sk_analytic_clip`, one clip at most.
    fn cut(&mut self, mut bounds: Box4, form: Form, target: Box4) -> Cut {
        let mut cut = Cut::Analytic(0);
        let depth = self.open.len();
        let rounds: Vec<RoundClip> = self
            .rounds
            .iter()
            .rev()
            .flatten()
            .filter_map(|(outline, of)| match outline {
                Outline::Round(round) if *of == depth => Some(*round),
                _ => None,
            })
            .collect();
        for round in rounds {
            if round.contains(bounds) {
                continue;
            }
            if cut != Cut::Analytic(0) {
                self.refused = Some("PushRoundedClip twice");
                return Cut::Analytic(0);
            }
            if form != Form::Mask {
                let rect = round.rect.map(f64::from);
                let shared = if form != Form::Part && bounds[0] <= rect[0] && bounds[1] <= rect[1] && bounds[2] >= rect[2] && bounds[3] >= rect[3] {
                    Some(round)
                } else if form == Form::Rect || form == Form::Part {
                    round.shared(single(bounds))
                } else {
                    None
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
        } else if matches!(shape.kind, PAINT_PICTURE | PAINT_PLANES) && shape.level & LEVEL_CUT != 0 {
            Form::Part
        } else if step == Step::EdgeQuad || shape.flags == [-1.0; 4] {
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
        let analytic = match self.cut(bounds, if matches!(kind, KIND_MASK | KIND_MASKED | KIND_COVER) { Form::Mask } else { Form::Rect }, target) {
            Cut::Analytic(index) => index,
            Cut::Replace(round) => {
                if kind != KIND_SOLID && (kind != KIND_TEXELS || picture & LAYER_BIT != 0) {
                    self.refused = Some("PushRoundedClip around a layer");
                    return;
                }
                let scissor = Self::scissor(*self.clips.last().unwrap_or(&target), target);
                let Some(scissor) = scissor else {
                    self.refused = Some("PushRoundedClip between pixels");
                    return;
                };
                let offset = Self::offset(target);
                let mut shape = Shape {
                    flags: [0.0; 4],
                    radii: [0.0; 4],
                    ltrb: [0.0; 4],
                    center: [0.0; 4],
                    offset,
                    color,
                    clip: scissor,
                    map: [1.0, 1.0, uv[0] - rect[0] + offset[0], uv[1] - rect[1] + offset[1]],
                    inv: [1.0; 4],
                    bound: [0.0; 4],
                    kind: if kind == KIND_SOLID { PAINT_COLOR } else { PAINT_PICTURE },
                    picture,
                    level: LEVEL_TEXELS,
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
            layer.quad(Quad { rect, uv, color, kind, picture, pad: [level, 0], analytic, spare: [0; 3] });
        }
    }

    /// The level of `image` Chrome's cache holds when a draw asks for `level`: a larger one an
    /// earlier draw left there serves it too.
    fn kept(&mut self, image: &Arc<Pixmap>, level: u32) -> u32 {
        if let Some((_, held)) = self.held.iter_mut().find(|(of, _)| Arc::ptr_eq(of, image)) {
            *held = level.min(*held);
            return *held;
        }
        self.held.push((Arc::clone(image), level));
        level
    }

    /// [`mipmap`], made once a plan.
    fn reduced(&mut self, image: &Arc<Pixmap>, level: u32) -> Arc<Pixmap> {
        if let Some((_, _, made)) = self.levels.iter().find(|(of, at, _)| Arc::ptr_eq(of, image) && *at == level) {
            return Arc::clone(made);
        }
        let made = mipmap(image, level);
        self.levels.push((Arc::clone(image), level, Arc::clone(&made)));
        made
    }

    fn picture(&mut self, image: &Arc<Pixmap>) -> u32 {
        let pictures = &mut self.plan.pictures;
        let index = match pictures.iter().position(|(kept, _)| matches!(kept, Source::Pixels(kept) if Arc::ptr_eq(kept, image))) {
            Some(index) => index,
            None => {
                pictures.push((Source::Pixels(Arc::clone(image)), false));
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
            bound: [0.0; 4],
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
            gpu.dither = [origin.0 - window[0] as i32, origin.1 - window[1] as i32, 0, self.rows];
            gpu.dithered = 1;
        }
        let index = u32::try_from(self.plan.ramps.len()).unwrap_or(u32::MAX);
        self.plan.ramps.push(gpu);
        let whole = aligned(rect);
        let rect = whole.unwrap_or(rect);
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
            bound: [0.0; 4],
            kind: PAINT_GRADIENT,
            picture: index,
            level: 0,
            pad: 0,
            analytic: 0,
            spare: [0; 3],
        };
        self.put_shape(if whole.is_some() { Step::Cover } else { Step::RRect }, shape, rect, true, target);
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
            bound: [0.0; 4],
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
        let drawn = self.finished(layer);
        let last = if sigma > blur::MOST { self.blur_small(drawn, [side; 2], sigma) } else { self.blur(drawn, bounds, sigma) };
        self.patches.push((key, last));
        last
    }

    /// `SkShaderBlurAlgorithm::blur` of a layer over its own pixels, all clear at the edges.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "a mask some hundred pixels wide")]
    fn blur(&mut self, mut last: u32, bounds: [i64; 4], sigma: f32) -> u32 {
        let far = blur::reach(sigma);
        let passes: &[[f32; 4]] = if blur::is_square(far) { &[[0.0; 4]] } else { &[[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0]] };
        let start = self.plan.taps.len();
        self.plan.taps.extend(if blur::is_square(far) { blur::square(far, sigma) } else { blur::taps(far, sigma) });
        let count = self.plan.taps.len() - start;
        for step in passes {
            let mut layer = Layer { bounds, ..Layer::default() };
            layer.quad(Quad {
                rect: bounds.map(|side| side as f32),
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
        last
    }

    /// A mask of `sides` pixels blurred wider than one pass of Skia's reaches: scaled down about
    /// its center in steps of a half at most (`FilterResult::rescale`), blurred, and scaled back
    /// up.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "a mask as large as a tile")]
    fn blur_small(&mut self, mut last: u32, sides: [f32; 2], sigma: f32) -> u32 {
        let net = blur::MOST / sigma;
        let far = blur::reach(blur::MOST) as f32 + 1.0;
        // where the image under way starts, its size, its scale, and where the mask's center is in
        // it: `scale_about_center` moves that to the origin
        let (mut origin, mut size, mut scale, mut center) = ([0.0f32; 2], sides, 1.0f32, sides.map(|side| side * 0.5));
        for step in (0..blur::halvings(net)).rev() {
            let next = if step > 0 { scale * 0.5 } else { net };
            let half = sides.map(|side| side * 0.5 * next);
            let low = half.map(|half| (-half).floor() - far);
            let extent = [half[0].ceil() + far - low[0], half[1].ceil() + far - low[1]];
            let ratio = scale / next;
            // a pixel of the smaller image, back in the one before it
            let map = [ratio, ratio, low[0] * ratio + center[0] - origin[0], low[1] * ratio + center[1] - origin[1]];
            last = self.resampled(last, size, extent, map);
            (origin, size, scale, center) = (low, extent, next, [0.0; 2]);
        }
        let low = self.blur(last, [0, 0, size[0] as i64, size[1] as i64], (sigma * net).min(blur::MOST));
        let shift = [0, 1].map(|axis| -sides[axis] * 0.5 * scale + center[axis] - origin[axis]);
        self.resampled(low, size, sides, [scale, scale, shift[0], shift[1]])
    }

    /// A layer `size` pixels large showing one `from_size` large through `map`, bilinear.
    #[allow(clippy::cast_possible_truncation, reason = "a mask as large as a tile")]
    fn resampled(&mut self, from: u32, from_size: [f32; 2], size: [f32; 2], map: [f32; 4]) -> u32 {
        let [width, height] = size;
        let mut layer = Layer { bounds: [0, 0, width as i64, height as i64], ..Layer::default() };
        layer.shape(
            Step::Cover,
            Shape {
                flags: [-1.0; 4],
                radii: [0.0, width, width, 0.0],
                ltrb: [0.0, 0.0, height, height],
                center: [0.0; 4],
                offset: [0.0; 4],
                color: [1.0; 4],
                clip: [0.0, 0.0, width, height],
                map,
                inv: [1.0 / from_size[0], 1.0 / from_size[1], 0.0, 0.0],
                bound: [0.0; 4],
                kind: PAINT_PICTURE,
                picture: from,
                level: 0,
                pad: 0,
                analytic: 0,
                spare: [0; 3],
            },
        );
        self.finished(layer)
    }

    /// A layer drawn before the open one, as the picture it is read as.
    fn finished(&mut self, layer: Layer) -> u32 {
        let index = self.plan.layers.len();
        self.plan.layers.push(layer);
        self.plan.order.push(index);
        LAYER_BIT | u32::try_from(index).unwrap_or(0)
    }

    /// A shadow outside its element, which Blink clips out: on whole pixels, a square one filled
    /// or blurred by Graphite's `AnalyticBlurMask` table, an evenly rounded one blurred by its
    /// nine-patch, a circle by its profile, and any other shape drawn into a layer and blurred
    /// there. A square element leaves the four boxes around it, a rounded one the inverse of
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
            // the pixels whose centers the blur's bounds hold
            [cast[0] - reach, cast[1] - reach, cast[2] + reach, cast[3] + reach].map(|side| (side - 0.5).ceil())
        } else {
            cast
        };
        // what `AnalyticBlurMask::Make` declines is blurred whole
        let masked = sigma > 0.03 && {
            let radius = shape.radii()[0];
            let corner = f64::from(radius.x.ceil() + 3.0 * (sigma - 1.0 / 6.0).ceil());
            let (width, height) = (cast[2] - cast[0], cast[3] - cast[1]);
            if shape.is_oval() {
                width != height
            } else {
                !shape.is_rect()
                    && (shape.radii().iter().any(|corner| corner.x != radius.x || corner.y != radius.x) || 2.0 * corner >= width || 2.0 * corner >= height)
            }
        };
        let far = blur::reach(sigma) as f64;
        let grown = if masked { [cast[0] - far, cast[1] - far, cast[2] + far, cast[3] + far] } else { grown };
        let shown = meet(meet(grown, clip), target);
        if empty(shown) {
            return Ok(());
        }
        if !whole(shown) {
            return Err("Shadow clipped between pixels");
        }
        let place = |rect: Box4| [rect[0] - target[0], rect[1] - target[1], rect[2] - target[0], rect[3] - target[1]].map(|side| side as f32);
        let grow = |rect: [f32; 4], by: f32| [rect[0] - by, rect[1] - by, rect[2] + by, rect[3] + by];
        let (uv, kind, picture, pad) = if masked {
            let (picture, uv) = self.blurred(&RoundClip::of(&shape), None, sigma, shown, target)?;
            (uv, KIND_BLUR, picture, [4, 0])
        } else if !shape.is_rect() {
            let radius = shape.radii()[0];
            if sigma <= 0.03 {
                return self.fill_round(&RoundClip::of(&shape), color, Some(&RoundClip::of(&element)));
            }
            let width = (cast[2] - cast[0]) as f32;
            if shape.is_oval() {
                let [solid, texture, table_sigma, table_radius] = blur::circle(sigma, width * 0.5);
                let picture = self.picture(&blur::circle_profile(table_sigma, table_radius, texture));
                let placed = place(cast);
                let uv = [(placed[0] + placed[2]) * 0.5, (placed[1] + placed[3]) * 0.5, 1.0 / texture, (solid - 0.5) / texture];
                (uv, KIND_BLUR, picture, [3, 0])
            } else {
                let reach = 3.0 * (sigma - 1.0 / 6.0).ceil();
                let edge = 2.0 * reach + radius.x + 0.5;
                let picture = self.nine_patch(radius.x.ceil(), reach, sigma);
                (grow(place(cast), reach), KIND_BLUR, picture, [2, edge.to_bits()])
            }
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
            analytic = self.outside(&RoundClip::of(&element), target)?;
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

    /// The part of `round` (without its `hole`) whose blur shows in `shown`, drawn into a layer
    /// and blurred there, as Skia draws a mask filter it has no shortcut for; and where in the
    /// target the layer lies.
    #[allow(clippy::cast_possible_truncation, reason = "whole pixels of a tile")]
    fn blurred(&mut self, round: &RoundClip, hole: Option<&RoundClip>, sigma: f32, shown: Box4, target: Box4) -> Result<(u32, [f32; 4]), &'static str> {
        let far = blur::reach(sigma) as f64;
        // scaled about its center, a mask is drawn whole
        let of = if sigma > blur::MOST { round.rect.map(f64::from) } else { shown };
        let window = [of[0] - far, of[1] - far, of[2] + far, of[3] + far];
        let size = [window[2] - window[0], window[3] - window[1]];
        if !whole(window) || size[0] * size[1] > MOST_MASK {
            return Err("Shadow blurred wide of a large element");
        }
        let mut shape = Shape {
            flags: [0.0; 4],
            radii: [0.0; 4],
            ltrb: [0.0; 4],
            center: [0.0; 4],
            offset: Self::offset(window),
            color: [0.0, 0.0, 0.0, 1.0],
            clip: [0.0, 0.0, size[0] as f32, size[1] as f32],
            map: [0.0; 4],
            inv: [0.0; 4],
            bound: [0.0; 4],
            kind: PAINT_COLOR,
            picture: 0,
            level: 0,
            pad: 0,
            analytic: 0,
            spare: [0; 3],
        };
        if round.radii.iter().all(|radius| *radius == (0.0, 0.0)) {
            let ltrb = round.rect;
            shape.flags = [-1.0; 4];
            shape.radii = [ltrb[0], ltrb[2], ltrb[2], ltrb[0]];
            shape.ltrb = [ltrb[1], ltrb[1], ltrb[3], ltrb[3]];
            let aa = if rect_insets_cross(ltrb, 0.0, 1.0) { COMPLEX_AA_INSETS } else { 1.0 };
            shape.center = [(ltrb[0] + ltrb[2]) * 0.5, (ltrb[1] + ltrb[3]) * 0.5, SOLID_INTERIOR, aa];
        } else {
            round.shape(&mut shape);
        }
        if let Some(hole) = hole {
            shape.analytic = self.outside(hole, window)?;
        }
        let bounds = [0, 0, size[0] as i64, size[1] as i64];
        let mut layer = Layer { bounds, ..Layer::default() };
        layer.shape(Step::RRect, shape);
        let drawn = self.finished(layer);
        let picture = if sigma > blur::MOST { self.blur_small(drawn, [size[0] as f32, size[1] as f32], sigma) } else { self.blur(drawn, bounds, sigma) };
        Ok((picture, [(window[0] - target[0]) as f32, (window[1] - target[1]) as f32, 0.0, 0.0]))
    }

    /// A blurred inset shadow: Blink's `AreaCastingShadowInHole` around the hole, blurred, within
    /// the element.
    fn inset_shadow(&mut self, element: &bunny_ui::render::web::Rounded, hole: &bunny_ui::render::web::Rounded, (dx, dy): (f64, f64), sigma: f64, color: Rgba) -> Result<(), &'static str> {
        let (element, hole) = (element.skia(), hole.skia());
        let bound = element.rect().map(f64::from);
        if !whole(bound) || !whole(hole.rect().map(f64::from)) {
            return Err("Shadow inset between pixels");
        }
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        let shown = meet(meet(bound, clip), target);
        if empty(shown) {
            return Ok(());
        }
        if !whole(shown) {
            return Err("Shadow clipped between pixels");
        }
        let spread = f64::from(hole.rect()[0]) - bound[0] - dx;
        let by = 2.0 * sigma + (-spread).max(0.0);
        let outer = [bound[0] - by + dx.min(0.0), bound[1] - by + dy.min(0.0), bound[2] + by + dx.max(0.0), bound[3] + by + dy.max(0.0)];
        #[allow(clippy::cast_possible_truncation, reason = "Skia blurs in single precision")]
        let sigma = sigma as f32;
        let outer = RoundClip { rect: single(outer), radii: [(0.0, 0.0); 4], oval: false };
        let (picture, uv) = self.blurred(&outer, Some(&RoundClip::of(&hole)), sigma, shown, target)?;
        self.rounds.push((!element.is_rect()).then(|| (Outline::Round(RoundClip::of(&element)), self.open.len())));
        let cut = self.cut(shown, Form::Mask, target);
        self.rounds.pop();
        let Cut::Analytic(analytic) = cut else {
            return Err("Shadow in a rounded clip");
        };
        #[allow(clippy::cast_possible_truncation, reason = "whole pixels of a tile")]
        let rect = [shown[0] - target[0], shown[1] - target[1], shown[2] - target[0], shown[3] - target[1]].map(|side| side as f32);
        let color = premultiplied(color, 1.0);
        if let Some(layer) = self.layer() {
            layer.quad(Quad { rect, uv, color, kind: KIND_BLUR, picture, pad: [4, 0], analytic, spare: [0; 3] });
        }
        Ok(())
    }

    /// A box shadow: an inset one without blur is Blink's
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
            return self.inset_shadow(&shadow.element, hole, (*dx, *dy), shadow.sigma, shadow.color);
        }
        let element = shadow.element.area;
        let bound = [element.left, element.top, element.right, element.bottom];
        if !whole(bound) {
            return Err("Shadow inset between pixels");
        }
        if !shadow.element.is_plain() {
            // the rect around the hole holds the element, whose clip takes its place
            return self.fill_round(&RoundClip::of(&shadow.element.skia()), shadow.color, Some(&RoundClip::of(&hole.skia())));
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
        if rrect.is_rect() {
            return self.fill(rrect.rect().map(f64::from), color);
        }
        self.fill_round(&RoundClip::of(&rrect), color, None)
    }

    /// A filled rounded rect or oval, shown only outside `hole` when there is one.
    fn fill_round(&mut self, round: &RoundClip, color: Rgba, hole: Option<&RoundClip>) -> Result<(), &'static str> {
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        let bounds = round.rect.map(f64::from);
        if color.a == 0 || empty(meet(meet(bounds, clip), target)) {
            return Ok(());
        }
        let scissor = Self::scissor(clip, target).ok_or("FillRounded clipped between pixels")?;
        let mut shape = Shape {
            flags: [0.0; 4],
            radii: [0.0; 4],
            ltrb: [0.0; 4],
            center: [0.0; 4],
            offset: Self::offset(target),
            color: premultiplied(color, 1.0),
            clip: scissor,
            map: [0.0; 4],
            inv: [0.0; 4],
            bound: [0.0; 4],
            kind: PAINT_COLOR,
            picture: 0,
            level: 0,
            pad: 0,
            analytic: 0,
            spare: [0; 3],
        };
        round.shape(&mut shape);
        let Some(hole) = hole else {
            self.put_shape(Step::RRect, shape, bounds, true, target);
            return Ok(());
        };
        if self.cut(bounds, Form::Mask, target) != Cut::Analytic(0) {
            return Err("Shadow of a rounded element in a rounded clip");
        }
        shape.analytic = self.outside(hole, target)?;
        if let Some(layer) = self.layer() {
            layer.shape(Step::RRect, shape);
        }
        Ok(())
    }

    /// The inverse of `sk_analytic_clip`: what lies outside `round`.
    fn outside(&mut self, round: &RoundClip, target: Box4) -> Result<u32, &'static str> {
        let mut gpu = round.analytic(target).ok_or("Shadow outer of an uneven element")?;
        gpu.pair[0] = -gpu.pair[0];
        if self.plan.analytics.is_empty() {
            self.plan.analytics.push(AnalyticGpu::default());
        }
        let index = u32::try_from(self.plan.analytics.len()).unwrap_or(0);
        self.plan.analytics.push(gpu);
        Ok(index)
    }

    /// One of Skia's draw calls: the shapes Graphite knows through their own steps, any other
    /// path through its coverage.
    fn figure(&mut self, command: &Command, figure: &SkiaFigure, color: Rgba) -> Result<(), &'static str> {
        let moved = |path: &SkiaPath, by: SkiaPoint| path.bounds().map(|bounds| [bounds[0] + by.x, bounds[1] + by.y, bounds[2] + by.x, bounds[3] + by.y]);
        let none = SkiaPoint::new(0.0, 0.0);
        let (bounds, path) = match figure {
            SkiaFigure::Path(path) => (moved(path, none), Some((path, none))),
            SkiaFigure::MovedPath(path, by) => (moved(path, *by), Some((path, *by))),
            SkiaFigure::Hair(..) | SkiaFigure::MovedHair(..) => return Err("Figure of a hairline"),
            SkiaFigure::Rect(rect, matrix) => {
                let rect = matrix.map_rect(*rect).ok_or("Figure turned")?;
                return self.fill(rect.map(f64::from), color);
            }
            SkiaFigure::Crisp(rect, matrix) => {
                let rect = matrix.map_rect(*rect).ok_or("Figure turned")?;
                return self.fill(rect.map(|side| f64::from(side.round())), color);
            }
            SkiaFigure::Oval(rect, matrix) => {
                let rect = matrix.map_rect(*rect).ok_or("Figure turned")?;
                return self.fill_round(&RoundClip { rect, radii: [((rect[2] - rect[0]) * 0.5, (rect[3] - rect[1]) * 0.5); 4], oval: true }, color, None);
            }
            SkiaFigure::Frame(rect, width, matrix) => {
                let to = matrix.map_rect(*rect).ok_or("Figure turned")?;
                let (across, down) = ((to[2] - to[0]) / (rect[2] - rect[0]), (to[3] - to[1]) / (rect[3] - rect[1]));
                if (across - down).abs() > 1.0e-4 {
                    return Err("Figure stroked unevenly");
                }
                return self.stroke(to, [0.0; 4], width * across, false, color);
            }
        };
        let (Some(bounds), Some((path, by))) = (bounds, path) else {
            return Ok(());
        };
        match path.ink() {
            Some(SkiaInk::Line { ends, width, cap }) => {
                let [a, b] = ends.map(|end| end + by);
                let join = match cap {
                    LineCap::Butt => 0.0,
                    LineCap::Round => -1.0,
                    LineCap::Square => 1.0,
                };
                return self.line([a.x, a.y, b.x, b.y], width, join, color);
            }
            Some(SkiaInk::Round { rrect, width, join }) => {
                let [left, top, right, bottom] = rrect.rect();
                let rect = [left + by.x, top + by.y, right + by.x, bottom + by.y];
                let round = match join {
                    LineJoin::Miter => false,
                    LineJoin::Round => true,
                    _ => return Err("Figure of a bevelled rect"),
                };
                return self.stroke(rect, rrect.radii().map(|radius| radius.x), width, round, color);
            }
            Some(SkiaInk::Path { reach }) => {
                let reach = [reach[0] + by.x, reach[1] + by.y, reach[2] + by.x, reach[3] + by.y];
                return self.covered(command, bounds.map(f64::from), reach.map(f64::from), color);
            }
            Some(SkiaInk::Turned) => return Err("Figure turned"),
            None if path.is_turned() => return Err("Figure turned"),
            None => {}
        }
        if let Some(rect) = path_rect(path, by) {
            return self.fill(rect.map(f64::from), color);
        }
        if let Some([outer, inner]) = nested_rects(path) {
            if path.rule() == FillRule::NonZero && outer.1 == inner.1 {
                // wound alike, the inner one cuts nothing out
                let [left, top, right, bottom] = outer.0;
                return self.fill([left + by.x, top + by.y, right + by.x, bottom + by.y].map(f64::from), color);
            }
            let sides = |rect: [f32; 4]| [rect[0] + by.x, rect[1] + by.y, rect[2] + by.x, rect[3] + by.y].map(f64::from);
            let (outer, inner) = (sides(outer.0), sides(inner.0));
            if !whole(outer) || !whole(inner) {
                return Err("rect within a rect between pixels");
            }
        }
        if let Some(rrect) = path.as_rrect() {
            let mut round = RoundClip::of(&rrect);
            round.rect = [round.rect[0] + by.x, round.rect[1] + by.y, round.rect[2] + by.x, round.rect[3] + by.y];
            return self.fill_round(&round, color, None);
        }
        let bounds = bounds.map(f64::from);
        self.covered(command, bounds, bounds, color)
    }

    /// A line stroked by the pipeline of rounded rects, its caps given as joins.
    fn line(&mut self, ends: [f32; 4], width: f32, join: f32, color: Rgba) -> Result<(), &'static str> {
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        let radius = width * 0.5;
        let grown = radius * std::f32::consts::SQRT_2;
        let bounds = [ends[0].min(ends[2]), ends[1].min(ends[3]), ends[0].max(ends[2]), ends[1].max(ends[3])];
        let outer = [bounds[0] - grown, bounds[1] - grown, bounds[2] + grown, bounds[3] + grown].map(f64::from);
        if color.a == 0 || empty(meet(meet(outer, clip), target)) {
            return Ok(());
        }
        let scissor = Self::scissor(clip, target).ok_or("line clipped between pixels")?;
        let shape = Shape {
            flags: [-2.0, 1.0, radius, join],
            radii: [0.0; 4],
            ltrb: ends,
            center: [(bounds[0] + bounds[2]) * 0.5, (bounds[1] + bounds[3]) * 0.5, SOLID_INTERIOR, COMPLEX_AA_INSETS],
            offset: Self::offset(target),
            color: premultiplied(color, 1.0),
            clip: scissor,
            map: [0.0; 4],
            inv: [0.0; 4],
            bound: [0.0; 4],
            kind: PAINT_COLOR,
            picture: 0,
            level: 0,
            pad: 0,
            analytic: 0,
            spare: [0; 3],
        };
        self.put_shape(Step::RRect, shape, outer, false, target);
        Ok(())
    }

    /// What `command` covers of `bounds`, as Graphite's `RasterPathAtlas` has Skia's own CPU raster draw a
    /// small path, laid in `color`.
    /// `reach` is what Graphite holds the path's bounds to be when it chooses.
    fn covered(&mut self, command: &Command, bounds: Box4, reach: Box4, color: Rgba) -> Result<(), &'static str> {
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        let shown = meet(meet(bounds, clip), target);
        if color.a == 0 || empty(shown) {
            return Ok(());
        }
        let window = [shown[0].floor(), shown[1].floor(), shown[2].ceil(), shown[3].ceil()];
        // a larger path is drawn in triangles, its tile in 4x MSAA
        if reach[2] - reach[0] > SMALL_PATH || reach[3] - reach[1] > SMALL_PATH {
            return self.stenciled(command, window, color);
        }
        #[allow(clippy::cast_possible_truncation, reason = "whole pixels of a tile")]
        let whole = window.map(|side| side as i32);
        let command = match command {
            Command::Figure { figure, .. } => Command::Figure { figure: Arc::clone(figure), color: Rgba::BLACK },
            Command::FillPolygon { points, .. } => Command::FillPolygon { points: Arc::clone(points), color: Rgba::BLACK },
            _ => return Err(command.kind()),
        };
        // a cropped surface holds no pixel left of or above its canvas
        if whole[0] < 0 || whole[1] < 0 {
            return Err("path off the canvas");
        }
        let mut recorder = Recorder::new(Drawn::Cropped { window: IntRect::new(whole[0], whole[1], whole[2], whole[3]) });
        recorder.push(command);
        let drawn = Cpu::alone().execute(&recorder.finish());
        let mask = Coverage { width: drawn.width as usize, height: drawn.height as usize, alpha: drawn.pixels.iter().map(|pixel| pixel.a).collect() };
        self.glyph(&Arc::new(mask), i64::from(whole[0]), i64::from(whole[1]), color)
    }

    /// A path counted in the stencil and covered in `color` over `window`, whole pixels.
    fn stenciled(&mut self, command: &Command, window: Box4, color: Rgba) -> Result<(), &'static str> {
        let Some((_, target)) = self.place() else {
            return Ok(());
        };
        let polygon;
        let (verbs, rule, by) = match command {
            Command::Figure { figure, .. } => match &**figure {
                SkiaFigure::Path(path) => (path.verbs(), path.rule(), (0.0, 0.0)),
                SkiaFigure::MovedPath(path, by) => (path.verbs(), path.rule(), (by.x, by.y)),
                _ => return Err(command.kind()),
            },
            Command::FillPolygon { points, .. } => {
                polygon = polygon_verbs(points.iter().copied().map(point_of));
                (polygon.as_slice(), FillRule::NonZero, (0.0, 0.0))
            }
            _ => return Err(command.kind()),
        };
        let start = self.plan.points.len();
        #[allow(clippy::cast_possible_truncation, reason = "a layer's origin")]
        super::tess::fans(verbs, (by.0 - target[0] as f32, by.1 - target[1] as f32), &mut self.plan.points);
        let end = self.plan.points.len();
        if start == end {
            return Ok(());
        }
        if let Some(layer) = self.layer() {
            let clipped = !layer.clipped.is_empty();
            layer.fan((start, end), Test::Wind { even: rule == FillRule::EvenOdd, clipped });
        }
        let before = self.layer().map(|layer| layer.quads.len());
        self.push_quad((window, window), target, [0.0; 4], premultiplied(color, 1.0), KIND_COVER, 0, 0);
        if let Some(layer) = self.layer()
            && before.is_some_and(|before| layer.quads.len() == before + 1)
        {
            // its own run: the quads around it are not the path's
            let index = layer.quads.len() - 1;
            if let Some(last) = layer.batches.last_mut() {
                last.end -= 1;
                if last.end == last.start {
                    layer.batches.pop();
                }
            }
            layer.batches.push(Batch { step: Step::Quads, test: Test::Cover, start: index, end: index + 1, picture: None });
            Ok(())
        } else {
            // the count would be left in the stencil
            Err("path taking its clip's shape")
        }
    }

    /// Clips what follows to the path of `verbs`, within the clip `bounds`.
    fn clip_to(&mut self, bounds: Box4, verbs: &[SkiaVerb], even: bool) {
        let mut points = Vec::new();
        super::tess::fans(verbs, (0.0, 0.0), &mut points);
        self.paths += 1;
        let clip = *self.clips.last().unwrap_or(&bounds);
        let out = [bounds[0].floor(), bounds[1].floor(), bounds[2].ceil(), bounds[3].ceil()];
        self.clips.push(meet(clip, out));
        self.rounds.push(Some((Outline::Path { number: self.paths, even, points: points.into() }, self.open.len())));
    }

    /// Has the open layer's stencil hold the paths clipped to in it now.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "a layer's sides, checked small")]
    fn settle_clip(&mut self) {
        let depth = self.open.len();
        let Some(index) = self.open.last().copied().flatten() else {
            return;
        };
        let numbers = self.rounds.iter().flatten().filter_map(|(outline, of)| match outline {
            Outline::Path { number, .. } if *of == depth => Some(*number),
            _ => None,
        });
        let wanted: Vec<u32> = numbers.collect();
        let layer = &mut self.plan.layers[index];
        if layer.clipped == wanted {
            return;
        }
        let kept = if wanted.starts_with(&layer.clipped) { layer.clipped.len() } else { 0 };
        let target = layer.target();
        let (width, height) = ((target[2] - target[0]) as f32, (target[3] - target[1]) as f32);
        let paths = self.rounds.iter().flatten().filter_map(|(outline, of)| match outline {
            Outline::Path { even, points, .. } if *of == depth => Some((*even, points)),
            _ => None,
        });
        let points = &mut self.plan.points;
        for (at, (even, path)) in paths.enumerate().skip(kept) {
            let start = points.len();
            points.extend(path.iter().map(|[x, y]| [x - target[0] as f32, y - target[1] as f32]));
            let end = points.len();
            points.extend([[0.0, 0.0], [width, 0.0], [width, height], [0.0, 0.0], [width, height], [0.0, height]]);
            if start < end {
                layer.fan((start, end), Test::Wind { even, clipped: at > 0 });
            }
            layer.fan((end, end + 6), Test::Narrow);
        }
        layer.clipped = wanted;
    }

    /// `command` drawn by the CPU into a picture of its own, laid where it falls: for what
    /// Graphite would warp or draw in ways this module does not.
    #[allow(clippy::cast_possible_truncation, reason = "whole pixels of a tile")]
    fn alone(&mut self, command: &Command) -> Result<(), &'static str> {
        let refused = command.kind();
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        let shown = meet(clip, target);
        if empty(shown) {
            return Ok(());
        }
        let window = [shown[0].floor(), shown[1].floor(), shown[2].ceil(), shown[3].ceil()];
        let sides = window.map(|side| side as i32);
        if holds_planes(command) || sides[0] < 0 || sides[1] < 0 {
            return Err(refused);
        }
        let mut recorder = Recorder::new(Drawn::Cropped { window: IntRect::new(sides[0], sides[1], sides[2], sides[3]) });
        recorder.push(command.clone());
        let drawn = Arc::new(Cpu::alone().execute(&recorder.finish()));
        if drawn.pixels.iter().all(|pixel| pixel.a == 0) {
            return Ok(());
        }
        self.texels(&drawn, window, 1.0).ok_or(refused)
    }

    /// Closes the open layer and shows it where `masks` cover it.
    #[allow(clippy::cast_possible_truncation, reason = "whole pixels of a tile")]
    fn pop_masked(&mut self, command: &Command, masks: &bunny_ui::render::web::Masks) -> Result<(), &'static str> {
        let refused = command.kind();
        if holds_planes(command) {
            return Err(refused);
        }
        let Some(closed) = (self.open.len() > 1).then(|| self.open.pop()).flatten().flatten() else {
            return Ok(());
        };
        let bounds = self.plan.layers[closed].target();
        self.settle_clip();
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        self.plan.order.push(closed);
        let [left, top, width, height] = masks.window.map(f64::from);
        let window = [left, top, left + width, top + height];
        let shown = meet(meet(meet(bounds, clip), target), window);
        if empty(shown) {
            return Ok(());
        }
        let sides = shown.map(|side| side as i32);
        if !whole(shown) || sides[0] < 0 || sides[1] < 0 {
            return Err(refused);
        }
        // a white layer the masks keep: what is left of it is their coverage
        let mut recorder = Recorder::new(Drawn::Cropped { window: IntRect::new(sides[0], sides[1], sides[2], sides[3]) });
        recorder.push(Command::PushLayer);
        let area = bunny_ui::render::web::Area { left: shown[0], top: shown[1], right: shown[2], bottom: shown[3] };
        recorder.push(Command::Fill { area, color: Rgba::new(255, 255, 255, 255) });
        recorder.push(command.clone());
        let drawn = Cpu::alone().execute(&recorder.finish());
        let mask = Coverage { width: drawn.width as usize, height: drawn.height as usize, alpha: drawn.pixels.iter().map(|pixel| pixel.a).collect() };
        let at = self.packed(&Arc::new(mask)).ok_or(refused)?;
        #[allow(clippy::cast_precision_loss, reason = "texels of the atlas")]
        let texel = [(shown[0] - bounds[0]) as f32, (shown[1] - bounds[1]) as f32, at.0 as f32, at.1 as f32];
        let picture = LAYER_BIT | u32::try_from(closed).unwrap_or(0);
        self.push_quad((shown, shown), target, texel, [1.0; 4], KIND_MASKED, picture, 0);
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
            bound: [0.0; 4],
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

    /// A picture laid one texel a pixel over `rect`, none when a side it shows falls between
    /// pixels.
    fn texels(&mut self, image: &Arc<Pixmap>, rect: Box4, opacity: f32) -> Option<()> {
        self.texels_from((image, [0.0, 0.0]), rect, opacity)
    }

    /// [`Builder::texels`] of a picture whose texels from `corner` on `image` holds.
    #[allow(clippy::cast_possible_truncation, reason = "whole texels of a picture")]
    fn texels_from(&mut self, (image, corner): (&Arc<Pixmap>, [f64; 2]), rect: Box4, opacity: f32) -> Option<()> {
        let (clip, target) = self.place()?;
        let shown = meet(meet(rect, clip), target);
        if empty(shown) || opacity == 0.0 {
            return Some(());
        }
        if !whole(shown) || !whole(rect) {
            return None;
        }
        let index = self.picture(image);
        let texel = [(shown[0] - rect[0] - corner[0]) as f32, (shown[1] - rect[1] - corner[1]) as f32, 0.0, 0.0];
        self.push_quad((shown, rect), target, texel, [opacity; 4], KIND_TEXELS, index, 0);
        Some(())
    }

    /// Where `mask` lies in the atlas, packed into it at its first use.
    fn packed(&mut self, mask: &Arc<Coverage>) -> Option<(u32, u32)> {
        if let Some((_, at)) = self.plan.masks.iter().find(|(kept, _)| Arc::ptr_eq(kept, mask)) {
            return Some(*at);
        }
        let (width, height) = (u32::try_from(mask.width).ok()?, u32::try_from(mask.height).ok()?);
        if self.shelf.0 + width > ATLAS_WIDTH {
            self.shelf = (0, self.shelf.1 + self.shelf.2, 0);
        }
        if width > ATLAS_WIDTH || self.shelf.1 + height > ATLAS_HEIGHT {
            return None;
        }
        let at = (self.shelf.0, self.shelf.1);
        self.shelf = (self.shelf.0 + width, self.shelf.1, self.shelf.2.max(height));
        self.plan.atlas = (self.plan.atlas.0.max(at.0 + width), self.plan.atlas.1.max(at.1 + height));
        self.plan.masks.push((Arc::clone(mask), at));
        Some(at)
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
        let at = self.packed(mask).ok_or(refused)?;
        #[allow(clippy::cast_possible_truncation, reason = "texels of the atlas")]
        let texel = [(f64::from(at.0) + rect[0] - left) as f32, (f64::from(at.1) + rect[1] - top) as f32, 0.0, 0.0];
        self.push_quad((rect, rect), target, texel, premultiplied(color, 1.0), KIND_MASK, 0, 0);
        Ok(())
    }

    /// A picture drawn by `Sampling::Mipmap` into `area`: snapped to whole pixels as the CPU
    /// snaps it, whole.
    fn image(&mut self, image: &Arc<Pixmap>, area: Box4) -> Result<(), &'static str> {
        let rect = area.map(nearest);
        if rect[2] - rect[0] == f64::from(image.width) && rect[3] - rect[1] == f64::from(image.height) {
            return self.texels(image, rect, 1.0).ok_or("Image clipped between pixels");
        }
        self.picture_rect(image, rect, None)
    }

    /// A picture whose sides may fall between pixels. A background larger than its box is cut to it
    /// before Skia sees it; one moved by part of a pixel, or repeated from its mipmaps, is left to
    /// the CPU.
    #[allow(clippy::cast_possible_truncation, clippy::float_cmp, reason = "Blink cuts in single precision; the sides are compared as they came")]
    fn placed(&mut self, image: &Arc<Pixmap>, area: Box4, clip: Box4) -> Result<(), &'static str> {
        let size = [area[2] - area[0], area[3] - area[1]];
        let texels = [f64::from(image.width), f64::from(image.height)];
        let again = self.laid.as_ref().is_some_and(|(laid, at)| {
            // tiles of one background: as large, a whole number of tiles apart
            let apart = [0, 1].map(|axis| (area[axis] - at[axis]) / size[axis]);
            Arc::ptr_eq(laid, image) && *at != area && apart.iter().all(|tiles| (tiles - tiles.round()).abs() < 0.01)
        });
        self.laid = Some((Arc::clone(image), area));
        if again && size[0].min(size[1] * texels[0] / texels[1]) < texels[0] * std::f64::consts::FRAC_1_SQRT_2 {
            return Err("Image repeated from its mipmaps");
        }
        if whole(area) {
            return self.picture_rect(image, area, None);
        }
        let part = meet(area, clip);
        if empty(part) {
            return Ok(());
        }
        if !whole(part) {
            return Err("Image moved between pixels");
        }
        let source = [0, 1, 2, 3].map(|side| ((part[side] - area[side % 2]) * texels[side % 2] / size[side % 2]) as f32);
        self.picture_rect(image, part, Some(source))
    }

    /// Graphite's `drawImageRect` without antialiasing: `source` (the whole picture when none)
    /// mapped onto `area`, which is snapped to whole pixels with its source moved along, and cut
    /// back to the picture where that reaches past it. Sampled through the image shader's inverted local
    /// matrix, from its mipmaps when shown smaller than Skia's `CanDisableMipmap` lets go of them.
    #[allow(clippy::cast_possible_truncation, reason = "Skia maps in single precision")]
    fn picture_rect(&mut self, image: &Arc<Pixmap>, area: Box4, source: Option<[f32; 4]>) -> Result<(), &'static str> {
        let mut from = source.unwrap_or([0.0, 0.0, image.width as f32, image.height as f32]);
        let to = single(area);
        if from[0] >= from[2] || from[1] >= from[3] || to[0] >= to[2] || to[1] >= to[3] {
            return Ok(());
        }
        if self.place().is_none_or(|(clip, target)| empty(meet(meet(area.map(nearest), clip), target))) {
            return Ok(());
        }
        // Chrome's decode cache uploads a picture shown at half its size or less from the level it
        // has scaled it to on the CPU
        let shown = |axis: usize, side: u32| f64::from(to[axis + 2] - to[axis]) / f64::from(from[axis + 2] - from[axis]) * f64::from(side);
        let level = mipmap_level((image.width, image.height), (shown(0, image.width), shown(1, image.height)));
        let level = self.kept(image, level);
        let reduced;
        let image = if level > 0 {
            reduced = self.reduced(image, level);
            let scale = [reduced.width as f32 / image.width as f32, reduced.height as f32 / image.height as f32];
            from = [from[0] * scale[0], from[1] * scale[1], from[2] * scale[0], from[3] * scale[1]];
            &reduced
        } else {
            image
        };
        let index = self.picture(image);
        let size = (image.width, image.height);
        self.picture_shape((size, ((0, 0), size)), (from, to), source.is_some(), PAINT_PICTURE, index)
    }

    /// The picture `part` holds some texels of, laid out as [`Builder::image`],
    /// [`Builder::placed`] and [`Builder::picture_rect`] lay out the whole one.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "as they lay it out")]
    fn part(&mut self, part: &Part, area: Box4, sampling: Sampling, clip: Box4) -> Result<(), &'static str> {
        if !part.sound() {
            return Err("Part unsound");
        }
        let source = [f64::from(part.source.0), f64::from(part.source.1)];
        let level = [f64::from(part.size.0), f64::from(part.size.1)];
        let (area, cut) = match sampling {
            Sampling::Mipmap(_) => (area.map(nearest), None),
            Sampling::Cut(_, texels) => (area, Some(texels)),
            Sampling::Smooth => return Err("Part standing for vectors"),
            Sampling::Placed(_) => {
                let size = [area[2] - area[0], area[3] - area[1]];
                let again = self.laid.as_ref().is_some_and(|(laid, at)| {
                    let apart = [0, 1].map(|axis| (area[axis] - at[axis]) / size[axis]);
                    Arc::ptr_eq(laid, &part.pixels) && *at != area && apart.iter().all(|tiles| (tiles - tiles.round()).abs() < 0.01)
                });
                self.laid = Some((Arc::clone(&part.pixels), area));
                if again && size[0].min(size[1] * source[0] / source[1]) < source[0] * std::f64::consts::FRAC_1_SQRT_2 {
                    return Err("Image repeated from its mipmaps");
                }
                if whole(area) {
                    (area, None)
                } else {
                    let shown = meet(area, clip);
                    if empty(shown) {
                        return Ok(());
                    }
                    if !whole(shown) {
                        return Err("Image moved between pixels");
                    }
                    let texels = [0, 1, 2, 3].map(|side| ((shown[side] - area[side % 2]) * source[side % 2] / size[side % 2]) as f32);
                    (shown, Some(texels))
                }
            }
        };
        let corner = part.corner;
        if cut.is_none() && [area[2] - area[0], area[3] - area[1]] == level {
            let from = [f64::from(corner.0), f64::from(corner.1)];
            return self.texels_from((&part.pixels, from), area, 1.0).ok_or("Image clipped between pixels");
        }
        let scale = [(level[0] / source[0]) as f32, (level[1] / source[1]) as f32];
        let from = cut.unwrap_or([0.0, 0.0, source[0] as f32, source[1] as f32]);
        let from = [from[0] * scale[0], from[1] * scale[1], from[2] * scale[0], from[3] * scale[1]];
        let to = single(area);
        if from[0] >= from[2] || from[1] >= from[3] || to[0] >= to[2] || to[1] >= to[3] {
            return Ok(());
        }
        if self.place().is_none_or(|(clip, target)| empty(meet(meet(area.map(nearest), clip), target))) {
            return Ok(());
        }
        let held = (part.pixels.width, part.pixels.height);
        // the mipmaps of some of the texels are not those of all of them
        let shrunk = ((to[2] - to[0]) / (from[2] - from[0])).min((to[3] - to[1]) / (from[3] - from[1]));
        if held != part.size && shrunk < std::f32::consts::FRAC_1_SQRT_2 {
            return Err("Part drawn from its mipmaps");
        }
        let index = self.picture(&part.pixels);
        self.picture_shape((part.size, (corner, held)), (from, to), cut.is_some(), PAINT_PICTURE, index)
    }

    /// Graphite's draw of the texels `from` of a picture of `size` onto `to`, the picture's
    /// textures the plan's from `index` on: they hold `held` texels of it, from `corner`.
    #[allow(clippy::cast_precision_loss, reason = "a picture's sides")]
    #[allow(clippy::type_complexity, reason = "a picture's sides, and the corner and sides of what is held of it")]
    fn picture_shape(&mut self, (size, (corner, held)): ((u32, u32), ((u32, u32), (u32, u32))), (mut from, mut to): ([f32; 4], [f32; 4]), sourced: bool, kind: u32, index: u32) -> Result<(), &'static str> {
        let (width, height) = (size.0 as f32, size.1 as f32);
        let whole_source = [0.0, 0.0, width, height];
        let corner = (corner.0 as f32, corner.1 as f32);
        let Some((clip, target)) = self.place() else {
            return Ok(());
        };
        let ratio = |from: [f32; 4], to: [f32; 4]| ((to[2] - to[0]) / (from[2] - from[0]), (to[3] - to[1]) / (from[3] - from[1]));
        let snapped = to.map(f32::round);
        if snapped != to {
            // dstToSrc.mapRect of the snapped rect
            let (sx, sy) = ratio(to, from);
            let (tx, ty) = (from[0] - to[0] * sx, from[1] - to[1] * sy);
            from = [snapped[0] * sx + tx, snapped[1] * sy + ty, snapped[2] * sx + tx, snapped[3] * sy + ty];
            to = snapped;
        }
        if to[0] >= to[2] || to[1] >= to[3] {
            return Ok(());
        }
        // SkMatrix::RectToRect(src, dst), then inverted
        let (sx, sy) = ratio(from, to);
        let (tx, ty) = (to[0] - from[0] * sx, to[1] - from[1] * sy);
        let kept = [from[0].max(0.0), from[1].max(0.0), from[2].min(width), from[3].min(height)];
        if kept != from {
            if kept[0] >= kept[2] || kept[1] >= kept[3] {
                return Ok(());
            }
            to = [kept[0] * sx + tx, kept[1] * sy + ty, kept[2] * sx + tx, kept[3] * sy + ty];
        }
        let rect = to.map(f64::from);
        if empty(meet(meet(rect, clip), target)) {
            return Ok(());
        }
        let scissor = Self::scissor(clip, target).ok_or("Image clipped between pixels")?;
        let mipmapped = sx.min(sy) < std::f32::consts::FRAC_1_SQRT_2;
        if mipmapped {
            let textures = if kind == PAINT_PLANES { 3 } else { 1 };
            for picture in &mut self.plan.pictures[index as usize..][..textures] {
                picture.1 = true;
            }
        }
        // laid one texel a pixel, Skia drops the filter
        let filtered = (sx, sy) != (1.0, 1.0) || tx.fract() != 0.0 || ty.fract() != 0.0;
        let pad = if kind == PAINT_PLANES { self.planes_uniforms(index, kept, filtered) } else { 0 };
        let whole = aligned(rect);
        let ltrb = whole.map_or(to, single);
        let (ix, iy) = (1.0 / sx, 1.0 / sy);
        // Graphite's kLinearInset
        let inset = 0.5 + 0.00001;
        let cut = sourced && kept != whole_source;
        let shape = Shape {
            flags: [if whole.is_some() { -1.0 } else { 1.0 }; 4],
            radii: [ltrb[0], ltrb[2], ltrb[2], ltrb[0]],
            ltrb: [ltrb[1], ltrb[1], ltrb[3], ltrb[3]],
            center: [0.0; 4],
            offset: Self::offset(target),
            color: [1.0; 4],
            clip: scissor,
            map: [ix, iy, -tx * ix - corner.0, -ty * iy - corner.1],
            inv: [1.0 / held.0 as f32, 1.0 / held.1 as f32, 0.0, 0.0],
            bound: [kept[0] + inset - corner.0, kept[1] + inset - corner.1, kept[2] - inset - corner.0, kept[3] - inset - corner.1],
            kind,
            picture: index,
            level: u32::from(mipmapped) + if cut { LEVEL_CUT } else { 0 },
            pad,
            analytic: 0,
            spare: [0; 3],
        };
        self.put_shape(if whole.is_some() { Step::Cover } else { Step::EdgeQuad }, shape, rect, true, target);
        Ok(())
    }

    /// A picture kept as planes, laid out as [`Builder::image`], [`Builder::placed`] and
    /// [`Builder::picture_rect`] lay out one of pixels, from the level the planes hold.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "as they lay it out")]
    fn planes(&mut self, planes: &Arc<Planes>, area: Box4, sampling: Sampling) -> Result<(), &'static str> {
        if !planes.sound() {
            return Err("Planes unsound");
        }
        let texels = [f64::from(planes.size.0), f64::from(planes.size.1)];
        let (area, source) = match sampling {
            Sampling::Mipmap(_) => (area.map(nearest), None),
            Sampling::Cut(_, source) => (area, Some(source)),
            Sampling::Placed(_) if whole(area) => (area, None),
            // a background cut between pixels, or repeated
            Sampling::Placed(_) => return Err("Planes placed between pixels"),
            Sampling::Smooth => return Err("Planes standing for vectors"),
        };
        let held = planes.held();
        let scale = [(f64::from(held.0) / texels[0]) as f32, (f64::from(held.1) / texels[1]) as f32];
        let from = source.unwrap_or([0.0, 0.0, planes.size.0 as f32, planes.size.1 as f32]);
        let from = [from[0] * scale[0], from[1] * scale[1], from[2] * scale[0], from[3] * scale[1]];
        let to = single(area);
        if from[0] >= from[2] || from[1] >= from[3] || to[0] >= to[2] || to[1] >= to[3] {
            return Ok(());
        }
        if self.place().is_none_or(|(clip, target)| empty(meet(meet(area.map(nearest), clip), target))) {
            return Ok(());
        }
        let kept = |(source, _): &(Source, bool)| matches!(source, Source::Plane(of, 0) if Arc::ptr_eq(of, planes));
        let index = self.plan.pictures.iter().position(kept).unwrap_or_else(|| {
            self.plan.pictures.extend([0, 1, 2].map(|plane| (Source::Plane(Arc::clone(planes), plane), false)));
            self.plan.pictures.len() - 3
        });
        self.picture_shape((held, ((0, 0), held)), (from, to), source.is_some(), PAINT_PLANES, u32::try_from(index).unwrap_or(u32::MAX))
    }

    /// What `sk_hw_yuv_no_swizzle_image_shader` and `sk_color_space_transform` are given for the
    /// planes from texture `index`, read within `subset` of the picture: one over the luma's and
    /// the chroma's sides in luma texels, the boxes each is clamped to, then the profile's curve
    /// and matrix. Where in the plan's taps they start.
    #[allow(clippy::cast_precision_loss, reason = "a picture's sides")]
    fn planes_uniforms(&mut self, index: u32, subset: [f32; 4], filtered: bool) -> u32 {
        let Some((Source::Plane(planes, _), _)) = self.plan.pictures.get(index as usize) else { return 0 };
        let (size, chroma) = (planes.held(), planes.sides[1]);
        // SkYUVAInfo's subsampling, 1 or 2 an axis
        let factor = |whole: u32, plane: u32| if plane < whole { 2.0_f32 } else { 1.0 };
        let (across, down) = (factor(size.0, chroma.0), factor(size.1, chroma.1));
        let (width, height) = (size.0 as f32, size.1 as f32);
        let (wide, tall) = (chroma.0 as f32 * across, chroma.1 as f32 * down);
        const OPEN: f32 = 1.0e9;
        let mut luma = [-OPEN, -OPEN, OPEN, OPEN];
        let mut shade = luma;
        let holds = subset[0] <= 0.0 && subset[1] <= 0.0 && subset[2] >= width && subset[3] >= height;
        if !holds || (wide, tall) != (width, height) {
            let inset = 0.5 + 0.00001;
            luma = [subset[0] + inset, subset[1] + inset, subset[2] - inset, subset[3] - inset];
            let mut by = [inset, inset];
            if !filtered {
                by = [0.5; 2];
            } else if across > 1.0 || down > 1.0 {
                let low = |side: f32, factor: f32| ((side * (1.0 / factor)).floor() + 0.5) * factor;
                let high = |side: f32, factor: f32| ((side * (1.0 / factor)).ceil() - 0.5) * factor;
                let within = [
                    (subset[0] + 0.5).max(low(subset[0], across)),
                    (subset[1] + 0.5).max(low(subset[1], down)),
                    (subset[2] - 0.5).min(high(subset[2], across)),
                    (subset[3] - 0.5).min(high(subset[3], down)),
                ];
                by = [
                    (within[0] - subset[0]).max(subset[2] - within[2]),
                    (within[1] - subset[1]).max(subset[3] - within[3]),
                ];
            }
            shade = [subset[0] + by[0], subset[1] + by[1], subset[2] - by[0], subset[3] - by[1]];
        }
        let gamut = planes.gamut;
        let mut words = vec![1.0 / width, 1.0 / height, 1.0 / wide, 1.0 / tall];
        words.extend(luma);
        words.extend(shade);
        words.push(if gamut.is_some() { 1.0 } else { 0.0 });
        words.extend(gamut.map_or([0.0; 7], |gamut| gamut.curve));
        words.extend(gamut.map_or([0.0; 9], |gamut| {
            let [r, g, b] = gamut.matrix;
            [r[0], r[1], r[2], g[0], g[1], g[2], b[0], b[1], b[2]]
        }));
        words.push(if planes.limited { 1.0 } else { 0.0 });
        let start = self.plan.taps.len();
        self.plan.taps.extend_from_slice(words.as_chunks::<2>().0);
        u32::try_from(start).unwrap_or(u32::MAX)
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
        self.settle_clip();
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

    /// Adds what `command` draws, by the CPU where the GPU's own ways do not reach, or tells the
    /// kind of what this module cannot draw.
    fn command(&mut self, command: &Command) -> Result<(), &'static str> {
        let holds = matches!(
            command,
            Command::PushClip(_)
                | Command::PushRoundedClip(_)
                | Command::PushPolygonClip(_)
                | Command::PushAntialiasedClip(_)
                | Command::PushPathClip(_)
                | Command::PushAliasedClip(_)
                | Command::PopClip
                | Command::PushLayer
                | Command::PushBoundedLayer(_)
                | Command::EnterTiles(_)
                | Command::LeaveTiles
                | Command::PopLayer(_)
                | Command::PopMasked(_)
        );
        // these read what is painted under them
        let reads = matches!(command, Command::BlurLayer { .. } | Command::FilterLayer(_) | Command::Backdrop { .. });
        if holds || reads {
            return self.native(command);
        }
        self.settle_clip();
        let open = self.open.last().copied().flatten();
        let before = open.map(|index| {
            let layer = &self.plan.layers[index];
            (index, layer.quads.len(), layer.shapes.len(), layer.batches.clone())
        });
        let Err(refused) = self.native(command) else {
            return Ok(());
        };
        if let Some((index, quads, shapes, batches)) = before {
            let layer = &mut self.plan.layers[index];
            layer.quads.truncate(quads);
            layer.shapes.truncate(shapes);
            layer.batches = batches;
        }
        self.refused = None;
        self.alone(command).map_err(|_| refused)?;
        self.refused.take().map_or(Ok(()), |_| Err(refused))
    }

    /// Adds what `command` draws through Graphite's own steps, or tells why it cannot.
    fn native(&mut self, command: &Command) -> Result<(), &'static str> {
        let clip = *self.clips.last().ok_or("PopClip")?;
        let refused = command.kind();
        match command {
            Command::PushClip(area) => {
                self.clips.push(meet(clip, [area.left, area.top, area.right, area.bottom]));
                self.rounds.push(None);
            }
            Command::PushRoundedClip(shape) => {
                let rrect = shape.skia();
                let rect = rrect.rect();
                let round = (!rrect.is_rect()).then(|| RoundClip::of(&rrect));
                // Graphite scissors to the clip's bounds rounded out
                let bound = rect.map(f64::from);
                let out = [bound[0].floor(), bound[1].floor(), bound[2].ceil(), bound[3].ceil()];
                let depth = self.open.len();
                let target = self.place().map_or(clip, |(_, target)| target);
                let cuts = self.rounds.iter().flatten().any(|(outline, of)| {
                    *of == depth && matches!(outline, Outline::Round(other) if !other.contains(bound))
                });
                match round {
                    // the shaders cut by one clip of even corners, the stencil by the others
                    Some(round) if cuts || round.analytic(target).is_none() => {
                        self.clip_to(bound, &rounded_verbs(&round), false);
                    }
                    Some(round) => {
                        self.clips.push(meet(clip, out));
                        self.rounds.push(Some((Outline::Round(round), depth)));
                    }
                    None => {
                        self.clips.push(meet(clip, bound));
                        self.rounds.push(None);
                    }
                }
            }
            Command::PopClip => {
                self.clips.pop();
                self.rounds.pop();
                if self.clips.is_empty() {
                    return Err(refused);
                }
            }
            Command::EnterTiles(_) | Command::LeaveTiles => {}
            Command::PushLayer => self.push_layer(None),
            Command::PushBoundedLayer(bound) => {
                self.push_layer(Some([bound.left, bound.top, bound.right, bound.bottom].map(i64::from)));
            }
            Command::PopLayer(opacity) => self.pop_layer(*opacity)?,
            Command::PopMasked(masks) => self.pop_masked(command, masks)?,
            Command::Fill { area, color } => self.fill([area.left, area.top, area.right, area.bottom], *color)?,
            Command::FillRounded { shape, color } => self.fill_rounded(shape, *color)?,
            Command::FillRing { outer, inner, colors, .. } => {
                if colors.iter().any(|color| *color != colors[0]) {
                    return Err("FillRing of many colors");
                }
                self.ring(outer, inner, colors[0])?;
            }
            Command::Frame { area, width, color, .. } => {
                let half = width / 2.0;
                #[allow(clippy::cast_possible_truncation, reason = "Skia draws in single precision")]
                let rect = [(area.left + half) as f32, (area.top + half) as f32, (area.right - half) as f32, (area.bottom - half) as f32];
                #[allow(clippy::cast_possible_truncation, reason = "Skia draws in single precision")]
                self.stroke(rect, [0.0; 4], *width as f32, false, *color)?;
            }
            Command::Glyph { mask, left, top, color } => self.glyph(mask, *left, *top, *color)?,
            Command::Gradient(tile) => self.gradient(tile)?,
            Command::Shadow(shadow) => self.shadow(shadow)?,
            Command::Figure { figure, color } => self.figure(command, figure, *color)?,
            // an underline, or a box moved by part of a pixel: a rect to Skia
            Command::FillPolygon { points, color } => {
                let slanted = match **points {
                    [a, b, c, d] => a.1 != b.1 || b.0 != c.0 || c.1 != d.1 || d.0 != a.0 || a.0 > c.0 || a.1 > c.1,
                    _ => true,
                };
                if slanted {
                    let bounds = points.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |[l, t, r, b], &(x, y)| [l.min(x), t.min(y), r.max(x), b.max(y)]);
                    return self.covered(command, bounds, bounds, *color);
                }
                let (a, c) = (points[0], points[2]);
                self.fill([a.0, a.1, c.0, c.1], *color)?;
            }
            Command::Pixels { image, left, top, alpha } => {
                #[allow(clippy::cast_precision_loss, reason = "picture origins are small")]
                let (left, top) = (*left as f64, *top as f64);
                let rect = [left, top, left + f64::from(image.width), top + f64::from(image.height)];
                self.texels(image, rect, f32::from(*alpha) / 255.0).ok_or(refused)?;
            }
            Command::Lay { pixels, left, top, opacity } => {
                #[allow(clippy::cast_precision_loss, reason = "picture origins are small")]
                let (left, top) = (*left as f64, *top as f64);
                let rect = [left, top, left + f64::from(pixels.width), top + f64::from(pixels.height)];
                let shared = Arc::new(lifted(pixels));
                self.texels(&shared, rect, f32::from(*opacity) / 255.0).ok_or(refused)?;
            }
            Command::Image { image, area, sampling: Sampling::Mipmap(_) } => {
                self.image(image, [area.left, area.top, area.right, area.bottom])?;
            }
            // a canvas, a video or a drawing at its own size
            Command::Image { image, area, sampling: Sampling::Smooth } => {
                let rect = [area.left, area.top, area.right, area.bottom];
                if !whole(rect) || (rect[2] - rect[0], rect[3] - rect[1]) != (f64::from(image.width), f64::from(image.height)) {
                    return Err("SmoothImage scaled");
                }
                self.texels(image, rect, 1.0).ok_or("SmoothImage clipped between pixels")?;
            }
            Command::Image { image, area, sampling: Sampling::Placed(_) } => self.placed(image, [area.left, area.top, area.right, area.bottom], clip)?,
            Command::Image { image, area, sampling: Sampling::Cut(_, source) } => {
                self.picture_rect(image, [area.left, area.top, area.right, area.bottom], Some(*source))?;
            }
            Command::Part { part, area, sampling } => {
                self.part(part, [area.left, area.top, area.right, area.bottom], *sampling, clip)?;
            }
            Command::Planes { planes, area, sampling } => {
                self.planes(planes, [area.left, area.top, area.right, area.bottom], *sampling)?;
            }
            Command::PushPolygonClip(polygon) => {
                let area = polygon.area();
                let verbs = polygon_verbs(polygon.points().iter().copied().map(point_of));
                self.clip_to([area.left, area.top, area.right, area.bottom], &verbs, polygon.is_even_odd());
            }
            Command::PushAliasedClip(points) => {
                let bounds = points.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |[l, t, r, b], point| {
                    let (x, y) = (f64::from(point.x), f64::from(point.y));
                    [l.min(x), t.min(y), r.max(x), b.max(y)]
                });
                self.clip_to(bounds, &polygon_verbs(points.iter().copied()), false);
            }
            Command::PushPathClip(path) => {
                let bounds = path.bounds().map_or([0.0; 4], |bounds| bounds.map(f64::from));
                self.clip_to(bounds, path.verbs(), path.rule() == FillRule::EvenOdd);
            }
            Command::PushAntialiasedClip(area) => {
                let rect = [area.left, area.top, area.right, area.bottom];
                let near = rect.map(f64::round);
                if rect.iter().zip(&near).all(|(side, near)| (side - near).abs() <= 0.125) {
                    self.clips.push(meet(clip, near));
                    self.rounds.push(None);
                } else {
                    let corners = [(rect[0], rect[1]), (rect[2], rect[1]), (rect[2], rect[3]), (rect[0], rect[3])];
                    self.clip_to(rect, &polygon_verbs(corners.into_iter().map(point_of)), false);
                }
            }
            Command::BlurLayer { area, sigma } => {
                self.filtered([area.left, area.top, area.right, area.bottom], &[Filter::Blur(*sigma)], None)?;
            }
            Command::FilterLayer(chain) => self.filtered(clip, &chain.filters, None)?,
            Command::Backdrop { area, chain } => {
                self.filtered([area.left, area.top, area.right, area.bottom], &chain.filters, Some(chain.margin))?;
            }
            _ => return Err(refused),
        }
        self.refused.take().map_or(Ok(()), Err)
    }

    /// Ends the drawing of layer `index` and starts another in its place at `bounds`, empty.
    /// The new one is not among the open: whoever asks puts it there.
    fn shown_in(&mut self, bounds: [i64; 4], index: usize) -> usize {
        let from = self.plan.layers[index].bounds;
        self.plan.order.push(index);
        let mut layer = Layer { bounds, ..Layer::default() };
        layer.lay(layer_picture(index), from, bounds);
        self.plan.layers.push(layer);
        self.plan.layers.len() - 1
    }

    /// The open layer's pixels in `area` with `filters` run over them one after the other
    /// (`FilterResult`): what lies past them is clear, or, `mirrored` that many pixels far, their
    /// mirror image, as Blink has Skia tile a backdrop. The layer ends here and one that starts
    /// as its copy takes its place; a backdrop is laid through the clips.
    #[allow(clippy::cast_possible_truncation, reason = "whole pixels of a tile")]
    fn filtered(&mut self, area: Box4, filters: &[Filter], mirrored: Option<i64>) -> Result<(), &'static str> {
        if filters.iter().any(|filter| matches!(filter, Filter::Matrix(matrix) if matrix[19] > 0.0)) && mirrored.is_none() {
            // it would color what nothing was painted on
            return Err("FilterLayer that fills");
        }
        let (Some((clip, target)), Some(under)) = (self.place(), self.open.last().copied().flatten()) else {
            return Ok(());
        };
        let held = meet(area, target);
        let held = [held[0].floor(), held[1].floor(), held[2].ceil(), held[3].ceil()];
        let shown = if mirrored.is_some() { meet(held, clip) } else { held };
        if empty(held) || empty(shown) {
            return Ok(());
        }
        let shown = [shown[0].floor(), shown[1].floor(), shown[2].ceil(), shown[3].ceil()];
        let reach = |filter: &Filter| match filter {
            Filter::Blur(sigma) => blur::reach(*sigma as f32) as i64,
            Filter::DropShadow { sigma, offset, .. } => blur::reach(*sigma as f32) as i64 + offset.0.abs().max(offset.1.abs()),
            Filter::Matrix(_) => 0,
        };
        let margin = mirrored.unwrap_or(0).max(filters.iter().map(reach).sum::<i64>());
        let inside = held.map(|side| side as i64);
        let bounds = [inside[0] - margin, inside[1] - margin, inside[2] + margin, inside[3] + margin];
        if (bounds[2] - bounds[0]).max(bounds[3] - bounds[1]) > 1 << 14 {
            return Err("filter of a large area");
        }
        let before = self.plan.layers[under].bounds;
        self.plan.order.push(under);
        let mut read = Layer { bounds, ..Layer::default() };
        if mirrored.is_some() {
            let sides = bounds.map(|side| side as f32);
            let at = [inside[0] - before[0], inside[1] - before[1], inside[2] - before[0], inside[3] - before[1]];
            read.quad(Quad {
                rect: [0.0, 0.0, sides[2] - sides[0], sides[3] - sides[1]],
                uv: at.map(|side| side as f32),
                color: [1.0; 4],
                kind: KIND_MIRROR,
                picture: layer_picture(under),
                pad: [u32::try_from(margin).unwrap_or(0), 0],
                analytic: 0,
                spare: [0; 3],
            });
        } else {
            read.lay(layer_picture(under), before, bounds);
        }
        let mut last = self.finished(read);
        for filter in filters {
            last = self.filter(last, bounds, filter);
        }
        let mut over = Layer { bounds: before, ..Layer::default() };
        let within = shown.map(|side| side as i64);
        // a clip on whole pixels only: the layer keeps what lies around it
        let shaped = mirrored.is_some() && self.rounds.iter().flatten().any(|(_, depth)| *depth == self.open.len());
        if shaped {
            over.lay(layer_picture(under), before, before);
        } else {
            let [left, top, right, bottom] = within;
            for part in [
                [before[0], before[1], before[2], top],
                [before[0], bottom, before[2], before[3]],
                [before[0], top, left, bottom],
                [right, top, before[2], bottom],
            ] {
                over.lay_part(layer_picture(under), before, part);
            }
            over.lay_part(last, bounds, within);
        }
        self.plan.layers.push(over);
        let index = self.plan.layers.len() - 1;
        if let Some(open) = self.open.last_mut() {
            *open = Some(index);
        }
        if self.plan.root == under {
            self.plan.root = index;
        }
        if shaped {
            self.settle_clip();
            #[allow(clippy::cast_precision_loss, reason = "pixels of a tile")]
            let texel = [(within[0] - bounds[0]) as f32, (within[1] - bounds[1]) as f32, 0.0, 0.0];
            self.push_quad((shown, shown), target, texel, [1.0; 4], KIND_TEXELS, last, 0);
        }
        Ok(())
    }

    /// `from`, a finished layer at `bounds`, with one filter run over it.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "pixels of a tile")]
    fn filter(&mut self, from: u32, bounds: [i64; 4], filter: &Filter) -> u32 {
        let size = [bounds[2] - bounds[0], bounds[3] - bounds[1]];
        let blurred = |builder: &mut Self, from: u32, sigma: f32| {
            if sigma <= 0.03 {
                from
            } else if sigma > blur::MOST {
                builder.blur_small(from, size.map(|side| side as f32), sigma)
            } else {
                builder.blur(from, [0, 0, size[0], size[1]], sigma)
            }
        };
        match filter {
            Filter::Blur(sigma) => blurred(self, from, *sigma as f32),
            Filter::Matrix(matrix) => self.colored(from, size, matrix),
            Filter::DropShadow { offset, sigma, color } => {
                let [r, g, b, a] = [color.r, color.g, color.b, color.a].map(|channel| f32::from(channel) / 255.0);
                let mut matrix = [0.0; 20];
                (matrix[4], matrix[9], matrix[14], matrix[18]) = (r, g, b, a);
                let tinted = self.colored(from, size, &matrix);
                let shadow = blurred(self, tinted, *sigma as f32);
                let whole = [0, 0, size[0], size[1]];
                let moved = [offset.0, offset.1, size[0] + offset.0, size[1] + offset.1];
                let mut both = Layer { bounds: whole, ..Layer::default() };
                both.lay(shadow, moved, whole);
                both.lay(from, whole, whole);
                self.finished(both)
            }
        }
    }

    /// `from`, a finished layer of `size`, through a color matrix over straight channels.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "pixels of a tile")]
    fn colored(&mut self, from: u32, size: [i64; 2], matrix: &[f32; 20]) -> u32 {
        let start = u32::try_from(self.plan.taps.len()).unwrap_or(0);
        self.plan.taps.extend_from_slice(matrix.as_chunks::<2>().0);
        let mut layer = Layer { bounds: [0, 0, size[0], size[1]], ..Layer::default() };
        layer.quad(Quad {
            rect: [0.0, 0.0, size[0] as f32, size[1] as f32],
            uv: [0.0; 4],
            color: [1.0; 4],
            kind: KIND_MATRIX,
            picture: from,
            pad: [0, start],
            analytic: 0,
            spare: [0; 3],
        });
        self.finished(layer)
    }
}

/// `pixels`, held premultiplied, as pictures are held.
fn lifted(pixels: &Pixmap) -> Pixmap {
    let straight = |pixel: &Rgba| Rgba::from_premultiplied([pixel.r, pixel.g, pixel.b, pixel.a]);
    Pixmap { width: pixels.width, height: pixels.height, pixels: pixels.pixels.iter().map(straight).collect() }
}

/// The picture index that names the plan's layer `index`.
fn layer_picture(index: usize) -> u32 {
    LAYER_BIT | u32::try_from(index).unwrap_or(0)
}

impl Plan {
    /// Which texture each layer is drawn into, none for the root, and how large those are: one
    /// that nothing reads any more is drawn into again, so a chain of blurs takes two.
    fn slots(&self) -> (Vec<Option<usize>>, Vec<(u32, u32)>) {
        let mut last = vec![0; self.layers.len()];
        for (step, index) in self.order.iter().enumerate() {
            for picture in self.layers[*index].batches.iter().filter_map(|batch| batch.picture) {
                if picture & LAYER_BIT != 0
                    && let Some(last) = last.get_mut((picture & !LAYER_BIT) as usize)
                {
                    *last = step;
                }
            }
        }
        let mut slots = vec![None; self.layers.len()];
        let mut sizes: Vec<(u32, u32)> = Vec::new();
        // until which step each texture is read
        let mut taken: Vec<usize> = Vec::new();
        for (step, index) in self.order.iter().enumerate() {
            if *index == self.root {
                continue;
            }
            let size = self.layers[*index].size();
            let free = (0..sizes.len()).find(|slot| sizes[*slot] == size && taken[*slot] < step);
            let slot = free.unwrap_or_else(|| {
                sizes.push(size);
                taken.push(0);
                sizes.len() - 1
            });
            taken[slot] = last[*index].max(step);
            slots[*index] = Some(slot);
        }
        (slots, sizes)
    }

    /// What `stream` draws into a target `size` pixels large whose top left lies at `origin`
    /// in the stream's pixels; the kind of what it cannot draw when it holds one.
    fn of(stream: &Stream, origin: (i64, i64), size: (u32, u32)) -> Result<Self, &'static str> {
        Self::gather(stream, origin, size, None)
    }

    /// [`Plan::of`], which goes on past what it cannot draw when `all` is there to keep the kinds.
    fn gather(stream: &Stream, origin: (i64, i64), size: (u32, u32), mut all: Option<&mut Vec<&'static str>>) -> Result<Self, &'static str> {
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
        let cut = [left, top, left + i64::from(size.0), top + i64::from(size.1)];
        // a filter near an edge of the target reads what the stream holds past it
        let reads = |command: &Command| matches!(command, Command::BlurLayer { .. } | Command::FilterLayer(_) | Command::Backdrop { .. });
        let bounds = if stream.commands().iter().any(reads) {
            #[allow(clippy::cast_possible_truncation, reason = "a surface's sides")]
            [area.left as i64, area.top as i64, area.right as i64, area.bottom as i64]
        } else {
            cut
        };
        let root = Layer { bounds, ..Layer::default() };
        let mut builder = Builder {
            plan: Self { layers: vec![root], ..Self::default() },
            clips: vec![[area.left, area.top, area.right, area.bottom]],
            rounds: vec![None],
            paths: 0,
            refused: None,
            open: vec![Some(0)],
            shelf: (0, 0, 0),
            patches: Vec::new(),
            laid: None,
            levels: Vec::new(),
            held: Vec::new(),
            rows: tile_rows(match surface {
                Drawn::Page { width, .. } => width,
                Drawn::Window { layer, .. } => layer.width(),
                _ => u32::MAX,
            }),
        };
        for command in stream.commands() {
            if let Err(refused) = builder.command(command) {
                match all.as_deref_mut() {
                    Some(all) => {
                        if !all.contains(&refused) {
                            all.push(refused);
                        }
                    }
                    None => return Err(refused),
                }
            }
        }
        let whole = builder.plan.root;
        if bounds != cut {
            let root = builder.shown_in(cut, whole);
            builder.plan.root = root;
        }
        let mut plan = builder.plan;
        plan.order.push(plan.root);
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

/// Every kind of command that keeps `stream` on the CPU, each once.
pub fn refusals(stream: &Stream) -> Vec<&'static str> {
    let area = stream.surface().area();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a surface's size")]
    let size = ((area.right - area.left) as u32, (area.bottom - area.top) as u32);
    let mut all = Vec::new();
    if let Err(refused) = Plan::gather(stream, (0, 0), size, Some(&mut all)) {
        all.push(refused);
    }
    all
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

// What the stencil counts: corners of triangles, in the target's pixels.
vertex float4 fan_vertex(uint vertex_id [[vertex_id]], const device float2* points [[buffer(0)]],
                         constant float2& size [[buffer(1)]]) {
    float2 at = points[vertex_id];
    return float4(at.x / size.x * 2.0 - 1.0, 1.0 - at.y / size.y * 2.0, 0.0, 1.0);
}

fragment float4 fan_fragment() {
    return float4(0.0);
}

static float4 tile_paint(Out in, texture2d<float> atlas,
                              texture2d<float> picture, sampler smooth, const device float2* taps) {
    uint2 texel = uint2(in.position.xy - in.rect.xy + in.texel.xy);
    switch (in.kind) {
        case 0: case 7: return in.color;
        case 1: return in.color * atlas.read(texel).r;
        case 2: return picture.read(texel) * in.color.a;
        case 6: return picture.read(texel) * atlas.read(uint2(in.position.xy - in.rect.xy + in.texel.zw)).r;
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
                float2 texel = at / (2.0 * inverse) * float2(picture.get_width(), picture.get_height());
                return in.color * picture.read(uint2(texel)).a;
            }
            if (in.level == 4) {
                return in.color * picture.read(uint2(in.position.xy - in.texel.xy)).a;
            }
            if (in.level == 3) {
                // circle_blur_coverage_fn
                float distance = length((coords - in.texel.xy) * in.texel.z) - in.texel.w;
                return in.color * picture.read(uint2(clamp(distance * 512.0, 0.0, 511.0), 0)).a;
            }
            float2 pos = max(sides.xy, sides.zw);
            coverage.x = picture.sample(smooth, float2(inverse * pos.x, 0.5), level(0.0)).a;
            coverage.y = picture.sample(smooth, float2(inverse * pos.y, 0.5), level(0.0)).a;
            return in.color * (coverage.x * coverage.y);
        }
        case 8: {
            // SkTileMode::kMirror
            int2 first = int2(in.texel.xy);
            int2 span = int2(in.texel.zw) - first;
            int2 away = int2(in.position.xy - in.rect.xy) - int(in.level);
            away -= 2 * span * int2(floor(float2(away) / float2(2 * span)));
            return picture.read(uint2(first + select(away, 2 * span - 1 - away, away >= span)));
        }
        case 9: {
            // sk_color_space_transform's unpremultiply, sk_matrix_colorfilter
            const device float* m = (const device float*)(taps + as_type<uint>(in.bias));
            float4 color = picture.read(texel);
            color.rgb = color.a > 0.0 ? color.rgb / color.a : float3(0.0);
            float4 out;
            for (int row = 0; row < 4; ++row) {
                const device float* by = m + row * 5;
                out[row] = dot(color, float4(by[0], by[1], by[2], by[3])) + by[4];
            }
            out = saturate(out);
            return float4(out.rgb * out.a, out.a);
        }
        default: return float4(0.0);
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
    float4 color; float4 clip; float4 map; float4 inv; float4 bound;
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

struct Ramp {
    float4 colors[8]; float4 offsets[2]; float4 across; float4 down; int4 dither;
    uint count; uint spread; uint radial; uint dithered;
};

// Where a paint reads its picture or its gradient, worked out in the vertex shader as
// Graphite lifts its local matrices there.
static float2 lifted(Shape shape, const device Ramp* ramps, float2 local) {
    if (shape.kind == 3) {
        return local * shape.map.xy + shape.map.zw;
    }
    if (shape.kind == 1) {
        float2 texel = local * shape.map.xy + shape.map.zw;
        return shape.level >= 4 ? texel : texel * shape.inv.xy;
    }
    if (shape.kind == 2) {
        const device Ramp& ramp = ramps[shape.picture];
        return float2(ramp.across.x * local.x + ramp.across.y * local.y + ramp.across.z,
                      ramp.down.w * local.x + ramp.down.x * local.y + ramp.down.y);
    }
    return local;
}

struct CoverOut {
    float4 position [[position]];
    float2 coords;
    uint instance [[flat]];
};

// cover_bounds_vertex_fn
vertex CoverOut cover_vertex(uint vertexID [[vertex_id]], uint instance [[instance_id]],
                             const device Shape* shapes [[buffer(0)]], constant float2& size [[buffer(1)]],
                             const device Ramp* ramps [[buffer(2)]]) {
    Shape shape = shapes[instance];
    float2 local = mix(float2(shape.radii.x, shape.ltrb.x), float2(shape.radii.y, shape.ltrb.z), float2(vertexID / 2, vertexID % 2));
    float2 at = local + shape.offset.xy;
    CoverOut out;
    out.position = float4(at.x / size.x * 2.0 - 1.0, 1.0 - at.y / size.y * 2.0, 0.0, 1.0);
    out.coords = lifted(shape, ramps, local);
    out.instance = instance;
    return out;
}

vertex ShapeOut shape_vertex(uint vertexID [[vertex_id]], uint instance [[instance_id]],
                             const device Shape* shapes [[buffer(0)]], constant float2& size [[buffer(1)]],
                             const device Ramp* ramps [[buffer(2)]]) {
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
    out.local = lifted(shape, ramps, localPos);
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
                           const device Shape* shapes [[buffer(0)]], constant float2& size [[buffer(1)]],
                           const device Ramp* ramps [[buffer(2)]]) {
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
    out.local = lifted(shape, ramps, localPos);
    out.instance = instance;
    return out;
}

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
static float4 ramp_paint(const device Ramp& ramp, float2 coords, float2 at) {
    float2 t;
    if (ramp.radial != 0) {
        t = float2(length(coords), 1);
    } else {
        t = float2(coords.x + 0.00001, 1);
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

// SkSL's kSharpenTexturesBias: as a constant, since the compiler rounds one another way than a
// value read at run time.
constant float kSharpen = -0.475;

// $apply_srgb_xfer_fn, both ways
static float3 transfer(float3 x, float4 gabc, float3 def) {
    float3 low = abs(x);
    return sign(x) * select(pow(gabc[1] * low + gabc[2], float3(gabc[0])) + def[1], (gabc[3] * low) + def[2], low < float3(def[0]));
}

// sk_hw_yuv_no_swizzle_image_shader, then sk_color_space_transform to sRGB
static float4 planes_paint(Shape shape, float2 coords, const device float2* words, texture2d<float> luma, texture2d<float> blue, texture2d<float> red, sampler smooth) {
    const device float* word = (const device float*)(words + shape.pad);
    float2 shade = clamp(coords, float2(word[8], word[9]), float2(word[10], word[11])) * float2(word[2], word[3]);
    float2 light = clamp(coords, float2(word[4], word[5]), float2(word[6], word[7])) * float2(word[0], word[1]);
    float3 yuv;
    if ((shape.level & 1) != 0) {
        yuv = float3(luma.sample(smooth, light, bias(kSharpen)).r, blue.sample(smooth, shade, bias(kSharpen)).r, red.sample(smooth, shade, bias(kSharpen)).r);
    } else {
        yuv = float3(luma.sample(smooth, light, level(0.0)).r, blue.sample(smooth, shade, level(0.0)).r, red.sample(smooth, shade, level(0.0)).r);
    }
    // SkColorMatrix_YUV2RGB of kJPEG_Full
    float3x3 turn = float3x3(float3(1.0), float3(0.0, -0.344136, 1.772), float3(1.402, -0.714136, 0.0));
    float3 shift = float3(-0.703749, 0.531211, -0.889475);
    if (word[29] != 0.0) {
        // and of kRec601_Limited
        turn = float3x3(float3(1.164384), float3(0.0, -0.391762, 2.017232), float3(1.596027, -0.812968, 0.0));
        shift = float3(-0.874202, 0.531668, -1.085631);
    }
    float3 color = saturate(turn * yuv + shift);
    if (word[12] != 0.0) {
        color = transfer(color, float4(word[13], word[14], word[15], word[16]), float3(word[17], word[18], word[19]));
        color = float3x3(float3(word[20], word[23], word[26]), float3(word[21], word[24], word[27]), float3(word[22], word[25], word[28])) * color;
        color = transfer(color, float4(as_type<float>(0x3ed55555u), as_type<float>(0x3f919280u), 0.0, as_type<float>(0x414eb852u)), float3(as_type<float>(0x3b4d2e31u), as_type<float>(0xbd612800u), 0.0));
    }
    return float4(color, 1.0) * shape.color.a;
}

static float4 shape_paint(Shape shape, float2 coords, float2 at, const device Ramp* ramps, texture2d<float> picture, sampler smooth,
                          const device float2* taps, texture2d<float> blue, texture2d<float> red) {
    if (shape.kind == 3) {
        return planes_paint(shape, coords, taps, picture, blue, red, smooth);
    }
    if (shape.kind == 1) {
        if (shape.level >= 4) {
            // sk_image_shader_clamp
            float2 at = clamp(coords, shape.bound.xy, shape.bound.zw) * shape.inv.xy;
            return (shape.level == 5 ? picture.sample(smooth, at, bias(kSharpen)) : picture.sample(smooth, at, level(0.0))) * shape.color.a;
        }
        if (shape.level == 2) {
            return picture.read(uint2(max(floor(coords), 0.0))) * shape.color.a;
        }
        return (shape.level != 0 ? picture.sample(smooth, coords, bias(kSharpen)) : picture.sample(smooth, coords, level(0.0))) * shape.color.a;
    }
    if (shape.kind == 2) {
        return ramp_paint(ramps[shape.picture], coords, at - shape.offset.xy);
    }
    return shape.color;
}

static bool clipped(Shape shape, float2 at) {
    return at.x < shape.clip.x || at.y < shape.clip.y || at.x >= shape.clip.z || at.y >= shape.clip.w;
}

fragment float4 shape_fragment(ShapeOut in [[stage_in]], const device Shape* shapes [[buffer(0)]],
                               const device Ramp* ramps [[buffer(1)]], const device Analytic* analytics [[buffer(2)]],
                               texture2d<float> picture [[texture(1)]], sampler smooth [[sampler(0)]],
                               const device float2* taps [[buffer(3)]],
                               texture2d<float> blue [[texture(2)]], texture2d<float> red [[texture(3)]]) {
    Shape shape = shapes[in.instance];
    if (clipped(shape, in.position.xy)) {
        discard_fragment();
    }
    float coverage = analytic_rrect_coverage(in.position, in.jacobian, in.edgeDistances, in.xRadii, in.yRadii,
                                             in.strokeParams, in.perPixelControl);
    if (shape.analytic != 0) {
        coverage *= analytic_clip(analytics, shape.analytic, in.position.xy);
    }
    return shape_paint(shape, in.local, in.position.xy, ramps, picture, smooth, taps, blue, red) * coverage;
}

fragment float4 cover_fragment(CoverOut in [[stage_in]], const device Shape* shapes [[buffer(0)]],
                               const device Ramp* ramps [[buffer(1)]], const device Analytic* analytics [[buffer(2)]],
                               texture2d<float> picture [[texture(1)]], sampler smooth [[sampler(0)]],
                               const device float2* taps [[buffer(3)]],
                               texture2d<float> blue [[texture(2)]], texture2d<float> red [[texture(3)]]) {
    Shape shape = shapes[in.instance];
    if (clipped(shape, in.position.xy)) {
        discard_fragment();
    }
    float4 color = shape_paint(shape, in.coords, in.position.xy, ramps, picture, smooth, taps, blue, red);
    return shape.analytic == 0 ? color : color * analytic_clip(analytics, shape.analytic, in.position.xy);
}

fragment float4 edge_fragment(EdgeOut in [[stage_in]], const device Shape* shapes [[buffer(0)]],
                              const device Ramp* ramps [[buffer(1)]], const device Analytic* analytics [[buffer(2)]],
                              texture2d<float> picture [[texture(1)]], sampler smooth [[sampler(0)]],
                               const device float2* taps [[buffer(3)]],
                               texture2d<float> blue [[texture(2)]], texture2d<float> red [[texture(3)]]) {
    Shape shape = shapes[in.instance];
    if (clipped(shape, in.position.xy)) {
        discard_fragment();
    }
    float2 outerDist = min(in.edgeDistances.xy, in.edgeDistances.zw);
    float coverage = saturate(min(outerDist.x, outerDist.y) * in.position.w);
    if (shape.analytic != 0) {
        coverage *= analytic_clip(analytics, shape.analytic, in.position.xy);
    }
    return shape_paint(shape, in.local, in.position.xy, ramps, picture, smooth, taps, blue, red) * coverage;
}

";

/// The pipelines of one sample count, and the triangles' that only count when it is many.
struct Pipes {
    quads: Owned,
    cover: Owned,
    rrect: Owned,
    edge: Owned,
}

/// What drawing in 4x MSAA takes beside: made at the first tile that does.
struct Many {
    pipes: Pipes,
    fan: Owned,
    /// By [`Test::index`].
    tests: Vec<Owned>,
}

/// What every draw of the process uses, made at the first and let go of [`IDLE`] after the last.
struct Kit {
    /// What the draws write into, one for each under way at once.
    scratch: Mutex<Vec<Scratch>>,
    many: OnceLock<Option<Many>>,
    pipes: Pipes,
    rrect_indices: Owned,
    edge_indices: Owned,
    sampler: Owned,
    /// The one texel a draw without a picture binds.
    blank: Owned,
    library: Owned,
    /// Last, as all the rest was made by its device.
    channel: Arc<Channel>,
}

unsafe impl Send for Kit {}
unsafe impl Sync for Kit {}

impl Drop for Kit {
    fn drop(&mut self) {
        RELEASED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Memory a draw fills before the GPU reads it, kept for the next one so that the driver makes
/// none for each tile; the system may take it in between.
struct Scratch {
    buffer: Owned,
    room: usize,
    atlas: Owned,
    sides: (u32, u32),
}

/// The least bytes a scratch buffer holds.
const SCRATCH_ROOM: usize = 1 << 16;
/// The least rows a scratch atlas holds.
const SCRATCH_ROWS: u32 = 256;
/// Where a run of items may start in a scratch buffer.
const SCRATCH_STEP: usize = 256;

const PURGEABLE_NON_VOLATILE: u64 = 2;
const PURGEABLE_VOLATILE: u64 = 3;

impl Scratch {
    /// One that holds `bytes` of items and an atlas of `sides`: a spare of the kit's when one is
    /// large enough.
    unsafe fn take(kit: &Kit, bytes: usize, sides: (u32, u32)) -> Option<Self> {
        let spare = kit.scratch.lock().unwrap_or_else(PoisonError::into_inner).pop();
        let device = kit.channel.device;
        unsafe {
            let (mut buffer, mut atlas) = (None, None);
            let mut kept = (0, (0, 0));
            if let Some(spare) = spare {
                spare.keep(true);
                kept = (spare.room, spare.sides);
                (buffer, atlas) = (Some(spare.buffer), Some(spare.atlas));
            }
            let (mut room, mut held) = kept;
            if buffer.is_none() || room < bytes {
                room = bytes.next_power_of_two().max(SCRATCH_ROOM);
                drop(buffer.take());
                let made = Owned(msg_id_u64_u64(device, sel("newBufferWithLength:options:"), room as u64, 0));
                buffer = (!made.0.is_null()).then_some(made);
            }
            if atlas.is_none() || held.0 < sides.0 || held.1 < sides.1 {
                held = (ATLAS_WIDTH, sides.1.next_multiple_of(SCRATCH_ROWS).max(SCRATCH_ROWS));
                drop(atlas.take());
                atlas = texture(device, PIXEL_FORMAT_R8, held, &[], 0);
            }
            Some(Self { buffer: buffer?, room, atlas: atlas?, sides: held })
        }
    }

    /// Has the system leave its memory alone, or take it when it needs some.
    unsafe fn keep(&self, keep: bool) {
        let state = if keep { PURGEABLE_NON_VOLATILE } else { PURGEABLE_VOLATILE };
        unsafe {
            msg_u64_u64(self.buffer.0, sel("setPurgeableState:"), state);
            msg_u64_u64(self.atlas.0, sel("setPurgeableState:"), state);
        }
    }

    /// Gives it back to `kit` once the GPU is done with it.
    unsafe fn give(self, kit: &Kit) {
        unsafe { self.keep(false) };
        kit.scratch.lock().unwrap_or_else(PoisonError::into_inner).push(self);
    }
}

/// The items of a draw laid one run after the other, as a scratch buffer holds them.
#[derive(Default)]
struct Items(Vec<u8>);

impl Items {
    /// Adds `items` and tells where they start; room for one even when there are none.
    fn lay<T: Copy>(&mut self, items: &[T]) -> u64 {
        let start = self.0.len().next_multiple_of(SCRATCH_STEP);
        self.0.resize(start, 0);
        // plain numbers without padding, as the shaders read them
        self.0.extend_from_slice(unsafe { std::slice::from_raw_parts(items.as_ptr().cast::<u8>(), std::mem::size_of_val(items)) });
        self.0.resize(self.0.len().max(start + SCRATCH_STEP), 0);
        start as u64
    }
}

/// Whether some thread is making the kit.
static MAKING: AtomicBool = AtomicBool::new(false);

thread_local! {
    static WORKER: Cell<bool> = const { Cell::new(false) };
}

/// Says that this thread draws tiles for another to show: it takes turns with the others that do,
/// so that the driver holds one command buffer's memory for all of them, and waits for the
/// pipelines to be made. A thread that never says so waits for neither.
pub fn take_turns() {
    WORKER.set(true);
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
        if !WORKER.get() && MAKING.load(Ordering::Acquire) {
            return None;
        }
        let mut kept = KIT.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((kit, last)) = kept.as_mut() {
            *last = Instant::now();
            return Some(Arc::clone(kit));
        }
        MAKING.store(true, Ordering::Release);
        let made = unsafe { Self::make() };
        MAKING.store(false, Ordering::Release);
        let kit = Arc::new(made?);
        MADE.fetch_add(1, Ordering::Relaxed);
        *kept = Some((Arc::clone(&kit), Instant::now()));
        std::thread::Builder::new().name("bunny-gpu-idle".into()).spawn(watch).ok()?;
        Some(kit)
    }

    unsafe fn make() -> Option<Self> {
        let channel = channel::open()?;
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let made = Self::build(channel);
            objc_autoreleasePoolPop(pool);
            made.inspect_err(|reason| eprintln!("bunny_ui tiles: {reason}")).ok()
        }
    }

    unsafe fn build(channel: Arc<Channel>) -> Result<Self, String> {
        unsafe {
            let device = channel.device;
            let mut error: Id = null_mut();
            let options = msg_id(msg_id(class("MTLCompileOptions"), sel("alloc")), sel("init"));
            // as Dawn compiles Chrome's shaders
            msg_void_bool(options, sel("setFastMathEnabled:"), 1);
            let library = Owned(msg_id_id_id_ptr(
                device,
                sel("newLibraryWithSource:options:error:"),
                ns_string(SHADERS),
                options,
                &mut error,
            ));
            msg_void(options, sel("release"));
            if library.0.is_null() {
                return Err(format!("shader compile failed: {}", error_message(error)));
            }
            let pipes = Pipes::build(device, library.0, 1)?;
            let (Some(rrect_indices), Some(edge_indices)) = (buffer(device, &RRECT_INDICES), buffer(device, &EDGE_INDICES)) else {
                return Err("no index buffers".to_string());
            };
            let descriptor = msg_id(msg_id(class("MTLSamplerDescriptor"), sel("alloc")), sel("init"));
            msg_void_u64(descriptor, sel("setMinFilter:"), FILTER_LINEAR);
            msg_void_u64(descriptor, sel("setMagFilter:"), FILTER_LINEAR);
            msg_void_u64(descriptor, sel("setMipFilter:"), MIP_FILTER_LINEAR);
            msg_void_u64(descriptor, sel("setSAddressMode:"), ADDRESS_CLAMP_TO_EDGE);
            msg_void_u64(descriptor, sel("setTAddressMode:"), ADDRESS_CLAMP_TO_EDGE);
            let sampler = Owned(msg_id_arg(device, sel("newSamplerStateWithDescriptor:"), descriptor));
            msg_void(descriptor, sel("release"));
            if sampler.0.is_null() {
                return Err("no sampler".to_string());
            }
            let blank = texture(device, PIXEL_FORMAT_RGBA8, (1, 1), &[0; 4], 4).ok_or("no blank texture")?;
            Ok(Self {
                scratch: Mutex::new(Vec::new()),
                many: OnceLock::new(),
                pipes,
                rrect_indices,
                edge_indices,
                sampler,
                blank,
                library,
                channel,
            })
        }
    }

    /// What 4x MSAA takes, made at its first use.
    fn many(&self) -> Option<&Many> {
        let made = || unsafe { Many::build(self.channel.device, self.library.0) };
        self.many.get_or_init(|| made().inspect_err(|reason| eprintln!("bunny_ui tiles: {reason}")).ok()).as_ref()
    }
}

/// A pipeline drawn into BGRA with `samples` a pixel, beside a stencil when they are many.
unsafe fn tile_pipeline(device: Id, library: Id, (vertex, fragment): (&str, &str), samples: u64, paints: bool) -> Result<Owned, String> {
    unsafe {
        build_pipeline_with(device, library, vertex, fragment, PIXEL_FORMAT_BGRA8, PassBlend::Premultiplied, |descriptor, attachment| {
            if samples > 1 {
                msg_void_u64(descriptor, sel("setRasterSampleCount:"), samples);
                msg_void_u64(descriptor, sel("setStencilAttachmentPixelFormat:"), PIXEL_FORMAT_STENCIL8);
            }
            if !paints {
                msg_void_u64(attachment, sel("setWriteMask:"), 0);
            }
        })
        .map(Owned)
    }
}

impl Pipes {
    unsafe fn build(device: Id, library: Id, samples: u64) -> Result<Self, String> {
        let made = |vertex, fragment| unsafe { tile_pipeline(device, library, (vertex, fragment), samples, true) };
        Ok(Self {
            quads: made("tile_vertex", "tile_fragment")?,
            cover: made("cover_vertex", "cover_fragment")?,
            rrect: made("shape_vertex", "shape_fragment")?,
            edge: made("edge_vertex", "edge_fragment")?,
        })
    }
}

impl Many {
    unsafe fn build(device: Id, library: Id) -> Result<Self, String> {
        unsafe {
            Ok(Self {
                pipes: Pipes::build(device, library, SAMPLES)?,
                fan: tile_pipeline(device, library, ("fan_vertex", "fan_fragment"), SAMPLES, false)?,
                tests: Test::ALL.iter().map(|test| stencil_state(device, *test)).collect::<Option<_>>().ok_or("no stencil state")?,
            })
        }
    }
}

/// The depth and stencil state of `test`; its reference is always [`STENCIL_CLIP`].
unsafe fn stencil_state(device: Id, test: Test) -> Option<Owned> {
    let (compare, reads, writes, failed, [front, back]) = test.state();
    unsafe {
        let descriptor = Owned(msg_id(msg_id(class("MTLDepthStencilDescriptor"), sel("alloc")), sel("init")));
        for (face, passed) in [("setFrontFaceStencil:", front), ("setBackFaceStencil:", back)] {
            let stencil = Owned(msg_id(msg_id(class("MTLStencilDescriptor"), sel("alloc")), sel("init")));
            msg_void_u64(stencil.0, sel("setStencilCompareFunction:"), compare);
            msg_void_u64(stencil.0, sel("setStencilFailureOperation:"), failed);
            msg_void_u64(stencil.0, sel("setDepthStencilPassOperation:"), passed);
            msg_void_u32(stencil.0, sel("setReadMask:"), reads as u32);
            msg_void_u32(stencil.0, sel("setWriteMask:"), writes as u32);
            msg_void_id(descriptor.0, sel(face), stencil.0);
        }
        let made = Owned(msg_id_arg(device, sel("newDepthStencilStateWithDescriptor:"), descriptor.0));
        (!made.0.is_null()).then_some(made)
    }
}

/// An attachment of [`SAMPLES`] a pixel that lives in the GPU's own tile memory only.
unsafe fn sampled_attachment(device: Id, format: u64, (width, height): (u32, u32)) -> Option<Owned> {
    unsafe {
        let descriptor = msg_id_u64_u64_u64_bool(
            class("MTLTextureDescriptor"),
            sel("texture2DDescriptorWithPixelFormat:width:height:mipmapped:"),
            format,
            u64::from(width.max(1)),
            u64::from(height.max(1)),
            0,
        );
        msg_void_u64(descriptor, sel("setTextureType:"), TEXTURE_TYPE_2D_MULTISAMPLE);
        msg_void_u64(descriptor, sel("setSampleCount:"), SAMPLES);
        msg_void_u64(descriptor, sel("setUsage:"), TEXTURE_USAGE_RENDER_TARGET);
        msg_void_u64(descriptor, sel("setStorageMode:"), STORAGE_MODE_MEMORYLESS);
        let texture = Owned(msg_id_arg(device, sel("newTextureWithDescriptor:"), descriptor));
        (!texture.0.is_null()).then_some(texture)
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

/// Fills `level` of `texture`, `width` by `height` pixels large.
unsafe fn replace(texture: &Owned, level: u64, (width, height): (u32, u32), bytes: &[u8], per_row: u32) {
    unsafe {
        msg_void_region_u64_ptr_u64(
            texture.0,
            sel("replaceRegion:mipmapLevel:withBytes:bytesPerRow:"),
            MTLRegion {
                origin: MTLOrigin { x: 0, y: 0, z: 0 },
                size: MTLSize { width: u64::from(width), height: u64::from(height), depth: 1 },
            },
            level,
            bytes.as_ptr().cast(),
            u64::from(per_row),
        );
    }
}

/// The next of `SkMipmap::Build`'s levels: half as large rounded down, each premultiplied pixel the
/// sum of the two (three, weighed 1-2-1, along an odd side) it covers on each axis, cut to a byte.
fn halved<const N: usize>(pixels: &[[u8; N]], (width, height): (u32, u32)) -> (Vec<[u8; N]>, (u32, u32)) {
    const ONE: &[u32] = &[1];
    const TWO: &[u32] = &[1, 1];
    const THREE: &[u32] = &[1, 2, 1];
    let taps = |side: u32| if side == 1 { ONE } else if side % 2 == 1 { THREE } else { TWO };
    let (across, down) = (taps(width), taps(height));
    let total = across.iter().sum::<u32>() * down.iter().sum::<u32>();
    let size = ((width / 2).max(1), (height / 2).max(1));
    let mut half = Vec::with_capacity(size.0 as usize * size.1 as usize);
    for y in 0..size.1 {
        for x in 0..size.0 {
            let mut sum = [0u32; N];
            for (row, by) in (2 * y..).zip(down) {
                for (column, weight) in (2 * x..).zip(across) {
                    let pixel = pixels[row as usize * width as usize + column as usize];
                    for (sum, channel) in sum.iter_mut().zip(pixel) {
                        *sum += u32::from(channel) * weight * by;
                    }
                }
            }
            #[allow(clippy::cast_possible_truncation, reason = "a mean of bytes")]
            half.push(sum.map(|sum| (sum / total) as u8));
        }
    }
    (half, size)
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
        if width > 0 && height > 0 && !bytes.is_empty() {
            replace(&texture, 0, (width, height), bytes, per_row);
        }
        Some(texture)
    }
}

/// A texture of `bytes`, `N` a pixel, with its mipmaps when `mipmapped`.
unsafe fn uploaded<const N: usize>(device: Id, format: u64, size: (u32, u32), bytes: &[u8], mipmapped: bool) -> Option<Owned> {
    unsafe {
        #[allow(clippy::cast_possible_truncation, reason = "bytes a pixel")]
        let pixel = N as u32;
        let made = texture_levels(device, format, size, bytes, size.0 * pixel, mipmapped)?;
        if mipmapped && size != (1, 1) {
            // MakeBitmapProxyView uploads what SkMipmap::Build halves on the CPU
            let (mut pixels, mut size) = halved(bytes.as_chunks::<N>().0, size);
            for level in 1.. {
                replace(&made, level, size, pixels.as_flattened(), size.0 * pixel);
                if size == (1, 1) {
                    break;
                }
                (pixels, size) = halved(&pixels, size);
            }
        }
        Some(made)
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

/// Held by the workers while one draws a tile: the driver keeps working memory for every command
/// buffer open at once, some 5 MB each, and a tile takes the GPU about a millisecond.
static DRAWING: Mutex<()> = Mutex::new(());

/// Draws `plan` into `target`, a BGRA texture `size` pixels large, cleared first; its layers
/// into textures of their own first.
unsafe fn encode(kit: &Kit, plan: &Plan, target: Id, size: (u32, u32)) -> bool {
    let _alone = WORKER.get().then(|| DRAWING.lock().unwrap_or_else(PoisonError::into_inner));
    unsafe {
        let mut items = Items::default();
        let ramps = items.lay(&plan.ramps);
        let analytics = items.lay(&plan.analytics);
        let taps = items.lay(&plan.taps);
        let points = items.lay(&plan.points);
        let runs: Vec<(u64, u64)> = plan.layers.iter().map(|layer| (items.lay(&layer.quads), items.lay(&layer.shapes))).collect();
        let Some(scratch) = Scratch::take(kit, items.0.len(), plan.atlas) else {
            return false;
        };
        let contents = msg_id(scratch.buffer.0, sel("contents")).cast::<u8>();
        let filled = !contents.is_null();
        if filled {
            std::ptr::copy_nonoverlapping(items.0.as_ptr(), contents, items.0.len());
        }
        drop(items);
        let drawn = filled && encode_with(kit, plan, (target, size), &scratch, ([ramps, analytics, taps, points], &runs));
        scratch.give(kit);
        drawn
    }
}

/// [`encode`], its items laid in `scratch`: the ramps, clips, taps and points at the first
/// offsets, each layer's quads and shapes at its pair in `runs`.
unsafe fn encode_with(
    kit: &Kit,
    plan: &Plan,
    (target, size): (Id, (u32, u32)),
    scratch: &Scratch,
    ([ramps, analytics, taps, points], runs): ([u64; 4], &[(u64, u64)]),
) -> bool {
    let device = kit.channel.device;
    let items = scratch.buffer.0;
    unsafe {
        let (width, height) = plan.atlas;
        if width > 0 && height > 0 {
            let mut bytes = vec![0u8; width as usize * height as usize];
            for (mask, (x, y)) in plan.masks.iter().map(|(mask, at)| (mask, *at)) {
                for row in 0..mask.height {
                    let to = (y as usize + row) * width as usize + x as usize;
                    bytes[to..to + mask.width].copy_from_slice(&mask.alpha[row * mask.width..(row + 1) * mask.width]);
                }
            }
            replace(&scratch.atlas, 0, plan.atlas, &bytes, width);
        }
        let mut pictures = Vec::with_capacity(plan.pictures.len());
        for (picture, smaller) in &plan.pictures {
            let made = match picture {
                Source::Pixels(picture) => {
                    let bytes: Vec<u8> = picture.pixels.iter().flat_map(|pixel| pixel.premultiplied()).collect();
                    uploaded::<4>(device, PIXEL_FORMAT_RGBA8, (picture.width, picture.height), &bytes, *smaller)
                }
                Source::Plane(planes, plane) => {
                    uploaded::<1>(device, PIXEL_FORMAT_R8, planes.sides[*plane], &planes.samples[*plane], *smaller)
                }
            };
            let Some(made) = made else {
                return false;
            };
            pictures.push(made);
        }
        let (slots, sizes) = plan.slots();
        let mut held = Vec::with_capacity(sizes.len());
        for size in sizes {
            let Some(made) = layer_texture(device, size) else {
                return false;
            };
            held.push(made);
        }
        let layers: Vec<Option<&Owned>> = slots.iter().map(|slot| slot.and_then(|slot| held.get(slot))).collect();
        let many = if plan.order.iter().any(|index| plan.layers[*index].stencil) {
            let Some(many) = kit.many() else {
                return false;
            };
            Some(many)
        } else {
            None
        };
        // the attachments of each layer drawn in MSAA, held until the GPU is done
        let mut sampled = Vec::new();
        // all it reads is held here until it is done
        let command = msg_id(kit.channel.queue, sel("commandBufferWithUnretainedReferences"));
        if command.is_null() {
            return false;
        }
        for &index in &plan.order {
            let layer = &plan.layers[index];
            let (into, extent) = match &layers[index] {
                Some(made) => (made.0, layer.size()),
                None => (target, size),
            };
            let (quads, shapes) = runs[index];
            let many = many.filter(|_| layer.stencil);
            let pass = msg_id(class("MTLRenderPassDescriptor"), sel("renderPassDescriptor"));
            let attachment = msg_id_u64(msg_id(pass, sel("colorAttachments")), sel("objectAtIndexedSubscript:"), 0);
            msg_void_u64(attachment, sel("setLoadAction:"), LOAD_ACTION_CLEAR);
            msg_void_clear_color(attachment, sel("setClearColor:"), MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 0.0 });
            if many.is_some() {
                let (Some(color), Some(stencil)) = (sampled_attachment(device, PIXEL_FORMAT_BGRA8, extent), sampled_attachment(device, PIXEL_FORMAT_STENCIL8, extent)) else {
                    return false;
                };
                msg_void_id(attachment, sel("setTexture:"), color.0);
                msg_void_id(attachment, sel("setResolveTexture:"), into);
                msg_void_u64(attachment, sel("setStoreAction:"), STORE_ACTION_RESOLVE);
                let counts = msg_id(pass, sel("stencilAttachment"));
                msg_void_id(counts, sel("setTexture:"), stencil.0);
                msg_void_u64(counts, sel("setLoadAction:"), LOAD_ACTION_CLEAR);
                msg_void_u64(counts, sel("setStoreAction:"), STORE_ACTION_DONT_CARE);
                sampled.push((color, stencil));
            } else {
                msg_void_id(attachment, sel("setTexture:"), into);
                msg_void_u64(attachment, sel("setStoreAction:"), STORE_ACTION_STORE);
            }
            let encoder = msg_id_arg(command, sel("renderCommandEncoderWithDescriptor:"), pass);
            if encoder.is_null() {
                return false;
            }
            #[allow(clippy::cast_precision_loss, reason = "a tile's size")]
            let extent = [extent.0 as f32, extent.1 as f32];
            msg_void_ptr_u64_u64(encoder, sel("setVertexBytes:length:atIndex:"), extent.as_ptr().cast(), 8, 1);
            msg_void_id_u64(encoder, sel("setFragmentTexture:atIndex:"), scratch.atlas.0, 0);
            msg_void_id_u64(encoder, sel("setFragmentSamplerState:atIndex:"), kit.sampler.0, 0);
            msg_void_id_u64_u64(encoder, sel("setFragmentBuffer:offset:atIndex:"), items, analytics, 2);
            msg_void_id_u64_u64(encoder, sel("setFragmentBuffer:offset:atIndex:"), items, taps, 3);
            if many.is_some() {
                msg_void_u32(encoder, sel("setStencilReferenceValue:"), STENCIL_CLIP as u32);
            }
            let pipes = many.map_or(&kit.pipes, |many| &many.pipes);
            for batch in &layer.batches {
                let bound = match batch.picture {
                    Some(picture) if picture & LAYER_BIT != 0 => {
                        layers.get((picture & !LAYER_BIT) as usize).copied().flatten().map_or(kit.blank.0, |made| made.0)
                    }
                    Some(picture) => pictures.get(picture as usize).map_or(kit.blank.0, |made| made.0),
                    None => kit.blank.0,
                };
                msg_void_id_u64(encoder, sel("setFragmentTexture:atIndex:"), bound, 1);
                for (chroma, slot) in [(1, 2), (2, 3)] {
                    let of = batch.picture.filter(|picture| {
                        picture & LAYER_BIT == 0 && matches!(plan.pictures.get(*picture as usize), Some((Source::Plane(..), _)))
                    });
                    let bound = of.and_then(|picture| pictures.get(picture as usize + chroma)).map_or(kit.blank.0, |made| made.0);
                    msg_void_id_u64(encoder, sel("setFragmentTexture:atIndex:"), bound, slot);
                }
                if let Some(many) = many {
                    msg_void_id(encoder, sel("setDepthStencilState:"), many.tests[batch.test.index()].0);
                }
                let count = (batch.end - batch.start) as u64;
                if !matches!(batch.step, Step::Quads | Step::Fan) {
                    msg_void_id_u64_u64(encoder, sel("setVertexBuffer:offset:atIndex:"), items, shapes, 0);
                    msg_void_id_u64_u64(encoder, sel("setVertexBuffer:offset:atIndex:"), items, ramps, 2);
                    msg_void_id_u64_u64(encoder, sel("setFragmentBuffer:offset:atIndex:"), items, shapes, 0);
                    msg_void_id_u64_u64(encoder, sel("setFragmentBuffer:offset:atIndex:"), items, ramps, 1);
                }
                let instances = |primitive: u64, corners: u64| {
                    msg_void_u64x5(
                        encoder,
                        sel("drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"),
                        primitive,
                        0,
                        corners,
                        count,
                        batch.start as u64,
                    );
                };
                match batch.step {
                    Step::Quads => {
                        msg_void_id(encoder, sel("setRenderPipelineState:"), pipes.quads.0);
                        msg_void_id_u64_u64(encoder, sel("setVertexBuffer:offset:atIndex:"), items, quads, 0);
                        instances(PRIMITIVE_TRIANGLE, 6);
                    }
                    Step::Cover => {
                        msg_void_id(encoder, sel("setRenderPipelineState:"), pipes.cover.0);
                        instances(PRIMITIVE_TRIANGLE_STRIP, 4);
                    }
                    Step::Fan => {
                        let Some(many) = many else {
                            continue;
                        };
                        msg_void_id(encoder, sel("setRenderPipelineState:"), many.fan.0);
                        msg_void_id_u64_u64(encoder, sel("setVertexBuffer:offset:atIndex:"), items, points, 0);
                        msg_void_u64x3(
                            encoder,
                            sel("drawPrimitives:vertexStart:vertexCount:"),
                            PRIMITIVE_TRIANGLE,
                            batch.start as u64,
                            count,
                        );
                    }
                    Step::RRect | Step::EdgeQuad => {
                        let (pipeline, indices, length) = if batch.step == Step::RRect {
                            (&pipes.rrect, &kit.rrect_indices, RRECT_INDICES.len())
                        } else {
                            (&pipes.edge, &kit.edge_indices, EDGE_INDICES.len())
                        };
                        msg_void_id(encoder, sel("setRenderPipelineState:"), pipeline.0);
                        msg_draw_indexed(
                            encoder,
                            sel("drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:baseVertex:baseInstance:"),
                            PRIMITIVE_TRIANGLE_STRIP,
                            length as u64,
                            INDEX_TYPE_U16,
                            indices.0,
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
    read_back(&Plan::of(stream, (0, 0), size).ok()?, size)
}

/// `plan` drawn into a target of `size` and read back, straight.
fn read_back(plan: &Plan, size: (u32, u32)) -> Option<Pixmap> {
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
        let drawn = !target.0.is_null() && encode(&kit, plan, target.0, size);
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
    use bunny_ui::render::web::{Area, Rounded};

    use super::*;

    fn page(width: u32, height: u32) -> Recorder {
        // the tests draw at once: each waits for the pipelines another is making
        take_turns();
        Recorder::new(Drawn::Page { width, height, tiles: bunny_ui::render::web::vector::ChromeTiles::SOFTWARE })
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
    fn a_small_path_is_drawn_as_the_cpu_covers_it() {
        let mut path = SkiaPath::new(FillRule::NonZero);
        let at = SkiaPoint::new;
        for verb in [SkiaVerb::Move(at(3.0, 2.5)), SkiaVerb::Line(at(20.0, 9.0)), SkiaVerb::Quad(at(12.0, 26.0), at(4.0, 18.0)), SkiaVerb::Close] {
            path.push(verb);
        }
        let stream = |path: SkiaPath| {
            let mut recorder = page(48, 48);
            recorder.push(Command::Fill { area: area(0.0, 0.0, 48.0, 48.0), color: Rgba::WHITE });
            recorder.push(Command::Figure { figure: Arc::new(SkiaFigure::Path(path)), color: Rgba::BLACK });
            recorder.finish()
        };
        let small = stream(path);
        assert_eq!(refusal(&small), None);
        if channel::open().is_none() {
            return;
        }
        let near = |a: u8, b: u8| a.abs_diff(b) <= 1;
        let (gpu, cpu) = (draw(&small).expect("drawn on the GPU"), Cpu::alone().execute(&small));
        assert!(gpu.pixels.iter().zip(&cpu.pixels).all(|(a, b)| near(a.r, b.r)));
    }

    #[test]
    fn rects_within_rects_are_told_from_other_paths() {
        let mut path = SkiaPath::rect(1.0, 1.0, 9.0, 9.0, 0);
        assert_eq!(nested_rects(&path), None);
        path.append(&SkiaPath::rect(2.0, 2.0, 8.0, 8.0, 0));
        assert_eq!(nested_rects(&path), Some([([1.0, 1.0, 9.0, 9.0], true), ([2.0, 2.0, 8.0, 8.0], true)]));
        path.append(&SkiaPath::rect(3.0, 3.0, 4.0, 4.0, 0));
        assert_eq!(nested_rects(&path), None);
    }

    /// A white page with `draws` on it, by both; none without a GPU.
    fn both(draws: Vec<Command>) -> Option<(Pixmap, Pixmap)> {
        let mut recorder = page(96, 96);
        recorder.push(Command::Fill { area: area(0.0, 0.0, 96.0, 96.0), color: Rgba::WHITE });
        for command in draws {
            recorder.push(command);
        }
        let stream = recorder.finish();
        assert_eq!(refusal(&stream), None);
        channel::open()?;
        Some((draw(&stream).expect("drawn on the GPU"), Cpu::alone().execute(&stream)))
    }

    /// The most any channel of any pixel differs, and how many pixels differ by more than one.
    fn apart((a, b): &(Pixmap, Pixmap)) -> (u8, usize) {
        let differs = |(a, b): (&Rgba, &Rgba)| {
            [a.r.abs_diff(b.r), a.g.abs_diff(b.g), a.b.abs_diff(b.b)].into_iter().max().unwrap_or(0)
        };
        let all: Vec<u8> = a.pixels.iter().zip(&b.pixels).map(differs).collect();
        (all.iter().copied().max().unwrap_or(0), all.iter().filter(|by| **by > 1).count())
    }

    fn bow(rule: FillRule) -> SkiaPath {
        let at = SkiaPoint::new;
        let mut path = SkiaPath::new(rule);
        for verb in [
            SkiaVerb::Move(at(8.0, 8.0)),
            SkiaVerb::Cubic(at(60.0, 20.0), at(80.0, 50.0), at(88.0, 88.0)),
            SkiaVerb::Line(at(8.0, 88.0)),
            SkiaVerb::Line(at(88.0, 8.0)),
            SkiaVerb::Close,
        ] {
            path.push(verb);
        }
        path
    }

    #[test]
    fn a_large_path_is_drawn_by_its_samples() {
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let color = Rgba::new(20, 90, 160, 255);
            let figure = Arc::new(SkiaFigure::Path(bow(rule)));
            // two of them, so that the first leaves no count behind
            let draws = [color, Rgba::BLACK].map(|color| Command::Figure { figure: Arc::clone(&figure), color });
            let Some(drawn) = both(draws.to_vec()) else { return };
            let (most, edges) = apart(&drawn);
            assert!(most <= 128, "two samples of four, where the path narrows to its tips: {most}");
            assert!(edges < 700, "only along the sides: {edges}");
        }
    }

    #[test]
    fn a_path_clips_what_is_drawn_until_it_is_popped() {
        let fill = |top: f64, color: Rgba| Command::Fill { area: area(0.0, top, 96.0, 96.0), color };
        let at = SkiaPoint::new;
        let mut half = SkiaPath::new(FillRule::NonZero);
        for verb in [SkiaVerb::Move(at(0.0, 0.0)), SkiaVerb::Line(at(96.0, 0.0)), SkiaVerb::Line(at(0.0, 96.0)), SkiaVerb::Close] {
            half.push(verb);
        }
        let draws = vec![
            Command::PushPathClip(Arc::new(bow(FillRule::NonZero))),
            fill(0.0, Rgba::new(200, 30, 30, 255)),
            Command::PushPathClip(Arc::new(half)),
            fill(0.0, Rgba::new(30, 200, 30, 255)),
            Command::Figure { figure: Arc::new(SkiaFigure::Path(bow(FillRule::EvenOdd))), color: Rgba::BLACK },
            Command::PopClip,
            fill(70.0, Rgba::new(30, 30, 200, 255)),
            Command::PopClip,
            fill(94.0, Rgba::BLACK),
        ];
        let Some(drawn) = both(draws) else { return };
        let (_, edges) = apart(&drawn);
        assert!(edges < 900, "only along the sides: {edges}");
    }

    #[test]
    fn two_rounded_clips_cut_a_fill_one_in_the_stencil() {
        let round = |left: f64, corner: f64| Rounded::new(area(left, 10.0, left + 60.0, 80.0), [(corner, corner); 4]);
        let draws = vec![
            Command::PushRoundedClip(round(4.0, 20.0)),
            Command::PushRoundedClip(round(20.0, 24.0)),
            Command::Fill { area: area(0.0, 0.0, 96.0, 96.0), color: Rgba::BLACK },
            Command::PopClip,
            Command::PopClip,
        ];
        let Some(drawn) = both(draws) else { return };
        let (most, edges) = apart(&drawn);
        assert!(most <= 80 && edges < 160, "{most} over {edges}");
    }

    #[test]
    fn a_masked_layer_shows_where_its_mask_covers() {
        let mut mask = Recorder::new(Drawn::Plain { width: 40, height: 40 });
        mask.push(Command::Fill { area: area(4.0, 4.0, 30.0, 30.0), color: Rgba::new(0, 0, 0, 128) });
        let masks = Arc::new(bunny_ui::render::web::Masks { window: [20, 20, 40, 40], layers: vec![(mask.finish(), false)] });
        let draws = vec![
            Command::PushLayer,
            Command::Fill { area: area(0.0, 0.0, 96.0, 96.0), color: Rgba::BLACK },
            Command::PopMasked(masks),
        ];
        let Some(drawn) = both(draws) else { return };
        assert!(apart(&drawn).0 <= 1, "{:?}", apart(&drawn));
    }

    #[test]
    fn the_tiles_of_a_view_are_a_quarter_of_it_and_no_less_than_256_rows() {
        set_base((1600, 1250));
        assert_eq!([tile_rows(1600), tile_rows(800), tile_rows(400)], [320, 640, 1280]);
        set_base((0, 0));
        assert_eq!(tile_rows(1024), 256);
    }

    #[test]
    fn mipmaps_are_cut_to_bytes_as_skia_cuts_them() {
        let gray = |value: u8| [value, value, value, 255];
        let (half, size) = halved(&[gray(1), gray(2), gray(2), gray(2)], (2, 2));
        assert_eq!((half, size), (vec![gray(1)], (1, 1)));
        // an odd side weighs 1-2-1
        let (half, size) = halved(&[gray(0), gray(100), gray(40)], (3, 1));
        assert_eq!((half, size), (vec![gray(60)], (1, 1)));
    }

    #[test]
    fn a_wide_blur_of_a_small_card_is_even() {
        use bunny_ui::render::web::{BoxShadow, Cast, Rounded};
        let shape = Rounded::new(area(30.0, 30.0, 60.0, 50.0), [(6.0, 6.0); 4]);
        let mut recorder = page(90, 80);
        recorder.push(Command::Fill { area: area(0.0, 0.0, 90.0, 80.0), color: Rgba::WHITE });
        recorder.push(Command::Shadow(Arc::new(BoxShadow { element: shape.clone(), cast: Cast::Outer { shape, square: false }, sigma: 8.0, color: Rgba::BLACK })));
        let stream = recorder.finish();
        assert_eq!(refusal(&stream), None);
        if channel::open().is_none() {
            return;
        }
        let drawn = draw(&stream).expect("drawn on the GPU");
        let at = |x: usize, y: usize| drawn.pixels[y * 90 + x].r;
        for step in 0..25 {
            assert_eq!(at(29 - step, 40), at(60 + step, 40));
            assert_eq!(at(45, 29 - step), at(45, 50 + step));
        }
        assert!(at(29, 40) < at(20, 40) && at(20, 40) < at(10, 40));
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

    /// A picture of `size` whose luma climbs across and down, its chroma flat, halved both ways.
    fn halves(size: (u32, u32)) -> Planes {
        let chroma = (size.0.div_ceil(2), size.1.div_ceil(2));
        let luma = |at: u32| u8::try_from((at % size.0 * 9 + at / size.0 * 5) % 200 + 20).unwrap();
        let flat = |value: u8| Arc::from(vec![value; (chroma.0 * chroma.1) as usize]);
        Planes {
            size,
            level: 0,
            sides: [size, chroma, chroma],
            samples: [(0..size.0 * size.1).map(luma).collect(), flat(90), flat(170)],
            limited: false,
            gamut: None,
        }
    }

    #[test]
    fn planes_in_the_range_of_video_reach_black_and_white() {
        let mut planes = halves((8, 2));
        planes.limited = true;
        planes.samples[0] = [16, 235, 0, 255, 126, 16, 235, 126].repeat(2).into();
        planes.samples[1] = Arc::from([128; 4]);
        planes.samples[2] = Arc::from([128; 4]);
        let mut recorder = page(8, 2);
        let sampling = Sampling::Mipmap(bunny_ui::render::web::Tiling::PAGE);
        recorder.push(Command::Planes { planes: Arc::new(planes), area: area(0.0, 0.0, 8.0, 2.0), sampling });
        let stream = recorder.finish();
        if channel::open().is_none() {
            return;
        }
        let drawn = draw(&stream).expect("drawn on the GPU");
        for (pixel, wanted) in drawn.pixels.iter().zip([0_u8, 255, 0, 255, 128, 0, 255, 128]) {
            assert!([pixel.r, pixel.g, pixel.b].iter().all(|side| side.abs_diff(wanted) <= 1), "{pixel:?} {wanted}");
        }
    }

    #[test]
    fn planes_draw_the_colors_they_convert_to() {
        let planes = halves((13, 9));
        let luma = Arc::clone(&planes.samples[0]);
        let mut recorder = page(32, 32);
        let sampling = Sampling::Mipmap(bunny_ui::render::web::Tiling::PAGE);
        recorder.push(Command::Fill { area: area(0.0, 0.0, 32.0, 32.0), color: Rgba::WHITE });
        recorder.push(Command::Planes { planes: Arc::new(planes), area: area(4.0, 6.0, 17.0, 15.0), sampling });
        let stream = recorder.finish();
        if channel::open().is_none() {
            return;
        }
        let drawn = draw(&stream).expect("drawn on the GPU");
        let byte = |value: f64| value.round().clamp(0.0, 255.0);
        for (at, luma) in (0..).zip(luma.iter()) {
            let (x, y) = (4 + at % 13, 6 + at / 13);
            let pixel = drawn.pixels[(y * 32 + x) as usize];
            let (luma, blue, red) = (f64::from(*luma), 90.0 - 128.0, 170.0 - 128.0);
            let wanted = [
                byte(1.402f64.mul_add(red, luma)),
                byte(0.714_136f64.mul_add(-red, 0.344_136f64.mul_add(-blue, luma))),
                byte(1.772f64.mul_add(blue, luma)),
            ];
            for (mine, wanted) in [pixel.r, pixel.g, pixel.b].into_iter().zip(wanted) {
                assert!((f64::from(mine) - wanted).abs() <= 1.0, "{x},{y}: {pixel:?} {wanted}");
            }
        }
        assert_eq!(drawn.pixels[3], Rgba::WHITE);
    }

    #[test]
    fn planes_laid_out_wrong_or_between_pixels_are_refused() {
        let refused = |planes: Planes, at: Area, sampling: Sampling| {
            let mut recorder = page(32, 32);
            recorder.push(Command::Planes { planes: Arc::new(planes), area: at, sampling });
            draw(&recorder.finish()).is_none()
        };
        if channel::open().is_none() {
            return;
        }
        let whole = area(4.0, 6.0, 17.0, 15.0);
        let mut short = halves((13, 9));
        short.sides[1] = (13, 9);
        let tiling = bunny_ui::render::web::Tiling::PAGE;
        assert!(refused(short, whole, Sampling::Mipmap(tiling)));
        assert!(refused(halves((13, 9)), area(4.5, 6.0, 17.0, 15.0), Sampling::Placed(tiling)));
        assert!(refused(halves((13, 9)), whole, Sampling::Smooth));
        assert!(!refused(halves((13, 9)), whole, Sampling::Mipmap(tiling)));
    }

    #[test]
    fn a_picture_between_two_pixels_snaps_alike_above_and_below_the_corner() {
        let mut picture = Pixmap::new(8, 40);
        for (at, pixel) in picture.pixels.iter_mut().enumerate() {
            *pixel = Rgba::opaque(u8::try_from(at / 8 * 6).unwrap(), 7, 99);
        }
        let image = Arc::new(picture);
        let drawn = |top: f64| {
            let mut recorder = page(16, 64);
            let sampling = Sampling::Mipmap(bunny_ui::render::web::Tiling::PAGE);
            let area = area(2.0, top, 10.0, top + 40.0);
            recorder.push(Command::Image { image: Arc::clone(&image), area, sampling });
            draw(&recorder.finish())
        };
        if channel::open().is_none() {
            return;
        }
        let (above, below) = (drawn(-20.5).expect("drawn"), drawn(3.5).expect("drawn"));
        for y in 0..20 {
            assert_eq!(above.pixels[y * 16 + 4], below.pixels[(y + 24) * 16 + 4], "row {y}");
        }
    }

    #[test]
    fn a_part_of_a_picture_draws_what_the_whole_one_draws() {
        let mut picture = Pixmap::new(64, 48);
        for (at, pixel) in picture.pixels.iter_mut().enumerate() {
            let byte = |by: usize| u8::try_from(at * by % 251).unwrap();
            *pixel = Rgba::opaque(byte(37), byte(101), byte(59));
        }
        let whole = Arc::new(picture);
        if channel::open().is_none() {
            return;
        }
        let tiling = bunny_ui::render::web::Tiling::PAGE;
        let (tile, clip) = ((40, 32), area(0.0, 0.0, 40.0, 32.0));
        let cases = [
            (area(-20.0, -9.0, 44.0, 39.0), Sampling::Mipmap(tiling)),
            (area(-50.0, -30.0, 62.0, 57.0), Sampling::Mipmap(tiling)),
            (area(-10.0, -8.0, 43.0, 32.0), Sampling::Mipmap(tiling)),
            (area(2.0, 3.0, 60.0, 50.0), Sampling::Cut(tiling, [10.25, 6.5, 40.0, 30.75])),
            (area(6.0, 5.0, 38.0, 29.0), Sampling::Mipmap(tiling)),
        ];
        for (at, sampling) in cases {
            let draws = |command: Command| {
                let mut recorder = page(tile.0, tile.1);
                recorder.push(command);
                draw(&recorder.finish()).expect("drawn on the GPU")
            };
            let shown = (at.right - at.left, at.bottom - at.top);
            let (level, read) = match sampling {
                Sampling::Cut(_, source) => (0, Part::read_cut((64, 48), source, at, clip)),
                _ => {
                    let level = mipmap_level((64, 48), shown);
                    (level, Part::read((64 >> level, 48 >> level), at, clip))
                }
            };
            let [left, top, right, bottom] = read.expect("shown");
            let from = mipmap(&whole, level);
            let pixels = (top..bottom)
                .flat_map(|y| {
                    let wide = from.width;
                    (left..right).map(move |x| (y * wide + x) as usize)
                })
                .map(|at| from.pixels[at])
                .collect();
            let held = Pixmap { width: right - left, height: bottom - top, pixels };
            let part = Part { source: (64, 48), level, size: (from.width, from.height), corner: (left, top), pixels: Arc::new(held) };
            let theirs = draws(Command::Image { image: Arc::clone(&whole), area: at, sampling });
            let ours = draws(Command::Part { part: Arc::new(part), area: at, sampling });
            let far = ours.pixels.iter().zip(&theirs.pixels).filter(|(a, b)| a != b).count();
            assert_eq!(far, 0, "{at:?} {sampling:?}");
        }
    }

    /// Bars of three colors, `width` by `height`, filtered by `filters`.
    fn bars(recorder: &mut Recorder) {
        recorder.push(Command::Fill { area: area(0.0, 0.0, 96.0, 64.0), color: Rgba::opaque(250, 250, 240) });
        for bar in 0..12 {
            let left = f64::from(bar) * 8.0;
            let color = [Rgba::opaque(200, 30, 10), Rgba::opaque(0, 90, 255), Rgba::opaque(20, 160, 60)][bar as usize % 3];
            recorder.push(Command::Fill { area: area(left, f64::from(bar), left + 5.0, 64.0 - f64::from(bar)), color });
        }
    }

    fn chain(filters: Vec<Filter>) -> Arc<bunny_ui::render::web::Chain> {
        Arc::new(bunny_ui::render::web::Chain { filters, margin: 40 })
    }

    const INVERT: [f32; 20] = [
        -1.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0,
    ];

    #[test]
    fn a_color_filter_changes_what_the_layer_holds_as_the_cpu_does() {
        let mut recorder = page(96, 64);
        recorder.push(Command::PushLayer);
        recorder.push(Command::Fill { area: area(10.0, 10.0, 50.0, 40.0), color: Rgba::opaque(200, 30, 10) });
        recorder.push(Command::FilterLayer(chain(vec![Filter::Matrix(INVERT)])));
        recorder.push(Command::PopLayer(1.0));
        let stream = recorder.finish();
        if channel::open().is_none() {
            return;
        }
        assert_eq!(draw(&stream).expect("drawn on the GPU"), Cpu::alone().execute(&stream));
    }

    #[test]
    fn a_backdrop_changes_only_its_box_and_blurs_only_what_lies_in_it() {
        let mut plain = page(96, 64);
        bars(&mut plain);
        let mut recorder = page(96, 64);
        bars(&mut recorder);
        let at = area(24.0, 16.0, 64.0, 48.0);
        recorder.push(Command::Backdrop { area: at, chain: chain(vec![Filter::Blur(3.0), Filter::Matrix(INVERT)]) });
        if channel::open().is_none() {
            return;
        }
        let (plain, drawn) = (draw(&plain.finish()).expect("drawn"), draw(&recorder.finish()).expect("drawn"));
        let mut changed = 0;
        for (index, (a, b)) in plain.pixels.iter().zip(&drawn.pixels).enumerate() {
            let (x, y) = (index % 96, index / 96);
            if (24..64).contains(&x) && (16..48).contains(&y) {
                changed += usize::from(a != b);
            } else {
                assert_eq!(a, b, "{x},{y}");
            }
        }
        assert!(changed > 1000, "{changed}");

        // one color stays one color, whatever lies around the box
        let mut recorder = page(96, 64);
        bars(&mut recorder);
        let flat = Rgba::opaque(40, 80, 120);
        recorder.push(Command::Fill { area: at, color: flat });
        for sigma in [1.0, 3.0, 9.0] {
            recorder.push(Command::Backdrop { area: at, chain: chain(vec![Filter::Blur(sigma)]) });
        }
        let drawn = draw(&recorder.finish()).expect("drawn");
        for y in 16..48 {
            for x in 24..64 {
                assert_eq!(drawn.pixels[y * 96 + x], flat, "{x},{y}");
            }
        }
    }

    #[test]
    fn a_tile_of_a_filtered_stream_draws_what_the_whole_of_it_draws_there() {
        let mut recorder = page(96, 64);
        recorder.push(Command::Fill { area: area(0.0, 0.0, 96.0, 64.0), color: Rgba::WHITE });
        recorder.push(Command::PushLayer);
        bars(&mut recorder);
        let shadow = Filter::DropShadow { offset: (3, 2), sigma: 2.0, color: Rgba::new(0, 0, 0, 160) };
        recorder.push(Command::FilterLayer(chain(vec![Filter::Blur(2.0), shadow])));
        recorder.push(Command::PopLayer(0.75));
        let stream = recorder.finish();
        if channel::open().is_none() {
            return;
        }
        let whole = draw(&stream).expect("drawn");
        let plan = Plan::of(&stream, (32, 16), (40, 30)).expect("planned");
        let part = read_back(&plan, (40, 30)).expect("drawn");
        for y in 0..30 {
            let from = (y + 16) * 96 + 32;
            assert_eq!(part.pixels[y * 40..(y + 1) * 40], whole.pixels[from..from + 40], "row {y}");
        }
    }

    #[test]
    fn a_shadow_dropped_without_blur_is_the_layer_moved_and_tinted_under_it() {
        let mut recorder = page(32, 32);
        recorder.push(Command::PushLayer);
        recorder.push(Command::Fill { area: area(8.0, 8.0, 16.0, 16.0), color: Rgba::opaque(200, 30, 10) });
        let shadow = Filter::DropShadow { offset: (4, 4), sigma: 0.0, color: Rgba::opaque(0, 0, 255) };
        recorder.push(Command::FilterLayer(chain(vec![shadow])));
        recorder.push(Command::PopLayer(1.0));
        let stream = recorder.finish();
        if channel::open().is_none() {
            return;
        }
        let drawn = draw(&stream).expect("drawn");
        assert_eq!(drawn.pixels[10 * 32 + 10], Rgba::opaque(200, 30, 10));
        assert_eq!(drawn.pixels[18 * 32 + 18], Rgba::opaque(0, 0, 255));
        assert_eq!(drawn.pixels[4 * 32 + 4].a, 0);
    }

    #[test]
    fn a_chain_of_blurs_takes_two_textures_of_a_size() {
        let mut recorder = page(96, 64);
        recorder.push(Command::PushLayer);
        bars(&mut recorder);
        recorder.push(Command::FilterLayer(chain(vec![Filter::Blur(3.0), Filter::Blur(3.0), Filter::Matrix(INVERT)])));
        recorder.push(Command::PopLayer(1.0));
        let plan = Plan::of(&recorder.finish(), (0, 0), (96, 64)).expect("planned");
        let (_, sizes) = plan.slots();
        let mut kinds = sizes.clone();
        kinds.sort_unstable();
        kinds.dedup();
        assert!(sizes.len() <= kinds.len() * 2, "{sizes:?}");
        assert!(plan.order.len() > sizes.len() + 2, "{sizes:?}");
    }
}
