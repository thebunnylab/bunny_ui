//! Integer web compositing. Unsupported streams are returned to the CPU executor.

use std::cell::RefCell;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use bunny_ui::render::web::{Lowered, PICTURE_WORDS, Pixmap, Program, Rgba};

use super::*;

struct Owned(NonNull<c_void>);

impl Owned {
    fn new(value: Id) -> Option<Self> {
        NonNull::new(value).map(Self)
    }
    fn id(&self) -> Id {
        self.0.as_ptr()
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            msg_void(self.id(), sel("release"));
        }
    }
}

struct Pool(*mut c_void);

impl Pool {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        unsafe {
            objc_autoreleasePoolPop(self.0);
        }
    }
}

/// The device, queue and compiled kernel every thread draws with, made once a process.
struct Shared {
    device: Owned,
    queue: Owned,
    pipeline: Owned,
}

// SAFETY: Metal devices, command queues and pipeline states may be used from any thread.
unsafe impl Send for Shared {}
// SAFETY: as above; command buffers are made from the queue by each thread on its own.
unsafe impl Sync for Shared {}

impl Shared {
    fn get() -> Result<&'static Self, String> {
        static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();
        SHARED.get_or_init(Self::new).as_ref().map_err(Clone::clone)
    }

    fn new() -> Result<Self, String> {
        let _pool = Pool::new();
        unsafe {
            let device = Owned::new(MTLCreateSystemDefaultDevice()).ok_or("No Metal device")?;
            let queue =
                Owned::new(msg_id(device.id(), sel("newCommandQueue"))).ok_or("No Metal queue")?;
            let mut error = null_mut();
            let library = Owned::new(msg_id_id_id_ptr(
                device.id(),
                sel("newLibraryWithSource:options:error:"),
                ns_string(include_str!("web.metal")),
                null_mut(),
                &mut error,
            ))
            .ok_or_else(|| error_message(error))?;
            let function = Owned::new(msg_id_arg(
                library.id(),
                sel("newFunctionWithName:"),
                ns_string("web_pixels"),
            ))
            .ok_or("No web pixel kernel")?;
            let pipeline = Owned::new(msg_id_id_ptr(
                device.id(),
                sel("newComputePipelineStateWithFunction:error:"),
                function.id(),
                &mut error,
            ))
            .ok_or_else(|| error_message(error))?;
            Ok(Self {
                device,
                queue,
                pipeline,
            })
        }
    }

    /// A buffer of at least `length` bytes: `kept`, or a new one put there.
    fn buffer<'a>(&self, kept: &'a mut Option<(Owned, usize)>, length: usize) -> Option<&'a Owned> {
        if kept.as_ref().is_none_or(|(_, held)| *held < length) {
            *kept = None;
            let buffer = unsafe {
                Owned::new(msg_id_u64_u64(
                    self.device.id(),
                    sel("newBufferWithLength:options:"),
                    length.max(4) as u64,
                    0,
                ))?
            };
            *kept = Some((buffer, length));
        }
        kept.as_ref().map(|(buffer, _)| buffer)
    }
}

/// Buffers past this many bytes are let go after their draw.
const KEPT_BYTES: usize = 8 << 20;

/// Draws of the process that ended in another status than completed, whatever succeeded in
/// between, so that a GPU failing only some draws is found out as well; at `GIVE_UP` of them
/// no stream is offered to the GPU again.
static FAILURES: AtomicUsize = AtomicUsize::new(0);
const GIVE_UP: usize = 3;

/// Pictures written once and sampled by later draws, emptied when full. It holds them weakly:
/// a picture let go elsewhere is not kept alive here, and once none it holds is alive its
/// buffer is let go too.
#[derive(Default)]
struct Arena {
    buffer: Option<(Owned, usize)>,
    used: usize,
    held: Vec<(Weak<Pixmap>, usize)>,
}

impl Arena {
    fn offset(&self, picture: &Arc<Pixmap>) -> Option<usize> {
        // A weak entry keeps its allocation, so no other picture can come to share its address.
        self.held
            .iter()
            .find(|(kept, _)| std::ptr::eq(kept.as_ptr(), Arc::as_ptr(picture)))
            .map(|(_, offset)| *offset)
    }

    /// Forgets the pictures dropped elsewhere, and lets the buffer go when none is left.
    fn trim(&mut self) {
        self.held.retain(|(kept, _)| kept.strong_count() > 0);
        if self.held.is_empty() {
            (self.buffer, self.used) = (None, 0);
        }
    }

    /// Where each of `pictures` starts in the arena, those it lacks written first.
    fn place(&mut self, shared: &Shared, pictures: &[Arc<Pixmap>]) -> Option<Vec<u32>> {
        self.trim();
        if pictures.is_empty() {
            return Some(Vec::new());
        }
        let missing = |arena: &Self| -> usize {
            pictures
                .iter()
                .filter(|picture| arena.offset(picture).is_none())
                .map(|picture| picture.pixels.len())
                .sum()
        };
        let room = self.buffer.as_ref().map_or(0, |(_, bytes)| bytes / 4);
        if self.used + missing(self) > room {
            // A larger buffer starts empty: what it held is written again when drawn again.
            (self.used, self.held) = (0, Vec::new());
            let needed = missing(self);
            if needed > PICTURE_WORDS {
                return None;
            }
            if needed > room {
                self.buffer = None;
                let words = needed.next_power_of_two().clamp(1 << 18, PICTURE_WORDS);
                shared.buffer(&mut self.buffer, words * 4)?;
            }
        }
        let (buffer, bytes) = self.buffer.as_ref()?;
        let room = bytes / 4;
        // SAFETY: the buffer holds `room` words, and no draw reads it now: each is waited for
        // before the next is encoded.
        let words = unsafe {
            let start = NonNull::new(msg_id(buffer.id(), sel("contents")).cast::<u32>())?;
            std::slice::from_raw_parts_mut(start.as_ptr(), room)
        };
        pictures
            .iter()
            .map(|picture| {
                let offset = match self.offset(picture) {
                    Some(offset) => offset,
                    None => {
                        let (offset, length) = (self.used, picture.pixels.len());
                        Program::picture_words(picture, words.get_mut(offset..offset + length)?);
                        self.held.push((Arc::downgrade(picture), offset));
                        self.used += length;
                        offset
                    }
                };
                u32::try_from(offset).ok()
            })
            .collect()
    }
}

/// A thread's way to the shared kernel, with the work, output and picture buffers it keeps.
pub struct Renderer {
    shared: &'static Shared,
    work: Option<(Owned, usize)>,
    output: Option<(Owned, usize)>,
    arena: Arena,
}

impl Renderer {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            shared: Shared::get()?,
            work: None,
            output: None,
            arena: Arena::default(),
        })
    }

    pub fn draw(&mut self, drawing: &Lowered) -> Option<Pixmap> {
        if FAILURES.load(Ordering::Relaxed) >= GIVE_UP {
            return None;
        }
        let program = Program::new(drawing)?;
        let (width, height) = program.size();
        let length = usize::try_from(u64::from(width) * u64::from(height)).ok()?;
        let _pool = Pool::new();
        let pixels: Option<Vec<Rgba>> = self.encode(&program, length).map(|drawn| {
            drawn
                .iter()
                .map(|pixel| {
                    let [r, g, b, a] = pixel.to_le_bytes();
                    Rgba::new(r, g, b, a)
                })
                .collect()
        });
        if pixels.is_none() {
            (self.work, self.output, self.arena) = (None, None, Arena::default());
        }
        for kept in [&mut self.work, &mut self.output] {
            if kept.as_ref().is_some_and(|(_, held)| *held > KEPT_BYTES) {
                *kept = None;
            }
        }
        self.arena.trim();
        let pixels = pixels?;
        Some(Pixmap {
            width,
            height,
            pixels,
        })
    }

    /// Runs `program` into the output buffer and waits for it: the output's pixels.
    fn encode(&mut self, program: &Program, length: usize) -> Option<&[u32]> {
        let shared = self.shared;
        let offsets = self.arena.place(shared, program.pictures())?;
        unsafe {
            let work = shared
                .buffer(&mut self.work, std::mem::size_of_val(program.words()))?
                .id();
            let output = shared.buffer(&mut self.output, length * 4)?.id();
            let destination = NonNull::new(msg_id(work, sel("contents")).cast::<u32>())?;
            std::ptr::copy_nonoverlapping(
                program.words().as_ptr(),
                destination.as_ptr(),
                program.words().len(),
            );
            for &(at, picture) in program.slots() {
                *destination.as_ptr().add(at) = *offsets.get(picture)?;
            }
            let arena = self
                .arena
                .buffer
                .as_ref()
                .map_or(work, |(buffer, _)| buffer.id());
            let command = NonNull::new(msg_id(shared.queue.id(), sel("commandBuffer")))?;
            let encoder = NonNull::new(msg_id(command.as_ptr(), sel("computeCommandEncoder")))?;
            msg_void_id(
                encoder.as_ptr(),
                sel("setComputePipelineState:"),
                shared.pipeline.id(),
            );
            msg_void_id_u64_u64(
                encoder.as_ptr(),
                sel("setBuffer:offset:atIndex:"),
                work,
                0,
                0,
            );
            msg_void_id_u64_u64(
                encoder.as_ptr(),
                sel("setBuffer:offset:atIndex:"),
                output,
                0,
                1,
            );
            msg_void_id_u64_u64(
                encoder.as_ptr(),
                sel("setBuffer:offset:atIndex:"),
                arena,
                0,
                2,
            );
            msg_void_dispatch(
                encoder.as_ptr(),
                sel("dispatchThreadgroups:threadsPerThreadgroup:"),
                MTLSize {
                    width: (length as u64).div_ceil(64),
                    height: 1,
                    depth: 1,
                },
                MTLSize {
                    width: 64,
                    height: 1,
                    depth: 1,
                },
            );
            msg_void(encoder.as_ptr(), sel("endEncoding"));
            msg_void(command.as_ptr(), sel("commit"));
            msg_void(command.as_ptr(), sel("waitUntilCompleted"));
            if msg_u64(command.as_ptr(), sel("status")) != 4 {
                if FAILURES.fetch_add(1, Ordering::Relaxed) + 1 == GIVE_UP {
                    eprintln!(
                        "bunny-web: {GIVE_UP} Metal draws failed; web pages draw on the CPU from now on"
                    );
                }
                return None;
            }
            let source = NonNull::new(msg_id(output, sel("contents")).cast::<u32>())?;
            Some(std::slice::from_raw_parts(source.as_ptr(), length))
        }
    }
}

thread_local! {
    static RENDERER: RefCell<Option<Renderer>> = RefCell::new(Renderer::new().ok());
}

pub fn draw(drawing: &Lowered) -> Option<Pixmap> {
    RENDERER.with(|renderer| renderer.borrow_mut().as_mut()?.draw(drawing))
}
