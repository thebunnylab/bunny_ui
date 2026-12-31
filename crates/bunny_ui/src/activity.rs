//! Work the system is asked to let a window do that nobody sees.

/// Work of the app that goes on until this is dropped, whether a window of it is seen or not. A system may give an app
/// next to no time once all its windows are covered or minimised; the Mac does. Hold one only while somebody waits for
/// what the app does, as it costs the battery. On this target it asks for nothing.
#[derive(Debug)]
#[must_use = "the work ends when this is dropped"]
pub struct Activity(());

impl Activity {
    /// Begins the work; `reason` is what the system's tools say of it.
    pub fn begin(_reason: &str) -> Self {
        Self(())
    }
}
