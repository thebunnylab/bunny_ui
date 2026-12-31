//! Work the system is asked to let the app do while none of its windows is seen: without it a covered or minimised app
//! naps after half a minute, at the lowest priority there is.

use std::ffi::c_void;
use std::ptr::NonNull;

use crate::ffi::{Id, Sel, class, ns_string, sel};

/// `NSActivityUserInitiatedAllowingIdleSystemSleep`: the display and the machine sleep when they would.
const USER_INITIATED: u64 = 0x00FF_FFFF & !(1 << 20);

#[allow(clashing_extern_declarations)]
#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    #[link_name = "objc_msgSend"]
    fn msg_id(obj: Id, sel: Sel) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_u64_id(obj: Id, sel: Sel, a: u64, b: Id) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void_id(obj: Id, sel: Sel, a: Id);
    fn objc_retain(obj: Id) -> Id;
    fn objc_release(obj: Id);
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

/// Work of the app that goes on until this is dropped, whether a window of it is seen or not. A system may give an app
/// next to no time once all its windows are covered or minimised; the Mac does. Hold one only while somebody waits for
/// what the app does, as it costs the battery. Any thread begins one, and any ends it.
#[derive(Debug)]
#[must_use = "the work ends when this is dropped"]
pub struct Activity(Option<NonNull<c_void>>);

// SAFETY: the token is an object nobody else holds, and `NSProcessInfo` takes activities from every thread.
unsafe impl Send for Activity {}
// SAFETY: a shared one gives nothing to do.
unsafe impl Sync for Activity {}

impl Activity {
    /// Begins the work; `reason` is what the system's tools say of it.
    pub fn begin(reason: &str) -> Self {
        // SAFETY: the messages have these signatures, and the pool holds what they return until the token is retained.
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let process = msg_id(class("NSProcessInfo"), sel("processInfo"));
            let token = msg_id_u64_id(process, sel("beginActivityWithOptions:reason:"), USER_INITIATED, ns_string(reason));
            let token = objc_retain(token);
            objc_autoreleasePoolPop(pool);
            Self(NonNull::new(token.cast()))
        }
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        let Some(token) = self.0 else { return };
        // SAFETY: the token is that of `begin`, retained there and ended once.
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let process = msg_id(class("NSProcessInfo"), sel("processInfo"));
            msg_void_id(process, sel("endActivity:"), token.as_ptr().cast());
            objc_release(token.as_ptr().cast());
            objc_autoreleasePoolPop(pool);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_begins_and_ends_on_any_thread() {
        let one = Activity::begin("a test");
        assert!(one.0.is_some());
        std::thread::spawn(move || drop(one)).join().expect("it ends");
        let many: Vec<_> = (0..100).map(|_| Activity::begin("a test")).collect();
        assert!(many.iter().all(|one| one.0.is_some()));
    }
}
