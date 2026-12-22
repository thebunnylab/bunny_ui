//! Box shadows as mask filters: the eight-bit coverage of the shape casting shadow, blurred as
//! Skia's software raster blurs it (analytically for a plain rect, by box passes otherwise),
//! then blitted in the shadow's color, cut by the element.

use std::sync::Arc;

use crate::render::web::vector::{
    IntRect, LayerTiles, SkiaMatrix, SkiaRRect, SkiaRadii, SkiaRasterizer, Span,
};

use crate::render::web::draw::area::Area;
use crate::render::web::draw::blurs::{self, Blurred, Exact, Region};
use crate::render::web::draw::canvas::{Canvas, ShadowMask};
use crate::render::web::draw::color::Rgba;
use crate::render::web::draw::shadow::{self, ByteMask};
use crate::render::web::draw::shapes::{Mask, Rounded};
use crate::render::web::draw::skia::Grid;

/// A box shadow in device pixels: the element's shape, what casts the shadow, the blur's
/// standard deviation and the color.
#[derive(Debug, Clone, PartialEq)]
pub struct BoxShadow {
    pub element: Rounded,
    pub cast: Cast,
    pub sigma: f64,
    pub color: Rgba,
}

/// What casts a box shadow.
#[derive(Debug, Clone, PartialEq)]
pub enum Cast {
    /// The element's shape moved and spread, outside the element; `square` when none of its
    /// corners is round.
    Outer { shape: Rounded, square: bool },
    /// Everything but `hole` (the element's shape moved by `offset` and shrunk by the spread),
    /// inside the element.
    Inset { hole: Rounded, offset: (f64, f64) },
}

/// Whether blurred masks are kept across tiles and frames, or every draw blurs its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keeping {
    Shared,
    Alone,
}

/// What a box shadow draws inside the clip `bounds` of a canvas whose pixels lie `shift` past
/// its layer's: nothing, a byte mask blurred as Chrome blurs it, or the float blur.
pub(crate) enum Shadowing<'a> {
    Nothing,
    Bytes {
        shade: Shade,
        cut: (&'a Rounded, bool),
    },
    Floats {
        mask: ShadowMask,
        cut: (&'a Rounded, bool),
    },
}

pub(crate) fn shadowing(
    shadow: &BoxShadow,
    (bounds, shift, grid): (Area, (i64, i64), Option<Grid>),
    keeping: Keeping,
) -> Shadowing<'_> {
    let BoxShadow {
        element,
        cast,
        sigma,
        color,
    } = shadow;
    let sigma = *sigma;
    if color.is_transparent() {
        return Shadowing::Nothing;
    }
    let reach = (sigma * 3.0).ceil() + 1.0;
    let keep = (bounds, shift, keeping);
    let (mask, cut) = match cast {
        Cast::Outer { shape, square } => {
            let cast = (shape, *square, !element.is_plain());
            if let Some(shade) = byte_shadow(cast, (sigma, grid), keep) {
                return Shadowing::Bytes {
                    shade,
                    cut: (element, false),
                };
            }
            (
                shadow_mask(shape.area, bounds, reach, |x, y| shape.coverage_at(x, y)),
                (element, false),
            )
        }
        Cast::Inset { hole, offset } => {
            if let Some(shade) = inset_byte_shadow((element, hole), sigma, *offset, keep) {
                return Shadowing::Bytes {
                    shade,
                    cut: (element, true),
                };
            }
            let mask = shadow_mask(element.area, bounds, reach, |x, y| {
                1.0 - hole.coverage_at(x, y)
            });
            (mask, (element, true))
        }
    };
    let Some(mut mask) = mask else {
        return Shadowing::Nothing;
    };
    mask.0.blur(sigma);
    Shadowing::Floats { mask, cut }
}

pub(crate) fn draw(canvas: &mut Canvas, shadow: &BoxShadow, keeping: Keeping) {
    if let (Cast::Inset { hole, offset }, 0.0) = (&shadow.cast, shadow.sigma)
        && !shadow.color.is_transparent()
        && canvas.fill_hole_clipped(
            (&shadow.element, hole),
            casting_area(shadow.element.area, *offset),
            shadow.color,
        )
    {
        return;
    }
    let bounds = canvas.clip();
    let shift = canvas
        .layer_pixel(0.0, 0.0)
        .map_or((0, 0), |(x, y)| (i64::from(x), i64::from(y)));
    match shadowing(shadow, (bounds, shift, canvas.grid()), keeping) {
        Shadowing::Nothing => {}
        Shadowing::Bytes { shade, cut } => {
            canvas.draw_coverage(shade.mask(), shadow.color, Some(cut));
        }
        Shadowing::Floats { mask, cut } => canvas.draw_alpha(&mask, shadow.color, Some(cut)),
    }
}

/// Blink's `AreaCastingShadowInHole` for a shadow without blur: the element's enclosing pixels
/// joined with themselves moved against the shadow's offset.
fn casting_area(area: Area, (dx, dy): (f64, f64)) -> Area {
    Area {
        left: area.left.floor() - dx.max(0.0).ceil(),
        top: area.top.floor() - dy.max(0.0).ceil(),
        right: area.right.ceil() - dx.min(0.0).floor(),
        bottom: area.bottom.ceil() - dy.min(0.0).floor(),
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    reason = "mask bounds are clamped to the canvas grown by the blur reach"
)]
fn shadow_mask(
    area: Area,
    bounds: Area,
    reach: f64,
    alpha: impl Fn(i64, i64) -> f64,
) -> Option<ShadowMask> {
    let grown = Area {
        left: (area.left - reach).max(bounds.left - reach).floor(),
        top: (area.top - reach).max(bounds.top - reach).floor(),
        right: (area.right + reach).min(bounds.right + reach).ceil(),
        bottom: (area.bottom + reach).min(bounds.bottom + reach).ceil(),
    };
    if grown.is_empty() {
        return None;
    }
    let (left, top) = (grown.left as i64, grown.top as i64);
    let width = (grown.right - grown.left) as usize;
    let height = (grown.bottom - grown.top) as usize;
    let mut values = vec![0.0_f32; width * height];
    for row in 0..height {
        for column in 0..width {
            values[row * width + column] = alpha(left + column as i64, top + row as i64) as f32;
        }
    }
    Some(ShadowMask(Mask {
        left,
        top,
        width,
        height,
        alpha: values,
    }))
}

/// An inset shadow blurred as Chrome's software raster does it: the eight-bit coverage of the
/// area casting shadow into the hole but the hole, through Skia's mask blur. As Blink's
/// `AreaCastingShadowInHole`, that area is the element grown by the blur radius, joined with
/// itself moved against the shadow's offset.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    reason = "device pixel bounds of a shadow, checked against the pixel budget"
)]
fn inset_byte_shadow(
    (element, hole): (&Rounded, &Rounded),
    sigma: f64,
    (dx, dy): (f64, f64),
    (clip, shift, keeping): (Area, (i64, i64), Keeping),
) -> Option<Shade> {
    let area = element.area;
    if !(area.left.is_finite() && area.top.is_finite()) || area.is_empty() || sigma <= 0.0 {
        return None;
    }
    let blur = 2.0 * sigma;
    let outer = Area {
        left: (area.left.floor() - blur - dx.max(0.0)).floor(),
        top: (area.top.floor() - blur - dy.max(0.0)).floor(),
        right: (area.right.ceil() + blur - dx.min(0.0)).ceil(),
        bottom: (area.bottom.ceil() + blur - dy.min(0.0)).ceil(),
    };
    let reach = (sigma * 6.0).ceil() + 2.0;
    let kept = Area {
        left: (clip.left - reach).floor(),
        top: (clip.top - reach).floor(),
        right: (clip.right + reach).ceil(),
        bottom: (clip.bottom + reach).ceil(),
    };
    let region = outer.intersect(kept);
    if region.is_empty() {
        return None;
    }
    let (left, top) = (region.left, region.top);
    let (width, height) = (
        (region.right - left) as usize,
        (region.bottom - top) as usize,
    );
    if width * height > BYTE_SHADOW_PIXELS {
        return None;
    }
    let coverage = |part: Region| {
        coverage_bytes(part, hole, |inside| {
            ((1.0 - inside) * 255.0).round().clamp(0.0, 255.0) as u8
        })
    };
    let region = [region.left, region.top, region.right, region.bottom].map(|side| side as i64);
    let whole = [outer.left, outer.top, outer.right, outer.bottom].map(|side| side as i64);
    let mut words = [0; 20];
    words[0] = 2;
    words[1..5].copy_from_slice(&element.bits()[..4]);
    words[5..17].copy_from_slice(&hole.bits());
    words[17..].copy_from_slice(&[dx, dy, sigma].map(f64::to_bits));
    Some(kept_shadow(
        (words, true, keeping),
        (region, whole),
        sigma,
        shift,
        coverage,
    ))
}

/// The blur of a shadow's coverage over `region` of its `whole`, as kept for every tile, or
/// blurred here alone: the same bytes over the canvas either way.
fn kept_shadow(
    (words, inset, keeping): ([u64; 20], bool, Keeping),
    (region, whole): (Region, Region),
    sigma: f64,
    shift: (i64, i64),
    coverage: impl Fn(Region) -> ByteMask,
) -> Shade {
    if keeping == Keeping::Alone {
        return Shade::Drawn(shadow::blur(&coverage(region), sigma));
    }
    let exact = Exact { words, shift };
    let (kept, offset) = blurs::blurred((exact, inset), (region, whole), sigma, coverage);
    Shade::Kept(kept, (shift.0 + offset.0, shift.1 + offset.1))
}

/// The eight-bit coverage of `shape` over `[left, top, right, bottom]`, each pixel's byte from
/// `byte`.
fn coverage_bytes(
    [left, top, right, bottom]: Region,
    shape: &Rounded,
    byte: impl Fn(f64) -> u8,
) -> ByteMask {
    let side = |length: i64| usize::try_from(length).unwrap_or(0);
    let (width, height) = (side(right - left), side(bottom - top));
    let mut alpha = Vec::with_capacity(width * height);
    for y in top..top.max(bottom) {
        shape.row_mapped(y, (left, width), &mut alpha, &byte);
    }
    ByteMask {
        left,
        top,
        width,
        height,
        alpha,
    }
}

/// The eight-bit coverage of `shape` over `[left, top, right, bottom]` as Skia's `DrawToMask`
/// draws the path of a rounded rect into a shadow's mask. Skia scans the whole `mask` (the
/// path's bounds grown by half a pixel and rounded out, as `compute_mask_bounds` lays them)
/// with the path's points moved so that the mask's corner is zero, which decides how the scan
/// converter rounds them and leaves the path unclipped; without a mask the region is scanned
/// where it lies.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "mask regions are clamped to the pixel budget, inside i32"
)]
pub(crate) fn skia_coverage(
    [left, top, right, bottom]: Region,
    shape: &Rounded,
    mask: Option<Region>,
) -> ByteMask {
    let side = |length: i64| usize::try_from(length).unwrap_or(0);
    let (width, height) = (side(right - left), side(bottom - top));
    let mut alpha = vec![0; width * height];
    let pixel = |value: i64| i32::try_from(value).unwrap_or(0);
    let [scan_left, scan_top, scan_right, scan_bottom] = mask.unwrap_or([left, top, right, bottom]);
    let (origin_x, origin_y) = if mask.is_some() {
        (scan_left, scan_top)
    } else {
        (0, 0)
    };
    let clip = IntRect::new(
        pixel(scan_left - origin_x),
        pixel(scan_top - origin_y),
        pixel(scan_right - origin_x),
        pixel(scan_bottom - origin_y),
    );
    let at = SkiaMatrix::translate(-(origin_x as f32), -(origin_y as f32));
    let path = shape.skia().to_drawn_path().transformed(at);
    SkiaRasterizer::fill_path(&path, clip, &mut |span: Span| {
        let y = i64::from(span.y) + origin_y;
        let from = (i64::from(span.x) + origin_x).max(left);
        let to = (i64::from(span.x) + i64::from(span.len) + origin_x).min(right);
        if y < top || y >= bottom || from >= to {
            return;
        }
        let start = (y - top) as usize * width + (from - left) as usize;
        alpha[start..start + (to - from) as usize].fill(span.coverage);
    });
    ByteMask {
        left,
        top,
        width,
        height,
        alpha,
    }
}

/// The eight-bit coverage of `shape` over `[left, top, right, bottom]` as Skia fills its path
/// under an anti-aliased clip: `SkScan::AntiFillPath` then always takes the run-based blitter,
/// as it does when an unblurred shadow is drawn around a round element clipped out of it. The
/// path is drawn moved by `origin`, the corner of the raster tile it is drawn in.
fn forced_rle_coverage(region: Region, shape: &Rounded, origin: (i64, i64)) -> ByteMask {
    clip_path_coverage(region, &shape.skia().to_drawn_path(), origin)
}

/// The eight-bit coverage of `path` over `[left, top, right, bottom]` as Skia's run-based
/// scan converter lays it in a raster tile whose corner is the device pixel `origin`: the
/// path's points moved by it, which decides how they round.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "mask regions and tile corners are clamped to the pixel budget, inside i32"
)]
fn clip_path_coverage(
    [left, top, right, bottom]: Region,
    path: &crate::render::web::vector::SkiaPath,
    (origin_x, origin_y): (i64, i64),
) -> ByteMask {
    let side = |length: i64| usize::try_from(length).unwrap_or(0);
    let (width, height) = (side(right - left), side(bottom - top));
    let mut alpha = vec![0; width * height];
    let pixel = |value: i64| i32::try_from(value).unwrap_or(0);
    let clip = IntRect::new(
        pixel(left - origin_x),
        pixel(top - origin_y),
        pixel(right - origin_x),
        pixel(bottom - origin_y),
    );
    let path = if (origin_x, origin_y) == (0, 0) {
        path.clone()
    } else {
        path.transformed(SkiaMatrix::translate(
            -(origin_x as f32),
            -(origin_y as f32),
        ))
    };
    SkiaRasterizer::clip_path(&path, clip, &mut |span: Span| {
        let (x, y) = (i64::from(span.x) + origin_x, i64::from(span.y) + origin_y);
        let start = (y - top) as usize * width + (x - left) as usize;
        alpha[start..start + span.len as usize].fill(span.coverage);
    });
    ByteMask {
        left,
        top,
        width,
        height,
        alpha,
    }
}

/// The coverage `part` gives each pixel of `region`, tile by tile when the canvas is part of a
/// layer Chrome tiles as `grid` says: `part` scans the region within each tile's raster clip,
/// which cuts the path where the tile ends, drawing from the tile's corner (a device pixel),
/// and the tile keeps the pixels it owns; else the whole region from the canvas's corner.
#[allow(
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    reason = "tile parts lie inside the region, whose sides fit in i32"
)]
fn tiled(
    region: Region,
    grid: Option<Grid>,
    mut part: impl FnMut(Region, (i64, i64)) -> ByteMask,
) -> ByteMask {
    let Some(Grid {
        offset,
        layer,
        tiles,
    }) = grid
    else {
        return part(region, (0, 0));
    };
    let [left, top, right, bottom] = region;
    let (width, height) = (
        usize::try_from(right - left).unwrap_or(0),
        usize::try_from(bottom - top).unwrap_or(0),
    );
    let mut alpha = vec![0; width * height];
    let (dx, dy) = (i64::from(offset.0), i64::from(offset.1));
    let pixel = |value: i64| i32::try_from(value).unwrap_or(0);
    let bounds = IntRect::new(
        pixel(left + dx),
        pixel(top + dy),
        pixel(right + dx),
        pixel(bottom + dy),
    );
    for tile in LayerTiles::of(layer, tiles).covering(bounds) {
        let owned = tile.owned.intersect(bounds);
        let (ox, oy) = tile.origin;
        let scanned = IntRect::new(
            tile.clip.left + ox,
            tile.clip.top + oy,
            tile.clip.right + ox,
            tile.clip.bottom + oy,
        )
        .intersect(bounds);
        if owned.is_empty() || scanned.is_empty() {
            continue;
        }
        let device = |rect: IntRect| {
            [
                i64::from(rect.left) - dx,
                i64::from(rect.top) - dy,
                i64::from(rect.right) - dx,
                i64::from(rect.bottom) - dy,
            ]
        };
        let origin = (i64::from(ox) - dx, i64::from(oy) - dy);
        let drawn = part(device(scanned), origin);
        let kept = device(owned);
        let columns = (kept[0] - drawn.left) as usize..(kept[2] - drawn.left) as usize;
        for y in kept[1]..kept[3] {
            let line = &drawn.alpha[(y - drawn.top) as usize * drawn.width..][columns.clone()];
            let start = (y - top) as usize * width + (kept[0] - left) as usize;
            alpha[start..start + line.len()].copy_from_slice(line);
        }
    }
    ByteMask {
        left,
        top,
        width,
        height,
        alpha,
    }
}

/// The eight-bit coverage of `shape` over a region as `SkAAClip` lays it when a canvas clips
/// the shape out, drawn from the raster tile corner `origin`.
fn clip_coverage(region: Region, shape: &Rounded, origin: (i64, i64)) -> ByteMask {
    clip_path_coverage(region, &shape.skia().to_path(), origin)
}

/// The most pixels of an element drawn whole for the clip that cuts its shadow; a larger one is
/// drawn over the part the canvas shows.
const WHOLE_CUT_PIXELS: i64 = 1 << 22;

/// What the element `shape` leaves of its shadow over `region`, a byte per pixel: its exact
/// coverage for an inset shadow; for an outer one round at a corner, its coverage as an
/// anti-aliased clip lays it, as Blink clips the element out of its shadow; for a square one,
/// whole pixels only where Skia covers the element whole. The
/// element is drawn whole when small enough, so that every window of a canvas sees the same
/// bytes.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    reason = "regions are bounded by the pixel budget and the canvas"
)]
pub(crate) fn cut_coverage(
    shape: &Rounded,
    region: Region,
    (keep_inside, grid): (bool, Option<Grid>),
) -> ByteMask {
    if keep_inside {
        return coverage_bytes(
            region,
            shape,
            crate::render::web::draw::color::coverage_byte,
        );
    }
    let side = |value: f64| value.clamp(-1.0e15, 1.0e15) as i64;
    let area = shape.area;
    let whole = [
        side(area.left.floor()),
        side(area.top.floor()),
        side(area.right.ceil()),
        side(area.bottom.ceil()),
    ];
    let pixels = (whole[2] - whole[0])
        .max(0)
        .saturating_mul((whole[3] - whole[1]).max(0));
    let drawn = if pixels <= WHOLE_CUT_PIXELS {
        whole
    } else {
        region
    };
    let round = !shape.is_plain();
    let source = if round {
        tiled(drawn, grid, |part, origin| {
            clip_coverage(part, shape, origin)
        })
    } else {
        skia_coverage(drawn, shape, None)
    };
    let [left, top, right, bottom] = region;
    let (width, height) = (
        (right - left).max(0) as usize,
        (bottom - top).max(0) as usize,
    );
    let mut alpha = vec![0; width * height];
    let (from, to) = (
        left.max(source.left),
        right.min(source.left + source.width as i64),
    );
    for (row, y) in (top..bottom).enumerate() {
        if y < source.top || y >= source.top + source.height as i64 || from >= to {
            continue;
        }
        let line = &source.alpha[(y - source.top) as usize * source.width..][..source.width];
        let line = &line[(from - source.left) as usize..(to - source.left) as usize];
        let out = &mut alpha[row * width + (from - left) as usize..][..line.len()];
        if keep_inside || round {
            out.copy_from_slice(line);
        } else {
            for (out, &cover) in out.iter_mut().zip(line) {
                *out = if cover == u8::MAX { cover } else { 0 };
            }
        }
    }
    ByteMask {
        left,
        top,
        width,
        height,
        alpha,
    }
}

/// A shadow's blurred mask: drawn for this canvas alone, or kept for every tile in layer pixels
/// `shift` past the canvas's.
pub(crate) enum Shade {
    Drawn(ByteMask),
    Kept(Arc<Blurred>, (i64, i64)),
}

impl Shade {
    pub(crate) fn mask(&self) -> (&ByteMask, (i64, i64)) {
        match self {
            Self::Drawn(mask) => (mask, (0, 0)),
            Self::Kept(kept, shift) => (&kept.mask, *shift),
        }
    }
}

/// The largest shadow mask drawn the way Chrome blurs; larger ones take the float blur.
const BYTE_SHADOW_PIXELS: usize = 16 << 20;

/// The bytes of blurred nine patches a thread keeps at most; a patch larger than a quarter of
/// that is blurred for its shadow alone.
const KEPT_PATCH_BYTES: usize = 256 << 10;

thread_local! {
    /// The blurred nine patches last used, by corner radii and sigma, the least recently used
    /// first: the patch's rect sits at the origin, so every shadow of the same corners and blur
    /// blurs the same bytes.
    static PATCHES: std::cell::RefCell<Vec<PatchKey>> = const { std::cell::RefCell::new(Vec::new()) };
}

type PatchKey = (([[u32; 2]; 4], u64), Arc<ByteMask>);

/// The middle Skia leaves between a nine patch's corners, to stretch.
const NINE_STRETCH: f32 = 3.0;

/// The blur of a rounded rect as Skia's `filterRRectToNine` draws it, kept inside `keep`: a
/// small copy of the rect with the same corners, its top left at the origin, is blurred, and
/// its corners, edges and middle are laid over the rect's whole pixels grown by the blur's
/// margin. `None` for ovals, and for rects too small to leave a middle to stretch.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    reason = "device pixel bounds of a shadow, checked against the pixel budget"
)]
fn nine_patch(shape: &Rounded, sigma: f64, keep: [i64; 4]) -> Option<ByteMask> {
    let rounded = shape.skia();
    if rounded.is_rect() || rounded.is_oval() {
        return None;
    }
    let [left, top, right, bottom] = rounded.rect();
    let [upper_left, upper_right, lower_right, lower_left] = rounded.radii();
    let margin = shadow::border(sigma);
    let twice = (2 * margin) as f32;
    let left_side = upper_left.x.max(lower_left.x) + twice;
    let top_side = upper_left.y.max(upper_right.y) + twice;
    let small_width = left_side + upper_right.x.max(lower_right.x) + twice + NINE_STRETCH;
    let small_height = top_side + lower_left.y.max(lower_right.y) + twice + NINE_STRETCH;
    if small_width >= right - left || small_height >= bottom - top {
        return None;
    }
    let small = SkiaRRect::new(
        [0.0, 0.0, small_width, small_height],
        SkiaRadii(rounded.radii()),
    );
    let key = (
        rounded
            .radii()
            .map(|radius| [radius.x.to_bits(), radius.y.to_bits()]),
        sigma.to_bits(),
    );
    let patch = PATCHES.with(|patches| {
        let mut patches = patches.borrow_mut();
        if let Some(at) = patches.iter().position(|(kept, _)| *kept == key) {
            let entry = patches.remove(at);
            let patch = Arc::clone(&entry.1);
            patches.push(entry);
            return patch;
        }
        let (width, height) = (small_width.ceil() as usize, small_height.ceil() as usize);
        let mut drawn = ByteMask {
            left: 0,
            top: 0,
            width,
            height,
            alpha: vec![0; width * height],
        };
        let clip = IntRect::new(0, 0, width as i32, height as i32);
        SkiaRasterizer::draw_rrect(&small, SkiaMatrix::IDENTITY, clip, &mut |span: Span| {
            let start = span.y as usize * width + span.x as usize;
            drawn.alpha[start..start + span.len as usize].fill(span.coverage);
        });
        let patch = Arc::new(shadow::blur(&drawn, sigma));
        let size = patch.alpha.len();
        if size <= KEPT_PATCH_BYTES / 4 {
            let mut kept: usize = patches.iter().map(|(_, patch)| patch.alpha.len()).sum();
            while kept + size > KEPT_PATCH_BYTES && !patches.is_empty() {
                kept -= patches.remove(0).1.alpha.len();
            }
            patches.push((key, Arc::clone(&patch)));
        }
        patch
    });
    let margin = margin as i64;
    let outer = [
        f64::from(left).floor() as i64 - margin,
        f64::from(top).floor() as i64 - margin,
        f64::from(right).ceil() as i64 + margin,
        f64::from(bottom).ceil() as i64 + margin,
    ];
    let region = [
        outer[0].max(keep[0]),
        outer[1].max(keep[1]),
        outer[2].min(keep[2]),
        outer[3].min(keep[3]),
    ];
    let (span_x, span_y) = (
        (region[2] - region[0]).max(0),
        (region[3] - region[1]).max(0),
    );
    if (span_x as usize) * (span_y as usize) > BYTE_SHADOW_PIXELS {
        return None;
    }
    let (patch_width, patch_height) = (patch.width as i64, patch.height as i64);
    let (center_x, center_y) = (left_side.ceil() as i64 + 1, top_side.ceil() as i64 + 1);
    let place = |at: i64, near: i64, far: i64, center: i64, size: i64| {
        if at < near + center {
            Some(at - near)
        } else if at >= far - (size - center - 1) {
            Some(size - (far - at))
        } else {
            None
        }
    };
    let columns: Vec<Option<i64>> = (region[0]..region[2])
        .map(|x| place(x, outer[0], outer[2], center_x, patch_width))
        .collect();
    let mut alpha = Vec::with_capacity((span_x * span_y) as usize);
    for y in region[1]..region[3] {
        let row = place(y, outer[1], outer[3], center_y, patch_height);
        let line = &patch.alpha[(row.unwrap_or(center_y) * patch_width) as usize..];
        alpha.extend(columns.iter().map(|&column| match (column, row) {
            (None, None) => u8::MAX,
            (column, _) => line[column.unwrap_or(center_x) as usize],
        }));
    }
    Some(ByteMask {
        left: region[0],
        top: region[1],
        width: span_x as usize,
        height: span_y as usize,
        alpha,
    })
}

/// An outer shadow blurred as Chrome's software raster does it: a rectangle's analytically,
/// another shape's by box passes over its eight-bit coverage (for sigmas of 2 and more).
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    reason = "device pixel bounds of a shadow, checked against the pixel budget"
)]
fn byte_shadow(
    (shape, rect, cut_round): (&Rounded, bool, bool),
    (sigma, grid): (f64, Option<Grid>),
    (clip, shift, keeping): (Area, (i64, i64), Keeping),
) -> Option<Shade> {
    let area = shape.area;
    if !(area.left.is_finite() && area.top.is_finite()) || area.is_empty() || sigma < 0.0 {
        return None;
    }
    let reach = (sigma * 6.0).ceil() as usize + 2;
    let side = |value: f64| value.clamp(-1.0e15, 1.0e15) as i64;
    let keep = [
        side(clip.left.floor()) - 1,
        side(clip.top.floor()) - 1,
        side(clip.right.ceil()) + 1,
        side(clip.bottom.ceil()) + 1,
    ];
    if sigma == 0.0 {
        // Skia scans the shadow inside the device clip, its edges held to the clip's sides,
        // so a clip on whole pixels bounds the scan exactly; a fractional one stays a pixel wider
        // for its own coverage to cut.
        let whole = |value: f64| (value - value.round()).abs() < 1.0e-6;
        let bound = |value: f64, wider: i64| {
            if whole(value) {
                side(value.round())
            } else {
                wider
            }
        };
        let region = [
            side(area.left.floor()).max(bound(clip.left, keep[0])),
            side(area.top.floor()).max(bound(clip.top, keep[1])),
            side(area.right.ceil()).min(bound(clip.right, keep[2])),
            side(area.bottom.ceil()).min(bound(clip.bottom, keep[3])),
        ];
        let (width, height) = (
            (region[2] - region[0]).max(0),
            (region[3] - region[1]).max(0),
        );
        if (width as usize) * (height as usize) > BYTE_SHADOW_PIXELS {
            return None;
        }
        let coverage = if cut_round {
            tiled(region, grid, |part, origin| {
                forced_rle_coverage(part, shape, origin)
            })
        } else {
            skia_coverage(region, shape, None)
        };
        return Some(Shade::Drawn(coverage));
    }
    if rect {
        let (width, height) = (
            (area.right - area.left).floor() as usize,
            (area.bottom - area.top).floor() as usize,
        );
        if (width + 2 * reach) * (height + 2 * reach) > BYTE_SHADOW_PIXELS {
            return None;
        }
        let (left, top) = (area.left.floor() as i64, area.top.floor() as i64);
        return Some(Shade::Drawn(shadow::rectangle(
            sigma,
            (left, top),
            (width, height),
            keep,
        )));
    }
    if let Some(mask) = nine_patch(shape, sigma, keep) {
        return Some(Shade::Drawn(mask));
    }
    let (whole_width, whole_height) = (
        (area.right.ceil() - area.left.floor()) as usize,
        (area.bottom.ceil() - area.top.floor()) as usize,
    );
    if (whole_width + 2 * reach) * (whole_height + 2 * reach) > BYTE_SHADOW_PIXELS {
        return None;
    }
    let grown = f64::from(u32::try_from(reach).unwrap_or(u32::MAX));
    let keep = keep.map(|side| f64::from(i32::try_from(side).unwrap_or(0)));
    let left = area.left.floor().max(keep[0] - grown);
    let top = area.top.floor().max(keep[1] - grown);
    let right = area.right.ceil().min(keep[2] + grown).max(left);
    let bottom = area.bottom.ceil().min(keep[3] + grown).max(top);
    let mask = [
        (area.left - 0.5).floor() as i64,
        (area.top - 0.5).floor() as i64,
        (area.right + 0.5).ceil() as i64,
        (area.bottom + 0.5).ceil() as i64,
    ];
    // the path rounds where it lies in the layer, as it does when the whole layer is one canvas
    let (dx, dy) = shift;
    let by = |side: Region| [side[0] + dx, side[1] + dy, side[2] + dx, side[3] + dy];
    let placed = Rounded::new(
        Area {
            left: area.left + dx as f64,
            top: area.top + dy as f64,
            right: area.right + dx as f64,
            bottom: area.bottom + dy as f64,
        },
        shape.radii(),
    );
    let coverage = |part: Region| {
        let drawn = skia_coverage(by(part), &placed, Some(by(mask)));
        ByteMask { left: part[0], top: part[1], ..drawn }
    };
    let region = [left, top, right, bottom].map(|side| side as i64);
    if region[2] <= region[0] || region[3] <= region[1] {
        return Some(Shade::Drawn(shadow::blur(&coverage(region), sigma)));
    }
    let whole = [
        area.left.floor(),
        area.top.floor(),
        area.right.ceil(),
        area.bottom.ceil(),
    ]
    .map(|side| side as i64);
    let mut words = [0; 20];
    words[0] = 1;
    words[1..13].copy_from_slice(&shape.bits());
    words[13] = sigma.to_bits();
    Some(kept_shadow(
        (words, false, keeping),
        (region, whole),
        sigma,
        shift,
        coverage,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept_bytes() -> usize {
        PATCHES.with(|patches| {
            patches
                .borrow()
                .iter()
                .map(|(_, patch)| patch.alpha.len())
                .sum()
        })
    }

    #[test]
    fn nine_patches_kept_stay_within_a_few_hundred_kib() {
        let card = |radius: f64, side: f64| {
            Rounded::new(
                Area {
                    left: 0.0,
                    top: 0.0,
                    right: side,
                    bottom: side,
                },
                [(radius, radius); 4],
            )
        };
        let keep = [0, 0, 16, 16];
        assert!(nine_patch(&card(12.0, 300.0), 4.0, keep).is_some());
        let small = kept_bytes();
        assert!(
            small > 0,
            "a small patch is kept for the next shadow like it"
        );
        assert!(nine_patch(&card(600.0, 2400.0), 40.0, keep).is_some());
        assert!(kept_bytes() <= 256 << 10, "{} bytes kept", kept_bytes());
        for radius in 1..64 {
            nine_patch(&card(f64::from(radius), 400.0), 4.0, keep);
        }
        assert!(kept_bytes() <= 256 << 10, "{} bytes kept", kept_bytes());
    }
}
