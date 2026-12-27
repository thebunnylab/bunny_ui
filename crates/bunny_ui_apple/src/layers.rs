//! Layers an app keeps itself, for the window to hang where its display
//! list holds a [`bunny_ui::layout::DrawCommand::Hosted`].
//!
//! A [`Surface`] is pixels in an `IOSurface`: any thread writes one that
//! nothing shows yet, and a [`Layer`] on the main thread shows it. The app
//! keeps a tree of layers under a key ([`host`]); the window's presenter
//! puts that tree's root at the box the command names, between what the
//! window draws before it and after it. Every `unsafe` of this border is in
//! this module.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::ffi::{CFRelease, CGPoint, CGRect, CGSize, Id, Sel, class, kill_layer_actions, sel};

/// Web streams drawn by Metal into surfaces, as Chrome's GPU raster draws them.
#[cfg(feature = "web-renderer")]
pub use crate::metal::tiles as gpu;

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceCreate(properties: Id) -> Id;
    fn IOSurfaceSetValue(surface: Id, key: Id, value: Id);
    static kIOSurfaceColorSpace: Id;
    static kIOSurfaceWidth: Id;
    static kIOSurfaceHeight: Id;
    static kIOSurfaceBytesPerElement: Id;
    static kIOSurfacePixelFormat: Id;
    fn IOSurfaceIsInUse(surface: Id) -> u8;
    fn IOSurfaceLock(surface: Id, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(surface: Id, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddress(surface: Id) -> *mut c_void;
    fn IOSurfaceGetBytesPerRow(surface: Id) -> usize;
    fn IOSurfaceGetAllocSize(surface: Id) -> usize;
    fn IOSurfaceSetPurgeable(surface: Id, state: u32, old: *mut u32) -> i32;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> Id;
    fn CGColorSpaceCreateWithName(name: Id) -> Id;
    fn CGColorSpaceCopyPropertyList(space: Id) -> Id;
    static kCGColorSpaceSRGB: Id;
}

#[allow(clashing_extern_declarations)]
#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    #[link_name = "objc_msgSend"]
    fn msg_id(obj: Id, sel: Sel) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void(obj: Id, sel: Sel);
    #[link_name = "objc_msgSend"]
    fn msg_void_id(obj: Id, sel: Sel, a: Id);
    #[link_name = "objc_msgSend"]
    fn msg_void_bool(obj: Id, sel: Sel, a: i8);
    #[link_name = "objc_msgSend"]
    fn msg_void_f64(obj: Id, sel: Sel, a: f64);
    #[link_name = "objc_msgSend"]
    fn msg_void_u64(obj: Id, sel: Sel, a: u64);
    #[link_name = "objc_msgSend"]
    fn msg_void_rect(obj: Id, sel: Sel, a: CGRect);
    #[link_name = "objc_msgSend"]
    fn msg_void_id_u64(obj: Id, sel: Sel, a: Id, b: u64);
    #[link_name = "objc_msgSend"]
    fn msg_id_u64(obj: Id, sel: Sel, a: u64) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void_id_id(obj: Id, sel: Sel, value: Id, key: Id);
}

/// How CA reads a surface's bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tag {
    /// Tagged device RGB: what the native patches have always shown.
    Device,
    /// No colour space: CA shows the bytes as the window's own, as an
    /// uncolormatched Metal layer shows its drawable.
    None,
    /// sRGB: CA converts the bytes to the display's colours, as it does a
    /// Metal layer's drawable (with its own arithmetic, within a level).
    Srgb,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SurfaceFormat {
    Bgra8,
    #[cfg(target_arch = "aarch64")]
    OpaqueRgb10,
}

impl SurfaceFormat {
    fn code(self) -> u32 {
        match self {
            Self::Bgra8 => u32::from_be_bytes(*b"BGRA"),
            #[cfg(target_arch = "aarch64")]
            Self::OpaqueRgb10 => u32::from_be_bytes(*b"w30r"),
        }
    }
}

#[cfg(feature = "web-renderer")]
pub use crate::metal::compositor::{Compositor, Step};

/// Pixels in an `IOSurface`, premultiplied BGRA unless made otherwise.
pub struct Surface {
    pub(crate) raw: Id,
    pub(crate) size: (usize, usize),
    pub(crate) format: SurfaceFormat,
}

// An IOSurface is a thread-safe kernel object; its bytes are reached only
// under its lock, by `write` and `read` below.
unsafe impl Send for Surface {}
unsafe impl Sync for Surface {}

impl Surface {
    /// A premultiplied BGRA surface of `size` pixels, read as `tag` says.
    pub fn bgra(size: (usize, usize), tag: Tag) -> Option<Self> {
        Self::with_format(size, SurfaceFormat::Bgra8, tag)
    }

    pub(crate) fn with_format(size: (usize, usize), format: SurfaceFormat, tag: Tag) -> Option<Self> {
        if size.0 == 0 || size.1 == 0 {
            return None;
        }
        unsafe {
            let properties = msg_id(class("NSMutableDictionary"), sel("dictionary"));
            if properties.is_null() {
                return None;
            }
            for (key, value) in [
                (kIOSurfaceWidth, size.0 as u64),
                (kIOSurfaceHeight, size.1 as u64),
                (kIOSurfaceBytesPerElement, 4),
                (kIOSurfacePixelFormat, u64::from(format.code())),
            ] {
                let number =
                    msg_id_u64(class("NSNumber"), sel("numberWithUnsignedLongLong:"), value);
                msg_void_id_id(properties, sel("setObject:forKey:"), number, key);
            }
            let raw = IOSurfaceCreate(properties);
            if raw.is_null() {
                return None;
            }
            if tag != Tag::None {
                // Match the uncolormatched Metal layer. An untagged IOSurface
                // takes CA's default profile and visibly lightens the patch.
                let space = if tag == Tag::Device {
                    CGColorSpaceCreateDeviceRGB()
                } else {
                    CGColorSpaceCreateWithName(kCGColorSpaceSRGB)
                };
                if space.is_null() {
                    CFRelease(raw);
                    return None;
                }
                let description = CGColorSpaceCopyPropertyList(space);
                CFRelease(space);
                if description.is_null() {
                    CFRelease(raw);
                    return None;
                }
                IOSurfaceSetValue(raw, kIOSurfaceColorSpace, description);
                CFRelease(description);
            }
            note_surface(IOSurfaceGetAllocSize(raw), true);
            Some(Self { raw, size, format })
        }
    }

    /// Its size in pixels.
    pub fn size(&self) -> (usize, usize) {
        self.size
    }

    /// The bytes the system holds for it.
    pub fn allocated_bytes(&self) -> usize {
        unsafe { IOSurfaceGetAllocSize(self.raw) }
    }

    /// Whether the window server still shows it.
    pub fn in_use(&self) -> bool {
        unsafe { IOSurfaceIsInUse(self.raw) != 0 }
    }

    /// Its pixels, all of them opaque, as a picture a GPU reads where they lie: nothing is copied,
    /// and nothing writes the surface while the picture lives.
    pub fn picture(self: &std::sync::Arc<Self>) -> Option<bunny_ui::image_engine::ImageSource> {
        crate::metal::picture_of(self)
    }

    /// Writes its rows under its lock: `fill` gets the bytes, `height`
    /// rows of `stride` bytes each, `width * 4` of them pixels. Only a
    /// surface nothing shows yet is written. False when it could not be
    /// locked.
    pub fn write_with(&self, fill: impl FnOnce(&mut [u8], usize)) -> bool {
        unsafe {
            if IOSurfaceLock(self.raw, 0, null_mut()) != 0 {
                return false;
            }
            let base = IOSurfaceGetBaseAddress(self.raw).cast::<u8>();
            let stride = IOSurfaceGetBytesPerRow(self.raw);
            let valid = !base.is_null() && stride >= self.size.0 * 4;
            if valid {
                fill(std::slice::from_raw_parts_mut(base, stride * self.size.1), stride);
            }
            IOSurfaceUnlock(self.raw, 0, null_mut()) == 0 && valid
        }
    }

    /// Reads its rows under a read-only lock, as [`Surface::write_with`] hands
    /// them. False when it could not be locked.
    pub fn read_with(&self, look: impl FnOnce(&[u8], usize)) -> bool {
        const READ_ONLY: u32 = 1;
        unsafe {
            if IOSurfaceLock(self.raw, READ_ONLY, null_mut()) != 0 {
                return false;
            }
            let base = IOSurfaceGetBaseAddress(self.raw).cast::<u8>();
            let stride = IOSurfaceGetBytesPerRow(self.raw);
            let valid = !base.is_null() && stride >= self.size.0 * 4;
            if valid {
                look(std::slice::from_raw_parts(base, stride * self.size.1), stride);
            }
            IOSurfaceUnlock(self.raw, READ_ONLY, null_mut()) == 0 && valid
        }
    }

    /// Lets the system take its pages when `volatile`, or takes them back;
    /// on taking back, whether its pixels survived.
    pub fn set_volatile(&self, volatile: bool) -> bool {
        const NON_VOLATILE: u32 = 0;
        const VOLATILE: u32 = 1;
        const EMPTY: u32 = 2;
        let mut old = 0;
        let state = if volatile { VOLATILE } else { NON_VOLATILE };
        let done = unsafe { IOSurfaceSetPurgeable(self.raw, state, &raw mut old) } == 0;
        done && old != EMPTY
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        note_surface(self.allocated_bytes(), false);
        unsafe { CFRelease(self.raw) };
    }
}

static SURFACES: AtomicU64 = AtomicU64::new(0);
static SURFACE_BYTES: AtomicU64 = AtomicU64::new(0);

fn note_surface(bytes: usize, made: bool) {
    let bytes = bytes as u64;
    if made {
        SURFACES.fetch_add(1, Ordering::Relaxed);
        SURFACE_BYTES.fetch_add(bytes, Ordering::Relaxed);
    } else {
        SURFACES.fetch_sub(1, Ordering::Relaxed);
        SURFACE_BYTES.fetch_sub(bytes, Ordering::Relaxed);
    }
}

/// What the layers of this process hold, for an app's own accounting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Census {
    /// Surfaces alive and the bytes the system holds for them.
    pub surfaces: (u64, u64),
    /// Of those, the pieces a window draws around and over hosted boxes.
    pub pieces: (u64, u64),
    /// Whether a GPU for those pieces is held, the bytes its device reported at its last drawing,
    /// and how many times one was made and let go of.
    pub gpu: (bool, u64, u64, u64),
}

/// What the layers of this process hold now.
pub fn census() -> Census {
    Census {
        surfaces: (SURFACES.load(Ordering::Relaxed), SURFACE_BYTES.load(Ordering::Relaxed)),
        pieces: crate::metal::piece_census(),
        gpu: crate::metal::strip_census(),
    }
}

/// A `CALayer` of the main thread, with no implicit animation.
pub struct Layer {
    raw: Id,
}

impl Layer {
    /// A layer that shows nothing yet.
    pub fn new() -> Option<Self> {
        unsafe {
            let raw = msg_id(msg_id(class("CALayer"), sel("alloc")), sel("init"));
            if raw.is_null() {
                return None;
            }
            kill_layer_actions(raw);
            Some(Self { raw })
        }
    }

    pub(crate) fn raw(&self) -> Id {
        self.raw
    }

    /// Its box in its parent's points, `(x, y, width, height)`, counted
    /// from the parent's bottom left.
    pub fn set_frame(&self, (x, y, width, height): (f64, f64, f64, f64)) {
        let frame = CGRect {
            origin: CGPoint { x, y },
            size: CGSize { width, height },
        };
        unsafe { msg_void_rect(self.raw, sel("setFrame:"), frame) };
    }

    /// The part of its own space its box shows, `(x, y, width, height)`: a
    /// new corner moves all its sublayers at once, none of them touched.
    pub fn set_bounds(&self, (x, y, width, height): (f64, f64, f64, f64)) {
        let bounds = CGRect {
            origin: CGPoint { x, y },
            size: CGSize { width, height },
        };
        unsafe { msg_void_rect(self.raw, sel("setBounds:"), bounds) };
    }

    /// Its height over its siblings, whatever their order; 0 at first.
    pub fn set_depth(&self, depth: f64) {
        unsafe { msg_void_f64(self.raw, sel("setZPosition:"), depth) };
    }

    /// Shows `surface` over its box, pixel for pixel when the box is the
    /// surface's size at the layer's scale; nothing when `None`. The layer
    /// does not keep the surface alive: its owner does, while it shows.
    pub fn set_contents(&self, surface: Option<&Surface>) {
        let contents = surface.map_or(null_mut(), |surface| surface.raw);
        unsafe { msg_void_id(self.raw, sel("setContents:"), contents) };
    }

    /// Device pixels a point.
    pub fn set_scale(&self, scale: f64) {
        unsafe { msg_void_f64(self.raw, sel("setContentsScale:"), scale) };
    }

    /// Whether every pixel it shows is opaque.
    pub fn set_opaque(&self, opaque: bool) {
        unsafe { msg_void_bool(self.raw, sel("setOpaque:"), i8::from(opaque)) };
    }

    pub fn set_hidden(&self, hidden: bool) {
        unsafe { msg_void_bool(self.raw, sel("setHidden:"), i8::from(hidden)) };
    }

    /// Whether what its sublayers show is cut to its box.
    pub fn set_masks(&self, masks: bool) {
        unsafe { msg_void_bool(self.raw, sel("setMasksToBounds:"), i8::from(masks)) };
    }

    /// Samples its contents with the nearest pixel, never a blend of two:
    /// a surface stretched over a box shows its pixels as they are.
    pub fn set_nearest(&self) {
        unsafe {
            let nearest = crate::ffi::ns_string("nearest");
            msg_void_id(self.raw, sel("setMagnificationFilter:"), nearest);
            msg_void_id(self.raw, sel("setMinificationFilter:"), nearest);
            msg_void_u64(self.raw, sel("setEdgeAntialiasingMask:"), 0);
        }
    }

    /// Puts `child` last among its sublayers, over the others.
    pub fn add(&self, child: &Layer) {
        unsafe { msg_void_id(self.raw, sel("addSublayer:"), child.raw) };
    }

    /// Puts `child` at `index` among its sublayers.
    pub fn insert(&self, child: &Layer, index: usize) {
        unsafe { msg_void_id_u64(self.raw, sel("insertSublayer:atIndex:"), child.raw, index as u64) };
    }

    /// Takes it off the layer it hangs in.
    pub fn detach(&self) {
        unsafe { msg_void(self.raw, sel("removeFromSuperlayer")) };
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        unsafe {
            msg_void(self.raw, sel("removeFromSuperlayer"));
            msg_void_id(self.raw, sel("setContents:"), null_mut());
            msg_void(self.raw, sel("release"));
        }
    }
}

/// Changes made while it lives land on screen together, unanimated, when
/// it drops.
pub struct Transaction(());

impl Transaction {
    pub fn begin() -> Self {
        unsafe {
            let transaction = class("CATransaction");
            msg_void(transaction, sel("begin"));
            msg_void_bool(transaction, sel("setDisableActions:"), 1);
        }
        Self(())
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        unsafe { msg_void(class("CATransaction"), sel("commit")) };
    }
}

/// How a window's Metal drawing is matched to the display it shows on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowColors {
    /// As sRGB, converted to the display's colors: what every window does unless its app asks.
    Srgb,
    /// As the display's own colors, shown as drawn, as layers of untagged surfaces are.
    Display,
}

static WINDOW_COLORS: AtomicU64 = AtomicU64::new(0);

/// Sets how the windows this process opens from now on match their Metal drawing to the display.
pub fn set_window_colors(colors: WindowColors) {
    WINDOW_COLORS.store(u64::from(colors == WindowColors::Display), Ordering::Relaxed);
}

pub(crate) fn window_colors() -> WindowColors {
    if WINDOW_COLORS.load(Ordering::Relaxed) == 0 {
        WindowColors::Srgb
    } else {
        WindowColors::Display
    }
}

static PIECE_TAG: AtomicU64 = AtomicU64::new(0);

/// Sets how the window tags the surfaces of what it draws around and over an app's hosted
/// layers: as the app tags its own.
pub fn set_piece_tag(tag: Tag) {
    PIECE_TAG.store(
        match tag {
            Tag::None => 0,
            Tag::Device => 1,
            Tag::Srgb => 2,
        },
        Ordering::Relaxed,
    );
}

pub(crate) fn piece_tag() -> Tag {
    match PIECE_TAG.load(Ordering::Relaxed) {
        1 => Tag::Device,
        2 => Tag::Srgb,
        _ => Tag::None,
    }
}

static STRIPS: AtomicU64 = AtomicU64::new(0);

/// Lets a window keep what lies around its app's hosted layers on the GPU, drawn by its Metal's
/// shaders into surfaces of those boxes alone, with no window-sized Metal layer, and the GPU let
/// go of while that drawing stays still.
pub fn set_shell_strips(strips: bool) {
    STRIPS.store(u64::from(strips), Ordering::Relaxed);
}

pub(crate) fn shell_strips() -> bool {
    STRIPS.load(Ordering::Relaxed) != 0
}

/// Draws the box `area` (device pixels: left, top, right, bottom) of `display`, the list of a
/// host `physical` pixels large, as the window's Metal draws it, opaque over `canvas`, into
/// `surface`, which is the box's size and which nothing shows: an app's hosted layers then show
/// what only the window's drawing can make, such as a video over a page. False when it cannot be,
/// or when the list holds the window's own glass.
pub fn draw_box(
    display: &bunny_ui::layout::DisplayList,
    scale: usize,
    canvas: bunny_ui::layout::Color,
    physical: (usize, usize),
    area: (usize, usize, usize, usize),
    surface: &Surface,
) -> bool {
    let glass = |command: &bunny_ui::layout::DrawCommand| {
        matches!(command, bunny_ui::layout::DrawCommand::Backdrop { .. })
    };
    !display.iter().any(glass) && crate::metal::draw_box(display, scale, canvas, physical, area, surface)
}

static WHOLE_BRIDGES: AtomicU64 = AtomicU64::new(0);

/// Lets a window made from here on cover all of itself, not only the box that changed, while a
/// whole frame that follows a patch or a scroll waits to land, so no refresh shows two frames at
/// once: a second drawing of the frame, and a canvas the size of the window until it landed.
pub fn set_whole_bridges(whole: bool) {
    WHOLE_BRIDGES.store(u64::from(whole), Ordering::Relaxed);
}

pub(crate) fn whole_bridges() -> bool {
    WHOLE_BRIDGES.load(Ordering::Relaxed) != 0
}

static CPU_AROUND: AtomicU64 = AtomicU64::new(0);

/// Lets a window draw what lies around its app's hosted layers with the CPU
/// backend: such a window lets go of its Metal once it has shown hosted
/// layers for a while.
pub fn set_cpu_around_hosted(cpu: bool) {
    CPU_AROUND.store(u64::from(cpu), Ordering::Relaxed);
}

pub(crate) fn cpu_around_hosted() -> bool {
    CPU_AROUND.load(Ordering::Relaxed) != 0
}

/// What the hosted layers of a key show in a box of device pixels, counted from their root's
/// top left: premultiplied RGBA rows into the buffer, true when they cover all of it opaque.
pub type Under = fn(u64, (usize, usize, usize, usize), &mut [u8]) -> bool;

static UNDER: std::sync::OnceLock<Under> = std::sync::OnceLock::new();

/// Lets the window ask the app what its hosted layers show, so that what it draws over them is
/// blended by its raster: an app that never answers has the system blend it.
pub fn answer_under(under: Under) {
    let _ = UNDER.set(under);
}

pub(crate) fn under(key: u64, area: (usize, usize, usize, usize), out: &mut [u8]) -> bool {
    UNDER.get().is_some_and(|under| under(key, area, out))
}

static BLENDS: AtomicU64 = AtomicU64::new(0);

/// How many hosted frames so far laid pixels of partial alpha over hosted
/// layers, which CA blends with its own arithmetic, not the raster's.
pub fn blends() -> u64 {
    BLENDS.load(Ordering::Relaxed)
}

pub(crate) fn note_blend() {
    BLENDS.fetch_add(1, Ordering::Relaxed);
}

thread_local! {
    static HOSTS: RefCell<HashMap<u64, Layer>> = RefCell::new(HashMap::new());
}

/// Whether a window hangs hosted layers: on the Mac unless the CPU
/// presenter was asked for.
pub fn available() -> bool {
    std::env::var("BUNNY_PRESENT").ok().as_deref() != Some("cpu")
}

/// Runs `with` on the root of the layers kept under `key`, made at the
/// first call: a plain layer whose sublayers are cut to its box, their
/// boxes counted from its bottom left as the Mac counts. The window sets
/// its box.
pub fn host<T>(key: u64, with: impl FnOnce(&Layer) -> T) -> Option<T> {
    HOSTS.with(|hosts| {
        let mut hosts = hosts.borrow_mut();
        let root = match hosts.entry(key) {
            std::collections::hash_map::Entry::Occupied(kept) => kept.into_mut(),
            std::collections::hash_map::Entry::Vacant(free) => {
                let root = Layer::new()?;
                root.set_masks(true);
                free.insert(root)
            }
        };
        Some(with(root))
    })
}

/// Lets go of the layers kept under `key`.
pub fn release(key: u64) {
    let root = HOSTS.with(|hosts| hosts.borrow_mut().remove(&key));
    drop(root);
}

/// Whether any root is kept: a window of an app that hosts nothing never
/// looks through its list for a hosted box.
pub(crate) fn any_hosted() -> bool {
    HOSTS.with(|hosts| !hosts.borrow().is_empty())
}

/// The root kept under `key`, if any, for the presenter to hang.
pub(crate) fn root_of(key: u64) -> Option<Id> {
    HOSTS.with(|hosts| hosts.borrow().get(&key).map(Layer::raw))
}
