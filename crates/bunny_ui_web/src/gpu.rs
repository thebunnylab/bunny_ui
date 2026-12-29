//! The WebGL2 tier — the SAME display list, presented by the GPU.
//!
//! This is the fifth backend the raster module promised, and the first
//! one that can be certified on a machine that is not the author's: the
//! display list does not change, the pixels must not change beyond the
//! tolerance the parity gate names, and the CPU rasterizer stays as the
//! oracle, the headless path and the fallback.
//!
//! House rules apply: no dependencies. WebGL2 comes in through the same
//! hand-written border as everything else on this target — `glue_gl.js`
//! holds the objects a wasm module cannot, and the pipeline logic stays
//! here, in Rust, beside the walk that feeds it.
//!
//! The LAW of the port carries over from the desktop tiers: every policy
//! decision resolves on the CPU in f64, the instances carry snapped
//! device pixels, and the shaders are blind coverage evaluators. What
//! differs from the linux tier is spelled out where it happens, and
//! there are only three things: an sRGB attachment encodes on write with
//! no toggle to ask for it, a blocking fence is illegal, and a page
//! rounds its own corners with CSS.

#![cfg(target_arch = "wasm32")]

use std::cell::{Cell, RefCell};

use bunny_ui::gpu::shaders::PRELUDE_300ES;
use bunny_ui::gpu::walk::{
    build_part, AtlasGround, FrameBatches, FrameCursor, GlassInstance, RectInstance, RunAtlas, RunKind,
    SpriteInstance, TurnedInstance, Walked, ATLAS_MAX_SIZE, GLASS_MAX_LEVEL,
};
use bunny_ui::image_engine::PixelFormat;
use bunny_ui::image_engine::ImageEngine;
use bunny_ui::layout::{Color, DisplayList, DrawCommand, Size};
use bunny_ui::text_engine::TextEngine;

#[cfg(feature = "3d")]
mod world;

#[link(wasm_import_module = "./bunny_gpu.js")]
unsafe extern "C" {
    /// `kind` 0 is the page's own surface, 1 the islands' backing
    /// canvas. Zero back is a refusal — no WebGL2, a shader that would
    /// not compile, or `?present=cpu`. Non-zero is MAX_TEXTURE_SIZE.
    fn gl_init(kind: u32, width: u32, height: u32) -> u32;
    fn gl_log(pointer: *const u8, len: usize);
    fn gl_island_blit(id: u32, width: u32, height: u32);
    /// The page's own clock, for a line that must say what it timed.
    pub(crate) fn gl_now() -> f64;
    fn gl_teardown();
    /// 1 when the drawable holds the size, 0 when the device keeps a
    /// smaller one.
    fn gl_resize(width: u32, height: u32) -> u32;
    /// The drawable's top `height` rows into the page's own surface at
    /// row `top`, the surface `rows` tall.
    fn gl_page_blit(top: u32, width: u32, height: u32, rows: u32);

    fn gl_viewport(x: i32, y: i32, width: i32, height: i32);
    fn gl_clear_color(r: f32, g: f32, b: f32, a: f32);
    fn gl_clear(mask: u32);
    fn gl_enable(cap: u32);
    fn gl_disable(cap: u32);
    fn gl_blend_func_separate(sc: u32, dc: u32, sa: u32, da: u32);
    fn gl_pixel_storei(name: u32, param: i32);
    fn gl_finish();
    fn gl_flush();

    fn gl_compile_shader(kind: u32, pointer: *const u8, len: usize) -> u32;
    fn gl_link_program(vertex: u32, fragment: u32) -> u32;
    fn gl_bind_attrib_location(program: u32, index: u32, pointer: *const u8, len: usize);
    fn gl_use_program(program: u32);
    fn gl_uniform_location(program: u32, pointer: *const u8, len: usize) -> u32;
    fn gl_uniform_block(program: u32, pointer: *const u8, len: usize, binding: u32);
    fn gl_uniform1i(location: u32, value: i32);
    fn gl_uniform4f(location: u32, x: f32, y: f32, z: f32, w: f32);
    fn gl_uniform4fv(location: u32, pointer: *const f32, count: usize);
    fn gl_last_log(out: *mut u8, cap: usize) -> usize;

    fn gl_create_buffer() -> u32;
    fn gl_bind_buffer(target: u32, buffer: u32);
    fn gl_bind_buffer_base(target: u32, index: u32, buffer: u32);
    fn gl_buffer_data_size(target: u32, size: u32, usage: u32);
    fn gl_buffer_sub_data(target: u32, offset: u32, pointer: *const u8, len: usize);
    fn gl_delete_buffer(buffer: u32);

    fn gl_create_vertex_array() -> u32;
    fn gl_bind_vertex_array(array: u32);
    fn gl_enable_vertex_attrib_array(index: u32);
    fn gl_vertex_attrib_pointer(
        index: u32,
        size: i32,
        kind: u32,
        normalized: u32,
        stride: i32,
        offset: i32,
    );
    fn gl_vertex_attrib_divisor(index: u32, divisor: u32);

    fn gl_create_texture() -> u32;
    fn gl_bind_texture(target: u32, texture: u32);
    fn gl_active_texture(unit: u32);
    fn gl_tex_parameteri(target: u32, name: u32, param: i32);
    #[allow(clippy::too_many_arguments)]
    fn gl_tex_image_2d(
        target: u32,
        level: i32,
        internal: i32,
        width: i32,
        height: i32,
        format: u32,
        kind: u32,
        pointer: *const u8,
        len: usize,
    );
    #[allow(clippy::too_many_arguments)]
    fn gl_tex_sub_image_2d(
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        kind: u32,
        pointer: *const u8,
        len: usize,
    );
    fn gl_delete_texture(texture: u32);

    fn gl_create_framebuffer() -> u32;
    fn gl_bind_framebuffer(target: u32, framebuffer: u32);
    fn gl_framebuffer_texture_2d(
        target: u32,
        attachment: u32,
        textarget: u32,
        texture: u32,
        level: i32,
    );
    fn gl_check_framebuffer_status(target: u32) -> u32;
    fn gl_delete_framebuffer(framebuffer: u32);

    fn gl_draw_arrays(mode: u32, first: i32, count: i32);
    fn gl_draw_arrays_instanced(mode: u32, first: i32, count: i32, instances: i32);

    // the world pass's verbs (feature `3d`): what a pass with depth,
    // samples and indexed meshes asks of GL beyond the 2D pass
    #[cfg(feature = "3d")]
    fn gl_buffer_data(target: u32, pointer: *const u8, len: usize, usage: u32);
    #[cfg(feature = "3d")]
    fn gl_delete_vertex_array(array: u32);
    #[cfg(feature = "3d")]
    fn gl_vertex_attrib_i_pointer(index: u32, size: i32, kind: u32, stride: i32, offset: i32);
    #[cfg(feature = "3d")]
    fn gl_framebuffer_renderbuffer(target: u32, attachment: u32, renderbuffer: u32);
    #[cfg(feature = "3d")]
    fn gl_create_renderbuffer() -> u32;
    #[cfg(feature = "3d")]
    fn gl_delete_renderbuffer(renderbuffer: u32);
    /// Binds the renderbuffer and gives it storage; 0 samples is one.
    #[cfg(feature = "3d")]
    fn gl_renderbuffer_storage_multisample(renderbuffer: u32, samples: i32, internal: u32, width: i32, height: i32);
    /// A rectangle of the read framebuffer's colour onto the draw
    /// framebuffer, its corner at `(to_x, to_y)`, nearest.
    #[cfg(feature = "3d")]
    fn gl_blit_framebuffer(x: i32, y: i32, width: i32, height: i32, to_x: i32, to_y: i32);
    /// The box the scissor test keeps, in the framebuffer's pixels.
    #[cfg(feature = "3d")]
    fn gl_scissor(x: i32, y: i32, width: i32, height: i32);
    /// 1 when the browser keeps GPU timers (`EXT_disjoint_timer_query_webgl2`).
    #[cfg(feature = "3d")]
    fn gl_has_timers() -> u32;
    /// A timer over the commands that follow; 0 without timers.
    #[cfg(feature = "3d")]
    fn gl_timer_begin() -> u32;
    #[cfg(feature = "3d")]
    fn gl_timer_end();
    /// Nanoseconds; −1 while the GPU runs the timer, −2 when its measure
    /// was lost.
    #[cfg(feature = "3d")]
    fn gl_timer_read(timer: u32) -> f64;
    /// Up to two attachments; 0 is none.
    #[cfg(feature = "3d")]
    fn gl_invalidate_framebuffer(target: u32, first: u32, second: u32);
    /// The bound draw framebuffer's first `count` colour attachments.
    #[cfg(feature = "3d")]
    fn gl_draw_buffers(count: u32);
    #[cfg(feature = "3d")]
    fn gl_read_buffer(attachment: u32);
    /// One colour attachment of the bound draw framebuffer, cleared.
    #[cfg(feature = "3d")]
    fn gl_clear_bufferfv(index: i32, r: f32, g: f32, b: f32, a: f32);
    #[cfg(feature = "3d")]
    fn gl_depth_func(function: u32);
    #[cfg(feature = "3d")]
    fn gl_depth_mask(write: u32);
    #[cfg(feature = "3d")]
    fn gl_cull_face(face: u32);
    #[cfg(feature = "3d")]
    fn gl_front_face(mode: u32);
    #[cfg(feature = "3d")]
    fn gl_clear_depth(depth: f32);
    #[cfg(feature = "3d")]
    fn gl_draw_elements_instanced(mode: u32, count: i32, kind: u32, offset: i32, instances: i32);
    #[allow(clippy::too_many_arguments)]
    fn gl_read_pixels(
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        kind: u32,
        pointer: *mut u8,
        len: usize,
    );
}

// MARK: - The numbers GL answers to (the same ones the desktop tier uses)

pub(crate) const GL_TRIANGLES: u32 = 0x0004;
pub(crate) const GL_SRC_ALPHA: u32 = 0x0302;
pub(crate) const GL_ONE_MINUS_SRC_ALPHA: u32 = 0x0303;
pub(crate) const GL_ONE: u32 = 1;
pub(crate) const GL_ZERO: u32 = 0;
pub(crate) const GL_BLEND: u32 = 0x0BE2;
pub(crate) const GL_DEPTH_TEST: u32 = 0x0B71;
pub(crate) const GL_CULL_FACE: u32 = 0x0B44;
pub(crate) const GL_SCISSOR_TEST: u32 = 0x0C11;
pub(crate) const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
#[cfg(feature = "3d")]
pub(crate) const GL_DEPTH_BUFFER_BIT: u32 = 0x0100;
pub(crate) const GL_RGBA: u32 = 0x1908;
pub(crate) const GL_UNSIGNED_BYTE: u32 = 0x1401;
pub(crate) const GL_VERTEX_SHADER: u32 = 0x8B31;
pub(crate) const GL_FRAGMENT_SHADER: u32 = 0x8B30;
pub(crate) const GL_UNPACK_ALIGNMENT: u32 = 0x0CF5;

// MARK: - The pipelines (compiled once, at install)

const GL_ARRAY_BUFFER: u32 = 0x8892;
const GL_UNIFORM_BUFFER: u32 = 0x8A11;
const GL_STREAM_DRAW: u32 = 0x88E0;
const GL_FLOAT: u32 = 0x1406;
const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_TEXTURE0: u32 = 0x84C0;
const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
const GL_TEXTURE_WRAP_S: u32 = 0x2802;
const GL_TEXTURE_WRAP_T: u32 = 0x2803;
const GL_NEAREST: i32 = 0x2600;
const GL_CLAMP_TO_EDGE: i32 = 0x812F;
const GL_UNPACK_ROW_LENGTH: u32 = 0x0CF2;
const UBO_FRAME_BINDING: u32 = 0;
const UBO_ROUND_BINDING: u32 = 1;

struct Pipelines {
    rect: u32,
    sprite: u32,
    /// The feeds' program: the sprite vertex over a LINEAR sampler.
    live: u32,
    /// Premultiplied pictures, texel for texel — [`RunKind::Premultiplied`],
    /// drawn under `ONE, ONE_MINUS_SRC_ALPHA`.
    premultiplied: u32,
    /// Pictures under an affine map — [`RunKind::Turned`].
    turned: u32,
    glass: u32,
    /// Where the pane's program keeps the strokes of a fused piece.
    glass_strokes: u32,
    blur: u32,
    blit: u32,
    vao_rect: u32,
    vao_sprite: u32,
    vao_glass: u32,
    vao_turned: u32,
    /// A vertex array with no attributes at all: the full-screen
    /// triangle builds its own corners from the vertex id.
    vao_full: u32,
    glass_buffer: u32,
    glass_cap: u32,
    blur_step: u32,
    blur_mode: u32,
    rects: u32,
    sprites: u32,
    turned_buffer: u32,
    turned_cap: u32,
    frame_ubo: u32,
    round_ubo: u32,
    /// What each instance buffer currently holds, in bytes — a smaller
    /// frame reuses the store, a bigger one re-opens it.
    rect_cap: u32,
    sprite_cap: u32,
}

pub(crate) fn say(message: &str) {
    unsafe { gl_log(message.as_ptr(), message.len()) };
}

/// Has the zeroing of a fresh texture finished before the first tile
/// lands in it? WebGL hands a texture out zeroed, but the browser zeroes
/// it LAZILY, the first time it is touched — and a phone's tiled GPU can
/// run that clear after the uploads that follow it. On a Samsung phone
/// every tile the first frame put in the atlas came out blank (the words,
/// the check marks, the body of a drawn mark) while what later frames
/// put there showed. Reading one texel through a framebuffer makes the
/// browser clear the texture now and wait for the clear: the texel it
/// returns has to be the cleared one. One stall per atlas texture — two
/// in the life of a page.
fn settle(texture: u32) {
    let mut texel = [0u8; 4];
    unsafe {
        let framebuffer = gl_create_framebuffer();
        gl_bind_framebuffer(GL_FRAMEBUFFER, framebuffer);
        gl_framebuffer_texture_2d(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, texture, 0);
        if gl_check_framebuffer_status(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE {
            gl_read_pixels(0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, texel.as_mut_ptr(), texel.len());
        }
        // the frame binds the framebuffer it draws into before it draws
        gl_bind_framebuffer(GL_FRAMEBUFFER, 0);
        gl_delete_framebuffer(framebuffer);
    }
}

thread_local! {
    /// `?present=gpu`: the tier comes up whatever its own probe says —
    /// how a person sees what it draws on a device it would refuse.
    static FORCED: Cell<bool> = const { Cell::new(false) };
}

/// The page asked for the GPU tier whatever the probe says.
pub(crate) fn force() {
    FORCED.with(|forced| forced.set(true));
}

/// The height of the probe's tall picture — taller than any shelf takes,
/// so it gets a texture of its own.
const PROBE_TALL: u32 = 300;

/// Can this tier show what it uploads? One tile, one tall picture and
/// one feed go the whole road — the tile shelved in the shared atlas,
/// the picture given a texture of its own, the feed a live texture the
/// sampler scales — and come back through a read of the drawable. A tier
/// that loses them draws the boxes and none of the words, and the CPU
/// road draws the same scene whole.
fn tiles_survive() -> bool {
    use bunny_ui::custom::{CustomElement, Metrics, PaintCtx, Painter};
    use bunny_ui::image_engine::{FeedKey, ImageSource};
    use bunny_ui::layout::{Point, Proposal, Rect};

    struct Probe {
        tile: ImageSource,
        tall: ImageSource,
        feed: ImageSource,
    }
    impl CustomElement for Probe {
        fn measure(&self, proposal: Proposal, _metrics: &Metrics) -> Size {
            Size { width: proposal.width.unwrap_or(0.0), height: proposal.height.unwrap_or(0.0) }
        }
        fn paint(&self, _ctx: &PaintCtx, painter: &mut Painter) {
            let at = |x: f64, width: f64, height: f64| Rect {
                origin: Point { x, y: 0.0 },
                size: Size { width, height },
            };
            painter.image(at(0.0, 8.0, 8.0), self.tile.clone());
            painter.image(at(8.0, 2.0, f64::from(PROBE_TALL)), self.tall.clone());
            // a 2×2 picture in an 8×8 box: the live road, scaled 4×
            painter.image(at(10.0, 8.0, 8.0), self.feed.clone());
        }
    }

    // the tile: four quadrants in four colours, which survive any
    // drawable's depth exactly
    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const MAGENTA: [u8; 4] = [255, 0, 255, 255];
    let mut tile = Vec::with_capacity(8 * 8 * 4);
    for y in 0..8 {
        for x in 0..8 {
            tile.extend_from_slice(match (x < 4, y < 4) {
                (true, true) => &RED,
                (false, true) => &GREEN,
                (true, false) => &BLUE,
                (false, false) => &WHITE,
            });
        }
    }
    let tall = MAGENTA.repeat(2 * PROBE_TALL as usize);
    let quad = [RED, GREEN, BLUE, WHITE].concat();
    let probe = Probe {
        tile: ImageSource::rgba(0x7E57_0000_0000_0001, (8, 8), tile),
        tall: ImageSource::rgba(0x7E57_0000_0000_0002, (2, PROBE_TALL), tall),
        feed: ImageSource::feed(FeedKey::new(0x7E57_0000_0000_0003), 1, (2, 2), quad),
    };

    let size = Size { width: 18.0, height: f64::from(PROBE_TALL) };
    // a scene of its own: runtimes on one thread take turns at the input
    // tables by their roots' names, and the page's is never this one
    let runtime = bunny_ui::runtime::Runtime::scene("bunny-gpu-probe");
    let display = runtime.display_frame(&bunny_ui::custom::custom(probe), size);
    let black = Color { r: 0, g: 0, b: 0, a: 255 };
    present_window(None, &display, size, 1, black, &*runtime.text(), &*runtime.images());
    let rgba = read_rgba((18, PROBE_TALL));
    let near = |x: usize, y: usize, want: [u8; 4]| {
        let at = (y * 18 + x) * 4;
        rgba.get(at..at + 3)
            .is_some_and(|got| got.iter().zip(want).all(|(&got, want)| got.abs_diff(want) <= 8))
    };
    // the feed's corners: a linear sampler clamped at the edge reads a
    // corner texel whole at the box's corner pixels
    near(1, 1, RED)
        && near(6, 1, GREEN)
        && near(1, 6, BLUE)
        && near(6, 6, WHITE)
        && near(8, PROBE_TALL as usize - 10, MAGENTA)
        && near(10, 0, RED)
        && near(17, 0, GREEN)
        && near(10, 7, BLUE)
        && near(17, 7, WHITE)
}

fn compile(kind: u32, source: &str) -> u32 {
    unsafe { gl_compile_shader(kind, source.as_ptr(), source.len()) }
}

fn program(vertex: &str, fragment: &str, attribs: &[&str]) -> Result<u32, String> {
    let vs = compile(GL_VERTEX_SHADER, vertex);
    if vs == 0 {
        return Err(last_log());
    }
    let fs = compile(GL_FRAGMENT_SHADER, fragment);
    if fs == 0 {
        return Err(last_log());
    }
    // the locations are bound by NAME before the link, exactly as the
    // desktop tier binds them — one mechanism, both tiers
    let handle = unsafe {
        let handle = gl_link_program(vs, fs);
        if handle == 0 {
            return Err(last_log());
        }
        handle
    };
    // ...and again after, because a link is what fixes them
    for (index, name) in attribs.iter().enumerate() {
        unsafe { gl_bind_attrib_location(handle, index as u32, name.as_ptr(), name.len()) };
    }
    let relinked = if attribs.is_empty() {
        handle
    } else {
        let again = unsafe { gl_link_program(vs, fs) };
        if again == 0 { return Err(last_log()) } else { again }
    };
    unsafe {
        let frame = "Frame";
        gl_uniform_block(relinked, frame.as_ptr(), frame.len(), UBO_FRAME_BINDING);
        let round = "Round";
        gl_uniform_block(relinked, round.as_ptr(), round.len(), UBO_ROUND_BINDING);
    }
    Ok(relinked)
}

impl Pipelines {
    fn build() -> Result<Pipelines, String> {
        use bunny_ui::gpu::shaders as src;
        let rect = program(
            &format!("{}{}", PRELUDE_300ES, src::RECT_VERT),
            &format!("{}{}{}", PRELUDE_300ES, src::SHARED_FRAG, src::RECT_FRAG_BODY),
            &["a_rect", "a_clip", "a_params", "a_color", "a_color2", "a_point2", "a_radii"],
        )?;
        let sprite = program(
            &format!("{}{}", PRELUDE_300ES, src::SPRITE_VERT),
            &format!("{}{}{}", PRELUDE_300ES, src::SHARED_FRAG, src::SPRITE_FRAG_BODY),
            &["a_dest", "a_tex", "a_clip"],
        )?;
        let live = program(
            &format!("{}{}", PRELUDE_300ES, src::SPRITE_VERT),
            &format!("{}{}{}", PRELUDE_300ES, src::SHARED_FRAG, src::LIVE_FRAG_BODY),
            &["a_dest", "a_tex", "a_clip"],
        )?;
        let premultiplied = program(
            &format!("{}{}", PRELUDE_300ES, src::SPRITE_VERT),
            &format!("{}{}{}", PRELUDE_300ES, src::SHARED_FRAG, src::PREMULTIPLIED_FRAG_BODY),
            &["a_dest", "a_tex", "a_clip"],
        )?;
        let turned = program(
            &format!("{}{}", PRELUDE_300ES, src::TURNED_VERT),
            &format!(
                "{}{}{}",
                PRELUDE_300ES,
                src::SHARED_FRAG,
                src::TURNED_FRAG_BODY
            ),
            &["a_axes", "a_origin", "a_tex", "a_clip"],
        )?;
        let glass = program(
            &format!("{}{}", PRELUDE_300ES, src::GLASS_VERT),
            &format!("{}{}{}", PRELUDE_300ES, src::SHARED_FRAG, src::GLASS_FRAG_BODY),
            &[
                "a_rect", "a_clip", "a_radii", "a_lens", "a_finish", "a_touch", "a_tint",
                "a_highlight", "a_spot", "a_slab",
            ],
        )?;
        let blur = program(
            &format!("{}{}", PRELUDE_300ES, src::FULL_VERT),
            &format!("{}{}", PRELUDE_300ES, src::BLUR_FRAG),
            &[],
        )?;
        let blit = program(
            &format!("{}{}", PRELUDE_300ES, src::FULL_VERT),
            &format!("{}{}", PRELUDE_300ES, src::BLIT_FRAG),
            &[],
        )?;
        let sampler = |handle: u32, name: &str| unsafe {
            gl_use_program(handle);
            let slot = gl_uniform_location(handle, name.as_ptr(), name.len());
            if slot != 0 {
                gl_uniform1i(slot, 0);
            }
        };
        sampler(sprite, "atlas");
        sampler(live, "atlas");
        sampler(premultiplied, "atlas");
        sampler(glass, "pyramid");
        sampler(blur, "source");
        sampler(blit, "source");
        let glass_strokes = unsafe {
            gl_use_program(glass);
            let name = "strokes";
            gl_uniform_location(glass, name.as_ptr(), name.len())
        };
        let (blur_step, blur_mode) = unsafe {
            gl_use_program(blur);
            let step = "blur_step";
            let mode = "blur_mode";
            (
                gl_uniform_location(blur, step.as_ptr(), step.len()),
                gl_uniform_location(blur, mode.as_ptr(), mode.len()),
            )
        };
        let pipelines = unsafe {
            Pipelines {
                rect,
                sprite,
                live,
                premultiplied,
                turned,
                glass,
                glass_strokes,
                blur,
                blit,
                blur_step,
                blur_mode,
                vao_rect: gl_create_vertex_array(),
                vao_sprite: gl_create_vertex_array(),
                vao_glass: gl_create_vertex_array(),
                vao_turned: gl_create_vertex_array(),
                vao_full: gl_create_vertex_array(),
                glass_buffer: gl_create_buffer(),
                glass_cap: 0,
                rects: gl_create_buffer(),
                sprites: gl_create_buffer(),
                turned_buffer: gl_create_buffer(),
                turned_cap: 0,
                frame_ubo: gl_create_buffer(),
                round_ubo: gl_create_buffer(),
                rect_cap: 0,
                sprite_cap: 0,
            }
        };
        unsafe {
            // std140: Frame is one vec2 in a sixteen-byte register,
            // Round is two vec4s
            gl_bind_buffer(GL_UNIFORM_BUFFER, pipelines.frame_ubo);
            gl_buffer_data_size(GL_UNIFORM_BUFFER, 16, GL_STREAM_DRAW);
            gl_bind_buffer(GL_UNIFORM_BUFFER, pipelines.round_ubo);
            gl_buffer_data_size(GL_UNIFORM_BUFFER, 32, GL_STREAM_DRAW);
            gl_bind_buffer_base(GL_UNIFORM_BUFFER, UBO_FRAME_BINDING, pipelines.frame_ubo);
            gl_bind_buffer_base(GL_UNIFORM_BUFFER, UBO_ROUND_BINDING, pipelines.round_ubo);
        }
        Ok(pipelines)
    }
}

/// The instance attributes, re-pointed per run: the run's BASE rides
/// the byte offset, the way the desktop tier carries it, so no shader
/// ever asks which instance it is.
fn rect_attribs(base: usize) {
    let stride = std::mem::size_of::<RectInstance>() as i32;
    for (index, offset, count, kind, normalized) in [
        (0u32, 0usize, 4, GL_FLOAT, 0u32),
        (1, 16, 4, GL_FLOAT, 0),
        (2, 32, 4, GL_FLOAT, 0),
        (3, 48, 4, GL_UNSIGNED_BYTE, 1),
        (4, 52, 4, GL_UNSIGNED_BYTE, 1),
        (5, 56, 2, GL_FLOAT, 0),
        (6, 64, 4, GL_FLOAT, 0),
    ] {
        unsafe {
            gl_enable_vertex_attrib_array(index);
            gl_vertex_attrib_pointer(index, count, kind, normalized, stride, (base + offset) as i32);
            gl_vertex_attrib_divisor(index, 1);
        }
    }
}

fn sprite_attribs(base: usize) {
    let stride = std::mem::size_of::<SpriteInstance>() as i32;
    for (index, offset) in [(0u32, 0usize), (1, 16), (2, 32)] {
        unsafe {
            gl_enable_vertex_attrib_array(index);
            gl_vertex_attrib_pointer(index, 4, GL_FLOAT, 0, stride, (base + offset) as i32);
            gl_vertex_attrib_divisor(index, 1);
        }
    }
}

fn turned_attribs(base: usize) {
    let stride = std::mem::size_of::<TurnedInstance>() as i32;
    for (index, offset) in [(0u32, 0usize), (1, 16), (2, 32), (3, 48)] {
        unsafe {
            gl_enable_vertex_attrib_array(index);
            gl_vertex_attrib_pointer(index, 4, GL_FLOAT, 0, stride, (base + offset) as i32);
            gl_vertex_attrib_divisor(index, 1);
        }
    }
}

/// Bytes of a slice of plain-old-data instances, for the upload.
fn instance_bytes<T>(items: &[T]) -> &[u8] {
    // every wire struct is `#[repr(C)]` and holds only floats and bytes
    unsafe {
        std::slice::from_raw_parts(items.as_ptr().cast::<u8>(), std::mem::size_of_val(items))
    }
}

fn upload(target_buffer: u32, cap: &mut u32, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    unsafe {
        gl_bind_buffer(GL_ARRAY_BUFFER, target_buffer);
        if bytes.len() as u32 > *cap {
            *cap = bytes.len() as u32;
            gl_buffer_data_size(GL_ARRAY_BUFFER, *cap, GL_STREAM_DRAW);
        } else {
            // orphan: the driver renames the store instead of stalling
            // on the frame still reading it. A blocking fence is
            // illegal here, so renaming IS the synchronisation.
            gl_buffer_data_size(GL_ARRAY_BUFFER, *cap, GL_STREAM_DRAW);
        }
        gl_buffer_sub_data(GL_ARRAY_BUFFER, 0, bytes.as_ptr(), bytes.len());
    }
}

// MARK: - Liquid glass (the scene texture and the blur pyramid)

const GL_SRGB8_ALPHA8: i32 = 0x8C43;
const GL_LINEAR: i32 = 0x2601;
const GL_LINEAR_MIPMAP_LINEAR: i32 = 0x2703;
const GL_TEXTURE_MAX_LEVEL: u32 = 0x813D;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;

/// A pane READS what is under it, so the scene cannot be drawn straight
/// at the drawable: it goes to a texture, the pyramid is blurred out of
/// that texture, and the whole thing is copied back at the end.
struct GlassTargets {
    scene: u32,
    ping: u32,
    pong: u32,
    /// One framebuffer, re-pointed per pass — a framebuffer is a
    /// pointer to an attachment, and re-pointing costs nothing next to
    /// keeping ten alive.
    fbo: u32,
    size: (u32, u32),
}

/// A pyramid texture: four levels of `SRGB8_ALPHA8`, trilinear,
/// clamped. Every level is allocated by hand — the chain is never
/// GENERATED, it is blurred, one pass per level.
///
/// The format is where a browser differs from the desktop. Desktop GL
/// asks for the encode with `GL_FRAMEBUFFER_SRGB`; GLES has no such
/// toggle, because an sRGB attachment encodes on write and decodes on
/// sample by specification, always. The enable/disable pair simply does
/// not exist here, and the chain still averages in linear light.
fn make_pyramid(width: u32, height: u32) -> u32 {
    unsafe {
        let texture = gl_create_texture();
        gl_bind_texture(GL_TEXTURE_2D, texture);
        gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR_MIPMAP_LINEAR);
        gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MAX_LEVEL, GLASS_MAX_LEVEL as i32);
        for level in 0..=GLASS_MAX_LEVEL {
            gl_tex_image_2d(
                GL_TEXTURE_2D,
                level as i32,
                GL_SRGB8_ALPHA8,
                (width >> level).max(1) as i32,
                (height >> level).max(1) as i32,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                std::ptr::null(),
                0,
            );
        }
        texture
    }
}

impl GlassTargets {
    /// `None` when anything refuses — a frame then paints without its
    /// panes rather than failing to present at all.
    fn new(size: (u32, u32)) -> Option<GlassTargets> {
        if size.0 == 0 || size.1 == 0 {
            return None;
        }
        let half = (size.0.div_ceil(2).max(1), size.1.div_ceil(2).max(1));
        unsafe {
            let scene = gl_create_texture();
            gl_bind_texture(GL_TEXTURE_2D, scene);
            gl_tex_image_2d(
                GL_TEXTURE_2D, 0, GL_RGBA as i32, size.0 as i32, size.1 as i32,
                GL_RGBA, GL_UNSIGNED_BYTE, std::ptr::null(), 0,
            );
            // the scene is SAMPLED by the first blur pass, so it filters
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            let ping = make_pyramid(half.0, half.1);
            let pong = make_pyramid(half.0, half.1);
            let fbo = gl_create_framebuffer();
            gl_bind_framebuffer(GL_FRAMEBUFFER, fbo);
            gl_framebuffer_texture_2d(
                GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, scene, 0,
            );
            if gl_check_framebuffer_status(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE {
                gl_bind_framebuffer(GL_FRAMEBUFFER, 0);
                return None;
            }
            gl_bind_framebuffer(GL_FRAMEBUFFER, 0);
            Some(GlassTargets { scene, ping, pong, fbo, size })
        }
    }

    fn release(&self) {
        unsafe {
            gl_delete_texture(self.scene);
            gl_delete_texture(self.ping);
            gl_delete_texture(self.pong);
            gl_delete_framebuffer(self.fbo);
        }
    }
}

/// Blurs the pyramid down to `levels`. The downsample is FUSED into the
/// horizontal pass — the destination is half the source, so each of the
/// nine bilinear taps already averages a two-by-two and the reduction
/// rides along free. That is why a heavy blur costs what a light one
/// costs.
fn build_pyramid(pipes: &Pipelines, targets: &GlassTargets, levels: u32) {
    let base = (targets.size.0.div_ceil(2).max(1), targets.size.1.div_ceil(2).max(1));
    unsafe {
        gl_disable(GL_BLEND);
        gl_bind_vertex_array(pipes.vao_full);
        gl_use_program(pipes.blur);
        gl_active_texture(GL_TEXTURE0);
        gl_bind_framebuffer(GL_FRAMEBUFFER, targets.fbo);
        for level in 0..=levels.min(GLASS_MAX_LEVEL) {
            let width = (base.0 >> level).max(1);
            let height = (base.1 >> level).max(1);
            let inv = (1.0 / width as f32, 1.0 / height as f32);
            // level zero reads RAW scene colour, which no format
            // decoded for us — every level above reads an sRGB texture
            // and the sampler has already decoded it
            let (source, source_level, decode) = match level {
                0 => (targets.scene, 0.0f32, 1.0f32),
                _ => (targets.ping, (level - 1) as f32, 0.0),
            };
            for (pass, direction) in
                [(targets.pong, (1.0f32, 0.0f32)), (targets.ping, (0.0f32, 1.0f32))]
            {
                let (from, from_level, decoding) = if pass == targets.pong {
                    (source, source_level, decode)
                } else {
                    (targets.pong, level as f32, 0.0)
                };
                gl_framebuffer_texture_2d(
                    GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, pass, level as i32,
                );
                gl_viewport(0, 0, width as i32, height as i32);
                gl_bind_texture(GL_TEXTURE_2D, from);
                gl_uniform4f(pipes.blur_step, inv.0, inv.1, direction.0, direction.1);
                gl_uniform4f(pipes.blur_mode, from_level, decoding, 0.0, 0.0);
                gl_draw_arrays(GL_TRIANGLES, 0, 3);
            }
        }
        gl_enable(GL_BLEND);
    }
}

/// Copies the scene texture onto the real target, texel for texel. The
/// drawable is written, never read, so the frame lives in a texture
/// until this last step.
fn blit_scene(pipes: &Pipelines, targets: &GlassTargets, physical: (u32, u32)) {
    unsafe {
        gl_bind_framebuffer(GL_FRAMEBUFFER, 0);
        gl_viewport(0, 0, physical.0 as i32, physical.1 as i32);
        gl_disable(GL_BLEND);
        gl_use_program(pipes.blit);
        gl_bind_vertex_array(pipes.vao_full);
        gl_active_texture(GL_TEXTURE0);
        gl_bind_texture(GL_TEXTURE_2D, targets.scene);
        gl_draw_arrays(GL_TRIANGLES, 0, 3);
        // the scene must not still be BOUND when the next frame
        // attaches it as a target: desktop GL shrugs at that, a browser
        // calls it a feedback loop and drops the draw
        gl_bind_texture(GL_TEXTURE_2D, 0);
        gl_enable(GL_BLEND);
    }
}

fn glass_attribs(base: usize) {
    let stride = std::mem::size_of::<GlassInstance>() as i32;
    for (index, offset, count, kind, normalized) in [
        (0u32, 0usize, 4, GL_FLOAT, 0u32),
        (1, 16, 4, GL_FLOAT, 0),
        (2, 32, 4, GL_FLOAT, 0),
        (3, 48, 4, GL_FLOAT, 0),
        (4, 64, 4, GL_FLOAT, 0),
        (5, 80, 4, GL_FLOAT, 0),
        (6, 96, 4, GL_UNSIGNED_BYTE, 1),
        (7, 100, 4, GL_UNSIGNED_BYTE, 1),
        // the spot's alpha and the pad, read as a vec2 of floats
        (8, 104, 2, GL_FLOAT, 0),
        // a fused piece: its strokes, and its seams' numbers
        (9, 112, 4, GL_FLOAT, 0),
    ] {
        unsafe {
            gl_enable_vertex_attrib_array(index);
            gl_vertex_attrib_pointer(index, count, kind, normalized, stride, (base + offset) as i32);
            gl_vertex_attrib_divisor(index, 1);
        }
    }
}

// MARK: - The ground (the one seam the walk asks a tier to fill)

struct WebGround {
    shared: Option<u32>,
    dedicated: std::collections::HashMap<u64, u32>,
    /// The feeds' textures: sized to the picture, LINEAR, written whole.
    live: std::collections::HashMap<u64, u32>,
    next: u64,
    /// The world pass: the GL family's, over this border. Its programs
    /// are built the first time a box paints a world.
    #[cfg(feature = "3d")]
    world: bunny_ui::gpu::gl_world::GlWorld<world::WebGl>,
}

impl Default for WebGround {
    fn default() -> WebGround {
        WebGround {
            shared: None,
            dedicated: std::collections::HashMap::new(),
            live: std::collections::HashMap::new(),
            next: 0,
            // the 2D pass's blend, put back after each world pass
            #[cfg(feature = "3d")]
            world: bunny_ui::gpu::gl_world::GlWorld::new(
                world::WebGl,
                [GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA, GL_ONE, GL_ONE_MINUS_SRC_ALPHA],
                4,
            ),
        }
    }
}

impl AtlasGround for WebGround {
    fn ensure_shared(&mut self, size: u32) -> bool {
        if self.shared.is_some() {
            return true;
        }
        let texture = unsafe {
            let texture = gl_create_texture();
            gl_bind_texture(GL_TEXTURE_2D, texture);
            gl_tex_image_2d(
                GL_TEXTURE_2D, 0, GL_RGBA as i32, size as i32, size as i32,
                GL_RGBA, GL_UNSIGNED_BYTE, std::ptr::null(), 0,
            );
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            texture
        };
        // …and settled before the first tile lands (see `settle`)
        settle(texture);
        self.shared = Some(texture);
        true
    }

    fn upload_shared(&mut self, x: u32, y: u32, w: u32, h: u32, bytes: &[u8], pitch_px: u32) {
        let Some(texture) = self.shared else { return };
        unsafe {
            gl_bind_texture(GL_TEXTURE_2D, texture);
            gl_pixel_storei(GL_UNPACK_ROW_LENGTH, pitch_px as i32);
            gl_tex_sub_image_2d(
                GL_TEXTURE_2D, 0, x as i32, y as i32, w as i32, h as i32,
                GL_RGBA, GL_UNSIGNED_BYTE, bytes.as_ptr(), bytes.len(),
            );
            gl_pixel_storei(GL_UNPACK_ROW_LENGTH, 0);
        }
    }

    fn drop_shared(&mut self) {
        if let Some(texture) = self.shared.take() {
            unsafe { gl_delete_texture(texture) };
        }
    }

    fn make_dedicated(&mut self, w: u32, h: u32, bytes: &[u8], pitch_px: u32) -> Option<u64> {
        let texture = unsafe {
            let texture = gl_create_texture();
            gl_bind_texture(GL_TEXTURE_2D, texture);
            gl_pixel_storei(GL_UNPACK_ROW_LENGTH, pitch_px as i32);
            gl_tex_image_2d(
                GL_TEXTURE_2D, 0, GL_RGBA as i32, w as i32, h as i32,
                GL_RGBA, GL_UNSIGNED_BYTE, bytes.as_ptr(), bytes.len(),
            );
            gl_pixel_storei(GL_UNPACK_ROW_LENGTH, 0);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            texture
        };
        self.next += 1;
        self.dedicated.insert(self.next, texture);
        Some(self.next)
    }

    fn drop_dedicated(&mut self, id: u64) {
        if let Some(texture) = self.dedicated.remove(&id) {
            unsafe { gl_delete_texture(texture) };
        }
    }

    fn make_live(&mut self, w: u32, h: u32, format: PixelFormat) -> Option<u64> {
        let PixelFormat::Rgba8 = format else { return None };
        // no `settle`: the first `update_live` overwrites the whole
        // texture, so a lazy clear racing it has nothing to win
        let texture = unsafe {
            let texture = gl_create_texture();
            gl_bind_texture(GL_TEXTURE_2D, texture);
            gl_tex_image_2d(
                GL_TEXTURE_2D, 0, GL_RGBA as i32, w as i32, h as i32,
                GL_RGBA, GL_UNSIGNED_BYTE, std::ptr::null(), 0,
            );
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            texture
        };
        self.next += 1;
        self.live.insert(self.next, texture);
        Some(self.next)
    }

    fn update_live(&mut self, id: u64, w: u32, h: u32, bytes: &[u8], pitch_px: u32) -> bool {
        let Some(&texture) = self.live.get(&id) else { return false };
        unsafe {
            gl_bind_texture(GL_TEXTURE_2D, texture);
            gl_pixel_storei(GL_UNPACK_ROW_LENGTH, pitch_px as i32);
            gl_tex_sub_image_2d(
                GL_TEXTURE_2D, 0, 0, 0, w as i32, h as i32,
                GL_RGBA, GL_UNSIGNED_BYTE, bytes.as_ptr(), bytes.len(),
            );
            gl_pixel_storei(GL_UNPACK_ROW_LENGTH, 0);
        }
        true
    }

    fn drop_live(&mut self, id: u64) {
        if let Some(texture) = self.live.remove(&id) {
            unsafe { gl_delete_texture(texture) };
        }
    }

    #[cfg(feature = "3d")]
    fn world(&mut self) -> Option<&mut dyn bunny_ui::gpu::world::WorldGround> {
        let refused = self.world.failed();
        if self.world.door().is_none() {
            if !refused && self.world.failed() {
                // said once: a refused door is never asked again
                say(&format!("bunny gl: the world shaders did not build - worlds draw on the cpu: {}", last_log().trim()));
            }
            return None;
        }
        self.world.door()
    }
}

/// A window never switches roads mid-flight, so the tier is chosen once
/// and this is where the answer lives.
struct Tier {
    /// The device's texture ceiling — the atlas may not grow past it.
    max_texture: u32,
    /// The physical size the drawable currently holds.
    physical: (u32, u32),
    /// The rows a band holds, for a page taller than the device draws:
    /// the tier draws it band by band on a canvas of its own and copies
    /// each into the page's surface. `None`: the drawable is the page.
    band: Option<u32>,
    pipelines: Pipelines,
    ground: WebGround,
    atlas: RunAtlas,
    batches: FrameBatches,
    /// Built the first time a pane asks, and rebuilt when the window
    /// changes size.
    glass: Option<GlassTargets>,
}

thread_local! {
    static TIER: RefCell<Option<Tier>> = const { RefCell::new(None) };
    /// A lost context is allowed exactly one silent rebuild.
    static REBUILD_SPENT: Cell<bool> = const { Cell::new(false) };
}

/// Brings the tier up for `kind` at a physical size. False means the
/// page presents by CPU — which is not a failure, it is the floor.
pub(crate) fn try_install(kind: u32, physical: (u32, u32)) -> bool {
    let mut max_texture = unsafe { gl_init(kind, physical.0, physical.1) };
    // below two thousand the shelf atlas cannot even open at its
    // starting size, and a tier that loses its text is worse than no
    // tier — the CPU road draws the same scene and keeps it
    if max_texture < 2048 {
        if max_texture != 0 {
            unsafe { gl_teardown() };
        }
        return false;
    }
    // a device draws no larger than its limits — SwiftShader stops at
    // 8192 rows — and a drawable smaller than the page would squeeze
    // every frame into it. A page that tall is drawn in bands, on a
    // canvas of the tier's own, as tall as the device allows
    let mut band = None;
    if unsafe { gl_resize(physical.0, physical.1) } == 0 {
        unsafe { gl_teardown() };
        if kind != 0 {
            return false;
        }
        max_texture = unsafe { gl_init(KIND_BANDS, physical.0, 1) };
        let mut rows = physical.1.min(max_texture);
        while rows >= 256 && unsafe { gl_resize(physical.0, rows) } == 0 {
            rows /= 2;
        }
        // a page wider than the device draws has no band that holds it
        if max_texture < 2048 || rows < 256 {
            if max_texture != 0 {
                unsafe { gl_teardown() };
            }
            return false;
        }
        band = Some(rows);
    }
    unsafe {
        // fixed for the life of the context, exactly as the desktop
        // tier fixes it: straight alpha, gamma space, and the alpha
        // channel composited the way `blend_px` composites it
        gl_disable(GL_DEPTH_TEST);
        gl_disable(GL_CULL_FACE);
        gl_disable(GL_SCISSOR_TEST);
        gl_enable(GL_BLEND);
        gl_blend_func_separate(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA, GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
        gl_pixel_storei(GL_UNPACK_ALIGNMENT, 1);
    }
    let pipelines = match Pipelines::build() {
        Ok(pipelines) => pipelines,
        Err(log) => {
            // a shader the device refuses is not a crash: the page has
            // a rasterizer, and it says so once on the way down
            say(&format!("bunny gl: {}", log.trim()));
            unsafe { gl_teardown() };
            return false;
        }
    };
    TIER.with(|slot| {
        *slot.borrow_mut() = Some(Tier {
            max_texture,
            physical: band.map_or(physical, |rows| (physical.0, rows)),
            band,
            pipelines,
            ground: WebGround::default(),
            atlas: RunAtlas::new(),
            batches: FrameBatches::default(),
            glass: None,
        })
    });
    // …and before it takes the page it shows that it can show what it
    // uploads: a device that loses the tiles would draw every box and none
    // of the words
    if !FORCED.with(Cell::get) && !tiles_survive() {
        say("bunny gl: a tile the atlas took came back wrong - the page presents by CPU");
        teardown();
        return false;
    }
    // the probe's tiles leave with it, and the first frame finds the atlas
    // empty — and settled
    TIER.with(|slot| {
        if let Some(tier) = slot.borrow_mut().as_mut() {
            let Tier { ground, atlas, .. } = tier;
            atlas.reset(ground, false);
        }
    });
    true
}

/// Whether the tier is presenting. The fallback needs no flag: this
/// going false is enough, and the next present builds a `Surface`.
pub(crate) fn active() -> bool {
    TIER.with(|slot| slot.borrow().is_some())
}

/// The device's texture ceiling, for whoever sizes the atlas.
#[allow(dead_code)]
pub(crate) fn max_texture() -> u32 {
    TIER.with(|slot| slot.borrow().as_ref().map_or(0, |tier| tier.max_texture))
}

/// Drops the tier. The page presents by CPU from the next frame.
pub(crate) fn teardown() {
    if TIER.with(|slot| slot.borrow_mut().take()).is_some() {
        unsafe { gl_teardown() };
    }
}

/// The context died. The CPU takes the page this very turn.
pub(crate) fn lost() {
    TIER.with(|slot| *slot.borrow_mut() = None);
}

/// The context came back. One silent rebuild is owed; after that the
/// CPU keeps the page for the life of the page — the desktop tiers'
/// rule, transposed.
pub(crate) fn restored(physical: (u32, u32)) -> bool {
    if REBUILD_SPENT.with(|spent| spent.replace(true)) {
        return false;
    }
    try_install(0, physical)
}

/// The tier's own canvas for a page taller than the device draws.
const KIND_BANDS: u32 = 2;

/// Presents one display list. The frame IS the drawable: no `Surface`
/// is allocated on this road, and the CPU bitmap is never built. False
/// means nothing was presented: there is no tier, or the window grew past
/// what the device draws and the tier went — the CPU takes this frame.
pub(crate) fn present_window(
    island: Option<(u32, (u32, u32))>,
    display: &DisplayList,
    size: Size,
    scale: usize,
    canvas: Color,
    text: &dyn TextEngine,
    images: &dyn ImageEngine,
) -> bool {
    let physical = island.map(|(_, box4)| box4).unwrap_or((
        ((size.width.round() as usize) * scale).max(1) as u32,
        ((size.height.round() as usize) * scale).max(1) as u32,
    ));
    TIER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(tier) = slot.as_mut() else { return false };
        // a band is whole logical rows: the list moves up by whole points
        // and every edge snaps where it snapped on the page
        let band = tier.band.map(|rows| (rows - rows % scale as u32).max(scale as u32));
        let drawable = band.map_or(physical, |rows| (physical.0, rows));
        if tier.physical != drawable {
            tier.physical = drawable;
            // a drawable smaller than the window squeezes every frame
            // into it and cuts each clip where the rows are not
            if unsafe { gl_resize(drawable.0, drawable.1) } == 0 {
                say("bunny gl: the window is larger than the device draws - the page presents by CPU");
                *slot = None;
                unsafe { gl_teardown() };
                return false;
            }
        }
        match band {
            None => {
                if present_frame(tier, display, physical, scale, canvas, text, images)
                    && let Some((id, _)) = island
                {
                    // the shared surface holds this island's pixels: hand
                    // them to its own element before the next island
                    // overwrites them
                    unsafe { gl_island_blit(id, physical.0, physical.1) };
                }
            }
            Some(rows) => {
                let mut top = 0;
                while top < physical.1 {
                    let shifted = display.translated_slice((0, display.len()), 0.0, -f64::from(top) / scale as f64);
                    if present_frame(tier, &shifted, drawable, scale, canvas, text, images) {
                        unsafe { gl_page_blit(top, physical.0, rows.min(physical.1 - top), physical.1) };
                    }
                    top += rows;
                }
            }
        }
        unsafe { gl_flush() };
        true
    })
}

/// Draws one frame into the drawable, `physical` big. The walk, and the
/// copying collector behind it: an atlas full of what earlier frames
/// left resets (growing to the cap the device allows) and the part is
/// walked again; one full of this frame's own tiles ends a part, which
/// draws before the atlas resets and the walk goes on where it stopped.
/// False when nothing was drawn.
fn present_frame(
    tier: &mut Tier,
    display: &DisplayList,
    physical: (u32, u32),
    scale: usize,
    canvas: Color,
    text: &dyn TextEngine,
    images: &dyn ImageEngine,
) -> bool {
    let target = (physical.0 as usize, physical.1 as usize);
    // the page is opaque and an island clears to nothing: the one rule
    // the raster asks answers both
    let floor = bunny_ui::raster::solid_floor(canvas);
    let mut cursor = FrameCursor::default();
    let mut refused = 0;
    // the target the parts draw into, once the first opened it
    let mut scene: Option<u32> = None;
    loop {
        let walked = {
            let Tier { ground, atlas, batches, .. } = &mut *tier;
            build_part(ground, display, scale, target, text, images, atlas, batches, floor, &mut cursor)
        };
        let walked = match walked {
            Ok(walked) => walked,
            Err(_) if refused < 2 => {
                refused += 1;
                let grow = tier.max_texture >= ATLAS_MAX_SIZE;
                let Tier { ground, atlas, .. } = &mut *tier;
                atlas.reset(ground, grow);
                continue;
            }
            Err(_) => {
                say("bunny gl: the atlas overflowed thrice - the frame is short");
                if scene.is_none() {
                    return false;
                }
                break;
            }
        };
        refused = 0;
        draw_part(tier, display, physical, canvas, walked, &mut scene);
        if walked == Walked::Whole {
            break;
        }
        let Tier { ground, atlas, .. } = &mut *tier;
        atlas.reset(ground, false);
    }
    if let (Some(fbo), Some(targets)) = (scene, tier.glass.as_ref())
        && fbo == targets.fbo
    {
        blit_scene(&tier.pipelines, targets, physical);
    }
    true
}

/// Draws the part the batches hold over the target. The first part
/// opens the target: the drawable, or — when a pane will read what lies
/// under it — a texture that comes back at the end, cleared to the
/// canvas colour. Every later part draws over what the earlier ones did.
fn draw_part(
    tier: &mut Tier,
    display: &DisplayList,
    physical: (u32, u32),
    canvas: Color,
    walked: Walked,
    scene: &mut Option<u32>,
) {
    // the worlds that moved, each into its own target, before the 2D
    // pass samples them
    #[cfg(feature = "3d")]
    {
        let Tier { ground, atlas, batches, .. } = tier;
        if !batches.worlds.is_empty() {
            ground.world.encode(&batches.worlds);
            atlas.worlds.drawn();
        }
    }
    match *scene {
        Some(fbo) => unsafe {
            gl_bind_framebuffer(GL_FRAMEBUFFER, fbo);
            gl_viewport(0, 0, physical.0 as i32, physical.1 as i32);
        },
        None => *scene = Some(open_scene(tier, display, physical, canvas, walked)),
    }
    let viewport = [physical.0 as f32, physical.1 as f32, 0.0, 0.0];
    unsafe {
        gl_bind_buffer(GL_UNIFORM_BUFFER, tier.pipelines.frame_ubo);
        gl_buffer_sub_data(
            GL_UNIFORM_BUFFER,
            0,
            viewport.as_ptr().cast::<u8>(),
            std::mem::size_of_val(&viewport),
        );
    }
    upload(
        tier.pipelines.rects,
        &mut tier.pipelines.rect_cap,
        instance_bytes(&tier.batches.rects),
    );
    upload(
        tier.pipelines.sprites,
        &mut tier.pipelines.sprite_cap,
        instance_bytes(&tier.batches.sprites),
    );
    upload(
        tier.pipelines.glass_buffer,
        &mut tier.pipelines.glass_cap,
        instance_bytes(&tier.batches.glass),
    );
    upload(
        tier.pipelines.turned_buffer,
        &mut tier.pipelines.turned_cap,
        instance_bytes(&tier.batches.turned),
    );

    // the runs, in paint order — the display list IS the order, and
    // nothing here sorts or batches across it
    let mut round = u32::MAX;
    let mut program = 0u32;
    for run in &tier.batches.runs {
        if run.round != round {
            round = run.round;
            let curve = tier.batches.rounds[round as usize];
            let block = [
                curve.box4[0], curve.box4[1], curve.box4[2], curve.box4[3],
                curve.radii[0], curve.radii[1], curve.radii[2], curve.radii[3],
            ];
            unsafe {
                gl_bind_buffer(GL_UNIFORM_BUFFER, tier.pipelines.round_ubo);
                gl_buffer_sub_data(
                    GL_UNIFORM_BUFFER,
                    0,
                    block.as_ptr().cast::<u8>(),
                    std::mem::size_of_val(&block),
                );
            }
        }
        match run.kind {
            // a knockout over a clear ground, which on this tier is
            // an island over nothing: the rect program, and the erase
            // blend around its draw below
            RunKind::Rects | RunKind::Knockout => {
                if program != tier.pipelines.rect {
                    program = tier.pipelines.rect;
                    unsafe {
                        gl_use_program(program);
                        gl_bind_vertex_array(tier.pipelines.vao_rect);
                        gl_bind_buffer(GL_ARRAY_BUFFER, tier.pipelines.rects);
                    }
                }
                rect_attribs(run.base as usize * std::mem::size_of::<RectInstance>());
            }
            RunKind::Sprites
            | RunKind::Texture(_)
            | RunKind::Live(_)
            | RunKind::Premultiplied
            | RunKind::PremultipliedTexture(_) => {
                let wanted = match run.kind {
                    RunKind::Live(_) => tier.pipelines.live,
                    RunKind::Premultiplied | RunKind::PremultipliedTexture(_) => {
                        tier.pipelines.premultiplied
                    }
                    _ => tier.pipelines.sprite,
                };
                if program != wanted {
                    program = wanted;
                    unsafe {
                        gl_use_program(program);
                        gl_bind_vertex_array(tier.pipelines.vao_sprite);
                        gl_bind_buffer(GL_ARRAY_BUFFER, tier.pipelines.sprites);
                    }
                }
                let texture = match run.kind {
                    RunKind::Texture(index) => tier
                        .batches
                        .textures
                        .get(index as usize)
                        .and_then(|handle| tier.ground.dedicated.get(handle).copied())
                        .unwrap_or(0),
                    RunKind::Live(index) => tier
                        .batches
                        .textures
                        .get(index as usize)
                        .and_then(|handle| tier.ground.live.get(handle).copied())
                        .unwrap_or(0),
                    // a texture of its own, or a live one: the handle says which
                    RunKind::PremultipliedTexture(index) => tier
                        .batches
                        .textures
                        .get(index as usize)
                        .and_then(|handle| {
                            tier.ground
                                .dedicated
                                .get(handle)
                                .or_else(|| tier.ground.live.get(handle))
                                .copied()
                        })
                        .unwrap_or(0),
                    _ => tier.ground.shared.unwrap_or(0),
                };
                unsafe {
                    gl_active_texture(GL_TEXTURE0);
                    gl_bind_texture(GL_TEXTURE_2D, texture);
                }
                sprite_attribs(run.base as usize * std::mem::size_of::<SpriteInstance>());
            }
            RunKind::Turned | RunKind::TurnedTexture(_) => {
                if program != tier.pipelines.turned {
                    program = tier.pipelines.turned;
                    unsafe {
                        gl_use_program(program);
                        gl_bind_vertex_array(tier.pipelines.vao_turned);
                        gl_bind_buffer(GL_ARRAY_BUFFER, tier.pipelines.turned_buffer);
                    }
                }
                let texture = match run.kind {
                    RunKind::TurnedTexture(index) => tier
                        .batches
                        .textures
                        .get(index as usize)
                        .and_then(|handle| {
                            tier.ground
                                .dedicated
                                .get(handle)
                                .or_else(|| tier.ground.live.get(handle))
                                .copied()
                        })
                        .unwrap_or(0),
                    _ => tier.ground.shared.unwrap_or(0),
                };
                unsafe {
                    gl_active_texture(GL_TEXTURE0);
                    gl_bind_texture(GL_TEXTURE_2D, texture);
                }
                turned_attribs(run.base as usize * std::mem::size_of::<TurnedInstance>());
            }
            // a world's target, composited with the box's veil
            #[cfg(feature = "3d")]
            RunKind::World(index) => {
                let Some((wanted, texture)) = tier
                    .batches
                    .world_targets
                    .get(index as usize)
                    .and_then(|handle| tier.ground.world.composite(*handle))
                else {
                    continue;
                };
                if program != wanted {
                    program = wanted;
                    unsafe {
                        gl_use_program(program);
                        gl_bind_vertex_array(tier.pipelines.vao_sprite);
                        gl_bind_buffer(GL_ARRAY_BUFFER, tier.pipelines.sprites);
                    }
                }
                unsafe {
                    gl_active_texture(GL_TEXTURE0);
                    gl_bind_texture(GL_TEXTURE_2D, texture);
                }
                sprite_attribs(run.base as usize * std::mem::size_of::<SpriteInstance>());
            }
            // without the world pass the walk makes no world run
            #[cfg(not(feature = "3d"))]
            RunKind::World(_) => continue,
            RunKind::Glass => {
                let Some(targets) = tier.glass.as_ref() else { continue };
                // the pyramid is blurred out of the scene AS DRAWN
                // SO FAR — everything below this pane, and nothing
                // above it. A batch that shares reads the one the
                // pane around it had built
                if !run.reuse {
                    build_pyramid(&tier.pipelines, targets, run.levels);
                }
                program = tier.pipelines.glass;
                unsafe {
                    // the pyramid re-pointed the shared framebuffer
                    // at its own levels; the scene has to be put
                    // back before the pane draws into it
                    gl_bind_framebuffer(GL_FRAMEBUFFER, targets.fbo);
                    gl_framebuffer_texture_2d(
                        GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, targets.scene, 0,
                    );
                    gl_viewport(0, 0, physical.0 as i32, physical.1 as i32);
                    gl_use_program(program);
                    if run.strokes.1 > 0 {
                        let own = &tier.batches.strokes[run.strokes.0 as usize..][..run.strokes.1 as usize];
                        gl_uniform4fv(tier.pipelines.glass_strokes, own.as_ptr().cast::<f32>(), own.len());
                    }
                    gl_bind_vertex_array(tier.pipelines.vao_glass);
                    gl_bind_buffer(GL_ARRAY_BUFFER, tier.pipelines.glass_buffer);
                    gl_active_texture(GL_TEXTURE0);
                    gl_bind_texture(GL_TEXTURE_2D, targets.ping);
                }
                glass_attribs(run.base as usize * std::mem::size_of::<GlassInstance>());
            }
        }
        let erase = run.kind == RunKind::Knockout;
        let premultiplied =
            matches!(run.kind, RunKind::Premultiplied | RunKind::PremultipliedTexture(_));
        if erase {
            // the target keeps `1 - alpha` of itself, colour and alpha
            // alike, and nothing is painted
            unsafe {
                gl_blend_func_separate(GL_ZERO, GL_ONE_MINUS_SRC_ALPHA, GL_ZERO, GL_ONE_MINUS_SRC_ALPHA);
            }
        }
        if premultiplied {
            // the colour already carries its alpha: it adds whole
            unsafe {
                gl_blend_func_separate(GL_ONE, GL_ONE_MINUS_SRC_ALPHA, GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
            }
        }
        unsafe { gl_draw_arrays_instanced(GL_TRIANGLES, 0, 6, run.count as i32) };
        if erase || premultiplied {
            // the house blend, for every run after it
            unsafe {
                gl_blend_func_separate(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA, GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
            }
        }
    }
}

/// The frame's target, bound and cleared. A pane READS what is under it,
/// so a frame that holds one cannot draw at the drawable: the drawable is
/// write-only. It goes to a texture and comes back at the end. A frame
/// in parts may hold its panes in a later part: there the list says.
fn open_scene(tier: &mut Tier, display: &DisplayList, physical: (u32, u32), canvas: Color, walked: Walked) -> u32 {
    let wants_glass = match walked {
        Walked::Whole => tier.batches.runs.iter().any(|run| run.kind == RunKind::Glass),
        Walked::Part => display.iter().any(|command| matches!(command, DrawCommand::Backdrop { .. })),
    };
    if wants_glass {
        let stale = tier.glass.as_ref().is_none_or(|targets| targets.size != physical);
        if stale {
            if let Some(old) = tier.glass.take() {
                old.release();
            }
            tier.glass = GlassTargets::new(physical);
        }
    }
    let scene_fbo = match (wants_glass, tier.glass.as_ref()) {
        (true, Some(targets)) => targets.fbo,
        // no pane, or the targets refused: straight at the drawable,
        // and a refused pane paints without its blur rather than
        // failing to present
        _ => 0,
    };
    unsafe {
        gl_bind_framebuffer(GL_FRAMEBUFFER, scene_fbo);
        gl_viewport(0, 0, physical.0 as i32, physical.1 as i32);
        // the canvas colour goes on STRAIGHT, the way the
        // rasterizer fills its bitmap with it — nothing has
        // blended yet
        gl_clear_color(
            canvas.r as f32 / 255.0,
            canvas.g as f32 / 255.0,
            canvas.b as f32 / 255.0,
            canvas.a as f32 / 255.0,
        );
        gl_clear(GL_COLOR_BUFFER_BIT);
    }
    scene_fbo
}

pub(crate) const GL_FRAMEBUFFER: u32 = 0x8D40;

/// One world frame drawn by the world pass alone and read back, top row
/// first — for the parity harness. `None` without a tier, or when the
/// world pass cannot stand on this device.
#[cfg(feature = "3d")]
pub(crate) fn world_rgba(frame: &std::rc::Rc<bunny_ui::world::WorldFrame>, images: &dyn ImageEngine) -> Option<Vec<u8>> {
    TIER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let tier = slot.as_mut()?;
        let rgba = tier.ground.world.draw_single(frame, images);
        unsafe { gl_finish() };
        rgba
    })
}

/// What the GPU took over the world jobs whose timers came back since the
/// last ask — for the parity harness. A browser hands a timer's measure
/// over a task or more after the frame that set it.
#[cfg(feature = "3d")]
pub(crate) fn world_timings() -> Vec<bunny_ui::gpu::world::WorldTiming> {
    use bunny_ui::gpu::world::WorldGround;
    TIER.with(|slot| slot.borrow_mut().as_mut().map(|tier| tier.ground.world.take_timings()).unwrap_or_default())
}

/// `before` drawn whole by the world pass alone, then `after` over it —
/// slid by `shift`, then `rects` drawn again — read back top row first,
/// for the parity harness.
#[cfg(feature = "3d")]
pub(crate) fn world_over_rgba(
    before: &std::rc::Rc<bunny_ui::world::WorldFrame>,
    after: &std::rc::Rc<bunny_ui::world::WorldFrame>,
    shift: [i32; 2],
    rects: &[[u32; 4]],
    images: &dyn ImageEngine,
) -> Option<Vec<u8>> {
    TIER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let tier = slot.as_mut()?;
        let rgba = tier.ground.world.draw_over(before, after, shift, rects, images);
        unsafe { gl_finish() };
        rgba
    })
}

/// Reads the drawable back, top row first — GL counts from the bottom
/// and the rasterizer counts from the top, so the rows mirror once.
/// This STALLS; only a harness may call it.
pub(crate) fn read_rgba(physical: (u32, u32)) -> Vec<u8> {
    let (width, height) = (physical.0 as usize, physical.1 as usize);
    let mut flipped = vec![0u8; width * height * 4];
    unsafe {
        gl_finish();
        gl_read_pixels(
            0,
            0,
            width as i32,
            height as i32,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            flipped.as_mut_ptr(),
            flipped.len(),
        );
    }
    let mut rows = vec![0u8; width * height * 4];
    let pitch = width * 4;
    for y in 0..height {
        let from = (height - 1 - y) * pitch;
        rows[y * pitch..y * pitch + pitch].copy_from_slice(&flipped[from..from + pitch]);
    }
    rows
}

/// The last shader complaint the border kept, for a message a person
/// can act on.
#[allow(dead_code)]
pub(crate) fn last_log() -> String {
    let mut buffer = vec![0u8; 1024];
    let len = unsafe { gl_last_log(buffer.as_mut_ptr(), buffer.len()) };
    buffer.truncate(len);
    String::from_utf8_lossy(&buffer).into_owned()
}
