//! Vulkan presentation — the tier the Linux and Android shells share;
//! each shell keeps its own ladder around it (on Linux, by the user's
//! own decision: vk first, gl when it cannot come up, cpu last).
//!
//! House rules apply: no dependencies. The loader comes in through
//! `dlopen` of the system's `libvulkan.so.1` (`libvulkan.so` on
//! Android); every entry point
//! resolves through `vkGetInstanceProcAddr`. The shaders are SPIR-V
//! blobs COMMITTED beside their GLSL sources under `src/shaders/` —
//! Vulkan ships no runtime compiler in the OS, so the repo carries
//! our own baked artifacts and a gated test recompiles-and-compares
//! whenever `glslangValidator` is on the box (absent compiler = an
//! honest skip; the build itself never needs one).
//!
//! The platform-neutral half — wire structs, shelf atlas, batching,
//! the walk — is `walk.rs`, shared verbatim with the gl tier. This
//! module only owns what Vulkan makes different:
//! - the swapchain (IMMEDIATE → MAILBOX → FIFO; the first two are the
//!   SwapInterval(0) twin — pacing stays with the shell's clocks);
//! - push constants carry the viewport, the per-run round clip and
//!   the mask quad in one 48-byte range — no UBO machinery at all;
//! - per-run base = the vertex-buffer bind OFFSET (the same road the
//!   gl tier walks; no instance-index arithmetic anywhere);
//! - three frames in flight, each slot owning its instance buffers,
//!   its staging arena, its command buffer and its fence;
//! - and one mercy: Vulkan's NDC and fragcoord already point DOWN —
//!   the raster's own direction, so the gl tier's two flips simply
//!   do not exist here.
//!
//! WSI speaks three doors natively (`wl_surface`, xcb window and
//! `ANativeWindow`) — no `wl_egl_window` anywhere on this tier. The
//! shell hands its window in as a [`SurfaceSource`]; a lost surface or
//! a lost device comes back by name in [`Presented`], and the shell
//! decides what catches it (a new window, a rebuild, the next tier).

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};

use bunny_ui::image_engine::ImageEngine;
use bunny_ui::image_engine::PixelFormat;
use bunny_ui::layout::{Color, DisplayList, Size};
use bunny_ui::text_engine::TextEngine;

use bunny_ui::gpu::walk::{
    build_frame, AtlasFull, AtlasGround, DrawRun, FrameBatches, GlassInstance, RectInstance,
    RoundClip, RunAtlas, RunKind, SpriteInstance, TurnedInstance, GLASS_MAX_LEVEL, ATLAS_KEEP_WALKS,
};

#[cfg(feature = "3d")]
mod world;

/// Without the `3d` feature this tier draws no world: the walk shows the
/// oracle's picture through the live road, and nothing here is asked.
#[cfg(not(feature = "3d"))]
mod world {
    use super::{DescriptorSet, Pipeline, VkStack};

    pub(super) struct VkWorld;

    impl VkWorld {
        pub(super) fn new() -> VkWorld {
            VkWorld
        }
        pub(super) fn sweep(&mut self, _: &VkStack) {}
        pub(super) fn release(&mut self, _: &VkStack) {}
        pub(super) fn composites(&self, _: &[u64]) -> (Pipeline, Vec<DescriptorSet>) {
            (0, Vec::new())
        }
    }
}

// MARK: - The committed shaders (SPIR-V beside their GLSL truth)

const RECT_VERT_SPV: &[u8] = include_bytes!("shaders/rect.vert.spv");
const RECT_FRAG_SPV: &[u8] = include_bytes!("shaders/rect.frag.spv");
const SPRITE_VERT_SPV: &[u8] = include_bytes!("shaders/sprite.vert.spv");
const SPRITE_FRAG_SPV: &[u8] = include_bytes!("shaders/sprite.frag.spv");
// a feed's sprite: the picture's own size, scaled into the box by the
// linear sampler
const LIVE_FRAG_SPV: &[u8] = include_bytes!("shaders/live.frag.spv");
// the sprite source again, under `-DPREMULTIPLIED` (`RunKind::Premultiplied`)
const SPRITE_PREMULTIPLIED_FRAG_SPV: &[u8] = include_bytes!("shaders/sprite_premultiplied.frag.spv");
const TURNED_VERT_SPV: &[u8] = include_bytes!("shaders/turned.vert.spv");
const TURNED_FRAG_SPV: &[u8] = include_bytes!("shaders/turned.frag.spv");
const MASK_VERT_SPV: &[u8] = include_bytes!("shaders/mask.vert.spv");
const MASK_FRAG_SPV: &[u8] = include_bytes!("shaders/mask.frag.spv");
// liquid glass: the pane, one separable blur pass, and the copy of the
// offscreen scene onto the target a frame with glass cannot draw into
const GLASS_VERT_SPV: &[u8] = include_bytes!("shaders/glass.vert.spv");
const GLASS_FRAG_SPV: &[u8] = include_bytes!("shaders/glass.frag.spv");
// the same source baked with `-DPANE`: the pane's fragment with the
// second output its own blend reads (`VkStack::pane_blend`)
const GLASS_PANE_FRAG_SPV: &[u8] = include_bytes!("shaders/glass_pane.frag.spv");
const FULL_VERT_SPV: &[u8] = include_bytes!("shaders/full.vert.spv");
const BLUR_FRAG_SPV: &[u8] = include_bytes!("shaders/blur.frag.spv");
const BLIT_FRAG_SPV: &[u8] = include_bytes!("shaders/blit.frag.spv");

/// The 60-byte push range every pipeline shares — layout mirrored in
/// each shader's `Push` block, asserts are the defense against drift.
#[repr(C)]
#[derive(Clone, Copy)]
struct Push {
    round_box: [f32; 4],
    quad: [f32; 4],
    /// The cut's four corners. A `vec4` wants a 16-byte slot, so it
    /// sits before the viewport and the range grows by eight bytes —
    /// far under the 128 every device promises.
    round_radii: [f32; 4],
    viewport: [f32; 2],
    /// Where a fused piece's strokes start in the frame's buffer of them.
    /// The glass fragment alone reads it.
    first_stroke: u32,
}

const _: () = {
    assert!(std::mem::size_of::<Push>() == 60);
    assert!(std::mem::offset_of!(Push, quad) == 16);
    assert!(std::mem::offset_of!(Push, round_radii) == 32);
    assert!(std::mem::offset_of!(Push, viewport) == 48);
    assert!(std::mem::offset_of!(Push, first_stroke) == 56);
};

// MARK: - FFI border (dlopen the door, GetInstanceProcAddr the hallway)

unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}

const RTLD_NOW: i32 = 2;

// Handles are opaque 64-bit values (dispatchable ones are pointers;
// the distinction never matters to the caller).
type Instance = *mut c_void;
type PhysicalDevice = *mut c_void;
type Device = *mut c_void;
type Queue = *mut c_void;
type CommandBuffer = *mut c_void;
type SurfaceKHR = u64;
type SwapchainKHR = u64;
type ImageHandle = u64;
type ImageView = u64;
type ShaderModule = u64;
type PipelineLayout = u64;
type RenderPass = u64;
type Pipeline = u64;
type Framebuffer = u64;
type BufferHandle = u64;
type DeviceMemory = u64;
type Fence = u64;
type QueryPool = u64;
type Semaphore = u64;
type CommandPool = u64;
type Sampler = u64;
type DescriptorSetLayout = u64;
type DescriptorPool = u64;
type DescriptorSet = u64;

type VkResult = i32;
const VK_SUCCESS: VkResult = 0;
const VK_SUBOPTIMAL_KHR: VkResult = 1000001003;
const VK_ERROR_OUT_OF_DATE_KHR: VkResult = -1000001004;
const VK_ERROR_DEVICE_LOST: VkResult = -4;
const VK_ERROR_SURFACE_LOST_KHR: VkResult = -1000000000;

// structure types (vulkan_core.h)
const ST_APPLICATION_INFO: u32 = 0;
const ST_INSTANCE_CREATE: u32 = 1;
const ST_DEVICE_QUEUE_CREATE: u32 = 2;
const ST_DEVICE_CREATE: u32 = 3;
const ST_SUBMIT_INFO: u32 = 4;
const ST_QUERY_POOL_CREATE: u32 = 11;
const ST_MEMORY_ALLOCATE: u32 = 5;
const ST_FENCE_CREATE: u32 = 8;
const ST_SEMAPHORE_CREATE: u32 = 9;
const ST_BUFFER_CREATE: u32 = 12;
const ST_IMAGE_CREATE: u32 = 14;
const ST_IMAGE_VIEW_CREATE: u32 = 15;
const ST_SHADER_MODULE_CREATE: u32 = 16;
const ST_PIPELINE_SHADER_STAGE: u32 = 18;
const ST_PIPELINE_VERTEX_INPUT: u32 = 19;
const ST_PIPELINE_INPUT_ASSEMBLY: u32 = 20;
const ST_PIPELINE_VIEWPORT: u32 = 22;
const ST_PIPELINE_RASTERIZATION: u32 = 23;
const ST_PIPELINE_MULTISAMPLE: u32 = 24;
const ST_PIPELINE_COLOR_BLEND: u32 = 26;
const ST_PIPELINE_DYNAMIC: u32 = 27;
const ST_GRAPHICS_PIPELINE_CREATE: u32 = 28;
const ST_PIPELINE_LAYOUT_CREATE: u32 = 30;
const ST_SAMPLER_CREATE: u32 = 31;
const ST_DESCRIPTOR_SET_LAYOUT_CREATE: u32 = 32;
const ST_DESCRIPTOR_POOL_CREATE: u32 = 33;
const ST_DESCRIPTOR_SET_ALLOCATE: u32 = 34;
const ST_WRITE_DESCRIPTOR_SET: u32 = 35;
const ST_FRAMEBUFFER_CREATE: u32 = 37;
const ST_RENDER_PASS_CREATE: u32 = 38;
const ST_COMMAND_POOL_CREATE: u32 = 39;
const ST_COMMAND_BUFFER_ALLOCATE: u32 = 40;
const ST_COMMAND_BUFFER_BEGIN: u32 = 42;
const ST_RENDER_PASS_BEGIN: u32 = 43;
const ST_IMAGE_MEMORY_BARRIER: u32 = 45;
const ST_PRESENT_INFO_KHR: u32 = 1000001001;
const ST_SWAPCHAIN_CREATE_KHR: u32 = 1000001000;
const ST_XCB_SURFACE_CREATE_KHR: u32 = 1000005000;
const ST_WAYLAND_SURFACE_CREATE_KHR: u32 = 1000006000;
const ST_ANDROID_SURFACE_CREATE_KHR: u32 = 1000008000;

const FORMAT_B8G8R8A8_UNORM: u32 = 44;
const FORMAT_R8G8B8A8_UNORM: u32 = 37;
const FORMAT_R32G32_SFLOAT: u32 = 103;
// the blur pyramid: sampling decodes and writing encodes, so the whole
// chain averages in LINEAR light for free
const FORMAT_R8G8B8A8_SRGB: u32 = 43;
const FORMAT_R32G32B32A32_SFLOAT: u32 = 109;

const COLORSPACE_SRGB_NONLINEAR: u32 = 0;
const PRESENT_MODE_IMMEDIATE: u32 = 0;
const PRESENT_MODE_MAILBOX: u32 = 1;
const PRESENT_MODE_FIFO: u32 = 2;

const IMAGE_USAGE_TRANSFER_SRC: u32 = 0x1;
const IMAGE_USAGE_TRANSFER_DST: u32 = 0x2;
const IMAGE_USAGE_SAMPLED: u32 = 0x4;
const IMAGE_USAGE_COLOR_ATTACHMENT: u32 = 0x10;

const BUFFER_USAGE_TRANSFER_SRC: u32 = 0x1;
const BUFFER_USAGE_TRANSFER_DST: u32 = 0x2;
const BUFFER_USAGE_VERTEX: u32 = 0x80;
const BUFFER_USAGE_STORAGE: u32 = 0x20;

const MEMORY_PROPERTY_DEVICE_LOCAL: u32 = 0x1;
const MEMORY_PROPERTY_HOST_VISIBLE: u32 = 0x2;
const MEMORY_PROPERTY_HOST_COHERENT: u32 = 0x4;

const IMAGE_LAYOUT_UNDEFINED: u32 = 0;
const IMAGE_LAYOUT_COLOR_ATTACHMENT: u32 = 2;
const IMAGE_LAYOUT_SHADER_READ_ONLY: u32 = 5;
const IMAGE_LAYOUT_TRANSFER_SRC: u32 = 6;
const IMAGE_LAYOUT_TRANSFER_DST: u32 = 7;
const IMAGE_LAYOUT_PRESENT_SRC_KHR: u32 = 1000001002;

const PIPELINE_STAGE_TOP: u32 = 0x1;
const PIPELINE_STAGE_TRANSFER: u32 = 0x1000;
const PIPELINE_STAGE_FRAGMENT_SHADER: u32 = 0x80;
const PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT: u32 = 0x400;

const ACCESS_TRANSFER_WRITE: u32 = 0x1000;
const ACCESS_SHADER_READ: u32 = 0x20;
const ACCESS_COLOR_ATTACHMENT_READ: u32 = 0x80;
const ACCESS_COLOR_ATTACHMENT_WRITE: u32 = 0x100;
const ACCESS_TRANSFER_READ: u32 = 0x800;
const SUBPASS_EXTERNAL: u32 = u32::MAX;
/// A pool whose sets are given back one by one, with their pictures.
const DESCRIPTOR_POOL_FREE_SETS: u32 = 0x1;

const SHADER_STAGE_VERTEX: u32 = 0x1;
const SHADER_STAGE_FRAGMENT: u32 = 0x10;

const BLEND_FACTOR_ZERO: u32 = 0;
const BLEND_FACTOR_ONE: u32 = 1;
const BLEND_FACTOR_SRC_ALPHA: u32 = 6;
const BLEND_FACTOR_ONE_MINUS_SRC_ALPHA: u32 = 7;
/// `VK_BLEND_FACTOR_SRC1_ALPHA`: the alpha of a fragment's second
/// output. A pipeline names it only on a device created with
/// `dualSrcBlend`.
const BLEND_FACTOR_SRC1_ALPHA: u32 = 17;
const BLEND_OP_ADD: u32 = 0;

const VERTEX_INPUT_RATE_INSTANCE: u32 = 1;
const PRIMITIVE_TOPOLOGY_TRIANGLE_LIST: u32 = 3;
const POLYGON_MODE_FILL: u32 = 0;
const CULL_MODE_NONE: u32 = 0;
/// `VK_FRONT_FACE_COUNTER_CLOCKWISE` — 0 (1 is CLOCKWISE).
const FRONT_FACE_COUNTER_CLOCKWISE: u32 = 0;
const SAMPLE_COUNT_1: u32 = 1;
const DYNAMIC_STATE_VIEWPORT: u32 = 0;
const DYNAMIC_STATE_SCISSOR: u32 = 1;
const ATTACHMENT_LOAD_LOAD: u32 = 0;
const ATTACHMENT_LOAD_CLEAR: u32 = 1;
const ATTACHMENT_STORE_STORE: u32 = 0;
const ATTACHMENT_LOAD_DONT_CARE: u32 = 2;
const PIPELINE_BIND_POINT_GRAPHICS: u32 = 0;
const SUBPASS_CONTENTS_INLINE: u32 = 0;
const COMMAND_BUFFER_LEVEL_PRIMARY: u32 = 0;
const COMMAND_POOL_CREATE_RESET_BUFFER: u32 = 0x2;
const COMMAND_BUFFER_USAGE_ONE_TIME: u32 = 0x1;
const FENCE_CREATE_SIGNALED: u32 = 0x1;
const FILTER_NEAREST: u32 = 0;
const FILTER_LINEAR: u32 = 1;
const SAMPLER_MIPMAP_MODE_LINEAR: u32 = 1;
const SAMPLER_ADDRESS_CLAMP_TO_EDGE: u32 = 2;
const DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER: u32 = 1;
const DESCRIPTOR_TYPE_STORAGE_BUFFER: u32 = 7;
const IMAGE_VIEW_TYPE_2D: u32 = 1;
const IMAGE_TYPE_2D: u32 = 1;
const IMAGE_TILING_OPTIMAL: u32 = 0;
const SHARING_MODE_EXCLUSIVE: u32 = 0;
const IMAGE_ASPECT_COLOR: u32 = 0x1;
// VkSurfaceTransformFlagBitsKHR: the one transform the tier asks for
const TRANSFORM_IDENTITY: u32 = 0x1;
// VkCompositeAlphaFlagBitsKHR, by the header's values. The tier read
// 0x4 as premultiplied until a translucent window asked for it by name:
// 0x4 is POST-multiplied, and a Wayland surface offers 0x1 and 0x2
const COMPOSITE_ALPHA_OPAQUE: u32 = 0x1;
const COMPOSITE_ALPHA_PREMULTIPLIED: u32 = 0x2;
const COMPOSITE_ALPHA_POSTMULTIPLIED: u32 = 0x4;
const COMPOSITE_ALPHA_INHERIT: u32 = 0x8;
const QUEUE_GRAPHICS_BIT: u32 = 0x1;

// MARK: - The structs the API takes (header order, header names)

#[repr(C)]
struct ApplicationInfo {
    s_type: u32,
    p_next: *const c_void,
    app_name: *const c_char,
    app_version: u32,
    engine_name: *const c_char,
    engine_version: u32,
    api_version: u32,
}

#[repr(C)]
struct InstanceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    app_info: *const ApplicationInfo,
    layer_count: u32,
    layers: *const *const c_char,
    extension_count: u32,
    extensions: *const *const c_char,
}

#[repr(C)]
struct DeviceQueueCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    family: u32,
    count: u32,
    priorities: *const f32,
}

#[repr(C)]
struct DeviceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    queue_count: u32,
    queues: *const DeviceQueueCreateInfo,
    layer_count: u32,
    layers: *const *const c_char,
    extension_count: u32,
    extensions: *const *const c_char,
    features: *const c_void,
}

#[repr(C)]
struct XcbSurfaceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    connection: *mut c_void,
    window: u32,
}

#[repr(C)]
struct WaylandSurfaceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    display: *mut c_void,
    surface: *mut c_void,
}

#[repr(C)]
struct AndroidSurfaceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    window: *mut c_void,
}

#[repr(C)]
struct SurfaceCapabilities {
    min_image_count: u32,
    max_image_count: u32,
    current_extent: [u32; 2],
    min_extent: [u32; 2],
    max_extent: [u32; 2],
    max_array_layers: u32,
    supported_transforms: u32,
    current_transform: u32,
    supported_composite_alpha: u32,
    supported_usage: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SurfaceFormat {
    format: u32,
    color_space: u32,
}

#[repr(C)]
struct SwapchainCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    surface: SurfaceKHR,
    min_image_count: u32,
    format: u32,
    color_space: u32,
    extent: [u32; 2],
    array_layers: u32,
    usage: u32,
    sharing: u32,
    family_count: u32,
    families: *const u32,
    pre_transform: u32,
    composite_alpha: u32,
    present_mode: u32,
    clipped: u32,
    old_swapchain: SwapchainKHR,
}

#[repr(C)]
struct ImageViewCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    image: ImageHandle,
    view_type: u32,
    format: u32,
    components: [u32; 4],
    aspect: u32,
    base_mip: u32,
    mip_count: u32,
    base_layer: u32,
    layer_count: u32,
}

#[repr(C)]
struct ShaderModuleCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    code_size: usize,
    code: *const u32,
}

#[repr(C)]
struct PushConstantRange {
    stages: u32,
    offset: u32,
    size: u32,
}

#[repr(C)]
struct PipelineLayoutCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    set_layout_count: u32,
    set_layouts: *const DescriptorSetLayout,
    push_range_count: u32,
    push_ranges: *const PushConstantRange,
}

#[repr(C)]
struct AttachmentDescription {
    flags: u32,
    format: u32,
    samples: u32,
    load_op: u32,
    store_op: u32,
    stencil_load: u32,
    stencil_store: u32,
    initial_layout: u32,
    final_layout: u32,
}

#[repr(C)]
struct AttachmentReference {
    attachment: u32,
    layout: u32,
}

#[repr(C)]
struct SubpassDescription {
    flags: u32,
    bind_point: u32,
    input_count: u32,
    inputs: *const AttachmentReference,
    color_count: u32,
    colors: *const AttachmentReference,
    resolves: *const AttachmentReference,
    depth: *const AttachmentReference,
    preserve_count: u32,
    preserves: *const u32,
}

#[repr(C)]
struct RenderPassCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    attachment_count: u32,
    attachments: *const AttachmentDescription,
    subpass_count: u32,
    subpasses: *const SubpassDescription,
    dependency_count: u32,
    dependencies: *const c_void,
}

#[repr(C)]
struct PipelineShaderStage {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    stage: u32,
    module: ShaderModule,
    name: *const c_char,
    specialization: *const c_void,
}

#[repr(C)]
struct VertexInputBinding {
    binding: u32,
    stride: u32,
    input_rate: u32,
}

#[repr(C)]
struct VertexInputAttribute {
    location: u32,
    binding: u32,
    format: u32,
    offset: u32,
}

#[repr(C)]
struct PipelineVertexInput {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    binding_count: u32,
    bindings: *const VertexInputBinding,
    attribute_count: u32,
    attributes: *const VertexInputAttribute,
}

#[repr(C)]
struct PipelineInputAssembly {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    topology: u32,
    primitive_restart: u32,
}

#[repr(C)]
struct PipelineViewportState {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    viewport_count: u32,
    viewports: *const c_void,
    scissor_count: u32,
    scissors: *const c_void,
}

#[repr(C)]
struct PipelineRasterization {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    depth_clamp: u32,
    discard: u32,
    polygon_mode: u32,
    cull_mode: u32,
    front_face: u32,
    depth_bias: u32,
    bias_constant: f32,
    bias_clamp: f32,
    bias_slope: f32,
    line_width: f32,
}

#[repr(C)]
struct PipelineMultisample {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    samples: u32,
    sample_shading: u32,
    min_sample_shading: f32,
    sample_mask: *const u32,
    alpha_to_coverage: u32,
    alpha_to_one: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ColorBlendAttachment {
    blend_enable: u32,
    src_color: u32,
    dst_color: u32,
    color_op: u32,
    src_alpha: u32,
    dst_alpha: u32,
    alpha_op: u32,
    write_mask: u32,
}

#[repr(C)]
struct PipelineColorBlend {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    logic_op_enable: u32,
    logic_op: u32,
    attachment_count: u32,
    attachments: *const ColorBlendAttachment,
    blend_constants: [f32; 4],
}

#[repr(C)]
struct PipelineDynamicState {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    state_count: u32,
    states: *const u32,
}

#[repr(C)]
struct GraphicsPipelineCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    stage_count: u32,
    stages: *const PipelineShaderStage,
    vertex_input: *const PipelineVertexInput,
    input_assembly: *const PipelineInputAssembly,
    tessellation: *const c_void,
    viewport: *const PipelineViewportState,
    rasterization: *const PipelineRasterization,
    multisample: *const PipelineMultisample,
    depth_stencil: *const c_void,
    color_blend: *const PipelineColorBlend,
    dynamic: *const PipelineDynamicState,
    layout: PipelineLayout,
    render_pass: RenderPass,
    subpass: u32,
    base_pipeline: Pipeline,
    base_index: i32,
}

#[repr(C)]
struct FramebufferCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    render_pass: RenderPass,
    attachment_count: u32,
    attachments: *const ImageView,
    width: u32,
    height: u32,
    layers: u32,
}

#[repr(C)]
struct BufferCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    size: u64,
    usage: u32,
    sharing: u32,
    family_count: u32,
    families: *const u32,
}

#[repr(C)]
struct MemoryRequirements {
    size: u64,
    alignment: u64,
    memory_type_bits: u32,
}

#[repr(C)]
struct MemoryAllocateInfo {
    s_type: u32,
    p_next: *const c_void,
    size: u64,
    memory_type: u32,
}

#[repr(C)]
struct MemoryType {
    property_flags: u32,
    heap_index: u32,
}

#[repr(C)]
struct PhysicalDeviceMemoryProperties {
    type_count: u32,
    types: [MemoryType; 32],
    heap_count: u32,
    heaps: [[u64; 2]; 16],
}

#[repr(C)]
struct ImageCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    image_type: u32,
    format: u32,
    extent: [u32; 3],
    mip_levels: u32,
    array_layers: u32,
    samples: u32,
    tiling: u32,
    usage: u32,
    sharing: u32,
    family_count: u32,
    families: *const u32,
    initial_layout: u32,
}

#[repr(C)]
struct SamplerCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    mag_filter: u32,
    min_filter: u32,
    mipmap_mode: u32,
    address_u: u32,
    address_v: u32,
    address_w: u32,
    mip_lod_bias: f32,
    anisotropy_enable: u32,
    max_anisotropy: f32,
    compare_enable: u32,
    compare_op: u32,
    min_lod: f32,
    max_lod: f32,
    border_color: u32,
    unnormalized: u32,
}

#[repr(C)]
struct DescriptorSetLayoutBinding {
    binding: u32,
    descriptor_type: u32,
    count: u32,
    stages: u32,
    immutable_samplers: *const Sampler,
}

#[repr(C)]
struct DescriptorSetLayoutCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    binding_count: u32,
    bindings: *const DescriptorSetLayoutBinding,
}

#[repr(C)]
struct DescriptorPoolSize {
    descriptor_type: u32,
    count: u32,
}

#[repr(C)]
struct DescriptorPoolCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    max_sets: u32,
    pool_size_count: u32,
    pool_sizes: *const DescriptorPoolSize,
}

#[repr(C)]
struct DescriptorSetAllocateInfo {
    s_type: u32,
    p_next: *const c_void,
    pool: DescriptorPool,
    count: u32,
    layouts: *const DescriptorSetLayout,
}

#[repr(C)]
struct DescriptorImageInfo {
    sampler: Sampler,
    image_view: ImageView,
    layout: u32,
}

#[repr(C)]
struct DescriptorBufferInfo {
    buffer: BufferHandle,
    offset: u64,
    range: u64,
}

#[repr(C)]
struct WriteDescriptorSet {
    s_type: u32,
    p_next: *const c_void,
    set: DescriptorSet,
    binding: u32,
    array_element: u32,
    count: u32,
    descriptor_type: u32,
    image_info: *const DescriptorImageInfo,
    buffer_info: *const c_void,
    texel_view: *const c_void,
}

#[repr(C)]
struct CommandPoolCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    family: u32,
}

#[repr(C)]
struct CommandBufferAllocateInfo {
    s_type: u32,
    p_next: *const c_void,
    pool: CommandPool,
    level: u32,
    count: u32,
}

#[repr(C)]
struct CommandBufferBeginInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    inheritance: *const c_void,
}

#[repr(C)]
struct FenceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
}

#[repr(C)]
struct SemaphoreCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
}

#[repr(C)]
struct SubmitInfo {
    s_type: u32,
    p_next: *const c_void,
    wait_count: u32,
    wait_semaphores: *const Semaphore,
    wait_stages: *const u32,
    command_buffer_count: u32,
    command_buffers: *const CommandBuffer,
    signal_count: u32,
    signal_semaphores: *const Semaphore,
}

#[repr(C)]
struct PresentInfo {
    s_type: u32,
    p_next: *const c_void,
    wait_count: u32,
    wait_semaphores: *const Semaphore,
    swapchain_count: u32,
    swapchains: *const SwapchainKHR,
    image_indices: *const u32,
    results: *mut VkResult,
}

#[repr(C)]
struct ImageMemoryBarrier {
    s_type: u32,
    p_next: *const c_void,
    src_access: u32,
    dst_access: u32,
    old_layout: u32,
    new_layout: u32,
    src_family: u32,
    dst_family: u32,
    image: ImageHandle,
    aspect: u32,
    base_mip: u32,
    mip_count: u32,
    base_layer: u32,
    layer_count: u32,
}

/// `VkQueryPoolCreateInfo`.
#[repr(C)]
struct QueryPoolCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    query_type: u32,
    query_count: u32,
    pipeline_statistics: u32,
}

/// `VkImageCopy`: a region of one image's colour onto another's.
#[repr(C)]
struct ImageCopy {
    src_aspect: u32,
    src_mip: u32,
    src_base_layer: u32,
    src_layer_count: u32,
    src_offset: [i32; 3],
    dst_aspect: u32,
    dst_mip: u32,
    dst_base_layer: u32,
    dst_layer_count: u32,
    dst_offset: [i32; 3],
    extent: [u32; 3],
}

#[repr(C)]
struct BufferImageCopy {
    buffer_offset: u64,
    buffer_row_length: u32,
    buffer_image_height: u32,
    aspect: u32,
    mip: u32,
    base_layer: u32,
    layer_count: u32,
    image_offset: [i32; 3],
    image_extent: [u32; 3],
}

#[repr(C)]
struct RenderPassBeginInfo {
    s_type: u32,
    p_next: *const c_void,
    render_pass: RenderPass,
    framebuffer: Framebuffer,
    render_area_offset: [i32; 2],
    render_area_extent: [u32; 2],
    clear_count: u32,
    clears: *const [f32; 4],
}

#[repr(C)]
struct Viewport {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    min_depth: f32,
    max_depth: f32,
}

/// `VkSubpassDependency`: how a pass orders against what comes before
/// and after it.
#[repr(C)]
struct SubpassDependency {
    src_subpass: u32,
    dst_subpass: u32,
    src_stage: u32,
    dst_stage: u32,
    src_access: u32,
    dst_access: u32,
    flags: u32,
}

/// `VkFormatProperties`.
#[repr(C)]
#[cfg_attr(not(feature = "3d"), allow(dead_code))]
struct FormatProperties {
    linear_tiling: u32,
    optimal_tiling: u32,
    buffer: u32,
}

/// What every 2D pass orders itself by: after the copies, the samples
/// and the drawing that came before it (the acquire's wait included),
/// and before the samples and the copies that read what it drew.
fn pass_dependencies() -> [SubpassDependency; 2] {
    [
        SubpassDependency {
            src_subpass: SUBPASS_EXTERNAL,
            dst_subpass: 0,
            src_stage: PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT | PIPELINE_STAGE_FRAGMENT_SHADER | PIPELINE_STAGE_TRANSFER,
            dst_stage: PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT | PIPELINE_STAGE_FRAGMENT_SHADER,
            src_access: ACCESS_COLOR_ATTACHMENT_WRITE | ACCESS_TRANSFER_WRITE,
            dst_access: ACCESS_COLOR_ATTACHMENT_READ | ACCESS_COLOR_ATTACHMENT_WRITE | ACCESS_SHADER_READ,
            flags: 0,
        },
        SubpassDependency {
            src_subpass: 0,
            dst_subpass: SUBPASS_EXTERNAL,
            src_stage: PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT,
            dst_stage: PIPELINE_STAGE_FRAGMENT_SHADER | PIPELINE_STAGE_TRANSFER | PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT,
            src_access: ACCESS_COLOR_ATTACHMENT_WRITE,
            dst_access: ACCESS_SHADER_READ | ACCESS_TRANSFER_READ | ACCESS_COLOR_ATTACHMENT_READ | ACCESS_COLOR_ATTACHMENT_WRITE,
            flags: 0,
        },
    ]
}

#[repr(C)]
struct Rect2D {
    offset: [i32; 2],
    extent: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct QueueFamilyProperties {
    queue_flags: u32,
    queue_count: u32,
    timestamp_bits: u32,
    min_transfer: [u32; 3],
}

#[repr(C)]
struct PhysicalDeviceProperties {
    api_version: u32,
    driver_version: u32,
    vendor_id: u32,
    device_id: u32,
    device_type: u32,
    device_name: [u8; 256],
    cache_uuid: [u8; 16],
    limits: PhysicalDeviceLimits,
    sparse: [u8; 20],
}

/// `VkPhysicalDeviceLimits`, opaque but for its ALIGNMENT: the block holds
/// `VkDeviceSize` and `size_t` members, so C aligns it to 8. A bare
/// `[u8; 504]` aligns to 1, which starts the block 4 bytes early and leaves
/// the whole struct 816 bytes where the driver writes 824 — eight bytes of
/// the caller's stack overwritten on every call, the next device handle in
/// the pick's sort among them.
#[repr(C, align(8))]
struct PhysicalDeviceLimits([u8; 504]);

const _: () = {
    assert!(std::mem::size_of::<PhysicalDeviceProperties>() == 824);
    assert!(std::mem::offset_of!(PhysicalDeviceProperties, limits) == 296);
    assert!(std::mem::offset_of!(PhysicalDeviceProperties, sparse) == 800);
};

/// `VkPhysicalDeviceFeatures`: fifty-five `VkBool32` in header order,
/// what a device can do on the way in and what it is asked to do on the
/// way out. The tier names one of them.
#[repr(C)]
struct PhysicalDeviceFeatures([u32; 55]);

/// `dualSrcBlend`, the eighth member: a blend may take a factor from a
/// fragment's second output.
const FEATURE_DUAL_SRC_BLEND: usize = 7;

const _: () = assert!(std::mem::size_of::<PhysicalDeviceFeatures>() == 220);

// MARK: - The function table (one resolve through GetInstanceProcAddr)

type GipaFn = unsafe extern "C" fn(Instance, *const c_char) -> *mut c_void;

type CreateInstanceFn =
    unsafe extern "C" fn(*const InstanceCreateInfo, *const c_void, *mut Instance) -> VkResult;

/// The WSI half of the table - resolvable ONLY on an instance that
/// enabled the surface extensions; the offscreen road never has it.
#[allow(clippy::type_complexity)]
struct WsiFns {
    /// Each door enables only ITS creator's extension — the other one
    /// rightly resolves to nothing, so both are optional and the
    /// install demands only the one it stands in front of.
    create_xcb_surface: Option<
        unsafe extern "C" fn(
            Instance,
            *const XcbSurfaceCreateInfo,
            *const c_void,
            *mut SurfaceKHR,
        ) -> VkResult,
    >,
    create_wayland_surface: Option<
        unsafe extern "C" fn(
            Instance,
            *const WaylandSurfaceCreateInfo,
            *const c_void,
            *mut SurfaceKHR,
        ) -> VkResult,
    >,
    create_android_surface: Option<
        unsafe extern "C" fn(
            Instance,
            *const AndroidSurfaceCreateInfo,
            *const c_void,
            *mut SurfaceKHR,
        ) -> VkResult,
    >,
    destroy_surface: unsafe extern "C" fn(Instance, SurfaceKHR, *const c_void),
    surface_support: unsafe extern "C" fn(PhysicalDevice, u32, SurfaceKHR, *mut u32) -> VkResult,
    surface_capabilities:
        unsafe extern "C" fn(PhysicalDevice, SurfaceKHR, *mut SurfaceCapabilities) -> VkResult,
    surface_formats:
        unsafe extern "C" fn(PhysicalDevice, SurfaceKHR, *mut u32, *mut SurfaceFormat) -> VkResult,
    surface_present_modes:
        unsafe extern "C" fn(PhysicalDevice, SurfaceKHR, *mut u32, *mut u32) -> VkResult,
    create_swapchain: unsafe extern "C" fn(
        Device,
        *const SwapchainCreateInfo,
        *const c_void,
        *mut SwapchainKHR,
    ) -> VkResult,
    destroy_swapchain: unsafe extern "C" fn(Device, SwapchainKHR, *const c_void),
    get_swapchain_images:
        unsafe extern "C" fn(Device, SwapchainKHR, *mut u32, *mut ImageHandle) -> VkResult,
    acquire_next_image: unsafe extern "C" fn(
        Device,
        SwapchainKHR,
        u64,
        Semaphore,
        Fence,
        *mut u32,
    ) -> VkResult,
    queue_present: unsafe extern "C" fn(Queue, *const PresentInfo) -> VkResult,
}

/// Every entry point this module speaks, resolved once per instance —
/// a strict loader answers instance-level names ONLY with a live
/// instance (and the global trio only without one), so the table
/// resolves after `vkCreateInstance`, never before. A missing symbol
/// refuses the tier (the ladder steps down to gl).
#[allow(clippy::type_complexity)]
struct VkFns {
    destroy_instance: unsafe extern "C" fn(Instance, *const c_void),
    enumerate_physical_devices:
        unsafe extern "C" fn(Instance, *mut u32, *mut PhysicalDevice) -> VkResult,
    get_physical_device_properties:
        unsafe extern "C" fn(PhysicalDevice, *mut PhysicalDeviceProperties),
    /// Asked only for a target that may stand on a clear ground, which
    /// wants `dualSrcBlend` for its panes. No other target calls it, so
    /// a loader that did not answer the name refuses nothing.
    get_physical_device_features:
        Option<unsafe extern "C" fn(PhysicalDevice, *mut PhysicalDeviceFeatures)>,
    get_queue_family_properties:
        unsafe extern "C" fn(PhysicalDevice, *mut u32, *mut QueueFamilyProperties),
    get_memory_properties:
        unsafe extern "C" fn(PhysicalDevice, *mut PhysicalDeviceMemoryProperties),
    create_device: unsafe extern "C" fn(
        PhysicalDevice,
        *const DeviceCreateInfo,
        *const c_void,
        *mut Device,
    ) -> VkResult,
    destroy_device: unsafe extern "C" fn(Device, *const c_void),
    get_device_queue: unsafe extern "C" fn(Device, u32, u32, *mut Queue),
    device_wait_idle: unsafe extern "C" fn(Device) -> VkResult,
    create_image_view: unsafe extern "C" fn(
        Device,
        *const ImageViewCreateInfo,
        *const c_void,
        *mut ImageView,
    ) -> VkResult,
    destroy_image_view: unsafe extern "C" fn(Device, ImageView, *const c_void),
    create_shader_module: unsafe extern "C" fn(
        Device,
        *const ShaderModuleCreateInfo,
        *const c_void,
        *mut ShaderModule,
    ) -> VkResult,
    destroy_shader_module: unsafe extern "C" fn(Device, ShaderModule, *const c_void),
    create_pipeline_layout: unsafe extern "C" fn(
        Device,
        *const PipelineLayoutCreateInfo,
        *const c_void,
        *mut PipelineLayout,
    ) -> VkResult,
    destroy_pipeline_layout: unsafe extern "C" fn(Device, PipelineLayout, *const c_void),
    create_render_pass: unsafe extern "C" fn(
        Device,
        *const RenderPassCreateInfo,
        *const c_void,
        *mut RenderPass,
    ) -> VkResult,
    destroy_render_pass: unsafe extern "C" fn(Device, RenderPass, *const c_void),
    create_graphics_pipelines: unsafe extern "C" fn(
        Device,
        u64,
        u32,
        *const GraphicsPipelineCreateInfo,
        *const c_void,
        *mut Pipeline,
    ) -> VkResult,
    destroy_pipeline: unsafe extern "C" fn(Device, Pipeline, *const c_void),
    create_framebuffer: unsafe extern "C" fn(
        Device,
        *const FramebufferCreateInfo,
        *const c_void,
        *mut Framebuffer,
    ) -> VkResult,
    destroy_framebuffer: unsafe extern "C" fn(Device, Framebuffer, *const c_void),
    create_buffer: unsafe extern "C" fn(
        Device,
        *const BufferCreateInfo,
        *const c_void,
        *mut BufferHandle,
    ) -> VkResult,
    destroy_buffer: unsafe extern "C" fn(Device, BufferHandle, *const c_void),
    get_buffer_memory_requirements:
        unsafe extern "C" fn(Device, BufferHandle, *mut MemoryRequirements),
    get_image_memory_requirements:
        unsafe extern "C" fn(Device, ImageHandle, *mut MemoryRequirements),
    allocate_memory: unsafe extern "C" fn(
        Device,
        *const MemoryAllocateInfo,
        *const c_void,
        *mut DeviceMemory,
    ) -> VkResult,
    free_memory: unsafe extern "C" fn(Device, DeviceMemory, *const c_void),
    bind_buffer_memory: unsafe extern "C" fn(Device, BufferHandle, DeviceMemory, u64) -> VkResult,
    bind_image_memory: unsafe extern "C" fn(Device, ImageHandle, DeviceMemory, u64) -> VkResult,
    map_memory:
        unsafe extern "C" fn(Device, DeviceMemory, u64, u64, u32, *mut *mut c_void) -> VkResult,
    create_image: unsafe extern "C" fn(
        Device,
        *const ImageCreateInfo,
        *const c_void,
        *mut ImageHandle,
    ) -> VkResult,
    destroy_image: unsafe extern "C" fn(Device, ImageHandle, *const c_void),
    create_sampler: unsafe extern "C" fn(
        Device,
        *const SamplerCreateInfo,
        *const c_void,
        *mut Sampler,
    ) -> VkResult,
    destroy_sampler: unsafe extern "C" fn(Device, Sampler, *const c_void),
    create_descriptor_set_layout: unsafe extern "C" fn(
        Device,
        *const DescriptorSetLayoutCreateInfo,
        *const c_void,
        *mut DescriptorSetLayout,
    ) -> VkResult,
    destroy_descriptor_set_layout:
        unsafe extern "C" fn(Device, DescriptorSetLayout, *const c_void),
    create_descriptor_pool: unsafe extern "C" fn(
        Device,
        *const DescriptorPoolCreateInfo,
        *const c_void,
        *mut DescriptorPool,
    ) -> VkResult,
    destroy_descriptor_pool: unsafe extern "C" fn(Device, DescriptorPool, *const c_void),
    allocate_descriptor_sets: unsafe extern "C" fn(
        Device,
        *const DescriptorSetAllocateInfo,
        *mut DescriptorSet,
    ) -> VkResult,
    update_descriptor_sets:
        unsafe extern "C" fn(Device, u32, *const WriteDescriptorSet, u32, *const c_void),
    create_command_pool: unsafe extern "C" fn(
        Device,
        *const CommandPoolCreateInfo,
        *const c_void,
        *mut CommandPool,
    ) -> VkResult,
    destroy_command_pool: unsafe extern "C" fn(Device, CommandPool, *const c_void),
    allocate_command_buffers: unsafe extern "C" fn(
        Device,
        *const CommandBufferAllocateInfo,
        *mut CommandBuffer,
    ) -> VkResult,
    begin_command_buffer:
        unsafe extern "C" fn(CommandBuffer, *const CommandBufferBeginInfo) -> VkResult,
    end_command_buffer: unsafe extern "C" fn(CommandBuffer) -> VkResult,
    reset_command_buffer: unsafe extern "C" fn(CommandBuffer, u32) -> VkResult,
    create_fence:
        unsafe extern "C" fn(Device, *const FenceCreateInfo, *const c_void, *mut Fence) -> VkResult,
    wait_for_fences: unsafe extern "C" fn(Device, u32, *const Fence, u32, u64) -> VkResult,
    reset_fences: unsafe extern "C" fn(Device, u32, *const Fence) -> VkResult,
    create_semaphore: unsafe extern "C" fn(
        Device,
        *const SemaphoreCreateInfo,
        *const c_void,
        *mut Semaphore,
    ) -> VkResult,
    queue_submit: unsafe extern "C" fn(Queue, u32, *const SubmitInfo, Fence) -> VkResult,
    cmd_pipeline_barrier: unsafe extern "C" fn(
        CommandBuffer,
        u32,
        u32,
        u32,
        u32,
        *const c_void,
        u32,
        *const c_void,
        u32,
        *const ImageMemoryBarrier,
    ),
    cmd_copy_buffer_to_image:
        unsafe extern "C" fn(CommandBuffer, BufferHandle, ImageHandle, u32, u32, *const BufferImageCopy),
    cmd_copy_image_to_buffer:
        unsafe extern "C" fn(CommandBuffer, ImageHandle, u32, BufferHandle, u32, *const BufferImageCopy),
    cmd_copy_image: unsafe extern "C" fn(CommandBuffer, ImageHandle, u32, ImageHandle, u32, u32, *const ImageCopy),
    create_query_pool: unsafe extern "C" fn(Device, *const QueryPoolCreateInfo, *const c_void, *mut QueryPool) -> i32,
    destroy_query_pool: unsafe extern "C" fn(Device, QueryPool, *const c_void),
    cmd_reset_query_pool: unsafe extern "C" fn(CommandBuffer, QueryPool, u32, u32),
    cmd_write_timestamp: unsafe extern "C" fn(CommandBuffer, u32, QueryPool, u32),
    get_query_pool_results: unsafe extern "C" fn(Device, QueryPool, u32, u32, usize, *mut c_void, u64, u32) -> i32,
    cmd_begin_render_pass:
        unsafe extern "C" fn(CommandBuffer, *const RenderPassBeginInfo, u32),
    cmd_end_render_pass: unsafe extern "C" fn(CommandBuffer),
    cmd_bind_pipeline: unsafe extern "C" fn(CommandBuffer, u32, Pipeline),
    cmd_bind_vertex_buffers:
        unsafe extern "C" fn(CommandBuffer, u32, u32, *const BufferHandle, *const u64),
    cmd_bind_descriptor_sets: unsafe extern "C" fn(
        CommandBuffer,
        u32,
        PipelineLayout,
        u32,
        u32,
        *const DescriptorSet,
        u32,
        *const u32,
    ),
    cmd_push_constants:
        unsafe extern "C" fn(CommandBuffer, PipelineLayout, u32, u32, u32, *const c_void),
    cmd_set_viewport: unsafe extern "C" fn(CommandBuffer, u32, u32, *const Viewport),
    cmd_set_scissor: unsafe extern "C" fn(CommandBuffer, u32, u32, *const Rect2D),
    cmd_draw: unsafe extern "C" fn(CommandBuffer, u32, u32, u32, u32),
    free_descriptor_sets:
        unsafe extern "C" fn(Device, DescriptorPool, u32, *const DescriptorSet) -> VkResult,
    // what the world pass adds (feature `3d`)
    #[cfg_attr(not(feature = "3d"), allow(dead_code))]
    free_command_buffers: unsafe extern "C" fn(Device, CommandPool, u32, *const CommandBuffer),
    #[cfg_attr(not(feature = "3d"), allow(dead_code))]
    reset_descriptor_pool: unsafe extern "C" fn(Device, DescriptorPool, u32) -> VkResult,
    #[cfg_attr(not(feature = "3d"), allow(dead_code))]
    queue_wait_idle: unsafe extern "C" fn(Queue) -> VkResult,
    #[cfg_attr(not(feature = "3d"), allow(dead_code))]
    get_format_properties: unsafe extern "C" fn(PhysicalDevice, u32, *mut FormatProperties),
    #[cfg_attr(not(feature = "3d"), allow(dead_code))]
    cmd_bind_index_buffer: unsafe extern "C" fn(CommandBuffer, BufferHandle, u64, u32),
    #[cfg_attr(not(feature = "3d"), allow(dead_code))]
    cmd_draw_indexed: unsafe extern "C" fn(CommandBuffer, u32, u32, u32, i32, u32),
}

fn resolve_fns(gipa: GipaFn, instance: Instance) -> Option<VkFns> {
    let sym = |name: &CStr| -> Option<*mut c_void> {
        let address = unsafe { gipa(instance, name.as_ptr()) };
        (!address.is_null()).then_some(address)
    };
    macro_rules! vk {
        ($name:literal) => {
            unsafe { std::mem::transmute(sym($name)?) }
        };
    }
    Some(VkFns {
        destroy_instance: vk!(c"vkDestroyInstance"),
        enumerate_physical_devices: vk!(c"vkEnumeratePhysicalDevices"),
        get_physical_device_properties: vk!(c"vkGetPhysicalDeviceProperties"),
        get_physical_device_features: sym(c"vkGetPhysicalDeviceFeatures").map(|address| unsafe {
            std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(PhysicalDevice, *mut PhysicalDeviceFeatures),
            >(address)
        }),
        get_queue_family_properties: vk!(c"vkGetPhysicalDeviceQueueFamilyProperties"),
        get_memory_properties: vk!(c"vkGetPhysicalDeviceMemoryProperties"),
        create_device: vk!(c"vkCreateDevice"),
        destroy_device: vk!(c"vkDestroyDevice"),
        get_device_queue: vk!(c"vkGetDeviceQueue"),
        device_wait_idle: vk!(c"vkDeviceWaitIdle"),
        create_image_view: vk!(c"vkCreateImageView"),
        destroy_image_view: vk!(c"vkDestroyImageView"),
        create_shader_module: vk!(c"vkCreateShaderModule"),
        destroy_shader_module: vk!(c"vkDestroyShaderModule"),
        create_pipeline_layout: vk!(c"vkCreatePipelineLayout"),
        destroy_pipeline_layout: vk!(c"vkDestroyPipelineLayout"),
        create_render_pass: vk!(c"vkCreateRenderPass"),
        destroy_render_pass: vk!(c"vkDestroyRenderPass"),
        create_graphics_pipelines: vk!(c"vkCreateGraphicsPipelines"),
        destroy_pipeline: vk!(c"vkDestroyPipeline"),
        create_framebuffer: vk!(c"vkCreateFramebuffer"),
        destroy_framebuffer: vk!(c"vkDestroyFramebuffer"),
        create_buffer: vk!(c"vkCreateBuffer"),
        destroy_buffer: vk!(c"vkDestroyBuffer"),
        get_buffer_memory_requirements: vk!(c"vkGetBufferMemoryRequirements"),
        get_image_memory_requirements: vk!(c"vkGetImageMemoryRequirements"),
        allocate_memory: vk!(c"vkAllocateMemory"),
        free_memory: vk!(c"vkFreeMemory"),
        bind_buffer_memory: vk!(c"vkBindBufferMemory"),
        bind_image_memory: vk!(c"vkBindImageMemory"),
        map_memory: vk!(c"vkMapMemory"),
        create_image: vk!(c"vkCreateImage"),
        destroy_image: vk!(c"vkDestroyImage"),
        create_sampler: vk!(c"vkCreateSampler"),
        destroy_sampler: vk!(c"vkDestroySampler"),
        create_descriptor_set_layout: vk!(c"vkCreateDescriptorSetLayout"),
        destroy_descriptor_set_layout: vk!(c"vkDestroyDescriptorSetLayout"),
        create_descriptor_pool: vk!(c"vkCreateDescriptorPool"),
        destroy_descriptor_pool: vk!(c"vkDestroyDescriptorPool"),
        allocate_descriptor_sets: vk!(c"vkAllocateDescriptorSets"),
        update_descriptor_sets: vk!(c"vkUpdateDescriptorSets"),
        create_command_pool: vk!(c"vkCreateCommandPool"),
        destroy_command_pool: vk!(c"vkDestroyCommandPool"),
        allocate_command_buffers: vk!(c"vkAllocateCommandBuffers"),
        begin_command_buffer: vk!(c"vkBeginCommandBuffer"),
        end_command_buffer: vk!(c"vkEndCommandBuffer"),
        reset_command_buffer: vk!(c"vkResetCommandBuffer"),
        create_fence: vk!(c"vkCreateFence"),
            wait_for_fences: vk!(c"vkWaitForFences"),
        reset_fences: vk!(c"vkResetFences"),
            create_semaphore: vk!(c"vkCreateSemaphore"),
            queue_submit: vk!(c"vkQueueSubmit"),
        cmd_pipeline_barrier: vk!(c"vkCmdPipelineBarrier"),
        cmd_copy_buffer_to_image: vk!(c"vkCmdCopyBufferToImage"),
        cmd_copy_image_to_buffer: vk!(c"vkCmdCopyImageToBuffer"),
        cmd_copy_image: vk!(c"vkCmdCopyImage"),
        create_query_pool: vk!(c"vkCreateQueryPool"),
        destroy_query_pool: vk!(c"vkDestroyQueryPool"),
        cmd_reset_query_pool: vk!(c"vkCmdResetQueryPool"),
        cmd_write_timestamp: vk!(c"vkCmdWriteTimestamp"),
        get_query_pool_results: vk!(c"vkGetQueryPoolResults"),
        cmd_begin_render_pass: vk!(c"vkCmdBeginRenderPass"),
        cmd_end_render_pass: vk!(c"vkCmdEndRenderPass"),
        cmd_bind_pipeline: vk!(c"vkCmdBindPipeline"),
        cmd_bind_vertex_buffers: vk!(c"vkCmdBindVertexBuffers"),
        cmd_bind_descriptor_sets: vk!(c"vkCmdBindDescriptorSets"),
        cmd_push_constants: vk!(c"vkCmdPushConstants"),
        cmd_set_viewport: vk!(c"vkCmdSetViewport"),
        cmd_set_scissor: vk!(c"vkCmdSetScissor"),
        cmd_draw: vk!(c"vkCmdDraw"),
        free_descriptor_sets: vk!(c"vkFreeDescriptorSets"),
        free_command_buffers: vk!(c"vkFreeCommandBuffers"),
        reset_descriptor_pool: vk!(c"vkResetDescriptorPool"),
        queue_wait_idle: vk!(c"vkQueueWaitIdle"),
        get_format_properties: vk!(c"vkGetPhysicalDeviceFormatProperties"),
        cmd_bind_index_buffer: vk!(c"vkCmdBindIndexBuffer"),
        cmd_draw_indexed: vk!(c"vkCmdDrawIndexed"),
    })
}

fn resolve_wsi(gipa: GipaFn, instance: Instance) -> Option<WsiFns> {
    let sym = |name: &CStr| -> Option<*mut c_void> {
        let address = unsafe { gipa(instance, name.as_ptr()) };
        if address.is_null() {
            // name the hole: the ladder's step-down line alone cannot
            // tell a loader quirk from a missing extension
            eprintln!("bunny_ui vk: {} did not resolve", name.to_string_lossy());
        }
        (!address.is_null()).then_some(address)
    };
    macro_rules! vk {
        ($name:literal) => {
            unsafe { std::mem::transmute(sym($name)?) }
        };
    }
    Some(WsiFns {
        create_xcb_surface: {
            let address = unsafe { gipa(instance, c"vkCreateXcbSurfaceKHR".as_ptr()) };
            (!address.is_null()).then(|| unsafe { std::mem::transmute(address) })
        },
        create_wayland_surface: {
            let address = unsafe { gipa(instance, c"vkCreateWaylandSurfaceKHR".as_ptr()) };
            (!address.is_null()).then(|| unsafe { std::mem::transmute(address) })
        },
        create_android_surface: {
            let address = unsafe { gipa(instance, c"vkCreateAndroidSurfaceKHR".as_ptr()) };
            (!address.is_null()).then(|| unsafe { std::mem::transmute(address) })
        },
        destroy_surface: vk!(c"vkDestroySurfaceKHR"),
        surface_support: vk!(c"vkGetPhysicalDeviceSurfaceSupportKHR"),
        surface_capabilities: vk!(c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR"),
        surface_formats: vk!(c"vkGetPhysicalDeviceSurfaceFormatsKHR"),
        surface_present_modes: vk!(c"vkGetPhysicalDeviceSurfacePresentModesKHR"),
        create_swapchain: vk!(c"vkCreateSwapchainKHR"),
        destroy_swapchain: vk!(c"vkDestroySwapchainKHR"),
        get_swapchain_images: vk!(c"vkGetSwapchainImagesKHR"),
        acquire_next_image: vk!(c"vkAcquireNextImageKHR"),
        queue_present: vk!(c"vkQueuePresentKHR"),
    })
}

// MARK: - The loader (dlopen once; the tier refuses without it)

fn loader() -> Option<(GipaFn, CreateInstanceFn)> {
    static LOADED: std::sync::OnceLock<Option<(GipaFn, CreateInstanceFn)>> =
        std::sync::OnceLock::new();
    *LOADED.get_or_init(|| {
        // the desktop's soname first; Android ships the bare name
        let lib = [c"libvulkan.so.1", c"libvulkan.so"]
            .into_iter()
            .map(|name| unsafe { dlopen(name.as_ptr(), RTLD_NOW) })
            .find(|lib| !lib.is_null())?;
        let gipa = unsafe { dlsym(lib, c"vkGetInstanceProcAddr".as_ptr()) };
        if gipa.is_null() {
            return None;
        }
        let gipa: GipaFn = unsafe { std::mem::transmute(gipa) };
        // ONLY the global command resolves before an instance exists —
        // a strict loader hides everything else until one does
        let create = unsafe { gipa(std::ptr::null_mut(), c"vkCreateInstance".as_ptr()) };
        if create.is_null() {
            return None;
        }
        Some((gipa, unsafe { std::mem::transmute::<*mut c_void, CreateInstanceFn>(create) }))
    })
}

fn ok(result: VkResult) -> bool {
    result == VK_SUCCESS
}

// MARK: - The stack (instance, device, pipelines, fixed state)

/// The native window a swapchain wraps — one variant per door. The
/// shell owns the window; the tier reads it at surface creation only.
#[derive(Clone, Copy, Debug)]
pub enum SurfaceSource {
    /// An xcb window on its connection.
    Xcb { connection: *mut c_void, window: u32 },
    /// A `wl_surface` on its display.
    Wayland { display: *mut c_void, surface: *mut c_void },
    /// An `ANativeWindow`.
    Android { window: *mut c_void },
}

/// The WSI door a window stands in front of — names the instance
/// extension the door needs.
#[derive(Clone, Copy, PartialEq)]
enum Door {
    Xcb,
    Wayland,
    Android,
}

impl Door {
    fn of(source: SurfaceSource) -> Door {
        match source {
            SurfaceSource::Xcb { .. } => Door::Xcb,
            SurfaceSource::Wayland { .. } => Door::Wayland,
            SurfaceSource::Android { .. } => Door::Android,
        }
    }

    fn extension(self) -> &'static CStr {
        match self {
            Door::Xcb => c"VK_KHR_xcb_surface",
            Door::Wayland => c"VK_KHR_wayland_surface",
            Door::Android => c"VK_KHR_android_surface",
        }
    }
}

/// Which target the stack will feed — decides extensions and the
/// render pass's final layout.
#[derive(Clone, Copy, PartialEq)]
enum VkTarget {
    Window(Door),
    Offscreen,
}

struct VkStack {
    fns: VkFns,
    /// Present only when the instance enabled the surface extensions.
    wsi: Option<WsiFns>,
    /// The door the surface stands in front of; `None` offscreen.
    door: Option<Door>,
    /// The window's surface — 0 offscreen, and while detached. It dies
    /// just before the instance.
    surface: SurfaceKHR,
    /// `maxImageDimension2D`: the ceiling a shell's window keeps under.
    max_image_2d: u32,
    instance: Instance,
    physical: PhysicalDevice,
    device: Device,
    queue: Queue,
    family: u32,
    memory: PhysicalDeviceMemoryProperties,
    sampler: Sampler,
    set_layout: DescriptorSetLayout,
    /// The second set of the glass pipeline: the strokes of the frame's
    /// fused pieces, one buffer a slot.
    strokes_layout: DescriptorSetLayout,
    descriptor_pool: DescriptorPool,
    pipeline_layout: PipelineLayout,
    render_pass: RenderPass,
    rect_pipeline: Pipeline,
    sprite_pipeline: Pipeline,
    /// The feeds' pipeline: the sprite vertex over the LINEAR sampler.
    live_pipeline: Pipeline,
    /// Premultiplied pictures, texel for texel, laid `ONE,
    /// ONE_MINUS_SRC_ALPHA` — [`RunKind::Premultiplied`].
    premultiplied_pipeline: Pipeline,
    /// Pictures under an affine map — [`RunKind::Turned`].
    turned_pipeline: Pipeline,
    mask_pipeline: Pipeline,
    /// The rect shaders under the erase blend — [`RunKind::Knockout`].
    /// Built only for a target the system composites by its own alpha,
    /// and for the offscreen harness; 0 everywhere else, where a knockout
    /// run is not drawn.
    erase_pipeline: Pipeline,
    command_pool: CommandPool,
    /// The colour format the target wears — the scene a glass frame
    /// renders into must match it, or no pipeline is compatible.
    format: u32,
    /// Trilinear and clamped: the pyramid is SAMPLED, unlike the atlas,
    /// which only ever texel-fetches.
    linear_sampler: Sampler,
    /// The scene's first pass, which clears it.
    scene_first_pass: RenderPass,
    /// The scene again, to draw the panes over what they just read.
    scene_pass: RenderPass,
    /// One level of the blur pyramid.
    pyramid_pass: RenderPass,
    glass_pipeline: Pipeline,
    /// The glass pipeline is the pane's own: its fragment writes a second
    /// output and its blend takes the alpha from it, so a pane over a
    /// ground that is not solid takes the place of what it covers. True
    /// only for a target that may stand on a clear ground, on a device
    /// with `dualSrcBlend`. Everywhere else the pipeline is the one the
    /// tier always built, under the house blend.
    pane_blend: bool,
    blur_pipeline: Pipeline,
    blit_pipeline: Pipeline,
}

fn find_memory_type(
    memory: &PhysicalDeviceMemoryProperties,
    type_bits: u32,
    wanted: u32,
) -> Option<u32> {
    (0..memory.type_count).find(|&index| {
        (type_bits & (1 << index)) != 0
            && memory.types[index as usize].property_flags & wanted == wanted
    })
}

impl VkStack {
    /// `clear_ground` says the target may stand on a ground that is not
    /// solid: a window the system composites by its own alpha, or the
    /// offscreen harness. It asks for the erase pipeline, which draws
    /// the knockouts of such a target, and for the pane's own blend
    /// where the device has `dualSrcBlend`. A target without it builds
    /// the pipelines, and creates the device, the tier always did.
    fn create(
        target: VkTarget,
        source: Option<SurfaceSource>,
        clear_ground: bool,
    ) -> Option<VkStack> {
        let result = Self::build(target, source, clear_ground);
        if let Err(reason) = &result {
            eprintln!("bunny_ui vk: {reason} — stepping down the ladder");
        }
        result.ok()
    }

    fn build(
        target: VkTarget,
        source: Option<SurfaceSource>,
        clear_ground: bool,
    ) -> Result<VkStack, String> {
        let (gipa, create_instance) = loader().ok_or("no libvulkan on this system")?;
        unsafe {
            let app = ApplicationInfo {
                s_type: ST_APPLICATION_INFO,
                p_next: std::ptr::null(),
                app_name: c"bunny_ui".as_ptr(),
                app_version: 1,
                engine_name: c"bunny_ui".as_ptr(),
                engine_version: 1,
                api_version: (1 << 22) | (1 << 12), // 1.1 — the floor with WSI everywhere
            };
            let mut extensions: Vec<*const c_char> = Vec::new();
            match target {
                VkTarget::Window(door) => {
                    extensions.push(c"VK_KHR_surface".as_ptr());
                    extensions.push(door.extension().as_ptr());
                }
                VkTarget::Offscreen => {}
            }
            let create = InstanceCreateInfo {
                s_type: ST_INSTANCE_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
                app_info: &app,
                layer_count: 0,
                layers: std::ptr::null(),
                extension_count: extensions.len() as u32,
                extensions: if extensions.is_empty() {
                    std::ptr::null()
                } else {
                    extensions.as_ptr()
                },
            };
            let mut instance: Instance = std::ptr::null_mut();
            if !ok(create_instance(&create, std::ptr::null(), &mut instance)) {
                return Err("no vulkan instance (missing WSI extension?)".into());
            }
            let fns = resolve_fns(gipa, instance)
                .ok_or("a vulkan symbol is missing from this loader")?;
            let wsi = if target == VkTarget::Offscreen {
                None
            } else {
                Some(resolve_wsi(gipa, instance).ok_or("the WSI symbols are missing")?)
            };
            // the window's surface comes before the device: the render
            // pass wears the format the surface offers, and only the
            // surface can say which
            let surface = match (wsi.as_ref(), source) {
                (Some(wsi), Some(source)) => match create_surface_raw(instance, wsi, source) {
                    Ok(surface) => surface,
                    Err(reason) => {
                        (fns.destroy_instance)(instance, std::ptr::null());
                        return Err(reason);
                    }
                },
                _ => 0,
            };
            // the device pick: hardware outranks software by type score
            let mut count = 0;
            (fns.enumerate_physical_devices)(instance, &mut count, std::ptr::null_mut());
            if count == 0 {
                destroy_surface_raw(wsi.as_ref(), instance, surface);
                (fns.destroy_instance)(instance, std::ptr::null());
                return Err("no vulkan device at all".into());
            }
            let mut devices = vec![std::ptr::null_mut(); count as usize];
            (fns.enumerate_physical_devices)(instance, &mut count, devices.as_mut_ptr());
            let score_of = |device: PhysicalDevice| -> u32 {
                let mut properties = std::mem::zeroed::<PhysicalDeviceProperties>();
                (fns.get_physical_device_properties)(device, &mut properties);
                match properties.device_type {
                    2 => 4, // discrete
                    1 => 3, // integrated
                    3 => 2, // virtual
                    4 => 1, // cpu (lavapipe counts as came-up — the decision)
                    _ => 0,
                }
            };
            devices.sort_by_key(|&device| std::cmp::Reverse(score_of(device)));
            let mut picked = None;
            for &physical in &devices {
                let mut families = 0;
                (fns.get_queue_family_properties)(physical, &mut families, std::ptr::null_mut());
                let mut properties =
                    vec![std::mem::zeroed::<QueueFamilyProperties>(); families as usize];
                (fns.get_queue_family_properties)(physical, &mut families, properties.as_mut_ptr());
                let family = properties
                    .iter()
                    .position(|family| family.queue_flags & QUEUE_GRAPHICS_BIT != 0);
                if let Some(family) = family {
                    picked = Some((physical, family as u32));
                    break;
                }
            }
            let Some((physical, family)) = picked else {
                destroy_surface_raw(wsi.as_ref(), instance, surface);
                (fns.destroy_instance)(instance, std::ptr::null());
                return Err("no graphics queue on any device".into());
            };
            // the texture ceiling (`maxImageDimension2D`, the second
            // word of the limits block), and the format law: a window
            // wears the surface's first offer of the two the tier
            // speaks; an offscreen target renders RGBA8 by decree
            let max_image_2d = {
                let mut properties = std::mem::zeroed::<PhysicalDeviceProperties>();
                (fns.get_physical_device_properties)(physical, &mut properties);
                u32::from_ne_bytes([
                    properties.limits.0[4],
                    properties.limits.0[5],
                    properties.limits.0[6],
                    properties.limits.0[7],
                ])
            };
            let format = match wsi.as_ref() {
                Some(wsi) if surface != 0 => {
                    let Some(format) = pick_surface_format(wsi, physical, surface) else {
                        destroy_surface_raw(Some(wsi), instance, surface);
                        (fns.destroy_instance)(instance, std::ptr::null());
                        return Err("no B8G8R8A8_UNORM or R8G8B8A8_UNORM surface format".into());
                    };
                    format
                }
                _ => FORMAT_R8G8B8A8_UNORM,
            };
            let priority = 1.0f32;
            let queue_info = DeviceQueueCreateInfo {
                s_type: ST_DEVICE_QUEUE_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
                family,
                count: 1,
                priorities: &priority,
            };
            let device_extensions: Vec<*const c_char> = match target {
                VkTarget::Offscreen => vec![],
                _ => vec![c"VK_KHR_swapchain".as_ptr()],
            };
            // A pane over a clear ground takes a blend that reads the
            // fragment's second output, and Vulkan gives that only to a
            // device created with `dualSrcBlend`. It is asked of the
            // device, and enabled, for a target that may stand on a clear
            // ground and for no other: every other target creates its
            // device with no feature at all, as it always did. A device
            // that does not have it still shows the window, with its
            // panes under the house blend (`build_pipelines`)
            let pane_blend = clear_ground
                && fns.get_physical_device_features.is_some_and(|features_of| {
                    let mut features = PhysicalDeviceFeatures([0; 55]);
                    features_of(physical, &mut features);
                    features.0[FEATURE_DUAL_SRC_BLEND] != 0
                });
            let mut enabled = PhysicalDeviceFeatures([0; 55]);
            enabled.0[FEATURE_DUAL_SRC_BLEND] = 1;
            let device_info = DeviceCreateInfo {
                s_type: ST_DEVICE_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
                queue_count: 1,
                queues: &queue_info,
                layer_count: 0,
                layers: std::ptr::null(),
                extension_count: device_extensions.len() as u32,
                extensions: if device_extensions.is_empty() {
                    std::ptr::null()
                } else {
                    device_extensions.as_ptr()
                },
                features: if pane_blend {
                    std::ptr::from_ref(&enabled).cast()
                } else {
                    std::ptr::null()
                },
            };
            let mut device: Device = std::ptr::null_mut();
            if !ok((fns.create_device)(physical, &device_info, std::ptr::null(), &mut device)) {
                destroy_surface_raw(wsi.as_ref(), instance, surface);
                (fns.destroy_instance)(instance, std::ptr::null());
                return Err("the vulkan device refused".into());
            }
            let mut queue: Queue = std::ptr::null_mut();
            (fns.get_device_queue)(device, family, 0, &mut queue);
            let mut memory = std::mem::zeroed::<PhysicalDeviceMemoryProperties>();
            (fns.get_memory_properties)(physical, &mut memory);

            // fixed state: the nearest sampler (texelFetch never uses
            // it, completeness demands it), one sampler-set layout,
            // the shared 56-byte push range, the command pool
            let sampler_info = SamplerCreateInfo {
                s_type: ST_SAMPLER_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
                mag_filter: FILTER_NEAREST,
                min_filter: FILTER_NEAREST,
                mipmap_mode: 0,
                address_u: SAMPLER_ADDRESS_CLAMP_TO_EDGE,
                address_v: SAMPLER_ADDRESS_CLAMP_TO_EDGE,
                address_w: SAMPLER_ADDRESS_CLAMP_TO_EDGE,
                mip_lod_bias: 0.0,
                anisotropy_enable: 0,
                max_anisotropy: 1.0,
                compare_enable: 0,
                compare_op: 0,
                min_lod: 0.0,
                max_lod: 0.0,
                border_color: 0,
                unnormalized: 0,
            };
            let mut sampler: Sampler = 0;
            (fns.create_sampler)(device, &sampler_info, std::ptr::null(), &mut sampler);
            let binding = DescriptorSetLayoutBinding {
                binding: 0,
                descriptor_type: DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                count: 1,
                stages: SHADER_STAGE_FRAGMENT,
                immutable_samplers: std::ptr::null(),
            };
            let layout_info = DescriptorSetLayoutCreateInfo {
                s_type: ST_DESCRIPTOR_SET_LAYOUT_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
                binding_count: 1,
                bindings: &binding,
            };
            let mut set_layout: DescriptorSetLayout = 0;
            (fns.create_descriptor_set_layout)(
                device,
                &layout_info,
                std::ptr::null(),
                &mut set_layout,
            );
            let strokes_binding =
                DescriptorSetLayoutBinding { descriptor_type: DESCRIPTOR_TYPE_STORAGE_BUFFER, ..binding };
            let strokes_info =
                DescriptorSetLayoutCreateInfo { bindings: &strokes_binding, ..layout_info };
            let mut strokes_layout: DescriptorSetLayout = 0;
            (fns.create_descriptor_set_layout)(
                device,
                &strokes_info,
                std::ptr::null(),
                &mut strokes_layout,
            );
            // a set lives as long as its picture and is given back with it:
            // a pool that only ever handed sets out ran dry after its 64th
            // picture, however few were alive
            let pool_sizes = [
                DescriptorPoolSize {
                    descriptor_type: DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                    count: 1024,
                },
                // one a slot of the ring
                DescriptorPoolSize { descriptor_type: DESCRIPTOR_TYPE_STORAGE_BUFFER, count: 3 },
            ];
            let pool_info = DescriptorPoolCreateInfo {
                s_type: ST_DESCRIPTOR_POOL_CREATE,
                p_next: std::ptr::null(),
                flags: DESCRIPTOR_POOL_FREE_SETS,
                max_sets: 1024 + 3,
                pool_size_count: pool_sizes.len() as u32,
                pool_sizes: pool_sizes.as_ptr(),
            };
            let mut descriptor_pool: DescriptorPool = 0;
            (fns.create_descriptor_pool)(
                device,
                &pool_info,
                std::ptr::null(),
                &mut descriptor_pool,
            );
            let push_range = PushConstantRange {
                stages: SHADER_STAGE_VERTEX | SHADER_STAGE_FRAGMENT,
                offset: 0,
                size: std::mem::size_of::<Push>() as u32,
            };
            // every pipeline shares the layout, and only the glass one's
            // fragment names the second set: the others draw without it
            let set_layouts = [set_layout, strokes_layout];
            let pipeline_layout_info = PipelineLayoutCreateInfo {
                s_type: ST_PIPELINE_LAYOUT_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
                set_layout_count: set_layouts.len() as u32,
                set_layouts: set_layouts.as_ptr(),
                push_range_count: 1,
                push_ranges: &push_range,
            };
            let mut pipeline_layout: PipelineLayout = 0;
            (fns.create_pipeline_layout)(
                device,
                &pipeline_layout_info,
                std::ptr::null(),
                &mut pipeline_layout,
            );

            // the one render pass: clear to canvas, store, and end in
            // the layout the target wants back
            let final_layout = match target {
                VkTarget::Offscreen => IMAGE_LAYOUT_TRANSFER_SRC,
                VkTarget::Window(_) => IMAGE_LAYOUT_PRESENT_SRC_KHR,
            };
            let attachment = AttachmentDescription {
                flags: 0,
                format,
                samples: SAMPLE_COUNT_1,
                load_op: ATTACHMENT_LOAD_CLEAR,
                store_op: ATTACHMENT_STORE_STORE,
                stencil_load: ATTACHMENT_LOAD_DONT_CARE,
                stencil_store: 1,
                initial_layout: IMAGE_LAYOUT_UNDEFINED,
                final_layout,
            };
            let reference =
                AttachmentReference { attachment: 0, layout: IMAGE_LAYOUT_COLOR_ATTACHMENT };
            let subpass = SubpassDescription {
                flags: 0,
                bind_point: PIPELINE_BIND_POINT_GRAPHICS,
                input_count: 0,
                inputs: std::ptr::null(),
                color_count: 1,
                colors: &reference,
                resolves: std::ptr::null(),
                depth: std::ptr::null(),
                preserve_count: 0,
                preserves: std::ptr::null(),
            };
            // every pass orders itself against its neighbours: with none,
            // the target's first write could run before the acquire's wait
            // and a copy out could read before the last draw landed
            let dependencies = pass_dependencies();
            let pass_info = RenderPassCreateInfo {
                s_type: ST_RENDER_PASS_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
                attachment_count: 1,
                attachments: &attachment,
                subpass_count: 1,
                subpasses: &subpass,
                dependency_count: dependencies.len() as u32,
                dependencies: dependencies.as_ptr().cast(),
            };
            let mut render_pass: RenderPass = 0;
            (fns.create_render_pass)(device, &pass_info, std::ptr::null(), &mut render_pass);

            // Liquid glass needs two passes of its own. A pane READS the
            // scene, and no pass samples the attachment it draws into,
            // so a frame with glass renders into a scene image, blurs
            // it, draws the panes over it, and copies the result onto
            // the target at the end.
            //
            // The scene pass LOADS instead of clearing and ends
            // shader-readable, which is exactly the pair of transitions
            // the blur then the panes need — the driver does both, and
            // no barrier of ours is involved.
            let scene_attachment = AttachmentDescription {
                flags: 0,
                format,
                samples: SAMPLE_COUNT_1,
                load_op: ATTACHMENT_LOAD_LOAD,
                store_op: ATTACHMENT_STORE_STORE,
                stencil_load: ATTACHMENT_LOAD_DONT_CARE,
                stencil_store: 1,
                initial_layout: IMAGE_LAYOUT_SHADER_READ_ONLY,
                final_layout: IMAGE_LAYOUT_SHADER_READ_ONLY,
            };
            let scene_info = RenderPassCreateInfo {
                attachments: &scene_attachment,
                ..pass_info
            };
            let mut scene_pass: RenderPass = 0;
            (fns.create_render_pass)(device, &scene_info, std::ptr::null(), &mut scene_pass);
            // the scene's FIRST pass, which clears: the image arrives
            // with nothing in it and leaves shader-readable
            let scene_first_attachment = AttachmentDescription {
                load_op: ATTACHMENT_LOAD_CLEAR,
                initial_layout: IMAGE_LAYOUT_UNDEFINED,
                ..scene_attachment
            };
            let scene_first_info = RenderPassCreateInfo {
                attachments: &scene_first_attachment,
                ..pass_info
            };
            let mut scene_first_pass: RenderPass = 0;
            (fns.create_render_pass)(
                device,
                &scene_first_info,
                std::ptr::null(),
                &mut scene_first_pass,
            );
            // one level of the pyramid: the pass covers its whole
            // destination, so there is nothing to load and nothing to
            // clear
            let pyramid_attachment = AttachmentDescription {
                flags: 0,
                format: FORMAT_R8G8B8A8_SRGB,
                samples: SAMPLE_COUNT_1,
                load_op: ATTACHMENT_LOAD_DONT_CARE,
                store_op: ATTACHMENT_STORE_STORE,
                stencil_load: ATTACHMENT_LOAD_DONT_CARE,
                stencil_store: 1,
                initial_layout: IMAGE_LAYOUT_UNDEFINED,
                final_layout: IMAGE_LAYOUT_SHADER_READ_ONLY,
            };
            let pyramid_info = RenderPassCreateInfo {
                attachments: &pyramid_attachment,
                ..pass_info
            };
            let mut pyramid_pass: RenderPass = 0;
            (fns.create_render_pass)(device, &pyramid_info, std::ptr::null(), &mut pyramid_pass);
            let linear_info = SamplerCreateInfo {
                mag_filter: FILTER_LINEAR,
                min_filter: FILTER_LINEAR,
                mipmap_mode: SAMPLER_MIPMAP_MODE_LINEAR,
                max_lod: (GLASS_MAX_LEVEL + 1) as f32,
                ..sampler_info
            };
            let mut linear_sampler: Sampler = 0;
            (fns.create_sampler)(device, &linear_info, std::ptr::null(), &mut linear_sampler);
            let mut command_pool: CommandPool = 0;
            let pool_info = CommandPoolCreateInfo {
                s_type: ST_COMMAND_POOL_CREATE,
                p_next: std::ptr::null(),
                flags: COMMAND_POOL_CREATE_RESET_BUFFER,
                family,
            };
            (fns.create_command_pool)(device, &pool_info, std::ptr::null(), &mut command_pool);
            if sampler == 0
                || set_layout == 0
                || strokes_layout == 0
                || descriptor_pool == 0
                || pipeline_layout == 0
                || render_pass == 0
                || command_pool == 0
            {
                (fns.destroy_device)(device, std::ptr::null());
                destroy_surface_raw(wsi.as_ref(), instance, surface);
                (fns.destroy_instance)(instance, std::ptr::null());
                return Err("a vulkan object refused to build".into());
            }
            let mut stack = VkStack {
                fns,
                wsi,
                door: match target {
                    VkTarget::Window(door) => Some(door),
                    VkTarget::Offscreen => None,
                },
                surface,
                max_image_2d,
                instance,
                physical,
                device,
                queue,
                family,
                memory,
                sampler,
                set_layout,
                strokes_layout,
                descriptor_pool,
                pipeline_layout,
                render_pass,
                rect_pipeline: 0,
                sprite_pipeline: 0,
                live_pipeline: 0,
                premultiplied_pipeline: 0,
                turned_pipeline: 0,
                mask_pipeline: 0,
                erase_pipeline: 0,
                command_pool,
                format,
                linear_sampler,
                scene_first_pass,
                scene_pass,
                pyramid_pass,
                glass_pipeline: 0,
                pane_blend,
                blur_pipeline: 0,
                blit_pipeline: 0,
            };
            stack.build_pipelines(clear_ground)?;
            Ok(stack)
        }
    }

    fn shader(&self, spv: &[u8]) -> Result<ShaderModule, String> {
        // SPIR-V is words; the committed blobs are word-aligned by
        // construction, and the copy below re-aligns defensively
        let words: Vec<u32> = spv
            .chunks_exact(4)
            .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect();
        let info = ShaderModuleCreateInfo {
            s_type: ST_SHADER_MODULE_CREATE,
            p_next: std::ptr::null(),
            flags: 0,
            code_size: words.len() * 4,
            code: words.as_ptr(),
        };
        let mut module: ShaderModule = 0;
        unsafe {
            if !ok((self.fns.create_shader_module)(
                self.device,
                &info,
                std::ptr::null(),
                &mut module,
            )) {
                return Err("a committed shader module refused".into());
            }
        }
        Ok(module)
    }

    /// One pipeline: the given stages, instance-rate vertex layout,
    /// dynamic viewport/scissor, and the blend the pass wants.
    #[allow(clippy::too_many_arguments)]
    fn pipeline(
        &self,
        vert: ShaderModule,
        frag: ShaderModule,
        bindings: &[VertexInputBinding],
        attributes: &[VertexInputAttribute],
        blend: ColorBlendAttachment,
        pass: RenderPass,
    ) -> Result<Pipeline, String> {
        let stages = [
            PipelineShaderStage {
                s_type: ST_PIPELINE_SHADER_STAGE,
                p_next: std::ptr::null(),
                flags: 0,
                stage: SHADER_STAGE_VERTEX,
                module: vert,
                name: c"main".as_ptr(),
                specialization: std::ptr::null(),
            },
            PipelineShaderStage {
                s_type: ST_PIPELINE_SHADER_STAGE,
                p_next: std::ptr::null(),
                flags: 0,
                stage: SHADER_STAGE_FRAGMENT,
                module: frag,
                name: c"main".as_ptr(),
                specialization: std::ptr::null(),
            },
        ];
        let vertex_input = PipelineVertexInput {
            s_type: ST_PIPELINE_VERTEX_INPUT,
            p_next: std::ptr::null(),
            flags: 0,
            binding_count: bindings.len() as u32,
            bindings: if bindings.is_empty() { std::ptr::null() } else { bindings.as_ptr() },
            attribute_count: attributes.len() as u32,
            attributes: if attributes.is_empty() {
                std::ptr::null()
            } else {
                attributes.as_ptr()
            },
        };
        let assembly = PipelineInputAssembly {
            s_type: ST_PIPELINE_INPUT_ASSEMBLY,
            p_next: std::ptr::null(),
            flags: 0,
            topology: PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
            primitive_restart: 0,
        };
        let viewport = PipelineViewportState {
            s_type: ST_PIPELINE_VIEWPORT,
            p_next: std::ptr::null(),
            flags: 0,
            viewport_count: 1,
            viewports: std::ptr::null(),
            scissor_count: 1,
            scissors: std::ptr::null(),
        };
        let rasterization = PipelineRasterization {
            s_type: ST_PIPELINE_RASTERIZATION,
            p_next: std::ptr::null(),
            flags: 0,
            depth_clamp: 0,
            discard: 0,
            polygon_mode: POLYGON_MODE_FILL,
            cull_mode: CULL_MODE_NONE,
            front_face: FRONT_FACE_COUNTER_CLOCKWISE,
            depth_bias: 0,
            bias_constant: 0.0,
            bias_clamp: 0.0,
            bias_slope: 0.0,
            line_width: 1.0,
        };
        let multisample = PipelineMultisample {
            s_type: ST_PIPELINE_MULTISAMPLE,
            p_next: std::ptr::null(),
            flags: 0,
            samples: SAMPLE_COUNT_1,
            sample_shading: 0,
            min_sample_shading: 0.0,
            sample_mask: std::ptr::null(),
            alpha_to_coverage: 0,
            alpha_to_one: 0,
        };
        let color_blend = PipelineColorBlend {
            s_type: ST_PIPELINE_COLOR_BLEND,
            p_next: std::ptr::null(),
            flags: 0,
            logic_op_enable: 0,
            logic_op: 0,
            attachment_count: 1,
            attachments: &blend,
            blend_constants: [0.0; 4],
        };
        let dynamic_states = [DYNAMIC_STATE_VIEWPORT, DYNAMIC_STATE_SCISSOR];
        let dynamic = PipelineDynamicState {
            s_type: ST_PIPELINE_DYNAMIC,
            p_next: std::ptr::null(),
            flags: 0,
            state_count: 2,
            states: dynamic_states.as_ptr(),
        };
        let info = GraphicsPipelineCreateInfo {
            s_type: ST_GRAPHICS_PIPELINE_CREATE,
            p_next: std::ptr::null(),
            flags: 0,
            stage_count: 2,
            stages: stages.as_ptr(),
            vertex_input: &vertex_input,
            input_assembly: &assembly,
            tessellation: std::ptr::null(),
            viewport: &viewport,
            rasterization: &rasterization,
            multisample: &multisample,
            depth_stencil: std::ptr::null(),
            color_blend: &color_blend,
            dynamic: &dynamic,
            layout: self.pipeline_layout,
            render_pass: pass,
            subpass: 0,
            base_pipeline: 0,
            base_index: -1,
        };
        let mut pipeline: Pipeline = 0;
        unsafe {
            if !ok((self.fns.create_graphics_pipelines)(
                self.device,
                0,
                1,
                &info,
                std::ptr::null(),
                &mut pipeline,
            )) {
                return Err("a pipeline refused to build".into());
            }
        }
        Ok(pipeline)
    }

    /// `erase` asks for the erase pipeline too; the glass pipeline is the
    /// pane's own where [`VkStack::pane_blend`] says so.
    fn build_pipelines(&mut self, erase: bool) -> Result<(), String> {
        // gamma-space source-over with straight alpha — the blend_px law
        let source_over = ColorBlendAttachment {
            blend_enable: 1,
            src_color: BLEND_FACTOR_SRC_ALPHA,
            dst_color: BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
            color_op: BLEND_OP_ADD,
            src_alpha: BLEND_FACTOR_ONE,
            dst_alpha: BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
            alpha_op: BLEND_OP_ADD,
            write_mask: 0xF,
        };
        // dst *= src.alpha — the premultiplied corner fade
        let multiply = ColorBlendAttachment {
            blend_enable: 1,
            src_color: BLEND_FACTOR_ZERO,
            dst_color: BLEND_FACTOR_SRC_ALPHA,
            color_op: BLEND_OP_ADD,
            src_alpha: BLEND_FACTOR_ZERO,
            dst_alpha: BLEND_FACTOR_SRC_ALPHA,
            alpha_op: BLEND_OP_ADD,
            write_mask: 0xF,
        };
        // dst *= 1 - src.alpha, colour and alpha alike — a knockout over
        // a clear ground. Nothing is painted: it is source-over with the
        // source's half dropped, the raster's `Bitmap::take`
        let erase_blend = ColorBlendAttachment {
            blend_enable: 1,
            src_color: BLEND_FACTOR_ZERO,
            dst_color: BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
            color_op: BLEND_OP_ADD,
            src_alpha: BLEND_FACTOR_ZERO,
            dst_alpha: BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
            alpha_op: BLEND_OP_ADD,
            write_mask: 0xF,
        };
        // source-over of a premultiplied output, colour and alpha alike:
        // an 8-bit target rounds it to the compositor's own bytes
        let premultiplied_over = ColorBlendAttachment { src_color: BLEND_FACTOR_ONE, ..source_over };
        let rect_vert = self.shader(RECT_VERT_SPV)?;
        let rect_frag = self.shader(RECT_FRAG_SPV)?;
        let sprite_vert = self.shader(SPRITE_VERT_SPV)?;
        let sprite_frag = self.shader(SPRITE_FRAG_SPV)?;
        let live_frag = self.shader(LIVE_FRAG_SPV)?;
        let premultiplied_frag = self.shader(SPRITE_PREMULTIPLIED_FRAG_SPV)?;
        let turned_vert = self.shader(TURNED_VERT_SPV)?;
        let turned_frag = self.shader(TURNED_FRAG_SPV)?;
        let mask_vert = self.shader(MASK_VERT_SPV)?;
        let mask_frag = self.shader(MASK_FRAG_SPV)?;
        // the RectInstance bytes as instance-rate attributes — the
        // same 64-byte lattice every tier shares
        let rect_binding = VertexInputBinding {
            binding: 0,
            stride: std::mem::size_of::<RectInstance>() as u32,
            input_rate: VERTEX_INPUT_RATE_INSTANCE,
        };
        const FORMAT_R8G8B8A8_UNORM_ATTR: u32 = 37;
        let rect_attributes = [
            VertexInputAttribute { location: 0, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 0 },
            VertexInputAttribute { location: 1, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 16 },
            VertexInputAttribute { location: 2, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 32 },
            VertexInputAttribute { location: 3, binding: 0, format: FORMAT_R8G8B8A8_UNORM_ATTR, offset: 48 },
            VertexInputAttribute { location: 4, binding: 0, format: FORMAT_R8G8B8A8_UNORM_ATTR, offset: 52 },
            VertexInputAttribute { location: 5, binding: 0, format: FORMAT_R32G32_SFLOAT, offset: 56 },
            VertexInputAttribute { location: 6, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 64 },
        ];
        let sprite_binding = VertexInputBinding {
            binding: 0,
            stride: std::mem::size_of::<SpriteInstance>() as u32,
            input_rate: VERTEX_INPUT_RATE_INSTANCE,
        };
        let sprite_attributes = [
            VertexInputAttribute { location: 0, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 0 },
            VertexInputAttribute { location: 1, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 16 },
            VertexInputAttribute { location: 2, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 32 },
        ];
        // the feeds ride the sprite's lattice, through another fragment
        let live_binding = VertexInputBinding { ..sprite_binding };
        let premultiplied_binding = VertexInputBinding { ..sprite_binding };
        // a turned picture: four vec4, the 64-byte lattice every tier shares
        let turned_binding = VertexInputBinding {
            binding: 0,
            stride: std::mem::size_of::<TurnedInstance>() as u32,
            input_rate: VERTEX_INPUT_RATE_INSTANCE,
        };
        let turned_attributes = [0u32, 1, 2, 3].map(|location| VertexInputAttribute {
            location,
            binding: 0,
            format: FORMAT_R32G32B32A32_SFLOAT,
            offset: location * 16,
        });
        // and a knockout rides the rect's, under another blend
        let erase_binding = VertexInputBinding { ..rect_binding };
        // a pane's instance: seven vec4 and two normalized ubyte4, the
        // 128-byte lattice every tier shares
        let glass_binding = VertexInputBinding {
            binding: 0,
            stride: std::mem::size_of::<GlassInstance>() as u32,
            input_rate: VERTEX_INPUT_RATE_INSTANCE,
        };
        let glass_attributes = [
            VertexInputAttribute { location: 0, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 0 },
            VertexInputAttribute { location: 1, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 16 },
            VertexInputAttribute { location: 2, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 32 },
            VertexInputAttribute { location: 3, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 48 },
            VertexInputAttribute { location: 4, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 64 },
            VertexInputAttribute { location: 5, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 80 },
            VertexInputAttribute { location: 6, binding: 0, format: FORMAT_R8G8B8A8_UNORM_ATTR, offset: 96 },
            VertexInputAttribute { location: 7, binding: 0, format: FORMAT_R8G8B8A8_UNORM_ATTR, offset: 100 },
            VertexInputAttribute { location: 8, binding: 0, format: FORMAT_R32G32_SFLOAT, offset: 104 },
            VertexInputAttribute { location: 9, binding: 0, format: FORMAT_R32G32B32A32_SFLOAT, offset: 112 },
        ];
        // a pass that covers its whole destination has nothing to blend
        // with: the blur and the blit REPLACE what they write
        let replace = ColorBlendAttachment { blend_enable: 0, ..source_over };
        // A pane takes the PLACE of what it covers. The scene it reads
        // may not be solid, on a target the system composites by its own
        // alpha, and the pixel it answers is then premultiplied with an
        // alpha of its own: the colour lands by the coverage in the first
        // output's alpha, and the alpha that lands is the second
        // output's, the raster's `Bitmap::set_replaced`:
        // rgb = s·t + d·(1−t); a = sa·t + da·(1−t). Over a solid scene
        // the second alpha is 1 and this is source-over.
        //
        // It stands only where `pane_blend` does. A translucent window on
        // a device with no `dualSrcBlend` keeps the fragment with one
        // output and the house blend: its panes are laid OVER a clear
        // ground, an approximate picture that adds the pane's alpha to
        // the ground's a second time. The window is shown that way
        // instead of being refused. An opaque window, and every window
        // of the Android shell, builds that same pipeline because it
        // always did, and over its solid scene the two are one picture.
        let pane = ColorBlendAttachment { src_alpha: BLEND_FACTOR_SRC1_ALPHA, ..source_over };
        let glass_vert = self.shader(GLASS_VERT_SPV)?;
        let (glass_frag, glass_blend) = if self.pane_blend {
            (self.shader(GLASS_PANE_FRAG_SPV)?, pane)
        } else {
            (self.shader(GLASS_FRAG_SPV)?, source_over)
        };
        let full_vert = self.shader(FULL_VERT_SPV)?;
        let blur_frag = self.shader(BLUR_FRAG_SPV)?;
        let blit_frag = self.shader(BLIT_FRAG_SPV)?;
        self.rect_pipeline = self.pipeline(
            rect_vert,
            rect_frag,
            &[rect_binding],
            &rect_attributes,
            source_over,
            self.render_pass,
        )?;
        self.sprite_pipeline = self.pipeline(
            sprite_vert,
            sprite_frag,
            &[sprite_binding],
            &sprite_attributes,
            source_over,
            self.render_pass,
        )?;
        self.live_pipeline = self.pipeline(
            sprite_vert,
            live_frag,
            &[live_binding],
            &sprite_attributes,
            source_over,
            self.render_pass,
        )?;
        self.premultiplied_pipeline = self.pipeline(
            sprite_vert,
            premultiplied_frag,
            &[premultiplied_binding],
            &sprite_attributes,
            premultiplied_over,
            self.render_pass,
        )?;
        self.turned_pipeline = self.pipeline(
            turned_vert,
            turned_frag,
            &[turned_binding],
            &turned_attributes,
            source_over,
            self.render_pass,
        )?;
        self.mask_pipeline =
            self.pipeline(mask_vert, mask_frag, &[], &[], multiply, self.render_pass)?;
        // the same shaders and the same lattice as the rects: only the
        // blend differs, so no shader is compiled for it. An opaque
        // window never draws a knockout run and never builds this
        if erase {
            self.erase_pipeline = self.pipeline(
                rect_vert,
                rect_frag,
                &[erase_binding],
                &rect_attributes,
                erase_blend,
                self.render_pass,
            )?;
        }
        // the scene passes carry the SAME format as the target, so
        // every pipeline built against one is compatible with all of
        // them — only the pyramid, in its own format, needs its own
        self.glass_pipeline = self.pipeline(
            glass_vert,
            glass_frag,
            &[glass_binding],
            &glass_attributes,
            glass_blend,
            self.scene_pass,
        )?;
        self.blur_pipeline =
            self.pipeline(full_vert, blur_frag, &[], &[], replace, self.pyramid_pass)?;
        self.blit_pipeline =
            self.pipeline(full_vert, blit_frag, &[], &[], replace, self.render_pass)?;
        unsafe {
            for module in [
                rect_vert,
                rect_frag,
                sprite_vert,
                sprite_frag,
                live_frag,
                turned_vert,
                turned_frag,
                mask_vert,
                mask_frag,
                glass_vert,
                glass_frag,
                full_vert,
                blur_frag,
                blit_frag,
            ] {
                (self.fns.destroy_shader_module)(self.device, module, std::ptr::null());
            }
        }
        Ok(())
    }

    /// A buffer bound to fresh memory; host-visible ones come back
    /// persistently mapped.
    fn buffer(
        &self,
        size: u64,
        usage: u32,
        properties: u32,
    ) -> Option<(BufferHandle, DeviceMemory, *mut u8)> {
        unsafe {
            let info = BufferCreateInfo {
                s_type: ST_BUFFER_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
                size,
                usage,
                sharing: SHARING_MODE_EXCLUSIVE,
                family_count: 0,
                families: std::ptr::null(),
            };
            let mut buffer: BufferHandle = 0;
            if !ok((self.fns.create_buffer)(self.device, &info, std::ptr::null(), &mut buffer)) {
                return None;
            }
            let mut requirements = std::mem::zeroed::<MemoryRequirements>();
            (self.fns.get_buffer_memory_requirements)(self.device, buffer, &mut requirements);
            let memory_type =
                find_memory_type(&self.memory, requirements.memory_type_bits, properties)?;
            let allocate = MemoryAllocateInfo {
                s_type: ST_MEMORY_ALLOCATE,
                p_next: std::ptr::null(),
                size: requirements.size,
                memory_type,
            };
            let mut memory: DeviceMemory = 0;
            if !ok((self.fns.allocate_memory)(
                self.device,
                &allocate,
                std::ptr::null(),
                &mut memory,
            )) {
                (self.fns.destroy_buffer)(self.device, buffer, std::ptr::null());
                return None;
            }
            (self.fns.bind_buffer_memory)(self.device, buffer, memory, 0);
            let mut mapped: *mut c_void = std::ptr::null_mut();
            if properties & MEMORY_PROPERTY_HOST_VISIBLE != 0 {
                (self.fns.map_memory)(self.device, memory, 0, u64::MAX, 0, &mut mapped);
            }
            Some((buffer, memory, mapped as *mut u8))
        }
    }

    /// A sampled+transfer image bound to device-local memory, with its
    /// view and its descriptor set already written — through `sampler`:
    /// the nearest one for the atlas and the dedicated pictures, the
    /// linear one for a feed the shader scales.
    fn texture(
        &self,
        width: u32,
        height: u32,
        sampler: Sampler,
    ) -> Option<(ImageHandle, DeviceMemory, ImageView, DescriptorSet)> {
        unsafe {
            let info = ImageCreateInfo {
                s_type: ST_IMAGE_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
                image_type: IMAGE_TYPE_2D,
                format: FORMAT_R8G8B8A8_UNORM,
                extent: [width, height, 1],
                mip_levels: 1,
                array_layers: 1,
                samples: SAMPLE_COUNT_1,
                tiling: IMAGE_TILING_OPTIMAL,
                usage: IMAGE_USAGE_TRANSFER_DST | IMAGE_USAGE_SAMPLED,
                sharing: SHARING_MODE_EXCLUSIVE,
                family_count: 0,
                families: std::ptr::null(),
                initial_layout: IMAGE_LAYOUT_UNDEFINED,
            };
            let mut image: ImageHandle = 0;
            if !ok((self.fns.create_image)(self.device, &info, std::ptr::null(), &mut image)) {
                return None;
            }
            let mut requirements = std::mem::zeroed::<MemoryRequirements>();
            (self.fns.get_image_memory_requirements)(self.device, image, &mut requirements);
            let memory_type = find_memory_type(
                &self.memory,
                requirements.memory_type_bits,
                MEMORY_PROPERTY_DEVICE_LOCAL,
            )
            .or_else(|| find_memory_type(&self.memory, requirements.memory_type_bits, 0))?;
            let allocate = MemoryAllocateInfo {
                s_type: ST_MEMORY_ALLOCATE,
                p_next: std::ptr::null(),
                size: requirements.size,
                memory_type,
            };
            let mut memory: DeviceMemory = 0;
            if !ok((self.fns.allocate_memory)(
                self.device,
                &allocate,
                std::ptr::null(),
                &mut memory,
            )) {
                (self.fns.destroy_image)(self.device, image, std::ptr::null());
                return None;
            }
            (self.fns.bind_image_memory)(self.device, image, memory, 0);
            let view = self.view_of(image, FORMAT_R8G8B8A8_UNORM)?;
            let allocate = DescriptorSetAllocateInfo {
                s_type: ST_DESCRIPTOR_SET_ALLOCATE,
                p_next: std::ptr::null(),
                pool: self.descriptor_pool,
                count: 1,
                layouts: &self.set_layout,
            };
            let mut set: DescriptorSet = 0;
            if !ok((self.fns.allocate_descriptor_sets)(self.device, &allocate, &mut set)) {
                return None;
            }
            let image_info = DescriptorImageInfo {
                sampler,
                image_view: view,
                layout: IMAGE_LAYOUT_SHADER_READ_ONLY,
            };
            let write = WriteDescriptorSet {
                s_type: ST_WRITE_DESCRIPTOR_SET,
                p_next: std::ptr::null(),
                set,
                binding: 0,
                array_element: 0,
                count: 1,
                descriptor_type: DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                image_info: &image_info,
                buffer_info: std::ptr::null(),
                texel_view: std::ptr::null(),
            };
            (self.fns.update_descriptor_sets)(self.device, 1, &write, 0, std::ptr::null());
            Some((image, memory, view, set))
        }
    }

    fn view_of(&self, image: ImageHandle, format: u32) -> Option<ImageView> {
        let info = ImageViewCreateInfo {
            s_type: ST_IMAGE_VIEW_CREATE,
            p_next: std::ptr::null(),
            flags: 0,
            image,
            view_type: IMAGE_VIEW_TYPE_2D,
            format,
            components: [0; 4],
            aspect: IMAGE_ASPECT_COLOR,
            base_mip: 0,
            mip_count: 1,
            base_layer: 0,
            layer_count: 1,
        };
        let mut view: ImageView = 0;
        unsafe {
            ok((self.fns.create_image_view)(self.device, &info, std::ptr::null(), &mut view))
                .then_some(view)
        }
    }
}

impl VkStack {
    /// Gives one of the 2D pool's sets back, with the picture it read.
    fn free_set(&self, set: DescriptorSet) {
        if set != 0 {
            unsafe { (self.fns.free_descriptor_sets)(self.device, self.descriptor_pool, 1, &set) };
        }
    }
}

impl Drop for VkStack {
    fn drop(&mut self) {
        // the callers drained the queue before letting go; objects the
        // frames minted (images, buffers) died with their owners
        unsafe {
            (self.fns.device_wait_idle)(self.device);
            for pipeline in [
                self.rect_pipeline,
                self.sprite_pipeline,
                self.live_pipeline,
                self.premultiplied_pipeline,
                self.turned_pipeline,
                self.mask_pipeline,
                // 0 where it was never built, which the destroy ignores
                self.erase_pipeline,
                self.glass_pipeline,
                self.blur_pipeline,
                self.blit_pipeline,
            ] {
                (self.fns.destroy_pipeline)(self.device, pipeline, std::ptr::null());
            }
            (self.fns.destroy_command_pool)(self.device, self.command_pool, std::ptr::null());
            for pass in [self.render_pass, self.scene_first_pass, self.scene_pass, self.pyramid_pass] {
                (self.fns.destroy_render_pass)(self.device, pass, std::ptr::null());
            }
            (self.fns.destroy_sampler)(self.device, self.linear_sampler, std::ptr::null());
            (self.fns.destroy_pipeline_layout)(
                self.device,
                self.pipeline_layout,
                std::ptr::null(),
            );
            (self.fns.destroy_descriptor_pool)(
                self.device,
                self.descriptor_pool,
                std::ptr::null(),
            );
            for layout in [self.set_layout, self.strokes_layout] {
                (self.fns.destroy_descriptor_set_layout)(self.device, layout, std::ptr::null());
            }
            (self.fns.destroy_sampler)(self.device, self.sampler, std::ptr::null());
            (self.fns.destroy_device)(self.device, std::ptr::null());
            destroy_surface_raw(self.wsi.as_ref(), self.instance, self.surface);
            (self.fns.destroy_instance)(self.instance, std::ptr::null());
        }
    }
}


// MARK: - The glass targets (the scene, and the pyramid it blurs into)

/// What a frame with glass renders into.
///
/// No pass samples the attachment it draws into, so the scene goes to
/// an image of its own and is copied onto the real target at the end.
/// Ping and pong are two images on purpose: no blur pass ever reads the
/// one it writes.
///
/// Every level of the pyramid needs a view and a framebuffer of its
/// own to be RENDERED into, and one view over all of them to be
/// SAMPLED — the fragment picks its level with an explicit lod.
struct VkGlass {
    scene: ImageHandle,
    scene_memory: DeviceMemory,
    scene_view: ImageView,
    scene_set: DescriptorSet,
    scene_framebuffer: Framebuffer,
    ping: PyramidImage,
    pong: PyramidImage,
    extent: (u32, u32),
}

struct PyramidImage {
    image: ImageHandle,
    memory: DeviceMemory,
    /// All four levels, for sampling.
    view: ImageView,
    set: DescriptorSet,
    /// One view and one framebuffer per level, for rendering.
    levels: [ImageView; (GLASS_MAX_LEVEL + 1) as usize],
    framebuffers: [Framebuffer; (GLASS_MAX_LEVEL + 1) as usize],
}

impl VkStack {
    /// An image that is both drawn into and sampled, with its memory,
    /// its full view and the descriptor set that reads it.
    fn attachment_image(
        &self,
        width: u32,
        height: u32,
        format: u32,
        mips: u32,
    ) -> Option<(ImageHandle, DeviceMemory, ImageView, DescriptorSet)> {
        unsafe {
            let info = ImageCreateInfo {
                s_type: ST_IMAGE_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
                image_type: IMAGE_TYPE_2D,
                format,
                extent: [width, height, 1],
                mip_levels: mips,
                array_layers: 1,
                samples: SAMPLE_COUNT_1,
                tiling: IMAGE_TILING_OPTIMAL,
                usage: IMAGE_USAGE_COLOR_ATTACHMENT | IMAGE_USAGE_SAMPLED,
                sharing: SHARING_MODE_EXCLUSIVE,
                family_count: 0,
                families: std::ptr::null(),
                initial_layout: IMAGE_LAYOUT_UNDEFINED,
            };
            let mut image: ImageHandle = 0;
            if !ok((self.fns.create_image)(self.device, &info, std::ptr::null(), &mut image)) {
                return None;
            }
            let mut requirements = std::mem::zeroed::<MemoryRequirements>();
            (self.fns.get_image_memory_requirements)(self.device, image, &mut requirements);
            let memory_type = find_memory_type(
                &self.memory,
                requirements.memory_type_bits,
                MEMORY_PROPERTY_DEVICE_LOCAL,
            )
            .or_else(|| find_memory_type(&self.memory, requirements.memory_type_bits, 0))?;
            let allocate = MemoryAllocateInfo {
                s_type: ST_MEMORY_ALLOCATE,
                p_next: std::ptr::null(),
                size: requirements.size,
                memory_type,
            };
            let mut memory: DeviceMemory = 0;
            if !ok((self.fns.allocate_memory)(
                self.device,
                &allocate,
                std::ptr::null(),
                &mut memory,
            )) {
                (self.fns.destroy_image)(self.device, image, std::ptr::null());
                return None;
            }
            (self.fns.bind_image_memory)(self.device, image, memory, 0);
            let view = self.level_view(image, format, 0, mips)?;
            let set = self.sampled_set(view, self.linear_sampler)?;
            Some((image, memory, view, set))
        }
    }

    /// A view over one slice of an image's mip chain.
    fn level_view(
        &self,
        image: ImageHandle,
        format: u32,
        base: u32,
        count: u32,
    ) -> Option<ImageView> {
        let info = ImageViewCreateInfo {
            s_type: ST_IMAGE_VIEW_CREATE,
            p_next: std::ptr::null(),
            flags: 0,
            image,
            view_type: IMAGE_VIEW_TYPE_2D,
            format,
            components: [0; 4],
            aspect: IMAGE_ASPECT_COLOR,
            base_mip: base,
            mip_count: count,
            base_layer: 0,
            layer_count: 1,
        };
        let mut view: ImageView = 0;
        unsafe {
            ok((self.fns.create_image_view)(self.device, &info, std::ptr::null(), &mut view))
                .then_some(view)
        }
    }

    /// A descriptor set that reads one view through one sampler.
    fn sampled_set(&self, view: ImageView, sampler: Sampler) -> Option<DescriptorSet> {
        unsafe {
            let allocate = DescriptorSetAllocateInfo {
                s_type: ST_DESCRIPTOR_SET_ALLOCATE,
                p_next: std::ptr::null(),
                pool: self.descriptor_pool,
                count: 1,
                layouts: &self.set_layout,
            };
            let mut set: DescriptorSet = 0;
            if !ok((self.fns.allocate_descriptor_sets)(self.device, &allocate, &mut set)) {
                return None;
            }
            let image_info = DescriptorImageInfo {
                sampler,
                image_view: view,
                layout: IMAGE_LAYOUT_SHADER_READ_ONLY,
            };
            let write = WriteDescriptorSet {
                s_type: ST_WRITE_DESCRIPTOR_SET,
                p_next: std::ptr::null(),
                set,
                binding: 0,
                array_element: 0,
                count: 1,
                descriptor_type: DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                image_info: &image_info,
                buffer_info: std::ptr::null(),
                texel_view: std::ptr::null(),
            };
            (self.fns.update_descriptor_sets)(self.device, 1, &write, 0, std::ptr::null());
            Some(set)
        }
    }

    fn framebuffer_of(
        &self,
        pass: RenderPass,
        view: ImageView,
        width: u32,
        height: u32,
    ) -> Option<Framebuffer> {
        let info = FramebufferCreateInfo {
            s_type: ST_FRAMEBUFFER_CREATE,
            p_next: std::ptr::null(),
            flags: 0,
            render_pass: pass,
            attachment_count: 1,
            attachments: &view,
            width,
            height,
            layers: 1,
        };
        let mut framebuffer: Framebuffer = 0;
        unsafe {
            ok((self.fns.create_framebuffer)(
                self.device,
                &info,
                std::ptr::null(),
                &mut framebuffer,
            ))
            .then_some(framebuffer)
        }
    }

    fn pyramid_image(&self, width: u32, height: u32) -> Option<PyramidImage> {
        let mips = GLASS_MAX_LEVEL + 1;
        let (image, memory, view, set) =
            self.attachment_image(width, height, FORMAT_R8G8B8A8_SRGB, mips)?;
        let mut levels = [0 as ImageView; (GLASS_MAX_LEVEL + 1) as usize];
        let mut framebuffers = [0 as Framebuffer; (GLASS_MAX_LEVEL + 1) as usize];
        for level in 0..mips {
            let index = level as usize;
            levels[index] = self.level_view(image, FORMAT_R8G8B8A8_SRGB, level, 1)?;
            framebuffers[index] = self.framebuffer_of(
                self.pyramid_pass,
                levels[index],
                (width >> level).max(1),
                (height >> level).max(1),
            )?;
        }
        Some(PyramidImage { image, memory, view, set, levels, framebuffers })
    }

    /// The scene and its pyramid, at the target's size. `None` when any
    /// object refuses — a frame then paints without its panes instead
    /// of failing to present.
    fn glass_targets(&self, extent: (u32, u32)) -> Option<VkGlass> {
        if extent.0 == 0 || extent.1 == 0 {
            return None;
        }
        let half = (extent.0.div_ceil(2).max(1), extent.1.div_ceil(2).max(1));
        let (scene, scene_memory, scene_view, scene_set) =
            self.attachment_image(extent.0, extent.1, self.format, 1)?;
        let scene_framebuffer =
            self.framebuffer_of(self.scene_pass, scene_view, extent.0, extent.1)?;
        let ping = self.pyramid_image(half.0, half.1)?;
        let pong = self.pyramid_image(half.0, half.1)?;
        Some(VkGlass {
            scene,
            scene_memory,
            scene_view,
            scene_set,
            scene_framebuffer,
            ping,
            pong,
            extent,
        })
    }

    fn release_glass(&self, glass: &VkGlass) {
        for set in [glass.scene_set, glass.ping.set, glass.pong.set] {
            self.free_set(set);
        }
        unsafe {
            (self.fns.destroy_framebuffer)(self.device, glass.scene_framebuffer, std::ptr::null());
            (self.fns.destroy_image_view)(self.device, glass.scene_view, std::ptr::null());
            (self.fns.destroy_image)(self.device, glass.scene, std::ptr::null());
            (self.fns.free_memory)(self.device, glass.scene_memory, std::ptr::null());
            for pyramid in [&glass.ping, &glass.pong] {
                for index in 0..=(GLASS_MAX_LEVEL as usize) {
                    (self.fns.destroy_framebuffer)(
                        self.device,
                        pyramid.framebuffers[index],
                        std::ptr::null(),
                    );
                    (self.fns.destroy_image_view)(
                        self.device,
                        pyramid.levels[index],
                        std::ptr::null(),
                    );
                }
                (self.fns.destroy_image_view)(self.device, pyramid.view, std::ptr::null());
                (self.fns.destroy_image)(self.device, pyramid.image, std::ptr::null());
                (self.fns.free_memory)(self.device, pyramid.memory, std::ptr::null());
            }
        }
    }
}

// MARK: - The vulkan ground (staging arena + pending copies)

/// One texture the ground minted: image, memory, view, its descriptor
/// set, and whether the frame recorder has already taken it out of
/// UNDEFINED (the append-only invariant makes later transitions the
/// READ→DST→READ round trip).
struct GroundTexture {
    image: ImageHandle,
    memory: DeviceMemory,
    view: ImageView,
    set: DescriptorSet,
    initialized: bool,
}

/// One tile copy waiting for the frame's command buffer.
struct PendingCopy {
    target: u64,
    region: BufferImageCopy,
}

/// The per-frame upload arena and the texture table. Handles are
/// indices into `textures` (+1 so 0 stays "none"); the shared atlas
/// rides slot `shared`.
struct VkGround {
    textures: HashMap<u64, GroundTexture>,
    next_id: u64,
    shared: Option<u64>,
    /// The staging arena of the ACTIVE slot (bound per present).
    staging_base: *mut u8,
    staging_capacity: usize,
    staging_cursor: usize,
    pending: Vec<PendingCopy>,
    /// Uploads that arrived while staging had no room — the frame
    /// grows the arena and retries (an AtlasFull twin at this level).
    overflow: bool,
}

impl VkGround {
    fn new() -> VkGround {
        VkGround {
            textures: HashMap::new(),
            next_id: 1,
            shared: None,
            staging_base: std::ptr::null_mut(),
            staging_capacity: 0,
            staging_cursor: 0,
            pending: Vec::new(),
            overflow: false,
        }
    }

    fn bind_staging(&mut self, base: *mut u8, capacity: usize) {
        self.staging_base = base;
        self.staging_capacity = capacity;
        self.staging_cursor = 0;
        self.pending.clear();
        self.overflow = false;
    }

    /// Copies `h` rows of `w` pixels (source pitch in pixels) into the
    /// arena tightly and queues the image copy.
    fn stage(&mut self, target: u64, x: u32, y: u32, w: u32, h: u32, bytes: *const u8, pitch_px: u32) {
        let len = (w * h * 4) as usize;
        if self.staging_cursor + len > self.staging_capacity {
            self.overflow = true;
            return;
        }
        let offset = self.staging_cursor;
        unsafe {
            for row in 0..h as usize {
                std::ptr::copy_nonoverlapping(
                    bytes.add(row * pitch_px as usize * 4),
                    self.staging_base.add(offset + row * w as usize * 4),
                    w as usize * 4,
                );
            }
        }
        self.staging_cursor += len;
        self.pending.push(PendingCopy {
            target,
            region: BufferImageCopy {
                buffer_offset: offset as u64,
                buffer_row_length: 0, // tightly packed
                buffer_image_height: 0,
                aspect: IMAGE_ASPECT_COLOR,
                mip: 0,
                base_layer: 0,
                layer_count: 1,
                image_offset: [x as i32, y as i32, 0],
                image_extent: [w, h, 1],
            },
        });
    }
}

/// The ground seam a walk sees, bound to one stack + one VkGround.
struct VkGroundView<'a> {
    stack: &'a VkStack,
    ground: &'a mut VkGround,
    /// The world pass, opened the first time a box paints a world.
    #[cfg(feature = "3d")]
    world: world::VkWorldDoor<'a>,
}

impl AtlasGround for VkGroundView<'_> {
    fn ensure_shared(&mut self, size: u32) -> bool {
        if self.ground.shared.is_some() {
            return true;
        }
        let Some((image, memory, view, set)) = self.stack.texture(size, size, self.stack.sampler)
        else {
            return false;
        };
        let id = self.ground.next_id;
        self.ground.next_id += 1;
        self.ground.textures.insert(
            id,
            GroundTexture { image, memory, view, set, initialized: false },
        );
        self.ground.shared = Some(id);
        true
    }

    fn upload_shared(&mut self, x: u32, y: u32, w: u32, h: u32, bytes: &[u8], pitch_px: u32) {
        if let Some(id) = self.ground.shared {
            self.ground.stage(id, x, y, w, h, bytes.as_ptr(), pitch_px);
        }
    }

    fn drop_shared(&mut self) {
        if let Some(id) = self.ground.shared.take() {
            if let Some(texture) = self.ground.textures.remove(&id) {
                self.stack.free_set(texture.set);
                unsafe {
                    (self.stack.fns.destroy_image_view)(
                        self.stack.device,
                        texture.view,
                        std::ptr::null(),
                    );
                    (self.stack.fns.destroy_image)(
                        self.stack.device,
                        texture.image,
                        std::ptr::null(),
                    );
                    (self.stack.fns.free_memory)(
                        self.stack.device,
                        texture.memory,
                        std::ptr::null(),
                    );
                }
            }
        }
    }

    fn make_dedicated(&mut self, w: u32, h: u32, bytes: &[u8], pitch_px: u32) -> Option<u64> {
        let (image, memory, view, set) = self.stack.texture(w, h, self.stack.sampler)?;
        let id = self.ground.next_id;
        self.ground.next_id += 1;
        self.ground
            .textures
            .insert(id, GroundTexture { image, memory, view, set, initialized: false });
        self.ground.stage(id, 0, 0, w, h, bytes.as_ptr(), pitch_px);
        if self.ground.overflow {
            // the arena had no room — undo the mint, the walk retries
            self.drop_dedicated(id);
            return None;
        }
        Some(id)
    }

    fn drop_dedicated(&mut self, id: u64) {
        if let Some(texture) = self.ground.textures.remove(&id) {
            self.stack.free_set(texture.set);
            unsafe {
                (self.stack.fns.destroy_image_view)(
                    self.stack.device,
                    texture.view,
                    std::ptr::null(),
                );
                (self.stack.fns.destroy_image)(self.stack.device, texture.image, std::ptr::null());
                (self.stack.fns.free_memory)(self.stack.device, texture.memory, std::ptr::null());
            }
        }
    }

    fn make_live(&mut self, w: u32, h: u32, format: PixelFormat) -> Option<u64> {
        let PixelFormat::Rgba8 = format else { return None };
        let (image, memory, view, set) = self.stack.texture(w, h, self.stack.linear_sampler)?;
        let id = self.ground.next_id;
        self.ground.next_id += 1;
        self.ground
            .textures
            .insert(id, GroundTexture { image, memory, view, set, initialized: false });
        Some(id)
    }

    fn update_live(&mut self, id: u64, w: u32, h: u32, bytes: &[u8], pitch_px: u32) -> bool {
        // the recorder's own round trip — SHADER_READ_ONLY to TRANSFER_DST
        // and back, after every frame still sampling the image — is the
        // in-place replacement; an arena with no room says so, and the
        // retry that grows it uploads again
        self.ground.stage(id, 0, 0, w, h, bytes.as_ptr(), pitch_px);
        !self.ground.overflow
    }

    fn drop_live(&mut self, id: u64) {
        self.drop_dedicated(id);
    }

    #[cfg(feature = "3d")]
    fn world(&mut self) -> Option<&mut dyn bunny_ui::gpu::world::WorldGround> {
        self.world.open()
    }
}

// MARK: - The slot ring (three frames in flight)

const STAGING_INITIAL: usize = 4 * 1024 * 1024;

struct VkSlot {
    command: CommandBuffer,
    fence: Fence,
    acquire: Semaphore,
    render: Semaphore,
    staging: BufferHandle,
    staging_memory: DeviceMemory,
    staging_map: *mut u8,
    staging_capacity: usize,
    rects: BufferHandle,
    rects_memory: DeviceMemory,
    rects_map: *mut u8,
    rects_capacity: usize,
    sprites: BufferHandle,
    sprites_memory: DeviceMemory,
    sprites_map: *mut u8,
    sprites_capacity: usize,
    glass: BufferHandle,
    glass_memory: DeviceMemory,
    glass_map: *mut u8,
    glass_capacity: usize,
    /// The strokes of the frame's fused panes, and the set that reads
    /// them: it lives as long as the slot, and is pointed again whenever
    /// the buffer is made again.
    strokes: BufferHandle,
    strokes_memory: DeviceMemory,
    strokes_map: *mut u8,
    strokes_capacity: usize,
    strokes_set: DescriptorSet,
    turned: BufferHandle,
    turned_memory: DeviceMemory,
    turned_map: *mut u8,
    turned_capacity: usize,
    in_flight: bool,
}

impl VkSlot {
    fn create(stack: &VkStack) -> Option<VkSlot> {
        unsafe {
            let allocate = CommandBufferAllocateInfo {
                s_type: ST_COMMAND_BUFFER_ALLOCATE,
                p_next: std::ptr::null(),
                pool: stack.command_pool,
                level: COMMAND_BUFFER_LEVEL_PRIMARY,
                count: 1,
            };
            let mut command: CommandBuffer = std::ptr::null_mut();
            if !ok((stack.fns.allocate_command_buffers)(stack.device, &allocate, &mut command)) {
                return None;
            }
            let fence_info = FenceCreateInfo {
                s_type: ST_FENCE_CREATE,
                p_next: std::ptr::null(),
                flags: FENCE_CREATE_SIGNALED,
            };
            let mut fence: Fence = 0;
            (stack.fns.create_fence)(stack.device, &fence_info, std::ptr::null(), &mut fence);
            let semaphore_info = SemaphoreCreateInfo {
                s_type: ST_SEMAPHORE_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
            };
            let (mut acquire, mut render): (Semaphore, Semaphore) = (0, 0);
            (stack.fns.create_semaphore)(
                stack.device,
                &semaphore_info,
                std::ptr::null(),
                &mut acquire,
            );
            (stack.fns.create_semaphore)(
                stack.device,
                &semaphore_info,
                std::ptr::null(),
                &mut render,
            );
            let (staging, staging_memory, staging_map) = stack.buffer(
                STAGING_INITIAL as u64,
                BUFFER_USAGE_TRANSFER_SRC,
                MEMORY_PROPERTY_HOST_VISIBLE | MEMORY_PROPERTY_HOST_COHERENT,
            )?;
            if fence == 0 || acquire == 0 || render == 0 {
                return None;
            }
            let strokes = DescriptorSetAllocateInfo {
                s_type: ST_DESCRIPTOR_SET_ALLOCATE,
                p_next: std::ptr::null(),
                pool: stack.descriptor_pool,
                count: 1,
                layouts: &stack.strokes_layout,
            };
            let mut strokes_set: DescriptorSet = 0;
            if !ok((stack.fns.allocate_descriptor_sets)(stack.device, &strokes, &mut strokes_set)) {
                return None;
            }
            Some(VkSlot {
                command,
                fence,
                acquire,
                render,
                staging,
                staging_memory,
                staging_map,
                staging_capacity: STAGING_INITIAL,
                rects: 0,
                rects_memory: 0,
                rects_map: std::ptr::null_mut(),
                rects_capacity: 0,
                sprites: 0,
                sprites_memory: 0,
                sprites_map: std::ptr::null_mut(),
                sprites_capacity: 0,
                glass: 0,
                glass_memory: 0,
                glass_map: std::ptr::null_mut(),
                glass_capacity: 0,
                strokes: 0,
                strokes_memory: 0,
                strokes_map: std::ptr::null_mut(),
                strokes_capacity: 0,
                strokes_set,
                turned: 0,
                turned_memory: 0,
                turned_map: std::ptr::null_mut(),
                turned_capacity: 0,
                in_flight: false,
            })
        }
    }

    /// Grows one side (never shrinks); host-visible, persistently
    /// mapped — the ring's fence proved the slot free before this.
    fn ensure_side(
        stack: &VkStack,
        buffer: &mut BufferHandle,
        memory: &mut DeviceMemory,
        map: &mut *mut u8,
        capacity: &mut usize,
        needed: usize,
        usage: u32,
    ) -> bool {
        if needed == 0 || *capacity >= needed {
            return true;
        }
        unsafe {
            if *buffer != 0 {
                (stack.fns.destroy_buffer)(stack.device, *buffer, std::ptr::null());
                (stack.fns.free_memory)(stack.device, *memory, std::ptr::null());
            }
        }
        let grown = needed.next_multiple_of(64 * 64);
        let Some((new_buffer, new_memory, new_map)) = stack.buffer(
            grown as u64,
            usage,
            MEMORY_PROPERTY_HOST_VISIBLE | MEMORY_PROPERTY_HOST_COHERENT,
        ) else {
            return false;
        };
        *buffer = new_buffer;
        *memory = new_memory;
        *map = new_map;
        *capacity = grown;
        true
    }

    /// Room for the frame's strokes, and the set pointed at it. A frame
    /// with glass has the buffer even with no fused piece in it: the
    /// fragment names it, so a draw wants something bound there.
    fn ensure_strokes(&mut self, stack: &VkStack, batches: &FrameBatches) -> bool {
        if batches.glass.is_empty() {
            return true;
        }
        let needed = std::mem::size_of_val(batches.strokes.as_slice()).max(16);
        let held = self.strokes_capacity;
        if !VkSlot::ensure_side(
            stack,
            &mut self.strokes,
            &mut self.strokes_memory,
            &mut self.strokes_map,
            &mut self.strokes_capacity,
            needed,
            BUFFER_USAGE_STORAGE,
        ) {
            return false;
        }
        if self.strokes_capacity != held {
            let info = DescriptorBufferInfo { buffer: self.strokes, offset: 0, range: self.strokes_capacity as u64 };
            let write = WriteDescriptorSet {
                s_type: ST_WRITE_DESCRIPTOR_SET,
                p_next: std::ptr::null(),
                set: self.strokes_set,
                binding: 0,
                array_element: 0,
                count: 1,
                descriptor_type: DESCRIPTOR_TYPE_STORAGE_BUFFER,
                image_info: std::ptr::null(),
                buffer_info: (&raw const info).cast(),
                texel_view: std::ptr::null(),
            };
            unsafe { (stack.fns.update_descriptor_sets)(stack.device, 1, &write, 0, std::ptr::null()) };
        }
        true
    }

    fn grow_staging(&mut self, stack: &VkStack, needed: usize) -> bool {
        if self.staging_capacity >= needed {
            return true;
        }
        unsafe {
            (stack.fns.destroy_buffer)(stack.device, self.staging, std::ptr::null());
            (stack.fns.free_memory)(stack.device, self.staging_memory, std::ptr::null());
        }
        let grown = needed.next_power_of_two();
        let Some((buffer, memory, map)) = stack.buffer(
            grown as u64,
            BUFFER_USAGE_TRANSFER_SRC,
            MEMORY_PROPERTY_HOST_VISIBLE | MEMORY_PROPERTY_HOST_COHERENT,
        ) else {
            return false;
        };
        self.staging = buffer;
        self.staging_memory = memory;
        self.staging_map = map;
        self.staging_capacity = grown;
        true
    }
}

fn wait_slot(stack: &VkStack, slot: &mut VkSlot) {
    if slot.in_flight {
        unsafe {
            (stack.fns.wait_for_fences)(stack.device, 1, &slot.fence, 1, u64::MAX);
        }
        slot.in_flight = false;
    }
    unsafe {
        (stack.fns.reset_fences)(stack.device, 1, &slot.fence);
    }
}

fn drain_all(stack: &VkStack, slots: &mut [VkSlot; 3]) {
    for slot in slots.iter_mut() {
        if slot.in_flight {
            unsafe {
                (stack.fns.wait_for_fences)(stack.device, 1, &slot.fence, 1, u64::MAX);
            }
            slot.in_flight = false;
        }
    }
}

// MARK: - The frame recorder (barriers, copies, passes, draws)

/// The runs of one pass, in paint order — the pipeline swaps only where
/// rects and text alternate. Glass never reaches here: a pane reads the
/// scene, so it takes a pass of its own.
#[allow(clippy::too_many_arguments)]
fn draw_runs(
    stack: &VkStack,
    ground: &mut VkGround,
    slot: &VkSlot,
    command: CommandBuffer,
    batches: &FrameBatches,
    runs: &[DrawRun],
    push: &mut Push,
    worlds: &(Pipeline, Vec<DescriptorSet>),
) {
    let fns = &stack.fns;
    unsafe {
        let push_all = |command: CommandBuffer, push: &Push| {
            (fns.cmd_push_constants)(
                command,
                stack.pipeline_layout,
                SHADER_STAGE_VERTEX | SHADER_STAGE_FRAGMENT,
                0,
                std::mem::size_of::<Push>() as u32,
                (push as *const Push).cast(),
            );
        };
        let shared_set = ground
            .shared
            .and_then(|id| ground.textures.get(&id))
            .map(|texture| texture.set)
            .unwrap_or(0);
        let mut bound: Option<RunKind> = None;
        let mut bound_round = u32::MAX;
        let mut bound_set: DescriptorSet = 0;
        // a world's target, by the index its run carries
        let world_set = |index: u16| worlds.1.get(index as usize).copied().unwrap_or(0);
        for run in runs {
            if let RunKind::World(index) = run.kind
                && (worlds.0 == 0 || world_set(index) == 0)
            {
                continue;
            }
            // a knockout is drawn where the erase pipeline stands: on a
            // target the system composites by its own alpha. An opaque
            // window's walk is told its solid floor and makes no such run
            if run.kind == RunKind::Knockout && stack.erase_pipeline == 0 {
                continue;
            }
            if bound_round != run.round {
                let round: &RoundClip = &batches.rounds[run.round as usize];
                push.round_box = round.box4;
                push.round_radii = round.radii;
                push_all(command, push);
                bound_round = run.round;
            }
            let swap = match (bound, run.kind) {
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
            if swap {
                let pipeline = match run.kind {
                    RunKind::Rects => stack.rect_pipeline,
                    // the rects again, taken away instead of painted
                    RunKind::Knockout => stack.erase_pipeline,
                    RunKind::Live(_) => stack.live_pipeline,
                    RunKind::Premultiplied | RunKind::PremultipliedTexture(_) => {
                        stack.premultiplied_pipeline
                    }
                    RunKind::Turned | RunKind::TurnedTexture(_) => stack.turned_pipeline,
                    // the sprite's road, through the composite's fragment
                    RunKind::World(_) => worlds.0,
                    _ => stack.sprite_pipeline,
                };
                (fns.cmd_bind_pipeline)(command, PIPELINE_BIND_POINT_GRAPHICS, pipeline);
            }
            match run.kind {
                // a pane reads the scene: it takes a pass of its own
                RunKind::Glass => continue,
                // a knockout rides the rects' own instances: the erase
                // pipeline bound above is the whole difference
                RunKind::Rects | RunKind::Knockout => {
                    let offset =
                        run.base as u64 * std::mem::size_of::<RectInstance>() as u64;
                    (fns.cmd_bind_vertex_buffers)(command, 0, 1, &slot.rects, &offset);
                }
                RunKind::Sprites
                | RunKind::Texture(_)
                | RunKind::Live(_)
                | RunKind::World(_)
                | RunKind::Premultiplied
                | RunKind::PremultipliedTexture(_)
                | RunKind::Turned
                | RunKind::TurnedTexture(_) => {
                    let turned = matches!(run.kind, RunKind::Turned | RunKind::TurnedTexture(_));
                    if turned {
                        let offset = run.base as u64 * std::mem::size_of::<TurnedInstance>() as u64;
                        (fns.cmd_bind_vertex_buffers)(command, 0, 1, &slot.turned, &offset);
                    } else {
                        let offset = run.base as u64 * std::mem::size_of::<SpriteInstance>() as u64;
                        (fns.cmd_bind_vertex_buffers)(command, 0, 1, &slot.sprites, &offset);
                    }
                    let set = match run.kind {
                        RunKind::Texture(index)
                        | RunKind::Live(index)
                        | RunKind::PremultipliedTexture(index)
                        | RunKind::TurnedTexture(index) => batches
                            .textures
                            .get(index as usize)
                            .and_then(|id| ground.textures.get(id))
                            .map(|texture| texture.set)
                            .unwrap_or(shared_set),
                        RunKind::World(index) => world_set(index),
                        _ => shared_set,
                    };
                    if set != bound_set && set != 0 {
                        (fns.cmd_bind_descriptor_sets)(
                            command,
                            PIPELINE_BIND_POINT_GRAPHICS,
                            stack.pipeline_layout,
                            0,
                            1,
                            &set,
                            0,
                            std::ptr::null(),
                        );
                        bound_set = set;
                    }
                }
            }
            bound = Some(run.kind);
            (fns.cmd_draw)(command, 6, run.count, 0, 0);
        }
    }
}

/// Records the whole frame into the slot's command buffer: upload
/// barriers and copies first, then the render pass with the runs in
/// paint order, then the optional corner mask.
///
/// The worlds that moved draw first, each in a pass of its own, and the
/// 2D pass composites them; the answer is whether any did, for the walk
/// to hold them as drawn.
#[allow(clippy::too_many_arguments)]
fn record_frame(
    stack: &VkStack,
    ground: &mut VkGround,
    slot: &VkSlot,
    framebuffer: Framebuffer,
    extent: (u32, u32),
    canvas: Color,
    batches: &FrameBatches,
    corner_mask: Option<f64>,
    glass: Option<&VkGlass>,
    world: &mut world::VkWorld,
    slot_index: usize,
) -> bool {
    let fns = &stack.fns;
    let command = slot.command;
    #[cfg(not(feature = "3d"))]
    let _ = slot_index;
    unsafe {
        (fns.reset_command_buffer)(command, 0);
        let begin = CommandBufferBeginInfo {
            s_type: ST_COMMAND_BUFFER_BEGIN,
            p_next: std::ptr::null(),
            flags: COMMAND_BUFFER_USAGE_ONE_TIME,
            inheritance: std::ptr::null(),
        };
        (fns.begin_command_buffer)(command, &begin);

        // the upload prologue: each touched image steps into
        // TRANSFER_DST (from UNDEFINED on first use — append-only means
        // a revisit only ever ADDS texels), takes its copies, and steps
        // into SHADER_READ_ONLY for the pass
        let mut touched: Vec<u64> = Vec::new();
        for copy in &ground.pending {
            if !touched.contains(&copy.target) {
                touched.push(copy.target);
            }
        }
        for &id in &touched {
            let Some(texture) = ground.textures.get(&id) else { continue };
            let barrier = ImageMemoryBarrier {
                s_type: ST_IMAGE_MEMORY_BARRIER,
                p_next: std::ptr::null(),
                src_access: if texture.initialized { ACCESS_SHADER_READ } else { 0 },
                dst_access: ACCESS_TRANSFER_WRITE,
                old_layout: if texture.initialized {
                    IMAGE_LAYOUT_SHADER_READ_ONLY
                } else {
                    IMAGE_LAYOUT_UNDEFINED
                },
                new_layout: IMAGE_LAYOUT_TRANSFER_DST,
                src_family: u32::MAX,
                dst_family: u32::MAX,
                image: texture.image,
                aspect: IMAGE_ASPECT_COLOR,
                base_mip: 0,
                mip_count: 1,
                base_layer: 0,
                layer_count: 1,
            };
            (fns.cmd_pipeline_barrier)(
                command,
                PIPELINE_STAGE_TOP | PIPELINE_STAGE_FRAGMENT_SHADER,
                PIPELINE_STAGE_TRANSFER,
                0,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                1,
                &barrier,
            );
        }
        for copy in &ground.pending {
            let Some(texture) = ground.textures.get(&copy.target) else { continue };
            (fns.cmd_copy_buffer_to_image)(
                command,
                slot.staging,
                texture.image,
                IMAGE_LAYOUT_TRANSFER_DST,
                1,
                &copy.region,
            );
        }
        for &id in &touched {
            let Some(texture) = ground.textures.get_mut(&id) else { continue };
            let barrier = ImageMemoryBarrier {
                s_type: ST_IMAGE_MEMORY_BARRIER,
                p_next: std::ptr::null(),
                src_access: ACCESS_TRANSFER_WRITE,
                dst_access: ACCESS_SHADER_READ,
                old_layout: IMAGE_LAYOUT_TRANSFER_DST,
                new_layout: IMAGE_LAYOUT_SHADER_READ_ONLY,
                src_family: u32::MAX,
                dst_family: u32::MAX,
                image: texture.image,
                aspect: IMAGE_ASPECT_COLOR,
                base_mip: 0,
                mip_count: 1,
                base_layer: 0,
                layer_count: 1,
            };
            (fns.cmd_pipeline_barrier)(
                command,
                PIPELINE_STAGE_TRANSFER,
                PIPELINE_STAGE_FRAGMENT_SHADER,
                0,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                1,
                &barrier,
            );
            texture.initialized = true;
        }

        // the worlds that moved, each into its own target, before the 2D
        // pass samples them
        #[cfg(feature = "3d")]
        let drew = world.encode(stack, command, slot_index, &batches.worlds);
        #[cfg(not(feature = "3d"))]
        let drew = false;
        let worlds = world.composites(&batches.world_targets);

        // the pass: clear to canvas, the runs in paint order
        let clear = [
            canvas.r as f32 / 255.0,
            canvas.g as f32 / 255.0,
            canvas.b as f32 / 255.0,
            canvas.a as f32 / 255.0,
        ];
        // a frame with glass renders into a scene image of its own,
        // because a pane READS the scene and no pass samples the
        // attachment it draws into. The panes break it into segments:
        // one pass per stretch of ordinary runs, the pyramid between
        // them, and one copy onto the real target at the end
        let (first_pass, target) = match glass {
            Some(targets) => (stack.scene_first_pass, targets.scene_framebuffer),
            None => (stack.render_pass, framebuffer),
        };
        if let Some(targets) = glass {
            prime_pyramid(stack, command, targets);
        }
        let open_pass = |pass: RenderPass, framebuffer: Framebuffer, extent: (u32, u32)| {
            let pass_begin = RenderPassBeginInfo {
                s_type: ST_RENDER_PASS_BEGIN,
                p_next: std::ptr::null(),
                render_pass: pass,
                framebuffer,
                render_area_offset: [0, 0],
                render_area_extent: [extent.0, extent.1],
                clear_count: 1,
                clears: &clear,
            };
            (fns.cmd_begin_render_pass)(command, &pass_begin, SUBPASS_CONTENTS_INLINE);
            let viewport = Viewport {
                x: 0.0,
                y: 0.0,
                width: extent.0 as f32,
                height: extent.1 as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            };
            (fns.cmd_set_viewport)(command, 0, 1, &viewport);
            let scissor = Rect2D { offset: [0, 0], extent: [extent.0, extent.1] };
            (fns.cmd_set_scissor)(command, 0, 1, &scissor);
        };
        open_pass(first_pass, target, extent);

        let mut push = Push {
            round_box: [0.0; 4],
            quad: [0.0; 4],
            round_radii: [0.0; 4],
            viewport: [extent.0 as f32, extent.1 as f32],
            first_stroke: 0,
        };
        let push_all = |command: CommandBuffer, push: &Push| {
            (fns.cmd_push_constants)(
                command,
                stack.pipeline_layout,
                SHADER_STAGE_VERTEX | SHADER_STAGE_FRAGMENT,
                0,
                std::mem::size_of::<Push>() as u32,
                (push as *const Push).cast(),
            );
        };
        push_all(command, &push);

        match glass {
            None => draw_runs(stack, ground, slot, command, batches, &batches.runs, &mut push, &worlds),
            Some(targets) => {
                let runs = &batches.runs;
                let mut index = 0;
                while index < runs.len() {
                    let start = index;
                    while index < runs.len() && runs[index].kind != RunKind::Glass {
                        index += 1;
                    }
                    if index > start {
                        draw_runs(
                            stack,
                            ground,
                            slot,
                            command,
                            batches,
                            &runs[start..index],
                            &mut push,
                            &worlds,
                        );
                    }
                    if index < runs.len() {
                        // the pyramid needs the scene resolved, so the
                        // pass closes before it and opens again after
                        (fns.cmd_end_render_pass)(command);
                        // a batch that shares reads the pyramid the pane
                        // around it had built: the scene of that moment
                        if !runs[index].reuse {
                            build_pyramid(stack, command, targets, extent, runs[index].levels);
                        }
                        open_pass(stack.scene_pass, targets.scene_framebuffer, extent);
                        push_all(command, &push);
                        draw_glass(stack, command, slot, batches, targets, runs[index], &mut push);
                        index += 1;
                    }
                }
            }
        }
        // the scene's corners: four squares multiplied by the window's
        // own rounded coverage — premultiplied fade, per-pipeline blend
        if let Some(radius) = corner_mask {
            let (w, h) = (extent.0 as f32, extent.1 as f32);
            let r = radius as f32;
            (fns.cmd_bind_pipeline)(command, PIPELINE_BIND_POINT_GRAPHICS, stack.mask_pipeline);
            push.round_box = [0.0, 0.0, w, h];
            push.round_radii = [r; 4];
            for quad in [
                [0.0, 0.0, r, r],
                [w - r, 0.0, w, r],
                [0.0, h - r, r, h],
                [w - r, h - r, w, h],
            ] {
                push.quad = quad;
                push_all(command, &push);
                (fns.cmd_draw)(command, 6, 1, 0, 0);
            }
        }
        (fns.cmd_end_render_pass)(command);
        // the scene, onto the target the caller actually presents
        if let Some(targets) = glass {
            open_pass(stack.render_pass, framebuffer, extent);
            (fns.cmd_bind_pipeline)(command, PIPELINE_BIND_POINT_GRAPHICS, stack.blit_pipeline);
            (fns.cmd_bind_descriptor_sets)(
                command,
                PIPELINE_BIND_POINT_GRAPHICS,
                stack.pipeline_layout,
                0,
                1,
                &targets.scene_set,
                0,
                std::ptr::null(),
            );
            (fns.cmd_draw)(command, 3, 1, 0, 0);
            (fns.cmd_end_render_pass)(command);
        }
        drew
    }
}

/// Every level of the pyramid, out of UNDEFINED and into the layout its
/// descriptor promises. A level this frame never writes is still SEEN
/// by the sampler's view, and a subresource in the wrong layout is not
/// a maybe.
fn prime_pyramid(stack: &VkStack, command: CommandBuffer, glass: &VkGlass) {
    let fns = &stack.fns;
    for image in [glass.ping.image, glass.pong.image] {
        let barrier = ImageMemoryBarrier {
            s_type: ST_IMAGE_MEMORY_BARRIER,
            p_next: std::ptr::null(),
            src_access: 0,
            dst_access: ACCESS_SHADER_READ,
            old_layout: IMAGE_LAYOUT_UNDEFINED,
            new_layout: IMAGE_LAYOUT_SHADER_READ_ONLY,
            src_family: u32::MAX,
            dst_family: u32::MAX,
            image,
            aspect: IMAGE_ASPECT_COLOR,
            base_mip: 0,
            mip_count: GLASS_MAX_LEVEL + 1,
            base_layer: 0,
            layer_count: 1,
        };
        unsafe {
            (fns.cmd_pipeline_barrier)(
                command,
                PIPELINE_STAGE_TOP,
                PIPELINE_STAGE_FRAGMENT_SHADER,
                0,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                1,
                &barrier,
            );
        }
    }
}

/// The blur pyramid, from the scene as it stands right now.
///
/// Level 0 is the scene at half resolution blurred to sigma 5.2 device
/// px, and each level halves again and composes another. The downsample
/// is FUSED into the horizontal pass: it writes the smaller destination
/// while sampling the larger source, and each bilinear tap averages a
/// 2x2 neighbourhood on the way. Ping and pong are two images on
/// purpose — no pass ever reads the one it writes.
fn build_pyramid(
    stack: &VkStack,
    command: CommandBuffer,
    glass: &VkGlass,
    extent: (u32, u32),
    max_level: u32,
) {
    let fns = &stack.fns;
    let base = (extent.0.div_ceil(2).max(1), extent.1.div_ceil(2).max(1));
    unsafe {
        for level in 0..=max_level.min(GLASS_MAX_LEVEL) {
            let width = (base.0 >> level).max(1);
            let height = (base.1 >> level).max(1);
            let inv = (1.0 / width as f32, 1.0 / height as f32);
            let index = level as usize;
            // level 0 reads raw scene colour, which no format decodes
            // for us
            let (source, source_level, decode) = match level {
                0 => (glass.scene_set, 0.0, 1.0),
                _ => (glass.ping.set, (level - 1) as f32, 0.0),
            };
            for (target, set, from_level, decoding, direction) in [
                (glass.pong.framebuffers[index], source, source_level, decode, (1.0f32, 0.0f32)),
                (glass.ping.framebuffers[index], glass.pong.set, level as f32, 0.0, (0.0, 1.0)),
            ] {
                let clears = [0.0f32; 4];
                let begin = RenderPassBeginInfo {
                    s_type: ST_RENDER_PASS_BEGIN,
                    p_next: std::ptr::null(),
                    render_pass: stack.pyramid_pass,
                    framebuffer: target,
                    render_area_offset: [0, 0],
                    render_area_extent: [width, height],
                    clear_count: 1,
                    clears: &clears,
                };
                (fns.cmd_begin_render_pass)(command, &begin, SUBPASS_CONTENTS_INLINE);
                let viewport = Viewport {
                    x: 0.0,
                    y: 0.0,
                    width: width as f32,
                    height: height as f32,
                    min_depth: 0.0,
                    max_depth: 1.0,
                };
                (fns.cmd_set_viewport)(command, 0, 1, &viewport);
                let scissor = Rect2D { offset: [0, 0], extent: [width, height] };
                (fns.cmd_set_scissor)(command, 0, 1, &scissor);
                (fns.cmd_bind_pipeline)(command, PIPELINE_BIND_POINT_GRAPHICS, stack.blur_pipeline);
                (fns.cmd_bind_descriptor_sets)(
                    command,
                    PIPELINE_BIND_POINT_GRAPHICS,
                    stack.pipeline_layout,
                    0,
                    1,
                    &set,
                    0,
                    std::ptr::null(),
                );
                // the frame's push block, reused field for field: the
                // mode in `round_box`, the step in `quad`
                let push = Push {
                    round_box: [from_level, decoding, 0.0, 0.0],
                    quad: [inv.0, inv.1, direction.0, direction.1],
                    round_radii: [0.0; 4],
                    viewport: [width as f32, height as f32],
                    first_stroke: 0,
                };
                (fns.cmd_push_constants)(
                    command,
                    stack.pipeline_layout,
                    SHADER_STAGE_VERTEX | SHADER_STAGE_FRAGMENT,
                    0,
                    std::mem::size_of::<Push>() as u32,
                    (&push as *const Push).cast(),
                );
                (fns.cmd_draw)(command, 3, 1, 0, 0);
                (fns.cmd_end_render_pass)(command);
            }
        }
    }
}

/// One batch of panes, over the scene they just read.
fn draw_glass(
    stack: &VkStack,
    command: CommandBuffer,
    slot: &VkSlot,
    batches: &FrameBatches,
    glass: &VkGlass,
    run: DrawRun,
    push: &mut Push,
) {
    let fns = &stack.fns;
    unsafe {
        let round: &RoundClip = &batches.rounds[run.round as usize];
        push.round_box = round.box4;
        push.round_radii = round.radii;
        push.first_stroke = run.strokes.0;
        (fns.cmd_push_constants)(
            command,
            stack.pipeline_layout,
            SHADER_STAGE_VERTEX | SHADER_STAGE_FRAGMENT,
            0,
            std::mem::size_of::<Push>() as u32,
            (push as *const Push).cast(),
        );
        (fns.cmd_bind_pipeline)(command, PIPELINE_BIND_POINT_GRAPHICS, stack.glass_pipeline);
        (fns.cmd_bind_descriptor_sets)(
            command,
            PIPELINE_BIND_POINT_GRAPHICS,
            stack.pipeline_layout,
            0,
            2,
            [glass.ping.set, slot.strokes_set].as_ptr(),
            0,
            std::ptr::null(),
        );
        let offset = run.base as u64 * std::mem::size_of::<GlassInstance>() as u64;
        (fns.cmd_bind_vertex_buffers)(command, 0, 1, &slot.glass, &offset);
        (fns.cmd_draw)(command, 6, run.count, 0, 0);
    }
}

/// Uploads the frame's instances into the slot's persistent maps —
/// the fence proved the slot free, so the copies race nothing.
fn upload_instances(stack: &VkStack, slot: &mut VkSlot, batches: &FrameBatches) -> bool {
    let rects_len = std::mem::size_of_val(batches.rects.as_slice());
    let sprites_len = std::mem::size_of_val(batches.sprites.as_slice());
    let glass_len = std::mem::size_of_val(batches.glass.as_slice());
    let turned_len = std::mem::size_of_val(batches.turned.as_slice());
    if !VkSlot::ensure_side(
        stack,
        &mut slot.turned,
        &mut slot.turned_memory,
        &mut slot.turned_map,
        &mut slot.turned_capacity,
        turned_len,
        BUFFER_USAGE_VERTEX,
    ) || !VkSlot::ensure_side(
        stack,
        &mut slot.rects,
        &mut slot.rects_memory,
        &mut slot.rects_map,
        &mut slot.rects_capacity,
        rects_len,
        BUFFER_USAGE_VERTEX,
    ) || !VkSlot::ensure_side(
        stack,
        &mut slot.sprites,
        &mut slot.sprites_memory,
        &mut slot.sprites_map,
        &mut slot.sprites_capacity,
        sprites_len,
        BUFFER_USAGE_VERTEX,
    ) || !VkSlot::ensure_side(
        stack,
        &mut slot.glass,
        &mut slot.glass_memory,
        &mut slot.glass_map,
        &mut slot.glass_capacity,
        glass_len,
        BUFFER_USAGE_VERTEX,
    ) || !slot.ensure_strokes(stack, batches) {
        return false;
    }
    unsafe {
        if rects_len > 0 {
            std::ptr::copy_nonoverlapping(
                batches.rects.as_ptr() as *const u8,
                slot.rects_map,
                rects_len,
            );
        }
        if sprites_len > 0 {
            std::ptr::copy_nonoverlapping(
                batches.sprites.as_ptr() as *const u8,
                slot.sprites_map,
                sprites_len,
            );
        }
        if glass_len > 0 {
            std::ptr::copy_nonoverlapping(
                batches.glass.as_ptr() as *const u8,
                slot.glass_map,
                glass_len,
            );
        }
        if !batches.strokes.is_empty() {
            std::ptr::copy_nonoverlapping(
                batches.strokes.as_ptr() as *const u8,
                slot.strokes_map,
                std::mem::size_of_val(batches.strokes.as_slice()),
            );
        }
        if turned_len > 0 {
            std::ptr::copy_nonoverlapping(
                batches.turned.as_ptr() as *const u8,
                slot.turned_map,
                turned_len,
            );
        }
    }
    true
}

// MARK: - The swapchain (IMMEDIATE first — pacing stays with the shell)

struct Swapchain {
    handle: SwapchainKHR,
    extent: (u32, u32),
    /// The size it was built for. On a surface with no size of its own
    /// the extent is this ask, clamped to what the surface allows — and
    /// the ask, not the extent, is what a frame compares against, so a
    /// clamped size cannot rebuild the swapchain every frame.
    asked: (u32, u32),
    views: Vec<ImageView>,
    framebuffers: Vec<Framebuffer>,
}

/// The `compositeAlpha` a swapchain asks its surface for, out of the
/// ones the surface supports. `None` refuses the swapchain.
///
/// An opaque target takes the first the surface offers of opaque and
/// inherit, the order it always had, and after them whichever
/// multiplied alpha the surface names: every pixel of an opaque frame
/// is solid, so the two read alike. A translucent one holds
/// premultiplied pixels and wants the system to read them so:
/// premultiplied, or inherit on the X11 door, where a compositing
/// manager reads a 32-bit visual as premultiplied and some drivers name
/// nothing else. Anything less would show the window opaque, so the tier
/// refuses and the shell steps down the ladder.
fn pick_composite(supported: u32, translucent: bool, door: Option<Door>) -> Option<u32> {
    if !translucent {
        return Some(
            [
                COMPOSITE_ALPHA_OPAQUE,
                COMPOSITE_ALPHA_INHERIT,
                COMPOSITE_ALPHA_PREMULTIPLIED,
                COMPOSITE_ALPHA_POSTMULTIPLIED,
            ]
            .into_iter()
            .find(|alpha| supported & alpha != 0)
            .unwrap_or(COMPOSITE_ALPHA_OPAQUE),
        );
    }
    if supported & COMPOSITE_ALPHA_PREMULTIPLIED != 0 {
        return Some(COMPOSITE_ALPHA_PREMULTIPLIED);
    }
    (door == Some(Door::Xcb) && supported & COMPOSITE_ALPHA_INHERIT != 0)
        .then_some(COMPOSITE_ALPHA_INHERIT)
}

fn build_swapchain(
    stack: &VkStack,
    surface: SurfaceKHR,
    wanted: (u32, u32),
    old: SwapchainKHR,
    translucent: bool,
) -> Option<Swapchain> {
    let fns = &stack.fns;
    let wsi = stack.wsi.as_ref()?;
    unsafe {
        let mut supported = 0u32;
        (wsi.surface_support)(stack.physical, stack.family, surface, &mut supported);
        if supported == 0 {
            return None;
        }
        let mut capabilities = std::mem::zeroed::<SurfaceCapabilities>();
        if !ok((wsi.surface_capabilities)(stack.physical, surface, &mut capabilities)) {
            return None;
        }
        // the format law: the stack's own format (BGRA8 or RGBA8 UNORM,
        // picked at build), NEVER sRGB — a surface that stopped offering
        // it refuses the swapchain
        if surface_formats(wsi, stack.physical, surface)
            .iter()
            .all(|format| format.format != stack.format)
        {
            eprintln!("bunny_ui vk: the surface does not offer the stack's format");
            return None;
        }
        // IMMEDIATE → MAILBOX → FIFO: the first two never block the
        // shell's clocks; FIFO is the lawful last resort everywhere
        let mut mode_count = 0;
        (wsi.surface_present_modes)(
            stack.physical,
            surface,
            &mut mode_count,
            std::ptr::null_mut(),
        );
        let mut modes = vec![0u32; mode_count.max(1) as usize];
        (wsi.surface_present_modes)(stack.physical, surface, &mut mode_count, modes.as_mut_ptr());
        let modes = &modes[..mode_count as usize];
        let present_mode = [PRESENT_MODE_IMMEDIATE, PRESENT_MODE_MAILBOX]
            .into_iter()
            .find(|mode| modes.contains(mode))
            .unwrap_or(PRESENT_MODE_FIFO);
        // the phone's surface answers the size it had at the last query,
        // which a rotation leaves behind; the shell read the window
        // itself, and its word wins there
        let extent = if capabilities.current_extent[0] != u32::MAX
            && stack.door != Some(Door::Android)
        {
            (capabilities.current_extent[0], capabilities.current_extent[1])
        } else {
            (
                wanted.0.clamp(capabilities.min_extent[0], capabilities.max_extent[0].max(1)),
                wanted.1.clamp(capabilities.min_extent[1], capabilities.max_extent[1].max(1)),
            )
        };
        let min_images = 3
            .max(capabilities.min_image_count)
            .min(if capabilities.max_image_count == 0 {
                u32::MAX
            } else {
                capabilities.max_image_count
            });
        let Some(composite) =
            pick_composite(capabilities.supported_composite_alpha, translucent, stack.door)
        else {
            eprintln!("bunny_ui vk: the surface composites no alpha of the window's own");
            return None;
        };
        let info = SwapchainCreateInfo {
            s_type: ST_SWAPCHAIN_CREATE_KHR,
            p_next: std::ptr::null(),
            flags: 0,
            surface,
            min_image_count: min_images,
            format: stack.format,
            color_space: COLORSPACE_SRGB_NONLINEAR,
            extent: [extent.0.max(1), extent.1.max(1)],
            array_layers: 1,
            usage: IMAGE_USAGE_COLOR_ATTACHMENT,
            sharing: SHARING_MODE_EXCLUSIVE,
            family_count: 0,
            families: std::ptr::null(),
            // identity where the surface allows it: the fragment shaders
            // judge coverage in device space, so a rotated phone is
            // rotated by the compositor, never by the tier
            pre_transform: if capabilities.supported_transforms & TRANSFORM_IDENTITY != 0 {
                TRANSFORM_IDENTITY
            } else {
                capabilities.current_transform
            },
            composite_alpha: composite,
            present_mode,
            clipped: 1,
            old_swapchain: old,
        };
        let mut handle: SwapchainKHR = 0;
        if !ok((wsi.create_swapchain)(stack.device, &info, std::ptr::null(), &mut handle)) {
            return None;
        }
        let mut image_count = 0;
        (wsi.get_swapchain_images)(stack.device, handle, &mut image_count, std::ptr::null_mut());
        let mut images = vec![0u64; image_count as usize];
        (wsi.get_swapchain_images)(stack.device, handle, &mut image_count, images.as_mut_ptr());
        let mut views = Vec::new();
        let mut framebuffers = Vec::new();
        for &image in &images {
            let view = stack.view_of(image, stack.format)?;
            let framebuffer_info = FramebufferCreateInfo {
                s_type: ST_FRAMEBUFFER_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
                render_pass: stack.render_pass,
                attachment_count: 1,
                attachments: &view,
                width: extent.0.max(1),
                height: extent.1.max(1),
                layers: 1,
            };
            let mut framebuffer: Framebuffer = 0;
            if !ok((fns.create_framebuffer)(
                stack.device,
                &framebuffer_info,
                std::ptr::null(),
                &mut framebuffer,
            )) {
                return None;
            }
            views.push(view);
            framebuffers.push(framebuffer);
        }
        Some(Swapchain { handle, extent, asked: wanted, views, framebuffers })
    }
}

fn destroy_swapchain(stack: &VkStack, swapchain: &mut Swapchain) {
    let Some(wsi) = stack.wsi.as_ref() else { return };
    unsafe {
        for &framebuffer in &swapchain.framebuffers {
            (stack.fns.destroy_framebuffer)(stack.device, framebuffer, std::ptr::null());
        }
        for &view in &swapchain.views {
            (stack.fns.destroy_image_view)(stack.device, view, std::ptr::null());
        }
        (wsi.destroy_swapchain)(stack.device, swapchain.handle, std::ptr::null());
    }
    swapchain.framebuffers.clear();
    swapchain.views.clear();
    swapchain.handle = 0;
}

// MARK: - The window presenter

/// The window presenter: one stack, one surface at a time, three
/// frames in flight. The surface lives in the stack and can be let go
/// and taken up again — the phone's window comes and goes — while the
/// device, the pipelines, the atlas and its textures stay.
pub struct VkPresenter {
    stack: VkStack,
    /// `None` while detached — a present then paints nothing.
    swapchain: Option<Swapchain>,
    scene: bool,
    /// The system composites the window by the alpha its frame leaves:
    /// the swapchain asks for premultiplied alpha, the frame clears to
    /// the canvas multiplied by its own alpha, and the walk is told of no
    /// floor. Said once, at [`VkPresenter::install_translucent`].
    translucent: bool,
    slots: [VkSlot; 3],
    cursor: usize,
    atlas: RunAtlas,
    ground: VkGround,
    batches: FrameBatches,
    retained: Option<(DisplayList, (usize, usize), usize, Color)>,
    /// The scene image and the blur pyramid, made on the first frame
    /// that carries glass and remade whenever the swapchain resizes. A
    /// window that never shows glass never allocates them.
    glass: Option<VkGlass>,
    /// The world pass: its pipelines are made the first time a box
    /// paints a world.
    world: world::VkWorld,
}

impl VkPresenter {
    /// Makes the glass targets if this frame needs them and the ones in
    /// hand are the wrong size.
    fn ensure_glass(&mut self) {
        if self.batches.glass.is_empty() {
            return;
        }
        let Some(extent) = self.swapchain.as_ref().map(|swapchain| swapchain.extent) else {
            return;
        };
        if let Some(targets) = &self.glass {
            if targets.extent == extent {
                return;
            }
            self.stack.release_glass(targets);
        }
        self.glass = self.stack.glass_targets(extent);
        if self.glass.is_none() {
            eprintln!("bunny_ui vk: no scene image — the frame paints without its panes");
        }
    }
}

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

/// What a present came back with. `Ok` covers a frame that painted and
/// a frame with nothing to paint; the two losses are the shell's to
/// answer — a surface by a new window, a device by a new presenter or
/// by the next tier down.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Presented {
    Ok,
    SurfaceLost,
    DeviceLost,
}

impl VkPresenter {
    /// Presents one frame. `pre(scale)` runs after the queue submit and
    /// before the WSI present — `false` keeps the frame for the next
    /// redraw (a Wayland surface not yet configured) and answers `Ok`;
    /// `post()` runs after a present the WSI accepted. Detached, with no
    /// swapchain, the frame paints nothing and answers `Ok`.
    #[allow(clippy::too_many_arguments)]
    pub fn present(
        &mut self,
        display: &DisplayList,
        size: Size,
        scale: usize,
        canvas: Color,
        text: &dyn TextEngine,
        images: &dyn ImageEngine,
        pre: &mut dyn FnMut(usize) -> bool,
        post: &mut dyn FnMut(),
    ) -> Presented {
        if self.swapchain.is_none() {
            return Presented::Ok;
        }
        let physical = (
            (size.width * scale as f64).round().max(0.0) as usize,
            (size.height * scale as f64).round().max(0.0) as usize,
        );
        if physical.0 == 0 || physical.1 == 0 {
            return Presented::Ok;
        }
        // a frame at a size the swapchain was not built for, on a surface
        // that takes its size FROM the swapchain: rebuilt before anything
        // is drawn, or the compositor keeps showing the old size
        let asked = self.swapchain.as_ref().map(|swapchain| swapchain.asked);
        if asked.is_some_and(|asked| moved(self.stack.door, asked, physical))
            && !self.recreate_swapchain(physical)
        {
            return Presented::DeviceLost;
        }
        if frame_repeats(&self.retained, display, physical, scale, canvas) {
            return Presented::Ok;
        }
        // the slot first: its fence guards the staging arena the walk
        // is about to fill
        let index = self.cursor;
        self.cursor = (self.cursor + 1) % self.slots.len();
        wait_slot(&self.stack, &mut self.slots[index]);
        self.world.sweep(&self.stack);
        // walk with retries; staging overflow grows the arena, atlas
        // overflow runs the copying collector
        let floor = self.floor(canvas);
        for attempt in 0..4 {
            self.ground
                .bind_staging(self.slots[index].staging_map, self.slots[index].staging_capacity);
            let mut view = VkGroundView {
                stack: &self.stack,
                ground: &mut self.ground,
                #[cfg(feature = "3d")]
                world: world::VkWorldDoor { stack: &self.stack, world: &mut self.world },
            };
            let walked = build_frame(
                &mut view,
                display,
                scale,
                physical,
                text,
                images,
                &mut self.atlas,
                &mut self.batches,
                floor,
            );
            if self.ground.overflow {
                // the arena refused an upload — a run, or a dedicated
                // texture the walk then reported as AtlasFull: the arena
                // grows, and every entry goes, since the refused ones sit
                // in the atlas as if uploaded; the retry stages them all
                let needed = self.ground.staging_capacity * 2;
                drain_all(&self.stack, &mut self.slots);
                if !self.slots[index].grow_staging(&self.stack, needed) {
                    return Presented::DeviceLost;
                }
                let mut view = VkGroundView {
                stack: &self.stack,
                ground: &mut self.ground,
                #[cfg(feature = "3d")]
                world: world::VkWorldDoor { stack: &self.stack, world: &mut self.world },
            };
                self.atlas.reset(&mut view, false);
                continue;
            }
            match walked {
                Ok(()) => break,
                Err(AtlasFull) => {
                    if attempt == 3 {
                        eprintln!("bunny_ui vk: atlas overflow survived the resets");
                        break;
                    }
                    // the cheap road first: shelves nobody read for a while
                    // are given back with no drain and no re-raster
                    if attempt == 0 && self.atlas.evict_stale(ATLAS_KEEP_WALKS) > 0 {
                        continue;
                    }
                    drain_all(&self.stack, &mut self.slots);
                    let mut view = VkGroundView {
                stack: &self.stack,
                ground: &mut self.ground,
                #[cfg(feature = "3d")]
                world: world::VkWorldDoor { stack: &self.stack, world: &mut self.world },
            };
                    self.atlas.reset(&mut view, true);
                }
            }
        }
        if !upload_instances(&self.stack, &mut self.slots[index], &self.batches) {
            return Presented::DeviceLost;
        }
        // acquire; a stale swapchain rebuilds once and retries
        let mut image_index = 0u32;
        for attempt in 0..2 {
            let wsi = self.stack.wsi.as_ref().expect("a window stack keeps its WSI");
            let handle = self.swapchain.as_ref().map_or(0, |swapchain| swapchain.handle);
            let acquired = unsafe {
                (wsi.acquire_next_image)(
                    self.stack.device,
                    handle,
                    u64::MAX,
                    self.slots[index].acquire,
                    0,
                    &mut image_index,
                )
            };
            match acquired {
                VK_SUCCESS | VK_SUBOPTIMAL_KHR => break,
                VK_ERROR_OUT_OF_DATE_KHR if attempt == 0 => {
                    if !self.recreate_swapchain(physical) {
                        return Presented::DeviceLost;
                    }
                }
                VK_ERROR_SURFACE_LOST_KHR => return Presented::SurfaceLost,
                VK_ERROR_DEVICE_LOST => return Presented::DeviceLost,
                _ => return Presented::Ok,
            }
        }
        let corner_mask = self.scene.then_some(8.0 * scale as f64);
        self.ensure_glass();
        let ground_color = self.ground_color(canvas);
        let swapchain = self.swapchain.as_ref().expect("the image was acquired from a swapchain");
        let drew = record_frame(
            &self.stack,
            &mut self.ground,
            &self.slots[index],
            swapchain.framebuffers[image_index as usize],
            swapchain.extent,
            ground_color,
            &self.batches,
            corner_mask,
            self.glass.as_ref().filter(|_| !self.batches.glass.is_empty()),
            &mut self.world,
            index,
        );
        #[cfg(feature = "3d")]
        if drew {
            self.atlas.worlds.drawn();
        }
        #[cfg(not(feature = "3d"))]
        let _ = drew;
        unsafe {
            (self.stack.fns.end_command_buffer)(self.slots[index].command);
            let wait_stage = PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT;
            let submit = SubmitInfo {
                s_type: ST_SUBMIT_INFO,
                p_next: std::ptr::null(),
                wait_count: 1,
                wait_semaphores: &self.slots[index].acquire,
                wait_stages: &wait_stage,
                command_buffer_count: 1,
                command_buffers: &self.slots[index].command,
                signal_count: 1,
                signal_semaphores: &self.slots[index].render,
            };
            if !ok((self.stack.fns.queue_submit)(
                self.stack.queue,
                1,
                &submit,
                self.slots[index].fence,
            )) {
                return Presented::DeviceLost;
            }
            self.slots[index].in_flight = true;
            // the same envelope every tier wears: the shell's
            // pre-present rides before the WSI commit, the note after
            if !pre(scale) {
                return Presented::Ok;
            }
            let handle = self.swapchain.as_ref().map_or(0, |swapchain| swapchain.handle);
            let present = PresentInfo {
                s_type: ST_PRESENT_INFO_KHR,
                p_next: std::ptr::null(),
                wait_count: 1,
                wait_semaphores: &self.slots[index].render,
                swapchain_count: 1,
                swapchains: &handle,
                image_indices: &image_index,
                results: std::ptr::null_mut(),
            };
            let wsi = self.stack.wsi.as_ref().expect("a window stack keeps its WSI");
            let presented = (wsi.queue_present)(self.stack.queue, &present);
            match presented {
                VK_SUCCESS => {}
                VK_ERROR_OUT_OF_DATE_KHR => {
                    // accepted but stale — the next frame rebuilds
                    let _ = self.recreate_swapchain(physical);
                }
                VK_SUBOPTIMAL_KHR => {
                    // a rotated phone under an identity transform says
                    // this every frame; only a moved extent means it
                    if self.extent_stale() {
                        let _ = self.recreate_swapchain(physical);
                    }
                }
                VK_ERROR_SURFACE_LOST_KHR => return Presented::SurfaceLost,
                VK_ERROR_DEVICE_LOST => return Presented::DeviceLost,
                _ => return Presented::Ok,
            }
        }
        post();
        self.retained = Some((display.clone(), physical, scale, canvas));
        Presented::Ok
    }

    fn recreate_swapchain(&mut self, wanted: (usize, usize)) -> bool {
        unsafe {
            (self.stack.fns.device_wait_idle)(self.stack.device);
        }
        for slot in &mut self.slots {
            slot.in_flight = false;
        }
        let old = self.swapchain.as_ref().map_or(0, |swapchain| swapchain.handle);
        let Some(fresh) = build_swapchain(
            &self.stack,
            self.stack.surface,
            (wanted.0 as u32, wanted.1 as u32),
            old,
            self.translucent,
        ) else {
            return false;
        };
        if let Some(mut stale) = self.swapchain.take() {
            destroy_swapchain(&self.stack, &mut stale);
        }
        self.swapchain = Some(fresh);
        self.retained = None;
        true
    }

    /// Whether the surface's extent moved away from the swapchain's —
    /// the one `SUBOPTIMAL` that means a rebuild.
    fn extent_stale(&self) -> bool {
        // on the phone the shell says when the window moved (`resize`),
        // and the surface's own answer lags a rotation
        if self.stack.door == Some(Door::Android) {
            return false;
        }
        let Some(swapchain) = self.swapchain.as_ref() else { return false };
        let Some(wsi) = self.stack.wsi.as_ref() else { return false };
        let mut capabilities = unsafe { std::mem::zeroed::<SurfaceCapabilities>() };
        let asked = unsafe {
            (wsi.surface_capabilities)(self.stack.physical, self.stack.surface, &mut capabilities)
        };
        ok(asked)
            && capabilities.current_extent[0] != u32::MAX
            && (capabilities.current_extent[0], capabilities.current_extent[1])
                != swapchain.extent
    }
}

/// Whether a frame of `physical` pixels needs a new swapchain, on `door`,
/// over one built for `asked`.
///
/// Only a surface that takes its size from its swapchain moves this way:
/// Wayland's. Its `currentExtent` is `0xFFFFFFFF` for the window's whole
/// life and no `OUT_OF_DATE` ever comes, so a configure the shell took — a
/// tile, a drag, fullscreen, a new scale — reaches the swapchain only
/// through the size of the next frame. Missed, the window keeps its first
/// size and the compositor centres it in black (T2-BUNNY-251). X11 says a
/// move through the surface's own extent (`extent_stale`, `OUT_OF_DATE`),
/// and Android's shell calls [`VkPresenter::resize`].
fn moved(door: Option<Door>, asked: (u32, u32), physical: (usize, usize)) -> bool {
    door == Some(Door::Wayland) && (asked.0 as usize, asked.1 as usize) != physical
}

// MARK: - The surface, and the presenter's life

/// One surface over the shell's window — the door's own creator.
fn create_surface_raw(
    instance: Instance,
    wsi: &WsiFns,
    source: SurfaceSource,
) -> Result<SurfaceKHR, String> {
    let mut surface: SurfaceKHR = 0;
    let made = unsafe {
        match source {
            SurfaceSource::Wayland { display, surface: wl_surface } => {
                let info = WaylandSurfaceCreateInfo {
                    s_type: ST_WAYLAND_SURFACE_CREATE_KHR,
                    p_next: std::ptr::null(),
                    flags: 0,
                    display,
                    surface: wl_surface,
                };
                let create = wsi.create_wayland_surface.ok_or("no wayland WSI")?;
                create(instance, &info, std::ptr::null(), &mut surface)
            }
            SurfaceSource::Xcb { connection, window } => {
                let info = XcbSurfaceCreateInfo {
                    s_type: ST_XCB_SURFACE_CREATE_KHR,
                    p_next: std::ptr::null(),
                    flags: 0,
                    connection,
                    window,
                };
                let create = wsi.create_xcb_surface.ok_or("no xcb WSI")?;
                create(instance, &info, std::ptr::null(), &mut surface)
            }
            SurfaceSource::Android { window } => {
                let info = AndroidSurfaceCreateInfo {
                    s_type: ST_ANDROID_SURFACE_CREATE_KHR,
                    p_next: std::ptr::null(),
                    flags: 0,
                    window,
                };
                let create = wsi.create_android_surface.ok_or("no android WSI")?;
                create(instance, &info, std::ptr::null(), &mut surface)
            }
        }
    };
    if !ok(made) {
        return Err("no WSI surface".into());
    }
    Ok(surface)
}

fn destroy_surface_raw(wsi: Option<&WsiFns>, instance: Instance, surface: SurfaceKHR) {
    if surface == 0 {
        return;
    }
    if let Some(wsi) = wsi {
        unsafe { (wsi.destroy_surface)(instance, surface, std::ptr::null()) };
    }
}

fn surface_formats(
    wsi: &WsiFns,
    physical: PhysicalDevice,
    surface: SurfaceKHR,
) -> Vec<SurfaceFormat> {
    unsafe {
        let mut count = 0;
        (wsi.surface_formats)(physical, surface, &mut count, std::ptr::null_mut());
        let mut formats = vec![SurfaceFormat::default(); count.max(1) as usize];
        (wsi.surface_formats)(physical, surface, &mut count, formats.as_mut_ptr());
        formats.truncate(count as usize);
        formats
    }
}

/// The format law: `B8G8R8A8_UNORM` where the surface offers it (the
/// desktop's habit), else `R8G8B8A8_UNORM` (the phone's), and NEVER
/// sRGB — the instance colours are straight RGBA bytes, and the
/// attachment's format alone decides their order.
fn pick_surface_format(
    wsi: &WsiFns,
    physical: PhysicalDevice,
    surface: SurfaceKHR,
) -> Option<u32> {
    let offered = surface_formats(wsi, physical, surface);
    [FORMAT_B8G8R8A8_UNORM, FORMAT_R8G8B8A8_UNORM]
        .into_iter()
        .find(|wanted| offered.iter().any(|format| format.format == *wanted))
}

impl VkPresenter {
    /// Instance, device, pipelines, the surface over `source` and a
    /// swapchain at `size` (device pixels). `None` = the tier refuses,
    /// and one line on stderr says why. `scene` = the window is a scene
    /// of the shell's own chrome, with the 8-point corner mask.
    pub fn install(source: SurfaceSource, size: (u32, u32), scene: bool) -> Option<VkPresenter> {
        VkPresenter::install_on(source, size, scene, false)
    }

    /// [`VkPresenter::install`] for a window the system composites by
    /// its own alpha: one whose background resolved to clear or blurred.
    ///
    /// The swapchain asks its surface to read premultiplied alpha, each
    /// frame clears to the canvas multiplied by its own alpha, the
    /// rounding the raster starts a translucent bitmap from, and a
    /// background that replaces what is under it takes the paint away
    /// instead of painting the canvas. The house blend does not change:
    /// straight source over a premultiplied destination stays
    /// premultiplied. A pane of glass alone takes a blend of its own on
    /// such a window, and with it the place of what it covers; that
    /// blend needs `dualSrcBlend`, and a device without it lays the pane
    /// over the ground as before.
    ///
    /// `None` also where the surface cannot composite by alpha. The
    /// tier then refuses instead of showing the window opaque, and the
    /// shell steps down the ladder.
    pub fn install_translucent(
        source: SurfaceSource,
        size: (u32, u32),
        scene: bool,
    ) -> Option<VkPresenter> {
        VkPresenter::install_on(source, size, scene, true)
    }

    fn install_on(
        source: SurfaceSource,
        size: (u32, u32),
        scene: bool,
        translucent: bool,
    ) -> Option<VkPresenter> {
        let stack =
            VkStack::create(VkTarget::Window(Door::of(source)), Some(source), translucent)?;
        let Some(swapchain) = build_swapchain(&stack, stack.surface, size, 0, translucent) else {
            eprintln!("bunny_ui vk: no swapchain — stepping down the ladder");
            return None;
        };
        let slots = [
            VkSlot::create(&stack)?,
            VkSlot::create(&stack)?,
            VkSlot::create(&stack)?,
        ];
        Some(VkPresenter {
            stack,
            swapchain: Some(swapchain),
            scene,
            translucent,
            slots,
            cursor: 0,
            atlas: RunAtlas::new(),
            ground: VkGround::new(),
            batches: FrameBatches::default(),
            retained: None,
            glass: None,
            world: world::VkWorld::new(),
        })
    }

    /// The window changed size under the swapchain — the phone tells
    /// the shell, and Vulkan may never say `OUT_OF_DATE` for it. `false`
    /// = nothing to do (detached, or the same size already).
    pub fn resize(&mut self, size: (u32, u32)) -> bool {
        match self.swapchain.as_ref() {
            Some(swapchain) if swapchain.extent != size => {}
            _ => return false,
        }
        self.recreate_swapchain((size.0 as usize, size.1 as usize))
    }

    /// Forgets the retained frame, so the NEXT present cannot skip —
    /// the ack road's skip-breaker, same contract as the gl tier's.
    pub fn invalidate(&mut self) {
        self.retained = None;
    }

    /// The system stopped serving the background the window was
    /// installed for (a compositor took its blur away): from the next
    /// frame the target is filled as an opaque window fills it. The
    /// swapchain keeps its alpha channel, and every pixel in it is solid
    /// once the shell hands a solid canvas.
    pub fn stand_opaque(&mut self) {
        self.translucent = false;
        self.retained = None;
    }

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

    /// The window is going away: waits for the device, destroys the
    /// swapchain and the surface. The device, the pipelines, the atlas
    /// and every texture stay for the window that comes next.
    pub fn detach_surface(&mut self) {
        unsafe {
            (self.stack.fns.device_wait_idle)(self.stack.device);
        }
        for slot in &mut self.slots {
            slot.in_flight = false;
        }
        if let Some(mut swapchain) = self.swapchain.take() {
            destroy_swapchain(&self.stack, &mut swapchain);
        }
        destroy_surface_raw(self.stack.wsi.as_ref(), self.stack.instance, self.stack.surface);
        self.stack.surface = 0;
        self.retained = None;
    }

    /// A new window on the same device — the phone's, back from the
    /// background. `false` = the surface or its swapchain refused, and
    /// the presenter stays detached.
    pub fn attach_surface(&mut self, source: SurfaceSource, size: (u32, u32)) -> bool {
        if self.stack.surface != 0 {
            self.detach_surface();
        }
        let Some(wsi) = self.stack.wsi.as_ref() else { return false };
        let surface = match create_surface_raw(self.stack.instance, wsi, source) {
            Ok(surface) => surface,
            Err(reason) => {
                eprintln!("bunny_ui vk: {reason}");
                return false;
            }
        };
        // the format was fixed at build; a surface that does not offer
        // it refuses inside build_swapchain
        self.stack.surface = surface;
        let Some(swapchain) = build_swapchain(&self.stack, surface, size, 0, self.translucent)
        else {
            destroy_surface_raw(self.stack.wsi.as_ref(), self.stack.instance, surface);
            self.stack.surface = 0;
            return false;
        };
        self.swapchain = Some(swapchain);
        self.retained = None;
        true
    }

    /// Whether a surface and its swapchain stand under the presenter.
    pub fn is_attached(&self) -> bool {
        self.stack.surface != 0 && self.swapchain.is_some()
    }

    /// `maxImageDimension2D` — the ceiling a shell's window must keep
    /// under (a texture and a swapchain image share it).
    pub fn max_texture_size(&self) -> u32 {
        self.stack.max_image_2d
    }
}

impl Drop for VkPresenter {
    fn drop(&mut self) {
        // the world's objects first, on an idle device; then the
        // swapchain, then the surface, then the stack lets the device and
        // the instance go; slots and ground images die with the device
        unsafe { (self.stack.fns.device_wait_idle)(self.stack.device) };
        self.world.release(&self.stack);
        self.detach_surface();
    }
}

// MARK: - Offscreen target (parity tests and the bench)

/// A windowless render target: same stack, same pipelines, an image
/// whose readback lines up with the CPU mirror byte for byte — and on
/// this tier the rows come back TOP-FIRST already (NDC points down).
pub struct OffscreenVk {
    stack: VkStack,
    target: ImageHandle,
    target_memory: DeviceMemory,
    framebuffer: Framebuffer,
    readback: BufferHandle,
    readback_memory: DeviceMemory,
    readback_map: *mut u8,
    width: usize,
    height: usize,
    slots: [VkSlot; 3],
    cursor: usize,
    atlas: RunAtlas,
    ground: VkGround,
    batches: FrameBatches,
    /// The scene image and the blur pyramid, made on the first frame
    /// that carries glass.
    glass: Option<VkGlass>,
    world: world::VkWorld,
    /// The target stands for a translucent window: it clears to the
    /// premultiplied canvas and the walk is told of no floor.
    translucent: bool,
}

impl OffscreenVk {
    /// Who renders — the physical device's own name for itself
    /// (`llvmpipe` for lavapipe, on a box without a GPU).
    pub fn device_name(&self) -> String {
        let mut properties = unsafe { std::mem::zeroed::<PhysicalDeviceProperties>() };
        unsafe { (self.stack.fns.get_physical_device_properties)(self.stack.physical, &mut properties) };
        let end = properties.device_name.iter().position(|&byte| byte == 0).unwrap_or(256);
        String::from_utf8_lossy(&properties.device_name[..end]).into_owned()
    }

    pub fn new(width: usize, height: usize) -> Option<OffscreenVk> {
        if width == 0 || height == 0 {
            return None;
        }
        // the harness draws every run a window can make: the erase, and
        // a pane under its own blend where the device has one
        let stack = VkStack::create(VkTarget::Offscreen, None, true)?;
        let (target, target_memory, view) = unsafe {
            let info = ImageCreateInfo {
                s_type: ST_IMAGE_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
                image_type: IMAGE_TYPE_2D,
                format: FORMAT_R8G8B8A8_UNORM,
                extent: [width as u32, height as u32, 1],
                mip_levels: 1,
                array_layers: 1,
                samples: SAMPLE_COUNT_1,
                tiling: IMAGE_TILING_OPTIMAL,
                usage: IMAGE_USAGE_COLOR_ATTACHMENT | IMAGE_USAGE_TRANSFER_SRC,
                sharing: SHARING_MODE_EXCLUSIVE,
                family_count: 0,
                families: std::ptr::null(),
                initial_layout: IMAGE_LAYOUT_UNDEFINED,
            };
            let mut image: ImageHandle = 0;
            if !ok((stack.fns.create_image)(stack.device, &info, std::ptr::null(), &mut image)) {
                return None;
            }
            let mut requirements = std::mem::zeroed::<MemoryRequirements>();
            (stack.fns.get_image_memory_requirements)(stack.device, image, &mut requirements);
            let memory_type = find_memory_type(
                &stack.memory,
                requirements.memory_type_bits,
                MEMORY_PROPERTY_DEVICE_LOCAL,
            )
            .or_else(|| find_memory_type(&stack.memory, requirements.memory_type_bits, 0))?;
            let allocate = MemoryAllocateInfo {
                s_type: ST_MEMORY_ALLOCATE,
                p_next: std::ptr::null(),
                size: requirements.size,
                memory_type,
            };
            let mut memory: DeviceMemory = 0;
            if !ok((stack.fns.allocate_memory)(
                stack.device,
                &allocate,
                std::ptr::null(),
                &mut memory,
            )) {
                return None;
            }
            (stack.fns.bind_image_memory)(stack.device, image, memory, 0);
            let view = stack.view_of(image, FORMAT_R8G8B8A8_UNORM)?;
            (image, memory, view)
        };
        let framebuffer = unsafe {
            let info = FramebufferCreateInfo {
                s_type: ST_FRAMEBUFFER_CREATE,
                p_next: std::ptr::null(),
                flags: 0,
                render_pass: stack.render_pass,
                attachment_count: 1,
                attachments: &view,
                width: width as u32,
                height: height as u32,
                layers: 1,
            };
            let mut framebuffer: Framebuffer = 0;
            if !ok((stack.fns.create_framebuffer)(
                stack.device,
                &info,
                std::ptr::null(),
                &mut framebuffer,
            )) {
                return None;
            }
            framebuffer
        };
        let (readback, readback_memory, readback_map) = stack.buffer(
            (width * height * 4) as u64,
            BUFFER_USAGE_TRANSFER_DST,
            MEMORY_PROPERTY_HOST_VISIBLE | MEMORY_PROPERTY_HOST_COHERENT,
        )?;
        let slots = [
            VkSlot::create(&stack)?,
            VkSlot::create(&stack)?,
            VkSlot::create(&stack)?,
        ];
        Some(OffscreenVk {
            stack,
            target,
            target_memory,
            framebuffer,
            readback,
            readback_memory,
            readback_map,
            width,
            height,
            slots,
            cursor: 0,
            atlas: RunAtlas::new(),
            ground: VkGround::new(),
            batches: FrameBatches::default(),
            glass: None,
            world: world::VkWorld::new(),
            translucent: false,
        })
    }

    /// The target of a window the system composites by its own alpha:
    /// each frame clears to the PREMULTIPLIED canvas, as
    /// [`VkPresenter::install_translucent`] does for a window, and the
    /// bytes read back are the premultiplied bytes
    /// `bunny_ui::raster::rasterize_translucent` paints.
    #[must_use]
    pub fn translucent(mut self) -> OffscreenVk {
        self.translucent = true;
        self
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
        let index = self.cursor;
        self.cursor = (self.cursor + 1) % self.slots.len();
        wait_slot(&self.stack, &mut self.slots[index]);
        self.world.sweep(&self.stack);
        let floor =
            if self.translucent { None } else { bunny_ui::raster::solid_floor(canvas) };
        for attempt in 0..4 {
            self.ground
                .bind_staging(self.slots[index].staging_map, self.slots[index].staging_capacity);
            let mut view = VkGroundView {
                stack: &self.stack,
                ground: &mut self.ground,
                #[cfg(feature = "3d")]
                world: world::VkWorldDoor { stack: &self.stack, world: &mut self.world },
            };
            let walked = build_frame(
                &mut view,
                display,
                scale,
                (self.width, self.height),
                text,
                images,
                &mut self.atlas,
                &mut self.batches,
                floor,
            );
            if self.ground.overflow {
                // the same law as the window's: the arena grows and every
                // entry goes, whatever the walk answered
                let needed = self.ground.staging_capacity * 2;
                drain_all(&self.stack, &mut self.slots);
                if !self.slots[index].grow_staging(&self.stack, needed) {
                    return;
                }
                let mut view = VkGroundView {
                stack: &self.stack,
                ground: &mut self.ground,
                #[cfg(feature = "3d")]
                world: world::VkWorldDoor { stack: &self.stack, world: &mut self.world },
            };
                self.atlas.reset(&mut view, false);
                continue;
            }
            match walked {
                Ok(()) => break,
                Err(AtlasFull) => {
                    if attempt == 3 {
                        eprintln!("bunny_ui vk: atlas overflow survived the resets");
                        break;
                    }
                    // the cheap road first: shelves nobody read for a while
                    // are given back with no drain and no re-raster
                    if attempt == 0 && self.atlas.evict_stale(ATLAS_KEEP_WALKS) > 0 {
                        continue;
                    }
                    drain_all(&self.stack, &mut self.slots);
                    let mut view = VkGroundView {
                stack: &self.stack,
                ground: &mut self.ground,
                #[cfg(feature = "3d")]
                world: world::VkWorldDoor { stack: &self.stack, world: &mut self.world },
            };
                    self.atlas.reset(&mut view, true);
                }
            }
        }
        if !upload_instances(&self.stack, &mut self.slots[index], &self.batches) {
            return;
        }
        if !self.batches.glass.is_empty() && self.glass.is_none() {
            self.glass = self.stack.glass_targets((self.width as u32, self.height as u32));
        }
        let drew = record_frame(
            &self.stack,
            &mut self.ground,
            &self.slots[index],
            self.framebuffer,
            (self.width as u32, self.height as u32),
            if self.translucent { bunny_ui::raster::premultiply(canvas) } else { canvas },
            &self.batches,
            None,
            self.glass.as_ref().filter(|_| !self.batches.glass.is_empty()),
            &mut self.world,
            index,
        );
        #[cfg(feature = "3d")]
        if drew {
            self.atlas.worlds.drawn();
        }
        #[cfg(not(feature = "3d"))]
        let _ = drew;
        // the readback tail rides the same command buffer: the pass
        // ended in TRANSFER_SRC (the offscreen final layout) — copy
        // into the host buffer before the fence signals
        unsafe {
            let region = BufferImageCopy {
                buffer_offset: 0,
                buffer_row_length: 0,
                buffer_image_height: 0,
                aspect: IMAGE_ASPECT_COLOR,
                mip: 0,
                base_layer: 0,
                layer_count: 1,
                image_offset: [0, 0, 0],
                image_extent: [self.width as u32, self.height as u32, 1],
            };
            (self.stack.fns.cmd_copy_image_to_buffer)(
                self.slots[index].command,
                self.target,
                IMAGE_LAYOUT_TRANSFER_SRC,
                self.readback,
                1,
                &region,
            );
            (self.stack.fns.end_command_buffer)(self.slots[index].command);
            let submit = SubmitInfo {
                s_type: ST_SUBMIT_INFO,
                p_next: std::ptr::null(),
                wait_count: 0,
                wait_semaphores: std::ptr::null(),
                wait_stages: std::ptr::null(),
                command_buffer_count: 1,
                command_buffers: &self.slots[index].command,
                signal_count: 0,
                signal_semaphores: std::ptr::null(),
            };
            (self.stack.fns.queue_submit)(
                self.stack.queue,
                1,
                &submit,
                self.slots[index].fence,
            );
            self.slots[index].in_flight = true;
            if wait {
                (self.stack.fns.wait_for_fences)(
                    self.stack.device,
                    1,
                    &self.slots[index].fence,
                    1,
                    u64::MAX,
                );
                self.slots[index].in_flight = false;
            }
        }
    }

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

    #[cfg(test)]
    fn atlas_footprint(&self) -> (usize, u32) {
        self.atlas.footprint()
    }

    /// One world frame drawn by the world pass alone and read back:
    /// premultiplied, sRGB-encoded RGBA8, the top row first — what the
    /// CPU's `soft::draw` gives for the same frame. `None` when the world
    /// pass cannot stand on this device.
    #[cfg(feature = "3d")]
    pub fn world_rgba(&mut self, frame: &std::rc::Rc<bunny_ui::world::WorldFrame>) -> Option<Vec<u8>> {
        self.world_rgba_with(frame, &bunny_ui::image_engine::RawImages::default())
    }

    /// [`OffscreenVk::world_rgba`] with textures, decoded by `images`.
    #[cfg(feature = "3d")]
    pub fn world_rgba_with(&mut self, frame: &std::rc::Rc<bunny_ui::world::WorldFrame>, images: &dyn ImageEngine) -> Option<Vec<u8>> {
        // the first slot's command buffer, on a drained device
        drain_all(&self.stack, &mut self.slots);
        let (command, fence) = (self.slots[0].command, self.slots[0].fence);
        self.world.draw_single(&self.stack, command, fence, frame, images)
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
        drain_all(&self.stack, &mut self.slots);
        let (command, fence) = (self.slots[0].command, self.slots[0].fence);
        self.world.draw_over(&self.stack, command, fence, before, after, shift, rects, &bunny_ui::image_engine::RawImages::default())
    }

    /// How many worlds the last frame drew: a held picture draws none.
    #[cfg(feature = "3d")]
    pub fn world_jobs(&self) -> usize {
        self.batches.box_worlds()
    }

    /// The rendered bytes, R,G,B,A per pixel — rows already top-first
    /// (this tier's NDC points down, the raster's own direction).
    pub fn read_rgba(&self) -> Vec<u8> {
        let len = self.width * self.height * 4;
        let mut bytes = vec![0u8; len];
        unsafe {
            std::ptr::copy_nonoverlapping(self.readback_map, bytes.as_mut_ptr(), len);
        }
        bytes
    }
}

impl Drop for OffscreenVk {
    fn drop(&mut self) {
        drain_all(&self.stack, &mut self.slots);
        self.world.release(&self.stack);
        unsafe {
            (self.stack.fns.destroy_framebuffer)(
                self.stack.device,
                self.framebuffer,
                std::ptr::null(),
            );
            (self.stack.fns.destroy_image)(self.stack.device, self.target, std::ptr::null());
            (self.stack.fns.free_memory)(self.stack.device, self.target_memory, std::ptr::null());
            (self.stack.fns.destroy_buffer)(self.stack.device, self.readback, std::ptr::null());
            (self.stack.fns.free_memory)(
                self.stack.device,
                self.readback_memory,
                std::ptr::null(),
            );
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
        let present = *PRESENT.get_or_init(|| OffscreenVk::new(4, 4).is_some());
        if !present {
            eprintln!("no vulkan device — skipping");
        }
        present
    }

    /// The bar the material must clear, for the renderer under the
    /// test: `gpu` is the mac tier's, measured against the same
    /// rasterizer; `software` is Mesa's lavapipe's, which filters with
    /// 8-bit weights where a GPU keeps more. Measured on llvmpipe 19
    /// (lavapipe IS llvmpipe, and answers the same numbers): the six
    /// single panes within 5 but the frosted one within 9, with up to
    /// 7.9% of channels beyond one step; the stacked pair within 12,
    /// 12.0% beyond. The software bar sits a third above that. A GPU
    /// keeps the bar it always had.
    fn glass_gate(gpu: (u8, f64), software: (u8, f64)) -> (u8, f64) {
        let renderer = OffscreenVk::new(4, 4).map(|vk| vk.device_name()).unwrap_or_default();
        let soft = ["llvmpipe", "lavapipe", "swiftshader"]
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
        let mut gpu = OffscreenVk::new(physical.0, physical.1).expect("offscreen gpu");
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
    fn a_clear_frame_reads_back_the_canvas_color_exactly() {
        if !device_present() {
            return;
        }
        // this test is the ABI smoke: every resolved symbol in the
        // present path runs once — a wrong signature corrupts the
        // readback loudly (the lesson the text engine taught)
        let canvas = Color::hex(0x18181D);
        let mut gpu = OffscreenVk::new(16, 16).expect("offscreen gpu");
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
            OffscreenVk::new(physical.0, physical.1).expect("offscreen gpu").translucent();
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
        let mut gpu = OffscreenVk::new(240, 120).expect("offscreen gpu");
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
        let mut gpu = OffscreenVk::new(640, 800).expect("offscreen gpu");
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
        let mut gpu = OffscreenVk::new(240, 320).expect("offscreen gpu");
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

    /// The committed SPIR-V must be the committed GLSL, compiled: when
    /// the box has the compiler, re-bake and byte-compare — a shader
    /// edited without re-baking fails here on any dev box.
    #[test]
    fn the_committed_spirv_matches_its_source() {
        let compiler = std::process::Command::new("glslangValidator")
            .arg("--version")
            .output();
        if compiler.is_err() {
            eprintln!("no glslangValidator - skipping the drift gate");
            return;
        }
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shaders");
        // one source bakes one blob, or one more per define it is baked with
        let bake = |source: &str, define: Option<&str>, blob: &str| {
            let out = std::env::temp_dir().join(format!("bunny-drift-{blob}"));
            let mut compiler = std::process::Command::new("glslangValidator");
            compiler.arg("-V");
            if let Some(define) = define {
                compiler.arg(format!("-D{define}"));
            }
            let status =
                compiler.arg(base.join(source)).arg("-o").arg(&out).status().expect("the compiler runs");
            assert!(status.success(), "{source} no longer compiles into {blob}");
            let fresh = std::fs::read(&out).expect("the baked file exists");
            let committed = std::fs::read(base.join(blob)).expect("blob");
            assert_eq!(fresh, committed, "{blob} drifted from its source - re-bake it");
            let _ = std::fs::remove_file(out);
        };
        for stage in [
            "rect.vert",
            "rect.frag",
            "sprite.vert",
            "sprite.frag",
            "live.frag",
            "turned.vert",
            "turned.frag",
            "mask.vert",
            "mask.frag",
            "glass.vert",
            "glass.frag",
            "full.vert",
            "blur.frag",
            "blit.frag",
            "world_mesh.vert",
            "world_mesh.frag",
            "world_stepped.frag",
            "world_line.vert",
            "world_line.frag",
            "world_backdrop.vert",
            "world_backdrop.frag",
            "world_shadow.vert",
            "world_composite.frag",
            "world_bloom_down.frag",
            "world_bloom_up.frag",
            "world_bloom_spill.frag",
        ] {
            bake(stage, None, &format!("{stage}.spv"));
        }
        // the pane's fragment is the glass source again, under its define
        bake("glass.frag", Some("PANE"), "glass_pane.frag.spv");
        bake("sprite.frag", Some("PREMULTIPLIED"), "sprite_premultiplied.frag.spv");
    }

    /// The pane's module is not the other glass fragment under a second
    /// name: it names the second output, and the other does not. A box
    /// without the compiler can say this much of the two committed
    /// blobs; the drift gate says the rest where the compiler is.
    #[test]
    fn the_pane_fragment_is_a_module_of_its_own() {
        for (name, blob) in [("glass.frag.spv", GLASS_FRAG_SPV), ("glass_pane.frag.spv", GLASS_PANE_FRAG_SPV)] {
            assert_eq!(blob.len() % 4, 0, "{name} is whole words");
            assert_eq!(&blob[..4], &0x0723_0203u32.to_le_bytes(), "{name} opens with the magic");
        }
        assert_ne!(GLASS_FRAG_SPV, GLASS_PANE_FRAG_SPV);
        // the name of the second output is in the pane's module alone
        let names = |blob: &[u8]| blob.windows(9).any(|window| window == b"out_solid");
        assert!(names(GLASS_PANE_FRAG_SPV) && !names(GLASS_FRAG_SPV));
    }

    #[test]
    fn the_push_range_holds_its_layout() {
        assert_eq!(std::mem::size_of::<Push>(), 60);
        assert_eq!(std::mem::offset_of!(Push, quad), 16);
        assert_eq!(std::mem::offset_of!(Push, round_radii), 32);
        assert_eq!(std::mem::offset_of!(Push, viewport), 48);
    }

    /// A frame with more new text than the staging arena holds: the
    /// arena grows and the walk runs again — and every run the first
    /// walk placed in the atlas must be uploaded by the second, or the
    /// text is a hole. Twelve long runs at 3× are 6.6 MB against 4.
    #[test]
    fn a_frame_past_the_staging_arena_still_paints_every_run() {
        if !device_present() {
            return;
        }
        let line = "abcdefghij".repeat(12);
        let rows: Vec<String> = (0..12).map(|index| format!("{index}{line}")).collect();
        let root = vstack!(for_each(rows, |row: &String| row.clone(), |row| text(row.clone())))
            .padding_length(4.0)
            .background_color(Color::hex(0xFFFFFF));
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: 1000.0, height: 260.0 }, 3, Color::CANVAS);
        assert!(
            gpu == cpu,
            "text past the staging arena diverged (max channel delta {})",
            max_channel_delta(&gpu, &cpu)
        );
    }

    /// A picture larger than the staging arena: the walk cannot stage
    /// its dedicated texture and says so as `AtlasFull` — which is the
    /// ARENA's fault, and the arena must grow, or the picture is a hole
    /// after four resets. 1200×900 RGBA is 4.3 MB against 4.
    #[test]
    fn a_picture_past_the_staging_arena_still_paints() {
        if !device_present() {
            return;
        }
        let (width, height) = (1200u32, 900u32);
        let rgba: Vec<u8> = (0..width * height)
            .flat_map(|index| {
                let x = (index % width) as u8;
                let y = (index / width) as u8;
                [x, y, x ^ y, 255]
            })
            .collect();
        let picture = ImageSource::rgba(77, (width, height), rgba);
        let root = image(picture).resizable().frame(width as f64, height as f64);
        let (gpu, cpu) =
            scene_bytes(&root, Size { width: width as f64, height: height as f64 }, 1, Color::CANVAS);
        assert!(
            gpu == cpu,
            "a picture past the staging arena diverged (max channel delta {})",
            max_channel_delta(&gpu, &cpu)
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
            let mut gpu = OffscreenVk::new(width, height).expect("offscreen gpu");
            gpu.present_wait(&display, 2, Color::CANVAS, &PixelFont, &RawImages::default());
            let (worst, share) = glass_gate((3, 0.005), (12, 0.10));
            assert_glass_close(&gpu.read_rgba(), &cpu, worst, share, label);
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

    /// A pane over a ground that is not solid takes the place of what it
    /// covers, on this tier by the pane's own blend as in the raster: the
    /// alpha it leaves is the tint over the blurred ground, once. A
    /// device with no `dualSrcBlend` keeps the house blend for its panes
    /// and has no such picture to show, so it skips.
    #[test]
    fn the_material_takes_its_place_over_a_clear_ground() {
        if !device_present() {
            return;
        }
        use bunny_ui::layout::Glass;
        if !OffscreenVk::new(4, 4).is_some_and(|gpu| gpu.stack.pane_blend) {
            eprintln!("no dualSrcBlend on this device — skipping");
            return;
        }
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
        // lavapipe answers within 8, with 8.3% of channels beyond one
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

    /// A Wayland window that moved — a tile, a drag, fullscreen, a new
    /// scale — rebuilds its swapchain at the frame's size; nothing else
    /// on that door would ever say it moved (T2-BUNNY-251).
    #[test]
    fn a_wayland_frame_at_a_new_size_rebuilds_the_swapchain() {
        let tiled = (816, 986);
        assert!(moved(Some(Door::Wayland), tiled, (1680, 1050)), "fullscreen");
        assert!(moved(Some(Door::Wayland), tiled, (1632, 1972)), "a new scale");
        assert!(moved(Some(Door::Wayland), tiled, (816, 900)), "one axis is enough");
        assert!(!moved(Some(Door::Wayland), tiled, (816, 986)), "the same size is the same swapchain");
    }

    /// The ask is compared, not the extent: a size the surface clamped is
    /// built once and then kept, rather than rebuilt on every frame.
    #[test]
    fn an_ask_already_built_is_kept_whatever_the_surface_made_of_it() {
        let beyond = (40_000, 1050);
        assert!(!moved(Some(Door::Wayland), (40_000, 1050), beyond));
    }

    /// The other doors are told another way — X11 by the surface's own
    /// extent, Android by its shell — and an offscreen stack has no
    /// surface at all: none of them rebuild here.
    #[test]
    fn only_a_surface_sized_by_its_swapchain_follows_the_frame() {
        for door in [Some(Door::Xcb), Some(Door::Android), None] {
            assert!(!moved(door, (816, 986), (1680, 1050)));
        }
    }

    const OPAQUE: u32 = COMPOSITE_ALPHA_OPAQUE;
    const PREMULTIPLIED: u32 = COMPOSITE_ALPHA_PREMULTIPLIED;
    const POSTMULTIPLIED: u32 = COMPOSITE_ALPHA_POSTMULTIPLIED;
    const INHERIT: u32 = COMPOSITE_ALPHA_INHERIT;
    const DOORS: [Option<Door>; 3] = [Some(Door::Xcb), Some(Door::Wayland), Some(Door::Android)];

    /// The four bits are `VkCompositeAlphaFlagBitsKHR` as the header
    /// numbers them. Mesa's Wayland surface offers opaque and
    /// premultiplied, 0x1 and 0x2: a premultiplied read as 0x4 finds
    /// nothing there, and a translucent window is refused for it.
    #[test]
    fn the_composite_alpha_bits_are_the_headers() {
        assert_eq!([OPAQUE, PREMULTIPLIED, POSTMULTIPLIED, INHERIT], [0x1, 0x2, 0x4, 0x8]);
        assert_eq!(
            pick_composite(0x1 | 0x2, true, Some(Door::Wayland)),
            Some(0x2),
            "what Mesa's Wayland surface offers serves a translucent window"
        );
    }

    /// An opaque target asks what it always asked: the first the surface
    /// offers of opaque and inherit, on every door, then a multiplied
    /// alpha where the surface names nothing else, and opaque when it
    /// names none at all.
    #[test]
    fn an_opaque_target_keeps_the_order_it_always_had() {
        for door in DOORS {
            assert_eq!(pick_composite(OPAQUE | PREMULTIPLIED, false, door), Some(OPAQUE));
            assert_eq!(pick_composite(OPAQUE | INHERIT, false, door), Some(OPAQUE));
            assert_eq!(pick_composite(INHERIT | PREMULTIPLIED, false, door), Some(INHERIT));
            assert_eq!(pick_composite(INHERIT | POSTMULTIPLIED, false, door), Some(INHERIT));
            assert_eq!(pick_composite(PREMULTIPLIED, false, door), Some(PREMULTIPLIED));
            assert_eq!(pick_composite(POSTMULTIPLIED, false, door), Some(POSTMULTIPLIED));
            assert_eq!(pick_composite(0, false, door), Some(OPAQUE));
        }
    }

    /// A translucent target holds premultiplied pixels, and asks the
    /// surface to read them so wherever the surface can.
    #[test]
    fn a_translucent_target_asks_for_premultiplied_alpha() {
        for door in DOORS {
            assert_eq!(pick_composite(OPAQUE | PREMULTIPLIED, true, door), Some(PREMULTIPLIED));
            assert_eq!(
                pick_composite(OPAQUE | INHERIT | PREMULTIPLIED, true, door),
                Some(PREMULTIPLIED)
            );
        }
    }

    /// Inherit is an answer on the X11 door alone, where a compositing
    /// manager reads the window's 32-bit visual as premultiplied. On the
    /// other doors it says nothing about the alpha.
    #[test]
    fn a_translucent_target_inherits_on_the_x11_door_alone() {
        assert_eq!(pick_composite(OPAQUE | INHERIT, true, Some(Door::Xcb)), Some(INHERIT));
        assert_eq!(pick_composite(OPAQUE | INHERIT, true, Some(Door::Wayland)), None);
        assert_eq!(pick_composite(OPAQUE | INHERIT, true, Some(Door::Android)), None);
    }

    /// A surface that composites opaque alone refuses a translucent
    /// target, so the shell steps down the ladder: an opaque swapchain
    /// would show a window that asked to be clear as a solid one. A
    /// surface that reads its pixels as post-multiplied refuses too: the
    /// frame is premultiplied.
    #[test]
    fn a_surface_with_no_alpha_refuses_a_translucent_target() {
        for door in DOORS {
            assert_eq!(pick_composite(OPAQUE, true, door), None);
            assert_eq!(pick_composite(OPAQUE | POSTMULTIPLIED, true, door), None);
            assert_eq!(pick_composite(0, true, door), None);
        }
        assert_eq!(pick_composite(OPAQUE | INHERIT, true, None), None, "no door, no inherit");
    }
}
