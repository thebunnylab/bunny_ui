//! CPU rasterizer — 100% std, the same one for all four targets.
//!
//! Paints a [`DisplayList`] into an RGBA [`Bitmap`]. It is the portable
//! capital of the first pixel: on the Mac the buffer becomes `CGImage`,
//! on the web `putImageData`, on Android `Bitmap` — the platform backend
//! only blits. GPU arrives when the benchmark says so; the interface
//! (the display list) does not change.
//!
//! Snapping happens HERE, once, when converting logical coordinates into
//! pixels: edges rounded in device space (neighbors that converge to the
//! same column close without a gap), a documented and localized decision
//! — never scattered through the layout.
//!
//! Text enters through the frame's [`TextEngine`]: the engine rasterizes
//! the line into an RGBA rectangle of straight alpha and the compositor
//! here blends it into the bitmap — a single compositing path for the
//! house pixel font and for the Mac's CoreText (and for the web's
//! canvas, one day).

use crate::angle::QuarterTurn;
use crate::glass::{Lens, Pyramid};
use crate::image_engine::{ImageEngine, RawImages, raster_source};
use crate::layout::{
    Color, Corners, DisplayList, DrawCommand, GlassPaint, GradientPaint, ImagePlacement, Point,
    Rect,
};
use crate::text_engine::{PixelFont, TextEngine, TextRaster};

/// An RGBA buffer (one `0xRRGGBBAA` `u32` per pixel, rows top to
/// bottom) — what the platform backend blits into the window.
pub struct Bitmap {
    width: usize,
    height: usize,
    pixels: Vec<u32>,
    /// Clip stack in physical px (intersections already resolved) — `set`
    /// checks the top; fill, stroke and text respect it for free.
    /// What a material SAMPLES, when it is not this bitmap.
    ///
    /// A pane reads what is already painted behind it, which is normally this
    /// bitmap's own pixels. A popover, though, is presented on a panel of its
    /// own carrying only its own slice of the scene — so a material inside one
    /// samples transparency and shows nothing. The host seeds this with the
    /// window under the panel, and the pane reads it instead.
    beneath: Option<Vec<u32>>,
    /// The scene as it stood when the last pane that captures read it,
    /// kept only while a pane that shares that capture is still to come
    /// ([`GlassPaint::shares`]). A GPU tier keeps its blur pyramid for
    /// this; the raster keeps the pixels the pyramid is built from.
    captured: Option<Vec<u32>>,
    /// The ground a knockout returns a shape to. `Some` is a solid
    /// canvas: the surface is opaque and the canvas is what lies behind
    /// every paint. `None` is a surface with nothing of its own behind
    /// its paint — a translucent window, or an island over nothing — and
    /// a knockout there takes the paint away and leaves it clear.
    floor: Option<Color>,
    clip: Vec<ClipEntry>,
    /// The stack top, MIRRORED flat: `set` runs per pixel and must not
    /// pay a `Vec` deref there. An empty stack mirrors as the open
    /// sentinel, so the hot path is four integer compares, always.
    top_cut: (i64, i64, i64, i64),
    top_round: Option<ClipRound>,
}

/// The cut of an empty clip stack — everything passes.
const OPEN_CUT: (i64, i64, i64, i64) = (i64::MIN, i64::MIN, i64::MAX, i64::MAX);

/// One open clip: the hard rectangular cut every clip has always been,
/// and the curve that softens it — kept in its OWN box, because an
/// outer rect can trim the cut without moving the corner it rounds.
#[derive(Clone, Copy)]
struct ClipEntry {
    cut: (i64, i64, i64, i64),
    round: Option<ClipRound>,
}

/// The curve of a rounded clip, in physical px. The radius is clamped
/// the way `fill_rect` clamps it — the background and the cut that
/// follows it must ramp the SAME arc, or a seam is born between a box
/// and its own corner.
#[derive(Clone, Copy)]
struct ClipRound {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
    radii: Corners,
}

impl ClipRound {
    /// `None` when all four are square — the same door `fill_rect`
    /// keeps, so a hair of a radius stays the straight clip byte for
    /// byte.
    fn new((x0, y0, x1, y1): (i64, i64, i64, i64), corner_radius: Corners) -> Option<ClipRound> {
        let radii = corner_radius.clamped((x1 - x0) as f64, (y1 - y0) as f64);
        (!radii.is_zero()).then_some(ClipRound {
            x0,
            y0,
            x1,
            y1,
            radii,
        })
    }

    /// The columns of this row the curve leaves whole — a span fills
    /// between them in one go and blends only the two ends.
    fn straight(&self, y: i64) -> (i64, i64) {
        let radii = self.radii;
        let left = corner_at(y, self.y0, self.y1, radii.top_left, radii.bottom_left);
        let right = corner_at(y, self.y0, self.y1, radii.top_right, radii.bottom_right);
        if left.is_none() && right.is_none() {
            (i64::MIN, i64::MAX)
        } else {
            (self.x0 + corner_reach(left), self.x1 - corner_reach(right))
        }
    }

    /// `fill_rect`'s corner kernel, word for word — now asking each
    /// side for the corner THIS row meets.
    #[inline]
    fn coverage(&self, x: i64, y: i64) -> f64 {
        let radii = self.radii;
        let left = corner_at(y, self.y0, self.y1, radii.top_left, radii.bottom_left);
        let right = corner_at(y, self.y0, self.y1, radii.top_right, radii.bottom_right);
        let (radius, center_x, center_y) = match (left, right) {
            (Some((radius, center_y)), _) if x < self.x0 + radius.ceil() as i64 => {
                (radius, self.x0 as f64 + radius, center_y)
            }
            (_, Some((radius, center_y))) if x >= self.x1 - radius.ceil() as i64 => {
                (radius, self.x1 as f64 - radius, center_y)
            }
            _ => return 1.0,
        };
        let distance = (x as f64 + 0.5 - center_x).hypot(y as f64 + 0.5 - center_y);
        (radius - distance + 0.5).clamp(0.0, 1.0)
    }
}

/// The corner a row meets on one side of the box: its radius and the
/// centre of its arc. `None` = the row runs straight to that edge,
/// which is what a square corner gives every row it owns.
///
/// It is the single place the four radii turn into the two the loops
/// below need — a row can meet a rounded corner on one side and a
/// square one on the other, and each side answers for itself.
#[inline]
fn corner_at(y: i64, y0: i64, y1: i64, top: f64, bottom: f64) -> Option<(f64, f64)> {
    if top > 0.0 && y < y0 + top.ceil() as i64 {
        Some((top, y0 as f64 + top))
    } else if bottom > 0.0 && y >= y1 - bottom.ceil() as i64 {
        Some((bottom, y1 as f64 - bottom))
    } else {
        None
    }
}

/// How far into the box a corner reaches, in whole pixels.
#[inline]
fn corner_reach(corner: Option<(f64, f64)>) -> i64 {
    corner.map_or(0, |(radius, _)| radius.ceil() as i64)
}

fn pack(color: Color) -> u32 {
    ((color.r as u32) << 24) | ((color.g as u32) << 16) | ((color.b as u32) << 8) | color.a as u32
}

/// `color` multiplied by its own alpha — the ground a translucent
/// target starts from. `blend_px` reads its destination as
/// premultiplied, so a ground stored straight would show at full
/// strength under a paint that expected it faint.
///
/// A GPU tier clears a translucent target to this same colour, rounded
/// by this same rule, so its first pixel and the raster's agree.
#[must_use]
pub fn premultiply(color: Color) -> Color {
    let alpha = color.a as u32;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a product over 255 is a byte"
    )]
    let channel = |value: u8| div255(value as u32 * alpha) as u8;
    Color {
        r: channel(color.r),
        g: channel(color.g),
        b: channel(color.b),
        a: color.a,
    }
}

/// The ground a knockout returns a shape to on an OPAQUE target: the
/// canvas when it is solid, and nothing when it is not — a target cleared
/// to a canvas that is not solid has nothing of its own behind its paint,
/// like an island over nothing. The raster and every GPU tier ask this
/// one question, so they lower [`DrawCommand::Knockout`] alike.
#[must_use]
pub fn solid_floor(canvas: Color) -> Option<Color> {
    (canvas.a == 255).then_some(canvas)
}

/// [`premultiply`], packed — the word a translucent ground holds.
fn premultiplied(color: Color) -> u32 {
    pack(premultiply(color))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "each field is one byte of the word"
)]
const fn unpack(word: u32) -> Color {
    Color {
        r: (word >> 24) as u8,
        g: (word >> 16) as u8,
        b: (word >> 8) as u8,
        a: word as u8,
    }
}

// =============================================================================
// The pane memo
// =============================================================================

/// One pane of glass's last answer, kept so a surface whose backdrop has not
/// moved does not derive it again.
///
/// **Why one entry and not a map.** There is one pane on screen at a time in
/// practice — a card, a menu, a sheet — and a memo of a card-sized pane is
/// several megabytes. A second pane evicts the first, which is the behaviour a
/// map of two would have anyway and costs nothing to reason about.
///
/// **What it is keyed on.** The lens (its box, its corners, every knob of the
/// material) and the SCENE under it, compared byte for byte. Not a hash: a
/// comparison of the same bytes is faster than hashing them once, and it
/// cannot collide. The destination is deliberately absent — the composite
/// answers a colour and a coverage, and blending that onto whatever is there
/// stays per-frame.
struct Memo {
    signature: Vec<u8>,
    source: Vec<u32>,
    shaded: Vec<(u32, f32)>,
}

thread_local! {
    static MEMO: std::cell::RefCell<Option<Memo>> = const { std::cell::RefCell::new(None) };
}

impl Memo {
    /// The pane's answer over `band`, computed by `derive` only when the lens
    /// or the scene under it has changed.
    fn answer(
        lens: &Lens,
        pixels: &[u32],
        stride: usize,
        band: (i64, i64, i64, i64),
        derive: impl FnOnce() -> Vec<(u32, f32)>,
    ) -> Vec<(u32, f32)> {
        let signature = lens.signature(band);
        let source = read_band(pixels, stride, lens.area());
        let hit = MEMO.with_borrow(|memo| {
            memo.as_ref()
                .filter(|memo| memo.signature == signature && memo.source == source)
                .map(|memo| memo.shaded.clone())
        });
        if let Some(shaded) = hit {
            return shaded;
        }
        let shaded = derive();
        MEMO.with_borrow_mut(|memo| {
            *memo = Some(Memo {
                signature,
                source,
                shaded: shaded.clone(),
            });
        });
        shaded
    }
}

/// The scene inside `area`, row by row — what a pane reads, and nothing else.
fn read_band(pixels: &[u32], stride: usize, area: (i64, i64, i64, i64)) -> Vec<u32> {
    let height = (pixels.len() / stride.max(1)) as i64;
    let x0 = area.0.clamp(0, stride as i64);
    let x1 = area.2.clamp(x0, stride as i64);
    let y0 = area.1.clamp(0, height);
    let y1 = area.3.clamp(y0, height);
    let mut out = Vec::with_capacity(((x1 - x0) * (y1 - y0)).max(0) as usize);
    for y in y0..y1 {
        let row = y as usize * stride;
        out.extend_from_slice(&pixels[row + x0 as usize..row + x1 as usize]);
    }
    out
}

/// Exact division by 255 with rounding — the integer-compositing
/// classic: `round(x / 255)` without float.
fn div255(x: u32) -> u32 {
    let x = x + 128;
    (x + (x >> 8)) >> 8
}

/// Source-over of `src` onto `dst` (both `0xRRGGBBAA`, straight alpha):
/// `out = src·sa + dst·(1−sa)` per channel. Fast paths: opaque
/// overwrites, invisible does not touch.
fn blend_px(src: u32, dst: u32) -> u32 {
    let sa = src & 0xFF;
    if sa == 255 {
        return src;
    }
    if sa == 0 {
        return dst;
    }
    let inv = 255 - sa;
    let channel = |shift: u32| {
        let s = (src >> shift) & 0xFF;
        let d = (dst >> shift) & 0xFF;
        div255(s * sa + d * inv)
    };
    let a = sa + div255((dst & 0xFF) * inv);
    (channel(24) << 24) | (channel(16) << 16) | (channel(8) << 8) | a
}

/// Source-over of a PREMULTIPLIED `src` onto `dst`: `out = s + d·(1−sa)`
/// for every channel, alpha too, rounded as a compositor rounds it —
/// `s + (d·(255 − sa) + 127) / 255`, which `div255` is. The bytes a GPU
/// tier's `ONE, ONE_MINUS_SRC_ALPHA` blend leaves in an 8-bit target.
fn blend_premultiplied_px(src: u32, dst: u32) -> u32 {
    let sa = src & 0xFF;
    if sa == 255 {
        return src;
    }
    if src == 0 {
        return dst;
    }
    let inv = 255 - sa;
    let channel = |shift: u32| {
        let s = (src >> shift) & 0xFF;
        let d = (dst >> shift) & 0xFF;
        (s + div255(d * inv)).min(255) << shift
    };
    channel(24) | channel(16) | channel(8) | channel(0)
}

/// Straight-alpha RGBA from bytes that were blended onto a TRANSPARENT
/// ground. `blend_px` leaves `rgb = colour x coverage` there, which is
/// the premultiplied convention; `ImageData` and a canvas blit both
/// read straight. Wherever alpha is 255 this changes nothing, which is
/// why only islands ever need it.
pub use crate::image_engine::unpremultiplied;

impl Bitmap {
    pub fn new(width: usize, height: usize, background: Color) -> Self {
        Bitmap {
            width,
            height,
            pixels: vec![pack(background); width * height],
            beneath: None,
            captured: None,
            floor: solid_floor(background),
            clip: Vec::new(),
            top_cut: OPEN_CUT,
            top_round: None,
        }
    }

    /// A bitmap the SYSTEM composites over what is behind the window.
    /// The canvas lies on it at its own alpha, premultiplied; every
    /// paint after it blends as usual and leaves premultiplied pixels,
    /// the convention a compositor reads. A canvas at alpha 255 gives
    /// the bitmap [`Bitmap::new`] gives, byte for byte.
    pub fn translucent(width: usize, height: usize, canvas: Color) -> Self {
        Bitmap {
            width,
            height,
            pixels: vec![premultiplied(canvas); width * height],
            beneath: None,
            captured: None,
            floor: None,
            clip: Vec::new(),
            top_cut: OPEN_CUT,
            top_round: None,
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// The raw bytes, for the backend's blit.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    pub fn pixel(&self, x: usize, y: usize) -> Option<u32> {
        (x < self.width && y < self.height).then(|| self.pixels[y * self.width + x])
    }

    /// `R,G,B,A` bytes per pixel, row by row — the format platform blits
    /// expect with no endianness argument.
    pub fn to_rgba_bytes(&self) -> Vec<u8> {
        // one sized allocation and a straight copy per pixel — a push per
        // byte checked its capacity four times a pixel, and a looping
        // canvas pays this on every tick
        let mut bytes = vec![0u8; self.pixels.len() * 4];
        for (dst, pixel) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(&self.pixels) {
            dst.copy_from_slice(&pixel.to_be_bytes());
        }
        bytes
    }

    #[inline(always)]
    fn set(&mut self, x: i64, y: i64, color: u32) {
        if x < 0 || y < 0 || (x as usize) >= self.width || (y as usize) >= self.height {
            return;
        }
        let (cx0, cy0, cx1, cy1) = self.top_cut;
        if x < cx0 || y < cy0 || x >= cx1 || y >= cy1 {
            return;
        }
        let mut color = color;
        // the curve bites four small corner squares and nothing else —
        // everywhere else this is one predicted branch on a hot field
        if let Some(round) = &self.top_round {
            let coverage = round.coverage(x, y);
            if coverage < 1.0 {
                let alpha = ((color & 0xFF) as f64 * coverage).round() as u32;
                if alpha == 0 {
                    return;
                }
                color = (color & !0xFF) | alpha;
            }
        }
        let index = y as usize * self.width + x as usize;
        self.pixels[index] = blend_px(color, self.pixels[index]);
    }

    /// [`Self::set`] for a premultiplied `color`: a rounded clip scales
    /// every channel, and the blend is [`blend_premultiplied_px`].
    #[inline(always)]
    fn set_premultiplied(&mut self, x: i64, y: i64, color: u32) {
        if x < 0 || y < 0 || (x as usize) >= self.width || (y as usize) >= self.height {
            return;
        }
        let (cx0, cy0, cx1, cy1) = self.top_cut;
        if x < cx0 || y < cy0 || x >= cx1 || y >= cy1 {
            return;
        }
        let mut color = color;
        if let Some(round) = &self.top_round {
            let coverage = round.coverage(x, y);
            if coverage < 1.0 {
                let scaled =
                    |shift: u32| (((color >> shift) & 0xFF) as f64 * coverage).round() as u32;
                color = scaled(24) << 24 | scaled(16) << 16 | scaled(8) << 8 | scaled(0);
                if color == 0 {
                    return;
                }
            }
        }
        let index = y as usize * self.width + x as usize;
        self.pixels[index] = blend_premultiplied_px(color, self.pixels[index]);
    }

    /// Refreshes the flat mirror after a push or a pop.
    fn sync_top(&mut self) {
        match self.clip.last() {
            Some(entry) => {
                self.top_cut = entry.cut;
                self.top_round = entry.round;
            }
            None => {
                self.top_cut = OPEN_CUT;
                self.top_round = None;
            }
        }
    }

    /// Pushes a clip: the RECT intersects the open cut (exact integer
    /// boxes, as always) and the CURVE is the innermost one declared —
    /// a clip with no radius of its own INHERITS the curve already
    /// cutting, so a scroll region inside a rounded island keeps the
    /// island's corners.
    fn push_clip(&mut self, rect: Rect, corner_radius: Corners) {
        let snapped = Self::snap(rect);
        let round = ClipRound::new(snapped, corner_radius);
        let (x0, y0, x1, y1) = snapped;
        let entry = match self.clip.last().copied() {
            Some(top) => {
                let (cx0, cy0, cx1, cy1) = top.cut;
                ClipEntry {
                    cut: (x0.max(cx0), y0.max(cy0), x1.min(cx1), y1.min(cy1)),
                    round: round.or(top.round),
                }
            }
            None => ClipEntry {
                cut: snapped,
                round,
            },
        };
        self.clip.push(entry);
        self.sync_top();
    }

    fn pop_clip(&mut self) {
        self.clip.pop();
        self.sync_top();
    }

    /// Pushes an ALREADY-physical clip (the damage replay) — same stack,
    /// no snapping, intersected with the current top like any clip.
    fn push_clip_physical(&mut self, rect: DamageRect) {
        let entry = match self.clip.last().copied() {
            Some(top) => {
                let (cx0, cy0, cx1, cy1) = top.cut;
                ClipEntry {
                    cut: (
                        rect.0.max(cx0),
                        rect.1.max(cy0),
                        rect.2.min(cx1),
                        rect.3.min(cy1),
                    ),
                    // a damage rect never bends — it inherits the curve
                    round: top.round,
                }
            }
            None => ClipEntry {
                cut: rect,
                round: None,
            },
        };
        self.clip.push(entry);
        self.sync_top();
    }

    /// Overwrites the rect with `color` — a CLEAR, not a wash: alpha is
    /// written as-is, no blending (clearing with a translucent color
    /// must not accumulate over frames).
    fn clear_rect(&mut self, rect: DamageRect, packed: u32) {
        let x0 = rect.0.clamp(0, self.width as i64) as usize;
        let x1 = rect.2.clamp(0, self.width as i64) as usize;
        let y0 = rect.1.clamp(0, self.height as i64) as usize;
        let y1 = rect.3.clamp(0, self.height as i64) as usize;
        for y in y0..y1 {
            self.pixels[y * self.width + x0..y * self.width + x1].fill(packed);
        }
    }

    /// A soft halo OUTSIDE the rounded rect: quadratic falloff over
    /// `radius` px, measured from the ROUNDED edge (distance to the
    /// rect's core shrunk by `corner_radius`, minus the corner radius —
    /// the classic signed distance). The notch BEHIND a rounded corner
    /// gets shadow too: it is outside the shape, so it belongs to the
    /// halo, not to the backdrop.
    fn shadow_rect(&mut self, rect: Rect, color: Color, radius: f64, corner_radius: Corners) {
        let (x0, y0, x1, y1) = Self::snap(rect);
        let reach = radius.max(1.0);
        let reach_px = reach.round() as i64;
        let radii = corner_radius.clamped((x1 - x0) as f64, (y1 - y0) as f64);
        // which corner a pixel belongs to — the box's own midpoint
        // splits it in four, so the halo bends by the SAME arc the
        // shape it hides behind was filled with
        let (mid_x, mid_y) = ((x0 + x1) as f64 / 2.0, (y0 + y1) as f64 / 2.0);
        let corner_of = |px: f64, py: f64| match (px < mid_x, py < mid_y) {
            (true, true) => radii.top_left,
            (false, true) => radii.top_right,
            (false, false) => radii.bottom_right,
            (true, false) => radii.bottom_left,
        };
        let corner_px = radii.max().ceil() as i64;
        let (cx0, cy0, cx1, cy1) = self.clip_box();
        let from_y = (y0 - reach_px).max(cy0);
        let to_y = (y1 + reach_px).min(cy1);
        for y in from_y..to_y {
            // rows across the straight middle skip the interior: only
            // the bands outside the rect can hold shadow there
            let straight_row = y >= y0 + corner_px && y < y1 - corner_px;
            let ranges: [(i64, i64); 2] = if straight_row {
                [
                    ((x0 - reach_px).max(cx0), x0.min(cx1)),
                    (x1.max(cx0), (x1 + reach_px).min(cx1)),
                ]
            } else {
                [((x0 - reach_px).max(cx0), (x1 + reach_px).min(cx1)), (0, 0)]
            };
            let py = y as f64 + 0.5;
            for (from, to) in ranges {
                for x in from..to {
                    let px = x as f64 + 0.5;
                    let corner = corner_of(px, py);
                    let dx = px - px.clamp(x0 as f64 + corner, x1 as f64 - corner);
                    let dy = py - py.clamp(y0 as f64 + corner, y1 as f64 - corner);
                    let distance = if dx == 0.0 || dy == 0.0 {
                        dx.abs() + dy.abs() - corner
                    } else {
                        dx.hypot(dy) - corner
                    };
                    if distance <= 0.0 || distance >= reach {
                        continue;
                    }
                    let strength = 1.0 - distance / reach;
                    self.set_covered(x, y, color, strength * strength);
                }
            }
        }
    }

    /// The liquid-glass pane: it READS the pixels already in this
    /// bitmap, blurs them through the pyramid, bends them at the rim
    /// and writes the result back over the same box.
    ///
    /// The only paint that samples its own target, which is why the
    /// pyramid is built from a copy of the neighbourhood: the write of
    /// one pixel must never move the blur of the next.
    /// A page's backdrop ([`DrawCommand::WebBackdrop`]): the web profile's
    /// steps over this bitmap's own pixels in its box, laid back through the
    /// clip as a premultiplied picture is laid.
    #[cfg(feature = "web-renderer")]
    fn web_backdrop(&mut self, backdrop: &crate::layout::WebBackdrop, scale: f64) {
        use crate::render::web::backdrop::{filtered, window};
        let Some((x0, y0, x1, y1)) = window(backdrop, scale, (self.width, self.height)) else {
            return;
        };
        let mut under = Vec::with_capacity(((x1 - x0) * (y1 - y0) * 4) as usize);
        for y in y0..y1 {
            let row = y as usize * self.width;
            for x in x0..x1 {
                under.extend_from_slice(&self.pixels[row + x as usize].to_be_bytes());
            }
        }
        let out = filtered(backdrop, scale, (x0, y0, x1, y1), &under);
        let mut words = out
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| u32::from_be_bytes(*p));
        for y in y0..y1 {
            for x in x0..x1 {
                if let Some(word) = words.next() {
                    self.set_premultiplied(x, y, word);
                }
            }
        }
    }

    /// Without the web profile a page's backdrop draws nothing.
    #[cfg(not(feature = "web-renderer"))]
    fn web_backdrop(&mut self, _: &crate::layout::WebBackdrop, _: f64) {}

    fn glass_pane(&mut self, rect: Rect, glass: GlassPaint, corner_radius: Corners) {
        let (x0, y0, x1, y1) = Self::snap(rect);
        if x1 <= x0 || y1 <= y0 || glass.opacity <= 0.0 {
            return;
        }
        let (cx0, cy0, cx1, cy1) = self.clip_box();
        if x0 >= cx1 || x1 <= cx0 || y0 >= cy1 || y1 <= cy0 {
            return;
        }
        let radii = corner_radius.clamped((x1 - x0) as f64, (y1 - y0) as f64);
        let lens = Lens {
            rect: (x0 as f64, y0 as f64, x1 as f64, y1 as f64),
            radii,
            glass,
            viewport: (self.width as f64, self.height as f64),
        };
        // The scene the pane bends: this bitmap, or what the host said is
        // under it. A pane over nothing shows nothing, and a panel that
        // carries only its own commands IS nothing. A pane that shares
        // bends the scene the pane around it bent: the pixels kept from
        // that moment (what a host said is under a panel never moved)
        let kept = if glass.shares {
            self.captured.as_ref()
        } else {
            None
        };
        let source = self.beneath.as_ref().or(kept).unwrap_or(&self.pixels);
        let (bx0, by0) = (x0.max(cx0), y0.max(cy0));
        let (bx1, by1) = (x1.min(cx1), y1.min(cy1));
        // What the composite answers depends on the LENS and on the scene
        // under it — never on what has been painted over that scene since. A
        // card that scrolls its own text is a pane whose backdrop has not
        // moved, so the answer is last frame's, and re-deriving it is the
        // difference between a surface that scrolls and one that does not.
        let shaded = Memo::answer(&lens, source, self.width, (bx0, by0, bx1, by1), || {
            let pyramid =
                Pyramid::build(source, self.width, self.height, lens.area(), lens.levels());
            let mut out = Vec::with_capacity(((bx1 - bx0) * (by1 - by0)).max(0) as usize);
            for y in by0..by1 {
                for x in bx0..bx1 {
                    out.push(
                        lens.shade(&pyramid, x, y)
                            .map_or((0u32, 0.0f32), |(color, cov)| {
                                #[expect(
                                    clippy::cast_possible_truncation,
                                    reason = "coverage is 0..=1"
                                )]
                                (pack(color), cov as f32)
                            }),
                    );
                }
            }
            out
        });
        // the answer lands at the pane's opacity, after the memo: a pane
        // fading in or out reuses the pixels it derived once
        let opacity = glass.opacity.min(1.0);
        let mut at = 0usize;
        for y in by0..by1 {
            for x in bx0..bx1 {
                let (color, coverage) = shaded[at];
                at += 1;
                if coverage > 0.0 {
                    let color = unpack(color);
                    if color.a == 255 {
                        self.set_covered(x, y, color, f64::from(coverage) * opacity);
                    } else {
                        // the scene it read was not solid there: the
                        // answer is a premultiplied pixel with an alpha of
                        // its own, and it takes the PLACE of what the pane
                        // covers. Laid over it, the sharp scene would show
                        // through the pane by what the alpha leaves
                        self.set_replaced(x, y, color, f64::from(coverage) * opacity);
                    }
                }
            }
        }
    }

    /// A two-stop ramp inside the shape [`Bitmap::fill_rect`] covers:
    /// the same coverage — straight spans full, corners on the circle
    /// ramp — with the color resolved per pixel. A ramp whose two
    /// colors are equal paints exactly what the flat fill paints.
    fn fill_gradient(&mut self, rect: Rect, paint: GradientPaint, corner_radius: Corners) {
        let (x0, y0, x1, y1) = Self::snap(rect);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let (cx0, cy0, cx1, cy1) = self.clip_box();
        if x0 >= cx1 || x1 <= cx0 || y0 >= cy1 || y1 <= cy0 {
            return;
        }
        // the ellipse ignores the box's corner — the GPU's wire traded
        // that slot for the aspect, and the two must drop it TOGETHER
        // (a rounded wash clips through `.clipped()`)
        let corner_radius = match paint {
            GradientPaint::Radial { aspect, .. } if aspect != 1.0 => Corners::ZERO,
            _ => corner_radius,
        };
        let radii = corner_radius.clamped((x1 - x0) as f64, (y1 - y0) as f64);
        for y in y0.max(cy0)..y1.min(cy1) {
            let py = y as f64 + 0.5;
            let left = corner_at(y, y0, y1, radii.top_left, radii.bottom_left);
            let right = corner_at(y, y0, y1, radii.top_right, radii.bottom_right);
            let (left_reach, right_reach) = (corner_reach(left), corner_reach(right));
            for x in x0.max(cx0)..x1.min(cx1) {
                let px = x as f64 + 0.5;
                let coverage = match (left, right) {
                    (Some((radius, center_y)), _) if x < x0 + left_reach => {
                        let distance = (px - (x0 as f64 + radius)).hypot(py - center_y);
                        (radius - distance + 0.5).clamp(0.0, 1.0)
                    }
                    (_, Some((radius, center_y))) if x >= x1 - right_reach => {
                        let distance = (px - (x1 as f64 - radius)).hypot(py - center_y);
                        (radius - distance + 0.5).clamp(0.0, 1.0)
                    }
                    _ => 1.0,
                };
                if coverage <= 0.0 {
                    continue;
                }
                self.set_covered(x, y, paint.at(Point { x: px, y: py }), coverage);
            }
        }
    }

    /// Edges rounded in device px — the single point of snapping.
    fn snap(rect: Rect) -> (i64, i64, i64, i64) {
        let x0 = rect.origin.x.round() as i64;
        let y0 = rect.origin.y.round() as i64;
        let x1 = (rect.origin.x + rect.size.width).round() as i64;
        let y1 = (rect.origin.y + rect.size.height).round() as i64;
        (x0, y0, x1, y1)
    }

    /// The clip top (or the surface box) — primitives CLAMP their loops
    /// to it before iterating: a big rect under a small clip must cost
    /// the clip, not the rect. Always intersected with the surface, so a
    /// span clamped to it can write the row slice directly.
    fn clip_box(&self) -> (i64, i64, i64, i64) {
        let surface = (0, 0, self.width as i64, self.height as i64);
        match self.clip.last().copied() {
            Some(entry) => {
                let (x0, y0, x1, y1) = entry.cut;
                (
                    x0.max(surface.0),
                    y0.max(surface.1),
                    x1.min(surface.2),
                    y1.min(surface.3),
                )
            }
            None => surface,
        }
    }

    /// Paints one horizontal span with the clip applied — opaque colors
    /// write the row slice in one go, translucent ones blend per pixel.
    fn span(&mut self, y: i64, from: i64, to: i64, color: Color, packed: u32) {
        let (cx0, cy0, cx1, cy1) = self.clip_box();
        if y < cy0 || y >= cy1 {
            return;
        }
        let from = from.max(cx0);
        let to = to.min(cx1);
        if from >= to {
            return;
        }
        if color.a == 255 {
            // a row crossing no corner keeps the one-shot fill; a row
            // that does keeps it for its MIDDLE and blends the two ends
            let (straight_from, straight_to) = match &self.top_round {
                Some(round) => round.straight(y),
                None => (i64::MIN, i64::MAX),
            };
            let middle_from = from.max(straight_from).min(to);
            let middle_to = to.min(straight_to).max(middle_from);
            for x in from..middle_from {
                self.set(x, y, packed);
            }
            let row = y as usize * self.width;
            self.pixels[row + middle_from as usize..row + middle_to as usize].fill(packed);
            for x in middle_to..to {
                self.set(x, y, packed);
            }
        } else {
            for x in from..to {
                self.set(x, y, packed);
            }
        }
    }

    /// One pixel of a pane over a ground that is not solid: `color` is a
    /// PREMULTIPLIED pixel, and the pixel under it gives way to it by
    /// `coverage`, colour and alpha alike. With an alpha of 255 this is
    /// what [`Bitmap::set_covered`] writes, which is why only a pane over
    /// a clear ground comes here.
    fn set_replaced(&mut self, x: i64, y: i64, color: Color, coverage: f64) {
        if x < 0 || y < 0 || (x as usize) >= self.width || (y as usize) >= self.height {
            return;
        }
        let (cx0, cy0, cx1, cy1) = self.top_cut;
        if x < cx0 || y < cy0 || x >= cx1 || y >= cy1 {
            return;
        }
        let mut strength = (255.0 * coverage).round() as u32;
        if let Some(round) = &self.top_round {
            let clip = round.coverage(x, y);
            if clip < 1.0 {
                strength = (strength as f64 * clip).round() as u32;
            }
        }
        let strength = strength.min(255);
        if strength == 0 {
            return;
        }
        let keep = 255 - strength;
        let index = y as usize * self.width + x as usize;
        let (under, over) = (self.pixels[index], pack(color));
        let channel = |shift: u32| {
            div255(((over >> shift) & 0xFF) * strength + ((under >> shift) & 0xFF) * keep)
        };
        self.pixels[index] =
            (channel(24) << 24) | (channel(16) << 16) | (channel(8) << 8) | channel(0);
    }

    /// One anti-aliased pixel: `coverage` scales the color's alpha.
    fn set_covered(&mut self, x: i64, y: i64, color: Color, coverage: f64) {
        let alpha = (color.a as f64 * coverage).round() as u32;
        if alpha == 0 {
            return;
        }
        let packed =
            ((color.r as u32) << 24) | ((color.g as u32) << 16) | ((color.b as u32) << 8) | alpha;
        self.set(x, y, packed);
    }

    /// Before the command at `index` paints: a pane that captures keeps
    /// the scene as it stands when the next pane shares its capture, and
    /// lets the kept one go when none does. A pane that shares leaves it
    /// for the next one. Every other command leaves it alone.
    fn keep_capture(&mut self, commands: &[DrawCommand], index: usize) {
        let DrawCommand::Backdrop { glass, .. } = &commands[index] else {
            return;
        };
        if glass.shares {
            return;
        }
        let shared_next = commands[index + 1..]
            .iter()
            .find_map(|command| match command {
                DrawCommand::Backdrop { glass, .. } => Some(glass.shares),
                _ => None,
            })
            .unwrap_or(false);
        // what a host said is under a panel is the capture already
        self.captured = (shared_next && self.beneath.is_none()).then(|| self.pixels.clone());
    }

    /// Returns the shape [`Bitmap::fill_rect`] covers to the ground of
    /// the surface, by `opacity` — [`DrawCommand::Knockout`].
    ///
    /// Over a solid canvas that is the canvas painted at that strength:
    /// the very fill a GPU tier lowers the command to, byte for byte.
    /// Over a clear ground it is the pixel scaled toward nothing, colour
    /// and alpha alike, which is what a premultiplied pixel fading to
    /// clear is.
    fn knockout(&mut self, rect: Rect, corner_radius: Corners, opacity: f64) {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to a byte"
        )]
        let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        if alpha == 0 {
            return;
        }
        match self.floor {
            Some(canvas) => self.fill_rect(rect, Color { a: alpha, ..canvas }, corner_radius),
            None => self.erase(rect, corner_radius, alpha),
        }
    }

    /// [`Bitmap::fill_rect`]'s shape, taken away instead of painted:
    /// the same rows, the same corner kernel, the same clip.
    fn erase(&mut self, rect: Rect, corner_radius: Corners, alpha: u8) {
        let (x0, y0, x1, y1) = Self::snap(rect);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let (cx0, cy0, cx1, cy1) = self.clip_box();
        if x0 >= cx1 || x1 <= cx0 || y0 >= cy1 || y1 <= cy0 {
            return;
        }
        let radii = corner_radius.clamped((x1 - x0) as f64, (y1 - y0) as f64);
        for y in y0.max(cy0)..y1.min(cy1) {
            let left = corner_at(y, y0, y1, radii.top_left, radii.bottom_left);
            let right = corner_at(y, y0, y1, radii.top_right, radii.bottom_right);
            let (left_reach, right_reach) = (corner_reach(left), corner_reach(right));
            for x in (x0 + left_reach).max(cx0)..(x1 - right_reach).min(cx1) {
                self.take(x, y, alpha as u32);
            }
            let py = y as f64 + 0.5;
            if let Some((radius, center_y)) = left {
                let center_x = x0 as f64 + radius;
                for x in x0.max(cx0)..(x0 + left_reach).min(cx1) {
                    let distance = (x as f64 + 0.5 - center_x).hypot(py - center_y);
                    let coverage = (radius - distance + 0.5).clamp(0.0, 1.0);
                    self.take(x, y, (alpha as f64 * coverage).round() as u32);
                }
            }
            if let Some((radius, center_y)) = right {
                let center_x = x1 as f64 - radius;
                for x in (x1 - right_reach).max(cx0)..x1.min(cx1) {
                    let distance = (x as f64 + 0.5 - center_x).hypot(py - center_y);
                    let coverage = (radius - distance + 0.5).clamp(0.0, 1.0);
                    self.take(x, y, (alpha as f64 * coverage).round() as u32);
                }
            }
        }
    }

    /// One pixel of a knockout over a clear ground: what is there keeps
    /// `255 - strength` of itself, colour and alpha alike. The clip's
    /// curve scales the strength the way [`Bitmap::set`] scales an
    /// alpha — the two roundings a fill takes, in the same order.
    fn take(&mut self, x: i64, y: i64, strength: u32) {
        if x < 0 || y < 0 || (x as usize) >= self.width || (y as usize) >= self.height {
            return;
        }
        let (cx0, cy0, cx1, cy1) = self.top_cut;
        if x < cx0 || y < cy0 || x >= cx1 || y >= cy1 {
            return;
        }
        let mut strength = strength;
        if let Some(round) = &self.top_round {
            let coverage = round.coverage(x, y);
            if coverage < 1.0 {
                strength = (strength as f64 * coverage).round() as u32;
            }
        }
        if strength == 0 {
            return;
        }
        let keep = 255 - strength.min(255);
        let index = y as usize * self.width + x as usize;
        let pixel = self.pixels[index];
        let channel = |shift: u32| div255(((pixel >> shift) & 0xFF) * keep);
        self.pixels[index] =
            (channel(24) << 24) | (channel(16) << 16) | (channel(8) << 8) | channel(0);
    }

    /// Fill with optional corners: straight rows paint as wide spans;
    /// corner pixels get circle-coverage anti-aliasing (one hypot per
    /// corner pixel — the corner square is tiny, the curve comes out
    /// smooth). `corner_radius: Corners::ZERO` reproduces the straight rectangle
    /// byte for byte.
    fn fill_rect(&mut self, rect: Rect, color: Color, corner_radius: Corners) {
        let (x0, y0, x1, y1) = Self::snap(rect);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let (cx0, cy0, cx1, cy1) = self.clip_box();
        if x0 >= cx1 || x1 <= cx0 || y0 >= cy1 || y1 <= cy0 {
            return;
        }
        let packed = pack(color);
        let radii = corner_radius.clamped((x1 - x0) as f64, (y1 - y0) as f64);
        if radii.is_zero() {
            for y in y0.max(cy0)..y1.min(cy1) {
                self.span(y, x0, x1, color, packed);
            }
            return;
        }
        for y in y0.max(cy0)..y1.min(cy1) {
            let left = corner_at(y, y0, y1, radii.top_left, radii.bottom_left);
            let right = corner_at(y, y0, y1, radii.top_right, radii.bottom_right);
            let (left_reach, right_reach) = (corner_reach(left), corner_reach(right));
            // the straight middle: the whole row when both corners of
            // this row are square, which is the plain rectangle again
            self.span(y, x0 + left_reach, x1 - right_reach, color, packed);
            let py = y as f64 + 0.5;
            if let Some((radius, center_y)) = left {
                let center_x = x0 as f64 + radius;
                for x in x0.max(cx0)..(x0 + left_reach).min(cx1) {
                    let distance = (x as f64 + 0.5 - center_x).hypot(py - center_y);
                    self.set_covered(x, y, color, (radius - distance + 0.5).clamp(0.0, 1.0));
                }
            }
            if let Some((radius, center_y)) = right {
                let center_x = x1 as f64 - radius;
                for x in (x1 - right_reach).max(cx0)..x1.min(cx1) {
                    let distance = (x as f64 + 0.5 - center_x).hypot(py - center_y);
                    self.set_covered(x, y, color, (radius - distance + 0.5).clamp(0.0, 1.0));
                }
            }
        }
    }

    /// A frame inward from the edge. With `corner_radius` the border
    /// FOLLOWS the curve — an anti-aliased ring between the outer circle
    /// and the inner one (outer minus `width`); a straight bar cutting
    /// across the arc is exactly the bug this kills. `0.0` keeps the
    /// four straight non-overlapping bars byte for byte (a translucent
    /// border cannot blend a corner twice).
    fn stroke_rect(&mut self, rect: Rect, color: Color, width: f64, corner_radius: Corners) {
        let (x0, y0, x1, y1) = Self::snap(rect);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let (cx0, cy0, cx1, cy1) = self.clip_box();
        if x0 >= cx1 || x1 <= cx0 || y0 >= cy1 || y1 <= cy0 {
            return;
        }
        let packed = pack(color);
        let thickness = width.max(1.0).round() as i64;
        let radii = corner_radius.clamped((x1 - x0) as f64, (y1 - y0) as f64);
        if radii.is_zero() {
            let top_end = (y0 + thickness).min(y1);
            let bottom_start = (y1 - thickness).max(top_end);
            let left_end = (x0 + thickness).min(x1);
            let right_start = (x1 - thickness).max(left_end);
            for y in y0.max(cy0)..top_end.min(cy1) {
                self.span(y, x0, x1, color, packed);
            }
            for y in bottom_start.max(cy0)..y1.min(cy1) {
                self.span(y, x0, x1, color, packed);
            }
            for y in top_end.max(cy0)..bottom_start.min(cy1) {
                self.span(y, x0, left_end, color, packed);
                self.span(y, right_start, x1, color, packed);
            }
            return;
        }
        for y in y0.max(cy0)..y1.min(cy1) {
            let left = corner_at(y, y0, y1, radii.top_left, radii.bottom_left);
            let right = corner_at(y, y0, y1, radii.top_right, radii.bottom_right);
            if left.is_none() && right.is_none() {
                // straight sides between the corners
                self.span(y, x0, x0 + thickness, color, packed);
                self.span(y, x1 - thickness, x1, color, packed);
                continue;
            }
            let (left_reach, right_reach) = (corner_reach(left), corner_reach(right));
            // the straight middle of the horizontal bars — a square
            // corner lets it run all the way to that edge
            let bar_row = y < y0 + thickness || y >= y1 - thickness;
            if bar_row {
                self.span(y, x0 + left_reach, x1 - right_reach, color, packed);
            }
            // a SQUARE corner beside a rounded one keeps its straight
            // bar for the rows the arc spends on the other side
            if !bar_row {
                if left.is_none() {
                    self.span(y, x0, x0 + thickness, color, packed);
                }
                if right.is_none() {
                    self.span(y, x1 - thickness, x1, color, packed);
                }
            }
            let py = y as f64 + 0.5;
            let ring = |radius: f64, distance: f64| {
                let inner = (radius - thickness as f64).max(0.0);
                ((radius - distance + 0.5).clamp(0.0, 1.0)
                    - (inner - distance + 0.5).clamp(0.0, 1.0))
                .clamp(0.0, 1.0)
            };
            if let Some((radius, center_y)) = left {
                let center_x = x0 as f64 + radius;
                for x in x0.max(cx0)..(x0 + left_reach).min(cx1) {
                    let distance = (x as f64 + 0.5 - center_x).hypot(py - center_y);
                    self.set_covered(x, y, color, ring(radius, distance));
                }
            }
            if let Some((radius, center_y)) = right {
                let center_x = x1 as f64 - radius;
                for x in (x1 - right_reach).max(cx0)..x1.min(cx1) {
                    let distance = (x as f64 + 0.5 - center_x).hypot(py - center_y);
                    self.set_covered(x, y, color, ring(radius, distance));
                }
            }
        }
    }

    /// Composites a line rasterized by the engine: across, by the logical
    /// origin snapped ONCE; down, by its baseline snapped once
    /// ([`baseline_row`]) — the raster already comes in physical pixels.
    fn composite_text(&mut self, origin_x: f64, origin_y: f64, scale: usize, raster: &TextRaster) {
        let base_x = (origin_x * scale as f64).round() as i64;
        let base_y = baseline_row(origin_y, raster.ascent, scale) - raster.baseline as i64;
        self.blit_rgba(base_x, base_y, raster.width, raster.height, &raster.rgba);
    }

    /// A turned line at its pivot — [`turn_raster`] then the same blit
    /// every raster takes, at [`turned_corner`].
    fn composite_turned(
        &mut self,
        pivot: crate::layout::Point,
        turn: QuarterTurn,
        scale: usize,
        raster: &TextRaster,
    ) {
        let turned = turn_raster(raster, turn);
        let (x, y) = turned_corner(
            pivot,
            (raster.width, raster.height, raster.baseline),
            turn,
            scale,
        );
        self.blit_rgba(x, y, turned.width, turned.height, &turned.rgba);
    }

    /// Source-over blit of ANY straight-alpha RGBA rectangle (images, and
    /// text through [`Self::composite_text`]) at the logical origin,
    /// snapped ONCE — the pixels already come in physical size.
    fn composite_rgba(
        &mut self,
        origin_x: f64,
        origin_y: f64,
        scale: usize,
        width: usize,
        height: usize,
        rgba: &[u8],
    ) {
        let base_x = (origin_x * scale as f64).round() as i64;
        let base_y = (origin_y * scale as f64).round() as i64;
        self.blit_rgba(base_x, base_y, width, height, rgba);
    }

    /// An image's raster, landed by its placement: snapped to the grid
    /// ([`Self::composite_rgba`]) or at its exact origin
    /// ([`Self::composite_subpixel`]).
    #[allow(
        clippy::too_many_arguments,
        reason = "the blit's own arguments plus the placement that picks it"
    )]
    fn composite_image(
        &mut self,
        origin: Point,
        scale: usize,
        placement: ImagePlacement,
        width: usize,
        height: usize,
        rgba: &[u8],
    ) {
        match placement {
            ImagePlacement::Pixel => {
                self.composite_rgba(origin.x, origin.y, scale, width, height, rgba)
            }
            ImagePlacement::Subpixel => self.composite_subpixel(origin, scale, width, height, rgba),
        }
    }

    /// A straight-alpha raster at a FRACTIONAL physical origin. The texels
    /// stand `fx`, `fy` of a pixel right of and below the whole pixel under
    /// the origin, so each device pixel holds a share of the four texels
    /// over it — `(1 − fx)` of the one it starts and `fx` of the one before,
    /// the same down the rows. For a translation, that is both the bilinear
    /// sample at the pixel's centre and the exact area each texel covers.
    ///
    /// The shares are summed PREMULTIPLIED: a transparent texel is no
    /// colour at all, whatever its RGB says (a decoder leaves black there),
    /// so a soft edge between pixels never darkens. The sum is turned back
    /// into straight colour for the house blend. The box grows by the pixel
    /// each fraction spills into, and a whole-pixel origin hands off to the
    /// one-for-one blit: those bytes are [`ImagePlacement::Pixel`]'s.
    ///
    /// The Metal sprite shader computes the same sum in float; the two
    /// agree within a step of rounding.
    fn composite_subpixel(
        &mut self,
        origin: Point,
        scale: usize,
        width: usize,
        height: usize,
        rgba: &[u8],
    ) {
        let (x, y) = (origin.x * scale as f64, origin.y * scale as f64);
        let (base_x, base_y) = (x.floor(), y.floor());
        let (fx, fy) = ((x - base_x) as f32, (y - base_y) as f32);
        let (base_x, base_y) = (base_x as i64, base_y as i64);
        if fx == 0.0 && fy == 0.0 {
            self.blit_rgba(base_x, base_y, width, height, rgba);
            return;
        }
        // the texel at (column, row), premultiplied, or nothing off the raster
        let texel = |column: i64, row: i64| -> [f32; 4] {
            if column < 0 || row < 0 || column as usize >= width || row as usize >= height {
                return [0.0; 4];
            }
            let index = (row as usize * width + column as usize) * 4;
            let alpha = f32::from(rgba[index + 3]);
            let premultiply = |channel: u8| f32::from(channel) * alpha / 255.0;
            [
                premultiply(rgba[index]),
                premultiply(rgba[index + 1]),
                premultiply(rgba[index + 2]),
                alpha,
            ]
        };
        let spill_x = usize::from(fx > 0.0);
        let spill_y = usize::from(fy > 0.0);
        let (cx0, cy0, cx1, cy1) = self.clip_box();
        let row_first = (cy0 - base_y).max(0);
        let row_last = (cy1 - base_y).max(0).min((height + spill_y) as i64);
        let col_first = (cx0 - base_x).max(0);
        let col_last = (cx1 - base_x).max(0).min((width + spill_x) as i64);
        let shares = [
            (-1, -1, fx * fy),
            (0, -1, (1.0 - fx) * fy),
            (-1, 0, fx * (1.0 - fy)),
            (0, 0, (1.0 - fx) * (1.0 - fy)),
        ];
        for row in row_first..row_last {
            for column in col_first..col_last {
                let mut sum = [0.0f32; 4];
                for (dx, dy, share) in shares {
                    if share == 0.0 {
                        continue;
                    }
                    let ink = texel(column + dx, row + dy);
                    for (total, part) in sum.iter_mut().zip(ink) {
                        *total += share * part;
                    }
                }
                let alpha = sum[3].round();
                if alpha <= 0.0 {
                    continue;
                }
                let straight =
                    |total: f32| (total * 255.0 / sum[3]).round().clamp(0.0, 255.0) as u32;
                let packed = (straight(sum[0]) << 24)
                    | (straight(sum[1]) << 16)
                    | (straight(sum[2]) << 8)
                    | alpha.min(255.0) as u32;
                self.set(base_x + column, base_y + row, packed);
            }
        }
    }

    /// A straight-alpha raster under `texels`, the map from its texel
    /// grid to device pixels ([`sprite_texels`]). Each device pixel takes
    /// the bilinear sample at its centre, the four texels summed
    /// PREMULTIPLIED and nothing read off the raster — so the picture's
    /// edge fades over one texel wherever the map turns it — and the sum,
    /// scaled by `opacity`, blends straight like every other paint. The
    /// GPU tiers' sprite shaders compute the same sum in float.
    fn composite_affine(
        &mut self,
        texels: &crate::layout::Affine,
        opacity: f64,
        width: usize,
        height: usize,
        rgba: &[u8],
    ) {
        let Some(back) = texels.inverse() else {
            return;
        };
        let area = texels.bounds(crate::layout::Rect {
            origin: Point::ZERO,
            size: crate::layout::Size {
                width: width as f64,
                height: height as f64,
            },
        });
        let (cx0, cy0, cx1, cy1) = self.clip_box();
        let x0 = ((area.origin.x - 1.0).floor() as i64).max(cx0).max(0);
        let y0 = ((area.origin.y - 1.0).floor() as i64).max(cy0).max(0);
        let x1 = ((area.origin.x + area.size.width + 1.0).ceil() as i64)
            .min(cx1)
            .min(self.width as i64);
        let y1 = ((area.origin.y + area.size.height + 1.0).ceil() as i64)
            .min(cy1)
            .min(self.height as i64);
        let opacity = opacity.clamp(0.0, 1.0) as f32;
        if opacity <= 0.0 {
            return;
        }
        for y in y0..y1 {
            for x in x0..x1 {
                let at = back.apply(Point {
                    x: x as f64 + 0.5,
                    y: y as f64 + 0.5,
                });
                let Some(sum) = bilinear_premultiplied(at, width, height, rgba) else {
                    continue;
                };
                let alpha = (sum[3] * opacity).round();
                if alpha <= 0.0 {
                    continue;
                }
                let straight =
                    |total: f32| (total * 255.0 / sum[3]).round().clamp(0.0, 255.0) as u32;
                let packed = (straight(sum[0]) << 24)
                    | (straight(sum[1]) << 16)
                    | (straight(sum[2]) << 8)
                    | alpha.min(255.0) as u32;
                self.set(x, y, packed);
            }
        }
    }

    /// A premultiplied raster ([`ImageSource::Premultiplied`]) laid texel
    /// for texel at the logical origin, snapped once as
    /// [`Self::composite_rgba`] snaps it, whatever the placement: the GPU
    /// tiers lay it on the grid too.
    fn composite_premultiplied(
        &mut self,
        origin: Point,
        scale: usize,
        width: usize,
        height: usize,
        rgba: &[u8],
    ) {
        let base_x = (origin.x * scale as f64).round() as i64;
        let base_y = (origin.y * scale as f64).round() as i64;
        let (cx0, cy0, cx1, cy1) = self.clip_box();
        let row_first = (cy0 - base_y).max(0) as usize;
        let row_last = ((cy1 - base_y).max(0) as usize).min(height);
        let col_first = (cx0 - base_x).max(0) as usize;
        let col_last = ((cx1 - base_x).max(0) as usize).min(width);
        for row in row_first..row_last {
            for col in col_first..col_last {
                let index = (row * width + col) * 4;
                let texel = [
                    rgba[index],
                    rgba[index + 1],
                    rgba[index + 2],
                    rgba[index + 3],
                ];
                let pixel = u32::from_be_bytes(texel);
                if pixel == 0 {
                    continue;
                }
                self.set_premultiplied(base_x + col as i64, base_y + row as i64, pixel);
            }
        }
    }

    /// An image of any source by its placement — a premultiplied picture
    /// by its own blend, every other by the house's straight one.
    fn composite_source(
        &mut self,
        origin: Point,
        scale: usize,
        placement: ImagePlacement,
        (width, height): (usize, usize),
        source: &crate::image_engine::ImageSource,
        images: &dyn ImageEngine,
    ) {
        if let Some(rgba) = crate::image_engine::premultiplied_pixels(source, width, height) {
            self.composite_premultiplied(origin, scale, width, height, &rgba);
        } else if let Some(raster) = raster_source(images, source, width, height) {
            let (width, height) = (raster.width, raster.height);
            self.composite_image(origin, scale, placement, width, height, &raster.rgba);
        }
    }

    /// The source-over blit itself, at a PHYSICAL top-left already snapped.
    fn blit_rgba(&mut self, base_x: i64, base_y: i64, width: usize, height: usize, rgba: &[u8]) {
        // clamp the loop to the clip: a long line under a small damage
        // rect must cost the visible slice, not the line
        let (cx0, cy0, cx1, cy1) = self.clip_box();
        let row_first = (cy0 - base_y).max(0) as usize;
        let row_last = ((cy1 - base_y).max(0) as usize).min(height);
        let col_first = (cx0 - base_x).max(0) as usize;
        let col_last = ((cx1 - base_x).max(0) as usize).min(width);
        for row in row_first..row_last {
            for col in col_first..col_last {
                let index = (row * width + col) * 4;
                let alpha = rgba[index + 3];
                if alpha == 0 {
                    continue;
                }
                let packed = ((rgba[index] as u32) << 24)
                    | ((rgba[index + 1] as u32) << 16)
                    | ((rgba[index + 2] as u32) << 8)
                    | alpha as u32;
                self.set(base_x + col as i64, base_y + row as i64, packed);
            }
        }
    }
}

/// The physical pixel count of one logical rect edge — the SAME
/// rounding on every pipeline (CPU compositor, GPU atlas, canvas), so
/// the engine rasters once and the bytes agree everywhere.
pub fn physical_extent(length: f64, scale: usize) -> usize {
    (length * scale as f64).round().max(0.0) as usize
}

/// Where a [`DrawCommand::Sprite`]'s texels land: the map from the texel
/// grid of its `width` x `height` raster to device pixels, `scale` of
/// them a point. Texel `(0, 0)`'s corner is the rect's origin, and the
/// raster spans the rect, wherever `transform` then lays it. The CPU
/// raster and every GPU tier place a sprite by this one map.
pub fn sprite_texels(
    rect: crate::layout::Rect,
    transform: &crate::layout::Affine,
    scale: usize,
    (width, height): (usize, usize),
) -> crate::layout::Affine {
    use crate::layout::Affine;
    let stretch = Affine {
        a: rect.size.width / width.max(1) as f64,
        d: rect.size.height / height.max(1) as f64,
        e: rect.origin.x,
        f: rect.origin.y,
        ..Affine::IDENTITY
    };
    Affine::scale(scale as f64).then(transform).then(&stretch)
}

/// The bilinear sample at `at` (texel units, texel centres at halves) of
/// a straight-alpha raster, summed PREMULTIPLIED, alpha in 0..=255: a
/// texel off the raster counts as clear. `None` when all four are clear.
fn bilinear_premultiplied(at: Point, width: usize, height: usize, rgba: &[u8]) -> Option<[f32; 4]> {
    let (sx, sy) = (at.x - 0.5, at.y - 0.5);
    let (low_x, low_y) = (sx.floor(), sy.floor());
    let (fx, fy) = ((sx - low_x) as f32, (sy - low_y) as f32);
    let (low_x, low_y) = (low_x as i64, low_y as i64);
    if low_x + 1 < 0 || low_y + 1 < 0 || low_x >= width as i64 || low_y >= height as i64 {
        return None;
    }
    let mut sum = [0.0f32; 4];
    for (dx, dy, share) in [
        (0, 0, (1.0 - fx) * (1.0 - fy)),
        (1, 0, fx * (1.0 - fy)),
        (0, 1, (1.0 - fx) * fy),
        (1, 1, fx * fy),
    ] {
        let (column, row) = (low_x + dx, low_y + dy);
        if share == 0.0
            || column < 0
            || row < 0
            || column as usize >= width
            || row as usize >= height
        {
            continue;
        }
        let index = (row as usize * width + column as usize) * 4;
        let alpha = f32::from(rgba[index + 3]);
        if alpha == 0.0 {
            continue;
        }
        let premultiply = |channel: u8| f32::from(channel) * alpha / 255.0;
        sum[0] += share * premultiply(rgba[index]);
        sum[1] += share * premultiply(rgba[index + 1]);
        sum[2] += share * premultiply(rgba[index + 2]);
        sum[3] += share * alpha;
    }
    (sum[3] > 0.0).then_some(sum)
}

/// The device box a sprite may touch, a pixel of fade around its mapped
/// raster included.
fn sprite_box(
    rect: crate::layout::Rect,
    transform: &crate::layout::Affine,
    factor: f64,
) -> DamageRect {
    let area = crate::layout::Affine::scale(factor)
        .then(transform)
        .bounds(rect);
    (
        (area.origin.x - 1.0).floor() as i64,
        (area.origin.y - 1.0).floor() as i64,
        (area.origin.x + area.size.width + 1.0).ceil() as i64,
        (area.origin.y + area.size.height + 1.0).ceil() as i64,
    )
}

/// The physical row a line of text stands on: the baseline the layout
/// meant — the line box's top plus the engine's unrounded ascent — rounded
/// ONCE, to the nearest row, the way a browser snaps a horizontal line's
/// baseline. The SAME rounding on every pipeline (CPU compositor, GPU atlas,
/// a patch rebased into its own coordinates), so a line lands on one row
/// whoever paints it; row [`TextRaster::baseline`] goes there.
pub fn baseline_row(origin_y: f64, ascent: f64, scale: usize) -> i64 {
    ((origin_y + ascent) * scale as f64).round() as i64
}

/// An upright line's raster, TURNED: each pixel moves to another pixel
/// and none is resampled, so the glyphs stay exactly as the engine drew
/// them. Every pipeline turns through this one function, which is what
/// keeps them byte for byte alike.
pub fn turn_raster(raster: &TextRaster, turn: QuarterTurn) -> crate::image_engine::ImageRaster {
    let (w, h) = (raster.width, raster.height);
    let (out_w, out_h) = if turn.swaps_axes() { (h, w) } else { (w, h) };
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let (tx, ty) = match turn {
                QuarterTurn::Clockwise => (h - 1 - y, x),
                QuarterTurn::Half => (w - 1 - x, h - 1 - y),
                QuarterTurn::Counterclockwise => (y, w - 1 - x),
            };
            let from = (y * w + x) * 4;
            let to = (ty * out_w + tx) * 4;
            rgba[to..to + 4].copy_from_slice(&raster.rgba[from..from + 4]);
        }
    }
    crate::image_engine::ImageRaster {
        width: out_w,
        height: out_h,
        rgba,
    }
}

/// Where a turned raster's top-left lands, in physical pixels: the
/// pivot — the start of the line on its baseline — snapped ONCE, and
/// the upright raster's baseline row standing on it, turned. The
/// upright twin is [`baseline_row`]; both round the same point.
pub fn turned_corner(
    pivot: crate::layout::Point,
    upright: (usize, usize, usize),
    turn: QuarterTurn,
    scale: usize,
) -> (i64, i64) {
    let (width, height, baseline) = (upright.0 as i64, upright.1 as i64, upright.2 as i64);
    let x = (pivot.x * scale as f64).round() as i64;
    let y = (pivot.y * scale as f64).round() as i64;
    match turn {
        QuarterTurn::Clockwise => (x - (height - baseline), y),
        QuarterTurn::Half => (x - width, y - (height - baseline)),
        QuarterTurn::Counterclockwise => (x - baseline, y - width),
    }
}

fn scale_rect(rect: Rect, scale: f64) -> Rect {
    Rect {
        origin: crate::layout::Point {
            x: rect.origin.x * scale,
            y: rect.origin.y * scale,
        },
        size: crate::layout::Size {
            width: rect.size.width * scale,
            height: rect.size.height * scale,
        },
    }
}

/// Paints the list in order — whoever comes later paints on top. Text
/// comes from the house pixel font (the default engine).
pub fn rasterize(display: &DisplayList, width: usize, height: usize, background: Color) -> Bitmap {
    rasterize_scaled(display, width, height, 1, background)
}

/// Like [`rasterize`], but with `width`/`height` in PHYSICAL pixels and
/// the display list's logical coordinates multiplied by `scale` — the
/// retina path (the backend asks the window for its scale factor).
pub fn rasterize_scaled(
    display: &DisplayList,
    width: usize,
    height: usize,
    scale: usize,
    background: Color,
) -> Bitmap {
    rasterize_with(
        display,
        width,
        height,
        scale,
        background,
        &PixelFont,
        &RawImages::default(),
    )
}

/// The full path: paints the list with the frame's [`TextEngine`] and
/// [`ImageEngine`] — it is what the `Runtime` calls (the house engines
/// in headless, the platform's on a shell).
pub fn rasterize_with(
    display: &DisplayList,
    width: usize,
    height: usize,
    scale: usize,
    background: Color,
    text: &dyn TextEngine,
    images: &dyn ImageEngine,
) -> Bitmap {
    rasterize_over(
        display, width, height, scale, background, text, images, None,
    )
}

/// A single opaque square fill needs no transparent canvas around its ink.
/// Use the rasterizer's own scaling and snapping so clipping and negative
/// half-pixel origins stay byte-for-byte equivalent to the whole raster.
/// Other paint keeps the general path, including translucent/rounded edges.
pub(crate) fn compact_live_fill(
    display: &DisplayList,
    physical: (usize, usize),
    scale: usize,
) -> Option<(Point, Bitmap)> {
    let [
        DrawCommand::FillRect {
            rect,
            color,
            corner_radius,
        },
    ] = display.as_slice()
    else {
        return None;
    };
    if scale == 0 || color.a != 255 || !corner_radius.is_zero() {
        return None;
    }
    let scaled = scale_rect(*rect, scale as f64);
    if ![
        scaled.origin.x,
        scaled.origin.y,
        scaled.size.width,
        scaled.size.height,
    ]
    .iter()
    .all(|value| value.is_finite())
    {
        return None;
    }
    let (x0, y0, x1, y1) = Bitmap::snap(scaled);
    let x0 = x0.max(0);
    let y0 = y0.max(0);
    let x1 = x1.min(i64::try_from(physical.0).ok()?);
    let y1 = y1.min(i64::try_from(physical.1).ok()?);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some((
        Point {
            x: x0 as f64 / scale as f64,
            y: y0 as f64 / scale as f64,
        },
        Bitmap::new((x1 - x0) as usize, (y1 - y0) as usize, *color),
    ))
}

/// The superset box of everything a list paints, in LOGICAL points —
/// how a presenter that gives a slice its own surface sizes that
/// surface by the CONTENT instead of the window (a toast's segment
/// rasterizes a toast, never a screen). Clips are ignored on purpose:
/// a superset stays safe. `None` = the list paints nothing at all.
pub fn list_bounds(display: &DisplayList, text: &dyn TextEngine) -> Option<crate::layout::Rect> {
    let cache = crate::text_engine::MeasureCache::default();
    let mut bounds: Option<(f64, f64, f64, f64)> = None;
    let mut fold = |x0: f64, y0: f64, x1: f64, y1: f64| {
        bounds = Some(match bounds {
            Some((bx0, by0, bx1, by1)) => (bx0.min(x0), by0.min(y0), bx1.max(x1), by1.max(y1)),
            None => (x0, y0, x1, y1),
        });
    };
    for command in display.iter() {
        match command {
            DrawCommand::FillRect { rect, .. }
            | DrawCommand::Knockout { rect, .. }
            | DrawCommand::Gradient { rect, .. }
            | DrawCommand::Backdrop { rect, .. }
            | DrawCommand::Image { rect, .. } => fold(
                rect.origin.x,
                rect.origin.y,
                rect.origin.x + rect.size.width,
                rect.origin.y + rect.size.height,
            ),
            DrawCommand::WebBackdrop(web) => fold(
                web.rect.origin.x,
                web.rect.origin.y,
                web.rect.origin.x + web.rect.size.width,
                web.rect.origin.y + web.rect.size.height,
            ),
            DrawCommand::Sprite {
                rect, transform, ..
            } => {
                let area = transform.bounds(*rect);
                fold(
                    area.origin.x - 1.0,
                    area.origin.y - 1.0,
                    area.origin.x + area.size.width + 1.0,
                    area.origin.y + area.size.height + 1.0,
                );
            }
            // a stroke straddles its edge — one point of slack covers it
            DrawCommand::StrokeRect { rect, width, .. } => {
                let reach = (width / 2.0).max(1.0);
                fold(
                    rect.origin.x - reach,
                    rect.origin.y - reach,
                    rect.origin.x + rect.size.width + reach,
                    rect.origin.y + rect.size.height + reach,
                );
            }
            DrawCommand::Shadow { rect, radius, .. } => {
                let reach = radius.max(1.0);
                fold(
                    rect.origin.x - reach,
                    rect.origin.y - reach,
                    rect.origin.x + rect.size.width + reach,
                    rect.origin.y + rect.size.height + reach,
                );
            }
            DrawCommand::TextLine {
                origin,
                content,
                range,
                font,
                ..
            } => {
                let metrics = cache.get_or_measure(&content[range.0..range.1], font, text);
                // a point of slack per edge: measure vs raster
                // rounding never crosses it, and a superset is safe
                fold(
                    origin.x - 1.0,
                    origin.y - 1.0,
                    origin.x + metrics.width + 1.0,
                    origin.y + metrics.height() + 1.0,
                );
            }
            DrawCommand::TurnedText {
                pivot,
                content,
                range,
                font,
                turn,
                ..
            } => {
                let metrics = cache.get_or_measure(&content[range.0..range.1], font, text);
                let Rect { origin, size } = turn.line_box(*pivot, &metrics);
                fold(
                    origin.x - 1.0,
                    origin.y - 1.0,
                    origin.x + size.width + 1.0,
                    origin.y + size.height + 1.0,
                );
            }
            DrawCommand::PushClip { .. } | DrawCommand::PopClip => {}
        }
    }
    bounds.map(|(x0, y0, x1, y1)| crate::layout::Rect {
        origin: Point { x: x0, y: y0 },
        size: crate::layout::Size {
            width: x1 - x0,
            height: y1 - y0,
        },
    })
}

/// Does anything `display[range]` paints land inside `rect`? The
/// sandwich's overlap question: a tail that never touches its island
/// has no business on a layer, and a dock painted after a centred
/// pane must not tremble on one.
///
/// The answer is a SUPERSET on purpose, and free of the text engine:
/// a text line's box extends to infinity on the right (measuring
/// every line every frame is a cost the steady state must not pay).
/// A false yes carves what would have carved anyway; a no is always
/// honest. Clips are ignored for the same reason.
pub fn range_covers(
    display: &DisplayList,
    range: (usize, usize),
    rect: crate::layout::Rect,
) -> bool {
    let (x0, y0) = (rect.origin.x, rect.origin.y);
    let (x1, y1) = (x0 + rect.size.width, y0 + rect.size.height);
    let hits =
        |bx0: f64, by0: f64, bx1: f64, by1: f64| bx0 < x1 && bx1 > x0 && by0 < y1 && by1 > y0;
    display
        .iter()
        .skip(range.0)
        .take(range.1.saturating_sub(range.0))
        .any(|command| match command {
            DrawCommand::FillRect { rect, .. }
            | DrawCommand::Knockout { rect, .. }
            | DrawCommand::Gradient { rect, .. }
            | DrawCommand::Backdrop { rect, .. }
            | DrawCommand::Image { rect, .. } => hits(
                rect.origin.x,
                rect.origin.y,
                rect.origin.x + rect.size.width,
                rect.origin.y + rect.size.height,
            ),
            DrawCommand::WebBackdrop(web) => hits(
                web.rect.origin.x,
                web.rect.origin.y,
                web.rect.origin.x + web.rect.size.width,
                web.rect.origin.y + web.rect.size.height,
            ),
            DrawCommand::StrokeRect { rect, width, .. } => {
                let reach = (width / 2.0).max(1.0);
                hits(
                    rect.origin.x - reach,
                    rect.origin.y - reach,
                    rect.origin.x + rect.size.width + reach,
                    rect.origin.y + rect.size.height + reach,
                )
            }
            DrawCommand::Shadow { rect, radius, .. } => {
                let reach = radius.max(1.0);
                hits(
                    rect.origin.x - reach,
                    rect.origin.y - reach,
                    rect.origin.x + rect.size.width + reach,
                    rect.origin.y + rect.size.height + reach,
                )
            }
            DrawCommand::TextLine { origin, font, .. } => hits(
                origin.x - 1.0,
                origin.y - 1.0,
                f64::INFINITY,
                origin.y + font.size * 3.0,
            ),
            // the command's own superset reach, which needs no engine
            turned @ (DrawCommand::TurnedText { .. } | DrawCommand::Sprite { .. }) => {
                turned.may_reach(rect)
            }
            DrawCommand::PushClip { .. } | DrawCommand::PopClip => false,
        })
}

/// Splits `display[range]` at `rect`: the exact commands that land on
/// the island leave for a surface of their own, and everything else
/// STAYS in the scene. The whole-tail carve was pain enough to name —
/// one focus ring hugging a pane's edge lifted the ring, the stripe
/// and the entire status bar onto a layer that re-rasterized through
/// every resize step.
///
/// Returns the carve ranges (what the presenter cuts from the window's
/// list — one per lifted command, clips left behind as harmless empty
/// pairs) and the lifted list itself, each command re-wrapped in the
/// clip stack that governed it where it stood. `None` = nothing in the
/// range lands on the island. The overlap test is [`range_covers`]'s:
/// a superset, free of the text engine.
pub fn carve_covering(
    display: &DisplayList,
    range: (usize, usize),
    rect: crate::layout::Rect,
) -> Option<(Vec<(usize, usize)>, DisplayList)> {
    let (x0, y0) = (rect.origin.x, rect.origin.y);
    let (x1, y1) = (x0 + rect.size.width, y0 + rect.size.height);
    let hits =
        |bx0: f64, by0: f64, bx1: f64, by1: f64| bx0 < x1 && bx1 > x0 && by0 < y1 && by1 > y0;
    let covers = |command: &DrawCommand| match command {
        DrawCommand::FillRect { rect, .. }
        | DrawCommand::Knockout { rect, .. }
        | DrawCommand::Gradient { rect, .. }
        | DrawCommand::Backdrop { rect, .. }
        | DrawCommand::Image { rect, .. } => hits(
            rect.origin.x,
            rect.origin.y,
            rect.origin.x + rect.size.width,
            rect.origin.y + rect.size.height,
        ),
        DrawCommand::WebBackdrop(web) => hits(
            web.rect.origin.x,
            web.rect.origin.y,
            web.rect.origin.x + web.rect.size.width,
            web.rect.origin.y + web.rect.size.height,
        ),
        DrawCommand::StrokeRect { rect, width, .. } => {
            let reach = (width / 2.0).max(1.0);
            hits(
                rect.origin.x - reach,
                rect.origin.y - reach,
                rect.origin.x + rect.size.width + reach,
                rect.origin.y + rect.size.height + reach,
            )
        }
        DrawCommand::Shadow { rect, radius, .. } => {
            let reach = radius.max(1.0);
            hits(
                rect.origin.x - reach,
                rect.origin.y - reach,
                rect.origin.x + rect.size.width + reach,
                rect.origin.y + rect.size.height + reach,
            )
        }
        DrawCommand::TextLine { origin, font, .. } => hits(
            origin.x - 1.0,
            origin.y - 1.0,
            f64::INFINITY,
            origin.y + font.size * 3.0,
        ),
        turned @ (DrawCommand::TurnedText { .. } | DrawCommand::Sprite { .. }) => {
            turned.may_reach(rect)
        }
        DrawCommand::PushClip { .. } | DrawCommand::PopClip => false,
    };
    let mut carves: Vec<(usize, usize)> = Vec::new();
    let mut lifted = DisplayList::default();
    // the clip stack that governs each command travels with it: a
    // lifted command repaints under the clips it stood under, and the
    // stack is emitted fresh per run of lifted neighbours
    let mut clips: Vec<DrawCommand> = Vec::new();
    let mut open = 0usize;
    for (offset, command) in display
        .iter()
        .skip(range.0)
        .take(range.1.saturating_sub(range.0))
        .enumerate()
    {
        let index = range.0 + offset;
        match command {
            DrawCommand::PushClip { .. } => clips.push(command.clone()),
            DrawCommand::PopClip => {
                clips.pop();
            }
            _ if covers(command) => {
                // extend the previous run when nothing (and no clip
                // change) sits between — one wrap serves the pair
                match carves.last_mut() {
                    Some((_, end)) if *end == index && open == clips.len() => {
                        *end = index + 1;
                        lifted.push(command.clone());
                    }
                    _ => {
                        for _ in 0..open {
                            lifted.push(DrawCommand::PopClip);
                        }
                        for clip in &clips {
                            lifted.push(clip.clone());
                        }
                        open = clips.len();
                        lifted.push(command.clone());
                        carves.push((index, index + 1));
                    }
                }
            }
            _ => {}
        }
    }
    for _ in 0..open {
        lifted.push(DrawCommand::PopClip);
    }
    if carves.is_empty() {
        None
    } else {
        Some((carves, lifted))
    }
}

/// [`rasterize_with`], with a scene a material may SAMPLE but that is never
/// painted.
///
/// The one caller is a host presenting a popover on its own panel: the panel
/// carries only the popover's commands, so a `Backdrop` inside it has nothing
/// behind it to blur or bend and the material reads as absent. `beneath` is
/// the window under the panel, in the panel's own pixels — sampling-only,
/// because the panel has to stay transparent everywhere the popover does not
/// paint.
///
/// Its dimensions must match `width` × `height`; a mismatch is ignored rather
/// than stretched.
#[expect(
    clippy::too_many_arguments,
    reason = "a rasterizer takes what it takes"
)]
pub fn rasterize_over(
    display: &DisplayList,
    width: usize,
    height: usize,
    scale: usize,
    background: Color,
    text: &dyn TextEngine,
    images: &dyn ImageEngine,
    beneath: Option<&Bitmap>,
) -> Bitmap {
    let mut bitmap = Bitmap::new(width, height, background);
    bitmap.beneath = beneath
        .filter(|under| under.width == width && under.height == height)
        .map(|under| under.pixels.clone());
    paint(&mut bitmap, display, scale, text, images);
    bitmap
}

/// [`rasterize_with`] for a window the system composites by its own
/// alpha: the canvas is the ground at its own strength, and the bitmap
/// that comes back holds premultiplied pixels.
///
/// The ground is the one difference. An opaque window clears to the
/// canvas and its alpha never leaves the process; here the alpha the
/// scene leaves IS the picture — what is behind the window shows
/// through exactly where the scene left it room.
pub fn rasterize_translucent(
    display: &DisplayList,
    width: usize,
    height: usize,
    scale: usize,
    canvas: Color,
    text: &dyn TextEngine,
    images: &dyn ImageEngine,
) -> Bitmap {
    let mut bitmap = Bitmap::translucent(width, height, canvas);
    paint(&mut bitmap, display, scale, text, images);
    bitmap
}

/// Paints the list onto a bitmap that already holds its ground.
fn paint(
    bitmap: &mut Bitmap,
    display: &DisplayList,
    scale: usize,
    text: &dyn TextEngine,
    images: &dyn ImageEngine,
) {
    let factor = scale as f64;
    let commands = display.as_slice();
    for (index, command) in commands.iter().enumerate() {
        bitmap.keep_capture(commands, index);
        match command {
            DrawCommand::FillRect {
                rect,
                color,
                corner_radius,
            } => bitmap.fill_rect(scale_rect(*rect, factor), *color, corner_radius * factor),
            DrawCommand::Knockout {
                rect,
                corner_radius,
                opacity,
            } => bitmap.knockout(scale_rect(*rect, factor), corner_radius * factor, *opacity),
            DrawCommand::Gradient {
                rect,
                paint,
                corner_radius,
            } => bitmap.fill_gradient(
                scale_rect(*rect, factor),
                paint.scaled(factor),
                corner_radius * factor,
            ),
            DrawCommand::Backdrop {
                rect,
                glass,
                corner_radius,
            } => bitmap.glass_pane(
                scale_rect(*rect, factor),
                glass.scaled(factor),
                corner_radius * factor,
            ),
            DrawCommand::WebBackdrop(web) => bitmap.web_backdrop(web, factor),
            DrawCommand::StrokeRect {
                rect,
                color,
                width,
                corner_radius,
            } => bitmap.stroke_rect(
                scale_rect(*rect, factor),
                *color,
                width * factor,
                corner_radius * factor,
            ),
            DrawCommand::Shadow {
                rect,
                radius,
                color,
                corner_radius,
            } => bitmap.shadow_rect(
                scale_rect(*rect, factor),
                *color,
                radius * factor,
                corner_radius * factor,
            ),
            DrawCommand::TextLine {
                origin,
                content,
                range,
                color,
                font,
            } => {
                let slice = &content[range.0..range.1];
                if let Some(raster) = text.raster_line(slice, font, *color, scale) {
                    bitmap.composite_text(origin.x, origin.y, scale, &raster);
                }
            }
            DrawCommand::TurnedText {
                pivot,
                content,
                range,
                color,
                font,
                turn,
            } => {
                let slice = &content[range.0..range.1];
                if let Some(raster) = text.raster_line(slice, font, *color, scale) {
                    bitmap.composite_turned(*pivot, *turn, scale, &raster);
                }
            }
            DrawCommand::Image {
                rect,
                source,
                placement,
            } => {
                let width = physical_extent(rect.size.width, scale);
                let height = physical_extent(rect.size.height, scale);
                // A traced path allocates its BOUNDING BOX, whatever it
                // covers of it: contours near in depth and far apart on
                // screen (a mesh batched by shading band, a face pulled
                // into a shard) ask for tens of millions of pixels for a
                // few thousand of ink, and nothing fails loudly — the
                // frame just takes a second. An image may legitimately
                // outgrow the surface (cover-and-clip is exactly that),
                // so only a path is asked, and only when the box is
                // ABSURD beside the surface rather than merely larger.
                debug_assert!(
                    !matches!(source, crate::image_engine::ImageSource::Path { .. })
                        || width * height <= 4 * bitmap.width() * bitmap.height(),
                    "a traced path asks for a {width}x{height} tile on a {}x{} surface — \
                     batch by contour, or cap the box before you trace it",
                    bitmap.width(),
                    bitmap.height(),
                );
                let size = (width, height);
                bitmap.composite_source(rect.origin, scale, *placement, size, source, images);
            }
            DrawCommand::Sprite {
                rect,
                source,
                transform,
                opacity,
            } => {
                let width = physical_extent(rect.size.width, scale);
                let height = physical_extent(rect.size.height, scale);
                if let Some(raster) = raster_source(images, source, width, height) {
                    let texels =
                        sprite_texels(*rect, transform, scale, (raster.width, raster.height));
                    bitmap.composite_affine(
                        &texels,
                        *opacity,
                        raster.width,
                        raster.height,
                        &raster.rgba,
                    );
                }
            }
            DrawCommand::PushClip {
                rect,
                corner_radius,
            } => bitmap.push_clip(scale_rect(*rect, factor), corner_radius * factor),
            DrawCommand::PopClip => bitmap.pop_clip(),
        }
    }
}

// MARK: - Surface (incremental repaint by damage regions)

/// A physical damage rect: `[x0, y0, x1, y1)` in device pixels, already
/// clamped to the surface.
pub type DamageRect = (i64, i64, i64, i64);

/// The one rect that covers every damaged rect — `None` for no damage.
pub fn damage_union(damage: &[DamageRect]) -> Option<DamageRect> {
    let mut rects = damage.iter();
    let first = *rects.next()?;
    Some(rects.fold(first, |(x0, y0, x1, y1), &(a0, b0, a1, b1)| {
        (x0.min(a0), y0.min(b0), x1.max(a1), y1.max(b1))
    }))
}

fn intersect(a: DamageRect, b: DamageRect) -> Option<DamageRect> {
    let rect = (a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3));
    (rect.0 < rect.2 && rect.1 < rect.3).then_some(rect)
}

fn union(a: DamageRect, b: DamageRect) -> DamageRect {
    (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
}

fn touches(a: DamageRect, b: DamageRect) -> bool {
    a.0 <= b.2 && b.0 <= a.2 && a.1 <= b.3 && b.1 <= a.3
}

/// The superset bounds of one command under `clip` (physical, `factor`
/// pixels a point), or `None` when it paints nothing or lands outside
/// the clip and the surface (`whole`).
fn command_box(
    command: &DrawCommand,
    clip: Option<DamageRect>,
    factor: f64,
    whole: DamageRect,
    cache: &crate::text_engine::MeasureCache,
    text: &dyn TextEngine,
) -> Option<DamageRect> {
    let raw = match command {
        DrawCommand::FillRect { rect, .. }
        | DrawCommand::Knockout { rect, .. }
        | DrawCommand::StrokeRect { rect, .. }
        | DrawCommand::Backdrop { rect, .. }
        | DrawCommand::Gradient { rect, .. } => Bitmap::snap(scale_rect(*rect, factor)),
        // every whole pixel it reads and lays back
        DrawCommand::WebBackdrop(web) => {
            let rect = scale_rect(web.rect, factor);
            (
                (rect.origin.x).floor() as i64,
                (rect.origin.y).floor() as i64,
                (rect.origin.x + rect.size.width).ceil() as i64,
                (rect.origin.y + rect.size.height).ceil() as i64,
            )
        }
        DrawCommand::Shadow { rect, radius, .. } => {
            let (x0, y0, x1, y1) = Bitmap::snap(scale_rect(*rect, factor));
            let reach = (radius * factor).max(1.0).round() as i64;
            (x0 - reach, y0 - reach, x1 + reach, y1 + reach)
        }
        DrawCommand::TextLine {
            origin,
            content,
            range,
            font,
            ..
        } => {
            let metrics = cache.get_or_measure(&content[range.0..range.1], font, text);
            let x = (origin.x * factor).round() as i64;
            let y = (origin.y * factor).round() as i64;
            // +2px of slack per edge: measure vs raster rounding
            // never crosses it, and a superset is always safe
            (
                x - 2,
                y - 2,
                x + (metrics.width * factor).ceil() as i64 + 2,
                y + (metrics.height() * factor).ceil() as i64 + 2,
            )
        }
        DrawCommand::TurnedText {
            pivot,
            content,
            range,
            font,
            turn,
            ..
        } => {
            let metrics = cache.get_or_measure(&content[range.0..range.1], font, text);
            let (x0, y0, x1, y1) =
                Bitmap::snap(scale_rect(turn.line_box(*pivot, &metrics), factor));
            // the same slack, on every side the snap could move
            (x0 - 2, y0 - 2, x1 + 2, y1 + 2)
        }
        // the destination rect is the whole truth — no slack needed
        DrawCommand::Image {
            rect,
            placement: ImagePlacement::Pixel,
            ..
        } => Bitmap::snap(scale_rect(*rect, factor)),
        // between pixels the picture shares the ones its edges cross:
        // the box runs from the pixels under its origin to the ones its
        // far edges spill into
        DrawCommand::Image {
            rect,
            placement: ImagePlacement::Subpixel,
            ..
        } => {
            let scaled = scale_rect(*rect, factor);
            (
                scaled.origin.x.floor() as i64,
                scaled.origin.y.floor() as i64,
                (scaled.origin.x + scaled.size.width).ceil() as i64 + 1,
                (scaled.origin.y + scaled.size.height).ceil() as i64 + 1,
            )
        }
        // a clip that CHANGES must damage everything it governs —
        // its own box is the safe superset (the curve and the
        // nested cuts only ever REMOVE coverage). Identical clips
        // in the prefix and suffix contribute nothing, as ever.
        DrawCommand::PushClip { rect, .. } => Bitmap::snap(scale_rect(*rect, factor)),
        DrawCommand::Sprite {
            rect, transform, ..
        } => sprite_box(*rect, transform, factor),
        DrawCommand::PopClip => return None,
    };
    let clipped = match clip {
        Some(clip) => intersect(raw, clip)?,
        None => raw,
    };
    intersect(clipped, whole)
}

/// Walks `commands[..upto]` keeping the physical clip stack; calls
/// `visit(index, clip_at_index)` for every command it passes.
fn walk_clips(
    commands: &[DrawCommand],
    upto: usize,
    factor: f64,
    mut visit: impl FnMut(usize, Option<DamageRect>),
) {
    let mut stack: Vec<DamageRect> = Vec::new();
    for (index, command) in commands[..upto].iter().enumerate() {
        visit(index, stack.last().copied());
        match command {
            DrawCommand::PushClip { rect, .. } => {
                let snapped = Bitmap::snap(scale_rect(*rect, factor));
                let top = match stack.last().copied() {
                    Some(top) => intersect(snapped, top)
                        .unwrap_or((snapped.0, snapped.1, snapped.0, snapped.1)),
                    None => snapped,
                };
                stack.push(top);
            }
            DrawCommand::PopClip => {
                stack.pop();
            }
            _ => {}
        }
    }
}

/// What a list paints differently from the one already on screen — the
/// question a backend that keeps its last frame asks before it paints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListDamage {
    /// The two lists paint alike: nothing to do.
    Same,
    /// The one box (physical, clamped to the surface) that covers every
    /// pixel the new list paints differently — a superset, as the
    /// surface's own boxes are.
    Rect(DamageRect),
    /// More than the limit changed, or the new list carries glass (a
    /// pane reads what lies under it, near or far): paint the whole.
    Whole,
}

/// The change from `old` to `new` on a surface of `size` physical pixels
/// at `scale`. The common prefix and suffix paint the same pixels; the
/// middles of both lists, boxed under their own clips, are the change —
/// [`Surface::frame`]'s diff, without a retained bitmap. `limit` caps
/// the middle commands worth boxing: a scroll moves them all and is
/// answered `Whole` before one box is measured. Changes that land
/// outside every clip (a row appended below the fold) box to nothing,
/// and the answer is `Same`.
pub fn list_damage(
    old: &[DrawCommand],
    new: &[DrawCommand],
    scale: usize,
    size: (usize, usize),
    limit: usize,
    cache: &crate::text_engine::MeasureCache,
    text: &dyn TextEngine,
) -> ListDamage {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    if prefix == old.len() && prefix == new.len() {
        return ListDamage::Same;
    }
    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    if (old.len() - prefix - suffix) + (new.len() - prefix - suffix) > limit {
        return ListDamage::Whole;
    }
    if new.iter().any(|command| {
        matches!(
            command,
            DrawCommand::Backdrop { .. } | DrawCommand::WebBackdrop(_)
        )
    }) {
        return ListDamage::Whole;
    }
    let factor = scale as f64;
    let whole = (0, 0, size.0 as i64, size.1 as i64);
    let mut damage: Option<DamageRect> = None;
    for (list, end) in [(old, old.len() - suffix), (new, new.len() - suffix)] {
        walk_clips(list, end, factor, |index, clip| {
            if index < prefix {
                return;
            }
            if let Some(found) = command_box(&list[index], clip, factor, whole, cache, text) {
                damage = Some(damage.map_or(found, |seen| union(seen, found)));
            }
        });
    }
    match damage {
        Some(rect) => ListDamage::Rect(rect),
        None => ListDamage::Same,
    }
}

/// A retained paint target: the previous frame's bitmap, its display
/// list, and the physical bounds of every command. A new frame DIFFS
/// against the retained list (common prefix + common suffix — a hover
/// changes one or two commands in the middle), clears only the damaged
/// rects and replays the commands that intersect them, clipped. Pixels
/// come out byte-identical to a full repaint; the cost follows the
/// CHANGE, not the window.
pub struct Surface {
    bitmap: Bitmap,
    scale: usize,
    /// The word a damaged rect is cleared to before its replay: the
    /// background as given, or the canvas premultiplied on a
    /// translucent surface.
    ground: u32,
    /// The list painted on the bitmap (the previous frame). Empty at
    /// birth — the first frame damages the whole surface.
    display: DisplayList,
    /// Physical bounds per command, aligned with `display`. `None` for
    /// clip commands (they paint nothing). Text keeps a SUPERSET box
    /// (measure + slack) — a superset is always safe: clear covers it
    /// and replay repaints it.
    bounds: Vec<Option<DamageRect>>,
    /// A virgin surface damages EVERYTHING on its first frame — the
    /// window has no pixels yet, background included.
    primed: bool,
    /// The surface's own measure cache: text bounds in the diff hit warm
    /// entries instead of re-shaping (typing alternates content — the
    /// same aging rule as the layout cache).
    cache: crate::text_engine::MeasureCache,
    /// The PERSISTENT RGBA mirror of the bitmap — the bytes the backend
    /// blits (`R,G,B,A` per pixel). Synced lazily, damage-only: a hover
    /// converts one row, never the window.
    rgba: Vec<u8>,
    /// Damage waiting to be synced into the mirror — drained by
    /// [`Surface::rgba`].
    rgba_pending: Vec<DamageRect>,
}

impl Surface {
    /// `width`/`height` in PHYSICAL pixels. `background` is the clear
    /// color — damaged rects are overwritten with it before replay
    /// (alpha is written as-is, not blended: it is a clear, not a wash).
    pub fn new(width: usize, height: usize, scale: usize, background: Color) -> Self {
        Surface::over(
            Bitmap::new(width, height, background),
            scale,
            pack(background),
        )
    }

    /// A surface the system composites over what is behind the window —
    /// [`Bitmap::translucent`], retained. Its mirror ([`Surface::rgba`])
    /// holds premultiplied bytes.
    pub fn translucent(width: usize, height: usize, scale: usize, canvas: Color) -> Self {
        Surface::over(
            Bitmap::translucent(width, height, canvas),
            scale,
            premultiplied(canvas),
        )
    }

    fn over(bitmap: Bitmap, scale: usize, ground: u32) -> Self {
        Surface {
            bitmap,
            scale,
            ground,
            display: DisplayList::default(),
            bounds: Vec::new(),
            primed: false,
            cache: crate::text_engine::MeasureCache::default(),
            rgba: Vec::new(),
            rgba_pending: Vec::new(),
        }
    }

    pub fn bitmap(&self) -> &Bitmap {
        &self.bitmap
    }

    fn whole(&self) -> DamageRect {
        (0, 0, self.bitmap.width as i64, self.bitmap.height as i64)
    }

    /// The superset bounds of one command under `clip` (physical), or
    /// `None` when it paints nothing / lands outside the clip.
    fn command_bounds(
        &self,
        command: &DrawCommand,
        clip: Option<DamageRect>,
        text: &dyn TextEngine,
    ) -> Option<DamageRect> {
        command_box(
            command,
            clip,
            self.scale as f64,
            self.whole(),
            &self.cache,
            text,
        )
    }

    /// Walks `commands[..upto]` keeping the physical clip stack; calls
    /// `visit(index, clip_at_index)` for every command in `range`.
    fn walk_clips(
        &self,
        commands: &[DrawCommand],
        upto: usize,
        visit: impl FnMut(usize, Option<DamageRect>),
    ) {
        walk_clips(commands, upto, self.scale as f64, visit)
    }

    /// Paints the new frame incrementally and returns the damaged rects
    /// (physical) — what the backend needs to blit. An identical list
    /// returns no damage and touches no pixel.
    pub fn frame(
        &mut self,
        display: DisplayList,
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
    ) -> Vec<DamageRect> {
        self.cache.begin_frame();
        let old = self.display.as_slice();
        let new = display.as_slice();

        // the diff: common prefix + common suffix; the middle is the change
        let mut prefix = 0;
        while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
            prefix += 1;
        }
        if prefix == old.len() && prefix == new.len() {
            self.display = display;
            return Vec::new();
        }
        let mut suffix = 0;
        while suffix < old.len() - prefix
            && suffix < new.len() - prefix
            && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
        {
            suffix += 1;
        }

        // bounds of the NEW list: prefix and suffix reuse the retained
        // boxes (identical command ⇒ identical pixels ⇒ identical box);
        // only the middle is computed (and only it can pay a measure)
        let mut new_bounds: Vec<Option<DamageRect>> = Vec::with_capacity(new.len());
        new_bounds.extend_from_slice(&self.bounds[..prefix.min(self.bounds.len())]);
        self.walk_clips(new, new.len() - suffix, |index, clip| {
            if index >= prefix {
                new_bounds.push(self.command_bounds(&new[index], clip, text));
            }
        });
        new_bounds.extend_from_slice(&self.bounds[self.bounds.len() - suffix..]);
        debug_assert_eq!(new_bounds.len(), new.len(), "one box per command");

        // damage = old middle boxes ∪ new middle boxes
        let mut candidates: Vec<DamageRect> = Vec::new();
        candidates.extend(
            self.bounds[prefix..self.bounds.len() - suffix]
                .iter()
                .flatten(),
        );
        candidates.extend(new_bounds[prefix..new.len() - suffix].iter().flatten());

        // a pane of glass READS what is under it: a change anywhere in
        // its reach changes the pane, even when the pane's own command
        // did not move. Panes that answer for each other settle by
        // repeating the sweep — stacked glass is one pane over another
        let mut panes: Vec<usize> = Vec::new();
        loop {
            let mut grew = false;
            for (index, command) in new.iter().enumerate() {
                let DrawCommand::Backdrop { glass, .. } = command else {
                    continue;
                };
                let (Some(bounds), false) = (new_bounds[index], panes.contains(&index)) else {
                    continue;
                };
                let reach = (glass.reach() * self.scale as f64).ceil() as i64;
                let watch = (
                    bounds.0 - reach,
                    bounds.1 - reach,
                    bounds.2 + reach,
                    bounds.3 + reach,
                );
                if candidates.iter().any(|rect| touches(watch, *rect)) {
                    candidates.push(bounds);
                    panes.push(index);
                    grew = true;
                }
            }
            // a page's backdrop reads its own box and nothing past it
            for (index, command) in new.iter().enumerate() {
                let DrawCommand::WebBackdrop(_) = command else {
                    continue;
                };
                let (Some(bounds), false) = (new_bounds[index], panes.contains(&index)) else {
                    continue;
                };
                if candidates.iter().any(|rect| touches(bounds, *rect)) {
                    candidates.push(bounds);
                    panes.push(index);
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }

        // greedy merge of touching rects; too many leftovers collapse
        // into one box (clears beat bookkeeping at that point)
        let mut damage: Vec<DamageRect> = Vec::new();
        'outer: for candidate in candidates {
            for slot in &mut damage {
                if touches(*slot, candidate) {
                    *slot = union(*slot, candidate);
                    continue 'outer;
                }
            }
            damage.push(candidate);
        }
        loop {
            let before = damage.len();
            let mut merged: Vec<DamageRect> = Vec::new();
            'fold: for rect in damage {
                for slot in &mut merged {
                    if touches(*slot, rect) {
                        *slot = union(*slot, rect);
                        continue 'fold;
                    }
                }
                merged.push(rect);
            }
            damage = merged;
            if damage.len() == before {
                break;
            }
        }
        if damage.len() > 8 {
            let all = damage
                .iter()
                .copied()
                .reduce(union)
                .expect("non-empty damage");
            damage = vec![all];
        }
        if !self.primed {
            // first frame: the window has no pixels at all — blit it whole
            self.primed = true;
            damage = vec![self.whole()];
        }

        // clear + clipped replay: paint commands skip when their box
        // misses the rect; clip commands ALWAYS run (the stack must
        // stay balanced no matter what is skipped)
        let factor = self.scale as f64;
        for &rect in &damage {
            self.bitmap.clear_rect(rect, self.ground);
            self.bitmap.push_clip_physical(rect);
            for (index, command) in new.iter().enumerate() {
                match command {
                    DrawCommand::PushClip {
                        rect,
                        corner_radius,
                    } => {
                        self.bitmap
                            .push_clip(scale_rect(*rect, factor), corner_radius * factor);
                        continue;
                    }
                    DrawCommand::PopClip => {
                        self.bitmap.pop_clip();
                        continue;
                    }
                    _ => {}
                }
                let hits = new_bounds[index].is_some_and(|bounds| touches(bounds, rect));
                if !hits {
                    continue;
                }
                self.bitmap.keep_capture(new, index);
                match command {
                    DrawCommand::FillRect {
                        rect,
                        color,
                        corner_radius,
                    } => self.bitmap.fill_rect(
                        scale_rect(*rect, factor),
                        *color,
                        corner_radius * factor,
                    ),
                    DrawCommand::Knockout {
                        rect,
                        corner_radius,
                        opacity,
                    } => self.bitmap.knockout(
                        scale_rect(*rect, factor),
                        corner_radius * factor,
                        *opacity,
                    ),
                    DrawCommand::Gradient {
                        rect,
                        paint,
                        corner_radius,
                    } => self.bitmap.fill_gradient(
                        scale_rect(*rect, factor),
                        paint.scaled(factor),
                        corner_radius * factor,
                    ),
                    DrawCommand::Backdrop {
                        rect,
                        glass,
                        corner_radius,
                    } => self.bitmap.glass_pane(
                        scale_rect(*rect, factor),
                        glass.scaled(factor),
                        corner_radius * factor,
                    ),
                    DrawCommand::WebBackdrop(web) => self.bitmap.web_backdrop(web, factor),
                    DrawCommand::StrokeRect {
                        rect,
                        color,
                        width,
                        corner_radius,
                    } => self.bitmap.stroke_rect(
                        scale_rect(*rect, factor),
                        *color,
                        width * factor,
                        corner_radius * factor,
                    ),
                    DrawCommand::Shadow {
                        rect,
                        radius,
                        color,
                        corner_radius,
                    } => self.bitmap.shadow_rect(
                        scale_rect(*rect, factor),
                        *color,
                        radius * factor,
                        corner_radius * factor,
                    ),
                    DrawCommand::TextLine {
                        origin,
                        content,
                        range,
                        color,
                        font,
                    } => {
                        let slice = &content[range.0..range.1];
                        if let Some(raster) = text.raster_line(slice, font, *color, self.scale) {
                            self.bitmap
                                .composite_text(origin.x, origin.y, self.scale, &raster);
                        }
                    }
                    DrawCommand::TurnedText {
                        pivot,
                        content,
                        range,
                        color,
                        font,
                        turn,
                    } => {
                        let slice = &content[range.0..range.1];
                        if let Some(raster) = text.raster_line(slice, font, *color, self.scale) {
                            self.bitmap
                                .composite_turned(*pivot, *turn, self.scale, &raster);
                        }
                    }
                    DrawCommand::Image {
                        rect: image_rect,
                        source,
                        placement,
                    } => {
                        let width = physical_extent(image_rect.size.width, self.scale);
                        let height = physical_extent(image_rect.size.height, self.scale);
                        self.bitmap.composite_source(
                            image_rect.origin,
                            self.scale,
                            *placement,
                            (width, height),
                            source,
                            images,
                        );
                    }
                    DrawCommand::Sprite {
                        rect: sprite_rect,
                        source,
                        transform,
                        opacity,
                    } => {
                        let width = physical_extent(sprite_rect.size.width, self.scale);
                        let height = physical_extent(sprite_rect.size.height, self.scale);
                        if let Some(raster) = raster_source(images, source, width, height) {
                            let texels = sprite_texels(
                                *sprite_rect,
                                transform,
                                self.scale,
                                (raster.width, raster.height),
                            );
                            self.bitmap.composite_affine(
                                &texels,
                                *opacity,
                                raster.width,
                                raster.height,
                                &raster.rgba,
                            );
                        }
                    }
                    DrawCommand::PushClip { .. } | DrawCommand::PopClip => unreachable!(),
                }
            }
            self.bitmap.pop_clip();
        }

        self.display = display;
        self.bounds = new_bounds;
        if !self.rgba.is_empty() {
            self.rgba_pending.extend(damage.iter().copied());
            if self.rgba_pending.len() > 8 {
                let all = self
                    .rgba_pending
                    .iter()
                    .copied()
                    .reduce(union)
                    .expect("non-empty damage");
                self.rgba_pending.clear();
                self.rgba_pending.push(all);
            }
        }
        damage
    }

    /// Bitmap consumers never allocate a second pixel representation. A late
    /// first byte read synchronizes the current whole picture, not its history.
    fn prepare_rgba(&mut self) {
        if self.rgba.is_empty() {
            self.rgba
                .resize(self.bitmap.width * self.bitmap.height * 4, 0);
            self.rgba_pending.clear();
            self.rgba_pending.push(self.whole());
        }
    }

    /// [`Surface::rgba`] for a surface cleared to NOTHING: the blend
    /// left each pixel's colour multiplied by its own coverage, and a
    /// canvas blit reads straight — so the sync divides it back out,
    /// damage-only like the rest. A surface is synced one way or the
    /// other for its whole life.
    pub fn rgba_straight(&mut self) -> &[u8] {
        self.prepare_rgba();
        let width = self.bitmap.width;
        for &(x0, y0, x1, y1) in &self.rgba_pending {
            let x0 = x0.clamp(0, width as i64) as usize;
            let x1 = x1.clamp(0, width as i64) as usize;
            let y0 = y0.clamp(0, self.bitmap.height as i64) as usize;
            let y1 = y1.clamp(0, self.bitmap.height as i64) as usize;
            for y in y0..y1 {
                let row = y * width;
                for x in x0..x1 {
                    let pixel = self.bitmap.pixels[row + x];
                    let alpha = pixel & 0xff;
                    let straight = |channel: u32| -> u8 {
                        if alpha == 0 || alpha == 255 {
                            channel as u8
                        } else {
                            ((channel * 255 + alpha / 2) / alpha).min(255) as u8
                        }
                    };
                    let out = (row + x) * 4;
                    self.rgba[out] = straight(pixel >> 24);
                    self.rgba[out + 1] = straight((pixel >> 16) & 0xff);
                    self.rgba[out + 2] = straight((pixel >> 8) & 0xff);
                    self.rgba[out + 3] = alpha as u8;
                }
            }
        }
        self.rgba_pending.clear();
        &self.rgba
    }

    /// The RGBA mirror, synced: pending damage converts in place (a
    /// hover converts one row of bytes, never the window) and the whole
    /// buffer is returned for the backend to blit from — persistent, so
    /// the backend can also present PARTIALLY from the same pointer.
    pub fn rgba(&mut self) -> &[u8] {
        self.prepare_rgba();
        let width = self.bitmap.width;
        for &(x0, y0, x1, y1) in &self.rgba_pending {
            let x0 = x0.clamp(0, width as i64) as usize;
            let x1 = x1.clamp(0, width as i64) as usize;
            let y0 = y0.clamp(0, self.bitmap.height as i64) as usize;
            let y1 = y1.clamp(0, self.bitmap.height as i64) as usize;
            for y in y0..y1 {
                let row = y * width;
                for x in x0..x1 {
                    let pixel = self.bitmap.pixels[row + x];
                    let out = (row + x) * 4;
                    self.rgba[out] = (pixel >> 24) as u8;
                    self.rgba[out + 1] = (pixel >> 16) as u8;
                    self.rgba[out + 2] = (pixel >> 8) as u8;
                    self.rgba[out + 3] = pixel as u8;
                }
            }
        }
        self.rgba_pending.clear();
        &self.rgba
    }
}

#[cfg(test)]
mod tests {

    /// The carve's overlap question errs toward carving, never toward
    /// hiding: rects answer exactly, a text line reaches right to
    /// infinity, and a tail that flanks its island — a dock beside
    /// it, a footer under it — answers NO, so it stays in the scene.
    #[test]
    fn a_flanking_tail_does_not_cover_the_island() {
        use crate::layout::{Corners, DrawCommand, Point, Rect, Size};
        use crate::text_engine::FontSpec;
        let island = Rect {
            origin: Point { x: 100.0, y: 0.0 },
            size: Size {
                width: 300.0,
                height: 300.0,
            },
        };
        let boxed = |x: f64, y: f64, w: f64, h: f64| DrawCommand::FillRect {
            rect: Rect {
                origin: Point { x, y },
                size: Size {
                    width: w,
                    height: h,
                },
            },
            color: crate::layout::Color {
                r: 10,
                g: 10,
                b: 10,
                a: 255,
            },
            corner_radius: Corners::ZERO,
        };
        let mut flanking = crate::layout::DisplayList::default();
        // the right dock, and the footer under everything
        flanking.push(boxed(420.0, 0.0, 80.0, 300.0));
        flanking.push(boxed(0.0, 320.0, 500.0, 40.0));
        // a text line in the dock: its box reaches to infinity on the
        // right, and the island sits to its LEFT — still no
        flanking.push(DrawCommand::TextLine {
            origin: Point { x: 430.0, y: 10.0 },
            content: std::sync::Arc::from("dock"),
            range: (0, 4),
            color: crate::layout::Color {
                r: 10,
                g: 10,
                b: 10,
                a: 255,
            },
            font: FontSpec::DEFAULT,
        });
        assert!(
            !super::range_covers(&flanking, (0, flanking.len()), island),
            "nothing lands on the island — nothing to lift"
        );

        let mut toast = crate::layout::DisplayList::default();
        toast.push(boxed(360.0, 250.0, 60.0, 30.0));
        assert!(
            super::range_covers(&toast, (0, toast.len()), island),
            "a corner of the toast is on the page"
        );
        // and the range is honoured: asked about nothing, it says no
        assert!(!super::range_covers(&toast, (1, 1), island));
    }

    /// The finer carve, the one the workbench demanded: a focus ring
    /// hugging the pane lifts ALONE, under the clip that governed it —
    /// and the status bar painted after it STAYS in the scene instead
    /// of trembling on a layer it never needed.
    #[test]
    fn the_carve_lifts_the_ring_and_leaves_the_footer() {
        use crate::layout::{Corners, DrawCommand, Point, Rect, Size};
        use crate::text_engine::FontSpec;
        let island = Rect {
            origin: Point { x: 289.0, y: 106.0 },
            size: Size {
                width: 951.0,
                height: 668.0,
            },
        };
        let ink = crate::layout::Color {
            r: 10,
            g: 10,
            b: 10,
            a: 255,
        };
        let mut tail = crate::layout::DisplayList::default();
        tail.push(DrawCommand::PushClip {
            rect: Rect {
                origin: Point { x: 0.0, y: 0.0 },
                size: Size {
                    width: 1280.0,
                    height: 800.0,
                },
            },
            corner_radius: Corners::ZERO,
        });
        // the ring around the pane — its stroke rides the island's edge
        tail.push(DrawCommand::StrokeRect {
            rect: Rect {
                origin: Point { x: 40.0, y: 40.0 },
                size: Size {
                    width: 1200.0,
                    height: 734.0,
                },
            },
            color: ink,
            width: 2.0,
            corner_radius: Corners::ZERO,
        });
        tail.push(DrawCommand::PopClip);
        // the status bar, whole, under everything
        tail.push(DrawCommand::FillRect {
            rect: Rect {
                origin: Point { x: 0.0, y: 780.0 },
                size: Size {
                    width: 1280.0,
                    height: 20.0,
                },
            },
            color: ink,
            corner_radius: Corners::ZERO,
        });
        tail.push(DrawCommand::TextLine {
            origin: Point { x: 28.0, y: 781.0 },
            content: std::sync::Arc::from("task/branch"),
            range: (0, 11),
            color: ink,
            font: FontSpec::DEFAULT,
        });

        let (carves, lifted) =
            super::carve_covering(&tail, (0, tail.len()), island).expect("the ring lands");
        assert_eq!(carves, vec![(1, 2)], "the ring alone leaves the scene");
        let lifted: Vec<_> = lifted.iter().cloned().collect();
        assert_eq!(lifted.len(), 3, "clip, ring, clip closed: {lifted:?}");
        assert!(matches!(lifted[0], DrawCommand::PushClip { .. }));
        assert!(matches!(lifted[1], DrawCommand::StrokeRect { .. }));
        assert!(matches!(lifted[2], DrawCommand::PopClip));

        // a tail of footer alone answers None — nothing lifts at all
        let mut footer = crate::layout::DisplayList::default();
        footer.push(DrawCommand::FillRect {
            rect: Rect {
                origin: Point { x: 0.0, y: 780.0 },
                size: Size {
                    width: 1280.0,
                    height: 20.0,
                },
            },
            color: ink,
            corner_radius: Corners::ZERO,
        });
        assert!(super::carve_covering(&footer, (0, footer.len()), island).is_none());
    }

    /// An island clears to NOTHING, and `blend_px` over nothing leaves
    /// the colour already multiplied by its own coverage: a half-alpha
    /// red lands as (128, 0, 0, 128). Those bytes go to `putImageData`,
    /// which reads them as STRAIGHT by specification — so the browser
    /// multiplies by the alpha a second time and the pane composites at
    /// a quarter instead of a half.
    ///
    /// The pixel tiers never saw it: over an OPAQUE background the
    /// alpha is 255 and the two conventions are the same number. Only a
    /// transparent destination tells them apart, and only islands have
    /// one.
    #[test]
    fn an_island_over_nothing_carries_its_alpha_home() {
        let mut display = crate::layout::DisplayList::default();
        display.push(crate::layout::DrawCommand::FillRect {
            rect: crate::layout::Rect {
                origin: crate::layout::Point { x: 0.0, y: 0.0 },
                size: crate::layout::Size {
                    width: 4.0,
                    height: 4.0,
                },
            },
            color: crate::layout::Color::rgba(255, 0, 0, 128),
            corner_radius: crate::layout::Corners::ZERO,
        });
        let bitmap = crate::raster::rasterize_with(
            &display,
            4,
            4,
            1,
            crate::layout::Color::rgba(0, 0, 0, 0),
            &crate::text_engine::PixelFont,
            &crate::image_engine::RawImages::default(),
        );
        let straight = crate::raster::unpremultiplied(&bitmap.to_rgba_bytes());
        assert_eq!(
            &straight[..4],
            &[255, 0, 0, 128],
            "a half-covered red is FULL red at half alpha, not half red"
        );
        // and an opaque pixel is untouched: the two conventions agree
        // wherever alpha is 255, which is why this never bit the window
        let opaque = crate::raster::unpremultiplied(&[10, 20, 30, 255]);
        assert_eq!(opaque, vec![10, 20, 30, 255]);
    }
    use super::*;
    use crate::layout::{DrawCommand, Glass, Point};

    /// A raster whose every pixel says where it came from.
    fn numbered(width: usize, height: usize, baseline: usize) -> TextRaster {
        let rgba = (0..width * height)
            .flat_map(|i| [i as u8, 0, 0, 255])
            .collect();
        TextRaster {
            width,
            height,
            baseline,
            ascent: baseline as f64,
            rgba,
        }
    }

    #[test]
    fn a_quarter_turn_moves_every_pixel_to_its_place() {
        // 3 wide, 2 tall: rows [0 1 2] [3 4 5]
        let raster = numbered(3, 2, 1);
        let red = |turned: &crate::image_engine::ImageRaster| -> Vec<u8> {
            turned.rgba.chunks(4).map(|pixel| pixel[0]).collect()
        };
        let clockwise = turn_raster(&raster, QuarterTurn::Clockwise);
        assert_eq!((clockwise.width, clockwise.height), (2, 3));
        assert_eq!(
            red(&clockwise),
            vec![3, 0, 4, 1, 5, 2],
            "the left column comes from the bottom row"
        );
        let counter = turn_raster(&raster, QuarterTurn::Counterclockwise);
        assert_eq!(
            red(&counter),
            vec![2, 5, 1, 4, 0, 3],
            "the start of the line sinks to the bottom"
        );
        let half = turn_raster(&raster, QuarterTurn::Half);
        assert_eq!((half.width, half.height), (3, 2));
        assert_eq!(red(&half), vec![5, 4, 3, 2, 1, 0]);
    }

    #[test]
    fn a_turned_raster_stands_its_baseline_on_the_snapped_pivot() {
        let pivot = Point { x: 10.4, y: 20.6 };
        // thirty wide, twelve tall, standing on row nine
        let upright = (30, 12, 9);
        // the pivot snaps once, at two pixels a point: (21, 41)
        assert_eq!(
            turned_corner(pivot, upright, QuarterTurn::Counterclockwise, 2),
            (21 - 9, 41 - 30)
        );
        assert_eq!(
            turned_corner(pivot, upright, QuarterTurn::Clockwise, 2),
            (21 - 3, 41)
        );
        assert_eq!(
            turned_corner(pivot, upright, QuarterTurn::Half, 2),
            (21 - 30, 41 - 3)
        );
    }

    /// Draws the ascii portrait of a bitmap patch — a readable golden.
    fn portrait(bitmap: &Bitmap, x: usize, y: usize, w: usize, h: usize, ink: u32) -> String {
        let mut out = String::new();
        for row in y..y + h {
            for col in x..x + w {
                out.push(if bitmap.pixel(col, row) == Some(ink) {
                    '#'
                } else {
                    '.'
                });
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn the_glyph_cell_respects_the_layout_metrics() {
        let mut display = DisplayList::default();
        display.push(DrawCommand::TextLine {
            origin: Point { x: 0.0, y: 0.0 },
            content: std::sync::Arc::from("1"),
            range: (0, 1),
            color: Color::BLACK,
            font: crate::text_engine::FontSpec::DEFAULT,
        });
        let bitmap = rasterize(&display, 8, 16, Color::WHITE);

        let ink = super::pack(Color::BLACK);
        let picture = portrait(&bitmap, 0, 0, 8, 16, ink);
        // 3px of vertical slack on top, a 10px glyph, the rest clean
        assert!(picture.lines().take(3).all(|line| !line.contains('#')));
        assert!(
            picture
                .lines()
                .nth(13)
                .is_some_and(|line| !line.contains('#'))
        );
        assert!(picture.contains('#'), "the glyph body has ink:\n{picture}");
    }

    #[test]
    fn fill_and_stroke_land_on_snapped_edges() {
        let mut display = DisplayList::default();
        display.push(DrawCommand::FillRect {
            rect: Rect {
                origin: Point { x: 2.0, y: 2.0 },
                size: crate::layout::Size {
                    width: 4.0,
                    height: 4.0,
                },
            },
            color: Color::FILL,
            corner_radius: Corners::ZERO,
        });
        let bitmap = rasterize(&display, 8, 8, Color::WHITE);

        let fill = super::pack(Color::FILL);
        let white = super::pack(Color::WHITE);
        assert_eq!(bitmap.pixel(2, 2), Some(fill));
        assert_eq!(
            bitmap.pixel(5, 5),
            Some(fill),
            "edge [2,6): 5 is the last one inside"
        );
        assert_eq!(bitmap.pixel(6, 6), Some(white), "6 is already outside");
        assert_eq!(bitmap.pixel(1, 1), Some(white));
    }

    /// Every premultiplied colour no brighter than its alpha, over every
    /// ground: the compositor's lowp source-over, integer for integer.
    #[test]
    fn a_premultiplied_blend_rounds_as_a_compositor_lays_a_layer() {
        for a in 0..=255_u32 {
            for s in 0..=a {
                for d in 0..=255_u32 {
                    let src = s << 24 | s << 16 | s << 8 | a;
                    let dst = d << 24 | (255 - d) << 16 | d << 8 | 255;
                    let laid = |s: u32, d: u32| s + (d * (255 - a) + 127) / 255;
                    let expected =
                        laid(s, d) << 24 | laid(s, 255 - d) << 16 | laid(s, d) << 8 | laid(a, 255);
                    assert_eq!(
                        blend_premultiplied_px(src, dst),
                        expected,
                        "s {s} a {a} d {d}"
                    );
                }
            }
        }
    }

    fn premultiplied_picture(at: (f64, f64), placement: ImagePlacement) -> DrawCommand {
        DrawCommand::Image {
            rect: Rect {
                origin: Point { x: at.0, y: at.1 },
                size: crate::layout::Size {
                    width: 2.0,
                    height: 1.0,
                },
            },
            source: crate::image_engine::ImageSource::rgba_premultiplied(
                1,
                (2, 1),
                vec![61, 30, 0, 61, 0, 0, 0, 0],
            ),
            placement,
        }
    }

    /// A premultiplied picture adds its colour whole, and lands on the
    /// grid whatever its placement, as every GPU tier lays it.
    #[test]
    fn a_premultiplied_picture_lays_its_texels_on_the_grid() {
        for placement in [ImagePlacement::Pixel, ImagePlacement::Subpixel] {
            let mut display = DisplayList::default();
            display.push(premultiplied_picture((1.25, 0.0), placement));
            let bitmap = rasterize(
                &display,
                4,
                1,
                Color {
                    r: 18,
                    g: 16,
                    b: 13,
                    a: 255,
                },
            );
            // 61 + (18·194 + 127) / 255 = 75, 30 + 12 = 42, 0 + 10 = 10
            assert_eq!(bitmap.pixel(1, 0), Some(0x4B2A_0AFF), "{placement:?}");
            assert_eq!(
                bitmap.pixel(2, 0),
                Some(0x1210_0DFF),
                "a clear texel leaves the ground"
            );
            assert_eq!(bitmap.pixel(0, 0), Some(0x1210_0DFF));
        }
    }

    #[test]
    fn source_over_blends_the_veil_exactly() {
        // a veil of blue at 128/255 over white: each channel comes out of
        // div255, an exact integer value — no "almost"
        let mut display = DisplayList::default();
        display.push(DrawCommand::FillRect {
            rect: Rect {
                origin: Point { x: 0.0, y: 0.0 },
                size: crate::layout::Size {
                    width: 1.0,
                    height: 1.0,
                },
            },
            color: Color {
                r: 0,
                g: 0,
                b: 255,
                a: 128,
            },
            corner_radius: Corners::ZERO,
        });
        let bitmap = rasterize(&display, 1, 1, Color::WHITE);

        // r = g = round(255·127/255) = 127; b = 255; a = 128 + 127 = 255
        assert_eq!(bitmap.pixel(0, 0), Some(0x7F7F_FFFF));
    }

    #[test]
    fn zero_alpha_is_a_no_op_and_full_alpha_overwrites() {
        let rect = Rect {
            origin: Point { x: 0.0, y: 0.0 },
            size: crate::layout::Size {
                width: 1.0,
                height: 1.0,
            },
        };
        let mut display = DisplayList::default();
        display.push(DrawCommand::FillRect {
            rect,
            color: Color {
                r: 9,
                g: 9,
                b: 9,
                a: 0,
            },
            corner_radius: Corners::ZERO,
        });
        display.push(DrawCommand::FillRect {
            rect,
            color: Color {
                r: 1,
                g: 2,
                b: 3,
                a: 255,
            },
            corner_radius: Corners::ZERO,
        });
        let bitmap = rasterize(&display, 1, 1, Color::WHITE);

        assert_eq!(
            bitmap.pixel(0, 0),
            Some(super::pack(Color {
                r: 1,
                g: 2,
                b: 3,
                a: 255
            }))
        );
    }

    #[test]
    fn corner_radius_insets_the_scanlines() {
        let mut display = DisplayList::default();
        display.push(DrawCommand::FillRect {
            rect: Rect {
                origin: Point { x: 0.0, y: 0.0 },
                size: crate::layout::Size {
                    width: 8.0,
                    height: 8.0,
                },
            },
            color: Color::BLACK,
            corner_radius: Corners::all(3.0),
        });
        let bitmap = rasterize(&display, 8, 8, Color::WHITE);

        let ink = super::pack(Color::BLACK);
        let white = super::pack(Color::WHITE);
        assert_eq!(bitmap.pixel(0, 0), Some(white), "corner inset");
        assert_eq!(bitmap.pixel(7, 7), Some(white), "opposite corner inset");
        assert_eq!(
            bitmap.pixel(4, 0),
            Some(ink),
            "middle of the top edge painted"
        );
        assert_eq!(
            bitmap.pixel(0, 4),
            Some(ink),
            "middle of the left edge painted"
        );
        assert_eq!(bitmap.pixel(4, 4), Some(ink), "center painted");
    }

    #[test]
    fn stroke_width_never_double_blends_the_corners() {
        // translucent frame: corner and edge have the SAME value — every
        // border pixel blended exactly once
        let mut display = DisplayList::default();
        display.push(DrawCommand::StrokeRect {
            rect: Rect {
                origin: Point { x: 0.0, y: 0.0 },
                size: crate::layout::Size {
                    width: 6.0,
                    height: 6.0,
                },
            },
            color: Color {
                r: 0,
                g: 0,
                b: 0,
                a: 128,
            },
            width: 2.0,
            corner_radius: Corners::ZERO,
        });
        let bitmap = rasterize(&display, 6, 6, Color::WHITE);

        assert_eq!(bitmap.pixel(0, 0), bitmap.pixel(3, 0), "corner == top");
        assert_eq!(bitmap.pixel(0, 3), bitmap.pixel(3, 0), "side == top");
        assert_eq!(
            bitmap.pixel(3, 3),
            Some(super::pack(Color::WHITE)),
            "interior untouched"
        );
    }

    // MARK: - Surface (damage)

    use crate::layout::Size;

    fn fill(x: f64, y: f64, w: f64, h: f64, color: Color) -> DrawCommand {
        DrawCommand::FillRect {
            rect: Rect {
                origin: Point { x, y },
                size: Size {
                    width: w,
                    height: h,
                },
            },
            color,
            corner_radius: Corners::ZERO,
        }
    }

    /// The RGBA of one pixel, unpacked.
    fn channels(bitmap: &Bitmap, x: usize, y: usize) -> (u8, u8, u8, u8) {
        let pixel = bitmap.pixel(x, y).expect("inside the bitmap");
        (
            (pixel >> 24) as u8,
            (pixel >> 16) as u8,
            (pixel >> 8) as u8,
            pixel as u8,
        )
    }

    fn gradient(rect: Rect, paint: crate::layout::GradientPaint, corner: f64) -> DrawCommand {
        DrawCommand::Gradient {
            rect,
            paint,
            corner_radius: Corners::all(corner),
        }
    }

    #[test]
    fn a_flat_ramp_paints_what_a_flat_fill_paints() {
        // the coverage of a gradient IS the fill's: same shape, same
        // anti-aliased corners — only the color moves
        let box_rect = Rect {
            origin: Point { x: 6.0, y: 4.0 },
            size: Size {
                width: 40.0,
                height: 30.0,
            },
        };
        let ink = Color::hex(0x3B82F6);
        let mut ramp = DisplayList::default();
        ramp.push(gradient(
            box_rect,
            crate::layout::Gradient::radial(ink, ink).resolve(box_rect),
            9.0,
        ));
        let mut flat = DisplayList::default();
        flat.push(DrawCommand::FillRect {
            rect: box_rect,
            color: ink,
            corner_radius: Corners::all(9.0),
        });
        assert_eq!(
            rasterize(&ramp, 60, 40, Color::CANVAS).pixels(),
            rasterize(&flat, 60, 40, Color::CANVAS).pixels(),
            "one ramp with one color is a fill"
        );
    }

    #[test]
    fn a_radial_ramp_runs_from_the_centre_outwards() {
        let box_rect = Rect {
            origin: Point::ZERO,
            size: Size {
                width: 40.0,
                height: 40.0,
            },
        };
        let inner = Color::hex(0xFF0000);
        let outer = Color::hex(0x0000FF);
        let mut display = DisplayList::default();
        display.push(gradient(
            box_rect,
            crate::layout::Gradient::radial(inner, outer).resolve(box_rect),
            0.0,
        ));
        let bitmap = rasterize(&display, 40, 40, Color::CANVAS);
        let (r, g, b, _) = channels(&bitmap, 20, 20);
        assert!(
            r > 240 && b < 16,
            "the centre is the inner color: {r},{g},{b}"
        );
        let (r, _, b, _) = channels(&bitmap, 0, 0);
        assert!(b > 240 && r < 16, "the farthest corner is the outer one");
        // and the ramp only ever moves one way along a radius
        let mut last = 0;
        for x in 20..40 {
            let (_, _, blue, _) = channels(&bitmap, x, 20);
            assert!(blue >= last, "the ramp never turns back at x={x}");
            last = blue;
        }
    }

    #[test]
    fn a_linear_ramp_runs_along_its_line() {
        let box_rect = Rect {
            origin: Point::ZERO,
            size: Size {
                width: 20.0,
                height: 40.0,
            },
        };
        let from = Color::hex(0x000000);
        let to = Color::hex(0xFFFFFF);
        let mut display = DisplayList::default();
        display.push(gradient(
            box_rect,
            crate::layout::Gradient::linear(from, to).resolve(box_rect),
            0.0,
        ));
        let bitmap = rasterize(&display, 20, 40, Color::CANVAS);
        let (top, _, _, _) = channels(&bitmap, 10, 0);
        let (middle, _, _, _) = channels(&bitmap, 10, 20);
        let (bottom, _, _, _) = channels(&bitmap, 10, 39);
        assert!(top < 16, "it starts at the from color: {top}");
        assert!(bottom > 240, "and ends at the to color: {bottom}");
        assert!(
            (middle as i16 - 128).abs() <= 8,
            "half way is half way: {middle}"
        );
        // the line runs down, not across
        assert_eq!(channels(&bitmap, 2, 20), channels(&bitmap, 17, 20));
    }

    #[test]
    fn a_ramp_that_fades_out_keeps_its_hue() {
        // fading to a transparent BLACK drags the ramp through grey;
        // fading to the same color with no alpha keeps it clean
        let box_rect = Rect {
            origin: Point::ZERO,
            size: Size {
                width: 40.0,
                height: 8.0,
            },
        };
        let violet = Color::hex(0x8B5CF6);
        let mut display = DisplayList::default();
        display.push(gradient(
            box_rect,
            crate::layout::Gradient::linear(violet, violet.fade())
                .direction(
                    crate::layout::UnitPoint::LEADING,
                    crate::layout::UnitPoint::TRAILING,
                )
                .resolve(box_rect),
            0.0,
        ));
        let bitmap = rasterize(&display, 40, 8, Color::WHITE);
        let (r, g, b, _) = channels(&bitmap, 20, 4);
        // halfway over white: the hue survives (red still leads blue's
        // neighbourhood, green stays the lowest channel)
        assert!(g < r && g < b, "the violet is still violet: {r},{g},{b}");
    }

    fn line(x: f64, y: f64, text: &str, color: Color) -> DrawCommand {
        DrawCommand::TextLine {
            origin: Point { x, y },
            content: std::sync::Arc::from(text),
            range: (0, text.len()),
            color,
            font: crate::text_engine::FontSpec::DEFAULT,
        }
    }

    fn list(commands: Vec<DrawCommand>) -> DisplayList {
        let mut display = DisplayList::default();
        for command in commands {
            display.push(command);
        }
        display
    }

    /// A hover-like frame sequence: panel + two rows + text; the second
    /// frame swaps ONE row color, the third swaps it back.
    fn hover_frames() -> Vec<DisplayList> {
        let row = |y: f64, color: Color| fill(8.0, y, 104.0, 20.0, color);
        let base = Color::hex(0xEEEEF2);
        let hot = Color::hex(0xD8DCE6);
        let panel = fill(0.0, 0.0, 120.0, 80.0, Color::WHITE);
        vec![
            list(vec![
                panel.clone(),
                row(8.0, base),
                row(32.0, base),
                line(12.0, 10.0, "alpha", Color::BLACK),
                line(12.0, 34.0, "beta", Color::BLACK),
            ]),
            list(vec![
                panel.clone(),
                row(8.0, base),
                row(32.0, hot),
                line(12.0, 10.0, "alpha", Color::BLACK),
                line(12.0, 34.0, "beta", Color::BLACK),
            ]),
            list(vec![
                panel,
                row(8.0, base),
                row(32.0, base),
                line(12.0, 10.0, "alpha", Color::BLACK),
                line(12.0, 34.0, "beta", Color::BLACK),
            ]),
        ]
    }

    #[test]
    fn bitmap_only_frames_keep_no_rgba_mirror_or_damage_history() {
        for straight in [false, true] {
            let canvas = if straight {
                Color {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 0,
                }
            } else {
                Color::WHITE
            };
            let mut surface = Surface::new(64, 32, 1, canvas);
            let mut last = DisplayList::default();
            for index in 0..100 {
                last = list(vec![fill(
                    8.0 + f64::from(index % 9),
                    8.0,
                    20.0,
                    16.0,
                    Color {
                        r: 180,
                        g: 70,
                        b: 40,
                        a: 120,
                    },
                )]);
                surface.frame(last.clone(), &PixelFont, &RawImages::default());
                assert_eq!(
                    surface.rgba.capacity(),
                    0,
                    "bitmap readers do not need a byte mirror"
                );
                assert!(
                    surface.rgba_pending.is_empty(),
                    "unrequested mirrors need no damage history"
                );
            }
            let oracle = rasterize(&last, 64, 32, canvas).to_rgba_bytes();
            if straight {
                assert_eq!(surface.rgba_straight(), unpremultiplied(&oracle));
            } else {
                assert_eq!(surface.rgba(), oracle);
            }
        }
    }

    #[test]
    fn delayed_mirror_reads_keep_bounded_damage_and_all_changed_pixels() {
        let mut surface = Surface::new(120, 80, 1, Color::CANVAS);
        assert_eq!(
            surface.rgba(),
            Bitmap::new(120, 80, Color::CANVAS).to_rgba_bytes()
        );
        let frames = hover_frames();
        for index in 0..100 {
            surface.frame(frames[index % 3].clone(), &PixelFont, &RawImages::default());
            assert!(
                surface.rgba_pending.len() <= 8,
                "delayed readers must not retain every frame"
            );
        }
        assert_eq!(
            surface.rgba(),
            rasterize(&frames[0], 120, 80, Color::CANVAS).to_rgba_bytes()
        );
    }

    #[test]
    fn surface_matches_the_full_repaint_byte_for_byte() {
        // the oracle: every incremental frame == the one-shot raster of
        // the same list, pixel by pixel — including clips and text
        let sequences: Vec<Vec<DisplayList>> = vec![
            hover_frames(),
            // scrolled clip region: content shifts under the clip
            vec![
                list(vec![
                    fill(0.0, 0.0, 120.0, 80.0, Color::WHITE),
                    DrawCommand::PushClip {
                        rect: Rect {
                            origin: Point { x: 0.0, y: 16.0 },
                            size: Size {
                                width: 120.0,
                                height: 48.0,
                            },
                        },
                        corner_radius: Corners::ZERO,
                    },
                    line(8.0, 18.0, "one", Color::BLACK),
                    line(8.0, 40.0, "two", Color::BLACK),
                    DrawCommand::PopClip,
                ]),
                list(vec![
                    fill(0.0, 0.0, 120.0, 80.0, Color::WHITE),
                    DrawCommand::PushClip {
                        rect: Rect {
                            origin: Point { x: 0.0, y: 16.0 },
                            size: Size {
                                width: 120.0,
                                height: 48.0,
                            },
                        },
                        corner_radius: Corners::ZERO,
                    },
                    line(8.0, 8.0, "one", Color::BLACK),
                    line(8.0, 30.0, "two", Color::BLACK),
                    line(8.0, 52.0, "three", Color::BLACK),
                    DrawCommand::PopClip,
                ]),
            ],
        ];
        for frames in sequences {
            let mut surface = Surface::new(120, 80, 1, Color::CANVAS);
            for frame in frames {
                let oracle = rasterize(&frame, 120, 80, Color::CANVAS);
                surface.frame(frame, &PixelFont, &RawImages::default());
                assert_eq!(
                    surface.bitmap().pixels(),
                    oracle.pixels(),
                    "incremental and full repaint must match byte for byte"
                );
            }
        }
    }

    #[test]
    fn an_identical_frame_damages_nothing() {
        let mut surface = Surface::new(120, 80, 1, Color::CANVAS);
        let frames = hover_frames();
        surface.frame(frames[0].clone(), &PixelFont, &RawImages::default());
        let damage = surface.frame(frames[0].clone(), &PixelFont, &RawImages::default());
        assert!(damage.is_empty(), "same list, no damage: {damage:?}");
    }

    /// A clipped scene for the diff: a panel, a clipped region with rows
    /// and lines, and a footer under the clip.
    fn damage_scene() -> Vec<DrawCommand> {
        vec![
            fill(0.0, 0.0, 120.0, 80.0, Color::WHITE),
            DrawCommand::PushClip {
                rect: Rect {
                    origin: Point { x: 4.0, y: 8.0 },
                    size: Size {
                        width: 112.0,
                        height: 52.0,
                    },
                },
                corner_radius: Corners::ZERO,
            },
            fill(8.0, 10.0, 100.0, 18.0, Color::hex(0xEEEEF2)),
            line(10.0, 12.0, "alpha", Color::BLACK),
            fill(8.0, 32.0, 100.0, 18.0, Color::hex(0xEEEEF2)),
            line(10.0, 34.0, "beta", Color::BLACK),
            DrawCommand::PopClip,
            fill(0.0, 66.0, 120.0, 14.0, Color::hex(0xD8DCE6)),
        ]
    }

    #[test]
    fn a_list_damage_box_holds_every_pixel_the_new_list_changes() {
        // the oracle: outside the box the old and the new list paint the
        // same bytes, so a backend may keep those pixels and repaint the
        // box alone. Random edits over a clipped scene, at two scales
        let words = ["alpha", "beta", "gamma", "x", "a longer line of words", ""];
        let colors = [
            Color::BLACK,
            Color::WHITE,
            Color::hex(0xD8DCE6),
            Color::hex(0x3366CC),
        ];
        let mut seed: u64 = 0x5eed_da4a;
        let mut roll = move |n: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 33) % n as u64) as usize
        };
        for scale in [1usize, 2] {
            let cache = crate::text_engine::MeasureCache::default();
            let (width, height) = (120 * scale, 80 * scale);
            let mut current = damage_scene();
            let mut boxed = 0;
            for _ in 0..400 {
                let mut next = current.clone();
                // the clip's insides: between the push and the pop
                let push = next
                    .iter()
                    .position(|c| matches!(c, DrawCommand::PushClip { .. }))
                    .unwrap();
                let pop = next
                    .iter()
                    .position(|c| matches!(c, DrawCommand::PopClip))
                    .unwrap();
                let at =
                    |roll: &mut dyn FnMut(usize) -> usize, lo: usize, hi: usize| lo + roll(hi - lo);
                match roll(7) {
                    0 if pop > push + 1 => {
                        let index = at(&mut roll, push + 1, pop);
                        if let DrawCommand::FillRect { color, .. } = &mut next[index] {
                            *color = colors[roll(colors.len())];
                        }
                    }
                    1 if pop > push + 1 => {
                        let index = at(&mut roll, push + 1, pop);
                        match &mut next[index] {
                            DrawCommand::FillRect { rect, .. } => {
                                rect.origin.x = roll(60) as f64 - 10.0;
                                rect.origin.y = roll(90) as f64 - 10.0;
                            }
                            DrawCommand::TextLine { origin, .. } => {
                                origin.x = roll(80) as f64;
                                origin.y = roll(90) as f64 - 10.0;
                            }
                            _ => {}
                        }
                    }
                    2 if pop > push + 1 => {
                        let index = at(&mut roll, push + 1, pop);
                        if let DrawCommand::TextLine { content, range, .. } = &mut next[index] {
                            let word = words[roll(words.len())];
                            *content = std::sync::Arc::from(word);
                            *range = (0, word.len());
                        }
                    }
                    3 => {
                        let y = roll(100) as f64 - 10.0;
                        next.insert(
                            at(&mut roll, push + 1, pop + 1),
                            line(roll(60) as f64, y, words[roll(words.len())], Color::BLACK),
                        );
                    }
                    4 if pop > push + 1 => {
                        next.remove(at(&mut roll, push + 1, pop));
                    }
                    5 => {
                        if let DrawCommand::PushClip { rect, .. } = &mut next[push] {
                            rect.origin.y = 2.0 + roll(12) as f64;
                            rect.size.height = 30.0 + roll(30) as f64;
                        }
                    }
                    _ => {
                        let last = next.len() - 1;
                        if let DrawCommand::FillRect { color, .. } = &mut next[last] {
                            *color = colors[roll(colors.len())];
                        }
                    }
                }
                let old = list(current.clone());
                let new = list(next.clone());
                let before = rasterize_scaled(&old, width, height, scale, Color::CANVAS);
                let after = rasterize_scaled(&new, width, height, scale, Color::CANVAS);
                let answer = list_damage(
                    old.as_slice(),
                    new.as_slice(),
                    scale,
                    (width, height),
                    64,
                    &cache,
                    &PixelFont,
                );
                let inside = |x: usize, y: usize| match answer {
                    ListDamage::Rect((x0, y0, x1, y1)) => {
                        (x as i64) >= x0 && (x as i64) < x1 && (y as i64) >= y0 && (y as i64) < y1
                    }
                    ListDamage::Same => false,
                    ListDamage::Whole => true,
                };
                if let ListDamage::Rect(rect) = answer {
                    boxed += 1;
                    assert!(
                        rect.0 >= 0
                            && rect.1 >= 0
                            && rect.2 <= width as i64
                            && rect.3 <= height as i64
                    );
                }
                for y in 0..height {
                    for x in 0..width {
                        if !inside(x, y) {
                            assert_eq!(
                                before.pixels()[y * width + x],
                                after.pixels()[y * width + x],
                                "pixel ({x}, {y}) changed outside {answer:?} at scale {scale}"
                            );
                        }
                    }
                }
                current = next;
            }
            assert!(
                boxed > 150,
                "the edits mostly box: {boxed} of 400 at scale {scale}"
            );
        }
    }

    #[test]
    fn a_row_appended_below_the_fold_damages_nothing() {
        // the stream's case: a line lands under the clip's bottom edge —
        // nothing on screen moves
        let cache = crate::text_engine::MeasureCache::default();
        let old = damage_scene();
        let mut new = old.clone();
        let pop = new
            .iter()
            .position(|c| matches!(c, DrawCommand::PopClip))
            .unwrap();
        new.insert(pop, line(10.0, 64.0, "below the fold", Color::BLACK));
        let answer = list_damage(&old, &new, 2, (240, 160), 64, &cache, &PixelFont);
        assert_eq!(answer, ListDamage::Same);
    }

    #[test]
    fn a_scroll_is_whole_before_a_box_is_measured_and_glass_is_always_whole() {
        let cache = crate::text_engine::MeasureCache::default();
        let rows = |shift: f64| -> Vec<DrawCommand> {
            (0..40)
                .map(|i| fill(0.0, i as f64 * 4.0 + shift, 120.0, 3.0, Color::BLACK))
                .collect()
        };
        assert_eq!(
            list_damage(&rows(0.0), &rows(1.0), 1, (120, 80), 64, &cache, &PixelFont),
            ListDamage::Whole
        );
        assert_eq!(cache.len(), 0, "nothing was measured");
        let mut glass = damage_scene();
        let pane = Rect {
            origin: Point { x: 0.0, y: 0.0 },
            size: Size {
                width: 40.0,
                height: 40.0,
            },
        };
        glass.push(DrawCommand::Backdrop {
            rect: pane,
            glass: Glass::frosted().resolve(pane),
            corner_radius: Corners::ZERO,
        });
        let mut moved = glass.clone();
        if let DrawCommand::FillRect { color, .. } = &mut moved[7] {
            *color = Color::BLACK;
        }
        assert_eq!(
            list_damage(&glass, &moved, 1, (120, 80), 64, &cache, &PixelFont),
            ListDamage::Whole
        );
    }

    #[test]
    fn a_rounded_stroke_follows_the_curve_and_leaves_the_square_corner_empty() {
        let mut display = DisplayList::default();
        display.push(DrawCommand::StrokeRect {
            rect: Rect {
                origin: Point { x: 10.0, y: 10.0 },
                size: Size {
                    width: 40.0,
                    height: 40.0,
                },
            },
            color: Color::BLACK,
            width: 2.0,
            corner_radius: Corners::all(12.0),
        });
        let bitmap = rasterize(&display, 60, 60, Color::WHITE);

        let white = super::pack(Color::WHITE);
        let ink = |x: usize, y: usize| bitmap.pixel(x, y) != Some(white);
        assert!(
            !ink(11, 11),
            "the square corner is OUTSIDE the curve — no straight bar"
        );
        // the arc: points at ~radius distance from the corner center (22, 22)
        assert!(ink(22, 10), "top bar starts after the corner");
        assert!(
            ink(13, 14),
            "the ring passes through the diagonal of the arc"
        );
        assert!(ink(10, 22), "left bar starts after the corner");
        assert!(!ink(16, 16), "inside the ring is empty (border, not fill)");
        assert!(!ink(30, 30), "the middle stays untouched");
    }

    #[test]
    fn a_rounded_shadow_fills_the_notch_behind_the_corner() {
        // a rounded panel recedes at the corner; the notch belongs to
        // the halo, not to the backdrop
        let mut display = DisplayList::default();
        display.push(DrawCommand::Shadow {
            rect: Rect {
                origin: Point { x: 20.0, y: 20.0 },
                size: Size {
                    width: 30.0,
                    height: 30.0,
                },
            },
            radius: 8.0,
            color: Color::rgba(0, 0, 0, 200),
            corner_radius: Corners::all(10.0),
        });
        let bitmap = rasterize(&display, 70, 70, Color::WHITE);

        let white = super::pack(Color::WHITE);
        assert_ne!(
            bitmap.pixel(21, 21),
            Some(white),
            "the notch behind the rounded corner holds shadow"
        );
        assert_eq!(
            bitmap.pixel(35, 35),
            Some(white),
            "the middle of the shape stays clean"
        );
        assert_eq!(
            bitmap.pixel(30, 24),
            Some(white),
            "inside the rounded edge stays clean"
        );
    }

    #[test]
    fn a_shadow_falls_off_outside_and_never_touches_the_inside() {
        let mut display = DisplayList::default();
        display.push(DrawCommand::Shadow {
            rect: Rect {
                origin: Point { x: 20.0, y: 20.0 },
                size: Size {
                    width: 20.0,
                    height: 20.0,
                },
            },
            radius: 10.0,
            color: Color::rgba(0, 0, 0, 200),
            corner_radius: Corners::ZERO,
        });
        let bitmap = rasterize(&display, 60, 60, Color::WHITE);

        let white = super::pack(Color::WHITE);
        assert_eq!(
            bitmap.pixel(30, 30),
            Some(white),
            "the inside belongs to the view"
        );
        let near = bitmap.pixel(30, 18).unwrap() & 0xFF00_0000;
        let far = bitmap.pixel(30, 12).unwrap() & 0xFF00_0000;
        assert!(near < 0xFF00_0000, "right at the edge the halo darkens");
        assert!(far > near, "farther out the halo fades (quadratic falloff)");
        assert_eq!(bitmap.pixel(30, 5), Some(white), "past the radius, nothing");
        // corners fade too (euclidean distance, no square halo artifact)
        assert!(
            bitmap.pixel(16, 16).unwrap() & 0xFF00_0000 > near,
            "corner is softer than edge"
        );
    }

    #[test]
    fn shadow_damage_covers_the_halo() {
        // toggling a shadow must damage the halo box, not just the frame
        let mut surface = Surface::new(80, 80, 1, Color::CANVAS);
        let with = |shadow: bool| {
            let mut display = DisplayList::default();
            if shadow {
                display.push(DrawCommand::Shadow {
                    rect: Rect {
                        origin: Point { x: 30.0, y: 30.0 },
                        size: Size {
                            width: 20.0,
                            height: 20.0,
                        },
                    },
                    radius: 8.0,
                    color: Color::rgba(0, 0, 0, 90),
                    corner_radius: Corners::ZERO,
                });
            }
            display.push(fill(30.0, 30.0, 20.0, 20.0, Color::WHITE));
            display
        };
        surface.frame(with(false), &PixelFont, &RawImages::default());
        let damage = surface.frame(with(true), &PixelFont, &RawImages::default());
        let oracle = rasterize(&with(true), 80, 80, Color::CANVAS);
        assert_eq!(
            surface.bitmap().pixels(),
            oracle.pixels(),
            "golden with shadow"
        );
        let (x0, y0, x1, y1) = damage[0];
        assert!(
            x0 <= 22 && y0 <= 22 && x1 >= 58 && y1 >= 58,
            "halo box damaged: {damage:?}"
        );
    }

    #[test]
    fn the_rgba_mirror_stays_true_through_partial_syncs() {
        // the mirror must equal a full conversion after every frame,
        // even though only damaged rects are converted
        let mut surface = Surface::new(120, 80, 1, Color::CANVAS);
        for frame in hover_frames() {
            surface.frame(frame, &PixelFont, &RawImages::default());
            let full = surface.bitmap().to_rgba_bytes();
            assert_eq!(surface.rgba(), &full[..], "mirror == full conversion");
        }
    }

    #[test]
    fn a_hover_swap_damages_only_the_row() {
        let mut surface = Surface::new(120, 80, 1, Color::CANVAS);
        let frames = hover_frames();
        let first = surface.frame(frames[0].clone(), &PixelFont, &RawImages::default());
        assert_eq!(
            first,
            vec![(0, 0, 120, 80)],
            "first frame damages the whole surface"
        );
        let damage = surface.frame(frames[1].clone(), &PixelFont, &RawImages::default());
        assert_eq!(damage.len(), 1, "one row changed, one rect: {damage:?}");
        let (x0, y0, x1, y1) = damage[0];
        // the changed row lives at (8, 32)–(112, 52); text slack may pad
        assert!(
            x0 >= 8 && y0 >= 28 && x1 <= 114 && y1 <= 56,
            "row-sized damage: {damage:?}"
        );
    }

    #[test]
    fn an_image_swap_damages_only_its_rect() {
        use crate::image_engine::ImageSource;
        let paint = |seed: u8| {
            // opaque pixels: the compare below reads them back verbatim
            let source = ImageSource::from_bytes(RawImages::encode(
                2,
                2,
                &[seed, seed, seed, 255].repeat(4),
            ));
            let mut display = DisplayList::default();
            display.push(DrawCommand::FillRect {
                rect: Rect {
                    origin: Point { x: 0.0, y: 0.0 },
                    size: crate::layout::Size {
                        width: 100.0,
                        height: 40.0,
                    },
                },
                color: Color::CANVAS,
                corner_radius: Corners::ZERO,
            });
            display.push(DrawCommand::Image {
                rect: Rect {
                    origin: Point { x: 10.0, y: 10.0 },
                    size: crate::layout::Size {
                        width: 16.0,
                        height: 16.0,
                    },
                },
                source,
                placement: ImagePlacement::Pixel,
            });
            display
        };
        let mut surface = Surface::new(100, 40, 1, Color::CANVAS);
        surface.frame(paint(60), &PixelFont, &RawImages::default());
        let damage = surface.frame(paint(200), &PixelFont, &RawImages::default());
        assert_eq!(
            damage,
            vec![(10, 10, 26, 26)],
            "only the image rect repaints"
        );
        // and the pixels landed: the new seed shows at the center
        assert_eq!(
            surface.bitmap().pixel(18, 18),
            Some(0xC8C8_C8FF),
            "seed 200 everywhere"
        );
    }

    fn clip(x: f64, y: f64, w: f64, h: f64, radius: f64) -> DrawCommand {
        DrawCommand::PushClip {
            rect: Rect {
                origin: Point { x, y },
                size: Size {
                    width: w,
                    height: h,
                },
            },
            corner_radius: Corners::all(radius),
        }
    }

    /// The frozen degenerate: a radius-zero clip must leave EXACTLY
    /// the picture the straight clip always left.
    #[test]
    fn a_clip_without_a_radius_is_the_clip_it_always_was() {
        let display = list(vec![
            clip(2.0, 2.0, 8.0, 8.0, 0.0),
            fill(0.0, 0.0, 12.0, 12.0, Color::BLACK),
            DrawCommand::PopClip,
        ]);
        let bitmap = rasterize(&display, 12, 12, Color::WHITE);
        let picture = portrait(&bitmap, 0, 0, 12, 12, super::pack(Color::BLACK));
        assert_eq!(
            picture,
            "\
............
............
..########..
..########..
..########..
..########..
..########..
..########..
..########..
..########..
............
............
"
        );
    }

    /// The pain the front came to kill: a child that paints its own
    /// background under a rounded clip loses its corner to the curve.
    #[test]
    fn a_rounded_clip_eats_the_child_corner() {
        let display = list(vec![
            clip(1.0, 1.0, 14.0, 14.0, 5.0),
            fill(1.0, 1.0, 14.0, 14.0, Color::BLACK),
            DrawCommand::PopClip,
        ]);
        let bitmap = rasterize(&display, 16, 16, Color::WHITE);
        let black = super::pack(Color::BLACK);
        let white = super::pack(Color::WHITE);
        // the dead corner is untouched canvas
        assert_eq!(bitmap.pixel(1, 1), Some(white), "the notch stays canvas");
        // the straight edges hold their ink
        assert_eq!(bitmap.pixel(8, 1), Some(black));
        assert_eq!(bitmap.pixel(1, 8), Some(black));
        assert_eq!(bitmap.pixel(8, 8), Some(black));
        // and the pixel ON the arc (coverage 0.55 by the kernel) is
        // neither empty nor full — real anti-aliasing, not a threshold
        let arc = bitmap.pixel(2, 2).unwrap();
        let alpha_like = arc != black && arc != white;
        assert!(alpha_like, "the arc blends: 0x{arc:08x}");
    }

    /// Text funnels through the same door — a glyph crossing the
    /// corner is cut smoothly, no square survivor.
    #[test]
    fn text_under_a_rounded_clip_loses_its_corner() {
        let radius = 6.0;
        let display = list(vec![
            clip(0.0, 0.0, 24.0, 24.0, radius),
            fill(0.0, 0.0, 24.0, 24.0, Color::FILL),
            line(0.0, 0.0, "88", Color::BLACK),
            DrawCommand::PopClip,
        ]);
        let bitmap = rasterize(&display, 24, 24, Color::WHITE);
        let white = super::pack(Color::WHITE);
        // the notch (outside the arc) shows canvas even where the
        // glyph would have inked; one pixel in, the arc already blends
        assert_eq!(bitmap.pixel(0, 0), Some(white));
        assert_ne!(bitmap.pixel(1, 1), Some(white), "the arc blends at (1,1)");
        // inside the curve the glyph paints
        let inked = (4..20)
            .flat_map(|y| (4..20).map(move |x| (x, y)))
            .any(|(x, y)| bitmap.pixel(x, y) == Some(super::pack(Color::BLACK)));
        assert!(inked, "the glyph body survives inside the curve");
    }

    /// An image blit funnels through the same door too.
    #[test]
    fn an_image_under_a_rounded_clip_is_cut_smoothly() {
        let source =
            crate::image_engine::ImageSource::from_bytes(RawImages::encode(4, 4, &[0x40u8; 64]));
        let display = list(vec![
            clip(0.0, 0.0, 12.0, 12.0, 4.0),
            DrawCommand::Image {
                rect: Rect {
                    origin: Point { x: 0.0, y: 0.0 },
                    size: Size {
                        width: 12.0,
                        height: 12.0,
                    },
                },
                source,
                placement: ImagePlacement::Pixel,
            },
            DrawCommand::PopClip,
        ]);
        let bitmap = rasterize(&display, 12, 12, Color::WHITE);
        let white = super::pack(Color::WHITE);
        assert_eq!(bitmap.pixel(0, 0), Some(white), "the notch stays canvas");
        assert_ne!(bitmap.pixel(6, 6), Some(white), "the body lands");
        // the corner pixel on the arc is a BLEND of image over canvas
        let arc = bitmap.pixel(1, 1).unwrap();
        assert_ne!(arc, white, "the arc took some image");
        assert_ne!(arc & 0xFF, 0x00);
    }

    /// The composition rule: rects intersect all the way down, the
    /// innermost curve wins, and a rect-only clip INHERITS the curve
    /// already cutting (the scroll-inside-a-card case).
    #[test]
    fn the_innermost_curve_wins_and_the_rects_still_cut() {
        // a rounded island, then a straight inner clip: the inner cut
        // trims the right half away, but the island's curve still eats
        // the top-left corner of what remains
        let display = list(vec![
            clip(0.0, 0.0, 16.0, 16.0, 5.0),
            clip(0.0, 0.0, 8.0, 16.0, 0.0),
            fill(0.0, 0.0, 16.0, 16.0, Color::BLACK),
            DrawCommand::PopClip,
            DrawCommand::PopClip,
        ]);
        let bitmap = rasterize(&display, 16, 16, Color::WHITE);
        let black = super::pack(Color::BLACK);
        let white = super::pack(Color::WHITE);
        assert_eq!(bitmap.pixel(0, 0), Some(white), "the island curve holds");
        assert_eq!(bitmap.pixel(4, 4), Some(black), "inside both cuts");
        assert_eq!(
            bitmap.pixel(9, 4),
            Some(white),
            "the straight cut trims the right"
        );
        // a deeper ROUNDED clip replaces the curve: its own corner
        // bends, the outer's corner has no say inside it
        let nested = list(vec![
            clip(0.0, 0.0, 16.0, 16.0, 7.0),
            clip(4.0, 4.0, 12.0, 12.0, 3.0),
            fill(0.0, 0.0, 16.0, 16.0, Color::BLACK),
            DrawCommand::PopClip,
            DrawCommand::PopClip,
        ]);
        let bitmap = rasterize(&nested, 16, 16, Color::WHITE);
        assert_eq!(
            bitmap.pixel(4, 4),
            Some(white),
            "the inner curve bends its own corner"
        );
        assert_eq!(bitmap.pixel(10, 10), Some(black));
    }

    /// The oracle covers the curve: an incremental frame under a
    /// rounded clip stays byte-identical to the one-shot raster —
    /// including the replay plumbing that must pass the radius.
    #[test]
    fn the_rounded_clip_survives_the_incremental_oracle() {
        let frames = vec![
            list(vec![
                fill(0.0, 0.0, 40.0, 40.0, Color::WHITE),
                clip(4.0, 4.0, 32.0, 32.0, 8.0),
                fill(4.0, 4.0, 32.0, 32.0, Color::BLACK),
                DrawCommand::PopClip,
            ]),
            // the content re-tints under the same curve
            list(vec![
                fill(0.0, 0.0, 40.0, 40.0, Color::WHITE),
                clip(4.0, 4.0, 32.0, 32.0, 8.0),
                fill(4.0, 4.0, 32.0, 32.0, Color::FILL),
                DrawCommand::PopClip,
            ]),
            // the RADIUS itself changes: the clip lands in the middle
            // and must damage everything it governs
            list(vec![
                fill(0.0, 0.0, 40.0, 40.0, Color::WHITE),
                clip(4.0, 4.0, 32.0, 32.0, 2.0),
                fill(4.0, 4.0, 32.0, 32.0, Color::FILL),
                DrawCommand::PopClip,
            ]),
            // and collapses back to the straight cut
            list(vec![
                fill(0.0, 0.0, 40.0, 40.0, Color::WHITE),
                clip(4.0, 4.0, 32.0, 32.0, 0.0),
                fill(4.0, 4.0, 32.0, 32.0, Color::FILL),
                DrawCommand::PopClip,
            ]),
        ];
        let mut surface = Surface::new(40, 40, 1, Color::CANVAS);
        for frame in frames {
            let oracle = rasterize(&frame, 40, 40, Color::CANVAS);
            surface.frame(frame, &PixelFont, &RawImages::default());
            assert_eq!(
                surface.bitmap().pixels(),
                oracle.pixels(),
                "golden: incremental == full under the curve"
            );
        }
    }

    // MARK: - Liquid glass

    fn size(width: f64, height: f64) -> crate::layout::Size {
        crate::layout::Size { width, height }
    }

    fn box_at(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            origin: Point { x, y },
            size: size(width, height),
        }
    }

    /// A scene of vertical stripes — the pattern a blur flattens and a
    /// lens bends.
    fn stripes(width: usize, height: usize, step: usize) -> DisplayList {
        let mut display = DisplayList::default();
        for column in (0..width).step_by(step) {
            display.push(DrawCommand::FillRect {
                rect: box_at(column as f64, 0.0, (step / 2) as f64, height as f64),
                color: Color::BLACK,
                corner_radius: Corners::ZERO,
            });
        }
        display
    }

    fn luma(pixel: u32) -> f64 {
        let (r, g, b) = (
            (pixel >> 24) & 0xFF,
            (pixel >> 16) & 0xFF,
            (pixel >> 8) & 0xFF,
        );
        0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64
    }

    fn pane(rect: Rect, glass: crate::layout::Glass, radius: f64) -> DrawCommand {
        DrawCommand::Backdrop {
            rect,
            glass: glass.resolve(rect),
            corner_radius: Corners::all(radius),
        }
    }

    #[test]
    fn a_pane_flattens_the_stripes_under_it_and_leaves_the_rest_alone() {
        let mut display = stripes(120, 80, 8);
        display.push(pane(box_at(30.0, 20.0, 60.0, 40.0), Glass::frosted(), 0.0));
        let bitmap = rasterize(&display, 120, 80, Color::WHITE);

        // outside the pane the stripes keep their full contrast
        let outside: Vec<f64> = (0..16)
            .map(|x| luma(bitmap.pixel(x, 4).expect("pixel")))
            .collect();
        let outside_range = outside.iter().cloned().fold(f64::MIN, f64::max)
            - outside.iter().cloned().fold(f64::MAX, f64::min);
        assert!(
            outside_range > 200.0,
            "the raw stripes are black on white: {outside_range}"
        );

        // under it they are one wash
        let inside: Vec<f64> = (40..80)
            .map(|x| luma(bitmap.pixel(x, 40).expect("pixel")))
            .collect();
        let inside_range = inside.iter().cloned().fold(f64::MIN, f64::max)
            - inside.iter().cloned().fold(f64::MAX, f64::min);
        assert!(
            inside_range < outside_range / 4.0,
            "a heavy blur must kill the stripes: {inside_range} vs {outside_range}"
        );
    }

    #[test]
    fn the_lens_magnifies_it_never_pinches() {
        // a scene that is dark up to x=40 and bright after it. The
        // pane's left rim sits in the dark, and the rim samples
        // INWARD: it must show the bright side and come out BRIGHTER.
        // Sampling outward pinches, and a pinch is the loudest tell of
        // a fake lens.
        //
        // The two panes differ ONLY in the amount, so the blur and the
        // rim sharpening are the same on both sides of the assertion.
        let lens = Glass::regular()
            .tint(Color::rgba(0, 0, 0, 0))
            .highlight(Color::WHITE, 0.0, 0.0)
            .saturation(1.0);
        let scene = |glass: Glass| {
            let mut display = DisplayList::default();
            display.push(DrawCommand::FillRect {
                rect: box_at(0.0, 0.0, 40.0, 80.0),
                color: Color::BLACK,
                corner_radius: Corners::ZERO,
            });
            display.push(pane(box_at(30.0, 20.0, 80.0, 40.0), glass, 0.0));
            rasterize(&display, 160, 80, Color::WHITE)
        };
        let still = scene(lens.refraction(24.0, 0.0));
        let bent = scene(lens.refraction(24.0, 20.0));

        let (x, y) = (33, 40);
        assert!(
            luma(bent.pixel(x, y).expect("pixel")) > luma(still.pixel(x, y).expect("pixel")) + 8.0,
            "the rim must pull the bright side in, not push it away"
        );
    }

    #[test]
    fn a_flat_pane_bends_nothing() {
        let scene = |glass: Glass| {
            let mut display = stripes(160, 80, 10);
            display.push(pane(box_at(20.0, 20.0, 120.0, 100.0), glass, 0.0));
            rasterize(&display, 160, 140, Color::WHITE)
        };
        let base = Glass::regular()
            .tint(Color::rgba(0, 0, 0, 0))
            .highlight(Color::WHITE, 0.0, 0.0);
        // the same BAND on both, so the two only disagree about the
        // amount — the band also drives how the blur backs off, and a
        // pane shorter than its band is all rim
        let flat = scene(base.refraction(24.0, 0.0));
        let bent = scene(base.refraction(24.0, 30.0));

        // the centre is more than one band inward from every rim, so
        // both panes must agree there
        assert_eq!(
            flat.pixel(80, 70),
            bent.pixel(80, 70),
            "the face of the pane never bends"
        );
        // and the rim must NOT agree
        let differs = (22..40).any(|x| flat.pixel(x, 70) != bent.pixel(x, 70));
        assert!(differs, "an amount of 30 has to move the rim");
    }

    #[test]
    fn the_rim_lights_along_both_diagonals() {
        // the dual lobe: the edge facing the light and the edge facing
        // directly away both light up; the perpendicular diagonal goes
        // quiet. One lobe alone reads as a shine painted on a corner.
        let mut display = DisplayList::default();
        display.push(DrawCommand::FillRect {
            rect: box_at(0.0, 0.0, 120.0, 120.0),
            color: Color::hex(0x404060),
            corner_radius: Corners::ZERO,
        });
        display.push(pane(
            box_at(20.0, 20.0, 80.0, 80.0),
            Glass::regular()
                .refraction(0.0, 0.0)
                .highlight(Color::WHITE, 6.0, 1.0),
            24.0,
        ));
        let bitmap = rasterize(&display, 120, 120, Color::WHITE);

        // three points at the same depth (about 3px in) on three
        // corners of the arc — the band is 6, so a deeper sample would
        // read no rim at all
        let corner = |x: usize, y: usize| luma(bitmap.pixel(x, y).expect("pixel"));
        let top_left = corner(29, 29);
        let bottom_right = corner(90, 90);
        let top_right = corner(90, 29);
        assert!(
            top_left > top_right + 4.0,
            "the lit diagonal: {top_left} vs {top_right}"
        );
        assert!(
            bottom_right > top_right + 4.0,
            "and its opposite lobe: {bottom_right} vs {top_right}"
        );
    }

    #[test]
    fn a_pane_keeps_its_own_corner() {
        let mut display = DisplayList::default();
        display.push(DrawCommand::FillRect {
            rect: box_at(0.0, 0.0, 80.0, 80.0),
            color: Color::BLACK,
            corner_radius: Corners::ZERO,
        });
        let plain = rasterize(&display, 80, 80, Color::WHITE);
        display.push(pane(box_at(10.0, 10.0, 60.0, 60.0), Glass::regular(), 20.0));
        let rounded = rasterize(&display, 80, 80, Color::WHITE);

        // the box's own corner, outside the arc: the pane never got there
        assert_eq!(
            rounded.pixel(11, 11),
            plain.pixel(11, 11),
            "outside the arc"
        );
        assert_ne!(
            rounded.pixel(40, 40),
            plain.pixel(40, 40),
            "and inside it, glass"
        );
    }

    #[test]
    fn the_touch_lights_add_and_default_to_nothing() {
        let scene = |glass: Glass| {
            let mut display = DisplayList::default();
            display.push(DrawCommand::FillRect {
                rect: box_at(0.0, 0.0, 80.0, 80.0),
                color: Color::hex(0x203040),
                corner_radius: Corners::ZERO,
            });
            display.push(pane(box_at(10.0, 10.0, 60.0, 60.0), glass, 0.0));
            rasterize(&display, 80, 80, Color::WHITE)
        };
        let quiet = scene(Glass::regular());
        let sheened = scene(Glass::regular().sheen(0.25));
        let spotted = scene(Glass::regular().spot(crate::layout::UnitPoint::CENTER, 0.5, 0.5));

        let at = |bitmap: &Bitmap, x: usize, y: usize| luma(bitmap.pixel(x, y).expect("pixel"));
        assert!(
            at(&sheened, 40, 40) > at(&quiet, 40, 40) + 20.0,
            "a sheen adds light"
        );
        assert!(
            at(&spotted, 40, 40) > at(&quiet, 40, 40) + 20.0,
            "and so does the spot"
        );
        // the spot is a POOL: it reaches zero at its radius
        assert_eq!(
            at(&spotted, 12, 12),
            at(&quiet, 12, 12),
            "the corner is outside the pool"
        );
    }

    #[test]
    fn a_pane_repaints_when_the_scene_under_it_moves() {
        // the pane's own command never changes here — what changes is a
        // box behind it. The damage must still cover the pane, because
        // glass reads what is under it.
        let pane_box = box_at(20.0, 20.0, 60.0, 40.0);
        let frame = |mark: Color| {
            let mut display = DisplayList::default();
            display.push(DrawCommand::FillRect {
                rect: box_at(24.0, 24.0, 10.0, 10.0),
                color: mark,
                corner_radius: Corners::ZERO,
            });
            display.push(pane(pane_box, Glass::regular(), 0.0));
            display
        };
        let mut surface = Surface::new(120, 80, 1, Color::WHITE);
        let images = crate::image_engine::RawImages::default();
        surface.frame(frame(Color::BLACK), &PixelFont, &images);
        let damage = surface.frame(frame(Color::hex(0x3B82F6)), &PixelFont, &images);

        assert!(
            !damage.is_empty(),
            "a changed box under glass is not a silent frame"
        );
        let covered = damage
            .iter()
            .any(|rect| rect.0 <= 20 && rect.1 <= 20 && rect.2 >= 80 && rect.3 >= 60);
        assert!(
            covered,
            "the whole pane repaints, not just the box that moved: {damage:?}"
        );
    }

    #[test]
    fn the_material_merges_knob_by_knob() {
        // `.liquid_glass().backdrop_blur(16)` is ONE material: the
        // chain's blur wins and every other knob keeps the tuned value
        let inner = Glass::regular();
        let outer = Glass::regular().blur(16.0);
        let merged = inner.or(outer).resolve(box_at(0.0, 0.0, 100.0, 100.0));
        assert_eq!(merged.blur, 16.0);
        assert_eq!(merged.tint, Glass::TUNED_TINT);
        assert_eq!(merged.saturation, Glass::TUNED_SATURATION);

        // and the one CLOSEST to the view wins the knobs it named
        let pinned = Glass::regular().blur(2.0).or(Glass::regular().blur(16.0));
        assert_eq!(pinned.blur, Some(2.0));
    }

    #[test]
    fn the_blur_floor_is_the_first_level_of_the_pyramid() {
        // every blur below the pyramid's own level 0 renders as level 0:
        // the minimum glass is light glass, never clear glass
        assert_eq!(crate::glass::level_for(0.0), 0.0);
        assert_eq!(crate::glass::level_for(crate::glass::SIGMA_L0), 0.0);
        assert_eq!(crate::glass::level_for(crate::glass::SIGMA_L0 * 2.0), 1.0);
        // and it never climbs past the top of the pyramid
        assert_eq!(
            crate::glass::level_for(10_000.0),
            crate::glass::MAX_LEVEL as f64
        );
    }

    /// A translucent ground holds the canvas ALREADY multiplied by its
    /// alpha. The blend reads its destination as premultiplied, so a
    /// ground stored straight would reach the compositor at full
    /// strength — a window asked to be faint would come out solid.
    #[test]
    fn a_translucent_ground_holds_the_canvas_premultiplied() {
        let bitmap = Bitmap::translucent(2, 2, Color::rgba(200, 100, 50, 128));
        assert!(
            bitmap
                .pixels()
                .iter()
                .all(|pixel| pixel.to_be_bytes() == [100, 50, 25, 128]),
            "every pixel is the canvas times its own alpha"
        );
    }

    /// A paint over a translucent ground adds its alpha to the ground's
    /// and stays premultiplied: half white over half black is 128 grey
    /// at three quarters — the bytes a compositor shows as 67 % white
    /// over 25 % of what is behind the window.
    #[test]
    fn a_fill_over_a_translucent_ground_stays_premultiplied() {
        let display = list(vec![fill(
            0.0,
            0.0,
            2.0,
            2.0,
            Color::rgba(255, 255, 255, 128),
        )]);
        let bitmap = rasterize_translucent(
            &display,
            4,
            2,
            1,
            Color::rgba(0, 0, 0, 128),
            &PixelFont,
            &RawImages::default(),
        );
        assert_eq!(
            bitmap.pixels()[0].to_be_bytes(),
            [128, 128, 128, 192],
            "under the fill"
        );
        assert_eq!(
            bitmap.pixels()[3].to_be_bytes(),
            [0, 0, 0, 128],
            "beside it, the ground alone"
        );
    }

    /// Where the canvas is solid the two grounds are one: a window that
    /// asked for a blur and got none paints what an opaque window paints.
    #[test]
    fn a_solid_canvas_is_the_same_bitmap_on_either_ground() {
        for frame in hover_frames() {
            let opaque = rasterize(&frame, 120, 80, Color::CANVAS);
            let translucent = rasterize_translucent(
                &frame,
                120,
                80,
                1,
                Color::CANVAS,
                &PixelFont,
                &RawImages::default(),
            );
            assert_eq!(opaque.pixels(), translucent.pixels());
        }
    }

    /// The retained surface clears its damage to the SAME premultiplied
    /// ground it was born with: every incremental frame is the one-shot
    /// translucent raster, byte for byte.
    #[test]
    fn a_translucent_surface_matches_the_full_repaint_byte_for_byte() {
        let canvas = Color::rgba(16, 16, 20, 153);
        let mut surface = Surface::translucent(120, 80, 1, canvas);
        for frame in hover_frames() {
            let oracle = rasterize_translucent(
                &frame,
                120,
                80,
                1,
                canvas,
                &PixelFont,
                &RawImages::default(),
            );
            surface.frame(frame, &PixelFont, &RawImages::default());
            assert_eq!(surface.bitmap().pixels(), oracle.pixels());
        }
    }

    fn knockout(x: f64, y: f64, w: f64, h: f64, opacity: f64) -> DrawCommand {
        DrawCommand::Knockout {
            rect: Rect {
                origin: Point { x, y },
                size: Size {
                    width: w,
                    height: h,
                },
            },
            corner_radius: Corners::ZERO,
            opacity,
        }
    }

    /// Over a solid canvas a knockout IS the canvas painted in its shape:
    /// the scene under it is gone, the scene beside it is whole, and the
    /// bytes are those of the fill a GPU tier lowers the command to.
    #[test]
    fn a_knockout_over_a_solid_canvas_is_the_canvas_painted_there() {
        let red = Color::rgb(200, 30, 30);
        let scene = |middle: DrawCommand| list(vec![fill(0.0, 0.0, 8.0, 4.0, red), middle]);
        let knocked = rasterize(
            &scene(knockout(2.0, 0.0, 4.0, 4.0, 1.0)),
            8,
            4,
            Color::CANVAS,
        );
        assert_eq!(
            knocked.pixel(3, 1),
            Some(pack(Color::CANVAS)),
            "inside, the canvas again"
        );
        assert_eq!(
            knocked.pixel(0, 1),
            Some(pack(red)),
            "beside it, the scene whole"
        );
        let filled = rasterize(
            &scene(fill(2.0, 0.0, 4.0, 4.0, Color::CANVAS)),
            8,
            4,
            Color::CANVAS,
        );
        assert_eq!(knocked.pixels(), filled.pixels());
        // at half strength it is the canvas at half alpha, as a fade leaves it
        let half = rasterize(
            &scene(knockout(2.0, 0.0, 4.0, 4.0, 0.5)),
            8,
            4,
            Color::CANVAS,
        );
        let veil = rasterize(
            &scene(fill(
                2.0,
                0.0,
                4.0,
                4.0,
                Color {
                    a: 128,
                    ..Color::CANVAS
                },
            )),
            8,
            4,
            Color::CANVAS,
        );
        assert_eq!(half.pixels(), veil.pixels());
    }

    /// Over a clear ground a knockout paints nothing: it takes away. What
    /// was there, the canvas of the window included, leaves the shape
    /// clear, and the paint that follows is exactly as solid as it names.
    #[test]
    fn a_knockout_over_a_clear_ground_leaves_the_shape_clear() {
        let canvas = Color::rgba(16, 16, 20, 153);
        let veil = Color::rgba(255, 255, 255, 128);
        let blue = Color::rgba(0, 0, 255, 128);
        let paint = |commands: Vec<DrawCommand>| {
            rasterize_translucent(
                &list(commands),
                8,
                4,
                1,
                canvas,
                &PixelFont,
                &RawImages::default(),
            )
        };
        let taken = paint(vec![
            fill(0.0, 0.0, 8.0, 4.0, veil),
            knockout(2.0, 0.0, 4.0, 4.0, 1.0),
        ]);
        assert_eq!(
            taken.pixel(3, 1),
            Some(0),
            "nothing left: what is behind the window shows whole"
        );
        assert_ne!(taken.pixel(0, 1), Some(0), "beside it the scene stands");

        // a veil inside a veil over the canvas: three alphas added up…
        let over = paint(vec![
            fill(0.0, 0.0, 8.0, 4.0, veil),
            fill(2.0, 0.0, 4.0, 4.0, blue),
        ]);
        let stacked = over.pixel(3, 1).unwrap() & 0xFF;
        assert!(
            stacked > 220,
            "source-over is nearly solid two veils in: {stacked}"
        );
        // …and one alpha when the inner one replaces
        let replaced = paint(vec![
            fill(0.0, 0.0, 8.0, 4.0, veil),
            knockout(2.0, 0.0, 4.0, 4.0, 1.0),
            fill(2.0, 0.0, 4.0, 4.0, blue),
        ]);
        assert_eq!(
            replaced.pixel(3, 1).unwrap().to_be_bytes(),
            [0, 0, 128, 128],
            "blue at its own half"
        );
    }

    /// An island over nothing has no canvas of its own behind its paint,
    /// like a translucent window: a knockout there leaves the shape clear
    /// and paints no ground.
    #[test]
    fn a_knockout_on_an_island_leaves_it_clear() {
        let island = rasterize(
            &list(vec![
                fill(0.0, 0.0, 8.0, 4.0, Color::WHITE),
                knockout(2.0, 0.0, 4.0, 4.0, 1.0),
            ]),
            8,
            4,
            Color::rgba(0, 0, 0, 0),
        );
        assert_eq!(island.pixel(3, 1), Some(0));
        assert_eq!(island.pixel(0, 1), Some(pack(Color::WHITE)));
    }

    /// A knockout follows the curve of its shape and the curve of the clip
    /// it is under, as a fill does: the retained surface replays it in a
    /// damaged rect and lands on the one-shot raster, on either ground.
    #[test]
    fn a_surface_replays_a_knockout_byte_for_byte() {
        let round = Corners {
            top_left: 6.0,
            top_right: 2.0,
            bottom_right: 6.0,
            bottom_left: 0.0,
        };
        let frame = |veil: Color| {
            list(vec![
                fill(0.0, 0.0, 120.0, 80.0, Color::rgba(30, 60, 200, 200)),
                DrawCommand::PushClip {
                    rect: Rect {
                        origin: Point { x: 10.0, y: 10.0 },
                        size: Size {
                            width: 90.0,
                            height: 60.0,
                        },
                    },
                    corner_radius: Corners {
                        top_left: 8.0,
                        top_right: 8.0,
                        bottom_right: 8.0,
                        bottom_left: 8.0,
                    },
                },
                DrawCommand::Knockout {
                    rect: Rect {
                        origin: Point { x: 4.0, y: 20.0 },
                        size: Size {
                            width: 70.0,
                            height: 40.0,
                        },
                    },
                    corner_radius: round,
                    opacity: 0.8,
                },
                fill(4.0, 20.0, 70.0, 40.0, veil),
                DrawCommand::PopClip,
            ])
        };
        let frames = [
            frame(Color::rgba(255, 255, 255, 60)),
            frame(Color::rgba(255, 200, 0, 140)),
        ];
        let canvas = Color::rgba(16, 16, 20, 153);
        let mut clear = Surface::translucent(120, 80, 1, canvas);
        let mut solid = Surface::new(120, 80, 1, Color::CANVAS);
        for frame in frames {
            let oracle = rasterize_translucent(
                &frame,
                120,
                80,
                1,
                canvas,
                &PixelFont,
                &RawImages::default(),
            );
            clear.frame(frame.clone(), &PixelFont, &RawImages::default());
            assert_eq!(
                clear.bitmap().pixels(),
                oracle.pixels(),
                "over a clear ground"
            );
            let oracle = rasterize(&frame, 120, 80, Color::CANVAS);
            solid.frame(frame, &PixelFont, &RawImages::default());
            assert_eq!(
                solid.bitmap().pixels(),
                oracle.pixels(),
                "over a solid canvas"
            );
        }
    }

    /// A pane that shares reads the scene the pane around it read. The
    /// outer pane here is tinted solid red; a clear pane inside it that
    /// reads the scene as it stands is red through and through, and the
    /// same pane sharing is the stripes it would have shown alone.
    #[test]
    fn a_pane_that_shares_reads_the_scene_the_pane_around_it_read() {
        let outer = box_at(10.0, 10.0, 100.0, 60.0);
        let inner = box_at(30.0, 25.0, 60.0, 30.0);
        let red = Glass::frosted().tint(Color::rgb(220, 20, 20));
        let clear = Glass::frosted().tint(Color::rgba(0, 0, 0, 0));
        let scene = |shares: bool| {
            let mut display = stripes(120, 80, 8);
            display.push(pane(outer, red, 0.0));
            display.push(DrawCommand::Backdrop {
                rect: inner,
                glass: crate::layout::GlassPaint {
                    shares,
                    ..clear.resolve(inner)
                },
                corner_radius: Corners::ZERO,
            });
            rasterize(&display, 120, 80, Color::WHITE)
        };
        let red_of = |bitmap: &Bitmap, x: usize, y: usize| {
            let [r, g, _, _] = bitmap.pixel(x, y).expect("pixel").to_be_bytes();
            r as i32 - g as i32
        };
        let (stacked, shared) = (scene(false), scene(true));
        assert!(
            red_of(&stacked, 60, 40) > 150,
            "read as it stands, the inner pane is the red one blurred"
        );
        assert!(
            red_of(&shared, 60, 40).abs() < 12,
            "sharing, it is the grey the stripes blur to"
        );
        // beside the inner pane the outer one is as red either way
        assert_eq!(stacked.pixel(15, 15), shared.pixel(15, 15));

        // and it is the pane the inner one would have been with no pane around it
        let mut alone = stripes(120, 80, 8);
        alone.push(pane(inner, clear, 0.0));
        let alone = rasterize(&alone, 120, 80, Color::WHITE);
        assert_eq!(shared.pixel(60, 40), alone.pixel(60, 40));
    }

    /// A pane with no pane before it has no capture to share: it reads
    /// the scene as it stands, like any pane.
    #[test]
    fn a_pane_with_no_capture_to_share_reads_the_scene_as_it_stands() {
        let rect = box_at(30.0, 20.0, 60.0, 40.0);
        let scene = |shares: bool| {
            let mut display = stripes(120, 80, 8);
            display.push(DrawCommand::Backdrop {
                rect,
                glass: crate::layout::GlassPaint {
                    shares,
                    ..Glass::frosted().resolve(rect)
                },
                corner_radius: Corners::ZERO,
            });
            rasterize(&display, 120, 80, Color::WHITE)
        };
        assert_eq!(scene(true).pixels(), scene(false).pixels());
    }

    /// Over a ground that is not solid a pane takes the PLACE of what it
    /// covers: its pixel is the tint over the blurred ground, with the
    /// alpha that makes, and not a grain more. Laid over the ground
    /// instead, the pane would add its alpha to the ground's a second
    /// time and let the sharp scene show through what was left.
    #[test]
    fn a_pane_over_a_clear_ground_takes_its_place() {
        let canvas = Color::rgba(16, 16, 20, 153);
        let rect = box_at(20.0, 20.0, 80.0, 40.0);
        let mut display = DisplayList::default();
        display.push(pane(
            rect,
            Glass::frosted().tint(Color::rgba(255, 255, 255, 51)),
            0.0,
        ));
        let bitmap = rasterize_translucent(
            &display,
            120,
            80,
            1,
            canvas,
            &PixelFont,
            &RawImages::default(),
        );
        let [r, _, _, alpha] = bitmap.pixel(60, 40).expect("pixel").to_be_bytes();
        // 51 over 153: 51 + 153 × 204 / 255 = 173, a step either way
        assert!(
            (172..=175).contains(&alpha),
            "the tint over the ground, once: {alpha}"
        );
        // and the colour is the premultiplied tint over the premultiplied
        // ground, 51 + 10 × 0.8, with the material's own lift on top
        assert!(
            (55..=68).contains(&r),
            "white at a fifth over the dark ground: {r}"
        );
        assert_eq!(
            bitmap.pixel(5, 5).expect("pixel").to_be_bytes()[3],
            153,
            "the ground beside it"
        );
    }
}
