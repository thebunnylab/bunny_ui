use super::{Id, c_void, msg_f64, msg_void_id, sel};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) struct Submission(u64);

#[derive(Default)]
pub(super) struct Presentations {
    next: u64,
    shown: Arc<AtomicU64>,
}

impl Presentations {
    pub(super) fn contains(&self, submission: Submission) -> bool {
        self.shown.load(Ordering::Acquire) >= submission.0
    }

    pub(super) unsafe fn submit(&mut self, drawable: Id) -> Submission {
        self.next += 1;
        let submission = Submission(self.next);
        let block = Presented::new(Receipt {
            submission,
            shown: Arc::downgrade(&self.shown),
        });
        unsafe {
            msg_void_id(
                drawable,
                sel("addPresentedHandler:"),
                (&raw const block).cast_mut().cast(),
            );
        }
        submission
    }

    /// Whether the screen may hold `submission` though a later one is not
    /// known to have landed: a layer's first is never reported presented.
    pub(super) fn may_show(&self, submission: Submission) -> bool {
        submission == Submission(1) || self.contains(submission)
    }

    #[cfg(test)]
    pub(super) fn confirm(&self, submission: Submission) {
        self.shown.fetch_max(submission.0, Ordering::Release);
    }
}

#[derive(Clone)]
struct Receipt {
    submission: Submission,
    shown: Weak<AtomicU64>,
}

impl Receipt {
    fn confirm(&self) {
        if let Some(shown) = self.shown.upgrade() {
            shown.fetch_max(self.submission.0, Ordering::Release);
        }
    }
}

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    static _NSConcreteStackBlock: [*const c_void; 32];
}

#[repr(C)]
struct Presented {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: extern "C" fn(*mut Self, Id),
    descriptor: *const Descriptor,
    receipt: Receipt,
}

impl Presented {
    fn new(receipt: Receipt) -> Self {
        Self {
            isa: (&raw const _NSConcreteStackBlock).cast(),
            flags: 1 << 25,
            reserved: 0,
            invoke: presented,
            descriptor: &raw const DESCRIPTOR,
            receipt,
        }
    }
}

#[repr(C)]
struct Descriptor {
    reserved: usize,
    size: usize,
    copy: extern "C" fn(*mut Presented, *const Presented),
    dispose: extern "C" fn(*mut Presented),
}

static DESCRIPTOR: Descriptor = Descriptor {
    reserved: 0,
    size: std::mem::size_of::<Presented>(),
    copy,
    dispose,
};

extern "C" fn copy(destination: *mut Presented, source: *const Presented) {
    // Block_copy has copied borrowed bytes; replace them without dropping that Weak.
    unsafe { (&raw mut (*destination).receipt).write((*source).receipt.clone()) };
}

extern "C" fn dispose(block: *mut Presented) {
    unsafe { std::ptr::drop_in_place(&raw mut (*block).receipt) };
}

extern "C" fn presented(block: *mut Presented, drawable: Id) {
    if !drawable.is_null() && unsafe { msg_f64(drawable, sel("presentedTime")) } > 0.0 {
        unsafe { (*block).receipt.confirm() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" {
        fn _Block_copy(block: *const c_void) -> *mut c_void;
        fn _Block_release(block: *const c_void);
    }

    #[test]
    fn a_native_block_owns_its_receipt_after_the_stack_literal_drops() {
        let presentations = Presentations::default();
        let block = Presented::new(Receipt {
            submission: Submission(1),
            shown: Arc::downgrade(&presentations.shown),
        });
        let copied = unsafe { _Block_copy((&raw const block).cast()) }.cast::<Presented>();
        assert!(!copied.is_null());
        assert_eq!(Arc::weak_count(&presentations.shown), 2);
        drop(block);
        unsafe { (*copied).receipt.confirm() };
        assert!(presentations.contains(Submission(1)));
        unsafe { _Block_release(copied.cast()) };
        assert_eq!(Arc::weak_count(&presentations.shown), 0);
    }

    #[test]
    fn a_later_presented_frame_also_retires_skipped_frames() {
        let presentations = Presentations::default();
        let receipt = |number| Receipt {
            submission: Submission(number),
            shown: Arc::downgrade(&presentations.shown),
        };
        assert!(!presentations.contains(Submission(1)));
        receipt(3).confirm();
        receipt(1).confirm();
        assert!(presentations.contains(Submission(3)));
        assert!(!presentations.contains(Submission(4)));
    }

    #[test]
    fn a_receipt_outlives_the_presenter_without_retaining_it() {
        let presentations = Presentations::default();
        let receipt = Receipt {
            submission: Submission(1),
            shown: Arc::downgrade(&presentations.shown),
        };
        drop(presentations);
        receipt.confirm();
        assert!(receipt.shown.upgrade().is_none());
    }
}
