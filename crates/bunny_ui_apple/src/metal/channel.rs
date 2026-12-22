//! One device and one command queue for a process that asks for it ([`share`]): the window's
//! Metal, its strips and the tiles a page draws on the GPU then all draw through them, so the
//! driver keeps the working memory of one channel, not of one a drawer. Held while anything
//! draws with it, let go of with the last holder. An app that never asks keeps a queue a stack.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use super::{default_device, msg_id_u64, msg_void, sel};
use crate::ffi::Id;

/// The command buffers the queue holds at once, not Metal's 64: the frames under way, a tile the
/// workers draw and one the painting thread does.
const COMMAND_BUFFERS: u64 = 8;

static SHARING: AtomicBool = AtomicBool::new(false);
static CHANNEL: Mutex<Weak<Channel>> = Mutex::new(Weak::new());

/// Has every Metal stack made from now on draw through the process's one device and queue.
pub fn share() {
    SHARING.store(true, Ordering::Relaxed);
}

/// The process's device and queue, retained once each here.
pub struct Channel {
    pub(crate) device: Id,
    pub(crate) queue: Id,
}

// Metal devices and command queues may be used from any thread.
unsafe impl Send for Channel {}
unsafe impl Sync for Channel {}

impl Drop for Channel {
    fn drop(&mut self) {
        unsafe {
            msg_void(self.queue, sel("release"));
            msg_void(self.device, sel("release"));
        }
    }
}

/// The channel, made when nothing holds it, if the app shares one.
pub(crate) fn shared() -> Option<Arc<Channel>> {
    SHARING.load(Ordering::Relaxed).then(open).flatten()
}

/// The channel, made when nothing holds it.
pub(crate) fn open() -> Option<Arc<Channel>> {
    let mut held = CHANNEL.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(channel) = held.upgrade() {
        return Some(channel);
    }
    let device = unsafe { default_device()? };
    let queue = unsafe { msg_id_u64(device, sel("newCommandQueueWithMaxCommandBufferCount:"), COMMAND_BUFFERS) };
    if queue.is_null() {
        unsafe { msg_void(device, sel("release")) };
        return None;
    }
    let channel = Arc::new(Channel { device, queue });
    *held = Arc::downgrade(&channel);
    Some(channel)
}
