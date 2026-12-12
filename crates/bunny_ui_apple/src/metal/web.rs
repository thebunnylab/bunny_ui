//! Integer web compositing. Unsupported streams are returned to the CPU executor.

use std::cell::RefCell;
use std::ptr::NonNull;

use bunny_ui::render::web::{Lowered, Pixmap, Program, Rgba};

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

pub struct Renderer {
    device: Owned,
    queue: Owned,
    pipeline: Owned,
}

impl Renderer {
    pub fn new() -> Result<Self, String> {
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

    pub fn draw(&mut self, drawing: &Lowered) -> Option<Pixmap> {
        let program = Program::new(drawing)?;
        let (width, height) = program.size();
        let length = usize::try_from(u64::from(width) * u64::from(height)).ok()?;
        let _pool = Pool::new();
        unsafe {
            let work = Owned::new(msg_id_u64_u64(
                self.device.id(),
                sel("newBufferWithLength:options:"),
                std::mem::size_of_val(program.words()) as u64,
                0,
            ))?;
            let output = Owned::new(msg_id_u64_u64(
                self.device.id(),
                sel("newBufferWithLength:options:"),
                length as u64 * 4,
                0,
            ))?;
            let destination = NonNull::new(msg_id(work.id(), sel("contents")).cast::<u32>())?;
            std::ptr::copy_nonoverlapping(
                program.words().as_ptr(),
                destination.as_ptr(),
                program.words().len(),
            );
            let command = NonNull::new(msg_id(self.queue.id(), sel("commandBuffer")))?;
            let encoder = NonNull::new(msg_id(command.as_ptr(), sel("computeCommandEncoder")))?;
            msg_void_id(
                encoder.as_ptr(),
                sel("setComputePipelineState:"),
                self.pipeline.id(),
            );
            msg_void_id_u64_u64(
                encoder.as_ptr(),
                sel("setBuffer:offset:atIndex:"),
                work.id(),
                0,
                0,
            );
            msg_void_id_u64_u64(
                encoder.as_ptr(),
                sel("setBuffer:offset:atIndex:"),
                output.id(),
                0,
                1,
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
                return None;
            }
            let source = NonNull::new(msg_id(output.id(), sel("contents")).cast::<u32>())?;
            let pixels = std::slice::from_raw_parts(source.as_ptr(), length)
                .iter()
                .map(|pixel| {
                    let [r, g, b, a] = pixel.to_le_bytes();
                    Rgba::new(r, g, b, a)
                })
                .collect();
            Some(Pixmap {
                width,
                height,
                pixels,
            })
        }
    }
}

thread_local! {
    static RENDERER: RefCell<Option<Renderer>> = RefCell::new(Renderer::new().ok());
}

pub fn draw(drawing: &Lowered) -> Option<Pixmap> {
    RENDERER.with(|renderer| renderer.borrow_mut().as_mut()?.draw(drawing))
}
