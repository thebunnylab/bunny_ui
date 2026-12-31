//! Metal presentation — the SAME display list, presented by the GPU.
//!
//! This module is the second presentation backend the raster module
//! promised: the display list does not change, the pixels must not change
//! (within an anti-aliasing tolerance the parity tests pin down). The CPU
//! raster stays as the oracle, the headless path and the fallback — this
//! backend exists because a full-window repaint must cost less than a
//! millisecond at ANY window size.
//!
//! House rules apply: no dependencies. Metal comes in through the same
//! hand-written `objc_msgSend` border as the rest of the shell, and the shaders are a
//! source string compiled at RUNTIME (`newLibraryWithSource:`) — zero
//! build steps. Command-buffer recycling polls `status`; presentation
//! callbacks only acknowledge frames through thread-safe receipts.
//!
//! On macOS, [`WindowPresenter`] starts bounded opaque scroll scenes on
//! native layers, as well as bounded foregrounds over a solid background.
//! It creates this GPU backend only when their paint needs it. Promotion
//! is one-way and transactional. iOS uses Metal immediately.
//! `BUNNY_PRESENT=cpu` keeps the explicit CPU backend; failure to initialize
//! Metal reports the cause and retains the software fallback.
//!
//! The LAW of the port: every policy decision — snapping, radius clamps,
//! stroke thickness, shadow reach, the clip stack — is resolved on the
//! CPU in f64, operation by operation the way raster.rs resolves it. The
//! instances carry snapped device pixels in f32 (integers, exact) and the
//! shaders are pure coverage evaluators, blind to DPI.
//!
//! Premises (documented, not checked): arm64 + Apple Silicon (shared
//! memory makes render targets CPU-readable without a blit), and a
//! NON-sRGB pixel format forever — the compositor blends in gamma space,
//! exactly like the CPU raster. An `_sRGB` format would linearize the
//! blending and break parity.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::rc::Rc;

use bunny_ui::gpu::walk::{
    AtlasFull, AtlasGround, DrawRun, FrameBatches, GLASS_MAX_LEVEL, GlassInstance, RectInstance,
    RoundClip, RunAtlas, RunKind, SpriteInstance, TurnedInstance, build_frame, ATLAS_KEEP_WALKS,
};
use bunny_ui::glass;
use bunny_ui::image_engine::ImageEngine;
use bunny_ui::image_engine::{PixelFormat, Yuv};
use bunny_ui::image_engine::ImageSource;
use bunny_ui::layout::{Color, DisplayList, Size};
use bunny_ui::raster::{DamageRect, ListDamage, list_damage};
use bunny_ui::text_engine::{MeasureCache, TextEngine};

use crate::ffi::{CFRelease, CFRetain, CGPoint, CGRect, CGSize, Id, Sel, class, error_message, kill_layer_actions, ns_string, sel};

#[cfg(target_os = "macos")]
mod software_patch;
#[cfg(target_os = "macos")]
mod patch_canvas;
mod glass_part;
mod presentation;
mod landing;
#[cfg(target_os = "macos")]
mod scroll_bands;
#[cfg(target_os = "macos")]
mod window;
#[cfg(target_os = "macos")]
mod hosting;
#[cfg(target_os = "macos")]
mod strip;
#[cfg(all(target_os = "macos", feature = "web-renderer"))]
mod blur;
pub(crate) mod channel;
#[cfg(all(target_os = "macos", feature = "web-renderer"))]
pub mod compositor;
#[cfg(all(target_os = "macos", feature = "web-renderer"))]
mod tess;
#[cfg(all(target_os = "macos", feature = "web-renderer"))]
pub mod tiles;

/// The pieces a window draws around hosted boxes: how many and their bytes.
#[cfg(target_os = "macos")]
pub(crate) fn piece_census() -> (u64, u64) {
    hosting::census()
}

/// A box of a list drawn into a surface ([`crate::layers::draw_box`]).
#[cfg(target_os = "macos")]
pub(crate) use strip::{draw_box, picture_of};

/// The GPU of those pieces: held, its device's bytes at its last drawing, made, let go of.
#[cfg(target_os = "macos")]
pub(crate) fn strip_census() -> (bool, u64, u64, u64) {
    strip::census()
}
#[cfg(test)]
mod glass_part_tests;
#[cfg(test)]
mod premultiplied_tests;
#[cfg(test)]
mod upload_tests;
mod uploads;
#[cfg(feature = "web-renderer")]
pub mod web;
#[cfg(all(test, feature = "web-renderer"))]
mod web_backdrop_tests;
use glass_part::{GlassPart, PartFrame};
use uploads::{LiveUpload, poll_uploads};
#[cfg(target_os = "macos")]
pub use window::WindowPresenter;
#[cfg(feature = "3d")]
mod world;
/// Without the `3d` feature no walk makes a world run, and a frame's
/// world pass is empty.
#[cfg(not(feature = "3d"))]
mod world {
    use crate::ffi::Id;

    #[derive(Default)]
    pub(super) struct FramePass;

    impl FramePass {
        pub(super) fn composite(&self, _index: u16) -> Option<(Id, Id)> {
            None
        }

        pub(super) unsafe fn encode(&self, _command: Id, _queue: Id, _sels: &super::Sels, _pass_class: Id, _staging: Id) {}
    }
}

// MARK: - FFI border

#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Id;
}

// The same trampoline discipline as ffi.rs: one alias per concrete
// message signature. Re-declaration across modules is the sanctioned
// pattern (the symbol is one).
#[allow(clashing_extern_declarations)]
#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);

    #[link_name = "objc_msgSend"]
    fn msg_id(obj: Id, sel: Sel) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void(obj: Id, sel: Sel);
    #[link_name = "objc_msgSend"]
    fn msg_void_id(obj: Id, sel: Sel, a: Id);
    #[link_name = "objc_msgSend"]
    fn msg_void_bool(obj: Id, sel: Sel, a: i8);
    #[link_name = "objc_msgSend"]
    fn msg_void_u64(obj: Id, sel: Sel, a: u64);
    #[link_name = "objc_msgSend"]
    fn msg_void_f64(obj: Id, sel: Sel, a: f64);
    #[link_name = "objc_msgSend"]
    fn msg_u64(obj: Id, sel: Sel) -> u64;
    #[link_name = "objc_msgSend"]
    fn msg_f64(obj: Id, sel: Sel) -> f64;
    #[link_name = "objc_msgSend"]
    fn msg_u64_u64(obj: Id, sel: Sel, a: u64) -> u64;
    #[link_name = "objc_msgSend"]
    fn msg_id_arg(obj: Id, sel: Sel, a: Id) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_u64(obj: Id, sel: Sel, a: u64) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_u64_u64(obj: Id, sel: Sel, a: u64, b: u64) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void_id_u64(obj: Id, sel: Sel, a: Id, b: u64);
    #[link_name = "objc_msgSend"]
    fn msg_void_id_u64_u64(obj: Id, sel: Sel, a: Id, b: u64, c: u64);
    #[link_name = "objc_msgSend"]
    fn msg_void_ptr_u64_u64(obj: Id, sel: Sel, a: *const c_void, b: u64, c: u64);
    #[link_name = "objc_msgSend"]
    fn msg_void_u64x5(obj: Id, sel: Sel, a: u64, b: u64, c: u64, d: u64, e: u64);
    #[link_name = "objc_msgSend"]
    fn msg_void_u64x3(obj: Id, sel: Sel, a: u64, b: u64, c: u64);
    // `CGSize` is a 2-double HFA — it travels in registers.
    #[link_name = "objc_msgSend"]
    fn msg_void_size(obj: Id, sel: Sel, a: CGSize);
    // `CGRect` is a 4-double HFA — registers too.
    #[link_name = "objc_msgSend"]
    fn msg_void_rect(obj: Id, sel: Sel, a: CGRect);
    // `MTLClearColor` is a 4-double HFA — registers as well.
    #[link_name = "objc_msgSend"]
    fn msg_void_clear_color(obj: Id, sel: Sel, a: MTLClearColor);
    // `newLibraryWithSource:options:error:` — the error comes back through
    // the out-pointer when the returned id is nil.
    #[link_name = "objc_msgSend"]
    fn msg_id_id_id_ptr(obj: Id, sel: Sel, a: Id, b: Id, error: *mut Id) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_id_ptr(obj: Id, sel: Sel, a: Id, error: *mut Id) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_u64_u64_u64_bool(obj: Id, sel: Sel, a: u64, b: u64, c: u64, d: i8) -> Id;
    // `MTLRegion` is 6×u64 (48 bytes, not a float aggregate) — the ABI
    // passes it INDIRECTLY by pointer; `#[repr(C)]` by value spells that
    // convention out for us.
    #[link_name = "objc_msgSend"]
    fn msg_void_ptr_u64_region_u64(
        obj: Id,
        sel: Sel,
        bytes: *mut c_void,
        per_row: u64,
        region: MTLRegion,
        level: u64,
    );
    #[link_name = "objc_msgSend"]
    fn msg_void_region_u64_ptr_u64(
        obj: Id,
        sel: Sel,
        region: MTLRegion,
        level: u64,
        bytes: *const c_void,
        per_row: u64,
    );
    // `setScissorRect:` — `MTLScissorRect` is 4×u64 (32 bytes), passed
    // INDIRECTLY like the region above.
    #[link_name = "objc_msgSend"]
    fn msg_void_scissor(obj: Id, sel: Sel, rect: MTLScissorRect);
    // `MTLViewport` is 6 doubles, too many for an HFA: INDIRECTLY too.
    #[link_name = "objc_msgSend"]
    fn msg_void_viewport(obj: Id, sel: Sel, viewport: MTLViewport);
    #[link_name = "objc_msgSend"]
    fn msg_size_u64x3(obj: Id, sel: Sel, a: u64, b: u64, c: u64) -> MTLSize;
    // `updateTextureMapping:mode:region:mipLevel:slice:`
    #[link_name = "objc_msgSend"]
    fn msg_void_map(obj: Id, sel: Sel, texture: Id, mode: u64, region: MTLRegion, level: u64, slice: u64);
    // `copyFromBuffer:sourceOffset:sourceBytesPerRow:sourceBytesPerImage:
    // sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:`
    // — `MTLSize` and `MTLOrigin` are 3×u64 aggregates, passed INDIRECTLY
    // like the region above.
    // `dispatchThreadgroups:threadsPerThreadgroup:` — two `MTLSize`s, each
    // passed INDIRECTLY like the region above.
    #[cfg(feature = "web-renderer")]
    #[link_name = "objc_msgSend"]
    fn msg_void_dispatch(obj: Id, sel: Sel, groups: MTLSize, per_group: MTLSize);
    #[link_name = "objc_msgSend"]
    fn msg_void_blit(
        obj: Id,
        sel: Sel,
        buffer: Id,
        offset: u64,
        per_row: u64,
        per_image: u64,
        size: MTLSize,
        texture: Id,
        slice: u64,
        level: u64,
        origin: MTLOrigin,
    );
}

// MARK: - Metal vocabulary (constants live in source, like the CG ones)

const PIXEL_FORMAT_RGBA8: u64 = 70; // MTLPixelFormatRGBA8Unorm — the mirror's byte order
const PIXEL_FORMAT_BGRA8: u64 = 80; // MTLPixelFormatBGRA8Unorm — the only format a layer takes
// MTLPixelFormatRGBA8Unorm_sRGB — the blur pyramid. An sRGB texture
// decodes on sample and encodes on write, so the whole chain averages
// in LINEAR light for free, which is the difference between glass and
// a grey halo.
const PIXEL_FORMAT_RGBA8_SRGB: u64 = 71;
const LOAD_ACTION_DONT_CARE: u64 = 0;
const LOAD_ACTION_LOAD: u64 = 1;
const LOAD_ACTION_CLEAR: u64 = 2;
const STORE_ACTION_STORE: u64 = 1;
const BLEND_ONE: u64 = 1;
const BLEND_SOURCE_ALPHA: u64 = 4;
const BLEND_ONE_MINUS_SOURCE_ALPHA: u64 = 5;
const BLEND_ZERO: u64 = 0;
/// `MTLBlendFactorSource1Alpha`: the alpha of a fragment's second output.
const BLEND_SOURCE1_ALPHA: u64 = 17;
const STORAGE_MODE_SHARED: u64 = 0;
const STORAGE_MODE_PRIVATE: u64 = 2;
const TEXTURE_USAGE_SHADER_READ: u64 = 1;
#[cfg(feature = "web-renderer")]
const TEXTURE_USAGE_SHADER_WRITE: u64 = 2;
const TEXTURE_USAGE_RENDER_TARGET: u64 = 4;
// CPUCacheModeWriteCombined | StorageModeShared — the CPU only writes
// instance bytes, the GPU only reads them.
const RESOURCE_SHARED_WRITE_COMBINED: u64 = 1;
const PRIMITIVE_TRIANGLE: u64 = 3;
const STATUS_COMPLETED: u64 = 4; // MTLCommandBufferStatus: Completed=4, Error=5
// MTLPurgeableState: what a resource may lose while nobody draws with it
const PURGEABLE_NON_VOLATILE: u64 = 2;
const PURGEABLE_VOLATILE: u64 = 3;
const PURGEABLE_EMPTY: u64 = 4;

// The run atlas: text tiles append into one shared texture. Runs wider
// than a chunk split into seamless chunks (texel reads are 1:1, a seam
// cannot show). Overflow drains the in-flight frames, resets the whole
// atlas and re-inserts the current frame — a copying collector, not a
// per-tile free list.

#[repr(C)]
struct MTLClearColor {
    red: f64,
    green: f64,
    blue: f64,
    alpha: f64,
}

#[repr(C)]
struct MTLOrigin {
    x: u64,
    y: u64,
    z: u64,
}

#[repr(C)]
struct MTLSize {
    width: u64,
    height: u64,
    depth: u64,
}

#[repr(C)]
struct MTLRegion {
    origin: MTLOrigin,
    size: MTLSize,
}

#[repr(C)]
struct MTLScissorRect {
    x: u64,
    y: u64,
    width: u64,
    height: u64,
}

#[repr(C)]
struct MTLViewport {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    near: f64,
    far: f64,
}

// MARK: - The wire format shared with the shaders

// The instance structs are the walk's (`bunny_ui::gpu::walk`) — every
// tier reads the same bytes. The shaders below spell them textually,
// and the asserts here pin the two spellings to one layout.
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

/// What one blur pass needs — the twin of `BlurParams` in the shader.
#[repr(C)]
#[derive(Clone, Copy)]
struct BlurParams {
    inv_dst: [f32; 2],
    direction: [f32; 2],
    source_level: f32,
    decode: f32,
    pad: [f32; 2],
}

const _: () = {
    assert!(std::mem::size_of::<BlurParams>() == 32);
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

// MARK: - Shaders (compiled at runtime; the structs above, textually)

// The prelude — the instance structs, the clip curve, the sprite vertex
// and its sampler — opens the world library too (feature `3d`), so a
// world's picture is clipped and placed like any other sprite.

// The coverage math is the CPU raster's, rewritten once:
// `clamp(0.5 - sdf, 0, 1)` IS `clamp(radius - distance + 0.5, 0, 1)` for
// the rounded corner, and the full signed distance (outside + inside
// terms) reproduces the straight spans exactly — every interior pixel
// center sits at least 0.5 inside an integer edge, so coverage saturates
// to 1.0 with no `radius < 0.5` branch.
/// Planar YUV 4:2:0 in the staging buffer to straight RGBA in a feed's
/// texture, the affine map the core derives from the matrix and range
/// (`Yuv::to_rgb`), and RGBA bytes there as they are. A pass that draws, and
/// neither a compute kernel nor a copy from a buffer to a texture, which is
/// one inside: the driver holds a second set of blocks (110 MB on an M5) for
/// a process that does both.
const FEED_SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct YuvParams {
    uint width;
    uint height;
    uint deep;
    float scale;
    float4 red;
    float4 green;
    float4 blue;
};

vertex float4 yuv_vertex(uint index [[vertex_id]]) {
    float2 corner = float2((index << 1) & 2, index & 2);
    return float4(corner * 2.0 - 1.0, 0.0, 1.0);
}

fragment float4 yuv_fragment(
    float4 position [[position]],
    device const uchar* planes [[buffer(0)]],
    constant YuvParams& p [[buffer(1)]]
) {
    uint2 at = uint2(position.xy);
    uint chroma_width = (p.width + 1) / 2;
    uint chroma_height = (p.height + 1) / 2;
    uint luma = at.y * p.width + at.x;
    uint chroma = (at.y / 2) * chroma_width + at.x / 2;
    uint cb = p.width * p.height + chroma;
    uint cr = cb + chroma_width * chroma_height;
    float3 yuv;
    if (p.deep != 0) {
        device const ushort* samples = (device const ushort*)planes;
        yuv = float3(samples[luma], samples[cb], samples[cr]);
    } else {
        yuv = float3(planes[luma], planes[cb], planes[cr]);
    }
    float4 s = float4(yuv * p.scale, 1.0);
    float3 rgb = clamp(float3(dot(p.red, s), dot(p.green, s), dot(p.blue, s)), 0.0, 1.0);
    return float4(rgb, 1.0);
}

// a byte over 255 is the byte again in a texture of bytes
fragment float4 rgba_fragment(
    float4 position [[position]],
    device const uchar4* texels [[buffer(0)]],
    constant uint& row [[buffer(1)]]
) {
    uint2 at = uint2(position.xy);
    return float4(texels[at.y * row + at.x]) / 255.0;
}
"#;

/// What the YUV shader reads besides the planes: `YuvParams` above.
#[repr(C)]
#[derive(Clone, Copy)]
struct YuvParams {
    width: u32,
    height: u32,
    deep: u32,
    scale: f32,
    red: [f32; 4],
    green: [f32; 4],
    blue: [f32; 4],
}

/// The pipelines of the feed shaders, planar YUV's and RGBA's, compiled on
/// their own so a failure costs the shader conversion only, and has RGBA
/// copied by a blit; null when they fail.
unsafe fn build_feeds(device: Id) -> [Id; 2] {
    unsafe {
        let mut error: Id = null_mut();
        let library = msg_id_id_id_ptr(
            device,
            sel("newLibraryWithSource:options:error:"),
            ns_string(FEED_SHADER),
            null_mut(),
            &mut error,
        );
        if library.is_null() {
            crate::trace::mark("X", format_args!("what=yuv-shader {}", error_message(error)));
            return [null_mut(); 2];
        }
        let pipelines = ["yuv_fragment", "rgba_fragment"].map(|fragment| {
            let format = PIXEL_FORMAT_RGBA8;
            build_pipeline(device, library, "yuv_vertex", fragment, format, PassBlend::Off)
                .unwrap_or_else(|error| {
                    crate::trace::mark("X", format_args!("what=yuv-shader {error}"));
                    null_mut()
                })
        });
        msg_void(library, sel("release"));
        pipelines
    }
}

const SHADER_PRELUDE: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct Uniforms {
    float2 viewport;
    // where the target's first pixel sits in the frame: zero for a
    // whole frame, the patch's corner for a patch
    float2 origin;
};

struct RectInstance {
    float4 rect;
    float4 clip;
    float4 params;
    uchar4 color;
    uchar4 color2;   // a gradient's far color (padding otherwise)
    float2 point2;   // rings: the centre; line: its end (padding otherwise)
    float4 radii;    // top left, top right, bottom right, bottom left
};

struct SpriteInstance {
    float4 dest;
    float4 tex;
    float4 clip;
    float4 tint;
};

constant float2 unit_corners[6] = {
    float2(0.0, 0.0), float2(1.0, 0.0), float2(0.0, 1.0),
    float2(0.0, 1.0), float2(1.0, 0.0), float2(1.0, 1.0)
};

static float4 to_ndc(float2 position, float2 viewport) {
    float2 unit = position / viewport;
    return float4(unit.x * 2.0 - 1.0, 1.0 - unit.y * 2.0, 0.0, 1.0);
}

// which of the four a pixel answers to: the box's own midpoint splits
// it in quarters, and a pixel far from every corner reads the same
// coverage whichever radius it picked — a straight edge does not
// depend on it
static float corner_at(float2 p, float4 rect, float4 radii) {
    float2 mid = (rect.xy + rect.zw) * 0.5;
    return p.x < mid.x ? (p.y < mid.y ? radii.x : radii.w)
                       : (p.y < mid.y ? radii.y : radii.z);
}

static float rect_sdf(float2 p, float4 rect, float4 radii) {
    float radius = corner_at(p, rect, radii);
    float2 shifted = max(rect.xy + radius - p, p - (rect.zw - radius));
    float outside = length(max(shifted, 0.0));
    float inside = min(max(shifted.x, shifted.y), 0.0);
    return outside + inside - radius;
}

static float rect_cov(float2 p, float4 rect, float4 radii) {
    return clamp(0.5 - rect_sdf(p, rect, radii), 0.0, 1.0);
}

struct RectVary {
    float4 position [[position]];
    uint id [[flat]];
};

vertex RectVary rect_vertex(uint vid [[vertex_id]],
                            uint iid [[instance_id]],
                            device const RectInstance* rects [[buffer(0)]],
                            constant Uniforms& uniforms [[buffer(1)]]) {
    RectInstance rect = rects[iid];
    // the clip cuts the QUAD, not the coverage: clips are snapped to
    // integers, so the cut falls between pixel centers — exactly the
    // CPU's integer clip
    float2 low = max(rect.rect.xy, rect.clip.xy);
    float2 high = max(min(rect.rect.zw, rect.clip.zw), low);
    float2 corner = unit_corners[vid];
    RectVary out;
    out.position = to_ndc(mix(low, high, corner) - uniforms.origin, uniforms.viewport);
    out.id = iid;
    return out;
}

struct ClipRound {
    float4 box;
    float4 radii;
};

// the curve that softens the run's clip. radius 0 is the straight
// rectangle the quad clamp already cut — and multiplying by 1.0 is
// exact, so a scene without a rounded clip leaves both shaders
// untouched, bit for bit
static float clip_cov(float2 p, constant ClipRound& round) {
    return any(round.radii > 0.0) ? rect_cov(p, round.box, round.radii) : 1.0;
}

struct SpriteVary {
    float4 position [[position]];
    uint id [[flat]];
};

vertex SpriteVary sprite_vertex(uint vid [[vertex_id]],
                                uint iid [[instance_id]],
                                device const SpriteInstance* sprites [[buffer(0)]],
                                constant Uniforms& uniforms [[buffer(1)]]) {
    SpriteInstance sprite = sprites[iid];
    // a picture between pixels covers the ones its edges cross: the quad
    // grows to the whole pixels (the grid is the identity for every other
    // sprite, whose dest is whole already)
    float2 low = max(floor(sprite.dest.xy), sprite.clip.xy);
    float2 high = max(min(ceil(sprite.dest.zw), sprite.clip.zw), low);
    float2 corner = unit_corners[vid];
    SpriteVary out;
    out.position = to_ndc(mix(low, high, corner) - uniforms.origin, uniforms.viewport);
    out.id = iid;
    return out;
}

// pixel coordinates, no normalisation: the sprite maps the box onto the
// picture, and the sampler scales it — linear
constexpr sampler live_sampler(coord::pixel, filter::linear, address::clamp_to_edge);
"#;

// The rest of the 2D library: the fragments, the panes, the blur.
const SHADER_BODY: &str = r#"
// the Gaussian shadow of a box, `bunny_ui::box_shadow` line by line
constant int SHADOW_ROWS = 16;

static float shadow_erf(float x) {
    float t = 1.0 / (1.0 + 0.47047 * abs(x));
    float tail = t * (0.3480242 + t * (-0.0958798 + t * 0.7478556)) * exp(-x * x);
    return x < 0.0 ? tail - 1.0 : 1.0 - tail;
}

static float shadow_within(float from, float to, float at, float scale) {
    return 0.5 * (shadow_erf((at - from) * scale) - shadow_erf((at - to) * scale));
}

static float shadow_indent(float radius, float depth) {
    float rise = max(radius - depth, 0.0);
    return depth >= radius ? 0.0 : radius - sqrt(max(radius * radius - rise * rise, 0.0));
}

static float shadow_blur(float2 p, float4 shape, float4 radii, float sigma) {
    if (shape.z <= shape.x || shape.w <= shape.y) {
        return 0.0;
    }
    float scale = 1.0 / (sigma * 1.41421356);
    float reach = 3.0 * sigma;
    float upper = max(radii.x, radii.y);
    float lower = max(radii.z, radii.w);
    if ((p.y - reach >= shape.y + upper && p.y + reach <= shape.w - lower) || upper + lower <= 0.0) {
        return shadow_within(shape.x, shape.z, p.x, scale) * shadow_within(shape.y, shape.w, p.y, scale);
    }
    float from = max(p.y - reach, shape.y);
    float to = min(p.y + reach, shape.w);
    if (to <= from) {
        return 0.0;
    }
    float row = (to - from) / float(SHADOW_ROWS);
    float sum = 0.0;
    for (int index = 0; index < SHADOW_ROWS; index++) {
        float start = from + row * float(index);
        float middle = start + row * 0.5;
        float above = middle - shape.y;
        float below = shape.w - middle;
        float west = max(shadow_indent(radii.x, above), shadow_indent(radii.w, below));
        float east = max(shadow_indent(radii.y, above), shadow_indent(radii.z, below));
        sum += shadow_within(start, start + row, p.y, scale)
            * shadow_within(shape.x + west, shape.z - east, p.x, scale);
    }
    return sum;
}

static float shadow_cov(float2 p, RectInstance shadow, RectInstance cast) {
    float own = rect_cov(p, cast.rect, cast.radii);
    if (shadow.params.x > 0.0) {
        return own <= 0.0 ? 0.0 : own * (1.0 - shadow_blur(p, cast.params, shadow.radii, shadow.params.y));
    }
    return own >= 1.0 ? 0.0 : (1.0 - own) * shadow_blur(p, cast.params, shadow.radii, shadow.params.y);
}

fragment float4 rect_fragment(RectVary in [[stage_in]],
                              device const RectInstance* rects [[buffer(0)]],
                              constant ClipRound& round [[buffer(1)]],
                              constant Uniforms& uniforms [[buffer(2)]]) {
    RectInstance rect = rects[in.id];
    // the frame's pixel, wherever the target sits in it
    float2 p = in.position.xy + uniforms.origin;
    float kind = rect.params.z;
    float coverage;
    if (kind == 0.0) {
        // fill: the cpu corner ramp, clamp(radius - d + 0.5, 0, 1)
        coverage = rect_cov(p, rect.rect, rect.radii);
    } else if (kind == 1.0) {
        // stroke: outer coverage minus the inner rect's — the inset
        // keeps the same corner center as the cpu ring, and integer
        // edges keep the straight bars exact and never double-blended
        float thickness = rect.params.y;
        float4 inner = float4(rect.rect.xy + thickness, rect.rect.zw - thickness);
        float4 inner_radii = max(rect.radii - thickness, 0.0);
        coverage = clamp(
            rect_cov(p, rect.rect, rect.radii) - rect_cov(p, inner, inner_radii),
            0.0, 1.0);
    } else if (kind == 2.0) {
        // shadow: quadratic falloff outside the rounded core — the quad
        // arrives pre-expanded, params.w undoes the expansion
        float expansion = rect.params.w;
        float4 base = float4(rect.rect.xy + expansion, rect.rect.zw - expansion);
        float corner = corner_at(p, base, rect.radii);
        float reach = rect.params.y;
        float2 delta = p - clamp(p, base.xy + corner, base.zw - corner);
        float distance = length(delta) - corner;
        float strength = 1.0 - distance / reach;
        coverage = (distance > 0.0 && distance < reach) ? strength * strength : 0.0;
    } else if (kind == 6.0) {
        coverage = shadow_cov(p, rect, rects[in.id + 1]);
    } else {
        // the gradients cover the fill's shape and change color per
        // pixel: rings from point2 (params.y and .w are the radii), or
        // a ramp from rect.xy to point2. The cpu resolved every number
        // in f64 — this only mixes.
        coverage = rect_cov(p, rect.rect, rect.radii);
        float t;
        if (kind == 3.0) {
            float distance = length(p - rect.point2);
            t = saturate((distance - rect.params.y) / (rect.params.w - rect.params.y));
        } else if (kind == 5.0) {
            // the ellipse is a circle in a Y-scaled space; params.x
            // carries the aspect, so the cover is the plain box
            coverage = rect_cov(p, rect.rect, float4(0.0));
            float2 away = p - rect.point2;
            float distance = length(float2(away.x, away.y / rect.params.x));
            t = saturate((distance - rect.params.y) / (rect.params.w - rect.params.y));
        } else {
            float2 origin = float2(rect.params.y, rect.params.w);
            float2 axis = rect.point2 - origin;
            float length2 = dot(axis, axis);
            t = length2 > 0.0 ? saturate(dot(p - origin, axis) / length2) : 1.0;
        }
        // the cpu rounds the mixed color to bytes before blending;
        // rounding here keeps the two within one step
        float4 near = float4(rect.color);
        float4 far = float4(rect.color2);
        float4 mixed = floor(mix(near, far, t) + 0.5) / 255.0;
        return float4(mixed.rgb, mixed.a * coverage * clip_cov(p, round));
    }
    float4 color = float4(rect.color) / 255.0;
    return float4(color.rgb, color.a * coverage * clip_cov(p, round));
}

fragment float4 sprite_fragment(SpriteVary in [[stage_in]],
                                device const SpriteInstance* sprites [[buffer(0)]],
                                constant ClipRound& round [[buffer(1)]],
                                constant Uniforms& uniforms [[buffer(2)]],
                                texture2d<float, access::read> atlas [[texture(0)]]) {
    SpriteInstance sprite = sprites[in.id];
    float2 p = in.position.xy + uniforms.origin;
    float2 shift = sprite.dest.xy - floor(sprite.dest.xy);
    if (any(shift != 0.0)) {
        // a picture BETWEEN pixels (`composite_subpixel`): the texel whose
        // centre lies up and left of this pixel's, and the share of it and
        // of its three neighbours that this pixel covers. Summed in
        // premultiplied colour — a transparent texel adds nothing, whatever
        // RGB its decoder left — and nothing is read outside the tile
        float2 at = sprite.tex.xy + (p - sprite.dest.xy) - 0.5;
        float2 low = floor(at);
        float2 f = at - low;
        float4 sum = float4(0.0);
        for (int dy = 0; dy < 2; dy++) {
            for (int dx = 0; dx < 2; dx++) {
                float2 texel = low + float2(dx, dy);
                float share = (dx == 0 ? 1.0 - f.x : f.x) * (dy == 0 ? 1.0 - f.y : f.y);
                if (share > 0.0 && all(texel >= sprite.tex.xy) && all(texel < sprite.tex.zw)) {
                    float4 ink = atlas.read(uint2(texel));
                    sum += share * float4(ink.rgb * ink.a, ink.a);
                }
            }
        }
        if (sum.a <= 0.0) {
            return float4(0.0);
        }
        // straight out, like every sprite: the blend premultiplies
        return float4(sum.rgb / sum.a, sum.a * clip_cov(p, round));
    }
    float2 ratio = (sprite.tex.zw - sprite.tex.xy) / (sprite.dest.zw - sprite.dest.xy);
    // Sample the pixel centre: a fast-math reciprocal just below one
    // must not round an integer texel boundary into its left neighbour.
    float2 texel = sprite.tex.xy + (p - sprite.dest.xy) * ratio;
    // straight alpha in, straight alpha out — only the coverage moves,
    // and text under a rounded corner loses its square edge at last
    // tinted first: a glyph is a white mask, and its strength rounds to a
    // byte before the clip takes its share (`glyph::scaled`)
    float4 ink = atlas.read(uint2(texel)) * sprite.tint;
    ink.a = floor(ink.a * 255.0 + 0.5) / 255.0;
    return float4(ink.rgb, ink.a * clip_cov(p, round));
}

// a premultiplied picture (`RunKind::Premultiplied`): texel for texel,
// every channel already carrying its alpha, so the clip's coverage scales
// all four and the pipeline lays it ONE over ONE_MINUS_SOURCE_ALPHA. A
// live texture is read the same way, never through its sampler.
fragment float4 premultiplied_fragment(SpriteVary in [[stage_in]],
                                       device const SpriteInstance* sprites [[buffer(0)]],
                                       constant ClipRound& round [[buffer(1)]],
                                       constant Uniforms& uniforms [[buffer(2)]],
                                       texture2d<float, access::read> picture [[texture(0)]]) {
    SpriteInstance sprite = sprites[in.id];
    float2 p = in.position.xy + uniforms.origin;
    float2 ratio = (sprite.tex.zw - sprite.tex.xy) / (sprite.dest.zw - sprite.dest.xy);
    float2 texel = sprite.tex.xy + (p - sprite.dest.xy) * ratio;
    return picture.read(uint2(texel)) * clip_cov(p, round);
}

// a feed's sprite: the picture is its own size and the box is another,
// so the sampler scales — linear — from the pixel's centre in the box
// to its place in the picture.
fragment float4 live_fragment(SpriteVary in [[stage_in]],
                              device const SpriteInstance* sprites [[buffer(0)]],
                              constant ClipRound& round [[buffer(1)]],
                              constant Uniforms& uniforms [[buffer(2)]],
                              texture2d<float> live [[texture(0)]]) {
    SpriteInstance sprite = sprites[in.id];
    float2 p = in.position.xy + uniforms.origin;
    float2 ratio = (sprite.tex.zw - sprite.tex.xy) / (sprite.dest.zw - sprite.dest.xy);
    float2 texel = sprite.tex.xy + (p - sprite.dest.xy) * ratio;
    float4 ink = live.sample(live_sampler, texel);
    return float4(ink.rgb, ink.a * clip_cov(p, round));
}

// a picture under an affine map: the texel box one texel wider all
// round, mapped — the fade past the picture's edge lands inside the quad
struct TurnedInstance {
    float4 axes;    // device px per texel: the x axis, then the y axis
    float4 origin;  // the corner of texel tex.xy, the opacity
    float4 tex;
    float4 clip;
};

struct TurnedVary {
    float4 position [[position]];
    uint id [[flat]];
};

vertex TurnedVary turned_vertex(uint vid [[vertex_id]],
                                uint iid [[instance_id]],
                                device const TurnedInstance* turned [[buffer(0)]],
                                constant Uniforms& uniforms [[buffer(1)]]) {
    TurnedInstance sprite = turned[iid];
    float2 texel = mix(sprite.tex.xy - 1.0, sprite.tex.zw + 1.0, unit_corners[vid]) - sprite.tex.xy;
    float2 p = sprite.origin.xy + sprite.axes.xy * texel.x + sprite.axes.zw * texel.y;
    TurnedVary out;
    out.position = to_ndc(p - uniforms.origin, uniforms.viewport);
    out.id = iid;
    return out;
}

// the pixel's centre mapped back onto the picture, and the four texels
// around it summed premultiplied — a texel past the picture's edge is
// clear, so the turned edge fades over one texel (`composite_affine`)
fragment float4 turned_fragment(TurnedVary in [[stage_in]],
                                device const TurnedInstance* turned [[buffer(0)]],
                                constant ClipRound& round [[buffer(1)]],
                                constant Uniforms& uniforms [[buffer(2)]],
                                texture2d<float, access::read> picture [[texture(0)]]) {
    TurnedInstance sprite = turned[in.id];
    float2 p = in.position.xy + uniforms.origin;
    if (any(p < sprite.clip.xy) || any(p >= sprite.clip.zw)) {
        discard_fragment();
    }
    float4 m = sprite.axes;
    float2 d = p - sprite.origin.xy;
    float2 local = float2(m.w * d.x - m.z * d.y, m.x * d.y - m.y * d.x) / (m.x * m.w - m.z * m.y);
    float2 at = sprite.tex.xy + local - 0.5;
    float2 low = floor(at);
    float2 f = at - low;
    float4 sum = float4(0.0);
    for (int dy = 0; dy < 2; dy++) {
        for (int dx = 0; dx < 2; dx++) {
            float2 texel = low + float2(dx, dy);
            float share = (dx == 0 ? 1.0 - f.x : f.x) * (dy == 0 ? 1.0 - f.y : f.y);
            if (share > 0.0 && all(texel >= sprite.tex.xy) && all(texel < sprite.tex.zw)) {
                float4 ink = picture.read(uint2(texel));
                sum += share * float4(ink.rgb * ink.a, ink.a);
            }
        }
    }
    if (sum.a <= 0.0) {
        discard_fragment();
    }
    return float4(sum.rgb / sum.a, sum.a * sprite.origin.z * clip_cov(p, round));
}

// MARK: - Liquid glass
//
// The material of `glass.rs`, textually. Every constant below is that
// module's, and the parity tests hold the two answers together.
//
// A pane READS the scene, and a drawable cannot be read
// (`framebufferOnly` stays YES — turning it off costs lossless
// compression and the direct-to-display path on EVERY frame, glass or
// not). So a frame that carries glass renders into an offscreen colour
// texture and is blitted over at the end. A frame without glass never
// pays a byte of this.

struct BlurParams {
    float2 inv_dst;     // 1 / destination size in px
    float2 direction;   // (1,0) horizontal, (0,1) vertical
    float source_level; // the mip this pass reads
    float decode;       // 1 when the source is raw scene colour
    float2 pad;
};

struct FullVary {
    float4 position [[position]];
};

// One oversized triangle: no shared edge for the rasterizer to seam,
// and three vertices instead of four.
vertex FullVary full_vertex(uint vid [[vertex_id]]) {
    float2 uv = float2(float((vid << 1) & 2), float(vid & 2));
    return FullVary{float4(uv * 2.0 - 1.0, 0.0, 1.0)};
}

// An exact copy: no sampler, no filtering, no uv to get backwards, and
// no colour conversion — the scene texture carries the drawable's own
// format.
fragment float4 blit_fragment(FullVary in [[stage_in]],
                              texture2d<float, access::read> source [[texture(0)]]) {
    return source.read(uint2(in.position.xy));
}

// nine bilinear taps == a seventeen-tap gaussian at sigma 2.6 texels
constant float BLUR_W[5] = {0.153584, 0.256886, 0.125975, 0.034902, 0.005445};
constant float BLUR_O[5] = {0.0, 1.44475, 3.37341, 5.30746, 7.24824};

constant float GLASS_SIGMA_L0 = 5.2;
constant float GLASS_MAX_LEVEL = 3.0;
constant float GLASS_RIM_FLOOR = 0.1;
constant float GLASS_RIM_FALLOFF = 1.7;
constant float2 GLASS_LIGHT_DIR = float2(-0.70710678, -0.70710678);
constant float3 GLASS_LUMA = float3(0.2126, 0.7152, 0.0722);
constant float GLASS_OUTER_AMOUNT_RATIO = 0.25;
constant float GLASS_OUTER_HEIGHT_RATIO = 0.5;
constant float GLASS_VIBRANT_SATURATION = 2.069;
constant float GLASS_VIBRANT_GAIN = 1.45;
constant float GLASS_VIBRANT_BIAS = 0.05;
constant float GLASS_GRAD_RADIUS_FACTOR = 1.5;

static float3 srgb_to_linear3(float3 c) {
    return select(pow((c + 0.055) / 1.055, 2.4), c / 12.92, c <= 0.04045);
}

static float3 linear_to_srgb3(float3 c) {
    return select(1.055 * pow(c, 1.0 / 2.4) - 0.055, c * 12.92, c <= 0.0031308);
}

static float4 blur_tap(texture2d<float> source, sampler s, float2 uv,
                       constant BlurParams& params) {
    float4 c = source.sample(s, uv, level(params.source_level));
    if (params.decode != 0.0) {
        // colour only: a transfer function never applies to alpha
        return float4(srgb_to_linear3(c.rgb), c.a);
    }
    return c;
}

// The destination is half the resolution of the source, and the offsets
// are in DESTINATION texels — which is what makes the downsample free:
// each bilinear tap already averages a 2x2 neighbourhood.
fragment float4 blur_fragment(FullVary in [[stage_in]],
                              constant BlurParams& params [[buffer(0)]],
                              texture2d<float> source [[texture(0)]]) {
    constexpr sampler s(mag_filter::linear, min_filter::linear,
                        mip_filter::linear, address::clamp_to_edge);
    float2 uv = in.position.xy * params.inv_dst;
    float2 step = params.direction * params.inv_dst;
    float4 acc = blur_tap(source, s, uv, params) * BLUR_W[0];
    for (uint i = 1; i < 5; i++) {
        float2 away = step * BLUR_O[i];
        acc += (blur_tap(source, s, uv + away, params) +
                blur_tap(source, s, uv - away, params)) * BLUR_W[i];
    }
    return acc;
}

struct GlassInstance {
    float4 rect;
    float4 clip;
    float4 radii;
    float4 lens;    // blur, refraction band, refraction amount, chromatic
    float4 finish;  // highlight band, highlight intensity, saturation, brightness
    float4 touch;   // sheen, spot x, spot y, spot radius
    uchar4 tint;
    uchar4 highlight;
    float spot_alpha;
    float opacity;  // how much of the pane lands over the scene
};

struct GlassVary {
    float4 position [[position]];
    uint id [[flat]];
};

// the lens profile: a quarter circle, one at the rim and flat at the
// centre, with an INFINITE slope at the rim
static float glass_circle_map(float x) {
    float c = saturate(x);
    return 1.0 - sqrt(max(1.0 - c * c, 0.0));
}

// the pyramid level a blur reads — `glass::level_for`, word for word
static float glass_level(float sigma) {
    return clamp(log2(max(sigma, GLASS_SIGMA_L0) / GLASS_SIGMA_L0), 0.0, GLASS_MAX_LEVEL);
}

// the analytic gradient of the rounded-rect field. Deliberately not
// dfdx/dfdy: those are quantised to 2x2 fragment quads, which shows as
// a stair-stepped rim
static float2 glass_normal(float2 center_to_point, float2 corner_center) {
    float2 s = float2(center_to_point.x < 0.0 ? -1.0 : 1.0,
                      center_to_point.y < 0.0 ? -1.0 : 1.0);
    float2 m = max(corner_center, 0.0);
    float l = length(m);
    if (l > 1e-5) {
        return s * (m / l);
    }
    return corner_center.x > corner_center.y ? float2(s.x, 0.0) : float2(0.0, s.y);
}

vertex GlassVary glass_vertex(uint vid [[vertex_id]],
                              uint iid [[instance_id]],
                              device const GlassInstance* panes [[buffer(0)]],
                              constant Uniforms& uniforms [[buffer(1)]]) {
    GlassInstance pane = panes[iid];
    float2 low = max(pane.rect.xy, pane.clip.xy);
    float2 high = max(min(pane.rect.zw, pane.clip.zw), low);
    float2 corner = unit_corners[vid];
    GlassVary out;
    out.position = to_ndc(mix(low, high, corner) - uniforms.origin, uniforms.viewport);
    out.id = iid;
    return out;
}

// What a pane writes: its pixel, and how solid that pixel is. The scene a
// pane reads may not be solid, in a window that stands on a blur, and the
// pixel it answers is then premultiplied with an alpha of its own. It takes
// the PLACE of what the pane covers: the first alpha is how much of the
// destination gives way, the second is the alpha the new pixel brings.
// Over a solid scene the second is 1 and this is source-over, bit for bit.
struct PaneOut {
    float4 color [[color(0), index(0)]];
    float4 solid [[color(0), index(1)]];
};

fragment PaneOut glass_fragment(GlassVary in [[stage_in]],
                                device const GlassInstance* panes [[buffer(0)]],
                                constant ClipRound& round [[buffer(1)]],
                                constant Uniforms& uniforms [[buffer(2)]],
                                texture2d<float> pyramid [[texture(0)]]) {
    // trilinear, so a blur that crosses a level slides instead of
    // snapping
    constexpr sampler s(mag_filter::linear, min_filter::linear,
                        mip_filter::linear, address::clamp_to_edge);
    GlassInstance pane = panes[in.id];
    float2 point = in.position.xy + uniforms.origin;

    float2 half_size = (pane.rect.zw - pane.rect.xy) * 0.5;
    float2 center_to_point = point - pane.rect.xy - half_size;
    float radius = corner_at(point, pane.rect, pane.radii);
    float2 corner_to_point = abs(center_to_point) - half_size;
    float2 corner_center = corner_to_point + radius;
    float sdf = length(max(corner_center, 0.0)) +
                min(max(corner_center.x, corner_center.y), 0.0) - radius;
    float coverage = clamp(0.5 - sdf, 0.0, 1.0);
    if (coverage <= 0.0) {
        return PaneOut{float4(0.0), float4(0.0)};
    }
    float depth = max(-sdf, 0.0);

    // the direction field, ovalised so a corner sweeps instead of
    // kinking. The true radius already cut the shape above
    float grad_radius = min(radius * GLASS_GRAD_RADIUS_FACTOR, min(half_size.x, half_size.y));
    float2 normal = glass_normal(center_to_point, corner_to_point + grad_radius);

    // two opposed bands on one quarter-circle profile. The main one
    // samples INWARD: the rim magnifies, a convex lens. Outward pinches
    float band = max(pane.lens.y, 1.0);
    float inner = glass_circle_map(1.0 - depth / band);
    float outer = glass_circle_map(1.0 - depth / (band * GLASS_OUTER_HEIGHT_RATIO));
    float profile = inner - outer * GLASS_OUTER_AMOUNT_RATIO;
    float2 displace = normal * (-pane.lens.z * profile);

    // sharper where the lens works, frosted on the face
    float sharpen = 1.0 - saturate(depth / band);
    float mip = max(glass_level(pane.lens.x) - sharpen, 0.0);
    float2 inv_viewport = 1.0 / uniforms.viewport;
    float2 base = point * inv_viewport;
    float4 sampled;
    if (pane.lens.w > 0.0) {
        float spread = pane.lens.w;
        float4 red = pyramid.sample(s, base + displace * (1.0 - spread) * inv_viewport, level(mip));
        float4 green = pyramid.sample(s, base + displace * inv_viewport, level(mip));
        float4 blue = pyramid.sample(s, base + displace * (1.0 + spread) * inv_viewport, level(mip));
        sampled = float4(red.r, green.g, blue.b, green.a);
    } else {
        sampled = pyramid.sample(s, base + displace * inv_viewport, level(mip));
    }

    // back to the engine's colour space FIRST: the saturation this
    // material is tuned against runs on ENCODED values, unlike the
    // blur, which must average in linear light
    float alpha = max(sampled.a, 1e-4);
    float3 rgb = linear_to_srgb3(sampled.rgb / alpha);
    float luma = dot(rgb, GLASS_LUMA);
    rgb = (luma + (rgb - luma) * pane.finish.z) * pane.finish.w;
    float4 color = float4(rgb, sampled.a);

    // the tint, over
    float4 tint = float4(pane.tint) / 255.0;
    color = float4(mix(color.rgb, tint.rgb, tint.a), tint.a + color.a * (1.0 - tint.a));

    // the specular rim: a thin band lit along BOTH diagonals, in the
    // colour of the scene under it, ADDED instead of painted
    float rim = 1.0 - saturate(depth / max(pane.finish.x, 1.0));
    float axis = abs(dot(normal, GLASS_LIGHT_DIR));
    float ring = GLASS_RIM_FLOOR + (1.0 - GLASS_RIM_FLOOR) * pow(axis, GLASS_RIM_FALLOFF);
    float4 highlight = float4(pane.highlight) / 255.0;
    float strength = pane.finish.y * rim * rim * ring * highlight.a;
    if (strength > 0.0) {
        float grey = dot(color.rgb, GLASS_LUMA);
        float3 vibrant = saturate(
            (grey + (color.rgb - grey) * GLASS_VIBRANT_SATURATION) * GLASS_VIBRANT_GAIN
            + GLASS_VIBRANT_BIAS);
        color = float4(saturate(color.rgb + vibrant * highlight.rgb * strength), color.a);
    }

    // the touch: a flat wash plus a pool of light, both additive and
    // both zero unless the pane asked
    float spot = 0.0;
    if (pane.spot_alpha > 0.0 && pane.touch.w > 0.0) {
        float away = distance(point, pane.touch.yz);
        float fall = 1.0 - saturate(away / pane.touch.w);
        spot = pane.spot_alpha * fall * fall;
    }
    float touch = saturate(pane.touch.x + spot);
    if (touch > 0.0) {
        color = float4(saturate(color.rgb + touch), color.a);
    }

    // the pane's own blend (`PassBlend::Pane`): the colour lands by the
    // coverage, the destination keeps the rest, and the alpha that lands
    // is the pixel's own
    PaneOut out;
    out.color = float4(color.rgb, coverage * pane.opacity * clip_cov(point, round));
    out.solid = float4(0.0, 0.0, 0.0, color.a);
    return out;
}
"#;

// MARK: - Selectors of the hot path

/// Registered ONCE — `sel()` allocates a `CString` per call, a price the
/// per-frame path refuses to pay.
struct Sels {
    render_pass_descriptor: Sel,
    color_attachments: Sel,
    object_at: Sel,
    set_texture: Sel,
    set_load_action: Sel,
    set_store_action: Sel,
    set_clear_color: Sel,
    set_scissor_rect: Sel,
    command_buffer: Sel,
    encoder: Sel,
    end_encoding: Sel,
    present_drawable: Sel,
    commit: Sel,
    wait_completed: Sel,
    next_drawable: Sel,
    texture: Sel,
    set_contents_scale: Sel,
    set_drawable_size: Sel,
    get_bytes: Sel,
    set_pipeline: Sel,
    set_vertex_buffer: Sel,
    set_fragment_buffer: Sel,
    set_vertex_bytes: Sel,
    set_fragment_bytes: Sel,
    draw: Sel,
    /// The plain three-vertex draw the fullscreen passes make.
    draw_plain: Sel,
    /// The mip a blur pass writes into.
    set_level: Sel,
    set_fragment_texture: Sel,
    set_presents_with_transaction: Sel,
    wait_scheduled: Sel,
    present: Sel,
    status: Sel,
    gpu_start: Sel,
    gpu_end: Sel,
    retain: Sel,
    release: Sel,
    contents: Sel,
    /// The blit pass a frame with feeds opens first.
    blit_encoder: Sel,
    copy_to_texture: Sel,
}

impl Sels {
    unsafe fn new() -> Sels {
        unsafe {
            Sels {
                render_pass_descriptor: sel("renderPassDescriptor"),
                color_attachments: sel("colorAttachments"),
                object_at: sel("objectAtIndexedSubscript:"),
                set_texture: sel("setTexture:"),
                set_load_action: sel("setLoadAction:"),
                set_store_action: sel("setStoreAction:"),
                set_clear_color: sel("setClearColor:"),
                set_scissor_rect: sel("setScissorRect:"),
                command_buffer: sel("commandBuffer"),
                encoder: sel("renderCommandEncoderWithDescriptor:"),
                end_encoding: sel("endEncoding"),
                present_drawable: sel("presentDrawable:"),
                commit: sel("commit"),
                wait_completed: sel("waitUntilCompleted"),
                next_drawable: sel("nextDrawable"),
                texture: sel("texture"),
                set_contents_scale: sel("setContentsScale:"),
                set_drawable_size: sel("setDrawableSize:"),
                get_bytes: sel("getBytes:bytesPerRow:fromRegion:mipmapLevel:"),
                set_pipeline: sel("setRenderPipelineState:"),
                set_vertex_buffer: sel("setVertexBuffer:offset:atIndex:"),
                set_fragment_buffer: sel("setFragmentBuffer:offset:atIndex:"),
                set_vertex_bytes: sel("setVertexBytes:length:atIndex:"),
                set_fragment_bytes: sel("setFragmentBytes:length:atIndex:"),
                draw: sel("drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"),
                draw_plain: sel("drawPrimitives:vertexStart:vertexCount:"),
                set_level: sel("setLevel:"),
                set_fragment_texture: sel("setFragmentTexture:atIndex:"),
                set_presents_with_transaction: sel("setPresentsWithTransaction:"),
                wait_scheduled: sel("waitUntilScheduled"),
                present: sel("present"),
                status: sel("status"),
                gpu_start: sel("GPUStartTime"),
                gpu_end: sel("GPUEndTime"),
                retain: sel("retain"),
                release: sel("release"),
                contents: sel("contents"),
                blit_encoder: sel("blitCommandEncoder"),
                copy_to_texture: sel(
                    "copyFromBuffer:sourceOffset:sourceBytesPerRow:sourceBytesPerImage:\
                     sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:",
                ),
            }
        }
    }
}

// MARK: - The stack (device, queue, pipelines)

/// Everything a render target needs, window or offscreen. Built once;
/// any failure prints one line and the caller falls back to the CPU.
struct MetalStack {
    device: Id,
    queue: Id,
    /// The process's one device and queue this stack draws with, when an app shares them
    /// ([`channel::share`]); `device` and `queue` are then its own references to them.
    _channel: Option<std::sync::Arc<channel::Channel>>,
    rect_pipeline: Id,
    /// The rect shaders under the erase blend — [`RunKind::Knockout`].
    knockout_pipeline: Id,
    sprite_pipeline: Id,
    /// The feeds' pipeline: the sprite vertex over a LINEAR sampler, so
    /// a picture of one size lands in a box of another.
    live_pipeline: Id,
    /// Premultiplied pictures — [`RunKind::Premultiplied`]: texel for
    /// texel under [`PassBlend::Premultiplied`].
    premultiplied_pipeline: Id,
    /// Pictures under an affine map — [`RunKind::Turned`].
    turned_pipeline: Id,
    /// The three pipelines liquid glass adds: the pane itself, one
    /// separable blur pass, and the copy of the offscreen scene onto
    /// the target a frame with glass cannot render into directly.
    glass_pipeline: Id,
    blur_pipeline: Id,
    blit_pipeline: Id,
    /// The pass that turns a planar YUV feed into its RGBA texture, or
    /// null when it did not compile (the walk then converts on the CPU).
    yuv_pipeline: Id,
    /// The pass that writes an RGBA feed's bytes into its texture, or null
    /// when it did not compile (a blit then copies them).
    rgba_pipeline: Id,
    /// The render-target format the pipelines bound to — the scene
    /// texture a glass frame renders into must match it.
    format: u64,
    pass_class: Id, // MTLRenderPassDescriptor — the class object is stable
    sels: Sels,
}

pub(crate) unsafe fn default_device() -> Option<Id> {
    let device = unsafe { MTLCreateSystemDefaultDevice() };
    (!device.is_null()).then_some(device)
}

/// A shared-storage, shader-read texture of `pixel_format` the CPU may
/// fill with `upload_texture` — the atlas's own kind, by any format.
pub(crate) unsafe fn shared_texture(device: Id, pixel_format: u64, width: u32, height: u32) -> Id {
    unsafe {
        let descriptor = msg_id_u64_u64_u64_bool(
            class("MTLTextureDescriptor"),
            sel("texture2DDescriptorWithPixelFormat:width:height:mipmapped:"),
            pixel_format,
            width as u64,
            height as u64,
            0,
        );
        msg_void_u64(descriptor, sel("setUsage:"), TEXTURE_USAGE_SHADER_READ);
        msg_void_u64(descriptor, sel("setStorageMode:"), STORAGE_MODE_SHARED);
        msg_id_arg(device, sel("newTextureWithDescriptor:"), descriptor)
    }
}

/// One tile of rows into a shared texture: `bytes` starts at the tile's
/// first texel and the rows are `pitch_px` apart (four bytes a pixel).
pub(crate) unsafe fn upload_texture(texture: Id, x: u32, y: u32, w: u32, h: u32, bytes: &[u8], pitch_px: u32) {
    unsafe {
        msg_void_region_u64_ptr_u64(
            texture,
            sel("replaceRegion:mipmapLevel:withBytes:bytesPerRow:"),
            MTLRegion {
                origin: MTLOrigin { x: x as u64, y: y as u64, z: 0 },
                size: MTLSize { width: w as u64, height: h as u64, depth: 1 },
            },
            0,
            bytes.as_ptr() as *const c_void,
            (pitch_px * 4) as u64,
        );
    }
}

impl Drop for MetalStack {
    fn drop(&mut self) {
        for object in [
            self.rect_pipeline,
            self.knockout_pipeline,
            self.sprite_pipeline,
            self.live_pipeline,
            self.premultiplied_pipeline,
            self.turned_pipeline,
            self.glass_pipeline,
            self.blur_pipeline,
            self.blit_pipeline,
            self.yuv_pipeline,
            self.rgba_pipeline,
            self.queue,
            self.device,
        ] {
            if !object.is_null() {
                unsafe { msg_void(object, self.sels.release) };
            }
        }
    }
}

impl MetalStack {
    /// `format` is the render-target pixel format the pipelines bind to:
    /// BGRA for the layer, RGBA for offscreen readback.
    fn create(format: u64) -> Option<MetalStack> {
        unsafe {
            let device = default_device()?;
            let pool = objc_autoreleasePoolPush();
            let result = Self::build(device, format);
            objc_autoreleasePoolPop(pool);
            if let Err(reason) = &result {
                eprintln!("bunny_ui metal: {reason} — presenting by cpu");
            }
            result.ok()
        }
    }

    unsafe fn build(device: Id, format: u64) -> Result<MetalStack, String> {
        unsafe {
            let channel = channel::shared();
            let queue = match &channel {
                Some(channel) => msg_id(channel.queue, sel("retain")),
                None => msg_id(device, sel("newCommandQueue")),
            };
            if queue.is_null() {
                return Err("the device gave no command queue".to_string());
            }
            let mut error: Id = null_mut();
            let library = msg_id_id_id_ptr(
                device,
                sel("newLibraryWithSource:options:error:"),
                ns_string(&format!("{SHADER_PRELUDE}{SHADER_BODY}")),
                null_mut(), // nil options: no fast-math surprises to audit
                &mut error,
            );
            if library.is_null() {
                return Err(format!("shader compile failed: {}", error_message(error)));
            }
            let rect_pipeline = build_pipeline(
                device, library, "rect_vertex", "rect_fragment", format, PassBlend::Over,
            )?;
            // the same shape, taken away instead of painted: the rect
            // shaders, and a blend that keeps only what the shape leaves
            let knockout_pipeline = build_pipeline(
                device, library, "rect_vertex", "rect_fragment", format, PassBlend::Erase,
            )?;
            let sprite_pipeline = build_pipeline(
                device, library, "sprite_vertex", "sprite_fragment", format, PassBlend::Over,
            )?;
            let live_pipeline = build_pipeline(
                device, library, "sprite_vertex", "live_fragment", format, PassBlend::Over,
            )?;
            let premultiplied_pipeline = build_pipeline(
                device,
                library,
                "sprite_vertex",
                "premultiplied_fragment",
                format,
                PassBlend::Premultiplied,
            )?;
            let turned_pipeline = build_pipeline(
                device,
                library,
                "turned_vertex",
                "turned_fragment",
                format,
                PassBlend::Over,
            )?;
            // a pane blends over the scene like any other paint; the
            // blur and the blit REPLACE what they write (a pass that
            // covers its whole destination has nothing to keep)
            let glass_pipeline = build_pipeline(
                device, library, "glass_vertex", "glass_fragment", format, PassBlend::Pane,
            )?;
            let blur_pipeline = build_pipeline(
                device,
                library,
                "full_vertex",
                "blur_fragment",
                PIXEL_FORMAT_RGBA8_SRGB,
                PassBlend::Off,
            )?;
            let blit_pipeline = build_pipeline(
                device, library, "full_vertex", "blit_fragment", format, PassBlend::Off,
            )?;
            msg_void(library, sel("release"));
            let [yuv_pipeline, rgba_pipeline] = build_feeds(device);
            Ok(MetalStack {
                device,
                queue,
                _channel: channel,
                rect_pipeline,
                knockout_pipeline,
                sprite_pipeline,
                live_pipeline,
                premultiplied_pipeline,
                turned_pipeline,
                glass_pipeline,
                blur_pipeline,
                blit_pipeline,
                yuv_pipeline,
                rgba_pipeline,
                format,
                pass_class: class("MTLRenderPassDescriptor"),
                sels: Sels::new(),
            })
        }
    }

    /// The frame, in as many passes as it takes.
    ///
    /// A frame with no glass is ONE pass, exactly as it always was:
    /// clear to `canvas`, then the runs in paint order, the pipeline
    /// swapping only where rects and text alternate.
    ///
    /// A pane of glass READS the scene, so it cannot share a pass with
    /// the scene it reads. Each glass batch closes the pass before it,
    /// blurs what its panes read into the pyramid, and opens a pass that
    /// LOADS instead of clearing: the batch first, then whatever is
    /// painted after it, up to the next batch. One break per batch, so a
    /// screen of cards each carrying its own words stores and loads the
    /// target once a card, not twice. `present_to` is the drawable a
    /// glass frame is copied onto at the end — a drawable is
    /// `framebufferOnly` and cannot be read, so the frame rendered into
    /// an offscreen texture instead.
    ///
    /// Returns the autoreleased command plus receipt eligibility. The caller
    /// owns the pool and decides how to present; eligibility alone is not a receipt.
    /// The feeds' new frames, drawn into their RGBA textures straight from
    /// the staging buffers, the planar ones by the YUV shader — before the
    /// pass that samples them. False when a pass could not begin.
    unsafe fn encode_conversions(&self, command: Id, copies: &[LiveCopy]) -> bool {
        unsafe {
            for copy in copies {
                let pipeline = if copy.yuv.is_some() { self.yuv_pipeline } else { self.rgba_pipeline };
                if pipeline.is_null() {
                    continue;
                }
                let encoder =
                    self.begin_pass(command, copy.texture, 0, LOAD_ACTION_DONT_CARE, Color::BLACK);
                if encoder.is_null() {
                    return false;
                }
                msg_void_id(encoder, self.sels.set_pipeline, pipeline);
                msg_void_id_u64_u64(
                    encoder,
                    self.sels.set_fragment_buffer,
                    copy.staging,
                    copy.offset,
                    0,
                );
                self.set_conversion(encoder, copy);
                msg_void_u64x3(encoder, self.sels.draw_plain, PRIMITIVE_TRIANGLE, 0, 3);
                msg_void(encoder, self.sels.end_encoding);
            }
        }
        true
    }

    /// What the shader of `copy` reads besides its bytes.
    unsafe fn set_conversion(&self, encoder: Id, copy: &LiveCopy) {
        let set = |bytes: *const c_void, length: usize| unsafe {
            msg_void_ptr_u64_u64(encoder, self.sels.set_fragment_bytes, bytes.cast(), length as u64, 1);
        };
        let Some(yuv) = copy.yuv else {
            let row = (copy.per_row / 4) as u32;
            return set((&raw const row).cast(), std::mem::size_of::<u32>());
        };
        let [red, green, blue] = yuv.to_rgb().rows;
        let params = YuvParams {
            width: copy.width as u32,
            height: copy.height as u32,
            deep: u32::from(yuv.sample_bytes() == 2),
            scale: 1.0 / ((1u32 << yuv.bits.clamp(8, 16)) - 1) as f32,
            red,
            green,
            blue,
        };
        set((&raw const params).cast(), std::mem::size_of::<YuvParams>());
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn encode_frame(&self, frame: EncodeFrame) -> EncodedFrame {
        unsafe {
            let command = msg_id(self.queue, self.sels.command_buffer);
            if command.is_null() {
                return EncodedFrame {
                    command: null_mut(),
                    feed_uploads_encoded: false,
                };
            }
            let mut feed_uploads_encoded = frame.present_to.is_null()
                && frame.pyramid.is_none()
                && !frame.live_copies.is_empty();
            // the feeds' new bytes land first, from the slot's staging
            // buffer, on the queue — after every earlier frame that still
            // samples the textures, before this one does
            let copies = if self.rgba_pipeline.is_null() { frame.live_copies } else { &[] };
            let blits = copies.iter().filter(|copy| copy.yuv.is_none());
            if blits.clone().next().is_some() {
                let blit = msg_id(command, self.sels.blit_encoder);
                if blit.is_null() {
                    return EncodedFrame {
                        command: null_mut(),
                        feed_uploads_encoded: false,
                    };
                }
                for copy in blits {
                    msg_void_blit(
                        blit,
                        self.sels.copy_to_texture,
                        copy.staging,
                        copy.offset,
                        copy.per_row,
                        copy.per_row * copy.height,
                        MTLSize { width: copy.width, height: copy.height, depth: 1 },
                        copy.texture,
                        0,
                        0,
                        MTLOrigin { x: 0, y: 0, z: 0 },
                    );
                }
                msg_void(blit, self.sels.end_encoding);
            }
            if !self.encode_conversions(command, frame.live_copies) {
                return EncodedFrame { command: null_mut(), feed_uploads_encoded: false };
            }
            // the worlds next, each into its own target: the 2D pass
            // below samples them
            frame.worlds.encode(command, self.queue, &self.sels, self.pass_class, frame.staging);
            if let Some(part) = &frame.part {
                let command = if self.encode_part(command, &frame, part) { command } else { null_mut() };
                return EncodedFrame { command, feed_uploads_encoded: false };
            }
            let mut cleared = false;
            // a glass batch whose pyramid is built, waiting to head the
            // pass that paints what follows it
            let mut lead: Option<(DrawRun, &GlassTextures)> = None;
            let mut index = 0;
            loop {
                let start = index;
                while index < frame.runs.len() && frame.runs[index].kind != RunKind::Glass {
                    index += 1;
                }
                if lead.is_some() || index > start || !cleared {
                    feed_uploads_encoded &= self.encode_paint(
                        command,
                        &frame,
                        lead.take(),
                        &frame.runs[start..index],
                        !cleared,
                    );
                    cleared = true;
                }
                let Some(&run) = frame.runs.get(index) else { break };
                feed_uploads_encoded = false;
                if let Some(pyramid) = frame.pyramid {
                    // a batch that shares reads the pyramid the pane
                    // around it had built: the scene of that moment
                    if !run.reuse {
                        self.build_pyramid(command, (pyramid.ping, pyramid.pong), frame.target, frame.viewport, run);
                    }
                    lead = Some((run, pyramid));
                }
                index += 1;
            }
            if !frame.present_to.is_null() {
                self.encode_blit(command, frame.target, frame.present_to);
            }
            EncodedFrame {
                command,
                feed_uploads_encoded,
            }
        }
    }

    /// A frame whose glass has textures of what it reads: what lies under
    /// the batches that changed, drawn into the scene and blurred, and then
    /// the frame in one pass, every pane over its own pyramid. False when a
    /// pass could not begin.
    unsafe fn encode_part(&self, command: Id, frame: &EncodeFrame, part: &PartFrame) -> bool {
        unsafe {
            let scene = (part.scene, Some(part.within));
            let mut start = 0;
            for (nth, &at) in part.stale.iter().enumerate() {
                if part.within.2 <= part.within.0 || part.within.3 <= part.within.1 {
                    break;
                }
                let (runs, panes) = (&frame.runs[start..at], &part.panes[start..at]);
                if !self.encode_paint_into(command, frame, scene, None, runs, panes, nth == 0) {
                    return false;
                }
                self.build_pyramid(command, (part.panes[at], part.pong), part.scene, frame.viewport, frame.runs[at]);
                start = at;
            }
            self.encode_paint_into(command, frame, (frame.target, None), None, frame.runs, &part.panes, true)
        }
    }

    /// Keeps a pass to a box of a target it stops short of the end of. The
    /// viewport stays the whole target's.
    unsafe fn confine(&self, encoder: Id, size: (f64, f64), within: glass::Area) {
        unsafe {
            let viewport = MTLViewport { x: 0.0, y: 0.0, width: size.0, height: size.1, near: 0.0, far: 1.0 };
            msg_void_viewport(encoder, sel("setViewport:"), viewport);
            let rect = MTLScissorRect {
                x: within.0 as u64,
                y: within.1 as u64,
                width: (within.2 - within.0) as u64,
                height: (within.3 - within.1) as u64,
            };
            msg_void_scissor(encoder, self.sels.set_scissor_rect, rect);
        }
    }

    /// A render pass over `target`, with the load action the caller
    /// owns: the FIRST pass of a frame clears to the canvas colour and
    /// every pass after it loads what is already there.
    unsafe fn begin_pass(&self, command: Id, target: Id, level: u64, load: u64, canvas: Color) -> Id {
        unsafe { self.begin_pass_to(command, target, level, load, canvas, None) }
    }

    /// [`MetalStack::begin_pass`], which touches nothing of the target past
    /// `end` when there is one.
    unsafe fn begin_pass_to(
        &self,
        command: Id,
        target: Id,
        level: u64,
        load: u64,
        canvas: Color,
        end: Option<(i64, i64)>,
    ) -> Id {
        unsafe {
            let pass = msg_id(self.pass_class, self.sels.render_pass_descriptor);
            if let Some((width, height)) = end {
                msg_void_u64(pass, sel("setRenderTargetWidth:"), width as u64);
                msg_void_u64(pass, sel("setRenderTargetHeight:"), height as u64);
            }
            let attachment =
                msg_id_u64(msg_id(pass, self.sels.color_attachments), self.sels.object_at, 0);
            msg_void_id(attachment, self.sels.set_texture, target);
            msg_void_u64(attachment, self.sels.set_level, level);
            msg_void_u64(attachment, self.sels.set_load_action, load);
            msg_void_u64(attachment, self.sels.set_store_action, STORE_ACTION_STORE);
            msg_void_clear_color(
                attachment,
                self.sels.set_clear_color,
                MTLClearColor {
                    red: canvas.r as f64 / 255.0,
                    green: canvas.g as f64 / 255.0,
                    blue: canvas.b as f64 / 255.0,
                    alpha: canvas.a as f64 / 255.0,
                },
            );
            msg_id_arg(command, self.sels.encoder, pass)
        }
    }

    /// One pass of rects and text — the pass this backend has always
    /// encoded — headed by the glass batch `lead` when one closed the
    /// pass before: the panes over the scene their pyramid just read,
    /// then what is painted on them.
    unsafe fn encode_paint(
        &self,
        command: Id,
        frame: &EncodeFrame,
        lead: Option<(DrawRun, &GlassTextures)>,
        runs: &[DrawRun],
        clear: bool,
    ) -> bool {
        unsafe { self.encode_paint_into(command, frame, (frame.target, None), lead, runs, &[], clear) }
    }

    /// [`MetalStack::encode_paint`] into a target of its own, and only
    /// within a box of it when there is one. `panes` has the pyramid of
    /// each run that is glass, for those painted among the rest.
    #[allow(clippy::too_many_arguments)]
    unsafe fn encode_paint_into(
        &self,
        command: Id,
        frame: &EncodeFrame,
        (target, within): (Id, Option<glass::Area>),
        lead: Option<(DrawRun, &GlassTextures)>,
        runs: &[DrawRun],
        panes: &[Id],
        clear: bool,
    ) -> bool {
        unsafe {
            let load = if clear { LOAD_ACTION_CLEAR } else { LOAD_ACTION_LOAD };
            let end = within.map(|within| (within.2, within.3));
            let encoder = self.begin_pass_to(command, target, 0, load, frame.canvas, end);
            if encoder.is_null() {
                return false;
            }
            if let Some(within) = within {
                self.confine(encoder, (frame.viewport.0 as f64, frame.viewport.1 as f64), within);
            }
            if lead.is_some() || !runs.is_empty() {
                let uniforms = [frame.viewport.0, frame.viewport.1, frame.origin.0, frame.origin.1];
                // argument bindings persist across pipeline swaps — the
                // uniforms bind once, to both stages
                msg_void_ptr_u64_u64(
                    encoder,
                    self.sels.set_vertex_bytes,
                    uniforms.as_ptr() as *const c_void,
                    16,
                    1,
                );
                msg_void_ptr_u64_u64(
                    encoder,
                    self.sels.set_fragment_bytes,
                    uniforms.as_ptr() as *const c_void,
                    16,
                    2,
                );
                let mut bound: Option<RunKind> = None;
                let mut bound_round: Option<u32> = None;
                if let Some((run, pyramid)) = lead {
                    self.draw_glass(encoder, frame, run, pyramid.ping);
                    bound = Some(RunKind::Glass);
                    bound_round = Some(run.round);
                }
                for (at, run) in runs.iter().enumerate() {
                    if run.kind == RunKind::Glass {
                        let Some(&ping) = panes.get(at) else { continue };
                        self.draw_glass(encoder, frame, *run, ping);
                        bound = Some(RunKind::Glass);
                        bound_round = Some(run.round);
                        continue;
                    }
                    // 32 bytes per SHAPE change — a frame with no
                    // rounded clip binds slot zero once; bindings
                    // persist across the pipeline swaps
                    if bound_round != Some(run.round) {
                        msg_void_ptr_u64_u64(
                            encoder,
                            self.sels.set_fragment_bytes,
                            (&frame.rounds[run.round as usize]) as *const RoundClip as *const c_void,
                            32,
                            1,
                        );
                        bound_round = Some(run.round);
                    }
                    if bound != Some(run.kind) {
                        match run.kind {
                            RunKind::Rects | RunKind::Knockout => {
                                let pipeline = if run.kind == RunKind::Knockout {
                                    self.knockout_pipeline
                                } else {
                                    self.rect_pipeline
                                };
                                msg_void_id(encoder, self.sels.set_pipeline, pipeline);
                                msg_void_id_u64_u64(
                                    encoder,
                                    self.sels.set_vertex_buffer,
                                    frame.instances,
                                    0,
                                    0,
                                );
                                msg_void_id_u64_u64(
                                    encoder,
                                    self.sels.set_fragment_buffer,
                                    frame.instances,
                                    0,
                                    0,
                                );
                            }
                            RunKind::Sprites
                            | RunKind::Texture(_)
                            | RunKind::Live(_)
                            | RunKind::Premultiplied
                            | RunKind::PremultipliedTexture(_) => {
                                let pipeline = match run.kind {
                                    RunKind::Live(_) => self.live_pipeline,
                                    RunKind::Premultiplied | RunKind::PremultipliedTexture(_) => {
                                        self.premultiplied_pipeline
                                    }
                                    _ => self.sprite_pipeline,
                                };
                                msg_void_id(encoder, self.sels.set_pipeline, pipeline);
                                msg_void_id_u64_u64(
                                    encoder,
                                    self.sels.set_vertex_buffer,
                                    frame.instances,
                                    frame.sprite_offset as u64,
                                    0,
                                );
                                msg_void_id_u64_u64(
                                    encoder,
                                    self.sels.set_fragment_buffer,
                                    frame.instances,
                                    frame.sprite_offset as u64,
                                    0,
                                );
                                // the shared atlas, or the run's own
                                // dedicated or live texture
                                let texture = match run.kind {
                                    RunKind::Texture(index)
                                    | RunKind::Live(index)
                                    | RunKind::PremultipliedTexture(index) => {
                                        frame.textures[index as usize]
                                    }
                                    _ => frame.atlas_texture,
                                };
                                msg_void_id_u64(
                                    encoder,
                                    self.sels.set_fragment_texture,
                                    texture,
                                    0,
                                );
                            }
                            // a world's target, composited with the box's veil
                            RunKind::World(index) => {
                                let Some((pipeline, texture)) = frame.worlds.composite(index) else { continue };
                                msg_void_id(encoder, self.sels.set_pipeline, pipeline);
                                msg_void_id_u64_u64(
                                    encoder,
                                    self.sels.set_vertex_buffer,
                                    frame.instances,
                                    frame.sprite_offset as u64,
                                    0,
                                );
                                msg_void_id_u64_u64(
                                    encoder,
                                    self.sels.set_fragment_buffer,
                                    frame.instances,
                                    frame.sprite_offset as u64,
                                    0,
                                );
                                msg_void_id_u64(encoder, self.sels.set_fragment_texture, texture, 0);
                            }
                            RunKind::Turned | RunKind::TurnedTexture(_) => {
                                msg_void_id(encoder, self.sels.set_pipeline, self.turned_pipeline);
                                msg_void_id_u64_u64(
                                    encoder,
                                    self.sels.set_vertex_buffer,
                                    frame.instances,
                                    frame.turned_offset as u64,
                                    0,
                                );
                                msg_void_id_u64_u64(
                                    encoder,
                                    self.sels.set_fragment_buffer,
                                    frame.instances,
                                    frame.turned_offset as u64,
                                    0,
                                );
                                let texture = match run.kind {
                                    RunKind::TurnedTexture(index) => frame.textures[index as usize],
                                    _ => frame.atlas_texture,
                                };
                                msg_void_id_u64(
                                    encoder,
                                    self.sels.set_fragment_texture,
                                    texture,
                                    0,
                                );
                            }
                            // drawn above
                            RunKind::Glass => continue,
                        }
                        bound = Some(run.kind);
                    }
                    msg_void_u64x5(
                        encoder,
                        self.sels.draw,
                        PRIMITIVE_TRIANGLE,
                        0,
                        6,
                        run.count as u64,
                        run.base as u64,
                    );
                }
            }
            msg_void(encoder, self.sels.end_encoding);
            true
        }
    }

    /// One batch of panes, over the scene they just read, into the open
    /// pass `encoder` — whose uniforms are already bound.
    unsafe fn draw_glass(
        &self,
        encoder: Id,
        frame: &EncodeFrame,
        run: DrawRun,
        ping: Id,
    ) {
        unsafe {
            msg_void_id(encoder, self.sels.set_pipeline, self.glass_pipeline);
            msg_void_id_u64_u64(
                encoder,
                self.sels.set_vertex_buffer,
                frame.instances,
                frame.glass_offset as u64,
                0,
            );
            msg_void_id_u64_u64(
                encoder,
                self.sels.set_fragment_buffer,
                frame.instances,
                frame.glass_offset as u64,
                0,
            );
            msg_void_ptr_u64_u64(
                encoder,
                self.sels.set_fragment_bytes,
                (&frame.rounds[run.round as usize]) as *const RoundClip as *const c_void,
                32,
                1,
            );
            msg_void_id_u64(encoder, self.sels.set_fragment_texture, ping, 0);
            msg_void_u64x5(
                encoder,
                self.sels.draw,
                PRIMITIVE_TRIANGLE,
                0,
                6,
                run.count as u64,
                run.base as u64,
            );
        }
    }

    /// The blur pyramid of what a glass batch reads, from the scene as
    /// it stands right now.
    ///
    /// Level 0 is the scene at half resolution blurred to sigma 5.2
    /// device px, and each level halves again and composes another. The
    /// downsample is FUSED into the horizontal pass: it writes the
    /// smaller destination while sampling the larger source, and each
    /// bilinear tap averages a 2x2 neighbourhood on the way. Ping and
    /// pong are two textures on purpose — no pass ever reads the
    /// texture it writes.
    ///
    /// Every pass keeps to its level's window over the batch's read area
    /// — the windows the rasterizer builds ([`glass::level_windows`]) —
    /// so a pane's blur costs its neighbourhood, not the viewport. A
    /// screen of forty panes rebuilt forty full pyramids a frame.
    unsafe fn build_pyramid(
        &self,
        command: Id,
        (ping, pong): (Id, Id),
        scene: Id,
        viewport: (f32, f32),
        run: DrawRun,
    ) {
        unsafe {
            let (width, height) = (viewport.0.max(1.0) as usize, viewport.1.max(1.0) as usize);
            for windows in glass::level_windows(run.reads, width, height, run.levels as usize) {
                let level = windows.level as u32;
                let inv_dst = [1.0 / windows.size.0 as f32, 1.0 / windows.size.1 as f32];
                // level 0 reads raw scene colour, which no format
                // decodes for us
                let (source, source_level, decode) = match level {
                    0 => (scene, 0.0, 1.0),
                    _ => (ping, (level - 1) as f32, 0.0),
                };
                self.blur_pass(
                    command,
                    source,
                    pong,
                    level,
                    windows.wide,
                    BlurParams {
                        inv_dst,
                        direction: [1.0, 0.0],
                        source_level,
                        decode,
                        pad: [0.0, 0.0],
                    },
                );
                self.blur_pass(
                    command,
                    pong,
                    ping,
                    level,
                    windows.window,
                    BlurParams {
                        inv_dst,
                        direction: [0.0, 1.0],
                        source_level: level as f32,
                        decode: 0.0,
                        pad: [0.0, 0.0],
                    },
                );
            }
        }
    }

    /// One separable pass into `window` of a level. A window off the
    /// level is a pass with nothing to write, and none is encoded.
    unsafe fn blur_pass(
        &self,
        command: Id,
        source: Id,
        target: Id,
        level: u32,
        window: glass::Texels,
        params: BlurParams,
    ) {
        unsafe {
            let (x0, y0, x1, y1) = window;
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            // the pass writes all of its window and nothing outside it
            // is read this frame: there is nothing to load and nothing
            // to clear
            let encoder = self.begin_pass(
                command,
                target,
                level as u64,
                LOAD_ACTION_DONT_CARE,
                Color::BLACK,
            );
            msg_void_scissor(
                encoder,
                self.sels.set_scissor_rect,
                MTLScissorRect {
                    x: x0 as u64,
                    y: y0 as u64,
                    width: (x1 - x0) as u64,
                    height: (y1 - y0) as u64,
                },
            );
            msg_void_id(encoder, self.sels.set_pipeline, self.blur_pipeline);
            msg_void_ptr_u64_u64(
                encoder,
                self.sels.set_fragment_bytes,
                (&params) as *const BlurParams as *const c_void,
                32,
                0,
            );
            msg_void_id_u64(encoder, self.sels.set_fragment_texture, source, 0);
            msg_void_u64x3(encoder, self.sels.draw_plain, PRIMITIVE_TRIANGLE, 0, 3);
            msg_void(encoder, self.sels.end_encoding);
        }
    }

    /// The offscreen scene onto the drawable — an exact copy.
    unsafe fn encode_blit(&self, command: Id, source: Id, target: Id) {
        unsafe {
            let encoder =
                self.begin_pass(command, target, 0, LOAD_ACTION_DONT_CARE, Color::BLACK);
            msg_void_id(encoder, self.sels.set_pipeline, self.blit_pipeline);
            msg_void_id_u64(encoder, self.sels.set_fragment_texture, source, 0);
            msg_void_u64x3(encoder, self.sels.draw_plain, PRIMITIVE_TRIANGLE, 0, 3);
            msg_void(encoder, self.sels.end_encoding);
        }
    }
}

#[derive(Clone, Copy)]
struct EncodedFrame {
    command: Id,
    // A receipt also needs a matching copy in this command. A cached generation
    // may name bytes from an earlier aborted upload; it is not sufficient proof.
    feed_uploads_encoded: bool,
}

/// Everything one frame's encode needs — a struct because the call is
/// deep and the arguments are many.
struct EncodeFrame<'a> {
    /// What the frame renders into: the drawable, or the offscreen
    /// scene texture when the frame carries glass.
    target: Id,
    /// The drawable to copy onto at the end, or null.
    present_to: Id,
    canvas: Color,
    /// The target's size in pixels.
    viewport: (f32, f32),
    /// Where the target's first pixel sits in the frame: zero for a
    /// whole frame, a patch's corner for a patch.
    origin: (f32, f32),
    instances: Id,
    sprite_offset: usize,
    glass_offset: usize,
    turned_offset: usize,
    runs: &'a [DrawRun],
    rounds: &'a [RoundClip],
    atlas_texture: Id,
    textures: &'a [Id],
    pyramid: Option<&'a GlassTextures>,
    /// In the place of a pyramid of the window's size.
    part: Option<PartFrame>,
    /// The slot's staging buffer, and the feeds' copies out of it.
    staging: Id,
    live_copies: &'a [LiveCopy],
    /// The worlds this frame draws before its 2D pass, and the targets
    /// its world runs composite.
    worlds: world::FramePass,
}

/// The textures liquid glass needs: the ping and pong of the blur
/// pyramid, and the offscreen scene a window frame renders into because
/// its drawable cannot be read.
struct GlassTextures {
    ping: Id,
    pong: Id,
    /// Null when the target is readable already — the offscreen harness
    /// renders into its own texture and needs no copy.
    scene: Id,
    size: (usize, usize),
}

impl GlassTextures {
    /// Half resolution, four mips, private storage. Returns `None` when
    /// any texture fails to come up — a frame then paints without its
    /// panes instead of failing to present.
    unsafe fn new(
        device: Id,
        size: (usize, usize),
        format: u64,
        offscreen_scene: bool,
    ) -> Option<GlassTextures> {
        unsafe {
            if size.0 == 0 || size.1 == 0 {
                return None;
            }
            let half = (size.0.div_ceil(2).max(1), size.1.div_ceil(2).max(1));
            let ping = make_texture(device, PIXEL_FORMAT_RGBA8_SRGB, half, GLASS_MAX_LEVEL + 1);
            let pong = make_texture(device, PIXEL_FORMAT_RGBA8_SRGB, half, GLASS_MAX_LEVEL + 1);
            let scene = match offscreen_scene {
                true => make_texture(device, format, size, 1),
                false => null_mut(),
            };
            if ping.is_null() || pong.is_null() || (offscreen_scene && scene.is_null()) {
                return None;
            }
            Some(GlassTextures { ping, pong, scene, size })
        }
    }

}

impl Drop for GlassTextures {
    fn drop(&mut self) {
        for texture in [self.ping, self.pong, self.scene] {
            if !texture.is_null() {
                unsafe { msg_void(texture, sel("release")) };
            }
        }
    }
}

unsafe fn make_texture(device: Id, format: u64, size: (usize, usize), levels: u32) -> Id {
    unsafe {
        let descriptor = msg_id_u64_u64_u64_bool(
            class("MTLTextureDescriptor"),
            sel("texture2DDescriptorWithPixelFormat:width:height:mipmapped:"),
            format,
            size.0 as u64,
            size.1 as u64,
            (levels > 1) as i8,
        );
        if levels > 1 {
            msg_void_u64(descriptor, sel("setMipmapLevelCount:"), levels as u64);
        }
        msg_void_u64(
            descriptor,
            sel("setUsage:"),
            TEXTURE_USAGE_RENDER_TARGET | TEXTURE_USAGE_SHADER_READ,
        );
        // the GPU alone touches these — the CPU never reads a pyramid
        msg_void_u64(descriptor, sel("setStorageMode:"), STORAGE_MODE_PRIVATE);
        msg_id_arg(device, sel("newTextureWithDescriptor:"), descriptor)
    }
}

/// `blend` false is a REPLACING pipeline: a pass that covers its whole
/// destination has nothing to blend with, and blending a blur or a blit
/// would only fold the destination back in.
/// How a pipeline's output meets what its target already holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PassBlend {
    /// The output replaces the target: a pass that covers its whole
    /// destination has nothing to keep.
    Off,
    /// Source-over with straight alpha — the house blend.
    Over,
    /// Nothing is painted: the target keeps `1 - alpha` of itself, colour
    /// and alpha alike. A knockout over a clear ground.
    Erase,
    /// A pane of glass: the pixel it answers takes the place of what it
    /// covers, by the coverage in the first alpha, and brings the alpha
    /// in the SECOND output's — the raster's `Bitmap::set_replaced`. Where
    /// that alpha is 1, every scene an opaque window paints, this is
    /// [`PassBlend::Over`].
    Pane,
    /// Source-over of a premultiplied output: `s + d·(1 − sa)` for colour
    /// and alpha alike — `ONE, ONE_MINUS_SOURCE_ALPHA`, which an 8-bit
    /// target rounds to the raster's `blend_premultiplied_px`.
    Premultiplied,
}

unsafe fn build_pipeline(
    device: Id,
    library: Id,
    vertex: &str,
    fragment: &str,
    format: u64,
    blend: PassBlend,
) -> Result<Id, String> {
    unsafe { build_pipeline_with(device, library, vertex, fragment, format, blend, |_, _| {}) }
}

/// [`build_pipeline`], `finish` setting what else the pipeline's descriptor and its color
/// attachment hold.
unsafe fn build_pipeline_with(
    device: Id,
    library: Id,
    vertex: &str,
    fragment: &str,
    format: u64,
    blend: PassBlend,
    finish: impl FnOnce(Id, Id),
) -> Result<Id, String> {
    unsafe {
        let vertex_fn = msg_id_arg(library, sel("newFunctionWithName:"), ns_string(vertex));
        if vertex_fn.is_null() {
            return Err(format!("missing shader function {vertex}"));
        }
        let fragment_fn = msg_id_arg(library, sel("newFunctionWithName:"), ns_string(fragment));
        if fragment_fn.is_null() {
            return Err(format!("missing shader function {fragment}"));
        }
        let descriptor = msg_id(
            msg_id(class("MTLRenderPipelineDescriptor"), sel("alloc")),
            sel("init"),
        );
        msg_void_id(descriptor, sel("setVertexFunction:"), vertex_fn);
        msg_void_id(descriptor, sel("setFragmentFunction:"), fragment_fn);
        let attachment = msg_id_u64(
            msg_id(descriptor, sel("colorAttachments")),
            sel("objectAtIndexedSubscript:"),
            0,
        );
        msg_void_u64(attachment, sel("setPixelFormat:"), format);
        // Source-over with straight alpha — the LITERAL blend_px formula:
        // rgb = s·sa + d·(1−sa); a = sa + da·(1−sa). The erase keeps
        // the destination's half of it and drops the source's: every
        // channel is d·(1−sa), the raster's `Bitmap::take`.
        let (source_rgb, source_alpha) = match blend {
            PassBlend::Erase => (BLEND_ZERO, BLEND_ZERO),
            PassBlend::Pane => (BLEND_SOURCE_ALPHA, BLEND_SOURCE1_ALPHA),
            PassBlend::Off | PassBlend::Over => (BLEND_SOURCE_ALPHA, BLEND_ONE),
            PassBlend::Premultiplied => (BLEND_ONE, BLEND_ONE),
        };
        msg_void_bool(attachment, sel("setBlendingEnabled:"), i8::from(blend != PassBlend::Off));
        msg_void_u64(attachment, sel("setSourceRGBBlendFactor:"), source_rgb);
        msg_void_u64(
            attachment,
            sel("setDestinationRGBBlendFactor:"),
            BLEND_ONE_MINUS_SOURCE_ALPHA,
        );
        msg_void_u64(attachment, sel("setSourceAlphaBlendFactor:"), source_alpha);
        msg_void_u64(
            attachment,
            sel("setDestinationAlphaBlendFactor:"),
            BLEND_ONE_MINUS_SOURCE_ALPHA,
        );
        finish(descriptor, attachment);
        let mut error: Id = null_mut();
        let pipeline = msg_id_id_ptr(
            device,
            sel("newRenderPipelineStateWithDescriptor:error:"),
            descriptor,
            &mut error,
        );
        msg_void(descriptor, sel("release"));
        msg_void(vertex_fn, sel("release"));
        msg_void(fragment_fn, sel("release"));
        if pipeline.is_null() {
            return Err(format!(
                "pipeline {vertex}/{fragment} failed: {}",
                error_message(error)
            ));
        }
        Ok(pipeline)
    }
}

// MARK: - The ground (where the walk's tiles land)

/// The Metal side of the atlas seam. The walk (`bunny_ui::gpu::walk`)
/// keeps every allocation decision — shelves, chunks, the dedicated cap,
/// the collector; this only mints textures and moves bytes into them,
/// and answers a handle the batches carry until the encode binds it.
struct MetalGround {
    device: Id,
    /// The shared atlas texture, or null until the first tile asks.
    shared: Id,
    /// The dedicated AND live textures by the handle the walk was given.
    textures: HashMap<u64, Id>,
    next: u64,
    native: HashMap<u64, std::sync::Arc<dyn std::any::Any + Send + Sync>>,
    /// What each ring slot staged: a feed's new bytes are copied here
    /// while the walk runs, and the frame's command buffer copies them
    /// into the texture — after every earlier frame that still samples
    /// it, which `replaceRegion` could not promise.
    staging: [Staging; 3],
    /// The buffers no frame in flight reads, for the next to stage into.
    spare: Vec<Stage>,
    /// The slot the frame in progress stages into.
    slot: usize,
    /// The copies the frame's blit pass makes, in order.
    pending: Vec<LiveCopy>,
    /// Of each live texture how often it was fed, and how often the atlas
    /// was written: a picture under glass is the same while they are.
    fed: HashMap<u64, u64>,
    uploads: u64,
    /// The live textures fed planar YUV, by handle: their bytes go through
    /// the stack's kernel instead of a blit.
    planar: HashMap<u64, Yuv>,
    /// Whether the stack has the YUV shader.
    yuv: bool,
    /// The atlas was offered back to the system while the window rested.
    volatile: bool,
    /// The world door: targets, meshes and textures of the world pass.
    #[cfg(feature = "3d")]
    world: world::MetalWorld,
}

/// The least a staging buffer is made of, for the small feeds of a frame
/// to lie together in.
const STAGE_LEAST: usize = 64 << 10;
/// What a buffer is rounded up to: a page.
const STAGE_PAGE: usize = 16 << 10;
/// Frames a spare staging buffer waits to be written again before it is
/// given back.
const STAGE_IDLE: u32 = 20;

/// What the frame of one ring slot staged, in buffers no other frame
/// writes until its commands completed. A feed that finds no room in the
/// last has a buffer of its own size opened for it, so nothing written is
/// copied again.
struct Staging {
    /// The last is the one written; those before it are full.
    stages: Vec<Stage>,
    /// Where the next bytes go in the last.
    cursor: usize,
}

/// A buffer the CPU writes and one frame's commands read.
struct Stage {
    buffer: Id,
    capacity: usize,
    /// Frames begun since it was last written.
    idle: u32,
}

impl Drop for Stage {
    fn drop(&mut self) {
        unsafe { msg_void(self.buffer, sel("release")) };
    }
}

/// One feed's bytes, staged: the buffer they lie in, where, and the
/// texture they go to. The blit pass at the head of the frame
/// moves them.
#[derive(Clone, Copy)]
struct LiveCopy {
    id: u64,
    texture: Id,
    staging: Id,
    offset: u64,
    per_row: u64,
    width: u64,
    height: u64,
    /// The layout of planar bytes the kernel converts; `None` = a blit.
    yuv: Option<Yuv>,
}

/// A blit's source offset rides a 256-byte boundary — the alignment
/// every Metal buffer copy accepts.
const STAGING_ALIGN: usize = 256;

impl MetalGround {
    /// The window rests: the atlas is a cache, and the system may take
    /// it back under pressure while nobody draws with it.
    unsafe fn rest(&mut self) {
        if !self.shared.is_null() && !self.volatile {
            unsafe { msg_u64_u64(self.shared, sel("setPurgeableState:"), PURGEABLE_VOLATILE) };
            self.volatile = true;
        }
    }

    /// A frame is about to draw: the atlas is asked back. False when the
    /// system took it — every tile it held is gone.
    unsafe fn wake(&mut self) -> bool {
        if !self.volatile {
            return true;
        }
        self.volatile = false;
        if self.shared.is_null() {
            return true;
        }
        let before = unsafe { msg_u64_u64(self.shared, sel("setPurgeableState:"), PURGEABLE_NON_VOLATILE) };
        before != PURGEABLE_EMPTY
    }

    /// `format` is the 2D target's: the world pass composites into it.
    fn new(device: Id, #[allow(unused_variables)] format: u64) -> MetalGround {
        MetalGround {
            #[cfg(feature = "3d")]
            world: world::MetalWorld::new(device, format),
            device,
            shared: null_mut(),
            volatile: false,
            textures: HashMap::new(),
            next: 1,
            native: HashMap::new(),
            staging: std::array::from_fn(|_| Staging { stages: Vec::new(), cursor: 0 }),
            spare: Vec::new(),
            slot: 0,
            pending: Vec::new(),
            fed: HashMap::new(),
            uploads: 0,
            planar: HashMap::new(),
            yuv: false,
        }
    }

    /// The frame about to walk stages into ring slot `index`, whose
    /// previous command buffer has completed. What it staged is spare
    /// again, and so is what any other of `slots` did whose frame is done:
    /// frames that finish before the next begins write one buffer in turn.
    fn begin_slot(&mut self, index: usize, slots: &[FrameSlot; 3], atlas: &mut RunAtlas) {
        // Only committed copies leave `pending`. A failed drawable or encoder
        // abandons these bytes; retry even when the feed generation is unchanged.
        for copy in self.pending.drain(..) {
            for entry in atlas.live.values_mut() {
                if entry.id == copy.id {
                    entry.stale = true;
                }
            }
        }
        self.slot = index;
        self.spare.retain_mut(|stage| {
            stage.idle += 1;
            stage.idle <= STAGE_IDLE
        });
        for (staging, slot) in self.staging.iter_mut().zip(slots) {
            let done = slot.command.is_null()
                || unsafe { msg_u64(slot.command, sel("status")) } >= STATUS_COMPLETED;
            if done {
                self.spare.append(&mut staging.stages);
                staging.cursor = 0;
            }
        }
    }

    /// The staging buffers go, no frame being in flight to read one.
    fn drop_stages(&mut self) {
        self.spare = Vec::new();
        for staging in &mut self.staging {
            *staging = Staging { stages: Vec::new(), cursor: 0 };
        }
    }

    /// Makes room for `bytes` more in one buffer of the slot: the one it
    /// writes, a spare one they fill at least half of, or a new one no
    /// larger than they are.
    unsafe fn reserve(&mut self, bytes: usize) {
        let staging = &mut self.staging[self.slot];
        let fits = |stage: &Stage| staging.cursor.next_multiple_of(STAGING_ALIGN) + bytes <= stage.capacity;
        if staging.stages.last().is_some_and(fits) {
            return;
        }
        let capacity = bytes.max(STAGE_LEAST).next_multiple_of(STAGE_PAGE);
        let spare = self
            .spare
            .iter()
            .enumerate()
            .filter(|(_, stage)| (capacity..=capacity * 2).contains(&stage.capacity))
            .min_by_key(|(_, stage)| stage.capacity)
            .map(|(at, _)| at);
        let stage = match spare {
            Some(at) => {
                let mut stage = self.spare.swap_remove(at);
                stage.idle = 0;
                stage
            },
            None => {
                crate::trace::mark("X", format_args!("what=staging-grow bytes={capacity}"));
                let buffer = unsafe {
                    msg_id_u64_u64(
                        self.device,
                        sel("newBufferWithLength:options:"),
                        capacity as u64,
                        RESOURCE_SHARED_WRITE_COMBINED,
                    )
                };
                Stage { buffer, capacity, idle: 0 }
            }
        };
        staging.stages.push(stage);
        staging.cursor = 0;
    }

    /// Copies `bytes` into the slot's staging buffer, 256-aligned: the
    /// buffer, and where in it they lie.
    unsafe fn stage(&mut self, bytes: &[u8]) -> (Id, u64) {
        unsafe {
            self.reserve(bytes.len());
            let staging = &mut self.staging[self.slot];
            let offset = staging.cursor.next_multiple_of(STAGING_ALIGN);
            let buffer = staging.stages.last().map_or(null_mut(), |stage| stage.buffer);
            let contents = msg_id(buffer, sel("contents")) as *mut u8;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), contents.add(offset), bytes.len());
            staging.cursor = offset + bytes.len();
            (buffer, offset as u64)
        }
    }

    /// The buffer the frame's worlds read from: the last staged into.
    fn staging_buffer(&self) -> Id {
        self.staging[self.slot].stages.last().map_or(null_mut(), |stage| stage.buffer)
    }

    /// The frame's world pass: each job's instances and materials staged
    /// into the slot's buffer, every handle resolved. Called after the
    /// walk, before the encode — the buffer [`MetalGround::staging_buffer`]
    /// gives after it holds them.
    #[cfg(feature = "3d")]
    unsafe fn prepare_worlds(&mut self, batches: &FrameBatches) -> world::FramePass {
        let mut staged = Vec::with_capacity(batches.worlds.len());
        let jobs: Vec<_> = batches.worlds.iter().map(world::staged_bytes).collect();
        // the pass reads every job from one buffer
        let room: usize = jobs
            .iter()
            .flat_map(|job| {
                [&job.instances, &job.materials, &job.casters, &job.moving_casters, &job.parts, &job.joints]
            })
            .map(|bytes| bytes.len().next_multiple_of(STAGING_ALIGN))
            .sum();
        if room > 0 {
            unsafe { self.reserve(room) };
        }
        for bytes in &jobs {
            let mut place = |bytes: &[u8]| if bytes.is_empty() { 0 } else { unsafe { self.stage(bytes) }.1 };
            staged.push(world::StagedAt {
                instances: place(&bytes.instances),
                materials: place(&bytes.materials),
                casters: place(&bytes.casters),
                moving_casters: place(&bytes.moving_casters),
                parts: place(&bytes.parts),
                joints: place(&bytes.joints),
            });
        }
        self.world.prepare(batches, &staged)
    }

    #[cfg(not(feature = "3d"))]
    unsafe fn prepare_worlds(&mut self, _batches: &FrameBatches) -> world::FramePass {
        world::FramePass
    }

    /// Release this walk's native imports. In-flight slots retain their leases.
    fn clear_native(&mut self) {
        for id in self.native.keys() {
            if let Some(texture) = self.textures.remove(id) {
                unsafe { msg_void(texture, sel("release")) };
            }
        }
        self.native.clear();
    }

    /// The texture behind a handle the walk handed out — null when the
    /// collector already took it (a frame never binds one of those).
    fn texture_of(&self, id: u64) -> Id {
        self.textures.get(&id).copied().unwrap_or(null_mut())
    }

    /// The frame's dedicated textures in the order the runs index them.
    fn bound(&self, handles: &[u64]) -> Vec<Id> {
        handles.iter().map(|id| self.texture_of(*id)).collect()
    }

    /// A shared-storage RGBA texture the CPU writes into directly (the
    /// Apple-Silicon premise of the module), read by the sprite pass.
    unsafe fn make_texture(&self, width: u32, height: u32) -> Id {
        unsafe { shared_texture(self.device, PIXEL_FORMAT_RGBA8, width, height) }
    }

    /// One tile of straight-RGBA rows into a texture: `bytes` starts at
    /// the tile's first texel and the rows are `pitch_px` apart.
    unsafe fn upload(texture: Id, x: u32, y: u32, w: u32, h: u32, bytes: &[u8], pitch_px: u32) {
        unsafe { upload_texture(texture, x, y, w, h, bytes, pitch_px) }
    }
}

impl AtlasGround for MetalGround {
    fn import_native(&mut self, source: &ImageSource) -> Option<u64> {
        let ImageSource::Native { payload, .. } = source else { return None };
        let frame = payload.downcast_ref::<crate::surface::MetalFrame>()?;
        let texture = frame.import(self.device)?;
        let id = self.next;
        self.next += 1;
        self.textures.insert(id, texture);
        self.native.insert(id, payload.clone());
        Some(id)
    }

    fn ensure_shared(&mut self, size: u32) -> bool {
        if !self.shared.is_null() {
            return true;
        }
        self.shared = unsafe { self.make_texture(size, size) };
        !self.shared.is_null()
    }

    fn upload_shared(&mut self, x: u32, y: u32, w: u32, h: u32, bytes: &[u8], pitch_px: u32) {
        self.uploads += 1;
        if !self.shared.is_null() {
            unsafe { MetalGround::upload(self.shared, x, y, w, h, bytes, pitch_px) };
        }
    }

    fn drop_shared(&mut self) {
        self.uploads += 1;
        self.volatile = false;
        if !self.shared.is_null() {
            unsafe { msg_void(self.shared, sel("release")) };
            self.shared = null_mut();
        }
    }

    fn make_dedicated(&mut self, w: u32, h: u32, bytes: &[u8], pitch_px: u32) -> Option<u64> {
        let texture = unsafe { self.make_texture(w, h) };
        if texture.is_null() {
            return None;
        }
        unsafe { MetalGround::upload(texture, 0, 0, w, h, bytes, pitch_px) };
        let id = self.next;
        self.next += 1;
        self.textures.insert(id, texture);
        Some(id)
    }

    fn drop_dedicated(&mut self, id: u64) {
        self.native.remove(&id);
        if let Some(texture) = self.textures.remove(&id) {
            unsafe { msg_void(texture, sel("release")) };
        }
    }

    fn converts(&self, format: PixelFormat) -> bool {
        match format {
            PixelFormat::Rgba8 => true,
            PixelFormat::I420(_) => self.yuv,
            _ => false,
        }
    }

    fn make_live(&mut self, w: u32, h: u32, format: PixelFormat) -> Option<u64> {
        if !self.converts(format) {
            return None;
        }
        let usage = TEXTURE_USAGE_SHADER_READ | TEXTURE_USAGE_RENDER_TARGET;
        let texture = unsafe {
            let descriptor = msg_id_u64_u64_u64_bool(
                class("MTLTextureDescriptor"),
                sel("texture2DDescriptorWithPixelFormat:width:height:mipmapped:"),
                PIXEL_FORMAT_RGBA8,
                w as u64,
                h as u64,
                0,
            );
            msg_void_u64(descriptor, sel("setUsage:"), usage);
            // the GPU alone writes it, from the staging buffer, in order
            msg_void_u64(descriptor, sel("setStorageMode:"), STORAGE_MODE_PRIVATE);
            msg_id_arg(self.device, sel("newTextureWithDescriptor:"), descriptor)
        };
        if texture.is_null() {
            return None;
        }
        let id = self.next;
        self.next += 1;
        self.textures.insert(id, texture);
        if let PixelFormat::I420(yuv) = format {
            self.planar.insert(id, yuv);
        }
        Some(id)
    }

    fn update_live(&mut self, id: u64, w: u32, h: u32, bytes: &[u8], pitch_px: u32) -> bool {
        let Some(&texture) = self.textures.get(&id) else { return false };
        *self.fed.entry(id).or_default() += 1;
        if let Some(&yuv) = self.planar.get(&id) {
            let needed = PixelFormat::I420(yuv).bytes_for((w, h));
            if bytes.len() < needed {
                return false;
            }
            let (staging, offset) = unsafe { self.stage(&bytes[..needed]) };
            self.pending.retain(|copy| copy.texture != texture);
            self.pending.push(LiveCopy {
                id,
                texture,
                staging,
                offset,
                per_row: u64::from(w),
                width: u64::from(w),
                height: u64::from(h),
                yuv: Some(yuv),
            });
            return true;
        }
        let per_row = pitch_px as usize * 4;
        let needed = (h as usize - 1) * per_row + w as usize * 4;
        if bytes.len() < needed {
            return false;
        }
        let (staging, offset) = unsafe { self.stage(&bytes[..needed]) };
        // one copy per texture per frame — the newest bytes win
        self.pending.retain(|copy| copy.texture != texture);
        self.pending.push(LiveCopy {
            id,
            texture,
            staging,
            offset,
            per_row: per_row as u64,
            width: w as u64,
            height: h as u64,
            yuv: None,
        });
        true
    }

    fn drop_live(&mut self, id: u64) {
        self.fed.remove(&id);
        self.planar.remove(&id);
        if let Some(texture) = self.textures.remove(&id) {
            self.pending.retain(|copy| copy.texture != texture);
            unsafe { msg_void(texture, sel("release")) };
        }
    }

    #[cfg(feature = "3d")]
    fn world(&mut self) -> Option<&mut dyn bunny_ui::gpu::world::WorldGround> {
        self.world.door()
    }

    /// `sprite_fragment` shares a pixel among the texels over it when a
    /// sprite's `dest` keeps a fraction.
    fn subpixel(&self) -> bool {
        true
    }

    fn box_shadows(&self) -> bool {
        true
    }
}

// MARK: - Instance buffers (a fixed ring, recycled by polling)

/// One in-flight frame: its instance buffer and the command buffer that
/// reads it. The command buffer is RETAINED while stored; `status >=
/// Completed` (or Error — Metal completes errored buffers too) frees the
/// slot for reuse.
struct FrameSlot {
    buffer: Id,
    capacity: usize,
    command: Id,
    native: Vec<std::sync::Arc<dyn std::any::Any + Send + Sync>>,
    uploads: Vec<LiveUpload>,
    #[cfg(test)]
    failed_upload_for_test: bool,
}

impl FrameSlot {
    const fn empty() -> Self {
        Self {
            buffer: null_mut(),
            capacity: 0,
            command: null_mut(),
            native: Vec::new(),
            uploads: Vec::new(),
            #[cfg(test)]
            failed_upload_for_test: false,
        }
    }
}

impl Drop for FrameSlot {
    fn drop(&mut self) {
        // Window/offscreen teardown only: never release an owned frame while
        // the compositor may still sample it. Normal reuse polls completion.
        unsafe {
            if !self.command.is_null() {
                msg_void(self.command, sel("waitUntilCompleted"));
                msg_void(self.command, sel("release"));
            }
            if !self.buffer.is_null() { msg_void(self.buffer, sel("release")); }
        }
    }
}
impl Drop for MetalGround {
    fn drop(&mut self) {
        self.clear_native();
        self.drop_shared();
        for (_, texture) in self.textures.drain() {
            unsafe { msg_void(texture, sel("release")) };
        }
    }
}

/// A completed frame's time on the GPU, on the tape: `G gpu=<ms>`. Read
/// when its slot is taken for a later frame — the command buffer is done
/// by then, and the two timestamps are the GPU's own clock.
unsafe fn mark_gpu_time(command: Id, sels: &Sels) -> Option<f64> {
    let (start, end) = unsafe { (msg_f64(command, sels.gpu_start), msg_f64(command, sels.gpu_end)) };
    let gpu = (end > start).then(|| (end - start) * 1000.0)?;
    crate::trace::mark("G", format_args!("gpu={gpu:.2}"));
    Some(gpu)
}

/// A free slot from a ring: polled by `status`, oldest-first. When all
/// ride the GPU (a burst above the refresh rate), waits for the oldest
/// — bounded by one sub-millisecond frame.
struct AcquiredSlot {
    index: usize,
    retry: bool,
    /// The GPU time of the frame the slot held, in milliseconds.
    gpu_ms: Option<f64>,
}

fn acquire_slot(
    slots: &mut [FrameSlot; 3],
    cursor: &mut usize,
    sels: &Sels,
    atlas: &mut RunAtlas,
) -> AcquiredSlot {
    unsafe {
        for offset in 0..slots.len() {
            let index = (*cursor + offset) % slots.len();
            let status = if slots[index].command.is_null() {
                STATUS_COMPLETED
            } else {
                msg_u64(slots[index].command, sels.status)
            };
            let free = status >= STATUS_COMPLETED;
            if free {
                let retry = slots[index].settle_uploads(status, atlas);
                let mut gpu_ms = None;
                if !slots[index].command.is_null() {
                    gpu_ms = mark_gpu_time(slots[index].command, sels);
                    msg_void(slots[index].command, sels.release);
                    slots[index].command = null_mut();
                    slots[index].native.clear();
                }
                *cursor = (index + 1) % slots.len();
                return AcquiredSlot {
                    index,
                    retry,
                    gpu_ms,
                };
            }
        }
        let index = *cursor;
        msg_void(slots[index].command, sels.wait_completed);
        let status = msg_u64(slots[index].command, sels.status);
        let retry = slots[index].settle_uploads(status, atlas);
        let gpu_ms = mark_gpu_time(slots[index].command, sels);
        msg_void(slots[index].command, sels.release);
        slots[index].command = null_mut();
        slots[index].native.clear();
        *cursor = (index + 1) % slots.len();
        AcquiredSlot {
            index,
            retry,
            gpu_ms,
        }
    }
}

fn as_bytes<T>(items: &[T]) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(items.as_ptr() as *const u8, std::mem::size_of_val(items))
    }
}

/// Copies the frame's instances into the slot's buffer — rects at zero,
/// sprites 256-aligned after them — growing it when the frame outgrows
/// the capacity. The size is EXACT before Metal is touched, so there is
/// no speculative encode and no overflow retry. Returns the sprite
/// byte offset.
/// Uploads the frame's instances into one buffer, three regions each
/// aligned to 256 bytes, and answers where the sprites and the panes
/// start.
unsafe fn upload_frame(
    slot: &mut FrameSlot,
    device: Id,
    sels: &Sels,
    batches: &FrameBatches,
) -> (usize, usize) {
    unsafe {
        let rect_bytes = as_bytes(&batches.rects);
        let sprite_bytes = as_bytes(&batches.sprites);
        let glass_bytes = as_bytes(&batches.glass);
        let turned_bytes = as_bytes(&batches.turned);
        let sprite_offset = rect_bytes.len().next_multiple_of(256);
        let glass_offset = (sprite_offset + sprite_bytes.len()).next_multiple_of(256);
        let turned_at = turned_offset(glass_offset, batches);
        let total = if turned_bytes.is_empty() {
            glass_offset + glass_bytes.len()
        } else {
            turned_at + turned_bytes.len()
        };
        if total == 0 {
            return (0, 0);
        }
        if slot.buffer.is_null() || slot.capacity < total {
            if !slot.buffer.is_null() {
                msg_void(slot.buffer, sels.release);
            }
            let capacity = total.next_multiple_of(4096);
            crate::trace::mark("X", format_args!("what=buffer-grow bytes={capacity}"));
            slot.buffer = msg_id_u64_u64(
                device,
                sel("newBufferWithLength:options:"),
                capacity as u64,
                RESOURCE_SHARED_WRITE_COMBINED,
            );
            slot.capacity = capacity;
        }
        let contents = msg_id(slot.buffer, sels.contents) as *mut u8;
        std::ptr::copy_nonoverlapping(rect_bytes.as_ptr(), contents, rect_bytes.len());
        if !sprite_bytes.is_empty() {
            std::ptr::copy_nonoverlapping(
                sprite_bytes.as_ptr(),
                contents.add(sprite_offset),
                sprite_bytes.len(),
            );
        }
        if !glass_bytes.is_empty() {
            std::ptr::copy_nonoverlapping(
                glass_bytes.as_ptr(),
                contents.add(glass_offset),
                glass_bytes.len(),
            );
        }
        if !turned_bytes.is_empty() {
            std::ptr::copy_nonoverlapping(
                turned_bytes.as_ptr(),
                contents.add(turned_at),
                turned_bytes.len(),
            );
        }
        (sprite_offset, glass_offset)
    }
}

/// Where the turned pictures start in the frame's buffer: 256-aligned
/// after the panes.
fn turned_offset(glass_offset: usize, batches: &FrameBatches) -> usize {
    (glass_offset + std::mem::size_of_val(batches.glass.as_slice())).next_multiple_of(256)
}

const _: () = assert!(std::mem::size_of::<TurnedInstance>() == 64);

// MARK: - The window presenter

/// The per-layer GPU state. The shell owns it: a view has no ivars, so
/// the presenter lives in a thread-local of the shell, next to the run
/// loop, keyed however that platform names its surfaces.
/// What a presenter's atlas holds, counted ([`MetalPresenter::atlas_counts`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtlasCounts {
    /// Text run tiles, over every font and colour.
    pub runs: usize,
    /// Image tiles on the shelves.
    pub images: usize,
    /// Images too big for a shelf, each a texture of its own.
    pub dedicated: usize,
    /// Live feeds, one texture each.
    pub live: usize,
    /// The atlas texture's side, in texels.
    pub size: u32,
}

impl std::fmt::Display for AtlasCounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "runs {} images {} dedicated {} live {} size {}",
            self.runs, self.images, self.dedicated, self.live, self.size
        )
    }
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceSetPurgeable(buffer: Id, new_state: u32, old_state: *mut u32) -> i32;
}

/// `kIOSurfacePurgeableNonVolatile`, `kIOSurfacePurgeableVolatile`.
const SURFACE_NON_VOLATILE: u32 = 0;
const SURFACE_VOLATILE: u32 = 1;

/// A layer's drawables as the presenter met them. A resting window shows
/// one drawable and needs none of the others until its next frame — at a
/// window's size each is several megabytes — so the ones off screen are
/// offered back to the system while it rests, as the atlas is, and a
/// frame takes its drawable back whole before it paints it.
#[derive(Default)]
struct Drawables {
    /// Their surfaces, retained, and whether each is offered back.
    surfaces: Vec<(Id, bool)>,
    /// The last presentation keeps its drawable only until it lands. The
    /// visible IOSurface then owns pixel lifetime without keeping Metal's
    /// drawable-lifetime tracking awake throughout an otherwise idle window.
    shown: Option<ShownSurface>,
    /// The system declined an offer once: no more asks.
    declined: bool,
    /// The last submission each surface was presented in.
    submitted: Vec<(Id, landing::Submission)>,
}

/// How many surfaces a layer keeps at most — three drawables, and a
/// spare for the one a resize leaves behind.
const DRAWABLES_KEPT: usize = 4;

/// A present is on screen within a refresh or two: past this it has
/// landed, whether or not the layer said so. A window's first frame is
/// never reported presented at all.
const PRESENT_LANDS_IN: std::time::Duration = std::time::Duration::from_millis(100);

/// Ownership changes when a presentation lands: the drawable is needed to
/// observe completion, then only its surface is needed to protect pixels.
enum ShownSurface {
    Presenting { drawable: Id, at: std::time::Instant },
    Displayed(Id),
}

impl ShownSurface {
    /// The displayed surface, once the last presentation has landed. A
    /// retained drawable keeps the system's frame accounting active even
    /// when no application frame is scheduled, so release it at this point.
    unsafe fn settled(&mut self) -> Option<Id> {
        unsafe {
            let (drawable, at) = match self {
                Self::Displayed(surface) => return Some(*surface),
                Self::Presenting { drawable, at } => (*drawable, *at),
            };
            if at.elapsed() < PRESENT_LANDS_IN
                && msg_f64(drawable, sel("presentedTime")) <= 0.0
            {
                return None;
            }
            let surface = msg_id(msg_id(drawable, sel("texture")), sel("iosurface"));
            if !surface.is_null() {
                CFRetain(surface as *const c_void);
            }
            // Retain the surface BEFORE dropping the drawable that owns it.
            *self = Self::Displayed(surface);
            Some(surface)
        }
    }
}

impl Drop for ShownSurface {
    fn drop(&mut self) {
        unsafe {
            match self {
                Self::Presenting { drawable, .. } => msg_void(*drawable, sel("release")),
                Self::Displayed(surface) if !surface.is_null() => CFRelease(*surface as *const c_void),
                Self::Displayed(_) => {}
            }
        }
    }
}

impl Drawables {
    /// A drawable taken for a frame: its surface is remembered, and taken
    /// back from the system when it was offered while the window rested.
    unsafe fn take(&mut self, texture: Id) {
        unsafe {
            let surface = msg_id(texture, sel("iosurface"));
            if surface.is_null() {
                return;
            }
            match self.surfaces.iter_mut().find(|(kept, _)| *kept == surface) {
                Some((kept, offered)) => {
                    if *offered {
                        // the frame paints it whole: what the system took
                        // of it, if anything, is not missed
                        let mut was = 0;
                        IOSurfaceSetPurgeable(*kept, SURFACE_NON_VOLATILE, &mut was);
                        *offered = false;
                    }
                }
                None => {
                    CFRetain(surface as *const c_void);
                    self.surfaces.push((surface, false));
                    if self.surfaces.len() > DRAWABLES_KEPT {
                        let (old, offered) = self.surfaces.remove(0);
                        if offered {
                            let mut was = 0;
                            IOSurfaceSetPurgeable(old, SURFACE_NON_VOLATILE, &mut was);
                        }
                        CFRelease(old as *const c_void);
                    }
                }
            }
        }
    }

    /// The drawable just presented.
    unsafe fn presented(&mut self, drawable: Id) {
        unsafe {
            self.shown = Some(ShownSurface::Presenting {
                drawable: msg_id(drawable, sel("retain")),
                at: std::time::Instant::now(),
            });
        }
    }

    /// Offers every surface but the one on screen back to the system —
    /// all of them when `hidden` (nothing of the layer shows). False when
    /// the last present has not landed yet: the drawable before it may
    /// still be the one on screen, and the offer waits.
    unsafe fn offer(&mut self, hidden: bool) -> bool {
        unsafe {
            let on_screen = match self.shown.as_mut() {
                Some(shown) => match shown.settled() {
                    Some(surface) => if hidden { null_mut() } else { surface },
                    None => return false,
                },
                None if hidden => null_mut(),
                None => return true,
            };
            // A refused purge still releases a completed drawable's wrapper.
            if self.declined {
                return true;
            }
            for (surface, offered) in &mut self.surfaces {
                if *surface == on_screen || *offered {
                    continue;
                }
                let mut was = 0;
                if IOSurfaceSetPurgeable(*surface, SURFACE_VOLATILE, &mut was) != 0 {
                    self.declined = true;
                    return true;
                }
                *offered = true;
            }
            true
        }
    }

    /// The drawable just presented went out in `submission`.
    unsafe fn sent(&mut self, texture: Id, submission: landing::Submission) {
        let surface = unsafe { msg_id(texture, sel("iosurface")) };
        self.submitted.retain(|(kept, _)| {
            *kept != surface && self.surfaces.iter().any(|(held, _)| held == kept)
        });
        self.submitted.push((surface, submission));
    }

    /// Offers back what a window nobody sees cannot show when it is seen
    /// again: every surface but that of the last frame known to have
    /// landed, or of the first, which is never said to, for the screen may
    /// still hold it; and that of the newest, which takes its place. A
    /// display that stopped reports no landing at all, and the ordinary
    /// offer waits for one.
    unsafe fn offer_unseen(&mut self, presentations: &landing::Presentations) {
        let sent = || self.submitted.iter().copied();
        let landed = sent().filter(|(_, at)| presentations.may_show(*at)).max_by_key(|(_, at)| *at);
        let Some((newest, _)) = sent().max_by_key(|(_, at)| *at) else { return };
        let landed = landed.map_or(newest, |(surface, _)| surface);
        if self.declined {
            return;
        }
        unsafe {
            if self.shown.as_mut().is_some_and(|shown| shown.settled().is_none()) {
                return;
            }
            for (surface, offered) in &mut self.surfaces {
                if *offered || *surface == landed || *surface == newest {
                    continue;
                }
                let mut was = 0;
                if IOSurfaceSetPurgeable(*surface, SURFACE_VOLATILE, &mut was) != 0 {
                    self.declined = true;
                    return;
                }
                *offered = true;
            }
        }
    }

    /// The layer remade its drawables (a new size): the surfaces held are
    /// let go, whole.
    unsafe fn forget(&mut self) {
        unsafe {
            for (surface, offered) in self.surfaces.drain(..) {
                if offered {
                    let mut was = 0;
                    IOSurfaceSetPurgeable(surface, SURFACE_NON_VOLATILE, &mut was);
                }
                CFRelease(surface as *const c_void);
            }
            self.submitted.clear();
            self.shown = None;
        }
    }

    /// How many surfaces are offered back right now.
    fn offered(&self) -> usize {
        self.surfaces.iter().filter(|(_, offered)| *offered).count()
    }
}

impl Drop for Drawables {
    fn drop(&mut self) {
        unsafe { self.forget() }
    }
}

/// A frame a layer shows: the list, its physical size, its scale and its
/// clear colour — the staleness quadruple, the list shared.
type KeptFrame = (Rc<DisplayList>, (usize, usize), usize, Color);

/// What a frame needs from the window, measured against the frame the
/// window's own layer shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    /// The layer already shows this frame: a patch over it steps aside.
    Same,
    /// The change fits a patch: this box (physical, top-left) repaints.
    Patch(DamageRect),
    /// Repaint the window.
    Whole,
}

/// A patch box snaps outward to this grid of pixels, so the strokes of
/// one word keep one drawable size instead of asking for a new one per
/// glyph.
const PATCH_GRID: i64 = 64;

/// How many changed commands the diff boxes before it calls the frame
/// whole — a scroll moves them all and never pays a measure.
const PATCH_COMMANDS: usize = 64;

/// The share of the window a patch may cover, as a fraction. Past it the
/// window repaints whole: a patch pays a pass and a composite of its own,
/// and a big one buys little.
const PATCH_SHARE: (i64, i64) = (1, 4);

/// The damage snapped outward to the patch grid and clamped to the
/// window — `None` when nothing of it lands on the window.
fn snap_patch(damage: DamageRect, physical: (usize, usize)) -> Option<DamageRect> {
    let (width, height) = (physical.0 as i64, physical.1 as i64);
    let down = |v: i64| v.div_euclid(PATCH_GRID) * PATCH_GRID;
    let up = |v: i64| (v + PATCH_GRID - 1).div_euclid(PATCH_GRID) * PATCH_GRID;
    let rect = (down(damage.0).max(0), down(damage.1).max(0), up(damage.2).min(width), up(damage.3).min(height));
    (rect.0 < rect.2 && rect.1 < rect.3).then_some(rect)
}

/// The patch for a damage box, or `None` when it would cover more of the
/// window than [`PATCH_SHARE`].
/// The smallest box holding both.
fn span(a: DamageRect, b: DamageRect) -> DamageRect {
    (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
}

fn patch_box(damage: DamageRect, physical: (usize, usize)) -> Option<DamageRect> {
    let rect = snap_patch(damage, physical)?;
    let area = (rect.2 - rect.0) * (rect.3 - rect.1);
    let window = physical.0 as i64 * physical.1 as i64;
    (area * PATCH_SHARE.1 <= window * PATCH_SHARE.0).then_some(rect)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PatchKind {
    Metal,
    #[cfg(target_os = "macos")]
    Software,
}

/// The small layer over the window's own: a patch hung above
/// the drawable and under every live layer, showing the new frame's
/// pixels inside its box while the window's layer keeps the last whole
/// frame. A keystroke or a scrollbar that moves then costs the GPU, and
/// the window server compositing it, the box — not the window.
///
/// On the Mac every patch is a plain `CALayer` whose `contents` is an
/// IOSurface — painted by Metal ([`patch_canvas`]) or by the CPU
/// ([`software_patch`]) — so its pixels commit with its box. iOS keeps a
/// `CAMetalLayer` and presents a drawable inside the transaction.
struct Patch {
    layer: Id,
    kind: PatchKind,
    #[cfg(target_os = "macos")]
    software: software_patch::Backing,
    /// The IOSurfaces a Metal patch paints, on the Mac.
    #[cfg(target_os = "macos")]
    canvases: patch_canvas::Canvases,
    /// The normalized scene of a still-visible software patch.
    #[cfg(target_os = "macos")]
    software_scene: Option<software_patch::Scene>,
    /// The drawable size the layer was last given, in pixels (iOS, and
    /// the software patch's bitmap).
    size: (usize, usize),
    /// The scale the layer was last given.
    scale: usize,
    /// The box it covers on screen (physical, top-left), or `None`
    /// while it hides.
    shown: Option<DamageRect>,
    /// The frame whose box the layer holds, and the box — shown again as
    /// it is when that frame comes back over the same base. Forgotten
    /// when the base changes under it.
    held: Option<(Rc<DisplayList>, DamageRect)>,
    /// Its drawables, offered back while the window rests.
    drawables: Drawables,
}

impl Patch {
    /// A hidden patch layer over `root`'s drawable, configured as the
    /// window's own layer is (opaque: the box is painted whole).
    unsafe fn new(stack: &MetalStack, root: Id, scale: usize, kind: PatchKind) -> Option<Patch> {
        unsafe {
            // the Mac hands every patch its pixels as `contents`; only iOS
            // presents a drawable into its patch
            let layer_class = if cfg!(target_os = "macos") { "CALayer" } else { "CAMetalLayer" };
            let layer = msg_id(msg_id(class(layer_class), sel("alloc")), sel("init"));
            if layer.is_null() {
                return None;
            }
            if cfg!(not(target_os = "macos")) && kind == PatchKind::Metal {
                msg_void_id(layer, sel("setDevice:"), stack.device);
                msg_void_u64(layer, sel("setPixelFormat:"), stack.format);
                msg_void_bool(layer, sel("setFramebufferOnly:"), 1);
                // a patch presents a stroke at a time: two drawables keep one
                // on screen and one to paint
                msg_void_u64(layer, sel("setMaximumDrawableCount:"), 2);
                msg_void_bool(layer, sel("setAllowsNextDrawableTimeout:"), 0);
                // every patch presents inside the transaction that sets its
                // box. A layer that flips between that and the asynchronous
                // present loses frames: a drawable once presented inside a
                // transaction and later presented on its own is not shown
                // (seen on screen, a stroke behind). The Mac showed such a
                // drawable a refresh AFTER its box (see `patch_canvas`);
                // iOS is unverified
                msg_void_bool(layer, sel("setPresentsWithTransaction:"), 1);
            }
            msg_void_bool(layer, sel("setOpaque:"), 1);
            msg_void_f64(layer, sel("setContentsScale:"), scale as f64);
            msg_void_bool(layer, sel("setHidden:"), 1);
            kill_layer_actions(layer);
            // first among the sublayers: over the drawable, under the
            // live layers the shell hangs after it
            msg_void_id_u64(root, sel("insertSublayer:atIndex:"), layer, 0);
            Some(Patch { layer, kind,
                #[cfg(target_os = "macos")]
                software: software_patch::Backing::default(),
                #[cfg(target_os = "macos")]
                canvases: patch_canvas::Canvases::default(),
                #[cfg(target_os = "macos")]
                software_scene: None,
                size: (0, 0), scale, shown: None, held: None, drawables: Drawables::default() })
        }
    }

    /// The box in the root layer's points: the Mac counts from the
    /// bottom-left, UIKit from the top-left.
    fn frame(rect: DamageRect, physical: (usize, usize), scale: usize) -> CGRect {
        let scale = scale as f64;
        let y = if cfg!(target_os = "macos") { physical.1 as i64 - rect.3 } else { rect.1 };
        CGRect {
            origin: CGPoint { x: rect.0 as f64 / scale, y: y as f64 / scale },
            size: CGSize {
                width: (rect.2 - rect.0) as f64 / scale,
                height: (rect.3 - rect.1) as f64 / scale,
            },
        }
    }

    /// Hides the layer — inside whatever transaction is open.
    unsafe fn hide(&mut self) {
        #[cfg(target_os = "macos")]
        { self.software_scene = None; }
        if self.shown.take().is_some() {
            unsafe { msg_void_bool(self.layer, sel("setHidden:"), 1) };
            crate::trace::mark("Q", format_args!("hide"));
        }
    }

    /// Where this frame's box of `size` pixels is painted. `None` when
    /// the layer has nothing free to paint into — the frame paints whole.
    unsafe fn easel(&mut self, stack: &MetalStack, size: (usize, usize), scale: usize) -> Option<Easel> {
        unsafe {
            if self.scale != scale {
                msg_void_f64(self.layer, stack.sels.set_contents_scale, scale as f64);
                self.scale = scale;
            }
            #[cfg(target_os = "macos")]
            {
                self.canvases.free(stack.device, size).map(Easel::Canvas)
            }
            #[cfg(not(target_os = "macos"))]
            {
                if self.size != size {
                    self.drawables.forget();
                    msg_void_size(
                        self.layer,
                        stack.sels.set_drawable_size,
                        CGSize { width: size.0 as f64, height: size.1 as f64 },
                    );
                    self.size = size;
                }
                let drawable = msg_id(self.layer, stack.sels.next_drawable);
                if drawable.is_null() {
                    return None;
                }
                self.drawables.take(msg_id(drawable, stack.sels.texture));
                Some(Easel::Drawable(drawable))
            }
        }
    }

    /// Hangs the box painted on `easel` on the layer, inside the
    /// transaction the caller has open.
    unsafe fn hang(&mut self, easel: Easel) {
        unsafe {
            match easel {
                #[cfg(target_os = "macos")]
                Easel::Canvas(free) => {
                    let surface = self.canvases.show(free);
                    msg_void_id(self.layer, sel("setContents:"), surface);
                }
                #[cfg(not(target_os = "macos"))]
                Easel::Drawable(drawable) => {
                    msg_void(drawable, sel("present"));
                    self.drawables.presented(drawable);
                }
            }
        }
    }
}

/// Where a patch paints its box, and the road its pixels take to the
/// layer.
enum Easel {
    /// A canvas the layer takes as its `contents`, in the commit that
    /// moves it — the Mac.
    #[cfg(target_os = "macos")]
    Canvas(patch_canvas::Free),
    /// The layer's next drawable, presented inside the transaction — iOS.
    #[cfg(not(target_os = "macos"))]
    Drawable(Id),
}

impl Easel {
    /// The render target the box paints into.
    unsafe fn texture(&self) -> Id {
        match self {
            #[cfg(target_os = "macos")]
            Self::Canvas(free) => free.texture(),
            #[cfg(not(target_os = "macos"))]
            Self::Drawable(drawable) => unsafe { msg_id(*drawable, sel("texture")) },
        }
    }

    /// How far the paint must be before the commit: the compositor reads
    /// a canvas the moment the commit lands, so its paint completes; a
    /// drawable presented in a transaction need only be scheduled.
    fn wait(&self, sels: &Sels) -> Sel {
        match self {
            #[cfg(target_os = "macos")]
            Self::Canvas(_) => sels.wait_completed,
            #[cfg(not(target_os = "macos"))]
            Self::Drawable(_) => sels.wait_scheduled,
        }
    }
}

/// The patch stays until its first whole frame, or a later one, reaches the screen.
struct Bridged {
    patch: usize,
    under: landing::Submission,
}

/// A patch kept up over a whole frame, repainted from that frame,
/// until the frame's drawable lands (see
/// [`MetalPresenter::bridge`]).
struct Bridge {
    /// The patch, by its index.
    patch: usize,
    /// What it covers: the patch that showed, the scroll bands that
    /// showed, or both; or the whole window.
    rect: DamageRect,
    easel: Easel,
    /// The command that paints it, committed after the frame's own.
    command: Id,
}

impl Drop for Patch {
    fn drop(&mut self) {
        unsafe {
            self.drawables.forget();
            msg_void(self.layer, sel("removeFromSuperlayer"));
            msg_void(self.layer, sel("release"));
        }
    }
}

pub struct MetalPresenter {
    observation: Option<bunny_ui::presentation::backend::PresentationSender>,
    stack: MetalStack,
    layer: Id,
    /// The system composites this layer by its own alpha. Such a frame
    /// clears to the premultiplied canvas and is always presented whole:
    /// a patch, a scroll band and a bridge are opaque layers, and an
    /// opaque layer over a translucent frame hides what is behind the
    /// window.
    translucent: bool,
    /// A bridge covers the whole window ([`crate::layers::set_whole_bridges`]).
    whole_bridges: bool,
    physical: (usize, usize),
    scale: usize,
    slots: [FrameSlot; 3],
    cursor: usize,
    ground: MetalGround,
    atlas: RunAtlas,
    batches: FrameBatches,
    /// The last presented frame's key — an identical frame skips the
    /// encode entirely.
    retained: Option<KeptFrame>,
    /// The last submitted whole frame. Patches require its presentation receipt.
    base: Option<KeptFrame>,
    base_submission: Option<landing::Submission>,
    /// The atlas walk of the base's frame.
    base_walk: u64,
    presentations: landing::Presentations,
    /// The layers that carry a change too small to repaint the window
    /// for — two per strategy at most, so a change that comes back (the caret's blink,
    /// a hover that leaves and returns) shows the box already painted
    /// instead of painting it again. Made on the first such changes.
    patches: Vec<Patch>,
    #[cfg(target_os = "macos")]
    scroll_bands: scroll_bands::Presenter,
    /// The frame the patches showed before the one on screen: a new
    /// frame equal to it is a change coming back, and is painted beside
    /// the one on screen instead of over it.
    previous: Option<Rc<DisplayList>>,
    /// The patch kept up over the last whole frame, showing that frame's
    /// own pixels over what the patch or the scroll bands covered, until
    /// the frame's drawable lands. The window's layer shows a drawable a
    /// refresh AFTER the transaction that carries it, while a layer
    /// hidden in that transaction is gone at once: hidden there, the
    /// patch or the bands would bare the frame before for that refresh —
    /// for the bands, the list where it stood before it scrolled. Taken
    /// down by the first frame or rest that finds the drawable landed
    /// ([`MetalPresenter::retire_bridge`]).
    bridge: Option<Bridged>,
    /// Text boxes for the diff against the base, warm across strokes.
    boxes: MeasureCache,
    /// The window's own drawables, offered back while it rests.
    drawables: Drawables,
    /// The window rests: set by [`MetalPresenter::rest`], cleared by the
    /// next frame that paints.
    resting: bool,
    /// Once a frame needs a Core Animation transaction, this layer keeps
    /// that contract for its lifetime. An outer transaction may still own
    /// a pending present when another frame arrives.
    transactional: bool,
    /// The scene texture and the blur pyramid, made on the first frame
    /// that carries glass and remade whenever the drawable resizes. A
    /// window that never shows glass never allocates them.
    glass: Option<GlassTextures>,
    /// The same of a window whose panes read a part of it alone, in the
    /// place of `glass`.
    part: Option<GlassPart>,
    /// How long the last present waited for a drawable, in milliseconds.
    drawable_wait_ms: f64,
    /// Whether the last present changed what the window shows.
    changed: bool,
    /// The GPU time of the last frame known to have completed, in
    /// milliseconds.
    gpu_ms: f64,
}

impl MetalPresenter {
    /// Makes the glass textures if this frame needs them and the ones
    /// in hand are the wrong size.
    fn ensure_glass(&mut self, physical: (usize, usize)) {
        if self.batches.glass.is_empty() {
            return;
        }
        unsafe {
            if self.glass.as_ref().is_some_and(|textures| textures.size == physical) {
                return;
            }
            self.glass = None;
            self.glass =
                GlassTextures::new(self.stack.device, physical, self.stack.format, true);
            if self.glass.is_none() {
                eprintln!("bunny_ui metal: no scene texture — the frame paints without its panes");
            }
        }
    }
}

/// The skip key: the SAME list on the SAME target needs no new frame.
/// The list alone is not enough — a resize or a theme flip with an
/// unchanged list must still re-present, so the physical size, the
/// scale and the clear color all sit in the key (the CPU staleness
/// quadruple, verbatim).
fn frame_repeats(
    retained: &Option<KeptFrame>,
    display: &DisplayList,
    physical: (usize, usize),
    scale: usize,
    canvas: Color,
) -> bool {
    matches!(retained, Some((list, kept_physical, kept_scale, kept_canvas))
        if *kept_physical == physical
            && *kept_scale == scale
            && *kept_canvas == canvas
            && list.as_slice() == display.as_slice())
}

impl MetalPresenter {
    /// The window went to rest. The frames in flight are waited out (the
    /// last one was committed moments ago) and let go, and the atlas — a
    /// cache, rebuilt from the scene whenever it is lost — is offered
    /// back to the system: a resting window keeps its pixels on screen
    /// and needs none of its tiles until the next frame, which asks for
    /// the atlas again and re-rasterizes only if the system took it. So
    /// are the drawables off screen ([`MetalPresenter::offer_drawables`]);
    /// false when that has to wait for the last present to land.
    pub fn rest(&mut self) -> bool {
        let mut retry = false;
        unsafe {
            for slot in &mut self.slots {
                if slot.command.is_null() {
                    continue;
                }
                if msg_u64(slot.command, self.stack.sels.status) < STATUS_COMPLETED {
                    msg_void(slot.command, self.stack.sels.wait_completed);
                }
                retry |= slot.settle_uploads(
                    msg_u64(slot.command, self.stack.sels.status),
                    &mut self.atlas,
                );
                mark_gpu_time(slot.command, &self.stack.sels);
                msg_void(slot.command, self.stack.sels.release);
                slot.command = null_mut();
                slot.native.clear();
            }
            self.ground.rest();
        }
        self.atlas.rest(&mut self.ground);
        // no frame in flight reads the glass's pyramid, and the next one
        // that shows glass builds it again
        self.glass = None;
        self.part = None;
        if retry {
            self.forget_failed_frame();
        }
        self.resting = true;
        self.offer_drawables()
    }

    /// The window rested and painted nothing for a second: the buffers its
    /// frames write go. The next frame makes those it needs.
    pub fn settle(&mut self) {
        if self.resting {
            self.ground.drop_stages();
        }
    }

    /// Rests a window nobody can see. Its drawables go but for the two the
    /// screen may show when it comes back, whether or not the display said
    /// the last frame landed.
    pub fn rest_unseen(&mut self) -> bool {
        let landed = self.rest();
        self.settle();
        self.rest_long();
        if !landed {
            unsafe { self.drawables.offer_unseen(&self.presentations) };
        }
        landed
    }

    /// The window rested a while ago: the pictures its last whole frame
    /// did not show go too.
    pub fn rest_long(&mut self) {
        if self.resting && self.base.is_some() {
            self.atlas.rest_long(&mut self.ground, self.base_walk);
        }
    }

    /// Whether the window rested and painted nothing since.
    pub fn is_resting(&self) -> bool {
        self.resting
    }

    /// Offers the drawables off screen — the window's and the patch's —
    /// back to the system while the window rests. False when the last
    /// present has not landed: the drawable before it may still be the
    /// one on screen, and the shell asks again a moment later. A window
    /// that painted since it rested answers true and offers nothing.
    pub fn offer_drawables(&mut self) -> bool {
        if !self.resting {
            return true;
        }
        unsafe {
            self.retire_bridge();
            let window = self.base_landed() && self.drawables.offer(false);
            let mut patch = true;
            for each in &mut self.patches {
                #[cfg(target_os = "macos")]
                each.canvases.rest();
                // a patch that holds a frame to show again keeps its
                // pixels, hidden or not
                let unused = each.shown.is_none() && each.held.is_none();
                patch &= each.drawables.offer(unused);
            }
            let offered = self.drawables.offered()
                + self.patches.iter().map(|patch| patch.drawables.offered()).sum::<usize>();
            if window && patch && offered > 0 {
                crate::trace::mark("X", format_args!("what=drawables-offered n={offered}"));
            }
            window && patch
        }
    }

    /// Requires transactional presentation before acquiring a drawable.
    /// Once enabled, the contract remains in force for this layer's lifetime;
    /// `false` means this caller does not require it, not that it can be reset.
    ///
    /// A nested commit does not finish an outer Core Animation transaction.
    /// Switching back to asynchronous presentation can discard both a pending
    /// first frame and its replacement, leaving only the later patch layers
    /// visible. The drawable's submission must use this retained contract too.
    pub fn set_transactional(&mut self, required: bool) {
        if !required || self.transactional {
            return;
        }
        crate::trace::mark("X", format_args!("what=sync-on"));
        unsafe {
            msg_void_bool(self.layer, self.stack.sels.set_presents_with_transaction, 1);
        }
        self.transactional = true;
    }

    /// Waits out every in-flight frame — the precondition of an atlas
    /// reset (the one moment texel space is reused).
    fn drain_slots(&mut self) {
        let mut retry = false;
        unsafe {
            for slot in &mut self.slots {
                if !slot.command.is_null() {
                    msg_void(slot.command, self.stack.sels.wait_completed);
                    retry |= slot.settle_uploads(
                        msg_u64(slot.command, self.stack.sels.status),
                        &mut self.atlas,
                    );
                    msg_void(slot.command, self.stack.sels.release);
                    slot.command = null_mut();
                    slot.native.clear();
                }
            }
        }
        if retry {
            self.forget_failed_frame();
        }
    }

    /// A failed live upload invalidates cached display/patch equality too:
    /// the next identical display list must walk and upload again.
    fn forget_failed_frame(&mut self) {
        if let Some(part) = &mut self.part {
            part.forget();
        }
        self.retained = None;
        self.base = None;
        self.base_submission = None;
        self.previous = None;
        for patch in &mut self.patches {
            patch.held = None;
            #[cfg(target_os = "macos")]
            {
                patch.software_scene = None;
            }
        }
    }

    /// Walks the frame; on atlas overflow drains the GPU, resets the
    /// atlas (growing once) and walks again — the copying collector.
    fn build_with_retries(
        &mut self,
        display: &DisplayList,
        scale: usize,
        physical: (usize, usize),
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
        floor: Option<Color>,
    ) {
        self.ground.clear_native();
        for attempt in 0..4 {
            match build_frame(
                &mut self.ground,
                display,
                scale,
                physical,
                text,
                images,
                &mut self.atlas,
                &mut self.batches,
                floor,
            ) {
                Ok(()) => return,
                Err(AtlasFull) => {
                    if attempt == 3 {
                        // pathological frame: keep the rects, drop the
                        // rest of the text — never a crash
                        eprintln!("bunny_ui metal: atlas overflow survived three resets");
                        return;
                    }
                    // the cheap road first: shelves nobody read for a while
                    // are given back with no drain and no re-raster of what
                    // still shows — a scrolled file or a terminal's log
                    // leave rows of text behind that only a reset took back
                    if attempt == 0 {
                        let freed = self.atlas.evict_stale(ATLAS_KEEP_WALKS);
                        if freed > 0 {
                            crate::trace::mark("X", format_args!("what=atlas-evict shelves={freed}"));
                            continue;
                        }
                    }
                    crate::trace::mark("X", format_args!("what=atlas-drain"));
                    self.drain_slots();
                    self.atlas.reset(&mut self.ground, true);
                }
            }
        }
    }

    /// One frame: walk the list, upload, resize the drawable if the
    /// window changed, take the drawable as LATE as possible, encode,
    /// present, commit.
    ///
    /// `live` is the shell's word on whether the surface is being
    /// resized by the hand right now (a live resize on the Mac) — the
    /// frame then presents inside the transaction. A platform whose
    /// surface never resizes under a drag passes `false`.
    pub fn present(
        &mut self,
        display: &DisplayList,
        size: Size,
        scale: usize,
        canvas: Color,
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
        live: bool,
    ) {
        let observation = self.observation.as_ref().and_then(|sender| {
            bunny_ui::presentation::backend::FrameObservation::begin(sender, display)
        });
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let physical = (
                (size.width.round().max(0.0) as usize) * scale,
                (size.height.round().max(0.0) as usize) * scale,
            );
            self.drawable_wait_ms = 0.0;
            self.changed = true;
            self.retire_bridge();
            if poll_uploads(&mut self.slots, &mut self.atlas, &self.stack.sels) {
                self.forget_failed_frame();
            }
            if physical.0 == 0 || physical.1 == 0 {
                // a zero drawable is an abort, not a frame
                self.changed = false;
                if let Some(attempt) = observation {
                    attempt.unavailable(bunny_ui::presentation::Unavailable::NoDrawable);
                }
                objc_autoreleasePoolPop(pool);
                return;
            }
            if frame_repeats(&self.retained, display, physical, scale, canvas) {
                // the caret blink and friends land here every half
                // second — nothing changed, nothing encodes
                self.changed = false;
                objc_autoreleasePoolPop(pool);
                return;
            }
            self.boxes.begin_frame();
            #[cfg(target_os = "macos")]
            let rows_active = self.scroll_bands.active();
            #[cfg(not(target_os = "macos"))]
            let rows_active = false;
            #[cfg(target_os = "macos")]
            if !live && !self.translucent && physical == self.physical && scale == self.scale
                && self.base.as_ref().is_some_and(|(_, _, _, c)| *c == canvas)
                && self.base_landed()
                && !self.patches.iter().any(|p| p.shown.is_some())
                && self.scroll_bands.present(scroll_bands::Frame { root: self.layer, display, physical, scale, canvas, text, images, boxes: &self.boxes })
            {
                self.retained = Some((Rc::new(display.clone()), physical, scale, canvas));
                if !self.resting { self.rest(); } else { self.offer_drawables(); }
                objc_autoreleasePoolPop(pool);
                return;
            }
            // what the frame changes against the window's own layer — a
            // live resize is always whole
            let mut plan = if live || rows_active {
                Plan::Whole
            } else {
                self.plan(display, physical, scale, canvas, text)
            };
            #[cfg(target_os = "macos")]
            if plan != Plan::Whole { self.scroll_bands.discard_trial(); }
            if plan == Plan::Same {
                // the window's layer already shows this frame (a stroke
                // undone, a hover gone): the patch over it steps aside
                // and nothing encodes. A bridge shows this frame too, and
                // stays until the frame lands under it
                let bridge = self.bridge.as_ref().map(|bridged| bridged.patch);
                self.changed =
                    self.patches.iter().enumerate().any(|(at, patch)| patch.shown.is_some() && Some(at) != bridge);
                if self.changed {
                    self.previous = self.patch_on_screen();
                    let transaction = class("CATransaction");
                    msg_void(transaction, sel("begin"));
                    for (_, patch) in self.patches.iter_mut().enumerate().filter(|(at, _)| Some(*at) != bridge) {
                        patch.hide();
                    }
                    msg_void(transaction, sel("commit"));
                }
                self.retained = self.base.clone();
                objc_autoreleasePoolPop(pool);
                return;
            }
            // a frame that comes back over the same base: the patch that
            // holds its box shows again, the other steps aside — one
            // transaction, nothing walked, nothing encoded
            if let Plan::Patch(rect) = plan
                && let Some(again) = self.patches.iter().position(|patch| {
                    patch.held.as_ref().is_some_and(|(held, box_)| *box_ == rect && held.as_slice() == display.as_slice())
                })
            {
                self.previous = self.patch_on_screen();
                let transaction = class("CATransaction");
                msg_void(transaction, sel("begin"));
                for (at, patch) in self.patches.iter_mut().enumerate() {
                    if at == again {
                        if patch.shown != Some(rect) {
                            msg_void_rect(patch.layer, sel("setFrame:"), Patch::frame(rect, physical, scale));
                            msg_void_bool(patch.layer, sel("setHidden:"), 0);
                            patch.shown = Some(rect);
                        }
                    } else {
                        patch.hide();
                    }
                }
                msg_void(transaction, sel("commit"));
                self.bridge = None;
                let held = self.patches[again].held.as_ref().map(|(held, _)| held.clone());
                self.retained = held.map(|held| (held, physical, scale, canvas));
                crate::trace::mark("Q", format_args!("box={},{},{},{} again", rect.0, rect.1, rect.2, rect.3));
                objc_autoreleasePoolPop(pool);
                return;
            }
            #[cfg(target_os = "macos")]
            if let Plan::Patch(rect) = plan
                && let Some(scene) = software_patch::Scene::new(display, rect, scale, canvas, text, &self.boxes)
                && self.present_software_patch(scene, display, physical, text, images)
            {
                objc_autoreleasePoolPop(pool);
                return;
            }
            if !self.ground.wake() {
                // the system took the atlas while the window rested: its
                // tiles are gone, and the walk below rasterizes anew
                crate::trace::mark("X", format_args!("what=atlas-purged"));
                self.atlas.reset_shared();
            }
            if physical != self.physical || scale != self.scale {
                // the layer makes new drawables at the new size: the old
                // ones are let go
                self.drawables.forget();
                // the drawable must resize BEFORE nextDrawable, or the
                // frame comes back at the old size
                msg_void_f64(self.layer, self.stack.sels.set_contents_scale, scale as f64);
                msg_void_size(
                    self.layer,
                    self.stack.sels.set_drawable_size,
                    CGSize {
                        width: physical.0 as f64,
                        height: physical.1 as f64,
                    },
                );
                self.physical = physical;
                self.scale = scale;
            }
            // the slot FIRST: the walk stages the feeds' bytes into its
            // buffer, which is free only once its last frame completed
            let acquired = acquire_slot(
                &mut self.slots,
                &mut self.cursor,
                &self.stack.sels,
                &mut self.atlas,
            );
            let index = acquired.index;
            if let Some(gpu_ms) = acquired.gpu_ms {
                self.gpu_ms = gpu_ms;
            }
            if acquired.retry {
                self.forget_failed_frame();
                plan = Plan::Whole;
            }
            self.ground.begin_slot(index, &self.slots, &mut self.atlas);
            self.build_with_retries(display, scale, physical, text, images, self.floor(canvas));
            if self.base.is_none() {
                plan = Plan::Whole;
            }
            if let Plan::Patch(rect) = plan {
                // glass reads the whole scene, so a frame that carries a
                // pane repaints whole (the diff refuses one already)
                if self.batches.glass.is_empty() {
                    let held = Rc::new(display.clone());
                    if self.present_patch(index, rect, canvas, physical, scale, &held) {
                        self.retained = Some((held, physical, scale, canvas));
                        objc_autoreleasePoolPop(pool);
                        return;
                    }
                }
            }
            // a whole frame over a patch takes the patch down, or keeps it
            // up as the bridge, in the transaction that carries the
            // frame's drawable — apart, the box would show the old frame
            // for one refresh
            let hiding = rows_active || self.patches.iter().any(|patch| patch.shown.is_some());
            // the contract of THIS frame's drawable, settled before it
            // is asked for. A window whose delegate armed the drag
            // already agrees and this changes nothing; a size the app
            // set itself has no delegate to speak for it, and lands here
            self.set_transactional(live || hiding);
            let (sprite_offset, glass_offset) = upload_frame(
                &mut self.slots[index],
                self.stack.device,
                &self.stack.sels,
                &self.batches,
            );
            let asked = crate::trace::clock_ms();
            let drawable = msg_id(self.layer, self.stack.sels.next_drawable);
            self.drawable_wait_ms = crate::trace::clock_ms() - asked;
            if drawable.is_null() {
                self.changed = false;
                if let Some(attempt) = observation {
                    attempt.unavailable(bunny_ui::presentation::Unavailable::NoDrawable);
                }
                objc_autoreleasePoolPop(pool);
                return;
            }
            let drawable_texture = msg_id(drawable, self.stack.sels.texture);
            self.resting = false;
            self.drawables.take(drawable_texture);
            // a drawable cannot be READ, so a frame that carries glass
            // renders into a scene texture of its own and is copied
            // over at the end. A frame without glass never asks for
            // one, and never pays for one
            // — but where the panes read a part of it alone: that part
            // is drawn for them, and the frame into the drawable
            let floor = self.ground_color(canvas);
            let part = if self.batches.glass.is_empty() {
                None
            } else {
                GlassPart::plan(&mut self.part, &self.stack, &self.ground, &self.batches, physical, floor)
            };
            if part.is_some() {
                self.glass = None;
            } else {
                self.ensure_glass(physical);
            }
            let pyramid = (!self.batches.glass.is_empty()).then_some(()).and(self.glass.as_ref());
            let (target, present_to) = match pyramid {
                Some(textures) => (textures.scene, drawable_texture),
                None => (drawable_texture, null_mut()),
            };
            self.slots[index].native = self.ground.native.values().cloned().collect();
            let worlds = self.ground.prepare_worlds(&self.batches);
            let textures = self.ground.bound(&self.batches.textures);
            let encoded = self.stack.encode_frame(EncodeFrame {
                target,
                present_to,
                canvas: floor,
                viewport: (physical.0 as f32, physical.1 as f32),
                origin: (0.0, 0.0),
                instances: self.slots[index].buffer,
                sprite_offset,
                glass_offset,
                turned_offset: turned_offset(glass_offset, &self.batches),
                runs: &self.batches.runs,
                rounds: &self.batches.rounds,
                atlas_texture: self.ground.shared,
                textures: &textures,
                pyramid,
                part,
                staging: self.ground.staging_buffer(),
                live_copies: &self.ground.pending,
                worlds,
            });
            let command = encoded.command;
            if let Some(attempt) = observation {
                presentation::observe(
                    drawable,
                    encoded,
                    attempt,
                    &self.atlas,
                    &self.batches,
                    &self.ground,
                );
            }
            if command.is_null() {
                if let Some(part) = &mut self.part {
                    part.forget();
                }
                objc_autoreleasePoolPop(pool);
                return;
            }
            let submission = self.presentations.submit(drawable);
            #[cfg(target_os = "macos")]
            let rows = if rows_active { self.scroll_bands.covered() } else { None };
            #[cfg(not(target_os = "macos"))]
            let rows = None;
            let mut bridge = if self.transactional {
                self.paint_bridge(index, canvas, (sprite_offset, glass_offset), &textures, rows)
            } else {
                None
            };
            // the jobs are on the GPU: their targets hold what they draw
            #[cfg(feature = "3d")]
            self.atlas.worlds.drawn();
            // Once the layer has presented inside a transaction, every
            // later drawable follows that contract, including ordinary
            // frames after a native handoff or live resize. Using the
            // command-buffer present while the layer is transactional
            // loses the frame. Layers that never needed coordination
            // still present asynchronously.
            if self.transactional {
                msg_void(command, self.stack.sels.commit);
                msg_void(command, self.stack.sels.wait_scheduled);
                // the bridge paints after the frame, on the same queue —
                // its live textures hold this frame's bytes by then
                if let Some(bridge) = &bridge {
                    msg_void(bridge.command, self.stack.sels.commit);
                    msg_void(bridge.command, bridge.easel.wait(&self.stack.sels));
                }
                let bridged = bridge.as_ref().map(|bridge| bridge.patch);
                let transaction = class("CATransaction");
                msg_void(transaction, sel("begin"));
                msg_void(drawable, self.stack.sels.present);
                #[cfg(target_os = "macos")]
                if rows_active { self.scroll_bands.hide(); }
                for (at, patch) in self.patches.iter_mut().enumerate() {
                    if let Some(kept) = bridge.take_if(|bridge| bridge.patch == at) {
                        if patch.shown != Some(kept.rect) {
                            msg_void_rect(patch.layer, sel("setFrame:"), Patch::frame(kept.rect, physical, scale));
                            msg_void_bool(patch.layer, sel("setHidden:"), 0);
                            patch.shown = Some(kept.rect);
                        }
                        patch.hang(kept.easel);
                        continue;
                    }
                    patch.hide();
                }
                msg_void(transaction, sel("commit"));
                self.bridge = match (bridged, self.bridge.take()) {
                    (Some(patch), Some(kept)) if kept.patch == patch => Some(kept),
                    (Some(patch), _) => Some(Bridged {
                        patch,
                        under: submission,
                    }),
                    (None, _) => None,
                };
                if let Some(at) = bridged
                    && let Some(rect) = self.patches[at].shown
                {
                    crate::trace::mark("Q", format_args!("box={},{},{},{} bridge", rect.0, rect.1, rect.2, rect.3));
                }
            } else {
                msg_void_id(command, self.stack.sels.present_drawable, drawable);
                msg_void(command, self.stack.sels.commit);
            }
            self.slots[index].command = msg_id(command, self.stack.sels.retain);
            self.slots[index].submitted_uploads(&mut self.ground, &self.atlas);
            self.drawables.presented(drawable);
            self.drawables.sent(msg_id(drawable, self.stack.sels.texture), submission);
            // a new base: what the patches hold was measured against the
            // old one
            for patch in &mut self.patches {
                patch.held = None;
                #[cfg(target_os = "macos")]
                { patch.software_scene = None; }
            }
            self.previous = None;
            let kept = (Rc::new(display.clone()), physical, scale, canvas);
            self.base = Some(kept.clone());
            self.base_submission = Some(submission);
            self.base_walk = self.atlas.walk;
            self.retained = Some(kept);
            objc_autoreleasePoolPop(pool);
        }
    }

    /// Paints, from the frame just encoded whole into slot `index`, the
    /// box of the patch that shows and the `rows` the scroll bands cover,
    /// or the whole window where the app asked for it, for a patch to
    /// stay up over both as the bridge: the patch that
    /// shows, or a spare one. `None` when nothing shows, no canvas is
    /// free, the window changed size or scale since the base (the box
    /// stands where the old window put it), or the frame reads what a
    /// box cannot paint alone — glass reads the whole scene, a world its
    /// targets — and the layers step aside as they always did. The
    /// command is encoded, not committed.
    unsafe fn paint_bridge(
        &mut self,
        index: usize,
        canvas: Color,
        (sprite_offset, glass_offset): (usize, usize),
        textures: &[Id],
        rows: Option<DamageRect>,
    ) -> Option<Bridge> {
        unsafe {
            // the frame's own size and scale, set before it walked
            let (physical, scale) = (self.physical, self.scale);
            // iOS paints a patch into a drawable, which lands as late as
            // the frame's own: a bridge there would cover nothing
            if cfg!(not(target_os = "macos"))
                || !self.base.as_ref().is_some_and(|(_, at, by, _)| *at == physical && *by == scale)
                || self.batches.runs.iter().any(|run| matches!(run.kind, RunKind::Glass | RunKind::World(_)))
            {
                return None;
            }
            let shown = self.patches.iter().position(|patch| patch.shown.is_some());
            let boxed = match (shown.and_then(|at| self.patches[at].shown), rows) {
                (Some(patch), Some(rows)) => span(patch, rows),
                (Some(only), None) | (None, Some(only)) => only,
                (None, None) => return None,
            };
            // the drawable can land a refresh after the transaction that shows the bridge, and
            // a box of the new frame over the old drawable shows two frames at once
            let rect = if self.whole_bridges { (0, 0, physical.0 as i64, physical.1 as i64) } else { boxed };
            let patch = match shown {
                Some(at) => at,
                None => self.spare_patch(scale)?,
            };
            let size = ((rect.2 - rect.0) as usize, (rect.3 - rect.1) as usize);
            let easel = self.patches[patch].easel(&self.stack, size, scale)?;
            let encoded = self.stack.encode_frame(EncodeFrame {
                target: easel.texture(),
                present_to: null_mut(),
                canvas,
                viewport: (size.0 as f32, size.1 as f32),
                origin: (rect.0 as f32, rect.1 as f32),
                instances: self.slots[index].buffer,
                sprite_offset,
                glass_offset,
                turned_offset: turned_offset(glass_offset, &self.batches),
                runs: &self.batches.runs,
                rounds: &self.batches.rounds,
                atlas_texture: self.ground.shared,
                textures,
                pyramid: None,
                part: None,
                staging: self.ground.staging_buffer(),
                // the frame's own command copies them, ahead on the queue
                live_copies: &[],
                worlds: world::FramePass::default(),
            });
            (!encoded.command.is_null()).then_some(Bridge { patch, rect, easel, command: encoded.command })
        }
    }

    /// A hidden Metal patch to show, made if there is none.
    unsafe fn spare_patch(&mut self, scale: usize) -> Option<usize> {
        if let Some(at) = self.patches.iter().position(|patch| patch.kind == PatchKind::Metal && patch.shown.is_none()) {
            return Some(at);
        }
        let fresh = unsafe { Patch::new(&self.stack, self.layer, scale, PatchKind::Metal) }?;
        self.patches.push(fresh);
        Some(self.patches.len() - 1)
    }

    /// Takes the bridge down once the whole frame under it has landed:
    /// from then on the window's own layer shows the same pixels.
    unsafe fn retire_bridge(&mut self) {
        unsafe {
            let Some(bridged) = self.bridge.as_ref() else { return };
            if !self.presentations.contains(bridged.under) {
                return;
            }
            let at = bridged.patch;
            self.bridge = None;
            let transaction = class("CATransaction");
            msg_void(transaction, sel("begin"));
            self.patches[at].hide();
            // a canvas the size of the window is no patch's to keep
            #[cfg(target_os = "macos")]
            if self.whole_bridges {
                msg_void_id(self.patches[at].layer, sel("setContents:"), null_mut());
                self.patches[at].canvases.clear();
            }
            msg_void(transaction, sel("commit"));
        }
    }

    /// The frame a shown patch holds — what the screen shows over the base.
    fn patch_on_screen(&self) -> Option<Rc<DisplayList>> {
        self.patches
            .iter()
            .find(|patch| patch.shown.is_some())
            .and_then(|patch| patch.held.as_ref().map(|(held, _)| held.clone()))
    }

    /// The plan for `display` against the frame the window's layer
    /// shows: the same frame, a box small enough for a patch, or the
    /// whole window. No base yet, or a base of another size, scale or
    /// colour, is the whole window.
    fn plan(
        &mut self,
        display: &DisplayList,
        physical: (usize, usize),
        scale: usize,
        canvas: Color,
        text: &dyn TextEngine,
    ) -> Plan {
        let Some((base, base_physical, base_scale, base_canvas)) = &self.base else {
            return Plan::Whole;
        };
        if !self.base_landed()
            || *base_physical != physical
            || *base_scale != scale
            || *base_canvas != canvas
        {
            return Plan::Whole;
        }
        match list_damage(
            base.as_slice(),
            display.as_slice(),
            scale,
            physical,
            PATCH_COMMANDS,
            &self.boxes,
            text,
        ) {
            ListDamage::Same => Plan::Same,
            ListDamage::Whole => Plan::Whole,
            // a patch is an opaque layer over the frame
            ListDamage::Rect(_) if self.translucent => Plan::Whole,
            ListDamage::Rect(damage) => patch_box(damage, physical).map_or(Plan::Whole, Plan::Patch),
        }
    }

    fn base_landed(&self) -> bool {
        self.base_submission.is_some_and(|submission| self.presentations.contains(submission))
    }

    /// Keep at most two patches per strategy: one on screen and one
    /// retained for a returning frame. Both strategies share the same
    /// base and visibility rules; a whole frame invalidates every patch.
    unsafe fn patch_target(&mut self, held: &DisplayList, scale: usize, kind: PatchKind) -> Option<usize> {
        let on_screen = self.patches.iter().position(|patch| patch.kind == kind && patch.shown.is_some());
        let came_back = self.previous.as_ref().is_some_and(|previous| previous.as_slice() == held.as_slice());
        let beside = self.patches.iter().position(|patch| patch.kind == kind && patch.shown.is_none());
        match (on_screen, came_back, beside) {
            (Some(shown), false, _) => Some(shown),
            (Some(_), true, Some(free)) | (None, _, Some(free)) => Some(free),
            _ => {
                let fresh = unsafe { Patch::new(&self.stack, self.layer, scale, kind) }?;
                self.patches.push(fresh);
                Some(self.patches.len() - 1)
            }
        }
    }

    #[cfg(target_os = "macos")]
    unsafe fn present_software_patch(
        &mut self,
        scene: software_patch::Scene,
        display: &DisplayList,
        physical: (usize, usize),
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
    ) -> bool {
        unsafe {
            let rect = scene.bounds();
            let scale = scene.scale();
            let canvas = scene.canvas();
            if let Some(same) = self.patches.iter().position(|patch| {
                patch.shown == Some(rect) && patch.held.is_some()
                    && patch.software_scene.as_ref().is_some_and(|held| held.matches(&scene))
            }) {
                // Logical geometry changed, but no physical pixel did. Keep
                // the visible surface untouched and advance the frame witness.
                self.changed = false;
                self.previous = self.patch_on_screen();
                let held = Rc::new(display.clone());
                self.patches[same].held = Some((held.clone(), rect));
                self.retained = Some((held, physical, scale, canvas));
                crate::trace::mark("Q", format_args!("box={},{},{},{} unchanged", rect.0, rect.1, rect.2, rect.3));
                return true;
            }
            let bitmap = scene.raster(text, images);
            let Some(target) = self.patch_target(display, scale, PatchKind::Software) else { return false; };
            let Some(surface) = self.patches[target].software.prepare(&bitmap) else { return false; };
            self.previous = self.patch_on_screen();
            let held = Rc::new(display.clone());
            let transaction = class("CATransaction");
            msg_void(transaction, sel("begin"));
            for (index, patch) in self.patches.iter_mut().enumerate() {
                if index == target {
                    msg_void_f64(patch.layer, sel("setContentsScale:"), scale as f64);
                    msg_void_rect(patch.layer, sel("setFrame:"), Patch::frame(rect, physical, scale));
                    msg_void_id(patch.layer, sel("setContents:"), surface);
                    msg_void_bool(patch.layer, sel("setHidden:"), 0);
                    patch.scale = scale;
                    patch.size = (bitmap.width(), bitmap.height());
                    patch.shown = Some(rect);
                    patch.held = Some((held.clone(), rect));
                } else {
                    patch.hide();
                }
            }
            msg_void(transaction, sel("commit"));
            self.bridge = None;
            self.patches[target].software_scene = Some(scene);
            self.retained = Some((held, physical, scale, canvas));
            crate::trace::mark("Q", format_args!("box={},{},{},{} software", rect.0, rect.1, rect.2, rect.3));
            true
        }
    }

    /// Presents `rect` of the frame just walked into slot `index`
    /// through the patch layer, which the window's own layer keeps
    /// showing the base under. The patch's pixels and its new geometry —
    /// moved, resized or shown from hiding — commit in one transaction.
    /// False when no patch layer or canvas can be had — the caller
    /// paints whole.
    unsafe fn present_patch(
        &mut self,
        index: usize,
        rect: DamageRect,
        canvas: Color,
        physical: (usize, usize),
        scale: usize,
        held: &Rc<DisplayList>,
    ) -> bool {
        unsafe {
            let Some(target) = self.patch_target(held, scale, PatchKind::Metal) else {
                return false;
            };
            let size = ((rect.2 - rect.0) as usize, (rect.3 - rect.1) as usize);
            let Some(easel) = self.patches[target].easel(&self.stack, size, scale) else {
                return false;
            };
            self.previous = self.patch_on_screen();
            let (sprite_offset, glass_offset) = upload_frame(
                &mut self.slots[index],
                self.stack.device,
                &self.stack.sels,
                &self.batches,
            );
            self.resting = false;
            self.slots[index].native = self.ground.native.values().cloned().collect();
            let worlds = self.ground.prepare_worlds(&self.batches);
            let textures = self.ground.bound(&self.batches.textures);
            let encoded = self.stack.encode_frame(EncodeFrame {
                target: easel.texture(),
                present_to: null_mut(),
                canvas,
                viewport: (size.0 as f32, size.1 as f32),
                origin: (rect.0 as f32, rect.1 as f32),
                instances: self.slots[index].buffer,
                sprite_offset,
                glass_offset,
                turned_offset: turned_offset(glass_offset, &self.batches),
                runs: &self.batches.runs,
                rounds: &self.batches.rounds,
                atlas_texture: self.ground.shared,
                textures: &textures,
                pyramid: None,
                part: None,
                staging: self.ground.staging_buffer(),
                live_copies: &self.ground.pending,
                worlds,
            });
            let command = encoded.command;
            if command.is_null() {
                return false;
            }
            // the jobs are on the GPU: their targets hold what they draw
            #[cfg(feature = "3d")]
            self.atlas.worlds.drawn();
            msg_void(command, self.stack.sels.commit);
            msg_void(command, easel.wait(&self.stack.sels));
            let (before, rest) = self.patches.split_at_mut(target);
            let (patch, after) = rest.split_first_mut().expect("the target patch");
            let moves = patch.shown != Some(rect);
            let transaction = class("CATransaction");
            msg_void(transaction, sel("begin"));
            if moves {
                msg_void_rect(patch.layer, sel("setFrame:"), Patch::frame(rect, physical, scale));
                msg_void_bool(patch.layer, sel("setHidden:"), 0);
                patch.shown = Some(rect);
            }
            patch.hang(easel);
            // the other patch steps aside in the same transaction, and
            // keeps what it holds
            for other in before.iter_mut().chain(after.iter_mut()) {
                other.hide();
            }
            msg_void(transaction, sel("commit"));
            self.bridge = None;
            patch.held = Some((held.clone(), rect));
            self.slots[index].command = msg_id(command, self.stack.sels.retain);
            self.slots[index].submitted_uploads(&mut self.ground, &self.atlas);
            crate::trace::mark(
                "Q",
                format_args!(
                    "box={},{},{},{}{}",
                    rect.0,
                    rect.1,
                    rect.2,
                    rect.3,
                    if moves { " moved" } else { "" }
                ),
            );
            true
        }
    }
}

impl MetalPresenter {
    /// Builds a presenter over a `CAMetalLayer` the shell already holds
    /// — the layer the Mac grafts with `setLayer:`, the view's own
    /// `+layerClass` layer on iOS. Configures the layer for the road
    /// (device, format, opaque, framebuffer-only, three drawables, a
    /// blocking `nextDrawable`, the scale) and kills its implicit
    /// actions. Answers `None` when the GPU road is refused
    /// (`BUNNY_PRESENT=cpu`) or cannot come up, and touches the layer
    /// only on `Some`.
    ///
    /// The default is the GPU. `BUNNY_PRESENT=cpu` forces the CPU raster
    /// forever; any failure to come up (no device, a shader that does
    /// not compile) prints one line and the shell falls back — a window
    /// never fails to open because of Metal.
    pub fn attach(layer: Id, scale: f64) -> Option<MetalPresenter> {
        MetalPresenter::attach_with(layer, scale, false)
    }

    /// [`MetalPresenter::attach`], for a layer the system composites by
    /// its own alpha when `translucent` is true: a window whose
    /// background is not opaque. The layer is then not opaque, its frames
    /// clear to the premultiplied canvas, and the alpha the scene leaves
    /// reaches the compositor.
    pub(crate) fn attach_with(layer: Id, scale: f64, translucent: bool) -> Option<MetalPresenter> {
        if std::env::var("BUNNY_PRESENT").ok().as_deref() == Some("cpu") {
            return None;
        }
        if layer.is_null() {
            return None;
        }
        let stack = MetalStack::create(PIXEL_FORMAT_BGRA8)?;
        unsafe {
            let scale = scale.round().max(1.0);
            msg_void_id(layer, sel("setDevice:"), stack.device);
            msg_void_u64(layer, sel("setPixelFormat:"), PIXEL_FORMAT_BGRA8);
            #[cfg(target_os = "macos")]
            if crate::layers::window_colors() == crate::layers::WindowColors::Display {
                let space = crate::ffi::CGDisplayCopyColorSpace(crate::ffi::CGMainDisplayID());
                if !space.is_null() {
                    msg_void_id(layer, sel("setColorspace:"), space);
                    crate::ffi::CFRelease(space);
                }
            }
            msg_void_bool(layer, sel("setOpaque:"), i8::from(!translucent));
            msg_void_bool(layer, sel("setFramebufferOnly:"), 1);
            msg_void_u64(layer, sel("setMaximumDrawableCount:"), 3);
            // nextDrawable BLOCKS instead of returning nil — the natural
            // frame pacing for an event-driven present
            msg_void_bool(layer, sel("setAllowsNextDrawableTimeout:"), 0);
            msg_void_f64(layer, sel("setContentsScale:"), scale);
            // the layer is OURS, so the platform never disables CA's
            // implicit actions on it — and an abrupt resize step would
            // crossfade the old drawable over the new for a quarter
            // second, the whole window double-exposed (no native window
            // does this)
            kill_layer_actions(layer);
        }
        let (device, format) = (stack.device, stack.format);
        let mut ground = MetalGround::new(device, format);
        ground.yuv = !stack.yuv_pipeline.is_null();
        Some(MetalPresenter {
            observation: None,
            stack,
            layer,
            translucent,
            physical: (0, 0),
            scale: 0,
            slots: std::array::from_fn(|_| FrameSlot::empty()),
            cursor: 0,
            ground,
            atlas: RunAtlas::new(),
            batches: FrameBatches::default(),
            retained: None,
            base: None,
            base_submission: None,
            base_walk: 0,
            presentations: landing::Presentations::default(),
            patches: Vec::new(),
            #[cfg(target_os = "macos")]
            scroll_bands: scroll_bands::Presenter::default(),
            #[cfg(target_os = "macos")]
            whole_bridges: crate::layers::whole_bridges(),
            #[cfg(not(target_os = "macos"))]
            whole_bridges: false,
            previous: None,
            bridge: None,
            boxes: MeasureCache::default(),
            drawables: Drawables::default(),
            resting: false,
            transactional: false,
            changed: false,
            gpu_ms: 0.0,
            glass: None,
            part: None,
            drawable_wait_ms: 0.0,
        })
    }

    /// How long the last present waited for a drawable, in milliseconds —
    /// zero for a frame that was skipped.
    ///
    /// A layer holds three drawables: one on the glass, two that wait for
    /// their refresh. A frame that misses its refresh takes the next one,
    /// which the frame after it wanted; from there every present finds all
    /// three taken and waits for the display to free one — most of a beat,
    /// inside the handler, and every frame shown is a refresh older than it
    /// had to be. One frame a beat never drains that line. A shell reads
    /// this after a present and holds ONE beat when the wait says the line
    /// is full (`FramePacer::congested`): the line drains and stays short.
    /// Diagnostics: what the text atlas holds — the run tiles, the
    /// image tiles, the dedicated textures, the live feeds, and the
    /// atlas's side in texels. A tape prints it beside the engine's own
    /// counts, so a tile population that only grows is named.
    pub fn atlas_counts(&self) -> AtlasCounts {
        AtlasCounts {
            runs: self.atlas.entries.values().map(Vec::len).sum(),
            images: self.atlas.images.len(),
            dedicated: self.atlas.dedicated.len(),
            live: self.atlas.live.len(),
            size: self.atlas.size,
        }
    }

    pub fn changed(&self) -> bool {
        self.changed
    }

    /// The GPU time of the last frame known to have completed, in
    /// milliseconds.
    pub fn gpu_ms(&self) -> f64 {
        self.gpu_ms
    }

    pub fn drawable_wait_ms(&self) -> f64 {
        self.drawable_wait_ms
    }

    /// The colour a frame clears to: the canvas, or the canvas
    /// premultiplied on a translucent layer — the ground the raster
    /// starts a translucent bitmap from.
    fn ground_color(&self, canvas: Color) -> Color {
        if self.translucent { bunny_ui::raster::premultiply(canvas) } else { canvas }
    }

    /// The ground a knockout returns a shape to — what the walk is told.
    /// A translucent layer has none of its own.
    fn floor(&self, canvas: Color) -> Option<Color> {
        if self.translucent { None } else { bunny_ui::raster::solid_floor(canvas) }
    }

    /// The anti-flash frame: one clear at the size the surface will
    /// show, BEFORE it shows. A virgin `CAMetalLayer` flashes black on
    /// its first appearance otherwise.
    pub fn prime(&mut self, width: f64, height: f64, scale: usize) {
        self.present(
            &DisplayList::default(),
            Size { width, height },
            scale,
            bunny_ui::theme::canvas(),
            &bunny_ui::text_engine::PixelFont,
            &bunny_ui::image_engine::RawImages::default(),
            false,
        );
    }
}

// MARK: - Offscreen target (parity tests and the bench)

/// A windowless render target: same stack, same shaders, RGBA byte order
/// so `read_rgba` lines up with the CPU mirror byte for byte. This is the
/// harness surface — the parity tests and the benchmark present here.
pub struct OffscreenGpu {
    stack: MetalStack,
    target: Id,
    /// The blur pyramid, made on the first frame that carries glass.
    glass: Option<GlassTextures>,
    /// Glass as a window has it, and whether this GPU draws it so.
    part: Option<GlassPart>,
    parted: bool,
    width: usize,
    height: usize,
    slots: [FrameSlot; 3],
    cursor: usize,
    ground: MetalGround,
    atlas: RunAtlas,
    batches: FrameBatches,
    /// The target stands for a translucent window: it clears to the
    /// premultiplied canvas, and what it reads back is premultiplied.
    translucent: bool,
    /// The window pixel the target's corner stands for.
    origin: (usize, usize),
    /// What the page backdrops of the last frame read and laid.
    #[cfg(feature = "web-renderer")]
    web: bunny_ui::render::web::backdrop::Resolved,
}

impl Drop for OffscreenGpu {
    fn drop(&mut self) {
        self.drain();
        if !self.target.is_null() {
            unsafe { msg_void(self.target, self.stack.sels.release) };
        }
    }
}

impl OffscreenGpu {
    /// A GPU that draws boxes of a target of `width`×`height` device pixels
    /// ([`OffscreenGpu::patch_rgba`]) without holding the target itself:
    /// how a window reads what lies under a page's backdrop, and how a
    /// picture taller than a texture may be is read in parts.
    pub fn reader(width: usize, height: usize, translucent: bool) -> Option<OffscreenGpu> {
        let mut gpu = OffscreenGpu::new(1, 1)?;
        gpu.width = width;
        gpu.height = height;
        gpu.translucent = translucent;
        Some(gpu)
    }

    /// Makes a target of `width`×`height` device pixels. `None` when
    /// there is no Metal device or the shaders do not compile.
    pub fn new(width: usize, height: usize) -> Option<OffscreenGpu> {
        OffscreenGpu::with_format(width, height, PIXEL_FORMAT_RGBA8)
    }

    /// [`OffscreenGpu::new`] drawing in `format`.
    fn with_format(width: usize, height: usize, format: u64) -> Option<OffscreenGpu> {
        if width == 0 || height == 0 {
            return None;
        }
        let stack = MetalStack::create(format)?;
        unsafe {
            let target = readable_target(stack.device, format, width, height)?;
            let (device, format) = (stack.device, stack.format);
            let mut ground = MetalGround::new(device, format);
            ground.yuv = !stack.yuv_pipeline.is_null();
            // the harness reads its worlds back
            #[cfg(feature = "3d")]
            {
                ground.world.readable = true;
            }
            Some(OffscreenGpu {
                stack,
                target,
                glass: None,
                part: None,
                parted: false,
                width,
                height,
                slots: std::array::from_fn(|_| FrameSlot::empty()),
                cursor: 0,
                ground,
                atlas: RunAtlas::new(),
                batches: FrameBatches::default(),
                translucent: false,
                origin: (0, 0),
                #[cfg(feature = "web-renderer")]
                web: bunny_ui::render::web::backdrop::Resolved::default(),
            })
        }
    }

    /// The same target, standing for a window the system composites by
    /// its own alpha: it clears to the premultiplied canvas, as
    /// the window presenter does for a translucent layer, and
    /// [`OffscreenGpu::read_rgba`] answers premultiplied bytes — what
    /// `rasterize_translucent` paints.
    #[must_use]
    pub fn translucent(mut self) -> OffscreenGpu {
        self.translucent = true;
        self
    }

    /// Walks the frame into the batches, resetting the atlas on overflow
    /// as the window does.
    fn walk(
        &mut self,
        display: &DisplayList,
        scale: usize,
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
        floor: Option<Color>,
    ) {
        self.ground.clear_native();
        for attempt in 0..4 {
            match build_frame(
                &mut self.ground,
                display,
                scale,
                (self.width, self.height),
                text,
                images,
                &mut self.atlas,
                &mut self.batches,
                floor,
            ) {
                Ok(()) => break,
                Err(AtlasFull) => {
                    if attempt == 3 {
                        eprintln!("bunny_ui metal: atlas overflow survived three resets");
                        break;
                    }
                    self.drain();
                    self.atlas.reset(&mut self.ground, true);
                }
            }
        }
    }

    fn drain(&mut self) {
        unsafe {
            for slot in &mut self.slots {
                if !slot.command.is_null() {
                    msg_void(slot.command, self.stack.sels.wait_completed);
                    slot.settle_uploads(
                        msg_u64(slot.command, self.stack.sels.status),
                        &mut self.atlas,
                    );
                    msg_void(slot.command, self.stack.sels.release);
                    slot.command = null_mut();
                    slot.native.clear();
                }
            }
        }
    }

    /// `display` with its page backdrops put as the pictures they lay, read
    /// from this GPU's own drawing of what lies under them; `None` when it
    /// holds none.
    #[cfg(feature = "web-renderer")]
    fn resolve_web(
        &mut self,
        display: &DisplayList,
        scale: usize,
        canvas: Color,
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
    ) -> Option<DisplayList> {
        let mut kept = std::mem::take(&mut self.web);
        let size = (self.width, self.height);
        let resolved = bunny_ui::render::web::backdrop::resolve(display, scale, size, &mut kept, |list, window| {
            let (x0, y0, x1, y1) = window;
            let rect = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
            self.patch_rgba(list, scale, canvas, text, images, rect)
        });
        self.web = kept;
        resolved
    }

    /// Makes this GPU stand for a window of `size` device pixels, with its
    /// whole target only when `whole`.
    #[cfg(target_os = "macos")]
    fn fit(&mut self, size: (usize, usize), whole: bool) -> bool {
        if (self.width, self.height) != size {
            self.drain();
            self.glass = None;
            (self.width, self.height) = size;
        }
        let held = unsafe {
            (msg_u64(self.target, sel("width")) as usize, msg_u64(self.target, sel("height")) as usize)
        };
        if whole && held != size {
            self.drain();
            let Some(target) = (unsafe { readable_target(self.stack.device, self.stack.format, size.0, size.1) })
            else {
                return false;
            };
            unsafe { msg_void(self.target, self.stack.sels.release) };
            self.target = target;
        }
        true
    }

    fn present_inner(
        &mut self,
        display: &DisplayList,
        scale: usize,
        canvas: Color,
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
        wait: bool,
    ) {
        #[cfg(feature = "web-renderer")]
        let resolved = self.resolve_web(display, scale, canvas, text, images);
        #[cfg(feature = "web-renderer")]
        let display = resolved.as_ref().unwrap_or(display);
        unsafe {
            let pool = objc_autoreleasePoolPush();
            // the slot first, as the window does: the feeds stage into it
            poll_uploads(&mut self.slots, &mut self.atlas, &self.stack.sels);
            let index = acquire_slot(
                &mut self.slots,
                &mut self.cursor,
                &self.stack.sels,
                &mut self.atlas,
            )
            .index;
            self.ground.begin_slot(index, &self.slots, &mut self.atlas);
            let floor =
                if self.translucent { None } else { bunny_ui::raster::solid_floor(canvas) };
            self.walk(display, scale, text, images, floor);
            let (sprite_offset, glass_offset) = upload_frame(
                &mut self.slots[index],
                self.stack.device,
                &self.stack.sels,
                &self.batches,
            );
            // the harness target is READABLE, so the panes read it
            // where it lies: no scene texture, no copy at the end
            let floor = if self.translucent { bunny_ui::raster::premultiply(canvas) } else { canvas };
            let part = if self.parted && !self.batches.glass.is_empty() {
                let size = (self.width, self.height);
                GlassPart::plan(&mut self.part, &self.stack, &self.ground, &self.batches, size, floor)
            } else {
                None
            };
            if part.is_none() && !self.batches.glass.is_empty() && self.glass.is_none() {
                self.glass = GlassTextures::new(
                    self.stack.device,
                    (self.width, self.height),
                    self.stack.format,
                    false,
                );
            }
            let pyramid = (!self.batches.glass.is_empty()).then_some(()).and(self.glass.as_ref());
            self.slots[index].native = self.ground.native.values().cloned().collect();
            let worlds = self.ground.prepare_worlds(&self.batches);
            let textures = self.ground.bound(&self.batches.textures);
            let encoded = self.stack.encode_frame(EncodeFrame {
                target: self.target,
                present_to: null_mut(),
                canvas: floor,
                viewport: (self.width as f32, self.height as f32),
                origin: (self.origin.0 as f32, self.origin.1 as f32),
                instances: self.slots[index].buffer,
                sprite_offset,
                glass_offset,
                turned_offset: turned_offset(glass_offset, &self.batches),
                runs: &self.batches.runs,
                rounds: &self.batches.rounds,
                atlas_texture: self.ground.shared,
                textures: &textures,
                pyramid,
                part,
                staging: self.ground.staging_buffer(),
                live_copies: &self.ground.pending,
                worlds,
            });
            let command = encoded.command;
            if command.is_null() {
                objc_autoreleasePoolPop(pool);
                return;
            }
            // the jobs are on the GPU: their targets hold what they draw
            #[cfg(feature = "3d")]
            self.atlas.worlds.drawn();
            msg_void(command, self.stack.sels.commit);
            self.slots[index].command = msg_id(command, self.stack.sels.retain);
            self.slots[index].submitted_uploads(&mut self.ground, &self.atlas);
            if wait {
                msg_void(command, self.stack.sels.wait_completed);
            }
            objc_autoreleasePoolPop(pool);
        }
    }

    /// Renders and WAITS — determinism for tests and honest numbers for
    /// the bench (walk + upload + encode + commit + GPU time, nothing
    /// hidden).
    pub fn present_wait(
        &mut self,
        display: &DisplayList,
        scale: usize,
        canvas: Color,
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
    ) {
        self.present_inner(display, scale, canvas, text, images, true);
    }

    /// Renders and RETURNS after the commit — the CPU-side cost of a
    /// production present (a window commits and moves on; the ring keeps
    /// the in-flight frames safe).
    pub fn present_nowait(
        &mut self,
        display: &DisplayList,
        scale: usize,
        canvas: Color,
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
    ) {
        self.present_inner(display, scale, canvas, text, images, false);
    }

    /// The atlas footprint — how many cached runs, images and dedicated
    /// textures, and how deep the shelves go. The warm-frame tests pin
    /// upload reuse with it.
    #[cfg(test)]
    fn atlas_footprint(&self) -> (usize, u32) {
        self.atlas.footprint()
    }

    /// The rendered bytes, R,G,B,A per pixel — the same order as the
    /// Surface mirror, so parity compares are `==` over slices.
    pub fn read_rgba(&self) -> Vec<u8> {
        unsafe { read_target(self.target, self.width, self.height, &self.stack.sels) }
    }

    /// Renders the box `rect` (physical, top-left: x0, y0, x1, y1) of
    /// `display` into a target of the box's own size — the patch a
    /// window presents over its last whole frame — and returns its RGBA
    /// bytes, row by row.
    ///
    /// Returns an empty vector if a command or upload encoder is unavailable;
    /// pending feed generations retry on the next render.
    pub fn patch_rgba(
        &mut self,
        display: &DisplayList,
        scale: usize,
        canvas: Color,
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
        rect: (usize, usize, usize, usize),
    ) -> Vec<u8> {
        let (width, height) = (rect.2 - rect.0, rect.3 - rect.1);
        let format = self.stack.format;
        let target = unsafe { readable_target(self.stack.device, format, width, height) }.expect("a patch target");
        let drawn = self.patch_onto(display, scale, canvas, text, images, rect, target);
        let mut bytes =
            if drawn { unsafe { read_target(target, width, height, &self.stack.sels) } } else { Vec::new() };
        unsafe { msg_void(target, self.stack.sels.release) };
        if format == PIXEL_FORMAT_BGRA8 {
            for pixel in bytes.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
        }
        bytes
    }

    /// Renders the box `rect` of `display` into `target`, a texture of the
    /// box's size in this GPU's format, and waits for it; false when a
    /// command or upload encoder is unavailable.
    #[allow(clippy::too_many_arguments, reason = "the presenter's boundary")]
    fn patch_onto(
        &mut self,
        display: &DisplayList,
        scale: usize,
        canvas: Color,
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
        rect: (usize, usize, usize, usize),
        target: Id,
    ) -> bool {
        let (width, height) = (rect.2 - rect.0, rect.3 - rect.1);
        unsafe {
            let pool = objc_autoreleasePoolPush();
            poll_uploads(&mut self.slots, &mut self.atlas, &self.stack.sels);
            let index = acquire_slot(
                &mut self.slots,
                &mut self.cursor,
                &self.stack.sels,
                &mut self.atlas,
            )
            .index;
            self.ground.begin_slot(index, &self.slots, &mut self.atlas);
            let floor =
                if self.translucent { None } else { bunny_ui::raster::solid_floor(canvas) };
            self.walk(display, scale, text, images, floor);
            let (sprite_offset, glass_offset) = upload_frame(
                &mut self.slots[index],
                self.stack.device,
                &self.stack.sels,
                &self.batches,
            );
            self.slots[index].native = self.ground.native.values().cloned().collect();
            let worlds = self.ground.prepare_worlds(&self.batches);
            let textures = self.ground.bound(&self.batches.textures);
            let encoded = self.stack.encode_frame(EncodeFrame {
                target,
                present_to: null_mut(),
                canvas,
                viewport: (width as f32, height as f32),
                origin: (rect.0 as f32, rect.1 as f32),
                instances: self.slots[index].buffer,
                sprite_offset,
                glass_offset,
                turned_offset: turned_offset(glass_offset, &self.batches),
                runs: &self.batches.runs,
                rounds: &self.batches.rounds,
                atlas_texture: self.ground.shared,
                textures: &textures,
                pyramid: None,
                part: None,
                staging: self.ground.staging_buffer(),
                live_copies: &self.ground.pending,
                worlds,
            });
            let command = encoded.command;
            if command.is_null() {
                objc_autoreleasePoolPop(pool);
                return false;
            }
            // the jobs are on the GPU: their targets hold what they draw
            #[cfg(feature = "3d")]
            self.atlas.worlds.drawn();
            msg_void(command, self.stack.sels.commit);
            msg_void(command, self.stack.sels.wait_completed);
            self.slots[index].command = msg_id(command, self.stack.sels.retain);
            self.slots[index].submitted_uploads(&mut self.ground, &self.atlas);
            objc_autoreleasePoolPop(pool);
            true
        }
    }
}

#[cfg(feature = "3d")]
impl OffscreenGpu {
    /// Draws one world frame by the world pass alone, into a target of
    /// the frame's own size and samples, and returns what it holds:
    /// premultiplied, sRGB-encoded RGBA8, the top row first — what
    /// `bunny_ui::world::soft::draw` returns for the same frame. The
    /// parity tests hold the two together. `None` when the world pass
    /// cannot stand on this device.
    pub fn world_rgba(&mut self, frame: &Rc<bunny_ui::world::WorldFrame>) -> Option<Vec<u8>> {
        self.world_rgba_with(frame, &bunny_ui::image_engine::RawImages::default())
    }

    /// [`OffscreenGpu::world_rgba`] with textures, decoded by `images`.
    pub fn world_rgba_with(&mut self, frame: &Rc<bunny_ui::world::WorldFrame>, images: &dyn ImageEngine) -> Option<Vec<u8>> {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let job = self.run_world_job(|world| world::single_job(world, frame, images));
            let bytes = job.as_ref().and_then(|job| world::read_target(&self.ground.world, job.target, &self.stack.sels));
            if let Some(job) = job {
                job.give_back(&mut self.ground.world);
            }
            objc_autoreleasePoolPop(pool);
            bytes
        }
    }

    /// `before` drawn whole, then `after` over it as a box draws its next
    /// frame — slid by `shift`, then `rects` drawn again
    /// ([`bunny_ui::gpu::world::WorldJob::over`]) — read back: what `after`
    /// drawn whole gives, when the redraw is right.
    pub fn world_over_rgba(
        &mut self,
        before: &Rc<bunny_ui::world::WorldFrame>,
        after: &Rc<bunny_ui::world::WorldFrame>,
        shift: [i32; 2],
        rects: &[[u32; 4]],
    ) -> Option<Vec<u8>> {
        let images = bunny_ui::image_engine::RawImages::default();
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let under = self.run_world_job(|world| world::single_job(world, before, &images));
            let over = under.as_ref().and_then(|under| self.run_world_job(|world| world::over_job(world, under, after, &images, shift, rects.to_vec())));
            let bytes = over.as_ref().and_then(|over| world::read_target(&self.ground.world, over.target, &self.stack.sels));
            if let Some(over) = over {
                over.give_back_over(&mut self.ground.world);
            }
            if let Some(under) = under {
                under.give_back(&mut self.ground.world);
            }
            objc_autoreleasePoolPop(pool);
            bytes
        }
    }

    /// One world job, made by `make` in a slot of its own, drawn and waited
    /// for.
    unsafe fn run_world_job(&mut self, make: impl FnOnce(&mut world::MetalWorld) -> Option<bunny_ui::gpu::world::WorldJob>) -> Option<bunny_ui::gpu::world::WorldJob> {
        unsafe {
            poll_uploads(&mut self.slots, &mut self.atlas, &self.stack.sels);
            let index = acquire_slot(
                &mut self.slots,
                &mut self.cursor,
                &self.stack.sels,
                &mut self.atlas,
            )
            .index;
            self.ground.begin_slot(index, &self.slots, &mut self.atlas);
            let job = make(&mut self.ground.world)?;
            let mut batches = FrameBatches::default();
            batches.worlds.push(job.clone());
            let pass = self.ground.prepare_worlds(&batches);
            let command = msg_id(self.stack.queue, self.stack.sels.command_buffer);
            pass.encode(command, self.stack.queue, &self.stack.sels, self.stack.pass_class, self.ground.staging_buffer());
            msg_void(command, self.stack.sels.commit);
            msg_void(command, self.stack.sels.wait_completed);
            Some(job)
        }
    }

    /// The world jobs the last walk made: none when every world on screen
    /// held its picture.
    pub fn world_jobs(&self) -> usize {
        self.batches.box_worlds()
    }
}

/// A render target the CPU can read: RGBA8, shared storage (the
/// Apple-Silicon premise of the module).
unsafe fn readable_target(device: Id, format: u64, width: usize, height: usize) -> Option<Id> {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let descriptor = msg_id_u64_u64_u64_bool(
            class("MTLTextureDescriptor"),
            sel("texture2DDescriptorWithPixelFormat:width:height:mipmapped:"),
            format,
            width as u64,
            height as u64,
            0,
        );
        msg_void_u64(
            descriptor,
            sel("setUsage:"),
            TEXTURE_USAGE_RENDER_TARGET | TEXTURE_USAGE_SHADER_READ,
        );
        msg_void_u64(descriptor, sel("setStorageMode:"), STORAGE_MODE_SHARED);
        let target = msg_id_arg(device, sel("newTextureWithDescriptor:"), descriptor);
        objc_autoreleasePoolPop(pool);
        (!target.is_null()).then_some(target)
    }
}

/// A readable target's bytes, R,G,B,A per pixel, row by row.
unsafe fn read_target(target: Id, width: usize, height: usize, sels: &Sels) -> Vec<u8> {
    let mut bytes = vec![0u8; width * height * 4];
    unsafe {
        msg_void_ptr_u64_region_u64(
            target,
            sels.get_bytes,
            bytes.as_mut_ptr() as *mut c_void,
            (width * 4) as u64,
            MTLRegion {
                origin: MTLOrigin { x: 0, y: 0, z: 0 },
                size: MTLSize { width: width as u64, height: height as u64, depth: 1 },
            },
            0,
        );
    }
    bytes
}

// MARK: - Tests

#[cfg(test)]
mod tests {
    use super::*;
    use bunny_ui::prelude::*;
    use bunny_ui::raster::rasterize_with;

    fn device_present() -> bool {
        unsafe {
            let device = MTLCreateSystemDefaultDevice();
            if device.is_null() {
                eprintln!("no metal device — skipping");
                return false;
            }
            msg_void(device, sel("release"));
            true
        }
    }

    /// Renders the same scene by both backends: the GPU offscreen target
    /// and the CPU raster oracle, byte-comparable RGBA out of each.
    fn scene_bytes(
        root: &impl View,
        logical: Size,
        scale: usize,
        canvas: Color,
    ) -> (Vec<u8>, Vec<u8>) {
        let physical = (
            (logical.width.round() as usize) * scale,
            (logical.height.round() as usize) * scale,
        );
        let runtime = Runtime::new();
        let display = runtime.display_frame(root, logical);
        let cpu = rasterize_with(&display, physical.0, physical.1, scale, canvas, &PixelFont, &RawImages::default())
            .to_rgba_bytes();
        let mut gpu = OffscreenGpu::new(physical.0, physical.1).expect("offscreen gpu");
        gpu.present_wait(&display, scale, canvas, &PixelFont, &RawImages::default());
        (gpu.read_rgba(), cpu)
    }

    /// [`scene_bytes`] for a window the system composites by its own
    /// alpha: the target clears to the premultiplied canvas, the oracle
    /// is the translucent raster, and both sides hold premultiplied
    /// bytes.
    fn translucent_scene_bytes(
        root: &impl View,
        logical: Size,
        scale: usize,
        canvas: Color,
    ) -> (Vec<u8>, Vec<u8>) {
        let physical = (
            (logical.width.round() as usize) * scale,
            (logical.height.round() as usize) * scale,
        );
        let runtime = Runtime::new();
        let display = runtime.display_frame(root, logical);
        let cpu = bunny_ui::raster::rasterize_translucent(
            &display,
            physical.0,
            physical.1,
            scale,
            canvas,
            &PixelFont,
            &RawImages::default(),
        )
        .to_rgba_bytes();
        let mut gpu = OffscreenGpu::new(physical.0, physical.1).expect("offscreen gpu").translucent();
        gpu.present_wait(&display, scale, canvas, &PixelFont, &RawImages::default());
        (gpu.read_rgba(), cpu)
    }

    fn max_channel_delta(a: &[u8], b: &[u8]) -> u8 {
        a.iter().zip(b.iter()).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
    }

    /// A translucent target with nothing painted on it holds the canvas
    /// multiplied by its own alpha in every pixel — the bytes the window
    /// server shows as the canvas at that strength over what is behind
    /// the window. A straight clear would show it at full strength.
    #[test]
    fn a_translucent_target_clears_to_the_premultiplied_canvas() {
        if !device_present() {
            return;
        }
        let (gpu, cpu) = translucent_scene_bytes(
            &empty().frame(1.0, 1.0),
            Size { width: 8.0, height: 8.0 },
            1,
            Color::rgba(200, 100, 50, 128),
        );
        assert_eq!(&gpu[..4], &[100, 50, 25, 128], "the first pixel of the target");
        assert!(gpu == cpu, "an empty scene diverged (max channel delta {})", max_channel_delta(&gpu, &cpu));
    }

    /// Paint over a translucent ground adds to the ground's alpha and
    /// stays premultiplied, on the GPU as in the raster: flat fills,
    /// solid and translucent, land on the same bytes.
    #[test]
    fn flat_fills_over_a_translucent_ground_match_the_raster() {
        if !device_present() {
            return;
        }
        let root = vstack((
            empty().frame(120.0, 40.0).background_color(Color::hex(0x3B82F6)),
            empty().frame(120.0, 40.0).background_color(Color::rgba(255, 255, 255, 128)),
            empty()
                .frame(80.0, 24.0)
                .background_color(Color::rgba(24, 24, 29, 90))
                .padding_length(10.0)
                .background_color(Color::rgba(221, 225, 233, 160)),
        ));
        let (gpu, cpu) = translucent_scene_bytes(
            &root,
            Size { width: 200.0, height: 160.0 },
            2,
            Color::rgba(16, 16, 20, 153),
        );
        assert_close(&gpu, &cpu, 1, "flat fills over a translucent ground");
        assert!(
            gpu.as_chunks::<4>().0.iter().any(|pixel| pixel[3] == 153),
            "the bare ground keeps the canvas's own alpha"
        );
        assert!(
            gpu.as_chunks::<4>().0.iter().any(|pixel| pixel[3] == 255),
            "a solid fill is solid"
        );
    }

    /// One veil around `inside`: rounded, with a halo, meeting what is
    /// under it by `blend`.
    fn veil_around(
        inside: impl View<Arity = bunny_ui::view::Single>,
        blend: bunny_ui::layout::BackgroundBlend,
    ) -> impl View<Arity = bunny_ui::view::Single> {
        inside
            .padding_length(10.0)
            .background_color(Color::rgba(255, 255, 255, 110))
            .corner_radius(9.0)
            .shadow(6.0)
            .background_blend(blend)
    }

    /// Three veils, each inside the one before — the scene a background
    /// that replaces exists for.
    fn veils(blend: bunny_ui::layout::BackgroundBlend) -> impl View<Arity = bunny_ui::view::Single> {
        let core = || empty().frame(60.0, 26.0);
        let inner = veil_around(core(), blend);
        let middle = veil_around(vstack((core(), inner)), blend);
        veil_around(vstack((core(), middle)), blend).padding_length(14.0)
    }

    /// A background that replaces, over a SOLID canvas: every tier draws
    /// the knockout as a rect of the canvas, so the GPU and the raster
    /// agree as closely as they do on any rounded fill.
    #[test]
    fn backgrounds_that_replace_match_the_raster_over_a_solid_canvas() {
        if !device_present() {
            return;
        }
        use bunny_ui::layout::BackgroundBlend;
        let size = Size { width: 220.0, height: 200.0 };
        let canvas = Color::hex(0x101014);
        let (gpu, cpu) = scene_bytes(&veils(BackgroundBlend::Replace), size, 2, canvas);
        assert_close(&gpu, &cpu, 3, "veils that replace, over a solid canvas");
        // and replacing is not the picture source-over paints
        let (over, _) = scene_bytes(&veils(BackgroundBlend::Over), size, 2, canvas);
        assert!(max_channel_delta(&gpu, &over) > 40, "the innermost veil stops adding up");
    }

    /// The same over a CLEAR ground, where the knockout is the erase
    /// blend: the target keeps `1 - alpha` of itself under each shape.
    /// Every veil then reads back at its own alpha, however deep it is,
    /// where source-over reads back nearly solid at the third.
    #[test]
    fn backgrounds_that_replace_match_the_raster_over_a_clear_ground() {
        if !device_present() {
            return;
        }
        use bunny_ui::layout::BackgroundBlend;
        let size = Size { width: 220.0, height: 200.0 };
        let canvas = Color::rgba(16, 16, 20, 153);
        let (gpu, cpu) = translucent_scene_bytes(&veils(BackgroundBlend::Replace), size, 2, canvas);
        assert_close(&gpu, &cpu, 3, "veils that replace, over a clear ground");
        let deepest =
            |bytes: &[u8]| bytes.as_chunks::<4>().0.iter().map(|pixel| pixel[3]).max().unwrap_or(0);
        let at_the_veil = gpu.as_chunks::<4>().0.iter().filter(|pixel| pixel[3] == 110).count();
        // every veil reads back at its own alpha, 110, at all three depths:
        // together they are most of the picture
        assert!(at_the_veil > gpu.len() / 4 / 4, "the veils hold their own alpha: {at_the_veil} pixels");
        // and nothing is more solid than a halo over the canvas, 80 over 153
        assert!(deepest(&gpu) < 200, "no depth adds up: {}", deepest(&gpu));
        let (over, _) = translucent_scene_bytes(&veils(BackgroundBlend::Over), size, 2, canvas);
        assert!(deepest(&over) > 225, "source-over is nearly solid three veils in: {}", deepest(&over));
    }

    /// Text and a rounded shape over a translucent ground: coverage and
    /// alpha meet at the edges, where the two conventions differ most.
    #[test]
    fn soft_edges_over_a_translucent_ground_match_the_raster() {
        if !device_present() {
            return;
        }
        let root = vstack((
            text("the ground shows through").foreground_color(Color::WHITE),
            empty()
                .frame(120.0, 48.0)
                .background_color(Color::rgba(59, 130, 246, 150))
                .corner_radius(14.0)
                .shadow(8.0),
        ))
        .padding_length(16.0);
        let (gpu, cpu) = translucent_scene_bytes(
            &root,
            Size { width: 220.0, height: 140.0 },
            2,
            Color::rgba(16, 16, 20, 120),
        );
        assert_close(&gpu, &cpu, 3, "soft edges over a translucent ground");
    }

    /// The parity gate for anti-aliased scenes: every channel within
    /// `max_delta`, and at most 1% of channels beyond one step (float
    /// coverage vs the cpu's two integer roundings).
    fn assert_close(gpu: &[u8], cpu: &[u8], max_delta: u8, label: &str) {
        assert_eq!(gpu.len(), cpu.len(), "{label}: byte lengths differ");
        let mut worst = 0u8;
        let mut beyond_one = 0usize;
        for (a, b) in gpu.iter().zip(cpu.iter()) {
            let delta = a.abs_diff(*b);
            worst = worst.max(delta);
            if delta > 1 {
                beyond_one += 1;
            }
        }
        assert!(worst <= max_delta, "{label}: worst channel delta {worst} (allowed {max_delta})");
        let share = beyond_one as f64 / gpu.len() as f64;
        assert!(
            share <= 0.01,
            "{label}: {beyond_one} channels beyond one step ({:.3}% > 1%)",
            share * 100.0
        );
    }

    /// A scene for the patch tests: a panel, a rounded clip over rows
    /// and text, a pill that moves by fractions of a point, a stroke and
    /// a shadow — every pipeline that reads its pixel's position.
    fn patch_scene(word: &str, hot: bool, shift: f64) -> DisplayList {
        use bunny_ui::layout::{Corners, DrawCommand, Point, Rect};
        let rect = |x: f64, y: f64, w: f64, h: f64| Rect {
            origin: Point { x, y },
            size: Size { width: w, height: h },
        };
        let line = |x: f64, y: f64, text: &str| DrawCommand::TextLine {
            origin: Point { x, y },
            content: std::sync::Arc::from(text),
            range: (0, text.len()),
            color: Color::BLACK,
            font: bunny_ui::text_engine::FontSpec::DEFAULT,
        };
        DisplayList::from(vec![
            DrawCommand::FillRect { rect: rect(0.0, 0.0, 160.0, 100.0), color: Color::WHITE, corner_radius: Corners::ZERO },
            DrawCommand::PushClip { rect: rect(6.0, 6.0, 148.0, 80.0), corner_radius: Corners::all(10.0) },
            DrawCommand::FillRect {
                rect: rect(8.0, 10.0, 140.0, 18.0),
                color: if hot { Color::hex(0xD8DCE6) } else { Color::hex(0xEEEEF2) },
                corner_radius: Corners::all(4.0),
            },
            line(12.0, 12.0, word),
            DrawCommand::FillRect { rect: rect(8.0, 32.0, 140.0, 18.0), color: Color::hex(0xEEEEF2), corner_radius: Corners::ZERO },
            line(12.0, 34.0, "beta"),
            DrawCommand::Shadow { rect: rect(20.0, 56.0 + shift, 40.0, 12.0), radius: 4.0, color: Color::BLACK, corner_radius: Corners::all(6.0) },
            DrawCommand::FillRect { rect: rect(20.0, 56.0 + shift, 40.0, 12.0), color: Color::hex(0x3366CC), corner_radius: Corners::all(6.0) },
            DrawCommand::StrokeRect { rect: rect(70.0 + shift, 56.0, 40.0, 12.0), color: Color::BLACK, width: 1.5, corner_radius: Corners::all(3.0) },
            DrawCommand::PopClip,
            line(10.0, 88.0, "footer"),
        ])
    }

    #[test]
    fn a_patch_over_the_last_whole_frame_is_the_new_frame_byte_for_byte() {
        // the window keeps its last whole frame and lays the patch over
        // it: the two together must be the new frame, pixel for pixel —
        // for the exact damage box and for the box snapped to the grid
        if !device_present() {
            return;
        }
        let scale = 2;
        let physical = (320usize, 200usize);
        let cache = MeasureCache::default();
        let mut gpu = OffscreenGpu::new(physical.0, physical.1).expect("offscreen gpu");
        let pairs = [
            (("alpha", false, 0.0), ("alphax", false, 0.0)),
            (("alpha", false, 0.0), ("alpha", true, 0.0)),
            (("alpha", false, 0.0), ("alpha", false, 1.25)),
            (("beta", true, 0.75), ("b", false, 0.0)),
        ];
        for (from, to) in pairs {
            let old = patch_scene(from.0, from.1, from.2);
            let new = patch_scene(to.0, to.1, to.2);
            gpu.present_wait(&new, scale, Color::CANVAS, &PixelFont, &RawImages::default());
            let whole = gpu.read_rgba();
            gpu.present_wait(&old, scale, Color::CANVAS, &PixelFont, &RawImages::default());
            let base = gpu.read_rgba();
            let ListDamage::Rect(damage) =
                list_damage(old.as_slice(), new.as_slice(), scale, physical, 64, &cache, &PixelFont)
            else {
                panic!("{from:?} -> {to:?} boxes");
            };
            for rect in [damage, snap_patch(damage, physical).expect("on the window")] {
                let rect = (rect.0 as usize, rect.1 as usize, rect.2 as usize, rect.3 as usize);
                let patch = gpu.patch_rgba(&new, scale, Color::CANVAS, &PixelFont, &RawImages::default(), rect);
                let row = (rect.2 - rect.0) * 4;
                let mut composed = base.clone();
                for y in rect.1..rect.3 {
                    let at = (y * physical.0 + rect.0) * 4;
                    composed[at..at + row].copy_from_slice(&patch[(y - rect.1) * row..(y - rect.1 + 1) * row]);
                }
                if let Some(first) = composed.iter().zip(&whole).position(|(a, b)| a != b) {
                    let pixel = first / 4;
                    panic!(
                        "{from:?} -> {to:?} under {rect:?}: pixel ({}, {}) differs",
                        pixel % physical.0,
                        pixel / physical.0
                    );
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_software_patch_matches_the_whole_oracle_and_metal() {
        use bunny_ui::layout::DrawCommand;
        let text = crate::CoreTextEngine::new();
        for scale in [1, 2] {
            let display = DisplayList::from(patch_scene("alphax", true, 0.75).iter()
                .filter(|command| !matches!(command, DrawCommand::Shadow { .. }))
                .cloned().map(|command| match command {
                    DrawCommand::TextLine { origin, content, range, color, font } =>
                        DrawCommand::TextLine { origin, content, range, color, font: font.family("Menlo") },
                    other => other,
                }).collect::<Vec<_>>());
            let physical = (160 * scale, 100 * scale);
            let mut gpu = OffscreenGpu::new(physical.0, physical.1).expect("offscreen GPU");
            gpu.present_wait(&display, scale, Color::CANVAS, &text, &RawImages::default());
            let gpu = gpu.read_rgba();
            let full = rasterize_with(&display, physical.0, physical.1, scale, Color::CANVAS, &text, &RawImages::default());
            for logical in [(0, 0, 64, 64), (64, 0, 128, 64), (0, 64, 160, 100)] {
                let s = scale as i64;
                let rect = (logical.0*s, logical.1*s, logical.2*s, logical.3*s);
                let scene = software_patch::Scene::new(&display, rect, scale, Color::CANVAS, &text, &MeasureCache::default()).expect("bounded simple scene");
                let patch = scene.raster(&text, &RawImages::default());
                let mut gpu_crop = Vec::new();
                for y in rect.1..rect.3 {
                    for x in rect.0..rect.2 {
                        assert_eq!(patch.pixel((x-rect.0) as usize, (y-rect.1) as usize), full.pixel(x as usize, y as usize), "scale {scale}, pixel {x},{y}");
                        let offset = (y as usize * physical.0 + x as usize) * 4;
                        gpu_crop.extend_from_slice(&gpu[offset..offset+4]);
                    }
                }
                assert_close(&gpu_crop, &patch.to_rgba_bytes(), 2, "software patch against Metal");
            }
        }
    }

    /// A 512 × 512 window at scale 1: its ground, a small box at the top
    /// left and a large one at the bottom right, each shown or not. A
    /// shadow under each keeps its change off the software patch — these
    /// scenes are about the Metal one.
    #[cfg(target_os = "macos")]
    fn boxes_scene(small: bool, large: bool, ground: Color) -> DisplayList {
        use bunny_ui::layout::{Corners, DrawCommand, Point, Rect};
        let rect = |x: f64, y: f64, w: f64, h: f64| Rect {
            origin: Point { x, y },
            size: Size { width: w, height: h },
        };
        let mut commands = vec![DrawCommand::FillRect {
            rect: rect(0.0, 0.0, 512.0, 512.0),
            color: ground,
            corner_radius: Corners::ZERO,
        }];
        for (shows, at, color) in [
            (small, rect(40.0, 40.0, 80.0, 60.0), BOX_SMALL),
            (large, rect(280.0, 260.0, 160.0, 120.0), BOX_LARGE),
        ] {
            if shows {
                commands.push(DrawCommand::Shadow { rect: at, radius: 4.0, color: Color::BLACK, corner_radius: Corners::ZERO });
                commands.push(DrawCommand::FillRect { rect: at, color, corner_radius: Corners::ZERO });
            }
        }
        DisplayList::from(commands)
    }

    #[cfg(target_os = "macos")]
    const BOX_SMALL: Color = Color::rgb(250, 220, 40);
    #[cfg(target_os = "macos")]
    const BOX_LARGE: Color = Color::rgb(20, 40, 160);

    #[cfg(target_os = "macos")]
    fn present_boxes(presenter: &mut MetalPresenter, display: &DisplayList) {
        let size = Size { width: 512.0, height: 512.0 };
        presenter.present(display, size, 1, Color::CANVAS, &PixelFont, &RawImages::default(), false);
    }

    /// The patch on screen and its box.
    #[cfg(target_os = "macos")]
    fn shown_patch(presenter: &MetalPresenter) -> (usize, DamageRect) {
        presenter
            .patches
            .iter()
            .enumerate()
            .find_map(|(at, patch)| patch.shown.map(|rect| (at, rect)))
            .expect("a patch on screen")
    }

    /// The patch a bridge keeps up, by its index.
    #[cfg(target_os = "macos")]
    fn bridged(presenter: &MetalPresenter) -> Option<usize> {
        presenter.bridge.as_ref().map(|bridged| bridged.patch)
    }

    #[cfg(target_os = "macos")]
    fn confirm_base(presenter: &MetalPresenter) {
        if let Some(submission) = presenter.base_submission {
            presenter.presentations.confirm(submission);
        }
    }

    #[cfg(target_os = "macos")]
    fn confirm_bridge(presenter: &MetalPresenter) {
        if let Some(bridged) = &presenter.bridge {
            presenter.presentations.confirm(bridged.under);
        }
    }

    /// The RGBA pixel at `(x, y)` of the IOSurface a layer holds as its
    /// contents — what the window server composites at the commit.
    #[cfg(target_os = "macos")]
    unsafe fn contents_pixel(layer: Id, (x, y): (usize, usize)) -> [u8; 4] {
        #[link(name = "IOSurface", kind = "framework")]
        unsafe extern "C" {
            fn IOSurfaceGetTypeID() -> usize;
            fn IOSurfaceLock(surface: Id, options: u32, seed: *mut u32) -> i32;
            fn IOSurfaceUnlock(surface: Id, options: u32, seed: *mut u32) -> i32;
            fn IOSurfaceGetBaseAddress(surface: Id) -> *mut c_void;
            fn IOSurfaceGetBytesPerRow(surface: Id) -> usize;
        }
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFGetTypeID(object: Id) -> usize;
        }
        unsafe {
            let surface = msg_id(layer, sel("contents"));
            assert!(
                !surface.is_null() && CFGetTypeID(surface) == IOSurfaceGetTypeID(),
                "the patch layer holds its pixels as an IOSurface"
            );
            assert_eq!(IOSurfaceLock(surface, 1, null_mut()), 0);
            let row = IOSurfaceGetBaseAddress(surface).cast::<u8>().add(y * IOSurfaceGetBytesPerRow(surface));
            let bgra = std::slice::from_raw_parts(row.add(x * 4), 4);
            let rgba = [bgra[2], bgra[1], bgra[0], bgra[3]];
            assert_eq!(IOSurfaceUnlock(surface, 1, null_mut()), 0);
            rgba
        }
    }

    #[cfg(target_os = "macos")]
    fn rgba(color: Color) -> [u8; 4] {
        [color.r, color.g, color.b, color.a]
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_patch_that_moves_commits_its_new_pixels_with_its_new_box() {
        // T2-BUNNY-385: a patch layer that moved and grew showed its old
        // box's pixels stretched over the new one for a refresh — the
        // drawable reached the screen a refresh after the geometry. The
        // pixels must be the layer's contents when the commit returns.
        if !device_present() {
            return;
        }
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let layer = msg_id(msg_id(class("CAMetalLayer"), sel("alloc")), sel("init"));
            let mut presenter = MetalPresenter::attach(layer, 1.0).expect("a Metal presenter");
            let ground = Color::rgb(18, 22, 34);
            present_boxes(&mut presenter, &boxes_scene(false, false, ground));
            confirm_base(&presenter);
            present_boxes(&mut presenter, &boxes_scene(true, false, ground));
            let (_, small) = shown_patch(&presenter);
            present_boxes(&mut presenter, &boxes_scene(false, true, ground));
            let (at, large) = shown_patch(&presenter);
            assert_ne!(large, small, "the patch moved to the large box");
            assert!(large.2 - large.0 > small.2 - small.0, "and grew");
            let patch = presenter.patches[at].layer;
            let inside = |x: i64, y: i64| ((x - large.0) as usize, (y - large.1) as usize);
            assert_eq!(contents_pixel(patch, inside(360, 320)), rgba(BOX_LARGE), "the large box, at once");
            assert_eq!(contents_pixel(patch, inside(large.0 + 1, large.1 + 1)), rgba(ground));
            drop(presenter);
            msg_void(layer, sel("release"));
            objc_autoreleasePoolPop(pool);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_whole_frame_keeps_the_patch_up_until_it_lands() {
        // the window's layer shows a whole frame's drawable a refresh
        // after the commit that carries it. A patch hidden in that commit
        // bared the frame BEFORE for that refresh; it stays up instead,
        // repainted from the whole frame, until the drawable lands
        if !device_present() {
            return;
        }
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let layer = msg_id(msg_id(class("CAMetalLayer"), sel("alloc")), sel("init"));
            let mut presenter = MetalPresenter::attach(layer, 1.0).expect("a Metal presenter");
            let (first, second) = (Color::rgb(18, 22, 34), Color::rgb(30, 22, 34));
            present_boxes(&mut presenter, &boxes_scene(false, false, first));
            confirm_base(&presenter);
            present_boxes(&mut presenter, &boxes_scene(true, false, first));
            let (at, rect) = shown_patch(&presenter);
            // the ground changes: a whole frame
            present_boxes(&mut presenter, &boxes_scene(true, false, second));
            assert_eq!(bridged(&presenter), Some(at), "the patch bridges the whole frame");
            assert_eq!(shown_patch(&presenter), (at, rect), "still up, where it was");
            let patch = presenter.patches[at].layer;
            let inside = |x: i64, y: i64| ((x - rect.0) as usize, (y - rect.1) as usize);
            assert_eq!(contents_pixel(patch, inside(80, 70)), rgba(BOX_SMALL));
            assert_eq!(
                contents_pixel(patch, inside(rect.0 + 1, rect.1 + 1)),
                rgba(second),
                "repainted from the whole frame"
            );
            presenter.rest();
            assert_eq!(bridged(&presenter), Some(at), "a rest before it lands keeps the bridge");
            assert!(presenter.patches[at].shown.is_some());
            confirm_bridge(&presenter);
            presenter.offer_drawables();
            assert_eq!(bridged(&presenter), None);
            assert!(presenter.patches[at].shown.is_none(), "down once the frame landed under it");
            drop(presenter);
            msg_void(layer, sel("release"));
            objc_autoreleasePoolPop(pool);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_unseen_window_keeps_only_the_frames_its_screen_may_show() {
        if !device_present() {
            return;
        }
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let layer = msg_id(msg_id(class("CAMetalLayer"), sel("alloc")), sel("init"));
            let mut presenter = MetalPresenter::attach(layer, 1.0).expect("a Metal presenter");
            let paint = |presenter: &mut MetalPresenter, shade: u8| {
                present_boxes(presenter, &boxes_scene(false, false, Color::rgb(shade, 22, 34)));
                if let Some(ShownSurface::Presenting { at, .. }) = &mut presenter.drawables.shown {
                    *at -= PRESENT_LANDS_IN;
                }
            };
            paint(&mut presenter, 1);
            presenter.rest_unseen();
            assert_eq!(presenter.drawables.offered(), 0, "the only frame there is may be on the screen");
            confirm_base(&presenter);
            let landed = presenter.drawables.submitted.last().expect("a frame went out").0;
            paint(&mut presenter, 2);
            paint(&mut presenter, 3);
            let newest = presenter.drawables.submitted.last().expect("a frame went out").0;
            assert!(!presenter.rest_unseen(), "the display said nothing of the last frame");
            assert_eq!(presenter.drawables.offered(), 1, "the frame between them goes");
            for (surface, offered) in &presenter.drawables.surfaces {
                assert_eq!(*offered, *surface != landed && *surface != newest);
            }
            paint(&mut presenter, 4);
            let painted = presenter.drawables.submitted.last().expect("a frame went out").0;
            let taken = presenter.drawables.surfaces.iter().find(|(surface, _)| *surface == painted);
            assert_eq!(taken.map(|(_, offered)| *offered), Some(false), "a frame takes it back");
            drop(presenter);
            msg_void(layer, sel("release"));
            objc_autoreleasePoolPop(pool);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_partial_update_requires_a_presented_base() {
        if !device_present() {
            return;
        }
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let layer = msg_id(msg_id(class("CAMetalLayer"), sel("alloc")), sel("init"));
            let mut presenter = MetalPresenter::attach(layer, 1.0).expect("a Metal presenter");
            let ground = Color::rgb(18, 22, 34);
            present_boxes(&mut presenter, &boxes_scene(false, false, ground));
            let changed = boxes_scene(true, false, ground);
            let plan = |presenter: &mut MetalPresenter| {
                presenter.plan(&changed, (512, 512), 1, Color::CANVAS, &PixelFont)
            };
            assert_eq!(plan(&mut presenter), Plan::Whole);
            if let Some(ShownSurface::Presenting { at, .. }) = &mut presenter.drawables.shown {
                *at -= PRESENT_LANDS_IN;
            }
            assert!(!presenter.rest());
            assert_eq!(presenter.drawables.offered(), 0, "unconfirmed pixels remain protected");
            assert_eq!(plan(&mut presenter), Plan::Whole, "elapsed time is not presentation");
            confirm_base(&presenter);
            assert!(matches!(plan(&mut presenter), Plan::Patch(_)));
            present_boxes(&mut presenter, &changed);
            let (at, rect) = shown_patch(&presenter);
            let inside = ((80 - rect.0) as usize, (70 - rect.1) as usize);
            assert_eq!(contents_pixel(presenter.patches[at].layer, inside), rgba(BOX_SMALL));
            drop(presenter);
            msg_void(layer, sel("release"));
            objc_autoreleasePoolPop(pool);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_patch_waits_for_the_whole_frame_under_its_bridge() {
        if !device_present() {
            return;
        }
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let layer = msg_id(msg_id(class("CAMetalLayer"), sel("alloc")), sel("init"));
            let mut presenter = MetalPresenter::attach(layer, 1.0).expect("a Metal presenter");
            let first = Color::rgb(18, 22, 34);
            let second = Color::rgb(30, 22, 34);
            present_boxes(&mut presenter, &boxes_scene(false, false, first));
            confirm_base(&presenter);
            present_boxes(&mut presenter, &boxes_scene(true, false, first));
            let (at, _) = shown_patch(&presenter);
            present_boxes(&mut presenter, &boxes_scene(true, false, second));
            present_boxes(&mut presenter, &boxes_scene(false, false, second));
            assert_eq!(bridged(&presenter), Some(at), "the unpresented base still needs its bridge");
            assert!(presenter.patches.iter().all(|patch| patch.held.is_none()), "the new frame is whole");
            drop(presenter);
            msg_void(layer, sel("release"));
            objc_autoreleasePoolPop(pool);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_bridge_shows_the_whole_new_frame_and_lets_its_canvas_go_once_it_landed() {
        // the drawable can land a refresh after the transaction that shows
        // the bridge: a box of the new frame over the old drawable showed
        // two scroll offsets at once
        if !device_present() {
            return;
        }
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let layer = msg_id(msg_id(class("CAMetalLayer"), sel("alloc")), sel("init"));
            let mut presenter = MetalPresenter::attach(layer, 1.0).expect("a Metal presenter");
            presenter.whole_bridges = true;
            let first = Color::rgb(18, 22, 34);
            let second = Color::rgb(30, 22, 34);
            present_boxes(&mut presenter, &boxes_scene(false, false, first));
            confirm_base(&presenter);
            present_boxes(&mut presenter, &boxes_scene(true, false, first));
            let (at, small) = shown_patch(&presenter);
            present_boxes(&mut presenter, &boxes_scene(true, false, second));
            assert_eq!(bridged(&presenter), Some(at));
            let (_, rect) = shown_patch(&presenter);
            assert_eq!(rect, (0, 0, 512, 512), "the bridge covers the window, not the box {small:?}");
            assert_eq!(contents_pixel(presenter.patches[at].layer, (2, 2)), rgba(second));
            confirm_bridge(&presenter);
            present_boxes(&mut presenter, &boxes_scene(true, false, second));
            assert_eq!(bridged(&presenter), None);
            assert!(presenter.patches[at].canvases.count() == 0, "the window-sized canvas went");
            drop(presenter);
            msg_void(layer, sel("release"));
            objc_autoreleasePoolPop(pool);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_stream_of_whole_frames_takes_the_bridge_down_once_the_first_landed() {
        // a video under a patch: every frame is whole and replaces the
        // drawable before it lands. Waiting for the NEWEST to land kept
        // the bridge up for good, and every frame painted it and waited
        // for the GPU on the main thread
        if !device_present() {
            return;
        }
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let layer = msg_id(msg_id(class("CAMetalLayer"), sel("alloc")), sel("init"));
            let mut presenter = MetalPresenter::attach(layer, 1.0).expect("a Metal presenter");
            let ground = |shade: u8| Color::rgb(18, 22, shade);
            present_boxes(&mut presenter, &boxes_scene(false, false, ground(0)));
            confirm_base(&presenter);
            present_boxes(&mut presenter, &boxes_scene(true, false, ground(0)));
            let (at, _) = shown_patch(&presenter);
            present_boxes(&mut presenter, &boxes_scene(true, false, ground(1)));
            assert_eq!(bridged(&presenter), Some(at), "the first whole frame is bridged");
            confirm_bridge(&presenter);
            for shade in 2..6 {
                present_boxes(&mut presenter, &boxes_scene(true, false, ground(shade)));
                assert_eq!(bridged(&presenter), None, "frame {shade} has no bridge to paint");
                assert!(presenter.patches.iter().all(|patch| patch.shown.is_none()));
            }
            drop(presenter);
            msg_void(layer, sel("release"));
            objc_autoreleasePoolPop(pool);
        }
    }

    /// A 180 × 130 window at scale 1: its ground, and a clipped list of
    /// seven opaque rows scrolled by `offset` — what the scroll bands take.
    #[cfg(target_os = "macos")]
    fn rows_scene(offset: f64, ground: Color) -> DisplayList {
        use bunny_ui::layout::{Corners, DrawCommand, Point, Rect};
        let rect = |x: f64, y: f64, w: f64, h: f64| Rect {
            origin: Point { x, y },
            size: Size { width: w, height: h },
        };
        let mut commands = vec![
            DrawCommand::FillRect { rect: rect(0.0, 0.0, 180.0, 130.0), color: ground, corner_radius: Corners::ZERO },
            DrawCommand::PushClip { rect: rect(10.0, 20.0, 160.0, 96.0), corner_radius: Corners::ZERO },
        ];
        for row in 0..7 {
            commands.push(DrawCommand::FillRect {
                rect: rect(10.0, 20.0 + f64::from(row) * 24.0 - offset, 160.0, 24.0),
                color: Color::hex(if row % 2 == 0 { 0xeeeeee } else { 0x4466aa }),
                corner_radius: Corners::ZERO,
            });
        }
        commands.push(DrawCommand::PopClip);
        DisplayList::from(commands)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_whole_frame_after_the_bands_scrolled_keeps_the_rows_where_they_are() {
        // the scroll bands move a list over a window layer that still
        // holds it where it stood before it scrolled. Hidden in the
        // transaction of the next whole frame, they bared that for a
        // refresh: the list jumped back. A bridge over them shows the
        // whole frame's rows until its drawable lands
        if !device_present() {
            return;
        }
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let layer = msg_id(msg_id(class("CAMetalLayer"), sel("alloc")), sel("init"));
            let mut presenter = MetalPresenter::attach(layer, 1.0).expect("a Metal presenter");
            let size = Size { width: 180.0, height: 130.0 };
            let present = |presenter: &mut MetalPresenter, display: &DisplayList| {
                presenter.present(display, size, 1, Color::WHITE, &PixelFont, &RawImages::default(), false);
            };
            for offset in [0.0, 24.0, 48.0] {
                present(&mut presenter, &rows_scene(offset, Color::WHITE));
                confirm_base(&presenter);
            }
            assert!(presenter.scroll_bands.active(), "the bands scroll the list");
            let rows = presenter.scroll_bands.covered().expect("what the bands cover");
            // the ground changes: a whole frame the bands refuse
            present(&mut presenter, &rows_scene(48.0, Color::hex(0xf4f0e8)));
            assert!(!presenter.scroll_bands.active());
            let at = bridged(&presenter).expect("a bridge over the rows");
            assert_eq!(shown_patch(&presenter), (at, rows), "it covers what the bands did");
            let patch = presenter.patches[at].layer;
            // physical row 60 lies in row 3, scrolled up by 48: 44..68
            let inside = |x: i64, y: i64| ((x - rows.0) as usize, (y - rows.1) as usize);
            assert_eq!(contents_pixel(patch, inside(90, 60)), [0x44, 0x66, 0xaa, 0xff], "the rows as they stand now");
            confirm_bridge(&presenter);
            present(&mut presenter, &rows_scene(48.0, Color::hex(0xf4f0e8)));
            assert_eq!(bridged(&presenter), None, "down once the frame landed");
            drop(presenter);
            msg_void(layer, sel("release"));
            objc_autoreleasePoolPop(pool);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_window_of_another_size_takes_the_patch_down_at_once() {
        // the patch's box stands where the window before put it: a whole
        // frame at another size or scale cannot repaint it as a bridge
        if !device_present() {
            return;
        }
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let layer = msg_id(msg_id(class("CAMetalLayer"), sel("alloc")), sel("init"));
            let mut presenter = MetalPresenter::attach(layer, 1.0).expect("a Metal presenter");
            let ground = Color::rgb(18, 22, 34);
            present_boxes(&mut presenter, &boxes_scene(false, false, ground));
            confirm_base(&presenter);
            present_boxes(&mut presenter, &boxes_scene(true, false, ground));
            let (at, _) = shown_patch(&presenter);
            let taller = Size { width: 512.0, height: 640.0 };
            let display = boxes_scene(true, false, ground);
            presenter.present(&display, taller, 1, Color::CANVAS, &PixelFont, &RawImages::default(), false);
            assert_eq!(bridged(&presenter), None, "no bridge across a resize");
            assert!(presenter.patches[at].shown.is_none(), "the patch steps aside with the frame");
            drop(presenter);
            msg_void(layer, sel("release"));
            objc_autoreleasePoolPop(pool);
        }
    }

    #[test]
    fn atlas_texel_centres_preserve_thin_columns_at_both_scales() {
        use bunny_ui::layout::DrawCommand;
        let text = crate::CoreTextEngine::new();
        let display = DisplayList::from(patch_scene("alphax", true, 0.75).iter()
            .filter(|command| !matches!(command, DrawCommand::Shadow { .. }))
            .cloned().map(|command| match command {
                DrawCommand::TextLine { origin, content, range, color, font } =>
                    DrawCommand::TextLine { origin, content, range, color, font: font.family("Menlo") },
                other => other,
            }).collect::<Vec<_>>());
        for scale in [1, 2] {
            let physical = (160 * scale, 100 * scale);
            let mut gpu = OffscreenGpu::new(physical.0, physical.1).expect("offscreen GPU");
            gpu.present_wait(&display, scale, Color::CANVAS, &text, &RawImages::default());
            let cpu = rasterize_with(&display, physical.0, physical.1, scale, Color::CANVAS, &text, &RawImages::default());
            // An integer texel edge times a reciprocal just below one
            // selected the previous column. Menlo at scale 1 exposed a
            // 184-level error, while the older scale-2 scene passed.
            assert_close(&gpu.read_rgba(), &cpu.to_rgba_bytes(), 2, "atlas texel centres");
        }
    }

    #[test]
    fn a_patch_box_snaps_to_the_grid_and_a_big_change_is_whole() {
        let window = (2560, 1600);
        assert_eq!(snap_patch((70, 10, 130, 20), window), Some((64, 0, 192, 64)));
        assert_eq!(snap_patch((2500, 1590, 2600, 1700), window), Some((2496, 1536, 2560, 1600)));
        assert_eq!(snap_patch((-40, -40, -1, -1), window), None);
        // a quarter of the window is the most a patch covers
        assert_eq!(patch_box((0, 0, 2560, 380), window), Some((0, 0, 2560, 384)));
        assert_eq!(patch_box((0, 0, 2560, 400), window), None);
    }

    #[test]
    fn the_wire_structs_hold_their_layout() {
        // the const asserts already gate the build; this pins the numbers
        // in a place a failing CI can point at
        // 80 since the four corners: the sixteen bytes buy every
        // pipeline a band that rounds only the corners that end it
        assert_eq!(std::mem::size_of::<RectInstance>(), 80);
        assert_eq!(std::mem::align_of::<RectInstance>(), 4);
        assert_eq!(std::mem::size_of::<SpriteInstance>(), 64);
        assert_eq!(std::mem::size_of::<RoundClip>(), 32);
    }

    #[test]
    fn the_device_compiles_the_library_and_both_pipelines() {
        if !device_present() {
            return;
        }
        let stack = MetalStack::create(PIXEL_FORMAT_RGBA8);
        assert!(stack.is_some(), "the runtime shader compile must succeed");
    }

    #[test]
    fn a_clear_frame_reads_back_the_canvas_color_exactly() {
        if !device_present() {
            return;
        }
        // this test is the ABI smoke: MTLClearColor rides registers (HFA)
        // and MTLRegion rides memory (indirect) — a wrong convention in
        // either alias corrupts the readback loudly
        let canvas = Color::hex(0x18181D);
        let mut gpu = OffscreenGpu::new(16, 16).expect("offscreen gpu");
        gpu.present_wait(&DisplayList::default(), 2, canvas, &PixelFont, &RawImages::default());
        let bytes = gpu.read_rgba();
        assert_eq!(bytes.len(), 16 * 16 * 4);
        for pixel in bytes.chunks_exact(4) {
            assert_eq!(pixel, [0x18, 0x18, 0x1D, 0xFF]);
        }
    }

    #[test]
    fn flat_opaque_rects_match_byte_for_byte() {
        if !device_present() {
            return;
        }
        let root = vstack((
            empty().frame(120.0, 40.0).background_color(Color::hex(0x3B82F6)),
            empty()
                .frame(80.0, 24.0)
                .background_color(Color::hex(0x18181D))
                .padding_length(10.0)
                .background_color(Color::hex(0xDDE1E9)),
        ));
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 200.0, height: 120.0 }, 2, Color::CANVAS);
        assert!(
            gpu == cpu,
            "flat opaque scene diverged (max channel delta {})",
            max_channel_delta(&gpu, &cpu)
        );
    }

    #[test]
    fn a_band_with_four_different_corners_matches_the_raster() {
        if !device_present() {
            return;
        }
        // the figure the four corners exist for: a selection over three
        // lines. The first band rounds its top, the middle is square,
        // the last rounds its bottom — and the sides that MEET carry a
        // square corner beside a rounded one, which no single radius
        // can ask for
        use bunny_ui::layout::Corners;
        let tint = Color::rgba(59, 130, 246, 120);
        let root = vstack((
            empty().frame(90.0, 20.0).background_color(tint).corner_radius(Corners::top(6.0)),
            empty().frame(120.0, 20.0).background_color(tint),
            empty().frame(70.0, 20.0).background_color(tint).corner_radius(Corners::bottom(6.0)),
            // and four radii that share nothing, to pin the order
            empty().frame(80.0, 40.0).background_color(Color::hex(0x18181D)).corner_radius(
                Corners { top_left: 2.0, top_right: 10.0, bottom_right: 4.0, bottom_left: 16.0 },
            ),
        ))
        .padding_length(8.0);
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 160.0, height: 140.0 }, 2, Color::CANVAS);
        let delta = max_channel_delta(&gpu, &cpu);
        assert!(delta <= 1, "the four corners drifted by {delta} (allowed 1)");
    }

    #[test]
    fn a_cut_with_four_corners_matches_the_raster() {
        if !device_present() {
            return;
        }
        // the same four on a CLIP: the curve rides the per-run uniform,
        // which had room for them all along
        use bunny_ui::layout::Corners;
        let root = vstack((
            empty().frame(200.0, 30.0).background_color(Color::hex(0x3B82F6)),
            empty().frame(200.0, 30.0).background_color(Color::hex(0xF59E0B)),
        ))
        .frame(110.0, 50.0)
        .corner_radius(Corners { top_left: 14.0, top_right: 0.0, bottom_right: 14.0, bottom_left: 0.0 })
        .clipped()
        .padding_length(10.0);
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 140.0, height: 80.0 }, 2, Color::CANVAS);
        let delta = max_channel_delta(&gpu, &cpu);
        assert!(delta <= 1, "the four-cornered cut drifted by {delta} (allowed 1)");
    }

    #[test]
    fn translucent_veils_match_within_one() {
        if !device_present() {
            return;
        }
        // stacked veils: float source-over vs the CPU's rounded div255 —
        // at most one step apart, per channel
        let veil = Color::rgba(0, 0, 0, 90);
        let root = zstack((
            empty().frame(140.0, 100.0).background_color(Color::hex(0xE7EAF1)),
            empty().frame(100.0, 70.0).background_color(veil),
            empty().frame(60.0, 40.0).background_color(veil),
        ));
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 160.0, height: 120.0 }, 2, Color::CANVAS);
        let delta = max_channel_delta(&gpu, &cpu);
        assert!(delta <= 1, "veils drifted by {delta} (allowed 1)");
    }

    #[test]
    fn nested_clips_cut_identically() {
        if !device_present() {
            return;
        }
        // a list taller than its frame: the scroll clip cuts rows and
        // the translucent scrollbar rides on top
        let rows: Vec<usize> = (0..12).collect();
        let root = list(rows, |row| row.to_string(), |row| {
            let tint = if row % 2 == 0 { Color::hex(0x3B82F6) } else { Color::hex(0xDDE1E9) };
            empty().frame(160.0, 24.0).background_color(tint)
        })
        .frame(180.0, 100.0);
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 200.0, height: 120.0 }, 2, Color::CANVAS);
        let delta = max_channel_delta(&gpu, &cpu);
        assert!(delta <= 1, "clipped scene drifted by {delta} (allowed 1)");
    }

    /// The whole front on one screen: a bordered rounded island with
    /// .clipped(), text crossing its corner, a child panel with its
    /// own background, and a SCROLL nested inside — rects, sprites and
    /// the inheritance rule all under the AA gate at once.
    #[test]
    fn a_rounded_clip_cuts_the_same_corner_on_both_backends() {
        if !device_present() {
            return;
        }
        let rows: Vec<usize> = (0..8).collect();
        let root = vstack((
            text("corner text").foreground_color(Color::hex(0x202531)),
            empty().frame(150.0, 18.0).background_color(Color::hex(0xAA3322)),
            list(rows, |row| row.to_string(), |row| {
                let tint =
                    if row % 2 == 0 { Color::hex(0x3B82F6) } else { Color::hex(0xDDE1E9) };
                empty().frame(150.0, 16.0).background_color(tint)
            })
            .frame(160.0, 60.0),
        ))
        .background_color(Color::hex(0xF0F2F6))
        .border(Color::hex(0x202531), 1.0)
        .corner_radius(10.0)
        .clipped()
        .frame(170.0, 120.0);
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 190.0, height: 140.0 }, 2, Color::CANVAS);
        assert_close(&gpu, &cpu, 2, "rounded clip");
    }

    /// Radius zero through the whole new plumbing: the strict tier
    /// must not move — the curve is exactly nothing when absent.
    #[test]
    fn a_clipped_box_without_a_radius_stays_strict() {
        if !device_present() {
            return;
        }
        let root = vstack((
            text("square").foreground_color(Color::hex(0x202531)),
            empty().frame(120.0, 20.0).background_color(Color::hex(0x3B82F6)),
        ))
        .background_color(Color::hex(0xF0F2F6))
        .clipped()
        .frame(140.0, 34.0);
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 160.0, height: 60.0 }, 2, Color::CANVAS);
        let delta = max_channel_delta(&gpu, &cpu);
        assert!(delta <= 1, "the straight cut drifted by {delta} (allowed 1)");
    }

    #[test]
    fn rounded_fill_within_tolerance() {
        if !device_present() {
            return;
        }
        // the finder radius and an exaggerated one, on a dark canvas —
        // the corner-bug configuration, now judged by the oracle
        let root = vstack((
            empty().frame(140.0, 60.0).background_color(Color::hex(0xF2F3F7)).corner_radius(9.0),
            empty().frame(140.0, 90.0).background_color(Color::hex(0x3B82F6)).corner_radius(40.0),
        ));
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 180.0, height: 200.0 }, 2, Color::hex(0x18181D));
        assert_close(&gpu, &cpu, 2, "rounded fills");
    }

    #[test]
    fn stroke_ring_never_double_blends() {
        if !device_present() {
            return;
        }
        // a TRANSLUCENT border is the double-blend trap: straight bars
        // must meet without overlap, the rounded ring must follow the
        // curve — one blend per pixel on both backends
        let veil = Color::rgba(0, 0, 0, 90);
        let root = vstack((
            empty().frame(120.0, 40.0).border(veil, 1.0),
            empty().frame(120.0, 40.0).border(veil, 3.0).corner_radius(12.0),
            empty()
                .frame(120.0, 40.0)
                .background_color(Color::hex(0xDDE1E9))
                .border(Color::hex(0x3B82F6), 2.0)
                .corner_radius(9.0),
        ));
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 160.0, height: 160.0 }, 2, Color::CANVAS);
        assert_close(&gpu, &cpu, 2, "stroke rings");
    }

    #[test]
    fn the_gradients_ramp_the_same_on_both_backends() {
        if !device_present() {
            return;
        }
        use bunny_ui::layout::{Gradient, UnitPoint};
        // rings off-centre with a rounded box, a ramp across a wide
        // one, and a glow that fades to its own color with no alpha —
        // the three shapes a product paints
        let violet = Color::hex(0x8B5CF6);
        let root = vstack((
            empty()
                .frame(120.0, 60.0)
                .background_gradient(
                    Gradient::radial(Color::hex(0xE879F9), Color::hex(0x1E1B4B))
                        .center(UnitPoint::TOP_LEADING)
                        .radius(4.0, 90.0),
                )
                .corner_radius(12.0),
            empty().frame(120.0, 40.0).background_gradient(Gradient::linear(
                Color::hex(0x0EA5E9),
                Color::hex(0x14532D),
            )),
            empty().frame(120.0, 60.0).background_gradient(
                Gradient::radial(violet, violet.fade()).center(UnitPoint::BOTTOM),
            ),
        ));
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 160.0, height: 180.0 }, 2, Color::CANVAS);
        assert_close(&gpu, &cpu, 2, "gradients");
    }

    #[test]
    fn the_elliptical_wash_ramps_the_same_on_both_backends() {
        if !device_present() {
            return;
        }
        // the D89 numbers, scaled down: an elliptical wash across a
        // wide bar — the aspect rides the corner slot, so the kinds
        // diverge from the circle and the two rasterizers must agree
        let root = empty().frame(280.0, 90.0).background_gradient(
            Gradient::radial(Color::hex(0x7C5CFF), Color::hex(0x7C5CFF).fade())
                .center(UnitPoint::TOP_LEADING)
                .radius(98.0, 140.0)
                .aspect(65.0 / 140.0),
        );
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 300.0, height: 110.0 }, 2, Color::CANVAS);
        assert_close(&gpu, &cpu, 2, "elliptical wash");
    }

    /// Box shadows, outer and inset, round and square, offset and grown, and a line of
    /// glyphs over them.
    fn page_scene() -> impl View {
        use bunny_ui::custom::canvas;
        use bunny_ui::glyph::{Coverage, Ink};
        use bunny_ui::image_engine::ImageRaster;
        use bunny_ui::layout::{BoxShadow, Corners, DisplayList, DrawCommand, Glyph, GlyphLine, Point, Rect};
        use std::sync::Arc;
        let at = |x: f64, y: f64, width: f64, height: f64| Rect {
            origin: Point { x, y },
            size: Size { width, height },
        };
        let cast = move |x: f64, y: f64, radius: f64, sigma: f64, inset: bool| {
            let radii = Corners { bottom_right: radius / 2.0, ..Corners::all(radius) };
            let shadow = BoxShadow {
                shape: at(38.0, 42.0, 64.0, 44.0),
                radii,
                sigma,
                cut: at(40.0, 40.0, 60.0, 40.0),
                cut_radii: radii,
                inset,
            };
            let color = Color { r: 20, g: 40, b: 90, a: 180 };
            DrawCommand::BoxShadow { rect: at(x, y, 140.0, 120.0), shadow: Arc::new(shadow), color }
        };
        let shape = Ink::Mask(Arc::new(Coverage { width: 4, height: 5, alpha: (0..20).map(|level| level * 13).collect() }));
        let picture = Ink::Picture(Arc::new(ImageRaster { width: 4, height: 5, rgba: (0..80).map(|byte| byte * 3).collect() }));
        let glyph = |ink: &Ink, x: i32| Glyph { at: (x, 3), ink: ink.clone() };
        let line = Arc::new(GlyphLine { glyphs: vec![glyph(&shape, 0), glyph(&picture, 5), glyph(&shape, 11)] });
        let laid = |x: f64, color: Color| DrawCommand::Glyphs { rect: at(x, 20.75, 12.0, 6.0), line: line.clone(), color };
        let scene = DisplayList::from(vec![
            cast(0.0, 0.0, 0.0, 6.0, false),
            cast(140.0, 0.0, 12.0, 6.0, false),
            cast(0.0, 120.0, 20.0, 2.5, false),
            cast(140.0, 120.0, 12.0, 5.0, true),
            laid(30.25, Color::rgb(20, 40, 90)),
            laid(60.0, Color::rgba(200, 30, 30, 140)),
        ]);
        canvas(move |_, p| p.draw_list(&scene)).frame(280.0, 240.0)
    }

    #[test]
    fn box_shadows_and_glyph_lines_match_the_raster() {
        if !device_present() {
            return;
        }
        for scale in [1, 2] {
            let size = Size { width: 280.0, height: 240.0 };
            let (gpu, cpu) = scene_bytes(&page_scene(), size, scale, Color::CANVAS);
            assert_close(&gpu, &cpu, 1, "box shadows and glyphs");
            assert!(cpu.chunks(4).any(|pixel| pixel != &cpu[..4]), "the scene paints");
        }
    }

    #[test]
    fn shadow_quadratic_falloff_matches() {
        if !device_present() {
            return;
        }
        // the halo and the notch behind the rounded corner — quadratic
        // falloff, strictly outside the shape
        let root = empty()
            .frame(120.0, 80.0)
            .background_color(Color::hex(0xFFFFFF))
            .corner_radius(9.0)
            .shadow(24.0)
            .padding_length(40.0);
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 200.0, height: 160.0 }, 2, Color::CANVAS);
        assert_close(&gpu, &cpu, 2, "shadow halo");
    }

    #[test]
    fn degenerate_thin_rects_survive() {
        if !device_present() {
            return;
        }
        // hairlines and borders thicker than the box: the clamps must
        // agree on both backends, no panic, no stray ink
        let root = vstack((
            empty().frame(100.0, 1.0).background_color(Color::hex(0x18181D)),
            empty().frame(1.0, 40.0).background_color(Color::hex(0x18181D)),
            empty().frame(60.0, 10.0).border(Color::hex(0x3B82F6), 20.0),
            empty().frame(40.0, 12.0).background_color(Color::hex(0xDDE1E9)).corner_radius(30.0),
        ));
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 140.0, height: 120.0 }, 2, Color::CANVAS);
        assert_close(&gpu, &cpu, 2, "degenerate rects");
    }

    #[test]
    fn the_skip_key_watches_list_size_scale_and_canvas() {
        // the whole quadruple guards the skip: a repeated frame skips,
        // and ANY leg changing — list, physical, scale or clear color —
        // must present again
        let runtime = Runtime::new();
        let logical = Size { width: 100.0, height: 60.0 };
        let quiet = runtime.display_frame(&text("still"), logical);
        let changed = runtime.display_frame(&text("moved"), logical);
        let retained = Some((Rc::new(quiet.clone()), (200usize, 120usize), 2usize, Color::CANVAS));
        assert!(frame_repeats(&retained, &quiet, (200, 120), 2, Color::CANVAS));
        assert!(!frame_repeats(&retained, &changed, (200, 120), 2, Color::CANVAS));
        assert!(!frame_repeats(&retained, &quiet, (210, 120), 2, Color::CANVAS));
        assert!(!frame_repeats(&retained, &quiet, (200, 120), 1, Color::CANVAS));
        assert!(!frame_repeats(&retained, &quiet, (200, 120), 2, Color::hex(0x18181D)));
        assert!(!frame_repeats(&None, &quiet, (200, 120), 2, Color::CANVAS));
    }

    #[test]
    fn text_runs_match_byte_for_byte_with_the_pixel_font() {
        if !device_present() {
            return;
        }
        // the pixel font has no anti-aliasing: alpha is 0 or 255, so the
        // sprite path must be EXACT — any drift is a texel-address bug
        let root = vstack((
            text("the quick brown bunny"),
            text("jumps over the lazy dog").foreground_color(Color::hex(0x3B82F6)),
        ))
        .padding_length(8.0)
        .background_color(Color::hex(0xFFFFFF));
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 240.0, height: 80.0 }, 2, Color::CANVAS);
        assert!(
            gpu == cpu,
            "pixel-font text diverged (max channel delta {})",
            max_channel_delta(&gpu, &cpu)
        );
    }

    #[test]
    fn core_text_runs_match_within_tolerance() {
        if !device_present() {
            return;
        }
        // the real engine, SAME instance on both sides: identical run
        // rasters in, so only blend rounding may differ
        let engine = crate::CoreTextEngine::new();
        let logical = Size { width: 260.0, height: 100.0 };
        let scale = 2usize;
        let physical = (520, 200);
        let runtime = Runtime::new().text_engine(Rc::new(crate::CoreTextEngine::new()));
        let root = vstack((
            text("Fjord glyphs vex quick waltz"),
            text("bunny_ui presents by metal").foreground_color(Color::hex(0x3B82F6)),
        ))
        .padding_length(10.0)
        .background_color(Color::hex(0xFFFFFF))
        .corner_radius(9.0);
        let display = runtime.display_frame(&root, logical);
        let cpu = rasterize_with(&display, physical.0, physical.1, scale, Color::CANVAS, &engine, &RawImages::default())
            .to_rgba_bytes();
        let mut gpu = OffscreenGpu::new(physical.0, physical.1).expect("offscreen gpu");
        gpu.present_wait(&display, scale, Color::CANVAS, &engine, &RawImages::default());
        assert_close(&gpu.read_rgba(), &cpu, 2, "core-text runs");
    }

    #[test]
    fn wide_run_chunks_are_seamless() {
        if !device_present() {
            return;
        }
        // 80 chars × 8 px × scale 2 = 1280 device px — wider than one
        // chunk, so the run splits; texel copies are 1:1 and a seam
        // would be a byte difference, not a smudge
        let long = "abcdefghij".repeat(8);
        let root = text(long).padding_length(4.0).background_color(Color::hex(0xFFFFFF));
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 700.0, height: 40.0 }, 2, Color::CANVAS);
        assert!(
            gpu == cpu,
            "chunked run diverged (max channel delta {})",
            max_channel_delta(&gpu, &cpu)
        );
    }

    #[test]
    fn a_warm_atlas_reuses_its_tiles() {
        if !device_present() {
            return;
        }
        let root = vstack((text("warm"), text("frame")));
        let logical = Size { width: 120.0, height: 60.0 };
        let runtime = Runtime::new();
        let display = runtime.display_frame(&root, logical);
        let mut gpu = OffscreenGpu::new(240, 120).expect("offscreen gpu");
        gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &RawImages::default());
        let first = gpu.atlas_footprint();
        assert!(first.0 > 0, "the frame rasterized runs into the atlas");
        gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &RawImages::default());
        let second = gpu.atlas_footprint();
        assert_eq!(first, second, "an identical frame must not mint new tiles");
    }

    #[test]
    fn empty_clip_kills_the_quad() {
        if !device_present() {
            return;
        }
        // a zero-height frame degenerates the clip: nothing under it may
        // paint, on either backend
        let rows: Vec<usize> = vec![1, 2, 3];
        let root = list(rows, |row| row.to_string(), |_| {
            empty().frame(100.0, 20.0).background_color(Color::hex(0xFF0000))
        })
        .frame(120.0, 0.0);
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 140.0, height: 60.0 }, 2, Color::CANVAS);
        assert!(gpu == cpu, "empty-clip scene diverged");
        for pixel in gpu.chunks_exact(4) {
            assert_eq!(pixel, [0xF2, 0xF3, 0xF7, 0xFF], "a clipped-out row leaked ink");
        }
    }

    // MARK: - Images

    /// A 32×32 deterministic gradient in the house raw format.
    fn gradient_source(key: u64) -> ImageSource {
        let mut rgba = Vec::with_capacity(32 * 32 * 4);
        for y in 0..32u32 {
            for x in 0..32u32 {
                rgba.extend_from_slice(&[(x * 8) as u8, (y * 8) as u8, 128, 255]);
            }
        }
        ImageSource::bytes_keyed(key, RawImages::encode(32, 32, &rgba))
    }

    fn image_scene() -> impl View {
        let icon = gradient_source(1);
        // small rides the atlas; 300pt at scale 2 is 600×600 physical —
        // over the area threshold, a dedicated texture
        vstack((
            image(icon.clone()).resizable().frame(24.0, 24.0),
            image(gradient_source(2)).resizable().frame(300.0, 300.0),
            image(ImageSource::from_bytes(&b"junk"[..])).resizable().frame(40.0, 40.0),
            image(icon).resizable().aspect_ratio(ContentMode::Fill).frame(60.0, 20.0),
        ))
    }

    #[test]
    fn images_match_byte_for_byte() {
        if !device_present() {
            return;
        }
        // 1:1 texel blits on both sides, no anti-aliasing anywhere —
        // the engines hand both pipelines the SAME resampled bytes
        let (gpu, cpu) =
            scene_bytes(&image_scene(), Size { width: 320.0, height: 400.0 }, 2, Color::CANVAS);
        assert!(
            gpu == cpu,
            "image scene diverged (max channel delta {})",
            max_channel_delta(&gpu, &cpu)
        );
    }

    /// A soft cloud: opaque white in the middle, fading to nothing at
    /// its rim, and BLACK in its transparent texels, as a decoder leaves
    /// them.
    fn cloud_source(key: u64) -> ImageSource {
        let mut rgba = Vec::with_capacity(48 * 24 * 4);
        for y in 0..24i32 {
            for x in 0..48i32 {
                let away = (((x - 24) as f64 / 24.0).powi(2) + ((y - 12) as f64 / 12.0).powi(2)).sqrt();
                let alpha = ((1.0 - away) * 2.0).clamp(0.0, 1.0);
                let alpha = (alpha * 255.0).round() as u8;
                rgba.extend_from_slice(&if alpha == 0 { [0, 0, 0, 0] } else { [255, 255, 255, alpha] });
            }
        }
        ImageSource::bytes_keyed(key, RawImages::encode(48, 24, &rgba))
    }

    /// Pictures placed between pixels — on a shelf tile, on a dedicated
    /// texture, soft-edged over a sky — at `shift` points past the grid.
    fn subpixel_scene(shift: f64) -> impl View {
        use bunny_ui::custom::canvas;
        use bunny_ui::layout::{Point, Rect};
        canvas(move |_, p| {
            let at = |x: f64, y: f64, width: f64, height: f64| Rect {
                origin: Point { x: x + shift, y: y + shift * 0.5 },
                size: Size { width, height },
            };
            p.fill(at(-shift, -shift * 0.5, 320.0, 400.0), Color::rgba(40, 60, 120, 255));
            p.image_subpixel(at(4.0, 4.0, 24.0, 24.0), gradient_source(11));
            p.image_subpixel(at(10.0, 40.0, 300.0, 300.0), gradient_source(12));
            p.image_subpixel(at(60.0, 120.0, 96.0, 48.0), cloud_source(13));
        })
        .frame(320.0, 400.0)
    }

    #[test]
    fn subpixel_pictures_match_the_raster() {
        if !device_present() {
            return;
        }
        for scale in [1, 2] {
            for shift in [0.125, 0.25, 0.375, 0.5] {
                let (gpu, cpu) =
                    scene_bytes(&subpixel_scene(shift), Size { width: 320.0, height: 400.0 }, scale, Color::CANVAS);
                assert_close(&gpu, &cpu, 2, &format!("subpixel pictures at {scale}x, {shift} pt past the grid"));
            }
        }
    }

    /// Pictures under affine maps: turned on a shelf tile, scaled on a
    /// dedicated texture, faded and skewed under a rounded clip.
    fn sprite_scene(angle: f64) -> impl View {
        use bunny_ui::custom::canvas;
        use bunny_ui::layout::{Affine, Corners, Point, Rect};
        canvas(move |_, p| {
            let at = |x: f64, y: f64, width: f64, height: f64| Rect {
                origin: Point { x, y },
                size: Size { width, height },
            };
            p.fill(at(0.0, 0.0, 320.0, 400.0), Color::rgba(40, 60, 120, 255));
            let (sin, cos) = angle.to_radians().sin_cos();
            let turn = |x: f64, y: f64, scale: f64| Affine {
                a: cos * scale,
                b: sin * scale,
                c: -sin * scale,
                d: cos * scale,
                e: x,
                f: y,
            };
            p.sprite(
                at(-12.0, -12.0, 24.0, 24.0),
                gradient_source(21),
                turn(40.0, 40.0, 1.0),
                1.0,
            );
            p.sprite(
                at(-60.0, -60.0, 120.0, 300.0),
                gradient_source(22),
                turn(160.0, 200.0, 0.7),
                1.0,
            );
            p.clipped_rounded(at(20.0, 260.0, 200.0, 120.0), Corners::all(18.0), |p| {
                let skew = Affine {
                    c: 0.4,
                    ..turn(60.0, 300.0, 1.3)
                };
                p.sprite(at(-24.0, -12.0, 48.0, 24.0), cloud_source(23), skew, 0.6);
            });
        })
        .frame(320.0, 400.0)
    }

    #[test]
    fn sprites_match_the_raster() {
        if !device_present() {
            return;
        }
        for scale in [1, 2] {
            for angle in [0.0, 17.0, 45.0, 90.0, 203.5] {
                let (gpu, cpu) = scene_bytes(
                    &sprite_scene(angle),
                    Size {
                        width: 320.0,
                        height: 400.0,
                    },
                    scale,
                    Color::CANVAS,
                );
                assert_close(
                    &gpu,
                    &cpu,
                    3,
                    &format!("sprites at {scale}x turned {angle} degrees"),
                );
            }
        }
    }

    #[test]
    fn subpixel_pictures_on_the_grid_match_byte_for_byte() {
        if !device_present() {
            return;
        }
        // a point across and half a point down are whole pixels at 2×:
        // the one-for-one read
        let (gpu, cpu) = scene_bytes(&subpixel_scene(1.0), Size { width: 320.0, height: 400.0 }, 2, Color::CANVAS);
        assert!(gpu == cpu, "on the grid the sprite is a 1:1 read (max channel delta {})", max_channel_delta(&gpu, &cpu));
    }

    #[test]
    fn a_warm_image_frame_reuses_every_upload() {
        if !device_present() {
            return;
        }
        let runtime = Runtime::new();
        let root = image_scene();
        let display = runtime.display_frame(&root, Size { width: 320.0, height: 400.0 });
        let engine = RawImages::default();
        let mut gpu = OffscreenGpu::new(640, 800).expect("offscreen gpu");
        gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &engine);
        let first = gpu.atlas_footprint();
        assert!(first.0 >= 3, "atlas icon + cover + dedicated photo: {first:?}");
        gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &engine);
        assert_eq!(first, gpu.atlas_footprint(), "a warm frame re-uploads nothing");
    }

    /// Twelve photos of 40×130pt — 80×260 physical at scale 2, each
    /// taller than a shelf: twelve dedicated textures on ONE frame,
    /// past the retention cap.
    fn crowd_scene(first_key: u64) -> impl View {
        let photos: Vec<_> = (0..12)
            .map(|i| image(gradient_source(first_key + i)).resizable().frame(40.0, 130.0))
            .collect();
        hstack(photos)
    }

    #[test]
    fn a_frame_of_more_big_images_than_the_cap_keeps_every_one() {
        if !device_present() {
            return;
        }
        // the cap is a retention budget between frames, not a limit on
        // a frame: the ninth image asked for the collector, the reset
        // emptied the map, the walk ran into the same wall twice and
        // the frame went out without its last four images (the Atrium
        // floor at scale 2 — dozens of painted paths taller than a shelf)
        let (gpu, cpu) =
            scene_bytes(&crowd_scene(10), Size { width: 640.0, height: 140.0 }, 2, Color::CANVAS);
        assert!(
            gpu == cpu,
            "crowd scene diverged (max channel delta {})",
            max_channel_delta(&gpu, &cpu)
        );
    }

    #[test]
    fn the_collector_takes_only_textures_no_walk_reads() {
        if !device_present() {
            return;
        }
        let logical = Size { width: 640.0, height: 140.0 };
        let engine = RawImages::default();
        let mut gpu = OffscreenGpu::new(1280, 280).expect("offscreen gpu");
        let first = Runtime::new().display_frame(&crowd_scene(10), logical);
        gpu.present_wait(&first, 2, Color::CANVAS, &PixelFont, &engine);
        assert_eq!(gpu.atlas.dedicated.len(), 12, "every photo of the frame keeps its texture");
        gpu.present_wait(&first, 2, Color::CANVAS, &PixelFont, &engine);
        assert_eq!(gpu.atlas.dedicated.len(), 12, "a warm frame past the cap asks no collector");
        // twelve OTHER photos: the first twelve are stale, the cap asks
        // for the collector, and the map holds only what this frame reads
        let second = Runtime::new().display_frame(&crowd_scene(50), logical);
        gpu.present_wait(&second, 2, Color::CANVAS, &PixelFont, &engine);
        assert_eq!(gpu.atlas.dedicated.len(), 12, "the collector took the stale textures");
    }

    #[test]
    fn a_hundred_heights_ride_the_shelves() {
        if !device_present() {
            return;
        }
        // the Atrium floor at scale 2: hundreds of painted paths of nearly
        // as many heights, none tall enough for a texture of its own. One
        // shelf per exact height wanted more rows than the atlas has, and
        // the frame went out without its last fifty paths
        let paths: Vec<_> = (0..100u64)
            .map(|i| image(gradient_source(200 + i)).resizable().frame(40.0, 10.0 + i as f64))
            .collect();
        let root = zstack(paths);
        let logical = Size { width: 60.0, height: 120.0 };
        let (gpu, cpu) = scene_bytes(&root, logical, 2, Color::CANVAS);
        assert!(
            gpu == cpu,
            "hundred-heights scene diverged (max channel delta {})",
            max_channel_delta(&gpu, &cpu)
        );
        let display = Runtime::new().display_frame(&root, logical);
        let mut gpu = OffscreenGpu::new(120, 240).expect("offscreen gpu");
        gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &RawImages::default());
        assert_eq!(gpu.atlas.images.len(), 100, "every path rode the shelves");
        assert!(gpu.atlas.dedicated.is_empty(), "none needed a texture of its own");
    }

    #[test]
    fn a_full_shelf_on_a_fresh_walk_never_cuts_the_frame() {
        if !device_present() {
            return;
        }
        // seventy shelf-sized photos, more than the shelves hold: the
        // overflow takes textures of its own and the frame goes out whole
        let photos: Vec<_> = (0..70u64)
            .map(|i| image(gradient_source(300 + i)).resizable().frame(500.0, 125.0))
            .collect();
        let root = zstack(photos);
        let logical = Size { width: 500.0, height: 125.0 };
        let (gpu, cpu) = scene_bytes(&root, logical, 2, Color::CANVAS);
        assert!(
            gpu == cpu,
            "full-shelf scene diverged (max channel delta {})",
            max_channel_delta(&gpu, &cpu)
        );
        let display = Runtime::new().display_frame(&root, logical);
        let mut gpu = OffscreenGpu::new(1000, 250).expect("offscreen gpu");
        gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &RawImages::default());
        assert_eq!(gpu.atlas.images.len() + gpu.atlas.dedicated.len(), 70, "every photo is somewhere");
        assert!(!gpu.atlas.dedicated.is_empty(), "the overflow took textures of its own");
    }

    // MARK: - Feeds

    /// A `w`×`h` gradient as the next frame of `feed`, `phase` in blue.
    fn feed_frame(feed: &ImageFeed, (w, h): (u32, u32), phase: u8) {
        let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[
                    ((x * 255) / w.max(1)) as u8,
                    ((y * 255) / h.max(1)) as u8,
                    phase,
                    255,
                ]);
            }
        }
        feed.push((w, h), rgba);
    }

    /// Every channel within `max_delta` — the gate for a picture the two
    /// roads SCALE. Both filter bilinear in their own arithmetic, so
    /// nearly every pixel may sit a step apart and `assert_close`'s one
    /// percent rule is not the question here; byte equality at 1:1 is
    /// asserted on its own.
    fn assert_filtered_close(gpu: &[u8], cpu: &[u8], max_delta: u8, label: &str) {
        assert_eq!(gpu.len(), cpu.len(), "{label}: byte lengths differ");
        let worst = max_channel_delta(gpu, cpu);
        assert!(worst <= max_delta, "{label}: worst channel delta {worst} (allowed {max_delta})");
    }

    #[test]
    fn a_feed_at_one_to_one_matches_the_raster_byte_for_byte() {
        if !device_present() {
            return;
        }
        let feed = ImageFeed::new();
        feed_frame(&feed, (64, 48), 7);
        // 32×24 pt at scale 2 is 64×48 px: the picture's own size, and
        // a linear sampler on a texel centre reads the texel
        let root = image(&feed).resizable().frame(32.0, 24.0);
        let (gpu, cpu) = scene_bytes(&root, Size { width: 40.0, height: 30.0 }, 2, Color::CANVAS);
        assert!(
            gpu == cpu,
            "a 1:1 feed diverged (max channel delta {})",
            max_channel_delta(&gpu, &cpu)
        );
    }

    #[test]
    fn a_feed_scaled_up_and_down_matches_within_tolerance() {
        if !device_present() {
            return;
        }
        let feed = ImageFeed::new();
        feed_frame(&feed, (32, 24), 7);
        // 4× up, covering a box of another shape (the cover's own clip
        // cuts it), and ½× down beside it
        let root = hstack((
            image(&feed).resizable().aspect_ratio(ContentMode::Fill).frame(64.0, 30.0),
            image(&feed).resizable().frame(8.0, 6.0),
        ));
        let (gpu, cpu) = scene_bytes(&root, Size { width: 100.0, height: 60.0 }, 2, Color::CANVAS);
        assert_filtered_close(&gpu, &cpu, 3, "scaled feed");
    }

    #[test]
    fn a_feed_keeps_one_texture_across_many_generations() {
        if !device_present() {
            return;
        }
        let feed = ImageFeed::new();
        let engine = RawImages::default();
        let mut gpu = OffscreenGpu::new(640, 480).expect("offscreen gpu");
        for generation in 0..100u8 {
            feed_frame(&feed, (64, 48), generation);
            let runtime = Runtime::new();
            let display = runtime.display_frame(
                &image(&feed).resizable().frame(300.0, 200.0),
                Size { width: 320.0, height: 240.0 },
            );
            gpu.present_nowait(&display, 2, Color::CANVAS, &PixelFont, &engine);
        }
        gpu.drain();
        assert_eq!(gpu.atlas.live.len(), 1, "one live texture for one feed");
        assert!(gpu.atlas.dedicated.is_empty(), "a feed never mints a dedicated texture");
        assert_eq!(gpu.ground.textures.len(), 1, "and the ground holds exactly it");
        assert_eq!(gpu.atlas.reset_walk, 0, "no walk ever reset the atlas");
    }

    #[test]
    fn a_feed_beside_a_crowd_never_drains() {
        if !device_present() {
            return;
        }
        // twelve photos over the dedicated cap, warm after the first
        // frame, and a feed changing under them: the collector is asked
        // only when something new wants a dedicated texture — a feed is
        // not that, however many frames it brings
        let feed = ImageFeed::new();
        let engine = RawImages::default();
        let mut gpu = OffscreenGpu::new(1200, 600).expect("offscreen gpu");
        for generation in 0..20u8 {
            feed_frame(&feed, (64, 48), generation);
            let runtime = Runtime::new();
            let display = runtime.display_frame(
                &vstack((crowd_scene(10), image(&feed).resizable().frame(200.0, 150.0))),
                Size { width: 600.0, height: 300.0 },
            );
            gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &engine);
        }
        assert_eq!(gpu.atlas.dedicated.len(), 12, "the crowd keeps its textures");
        assert_eq!(gpu.atlas.live.len(), 1);
        assert_eq!(gpu.atlas.reset_walk, 0, "twenty frames of feed never asked the collector");
    }

    #[test]
    fn an_idle_feed_retires() {
        if !device_present() {
            return;
        }
        let feed = ImageFeed::new();
        feed_frame(&feed, (16, 16), 1);
        let engine = RawImages::default();
        let mut gpu = OffscreenGpu::new(200, 200).expect("offscreen gpu");
        let shown = Runtime::new().display_frame(
            &image(&feed).resizable().frame(50.0, 50.0),
            Size { width: 100.0, height: 100.0 },
        );
        gpu.present_wait(&shown, 2, Color::CANVAS, &PixelFont, &engine);
        assert_eq!(gpu.atlas.live.len(), 1);
        let empty = Runtime::new()
            .display_frame(&spacer().frame(100.0, 100.0), Size { width: 100.0, height: 100.0 });
        for _ in 0..=bunny_ui::gpu::walk::LIVE_IDLE_WALKS {
            gpu.present_wait(&empty, 2, Color::CANVAS, &PixelFont, &engine);
        }
        assert!(gpu.atlas.live.is_empty(), "the texture was given back");
        assert!(gpu.ground.textures.is_empty(), "and the ground released it");
    }

    // MARK: - Icons

    const MARK_PATH: &[bunny_ui::icon::Verb] = &[
        bunny_ui::icon::Verb::Move(4.0, 12.0),
        bunny_ui::icon::Verb::Line(10.0, 18.0),
        bunny_ui::icon::Verb::Line(20.0, 6.0),
    ];
    const DISC_PATH: &[bunny_ui::icon::Verb] = &[
        bunny_ui::icon::Verb::Move(12.0, 2.0),
        bunny_ui::icon::Verb::Cubic(17.5, 2.0, 22.0, 6.5, 22.0, 12.0),
        bunny_ui::icon::Verb::Cubic(22.0, 17.5, 17.5, 22.0, 12.0, 22.0),
        bunny_ui::icon::Verb::Cubic(6.5, 22.0, 2.0, 17.5, 2.0, 12.0),
        bunny_ui::icon::Verb::Cubic(2.0, 6.5, 6.5, 2.0, 12.0, 2.0),
        bunny_ui::icon::Verb::Close,
    ];
    const MARK_GLYPH: bunny_ui::icon::Glyph = bunny_ui::icon::Glyph {
        draws: &[bunny_ui::icon::Draw {
            paint: bunny_ui::icon::Paint::Stroke { width: 2.0 },
            path: MARK_PATH, tint: None,
        }],
    };
    const DISC_GLYPH: bunny_ui::icon::Glyph = bunny_ui::icon::Glyph {
        draws: &[bunny_ui::icon::Draw {
            paint: bunny_ui::icon::Paint::Fill(bunny_ui::icon::Rule::NonZero),
            path: DISC_PATH, tint: None,
        }],
    };
    const MARK: bunny_ui::icon::Symbol = bunny_ui::icon::Symbol::new("test.mark", &MARK_GLYPH);
    const DISC: bunny_ui::icon::Symbol = bunny_ui::icon::Symbol::new("test.disc", &DISC_GLYPH);

    fn icon_scene() -> impl View {
        // two glyphs, three tints, two sizes — natural beside text,
        // exact through the frame idiom
        vstack((
            icon(MARK),
            icon(MARK).foreground_color(Color::hex(0x3366AA)),
            icon(DISC).foreground_color(Color::hex(0xAA3322)),
            icon(DISC).resizable().frame(32.0, 32.0),
            text("beside").foreground_color(Color::hex(0x222222)),
        ))
        .spacing(4.0)
    }

    /// A box that draws ONE ramped path — the escape hatch's road to
    /// the sprite atlas, with the ink read per pixel instead of once.
    struct RampedMark;

    impl bunny_ui::prelude::CustomElement for RampedMark {
        fn paint(
            &self,
            ctx: &bunny_ui::prelude::PaintCtx,
            painter: &mut bunny_ui::prelude::Painter,
        ) {
            use bunny_ui::icon::{Paint, Rule, Verb};
            let (w, h) = (ctx.size().width as f32, ctx.size().height as f32);
            let verbs = [
                Verb::Move(2.0, 2.0),
                Verb::Line(w - 2.0, 2.0),
                Verb::Line(w - 2.0, h - 2.0),
                Verb::Line(2.0, h - 2.0),
                Verb::Close,
            ];
            painter.path(
                &verbs,
                Paint::Fill(Rule::NonZero),
                bunny_ui::layout::Gradient::linear(
                    Color::hex(0xDD2233),
                    Color::hex(0x2233DD),
                )
                .direction(
                    bunny_ui::layout::UnitPoint::TOP_LEADING,
                    bunny_ui::layout::UnitPoint::BOTTOM_TRAILING,
                ),
            );
        }
    }

    #[test]
    fn a_ramped_path_matches_the_cpu_byte_for_byte() {
        if !device_present() {
            return;
        }
        // the ramp is resolved and sampled ONCE, by the house, into the
        // tile both pipelines then blit — so a gradient inside a traced
        // path needs no shader on either side, and parity stays exact
        let root = bunny_ui::prelude::custom(RampedMark).frame(80.0, 48.0);
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 100.0, height: 60.0 }, 2, Color::CANVAS);
        assert!(
            gpu == cpu,
            "ramped path diverged (max channel delta {})",
            max_channel_delta(&gpu, &cpu)
        );
    }

    #[test]
    fn icons_match_the_cpu_byte_for_byte() {
        if !device_present() {
            return;
        }
        // the FIRST primitive with exact parity: the house rasterizes
        // the glyph once and both pipelines blit those same bytes — a
        // 1:1 texel read on the GPU, a straight blit on the CPU. Not
        // assert_close: assert_eq.
        let (gpu, cpu) =
            scene_bytes(&icon_scene(), Size { width: 120.0, height: 160.0 }, 2, Color::CANVAS);
        assert!(
            gpu == cpu,
            "icon scene diverged (max channel delta {})",
            max_channel_delta(&gpu, &cpu)
        );
    }

    #[test]
    fn a_warm_icon_frame_reuses_every_upload() {
        if !device_present() {
            return;
        }
        let runtime = Runtime::new();
        let root = icon_scene();
        let display = runtime.display_frame(&root, Size { width: 120.0, height: 160.0 });
        let engine = RawImages::default();
        let mut gpu = OffscreenGpu::new(240, 320).expect("offscreen gpu");
        gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &engine);
        let first = gpu.atlas_footprint();
        assert!(first.0 >= 4, "four tinted tiles at least: {first:?}");
        gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &engine);
        assert_eq!(first, gpu.atlas_footprint(), "the tinted keys cache, never thrash");
    }

    #[test]
    fn an_ultra_wide_image_never_touches_the_shelf() {
        if !device_present() {
            return;
        }
        // 2100pt at scale 2 = 4200 physical — wider than the atlas can
        // ever grow; the dedicated path must carry it without a single
        // reset-retry (the old livelock shape)
        let root = image(gradient_source(3)).resizable().frame(2100.0, 60.0);
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 400.0, height: 100.0 }, 2, Color::CANVAS);
        assert!(gpu == cpu, "ultra-wide image diverged");
        assert!(
            gpu.chunks_exact(4).any(|pixel| pixel[..3] != [0xF2, 0xF3, 0xF7]),
            "the image painted through the dedicated texture"
        );
    }

    // MARK: - Liquid glass

    fn glass_scene(glass: bunny_ui::layout::Glass, radius: f64) -> impl View {
        // stripes make the blur legible and the lens unmistakable — a
        // pane over a flat colour proves nothing
        let bars = for_each(
            (0..20).collect::<Vec<i32>>(),
            |index: &i32| index.to_string(),
            |index| {
                empty()
                    .frame_width(240.0)
                    .frame_height(8.0)
                    .background_color(if index % 2 == 0 {
                        Color::hex(0x102A64)
                    } else {
                        Color::hex(0xE8D14A)
                    })
            },
        )
        .vertical();
        zstack!((
            bars,
            empty().frame(150.0, 90.0).corner_radius(radius).glass(glass),
        ))
    }

    /// The parity gate for glass: the material is a blur, a bilinear
    /// sample and a saturate, resolved in f64 on one side and f32 on the
    /// other, so it answers CLOSE, never equal. What it must not do is
    /// answer differently in SHAPE — the tolerance is per channel and
    /// the share of channels beyond one step is what would catch a lens
    /// that bends the wrong way.
    fn assert_glass_close(gpu: &[u8], cpu: &[u8], max_delta: u8, share_beyond: f64, label: &str) {
        assert_eq!(gpu.len(), cpu.len(), "{label}: byte lengths differ");
        let mut worst = 0u8;
        let mut beyond = 0usize;
        for (a, b) in gpu.iter().zip(cpu.iter()) {
            let delta = a.abs_diff(*b);
            worst = worst.max(delta);
            if delta > 1 {
                beyond += 1;
            }
        }
        let share = beyond as f64 / gpu.len() as f64;
        assert!(
            worst <= max_delta,
            "{label}: worst channel delta {worst} (allowed {max_delta}), {:.3}% beyond one",
            share * 100.0
        );
        assert!(
            share <= share_beyond,
            "{label}: {:.3}% of channels beyond one step (allowed {:.3}%)",
            share * 100.0,
            share_beyond * 100.0
        );
    }

    #[test]
    fn the_material_matches_the_raster() {
        if !device_present() {
            return;
        }
        use bunny_ui::layout::Glass;
        for (label, glass, radius) in [
            ("regular", Glass::regular(), 24.0),
            // the pure lens: the pyramid's own floor for a blur and a
            // violent bend — this is the one that catches a rim that
            // pinches instead of magnifying
            (
                "lens",
                Glass::regular().blur(0.0).refraction(20.0, 32.0).tint(Color::rgba(255, 255, 255, 12)),
                30.0,
            ),
            // the fringe: three samples per pixel instead of one
            ("fringe", Glass::regular().chromatic(0.35), 18.0),
            // a flat pane, and the deepest level of the pyramid
            ("frosted", Glass::frosted(), 12.0),
            // the rim alone, on a square pane: no corner to hide behind
            (
                "rim",
                Glass::regular().refraction(0.0, 0.0).highlight(Color::WHITE, 5.0, 1.0),
                0.0,
            ),
            // the touch lights
            (
                "touch",
                Glass::regular().sheen(0.1).spot(bunny_ui::layout::UnitPoint::CENTER, 0.6, 0.4),
                20.0,
            ),
        ] {
            let root = glass_scene(glass, radius);
            let (gpu, cpu) =
                scene_bytes(&root, Size { width: 240.0, height: 160.0 }, 2, Color::CANVAS);
            // measured: the flat materials answer within TWO and the
            // bending ones within three — a lens multiplies the f32/f64
            // gap by how steep the scene is where it samples
            assert_glass_close(&gpu, &cpu, 3, 0.005, label);
        }
    }

    /// A pane inside a pane, over a ramp. `blend` on the inner one says
    /// whether it reads the scene as it stands or shares the outer one's
    /// capture.
    fn pane_in_a_pane(blend: bunny_ui::layout::BackgroundBlend) -> impl View {
        use bunny_ui::layout::Glass;
        let inner = empty()
            .frame(90.0, 60.0)
            .corner_radius(18.0)
            .glass(Glass::regular().tint(Color::rgba(40, 90, 255, 70)))
            .background_blend(blend);
        zstack!((
            empty()
                .frame_width(240.0)
                .frame_height(160.0)
                .background_gradient(bunny_ui::layout::Gradient::linear(
                    Color::hex(0x102A64),
                    Color::hex(0xE8D14A),
                )),
            zstack!((empty().frame(180.0, 110.0), inner))
                .corner_radius(28.0)
                .glass(Glass::regular().tint(Color::rgba(255, 60, 40, 110))),
        ))
    }

    /// A pane that shares draws from the pyramid the pane around it had
    /// built, and no new one: the GPU and the raster agree on what that
    /// scene was, and it is not the scene a pane over a pane compounds.
    #[test]
    fn a_pane_that_shares_matches_the_raster() {
        if !device_present() {
            return;
        }
        use bunny_ui::layout::BackgroundBlend;
        let size = Size { width: 240.0, height: 160.0 };
        let (gpu, cpu) = scene_bytes(&pane_in_a_pane(BackgroundBlend::Replace), size, 2, Color::CANVAS);
        assert_glass_close(&gpu, &cpu, 6, 0.015, "a pane that shares");
        let (stacked, _) = scene_bytes(&pane_in_a_pane(BackgroundBlend::Over), size, 2, Color::CANVAS);
        // at the centre the shared pane has the outer one's red tint under
        // it no longer: the two pictures are far apart there
        let centre = (160 * 480 + 240) * 4;
        let apart = gpu[centre].abs_diff(stacked[centre]);
        assert!(apart > 30, "the outer tint is gone from under the pane that shares: {apart}");
    }

    /// A pane over a ground that is not solid takes the place of what it
    /// covers, on the GPU by the pane's own blend as in the raster: the
    /// alpha it leaves is the tint over the blurred ground, once.
    #[test]
    fn the_material_takes_its_place_over_a_clear_ground() {
        if !device_present() {
            return;
        }
        use bunny_ui::layout::Glass;
        // bars narrower than the pane: its two ends lie over bare ground
        let bars = for_each(
            (0..20).collect::<Vec<i32>>(),
            |index: &i32| index.to_string(),
            |index| {
                empty().frame_width(110.0).frame_height(8.0).background_color(if index % 2 == 0 {
                    Color::hex(0x102A64)
                } else {
                    Color::hex(0xE8D14A)
                })
            },
        )
        .vertical();
        let root = zstack!((bars, empty().frame(170.0, 90.0).corner_radius(20.0).glass(Glass::frosted())));
        let canvas = Color::rgba(16, 16, 20, 120);
        let (gpu, cpu) =
            translucent_scene_bytes(&root, Size { width: 240.0, height: 160.0 }, 2, canvas);
        assert_glass_close(&gpu, &cpu, 6, 0.02, "a pane over a clear ground");
        // the left end of the pane lies over bare ground, with the bars'
        // blur reaching in: more solid than the ground, never solid, and
        // the alpha the raster leaves there
        let end = (160 * 480 + 90) * 4 + 3;
        assert!(gpu[end] > 120 && gpu[end] < 250, "the pane is not solid there: {}", gpu[end]);
        assert!(gpu[end].abs_diff(cpu[end]) <= 6, "and it is the raster's: {} vs {}", gpu[end], cpu[end]);
        // outside the pane the ground keeps its own alpha
        assert_eq!(gpu[3], 120);
    }

    #[test]
    fn stacked_panes_each_read_the_one_below() {
        if !device_present() {
            return;
        }
        // two panes that OVERLAP must not share one capture of the
        // scene: the upper one would sample a blur taken before the
        // lower one existed, and the glass under it would vanish
        use bunny_ui::layout::Glass;
        let root = zstack!((
            empty()
                .frame_width(240.0)
                .frame_height(160.0)
                .background_gradient(bunny_ui::layout::Gradient::linear(
                    Color::hex(0x102A64),
                    Color::hex(0xE8D14A),
                )),
            empty().frame(180.0, 110.0).corner_radius(28.0).glass(Glass::regular()),
            empty().frame(90.0, 60.0).corner_radius(18.0).glass(Glass::clear()),
        ));
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 240.0, height: 160.0 }, 2, Color::CANVAS);
        // a pane over a pane compounds: the upper one samples a scene
        // that already carries the lower one's own difference
        assert_glass_close(&gpu, &cpu, 6, 0.015, "stacked panes");
    }

    #[test]
    fn cards_carrying_their_words_each_build_their_own_window_of_the_pyramid() {
        if !device_present() {
            return;
        }
        // the words on a card close its batch, so every card builds its
        // pyramid over its own window of the SAME textures — a window
        // short of what the card reads would show the card before's
        // leftovers at this one's rim. An odd viewport, a card cut by the
        // edge and one that bends and fringes put the margins at their
        // limits
        use bunny_ui::layout::{Corners, DrawCommand, Glass, Point, Rect};
        let at = |x: f64, y: f64, w: f64, h: f64| Rect {
            origin: Point { x, y },
            size: Size { width: w, height: h },
        };
        let (width, height) = (241, 161);
        let mut commands = Vec::new();
        for row in 0..21 {
            commands.push(DrawCommand::FillRect {
                rect: at(0.0, f64::from(row) * 8.0, 241.0, 8.0),
                color: if row % 2 == 0 { Color::hex(0x102A64) } else { Color::hex(0xE8D14A) },
                corner_radius: Corners::ZERO,
            });
        }
        for column in 0..12 {
            commands.push(DrawCommand::FillRect {
                rect: at(f64::from(column) * 21.0, 0.0, 6.0, 161.0),
                color: Color::rgba(200, 40, 90, 160),
                corner_radius: Corners::ZERO,
            });
        }
        for (glass, card) in [
            (Glass::regular(), at(8.0, 10.0, 70.0, 50.0)),
            (Glass::clear().chromatic(0.4), at(92.0, 14.0, 80.0, 60.0)),
            (Glass::frosted(), at(196.0, 88.0, 70.0, 60.0)),
            (Glass::regular().refraction(10.0, 14.0), at(26.0, 98.0, 90.0, 50.0)),
        ] {
            commands.push(DrawCommand::Backdrop {
                rect: card,
                glass: glass.resolve(card),
                corner_radius: Corners::all(12.0),
            });
            commands.push(DrawCommand::FillRect {
                rect: at(card.origin.x + 10.0, card.origin.y + 10.0, 24.0, 6.0),
                color: Color::rgba(255, 255, 255, 220),
                corner_radius: Corners::all(3.0),
            });
        }
        let display = DisplayList::from(commands);
        let cpu = rasterize_with(&display, width, height, 1, Color::CANVAS, &PixelFont, &RawImages::default())
            .to_rgba_bytes();
        let mut gpu = OffscreenGpu::new(width, height).expect("offscreen gpu");
        gpu.present_wait(&display, 1, Color::CANVAS, &PixelFont, &RawImages::default());
        assert_glass_close(&gpu.read_rgba(), &cpu, 3, 0.005, "cards");
    }

    #[test]
    fn a_pane_fading_lands_as_much_of_itself_as_the_cpu_does() {
        if !device_present() {
            return;
        }
        // a pane faded under an opacity is that much of itself over the
        // scene: the GPU's composite scales the pane's alpha where the CPU
        // scales its coverage, and the two must land the same pixels. One
        // pane at none draws nothing at all
        use bunny_ui::layout::{Corners, DrawCommand, Glass, Point, Rect};
        let at = |x: f64, y: f64, w: f64, h: f64| Rect {
            origin: Point { x, y },
            size: Size { width: w, height: h },
        };
        let (width, height) = (200, 120);
        let mut commands = Vec::new();
        for column in 0..25 {
            commands.push(DrawCommand::FillRect {
                rect: at(f64::from(column) * 8.0, 0.0, 4.0, 120.0),
                color: if column % 2 == 0 { Color::hex(0x102A64) } else { Color::hex(0xE8D14A) },
                corner_radius: Corners::ZERO,
            });
        }
        for (opacity, card) in [
            (0.0, at(8.0, 10.0, 50.0, 40.0)),
            (0.25, at(72.0, 10.0, 50.0, 40.0)),
            (0.5, at(136.0, 10.0, 50.0, 40.0)),
            (0.8, at(40.0, 66.0, 120.0, 44.0)),
        ] {
            let mut glass = Glass::frosted().resolve(card);
            glass.opacity = opacity;
            commands.push(DrawCommand::Backdrop { rect: card, glass, corner_radius: Corners::all(10.0) });
        }
        let display = DisplayList::from(commands);
        let cpu = rasterize_with(&display, width, height, 1, Color::CANVAS, &PixelFont, &RawImages::default())
            .to_rgba_bytes();
        let mut gpu = OffscreenGpu::new(width, height).expect("offscreen gpu");
        gpu.present_wait(&display, 1, Color::CANVAS, &PixelFont, &RawImages::default());
        assert_glass_close(&gpu.read_rgba(), &cpu, 3, 0.005, "fading panes");
    }

    #[test]
    fn the_rows_of_one_frosted_shape_read_one_capture() {
        if !device_present() {
            return;
        }
        // a speech bubble's tail cut into rows, as FlexSuite draws it:
        // each row a tall frosted pane clipped to its own row, its clear
        // background after it. The GPU draws the rows as one batch over
        // one capture; the CPU reads the scene row by row, so each row's
        // blur carries the frost of the rows above it. The gap is that,
        // and only that: small, and bounded here
        use bunny_ui::layout::{Corners, DrawCommand, Glass, Point, Rect};
        let at = |x: f64, y: f64, w: f64, h: f64| Rect {
            origin: Point { x, y },
            size: Size { width: w, height: h },
        };
        let (width, height) = (240, 160);
        let mut commands = Vec::new();
        for row in 0..20 {
            commands.push(DrawCommand::FillRect {
                rect: at(0.0, f64::from(row) * 8.0, 240.0, 8.0),
                color: if row % 2 == 0 { Color::hex(0x102A64) } else { Color::hex(0xE8D14A) },
                corner_radius: Corners::ZERO,
            });
        }
        for column in 0..12 {
            commands.push(DrawCommand::FillRect {
                rect: at(f64::from(column) * 20.0, 0.0, 6.0, 160.0),
                color: Color::rgba(200, 40, 90, 160),
                corner_radius: Corners::ZERO,
            });
        }
        let frost = Glass::regular()
            .blur(18.0)
            .tint(Color::rgba(255, 255, 255, 0))
            .refraction(0.0, 0.0)
            .highlight(Color::WHITE, 0.0, 0.0)
            .saturation(1.0);
        for row in 0..30 {
            let y = 60.0 + f64::from(row);
            let reach = 30.0 - f64::from(row);
            let piece = at(120.0 - reach, y - 20.0, 2.0 * reach + 10.0, 41.0);
            commands.push(DrawCommand::PushClip { rect: at(0.0, y, 240.0, 1.0), corner_radius: Corners::ZERO });
            commands.push(DrawCommand::Backdrop {
                rect: piece,
                glass: frost.resolve(piece),
                corner_radius: Corners::ZERO,
            });
            commands.push(DrawCommand::FillRect {
                rect: piece,
                color: Color::rgba(255, 255, 255, 0),
                corner_radius: Corners::ZERO,
            });
            commands.push(DrawCommand::PopClip);
        }
        let display = DisplayList::from(commands);
        let cpu = rasterize_with(&display, width, height, 1, Color::CANVAS, &PixelFont, &RawImages::default())
            .to_rgba_bytes();
        let mut gpu = OffscreenGpu::new(width, height).expect("offscreen gpu");
        gpu.present_wait(&display, 1, Color::CANVAS, &PixelFont, &RawImages::default());
        // measured: within 5 of the row-by-row answer, 0.9% of channels
        // beyond one step. Drawn a batch a row, the GPU matched within 1
        assert_glass_close(&gpu.read_rgba(), &cpu, 6, 0.012, "rows of one shape");
    }

    /// The wrapper's lifetime is observable independently of the pixels:
    /// a weak Objective-C reference must clear while the visible IOSurface
    /// remains usable. No window, sleeps or private Metal selectors needed.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_landed_frame_keeps_pixels_without_retaining_its_drawable() {
        if !device_present() {
            return;
        }
        unsafe extern "C" {
            fn objc_initWeak(location: *mut Id, object: Id) -> Id;
            fn objc_destroyWeak(location: *mut Id);
            fn IOSurfaceGetWidth(surface: Id) -> usize;
        }
        unsafe {
            let outer = objc_autoreleasePoolPush();
            let device = MTLCreateSystemDefaultDevice();
            let layer = msg_id(msg_id(class("CAMetalLayer"), sel("alloc")), sel("init"));
            msg_void_id(layer, sel("setDevice:"), device);
            msg_void_u64(layer, sel("setPixelFormat:"), PIXEL_FORMAT_BGRA8);
            msg_void_size(layer, sel("setDrawableSize:"), CGSize { width: 8.0, height: 8.0 });
            let mut frames = Drawables::default();
            let pool = objc_autoreleasePoolPush();
            let drawable = msg_id(layer, sel("nextDrawable"));
            assert!(!drawable.is_null());
            let mut weak = null_mut();
            objc_initWeak(&mut weak, drawable);
            frames.take(msg_id(drawable, sel("texture")));
            frames.presented(drawable);
            objc_autoreleasePoolPop(pool);
            assert!(!weak.is_null(), "the pending presentation owns its wrapper");
            if let Some(ShownSurface::Presenting { at, .. }) = &mut frames.shown {
                *at -= PRESENT_LANDS_IN;
            }
            // A prior refused purge must not keep this wrapper alive.
            frames.declined = true;
            assert!(frames.offer(false));
            assert!(weak.is_null(), "a landed frame releases its drawable wrapper");
            let surface = frames.shown.as_mut().and_then(|shown| shown.settled()).unwrap();
            assert!(!surface.is_null());
            assert_eq!(IOSurfaceGetWidth(surface), 8, "the visible pixels remain owned");
            assert!(frames.offer(false), "repeated rest is already settled");
            frames.forget();
            assert!(frames.shown.is_none());
            objc_destroyWeak(&mut weak);
            msg_void(layer, sel("release"));
            msg_void(device, sel("release"));
            objc_autoreleasePoolPop(outer);
        }
    }

    #[test]
    fn a_purged_shared_atlas_preserves_other_textures_and_pixels() {
        if !device_present() {
            return;
        }
        let feed = ImageFeed::new();
        feed_frame(&feed, (8, 8), 7);
        let root = hstack((
            image(gradient_source(905)).resizable().frame(40.0, 130.0),
            image(&feed).resizable().frame(40.0, 40.0),
            text("scroll"),
        ));
        let display =
            Runtime::new().display_frame(&root, Size { width: 300.0, height: 160.0 });
        let mut gpu = OffscreenGpu::new(600, 320).expect("offscreen gpu");
        let images = RawImages::default();
        gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &images);
        let pixels = gpu.read_rgba();
        let textures: HashMap<_, _> =
            gpu.atlas.dedicated.iter().map(|(key, entry)| (*key, entry.id)).collect();
        assert!(!textures.is_empty() && !gpu.atlas.entries.is_empty());
        assert_eq!(gpu.atlas.live.len(), 1);
        for _ in 0..3 {
            unsafe {
                gpu.ground.rest();
                msg_u64_u64(gpu.ground.shared, sel("setPurgeableState:"), PURGEABLE_EMPTY);
                assert!(!gpu.ground.wake());
            }
            gpu.atlas.reset_shared();
            gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &images);
            assert!(gpu.read_rgba() == pixels, "restoring shared pixels preserves the frame");
            for (key, id) in &textures {
                assert_eq!(gpu.atlas.dedicated.get(key).map(|entry| entry.id), Some(*id));
            }
            assert_eq!(
                gpu.ground.staging[gpu.ground.slot].stages.len(),
                0,
                "unchanged feeds need no upload"
            );
        }
    }

    #[test]
    fn a_resting_atlas_is_offered_back_and_a_purged_one_says_so() {
        if !device_present() {
            return;
        }
        unsafe {
            let device = MTLCreateSystemDefaultDevice();
            let mut ground = MetalGround::new(device, PIXEL_FORMAT_RGBA8);
            // no atlas yet: resting offers nothing, waking finds nothing lost
            ground.rest();
            assert!(!ground.volatile, "no texture, nothing to offer");
            assert!(ground.wake());
            assert!(ground.ensure_shared(256));
            // at rest the texture is volatile; asked back untouched, it kept its tiles
            ground.rest();
            assert!(ground.volatile);
            assert!(ground.wake(), "nothing took the atlas: its tiles stand");
            assert!(!ground.volatile);
            // the system takes it (Empty is what a purge leaves): the wake says so
            ground.rest();
            msg_u64_u64(ground.shared, sel("setPurgeableState:"), PURGEABLE_EMPTY);
            assert!(!ground.wake(), "a purged atlas is reported lost");
            // a dropped texture leaves no flag behind
            ground.rest();
            ground.drop_shared();
            assert!(!ground.volatile);
            drop(ground);
            msg_void(device, sel("release"));
        }
    }
}
