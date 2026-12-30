//! The platform-neutral half of every GPU present: the wire structs,
//! the shelf atlas, the batching and the display-list walk — shared
//! word for word by the gl and vulkan tiers (the same halves the mac
//! and windows shells keep deliberately identical across crates; one
//! crate shares them outright).
//!
//! The LAW carries over: every policy decision — snapping, radius
//! clamps, stroke thickness, shadow reach, the clip stack — resolves
//! here on the CPU in f64. The tiers below are pure evaluators.
//!
//! The one seam a tier must fill is [`AtlasGround`]: where tiles land
//! (a GL texture, a vulkan image) — the walk neither knows nor cares.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::image_engine::{
    ImageEngine, ImageRaster, ImageSource, PixelFormat, premultiplied_pixels, raster_source,
};
use crate::layout::{Color, Corners, DisplayList, DrawCommand, ImagePlacement, Rect};
use crate::angle::QuarterTurn;
use crate::raster::{baseline_row, physical_extent, sprite_texels, turned_corner};
use crate::glyph::{Glyph, Ink, TextGlyphs, WeakInk};
use crate::text_engine::{FontKey, FontSpec, TextEngine};

/// The run atlas: text tiles append into one shared texture. Runs wider
/// than a chunk split into seamless chunks (texel reads are 1:1, a seam
/// cannot show). Overflow drains the in-flight frames, resets the whole
/// atlas and re-inserts the current frame — a copying collector, not a
/// per-tile free list.
pub const ATLAS_CHUNK_WIDTH: u32 = 1024;
pub const ATLAS_INITIAL_SIZE: u32 = 1024;
pub const ATLAS_MAX_SIZE: u32 = 4096;

// MARK: - The wire format shared with both tiers' shaders

/// One rect primitive: fill, stroke ring or shadow, selected by
/// `params[2]`. Everything is snapped device pixels resolved on the CPU
/// in f64 — the shader is a pure coverage evaluator.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)] // written whole, read by the GPU — never field by field
pub struct RectInstance {
    pub rect: [f32; 4],   // x0, y0, x1, y1 (the shadow ships EXPANDED)
    pub clip: [f32; 4],   // the snapped clip-stack top
    pub params: [f32; 4], // aspect (the ellipse only), thickness/reach/first, kind, expansion/second
    pub color: [u8; 4],   // straight RGBA (a normalized attribute)
    /// A gradient's second half rides here: the far color plus one
    /// point (centre for the rings, end for the line).
    pub pad: [u8; 12],
    /// The four corners, clockwise from the top left, CLAMPED in
    /// device px — the shader only picks the one its quadrant owns.
    pub radii: [f32; 4],
}

/// The deepest level of the blur pyramid — four levels in all,
/// mirroring `crate::glass::MAX_LEVEL`.
pub const GLASS_MAX_LEVEL: u32 = 3;

/// One pane of liquid glass. Everything is snapped device pixels
/// resolved on the CPU in f64, like every other instance here — the
/// shader only evaluates the material.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)] // written whole, read by the GPU — never field by field
pub struct GlassInstance {
    pub rect: [f32; 4],   // x0, y0, x1, y1
    pub clip: [f32; 4],   // the snapped clip-stack top
    pub radii: [f32; 4],  // the four corners, clamped
    pub lens: [f32; 4],   // blur, refraction band, amount, chromatic
    pub finish: [f32; 4], // highlight band, intensity, saturation, brightness
    pub touch: [f32; 4],  // sheen, spot x, spot y, spot radius
    pub tint: [u8; 4],    // straight RGBA (a normalized attribute)
    pub highlight: [u8; 4],
    pub spot_alpha: f32,
    pub opacity: f32, // how much of the pane lands over the scene
}

const _: () = {
    assert!(std::mem::size_of::<GlassInstance>() == 112);
    assert!(std::mem::offset_of!(GlassInstance, rect) == 0);
    assert!(std::mem::offset_of!(GlassInstance, clip) == 16);
    assert!(std::mem::offset_of!(GlassInstance, radii) == 32);
    assert!(std::mem::offset_of!(GlassInstance, lens) == 48);
    assert!(std::mem::offset_of!(GlassInstance, finish) == 64);
    assert!(std::mem::offset_of!(GlassInstance, touch) == 80);
    assert!(std::mem::offset_of!(GlassInstance, tint) == 96);
    assert!(std::mem::offset_of!(GlassInstance, highlight) == 100);
    assert!(std::mem::offset_of!(GlassInstance, spot_alpha) == 104);
    assert!(std::mem::offset_of!(GlassInstance, opacity) == 108);
};

/// One text run (or chunk of one): a rectangle of atlas texels copied
/// 1:1 to the destination — texel fetch, no sampler, exact bytes.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)] // written whole, read by the GPU — never field by field
pub struct SpriteInstance {
    pub dest: [f32; 4], // x0, y0, x1, y1 in device px
    pub tex: [f32; 4],  // atlas texel origin + the same extent
    pub clip: [f32; 4],
    /// What the texels are multiplied by, straight, each from 0 to 1: a
    /// glyph's colour over its white mask, white for every picture. The
    /// alpha rounds to a byte before the clip takes its share.
    pub tint: [f32; 4],
}

/// The tint that leaves a picture as it is.
const PLAIN: [f32; 4] = [1.0; 4];

/// One picture under an affine map ([`DrawCommand::Sprite`]): the texels
/// of `tex` laid onto device pixels by `axes` from `origin`. The fragment
/// maps its pixel's centre back to a texel and takes the bilinear sample
/// there, the four texels summed premultiplied and those outside `tex`
/// clear — so the turned edge fades over one texel — and scales the sum
/// by the opacity. The quad is the texel box one texel wider all round,
/// mapped; the clip cuts per pixel, since a turned quad has no upright
/// edges to clamp.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)] // written whole, read by the GPU — never field by field
pub struct TurnedInstance {
    /// Device px per texel: the texel x axis `(a, b)`, then the y axis `(c, d)`.
    pub axes: [f32; 4],
    /// Device px of the corner of texel `(tex.x, tex.y)`, the opacity, and
    /// nothing.
    pub origin: [f32; 4],
    /// The picture's texel box in its texture: x0, y0, x1, y1.
    pub tex: [f32; 4],
    pub clip: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<TurnedInstance>() == 64);
    assert!(std::mem::offset_of!(TurnedInstance, axes) == 0);
    assert!(std::mem::offset_of!(TurnedInstance, origin) == 16);
    assert!(std::mem::offset_of!(TurnedInstance, tex) == 32);
    assert!(std::mem::offset_of!(TurnedInstance, clip) == 48);
};

const _: () = {
    assert!(std::mem::size_of::<RectInstance>() == 80);
    assert!(std::mem::offset_of!(RectInstance, rect) == 0);
    assert!(std::mem::offset_of!(RectInstance, clip) == 16);
    assert!(std::mem::offset_of!(RectInstance, params) == 32);
    assert!(std::mem::offset_of!(RectInstance, color) == 48);
    assert!(std::mem::offset_of!(RectInstance, pad) == 52);
    assert!(std::mem::offset_of!(RectInstance, radii) == 64);
    assert!(std::mem::size_of::<SpriteInstance>() == 64);
    assert!(std::mem::offset_of!(SpriteInstance, dest) == 0);
    assert!(std::mem::offset_of!(SpriteInstance, tex) == 16);
    assert!(std::mem::offset_of!(SpriteInstance, clip) == 32);
    assert!(std::mem::offset_of!(SpriteInstance, tint) == 48);
};

// MARK: - The walk vocabulary (all policy in f64)

/// A snapped box in device pixels, `[x0, y0, x1, y1)` — the same tuple
/// the Surface uses for damage and clips.
pub type Box4 = (i64, i64, i64, i64);

/// How far a line's raster can reach right and down from its origin, in
/// device pixels — a bound, never a measure. Two font sizes of advance
/// for each BYTE of the text, plus its tracking, is wider than any face
/// sets a character (a byte count is never below the character count),
/// and sixteen sizes is taller than any line. A line that ends nearer
/// than this to a clip's near side is resolved and tested exactly.
fn line_reach(text: &str, font: &crate::text_engine::FontSpec, factor: f64) -> (i64, i64) {
    let size = font.size.max(1.0);
    let bytes = text.len().max(1) as f64;
    let width = bytes * (2.0 * size + font.tracking.max(0.0)) + 2.0 * size;
    let height = (16.0 * size).max(64.0);
    ((width * factor).ceil() as i64, (height * factor).ceil() as i64)
}

pub fn box_intersect(a: Box4, b: Box4) -> Option<Box4> {
    let rect = (a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3));
    (rect.0 < rect.2 && rect.1 < rect.3).then_some(rect)
}

/// The mirror of `snap(scale_rect(rect, factor))` — scale origin and
/// size separately, then round each edge on its own. The operation order
/// matters: it is what makes neighbors close without a seam, and parity
/// is byte-level.
pub fn snap_scaled(rect: Rect, factor: f64) -> Box4 {
    let sx = rect.origin.x * factor;
    let sy = rect.origin.y * factor;
    let sw = rect.size.width * factor;
    let sh = rect.size.height * factor;
    (
        sx.round() as i64,
        sy.round() as i64,
        (sx + sw).round() as i64,
        (sy + sh).round() as i64,
    )
}

/// The CPU's radius clamp, verbatim — the same `Corners::clamped` the
/// raster runs, against the SNAPPED extent.
pub fn corner_clamp(scaled: Corners, snapped: Box4) -> Corners {
    scaled.clamped((snapped.2 - snapped.0) as f64, (snapped.3 - snapped.1) as f64)
}

/// The four corners as a shader reads them, clockwise from the top
/// left — the ONE place the field order is spoken.
pub fn wire_radii(radii: Corners) -> [f32; 4] {
    [
        radii.top_left as f32,
        radii.top_right as f32,
        radii.bottom_right as f32,
        radii.bottom_left as f32,
    ]
}

/// The curve a run is cut by, as the shaders see it — ONE per draw
/// run, bound as 32 bytes of per-run constants, never per instance.
/// Four zero radii are the straight rectangle every clip has been
/// until now — and multiplying coverage by 1.0 is exact.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct RoundClip {
    /// The rounded clip's OWN snapped box in device px — the cut can
    /// be smaller without the corner moving.
    pub box4: [f32; 4],
    /// The four corners. They fit the second 16-byte register the
    /// constant block was already padding out to, so the cut carries
    /// four for the price of one.
    pub radii: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<RoundClip>() == 32);
    assert!(std::mem::offset_of!(RoundClip, box4) == 0);
    assert!(std::mem::offset_of!(RoundClip, radii) == 16);
};

/// Slot zero of every frame — the cut that never bends.
pub const NO_ROUND: RoundClip = RoundClip { box4: [0.0; 4], radii: [0.0; 4] };

pub const KIND_FILL: f32 = 0.0;
pub const KIND_STROKE: f32 = 1.0;
pub const KIND_SHADOW: f32 = 2.0;
pub const KIND_RADIAL: f32 = 3.0;
pub const KIND_LINEAR: f32 = 4.0;
/// The elliptical rings: the ASPECT rides params.x (the corner slot),
/// start and end radii stay in params.y/.w.
pub const KIND_ELLIPTIC: f32 = 5.0;
/// The Gaussian shadow of a box: whether it is inset rides params.x, its
/// deviation params.y, and the instance right after it, which draws no
/// pixel, carries the shape that casts it (`params`) and the box it is cut
/// by (`rect`, `radii`).
pub const KIND_BOX_SHADOW: f32 = 6.0;

// MARK: - The ground seam (what a tier must offer the atlas)

/// Where tiles physically land. The walk keeps every allocation
/// decision; the ground only moves bytes and mints handles.
pub trait AtlasGround {
    /// Import a completed native image. The returned handle owns the resource
    /// through its in-flight present. Native frames do not enter the atlas cache.
    fn import_native(&mut self, _source: &ImageSource) -> Option<u64> { None }

    /// A texture of its own for one feed, sized to the PICTURE and
    /// sampled LINEAR, whose bytes `update_live` replaces in place —
    /// never a shelf, never a dedicated texture, never the collector's
    /// business. `None` = this tier cannot, and the feed paints nothing.
    fn make_live(&mut self, _w: u32, _h: u32, _format: PixelFormat) -> Option<u64> {
        None
    }
    /// The whole picture's bytes replaced — `w`×`h`, the texture's own
    /// size — ordered after every frame still sampling the texture.
    /// `pitch_px` is the row length in pixels, as for `upload_shared`.
    /// `false` = the tier could not take the bytes this walk (a staging
    /// arena with no room); the walk keeps the old generation and asks
    /// again on the retry.
    fn update_live(&mut self, _id: u64, _w: u32, _h: u32, _bytes: &[u8], _pitch_px: u32) -> bool {
        false
    }
    fn drop_live(&mut self, _id: u64) {}

    /// Can this tier take feed bytes laid out as `format` and convert them
    /// in its shader? `false` = the walk converts them to RGBA first.
    fn converts(&self, format: PixelFormat) -> bool {
        format == PixelFormat::Rgba8
    }

    /// The shared texture exists at `size`×`size` (create if absent).
    fn ensure_shared(&mut self, size: u32) -> bool;
    /// One tile of straight-RGBA rows into virgin shared space.
    /// `pitch_px` is the source raster's row length in PIXELS, and
    /// `bytes` starts at the tile's first texel and runs to the end of
    /// the raster — the rows after the first are `pitch_px` apart.
    fn upload_shared(&mut self, x: u32, y: u32, w: u32, h: u32, bytes: &[u8], pitch_px: u32);
    /// Drops the shared texture (the copying collector's reset).
    fn drop_shared(&mut self);
    /// A whole texture of its own for an image too big to shelf.
    fn make_dedicated(&mut self, w: u32, h: u32, bytes: &[u8], pitch_px: u32) -> Option<u64>;
    fn drop_dedicated(&mut self, id: u64);

    /// The tier's door for worlds. `None` = this tier draws no world
    /// itself, and the oracle's picture rides the live road.
    #[cfg(feature = "3d")]
    fn world(&mut self) -> Option<&mut dyn super::world::WorldGround> {
        None
    }

    /// Can this tier's sprite shader place a picture BETWEEN pixels
    /// ([`ImagePlacement::Subpixel`])? Such a picture then arrives as
    /// sprites whose `dest` keeps the fraction (`tex` is the picture's
    /// one whole tile, never a chunk), and the shader shares each pixel
    /// among the four texels over it in premultiplied colour, reading
    /// nothing outside `tex` — the CPU raster's `composite_subpixel`.
    /// A whole-pixel `dest` is the one-for-one read it always was.
    /// `false` = the walk snaps the origin, as for any other picture.
    fn subpixel(&self) -> bool {
        false
    }

    /// Does this tier's rect shader draw [`KIND_BOX_SHADOW`]? `false` = the
    /// walk lays a halo in its place.
    fn box_shadows(&self) -> bool {
        false
    }
}

// MARK: - The run atlas (text tiles, append-only shelves)

/// One rectangle of atlas texels.
#[derive(Clone, Copy)]
pub struct Tile {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

struct Shelf {
    y: u32,
    height: u32,
    cursor: u32,
}

/// A shelf takes a tile down to two thirds of its own height, and a
/// new shelf opens a quarter taller than the tile that opens it. One
/// shelf per exact height was the Atrium floor's overflow: hundreds of
/// painted paths of nearly as many heights at scale 2 wanted 6209 rows
/// of the 4096 the atlas has, and the same tiles pack in a third of it.
/// The rows under a short tile are the price.
fn shelf_takes(shelf: u32, tile: u32) -> bool {
    shelf >= tile && shelf - tile <= tile / 2
}

/// Append-only shelf packing: a tile lands on the lowest shelf that
/// takes it with room, or opens a shelf below. There is no per-tile
/// free list — reclamation is the atlas RESET (drain, clear, re-insert
/// the live frame), a copying collector in one move.
pub struct ShelfPacker {
    width: u32,
    height: u32,
    shelves: Vec<Shelf>,
    pub next_y: u32,
}

impl ShelfPacker {
    pub fn new(width: u32, height: u32) -> ShelfPacker {
        ShelfPacker { width, height, shelves: Vec::new(), next_y: 0 }
    }

    pub fn place(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        if width > self.width || height == 0 || width == 0 {
            return None;
        }
        // the lowest taker, so a tall shelf keeps its rows for tall tiles
        let mut best: Option<usize> = None;
        for (index, shelf) in self.shelves.iter().enumerate() {
            if shelf_takes(shelf.height, height)
                && shelf.cursor + width <= self.width
                && best.is_none_or(|found| self.shelves[found].height > shelf.height)
            {
                best = Some(index);
            }
        }
        if let Some(index) = best {
            let shelf = &mut self.shelves[index];
            let x = shelf.cursor;
            shelf.cursor += width;
            return Some((x, shelf.y));
        }
        let room = self.height - self.next_y;
        if height <= room {
            let y = self.next_y;
            let tall = (height + height / 4).min(room);
            self.next_y += tall;
            self.shelves.push(Shelf { y, height: tall, cursor: width });
            return Some((0, y));
        }
        None
    }

    pub fn reset(&mut self) {
        self.shelves.clear();
        self.next_y = 0;
    }

    /// The bands the shelves stand on, by their top row.
    fn shelf_ys(&self) -> impl Iterator<Item = u32> + '_ {
        self.shelves.iter().map(|shelf| shelf.y)
    }

    /// The shelf a tile row lies on, by its top row.
    fn shelf_y_of(&self, tile_y: u32) -> Option<u32> {
        self.shelves
            .iter()
            .find(|shelf| shelf.y <= tile_y && tile_y < shelf.y + shelf.height)
            .map(|shelf| shelf.y)
    }

    /// Opens the named shelves for new tiles again: the row stays its
    /// height, its cursor goes back to the left edge.
    fn free_shelves(&mut self, freed: &[u32]) {
        for shelf in &mut self.shelves {
            if freed.contains(&shelf.y) {
                shelf.cursor = 0;
            }
        }
    }
}

/// How many walks a tile is kept once nobody reads it. The frames in
/// flight read tiles a few walks old at most (three drawables, a retry
/// or two): a shelf no walk read for this many is one no drawable still
/// samples, so it is given back with no drain.
pub const ATLAS_KEEP_WALKS: u64 = 8;

/// The atlas is full — the caller drains the in-flight frames, resets
/// (growing once to the cap) and walks the frame again.
#[derive(Debug)]
pub struct AtlasFull;

/// What a moving big draw's live slot is hashed with, apart from every
/// other slot's identity.
const MOVING_SLOT_TAG: u64 = 0x626e_795f_6d6f_7665; // "bny_move"
/// The straight twin of a premultiplied picture keeps a cache slot of its
/// own: the same identity holds two readings of the bytes.
const STRAIGHT_TAG: u64 = 0x626e_795f_7374_7261; // "bny_stra"

/// One line of text, shaped: what its glyphs are and where they stand. Its
/// colour is in the key only by its shade ([`TextEngine::shade`]), so a
/// line that fades or changes colour is not shaped again; its glyphs hold
/// the ink the atlas keeps the tiles of.
pub struct RunEntry {
    font: FontKey,
    shade: u32,
    scale: u32,
    content: String,
    /// `None` for an upright line. A turned entry holds its glyphs ALREADY
    /// turned, so it draws as every entry draws.
    turn: Option<QuarterTurn>,
    pub line: Rc<TextGlyphs>,
    /// The upright line's width, height and baseline: what a turned entry
    /// is placed by ([`turned_corner`]).
    pub upright: (usize, usize, usize),
    /// The last walk that read it.
    pub walk: u64,
}

/// One glyph's ink on the shared atlas. The hold is weak: the pixels go
/// with the last line that shows them, their identity stays taken.
pub struct InkEntry {
    _held: WeakInk,
    place: InkPlace,
    walk: u64,
}

enum InkPlace {
    Shelf(ImageEntry),
    /// Too tall for a shelf: a picture like any other, with a texture of
    /// its own.
    Own(ImageSource),
}

/// The picture key of a glyph with a texture of its own.
fn ink_key() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut hasher = motor::hash::FxHasher::default();
    hasher.write_u64(INK_TAG);
    hasher.write_u64(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    hasher.finish()
}

const INK_TAG: u64 = 0x696e_6b5f_6f77_6e00;

/// Lines kept past which those no recent walk read go.
const LINES_KEPT: usize = 256;

fn packed_color(color: Color) -> u32 {
    ((color.r as u32) << 24) | ((color.g as u32) << 16) | ((color.b as u32) << 8) | color.a as u32
}

/// The lookup hash — computed WITHOUT allocating (typing must never pay
/// a String per warm frame); collisions resolve by comparing the entry.
fn run_hash(font: FontKey, color: u32, scale: u32, content: &str, turn: Option<QuarterTurn>) -> u64 {
    // every text line of every presented frame passes here: the house
    // hash, not SipHash
    let mut hasher = motor::hash::FxHasher::default();
    font.hash(&mut hasher);
    color.hash(&mut hasher);
    scale.hash(&mut hasher);
    content.hash(&mut hasher);
    // only a turned line folds its turn: an upright one hashes as it did
    if let Some(turn) = turn {
        turn.hash(&mut hasher);
    }
    hasher.finish()
}

/// One cached image on the shared atlas: its chunk tiles at one
/// physical size.
pub struct ImageEntry {
    pub tiles: Vec<Tile>,
    /// The last walk that read it.
    pub walk: u64,
}

/// What `resolve_image` hands the frame walk: shared tiles, or one
/// whole dedicated texture.
pub enum ResolvedImage<'a> {
    Tiles(&'a ImageEntry),
    Dedicated(u64, u32, u32),
    /// A feed's own texture, at the PICTURE's size — the destination is
    /// another, and the tier's linear sampler bridges the two.
    Live(u64, u32, u32),
}

/// The shelf ceiling: taller goes dedicated (uniform shelf heights
/// pack well; one tall image would burn a whole shelf band)…
const DEDICATED_HEIGHT: u32 = 256;
/// …and so does anything larger than this area, atlas-budget-wise.
const DEDICATED_AREA: u32 = 512 * 512;
/// Dedicated textures retained before a stale one asks the collector.
/// A frame that reads more keeps them all: the collector can only take
/// a texture no walk needs. A web page shows a dozen big pictures at a
/// time (a landing page's screenshots, the layers a browser flattened),
/// and an image search a hundred, and a frame that needs one more than the
/// cap drains and re-uploads every picture, frame after frame — so the cap
/// leaves room for a few screens of them…
const DEDICATED_KEEP: usize = 256;
/// …while the ones no walk read for a while go, the longest unread first,
/// once they hold more than this many frames of pixels (or than the ones
/// the frame shows). A picture read at the mipmap level under it holds up
/// to four texels a pixel, so four frames are the screen a scroll turns
/// back to; a page scrolled for minutes keeps no more.
const UNREAD_FRAMES: u64 = 4;
/// The least of them kept, for a small window.
const UNREAD_BYTES: u64 = 16 << 20;
/// Feeds kept warm between frames: a camera or a video is a handful on a
/// screen, never a crowd. A frame that reads more keeps them all.
pub const LIVE_KEEP: usize = 16;
/// Walks a feed may go unread before its texture is given back — a tile
/// that scrolled away, a call that ended. Two seconds of frames.
pub const LIVE_IDLE_WALKS: u64 = 120;
/// A big picture whose identity moved within this many walks is on the
/// move: the walk after a change, and one more for a retry of it.
const SETTLES: u64 = 2;

/// What one draw of a picture too big for a shelf showed, by its place
/// among a walk's big draws.
pub struct BigDraw {
    /// The picture's identity and its physical size.
    picture: (u64, u32, u32),
    /// The walk it last changed.
    moved: u64,
    /// The last walk that drew it.
    read: u64,
}

/// The text-and-image side of the GPU frame: the DATA of one shared
/// atlas, keyed by (font, color, scale, content) and by (source,
/// size). The pixels live wherever the ground put them.
///
/// The append-only INVARIANT: tiles are only ever written into virgin
/// space, so a frame still riding the GPU never sees its texels
/// change. The only operation that reuses space is `reset`, and reset
/// requires the caller to DRAIN in-flight frames first.
pub struct RunAtlas {
    pub size: u32,
    pub packer: ShelfPacker,
    pub entries: HashMap<u64, Vec<RunEntry>>,
    /// The ink of every glyph, by its identity.
    pub inks: motor::hash::FxHashMap<usize, InkEntry>,
    pub images: HashMap<(u64, u32, u32), ImageEntry>,
    /// Images too big for a shelf get a texture of their own. Capped;
    /// overflow rides the same reset the atlas already does — but only
    /// while the map holds a texture the walk in progress did not read.
    /// After a reset the map holds exactly what the walk minted, and a
    /// frame that needs more than the cap keeps every one: asking the
    /// collector again would be a livelock.
    pub dedicated: HashMap<(u64, u32, u32), Dedicated>,
    /// Feeds, by slot: one texture each, sized to the picture, replaced
    /// in place when the generation moves. Outside the collector's reach
    /// — a reset leaves them standing — and retired on idleness instead.
    pub live: HashMap<u64, LiveEntry>,
    /// The walk in progress: `build_frame` opens one per attempt, and
    /// every dedicated read stamps its texture with it.
    pub walk: u64,
    /// The draws of pictures too big for a shelf, by their place among a
    /// walk's big draws: what each showed and the walk it last changed.
    /// A veil, a tint and a size are all in a picture's identity, so a
    /// mark that fades, warms or grows mints a picture a frame — a
    /// texture of its own, and the cap's drain every frame. On the move
    /// such a draw rides a live slot instead; one that holds still keeps
    /// its texture like any other.
    pub big_draws: HashMap<u32, BigDraw>,
    /// How many big draws this walk has made so far.
    big_count: u32,
    /// The collector was last asked for by the big pictures, not by a shelf.
    crowded: bool,
    /// The walk the last reset closed — `fresh` reads the pair.
    pub reset_walk: u64,
    /// The pixels of the largest frame walked: a patch of the window walks
    /// a smaller one, and the window's pictures stay for it.
    largest: u64,
    /// What the ground holds for worlds: targets by slot, meshes,
    /// textures and segments by identity. Outside the collector's reach,
    /// like the feeds, and retired on idleness.
    #[cfg(feature = "3d")]
    pub worlds: super::world::WorldResidency,
}

/// One dedicated texture — the ground's handle, its size — and the
/// last walk that read it: the question the collector is asked before
/// it is called.
pub struct Dedicated {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    /// The walk that made it.
    pub minted: u64,
    pub walk: u64,
}

/// One feed's texture: the ground's handle, the picture's size and
/// layout, the generation the texture holds, and the last walk that
/// read it.
pub struct LiveEntry {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub generation: u64,
    pub walk: u64,
    /// The texture may not hold its generation's bytes: a reset threw
    /// the frame's uploads away (a staging arena that grew), so the next
    /// resolve uploads again whatever the generation says.
    pub stale: bool,
}

impl Default for RunAtlas {
    fn default() -> Self {
        Self::new()
    }
}

impl RunAtlas {
    pub fn new() -> RunAtlas {
        RunAtlas {
            size: ATLAS_INITIAL_SIZE,
            packer: ShelfPacker::new(ATLAS_INITIAL_SIZE, ATLAS_INITIAL_SIZE),
            entries: HashMap::new(),
            inks: motor::hash::FxHashMap::default(),
            images: HashMap::new(),
            dedicated: HashMap::new(),
            live: HashMap::new(),
            walk: 0,
            big_draws: HashMap::new(),
            big_count: 0,
            crowded: false,
            reset_walk: 0,
            largest: 0,
            #[cfg(feature = "3d")]
            worlds: super::world::WorldResidency::default(),
        }
    }

    /// Opens a walk: the stamp every dedicated texture the frame reads
    /// takes. `build_frame` calls it first, on every attempt.
    pub fn begin_walk(&mut self) {
        self.walk = self.walk.wrapping_add(1);
        let walk = self.walk;
        self.big_count = 0;
        self.big_draws.retain(|_, draw| walk.wrapping_sub(draw.read) <= LIVE_IDLE_WALKS);
        #[cfg(feature = "3d")]
        self.worlds.begin_walk(self.walk);
    }

    /// True while a reset would give nothing back: the first walk after
    /// one, on the grown texture, holds only its own tiles. A shelf that
    /// refuses a tile then is the frame's own size, not garbage.
    fn fresh(&self) -> bool {
        self.size == ATLAS_MAX_SIZE && self.walk == self.reset_walk.wrapping_add(1)
    }

    /// Forgets a purged shared texture after in-flight frames have drained.
    pub fn reset_shared(&mut self) {
        self.packer.reset();
        self.inks.clear();
        self.images.clear();
        self.reset_walk = self.walk;
    }

    /// Drops every entry and every shelf. `grow` doubles the texture
    /// (1024 → 2048 → 4096); the ground re-makes it lazily. The caller
    /// MUST have drained in-flight frames — this is the one moment
    /// texel space is reused. The atlas is born small: a window of text
    /// fits in a megapixel, and a texture four times a window's need is
    /// memory the process holds for nothing — the arena counted it.
    pub fn reset(&mut self, ground: &mut dyn AtlasGround, grow: bool) {
        if grow && self.size < ATLAS_MAX_SIZE {
            self.size = (self.size * 2).min(ATLAS_MAX_SIZE);
            ground.drop_shared();
            self.packer = ShelfPacker::new(self.size, self.size);
        }
        self.reset_shared();
        // a big picture stands on no shelf: when the shelves overflowed, one
        // the last walk read stays, and is not uploaded again for text. One
        // minted in the walk given up goes with that walk's uploads
        let walk = self.walk;
        let keeps = !std::mem::take(&mut self.crowded);
        self.dedicated.retain(|_, entry| {
            let kept = keeps && entry.minted != walk && walk.wrapping_sub(entry.walk) <= 1;
            if !kept {
                ground.drop_dedicated(entry.id);
            }
            kept
        });
        // the feeds stay: their textures are their own, written in place
        // and never in virgin space, so a reset has nothing to give back
        // from them — and a camera must not go dark because text
        // overflowed. Their bytes are asked for again: a tier that threw
        // this frame's uploads away with the reset uploads them anew
        for entry in self.live.values_mut() {
            entry.stale = true;
        }
    }

    /// Gives back the feeds no walk read for [`LIVE_IDLE_WALKS`] walks, and
    /// the lines and the big glyphs past their own keep. `build_frame` asks
    /// at the end of every walk.
    pub fn retire_live(&mut self, ground: &mut dyn AtlasGround) {
        let walk = self.walk;
        let recent = |read: u64| walk.wrapping_sub(read) <= ATLAS_KEEP_WALKS;
        if self.entries.len() > LINES_KEPT {
            self.entries.retain(|_, bucket| {
                bucket.retain(|entry| recent(entry.walk));
                !bucket.is_empty()
            });
        }
        self.inks.retain(|_, entry| matches!(entry.place, InkPlace::Shelf(_)) || recent(entry.walk));
        self.retire_dedicated(ground);
        let idle: Vec<u64> = self
            .live
            .iter()
            .filter(|(_, entry)| walk.wrapping_sub(entry.walk) > LIVE_IDLE_WALKS)
            .map(|(key, _)| *key)
            .collect();
        for key in idle {
            if let Some(entry) = self.live.remove(&key) {
                ground.drop_live(entry.id);
            }
        }
    }

    /// Gives back the big pictures no walk read for a while, the longest
    /// unread first, past what the frame shows or [`UNREAD_FRAMES`]. No
    /// frame in flight samples one of them.
    fn retire_dedicated(&mut self, ground: &mut dyn AtlasGround) {
        let walk = self.walk;
        let bytes = |entry: &Dedicated| u64::from(entry.width) * u64::from(entry.height) * 4;
        let (mut shown, mut held) = (0, 0);
        for entry in self.dedicated.values() {
            if walk.wrapping_sub(entry.walk) <= ATLAS_KEEP_WALKS {
                shown += bytes(entry);
            } else {
                held += bytes(entry);
            }
        }
        let budget = shown.max(UNREAD_BYTES).max(self.largest * 4 * UNREAD_FRAMES);
        self.keep_unread(ground, held, budget);
    }

    /// The window rests: the big pictures no walk read for a while go, all
    /// of them, and the shapes traced large, which textures hold too. The
    /// caller MUST have drained the frames in flight.
    pub fn rest(&mut self, ground: &mut dyn AtlasGround) {
        self.keep_unread(ground, u64::MAX, 0);
        crate::icon::rest_traces();
    }

    /// The window rests for long, or nobody sees it: the big pictures and
    /// the feeds no walk read since `whole` go, that being the walk of the last frame
    /// painted whole. What a page left behind in fewer walks than
    /// [`ATLAS_KEEP_WALKS`] stays through [`RunAtlas::rest`], for the reader
    /// who comes right back. The caller MUST have drained the frames in
    /// flight.
    pub fn rest_long(&mut self, ground: &mut dyn AtlasGround, whole: u64) {
        let shown = self.walk.wrapping_sub(whole);
        let walk = self.walk;
        self.dedicated.retain(|_, entry| {
            let kept = walk.wrapping_sub(entry.walk) <= shown;
            if !kept {
                ground.drop_dedicated(entry.id);
            }
            kept
        });
        self.live.retain(|_, entry| {
            let kept = walk.wrapping_sub(entry.walk) <= shown;
            if !kept {
                ground.drop_live(entry.id);
            }
            kept
        });
    }

    /// Gives back big pictures no walk read for a while, the longest unread
    /// first, until the `held` bytes of them are `budget` at most.
    fn keep_unread(&mut self, ground: &mut dyn AtlasGround, mut held: u64, budget: u64) {
        if held <= budget {
            return;
        }
        let walk = self.walk;
        let bytes = |entry: &Dedicated| u64::from(entry.width) * u64::from(entry.height) * 4;
        let mut unread: Vec<_> = self
            .dedicated
            .iter()
            .map(|(key, entry)| (walk.wrapping_sub(entry.walk), *key, bytes(entry)))
            .filter(|(age, ..)| *age > ATLAS_KEEP_WALKS)
            .collect();
        unread.sort_unstable_by(|one, other| other.cmp(one));
        for (_, key, bytes) in unread {
            if held <= budget {
                break;
            }
            if let Some(entry) = self.dedicated.remove(&key) {
                ground.drop_dedicated(entry.id);
                held -= bytes;
            }
        }
    }

    /// One texture per feed, sized to the picture: minted on first
    /// sight, its bytes replaced when the generation moved, read as it
    /// is when not. Never the shelves, never the collector — a feed that
    /// paints thirty times a second must never ask the atlas to drain.
    /// `None` = an empty feed, or a tier with no live textures.
    fn resolve_live(
        &mut self,
        ground: &mut dyn AtlasGround,
        key: u64,
        generation: u64,
        size: (u32, u32),
        format: PixelFormat,
        bytes: &[u8],
    ) -> Option<ResolvedImage<'_>> {
        if size.0 == 0 || size.1 == 0 || bytes.len() < format.bytes_for(size) {
            return None;
        }
        // a tier with no shader for the layout gets RGBA, converted here
        // once per generation: an unchanged frame is the texture it was
        if let PixelFormat::I420(yuv) = format
            && !ground.converts(format)
        {
            let walk = self.walk;
            if let Some(entry) = self.live.get_mut(&key)
                && (entry.width, entry.height, entry.format) == (size.0, size.1, PixelFormat::Rgba8)
                && entry.generation == generation
                && !entry.stale
            {
                entry.walk = walk;
                return Some(ResolvedImage::Live(entry.id, entry.width, entry.height));
            }
            let rgba = yuv.to_rgba(bytes, size);
            return self.resolve_live(ground, key, generation, size, PixelFormat::Rgba8, &rgba);
        }
        let walk = self.walk;
        if let Some(entry) = self.live.get_mut(&key) {
            if (entry.width, entry.height, entry.format) == (size.0, size.1, format) {
                if (entry.stale || entry.generation != generation)
                    && ground.update_live(entry.id, size.0, size.1, bytes, size.0)
                {
                    entry.generation = generation;
                    entry.stale = false;
                }
                entry.walk = walk;
                return Some(ResolvedImage::Live(entry.id, entry.width, entry.height));
            }
            // a picture that changed size takes a texture of the new size
            if let Some(stale) = self.live.remove(&key) {
                ground.drop_live(stale.id);
            }
        }
        if self.live.len() >= LIVE_KEEP {
            // the slot nobody read this walk, idle the longest, makes
            // room; a frame that reads more than the cap keeps every one
            let oldest = self
                .live
                .iter()
                .filter(|(_, entry)| entry.walk != walk)
                .min_by_key(|(_, entry)| entry.walk)
                .map(|(key, _)| *key);
            if let Some(gone) = oldest.and_then(|key| self.live.remove(&key)) {
                ground.drop_live(gone.id);
            }
        }
        let id = ground.make_live(size.0, size.1, format)?;
        // a texture that could not take its first bytes shows nothing
        // rather than garbage; the generation stays behind so the retry
        // uploads them
        let stale = !ground.update_live(id, size.0, size.1, bytes, size.0);
        self.live.insert(
            key,
            LiveEntry { id, width: size.0, height: size.1, format, generation, walk, stale },
        );
        Some(ResolvedImage::Live(id, size.0, size.1))
    }

    /// The live slot of this big draw showing `picture` (identity and
    /// size), when what its place in the frame shows moved within
    /// [`SETTLES`] walks; `None` while it holds still, or on first sight.
    /// The slot is the draw's place among this walk's big draws.
    fn moving_big(&mut self, picture: (u64, u32, u32)) -> Option<u64> {
        let place = self.big_count;
        self.big_count += 1;
        let walk = self.walk;
        let draw = self.big_draws.entry(place).or_insert(BigDraw {
            picture,
            moved: walk.wrapping_sub(SETTLES + 1),
            read: walk,
        });
        if draw.picture != picture {
            draw.picture = picture;
            draw.moved = walk;
        }
        draw.read = walk;
        if walk.wrapping_sub(draw.moved) > SETTLES {
            return None;
        }
        let mut hasher = motor::hash::FxHasher::default();
        hasher.write_u64(MOVING_SLOT_TAG);
        hasher.write_u32(place);
        Some(hasher.finish())
    }

    /// The glyphs of one line, turned by `turn` when it is — warm from the
    /// map, or shaped by the engine. `None` means the engine had nothing to
    /// paint (the CPU path skips those too).
    pub fn resolve(
        &mut self,
        slice: &str,
        font: &FontSpec,
        color: Color,
        scale: usize,
        turn: Option<QuarterTurn>,
        engine: &dyn TextEngine,
    ) -> Option<&RunEntry> {
        let key = font.key();
        let shade = engine.shade(color);
        let packed = packed_color(shade);
        let hash = run_hash(key, packed, scale as u32, slice, turn);
        let same = |entry: &RunEntry| {
            entry.font == key
                && entry.shade == packed
                && entry.scale == scale as u32
                && entry.turn == turn
                && entry.content == slice
        };
        let walk = self.walk;
        let bucket = self.entries.entry(hash).or_default();
        let found = match bucket.iter().position(same) {
            Some(found) => found,
            None => {
                let upright = engine.line_glyphs(slice, font, shade, scale)?;
                bucket.push(RunEntry {
                    font: key,
                    shade: packed,
                    scale: scale as u32,
                    content: slice.to_string(),
                    turn,
                    upright: (upright.width, upright.height, upright.baseline),
                    line: turn.map_or_else(|| Rc::clone(&upright), |turn| Rc::new(upright.turned(turn))),
                    walk,
                });
                bucket.len() - 1
            }
        };
        let entry = &mut bucket[found];
        entry.walk = walk;
        Some(entry)
    }

    /// The texels of one glyph's ink: warm from the map, or uploaded.
    pub fn resolve_ink(
        &mut self,
        ground: &mut dyn AtlasGround,
        ink: &Ink,
        images: &dyn ImageEngine,
    ) -> Result<Option<ResolvedImage<'_>>, AtlasFull> {
        let walk = self.walk;
        let identity = ink.identity();
        let (width, height) = ink.size();
        if let Some(entry) = self.inks.get_mut(&identity) {
            entry.walk = walk;
        } else {
            let place = if height as u32 > DEDICATED_HEIGHT && width as u32 <= ATLAS_MAX_SIZE {
                let size = (width as u32, height as u32);
                InkPlace::Own(ImageSource::rgba_shared(ink_key(), size, ink.texels().into()))
            } else {
                let raster = ImageRaster { width, height, rgba: ink.texels() };
                let tiles = self.shelve(ground, &raster, width as u32, height as u32)?;
                InkPlace::Shelf(ImageEntry { tiles, walk })
            };
            self.inks.insert(identity, InkEntry { _held: ink.downgrade(), place, walk });
        }
        let own = match self.inks.get(&identity).map(|entry| &entry.place) {
            Some(InkPlace::Own(source)) => Some(source.clone()),
            _ => None,
        };
        if let Some(source) = own {
            return self.resolve_image(ground, &source, width as u32, height as u32, images, true);
        }
        Ok(self.inks.get(&identity).and_then(|entry| match &entry.place {
            InkPlace::Shelf(image) => Some(ResolvedImage::Tiles(image)),
            InkPlace::Own(_) => None,
        }))
    }

    /// The copying collector's cheaper cousin: a shelf nobody read for
    /// `keep_walks` walks is given back — its runs and images forgotten,
    /// its row open for new tiles — with no drain and no re-raster of
    /// what still shows. An entry astride a freed shelf goes with it; the
    /// tiles it left on another shelf are that shelf's to reuse when its
    /// own turn comes. Answers how many shelves were freed; none, and the
    /// caller takes the old road, the drain and the reset.
    pub fn evict_stale(&mut self, keep_walks: u64) -> usize {
        let walk = self.walk;
        // the newest read of each shelf, by the tiles standing on it
        let mut newest: Vec<(u32, u64)> = self.packer.shelf_ys().map(|y| (y, 0)).collect();
        {
            let packer = &self.packer;
            let mut touch = |tile_y: u32, read: u64| {
                if let Some(y) = packer.shelf_y_of(tile_y)
                    && let Some(slot) = newest.iter_mut().find(|(top, _)| *top == y)
                {
                    slot.1 = slot.1.max(read);
                }
            };
            for entry in self.inks.values() {
                if let InkPlace::Shelf(image) = &entry.place {
                    for tile in &image.tiles {
                        touch(tile.y, entry.walk);
                    }
                }
            }
            for image in self.images.values() {
                for tile in &image.tiles {
                    touch(tile.y, image.walk);
                }
            }
        }
        let freed: Vec<u32> = newest
            .iter()
            .filter(|(_, read)| walk.wrapping_sub(*read) > keep_walks)
            .map(|(y, _)| *y)
            .collect();
        if freed.is_empty() {
            return 0;
        }
        let packer = &self.packer;
        let on_freed = |tiles: &[Tile]| {
            tiles.iter().any(|tile| packer.shelf_y_of(tile.y).is_some_and(|y| freed.contains(&y)))
        };
        self.inks.retain(|_, entry| match &entry.place {
            InkPlace::Shelf(image) => !on_freed(&image.tiles),
            InkPlace::Own(_) => true,
        });
        self.images.retain(|_, image| !on_freed(&image.tiles));
        self.packer.free_shelves(&freed);
        freed.len()
    }

    /// The texels for one image at one physical size — warm from a map,
    /// or resampled by the engine and uploaded: small rides the shared
    /// atlas in chunk tiles, big claims a dedicated texture. `Ok(None)`
    /// = the engine has nothing yet (async decode, broken bytes).
    ///
    /// `whole` asks for the picture in ONE rectangle of texels — a shelf
    /// tile only when it needs no chunks, a dedicated texture otherwise.
    /// A picture placed between pixels reads its neighbours across what
    /// would have been a chunk seam.
    pub fn resolve_image(
        &mut self,
        ground: &mut dyn AtlasGround,
        source: &ImageSource,
        width: u32,
        height: u32,
        engine: &dyn ImageEngine,
        whole: bool,
    ) -> Result<Option<ResolvedImage<'_>>, AtlasFull> {
        let (width, height) = match source {
            ImageSource::Native { size, .. } => *size,
            _ => (width, height),
        };
        if matches!(source, ImageSource::Native { .. }) {
            // Native frames belong to the presenter's in-flight ring, not the
            // image atlas. A video stream must never trigger atlas GC/fence
            // waits. The frame is the picture's own size and the box another:
            // it rides the live pipeline, scaled by the linear sampler.
            return Ok(ground.import_native(source)
                .map(|id| ResolvedImage::Live(id, width, height)));
        }
        if let ImageSource::Feed { key, generation, size, format, bytes } = source {
            return Ok(self.resolve_live(ground, *key, *generation, *size, *format, bytes));
        }
        // a world's key is its SLOT: the shelf and the dedicated caches
        // would show an old picture. Where no tier draws worlds, the
        // oracle's picture rides the live road, once per generation.
        if let Some((slot, frame)) = source.world_feed() {
            let Some(raster) = raster_source(engine, source, width as usize, height as usize) else {
                return Ok(None);
            };
            return Ok(self.resolve_live(ground, slot, frame, (width, height), PixelFormat::Rgba8, &raster.rgba));
        }
        // a picture read whole is read by a shader that blends straight
        // (turned, or between pixels): a premultiplied one shows its
        // straight twin there, and its own bytes everywhere else
        let premultiplied = matches!(source, ImageSource::Premultiplied { .. });
        let laid_premultiplied = premultiplied && !whole;
        let identity =
            if premultiplied && whole { source.key() ^ STRAIGHT_TAG } else { source.key() };
        let pixels = |source: &ImageSource| -> Option<Rc<ImageRaster>> {
            if laid_premultiplied {
                let rgba = premultiplied_pixels(source, width as usize, height as usize)?;
                return Some(Rc::new(ImageRaster {
                    width: width as usize,
                    height: height as usize,
                    rgba: rgba.into_owned(),
                }));
            }
            raster_source(engine, source, width as usize, height as usize)
        };
        let cache_key = (identity, width, height);
        let walk = self.walk;
        if let Some(entry) = self.dedicated.get_mut(&cache_key) {
            entry.walk = walk;
            return Ok(Some(ResolvedImage::Dedicated(entry.id, entry.width, entry.height)));
        }
        let shelf_size = height <= DEDICATED_HEIGHT
            && width * height <= DEDICATED_AREA
            && (!whole || width <= ATLAS_CHUNK_WIDTH);
        // a big picture on the move: one live slot for its place in the
        // frame, its bytes replaced as they change. Between pixels it
        // keeps its own road — the live sprite stands on the grid
        if !shelf_size
            && !whole
            && let Some(slot) = self.moving_big(cache_key)
        {
            let Some(raster) = pixels(source) else {
                return Ok(None);
            };
            let mut generation = motor::hash::FxHasher::default();
            cache_key.hash(&mut generation);
            return Ok(self.resolve_live(ground, slot, generation.finish(), (width, height), PixelFormat::Rgba8, &raster.rgba));
        }
        if shelf_size && let Some(entry) = self.images.get_mut(&cache_key) {
            entry.walk = walk;
            return Ok(self.images.get(&cache_key).map(ResolvedImage::Tiles));
        }
        let Some(raster) = pixels(source) else {
            return Ok(None);
        };
        if shelf_size {
            match self.shelve(ground, &raster, width, height) {
                Ok(tiles) => {
                    self.images.insert(cache_key, ImageEntry { tiles, walk });
                    return Ok(self.images.get(&cache_key).map(ResolvedImage::Tiles));
                }
                // the shelves hold nothing but this walk's own tiles: a
                // reset would give nothing back, so the image takes a
                // texture of its own instead of failing the frame
                Err(AtlasFull) if self.fresh() => {}
                Err(full) => return Err(full),
            }
        }

        // dedicated: over the cap, the frame asks for the collector —
        // but only when the collector has something to take. A texture
        // this walk read is not garbage; after the drain+reset the map
        // holds nothing else, and the walk that re-runs keeps what it
        // needs instead of running into the same wall
        if self.dedicated.len() >= DEDICATED_KEEP {
            // the cheap road first, as for the shelves: a texture no walk
            // read for a while is one no frame in flight samples
            let stale: Vec<_> = self
                .dedicated
                .iter()
                .filter(|(_, entry)| walk.wrapping_sub(entry.walk) > ATLAS_KEEP_WALKS)
                .map(|(key, _)| *key)
                .collect();
            for key in stale {
                if let Some(entry) = self.dedicated.remove(&key) {
                    ground.drop_dedicated(entry.id);
                }
            }
        }
        if self.dedicated.len() >= DEDICATED_KEEP
            && self.dedicated.values().any(|entry| entry.walk != walk)
        {
            self.crowded = true;
            return Err(AtlasFull);
        }
        let Some(id) = ground.make_dedicated(width, height, &raster.rgba, raster.width as u32)
        else {
            self.crowded = true;
            return Err(AtlasFull);
        };
        self.dedicated.insert(cache_key, Dedicated { id, width, height, minted: walk, walk });
        Ok(Some(ResolvedImage::Dedicated(id, width, height)))
    }

    /// Cuts one raster into chunk tiles on the shared shelves and hands
    /// them to the ground. `Err` = a chunk found no shelf; the chunks
    /// already cut stay where they lie and fall with the next reset.
    fn shelve(
        &mut self,
        ground: &mut dyn AtlasGround,
        raster: &ImageRaster,
        width: u32,
        height: u32,
    ) -> Result<Vec<Tile>, AtlasFull> {
        if !ground.ensure_shared(self.size) {
            return Err(AtlasFull);
        }
        let mut tiles = Vec::new();
        let mut chunk_x: u32 = 0;
        while chunk_x < width {
            let chunk_width = (width - chunk_x).min(ATLAS_CHUNK_WIDTH);
            let Some((x, y)) = self.packer.place(chunk_width, height) else {
                return Err(AtlasFull);
            };
            ground.upload_shared(
                x,
                y,
                chunk_width,
                height,
                &raster.rgba[chunk_x as usize * 4..],
                raster.width as u32,
            );
            tiles.push(Tile { x, y, width: chunk_width, height });
            chunk_x += chunk_width;
        }
        Ok(tiles)
    }

    /// The atlas footprint — cached glyphs + images + dedicated, and the
    /// shelf depth. The warm-frame tests pin upload reuse with it, and
    /// those tests live in the TIERS, one crate over — so this cannot
    /// hide behind `cfg(test)`. Nothing calls it in a shipped build,
    /// and the linker drops it there.
    pub fn footprint(&self) -> (usize, u32) {
        (
            self.inks.len() + self.images.len() + self.dedicated.len() + self.live.len(),
            self.packer.next_y,
        )
    }
}

/// Where glyphs go: the frame's sprites, the textures they read and the
/// runs that draw them, under one rounded clip.
struct Sheet<'a> {
    sprites: &'a mut Vec<SpriteInstance>,
    textures: &'a mut Vec<u64>,
    runs: &'a mut Vec<DrawRun>,
    round: u32,
}

/// The sprites of a line of glyphs whose corner stands on `corner`, laid
/// in `color`: the same walk for a native line and a page's.
#[allow(clippy::too_many_arguments, reason = "the walk's own state, borrowed apart")]
fn push_glyphs(
    sheet: Sheet<'_>,
    atlas: &mut RunAtlas,
    ground: &mut dyn AtlasGround,
    images: &dyn ImageEngine,
    glyphs: &[Glyph],
    corner: (i64, i64),
    clip: Box4,
    color: Color,
) -> Result<(), AtlasFull> {
    let Sheet { sprites, textures, runs, round } = sheet;
    for Glyph { at, ink } in glyphs {
        let (left, top) = (corner.0 + i64::from(at.0), corner.1 + i64::from(at.1));
        let (width, height) = ink.size();
        if box_intersect((left, top, left + width as i64, top + height as i64), clip).is_none() {
            continue;
        }
        let tint = ink.tint(color);
        let tint = [tint.r, tint.g, tint.b, tint.a].map(|channel| f32::from(channel) / 255.0);
        let mut lay = |kind, x: i64, tex: [u32; 4]| {
            let dest = (left + x, top, left + x + i64::from(tex[2] - tex[0]), top + i64::from(tex[3] - tex[1]));
            if box_intersect(dest, clip).is_none() {
                return;
            }
            sprites.push(SpriteInstance {
                dest: [dest.0 as f32, dest.1 as f32, dest.2 as f32, dest.3 as f32],
                tex: tex.map(|edge| edge as f32),
                clip: [clip.0 as f32, clip.1 as f32, clip.2 as f32, clip.3 as f32],
                tint,
            });
            let index = sprites.len() - 1;
            let bounds = sprite_box(&sprites[index]);
            note_run(runs, kind, round, index, bounds);
        };
        match atlas.resolve_ink(ground, ink, images)? {
            None => {}
            Some(ResolvedImage::Tiles(entry)) => {
                let mut x = 0;
                for tile in &entry.tiles {
                    lay(RunKind::Sprites, x, [tile.x, tile.y, tile.x + tile.width, tile.y + tile.height]);
                    x += i64::from(tile.width);
                }
            }
            Some(ResolvedImage::Dedicated(id, across, down) | ResolvedImage::Live(id, across, down)) => {
                let known = textures.iter().position(|texture| *texture == id);
                let index = known.unwrap_or_else(|| {
                    textures.push(id);
                    textures.len() - 1
                });
                lay(RunKind::Texture(index as u16), 0, [0, 0, across, down]);
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn push_rect(
    out: &mut Vec<RectInstance>,
    quad: Box4,
    clip: Box4,
    color: Color,
    radii: Corners,
    extra: f64,
    kind: f32,
    expansion: f64,
) {
    out.push(RectInstance {
        rect: [quad.0 as f32, quad.1 as f32, quad.2 as f32, quad.3 as f32],
        clip: [clip.0 as f32, clip.1 as f32, clip.2 as f32, clip.3 as f32],
        params: [0.0, extra as f32, kind, expansion as f32],
        color: [color.r, color.g, color.b, color.a],
        pad: [0; 12],
        radii: wire_radii(radii),
    });
}

/// One gradient instance: the fill's quad and corner, plus the second
/// half of the ramp packed into the bytes the struct already had.
#[allow(clippy::too_many_arguments)]
fn push_gradient(
    out: &mut Vec<RectInstance>,
    quad: Box4,
    clip: Box4,
    near: Color,
    far: Color,
    radii: Corners,
    aspect: f64,
    first: f64,
    second: f64,
    point: (f64, f64),
    kind: f32,
) {
    let mut pad = [0u8; 12];
    pad[0..4].copy_from_slice(&[far.r, far.g, far.b, far.a]);
    pad[4..8].copy_from_slice(&(point.0 as f32).to_ne_bytes());
    pad[8..12].copy_from_slice(&(point.1 as f32).to_ne_bytes());
    out.push(RectInstance {
        rect: [quad.0 as f32, quad.1 as f32, quad.2 as f32, quad.3 as f32],
        clip: [clip.0 as f32, clip.1 as f32, clip.2 as f32, clip.3 as f32],
        params: [aspect as f32, first as f32, kind, second as f32],
        color: [near.r, near.g, near.b, near.a],
        pad,
        radii: wire_radii(radii),
    });
}

/// A maximal run of one instance kind, in paint order — the draw-call
/// unit. Batches break only where rects and text alternate.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum RunKind {
    Rects,
    /// Knockouts over a CLEAR ground — rect instances drawn with the
    /// tier's erase blend: what lies under each shape keeps `1 - alpha`
    /// of itself, colour and alpha alike, and nothing is painted. A walk
    /// over a solid canvas never makes this run: there a knockout is the
    /// canvas painted at that strength, an ordinary rect.
    Knockout,
    /// A batch of liquid-glass panes. It carries its own pass: the
    /// scene has to be blurred into the pyramid BEFORE the panes read
    /// it, and the pass boundary is what orders the two.
    Glass,
    Sprites,
    /// Sprites read from a DEDICATED texture (an image too big for the
    /// shared atlas) — the index points into the frame's texture list.
    Texture(u16),
    /// Sprites read from a feed's LIVE texture — the picture's own size,
    /// scaled to the destination by the tier's linear sampler. The index
    /// points into the same texture list.
    Live(u16),
    /// Premultiplied pictures ([`ImageSource::Premultiplied`]) read texel
    /// for texel from the shared atlas and laid with `ONE,
    /// ONE_MINUS_SRC_ALPHA`, alpha included: an 8-bit target rounds that
    /// to `s + (d·(255 − a) + 127) / 255`, a compositor's own bytes. A
    /// rounded clip's coverage scales all four channels.
    Premultiplied,
    /// The same from a dedicated or a live texture — the index points into
    /// the frame's texture list. A live one is read texel for texel too,
    /// never through its linear sampler.
    PremultipliedTexture(u16),
    /// Turned pictures ([`TurnedInstance`]) read from the shared atlas.
    Turned,
    /// Turned pictures read from a dedicated or a live texture — the index
    /// points into the frame's texture list.
    TurnedTexture(u16),
    /// Sprites read from a world's TARGET, which the tier drew this frame
    /// or holds from an earlier one: premultiplied, scaled to the box by
    /// the linear sampler, the box's veil in `tex.x` and the target's size
    /// in `tex.zw`. The index points into the frame's world targets.
    World(u16),
}

#[derive(Clone, Copy)]
pub struct DrawRun {
    pub kind: RunKind,
    pub base: u32,
    pub count: u32,
    /// Index into the frame's interned curves — a `u32` compare keeps
    /// run coalescing cheap, and the run only breaks when the SHAPE of
    /// the cut changes.
    pub round: u32,
    /// Glass only: how deep the blur pyramid must go for this batch —
    /// the deepest blur any pane in it asked for.
    pub levels: u32,
    /// Glass only: the batch reads the capture ALREADY taken, by the run
    /// of the pane around it, and the tier builds no pyramid for it. That
    /// run was raised to dig as deep and read as wide as this one needs.
    pub reuse: bool,
    /// The pixels the run's instances may touch, clipped: what decides
    /// whether a later instance may join it past runs painted after it.
    pub bounds: Box4,
    /// Glass only: the device px the batch's panes read — each pane's
    /// box cut by its clip, plus the reach of its lens
    /// ([`crate::glass::read_area`]). The blur pyramid is built over this
    /// and nothing more. Empty for every other run.
    pub reads: Box4,
}

/// Which instance list a run reads: rects (and shadows and ramps), the
/// sprites (atlas, dedicated and live textures alike), or glass. A run
/// grows only at the end of its own list, so a run of another kind on the
/// same list stands between.
fn list_of(kind: RunKind) -> u8 {
    match kind {
        RunKind::Rects | RunKind::Knockout => 0,
        RunKind::Sprites
        | RunKind::Texture(_)
        | RunKind::Live(_)
        | RunKind::World(_)
        | RunKind::Premultiplied
        | RunKind::PremultipliedTexture(_) => 1,
        RunKind::Glass => 2,
        RunKind::Turned | RunKind::TurnedTexture(_) => 3,
    }
}

/// How many runs back an instance looks for a run to join.
const JOIN_LOOKBACK: usize = 4;

/// An instance, into the run in front of it — or, when that run is of
/// another kind, into the last run of its own kind, provided nothing
/// painted after that run touches the instance's pixels: drawn earlier,
/// it lands under nothing it should have covered and covers nothing it
/// should have lain under, so the frame is the same and its draws fewer.
/// Rows of a list alternate a background and its text; this folds them
/// into one run of each. Glass reads what lies under it, and nothing
/// joins past a pane.
fn note_run(runs: &mut Vec<DrawRun>, kind: RunKind, round: u32, index: usize, bounds: Box4) {
    if let Some(run) = runs.last_mut()
        && run.kind == kind
        && run.round == round
    {
        run.count += 1;
        run.bounds = box_union(run.bounds, bounds);
        return;
    }
    let list = list_of(kind);
    for at in (runs.len().saturating_sub(JOIN_LOOKBACK)..runs.len()).rev() {
        let run = runs[at];
        if run.kind == RunKind::Glass {
            break;
        }
        if list_of(run.kind) == list {
            // the last run on this instance's own list: it is the one an
            // instance can follow, and only when it is of the same kind
            // under the same curve
            if run.kind == kind && run.round == round && run.base + run.count == index as u32 {
                let run = &mut runs[at];
                run.count += 1;
                run.bounds = box_union(run.bounds, bounds);
                return;
            }
            break;
        }
        if box_intersect(run.bounds, bounds).is_some() {
            break;
        }
    }
    runs.push(DrawRun { kind, base: index as u32, count: 1, round, levels: 0, reuse: false, bounds, reads: NO_READS });
}

/// What a run that is not glass reads of the scene beneath it: nothing.
const NO_READS: Box4 = (0, 0, 0, 0);

/// The pixels a rect instance may touch: its quad cut by its clip.
fn rect_box(instance: &RectInstance) -> Box4 {
    let low_x = instance.rect[0].max(instance.clip[0]);
    let low_y = instance.rect[1].max(instance.clip[1]);
    let high_x = instance.rect[2].min(instance.clip[2]);
    let high_y = instance.rect[3].min(instance.clip[3]);
    (low_x.floor() as i64, low_y.floor() as i64, high_x.ceil() as i64, high_y.ceil() as i64)
}

/// The pixels a sprite may touch: its destination cut by its clip.
fn sprite_box(instance: &SpriteInstance) -> Box4 {
    let low_x = instance.dest[0].max(instance.clip[0]);
    let low_y = instance.dest[1].max(instance.clip[1]);
    let high_x = instance.dest[2].min(instance.clip[2]);
    let high_y = instance.dest[3].min(instance.clip[3]);
    (low_x.floor() as i64, low_y.floor() as i64, high_x.ceil() as i64, high_y.ceil() as i64)
}

/// The pixels a turned picture may touch: its mapped quad's box cut by
/// its clip.
fn turned_box(reach: Box4, clip: Box4) -> Box4 {
    box_intersect(reach, clip).unwrap_or((clip.0, clip.1, clip.0, clip.1))
}

fn box_union(a: Box4, b: Box4) -> Box4 {
    (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
}

/// A pane joins the batch in front of it only if it does not TOUCH any
/// pane already in it. One batch reads ONE capture of the scene, so two
/// panes that overlap must not share it: the upper one would sample a
/// blur taken before the lower one existed, and stacked glass would
/// show nothing of the glass beneath it.
///
/// A pane touches by `bounds`, the quad it draws — its box cut by its
/// clip — not by the box it was given: a shape cut into rows, each a
/// tall pane clipped to its own row, is pieces that never overlap, and
/// one capture is what makes them one material. Each batch costs a store
/// and a load of the whole target, so the thirty rows of a speech
/// bubble's tail had cost thirty.
///
/// The CPU rasterizer reads the scene pane by pane, so where panes in
/// one batch lie within each other's blur — the rows of one shape — its
/// answer carries what the earlier ones painted and the GPU's does not.
/// Its retained surface repaints damaged regions alone and cannot
/// recover the pixels an earlier piece covered, so it stays the
/// sequential reference.
fn note_glass(
    runs: &mut Vec<DrawRun>,
    round: u32,
    index: usize,
    bounds: Box4,
    reads: Box4,
    levels: u32,
    batch: &mut Option<Box4>,
) {
    let joins = matches!(runs.last(), Some(run) if run.kind == RunKind::Glass && run.round == round)
        && batch.is_some_and(|acc| box_intersect(acc, bounds).is_none());
    if joins {
        let run = runs.last_mut().expect("the run the match found");
        run.count += 1;
        run.levels = run.levels.max(levels);
        run.reads = box_union(run.reads, reads);
        *batch = batch.map(|acc| box_union(acc, bounds));
    } else {
        runs.push(DrawRun { kind: RunKind::Glass, base: index as u32, count: 1, round, levels, reuse: false, bounds, reads });
        *batch = Some(bounds);
    }
}

/// The instance lists of one frame, retained so their capacity survives
/// across frames.
#[derive(Default)]
pub struct FrameBatches {
    pub rects: Vec<RectInstance>,
    pub sprites: Vec<SpriteInstance>,
    pub glass: Vec<GlassInstance>,
    pub turned: Vec<TurnedInstance>,
    pub runs: Vec<DrawRun>,
    /// The frame's interned curves — slot 0 is always [`NO_ROUND`].
    pub rounds: Vec<RoundClip>,
    /// Dedicated texture handles this frame reads (borrowed from the
    /// atlas's cache — the ground owns and releases them).
    pub textures: Vec<u64>,
    /// The world targets this frame composites, by the ground's world
    /// handle — what a [`RunKind::World`] index points into.
    pub world_targets: Vec<u64>,
    /// The world pictures to draw before the 2D pass, in paint order.
    #[cfg(feature = "3d")]
    pub worlds: Vec<super::world::WorldJob>,
}

/// Walks the display list in paint order and fills the frame batches.
/// The clip stack mirrors `Surface::walk_clips`: snapped, intersected in
/// integers, an empty intersection degenerating to a zero-area box.
/// `Err(AtlasFull)` asks the caller to drain, reset the atlas and walk
/// again.
///
/// `floor` is the ground of the target, as the raster keeps it
/// ([`crate::raster::solid_floor`]): `Some` is the solid canvas an opaque
/// target clears to, and a [`DrawCommand::Knockout`] over it is that
/// canvas painted at the knockout's strength — an ordinary rect, in the
/// ordinary run, on every tier. `None` is a target with nothing of its
/// own behind its paint, a translucent window, and a knockout there is a
/// [`RunKind::Knockout`] the tier draws with its erase blend.
#[allow(clippy::too_many_arguments)]
pub fn build_frame(
    ground: &mut dyn AtlasGround,
    display: &DisplayList,
    scale: usize,
    target: (usize, usize),
    engine: &dyn TextEngine,
    images: &dyn ImageEngine,
    atlas: &mut RunAtlas,
    batches: &mut FrameBatches,
    floor: Option<Color>,
) -> Result<(), AtlasFull> {
    atlas.begin_walk();
    atlas.largest = atlas.largest.max(target.0 as u64 * target.1 as u64);
    batches.rects.clear();
    batches.sprites.clear();
    batches.glass.clear();
    batches.turned.clear();
    batches.runs.clear();
    batches.textures.clear();
    batches.world_targets.clear();
    #[cfg(feature = "3d")]
    batches.worlds.clear();
    batches.rounds.clear();
    batches.rounds.push(NO_ROUND);
    let out = &mut batches.rects;
    let factor = scale as f64;
    let whole: Box4 = (0, 0, target.0 as i64, target.1 as i64);
    // each entry: the hard cut, plus the index of the curve it lives
    // under (the CPU's inheritance rule, spoken in indices)
    let mut clips: Vec<(Box4, u32)> = Vec::new();
    // the boxes the open glass batch already holds — a pane that
    // touches one of them starts a batch of its own
    let mut glass_batch: Option<Box4> = None;
    // the run that took the last capture of the scene: what a pane that
    // shares reads
    let mut capture: Option<usize> = None;
    for command in display.iter() {
        match command {
            // paint that paints nothing is no instance: it would only
            // split the runs around it. A view's clear background between
            // two pieces of one frosted shape closed the glass batch, and
            // every piece paid a pass of its own
            DrawCommand::FillRect { color, .. }
            | DrawCommand::StrokeRect { color, .. }
            | DrawCommand::Shadow { color, .. }
            | DrawCommand::BoxShadow { color, .. }
                if color.a == 0 => {}
            // and a pane faded out lands nothing over the scene it reads
            DrawCommand::Backdrop { glass, .. } if glass.opacity <= 0.0 => {}
            // a page's backdrop reaches a GPU tier as the picture its
            // presenter made of it (`render::web::backdrop::resolve`);
            // one that comes this far draws nothing
            DrawCommand::WebBackdrop(_) | DrawCommand::Hosted(_) => {}
            DrawCommand::Knockout { rect, corner_radius, opacity } => {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to a byte")]
                let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
                // a knockout that takes nothing away is no instance
                if alpha == 0 {
                    continue;
                }
                let Some(clip) = effective_clip(&clips, whole) else { continue };
                let snapped = snap_scaled(*rect, factor);
                if snapped.2 <= snapped.0 || snapped.3 <= snapped.1 {
                    continue;
                }
                if box_intersect(snapped, clip).is_none() {
                    continue;
                }
                let radii = corner_clamp(corner_radius * factor, snapped);
                let (color, kind) = match floor {
                    Some(canvas) => (Color { a: alpha, ..canvas }, RunKind::Rects),
                    // the erase blend reads the alpha alone
                    None => (Color { r: 0, g: 0, b: 0, a: alpha }, RunKind::Knockout),
                };
                push_rect(out, snapped, clip, color, radii, 0.0, KIND_FILL, 0.0);
                note_run(&mut batches.runs, kind, round_of(&clips), out.len() - 1, rect_box(&out[out.len() - 1]));
            }
            DrawCommand::FillRect { rect, color, corner_radius } => {
                let Some(clip) = effective_clip(&clips, whole) else { continue };
                let snapped = snap_scaled(*rect, factor);
                if snapped.2 <= snapped.0 || snapped.3 <= snapped.1 {
                    continue;
                }
                if box_intersect(snapped, clip).is_none() {
                    continue;
                }
                let radii = corner_clamp(corner_radius * factor, snapped);
                push_rect(out, snapped, clip, *color, radii, 0.0, KIND_FILL, 0.0);
                note_run(&mut batches.runs, RunKind::Rects, round_of(&clips), out.len() - 1, rect_box(&out[out.len() - 1]));
            }
            DrawCommand::Backdrop { rect, glass, corner_radius } => {
                let Some(clip) = effective_clip(&clips, whole) else { continue };
                let snapped = snap_scaled(*rect, factor);
                if snapped.2 <= snapped.0 || snapped.3 <= snapped.1 {
                    continue;
                }
                let Some(visible) = box_intersect(snapped, clip) else { continue };
                let radii = corner_clamp(corner_radius * factor, snapped);
                let paint = glass.scaled(factor);
                batches.glass.push(GlassInstance {
                    rect: [snapped.0 as f32, snapped.1 as f32, snapped.2 as f32, snapped.3 as f32],
                    clip: [clip.0 as f32, clip.1 as f32, clip.2 as f32, clip.3 as f32],
                    radii: wire_radii(radii),
                    lens: [
                        paint.blur as f32,
                        paint.refraction_band as f32,
                        paint.refraction_amount as f32,
                        paint.chromatic as f32,
                    ],
                    finish: [
                        paint.highlight_band as f32,
                        paint.highlight_intensity as f32,
                        paint.saturation as f32,
                        paint.brightness as f32,
                    ],
                    touch: [
                        paint.sheen as f32,
                        paint.spot_center.x as f32,
                        paint.spot_center.y as f32,
                        paint.spot_radius as f32,
                    ],
                    tint: [paint.tint.r, paint.tint.g, paint.tint.b, paint.tint.a],
                    highlight: [
                        paint.highlight.r,
                        paint.highlight.g,
                        paint.highlight.b,
                        paint.highlight.a,
                    ],
                    spot_alpha: paint.spot_alpha as f32,
                    opacity: paint.opacity.min(1.0) as f32,
                });
                // the quad is the box cut by the clip: only those pixels
                // shade, so only their lens reads the scene
                let reads = crate::glass::read_area(
                    (visible.0 as f64, visible.1 as f64, visible.2 as f64, visible.3 as f64),
                    &paint,
                );
                let levels = crate::glass::levels_for(paint.blur) as u32;
                if paint.shares
                    && let Some(taken) = capture
                {
                    // the capture is the one the pane around this one
                    // took: that run digs as deep and reads as wide as
                    // this pane needs, and this pane's run rebuilds
                    // nothing. It stands alone, after everything painted
                    // since the capture, which it covers
                    let run = &mut batches.runs[taken];
                    run.levels = run.levels.max(levels);
                    run.reads = box_union(run.reads, reads);
                    batches.runs.push(DrawRun {
                        kind: RunKind::Glass,
                        base: (batches.glass.len() - 1) as u32,
                        count: 1,
                        round: round_of(&clips),
                        levels,
                        reuse: true,
                        bounds: visible,
                        reads,
                    });
                    glass_batch = None;
                } else {
                    note_glass(
                        &mut batches.runs,
                        round_of(&clips),
                        batches.glass.len() - 1,
                        visible,
                        reads,
                        levels,
                        &mut glass_batch,
                    );
                    capture = Some(batches.runs.len() - 1);
                }
            }
            DrawCommand::Gradient { rect, paint, corner_radius } => {
                let Some(clip) = effective_clip(&clips, whole) else { continue };
                let snapped = snap_scaled(*rect, factor);
                if snapped.2 <= snapped.0 || snapped.3 <= snapped.1 {
                    continue;
                }
                if box_intersect(snapped, clip).is_none() {
                    continue;
                }
                let radii = corner_clamp(corner_radius * factor, snapped);
                match paint.scaled(factor) {
                    crate::layout::GradientPaint::Radial {
                        center,
                        start,
                        end,
                        aspect,
                        inner,
                        outer,
                    } => {
                        // the circle keeps its kind (and its corner)
                        // byte for byte; the ellipse trades the corner
                        // slot for the aspect
                        let (kind, corners) = if aspect == 1.0 {
                            (KIND_RADIAL, radii)
                        } else {
                            (KIND_ELLIPTIC, Corners::ZERO)
                        };
                        push_gradient(
                            out,
                            snapped,
                            clip,
                            inner,
                            outer,
                            corners,
                            aspect,
                            start,
                            end,
                            (center.x, center.y),
                            kind,
                        )
                    }
                    // the line's two ends fill the four numbers the
                    // struct still had: its start in the params, its
                    // end in the point — the quad stays the box
                    crate::layout::GradientPaint::Linear { start, end, from, to } => {
                        push_gradient(
                            out,
                            snapped,
                            clip,
                            from,
                            to,
                            radii,
                            0.0,
                            start.x,
                            start.y,
                            (end.x, end.y),
                            KIND_LINEAR,
                        )
                    }
                }
                note_run(&mut batches.runs, RunKind::Rects, round_of(&clips), out.len() - 1, rect_box(&out[out.len() - 1]));
            }
            DrawCommand::StrokeRect { rect, color, width, corner_radius } => {
                let Some(clip) = effective_clip(&clips, whole) else { continue };
                let snapped = snap_scaled(*rect, factor);
                if snapped.2 <= snapped.0 || snapped.3 <= snapped.1 {
                    continue;
                }
                if box_intersect(snapped, clip).is_none() {
                    continue;
                }
                // the cpu's integer thickness, resolved here: at least
                // one device pixel, rounded once
                let thickness = (width * factor).max(1.0).round();
                let radii = corner_clamp(corner_radius * factor, snapped);
                push_rect(out, snapped, clip, *color, radii, thickness, KIND_STROKE, 0.0);
                note_run(&mut batches.runs, RunKind::Rects, round_of(&clips), out.len() - 1, rect_box(&out[out.len() - 1]));
            }
            DrawCommand::Shadow { rect, radius, color, corner_radius } => {
                let Some(clip) = effective_clip(&clips, whole) else { continue };
                let snapped = snap_scaled(*rect, factor);
                // reach stays unrounded for the falloff; its rounding
                // only sizes the quad (the cpu loop bound) — any pixel
                // beyond it computes coverage zero anyway
                let reach = (radius * factor).max(1.0);
                let reach_px = reach.round() as i64;
                let corner = corner_clamp(corner_radius * factor, snapped);
                let expanded = (
                    snapped.0 - reach_px,
                    snapped.1 - reach_px,
                    snapped.2 + reach_px,
                    snapped.3 + reach_px,
                );
                if box_intersect(expanded, clip).is_none() {
                    continue;
                }
                push_rect(out, expanded, clip, *color, corner, reach, KIND_SHADOW, reach_px as f64);
                note_run(&mut batches.runs, RunKind::Rects, round_of(&clips), out.len() - 1, rect_box(&out[out.len() - 1]));
            }
            DrawCommand::BoxShadow { rect, shadow, color } => {
                let Some(clip) = effective_clip(&clips, whole) else { continue };
                let quad = snap_scaled(*rect, factor);
                if box_intersect(quad, clip).is_none() {
                    continue;
                }
                let cast = crate::box_shadow::Cast::new(shadow, rect.origin, factor);
                let round = round_of(&clips);
                if !ground.box_shadows() {
                    let Some((shape, reach, color)) = crate::box_shadow::halo(&cast, *color) else { continue };
                    let reach = reach.max(1.0);
                    let reach_px = reach.round() as i64;
                    let [x0, y0, x1, y1] = shape.map(|edge| edge.round() as i64);
                    let quad = (x0 - reach_px, y0 - reach_px, x1 + reach_px, y1 + reach_px);
                    push_rect(out, quad, clip, color, cast.radii, reach, KIND_SHADOW, reach_px as f64);
                    note_run(&mut batches.runs, RunKind::Rects, round, out.len() - 1, rect_box(&out[out.len() - 1]));
                    continue;
                }
                push_rect(out, quad, clip, *color, cast.radii, cast.sigma, KIND_BOX_SHADOW, 0.0);
                let first = out.len() - 1;
                out[first].params[0] = f32::from(u8::from(cast.inset));
                let bounds = rect_box(&out[first]);
                note_run(&mut batches.runs, RunKind::Rects, round, first, bounds);
                out.push(RectInstance {
                    rect: cast.cut.map(|edge| edge as f32),
                    clip: [0.0; 4],
                    params: cast.shape.map(|edge| edge as f32),
                    color: [0; 4],
                    pad: [0; 12],
                    radii: wire_radii(cast.cut_radii),
                });
                note_run(&mut batches.runs, RunKind::Rects, round, first + 1, bounds);
            }
            DrawCommand::Glyphs { rect, line, color } => {
                let Some(clip) = effective_clip(&clips, whole) else { continue };
                let corner = ((rect.origin.x * factor).round() as i64, (rect.origin.y * factor).round() as i64);
                let sheet = Sheet {
                    sprites: &mut batches.sprites,
                    textures: &mut batches.textures,
                    runs: &mut batches.runs,
                    round: round_of(&clips),
                };
                push_glyphs(sheet, atlas, ground, images, &line.glyphs, corner, clip, *color)?;
            }
            DrawCommand::TextLine { origin, content, range, color, font } => {
                let Some(clip) = effective_clip(&clips, whole) else { continue };
                let slice = &content[range.0..range.1];
                // the composite_text mirror: one snap of the logical
                // origin across, one of the baseline down, texels copied 1:1
                // from there
                let base_x = (origin.x * factor).round() as i64;
                let corner_y = (origin.y * factor).round() as i64;
                // A line that cannot meet the clip is dropped BEFORE it is
                // resolved: resolving shapes it, rasters it and packs it
                // into the atlas, and a scroll region holds far more lines
                // outside its clip than inside. The raster grows right from
                // the origin, so that far side is exact. Down, it snaps by
                // its baseline, which can stand its first row one above the
                // snapped corner but never more — so the bottom keeps that
                // row of margin. The near sides need the raster's size,
                // which only resolving knows — so they use a bound no real
                // line reaches, and a line inside the bound is resolved and
                // tested as before.
                if base_x >= clip.2 || corner_y > clip.3 {
                    continue;
                }
                let (reach_x, reach_y) = line_reach(slice, font, factor);
                if base_x + reach_x <= clip.0 || corner_y + reach_y <= clip.1 {
                    continue;
                }
                let Some(entry) = atlas.resolve(slice, font, *color, scale, None, engine) else {
                    continue;
                };
                let line = Rc::clone(&entry.line);
                let base_y = baseline_row(origin.y, line.ascent, scale) - line.baseline as i64;
                let sheet = Sheet {
                    sprites: &mut batches.sprites,
                    textures: &mut batches.textures,
                    runs: &mut batches.runs,
                    round: round_of(&clips),
                };
                push_glyphs(sheet, atlas, ground, images, &line.glyphs, (base_x, base_y), clip, *color)?;
            }
            DrawCommand::TurnedText { pivot, content, range, color, font, turn } => {
                let Some(clip) = effective_clip(&clips, whole) else { continue };
                let slice = &content[range.0..range.1];
                let Some(entry) = atlas.resolve(slice, font, *color, scale, Some(*turn), engine) else {
                    continue;
                };
                // the pivot snapped once, the turned glyphs standing from
                // the corner it names
                let corner = turned_corner(*pivot, entry.upright, *turn, scale);
                let line = Rc::clone(&entry.line);
                let sheet = Sheet {
                    sprites: &mut batches.sprites,
                    textures: &mut batches.textures,
                    runs: &mut batches.runs,
                    round: round_of(&clips),
                };
                push_glyphs(sheet, atlas, ground, images, &line.glyphs, corner, clip, *color)?;
            }
            DrawCommand::Image { rect, source, placement } => {
                let Some(clip) = effective_clip(&clips, whole) else { continue };
                let width = physical_extent(rect.size.width, scale) as u32;
                let height = physical_extent(rect.size.height, scale) as u32;
                if width == 0 || height == 0 {
                    continue;
                }
                // the composite_rgba mirror: one snap of the logical
                // origin, texels pasted 1:1 from there
                let base_x = (rect.origin.x * factor).round() as i64;
                let base_y = (rect.origin.y * factor).round() as i64;
                let dest = (base_x, base_y, base_x + width as i64, base_y + height as i64);
                // the composite_subpixel mirror, where the tier can: the
                // origin keeps its fraction, and the picture covers the
                // pixels its far edges spill into
                let exact = (rect.origin.x * factor, rect.origin.y * factor);
                // a premultiplied picture lands on the grid, as the raster lays it
                let premultiplied = matches!(source, ImageSource::Premultiplied { .. });
                let between = *placement == ImagePlacement::Subpixel
                    && !premultiplied
                    && ground.subpixel()
                    && (exact.0 != exact.0.floor() || exact.1 != exact.1.floor());
                let reach = if between {
                    let (x, y) = (exact.0.floor() as i64, exact.1.floor() as i64);
                    (x, y, x + width as i64 + 1, y + height as i64 + 1)
                } else {
                    dest
                };
                let exact_dest = [
                    exact.0 as f32,
                    exact.1 as f32,
                    (exact.0 + f64::from(width)) as f32,
                    (exact.1 + f64::from(height)) as f32,
                ];
                if box_intersect(reach, clip).is_none() {
                    continue;
                }
                // a tier that draws worlds draws this one into a target of
                // its own; one that could not shows the oracle's picture
                #[cfg(feature = "3d")]
                if let ImageSource::World { key, generation, veil, shot } = source
                    && let Some(world) = ground.world()
                    && let Some(picture) = atlas.worlds.resolve(world, images, shot, *key, *generation, (width, height))
                {
                    if let Some(job) = picture.job {
                        batches.worlds.push(job);
                    }
                    let index = match batches.world_targets.iter().position(|t| *t == picture.target) {
                        Some(index) => index,
                        None => {
                            batches.world_targets.push(picture.target);
                            batches.world_targets.len() - 1
                        }
                    };
                    batches.sprites.push(SpriteInstance {
                        dest: [dest.0 as f32, dest.1 as f32, dest.2 as f32, dest.3 as f32],
                        tex: [*veil as f32 / 255.0, 0.0, picture.size.0 as f32, picture.size.1 as f32],
                        clip: [clip.0 as f32, clip.1 as f32, clip.2 as f32, clip.3 as f32],
                        tint: PLAIN,
                    });
                    note_run(
                        &mut batches.runs,
                        RunKind::World(index as u16),
                        round_of(&clips),
                        batches.sprites.len() - 1,
                        sprite_box(&batches.sprites[batches.sprites.len() - 1]),
                    );
                    continue;
                }
                match atlas.resolve_image(ground, source, width, height, images, between)? {
                    None => {}
                    // between pixels the picture is ONE tile: a shader that
                    // shares a pixel among texels must find the neighbours
                    // in the same rectangle, or every chunk seam would
                    // blend twice
                    Some(ResolvedImage::Tiles(entry)) if between => {
                        debug_assert_eq!(entry.tiles.len(), 1, "a picture between pixels rides one tile");
                        if let Some(tile) = entry.tiles.first() {
                            batches.sprites.push(SpriteInstance {
                                dest: exact_dest,
                                tex: [
                                    tile.x as f32,
                                    tile.y as f32,
                                    (tile.x + tile.width) as f32,
                                    (tile.y + tile.height) as f32,
                                ],
                                clip: [clip.0 as f32, clip.1 as f32, clip.2 as f32, clip.3 as f32],
                                tint: PLAIN,
                            });
                            note_run(
                                &mut batches.runs,
                                RunKind::Sprites,
                                round_of(&clips),
                                batches.sprites.len() - 1,
                                sprite_box(&batches.sprites[batches.sprites.len() - 1]),
                            );
                        }
                    }
                    Some(ResolvedImage::Tiles(entry)) => {
                        let mut chunk_x: i64 = 0;
                        for tile in &entry.tiles {
                            let chunk = (
                                base_x + chunk_x,
                                base_y,
                                base_x + chunk_x + tile.width as i64,
                                base_y + tile.height as i64,
                            );
                            chunk_x += tile.width as i64;
                            if box_intersect(chunk, clip).is_none() {
                                continue;
                            }
                            let kind = if premultiplied {
                                RunKind::Premultiplied
                            } else {
                                RunKind::Sprites
                            };
                            batches.sprites.push(SpriteInstance {
                                dest: [
                                    chunk.0 as f32,
                                    chunk.1 as f32,
                                    chunk.2 as f32,
                                    chunk.3 as f32,
                                ],
                                tex: [
                                    tile.x as f32,
                                    tile.y as f32,
                                    (tile.x + tile.width) as f32,
                                    (tile.y + tile.height) as f32,
                                ],
                                clip: [
                                    clip.0 as f32,
                                    clip.1 as f32,
                                    clip.2 as f32,
                                    clip.3 as f32,
                                ],
                                tint: PLAIN,
                            });
                            note_run(
                                &mut batches.runs,
                                kind,
                                round_of(&clips),
                                batches.sprites.len() - 1,
                                sprite_box(&batches.sprites[batches.sprites.len() - 1]),
                            );
                        }
                    }
                    Some(ResolvedImage::Dedicated(id, tex_w, tex_h)) => {
                        let index = match batches.textures.iter().position(|t| *t == id) {
                            Some(index) => index,
                            None => {
                                batches.textures.push(id);
                                batches.textures.len() - 1
                            }
                        };
                        batches.sprites.push(SpriteInstance {
                            dest: if between {
                                exact_dest
                            } else {
                                [dest.0 as f32, dest.1 as f32, dest.2 as f32, dest.3 as f32]
                            },
                            tex: [0.0, 0.0, tex_w as f32, tex_h as f32],
                            clip: [clip.0 as f32, clip.1 as f32, clip.2 as f32, clip.3 as f32],
                            tint: PLAIN,
                        });
                        let kind = if premultiplied {
                            RunKind::PremultipliedTexture(index as u16)
                        } else {
                            RunKind::Texture(index as u16)
                        };
                        note_run(
                            &mut batches.runs,
                            kind,
                            round_of(&clips),
                            batches.sprites.len() - 1,
                            sprite_box(&batches.sprites[batches.sprites.len() - 1]),
                        );
                    }
                    // the picture's own texels under the destination's
                    // box: the sprite carries both, the live shader scales
                    Some(ResolvedImage::Live(id, tex_w, tex_h)) => {
                        let index = match batches.textures.iter().position(|t| *t == id) {
                            Some(index) => index,
                            None => {
                                batches.textures.push(id);
                                batches.textures.len() - 1
                            }
                        };
                        batches.sprites.push(SpriteInstance {
                            dest: [dest.0 as f32, dest.1 as f32, dest.2 as f32, dest.3 as f32],
                            tex: [0.0, 0.0, tex_w as f32, tex_h as f32],
                            clip: [clip.0 as f32, clip.1 as f32, clip.2 as f32, clip.3 as f32],
                            tint: PLAIN,
                        });
                        let kind = if premultiplied {
                            RunKind::PremultipliedTexture(index as u16)
                        } else {
                            RunKind::Live(index as u16)
                        };
                        note_run(
                            &mut batches.runs,
                            kind,
                            round_of(&clips),
                            batches.sprites.len() - 1,
                            sprite_box(&batches.sprites[batches.sprites.len() - 1]),
                        );
                    }
                }
            }
            DrawCommand::Sprite {
                rect,
                source,
                transform,
                opacity,
            } => {
                let opacity = opacity.clamp(0.0, 1.0);
                if opacity <= 0.0 || !transform.is_finite() {
                    continue;
                }
                let Some(clip) = effective_clip(&clips, whole) else {
                    continue;
                };
                let width = physical_extent(rect.size.width, scale) as u32;
                let height = physical_extent(rect.size.height, scale) as u32;
                if width == 0 || height == 0 {
                    continue;
                }
                let device = crate::layout::Affine::scale(factor)
                    .then(transform)
                    .bounds(*rect);
                if device.size.width * device.size.height <= 0.0 {
                    continue;
                }
                let reach = (
                    (device.origin.x - 1.0).floor() as i64,
                    (device.origin.y - 1.0).floor() as i64,
                    (device.origin.x + device.size.width + 1.0).ceil() as i64,
                    (device.origin.y + device.size.height + 1.0).ceil() as i64,
                );
                if box_intersect(reach, clip).is_none() {
                    continue;
                }
                let (kind, tex) =
                    match atlas.resolve_image(ground, source, width, height, images, true)? {
                        None => continue,
                        Some(ResolvedImage::Tiles(entry)) => {
                            let Some(tile) = entry.tiles.first() else {
                                continue;
                            };
                            (RunKind::Turned, (tile.x, tile.y, tile.width, tile.height))
                        }
                        Some(
                            ResolvedImage::Dedicated(id, tex_w, tex_h)
                            | ResolvedImage::Live(id, tex_w, tex_h),
                        ) => {
                            let index = match batches.textures.iter().position(|t| *t == id) {
                                Some(index) => index,
                                None => {
                                    batches.textures.push(id);
                                    batches.textures.len() - 1
                                }
                            };
                            (RunKind::TurnedTexture(index as u16), (0, 0, tex_w, tex_h))
                        }
                    };
                let texels =
                    sprite_texels(*rect, transform, scale, (tex.2 as usize, tex.3 as usize));
                if texels.inverse().is_none() {
                    continue;
                }
                batches.turned.push(TurnedInstance {
                    axes: [
                        texels.a as f32,
                        texels.b as f32,
                        texels.c as f32,
                        texels.d as f32,
                    ],
                    origin: [texels.e as f32, texels.f as f32, opacity as f32, 0.0],
                    tex: [
                        tex.0 as f32,
                        tex.1 as f32,
                        (tex.0 + tex.2) as f32,
                        (tex.1 + tex.3) as f32,
                    ],
                    clip: [clip.0 as f32, clip.1 as f32, clip.2 as f32, clip.3 as f32],
                });
                note_run(
                    &mut batches.runs,
                    kind,
                    round_of(&clips),
                    batches.turned.len() - 1,
                    turned_box(reach, clip),
                );
            }
            DrawCommand::PushClip { rect, corner_radius } => {
                let snapped = snap_scaled(*rect, factor);
                let cut = match clips.last().copied() {
                    Some((top, _)) => box_intersect(snapped, top)
                        .unwrap_or((snapped.0, snapped.1, snapped.0, snapped.1)),
                    None => snapped,
                };
                // the same clamp and the same half-pixel door the CPU
                // keeps — below it, the clip INHERITS the open curve
                let radii = corner_clamp(corner_radius * factor, snapped);
                let round = if !radii.is_zero() {
                    let entry = RoundClip {
                        box4: [
                            snapped.0 as f32,
                            snapped.1 as f32,
                            snapped.2 as f32,
                            snapped.3 as f32,
                        ],
                        radii: wire_radii(radii),
                    };
                    match batches.rounds.iter().position(|r| *r == entry) {
                        Some(index) => index as u32,
                        None => {
                            batches.rounds.push(entry);
                            (batches.rounds.len() - 1) as u32
                        }
                    }
                } else {
                    clips.last().map_or(0, |(_, round)| *round)
                };
                clips.push((cut, round));
            }
            DrawCommand::PopClip => {
                clips.pop();
            }
        }
    }
    atlas.retire_live(ground);
    #[cfg(feature = "3d")]
    if let Some(world) = ground.world() {
        // the device's probe draws beside the boxes, composited by none
        if let Some(job) = atlas.worlds.probe(world, images) {
            batches.worlds.push(job);
        }
        atlas.worlds.retire(world);
    }
    Ok(())
}

/// The clip a primitive paints under: the stack top intersected with the
/// target — `None` means nothing under it can paint (the CPU's clamped
/// loops collapse to nothing there).
fn effective_clip(clips: &[(Box4, u32)], whole: Box4) -> Option<Box4> {
    match clips.last().copied() {
        Some((top, _)) => box_intersect(top, whole),
        None => Some(whole),
    }
}

/// The curve index the open clip lives under — slot 0 when none.
fn round_of(clips: &[(Box4, u32)]) -> u32 {
    clips.last().map_or(0, |(_, round)| *round)
}

// MARK: - Tests (the pure allocator and the wire)

// MARK: - The ground a host can watch

/// An [`AtlasGround`] that allocates nothing and remembers everything.
/// A tier's ground talks to a device; this one talks to a `Vec`, so the
/// walk runs on any machine — including the two whose tiers no desk
/// here can execute.
#[derive(Default)]
pub struct RecordingGround {
    /// The shared texture's side, once it exists.
    pub shared: Option<u32>,
    /// Every tile handed over: x, y, w, h, and the pitch it was cut from.
    pub uploads: Vec<(u32, u32, u32, u32, u32)>,
    /// Dedicated textures minted, by handle and size.
    pub dedicated: Vec<(u64, u32, u32)>,
    /// How many times the copying collector wiped the shared texture.
    pub drops: usize,
    /// Live textures standing, by handle and size.
    pub live: Vec<(u64, u32, u32)>,
    /// How many times a live texture's bytes were replaced.
    pub live_updates: usize,
    /// How many live textures were given back.
    pub live_drops: usize,
    /// What [`AtlasGround::subpixel`] answers — a host picks the tier it
    /// stands in for.
    pub subpixel: bool,
    next: u64,
}

impl AtlasGround for RecordingGround {
    fn ensure_shared(&mut self, size: u32) -> bool {
        self.shared = Some(size);
        true
    }

    fn upload_shared(&mut self, x: u32, y: u32, w: u32, h: u32, bytes: &[u8], pitch_px: u32) {
        // the rows after the first are a pitch apart, and the last one
        // is only `w` wide — what the slice must hold, exactly
        let needed = (h as usize - 1) * pitch_px as usize * 4 + w as usize * 4;
        assert!(
            bytes.len() >= needed,
            "a tile of {w}x{h} at pitch {pitch_px} wants {needed} bytes, got {}",
            bytes.len()
        );
        self.uploads.push((x, y, w, h, pitch_px));
    }

    fn drop_shared(&mut self) {
        self.shared = None;
        self.drops += 1;
    }

    fn make_dedicated(&mut self, w: u32, h: u32, bytes: &[u8], pitch_px: u32) -> Option<u64> {
        assert!(bytes.len() >= (h as usize - 1) * pitch_px as usize * 4 + w as usize * 4);
        self.next += 1;
        self.dedicated.push((self.next, w, h));
        Some(self.next)
    }

    fn drop_dedicated(&mut self, id: u64) {
        self.dedicated.retain(|(held, _, _)| *held != id);
    }

    fn make_live(&mut self, w: u32, h: u32, _format: PixelFormat) -> Option<u64> {
        self.next += 1;
        self.live.push((self.next, w, h));
        Some(self.next)
    }

    fn update_live(&mut self, id: u64, w: u32, h: u32, bytes: &[u8], pitch_px: u32) -> bool {
        assert!(self.live.iter().any(|(held, _, _)| *held == id), "a live texture that stands");
        assert!(bytes.len() >= (h as usize - 1) * pitch_px as usize * 4 + w as usize * 4);
        self.live_updates += 1;
        true
    }

    fn drop_live(&mut self, id: u64) {
        self.live.retain(|(held, _, _)| *held != id);
        self.live_drops += 1;
    }

    fn subpixel(&self) -> bool {
        self.subpixel
    }
}

impl FrameBatches {
    /// How many of the frame's world jobs draw a box's picture: all but
    /// the device's probe, which no box composites.
    #[cfg(feature = "3d")]
    pub fn box_worlds(&self) -> usize {
        self.worlds.iter().filter(|job| self.world_targets.contains(&job.target)).count()
    }

    /// One number over the instance bytes, for a tier to compare against
    /// another machine's. Same walk, same number — so a scene that
    /// disagrees on pixels but agrees here has a bug BELOW the walk, and
    /// that halves the search.
    pub fn checksum(&self) -> u64 {
        fn feed(hash: &mut u64, bytes: &[u8]) {
            for byte in bytes {
                *hash ^= *byte as u64;
                *hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
        }
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for rect in &self.rects {
            feed(&mut hash, &rect.rect.map(f32::to_le_bytes).concat());
            feed(&mut hash, &rect.clip.map(f32::to_le_bytes).concat());
            feed(&mut hash, &rect.params.map(f32::to_le_bytes).concat());
            feed(&mut hash, &rect.color);
            feed(&mut hash, &rect.pad);
            feed(&mut hash, &rect.radii.map(f32::to_le_bytes).concat());
        }
        for sprite in &self.sprites {
            feed(&mut hash, &sprite.dest.map(f32::to_le_bytes).concat());
            feed(&mut hash, &sprite.tex.map(f32::to_le_bytes).concat());
            feed(&mut hash, &sprite.clip.map(f32::to_le_bytes).concat());
        }
        for round in &self.rounds {
            feed(&mut hash, &round.box4.map(f32::to_le_bytes).concat());
            feed(&mut hash, &round.radii.map(f32::to_le_bytes).concat());
        }
        for run in &self.runs {
            feed(&mut hash, &run.base.to_le_bytes());
            feed(&mut hash, &run.count.to_le_bytes());
            feed(&mut hash, &run.round.to_le_bytes());
        }
        #[cfg(feature = "3d")]
        for job in &self.worlds {
            feed(&mut hash, &job.frame.checksum().to_le_bytes());
            feed(&mut hash, &[job.samples]);
        }
        hash
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_engine::RawImages;

    /// The scene the golden walks: one of every shape the tiers answer,
    /// in paint order, with a rounded clip around the middle of it.
    fn scene() -> DisplayList {
        let mut display = DisplayList::default();
        let box_at = |x: f64, y: f64, w: f64, h: f64| Rect {
            origin: crate::layout::Point { x, y },
            size: crate::layout::Size { width: w, height: h },
        };
        display.push(DrawCommand::FillRect {
            rect: box_at(0.0, 0.0, 100.0, 60.0),
            color: Color::rgba(20, 30, 40, 255),
            corner_radius: Corners::ZERO,
        });
        display.push(DrawCommand::Shadow {
            rect: box_at(10.0, 10.0, 40.0, 20.0),
            radius: 6.0,
            color: Color::rgba(0, 0, 0, 80),
            corner_radius: Corners::all(4.0),
        });
        display.push(DrawCommand::PushClip {
            rect: box_at(8.0, 8.0, 60.0, 40.0),
            corner_radius: Corners::all(5.0),
        });
        display.push(DrawCommand::FillRect {
            rect: box_at(12.0, 12.0, 30.0, 16.0),
            color: Color::rgba(200, 40, 40, 255),
            corner_radius: Corners::all(3.0),
        });
        display.push(DrawCommand::StrokeRect {
            rect: box_at(12.0, 12.0, 30.0, 16.0),
            color: Color::rgba(255, 255, 255, 128),
            width: 2.0,
            corner_radius: Corners::all(3.0),
        });
        display.push(DrawCommand::TextLine {
            origin: crate::layout::Point { x: 14.0, y: 32.0 },
            content: std::sync::Arc::from("hi"),
            range: (0, 2),
            color: Color::rgba(240, 240, 240, 255),
            font: FontSpec::DEFAULT,
        });
        display.push(DrawCommand::PopClip);
        display
    }

    fn walk_runs(display: &DisplayList) -> Vec<(RunKind, u32, u32)> {
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let mut batches = FrameBatches::default();
        build_frame(
            &mut ground,
            display,
            1,
            (400, 400),
            &crate::text_engine::PixelFont,
            &crate::image_engine::RawImages::default(),
            &mut atlas,
            &mut batches,
            Some(crate::layout::Color::CANVAS),
        )
        .expect("the scene fits the atlas");
        batches.runs.iter().map(|run| (run.kind, run.base, run.count)).collect()
    }

    fn row(display: &mut DisplayList, y: f64, word: &str) {
        display.push(DrawCommand::FillRect {
            rect: Rect {
                origin: crate::layout::Point { x: 0.0, y },
                size: crate::layout::Size { width: 300.0, height: 20.0 },
            },
            color: Color::rgba(30, 30, 40, 255),
            corner_radius: Corners::ZERO,
        });
        display.push(DrawCommand::TextLine {
            origin: crate::layout::Point { x: 4.0, y: y + 2.0 },
            content: std::sync::Arc::from(word),
            range: (0, word.len()),
            color: Color::rgba(240, 240, 240, 255),
            font: FontSpec::DEFAULT,
        });
    }

    #[test]
    fn a_turned_line_rides_the_atlas_where_the_compositor_blits_it() {
        let font = FontSpec::DEFAULT;
        let pivot = crate::layout::Point { x: 30.25, y: 90.5 };
        let turn = crate::angle::QuarterTurn::Counterclockwise;
        let display = DisplayList::from(vec![DrawCommand::TurnedText {
            pivot,
            content: std::sync::Arc::from("Axis"),
            range: (0, 4),
            color: Color::rgba(20, 30, 40, 255),
            font,
            turn,
        }]);
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let mut batches = FrameBatches::default();
        build_frame(
            &mut ground,
            &display,
            2,
            (200, 240),
            &crate::text_engine::PixelFont,
            &crate::image_engine::RawImages::default(),
            &mut atlas,
            &mut batches,
            Some(crate::layout::Color::CANVAS),
        )
        .expect("the line fits the atlas");
        // the bytes and the corner the CPU compositor uses
        let upright = crate::text_engine::PixelFont
            .raster_line("Axis", &font, Color::rgba(20, 30, 40, 255), 2)
            .expect("the house font paints");
        let turned = crate::raster::turn_raster(&upright, turn);
        let (x, y) = turned_corner(pivot, (upright.width, upright.height, upright.baseline), turn, 2);
        assert_eq!(batches.sprites.len(), 1, "one tile: the turned line is narrow");
        assert_eq!(
            batches.sprites[0].dest,
            [x as f32, y as f32, (x + turned.width as i64) as f32, (y + turned.height as i64) as f32],
            "the sprite stands where the compositor blits",
        );
        let (_, _, w, h, _) = ground.uploads[0];
        assert_eq!((w as usize, h as usize), (turned.width, turned.height), "the atlas holds the turned raster");
        // an upright line of the same words is another entry, untouched
        let upright_entry = atlas
            .resolve("Axis", &font, Color::rgba(20, 30, 40, 255), 2, None, &crate::text_engine::PixelFont)
            .expect("paints");
        assert_eq!((upright_entry.line.width, upright_entry.line.height), (upright.width, upright.height));
    }

    #[test]
    fn rows_that_do_not_touch_fold_into_one_run_of_each_kind() {
        let mut display = DisplayList::default();
        for at in 0..10 {
            row(&mut display, at as f64 * 24.0, "row");
        }
        let runs = walk_runs(&display);
        assert_eq!(runs.len(), 2, "every background in one run, every label in another: {runs:?}");
        assert_eq!(runs[0], (RunKind::Rects, 0, 10));
        assert_eq!(runs[1].0, RunKind::Sprites);
    }

    #[test]
    fn a_rect_over_earlier_text_keeps_its_place_in_paint_order() {
        let mut display = DisplayList::default();
        row(&mut display, 0.0, "under");
        // a veil over the label: it must be drawn after it
        display.push(DrawCommand::FillRect {
            rect: Rect {
                origin: crate::layout::Point { x: 0.0, y: 0.0 },
                size: crate::layout::Size { width: 300.0, height: 20.0 },
            },
            color: Color::rgba(0, 0, 0, 128),
            corner_radius: Corners::ZERO,
        });
        let runs = walk_runs(&display);
        assert_eq!(runs.len(), 3, "rect, label, then the veil: {runs:?}");
        assert_eq!(runs[0], (RunKind::Rects, 0, 1));
        assert_eq!(runs[1].0, RunKind::Sprites);
        assert_eq!(runs[2], (RunKind::Rects, 1, 1));
    }

    #[test]
    fn the_walk_says_the_same_bytes_to_every_tier() {
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let mut batches = FrameBatches::default();
        build_frame(
            &mut ground,
            &scene(),
            2,
            (200, 120),
            &crate::text_engine::PixelFont,
            &crate::image_engine::RawImages::default(),
            &mut atlas,
            &mut batches,
            Some(crate::layout::Color::CANVAS),
        )
        .expect("the scene fits the atlas");

        // three rect kinds and no more: the fill, the halo, the ring,
        // and the fill inside the cut
        assert_eq!(batches.rects.len(), 4, "one instance per rect command");
        assert!(!batches.sprites.is_empty(), "the label rode the atlas");
        assert!(batches.glass.is_empty(), "no pane in this scene");

        // slot 0 is the straight cut, and the rounded clip interned once
        assert_eq!(batches.rounds.len(), 2, "NO_ROUND, then the one curve");
        assert_eq!(batches.rounds[0], NO_ROUND);
        assert_eq!(batches.rounds[1].radii, [10.0, 10.0, 10.0, 10.0], "5 points at scale 2");

        // the runs break where the KIND changes and where the CUT does,
        // never in between
        let shape: Vec<(RunKind, u32, u32)> =
            batches.runs.iter().map(|run| (run.kind, run.count, run.round)).collect();
        assert_eq!(
            shape,
            vec![
                (RunKind::Rects, 2, 0),
                (RunKind::Rects, 2, 1),
                (RunKind::Sprites, batches.sprites.len() as u32, 1),
            ],
            "the fill and halo outside the cut, then the pair inside it, then the label"
        );

        // the tiles never overlap and never leave the atlas
        for (x, y, w, h, _) in &ground.uploads {
            assert!(x + w <= ATLAS_INITIAL_SIZE && y + h <= ATLAS_INITIAL_SIZE);
        }

        // the number a tier on another machine can compare against
        let first = batches.checksum();
        let mut again = FrameBatches::default();
        let mut ground2 = RecordingGround::default();
        let mut atlas2 = RunAtlas::new();
        build_frame(
            &mut ground2,
            &scene(),
            2,
            (200, 120),
            &crate::text_engine::PixelFont,
            &crate::image_engine::RawImages::default(),
            &mut atlas2,
            &mut again,
            Some(crate::layout::Color::CANVAS),
        )
        .expect("the scene fits the atlas");
        assert_eq!(first, again.checksum(), "the same scene is the same bytes");
    }

    #[test]
    fn a_warm_frame_uploads_nothing_new() {
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let mut batches = FrameBatches::default();
        let walk = |ground: &mut RecordingGround, atlas: &mut RunAtlas, batches: &mut FrameBatches| {
            build_frame(
                ground,
                &scene(),
                2,
                (200, 120),
                &crate::text_engine::PixelFont,
                &crate::image_engine::RawImages::default(),
                atlas,
                batches,
                Some(crate::layout::Color::CANVAS),
            )
            .expect("the scene fits the atlas");
        };
        walk(&mut ground, &mut atlas, &mut batches);
        let cold = ground.uploads.len();
        assert!(cold > 0, "the first frame cut the tiles");
        walk(&mut ground, &mut atlas, &mut batches);
        assert_eq!(ground.uploads.len(), cold, "a warm frame re-cuts nothing");
    }

    #[test]
    fn a_line_outside_the_clip_is_never_rastered() {
        // a scroll region: one clip, and a long column of lines of which a
        // few show. Lines far outside never reach the atlas — and what is
        // drawn is the very same bytes as a list that never held them.
        let clip = Rect {
            origin: crate::layout::Point { x: 10.0, y: 1100.0 },
            size: crate::layout::Size { width: 120.0, height: 60.0 },
        };
        let column = |rows: std::ops::Range<usize>| {
            let mut display = DisplayList::default();
            display.push(DrawCommand::PushClip { rect: clip, corner_radius: Corners::ZERO });
            for row in rows {
                let label = format!("row {row:03}");
                display.push(DrawCommand::TextLine {
                    origin: crate::layout::Point { x: 12.0, y: row as f64 * 20.0 },
                    range: (0, label.len()),
                    content: std::sync::Arc::from(label),
                    color: Color::rgba(240, 240, 240, 255),
                    font: FontSpec::DEFAULT,
                });
            }
            // and one line far to the RIGHT of the clip, on a row that shows
            let aside = "aside";
            display.push(DrawCommand::TextLine {
                origin: crate::layout::Point { x: 400.0, y: 1120.0 },
                range: (0, aside.len()),
                content: std::sync::Arc::from(aside),
                color: Color::rgba(240, 240, 240, 255),
                font: FontSpec::DEFAULT,
            });
            display.push(DrawCommand::PopClip);
            display
        };
        let walk = |display: &DisplayList| {
            let mut ground = RecordingGround::default();
            let mut atlas = RunAtlas::new();
            let mut batches = FrameBatches::default();
            build_frame(
                &mut ground,
                display,
                2,
                (300, 2400),
                &crate::text_engine::PixelFont,
                &crate::image_engine::RawImages::default(),
                &mut atlas,
                &mut batches,
                Some(crate::layout::Color::CANVAS),
            )
            .expect("the column fits the atlas");
            (ground.uploads.len(), batches.checksum())
        };

        // 200 rows at 20 pt; the clip (y 1100..1160) shows rows 55, 56, 57.
        // The far side is exact to the row a baseline snap can lift a
        // raster by: row 58, whose corner meets the clip's bottom edge, is
        // resolved and then tested exactly; no row from 59 on is. The near
        // side is a bound of 208 pt at this size: rows 45..55 are resolved
        // and then tested exactly, rows 0..45 are never resolved.
        let (uploads, picture) = walk(&column(0..200));
        let (near_uploads, near_picture) = walk(&column(45..59));
        assert_eq!(picture, near_picture, "what is drawn is the same bytes");
        assert_eq!(uploads, near_uploads, "and nothing farther reached the atlas");
        assert!(uploads <= 14, "{uploads} uploads: only the rows near the clip were resolved");
    }

    #[test]
    fn the_wire_structs_hold_their_layout() {
        // the const asserts already gate the build; this pins the numbers
        // in a place a failing CI can point at
        assert_eq!(std::mem::size_of::<RectInstance>(), 80);
        assert_eq!(std::mem::align_of::<RectInstance>(), 4);
        assert_eq!(std::mem::size_of::<SpriteInstance>(), 64);
        assert_eq!(std::mem::size_of::<RoundClip>(), 32);
    }

    #[test]
    fn shelves_place_reset_and_reuse() {
        // the pure allocator: a shelf opens a quarter taller than its
        // first tile, takes tiles down to two thirds of its height, the
        // lowest taker wins, refusal at the brim, a clean slate after reset
        let mut packer = ShelfPacker::new(64, 64);
        assert_eq!(packer.place(20, 12), Some((0, 0)), "the first shelf: 15 rows for a 12");
        assert_eq!(packer.place(20, 10), Some((20, 0)), "a 10 rides the 15 shelf");
        assert_eq!(packer.place(20, 9), Some((0, 15)), "a 9 is under two thirds of 15: a new shelf");
        assert_eq!(packer.place(20, 15), Some((40, 0)), "exact height still exact");
        assert_eq!(packer.place(20, 11), Some((20, 15)), "an 11 rides the 11 shelf");
        assert_eq!(packer.place(20, 12), Some((0, 26)), "no room left on the 15 shelf: a new one");
        assert_eq!(packer.place(20, 10), Some((40, 15)), "the lowest taker wins: the 11, not the 15");
        assert_eq!(packer.place(65, 1), None, "wider than the atlas never fits");
        packer.reset();
        assert_eq!(packer.place(64, 64), Some((0, 0)), "reset reclaims everything; headroom stops at the brim");
        assert_eq!(packer.place(1, 1), None, "the atlas is full below");
    }

    #[test]
    fn a_hundred_heights_share_a_dozen_shelves() {
        // the Atrium floor at scale 2 cuts hundreds of tiles of nearly as
        // many heights — and ascending is the order a shelf likes least,
        // every tile taller than every shelf so far
        let mut packer = ShelfPacker::new(ATLAS_MAX_SIZE, ATLAS_MAX_SIZE);
        let mut shelves = 0;
        for height in (20..=218).step_by(2) {
            let before = packer.next_y;
            assert!(packer.place(40, height).is_some(), "a {height}-row tile found no shelf");
            shelves += usize::from(packer.next_y != before);
        }
        assert!(
            shelves <= 12 && packer.next_y <= 1200,
            "{shelves} shelves over {} rows for a hundred heights",
            packer.next_y
        );
    }

    /// A 32×32 gradient in the house raw format, under `key`.
    fn photo(key: u64) -> ImageSource {
        let mut rgba = Vec::with_capacity(32 * 32 * 4);
        for y in 0..32u32 {
            for x in 0..32u32 {
                rgba.extend_from_slice(&[(x * 8) as u8, (y * 8) as u8, 128, 255]);
            }
        }
        ImageSource::bytes_keyed(key, RawImages::encode(32, 32, &rgba))
    }

    /// `count` photos of one logical size, keys from `first_key`, all at
    /// the origin — the atlas sees every one, the target need not.
    fn photos(count: u64, first_key: u64, size: (f64, f64)) -> DisplayList {
        let mut display = DisplayList::default();
        for key in first_key..first_key + count {
            display.push(DrawCommand::Image {
                rect: crate::layout::Rect {
                    origin: crate::layout::Point { x: 0.0, y: 0.0 },
                    size: crate::layout::Size { width: size.0, height: size.1 },
                },
                source: photo(key),
                placement: ImagePlacement::Pixel,
            });
        }
        display
    }

    /// The tiers' retry loop: walk; on overflow reset (growing once) and
    /// walk again, twice. `false` = the frame never walked whole.
    fn present(ground: &mut RecordingGround, atlas: &mut RunAtlas, display: &DisplayList) -> bool {
        let mut batches = FrameBatches::default();
        for attempt in 0..4 {
            let walked = build_frame(
                ground,
                display,
                2,
                (1000, 250),
                &crate::text_engine::PixelFont,
                &RawImages::default(),
                atlas,
                &mut batches,
                Some(crate::layout::Color::CANVAS),
            );
            match walked {
                Ok(()) => return true,
                Err(AtlasFull) if attempt < 3 => atlas.reset(ground, true),
                Err(AtlasFull) => return false,
            }
        }
        false
    }

    #[test]
    fn a_frame_of_more_big_images_than_the_cap_keeps_every_one() {
        // twelve 40×130pt photos: 80×260 physical, each taller than a
        // shelf, more of them than the cap. The cap is a retention budget
        // between frames, not a limit on a frame
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let crowd = photos(12, 10, (40.0, 130.0));
        assert!(present(&mut ground, &mut atlas, &crowd), "the frame walked whole");
        assert_eq!(atlas.dedicated.len(), 12, "every photo keeps its texture");
        let minted = ground.dedicated.len();
        assert!(present(&mut ground, &mut atlas, &crowd));
        assert_eq!(ground.dedicated.len(), minted, "a warm frame past the cap mints nothing");
        // twelve OTHER photos: the first twelve are stale, the collector runs
        assert!(present(&mut ground, &mut atlas, &photos(12, 50, (40.0, 130.0))));
        assert_eq!(atlas.dedicated.len(), 12, "the collector took the stale textures");
        assert_eq!(ground.dedicated.len(), 12, "and the ground dropped them");
    }

    /// One picture placed between pixels, walked once at 2×: the sprites
    /// it became and the ground that took them.
    fn subpixel_sprites(capable: bool, origin: (f64, f64), size: (f64, f64)) -> (Vec<SpriteInstance>, RecordingGround) {
        let mut display = DisplayList::default();
        display.push(DrawCommand::Image {
            rect: crate::layout::Rect {
                origin: crate::layout::Point { x: origin.0, y: origin.1 },
                size: crate::layout::Size { width: size.0, height: size.1 },
            },
            source: photo(77),
            placement: ImagePlacement::Subpixel,
        });
        let mut ground = RecordingGround { subpixel: capable, ..RecordingGround::default() };
        let mut atlas = RunAtlas::new();
        let mut batches = FrameBatches::default();
        build_frame(
            &mut ground,
            &display,
            2,
            (4000, 1000),
            &crate::text_engine::PixelFont,
            &RawImages::default(),
            &mut atlas,
            &mut batches,
            Some(crate::layout::Color::CANVAS),
        )
        .expect("the frame walks");
        (batches.sprites.clone(), ground)
    }

    #[test]
    fn a_tier_that_places_between_pixels_gets_the_fraction() {
        // 10.25 pt at 2× is 20.5 px: the sprite keeps the half
        let (sprites, _) = subpixel_sprites(true, (10.25, 3.0), (16.0, 16.0));
        assert_eq!(sprites.len(), 1, "a picture between pixels is one sprite");
        assert_eq!(sprites[0].dest, [20.5, 6.0, 52.5, 38.0]);
        assert_eq!(sprites[0].tex[2] - sprites[0].tex[0], 32.0, "over the picture's one tile");
        // a tier that cannot snaps it, as any other picture
        let (snapped, _) = subpixel_sprites(false, (10.25, 3.0), (16.0, 16.0));
        assert_eq!(snapped[0].dest, [21.0, 6.0, 53.0, 38.0]);
        // and on the grid the fraction is nothing to keep
        let (whole, _) = subpixel_sprites(true, (10.5, 3.0), (16.0, 16.0));
        assert_eq!(whole[0].dest, [21.0, 6.0, 53.0, 38.0]);
    }

    #[test]
    fn a_wide_picture_between_pixels_takes_one_texture_not_chunks() {
        // 1100 pt × 20 pt at 2×: 2200 px wide, a shelf would cut it in three
        let (snapped, chunked) = subpixel_sprites(false, (0.25, 0.0), (1100.0, 20.0));
        assert_eq!(snapped.len(), 3, "snapped, the chunks join texel for texel");
        assert!(chunked.dedicated.is_empty());
        let (sprites, ground) = subpixel_sprites(true, (0.25, 0.0), (1100.0, 20.0));
        assert_eq!(sprites.len(), 1, "between pixels a seam would blend twice");
        assert_eq!(ground.dedicated.len(), 1, "so the picture takes a texture of its own");
        assert_eq!(sprites[0].dest[0], 0.5);
    }

    fn premultiplied(key: u64, size: (u32, u32)) -> ImageSource {
        let texel = [40, 20, 10, 80];
        ImageSource::rgba_premultiplied(key, size, texel.repeat((size.0 * size.1) as usize))
    }

    fn walked(commands: Vec<DrawCommand>) -> (FrameBatches, RecordingGround) {
        let display = DisplayList::from(commands);
        let mut ground = RecordingGround { subpixel: true, ..RecordingGround::default() };
        let mut atlas = RunAtlas::new();
        let mut batches = FrameBatches::default();
        build_frame(
            &mut ground,
            &display,
            1,
            (2000, 2000),
            &crate::text_engine::PixelFont,
            &RawImages::default(),
            &mut atlas,
            &mut batches,
            Some(crate::layout::Color::CANVAS),
        )
        .expect("the frame walks");
        (batches, ground)
    }

    /// A premultiplied picture rides runs of its own, from the shelves or
    /// from a texture of its own, and on the grid even where its tier
    /// could place it between pixels.
    #[test]
    fn a_premultiplied_picture_rides_runs_of_its_own_on_the_grid() {
        let (batches, ground) = walked(vec![
            DrawCommand::Image {
                rect: at(10.25, 3.5, 16.0, 16.0),
                source: premultiplied(1, (16, 16)),
                placement: ImagePlacement::Subpixel,
            },
            DrawCommand::Image {
                rect: at(0.0, 40.0, 600.0, 512.0),
                source: premultiplied(2, (600, 512)),
                placement: ImagePlacement::Pixel,
            },
        ]);
        let kinds: Vec<RunKind> = batches.runs.iter().map(|run| run.kind).collect();
        assert_eq!(kinds, [RunKind::Premultiplied, RunKind::PremultipliedTexture(0)]);
        assert_eq!(batches.sprites[0].dest, [10.0, 4.0, 26.0, 20.0], "snapped, as the raster lays it");
        assert_eq!(ground.dedicated.len(), 1);
    }

    /// Turned, the same picture is read by a shader that blends straight:
    /// it shows its straight twin there, kept in a slot of its own.
    #[test]
    fn a_turned_premultiplied_picture_reads_its_straight_twin() {
        let source = premultiplied(3, (16, 16));
        let (batches, ground) = walked(vec![
            DrawCommand::Image { rect: at(0.0, 0.0, 16.0, 16.0), source: source.clone(), placement: ImagePlacement::Pixel },
            DrawCommand::Sprite {
                rect: at(40.0, 0.0, 16.0, 16.0),
                source,
                transform: crate::layout::Affine::translation(3.0, 2.0),
                opacity: 1.0,
            },
        ]);
        let kinds: Vec<RunKind> = batches.runs.iter().map(|run| run.kind).collect();
        assert_eq!(kinds, [RunKind::Premultiplied, RunKind::Turned]);
        assert_eq!(ground.uploads.len(), 2, "two readings of one picture, two tiles");
    }

    /// One feed over `rect`, as a frame to walk.
    fn feed_frame(feed: &crate::image_engine::ImageFeed, size: (f64, f64)) -> DisplayList {
        let mut display = DisplayList::default();
        display.push(DrawCommand::Image {
            rect: crate::layout::Rect {
                origin: crate::layout::Point { x: 10.0, y: 10.0 },
                size: crate::layout::Size { width: size.0, height: size.1 },
            },
            source: feed.source(),
            placement: ImagePlacement::Pixel,
        });
        display
    }

    /// A new frame of `w`×`h` for `feed`, with `tint` in every byte.
    fn push_frame(feed: &crate::image_engine::ImageFeed, (w, h): (u32, u32), tint: u8) {
        feed.push((w, h), vec![tint; w as usize * h as usize * 4]);
    }

    #[test]
    fn a_feed_keeps_one_texture_across_a_hundred_generations() {
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let feed = crate::image_engine::ImageFeed::new();
        for generation in 0..100u8 {
            push_frame(&feed, (64, 36), generation);
            assert!(present(&mut ground, &mut atlas, &feed_frame(&feed, (600.0, 338.0))));
        }
        assert_eq!(ground.live.len(), 1, "one texture for one feed");
        assert_eq!(ground.live[0], (ground.live[0].0, 64, 36), "sized to the PICTURE, not the box");
        assert_eq!(ground.live_updates, 100, "every generation replaced its bytes");
        assert!(ground.dedicated.is_empty(), "a feed is never a dedicated texture");
        assert!(atlas.dedicated.is_empty() && atlas.images.is_empty());
        assert_eq!(ground.drops, 0, "and never a reset");
    }

    #[test]
    fn a_still_feed_uploads_nothing() {
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let feed = crate::image_engine::ImageFeed::new();
        push_frame(&feed, (8, 8), 7);
        let frame = feed_frame(&feed, (80.0, 80.0));
        assert!(present(&mut ground, &mut atlas, &frame));
        assert!(present(&mut ground, &mut atlas, &frame));
        assert!(present(&mut ground, &mut atlas, &frame));
        assert_eq!(ground.live_updates, 1, "the same generation is read as it is");
    }

    #[test]
    fn a_reset_asks_the_feeds_for_their_bytes_again() {
        // a tier whose reset threw the frame's uploads away must not be
        // left with a texture that never got its generation's bytes
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let feed = crate::image_engine::ImageFeed::new();
        push_frame(&feed, (8, 8), 1);
        let frame = feed_frame(&feed, (80.0, 80.0));
        assert!(present(&mut ground, &mut atlas, &frame));
        assert_eq!(ground.live_updates, 1);
        atlas.reset(&mut ground, false);
        assert_eq!(ground.live.len(), 1, "the reset leaves the feed's texture standing");
        assert!(present(&mut ground, &mut atlas, &frame));
        assert_eq!(ground.live_updates, 2, "and its bytes were uploaded again");
        assert!(present(&mut ground, &mut atlas, &frame));
        assert_eq!(ground.live_updates, 2, "once");
    }

    #[test]
    fn losing_the_shared_atlas_keeps_dedicated_images_and_uploaded_feeds() {
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let feed = crate::image_engine::ImageFeed::new();
        push_frame(&feed, (8, 8), 7);
        let mut frame = photos(2, 10, (40.0, 130.0));
        frame.extend(photos(1, 20, (16.0, 16.0)));
        frame.extend(feed_frame(&feed, (80.0, 80.0)));
        frame.extend(scene());
        assert!(present(&mut ground, &mut atlas, &frame));
        assert!(!atlas.entries.is_empty() && !atlas.images.is_empty());
        let dedicated = ground.dedicated.clone();
        let uploads = ground.uploads.len();
        let feeds = ground.live_updates;

        atlas.reset_shared();

        assert!(atlas.inks.is_empty() && atlas.images.is_empty());
        assert_eq!(ground.dedicated, dedicated);
        assert!(present(&mut ground, &mut atlas, &frame));
        assert!(ground.uploads.len() > uploads, "shared pixels must be restored");
        assert_eq!(ground.dedicated, dedicated, "independent textures stay resident");
        assert_eq!(ground.live_updates, feeds, "uploaded feeds need no new copy");
    }

    #[test]
    fn a_feed_that_changes_size_takes_a_new_texture() {
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let feed = crate::image_engine::ImageFeed::new();
        push_frame(&feed, (64, 36), 1);
        assert!(present(&mut ground, &mut atlas, &feed_frame(&feed, (300.0, 200.0))));
        push_frame(&feed, (32, 18), 2);
        assert!(present(&mut ground, &mut atlas, &feed_frame(&feed, (300.0, 200.0))));
        assert_eq!(ground.live.len(), 1);
        assert_eq!((ground.live[0].1, ground.live[0].2), (32, 18));
        assert_eq!(ground.live_drops, 1, "the old size was given back");
    }

    #[test]
    fn a_feed_beside_a_crowd_never_asks_the_collector() {
        // twelve photos over the dedicated cap, warm, and a feed changing
        // under them every frame: the collector has stale textures to
        // take only if something asks — and a feed never asks
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let feed = crate::image_engine::ImageFeed::new();
        for generation in 0..20u8 {
            push_frame(&feed, (64, 36), generation);
            let mut frame = photos(12, 10, (40.0, 130.0));
            frame.extend(feed_frame(&feed, (200.0, 112.0)));
            assert!(present(&mut ground, &mut atlas, &frame));
        }
        assert_eq!(atlas.reset_walk, 0, "no walk ever reset the atlas");
        assert_eq!(ground.drops, 0);
        assert_eq!(atlas.dedicated.len(), 12);
        assert_eq!(ground.live_updates, 20);
    }

    #[test]
    fn an_idle_feed_retires_after_its_grace() {
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let feed = crate::image_engine::ImageFeed::new();
        push_frame(&feed, (8, 8), 1);
        assert!(present(&mut ground, &mut atlas, &feed_frame(&feed, (80.0, 80.0))));
        let empty = DisplayList::default();
        for _ in 0..LIVE_IDLE_WALKS {
            assert!(present(&mut ground, &mut atlas, &empty));
        }
        assert_eq!(ground.live.len(), 1, "within the grace the texture stands");
        assert!(present(&mut ground, &mut atlas, &empty));
        assert!(ground.live.is_empty(), "one walk past it, the texture is given back");
        assert!(atlas.live.is_empty());
    }

    #[test]
    fn a_feed_is_its_own_run_kind() {
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let mut batches = FrameBatches::default();
        let feed = crate::image_engine::ImageFeed::new();
        push_frame(&feed, (64, 36), 1);
        build_frame(
            &mut ground,
            &feed_frame(&feed, (600.0, 338.0)),
            2,
            (2000, 1000),
            &crate::text_engine::PixelFont,
            &RawImages::default(),
            &mut atlas,
            &mut batches,
            Some(crate::layout::Color::CANVAS),
        )
        .expect("the frame walks");
        assert_eq!(batches.runs.len(), 1);
        assert_eq!(batches.runs[0].kind, RunKind::Live(0));
        assert_eq!(batches.textures.len(), 1);
        let sprite = &batches.sprites[0];
        assert_eq!(sprite.tex, [0.0, 0.0, 64.0, 36.0], "the texels are the picture's");
        assert_eq!(sprite.dest, [20.0, 20.0, 1220.0, 696.0], "the box is the destination's");
    }

    #[test]
    fn a_full_shelf_on_a_fresh_walk_sends_the_image_to_its_own_texture() {
        // seventy 500×125pt photos: 1000×250 physical, shelf-sized every
        // one, and more of them than 4096 rows of shelves hold
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        assert!(
            present(&mut ground, &mut atlas, &photos(70, 100, (500.0, 125.0))),
            "the frame walked whole"
        );
        assert_eq!(atlas.size, ATLAS_MAX_SIZE, "the atlas grew to its largest");
        assert_eq!(atlas.images.len() + atlas.dedicated.len(), 70, "every photo is somewhere");
        assert!(!atlas.dedicated.is_empty(), "the overflow took textures of its own");
        assert!(atlas.images.len() >= 40, "the shelves took their share: {}", atlas.images.len());
    }


    #[test]
    fn overlapping_panes_break_the_batch_and_apart_ones_share_it() {
        // one batch reads ONE capture of the scene: two panes that
        // touch take two batches, two that never meet take one
        // each pane reads its box and three px of lens around it
        let reads = |pane: Box4| (pane.0 - 3, pane.1 - 3, pane.2 + 3, pane.3 + 3);
        let batch = |first: Box4, second: Box4| {
            let mut runs: Vec<DrawRun> = Vec::new();
            let mut open: Option<Box4> = None;
            note_glass(&mut runs, 0, 0, first, reads(first), 1, &mut open);
            note_glass(&mut runs, 0, 1, second, reads(second), 2, &mut open);
            runs
        };
        let apart = batch((0, 0, 10, 10), (20, 20, 30, 30));
        assert_eq!(apart.len(), 1, "panes that never meet share one capture");
        assert_eq!(apart[0].count, 2);
        assert_eq!(apart[0].levels, 2, "the batch digs as deep as its deepest pane");
        assert_eq!(apart[0].reads, (-3, -3, 33, 33), "one capture holds what both panes read");

        let over = batch((0, 0, 20, 20), (10, 10, 30, 30));
        assert_eq!(over.len(), 2, "glass over glass takes a capture of its own");
        assert_eq!(over[1].levels, 2);
        assert_eq!(over[0].reads, (-3, -3, 23, 23));
        assert_eq!(over[1].reads, (7, 7, 33, 33), "its capture holds its own pane alone");
    }

    /// A veil, a knockout in the middle of it, and the veil that replaces
    /// it there — walked over a ground.
    fn replaced_walk(floor: Option<Color>) -> FrameBatches {
        let knocked = at(10.0, 10.0, 50.0, 50.0);
        let mut display = DisplayList::default();
        display.push(DrawCommand::FillRect {
            rect: at(0.0, 0.0, 100.0, 100.0),
            color: Color::rgba(255, 255, 255, 128),
            corner_radius: Corners::ZERO,
        });
        display.push(DrawCommand::Knockout { rect: knocked, corner_radius: Corners::ZERO, opacity: 0.5 });
        display.push(DrawCommand::FillRect {
            rect: knocked,
            color: Color::rgba(0, 0, 255, 128),
            corner_radius: Corners::ZERO,
        });
        // and one that takes nothing away is no instance at all
        display.push(DrawCommand::Knockout { rect: knocked, corner_radius: Corners::ZERO, opacity: 0.0 });
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let mut batches = FrameBatches::default();
        build_frame(
            &mut ground,
            &display,
            1,
            (400, 400),
            &crate::text_engine::PixelFont,
            &crate::image_engine::RawImages::default(),
            &mut atlas,
            &mut batches,
            floor,
        )
        .expect("the scene fits the atlas");
        batches
    }

    /// Over a solid canvas a knockout is the canvas painted at its
    /// strength: an ordinary rect in the ordinary run, so a tier that
    /// never presents a translucent target draws it with what it has.
    #[test]
    fn a_knockout_over_a_solid_floor_is_a_rect_of_the_canvas() {
        let canvas = Color::hex(0x101014);
        let batches = replaced_walk(Some(canvas));
        let kinds: Vec<(RunKind, u32)> = batches.runs.iter().map(|run| (run.kind, run.count)).collect();
        assert_eq!(kinds, vec![(RunKind::Rects, 3)], "one run of rects, nothing else");
        assert_eq!(batches.rects[1].color, [canvas.r, canvas.g, canvas.b, 128]);
    }

    /// Over a clear ground it is a run of its own between the paint under
    /// it and the paint that replaces: the tier draws it with its erase
    /// blend, which reads the alpha alone.
    #[test]
    fn a_knockout_over_a_clear_ground_is_a_run_of_its_own() {
        let batches = replaced_walk(None);
        let kinds: Vec<(RunKind, u32, u32)> =
            batches.runs.iter().map(|run| (run.kind, run.base, run.count)).collect();
        assert_eq!(
            kinds,
            vec![(RunKind::Rects, 0, 1), (RunKind::Knockout, 1, 1), (RunKind::Rects, 2, 1)],
            "paint order holds: under, taken away, replaced"
        );
        assert_eq!(batches.rects[1].color, [0, 0, 0, 128]);
    }

    /// A pane that shares takes a run of its own that rebuilds nothing,
    /// and the run that took the capture is raised to hold what it reads:
    /// as deep as the deeper of the two, as wide as both.
    #[test]
    fn a_pane_that_shares_rides_the_capture_already_taken() {
        let outer = at(40.0, 40.0, 200.0, 160.0);
        let inner = at(60.0, 60.0, 120.0, 80.0);
        let shared = |shares: bool| {
            let mut display = DisplayList::default();
            display.push(DrawCommand::Backdrop {
                rect: outer,
                glass: crate::layout::Glass::regular().blur(2.0).resolve(outer),
                corner_radius: Corners::ZERO,
            });
            display.push(DrawCommand::Backdrop {
                rect: inner,
                glass: crate::layout::GlassPaint {
                    shares,
                    ..crate::layout::Glass::frosted().resolve(inner)
                },
                corner_radius: Corners::ZERO,
            });
            let mut ground = RecordingGround::default();
            let mut atlas = RunAtlas::new();
            let mut batches = FrameBatches::default();
            build_frame(
                &mut ground,
                &display,
                1,
                (400, 400),
                &crate::text_engine::PixelFont,
                &crate::image_engine::RawImages::default(),
                &mut atlas,
                &mut batches,
                Some(Color::CANVAS),
            )
            .expect("the scene fits the atlas");
            batches.runs
        };
        let (apart, together) = (shared(false), shared(true));
        assert_eq!(apart.iter().map(|run| run.reuse).collect::<Vec<_>>(), vec![false, false]);
        assert_eq!(together.iter().map(|run| run.reuse).collect::<Vec<_>>(), vec![false, true]);
        assert_eq!(
            together[0].levels,
            apart[0].levels.max(apart[1].levels),
            "the capture digs as deep as the pane that shares it needs"
        );
        assert_eq!(together[0].reads, box_union(apart[0].reads, apart[1].reads));
        assert_eq!((together[1].base, together[1].count), (1, 1));

        // a pane that shares with no capture before it takes its own
        let mut display = DisplayList::default();
        display.push(DrawCommand::Backdrop {
            rect: inner,
            glass: crate::layout::GlassPaint { shares: true, ..crate::layout::Glass::frosted().resolve(inner) },
            corner_radius: Corners::ZERO,
        });
        assert_eq!(glass_batches(&display), vec![1]);
    }

    /// The glass batches of a display list: each one's pane count.
    fn glass_batches(display: &DisplayList) -> Vec<u32> {
        walk_runs(display)
            .into_iter()
            .filter(|(kind, _, _)| *kind == RunKind::Glass)
            .map(|(_, _, count)| count)
            .collect()
    }

    fn at(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect {
            origin: crate::layout::Point { x, y },
            size: crate::layout::Size { width: w, height: h },
        }
    }

    fn pane(rect: Rect) -> DrawCommand {
        DrawCommand::Backdrop {
            rect,
            glass: crate::layout::Glass::frosted().resolve(rect),
            corner_radius: Corners::ZERO,
        }
    }

    #[test]
    fn paint_that_paints_nothing_leaves_the_batch_whole_and_paint_splits_it() {
        // a view's clear background between two panes is no instance:
        // the panes share one capture. Ink between them is paint the
        // second one reads, so it takes a capture of its own
        let between = |color: Color| {
            DisplayList::from(vec![
                pane(at(10.0, 10.0, 40.0, 40.0)),
                DrawCommand::FillRect { rect: at(10.0, 10.0, 40.0, 40.0), color, corner_radius: Corners::ZERO },
                DrawCommand::StrokeRect {
                    rect: at(10.0, 10.0, 40.0, 40.0),
                    color,
                    width: 1.0,
                    corner_radius: Corners::ZERO,
                },
                DrawCommand::Shadow { rect: at(10.0, 10.0, 40.0, 40.0), radius: 4.0, color, corner_radius: Corners::ZERO },
                pane(at(100.0, 10.0, 40.0, 40.0)),
            ])
        };
        assert_eq!(glass_batches(&between(Color::rgba(255, 255, 255, 0))), vec![2]);
        assert_eq!(
            walk_runs(&between(Color::rgba(255, 255, 255, 0))).len(),
            1,
            "a clear fill, stroke or shadow draws no instance at all"
        );
        assert_eq!(glass_batches(&between(Color::rgba(255, 255, 255, 1))), vec![1, 1]);
    }

    #[test]
    fn a_pane_faded_out_takes_no_capture_and_one_fading_carries_its_opacity() {
        // a pane over another would take a capture of its own; faded to
        // nothing it lands nothing, so it is no instance at all
        let over = |opacity: f64| {
            let rect = at(20.0, 20.0, 40.0, 40.0);
            let mut glass = crate::layout::Glass::frosted().resolve(rect);
            glass.opacity = opacity;
            let display = DisplayList::from(vec![
                pane(at(10.0, 10.0, 40.0, 40.0)),
                DrawCommand::Backdrop { rect, glass, corner_radius: Corners::ZERO },
            ]);
            let mut batches = FrameBatches::default();
            build_frame(
                &mut RecordingGround::default(),
                &display,
                1,
                (400, 400),
                &crate::text_engine::PixelFont,
                &crate::image_engine::RawImages::default(),
                &mut RunAtlas::new(),
                &mut batches,
                Some(crate::layout::Color::CANVAS),
            )
            .expect("the scene fits the atlas");
            (glass_batches(&display), batches.glass.iter().map(|pane| pane.opacity).collect::<Vec<_>>())
        };
        assert_eq!(over(0.0), (vec![1], vec![1.0]), "a pane at none is not drawn");
        assert_eq!(over(0.3), (vec![1, 1], vec![1.0, 0.3]), "a fading pane carries how much of it lands");
    }

    #[test]
    fn the_rows_of_one_shape_share_a_batch_by_the_quads_they_draw() {
        // a tail cut into rows: each row a tall pane clipped to its own
        // row, its clear background painted after it. The boxes overlap
        // by all but a row; the quads they draw never do
        let rows = |clipped: bool| {
            let mut commands = Vec::new();
            for row in 0..6 {
                let y = 40.0 + f64::from(row) * 2.0;
                let tall = at(20.0 + f64::from(row), y - 20.0, 60.0, 42.0);
                if clipped {
                    commands.push(DrawCommand::PushClip { rect: at(0.0, y, 200.0, 2.0), corner_radius: Corners::ZERO });
                }
                commands.push(pane(tall));
                commands.push(DrawCommand::FillRect {
                    rect: tall,
                    color: Color::rgba(255, 255, 255, 0),
                    corner_radius: Corners::ZERO,
                });
                if clipped {
                    commands.push(DrawCommand::PopClip);
                }
            }
            DisplayList::from(commands)
        };
        assert_eq!(glass_batches(&rows(true)), vec![6], "the pieces of one shape read one capture");
        assert_eq!(
            glass_batches(&rows(false)),
            vec![1; 6],
            "unclipped, every pane draws over the one before and reads it"
        );
    }

    #[test]
    fn a_pane_reads_its_box_cut_by_its_clip_plus_the_reach_of_its_lens() {
        // the quad is the box cut by the clip, so the lens reads from
        // there: a pane mostly clipped away builds a small pyramid
        let at = |x: f64, y: f64, w: f64, h: f64| Rect {
            origin: crate::layout::Point { x, y },
            size: crate::layout::Size { width: w, height: h },
        };
        let glass = crate::layout::Glass::regular()
            .refraction(10.0, 8.0)
            .chromatic(0.5)
            .resolve(at(0.0, 0.0, 1.0, 1.0));
        let mut display = DisplayList::default();
        display.push(DrawCommand::FillRect {
            rect: at(0.0, 0.0, 400.0, 400.0),
            color: Color::rgba(20, 30, 40, 255),
            corner_radius: Corners::ZERO,
        });
        display.push(DrawCommand::PushClip { rect: at(100.0, 100.0, 50.0, 20.0), corner_radius: Corners::ZERO });
        display.push(DrawCommand::Backdrop {
            rect: at(80.0, 90.0, 200.0, 200.0),
            glass,
            corner_radius: Corners::all(12.0),
        });
        display.push(DrawCommand::PopClip);
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let mut batches = FrameBatches::default();
        build_frame(
            &mut ground,
            &display,
            2,
            (800, 800),
            &crate::text_engine::PixelFont,
            &crate::image_engine::RawImages::default(),
            &mut atlas,
            &mut batches,
            Some(crate::layout::Color::CANVAS),
        )
        .expect("the scene fits the atlas");
        let runs: Vec<&DrawRun> = batches.runs.iter().collect();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].reads, NO_READS, "a fill reads nothing beneath it");
        assert_eq!(runs[1].kind, RunKind::Glass);
        // the clip in device px at scale 2 is (200, 200)–(300, 240); the
        // bend of 8pt is 16 px, widened by half for the fringe and two px
        // of footprint: 26
        assert_eq!(runs[1].reads, (174, 174, 326, 266));
        assert_eq!(
            runs[1].reads,
            crate::glass::read_area((200.0, 200.0, 300.0, 240.0), &glass.scaled(2.0)),
            "the walk and the rasterizer measure a pane's reach the one way"
        );
    }

    #[test]
    fn the_pane_instance_holds_its_layout() {
        // the const asserts already gate the build; this pins the
        // numbers in a place a person reads
        assert_eq!(std::mem::size_of::<GlassInstance>(), 112);
        assert_eq!(std::mem::offset_of!(GlassInstance, tint), 96);
    }

    #[test]
    fn a_shelf_nobody_read_for_a_while_is_given_back_without_a_reset() {
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let font = FontSpec::DEFAULT;
        let read = |atlas: &mut RunAtlas, ground: &mut RecordingGround, text: &str| {
            let entry = atlas.resolve(text, &font, Color::BLACK, 2, None, &crate::text_engine::PixelFont);
            let line = Rc::clone(&entry.expect("the house font paints").line);
            atlas.resolve_ink(ground, &line.glyphs[0].ink, &RawImages::default()).unwrap();
            line.glyphs[0].ink.identity()
        };
        // one walk fills shelves with runs nobody reads again — half the
        // first atlas, which is a megapixel now
        atlas.begin_walk();
        for i in 0..50 {
            read(&mut atlas, &mut ground, &format!("an old run number {i}"));
        }
        let shelves = atlas.packer.shelves.len();
        assert!(shelves >= 4, "the old runs opened shelves: {shelves}");
        let rows_used = atlas.packer.next_y;
        // the walks after it read one run each: that run's shelf stays warm
        let mut kept = 0;
        for _ in 0..=ATLAS_KEEP_WALKS {
            atlas.begin_walk();
            kept = read(&mut atlas, &mut ground, "the run still read");
        }
        assert_eq!(atlas.inks.len(), 51);
        let freed = atlas.evict_stale(ATLAS_KEEP_WALKS);
        assert!(freed >= 1, "shelves nobody read are given back: {freed}");
        assert!(freed < shelves, "the shelf of the run still read stands");
        assert_eq!(atlas.packer.next_y, rows_used, "no reset: the shelves keep their rows");
        assert_eq!(ground.drops, 0, "no reset: the texture stands");
        assert!(atlas.inks.len() < 51, "the old runs on the freed shelves are forgotten: {}", atlas.inks.len());
        assert!(atlas.inks.contains_key(&kept), "the run still read stands");
        // the freed shelves take new tiles at their left edge
        atlas.begin_walk();
        let uploads = ground.uploads.len();
        read(&mut atlas, &mut ground, "a fresh run");
        assert!(ground.uploads.len() > uploads, "the fresh run landed on a shelf");
        assert_eq!(atlas.packer.next_y, rows_used, "on a freed shelf, not a new row");
    }

    #[test]
    fn text_that_changes_colour_uploads_nothing_new() {
        /// The house font placing its letters one by one, as shapes.
        struct Letters;
        impl TextEngine for Letters {
            fn measure_line(&self, text: &str, font: &FontSpec) -> crate::text_engine::LineMetrics {
                crate::text_engine::PixelFont.measure_line(text, font)
            }
            fn raster_line(&self, _: &str, _: &FontSpec, _: Color, _: usize) -> Option<crate::text_engine::TextRaster> {
                None
            }
            fn shade(&self, _: Color) -> Color {
                Color::BLACK
            }
            fn line_glyphs(&self, text: &str, _: &FontSpec, _: Color, scale: usize) -> Option<Rc<TextGlyphs>> {
                thread_local! {
                    static INKS: std::cell::RefCell<HashMap<char, Ink>> = std::cell::RefCell::default();
                }
                let side = 8 * scale;
                let ink = |letter: char| {
                    let level = letter as u8;
                    let mask = crate::glyph::Coverage { width: side, height: side, alpha: vec![level; side * side] };
                    INKS.with_borrow_mut(|inks| inks.entry(letter).or_insert_with(|| Ink::Mask(std::sync::Arc::new(mask))).clone())
                };
                let glyphs = text.chars().enumerate();
                let glyphs = glyphs.map(|(at, letter)| Glyph { at: ((at * side) as i32, 0), ink: ink(letter) }).collect();
                Some(Rc::new(TextGlyphs { width: text.len() * side, height: side, baseline: side, ascent: 8.0, glyphs }))
            }
        }
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let mut walk = |text: &str, color: Color| {
            let mut display = DisplayList::default();
            display.push(DrawCommand::TextLine {
                origin: crate::layout::Point { x: 4.0, y: 4.0 },
                content: text.into(),
                range: (0, text.len()),
                color,
                font: FontSpec::DEFAULT,
            });
            let mut batches = FrameBatches::default();
            build_frame(&mut ground, &display, 2, (400, 40), &Letters, &RawImages::default(), &mut atlas, &mut batches, None)
                .expect("a short line fits");
            (ground.uploads.len(), batches.sprites.len(), batches.sprites[0].tint)
        };
        assert_eq!(walk("abab", Color::rgb(0, 0, 0)), (2, 4, [0.0, 0.0, 0.0, 1.0]));
        assert_eq!(walk("abab", Color::rgba(255, 0, 0, 51)), (2, 4, [1.0, 0.0, 0.0, 0.2]));
        assert_eq!(walk("babba", Color::WHITE).0, 2, "other words of the same letters");
        assert_eq!(walk("abc", Color::BLACK).0, 3, "one letter more, one tile more");
    }

    /// The presenters' retry loop: on overflow, the cheap road first —
    /// shelves nobody read for a while — then the drain and the reset,
    /// which `ground.drops` counts.
    fn present_as_tiers(ground: &mut RecordingGround, atlas: &mut RunAtlas, display: &DisplayList, physical: (usize, usize)) {
        let mut batches = FrameBatches::default();
        for attempt in 0..4 {
            match build_frame(ground, display, 2, physical, &crate::text_engine::PixelFont, &RawImages::default(), atlas, &mut batches, Some(crate::layout::Color::CANVAS)) {
                Ok(()) => return,
                Err(AtlasFull) if attempt == 0 && atlas.evict_stale(ATLAS_KEEP_WALKS) > 0 => {}
                Err(AtlasFull) => atlas.reset(ground, true),
            }
        }
        panic!("the frame never walked whole");
    }

    #[cfg(feature = "canvas")]
    #[test]
    fn a_blur_that_animates_keeps_one_texture_and_never_drains_the_atlas() {
        // FlexSuite's words condense: each its own `.blur(σ)`, σ easing
        // to nothing, so every frame paints new pixels. As atlas pictures
        // each frame's was a picture of its own — this one too tall for a
        // shelf, a texture of its own — and the cap on those drained the
        // atlas nearly every frame. On its feed slot it is one texture,
        // its bytes replaced in place
        use crate::prelude::*;
        let size = Size { width: 500.0, height: 125.0 };
        let runtime = crate::runtime::Runtime::new();
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let frames = 48;
        for frame in 0..frames {
            let sigma = 12.0 * (1.0 - f64::from(frame) / f64::from(frames));
            let scene = vstack!(
                text("Ok Ana, let's get you connected").font_size(44.0).blur(sigma),
                text("Read-only unless you choose otherwise.").font_size(15.0)
            );
            let display = runtime.display_frame(&scene, size);
            present_as_tiers(&mut ground, &mut atlas, &display, (1000, 250));
        }
        assert_eq!(ground.drops, 0, "no drain, no reset");
        assert!(atlas.dedicated.is_empty(), "no texture of its own per frame");
        assert_eq!(atlas.live.len(), 1, "one slot for the one blur");
        assert_eq!(ground.live.len(), 1, "one texture standing: a new size replaces the old one");
        assert!(ground.live_updates >= frames as usize - 1, "its bytes replaced as they changed: {}", ground.live_updates);
    }

    #[cfg(feature = "canvas")]
    #[test]
    fn a_blur_that_holds_still_uploads_nothing_again() {
        // the slot's generation is the picture's content: the same pixels
        // the next frame are the same generation, and the tier keeps them
        use crate::prelude::*;
        let size = Size { width: 500.0, height: 125.0 };
        let runtime = crate::runtime::Runtime::new();
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let scene = text("Ana").font_size(44.0).blur(6.0);
        for _ in 0..3 {
            let display = runtime.display_frame(&scene, size);
            present_as_tiers(&mut ground, &mut atlas, &display, (1000, 250));
        }
        assert_eq!(ground.live.len(), 1);
        assert_eq!(ground.live_updates, 1, "the first frame's bytes, and none after");
    }

    /// One picture `size` points square drawn at each veil in `alphas`,
    /// on the pixel grid.
    fn faded_photos(alphas: &[f64], size: f64) -> DisplayList {
        DisplayList::from(
            alphas
                .iter()
                .enumerate()
                .map(|(at, alpha)| DrawCommand::Image {
                    rect: crate::layout::Rect {
                        origin: crate::layout::Point { x: at as f64 * (size + 10.0), y: 0.0 },
                        size: crate::layout::Size { width: size, height: size },
                    },
                    source: photo(0xfade).faded(*alpha),
                    placement: ImagePlacement::Pixel,
                })
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn a_picture_whose_fade_moves_rides_one_slot_and_never_drains() {
        // FlexSuite's boot fades marks 343 pt square in: every veil was a
        // new picture, too tall for a shelf, a texture of its own a frame,
        // and past the cap the atlas drained every frame
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let frames = 60;
        for frame in 1..=frames {
            let display = faded_photos(&[f64::from(frame) / f64::from(frames + 1)], 200.0);
            present_as_tiers(&mut ground, &mut atlas, &display, (1000, 500));
        }
        assert_eq!(ground.drops, 0, "no drain, no reset");
        assert!(atlas.dedicated.len() <= 1, "the first sight only: {}", atlas.dedicated.len());
        assert_eq!(atlas.live.len(), 1, "one slot for the one draw");
        assert_eq!(ground.live.len(), 1);
        assert!(ground.live_updates >= frames as usize - 2, "its bytes replaced as the veil moved: {}", ground.live_updates);
    }

    #[test]
    fn a_big_picture_that_holds_still_keeps_its_texture() {
        // a dimmed photo is the same picture frame after frame: one
        // texture, uploaded once, no live slot
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        for _ in 0..10 {
            present_as_tiers(&mut ground, &mut atlas, &faded_photos(&[0.4], 200.0), (1000, 500));
        }
        assert!(atlas.live.is_empty(), "no live slot for a picture that holds still");
        assert_eq!(atlas.dedicated.len(), 1);
        assert_eq!(ground.dedicated.len(), 1, "made once");
        // on the move it takes a slot, and at rest its texture again
        for frame in 1..=6 {
            present_as_tiers(&mut ground, &mut atlas, &faded_photos(&[0.4 + 0.05 * f64::from(frame)], 200.0), (1000, 500));
        }
        assert_eq!(atlas.live.len(), 1, "on the move: a slot");
        let made = ground.dedicated.len();
        for _ in 0..(SETTLES + 3) {
            present_as_tiers(&mut ground, &mut atlas, &faded_photos(&[0.7], 200.0), (1000, 500));
        }
        assert_eq!(ground.dedicated.len(), made + 1, "at rest: a texture of its own again");
        assert_eq!(ground.drops, 0);
    }

    #[test]
    fn one_picture_faded_two_ways_in_a_frame_keeps_two_slots() {
        // two draws of one picture, each fading its own way: one slot
        // between them would carry the second veil into the first box
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        for frame in 1..=8 {
            let t = f64::from(frame) / 10.0;
            present_as_tiers(&mut ground, &mut atlas, &faded_photos(&[t, 1.0 - t * 0.5], 200.0), (1000, 500));
        }
        assert_eq!(atlas.live.len(), 2, "a slot per draw");
        let generations: Vec<u64> = atlas.live.values().map(|entry| entry.generation).collect();
        assert_ne!(generations[0], generations[1], "each holds its own picture");
        assert_eq!(ground.drops, 0);
    }

    #[test]
    fn a_big_picture_that_resizes_every_frame_rides_one_slot_and_never_drains() {
        // FlexSuite's lockup glides to its corner and shrinks: each mark
        // drawn at a new size every frame, each size a picture of its own
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        for frame in 0..60 {
            let size = 240.0 - f64::from(frame);
            present_as_tiers(&mut ground, &mut atlas, &faded_photos(&[1.0], size), (1000, 500));
        }
        assert_eq!(ground.drops, 0, "no drain, no reset");
        assert_eq!(atlas.live.len(), 1, "one slot for the one draw");
        assert!(atlas.dedicated.len() <= 1, "the first sight only");
    }

    #[test]
    fn a_texture_no_walk_read_for_a_while_is_given_back_without_a_drain() {
        // big pictures that showed once and went: past the cap, the ones
        // no frame in flight can still read make room, and the atlas
        // never drains for them
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        for key in 0..(DEDICATED_KEEP as u64 + 1) {
            let display = DisplayList::from(vec![DrawCommand::Image {
                rect: crate::layout::Rect {
                    origin: crate::layout::Point { x: 0.0, y: 0.0 },
                    size: crate::layout::Size { width: 200.0, height: 200.0 },
                },
                source: photo(0xb16 + key),
                placement: ImagePlacement::Pixel,
            }]);
            // each shows for longer than the frames in flight
            for _ in 0..=ATLAS_KEEP_WALKS {
                present_as_tiers(&mut ground, &mut atlas, &display, (1000, 500));
            }
        }
        assert_eq!(ground.drops, 0, "no drain");
        assert!(atlas.dedicated.len() <= DEDICATED_KEEP, "within the cap: {}", atlas.dedicated.len());
    }

    #[test]
    fn big_pictures_scrolled_away_keep_no_more_than_their_budget() {
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let mut last = 0;
        for key in 0..40_u64 {
            let display = DisplayList::from(vec![DrawCommand::Image {
                rect: crate::layout::Rect {
                    origin: crate::layout::Point { x: 0.0, y: 0.0 },
                    size: crate::layout::Size { width: 500.0, height: 500.0 },
                },
                source: photo(0xc16 + key),
                placement: ImagePlacement::Pixel,
            }]);
            for _ in 0..=ATLAS_KEEP_WALKS {
                present_as_tiers(&mut ground, &mut atlas, &display, (1000, 1000));
            }
            let held: u64 =
                ground.dedicated.iter().map(|(_, w, h)| u64::from(*w) * u64::from(*h) * 4).sum();
            last = held;
        }
        assert!(last > UNREAD_BYTES / 2, "a screen of them stays warm: {last}");
        atlas.rest(&mut ground);
        assert!(ground.dedicated.len() <= 2, "at rest only those just shown: {}", ground.dedicated.len());
        assert!(last <= UNREAD_BYTES + 3 * 4_000_000, "the rest went: {last}");
        assert_eq!(ground.drops, 0, "no drain");
    }

    #[test]
    fn a_long_rest_keeps_only_the_pictures_of_the_last_whole_frame() {
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let show = |ground: &mut RecordingGround, atlas: &mut RunAtlas, keys: &[u64]| {
            let pictures = keys.iter().map(|key| DrawCommand::Image {
                rect: crate::layout::Rect {
                    origin: crate::layout::Point { x: 0.0, y: 0.0 },
                    size: crate::layout::Size { width: 500.0, height: 500.0 },
                },
                source: photo(0xd16 + key),
                placement: ImagePlacement::Pixel,
            });
            let display = DisplayList::from(pictures.collect::<Vec<_>>());
            present_as_tiers(ground, atlas, &display, (1000, 1000));
        };
        show(&mut ground, &mut atlas, &[0, 1]);
        show(&mut ground, &mut atlas, &[0]);
        let whole = atlas.walk;
        // a part of the window painted over it shows another picture
        show(&mut ground, &mut atlas, &[0, 2]);
        atlas.rest(&mut ground);
        assert_eq!(ground.dedicated.len(), 2, "a short rest keeps what was just left");
        atlas.rest_long(&mut ground, whole);
        assert_eq!(ground.dedicated.len(), 1, "the picture gone before the whole frame went");
        assert_eq!(atlas.live.len(), 1, "the one shown since stays");
        show(&mut ground, &mut atlas, &[0]);
        let whole = atlas.walk;
        atlas.rest_long(&mut ground, whole);
        assert_eq!((ground.dedicated.len(), atlas.live.len()), (1, 0));
    }

    #[test]
    fn a_big_picture_outlives_an_overflow_of_the_shelves() {
        let mut ground = RecordingGround::default();
        let mut atlas = RunAtlas::new();
        let display = DisplayList::from(vec![DrawCommand::Image {
            rect: crate::layout::Rect {
                origin: crate::layout::Point { x: 0.0, y: 0.0 },
                size: crate::layout::Size { width: 200.0, height: 200.0 },
            },
            source: photo(0xb17),
            placement: ImagePlacement::Pixel,
        }]);
        let show = |ground: &mut RecordingGround, atlas: &mut RunAtlas| {
            present_as_tiers(ground, atlas, &display, (1000, 500));
            atlas.dedicated.values().map(|entry| entry.id).collect::<Vec<_>>()
        };
        let made = show(&mut ground, &mut atlas);
        assert_eq!(made.len(), 1);
        atlas.reset(&mut ground, true);
        assert!(atlas.dedicated.is_empty(), "made in the walk given up, its pixels went with it");
        let made = show(&mut ground, &mut atlas);
        assert_eq!(show(&mut ground, &mut atlas), made);
        atlas.reset(&mut ground, true);
        assert_eq!(show(&mut ground, &mut atlas), made, "text overflowing uploads no picture again");
        atlas.crowded = true;
        atlas.reset(&mut ground, true);
        assert!(atlas.dedicated.is_empty(), "the collector the pictures asked for takes them");
    }
}
