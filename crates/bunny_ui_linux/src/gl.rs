//! EGL/OpenGL presentation — the SAME display list, presented by the GPU.
//!
//! This module is the Linux twin of the windows shell's d3d module: the
//! display list does not change, the pixels must not change (within the
//! anti-aliasing tolerance the parity tests pin down). The CPU raster
//! stays as the oracle, the headless path and the fallback — this
//! backend exists because a full-window repaint must cost less than a
//! millisecond at ANY window size.
//!
//! House rules apply: no dependencies. EGL comes in through `dlopen` of
//! the system's own `libEGL.so.1` (the d3dcompiler discipline: resolved
//! at runtime, absence prints one line and the CPU presents), and every
//! GL 3.3 symbol resolves through `eglGetProcAddress` — a documented
//! Mesa premise (it answers core names, not just extensions; any NULL
//! is a refusal). The window's EGL surface wraps the wayland surface
//! through `libwayland-egl.so.1`, dlopened the same way. Zero build
//! steps, zero new link-time dependencies.
//!
//! The GPU is the DEFAULT presentation of a window; `BUNNY_PRESENT=cpu`
//! forces the CPU raster, and any failure to come up falls back to it
//! with one line on stderr. The choice happens ONCE, at window creation.
//! One documented exception to never-switch-mid-flight: a reset context
//! (GPU hang recovery) — the shell recreates the whole stack ONCE in
//! silence, and lost again the window presents by CPU for its life.
//!
//! The LAW of the port: every policy decision — snapping, radius
//! clamps, stroke thickness, shadow reach, the clip stack — is resolved
//! on the CPU in f64, operation by operation the way raster.rs resolves
//! it. The instances carry snapped device pixels in f32 (integers,
//! exact) and the shaders are pure coverage evaluators, blind to DPI.
//!
//! Premises (documented, not checked): a NON-sRGB config forever — the
//! CPU raster blends in gamma space, and an sRGB framebuffer would
//! linearize the blending and break parity. `eglSwapInterval(0)` is
//! LOAD-BEARING: Mesa otherwise blocks inside `eglSwapBuffers` on its
//! own internal frame callback — double-throttled while visible and
//! DEADLOCKED when occluded (callbacks stop entirely); pacing is 100%
//! the shell's own `wl_surface.frame` road. And no bare commit ever
//! follows a present: the swap IS the commit.
//!
//! Two traps of the windows port dissolve here, for the better: the
//! per-run base index rides the vertex-attrib-pointer byte offset (GL's
//! instancing reads wherever the pointer says — no per-draw constant
//! write), and the fractional-DPI blit pass does not exist (the wayland
//! buffer is always exactly the physical raster; the compositor scales
//! by `buffer_scale`). One trap is new: `gl_FragCoord` counts from the
//! BOTTOM-left — the fragment shaders flip it back to the raster's
//! top-left space, and the offscreen readback flips its rows.

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_uint, c_void, CString};

use bunny_ui::image_engine::ImageEngine;
use bunny_ui::layout::{Color, DisplayList, Size};
use bunny_ui::text_engine::TextEngine;

use bunny_ui::glass::slab::Stroke;
use bunny_ui::gpu::walk::{
    build_frame, AtlasFull, AtlasGround, DrawRun, FrameBatches, GlassInstance, RectInstance,
    RoundClip, RunAtlas, RunKind, SpriteInstance, TurnedInstance, GLASS_MAX_LEVEL,
};

// MARK: - FFI border (dlopen the door, eglGetProcAddress the hallway)

unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}

const RTLD_NOW: c_int = 2;

// EGL vocabulary — values from the Khronos registry, stable ABI.
type EglDisplay = *mut c_void;
type EglConfig = *mut c_void;
type EglContext = *mut c_void;
type EglSurface = *mut c_void;
type EglBool = c_uint;

const EGL_PLATFORM_WAYLAND: u32 = 0x31D8;
const EGL_PLATFORM_XCB_EXT: u32 = 0x31DC;
const EGL_PLATFORM_SURFACELESS_MESA: u32 = 0x31DD;
const EGL_OPENGL_API: u32 = 0x30A2;
const EGL_NO_CONTEXT: EglContext = std::ptr::null_mut();
const EGL_NO_SURFACE: EglSurface = std::ptr::null_mut();
const EGL_SURFACE_TYPE: i32 = 0x3033;
const EGL_WINDOW_BIT: i32 = 0x0004;
const EGL_PBUFFER_BIT: i32 = 0x0001;
const EGL_RENDERABLE_TYPE: i32 = 0x3040;
const EGL_OPENGL_BIT: i32 = 0x0008;
const EGL_RED_SIZE: i32 = 0x3024;
const EGL_GREEN_SIZE: i32 = 0x3023;
const EGL_BLUE_SIZE: i32 = 0x3022;
const EGL_ALPHA_SIZE: i32 = 0x3021;
const EGL_DEPTH_SIZE: i32 = 0x3025;
const EGL_STENCIL_SIZE: i32 = 0x3026;
const EGL_NONE: i32 = 0x3038;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_CONTEXT_MAJOR_VERSION: i32 = 0x3098;
const EGL_CONTEXT_MINOR_VERSION: i32 = 0x30FB;
const EGL_CONTEXT_OPENGL_PROFILE_MASK: i32 = 0x30FD;
const EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT: i32 = 0x0001;
const EGL_CONTEXT_LOST: u32 = 0x300E;

struct EglFns {
    get_platform_display:
        unsafe extern "C" fn(u32, *mut c_void, *const isize) -> EglDisplay,
    initialize: unsafe extern "C" fn(EglDisplay, *mut i32, *mut i32) -> EglBool,
    bind_api: unsafe extern "C" fn(u32) -> EglBool,
    choose_config:
        unsafe extern "C" fn(EglDisplay, *const i32, *mut EglConfig, i32, *mut i32) -> EglBool,
    create_context:
        unsafe extern "C" fn(EglDisplay, EglConfig, EglContext, *const i32) -> EglContext,
    create_window_surface:
        unsafe extern "C" fn(EglDisplay, EglConfig, *mut c_void, *const i32) -> EglSurface,
    /// The EGL 1.5 platform road: the native window is a POINTER to
    /// the platform's window type (for xcb, `*mut xcb_window_t`) —
    /// the classic pass-the-xid-by-value trap dissolves here.
    create_platform_window_surface:
        unsafe extern "C" fn(EglDisplay, EglConfig, *mut c_void, *const isize) -> EglSurface,
    create_pbuffer_surface:
        unsafe extern "C" fn(EglDisplay, EglConfig, *const i32) -> EglSurface,
    make_current:
        unsafe extern "C" fn(EglDisplay, EglSurface, EglSurface, EglContext) -> EglBool,
    swap_buffers: unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBool,
    swap_interval: unsafe extern "C" fn(EglDisplay, i32) -> EglBool,
    destroy_surface: unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBool,
    destroy_context: unsafe extern "C" fn(EglDisplay, EglContext) -> EglBool,
    get_error: unsafe extern "C" fn() -> u32,
    get_proc_address: unsafe extern "C" fn(*const c_char) -> *mut c_void,
}

struct WlEglFns {
    window_create: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> *mut c_void,
    window_resize: unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int),
    window_destroy: unsafe extern "C" fn(*mut c_void),
}

/// Both doors resolved once — a system without them presents by CPU.
struct Loader {
    egl: EglFns,
    wl_egl: WlEglFns,
}

fn resolve(handle: *mut c_void, name: &CString) -> Option<*mut c_void> {
    let symbol = unsafe { dlsym(handle, name.as_ptr()) };
    (!symbol.is_null()).then_some(symbol)
}

fn loader() -> Option<&'static Loader> {
    static LOADER: std::sync::OnceLock<Option<Loader>> = std::sync::OnceLock::new();
    LOADER
        .get_or_init(|| {
            let egl_lib = unsafe { dlopen(c"libEGL.so.1".as_ptr(), RTLD_NOW) };
            let wl_lib = unsafe { dlopen(c"libwayland-egl.so.1".as_ptr(), RTLD_NOW) };
            if egl_lib.is_null() || wl_lib.is_null() {
                return None;
            }
            // one macro-free table: any missing symbol refuses the road
            let sym = |name: &str| resolve(egl_lib, &CString::new(name).expect("egl name"));
            let wl_sym = |name: &str| resolve(wl_lib, &CString::new(name).expect("wl name"));
            unsafe {
                Some(Loader {
                    egl: EglFns {
                        get_platform_display: std::mem::transmute(sym("eglGetPlatformDisplay")?),
                        initialize: std::mem::transmute(sym("eglInitialize")?),
                        bind_api: std::mem::transmute(sym("eglBindAPI")?),
                        choose_config: std::mem::transmute(sym("eglChooseConfig")?),
                        create_context: std::mem::transmute(sym("eglCreateContext")?),
                        create_window_surface: std::mem::transmute(sym("eglCreateWindowSurface")?),
                        create_platform_window_surface: std::mem::transmute(sym(
                            "eglCreatePlatformWindowSurface",
                        )?),
                        create_pbuffer_surface: std::mem::transmute(sym(
                            "eglCreatePbufferSurface",
                        )?),
                        make_current: std::mem::transmute(sym("eglMakeCurrent")?),
                        swap_buffers: std::mem::transmute(sym("eglSwapBuffers")?),
                        swap_interval: std::mem::transmute(sym("eglSwapInterval")?),
                        destroy_surface: std::mem::transmute(sym("eglDestroySurface")?),
                        destroy_context: std::mem::transmute(sym("eglDestroyContext")?),
                        get_error: std::mem::transmute(sym("eglGetError")?),
                        get_proc_address: std::mem::transmute(sym("eglGetProcAddress")?),
                    },
                    wl_egl: WlEglFns {
                        window_create: std::mem::transmute(wl_sym("wl_egl_window_create")?),
                        window_resize: std::mem::transmute(wl_sym("wl_egl_window_resize")?),
                        window_destroy: std::mem::transmute(wl_sym("wl_egl_window_destroy")?),
                    },
                })
            }
        })
        .as_ref()
}

// GL vocabulary — values from the Khronos registry, stable ABI.
type GlEnum = c_uint;
type GlSync = *mut c_void;

const GL_RENDERER: GlEnum = 0x1F01;
const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
const GL_BLEND: GlEnum = 0x0BE2;
const GL_SCISSOR_TEST: GlEnum = 0x0C11;
#[cfg(feature = "3d")]
const GL_TIME_ELAPSED: GlEnum = 0x88BF;
#[cfg(feature = "3d")]
const GL_QUERY_RESULT: GlEnum = 0x8866;
#[cfg(feature = "3d")]
const GL_QUERY_RESULT_AVAILABLE: GlEnum = 0x8867;
const GL_DEPTH_TEST: GlEnum = 0x0B71;
const GL_CULL_FACE: GlEnum = 0x0B44;
const GL_SRC_ALPHA: GlEnum = 0x0302;
const GL_ONE_MINUS_SRC_ALPHA: GlEnum = 0x0303;
/// The alpha of a fragment's SECOND output, as a blend factor: core
/// since 3.3, and what a pane's blend takes its alpha from.
const GL_SRC1_ALPHA: GlEnum = 0x8589;
const GL_ONE: GlEnum = 1;
const GL_ZERO: GlEnum = 0;
const GL_TRIANGLES: GlEnum = 0x0004;
const GL_ARRAY_BUFFER: GlEnum = 0x8892;
const GL_UNIFORM_BUFFER: GlEnum = 0x8A11;
const GL_STREAM_DRAW: GlEnum = 0x88E0;
const GL_FLOAT: GlEnum = 0x1406;
const GL_UNSIGNED_BYTE: GlEnum = 0x1401;
const GL_TEXTURE_2D: GlEnum = 0x0DE1;
const GL_TEXTURE0: GlEnum = 0x84C0;
const GL_RGBA8: GlEnum = 0x8058;
// the blur pyramid: sampling decodes and, with GL_FRAMEBUFFER_SRGB on
// for those passes alone, writing encodes — the chain averages in
// LINEAR light for free
const GL_SRGB8_ALPHA8: GlEnum = 0x8C43;
const GL_FRAMEBUFFER_SRGB: GlEnum = 0x8DB9;
const GL_LINEAR: i32 = 0x2601;
const GL_LINEAR_MIPMAP_LINEAR: i32 = 0x2703;
const GL_TEXTURE_MAX_LEVEL: GlEnum = 0x813D;
const GL_RGBA: GlEnum = 0x1908;
const GL_TEXTURE_MIN_FILTER: GlEnum = 0x2801;
const GL_TEXTURE_MAG_FILTER: GlEnum = 0x2800;
const GL_TEXTURE_WRAP_S: GlEnum = 0x2802;
const GL_TEXTURE_WRAP_T: GlEnum = 0x2803;
const GL_NEAREST: i32 = 0x2600;
const GL_CLAMP_TO_EDGE: i32 = 0x812F;
const GL_UNPACK_ALIGNMENT: GlEnum = 0x0CF5;
const GL_UNPACK_ROW_LENGTH: GlEnum = 0x0CF2;
const GL_PACK_ALIGNMENT: GlEnum = 0x0D05;
const GL_VERTEX_SHADER: GlEnum = 0x8B31;
const GL_FRAGMENT_SHADER: GlEnum = 0x8B30;
const GL_COMPILE_STATUS: GlEnum = 0x8B81;
const GL_LINK_STATUS: GlEnum = 0x8B82;
const GL_FRAMEBUFFER: GlEnum = 0x8D40;
const GL_COLOR_ATTACHMENT0: GlEnum = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: GlEnum = 0x8CD5;
const GL_MAX_TEXTURE_SIZE: GlEnum = 0x0D33;
const GL_SYNC_GPU_COMMANDS_COMPLETE: GlEnum = 0x9117;
const GL_SYNC_FLUSH_COMMANDS_BIT: u32 = 0x0001;
const GL_ALREADY_SIGNALED: GlEnum = 0x911A;
const GL_CONDITION_SATISFIED: GlEnum = 0x911C;

/// The GL 3.3 core surface this module speaks, resolved through
/// `eglGetProcAddress` after the display initializes. One struct, one
/// resolve, every pointer checked — a missing symbol refuses the road.
#[derive(Clone, Copy)]
struct GlFns {
    get_error: unsafe extern "C" fn() -> GlEnum,
    get_integerv: unsafe extern "C" fn(GlEnum, *mut i32),
    get_string: unsafe extern "C" fn(GlEnum) -> *const c_char,
    enable: unsafe extern "C" fn(GlEnum),
    disable: unsafe extern "C" fn(GlEnum),
    viewport: unsafe extern "C" fn(i32, i32, i32, i32),
    clear_color: unsafe extern "C" fn(f32, f32, f32, f32),
    clear: unsafe extern "C" fn(u32),
    blend_func_separate: unsafe extern "C" fn(GlEnum, GlEnum, GlEnum, GlEnum),
    gen_buffers: unsafe extern "C" fn(i32, *mut u32),
    bind_buffer: unsafe extern "C" fn(GlEnum, u32),
    buffer_data: unsafe extern "C" fn(GlEnum, isize, *const c_void, GlEnum),
    buffer_sub_data: unsafe extern "C" fn(GlEnum, isize, isize, *const c_void),
    gen_vertex_arrays: unsafe extern "C" fn(i32, *mut u32),
    bind_vertex_array: unsafe extern "C" fn(u32),
    enable_vertex_attrib_array: unsafe extern "C" fn(u32),
    vertex_attrib_pointer:
        unsafe extern "C" fn(u32, i32, GlEnum, u8, i32, *const c_void),
    vertex_attrib_divisor: unsafe extern "C" fn(u32, u32),
    draw_arrays: unsafe extern "C" fn(GlEnum, i32, i32),
    draw_arrays_instanced: unsafe extern "C" fn(GlEnum, i32, i32, i32),
    gen_textures: unsafe extern "C" fn(i32, *mut u32),
    bind_texture: unsafe extern "C" fn(GlEnum, u32),
    active_texture: unsafe extern "C" fn(GlEnum),
    tex_parameteri: unsafe extern "C" fn(GlEnum, GlEnum, i32),
    tex_image_2d: unsafe extern "C" fn(
        GlEnum,
        i32,
        i32,
        i32,
        i32,
        i32,
        GlEnum,
        GlEnum,
        *const c_void,
    ),
    tex_sub_image_2d: unsafe extern "C" fn(
        GlEnum,
        i32,
        i32,
        i32,
        i32,
        i32,
        GlEnum,
        GlEnum,
        *const c_void,
    ),
    delete_textures: unsafe extern "C" fn(i32, *const u32),
    pixel_storei: unsafe extern "C" fn(GlEnum, i32),
    create_shader: unsafe extern "C" fn(GlEnum) -> u32,
    shader_source:
        unsafe extern "C" fn(u32, i32, *const *const c_char, *const i32),
    compile_shader: unsafe extern "C" fn(u32),
    get_shaderiv: unsafe extern "C" fn(u32, GlEnum, *mut i32),
    get_shader_info_log: unsafe extern "C" fn(u32, i32, *mut i32, *mut c_char),
    create_program: unsafe extern "C" fn() -> u32,
    attach_shader: unsafe extern "C" fn(u32, u32),
    bind_attrib_location: unsafe extern "C" fn(u32, u32, *const c_char),
    link_program: unsafe extern "C" fn(u32),
    get_programiv: unsafe extern "C" fn(u32, GlEnum, *mut i32),
    get_program_info_log: unsafe extern "C" fn(u32, i32, *mut i32, *mut c_char),
    use_program: unsafe extern "C" fn(u32),
    delete_shader: unsafe extern "C" fn(u32),
    delete_program: unsafe extern "C" fn(u32),
    get_uniform_location: unsafe extern "C" fn(u32, *const c_char) -> i32,
    uniform1i: unsafe extern "C" fn(i32, i32),
    uniform4f: unsafe extern "C" fn(i32, f32, f32, f32, f32),
    uniform4fv: unsafe extern "C" fn(i32, i32, *const f32),
    get_uniform_block_index: unsafe extern "C" fn(u32, *const c_char) -> u32,
    uniform_block_binding: unsafe extern "C" fn(u32, u32, u32),
    bind_buffer_base: unsafe extern "C" fn(GlEnum, u32, u32),
    fence_sync: unsafe extern "C" fn(GlEnum, u32) -> GlSync,
    client_wait_sync: unsafe extern "C" fn(GlSync, u32, u64) -> GlEnum,
    delete_sync: unsafe extern "C" fn(GlSync),
    flush: unsafe extern "C" fn(),
    gen_framebuffers: unsafe extern "C" fn(i32, *mut u32),
    bind_framebuffer: unsafe extern "C" fn(GlEnum, u32),
    framebuffer_texture_2d: unsafe extern "C" fn(GlEnum, GlEnum, GlEnum, u32, i32),
    check_framebuffer_status: unsafe extern "C" fn(GlEnum) -> GlEnum,
    delete_framebuffers: unsafe extern "C" fn(i32, *const u32),
    read_pixels:
        unsafe extern "C" fn(i32, i32, i32, i32, GlEnum, GlEnum, *mut c_void),
}

/// Resolves the whole GL table through `eglGetProcAddress`. Mesa
/// answers core names (the documented premise); any NULL refuses.
fn resolve_gl(egl: &EglFns) -> Option<GlFns> {
    let sym = |name: &str| -> Option<*mut c_void> {
        let name = CString::new(name).expect("gl name");
        let address = unsafe { (egl.get_proc_address)(name.as_ptr()) };
        (!address.is_null()).then_some(address)
    };
    macro_rules! gl {
        ($name:literal) => {
            unsafe { std::mem::transmute(sym($name)?) }
        };
    }
    Some(GlFns {
        get_error: gl!("glGetError"),
        get_integerv: gl!("glGetIntegerv"),
        get_string: gl!("glGetString"),
        enable: gl!("glEnable"),
        disable: gl!("glDisable"),
        viewport: gl!("glViewport"),
        clear_color: gl!("glClearColor"),
        clear: gl!("glClear"),
        blend_func_separate: gl!("glBlendFuncSeparate"),
        gen_buffers: gl!("glGenBuffers"),
        bind_buffer: gl!("glBindBuffer"),
        buffer_data: gl!("glBufferData"),
        buffer_sub_data: gl!("glBufferSubData"),
        gen_vertex_arrays: gl!("glGenVertexArrays"),
        bind_vertex_array: gl!("glBindVertexArray"),
        enable_vertex_attrib_array: gl!("glEnableVertexAttribArray"),
        vertex_attrib_pointer: gl!("glVertexAttribPointer"),
        vertex_attrib_divisor: gl!("glVertexAttribDivisor"),
        draw_arrays: gl!("glDrawArrays"),
        draw_arrays_instanced: gl!("glDrawArraysInstanced"),
        gen_textures: gl!("glGenTextures"),
        bind_texture: gl!("glBindTexture"),
        active_texture: gl!("glActiveTexture"),
        tex_parameteri: gl!("glTexParameteri"),
        tex_image_2d: gl!("glTexImage2D"),
        tex_sub_image_2d: gl!("glTexSubImage2D"),
        delete_textures: gl!("glDeleteTextures"),
        pixel_storei: gl!("glPixelStorei"),
        create_shader: gl!("glCreateShader"),
        shader_source: gl!("glShaderSource"),
        compile_shader: gl!("glCompileShader"),
        get_shaderiv: gl!("glGetShaderiv"),
        get_shader_info_log: gl!("glGetShaderInfoLog"),
        create_program: gl!("glCreateProgram"),
        attach_shader: gl!("glAttachShader"),
        bind_attrib_location: gl!("glBindAttribLocation"),
        link_program: gl!("glLinkProgram"),
        get_programiv: gl!("glGetProgramiv"),
        get_program_info_log: gl!("glGetProgramInfoLog"),
        use_program: gl!("glUseProgram"),
        delete_shader: gl!("glDeleteShader"),
        delete_program: gl!("glDeleteProgram"),
        get_uniform_location: gl!("glGetUniformLocation"),
        uniform1i: gl!("glUniform1i"),
        uniform4f: gl!("glUniform4f"),
        uniform4fv: gl!("glUniform4fv"),
        get_uniform_block_index: gl!("glGetUniformBlockIndex"),
        uniform_block_binding: gl!("glUniformBlockBinding"),
        bind_buffer_base: gl!("glBindBufferBase"),
        fence_sync: gl!("glFenceSync"),
        client_wait_sync: gl!("glClientWaitSync"),
        delete_sync: gl!("glDeleteSync"),
        flush: gl!("glFlush"),
        gen_framebuffers: gl!("glGenFramebuffers"),
        bind_framebuffer: gl!("glBindFramebuffer"),
        framebuffer_texture_2d: gl!("glFramebufferTexture2D"),
        check_framebuffer_status: gl!("glCheckFramebufferStatus"),
        delete_framebuffers: gl!("glDeleteFramebuffers"),
        read_pixels: gl!("glReadPixels"),
    })
}

/// The verbs the world pass adds to the 2D pass's table: GL 3.3 core
/// as well, resolved the same way. One missing leaves the worlds to the
/// CPU and the 2D road as it was.
#[cfg(feature = "3d")]
#[derive(Clone, Copy)]
struct GlWorldFns {
    uniform4fv: unsafe extern "C" fn(i32, i32, *const f32),
    delete_buffers: unsafe extern "C" fn(i32, *const u32),
    delete_vertex_arrays: unsafe extern "C" fn(i32, *const u32),
    vertex_attrib_i_pointer: unsafe extern "C" fn(u32, i32, GlEnum, i32, *const c_void),
    gen_renderbuffers: unsafe extern "C" fn(i32, *mut u32),
    delete_renderbuffers: unsafe extern "C" fn(i32, *const u32),
    bind_renderbuffer: unsafe extern "C" fn(GlEnum, u32),
    renderbuffer_storage_multisample: unsafe extern "C" fn(GlEnum, i32, GlEnum, i32, i32),
    framebuffer_renderbuffer: unsafe extern "C" fn(GlEnum, GlEnum, GlEnum, u32),
    blit_framebuffer: unsafe extern "C" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, GlEnum),
    scissor: unsafe extern "C" fn(i32, i32, i32, i32),
    gen_queries: unsafe extern "C" fn(i32, *mut u32),
    delete_queries: unsafe extern "C" fn(i32, *const u32),
    begin_query: unsafe extern "C" fn(GlEnum, u32),
    end_query: unsafe extern "C" fn(GlEnum),
    get_query_objectiv: unsafe extern "C" fn(u32, GlEnum, *mut i32),
    get_query_objectui64v: unsafe extern "C" fn(u32, GlEnum, *mut u64),
    depth_func: unsafe extern "C" fn(GlEnum),
    depth_mask: unsafe extern "C" fn(u8),
    cull_face: unsafe extern "C" fn(GlEnum),
    front_face: unsafe extern "C" fn(GlEnum),
    clear_depth: unsafe extern "C" fn(f64),
    draw_elements_instanced: unsafe extern "C" fn(GlEnum, i32, GlEnum, *const c_void, i32),
    draw_buffer: unsafe extern "C" fn(GlEnum),
    draw_buffers: unsafe extern "C" fn(i32, *const GlEnum),
    read_buffer: unsafe extern "C" fn(GlEnum),
    clear_bufferfv: unsafe extern "C" fn(GlEnum, i32, *const f32),
    /// GL 4.3, or `ARB_invalidate_subdata`: a hint the pass can lose.
    invalidate_framebuffer: Option<unsafe extern "C" fn(GlEnum, i32, *const GlEnum)>,
}

/// A resolved address as the function pointer type `F` its field
/// declares.
#[cfg(feature = "3d")]
unsafe fn entry<F: Copy>(address: *mut c_void) -> F {
    assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*mut c_void>());
    unsafe { std::mem::transmute_copy::<*mut c_void, F>(&address) }
}

#[cfg(feature = "3d")]
fn resolve_world(egl: &EglFns) -> Option<GlWorldFns> {
    let sym = |name: &str| -> Option<*mut c_void> {
        let name = CString::new(name).expect("gl name");
        let address = unsafe { (egl.get_proc_address)(name.as_ptr()) };
        (!address.is_null()).then_some(address)
    };
    macro_rules! gl {
        ($name:literal) => {
            unsafe { entry(sym($name)?) }
        };
    }
    Some(GlWorldFns {
        uniform4fv: gl!("glUniform4fv"),
        delete_buffers: gl!("glDeleteBuffers"),
        delete_vertex_arrays: gl!("glDeleteVertexArrays"),
        vertex_attrib_i_pointer: gl!("glVertexAttribIPointer"),
        gen_renderbuffers: gl!("glGenRenderbuffers"),
        delete_renderbuffers: gl!("glDeleteRenderbuffers"),
        bind_renderbuffer: gl!("glBindRenderbuffer"),
        renderbuffer_storage_multisample: gl!("glRenderbufferStorageMultisample"),
        framebuffer_renderbuffer: gl!("glFramebufferRenderbuffer"),
        blit_framebuffer: gl!("glBlitFramebuffer"),
        scissor: gl!("glScissor"),
        gen_queries: gl!("glGenQueries"),
        delete_queries: gl!("glDeleteQueries"),
        begin_query: gl!("glBeginQuery"),
        end_query: gl!("glEndQuery"),
        get_query_objectiv: gl!("glGetQueryObjectiv"),
        get_query_objectui64v: gl!("glGetQueryObjectui64v"),
        depth_func: gl!("glDepthFunc"),
        depth_mask: gl!("glDepthMask"),
        cull_face: gl!("glCullFace"),
        front_face: gl!("glFrontFace"),
        clear_depth: gl!("glClearDepth"),
        draw_elements_instanced: gl!("glDrawElementsInstanced"),
        draw_buffer: gl!("glDrawBuffer"),
        draw_buffers: gl!("glDrawBuffers"),
        read_buffer: gl!("glReadBuffer"),
        clear_bufferfv: gl!("glClearBufferfv"),
        invalidate_framebuffer: sym("glInvalidateFramebuffer").map(|address| unsafe { entry(address) }),
    })
}

// MARK: - Shaders (the shared sources, in this tier's dialect)

use bunny_ui::gpu::shaders::PRELUDE_330 as SHADER_PRELUDE;
use bunny_ui::gpu::shaders::{
    BLIT_FRAG, BLUR_FRAG, FULL_VERT, GLASS_FRAG_BODY, GLASS_VERT, LIVE_FRAG_BODY,
    MASK_FRAG_BODY, MASK_VERT, PREMULTIPLIED_FRAG_BODY, RECT_FRAG_BODY, RECT_VERT, SHARED_FRAG,
    SPRITE_FRAG_BODY, SPRITE_VERT, TURNED_FRAG_BODY, TURNED_VERT,
};
use bunny_ui::image_engine::PixelFormat;

// MARK: - The pane's fragment (the shared body, with a second output)

// The glass body is one text for this tier and for the browser's, and
// the browser has no second output to blend with: the shared body
// writes ONE colour, straight, for the house blend. A pane on this tier
// takes the place of what it covers (`GlStack::draw_glass`), and for
// that its fragment says two things: the pixel with the coverage in its
// alpha, and how solid that pixel is. The two lines that differ are
// rewritten here, by text, when the program is built. A body that no
// longer holds one of them refuses the pipeline instead of compiling
// the old fragment under the new blend.

/// The one output the shared glass body declares.
const SHARED_PANE_OUT: &str = "out vec4 out_color;\n";
/// The two a pane declares on this tier: one colour attachment, two
/// sources for its blend.
const PANE_OUT: &str = "layout(location = 0, index = 0) out vec4 out_color;\n\
layout(location = 0, index = 1) out vec4 out_solid;\n";
/// What the shared body writes: straight alpha, for the house blend.
const SHARED_PANE_WRITE: &str =
    "out_color = vec4(color.rgb, color.a * coverage * v_opacity * clip_cov(p));";
/// What a pane writes on this tier: the colour lands by the coverage,
/// and the alpha that lands is the pixel's own.
const PANE_WRITE: &str = "out_color = vec4(color.rgb, coverage * v_opacity * clip_cov(p));\n    \
out_solid = vec4(0.0, 0.0, 0.0, color.a);";

/// The glass fragment this tier compiles: `body` (the shared
/// `GLASS_FRAG_BODY`) with the output a pane's blend reads added.
/// `Err` names the text that is gone when the body has changed under
/// the rewrite.
fn pane_fragment(body: &str) -> Result<String, String> {
    let mut source = body.to_owned();
    for (shared, pane) in [(SHARED_PANE_OUT, PANE_OUT), (SHARED_PANE_WRITE, PANE_WRITE)] {
        if body.matches(shared).count() != 1 {
            return Err(format!(
                "the shared glass body does not hold `{}` exactly once",
                shared.trim_end()
            ));
        }
        source = source.replacen(shared, pane, 1);
    }
    Ok(source)
}

// MARK: - The stack (display, context, pipelines, fixed state)

/// Everything a render target needs, window or offscreen: the EGL
/// display+context pair and the compiled pipelines. Built once; any
/// failure prints one line and the caller falls back to the CPU.
struct GlStack {
    egl: &'static Loader,
    gl: GlFns,
    display: EglDisplay,
    config: EglConfig,
    context: EglContext,
    rect_program: u32,
    sprite_program: u32,
    /// The feeds' program: the sprite vertex over a LINEAR sampler, so a
    /// picture of one size lands in a box of another.
    live_program: u32,
    /// Premultiplied pictures, texel for texel — [`RunKind::Premultiplied`],
    /// drawn under `ONE, ONE_MINUS_SRC_ALPHA`.
    premultiplied_program: u32,
    /// Pictures under an affine map — [`RunKind::Turned`].
    turned_program: u32,
    mask_program: u32,
    mask_quad: i32,
    /// The three programs liquid glass adds: the pane itself, one
    /// separable blur pass, and the copy of the offscreen scene onto
    /// the target a frame with glass cannot draw into directly.
    glass_program: u32,
    /// Where the pane's program keeps the strokes of a fused piece.
    glass_strokes: i32,
    blur_program: u32,
    blit_program: u32,
    blur_step: i32,
    blur_mode: i32,
    vao_rect: u32,
    vao_sprite: u32,
    vao_glass: u32,
    vao_turned: u32,
    /// A vertex array with no attributes at all — the fullscreen
    /// triangle needs one bound, and it must not be a rect's.
    vao_full: u32,
    frame_ubo: u32,
    round_ubo: u32,
    /// The Frame block's cached viewport — written on change only.
    frame_viewport: (f32, f32),
    /// The world pass's verbs, when the driver answers every one.
    #[cfg(feature = "3d")]
    world_fns: Option<GlWorldFns>,
}

const UBO_FRAME_BINDING: u32 = 0;
const UBO_ROUND_BINDING: u32 = 1;

unsafe fn compile_stage(gl: &GlFns, kind: GlEnum, sources: &[&str]) -> Result<u32, String> {
    unsafe {
        let shader = (gl.create_shader)(kind);
        let joined: String = sources.concat();
        let source = CString::new(joined).expect("shader source without NUL");
        let pointer = source.as_ptr();
        (gl.shader_source)(shader, 1, &pointer, std::ptr::null());
        (gl.compile_shader)(shader);
        let mut status = 0;
        (gl.get_shaderiv)(shader, GL_COMPILE_STATUS, &mut status);
        if status == 0 {
            let mut log = vec![0u8; 2048];
            let mut length = 0;
            (gl.get_shader_info_log)(shader, log.len() as i32, &mut length, log.as_mut_ptr().cast());
            (gl.delete_shader)(shader);
            return Err(String::from_utf8_lossy(&log[..length.max(0) as usize]).into_owned());
        }
        Ok(shader)
    }
}

/// Compiles and links one pipeline; attribute names bind to fixed
/// locations BEFORE the link so the layout is deterministic.
unsafe fn build_program(
    gl: &GlFns,
    vert: &[&str],
    frag: &[&str],
    attribs: &[&std::ffi::CStr],
) -> Result<u32, String> {
    unsafe {
        let vs = compile_stage(gl, GL_VERTEX_SHADER, vert)?;
        let fs = match compile_stage(gl, GL_FRAGMENT_SHADER, frag) {
            Ok(fs) => fs,
            Err(log) => {
                (gl.delete_shader)(vs);
                return Err(log);
            }
        };
        let program = (gl.create_program)();
        (gl.attach_shader)(program, vs);
        (gl.attach_shader)(program, fs);
        for (index, name) in attribs.iter().enumerate() {
            (gl.bind_attrib_location)(program, index as u32, name.as_ptr());
        }
        (gl.link_program)(program);
        (gl.delete_shader)(vs);
        (gl.delete_shader)(fs);
        let mut status = 0;
        (gl.get_programiv)(program, GL_LINK_STATUS, &mut status);
        if status == 0 {
            let mut log = vec![0u8; 2048];
            let mut length = 0;
            (gl.get_program_info_log)(
                program,
                log.len() as i32,
                &mut length,
                log.as_mut_ptr().cast(),
            );
            (gl.delete_program)(program);
            return Err(String::from_utf8_lossy(&log[..length.max(0) as usize]).into_owned());
        }
        // uniform blocks bind once; the sampler slot likewise
        let frame = (gl.get_uniform_block_index)(program, c"Frame".as_ptr());
        if frame != u32::MAX {
            (gl.uniform_block_binding)(program, frame, UBO_FRAME_BINDING);
        }
        let round = (gl.get_uniform_block_index)(program, c"Round".as_ptr());
        if round != u32::MAX {
            (gl.uniform_block_binding)(program, round, UBO_ROUND_BINDING);
        }
        (gl.use_program)(program);
        let atlas = (gl.get_uniform_location)(program, c"atlas".as_ptr());
        if atlas >= 0 {
            (gl.uniform1i)(atlas, 0);
        }
        Ok(program)
    }
}

/// What the window road wants from a config vs the offscreen road.
#[derive(Clone, Copy, PartialEq)]
enum TargetKind {
    /// An opaque window buffer (XRGB — the CPU road's twin).
    Window,
    /// A window buffer with alpha: a scene's corners fade through it,
    /// and a translucent window is composited by it.
    SceneWindow,
    /// A surfaceless/pbuffer context rendering into an FBO.
    Offscreen,
}

impl GlStack {
    fn create(kind: TargetKind, platform: u32, native_display: *mut c_void) -> Option<GlStack> {
        let result = Self::build(kind, platform, native_display);
        if let Err(reason) = &result {
            eprintln!("bunny_ui gl: {reason} — presenting by cpu");
        }
        result.ok()
    }

    fn build(
        kind: TargetKind,
        platform: u32,
        native_display: *mut c_void,
    ) -> Result<GlStack, String> {
        let loader = loader().ok_or("no libEGL.so.1 on this system")?;
        let egl = &loader.egl;
        unsafe {
            let display = match kind {
                TargetKind::Offscreen => {
                    // surfaceless first (the headless door Mesa keeps
                    // open), the caller's platform as the fallback
                    let surfaceless = (egl.get_platform_display)(
                        EGL_PLATFORM_SURFACELESS_MESA,
                        std::ptr::null_mut(),
                        std::ptr::null(),
                    );
                    if surfaceless.is_null() {
                        (egl.get_platform_display)(platform, native_display, std::ptr::null())
                    } else {
                        surfaceless
                    }
                }
                _ => (egl.get_platform_display)(platform, native_display, std::ptr::null()),
            };
            if display.is_null() {
                return Err("no EGL display".to_string());
            }
            let (mut major, mut minor) = (0, 0);
            if (egl.initialize)(display, &mut major, &mut minor) == 0 {
                return Err("EGL refused to initialize".to_string());
            }
            if (egl.bind_api)(EGL_OPENGL_API) == 0 {
                return Err("EGL has no OpenGL API".to_string());
            }
            // NON-sRGB config forever — the parity law. The scene asks
            // for alpha (its corners fade) and so does a translucent
            // window (the system composites it by that alpha);
            // everything else is opaque.
            let surface_bit = match kind {
                TargetKind::Offscreen => EGL_PBUFFER_BIT,
                _ => EGL_WINDOW_BIT,
            };
            let alpha = if kind == TargetKind::SceneWindow { 8 } else { 0 };
            let attribs = [
                EGL_SURFACE_TYPE,
                surface_bit,
                EGL_RENDERABLE_TYPE,
                EGL_OPENGL_BIT,
                EGL_RED_SIZE,
                8,
                EGL_GREEN_SIZE,
                8,
                EGL_BLUE_SIZE,
                8,
                EGL_ALPHA_SIZE,
                alpha,
                EGL_DEPTH_SIZE,
                0,
                EGL_STENCIL_SIZE,
                0,
                EGL_NONE,
            ];
            let mut config: EglConfig = std::ptr::null_mut();
            let mut found = 0;
            // surfaceless offers no surface bits at all — retry the
            // choose without the surface-type row before giving up
            let chosen = (egl.choose_config)(display, attribs.as_ptr(), &mut config, 1, &mut found)
                != 0
                && found > 0;
            if !chosen {
                let bare = [
                    EGL_RENDERABLE_TYPE,
                    EGL_OPENGL_BIT,
                    EGL_RED_SIZE,
                    8,
                    EGL_GREEN_SIZE,
                    8,
                    EGL_BLUE_SIZE,
                    8,
                    EGL_ALPHA_SIZE,
                    alpha,
                    EGL_NONE,
                ];
                if kind != TargetKind::Offscreen
                    || (egl.choose_config)(display, bare.as_ptr(), &mut config, 1, &mut found) == 0
                    || found == 0
                {
                    return Err("no EGL config fits".to_string());
                }
            }
            let context_attribs = [
                EGL_CONTEXT_MAJOR_VERSION,
                3,
                EGL_CONTEXT_MINOR_VERSION,
                3,
                EGL_CONTEXT_OPENGL_PROFILE_MASK,
                EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
                EGL_NONE,
            ];
            let context =
                (egl.create_context)(display, config, EGL_NO_CONTEXT, context_attribs.as_ptr());
            if context == EGL_NO_CONTEXT {
                return Err("no GL 3.3 core context".to_string());
            }
            // the offscreen road goes current surfaceless right away
            // (KHR_surfaceless_context — Mesa always); the window road
            // waits for its wl_egl_window, current comes later
            if kind == TargetKind::Offscreen
                && (egl.make_current)(display, EGL_NO_SURFACE, EGL_NO_SURFACE, context) == 0
            {
                // fall back to a 1×1 pbuffer as the anchor surface —
                // the FBO is the real target either way
                let tiny = [EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE];
                let anchor = (egl.create_pbuffer_surface)(display, config, tiny.as_ptr());
                if anchor == EGL_NO_SURFACE
                    || (egl.make_current)(display, anchor, anchor, context) == 0
                {
                    (egl.destroy_context)(display, context);
                    return Err("no current context for the offscreen target".to_string());
                }
            }
            let mut stack = GlStack {
                egl: loader,
                gl: resolve_gl(egl).ok_or("a GL 3.3 symbol is missing")?,
                display,
                config,
                context,
                rect_program: 0,
                sprite_program: 0,
                live_program: 0,
                premultiplied_program: 0,
                turned_program: 0,
                mask_program: 0,
                mask_quad: -1,
                glass_program: 0,
                glass_strokes: -1,
                blur_program: 0,
                blit_program: 0,
                blur_step: -1,
                blur_mode: -1,
                vao_rect: 0,
                vao_sprite: 0,
                vao_glass: 0,
                vao_turned: 0,
                vao_full: 0,
                frame_ubo: 0,
                round_ubo: 0,
                frame_viewport: (0.0, 0.0),
                #[cfg(feature = "3d")]
                world_fns: resolve_world(egl),
            };
            if kind == TargetKind::Offscreen {
                stack.finish_pipelines()?;
            }
            Ok(stack)
        }
    }

    /// Compiles the pipelines and allocates the fixed buffers — needs a
    /// CURRENT context, so the window road calls it after make_current.
    fn finish_pipelines(&mut self) -> Result<(), String> {
        let gl = &self.gl;
        unsafe {
            self.rect_program = build_program(
                gl,
                &[SHADER_PRELUDE, RECT_VERT],
                &[SHADER_PRELUDE, SHARED_FRAG, RECT_FRAG_BODY],
                &[
                c"a_rect",
                c"a_clip",
                c"a_params",
                c"a_color",
                c"a_color2",
                c"a_point2",
                c"a_radii",
            ],
            )
            .map_err(|log| format!("rect pipeline refused: {}", log.trim()))?;
            self.sprite_program = build_program(
                gl,
                &[SHADER_PRELUDE, SPRITE_VERT],
                &[SHADER_PRELUDE, SHARED_FRAG, SPRITE_FRAG_BODY],
                &[c"a_dest", c"a_tex", c"a_clip"],
            )
            .map_err(|log| format!("sprite pipeline refused: {}", log.trim()))?;
            self.live_program = build_program(
                gl,
                &[SHADER_PRELUDE, SPRITE_VERT],
                &[SHADER_PRELUDE, SHARED_FRAG, LIVE_FRAG_BODY],
                &[c"a_dest", c"a_tex", c"a_clip"],
            )
            .map_err(|log| format!("live pipeline refused: {}", log.trim()))?;
            self.premultiplied_program = build_program(
                gl,
                &[SHADER_PRELUDE, SPRITE_VERT],
                &[SHADER_PRELUDE, SHARED_FRAG, PREMULTIPLIED_FRAG_BODY],
                &[c"a_dest", c"a_tex", c"a_clip"],
            )
            .map_err(|log| format!("premultiplied pipeline refused: {}", log.trim()))?;
            self.turned_program = build_program(
                gl,
                &[SHADER_PRELUDE, TURNED_VERT],
                &[SHADER_PRELUDE, SHARED_FRAG, TURNED_FRAG_BODY],
                &[c"a_axes", c"a_origin", c"a_tex", c"a_clip"],
            )
            .map_err(|log| format!("turned pipeline refused: {}", log.trim()))?;
            self.mask_program = build_program(
                gl,
                &[SHADER_PRELUDE, MASK_VERT],
                &[SHADER_PRELUDE, SHARED_FRAG, MASK_FRAG_BODY],
                &[],
            )
            .map_err(|log| format!("mask pipeline refused: {}", log.trim()))?;
            (gl.use_program)(self.mask_program);
            self.mask_quad = (gl.get_uniform_location)(self.mask_program, c"u_quad".as_ptr());
            let pane_frag = pane_fragment(GLASS_FRAG_BODY)
                .map_err(|reason| format!("glass pipeline refused: {reason}"))?;
            self.glass_program = build_program(
                gl,
                &[SHADER_PRELUDE, GLASS_VERT],
                &[SHADER_PRELUDE, SHARED_FRAG, &pane_frag],
                &[
                    c"a_rect",
                    c"a_clip",
                    c"a_radii",
                    c"a_lens",
                    c"a_finish",
                    c"a_touch",
                    c"a_tint",
                    c"a_highlight",
                    c"a_spot",
                    c"a_slab",
                ],
            )
            .map_err(|log| format!("glass pipeline refused: {}", log.trim()))?;
            (gl.use_program)(self.glass_program);
            self.glass_strokes = (gl.get_uniform_location)(self.glass_program, c"strokes".as_ptr());
            let pyramid = (gl.get_uniform_location)(self.glass_program, c"pyramid".as_ptr());
            if pyramid >= 0 {
                (gl.uniform1i)(pyramid, 0);
            }
            self.blur_program = build_program(
                gl,
                &[SHADER_PRELUDE, FULL_VERT],
                &[SHADER_PRELUDE, BLUR_FRAG],
                &[],
            )
            .map_err(|log| format!("blur pipeline refused: {}", log.trim()))?;
            (gl.use_program)(self.blur_program);
            self.blur_step = (gl.get_uniform_location)(self.blur_program, c"blur_step".as_ptr());
            self.blur_mode = (gl.get_uniform_location)(self.blur_program, c"blur_mode".as_ptr());
            let source = (gl.get_uniform_location)(self.blur_program, c"source".as_ptr());
            if source >= 0 {
                (gl.uniform1i)(source, 0);
            }
            self.blit_program = build_program(
                gl,
                &[SHADER_PRELUDE, FULL_VERT],
                &[SHADER_PRELUDE, BLIT_FRAG],
                &[],
            )
            .map_err(|log| format!("blit pipeline refused: {}", log.trim()))?;
            (gl.use_program)(self.blit_program);
            let source = (gl.get_uniform_location)(self.blit_program, c"source".as_ptr());
            if source >= 0 {
                (gl.uniform1i)(source, 0);
            }
            let mut vaos = [0u32; 5];
            (gl.gen_vertex_arrays)(5, vaos.as_mut_ptr());
            self.vao_rect = vaos[0];
            self.vao_sprite = vaos[1];
            self.vao_glass = vaos[2];
            self.vao_full = vaos[3];
            self.vao_turned = vaos[4];
            let mut ubos = [0u32; 2];
            (gl.gen_buffers)(2, ubos.as_mut_ptr());
            self.frame_ubo = ubos[0];
            self.round_ubo = ubos[1];
            // std140: Frame = one vec2 in a 16-byte register; Round =
            // vec4 + float, padded to 32
            (gl.bind_buffer)(GL_UNIFORM_BUFFER, self.frame_ubo);
            (gl.buffer_data)(GL_UNIFORM_BUFFER, 16, std::ptr::null(), GL_STREAM_DRAW);
            (gl.bind_buffer)(GL_UNIFORM_BUFFER, self.round_ubo);
            (gl.buffer_data)(GL_UNIFORM_BUFFER, 32, std::ptr::null(), GL_STREAM_DRAW);
            (gl.bind_buffer_base)(GL_UNIFORM_BUFFER, UBO_FRAME_BINDING, self.frame_ubo);
            (gl.bind_buffer_base)(GL_UNIFORM_BUFFER, UBO_ROUND_BINDING, self.round_ubo);
            // fixed state the frame never changes: gamma-space
            // source-over with straight alpha — the LITERAL blend_px
            // formula: rgb = s·sa + d·(1−sa); a = sa + da·(1−sa)
            (gl.disable)(GL_DEPTH_TEST);
            (gl.disable)(GL_CULL_FACE);
            (gl.disable)(GL_SCISSOR_TEST);
            (gl.pixel_storei)(GL_UNPACK_ALIGNMENT, 1);
            (gl.pixel_storei)(GL_PACK_ALIGNMENT, 1);
            Ok(())
        }
    }

    /// Writes the Frame block when the target size changes — 16 bytes,
    /// orphaned (the driver renames; no stall against in-flight reads).
    unsafe fn set_viewport(&mut self, viewport: (f32, f32)) {
        if self.frame_viewport == viewport {
            return;
        }
        self.frame_viewport = viewport;
        let gl = &self.gl;
        let bytes: [f32; 4] = [viewport.0, viewport.1, 0.0, 0.0];
        unsafe {
            (gl.bind_buffer)(GL_UNIFORM_BUFFER, self.frame_ubo);
            (gl.buffer_data)(
                GL_UNIFORM_BUFFER,
                16,
                bytes.as_ptr().cast(),
                GL_STREAM_DRAW,
            );
        }
    }

    /// One pass over the bound target: clear to `canvas`, then the runs
    /// in paint order — the pipeline swaps only where rects and text
    /// alternate, and the per-run base rides the attrib pointers.
    #[allow(clippy::too_many_arguments)]
    unsafe fn encode_frame(
        &mut self,
        viewport: (f32, f32),
        canvas: Color,
        slot: &FrameSlot,
        runs: &[DrawRun],
        rounds: &[RoundClip],
        strokes: &[Stroke],
        atlas_texture: u32,
        textures: &[u64],
        corner_mask: Option<f64>,
        glass: Option<&GlassTargets>,
        target_fbo: u32,
        worlds: &[Option<(u32, u32)>],
    ) {
        unsafe {
            // a pane READS the scene, and no pass samples the target it
            // draws into: a frame with glass renders into a scene
            // texture of its own and is copied onto the real target at
            // the end. A frame without glass never binds one of these
            let scene_fbo = match glass {
                Some(targets) => {
                    (self.gl.bind_framebuffer)(GL_FRAMEBUFFER, targets.fbo);
                    (self.gl.framebuffer_texture_2d)(
                        GL_FRAMEBUFFER,
                        GL_COLOR_ATTACHMENT0,
                        GL_TEXTURE_2D,
                        targets.scene,
                        0,
                    );
                    targets.fbo
                }
                None => target_fbo,
            };
            self.set_viewport(viewport);
            let gl = &self.gl;
            (gl.viewport)(0, 0, viewport.0 as i32, viewport.1 as i32);
            (gl.clear_color)(
                canvas.r as f32 / 255.0,
                canvas.g as f32 / 255.0,
                canvas.b as f32 / 255.0,
                canvas.a as f32 / 255.0,
            );
            (gl.clear)(GL_COLOR_BUFFER_BIT);
            (gl.enable)(GL_BLEND);
            (gl.blend_func_separate)(
                GL_SRC_ALPHA,
                GL_ONE_MINUS_SRC_ALPHA,
                GL_ONE,
                GL_ONE_MINUS_SRC_ALPHA,
            );
            let mut bound: Option<RunKind> = None;
            let mut bound_round: Option<u32> = None;
            let mut bound_texture: Option<u32> = None;
            for run in runs {
                if run.kind == RunKind::Glass {
                    // the pyramid, from the scene as it stands, and then
                    // the panes over it. Both leave the state as they
                    // found it, so the next run rebinds nothing it did
                    // not already have to
                    if let Some(targets) = glass {
                        glass_pass(self, targets, scene_fbo, viewport, slot, *run, rounds, strokes);
                    }
                    bound = None;
                    bound_round = None;
                    bound_texture = None;
                    continue;
                }
                // 32 bytes per SHAPE change — a frame with no rounded
                // clip writes slot zero once; bindings persist across
                // the pipeline swaps
                if bound_round != Some(run.round) {
                    let round = &rounds[run.round as usize];
                    (gl.bind_buffer)(GL_UNIFORM_BUFFER, self.round_ubo);
                    (gl.buffer_data)(
                        GL_UNIFORM_BUFFER,
                        32,
                        (round as *const RoundClip).cast(),
                        GL_STREAM_DRAW,
                    );
                    bound_round = Some(run.round);
                }
                let swap_kind = match (bound, run.kind) {
                    (Some(RunKind::Sprites | RunKind::Texture(_)), RunKind::Sprites
                    | RunKind::Texture(_)) => false,
                    (Some(RunKind::Live(_)), RunKind::Live(_)) => false,
                    (
                        Some(RunKind::Premultiplied | RunKind::PremultipliedTexture(_)),
                        RunKind::Premultiplied | RunKind::PremultipliedTexture(_),
                    ) => false,
                    (
                        Some(RunKind::Turned | RunKind::TurnedTexture(_)),
                        RunKind::Turned | RunKind::TurnedTexture(_),
                    ) => false,
                    (was, now) => was != Some(now),
                };
                if swap_kind {
                    match run.kind {
                        // a knockout is the rects again, taken away
                        // instead of painted: the blend below is the
                        // whole difference
                        RunKind::Rects | RunKind::Knockout => {
                            (gl.use_program)(self.rect_program);
                            (gl.bind_vertex_array)(self.vao_rect);
                        }
                        RunKind::Sprites | RunKind::Texture(_) => {
                            (gl.use_program)(self.sprite_program);
                            (gl.bind_vertex_array)(self.vao_sprite);
                        }
                        // the feeds: the same sprites, through the sampler
                        RunKind::Live(_) => {
                            (gl.use_program)(self.live_program);
                            (gl.bind_vertex_array)(self.vao_sprite);
                        }
                        RunKind::Premultiplied | RunKind::PremultipliedTexture(_) => {
                            (gl.use_program)(self.premultiplied_program);
                            (gl.bind_vertex_array)(self.vao_sprite);
                        }
                        RunKind::Turned | RunKind::TurnedTexture(_) => {
                            (gl.use_program)(self.turned_program);
                            (gl.bind_vertex_array)(self.vao_turned);
                        }
                        // handled above, in a pass of its own
                        RunKind::Glass => continue,
                        // a world's target, composited with the box's
                        // veil and its clip: the sprite's road
                        RunKind::World(index) => {
                            let Some(Some((program, _))) = worlds.get(index as usize) else { continue };
                            (gl.use_program)(*program);
                            (gl.bind_vertex_array)(self.vao_sprite);
                        }
                    }
                }
                match run.kind {
                    // handled above, in a pass of its own
                    RunKind::Glass => continue,
                    RunKind::Rects | RunKind::Knockout => {
                        // the run's base = the byte offset every attrib
                        // pointer carries — the SV_InstanceID trap of
                        // the windows port, dissolved
                        (gl.bind_buffer)(GL_ARRAY_BUFFER, slot.rects.buffer);
                        let base = run.base as usize * std::mem::size_of::<RectInstance>();
                        rect_attribs(gl, base);
                    }
                    RunKind::Sprites
                    | RunKind::Texture(_)
                    | RunKind::Live(_)
                    | RunKind::World(_)
                    | RunKind::Premultiplied
                    | RunKind::PremultipliedTexture(_) => {
                        // the shared atlas, the run's own dedicated or
                        // live texture (the walk's handles ARE gl texture
                        // names on this tier), or a world's target
                        let texture = match run.kind {
                            RunKind::Texture(index)
                            | RunKind::Live(index)
                            | RunKind::PremultipliedTexture(index) => {
                                textures[index as usize] as u32
                            }
                            RunKind::World(index) => {
                                let Some(Some((_, texture))) = worlds.get(index as usize) else { continue };
                                *texture
                            }
                            _ => atlas_texture,
                        };
                        (gl.bind_buffer)(GL_ARRAY_BUFFER, slot.sprites.buffer);
                        let base = run.base as usize * std::mem::size_of::<SpriteInstance>();
                        sprite_attribs(gl, base);
                        if bound_texture != Some(texture) {
                            (gl.active_texture)(GL_TEXTURE0);
                            (gl.bind_texture)(GL_TEXTURE_2D, texture);
                            bound_texture = Some(texture);
                        }
                    }
                    RunKind::Turned | RunKind::TurnedTexture(_) => {
                        let texture = match run.kind {
                            RunKind::TurnedTexture(index) => textures[index as usize] as u32,
                            _ => atlas_texture,
                        };
                        (gl.bind_buffer)(GL_ARRAY_BUFFER, slot.turned.buffer);
                        let base = run.base as usize * std::mem::size_of::<TurnedInstance>();
                        turned_attribs(gl, base);
                        if bound_texture != Some(texture) {
                            (gl.active_texture)(GL_TEXTURE0);
                            (gl.bind_texture)(GL_TEXTURE_2D, texture);
                            bound_texture = Some(texture);
                        }
                    }
                }
                bound = Some(run.kind);
                if run.kind == RunKind::Knockout {
                    // the erase: nothing is painted, and the target keeps
                    // `1 - alpha` of itself, colour and alpha alike —
                    // source-over with the source's half dropped, the
                    // raster's `Bitmap::take`. The house blend comes back
                    // for the run that follows
                    (gl.blend_func_separate)(
                        GL_ZERO,
                        GL_ONE_MINUS_SRC_ALPHA,
                        GL_ZERO,
                        GL_ONE_MINUS_SRC_ALPHA,
                    );
                    (gl.draw_arrays_instanced)(GL_TRIANGLES, 0, 6, run.count as i32);
                    (gl.blend_func_separate)(
                        GL_SRC_ALPHA,
                        GL_ONE_MINUS_SRC_ALPHA,
                        GL_ONE,
                        GL_ONE_MINUS_SRC_ALPHA,
                    );
                    continue;
                }
                let premultiplied =
                    matches!(run.kind, RunKind::Premultiplied | RunKind::PremultipliedTexture(_));
                if premultiplied {
                    // the colour already carries its alpha: source-over
                    // adds it whole, and the house blend comes back for
                    // the run that follows
                    (gl.blend_func_separate)(
                        GL_ONE,
                        GL_ONE_MINUS_SRC_ALPHA,
                        GL_ONE,
                        GL_ONE_MINUS_SRC_ALPHA,
                    );
                    (gl.draw_arrays_instanced)(GL_TRIANGLES, 0, 6, run.count as i32);
                    (gl.blend_func_separate)(
                        GL_SRC_ALPHA,
                        GL_ONE_MINUS_SRC_ALPHA,
                        GL_ONE,
                        GL_ONE_MINUS_SRC_ALPHA,
                    );
                    continue;
                }
                (gl.draw_arrays_instanced)(GL_TRIANGLES, 0, 6, run.count as i32);
            }
            if let Some(radius) = corner_mask {
                self.mask_corners(viewport, radius);
            }
            (self.gl.bind_vertex_array)(0);
            // the scene, onto the target the caller actually presents
            if let Some(targets) = glass {
                self.blit_scene(targets, target_fbo, viewport);
            }
        }
    }


    /// The blur pyramid, from the scene as it stands right now.
    ///
    /// Level 0 is the scene at half resolution blurred to sigma 5.2
    /// device px, and each level halves again and composes another. The
    /// downsample is FUSED into the horizontal pass: it writes the
    /// smaller destination while sampling the larger source, and each
    /// bilinear tap averages a 2x2 neighbourhood on the way.
    ///
    /// `GL_FRAMEBUFFER_SRGB` is on for these passes ALONE: the pyramid
    /// encodes on write and decodes on sample, so the chain averages in
    /// linear light, while every other pass of the frame keeps blending
    /// in gamma space the way the rasterizer does.
    unsafe fn build_pyramid(&self, targets: &GlassTargets, viewport: (f32, f32), max_level: u32) {
        unsafe {
            let gl = &self.gl;
            let base = (
                (viewport.0.max(1.0) as u32).div_ceil(2).max(1),
                (viewport.1.max(1.0) as u32).div_ceil(2).max(1),
            );
            (gl.enable)(GL_FRAMEBUFFER_SRGB);
            (gl.disable)(GL_BLEND);
            (gl.bind_vertex_array)(self.vao_full);
            (gl.use_program)(self.blur_program);
            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, targets.fbo);
            for level in 0..=max_level.min(GLASS_MAX_LEVEL) {
                let width = (base.0 >> level).max(1);
                let height = (base.1 >> level).max(1);
                let inv = (1.0 / width as f32, 1.0 / height as f32);
                // level 0 reads raw scene colour, which no format
                // decodes for us
                let (source, source_level, decode) = match level {
                    0 => (targets.scene, 0.0, 1.0),
                    _ => (targets.ping, (level - 1) as f32, 0.0),
                };
                for (pass, direction) in [(targets.pong, (1.0f32, 0.0f32)), (targets.ping, (0.0, 1.0))] {
                    let (from, from_level, decoding) = match pass == targets.pong {
                        true => (source, source_level, decode),
                        false => (targets.pong, level as f32, 0.0),
                    };
                    (gl.framebuffer_texture_2d)(
                        GL_FRAMEBUFFER,
                        GL_COLOR_ATTACHMENT0,
                        GL_TEXTURE_2D,
                        pass,
                        level as i32,
                    );
                    (gl.viewport)(0, 0, width as i32, height as i32);
                    (gl.bind_texture)(GL_TEXTURE_2D, from);
                    (gl.uniform4f)(self.blur_step, inv.0, inv.1, direction.0, direction.1);
                    (gl.uniform4f)(self.blur_mode, from_level, decoding, 0.0, 0.0);
                    (gl.draw_arrays)(GL_TRIANGLES, 0, 3);
                }
            }
            (gl.disable)(GL_FRAMEBUFFER_SRGB);
            (gl.enable)(GL_BLEND);
            (gl.viewport)(0, 0, viewport.0 as i32, viewport.1 as i32);
        }
    }

    /// One batch of panes, over the scene they just read.
    unsafe fn draw_glass(
        &self,
        targets: &GlassTargets,
        scene_fbo: u32,
        slot: &FrameSlot,
        run: DrawRun,
        rounds: &[RoundClip],
        strokes: &[Stroke],
    ) {
        unsafe {
            let gl = &self.gl;
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, scene_fbo);
            (gl.framebuffer_texture_2d)(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                targets.scene,
                0,
            );
            let round = &rounds[run.round as usize];
            (gl.bind_buffer)(GL_UNIFORM_BUFFER, self.round_ubo);
            (gl.buffer_data)(
                GL_UNIFORM_BUFFER,
                32,
                (round as *const RoundClip).cast(),
                GL_STREAM_DRAW,
            );
            (gl.use_program)(self.glass_program);
            if run.strokes.1 > 0 {
                let own = &strokes[run.strokes.0 as usize..][..run.strokes.1 as usize];
                (gl.uniform4fv)(self.glass_strokes, own.len() as i32, own.as_ptr().cast());
            }
            (gl.bind_vertex_array)(self.vao_glass);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, slot.glass.buffer);
            glass_attribs(gl, run.base as usize * std::mem::size_of::<GlassInstance>());
            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(GL_TEXTURE_2D, targets.ping);
            // the pane's own blend. The scene a pane reads may not be
            // solid, on a target the system composites by its own alpha,
            // and the pixel it answers is then premultiplied with an
            // alpha of its own: it takes the PLACE of what the pane
            // covers, the raster's `Bitmap::set_replaced`. The colour
            // lands by the coverage in the first output's alpha, and the
            // alpha that lands is the second output's:
            // rgb = s·t + d·(1−t); a = sa·t + da·(1−t). Over a solid
            // scene the second alpha is 1 and this is the house blend,
            // which comes back for the run that follows
            (gl.blend_func_separate)(
                GL_SRC_ALPHA,
                GL_ONE_MINUS_SRC_ALPHA,
                GL_SRC1_ALPHA,
                GL_ONE_MINUS_SRC_ALPHA,
            );
            (gl.draw_arrays_instanced)(GL_TRIANGLES, 0, 6, run.count as i32);
            (gl.blend_func_separate)(
                GL_SRC_ALPHA,
                GL_ONE_MINUS_SRC_ALPHA,
                GL_ONE,
                GL_ONE_MINUS_SRC_ALPHA,
            );
        }
    }

    /// The offscreen scene onto the target the caller presents — an
    /// exact copy, one texel fetch per pixel.
    unsafe fn blit_scene(&self, targets: &GlassTargets, target_fbo: u32, viewport: (f32, f32)) {
        unsafe {
            let gl = &self.gl;
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, target_fbo);
            (gl.viewport)(0, 0, viewport.0 as i32, viewport.1 as i32);
            (gl.disable)(GL_BLEND);
            (gl.use_program)(self.blit_program);
            (gl.bind_vertex_array)(self.vao_full);
            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(GL_TEXTURE_2D, targets.scene);
            (gl.draw_arrays)(GL_TRIANGLES, 0, 3);
            (gl.enable)(GL_BLEND);
            (gl.bind_vertex_array)(0);
        }
    }

    /// The scene's rounded corners: four corner squares multiplied by
    /// the window's own rounded coverage — dst *= src.alpha is the
    /// premultiplied fade over an alpha surface, and everywhere else
    /// the buffer stays exactly the opaque frame.
    unsafe fn mask_corners(&self, viewport: (f32, f32), radius: f64) {
        let gl = &self.gl;
        let r = radius as f32;
        let (w, h) = viewport;
        unsafe {
            let round = RoundClip { box4: [0.0, 0.0, w, h], radii: [r; 4] };
            (gl.bind_buffer)(GL_UNIFORM_BUFFER, self.round_ubo);
            (gl.buffer_data)(
                GL_UNIFORM_BUFFER,
                32,
                (&round as *const RoundClip).cast(),
                GL_STREAM_DRAW,
            );
            (gl.use_program)(self.mask_program);
            (gl.bind_vertex_array)(self.vao_rect);
            (gl.blend_func_separate)(GL_ZERO, GL_SRC_ALPHA, GL_ZERO, GL_SRC_ALPHA);
            let quads = [
                [0.0, 0.0, r, r],
                [w - r, 0.0, w, r],
                [0.0, h - r, r, h],
                [w - r, h - r, w, h],
            ];
            for quad in quads {
                (gl.uniform4f)(self.mask_quad, quad[0], quad[1], quad[2], quad[3]);
                (gl.draw_arrays)(GL_TRIANGLES, 0, 6);
            }
            (gl.blend_func_separate)(
                GL_SRC_ALPHA,
                GL_ONE_MINUS_SRC_ALPHA,
                GL_ONE,
                GL_ONE_MINUS_SRC_ALPHA,
            );
        }
    }
}

impl Drop for GlStack {
    fn drop(&mut self) {
        // the caller tears the surface first; the context goes last.
        // Objects inside the context die with it — deleting them one
        // by one against a possibly-lost context buys nothing.
        unsafe {
            (self.egl.egl.make_current)(self.display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
            if self.context != EGL_NO_CONTEXT {
                (self.egl.egl.destroy_context)(self.display, self.context);
            }
        }
    }
}

/// The rect layout at `base` bytes: 3×vec4 + 2× normalized ubyte vec4 +
/// vec2, stride 64, divisor 1 — the RectInstance bytes, spoken to GL.
unsafe fn rect_attribs(gl: &GlFns, base: usize) {
    let stride = std::mem::size_of::<RectInstance>() as i32;
    unsafe {
        for (index, offset, count, kind, normalized) in [
            (0u32, 0usize, 4, GL_FLOAT, 0u8),
            (1, 16, 4, GL_FLOAT, 0),
            (2, 32, 4, GL_FLOAT, 0),
            (3, 48, 4, GL_UNSIGNED_BYTE, 1),
            (4, 52, 4, GL_UNSIGNED_BYTE, 1),
            (5, 56, 2, GL_FLOAT, 0),
            (6, 64, 4, GL_FLOAT, 0),
        ] {
            (gl.enable_vertex_attrib_array)(index);
            (gl.vertex_attrib_pointer)(
                index,
                count,
                kind,
                normalized,
                stride,
                (base + offset) as *const c_void,
            );
            (gl.vertex_attrib_divisor)(index, 1);
        }
    }
}

/// The two passes one glass batch takes, together — a free function so
/// the encoder's borrow of the run list does not fight the stack's own.
#[allow(clippy::too_many_arguments)]
unsafe fn glass_pass(
    stack: &GlStack,
    targets: &GlassTargets,
    scene_fbo: u32,
    viewport: (f32, f32),
    slot: &FrameSlot,
    run: DrawRun,
    rounds: &[RoundClip],
    strokes: &[Stroke],
) {
    unsafe {
        // a batch that shares reads the pyramid the pane around it had
        // built: the scene of that moment
        if !run.reuse {
            stack.build_pyramid(targets, viewport, run.levels);
        }
        stack.draw_glass(targets, scene_fbo, slot, run, rounds, strokes);
    }
}

/// The pane layout at `base` bytes: 6×vec4 + 2 normalized ubyte4 + a
/// float, then a vec4, stride 128, divisor 1.
unsafe fn glass_attribs(gl: &GlFns, base: usize) {
    let stride = std::mem::size_of::<GlassInstance>() as i32;
    unsafe {
        for (index, offset, count, kind, normalized) in [
            (0u32, 0usize, 4, GL_FLOAT, 0u8),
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
            (gl.enable_vertex_attrib_array)(index);
            (gl.vertex_attrib_pointer)(
                index,
                count,
                kind,
                normalized,
                stride,
                (base + offset) as *const c_void,
            );
            (gl.vertex_attrib_divisor)(index, 1);
        }
    }
}

/// The sprite layout at `base` bytes: 3×vec4, stride 48, divisor 1.
unsafe fn sprite_attribs(gl: &GlFns, base: usize) {
    let stride = std::mem::size_of::<SpriteInstance>() as i32;
    unsafe {
        for (index, offset) in [(0u32, 0usize), (1, 16), (2, 32)] {
            (gl.enable_vertex_attrib_array)(index);
            (gl.vertex_attrib_pointer)(
                index,
                4,
                GL_FLOAT,
                0,
                stride,
                (base + offset) as *const c_void,
            );
            (gl.vertex_attrib_divisor)(index, 1);
        }
    }
}

/// The turned picture's layout at `base` bytes: 4×vec4, stride 64, divisor 1.
unsafe fn turned_attribs(gl: &GlFns, base: usize) {
    let stride = std::mem::size_of::<TurnedInstance>() as i32;
    unsafe {
        for (index, offset) in [(0u32, 0usize), (1, 16), (2, 32), (3, 48)] {
            (gl.enable_vertex_attrib_array)(index);
            (gl.vertex_attrib_pointer)(
                index,
                4,
                GL_FLOAT,
                0,
                stride,
                (base + offset) as *const c_void,
            );
            (gl.vertex_attrib_divisor)(index, 1);
        }
    }
}

// MARK: - The GL ground (where the walk's tiles land on this tier)

/// One RGBA texture, shader-read only, CLAMP; NEAREST for the atlas and
/// the dedicated pictures (texelFetch never samples, but complete state
/// keeps every driver honest), LINEAR for a feed the sampler scales.
unsafe fn make_texture(
    gl: &GlFns,
    width: u32,
    height: u32,
    initial: Option<&[u8]>,
    linear: bool,
) -> u32 {
    unsafe {
        let filter = if linear { GL_LINEAR } else { GL_NEAREST };
        let mut texture = 0;
        (gl.gen_textures)(1, &mut texture);
        (gl.bind_texture)(GL_TEXTURE_2D, texture);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, filter);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, filter);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        (gl.tex_image_2d)(
            GL_TEXTURE_2D,
            0,
            GL_RGBA8 as i32,
            width as i32,
            height as i32,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            initial.map_or(std::ptr::null(), |bytes| bytes.as_ptr().cast()),
        );
        texture
    }
}

/// The GL tier's [`AtlasGround`]: the shared texture id lives in the
/// presenter (`shared`), dedicated handles ARE the GL texture names.
struct GlGround<'a> {
    gl: &'a GlFns,
    shared: &'a mut Option<u32>,
    /// The world pass, when the driver answers its verbs.
    #[cfg(feature = "3d")]
    world: Option<&'a mut GlWorld<Gl33>>,
}

impl AtlasGround for GlGround<'_> {
    fn ensure_shared(&mut self, size: u32) -> bool {
        if self.shared.is_some() {
            return true;
        }
        let texture = unsafe { make_texture(self.gl, size, size, None, false) };
        *self.shared = (texture != 0).then_some(texture);
        self.shared.is_some()
    }

    fn upload_shared(&mut self, x: u32, y: u32, w: u32, h: u32, bytes: &[u8], pitch_px: u32) {
        let Some(texture) = *self.shared else { return };
        unsafe {
            (self.gl.bind_texture)(GL_TEXTURE_2D, texture);
            (self.gl.pixel_storei)(GL_UNPACK_ROW_LENGTH, pitch_px as i32);
            (self.gl.tex_sub_image_2d)(
                GL_TEXTURE_2D,
                0,
                x as i32,
                y as i32,
                w as i32,
                h as i32,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                bytes.as_ptr().cast(),
            );
            (self.gl.pixel_storei)(GL_UNPACK_ROW_LENGTH, 0);
        }
    }

    fn drop_shared(&mut self) {
        if let Some(texture) = self.shared.take() {
            unsafe { (self.gl.delete_textures)(1, &texture) };
        }
    }

    fn make_dedicated(&mut self, w: u32, h: u32, bytes: &[u8], pitch_px: u32) -> Option<u64> {
        unsafe {
            (self.gl.pixel_storei)(GL_UNPACK_ROW_LENGTH, pitch_px as i32);
            let texture = make_texture(self.gl, w, h, Some(bytes), false);
            (self.gl.pixel_storei)(GL_UNPACK_ROW_LENGTH, 0);
            (texture != 0).then_some(texture as u64)
        }
    }

    fn drop_dedicated(&mut self, id: u64) {
        let texture = id as u32;
        unsafe { (self.gl.delete_textures)(1, &texture) };
    }

    fn make_live(&mut self, w: u32, h: u32, format: PixelFormat) -> Option<u64> {
        let PixelFormat::Rgba8 = format else { return None };
        let texture = unsafe { make_texture(self.gl, w, h, None, true) };
        (texture != 0).then_some(texture as u64)
    }

    fn update_live(&mut self, id: u64, w: u32, h: u32, bytes: &[u8], pitch_px: u32) -> bool {
        // the driver orders the store after the frames still sampling
        // the texture — `texSubImage2D` is synchronous with respect to
        // the queue, which `replaceRegion` on the Mac is not
        unsafe {
            let texture = id as u32;
            (self.gl.bind_texture)(GL_TEXTURE_2D, texture);
            (self.gl.pixel_storei)(GL_UNPACK_ROW_LENGTH, pitch_px as i32);
            (self.gl.tex_sub_image_2d)(
                GL_TEXTURE_2D,
                0,
                0,
                0,
                w as i32,
                h as i32,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                bytes.as_ptr().cast(),
            );
            (self.gl.pixel_storei)(GL_UNPACK_ROW_LENGTH, 0);
        }
        true
    }

    fn drop_live(&mut self, id: u64) {
        let texture = id as u32;
        unsafe { (self.gl.delete_textures)(1, &texture) };
    }

    #[cfg(feature = "3d")]
    fn world(&mut self) -> Option<&mut dyn bunny_ui::gpu::world::WorldGround> {
        let world = self.world.as_deref_mut()?;
        let refused = world.failed();
        if world.door().is_none() {
            if !refused && world.failed() {
                eprintln!("bunny_ui gl: the world shaders did not build — worlds draw on the cpu: {}", world.gl.log.trim());
            }
            return None;
        }
        world.door()
    }
}

// MARK: - The world pass (the GL family's, over this tier's pointers)

#[cfg(feature = "3d")]
use bunny_ui::gpu::gl_world::{GlFamily, GlWorld};

#[cfg(feature = "3d")]
const GL_RENDERBUFFER: GlEnum = 0x8D41;
#[cfg(feature = "3d")]
const GL_DEPTH_BUFFER_BIT: u32 = 0x0100;

/// The 2D pass's blend, put back after each world pass.
#[cfg(feature = "3d")]
const BLEND_2D: [u32; 4] = [GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA, GL_ONE, GL_ONE_MINUS_SRC_ALPHA];

/// GL 3.3 as the world pass speaks it: each verb of [`GlFamily`] is one
/// call through the tables above.
#[cfg(feature = "3d")]
struct Gl33 {
    gl: GlFns,
    world: GlWorldFns,
    /// The driver's last complaint about a program.
    log: String,
}

#[cfg(feature = "3d")]
impl Gl33 {
    /// The world pass over this context, or none when a verb is missing.
    fn pass(gl: &GlFns, world: Option<GlWorldFns>) -> Option<GlWorld<Gl33>> {
        world.map(|world| GlWorld::new(Gl33 { gl: *gl, world, log: String::new() }, BLEND_2D, 4))
    }
}

#[cfg(feature = "3d")]
impl GlFamily for Gl33 {
    fn prelude(&self) -> &'static str {
        SHADER_PRELUDE
    }

    fn program(&mut self, vertex: &str, fragment: &str, attributes: &[&str], blocks: &[(&str, u32)]) -> Result<u32, String> {
        let names: Vec<CString> = attributes.iter().map(|name| CString::new(*name).expect("attribute name")).collect();
        let names: Vec<&std::ffi::CStr> = names.iter().map(CString::as_c_str).collect();
        let program = unsafe { build_program(&self.gl, &[vertex], &[fragment], &names) }.inspect_err(|log| self.log = log.clone())?;
        for (name, binding) in blocks {
            let name = CString::new(*name).expect("block name");
            unsafe {
                let index = (self.gl.get_uniform_block_index)(program, name.as_ptr());
                if index != u32::MAX {
                    (self.gl.uniform_block_binding)(program, index, *binding);
                }
            }
        }
        Ok(program)
    }

    // GL's −1 is "none" and 0 a real place; the family's 0 is none
    fn uniform_location(&mut self, program: u32, name: &str) -> u32 {
        let name = CString::new(name).expect("uniform name");
        let at = unsafe { (self.gl.get_uniform_location)(program, name.as_ptr()) };
        (at + 1) as u32
    }

    fn use_program(&mut self, program: u32) {
        unsafe { (self.gl.use_program)(program) }
    }

    fn uniform1i(&mut self, location: u32, value: i32) {
        unsafe { (self.gl.uniform1i)(location as i32 - 1, value) }
    }

    fn uniform4fv(&mut self, location: u32, values: &[[f32; 4]]) {
        unsafe { (self.world.uniform4fv)(location as i32 - 1, values.len() as i32, values.as_ptr().cast()) }
    }

    fn create_buffer(&mut self) -> u32 {
        let mut buffer = 0;
        unsafe { (self.gl.gen_buffers)(1, &mut buffer) };
        buffer
    }

    fn delete_buffer(&mut self, buffer: u32) {
        unsafe { (self.world.delete_buffers)(1, &buffer) }
    }

    fn bind_buffer(&mut self, target: u32, buffer: u32) {
        unsafe { (self.gl.bind_buffer)(target, buffer) }
    }

    fn buffer_data(&mut self, target: u32, bytes: &[u8], usage: u32) {
        let data = if bytes.is_empty() { std::ptr::null() } else { bytes.as_ptr().cast() };
        unsafe { (self.gl.buffer_data)(target, bytes.len() as isize, data, usage) }
    }

    fn bind_buffer_base(&mut self, target: u32, index: u32, buffer: u32) {
        unsafe { (self.gl.bind_buffer_base)(target, index, buffer) }
    }

    fn create_vertex_array(&mut self) -> u32 {
        let mut array = 0;
        unsafe { (self.gl.gen_vertex_arrays)(1, &mut array) };
        array
    }

    fn delete_vertex_array(&mut self, array: u32) {
        unsafe { (self.world.delete_vertex_arrays)(1, &array) }
    }

    fn bind_vertex_array(&mut self, array: u32) {
        unsafe { (self.gl.bind_vertex_array)(array) }
    }

    fn enable_vertex_attrib_array(&mut self, index: u32) {
        unsafe { (self.gl.enable_vertex_attrib_array)(index) }
    }

    fn vertex_attrib_pointer(&mut self, index: u32, size: i32, kind: u32, normalized: bool, stride: i32, offset: usize) {
        unsafe { (self.gl.vertex_attrib_pointer)(index, size, kind, normalized as u8, stride, offset as *const c_void) }
    }

    fn vertex_attrib_i_pointer(&mut self, index: u32, size: i32, kind: u32, stride: i32, offset: usize) {
        unsafe { (self.world.vertex_attrib_i_pointer)(index, size, kind, stride, offset as *const c_void) }
    }

    fn vertex_attrib_divisor(&mut self, index: u32, divisor: u32) {
        unsafe { (self.gl.vertex_attrib_divisor)(index, divisor) }
    }

    fn create_texture(&mut self) -> u32 {
        let mut texture = 0;
        unsafe { (self.gl.gen_textures)(1, &mut texture) };
        texture
    }

    fn delete_texture(&mut self, texture: u32) {
        unsafe { (self.gl.delete_textures)(1, &texture) }
    }

    fn active_texture(&mut self, unit: u32) {
        unsafe { (self.gl.active_texture)(unit) }
    }

    fn bind_texture(&mut self, texture: u32) {
        unsafe { (self.gl.bind_texture)(GL_TEXTURE_2D, texture) }
    }

    fn tex_parameteri(&mut self, name: u32, value: i32) {
        unsafe { (self.gl.tex_parameteri)(GL_TEXTURE_2D, name, value) }
    }

    fn tex_image_2d(&mut self, level: i32, internal: u32, width: i32, height: i32, format: u32, kind: u32, bytes: &[u8]) {
        let data = if bytes.is_empty() { std::ptr::null() } else { bytes.as_ptr().cast() };
        unsafe { (self.gl.tex_image_2d)(GL_TEXTURE_2D, level, internal as i32, width, height, 0, format, kind, data) }
    }

    fn create_framebuffer(&mut self) -> u32 {
        let mut framebuffer = 0;
        unsafe { (self.gl.gen_framebuffers)(1, &mut framebuffer) };
        framebuffer
    }

    fn delete_framebuffer(&mut self, framebuffer: u32) {
        unsafe { (self.gl.delete_framebuffers)(1, &framebuffer) }
    }

    fn bind_framebuffer(&mut self, target: u32, framebuffer: u32) {
        unsafe { (self.gl.bind_framebuffer)(target, framebuffer) }
    }

    fn framebuffer_texture_2d(&mut self, attachment: u32, texture: u32) {
        unsafe { (self.gl.framebuffer_texture_2d)(GL_FRAMEBUFFER, attachment, GL_TEXTURE_2D, texture, 0) }
    }

    fn framebuffer_renderbuffer(&mut self, attachment: u32, renderbuffer: u32) {
        unsafe { (self.world.framebuffer_renderbuffer)(GL_FRAMEBUFFER, attachment, GL_RENDERBUFFER, renderbuffer) }
    }

    fn check_framebuffer_status(&mut self) -> u32 {
        unsafe { (self.gl.check_framebuffer_status)(GL_FRAMEBUFFER) }
    }

    fn create_renderbuffer(&mut self) -> u32 {
        let mut renderbuffer = 0;
        unsafe { (self.world.gen_renderbuffers)(1, &mut renderbuffer) };
        renderbuffer
    }

    fn delete_renderbuffer(&mut self, renderbuffer: u32) {
        unsafe { (self.world.delete_renderbuffers)(1, &renderbuffer) }
    }

    fn renderbuffer_storage(&mut self, renderbuffer: u32, samples: i32, internal: u32, width: i32, height: i32) {
        unsafe {
            (self.world.bind_renderbuffer)(GL_RENDERBUFFER, renderbuffer);
            (self.world.renderbuffer_storage_multisample)(GL_RENDERBUFFER, samples, internal, width, height);
        }
    }

    fn blit_color(&mut self, from: [i32; 4], to: [i32; 2]) {
        let [x0, y0, x1, y1] = [from[0], from[1], from[0] + from[2], from[1] + from[3]];
        let [u0, v0, u1, v1] = [to[0], to[1], to[0] + from[2], to[1] + from[3]];
        unsafe { (self.world.blit_framebuffer)(x0, y0, x1, y1, u0, v0, u1, v1, GL_COLOR_BUFFER_BIT, GL_NEAREST as GlEnum) }
    }

    fn scissor(&mut self, rect: [i32; 4]) {
        unsafe { (self.world.scissor)(rect[0], rect[1], rect[2], rect[3]) }
    }

    // GL 3.3 keeps timers in its core (`GL_TIME_ELAPSED`)
    fn has_timers(&self) -> bool {
        true
    }

    fn begin_timer(&mut self) -> u32 {
        let mut query = 0;
        unsafe {
            (self.world.gen_queries)(1, &mut query);
            (self.world.begin_query)(GL_TIME_ELAPSED, query);
        }
        query
    }

    fn end_timer(&mut self) {
        unsafe { (self.world.end_query)(GL_TIME_ELAPSED) }
    }

    fn read_timer(&mut self, timer: u32) -> bunny_ui::gpu::gl_world::TimerRead {
        use bunny_ui::gpu::gl_world::TimerRead;
        let mut ready = 0;
        unsafe { (self.world.get_query_objectiv)(timer, GL_QUERY_RESULT_AVAILABLE, &mut ready) };
        if ready == 0 {
            return TimerRead::Pending;
        }
        let mut nanos = 0u64;
        unsafe {
            (self.world.get_query_objectui64v)(timer, GL_QUERY_RESULT, &mut nanos);
            (self.world.delete_queries)(1, &timer);
        }
        TimerRead::Nanos(nanos)
    }

    fn invalidate_framebuffer(&mut self, target: u32, first: u32, second: u32) {
        let Some(invalidate) = self.world.invalidate_framebuffer else { return };
        let attachments: Vec<GlEnum> = [first, second].into_iter().filter(|attachment| *attachment != 0).collect();
        unsafe { invalidate(target, attachments.len() as i32, attachments.as_ptr()) }
    }

    fn draw_no_color(&mut self) {
        unsafe {
            (self.world.draw_buffer)(0);
            (self.world.read_buffer)(0);
        }
    }

    fn draw_buffers(&mut self, count: u32) {
        const ATTACHMENTS: [GlEnum; 2] = [0x8CE0, 0x8CE1];
        unsafe { (self.world.draw_buffers)(count.min(2) as i32, ATTACHMENTS.as_ptr()) }
    }

    fn read_buffer(&mut self, attachment: u32) {
        unsafe { (self.world.read_buffer)(attachment) }
    }

    fn clear_color_buffer(&mut self, index: i32, color: [f32; 4]) {
        const GL_COLOR: GlEnum = 0x1800;
        unsafe { (self.world.clear_bufferfv)(GL_COLOR, index, color.as_ptr()) }
    }

    fn renderer(&self) -> Option<String> {
        let name = unsafe { (self.gl.get_string)(GL_RENDERER) };
        (!name.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy().into_owned())
    }

    fn viewport(&mut self, width: i32, height: i32) {
        unsafe { (self.gl.viewport)(0, 0, width, height) }
    }

    fn enable(&mut self, capability: u32) {
        unsafe { (self.gl.enable)(capability) }
    }

    fn disable(&mut self, capability: u32) {
        unsafe { (self.gl.disable)(capability) }
    }

    fn depth_func(&mut self, function: u32) {
        unsafe { (self.world.depth_func)(function) }
    }

    fn depth_mask(&mut self, write: bool) {
        unsafe { (self.world.depth_mask)(write as u8) }
    }

    fn blend_func_separate(&mut self, source_rgb: u32, destination_rgb: u32, source_alpha: u32, destination_alpha: u32) {
        unsafe { (self.gl.blend_func_separate)(source_rgb, destination_rgb, source_alpha, destination_alpha) }
    }

    fn cull_face(&mut self, face: u32) {
        unsafe { (self.world.cull_face)(face) }
    }

    fn front_face(&mut self, winding: u32) {
        unsafe { (self.world.front_face)(winding) }
    }

    fn clear(&mut self, color: [f32; 4], depth: f32) {
        unsafe {
            (self.gl.clear_color)(color[0], color[1], color[2], color[3]);
            (self.world.clear_depth)(depth as f64);
            (self.gl.clear)(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
        }
    }

    fn draw_arrays(&mut self, mode: u32, first: i32, count: i32) {
        unsafe { (self.gl.draw_arrays)(mode, first, count) }
    }

    fn draw_arrays_instanced(&mut self, mode: u32, first: i32, count: i32, instances: i32) {
        unsafe { (self.gl.draw_arrays_instanced)(mode, first, count, instances) }
    }

    fn draw_elements_instanced(&mut self, mode: u32, count: i32, kind: u32, offset: usize, instances: i32) {
        unsafe { (self.world.draw_elements_instanced)(mode, count, kind, offset as *const c_void, instances) }
    }

    fn read_pixels(&mut self, width: i32, height: i32, out: &mut [u8]) {
        unsafe { (self.gl.read_pixels)(0, 0, width, height, GL_RGBA, GL_UNSIGNED_BYTE, out.as_mut_ptr().cast()) }
    }
}

/// What the 2D pass composites each world run with: the program and the
/// target's texture, by the index the run carries.
#[cfg(feature = "3d")]
fn composites(world: Option<&GlWorld<Gl33>>, handles: &[u64]) -> Vec<Option<(u32, u32)>> {
    let Some(world) = world else { return Vec::new() };
    handles.iter().map(|handle| world.composite(*handle)).collect()
}

// MARK: - The glass targets (the scene, and the pyramid it blurs into)

/// What a frame with glass renders into.
///
/// No pass can sample the target it draws into, so the scene goes to a
/// texture of its own and is copied onto the real target at the end.
/// Ping and pong are two textures on purpose: no blur pass ever reads
/// the one it writes.
struct GlassTargets {
    scene: u32,
    ping: u32,
    pong: u32,
    /// One framebuffer, re-pointed per pass — a framebuffer object is
    /// a pointer to an attachment, and re-pointing it costs nothing
    /// next to keeping ten of them alive.
    fbo: u32,
    size: (u32, u32),
}

/// A pyramid texture: `SRGB8_ALPHA8`, four mips, trilinear, clamped.
unsafe fn make_pyramid_texture(gl: &GlFns, width: u32, height: u32) -> u32 {
    unsafe {
        let mut texture = 0;
        (gl.gen_textures)(1, &mut texture);
        (gl.bind_texture)(GL_TEXTURE_2D, texture);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR_MIPMAP_LINEAR);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAX_LEVEL, GLASS_MAX_LEVEL as i32);
        // every level allocated by hand: the chain is never generated,
        // it is BLURRED, one pass per level
        for level in 0..=GLASS_MAX_LEVEL {
            (gl.tex_image_2d)(
                GL_TEXTURE_2D,
                level as i32,
                GL_SRGB8_ALPHA8 as i32,
                (width >> level).max(1) as i32,
                (height >> level).max(1) as i32,
                0,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                std::ptr::null(),
            );
        }
        texture
    }
}

impl GlassTargets {
    /// `None` when any texture or the framebuffer refuses — a frame
    /// then paints without its panes instead of failing to present.
    unsafe fn new(gl: &GlFns, size: (u32, u32)) -> Option<GlassTargets> {
        unsafe {
            if size.0 == 0 || size.1 == 0 {
                return None;
            }
            let half = (size.0.div_ceil(2).max(1), size.1.div_ceil(2).max(1));
            let scene = make_texture(gl, size.0, size.1, None, false);
            // the scene is SAMPLED by the blur, so it must filter
            (gl.bind_texture)(GL_TEXTURE_2D, scene);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            let ping = make_pyramid_texture(gl, half.0, half.1);
            let pong = make_pyramid_texture(gl, half.0, half.1);
            let mut fbo = 0;
            (gl.gen_framebuffers)(1, &mut fbo);
            if scene == 0 || ping == 0 || pong == 0 || fbo == 0 {
                return None;
            }
            Some(GlassTargets { scene, ping, pong, fbo, size })
        }
    }

    unsafe fn release(&self, gl: &GlFns) {
        unsafe {
            let textures = [self.scene, self.ping, self.pong];
            (gl.delete_textures)(3, textures.as_ptr());
            (gl.delete_framebuffers)(1, &self.fbo);
        }
    }
}

// MARK: - Instance buffers (a fixed ring, recycled by polling)

/// One side of a slot: a vertex buffer sized in instances of one
/// stride. `0` = not yet allocated.
struct SlotBuffer {
    buffer: u32,
    capacity: usize,
}

impl SlotBuffer {
    const fn empty() -> SlotBuffer {
        SlotBuffer { buffer: 0, capacity: 0 }
    }

    /// Grows (never shrinks) to hold `count` instances of `stride`
    /// bytes. The ring frees the slot before reuse, so the fresh store
    /// never races an in-flight read.
    fn ensure(&mut self, gl: &GlFns, count: usize, stride: usize) -> bool {
        if count == 0 || self.capacity >= count {
            return true;
        }
        let capacity = count.next_multiple_of(64);
        unsafe {
            if self.buffer == 0 {
                (gl.gen_buffers)(1, &mut self.buffer);
                if self.buffer == 0 {
                    return false;
                }
            }
            (gl.bind_buffer)(GL_ARRAY_BUFFER, self.buffer);
            (gl.buffer_data)(
                GL_ARRAY_BUFFER,
                (capacity * stride) as isize,
                std::ptr::null(),
                GL_STREAM_DRAW,
            );
            self.capacity = capacity;
            ((gl.get_error)() == 0).then_some(()).is_some()
        }
    }

    /// One sub-data write — the whole side of the frame at once, into a
    /// slot the fence already proved free.
    fn upload<T>(&mut self, gl: &GlFns, items: &[T]) -> bool {
        if items.is_empty() {
            return true;
        }
        if self.buffer == 0 {
            return false;
        }
        unsafe {
            (gl.bind_buffer)(GL_ARRAY_BUFFER, self.buffer);
            (gl.buffer_sub_data)(
                GL_ARRAY_BUFFER,
                0,
                std::mem::size_of_val(items) as isize,
                items.as_ptr().cast(),
            );
        }
        true
    }
}

/// One in-flight frame: its instance buffers and the fence that answers
/// when the GPU is done reading them. A signaled fence frees the slot.
struct FrameSlot {
    rects: SlotBuffer,
    sprites: SlotBuffer,
    glass: SlotBuffer,
    turned: SlotBuffer,
    fence: GlSync,
    in_flight: bool,
}

impl FrameSlot {
    const fn empty() -> FrameSlot {
        FrameSlot {
            rects: SlotBuffer::empty(),
            sprites: SlotBuffer::empty(),
            glass: SlotBuffer::empty(),
            turned: SlotBuffer::empty(),
            fence: std::ptr::null_mut(),
            in_flight: false,
        }
    }
}

fn fence_done(gl: &GlFns, fence: GlSync) -> bool {
    if fence.is_null() {
        return true;
    }
    let status = unsafe { (gl.client_wait_sync)(fence, 0, 0) };
    status == GL_ALREADY_SIGNALED || status == GL_CONDITION_SATISFIED
}

/// A free slot from a ring: polled by the fence, oldest-first. When all
/// ride the GPU (a burst above the refresh rate), waits for the oldest
/// — bounded by one sub-millisecond frame.
fn acquire_slot(gl: &GlFns, slots: &mut [FrameSlot; 3], cursor: &mut usize) -> usize {
    for offset in 0..slots.len() {
        let index = (*cursor + offset) % slots.len();
        let free = !slots[index].in_flight || fence_done(gl, slots[index].fence);
        if free {
            slots[index].in_flight = false;
            *cursor = (index + 1) % slots.len();
            return index;
        }
    }
    let index = *cursor;
    if !slots[index].fence.is_null() {
        unsafe {
            (gl.client_wait_sync)(slots[index].fence, GL_SYNC_FLUSH_COMMANDS_BIT, u64::MAX);
        }
    }
    slots[index].in_flight = false;
    *cursor = (index + 1) % slots.len();
    index
}

/// Marks the slot in flight: a fence lands after this frame's commands
/// and the ring polls it (the whole shell is one thread — a completion
/// callback would be the only concurrent code in the crate). The flush
/// pushes the fence to the GPU so a poll can ever see it signal.
fn mark_in_flight(gl: &GlFns, slot: &mut FrameSlot) {
    unsafe {
        if !slot.fence.is_null() {
            (gl.delete_sync)(slot.fence);
        }
        slot.fence = (gl.fence_sync)(GL_SYNC_GPU_COMMANDS_COMPLETE, 0);
        (gl.flush)();
    }
    slot.in_flight = !slot.fence.is_null();
}

fn drain_slots(gl: &GlFns, slots: &mut [FrameSlot; 3]) {
    for slot in slots.iter_mut() {
        if slot.in_flight && !slot.fence.is_null() {
            unsafe {
                (gl.client_wait_sync)(slot.fence, GL_SYNC_FLUSH_COMMANDS_BIT, u64::MAX);
            }
        }
        slot.in_flight = false;
    }
}

/// Uploads the frame's instances into the slot's two buffers (rects and
/// sprites each have their own stride, so each rides its own vertex
/// buffer). The size is EXACT before the API is touched — no
/// speculative encode, no overflow retry.
fn upload_frame(slot: &mut FrameSlot, gl: &GlFns, batches: &FrameBatches) -> bool {
    slot.rects.ensure(gl, batches.rects.len(), std::mem::size_of::<RectInstance>())
        && slot.sprites.ensure(gl, batches.sprites.len(), std::mem::size_of::<SpriteInstance>())
        && slot.glass.ensure(gl, batches.glass.len(), std::mem::size_of::<GlassInstance>())
        && slot.turned.ensure(gl, batches.turned.len(), std::mem::size_of::<TurnedInstance>())
        && slot.rects.upload(gl, &batches.rects)
        && slot.sprites.upload(gl, &batches.sprites)
        && slot.glass.upload(gl, &batches.glass)
        && slot.turned.upload(gl, &batches.turned)
}

// MARK: - The window presenter

/// The per-window GPU state. Like the CPU backing: one main window, so
/// the presenter lives in a thread-local next to the pump.
struct GlPresenter {
    /// The window this presenter draws for (its address) — the shell's
    /// hooks around a present are addressed to it.
    window: usize,
    stack: GlStack,
    egl_surface: EglSurface,
    /// The `wl_egl_window` bridging the wayland surface to EGL.
    native_window: *mut c_void,
    /// The buffer's size in device pixels.
    buffer: (usize, usize),
    /// The scene draws its own rounded corners — the mask pass.
    scene: bool,
    /// The system composites the window by the alpha its frame leaves:
    /// the frame clears to the canvas multiplied by its own alpha, and
    /// the walk is told of no floor. Said once, when the presenter is
    /// installed.
    translucent: bool,
    slots: [FrameSlot; 3],
    cursor: usize,
    atlas: RunAtlas,
    /// The shared atlas texture on THIS tier (the walk owns the data,
    /// the ground owns the pixels).
    shared: Option<u32>,
    batches: FrameBatches,
    /// The last presented frame's key — an identical frame skips the
    /// encode entirely.
    retained: Option<(DisplayList, (usize, usize), usize, Color)>,
    /// The scene texture and the blur pyramid, made on the first frame
    /// that carries glass and remade whenever the buffer resizes. A
    /// window that never shows glass never allocates them.
    glass: Option<GlassTargets>,
    /// The world pass: its programs are built the first time a box
    /// paints a world.
    #[cfg(feature = "3d")]
    world: Option<GlWorld<Gl33>>,
}

impl GlPresenter {
    /// What the frame clears to: the canvas, multiplied by its own alpha
    /// on a translucent target — the ground the raster starts a
    /// translucent bitmap from.
    fn ground_color(&self, canvas: Color) -> Color {
        if self.translucent { bunny_ui::raster::premultiply(canvas) } else { canvas }
    }

    /// The ground a knockout returns a shape to. A translucent target
    /// has none of its own.
    fn floor(&self, canvas: Color) -> Option<Color> {
        if self.translucent { None } else { bunny_ui::raster::solid_floor(canvas) }
    }

    /// Makes the glass targets if this frame needs them and the ones in
    /// hand are the wrong size.
    fn ensure_glass(&mut self, physical: (usize, usize)) {
        if self.batches.glass.is_empty() {
            return;
        }
        let size = (physical.0 as u32, physical.1 as u32);
        unsafe {
            if let Some(targets) = &self.glass {
                if targets.size == size {
                    return;
                }
                targets.release(&self.stack.gl);
            }
            self.glass = GlassTargets::new(&self.stack.gl, size);
            if self.glass.is_none() {
                eprintln!("bunny_ui gl: no scene texture — the frame paints without its panes");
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
    retained: &Option<(DisplayList, (usize, usize), usize, Color)>,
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

thread_local! {
    /// One presenter per WINDOW, by the window's address — a context
    /// and a surface belong to the window they were made for, and an
    /// app with two windows presents two.
    static PRESENTER: RefCell<std::collections::HashMap<usize, GlPresenter>> =
        RefCell::new(std::collections::HashMap::new());
    /// The one silent recreate a lost context is allowed.
    static RECREATE_SPENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What one present attempt concluded.
#[derive(PartialEq)]
enum Presented {
    Ok,
    /// The context is gone (GPU reset) — the caller rebuilds the whole
    /// stack once, or falls back to the CPU.
    DeviceLost,
}

impl GlPresenter {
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
        for attempt in 0..3 {
            let mut ground = GlGround {
                gl: &self.stack.gl,
                shared: &mut self.shared,
                #[cfg(feature = "3d")]
                world: self.world.as_mut(),
            };
            match build_frame(
                &mut ground,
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
                    if attempt == 2 {
                        // pathological frame: keep the rects, drop the
                        // rest of the text — never a crash
                        eprintln!("bunny_ui gl: atlas overflow survived two resets");
                        return;
                    }
                    drain_slots(&self.stack.gl, &mut self.slots);
                    let mut ground = GlGround {
                        gl: &self.stack.gl,
                        shared: &mut self.shared,
                        #[cfg(feature = "3d")]
                        world: None,
                    };
                    self.atlas.reset(&mut ground, true);
                }
            }
        }
    }

    /// One frame: walk the list, upload, resize the EGL window if the
    /// surface changed, encode, swap. The swap IS the wayland commit —
    /// the shell arms the frame callback just before it and notes the
    /// present just after, so the pacing law holds unchanged.
    fn present(
        &mut self,
        display: &DisplayList,
        size: Size,
        scale: usize,
        canvas: Color,
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
    ) -> Presented {
        let physical = (
            (size.width * scale as f64).round().max(0.0) as usize,
            (size.height * scale as f64).round().max(0.0) as usize,
        );
        if physical.0 == 0 || physical.1 == 0 {
            // a zero target is an abort, not a frame
            return Presented::Ok;
        }
        if frame_repeats(&self.retained, display, physical, scale, canvas) {
            // the caret blink and friends land here every half second —
            // nothing changed, nothing encodes, nothing commits
            return Presented::Ok;
        }
        let egl = &self.stack.egl.egl;
        // another window's context may be current: this frame is ours
        let bound = unsafe {
            (egl.make_current)(self.stack.display, self.egl_surface, self.egl_surface, self.stack.context)
        };
        if bound == 0 {
            return Presented::DeviceLost;
        }
        if physical != self.buffer {
            // wayland resizes its egl window in place; the x11 surface
            // tracks the X window by itself — nothing to say
            if !self.native_window.is_null() {
                unsafe {
                    (self.stack.egl.wl_egl.window_resize)(
                        self.native_window,
                        physical.0 as c_int,
                        physical.1 as c_int,
                        0,
                        0,
                    );
                }
            }
            self.buffer = physical;
        }
        self.build_with_retries(display, scale, physical, text, images, self.floor(canvas));
        let index = acquire_slot(&self.stack.gl, &mut self.slots, &mut self.cursor);
        if !upload_frame(&mut self.slots[index], &self.stack.gl, &self.batches) {
            return Presented::DeviceLost;
        }
        // the scene's corners round at the same radius the CPU road
        // masks; a maximized scene fills its edges like the CPU too
        let corner_mask = self.scene.then_some(8.0 * scale as f64);
        // a frame with glass needs a scene of its own to read; a frame
        // without one never asks for the textures
        self.ensure_glass(physical);
        // the worlds that moved, each into its own target, before the 2D
        // pass samples them
        #[cfg(feature = "3d")]
        let worlds = {
            if let Some(world) = &mut self.world
                && !self.batches.worlds.is_empty()
            {
                world.encode(&self.batches.worlds);
                self.atlas.worlds.drawn();
            }
            composites(self.world.as_ref(), &self.batches.world_targets)
        };
        #[cfg(not(feature = "3d"))]
        let worlds = Vec::new();
        unsafe {
            (self.stack.gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
            let glass = (!self.batches.glass.is_empty()).then_some(()).and(self.glass.as_ref());
            self.stack.encode_frame(
                (physical.0 as f32, physical.1 as f32),
                self.ground_color(canvas),
                &self.slots[index],
                &self.batches.runs,
                &self.batches.rounds,
                &self.batches.strokes,
                self.shared.unwrap_or(0),
                &self.batches.textures,
                corner_mask,
                glass,
                0,
                &worlds,
            );
        }
        // the map dance holds: buffer scale and the frame callback go
        // on the surface BEFORE the swap commits it, and the present
        // is noted after — the CPU road's exact envelope
        if !crate::ffi::gpu_pre_present(self.window, scale) {
            // not configured yet: encoding was free, committing is not
            // legal — the next redraw lands the frame
            mark_in_flight(&self.stack.gl, &mut self.slots[index]);
            return Presented::Ok;
        }
        let swapped = unsafe { (egl.swap_buffers)(self.stack.display, self.egl_surface) };
        mark_in_flight(&self.stack.gl, &mut self.slots[index]);
        if swapped == 0 {
            let error = unsafe { (egl.get_error)() };
            if error == EGL_CONTEXT_LOST {
                return Presented::DeviceLost;
            }
            // any other swap failure: skip the frame, keep the road
            return Presented::Ok;
        }
        crate::ffi::gpu_note_present(self.window);
        crate::ffi::observe_gl_geometry(self.window, physical, scale);
        self.retained = Some((display.clone(), physical, scale, canvas));
        Presented::Ok
    }
}

/// Builds the whole stack for one window: display, context, pipelines
/// and the EGL surface over the door's native window — the wayland
/// surface through `wl_egl_window`, the x11 window through the EGL 1.5
/// platform road. `None` falls back to the CPU raster.
fn install(window: usize) -> Option<GlPresenter> {
    use crate::ffi::GpuTargets;
    let targets = crate::ffi::gpu_targets(window)?;
    let (platform, native_display, scene, translucent) = match &targets {
        GpuTargets::Wayland { display, scene, translucent, .. } => {
            (EGL_PLATFORM_WAYLAND, *display, *scene, *translucent)
        }
        GpuTargets::X11 { connection, scene, translucent, .. } => {
            (EGL_PLATFORM_XCB_EXT, *connection, *scene, *translucent)
        }
    };
    // one config with alpha serves both: the corners a scene fades and
    // the ground a translucent window leaves clear
    let kind =
        if scene || translucent { TargetKind::SceneWindow } else { TargetKind::Window };
    let mut stack = GlStack::create(kind, platform, native_display)?;
    let (width, height) = crate::ffi::gpu_buffer_size(window);
    let loader = stack.egl;
    unsafe {
        // the wayland arm owns a wl_egl_window it must also resize and
        // destroy; the x11 arm wraps the xid and the surface tracks
        // the window by itself
        let (native_window, egl_surface) = match &targets {
            GpuTargets::Wayland { surface, .. } => {
                let native_window = (loader.wl_egl.window_create)(
                    *surface,
                    width.max(1) as c_int,
                    height.max(1) as c_int,
                );
                if native_window.is_null() {
                    eprintln!("bunny_ui gl: no wl_egl_window — presenting by cpu");
                    return None;
                }
                let egl_surface = (loader.egl.create_window_surface)(
                    stack.display,
                    stack.config,
                    native_window,
                    std::ptr::null(),
                );
                (native_window, egl_surface)
            }
            GpuTargets::X11 { window, .. } => {
                let mut xid = *window;
                let egl_surface = (loader.egl.create_platform_window_surface)(
                    stack.display,
                    stack.config,
                    (&raw mut xid).cast(),
                    std::ptr::null(),
                );
                (std::ptr::null_mut(), egl_surface)
            }
        };
        if egl_surface == EGL_NO_SURFACE {
            if !native_window.is_null() {
                (loader.wl_egl.window_destroy)(native_window);
            }
            eprintln!("bunny_ui gl: no EGL surface — presenting by cpu");
            return None;
        }
        if (loader.egl.make_current)(stack.display, egl_surface, egl_surface, stack.context) == 0 {
            (loader.egl.destroy_surface)(stack.display, egl_surface);
            if !native_window.is_null() {
                (loader.wl_egl.window_destroy)(native_window);
            }
            eprintln!("bunny_ui gl: make_current refused — presenting by cpu");
            return None;
        }
        // LOAD-BEARING: interval 0 or Mesa paces us against its own
        // frame callback — double-throttled visible, deadlocked hidden
        (loader.egl.swap_interval)(stack.display, 0);
        if let Err(reason) = stack.finish_pipelines() {
            eprintln!("bunny_ui gl: {reason} — presenting by cpu");
            (loader.egl.destroy_surface)(stack.display, egl_surface);
            if !native_window.is_null() {
                (loader.wl_egl.window_destroy)(native_window);
            }
            return None;
        }
        // the compositor must never resize the window past what the
        // GPU can render — the texture ceiling, spoken as a max size
        let mut max_texture = 0;
        (stack.gl.get_integerv)(GL_MAX_TEXTURE_SIZE, &mut max_texture);
        if max_texture > 0 {
            crate::ffi::gpu_limit_size(window, max_texture as usize);
        }
        Some(GlPresenter {
            window,
            #[cfg(feature = "3d")]
            world: Gl33::pass(&stack.gl, stack.world_fns),
            stack,
            egl_surface,
            native_window,
            buffer: (width, height),
            scene,
            translucent,
            slots: [FrameSlot::empty(), FrameSlot::empty(), FrameSlot::empty()],
            cursor: 0,
            atlas: RunAtlas::new(),
            shared: None,
            batches: FrameBatches::default(),
            retained: None,
            glass: None,
        })
    }
}

/// Grafts the GPU present onto the window — called by the shell
/// assembler after `create_window` and BEFORE the first frame, so the
/// first presenting commit (the reveal, by protocol design) is already
/// the GPU's. Returns false (and touches nothing) when the GPU path is
/// refused or cannot come up; the caller proceeds with the CPU path.
///
/// The default is the GPU. `BUNNY_PRESENT=cpu` forces the CPU raster
/// forever — checked before any EGL touch; any failure to come up (no
/// libEGL, no config, a shader that does not compile) prints one line
/// and falls back — a window never fails to open because of GL.
pub(crate) fn try_install(window: usize) -> bool {
    if std::env::var("BUNNY_PRESENT").ok().as_deref() == Some("cpu") {
        return false;
    }
    let Some(presenter) = install(window) else {
        return false;
    };
    PRESENTER.with(|slot| slot.borrow_mut().insert(window, presenter));
    true
}

/// True when this window presents by GPU — the shell branches per frame
/// on this (a lost context may hand the window back to the CPU).
pub(crate) fn active(window: usize) -> bool {
    PRESENTER.with(|slot| slot.borrow().contains_key(&window))
}

/// Forgets the retained frame so the NEXT present cannot skip — the
/// ack road leans on this when a state-only configure owes a commit
/// and a bare one is off the table.
pub(crate) fn invalidate(window: usize) {
    PRESENTER.with(|slot| {
        if let Some(presenter) = slot.borrow_mut().get_mut(&window) {
            presenter.retained = None;
        }
    });
}

/// The system stopped serving the background this window was installed
/// for (a compositor took its blur away): from the next frame the target
/// is filled as an opaque window fills it. The buffer keeps its alpha
/// channel, and every pixel in it is solid once the shell hands a solid
/// canvas.
pub(crate) fn stand_opaque(window: usize) {
    PRESENTER.with(|slot| {
        if let Some(presenter) = slot.borrow_mut().get_mut(&window) {
            presenter.translucent = false;
            presenter.retained = None;
        }
    });
}

/// The GPU twin of the Surface + blit path: same display list in, one
/// presented frame out. `text` is the frame's engine — the atlas
/// rasterizes through it, exactly like the CPU compositor.
///
/// A lost context (GPU reset mid-run) rebuilds the whole stack once in
/// silence and re-presents; lost again, the window presents by CPU for
/// the rest of its life with one line on stderr.
pub(crate) fn present_window(
    window: usize,
    display: &DisplayList,
    size: Size,
    scale: usize,
    canvas: Color,
    text: &dyn TextEngine,
    images: &dyn ImageEngine,
) {
    let outcome = PRESENTER.with(|slot| {
        slot.borrow_mut()
            .get_mut(&window)
            .map(|presenter| presenter.present(display, size, scale, canvas, text, images))
    });
    if outcome != Some(Presented::DeviceLost) {
        return;
    }
    teardown(window);
    if !RECREATE_SPENT.with(|spent| spent.replace(true)) {
        if let Some(mut presenter) = install(window) {
            presenter.present(display, size, scale, canvas, text, images);
            PRESENTER.with(|slot| slot.borrow_mut().insert(window, presenter));
            return;
        }
    }
    eprintln!("bunny_ui gl: the context is lost — presenting by cpu");
}

/// Releases the presenter before the wayland surface dies. The order is
/// law: EGL surface first, then the wl_egl_window, and the context goes
/// with the stack — all before `wl_surface.destroy`.
pub(crate) fn teardown(window: usize) {
    let presenter = PRESENTER.with(|slot| slot.borrow_mut().remove(&window));
    release(presenter);
}

/// Every window's presenter, at the road's end.
pub(crate) fn teardown_all() {
    let all: Vec<GlPresenter> = PRESENTER.with(|slot| slot.borrow_mut().drain().map(|(_, p)| p).collect());
    for presenter in all {
        release(Some(presenter));
    }
}

fn release(presenter: Option<GlPresenter>) {
    let Some(presenter) = presenter else { return };
    let loader = presenter.stack.egl;
    {
        unsafe {
            (loader.egl.make_current)(
                presenter.stack.display,
                EGL_NO_SURFACE,
                EGL_NO_SURFACE,
                EGL_NO_CONTEXT,
            );
            if presenter.egl_surface != EGL_NO_SURFACE {
                (loader.egl.destroy_surface)(presenter.stack.display, presenter.egl_surface);
            }
            if !presenter.native_window.is_null() {
                (loader.wl_egl.window_destroy)(presenter.native_window);
            }
        }
        // the stack's Drop releases the context
    }
}

// MARK: - Offscreen target (parity tests and the bench)

/// A windowless render target: same stack, same shaders, an FBO whose
/// readback lines up with the CPU mirror byte for byte (rows flipped —
/// `glReadPixels` counts from the bottom). This is the harness surface
/// — the parity tests and the benchmark present here. The context comes
/// up surfaceless (llvmpipe is the WARP twin), so parity runs headless
/// on any machine.
pub struct OffscreenGl {
    stack: GlStack,
    framebuffer: u32,
    target: u32,
    width: usize,
    height: usize,
    slots: [FrameSlot; 3],
    cursor: usize,
    atlas: RunAtlas,
    shared: Option<u32>,
    batches: FrameBatches,
    /// The scene texture and the blur pyramid, made on the first frame
    /// that carries glass.
    glass: Option<GlassTargets>,
    #[cfg(feature = "3d")]
    world: Option<GlWorld<Gl33>>,
    /// The target stands for a translucent window: it clears to the
    /// premultiplied canvas and the walk is told of no floor.
    translucent: bool,
}

impl OffscreenGl {
    /// Makes a target of `width`×`height` device pixels. `None` when
    /// there is no GL at all or the shaders do not compile.
    pub fn new(width: usize, height: usize) -> Option<OffscreenGl> {
        if width == 0 || height == 0 {
            return None;
        }
        let stack =
            GlStack::create(TargetKind::Offscreen, EGL_PLATFORM_WAYLAND, std::ptr::null_mut())?;
        let gl = &stack.gl;
        let (framebuffer, target) = unsafe {
            let target = make_texture(gl, width as u32, height as u32, None, false);
            if target == 0 {
                return None;
            }
            let mut framebuffer = 0;
            (gl.gen_framebuffers)(1, &mut framebuffer);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, framebuffer);
            (gl.framebuffer_texture_2d)(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                target,
                0,
            );
            if (gl.check_framebuffer_status)(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE {
                eprintln!("bunny_ui gl: the offscreen framebuffer is incomplete");
                return None;
            }
            (framebuffer, target)
        };
        Some(OffscreenGl {
            #[cfg(feature = "3d")]
            world: Gl33::pass(&stack.gl, stack.world_fns),
            stack,
            framebuffer,
            target,
            width,
            height,
            slots: [FrameSlot::empty(), FrameSlot::empty(), FrameSlot::empty()],
            cursor: 0,
            atlas: RunAtlas::new(),
            shared: None,
            batches: FrameBatches::default(),
            glass: None,
            translucent: false,
        })
    }

    /// The target of a window the system composites by its own alpha:
    /// each frame clears to the PREMULTIPLIED canvas, as the window
    /// presenter does when it is installed for a translucent window, and
    /// the bytes read back are the premultiplied bytes
    /// `bunny_ui::raster::rasterize_translucent` paints.
    #[must_use]
    pub fn translucent(mut self) -> OffscreenGl {
        self.translucent = true;
        self
    }

    /// Who renders — `GL_RENDERER`, the driver's own name for itself
    /// (`llvmpipe` on a box without a GPU). Empty when it says nothing.
    pub fn renderer(&self) -> String {
        let name = unsafe { (self.stack.gl.get_string)(GL_RENDERER) };
        if name.is_null() {
            return String::new();
        }
        unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy().into_owned()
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
        let floor =
            if self.translucent { None } else { bunny_ui::raster::solid_floor(canvas) };
        for attempt in 0..3 {
            let mut ground = GlGround {
                gl: &self.stack.gl,
                shared: &mut self.shared,
                #[cfg(feature = "3d")]
                world: self.world.as_mut(),
            };
            match build_frame(
                &mut ground,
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
                    if attempt == 2 {
                        eprintln!("bunny_ui gl: atlas overflow survived two resets");
                        break;
                    }
                    drain_slots(&self.stack.gl, &mut self.slots);
                    let mut ground = GlGround {
                        gl: &self.stack.gl,
                        shared: &mut self.shared,
                        #[cfg(feature = "3d")]
                        world: None,
                    };
                    self.atlas.reset(&mut ground, true);
                }
            }
        }
        let index = acquire_slot(&self.stack.gl, &mut self.slots, &mut self.cursor);
        if !upload_frame(&mut self.slots[index], &self.stack.gl, &self.batches) {
            return;
        }
        if !self.batches.glass.is_empty() && self.glass.is_none() {
            self.glass = unsafe {
                GlassTargets::new(&self.stack.gl, (self.width as u32, self.height as u32))
            };
        }
        #[cfg(feature = "3d")]
        let worlds = {
            if let Some(world) = &mut self.world
                && !self.batches.worlds.is_empty()
            {
                world.encode(&self.batches.worlds);
                self.atlas.worlds.drawn();
            }
            composites(self.world.as_ref(), &self.batches.world_targets)
        };
        #[cfg(not(feature = "3d"))]
        let worlds = Vec::new();
        unsafe {
            (self.stack.gl.bind_framebuffer)(GL_FRAMEBUFFER, self.framebuffer);
            let glass = (!self.batches.glass.is_empty()).then_some(()).and(self.glass.as_ref());
            self.stack.encode_frame(
                (self.width as f32, self.height as f32),
                if self.translucent { bunny_ui::raster::premultiply(canvas) } else { canvas },
                &self.slots[index],
                &self.batches.runs,
                &self.batches.rounds,
                &self.batches.strokes,
                self.shared.unwrap_or(0),
                &self.batches.textures,
                None,
                glass,
                self.framebuffer,
                &worlds,
            );
        }
        mark_in_flight(&self.stack.gl, &mut self.slots[index]);
        if wait {
            if !self.slots[index].fence.is_null() {
                unsafe {
                    (self.stack.gl.client_wait_sync)(
                        self.slots[index].fence,
                        GL_SYNC_FLUSH_COMMANDS_BIT,
                        u64::MAX,
                    );
                }
            }
            self.slots[index].in_flight = false;
        }
    }

    /// Renders and WAITS — determinism for tests and honest numbers for
    /// the bench (walk + upload + encode + GPU time, nothing hidden).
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

    /// Renders and RETURNS after the submit — the CPU-side cost of a
    /// production present (a window submits and moves on; the ring
    /// keeps the in-flight frames safe).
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

    /// One world frame drawn by the world pass alone and read back:
    /// premultiplied, sRGB-encoded RGBA8, the top row first — what the
    /// CPU's `soft::draw` gives for the same frame. `None` when the world
    /// pass cannot stand on this context.
    #[cfg(feature = "3d")]
    pub fn world_rgba(&mut self, frame: &std::rc::Rc<bunny_ui::world::WorldFrame>) -> Option<Vec<u8>> {
        self.world_rgba_with(frame, &bunny_ui::image_engine::RawImages::default())
    }

    /// [`OffscreenGl::world_rgba`] with textures, decoded by `images`.
    #[cfg(feature = "3d")]
    pub fn world_rgba_with(&mut self, frame: &std::rc::Rc<bunny_ui::world::WorldFrame>, images: &dyn ImageEngine) -> Option<Vec<u8>> {
        self.world.as_mut()?.draw_single(frame, images)
    }

    /// `before` drawn whole, then `after` over it — slid by `shift`, then
    /// `rects` drawn again — read back: what `after` drawn whole gives,
    /// when the redraw is right.
    #[cfg(feature = "3d")]
    pub fn world_over_rgba(
        &mut self,
        before: &std::rc::Rc<bunny_ui::world::WorldFrame>,
        after: &std::rc::Rc<bunny_ui::world::WorldFrame>,
        shift: [i32; 2],
        rects: &[[u32; 4]],
    ) -> Option<Vec<u8>> {
        self.world.as_mut()?.draw_over(before, after, shift, rects, &bunny_ui::image_engine::RawImages::default())
    }

    /// How many worlds the last frame drew: a held picture draws none.
    #[cfg(feature = "3d")]
    pub fn world_jobs(&self) -> usize {
        self.batches.box_worlds()
    }

    /// The rendered bytes, R,G,B,A per pixel — the same order as the
    /// Surface mirror, so parity compares are `==` over slices. The
    /// read blocks until the GPU is done; the rows flip on the way out
    /// (`glReadPixels` counts from the bottom, the raster from the top).
    pub fn read_rgba(&self) -> Vec<u8> {
        let gl = &self.stack.gl;
        let mut upside_down = vec![0u8; self.width * self.height * 4];
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, self.framebuffer);
            (gl.read_pixels)(
                0,
                0,
                self.width as i32,
                self.height as i32,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                upside_down.as_mut_ptr().cast(),
            );
        }
        let row = self.width * 4;
        let mut bytes = vec![0u8; upside_down.len()];
        for y in 0..self.height {
            let from = &upside_down[(self.height - 1 - y) * row..(self.height - y) * row];
            bytes[y * row..(y + 1) * row].copy_from_slice(from);
        }
        bytes
    }
}

impl Drop for OffscreenGl {
    fn drop(&mut self) {
        let gl = &self.stack.gl;
        unsafe {
            (gl.delete_framebuffers)(1, &self.framebuffer);
            (gl.delete_textures)(1, &self.target);
        }
    }
}

// MARK: - Tests

#[cfg(test)]
mod tests {
    use super::*;
    use bunny_ui::prelude::*;
    use bunny_ui::raster::rasterize_with;

    /// One probe, cached: llvmpipe makes a context near-universal, but
    /// a machine without libEGL skips honestly.
    fn device_present() -> bool {
        static PRESENT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let present = *PRESENT.get_or_init(|| OffscreenGl::new(4, 4).is_some());
        if !present {
            eprintln!("no gl context — skipping");
        }
        present
    }

    /// The bar the material must clear, for the renderer under the
    /// test: `gpu` is the mac tier's, measured against the same
    /// rasterizer; `software` is Mesa's llvmpipe's, which filters with
    /// 8-bit weights where a GPU keeps more. Measured on llvmpipe 19
    /// (lavapipe IS llvmpipe, and answers the same numbers): the six
    /// single panes within 5 but the frosted one within 9, with up to
    /// 7.9% of channels beyond one step; the stacked pair within 12,
    /// 12.0% beyond. The software bar sits a third above that. A GPU
    /// keeps the bar it always had.
    fn glass_gate(gpu: (u8, f64), software: (u8, f64)) -> (u8, f64) {
        let renderer = OffscreenGl::new(4, 4).map(|gl| gl.renderer()).unwrap_or_default();
        let soft = ["llvmpipe", "softpipe", "swiftshader"]
            .iter()
            .any(|name| renderer.to_ascii_lowercase().contains(name));
        if soft { software } else { gpu }
    }

    /// Renders the same scene by both backends: the GPU offscreen target
    /// and the CPU raster oracle, byte-comparable RGBA out of each.
    fn scene_bytes(
        root: &impl Views,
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
        let cpu = rasterize_with(
            &display,
            physical.0,
            physical.1,
            scale,
            canvas,
            &PixelFont,
            &RawImages::default(),
        )
        .to_rgba_bytes();
        let mut gpu = OffscreenGl::new(physical.0, physical.1).expect("offscreen gpu");
        gpu.present_wait(&display, scale, canvas, &PixelFont, &RawImages::default());
        (gpu.read_rgba(), cpu)
    }

    fn max_channel_delta(a: &[u8], b: &[u8]) -> u8 {
        a.iter().zip(b.iter()).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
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

    #[test]
    fn the_context_compiles_every_pipeline() {
        if !device_present() {
            return;
        }
        let stack =
            GlStack::create(TargetKind::Offscreen, EGL_PLATFORM_WAYLAND, std::ptr::null_mut());
        assert!(stack.is_some(), "the runtime shader compile must succeed");
    }

    #[test]
    fn a_clear_frame_reads_back_the_canvas_color_exactly() {
        if !device_present() {
            return;
        }
        // this test is the ABI smoke: every resolved symbol in the
        // present path runs once — a wrong signature corrupts the
        // readback loudly (the lesson the text engine taught)
        let canvas = Color::hex(0x18181D);
        let mut gpu = OffscreenGl::new(16, 16).expect("offscreen gpu");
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

    /// [`scene_bytes`] for a window the system composites by its own
    /// alpha: the target clears to the premultiplied canvas, the oracle
    /// is the translucent raster, and both sides hold premultiplied
    /// bytes.
    fn translucent_scene_bytes(
        root: &impl Views,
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
        let mut gpu =
            OffscreenGl::new(physical.0, physical.1).expect("offscreen gpu").translucent();
        gpu.present_wait(&display, scale, canvas, &PixelFont, &RawImages::default());
        (gpu.read_rgba(), cpu)
    }

    /// A translucent target with nothing painted on it holds the canvas
    /// multiplied by its own alpha in every pixel — the bytes the
    /// compositor shows as the canvas at that strength over what is
    /// behind the window. A straight clear would show it at full
    /// strength.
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
        assert!(gpu.as_chunks::<4>().0.iter().any(|pixel| pixel[3] == 255), "a solid fill is solid");
    }

    /// One veil around `inside`: rounded, with a halo, meeting what is
    /// under it by `blend`.
    fn veil_around(
        inside: impl View,
        blend: bunny_ui::layout::BackgroundBlend,
    ) -> impl View {
        inside
            .padding_length(10.0)
            .background_color(Color::rgba(255, 255, 255, 110))
            .corner_radius(9.0)
            .shadow(6.0)
            .background_blend(blend)
    }

    /// Three veils, each inside the one before — the scene a background
    /// that replaces exists for.
    fn veils(blend: bunny_ui::layout::BackgroundBlend) -> impl View {
        let core = || empty().frame(60.0, 26.0);
        let inner = veil_around(core(), blend);
        let middle = veil_around(vstack((core(), inner)), blend);
        veil_around(vstack((core(), middle)), blend).padding_length(14.0)
    }

    /// A background that replaces, over a CLEAR ground, where the
    /// knockout is the erase blend: the target keeps `1 - alpha` of
    /// itself under each shape. Every veil then reads back at its own
    /// alpha, however deep it is, where source-over reads back nearly
    /// solid at the third.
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
        // the corner-bug configuration, judged by the oracle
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
        use bunny_ui::layout::{Gradient, UnitPoint};
        // an elliptical wash across a wide bar — the aspect rides the
        // corner slot, so the kinds diverge from the circle and the
        // two rasterizers must agree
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
        let retained = Some((quiet.clone(), (200usize, 120usize), 2usize, Color::CANVAS));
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
    fn freetype_runs_match_within_tolerance() {
        if !device_present() {
            return;
        }
        // the real engine, SAME instance on both sides: identical run
        // rasters in, so only blend rounding may differ
        use std::rc::Rc;
        let engine = crate::text::FreeTypeEngine::new();
        let logical = Size { width: 260.0, height: 100.0 };
        let scale = 2usize;
        let physical = (520, 200);
        let runtime = Runtime::new().text_engine(Rc::new(crate::text::FreeTypeEngine::new()));
        let root = vstack((
            text("Fjord glyphs vex quick waltz"),
            text("bunny_ui presents by egl").foreground_color(Color::hex(0x3B82F6)),
        ))
        .padding_length(10.0)
        .background_color(Color::hex(0xFFFFFF))
        .corner_radius(9.0);
        let display = runtime.display_frame(&root, logical);
        let cpu = rasterize_with(
            &display,
            physical.0,
            physical.1,
            scale,
            Color::CANVAS,
            &engine,
            &RawImages::default(),
        )
        .to_rgba_bytes();
        let mut gpu = OffscreenGl::new(physical.0, physical.1).expect("offscreen gpu");
        gpu.present_wait(&display, scale, Color::CANVAS, &engine, &RawImages::default());
        assert_close(&gpu.read_rgba(), &cpu, 2, "freetype runs");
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
        let mut gpu = OffscreenGl::new(240, 120).expect("offscreen gpu");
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

    #[test]
    fn a_warm_image_frame_reuses_every_upload() {
        if !device_present() {
            return;
        }
        let runtime = Runtime::new();
        let root = image_scene();
        let display = runtime.display_frame(&root, Size { width: 320.0, height: 400.0 });
        let engine = RawImages::default();
        let mut gpu = OffscreenGl::new(640, 800).expect("offscreen gpu");
        gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &engine);
        let first = gpu.atlas_footprint();
        assert!(first.0 >= 3, "atlas icon + cover + dedicated photo: {first:?}");
        gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &engine);
        assert_eq!(first, gpu.atlas_footprint(), "a warm frame re-uploads nothing");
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
            path: MARK_PATH,
            tint: None,
        }],
    };
    const DISC_GLYPH: bunny_ui::icon::Glyph = bunny_ui::icon::Glyph {
        draws: &[bunny_ui::icon::Draw {
            paint: bunny_ui::icon::Paint::Fill(bunny_ui::icon::Rule::NonZero),
            path: DISC_PATH,
            tint: None,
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

    #[test]
    fn icons_match_the_cpu_within_one_blend_step() {
        if !device_present() {
            return;
        }
        // the house rasterizes the glyph once and both pipelines blit
        // those same bytes — every interior texel (alpha 255) replaces
        // the destination and is EXACT. Only the anti-aliased edge
        // blends a partial alpha, and there the raster unit's rounding
        // may sit one step from the CPU's integer div255 — the same
        // documented deviation the windows port answers within one.
        let (gpu, cpu) =
            scene_bytes(&icon_scene(), Size { width: 120.0, height: 160.0 }, 2, Color::CANVAS);
        let delta = max_channel_delta(&gpu, &cpu);
        assert!(delta <= 1, "icon edges drifted by {delta} (allowed 1)");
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
        let mut gpu = OffscreenGl::new(240, 320).expect("offscreen gpu");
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
        // reset-retry (the livelock shape)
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
    /// sample and a saturate, resolved in f64 on one side and f32 on
    /// the other, so it answers CLOSE, never equal. The numbers are the
    /// ones the mac tier measured against the same rasterizer — flat
    /// materials within two, bending ones within three, because a lens
    /// multiplies the gap by how steep the scene is where it lands.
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
        // the measurement itself, for `--nocapture`: what a new
        // renderer answers, before the bar is argued about
        eprintln!("{label}: worst channel delta {worst}, {:.3}% beyond one step", share * 100.0);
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

    /// Panes fused into one piece, by each seam: the outline, the concave
    /// corners and the seams are the raster's, and the pane that comes
    /// after the piece is still a pane of its own.
    #[test]
    fn a_fused_piece_matches_the_raster() {
        if !device_present() {
            return;
        }
        use bunny_ui::gpu::scenes;
        let (width, height) = (scenes::SIZE.width as usize * 2, scenes::SIZE.height as usize * 2);
        for index in scenes::FUSED {
            let (display, label) = scenes::scene(index);
            let cpu = rasterize_with(&display, width, height, 2, Color::CANVAS, &PixelFont, &RawImages::default())
                .to_rgba_bytes();
            let mut gpu = OffscreenGl::new(width, height).expect("offscreen gpu");
            gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &RawImages::default());
            // read before the gate asks for the renderer: it opens a
            // context of its own, and that one is then the current one
            let gpu = gpu.read_rgba();
            let (worst, share) = glass_gate((3, 0.005), (12, 0.10));
            assert_glass_close(&gpu, &cpu, worst, share, label);
        }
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
                Glass::regular()
                    .blur(0.0)
                    .refraction(20.0, 32.0)
                    .tint(Color::rgba(255, 255, 255, 12)),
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
            let (worst, share) = glass_gate((3, 0.005), (12, 0.10));
            assert_glass_close(&gpu, &cpu, worst, share, label);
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
    /// built, and no new one: the tier and the raster agree on what that
    /// scene was, and it is not the scene a pane over a pane compounds.
    #[test]
    fn a_pane_that_shares_matches_the_raster() {
        if !device_present() {
            return;
        }
        use bunny_ui::layout::BackgroundBlend;
        let size = Size { width: 240.0, height: 160.0 };
        let (gpu, cpu) = scene_bytes(&pane_in_a_pane(BackgroundBlend::Replace), size, 2, Color::CANVAS);
        let (worst, share) = glass_gate((6, 0.015), (16, 0.15));
        assert_glass_close(&gpu, &cpu, worst, share, "a pane that shares");
        let (stacked, _) = scene_bytes(&pane_in_a_pane(BackgroundBlend::Over), size, 2, Color::CANVAS);
        // at the centre the shared pane has the outer one's red tint under
        // it no longer: the two pictures are far apart there
        let centre = (160 * 480 + 240) * 4;
        let apart = gpu[centre].abs_diff(stacked[centre]);
        assert!(apart > 30, "the outer tint is gone from under the pane that shares: {apart}");
    }

    /// The pane's fragment is the shared glass body with two lines
    /// rewritten, by text. This is the sentence that says so on a box
    /// with no context at all: an edit of the shared body that moves one
    /// of the two lines fails here, before any driver is asked.
    #[test]
    fn the_pane_fragment_is_the_shared_body_with_a_second_output() {
        let source = pane_fragment(GLASS_FRAG_BODY)
            .expect("the shared glass body holds the two lines the pane's fragment rewrites");
        assert!(source.contains("layout(location = 0, index = 1) out vec4 out_solid;"));
        assert!(source.contains("out_solid = vec4(0.0, 0.0, 0.0, color.a);"));
        assert!(
            !source.contains("color.a * coverage"),
            "the first output carries the coverage alone"
        );
        // and nothing else moved: the two lines put back are the shared body
        let back = source.replace(PANE_OUT, SHARED_PANE_OUT).replace(PANE_WRITE, SHARED_PANE_WRITE);
        assert_eq!(back, GLASS_FRAG_BODY);
    }

    /// A body that lost one of the two lines refuses the pipeline by
    /// name, where a silent pass would compile the old fragment under
    /// the pane's blend.
    #[test]
    fn a_shared_body_that_moved_refuses_the_pane_fragment() {
        let moved = GLASS_FRAG_BODY.replace("color.a * coverage", "coverage * color.a");
        let refusal = pane_fragment(&moved).expect_err("the write is gone");
        assert!(refusal.contains("out_color = vec4(color.rgb"), "the refusal names the line: {refusal}");
        let doubled = format!("{GLASS_FRAG_BODY}{SHARED_PANE_OUT}");
        assert!(pane_fragment(&doubled).is_err(), "an output declared twice is not the body it knew");
    }

    /// A pane over a ground that is not solid takes the place of what it
    /// covers, on this tier by the pane's own blend as in the raster: the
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
        // llvmpipe answers within 8, with 8.3% of channels beyond one
        // step; under the house blend the same scene is 89 apart
        let (worst, share) = glass_gate((6, 0.02), (11, 0.11));
        assert_glass_close(&gpu, &cpu, worst, share, "a pane over a clear ground");
        // the left end of the pane lies over bare ground, with the bars'
        // blur reaching in: more solid than the ground, never solid, and
        // the alpha the raster leaves there
        let end = (160 * 480 + 90) * 4 + 3;
        assert!(gpu[end] > 120 && gpu[end] < 250, "the pane is not solid there: {}", gpu[end]);
        assert!(
            gpu[end].abs_diff(cpu[end]) <= worst,
            "and it is the raster's: {} vs {}",
            gpu[end],
            cpu[end]
        );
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
        let (worst, share) = glass_gate((6, 0.015), (16, 0.15));
        assert_glass_close(&gpu, &cpu, worst, share, "stacked panes");
    }
}

// MARK: - World tests (the GL family's pass against the oracle)

#[cfg(all(test, feature = "3d"))]
mod world_tests {
    use std::rc::Rc;

    use bunny_ui::gpu::world_scenes::{COUNT, Spread, world_scene};
    use bunny_ui::image_engine::RawImages;
    use bunny_ui::layout::Color;
    use bunny_ui::world::soft::{draw, draw_with};
    use bunny_ui::world::texture::texture_of;
    use bunny_ui::world::{Background, Camera, Material, Mesh, Quality, Vec3, World, WorldFrame, WorldStyle, vec3};

    use super::OffscreenGl;

    /// The harness, or `None` on a machine with no GL at all (llvmpipe
    /// makes one almost everywhere).
    fn harness() -> Option<OffscreenGl> {
        let gpu = OffscreenGl::new(8, 8);
        match &gpu {
            Some(gpu) => eprintln!("gl world renderer: {}", gpu.renderer()),
            None => eprintln!("no gl context — skipping"),
        }
        gpu
    }

    /// Writes both pictures as raw RGBA when `BUNNY_WORLD_DUMP` names a
    /// folder — for a person to look at, never for the test to read.
    fn dump(name: &str, size: (u32, u32), ours: &[u8], oracle: &[u8]) {
        if let Ok(folder) = std::env::var("BUNNY_WORLD_DUMP") {
            let folder = std::path::Path::new(&folder);
            let _ = std::fs::write(folder.join(format!("{name}-gl-{}x{}.rgba", size.0, size.1)), ours);
            let _ = std::fs::write(folder.join(format!("{name}-oracle-{}x{}.rgba", size.0, size.1)), oracle);
        }
    }

    #[test]
    fn every_world_of_the_catalog_matches_the_oracle() {
        let Some(mut gpu) = harness() else { return };
        let images = RawImages::default();
        for index in 0..COUNT {
            let scene = world_scene(index);
            let frame = &scene.frame;
            let ours = gpu.world_rgba_with(frame, &images).expect("the world pass");
            let oracle = draw_with(frame, &|at| texture_of(&images, &frame.textures[at])).rgba;
            dump(&format!("catalog-{index}"), frame.size, &ours, &oracle);
            let s = Spread::of(&ours, &oracle);
            eprintln!("{}: worst {} · >1 {} · >3 {} · >16 {} of {}", scene.name, s.worst, s.beyond[0], s.beyond[1], s.beyond[2], s.pixels);
            assert!(s.within(scene.tolerance), "{} is beyond its tolerance", scene.name);
        }
    }

    #[test]
    fn each_world_job_is_timed_on_the_gpu() {
        use bunny_ui::gpu::world::{WorldGround, WorldTiming};
        use bunny_ui::gpu::world_scenes::world_scene;
        let Some(mut gpu) = harness() else { return };
        let frame = world_scene(6).frame;
        gpu.world_rgba(&frame).expect("the world pass");
        let timings = gpu.world.as_mut().expect("the world pass").take_timings();
        if gpu.renderer().contains("llvmpipe") {
            // its elapsed time can lose the query's start and read the
            // time since boot: the family keeps only a time it can trust
            assert!(timings.len() <= 1 && timings.iter().all(|t| WorldTiming::plausible(t.seconds)), "{timings:?}");
            return;
        }
        assert_eq!(timings.len(), 1, "one job, one time: {timings:?}");
        assert!(timings[0].seconds > 0.0 && timings[0].seconds < 1.0, "{timings:?}");
        eprintln!("{} took {:.3} ms on the GPU", world_scene(6).name, timings[0].seconds * 1000.0);
    }

    #[test]
    fn every_redraw_of_the_catalog_matches_its_whole_picture() {
        use bunny_ui::gpu::world_scenes::{REDRAWS, world_redraw};
        let Some(mut gpu) = harness() else { return };
        for index in 0..REDRAWS {
            let redraw = world_redraw(index);
            let over = gpu.world_over_rgba(&redraw.before, &redraw.after, redraw.shift, &redraw.rects).expect("the world pass");
            let whole = gpu.world_rgba(&redraw.after).expect("the world pass");
            let s = Spread::of(&over, &whole);
            eprintln!("{} in {:?}: worst {} · >1 {} of {}", redraw.name, redraw.rects, s.worst, s.beyond[0], s.pixels);
            assert!(s.worst <= redraw.worst, "{}: the redraw is not the whole picture", redraw.name);
        }
    }

    #[test]
    fn four_samples_soften_the_edges_and_keep_the_faces() {
        let Some(mut gpu) = harness() else { return };
        let world = World::new();
        world.add(Mesh::cuboid(1.0, 1.0, 1.0), Material::color(Color::rgb(222, 120, 60)));
        let style = WorldStyle { background: Background::Color(Color::rgb(236, 233, 226)), quality: Quality::Medium, ..WorldStyle::default() };
        let frame = Rc::new(world.frame(&Camera::orbiting(Vec3::ZERO, 35.0, 28.0, 5.0), &style, (160, 120), 1.0));
        assert_eq!(frame.samples, 4);
        let ours = gpu.world_rgba(&frame).expect("the world pass");
        let oracle = draw(&frame).rgba;
        let s = Spread::of(&ours, &oracle);
        eprintln!("4×: worst {} · >1 {} · >3 {} · >16 {} of {}", s.worst, s.beyond[0], s.beyond[1], s.beyond[2], s.pixels);
        // the oracle takes one sample: only the edges may move, and they do
        assert!(s.beyond[2] > 0, "multisampling changed no edge");
        assert!(s.beyond[2] as f64 / s.pixels as f64 <= 0.06);
    }

    #[test]
    fn edges_on_turning_surfaces_stay_whole_and_hidden_ones_stay_hidden() {
        use bunny_ui::layout::Size;
        use bunny_ui::world::{LineStyle, vec2};
        let Some(mut gpu) = harness() else { return };
        let world = World::new();
        world.add(Mesh::plane(16.0, 16.0), Material::color(Color::rgb(228, 224, 216)));
        let outline = [vec2(0.0, 0.0), vec2(2.4, 0.0), vec2(2.4, 2.4), vec2(0.0, 2.4)];
        let hole = [vec2(0.6, 0.6), vec2(1.8, 0.6), vec2(1.8, 1.8), vec2(0.6, 1.8)];
        let ring = Mesh::extrude(&outline, &[&hole], 0.4);
        let at = vec3(1.2, 0.0, -2.8);
        world.add(ring.clone(), Material::color(Color::rgb(246, 244, 238))).set_position(at);
        world.add_lines(ring.edges(30.0), LineStyle::solid(Color::rgb(20, 20, 24), 1.2)).set_position(at);
        let camera = Camera::orbiting(vec3(0.0, 0.6, 0.0), 32.0, 24.0, 9.0);
        let style = WorldStyle { background: Background::Color(Color::rgb(236, 233, 226)), quality: Quality::Low, ..WorldStyle::default() };
        let frame: Rc<WorldFrame> = Rc::new(world.frame(&camera, &style, (480, 280), 1.0));
        let ours = gpu.world_rgba(&frame).expect("the world pass");
        let oracle = draw(&frame).rgba;
        dump("ring", frame.size, &ours, &oracle);
        let s = Spread::of(&ours, &oracle);
        eprintln!("ring: worst {} · >1 {} · >3 {} · >16 {} of {}", s.worst, s.beyond[0], s.beyond[1], s.beyond[2], s.pixels);
        assert!(s.beyond[2] as f64 / s.pixels as f64 <= 0.001, "the edges agree with the oracle's");
        let size = Size { width: 480.0, height: 280.0 };
        let ink = |x: f64, y: f64| {
            let i = ((y.floor() as usize) * 480 + x.floor() as usize) * 4;
            ours[i] < 120
        };
        // the near edge of the hole, against a wall that faces away
        let (from, to) = (camera.project(at + vec3(0.6, 0.4, 1.8), size).unwrap(), camera.project(at + vec3(1.8, 0.4, 1.8), size).unwrap());
        for step in 2..39 {
            let t = step as f64 / 40.0;
            assert!(ink(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t), "a gap in the edge at {t}");
        }
        // the edge at the hole's far right corner, behind the ring
        for y in [0.05, 0.15, 0.25] {
            let p = camera.project(at + vec3(1.8, y, 0.6), size).unwrap();
            assert!(!ink(p.x, p.y), "a hidden edge shows at height {y}");
        }
    }

    /// A world in a box on a page: the 2D around it, the clip and the
    /// veil, through the walk.
    fn page(world: World, camera: bunny_ui::prelude::State<Camera>, veil: f64) -> impl bunny_ui::prelude::View {
        use bunny_ui::prelude::*;
        use bunny_ui::world::scene_view;
        let style = WorldStyle { background: Background::Color(Color::rgb(236, 233, 226)), quality: Quality::Low, ..WorldStyle::default() };
        vstack((text("above"), scene_view(world, camera).style(style).frame(80.0, 60.0).corner_radius(8.0).clipped().opacity(veil)))
            .padding_length(6.0)
    }

    /// The same page drawn by the window's road on the GPU and by the
    /// CPU, the GPU's own world pass held to the CPU's picture.
    fn both(runtime: &bunny_ui::runtime::Runtime, root: &impl bunny_ui::prelude::View, gpu: &mut OffscreenGl) -> (Vec<u8>, Vec<u8>) {
        use bunny_ui::layout::Size;
        use bunny_ui::prelude::PixelFont;
        let logical = Size { width: 100.0, height: 100.0 };
        let display = runtime.display_frame(root, logical);
        let canvas = Color::rgb(250, 250, 250);
        let cpu = bunny_ui::raster::rasterize_with(&display, 200, 200, 2, canvas, &PixelFont, &RawImages::default()).to_rgba_bytes();
        gpu.present_wait(&display, 2, canvas, &PixelFont, &RawImages::default());
        (gpu.read_rgba(), cpu)
    }

    #[test]
    fn a_world_in_a_page_matches_the_cpu_and_a_held_one_draws_nothing() {
        use bunny_ui::prelude::State;
        if harness().is_none() {
            return;
        }
        let mut gpu = OffscreenGl::new(200, 200).expect("offscreen gpu");
        let camera = State::new(Camera::orbiting(Vec3::ZERO, 35.0, 28.0, 5.0));
        let world = World::new();
        world.add(Mesh::cuboid(1.0, 1.0, 1.0), Material::color(Color::rgb(222, 120, 60)));
        world.add(Mesh::plane(6.0, 6.0), Material::color(Color::rgb(200, 196, 188))).set_position(vec3(0.0, -0.5, 0.0));
        let runtime = bunny_ui::runtime::Runtime::new();
        let (ours, cpu) = both(&runtime, &page(world, camera, 1.0), &mut gpu);
        assert_eq!(gpu.world_jobs(), 1, "the first frame draws the world");
        dump("page", (200, 200), &ours, &cpu);
        let s = Spread::of(&ours, &cpu);
        eprintln!("page: worst {} · >1 {} · >3 {} · >16 {} of {}", s.worst, s.beyond[0], s.beyond[1], s.beyond[2], s.pixels);
        assert!(s.worst <= 2, "the composite holds the CPU's picture");
        // the same page again: the target holds the picture
        let (again, _) = both(&runtime, &page(world, camera, 1.0), &mut gpu);
        assert_eq!(gpu.world_jobs(), 0, "a held picture is not drawn again");
        assert_eq!(again, ours);
        // a veil rides the identity: composited thinner, never drawn again
        let (veiled, cpu) = both(&runtime, &page(world, camera, 0.5), &mut gpu);
        assert_eq!(gpu.world_jobs(), 0, "a fade draws no world");
        let s = Spread::of(&veiled, &cpu);
        eprintln!("veiled page: worst {} · >1 {} · >3 {} · >16 {} of {}", s.worst, s.beyond[0], s.beyond[1], s.beyond[2], s.pixels);
        assert!(s.worst <= 2, "the veil matches the CPU's");
        assert_ne!(veiled, ours);
    }
}
