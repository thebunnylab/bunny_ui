//! Layers laid over one another by the GPU into a surface, in the integers the CPU lays them in,
//! so that both leave the same bytes. The fragment shader reads the pixel it lays over from the
//! tile memory, so nothing is copied to blend; a backdrop is blurred across and then down, each a
//! running sum. The surfaces of a frame go in one command buffer, waited for once.

use std::sync::Arc;

use bunny_ui::render::web::Kernel;

use super::*;
use crate::layers::Surface;

/// Pixels `(left, top, right, bottom)` of the surface laid into.
pub type Area = (i64, i64, i64, i64);

/// One thing laid over what a surface holds so far.
pub enum Step<'a> {
    /// The pixels of `surface`, stretched over `area`, where `within` shows them. An `opaque`
    /// one takes the place of what is under it.
    Surface { surface: &'a Surface, area: Area, within: Area, opaque: bool },
    /// One premultiplied BGRA color.
    Color { bgra: [u8; 4], within: Area },
    /// What is under `area` blurred in its place, seen mirrored past its edges.
    Backdrop { area: Area, kernel: Kernel },
}

/// An object made here, let go of when dropped.
struct Owned(Id);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { msg_void(self.0, sel("release")) };
    }
}

const KIND_COLOR: u32 = 0;
const KIND_PICTURE: u32 = 1;
const KIND_STRETCHED: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct Quad {
    within: [i32; 4],
    area: [i32; 4],
    color: [u32; 4],
    target: [i32; 2],
    kind: u32,
    opaque: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Blur {
    from: [i32; 2],
    onto: [i32; 2],
    size: [i32; 2],
    /// How many pixels a kernel reaches before its middle one, and how long it is.
    before: i32,
    span: i32,
    down: u32,
    taps: u32,
    bias: u32,
    factor: u32,
}

/// The pixels of a line one thread blurs. It first sums a kernel's length before them.
const RUN: usize = 128;

/// A kernel of three boxes as what enters and leaves three running sums: how long ago a pixel
/// was read, and how many times it is added, both wrapping. It is the third difference of the
/// weights, which is nothing nearly everywhere.
fn taps(weights: &[u32]) -> Vec<[u32; 2]> {
    let mut line = weights.to_vec();
    for _ in 0..3 {
        line.push(0);
        for at in (1..line.len()).rev() {
            line[at] = line[at].wrapping_sub(line[at - 1]);
        }
    }
    (0..).zip(line).filter(|(_, times)| *times != 0).map(|(ago, times)| [ago, times]).collect()
}

const SHADERS: &str = r"
#include <metal_stdlib>
using namespace metal;

constant int RUN = 128;

struct Quad { int4 within; int4 area; uint4 color; int2 target; uint kind; uint opaque; };
struct Blur { int2 from; int2 onto; int2 size; int before; int span; uint down; uint taps; uint bias; uint factor; };

vertex float4 quad_vertex(uint id [[vertex_id]], constant Quad& quad [[buffer(0)]]) {
    float2 at = float2(id & 1 ? quad.within.z : quad.within.x, id & 2 ? quad.within.w : quad.within.y);
    at = at / float2(quad.target) * 2.0 - 1.0;
    return float4(at.x, -at.y, 0.0, 1.0);
}

static uint4 bytes(float4 pixel) { return uint4(pixel * 255.0 + 0.5); }
static float4 unit(uint4 pixel) { return float4(pixel) / 255.0; }

// where a pixel's middle falls among the source's, in 1/256
static int3 along(int at, int from, int to, int length) {
    long place = (long(2 * (at - from) + 1) * length * 128) / max(to - from, 1) - 128;
    int held = int(clamp(place, 0L, long(length - 1) * 256));
    return int3(held / 256, min(held / 256 + 1, length - 1), held % 256);
}

static uint4 stretched(texture2d<float> picture, int2 at, int4 area) {
    int3 x = along(at.x, area.x, area.z, int(picture.get_width()));
    int3 y = along(at.y, area.y, area.w, int(picture.get_height()));
    uint right = uint(x.z), down = uint(y.z);
    uint4 upper = bytes(picture.read(uint2(x.x, y.x))) * (256 - right) + bytes(picture.read(uint2(x.y, y.x))) * right;
    uint4 lower = bytes(picture.read(uint2(x.x, y.y))) * (256 - right) + bytes(picture.read(uint2(x.y, y.y))) * right;
    return (upper * (256 - down) + lower * down + (1u << 15)) >> 16;
}

fragment float4 lay_fragment(float4 position [[position]], float4 held [[color(0)]],
                             constant Quad& quad [[buffer(0)]], texture2d<float> picture [[texture(0)]]) {
    int2 at = int2(position.xy);
    uint4 source = quad.color;
    if (quad.kind == 1) source = bytes(picture.read(uint2(at - quad.area.xy)));
    if (quad.kind == 2) source = stretched(picture, at, quad.area);
    if (quad.opaque != 0) return unit(source);
    uint4 rest = bytes(held) * (255 - source.w) + 128;
    return unit(min(source + ((rest + (rest >> 8)) >> 8), uint4(255)));
}

static int mirrored(int at, int length) {
    int offset = at % (2 * length);
    offset = offset < 0 ? offset + 2 * length : offset;
    return offset < length ? offset : 2 * length - 1 - offset;
}

kernel void blur_lines(uint2 at [[thread_position_in_grid]], constant Blur& blur [[buffer(0)]],
                       constant uint2* taps [[buffer(1)]], texture2d<float> picture [[texture(0)]],
                       texture2d<float, access::write> target [[texture(1)]]) {
    bool down = blur.down != 0;
    int length = down ? blur.size.y : blur.size.x;
    int line = int(at.y), start = int(at.x) * RUN;
    int end = min(start + RUN, length);
    // the first pixel the first sum holds: those before it count for nothing here
    int first = start + blur.before - blur.span + 1;
    uint4 one = 0, two = 0, three = 0;
    for (int out = first - blur.before; out < end; ++out) {
        int head = out + blur.before;
        for (uint tap = 0; tap < blur.taps; ++tap) {
            int place = head - int(taps[tap].x);
            if (place < first) break;
            place = mirrored(place, length);
            int2 from = blur.from + (down ? int2(line, place) : int2(place, line));
            one += bytes(picture.read(uint2(from))) * taps[tap].y;
        }
        two += one;
        three += two;
        if (out < start) continue;
        uint4 blurred = min(mulhi(three + blur.bias, uint4(blur.factor)), uint4(255));
        if (down) blurred.xyz = min(blurred.xyz, blurred.www);
        target.write(unit(blurred), uint2(blur.onto + (down ? int2(line, out) : int2(out, line))));
    }
}
";

/// Lays surfaces together: nothing is in them until [`Compositor::finish`] says so.
///
/// Holds the pipelines, and the texture the first pass of a blur draws into, kept for the next.
pub struct Compositor {
    lay: Owned,
    blur: Owned,
    between: Option<(Owned, (usize, usize))>,
    /// What was asked and not yet drawn.
    command: Option<Owned>,
    channel: Arc<channel::Channel>,
}

impl Compositor {
    /// `None` when there is no GPU, or none that reads the pixel it draws over.
    pub fn new() -> Option<Self> {
        let channel = channel::open()?;
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let made = Self::build(channel);
            objc_autoreleasePoolPop(pool);
            made.inspect_err(|reason| eprintln!("bunny_ui compositor: {reason}")).ok()
        }
    }

    unsafe fn build(channel: Arc<channel::Channel>) -> Result<Self, String> {
        unsafe {
            let mut error: Id = null_mut();
            let library = msg_id_id_id_ptr(
                channel.device,
                sel("newLibraryWithSource:options:error:"),
                ns_string(SHADERS),
                null_mut(),
                &mut error,
            );
            if library.is_null() {
                return Err(error_message(error));
            }
            let library = Owned(library);
            let lay =
                build_pipeline(channel.device, library.0, "quad_vertex", "lay_fragment", PIXEL_FORMAT_BGRA8, PassBlend::Off)?;
            let lay = Owned(lay);
            let lines = Owned(msg_id_arg(library.0, sel("newFunctionWithName:"), ns_string("blur_lines")));
            let blur =
                msg_id_id_ptr(channel.device, sel("newComputePipelineStateWithFunction:error:"), lines.0, &mut error);
            if blur.is_null() {
                return Err(error_message(error));
            }
            Ok(Self { lay, blur: Owned(blur), between: None, command: None, channel })
        }
    }

    unsafe fn command(&mut self) -> Option<Id> {
        if self.command.is_none() {
            let made = unsafe { msg_id(msg_id(self.channel.queue, sel("commandBuffer")), sel("retain")) };
            self.command = (!made.is_null()).then(|| Owned(made));
        }
        self.command.as_ref().map(|command| command.0)
    }

    /// A texture of at least `size` for what lies between the two passes of a blur.
    unsafe fn between(&mut self, size: (usize, usize)) -> Option<Id> {
        let held = self.between.as_ref().map_or((0, 0), |(_, held)| *held);
        if held.0 < size.0 || held.1 < size.1 {
            let size = (held.0.max(size.0), held.1.max(size.1));
            let made = unsafe {
                let descriptor = msg_id_u64_u64_u64_bool(
                    class("MTLTextureDescriptor"),
                    sel("texture2DDescriptorWithPixelFormat:width:height:mipmapped:"),
                    PIXEL_FORMAT_BGRA8,
                    size.0 as u64,
                    size.1 as u64,
                    0,
                );
                msg_void_u64(descriptor, sel("setUsage:"), TEXTURE_USAGE_SHADER_WRITE | TEXTURE_USAGE_SHADER_READ);
                msg_void_u64(descriptor, sel("setStorageMode:"), STORAGE_MODE_PRIVATE);
                msg_id_arg(self.channel.device, sel("newTextureWithDescriptor:"), descriptor)
            };
            if made.is_null() {
                return None;
            }
            self.between = Some((Owned(made), size));
        }
        self.between.as_ref().map(|(texture, _)| texture.0)
    }
}

fn narrow(area: Area) -> [i32; 4] {
    let side = |at: i64| i32::try_from(at).unwrap_or(if at < 0 { i32::MIN } else { i32::MAX });
    [side(area.0), side(area.1), side(area.2), side(area.3)]
}

/// The sides of `area`; `None` when it lies out of a target of `size` or holds nothing.
fn sides(area: Area, size: (usize, usize)) -> Option<(usize, usize)> {
    let inside = area.0 >= 0 && area.1 >= 0 && area.2 <= size.0 as i64 && area.3 <= size.1 as i64;
    (inside && area.0 < area.2 && area.1 < area.3).then(|| ((area.2 - area.0) as usize, (area.3 - area.1) as usize))
}

/// An encoder that draws into `target`, over what it holds unless `clear`.
unsafe fn encoder(command: Id, target: Id, load: u64) -> Id {
    unsafe {
        let pass = msg_id(class("MTLRenderPassDescriptor"), sel("renderPassDescriptor"));
        let attachment = msg_id_u64(msg_id(pass, sel("colorAttachments")), sel("objectAtIndexedSubscript:"), 0);
        msg_void_id(attachment, sel("setTexture:"), target);
        msg_void_u64(attachment, sel("setLoadAction:"), load);
        msg_void_u64(attachment, sel("setStoreAction:"), STORE_ACTION_STORE);
        msg_void_clear_color(
            attachment,
            sel("setClearColor:"),
            MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 0.0 },
        );
        msg_id_arg(command, sel("renderCommandEncoderWithDescriptor:"), pass)
    }
}

unsafe fn constants<T: Copy>(encoder: Id, message: &str, value: &[T], index: u64) {
    unsafe {
        msg_void_ptr_u64_u64(encoder, sel(message), value.as_ptr().cast(), std::mem::size_of_val(value) as u64, index);
    }
}

unsafe fn draw(encoder: Id, quad: Quad) {
    const TRIANGLE_STRIP: u64 = 4;
    unsafe {
        constants(encoder, "setVertexBytes:length:atIndex:", &[quad], 0);
        constants(encoder, "setFragmentBytes:length:atIndex:", &[quad], 0);
        msg_void_u64x3(encoder, sel("drawPrimitives:vertexStart:vertexCount:"), TRIANGLE_STRIP, 0, 4);
    }
}

impl Compositor {
    /// Has `target` hold `steps` laid in order over nothing. False when it could not be asked of
    /// the GPU: `target` is then to be written otherwise.
    pub fn compose(&mut self, target: &Surface, steps: &[Step<'_>]) -> bool {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let done = self.encode(target, steps).is_some();
            objc_autoreleasePoolPop(pool);
            done
        }
    }

    unsafe fn encode(&mut self, target: &Surface, steps: &[Step<'_>]) -> Option<()> {
        let device = self.channel.device;
        let size = target.size();
        unsafe {
            let command = self.command()?;
            let usage = TEXTURE_USAGE_RENDER_TARGET | TEXTURE_USAGE_SHADER_READ | TEXTURE_USAGE_SHADER_WRITE;
            let onto = Owned(strip::texture_for(device, target, usage)?);
            let mut load = LOAD_ACTION_CLEAR;
            let mut steps = steps.iter().peekable();
            let of = [size.0 as i32, size.1 as i32];
            while let Some(step) = steps.peek() {
                if let Step::Backdrop { area, kernel } = step {
                    if load == LOAD_ACTION_CLEAR {
                        return None;
                    }
                    self.blur((onto.0, size), *area, kernel)?;
                    steps.next();
                    continue;
                }
                let encoder = encoder(command, onto.0, load);
                load = LOAD_ACTION_LOAD;
                msg_void_id(encoder, sel("setRenderPipelineState:"), self.lay.0);
                let mut whole = true;
                while let Some(step) = steps.next_if(|step| !matches!(step, Step::Backdrop { .. })) {
                    whole &= lay(encoder, device, step, of).is_some();
                }
                msg_void(encoder, sel("endEncoding"));
                if !whole {
                    return None;
                }
            }
            Some(())
        }
    }

    unsafe fn blur(&mut self, (onto, size): (Id, (usize, usize)), area: Area, kernel: &Kernel) -> Option<()> {
        let (wide, tall) = sides(area, size)?;
        let (corner, taps) = ([area.0 as i32, area.1 as i32], taps(&kernel.weights));
        let count = kernel.weights.len();
        unsafe {
            let between = self.between((wide, tall))?;
            let encoder = msg_id(self.command()?, sel("computeCommandEncoder"));
            msg_void_id(encoder, sel("setComputePipelineState:"), self.blur.0);
            constants(encoder, "setBytes:length:atIndex:", &taps, 1);
            let passes = [(onto, corner, between, [0, 0], (wide, tall)), (between, [0, 0], onto, corner, (tall, wide))];
            for (down, (picture, from, target, to, (length, lines))) in (0..).zip(passes) {
                msg_void_id_u64(encoder, sel("setTexture:atIndex:"), picture, 0);
                msg_void_id_u64(encoder, sel("setTexture:atIndex:"), target, 1);
                let blur = Blur {
                    from,
                    onto: to,
                    size: [wide as i32, tall as i32],
                    before: (count - 1 - count / 2) as i32,
                    span: count as i32,
                    down,
                    taps: taps.len() as u32,
                    bias: kernel.bias,
                    factor: kernel.factor,
                };
                constants(encoder, "setBytes:length:atIndex:", &[blur], 0);
                let runs = MTLSize { width: length.div_ceil(RUN) as u64, height: lines as u64, depth: 1 };
                let group = MTLSize { width: 1, height: 32, depth: 1 };
                msg_void_dispatch(encoder, sel("dispatchThreads:threadsPerThreadgroup:"), runs, group);
            }
            msg_void(encoder, sel("endEncoding"));
        }
        Some(())
    }

    /// Draws all that was asked and waits for it: whether every surface holds its pixels.
    pub fn finish(&mut self) -> bool {
        let Some(command) = self.command.take() else {
            return true;
        };
        unsafe {
            msg_void(command.0, sel("commit"));
            msg_void(command.0, sel("waitUntilCompleted"));
            msg_u64(command.0, sel("status")) == STATUS_COMPLETED
        }
    }
}

/// Lays a surface or a color with the pipeline set.
unsafe fn lay(encoder: Id, device: Id, step: &Step<'_>, target: [i32; 2]) -> Option<()> {
    let quad = match step {
        Step::Surface { surface, area, within, opaque } => {
            let size = ((area.2 - area.0) as usize, (area.3 - area.1) as usize);
            unsafe {
                let picture = Owned(strip::texture_for(device, surface, TEXTURE_USAGE_SHADER_READ)?);
                msg_void_id_u64(encoder, sel("setFragmentTexture:atIndex:"), picture.0, 0);
            }
            Quad {
                within: narrow(*within),
                area: narrow(*area),
                color: [0; 4],
                target,
                kind: if surface.size() == size { KIND_PICTURE } else { KIND_STRETCHED },
                opaque: u32::from(*opaque),
            }
        }
        Step::Color { bgra: [b, g, r, a], within } => Quad {
            within: narrow(*within),
            area: narrow(*within),
            color: [*r, *g, *b, *a].map(u32::from),
            target,
            kind: KIND_COLOR,
            opaque: 0,
        },
        Step::Backdrop { .. } => return None,
    };
    unsafe { draw(encoder, quad) };
    Some(())
}

#[cfg(test)]
mod tests {
    use bunny_ui::layout::{Point, Rect, WebBackdrop, WebFilter};
    use bunny_ui::render::web::backdrop;

    use super::*;
    use crate::layers::Tag;

    /// Premultiplied pixels that look like nothing in particular.
    fn noise(size: (usize, usize), seed: u32, opaque: bool) -> Vec<u8> {
        let mut state = seed;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        (0..size.0 * size.1)
            .flat_map(|_| {
                let [b, g, r, a] = next().to_le_bytes();
                let alpha = if opaque { 255 } else { a };
                let laid = |c: u8| ((u32::from(c) * u32::from(alpha) + 127) / 255) as u8;
                [laid(b), laid(g), laid(r), alpha]
            })
            .collect()
    }

    fn surface(size: (usize, usize), pixels: &[u8]) -> Surface {
        let made = Surface::bgra(size, Tag::None).expect("a surface");
        assert!(made.write_with(|bytes, stride| {
            for (row, from) in pixels.chunks_exact(size.0 * 4).enumerate() {
                bytes[row * stride..][..from.len()].copy_from_slice(from);
            }
        }));
        made
    }

    fn pixels(of: &Surface) -> Vec<u8> {
        let mut out = Vec::new();
        assert!(of.read_with(|bytes, stride| {
            for row in bytes.chunks_exact(stride) {
                out.extend_from_slice(&row[..of.size().0 * 4]);
            }
        }));
        out
    }

    fn composed(size: (usize, usize), steps: &[Step<'_>]) -> Option<Vec<u8>> {
        let mut compositor = Compositor::new()?;
        let target = surface(size, &vec![77; size.0 * size.1 * 4]);
        assert!(compositor.compose(&target, steps));
        assert!(compositor.finish());
        Some(pixels(&target))
    }

    const fn whole(size: (usize, usize)) -> Area {
        (0, 0, size.0 as i64, size.1 as i64)
    }

    #[test]
    fn every_alpha_over_every_byte_is_what_the_cpu_lays() {
        // a column an alpha, a row a byte under it
        let size = (256, 256);
        let of = |pixel: fn(u8, u8) -> [u8; 4]| -> Vec<u8> {
            (0..=255).flat_map(|y| (0..=255).flat_map(move |x| pixel(x, y))).collect()
        };
        let under = of(|_, y| [y, 255 - y, y / 2, 255]);
        let over = of(|x, _| [x, x / 2, x / 3, x]);
        let expected: Vec<u8> = over
            .as_chunks::<4>()
            .0
            .iter()
            .zip(under.as_chunks::<4>().0)
            .flat_map(|(source, under)| {
                let rest = 255 - u32::from(source[3]);
                std::array::from_fn::<u8, 4, _>(|c| {
                    let product = u32::from(under[c]) * rest + 128;
                    (u32::from(source[c]) + ((product + (product >> 8)) >> 8)).min(255) as u8
                })
            })
            .collect();
        let (under, over) = (surface(size, &under), surface(size, &over));
        let steps = [
            Step::Surface { surface: &under, area: whole(size), within: whole(size), opaque: true },
            Step::Surface { surface: &over, area: whole(size), within: whole(size), opaque: false },
        ];
        if let Some(drawn) = composed(size, &steps) {
            assert_eq!(drawn, expected);
        }
    }

    #[test]
    fn a_backdrop_is_blurred_to_the_bytes_of_the_page_raster() {
        let size = (173, 91);
        let ground = noise(size, 7, true);
        let swapped = |bytes: &[u8]| -> Vec<u8> {
            bytes.as_chunks::<4>().0.iter().flat_map(|[a, b, c, d]| [*c, *b, *a, *d]).collect()
        };
        let under = surface(size, &ground);
        for sigma in [1.0, 2.5, 8.0, 24.0, 60.0] {
            for area in [whole(size), (10, 5, 160, 61), (0, 30, 40, 44)] {
                let rect = Rect {
                    origin: Point { x: area.0 as f64, y: area.1 as f64 },
                    size: Size { width: (area.2 - area.0) as f64, height: (area.3 - area.1) as f64 },
                };
                let glass = WebBackdrop { rect, clip: None, filters: vec![WebFilter::Blur(sigma)] };
                let expected = backdrop::filtered(&glass, 1.0, whole(size), &swapped(&ground));
                let kernel = Kernel::new(sigma).expect("a blur");
                let steps = [
                    Step::Surface { surface: &under, area: whole(size), within: whole(size), opaque: true },
                    Step::Backdrop { area, kernel },
                ];
                if let Some(drawn) = composed(size, &steps) {
                    assert!(drawn == swapped(&expected), "sigma {sigma} over {area:?}");
                }
            }
        }
    }

    #[test]
    fn a_surface_laid_in_a_frame_is_read_by_the_next_of_it() {
        let size = (64, 48);
        let Some(mut compositor) = Compositor::new() else { return };
        let ground = surface(size, &noise(size, 3, true));
        let (first, second) = (surface(size, &vec![0; 64 * 48 * 4]), surface(size, &vec![0; 64 * 48 * 4]));
        let lay = |surface| Step::Surface { surface, area: whole(size), within: whole(size), opaque: true };
        let kernel = Kernel::new(4.0).expect("a blur");
        assert!(compositor.compose(&first, &[lay(&ground), Step::Backdrop { area: whole(size), kernel }]));
        assert!(compositor.compose(&second, &[lay(&first)]));
        assert!(compositor.finish());
        assert_eq!(pixels(&second), pixels(&first));
        assert_ne!(pixels(&second), pixels(&ground));
    }

    /// `cargo test --release -- --ignored --nocapture how_long`
    #[test]
    #[ignore = "a measure"]
    fn how_long_a_header_takes() {
        let size = (2800, 112);
        let ground = noise(size, 9, true);
        let (under, target) = (surface(size, &ground), surface(size, &ground));
        let mut compositor = Compositor::new().expect("a GPU");
        let glass = WebBackdrop {
            rect: Rect { origin: Point { x: 0.0, y: 0.0 }, size: Size { width: 2800.0, height: 112.0 } },
            clip: None,
            filters: vec![WebFilter::Blur(24.0)],
        };
        let median = |mut run: Box<dyn FnMut() + '_>| {
            let mut times: Vec<_> = (0..60)
                .map(|_| {
                    let start = std::time::Instant::now();
                    run();
                    start.elapsed()
                })
                .collect();
            times.sort();
            (times[30], times[56])
        };
        let cpu = median(Box::new(|| {
            std::hint::black_box(backdrop::filtered(&glass, 1.0, whole(size), &ground));
        }));
        let gpu = median(Box::new(|| {
            let kernel = Kernel::new(24.0).expect("a blur");
            let ground = Step::Surface { surface: &under, area: whole(size), within: whole(size), opaque: true };
            assert!(compositor.compose(&target, &[ground, Step::Backdrop { area: whole(size), kernel }]));
            assert!(compositor.finish());
        }));
        println!("2800x112, sigma 24, median and p95: cpu {cpu:?} gpu {gpu:?}");
    }
}
