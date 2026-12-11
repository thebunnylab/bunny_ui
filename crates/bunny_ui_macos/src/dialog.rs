//! The platform's own file dialogs, through the house FFI.
//!
//! A picker is not a view. It is a window the SYSTEM owns, with the
//! reader's sidebar, their recent places, their search and their idea
//! of what a folder looks like — an app that draws its own is a worse
//! one, and it is also the wrong one, because the sandbox grants
//! access through the reader's choice in the platform's panel and
//! nowhere else.
//!
//! **These calls block, and they belong on the MAIN thread.** The
//! panel runs the platform's own modal loop while it is up: the
//! application stays alive and keeps drawing, and this call returns
//! when the reader answers. It is the one place in this shell where
//! blocking is the correct behaviour — there is nothing to do until
//! the answer arrives.
//!
//! ```ignore
//! // in the handler for ⌘O
//! if let Some(folder) = dialog::open_folder("Open a project") {
//!     roots.update(|roots| roots.repoint(folder));
//! }
//! ```

use std::ffi::{CString, c_char, c_void};
use std::path::PathBuf;

use crate::objc_bool::ObjcBool;
use crate::ffi::{Id, Sel, class, sel};

// The panel bridge — msgSend casts in the house pattern, local to the
// messages this module sends.
#[allow(clashing_extern_declarations)]
#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    #[link_name = "objc_msgSend"]
    fn msg_id(obj: Id, sel: Sel) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_cstr(obj: Id, sel: Sel, a: *const c_char) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_u64(obj: Id, sel: Sel, a: u64) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void_id(obj: Id, sel: Sel, a: Id);
    #[link_name = "objc_msgSend"]
    fn msg_void_bool(obj: Id, sel: Sel, a: ObjcBool);
    #[link_name = "objc_msgSend"]
    fn msg_i64(obj: Id, sel: Sel) -> i64;
    #[link_name = "objc_msgSend"]
    fn msg_u64(obj: Id, sel: Sel) -> u64;
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

/// `NSModalResponseOK` — the reader chose. Everything else (cancel,
/// the window closed) is the same answer here: nothing was chosen.
const MODAL_OK: i64 = 1;

/// The reader picks ONE folder. `None` = they cancelled, which is an
/// answer and not a failure.
///
/// `prompt` is the line above the file list — the sentence that says
/// what the folder is FOR ("Open a project", "Choose where to export").
/// An empty one leaves the panel with its own wording.
pub fn open_folder(prompt: &str) -> Option<PathBuf> {
    run(prompt, true, false).into_iter().next()
}

/// The same panel, for ONE file. `None` = cancelled.
pub fn open_file(prompt: &str) -> Option<PathBuf> {
    run(prompt, false, false).into_iter().next()
}

/// The same panel, for as MANY files as the reader selects — a batch of
/// attachments is one trip to the panel, not one trip per file. Empty =
/// cancelled, and the order is the panel's.
pub fn open_files(prompt: &str) -> Vec<PathBuf> {
    run(prompt, false, true)
}

/// The platform's save panel: the reader names the file and picks where
/// it goes, starting from `suggested`. `None` = cancelled. The panel asks
/// before replacing a file that is there, so the path it answers is the
/// reader's to write.
pub fn save_file(prompt: &str, suggested: &str) -> Option<PathBuf> {
    let pool = unsafe { objc_autoreleasePoolPush() };
    let picked = unsafe { run_save_panel(prompt, suggested) };
    unsafe { objc_autoreleasePoolPop(pool) };
    picked
}

unsafe fn run_save_panel(prompt: &str, suggested: &str) -> Option<PathBuf> {
    unsafe {
        let panel = msg_id(class("NSSavePanel"), sel("savePanel"));
        if panel.is_null() {
            return None;
        }
        msg_void_bool(panel, sel("setCanCreateDirectories:"), ObjcBool::YES);
        if let Some(name) = ns_string(suggested) {
            msg_void_id(panel, sel("setNameFieldStringValue:"), name);
        }
        if let Some(message) = ns_string(prompt) {
            msg_void_id(panel, sel("setMessage:"), message);
        }
        if msg_i64(panel, sel("runModal")) != MODAL_OK {
            return None;
        }
        path_of(msg_id(panel, sel("URL")))
    }
}

/// An `NSString` of `text`; `None` for an empty one or one with a NUL.
unsafe fn ns_string(text: &str) -> Option<Id> {
    let text = CString::new(text).ok().filter(|text| !text.as_bytes().is_empty())?;
    let string =
        unsafe { msg_id_cstr(class("NSString"), sel("stringWithUTF8String:"), text.as_ptr()) };
    (!string.is_null()).then_some(string)
}

fn run(prompt: &str, directories: bool, many: bool) -> Vec<PathBuf> {
    // the panel makes a great many temporaries, and this call may be
    // the only thing on the stack: its own pool, drained on the way out
    let pool = unsafe { objc_autoreleasePoolPush() };
    let picked = unsafe { run_panel(prompt, directories, many) };
    unsafe { objc_autoreleasePoolPop(pool) };
    picked
}

unsafe fn run_panel(prompt: &str, directories: bool, many: bool) -> Vec<PathBuf> {
    unsafe {
        let panel = msg_id(class("NSOpenPanel"), sel("openPanel"));
        if panel.is_null() {
            return Vec::new();
        }
        // exactly one of the two: a folder picker or a file picker
        msg_void_bool(panel, sel("setCanChooseDirectories:"), ObjcBool::new(directories));
        msg_void_bool(panel, sel("setCanChooseFiles:"), ObjcBool::new(!directories));
        msg_void_bool(panel, sel("setAllowsMultipleSelection:"), ObjcBool::new(many));
        // the reader can always REACH a folder that is not there yet,
        // which is what makes this the picker a project opener wants
        msg_void_bool(panel, sel("setCanCreateDirectories:"), ObjcBool::new(directories));
        if !prompt.is_empty()
            && let Ok(text) = CString::new(prompt)
        {
            let message =
                msg_id_cstr(class("NSString"), sel("stringWithUTF8String:"), text.as_ptr());
            msg_void_id(panel, sel("setMessage:"), message);
        }
        // the platform's own modal loop: the app keeps drawing behind
        // the panel and this returns when the reader answers
        if msg_i64(panel, sel("runModal")) != MODAL_OK {
            return Vec::new();
        }
        let urls = msg_id(panel, sel("URLs"));
        if urls.is_null() {
            return Vec::new();
        }
        (0..msg_u64(urls, sel("count")))
            .filter_map(|index| path_of(msg_id_u64(urls, sel("objectAtIndex:"), index)))
            .collect()
    }
}

/// The file-system path behind an `NSURL`. A URL that names something
/// other than a file has none, and answers `None`.
unsafe fn path_of(url: Id) -> Option<PathBuf> {
    unsafe {
        if url.is_null() {
            return None;
        }
        let string = msg_id(url, sel("path"));
        if string.is_null() {
            return None;
        }
        let utf8 = msg_id(string, sel("UTF8String")) as *const c_char;
        if utf8.is_null() {
            return None;
        }
        let path = std::ffi::CStr::from_ptr(utf8).to_string_lossy().into_owned();
        (!path.is_empty()).then(|| PathBuf::from(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "objc", kind = "dylib")]
    #[allow(clashing_extern_declarations)]
    unsafe extern "C" {
        #[link_name = "objc_msgSend"]
        fn msg_bool_sel(obj: Id, sel: Sel, a: Sel) -> ObjcBool;
    }

    /// Every message this module sends, asked of the REAL AppKit on
    /// this machine. A hand-written border has no compiler checking
    /// the spelling of a selector, and a misspelled one is silent
    /// until a reader presses the key — so the spelling is the test.
    #[test]
    fn the_panel_answers_every_message_the_module_sends() {
        unsafe {
            let panel = class("NSOpenPanel");
            assert!(!panel.is_null(), "AppKit is linked and NSOpenPanel is there");
            assert_eq!(
                msg_bool_sel(panel, sel("respondsToSelector:"), sel("openPanel")),
                ObjcBool::YES,
                "the class makes one",
            );
            for name in [
                "setCanChooseDirectories:",
                "setCanChooseFiles:",
                "setAllowsMultipleSelection:",
                "setCanCreateDirectories:",
                "setMessage:",
                "runModal",
                "URLs",
            ] {
                assert_eq!(
                    msg_bool_sel(panel, sel("instancesRespondToSelector:"), sel(name)),
                    ObjcBool::YES,
                    "a panel answers `{name}`",
                );
            }
            let save = class("NSSavePanel");
            assert_eq!(
                msg_bool_sel(save, sel("respondsToSelector:"), sel("savePanel")),
                ObjcBool::YES,
                "the save panel class makes one",
            );
            for name in ["setNameFieldStringValue:", "setMessage:", "setCanCreateDirectories:", "runModal", "URL"] {
                assert_eq!(
                    msg_bool_sel(save, sel("instancesRespondToSelector:"), sel(name)),
                    ObjcBool::YES,
                    "a save panel answers `{name}`",
                );
            }
            let url = class("NSURL");
            assert_eq!(
                msg_bool_sel(url, sel("instancesRespondToSelector:"), sel("path")),
                ObjcBool::YES,
                "a URL answers `path`",
            );
        }
    }
}
