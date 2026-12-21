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
const MIP_FILTER_NEAREST: u64 = 1;
const ADDRESS_CLAMP_TO_EDGE: u64 = 0;

const KIND_SOLID: u32 = 0;
const KIND_MASK: u32 = 1;
const KIND_TEXELS: u32 = 2;
const KIND_SAMPLED: u32 = 3;

#[allow(clashing_extern_declarations)]
#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    #[link_name = "objc_msgSend"]
    fn msg_id_id_id_u64(obj: Id, sel: Sel, a: Id, b: Id, c: u64) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_ptr_u64_u64(obj: Id, sel: Sel, a: *const c_void, b: u64, c: u64) -> Id;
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
}

/// What a draw needs: its boxes in paint order, its glyph masks packed into one atlas, and its
/// pictures.
#[derive(Debug, Default)]
struct Plan {
    quads: Vec<Quad>,
    masks: Vec<(Arc<Coverage>, (u32, u32))>,
    atlas: (u32, u32),
    /// Each with whether a box shows it smaller than it is, and samples its mipmaps.
    pictures: Vec<(Arc<Pixmap>, bool)>,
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

/// A straight color premultiplied as Skia's `SkColor4f::premul` does, from bytes scaled by
/// `1/255` in single precision.
#[allow(clippy::cast_lossless, reason = "bytes to single precision")]
fn premultiplied(color: Rgba, opacity: f32) -> [f32; 4] {
    let scale = 1.0f32 / 255.0;
    let alpha = color.a as f32 * scale * opacity;
    [color.r as f32 * scale * alpha, color.g as f32 * scale * alpha, color.b as f32 * scale * alpha, alpha]
}

impl Plan {
    /// The boxes `stream` draws into a target `size` pixels large whose top left lies at `origin`
    /// in the stream's pixels; none when it draws anything a box cannot.
    #[allow(clippy::cast_possible_truncation, reason = "boxes checked whole and small")]
    fn of(stream: &Stream, origin: (i64, i64), size: (u32, u32)) -> Result<Self, &'static str> {
        let surface = stream.surface();
        let (shift_x, shift_y) = match surface {
            Drawn::Cropped { window } => (i64::from(window.left), i64::from(window.top)),
            _ => (0, 0),
        };
        let area = surface.area();
        let mut clips = vec![[area.left, area.top, area.right, area.bottom]];
        let (ox, oy) = ((origin.0 + shift_x) as f64, (origin.1 + shift_y) as f64);
        let target = [ox, oy, ox + f64::from(size.0), oy + f64::from(size.1)];
        let mut plan = Self::default();
        let mut shelf = (0u32, 0u32, 0u32);
        for command in stream.commands() {
            let clip = *clips.last().ok_or("PopClip")?;
            let refused = command.kind();
            match command {
                Command::PushClip(area) => clips.push(meet(clip, [area.left, area.top, area.right, area.bottom])),
                Command::PopClip => {
                    clips.pop();
                    if clips.is_empty() {
                        return Err(refused);
                    }
                }
                Command::EnterTiles(_) | Command::LeaveTiles => {}
                Command::Fill { area, color } => {
                    let rect = meet([area.left, area.top, area.right, area.bottom], clip);
                    if empty(rect) || color.a == 0 || empty(meet(rect, target)) {
                        continue;
                    }
                    if !whole(rect) {
                        return Err(refused);
                    }
                    plan.push(meet(rect, target), target, [0.0; 4], premultiplied(*color, 1.0), KIND_SOLID, 0);
                }
                Command::Glyph { mask, left, top, color } => {
                    let (width, height) = (u32::try_from(mask.width).map_err(|_| refused)?, u32::try_from(mask.height).map_err(|_| refused)?);
                    let (left, top) = (*left as f64, *top as f64);
                    let rect = meet([left, top, left + f64::from(width), top + f64::from(height)], clip);
                    if empty(rect) || color.a == 0 || empty(meet(rect, target)) {
                        continue;
                    }
                    if !whole(rect) {
                        return Err(refused);
                    }
                    let at = match plan.masks.iter().find(|(kept, _)| Arc::ptr_eq(kept, mask)) {
                        Some((_, at)) => *at,
                        None => {
                            if shelf.0 + width > ATLAS_WIDTH {
                                shelf = (0, shelf.1 + shelf.2, 0);
                            }
                            if width > ATLAS_WIDTH || shelf.1 + height > ATLAS_HEIGHT {
                                return Err(refused);
                            }
                            let at = (shelf.0, shelf.1);
                            shelf = (shelf.0 + width, shelf.1, shelf.2.max(height));
                            plan.atlas = (plan.atlas.0.max(at.0 + width), plan.atlas.1.max(at.1 + height));
                            plan.masks.push((Arc::clone(mask), at));
                            at
                        }
                    };
                    let rect = meet(rect, target);
                    let texel = [f64::from(at.0) + rect[0] - left, f64::from(at.1) + rect[1] - top];
                    plan.push(rect, target, [texel[0] as f32, texel[1] as f32, 0.0, 0.0], premultiplied(*color, 1.0), KIND_MASK, 0);
                }
                Command::Pixels { image, left, top, alpha } => {
                    let (left, top) = (*left as f64, *top as f64);
                    let rect = [left, top, left + f64::from(image.width), top + f64::from(image.height)];
                    let opacity = f32::from(*alpha) / 255.0;
                    if !plan.texels(image, rect, rect, clip, target, opacity).ok_or(refused)? {
                        continue;
                    }
                }
                Command::Image { image, area, sampling: Sampling::Mipmap(_) } => {
                    let rect = [area.left, area.top, area.right, area.bottom];
                    let size = (rect[2] - rect[0], rect[3] - rect[1]);
                    let (width, height) = (f64::from(image.width), f64::from(image.height));
                    if !whole(rect) {
                        return Err(refused);
                    }
                    if size == (width, height) {
                        if !plan.texels(image, rect, rect, clip, target, 1.0).ok_or(refused)? {
                            continue;
                        }
                    } else {
                        let shown = meet(rect, clip);
                        if empty(shown) || empty(meet(shown, target)) {
                            continue;
                        }
                        if !whole(shown) {
                            return Err(refused);
                        }
                        let index = plan.picture(image);
                        // the level Skia picks: the smaller scale's, rounded down
                        let scale = (size.0 / width).min(size.1 / height);
                        #[allow(clippy::cast_sign_loss, reason = "a level below one is none")]
                        let level = if scale < 1.0 { (1.0 / scale).log2().floor() as u32 } else { 0 };
                        if level > 0 {
                            plan.pictures[index as usize].1 = true;
                        }
                        let shown = meet(shown, target);
                        let at = |value: f64, low: f64, span: f64| ((value - low) / span) as f32;
                        let uv = [
                            at(shown[0], rect[0], size.0),
                            at(shown[1], rect[1], size.1),
                            at(shown[2], rect[0], size.0),
                            at(shown[3], rect[1], size.1),
                        ];
                        plan.push(shown, target, uv, [1.0; 4], KIND_SAMPLED, index);
                        if let Some(quad) = plan.quads.last_mut() {
                            quad.pad[0] = level;
                        }
                    }
                }
                _ => return Err(refused),
            }
        }
        Ok(plan)
    }

    fn push(&mut self, rect: Box4, target: Box4, uv: [f32; 4], color: [f32; 4], kind: u32, picture: u32) {
        #[allow(clippy::cast_possible_truncation, reason = "whole pixels of a tile")]
        let rect = [
            (rect[0] - target[0]) as f32,
            (rect[1] - target[1]) as f32,
            (rect[2] - target[0]) as f32,
            (rect[3] - target[1]) as f32,
        ];
        self.quads.push(Quad { rect, uv, color, kind, picture, pad: [0; 2] });
    }

    fn picture(&mut self, image: &Arc<Pixmap>) -> u32 {
        let index = match self.pictures.iter().position(|(kept, _)| Arc::ptr_eq(kept, image)) {
            Some(index) => index,
            None => {
                self.pictures.push((Arc::clone(image), false));
                self.pictures.len() - 1
            }
        };
        u32::try_from(index).unwrap_or(u32::MAX)
    }

    /// A picture laid one texel a pixel over `rect`: false when nothing of it shows, none when
    /// a side it shows falls between pixels.
    #[allow(clippy::cast_possible_truncation, reason = "whole texels of a picture")]
    fn texels(&mut self, image: &Arc<Pixmap>, rect: Box4, at: Box4, clip: Box4, target: Box4, opacity: f32) -> Option<bool> {
        let shown = meet(rect, clip);
        if empty(shown) || opacity == 0.0 || empty(meet(shown, target)) {
            return Some(false);
        }
        if !whole(shown) || !whole(at) {
            return None;
        }
        let index = self.picture(image);
        let shown = meet(shown, target);
        let texel = [(shown[0] - at[0]) as f32, (shown[1] - at[1]) as f32, 0.0, 0.0];
        self.push(shown, target, texel, [opacity; 4], KIND_TEXELS, index);
        Some(true)
    }
}

/// Whether `stream` can be drawn on the GPU, whole.
pub fn draws(stream: &Stream) -> bool {
    let area = stream.surface().area();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a surface's size")]
    let size = ((area.right - area.left) as u32, (area.bottom - area.top) as u32);
    Plan::of(stream, (0, 0), size).is_ok()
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

struct Quad { float4 rect; float4 uv; float4 color; uint kind; uint picture; uint2 pad; };

struct Out {
    float4 position [[position]];
    float2 uv;
    float4 color [[flat]];
    float4 rect [[flat]];
    float4 texel [[flat]];
    uint kind [[flat]];
    uint level [[flat]];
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
    return out;
}

fragment float4 tile_fragment(Out in [[stage_in]], texture2d<float> atlas [[texture(0)]],
                              texture2d<float> picture [[texture(1)]], sampler smooth [[sampler(0)]]) {
    uint2 texel = uint2(in.position.xy - in.rect.xy + in.texel.xy);
    switch (in.kind) {
        case 0: return in.color;
        case 1: return in.color * atlas.read(texel).r;
        case 2: return picture.read(texel) * in.color.a;
        default: return picture.sample(smooth, in.uv, level(float(in.level))) * in.color.a;
    }
}
";

/// What every draw of the process uses, made at the first and let go of [`IDLE`] after the last.
struct Kit {
    channel: Arc<Channel>,
    pipeline: Id,
    sampler: Id,
}

unsafe impl Send for Kit {}
unsafe impl Sync for Kit {}

impl Drop for Kit {
    fn drop(&mut self) {
        unsafe {
            msg_void(self.sampler, sel("release"));
            msg_void(self.pipeline, sel("release"));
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
            let (pipeline, sampler) = made.inspect_err(|reason| eprintln!("bunny_ui tiles: {reason}")).ok()?;
            Some(Self { channel, pipeline, sampler })
        }
    }

    unsafe fn build(device: Id) -> Result<(Id, Id), String> {
        unsafe {
            let mut error: Id = null_mut();
            let library = msg_id_id_id_ptr(
                device,
                sel("newLibraryWithSource:options:error:"),
                ns_string(SHADERS),
                null_mut(),
                &mut error,
            );
            if library.is_null() {
                return Err(format!("shader compile failed: {}", error_message(error)));
            }
            let pipeline =
                build_pipeline(device, library, "tile_vertex", "tile_fragment", PIXEL_FORMAT_BGRA8, PassBlend::Premultiplied);
            msg_void(library, sel("release"));
            let pipeline = pipeline?;
            let descriptor = msg_id(msg_id(class("MTLSamplerDescriptor"), sel("alloc")), sel("init"));
            msg_void_u64(descriptor, sel("setMinFilter:"), FILTER_LINEAR);
            msg_void_u64(descriptor, sel("setMagFilter:"), FILTER_LINEAR);
            msg_void_u64(descriptor, sel("setMipFilter:"), MIP_FILTER_NEAREST);
            msg_void_u64(descriptor, sel("setSAddressMode:"), ADDRESS_CLAMP_TO_EDGE);
            msg_void_u64(descriptor, sel("setTAddressMode:"), ADDRESS_CLAMP_TO_EDGE);
            let sampler = msg_id_arg(device, sel("newSamplerStateWithDescriptor:"), descriptor);
            msg_void(descriptor, sel("release"));
            if sampler.is_null() {
                msg_void(pipeline, sel("release"));
                return Err("no sampler".to_string());
            }
            Ok((pipeline, sampler))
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

/// Draws `plan` into `target`, a BGRA texture `size` pixels large, cleared first.
unsafe fn encode(kit: &Kit, plan: &Plan, target: Id, size: (u32, u32)) -> bool {
    let device = kit.channel.device;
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
        let blank = texture(device, PIXEL_FORMAT_RGBA8, (1, 1), &[0; 4], 4);
        let Some(blank) = blank else {
            return false;
        };
        let length = std::mem::size_of_val(plan.quads.as_slice());
        let quads = Owned(msg_id_ptr_u64_u64(
            device,
            sel("newBufferWithBytes:length:options:"),
            plan.quads.as_ptr().cast(),
            length.max(16) as u64,
            0,
        ));
        if quads.0.is_null() {
            return false;
        }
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
        let pass = msg_id(class("MTLRenderPassDescriptor"), sel("renderPassDescriptor"));
        let attachment = msg_id_u64(msg_id(pass, sel("colorAttachments")), sel("objectAtIndexedSubscript:"), 0);
        msg_void_id(attachment, sel("setTexture:"), target);
        msg_void_u64(attachment, sel("setLoadAction:"), LOAD_ACTION_CLEAR);
        msg_void_clear_color(attachment, sel("setClearColor:"), MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 0.0 });
        msg_void_u64(attachment, sel("setStoreAction:"), STORE_ACTION_STORE);
        let encoder = msg_id_arg(command, sel("renderCommandEncoderWithDescriptor:"), pass);
        if encoder.is_null() {
            return false;
        }
        msg_void_id(encoder, sel("setRenderPipelineState:"), kit.pipeline);
        msg_void_id_u64_u64(encoder, sel("setVertexBuffer:offset:atIndex:"), quads.0, 0, 0);
        #[allow(clippy::cast_precision_loss, reason = "a tile's size")]
        let extent = [size.0 as f32, size.1 as f32];
        msg_void_ptr_u64_u64(encoder, sel("setVertexBytes:length:atIndex:"), extent.as_ptr().cast(), 8, 1);
        msg_void_id_u64(encoder, sel("setFragmentTexture:atIndex:"), atlas.0, 0);
        msg_void_id_u64(encoder, sel("setFragmentSamplerState:atIndex:"), kit.sampler, 0);
        // runs of boxes that read the same picture, one draw each
        let mut start = 0;
        while start < plan.quads.len() {
            let reads = |quad: &Quad| matches!(quad.kind, KIND_TEXELS | KIND_SAMPLED).then_some(quad.picture);
            let picture = plan.quads[start..].iter().find_map(reads);
            let end = plan.quads[start..]
                .iter()
                .position(|quad| reads(quad).is_some_and(|other| Some(other) != picture))
                .map_or(plan.quads.len(), |at| start + at);
            let bound = picture.and_then(|index| pictures.get(index as usize)).map_or(blank.0, |made| made.0);
            msg_void_id_u64(encoder, sel("setFragmentTexture:atIndex:"), bound, 1);
            msg_void_u64x5(
                encoder,
                sel("drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"),
                PRIMITIVE_TRIANGLE,
                0,
                6,
                (end - start) as u64,
                start as u64,
            );
            start = end;
        }
        msg_void(encoder, sel("endEncoding"));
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
    fn a_fill_between_pixels_is_left_to_the_cpu() {
        let mut recorder = page(8, 8);
        recorder.push(Command::Fill { area: area(0.5, 0.0, 8.0, 8.0), color: Rgba::BLACK });
        assert!(!draws(&recorder.finish()));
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
