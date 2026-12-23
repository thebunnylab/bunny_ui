//! Start the app from an ordinary `main` on every platform.
//!
//! ```no_run
//! use bunny_ui::prelude::*;
//!
//! fn home() -> impl View {
//!     text("Hello")
//! }
//!
//! fn main() {
//!     bunny_ui::run(home);
//! }
//! ```

use bunny_ui_core::layout::Size;

/// What the app asks of its window, where the platform gives it one to
/// shape — the desktop's. A phone hands the app its screen and a page
/// its element, and both leave this unread.
#[derive(Clone, Debug)]
pub struct AppConfig {
    title: Option<String>,
    size: Size,
    update_checks: bool,
    scene_bar: Option<f64>,
}

impl AppConfig {
    /// The window titled after the app, at the house size.
    pub fn new() -> AppConfig {
        AppConfig { title: None, size: Size { width: 1024.0, height: 640.0 }, update_checks: true, scene_bar: None }
    }

    /// The window's title, when it is not the app's name.
    pub fn title(mut self, title: impl Into<String>) -> AppConfig {
        self.title = Some(title.into());
        self
    }

    /// The window's first size, in points.
    pub fn size(mut self, width: f64, height: f64) -> AppConfig {
        self.size = Size { width, height };
        self
    }

    /// Whether the updater checks for a new build by itself: after a
    /// short wait at start, every few hours, and on a return to the app.
    /// On by default. Off, it checks only when the app calls
    /// `bunny_ui::updater::check_now`. It means something only with the
    /// `updater` feature and an updater configuration.
    pub fn check_for_updates(mut self, on: bool) -> AppConfig {
        self.update_checks = on;
        self
    }

    /// The scene runs up to the window's top edge and draws the bar
    /// there, `height` points tall. It means something on macOS only: the
    /// system's bar turns clear, the title is not drawn, and the three
    /// native buttons stand centred in the scene's bar, at its leading
    /// end. Leave [`AppConfig::NATIVE_BUTTONS`] points free for them, and
    /// mark the bar with `.window_drag_region()` so the window moves by
    /// it. Everywhere else the window keeps the system's bar and this
    /// goes unread.
    pub fn scene_title_bar(mut self, height: f64) -> AppConfig {
        self.scene_bar = Some(height);
        self
    }

    /// The room the native buttons take at the leading end of a bar the
    /// scene draws, on macOS.
    pub const NATIVE_BUTTONS: f64 = 80.0;
}

impl Default for AppConfig {
    fn default() -> AppConfig {
        AppConfig::new()
    }
}

/// Starts the app with the default configuration and the given root view factory.
///
/// Call this from `main`. The platform may build the view after startup or
/// build it again during development. Use `bunny run` or `bunny build` to
/// supply the platform entry on Android and the browser loader on the web.
/// Preview and hot reload can run `main` again to get the root view, so
/// keep one-time initialization separate from the app entry.
#[cfg(feature = "shell")]
pub fn run<V: bunny_ui_core::view::View>(root: impl Fn() -> V + 'static) {
    run_with_config(root, AppConfig::new());
}

/// Starts the app with the given root view factory and configuration.
#[cfg(feature = "shell")]
pub fn run_with_config<V: bunny_ui_core::view::View>(
    root: impl Fn() -> V + 'static,
    config: AppConfig,
) {
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "hot", feature = "preview")))]
    if __private::try_capture_mount(&root, &config) {
        return;
    }

    let identity = mount_identity();
    #[cfg(target_arch = "wasm32")]
    {
        let _ = config;
        bunny_ui_core::app::set_identity(identity);
        crate::platform::mount(root());
    }
    #[cfg(not(target_arch = "wasm32"))]
    __private::run(
        identity,
        config,
        root,
        __private::PreviewConfig {
            package: option_env!("BUNNY_APP_PACKAGE").unwrap_or(identity.name),
            manifest_dir: option_env!("BUNNY_APP_MANIFEST_DIR").unwrap_or("."),
        },
        __private::UpdaterSettings {
            product: option_env!("BUNNY_UPDATER_PRODUCT"),
            feed: option_env!("BUNNY_UPDATER_FEED"),
            server: option_env!("BUNNY_UPDATER_SERVER"),
            pubkeys: option_env!("BUNNY_UPDATER_PUBKEYS"),
            channel: option_env!("BUNNY_CHANNEL"),
            version: identity.version,
        },
    );
}

#[cfg(feature = "shell")]
fn mount_identity() -> bunny_ui_core::app::Identity {
    use bunny_ui_core::app::{Identity, identity};

    identity().unwrap_or_else(|| Identity {
        name: option_env!("BUNNY_APP_NAME").unwrap_or_else(default_app_name),
        id: option_env!("BUNNY_APP_ID"),
        version: option_env!("BUNNY_APP_VERSION").unwrap_or(""),
    })
}

#[cfg(all(feature = "shell", not(target_arch = "wasm32")))]
fn default_app_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

    NAME.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|path| path.file_stem().map(|name| name.to_string_lossy().into_owned()))
            .unwrap_or_else(|| String::from("Bunny UI"))
    })
}

#[cfg(all(feature = "shell", target_arch = "wasm32"))]
fn default_app_name() -> &'static str {
    "Bunny UI"
}

/// Starts the app on every platform from one root: `$root` is the
/// function (or closure) that builds the first view, `$config` an
/// [`AppConfig`] — the house one when left out.
///
/// It defines `pub fn run()` at the crate's root — what `main` calls on
/// the desktop and iOS, and what the Android activity runs when the
/// system creates it — and, on the web, the `start` export the page's
/// script boots. Call it once, at the root of the app's library.
///
/// The app's name and id are the ones `bunny` builds with
/// (`[package.metadata.bunny]`); a plain `cargo build` names the app
/// after its package.
#[macro_export]
#[deprecated(note = "call bunny_ui::run(home) or bunny_ui::run_with_config(home, config) from main()")]
macro_rules! app {
    ($root:expr $(,)?) => {
        $crate::app!($root, $crate::AppConfig::new());
    };
    ($root:expr, $config:expr $(,)?) => {
        /// Starts the app: the window on the desktop and iOS, the
        /// activity's content on Android. The web starts from the
        /// page's `start` export instead, and this returns at once.
        pub fn run() {
            $crate::__bunny_app_preview_entry!($root, $config);
            $crate::__private::run(
                $crate::__bunny_identity!(),
                $config,
                $root,
                $crate::__bunny_preview_config!(),
                $crate::__bunny_updater_settings!(),
            )
        }
        $crate::__bunny_entry!(run, $root, $config);
    };
}

/// The app's identity as its OWN crate was built: expanded there, the
/// package's name and version are the app's, and so is what `bunny`
/// set in the environment of that build.
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_identity {
    () => {
        $crate::app::Identity {
            name: match ::core::option_env!("BUNNY_APP_NAME") {
                ::core::option::Option::Some(name) => name,
                ::core::option::Option::None => ::core::env!("CARGO_PKG_NAME"),
            },
            id: ::core::option_env!("BUNNY_APP_ID"),
            version: ::core::env!("CARGO_PKG_VERSION"),
        }
    };
}

/// The app's updater configuration as its OWN crate was built: what
/// `bunny build` set from `[package.metadata.bunny.updater]`, and the
/// app's version.
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_updater_settings {
    () => {
        $crate::__private::UpdaterSettings {
            product: ::core::option_env!("BUNNY_UPDATER_PRODUCT"),
            feed: ::core::option_env!("BUNNY_UPDATER_FEED"),
            server: ::core::option_env!("BUNNY_UPDATER_SERVER"),
            pubkeys: ::core::option_env!("BUNNY_UPDATER_PUBKEYS"),
            channel: ::core::option_env!("BUNNY_CHANNEL"),
            version: ::core::env!("CARGO_PKG_VERSION"),
        }
    };
}

/// Where the app's previews are: its package and manifest directory, as
/// its OWN crate was built — what the preview host scans.
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_preview_config {
    () => {
        $crate::__private::PreviewConfig {
            package: ::core::env!("CARGO_PKG_NAME"),
            manifest_dir: ::core::env!("CARGO_MANIFEST_DIR"),
        }
    };
}

// The entry the target looks up, decided HERE: a cfg inside the expanded
// tokens would test the app's features, not this crate's. Each export
// sits in an anonymous const, out of the app's namespace — the symbol
// is the system's business, not a name the app can collide with.

/// Android: the activity's entry symbol, running `run`.
#[cfg(all(feature = "shell", target_os = "android"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_entry {
    ($run:ident, $root:expr, $config:expr) => {
        const _: () = {
            $crate::platform::activity!($run);
        };
        $crate::__bunny_hot_entry!($root);
    };
}

/// The web: the export the page's script boots, with the element's size
/// and the device pixel ratio.
#[cfg(all(feature = "shell", target_arch = "wasm32"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_entry {
    ($run:ident, $root:expr, $config:expr) => {
        const _: () = {
            #[unsafe(no_mangle)]
            pub extern "C" fn start(width: f64, height: f64, scale: f64) {
                $crate::__private::start(
                    $crate::__bunny_identity!(),
                    $config,
                    $root,
                    width,
                    height,
                    scale,
                )
            }
        };
    };
}

/// The desktop and iOS: `main` calls `run`; only a hot build exports
/// anything.
#[cfg(all(
    feature = "shell",
    any(target_os = "macos", target_os = "ios", target_os = "windows", target_os = "linux")
))]
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_entry {
    ($run:ident, $root:expr, $config:expr) => {
        $crate::__bunny_hot_entry!($root);
    };
}

/// The entries appended to a `main` by the CLI for hot reload and preview.
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_mount_exports {
    ($main:path) => {
        $crate::__bunny_hot_factory!($crate::__private::capture_mount($main).0);
        $crate::__bunny_app_preview_entry!(@mount $main);
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_hot_entry {
    ($root:expr) => {
        $crate::__bunny_hot_factory!($crate::__private::hot::Root::new(($root)()));
    };
}

/// A hot build exports the view factory of this generation.
#[cfg(all(feature = "hot", any(target_os = "macos", target_os = "ios", target_os = "windows", target_os = "linux", target_os = "android")))]
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_hot_factory {
    ($make:expr) => {
        const _: () = {
            fn root() -> $crate::__private::hot::Root {
                $make
            }
            static ENTRY: $crate::__private::hot::Entry = $crate::__private::hot::Entry::new(root);
            #[unsafe(no_mangle)]
            pub fn bunny_hot_entry_v1() -> &'static $crate::__private::hot::Entry {
                &ENTRY
            }
        };
    };
}

/// Any other build exports no generation.
#[cfg(not(all(feature = "hot", any(target_os = "macos", target_os = "ios", target_os = "windows", target_os = "linux", target_os = "android"))))]
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_hot_factory {
    ($make:expr) => {};
}

/// The real app root, with its configured window size, exported beside the
/// marked previews. Feature selection happens in the facade, not the app.
#[cfg(all(feature = "preview", not(target_arch = "wasm32")))]
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_app_preview_entry {
    ($root:expr, $config:expr) => {
        {
            $crate::__bunny_app_preview_entry!(@define $crate::__private::app_output(($root)(), $config));
            // Keep this symbol when the app is an rlib and main calls only run().
            // An unreferenced export in another codegen unit can be dead-stripped.
            let _ = ::core::hint::black_box(bunny_preview__app as fn() -> &'static $crate::__private::hot::preview::PreviewEntry);
        }
    };
    (@mount $main:path) => {
        const _: () = {
            $crate::__bunny_app_preview_entry!(@define {
                let (root, config) = $crate::__private::capture_mount($main);
                $crate::__private::app_output(root, config)
            });
        };
    };
    (@define $make:expr) => {
        fn make() -> $crate::__private::hot::preview::Output {
            $make
        }
        static ENTRY: $crate::__private::hot::preview::PreviewEntry =
            $crate::__private::hot::preview::PreviewEntry::new(
                $crate::__private::hot::preview::Meta {
                    ident: $crate::__private::hot::preview::APP_IDENT,
                    name: "App",
                    scope: "App",
                    example: ::core::env!("CARGO_PKG_NAME"),
                    module: ::core::module_path!(),
                    file: ::core::file!(),
                    line: ::core::line!(),
                },
                make,
            );
        #[allow(non_snake_case, reason = "the reserved symbol is the preview ABI")]
        #[unsafe(no_mangle)]
        pub fn bunny_preview__app() -> &'static $crate::__private::hot::preview::PreviewEntry {
            &ENTRY
        }
    };
}

/// Other builds export no whole-app preview.
#[cfg(not(all(feature = "preview", not(target_arch = "wasm32"))))]
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_app_preview_entry {
    ($($input:tt)*) => {};
}

/// A preview build (`bunny preview`, Studio): what `#[preview]` writes
/// after each marked function — the symbol `$symbol` that answers the
/// preview's entry, in the Rust ABI, like a generation's. `$name`,
/// `$scope` and `$example` are the attribute's string literals; the file,
/// the line and the module are the compiler's, as of the attribute.
#[cfg(all(feature = "preview", not(target_arch = "wasm32")))]
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_preview_entry {
    ($ident:ident, $symbol:ident, $name:expr, $scope:expr, $example:expr $(,)?) => {
        const _: () = {
            fn make() -> $crate::__private::hot::preview::Output {
                $crate::__private::hot::preview::Output::of($ident())
            }
            static ENTRY: $crate::__private::hot::preview::PreviewEntry =
                $crate::__private::hot::preview::PreviewEntry::new(
                    $crate::__private::hot::preview::Meta {
                        ident: ::core::stringify!($ident),
                        name: $name,
                        scope: $scope,
                        example: $example,
                        module: ::core::module_path!(),
                        file: ::core::file!(),
                        line: ::core::line!(),
                    },
                    make,
                );
            // the symbol's spelling is the ABI's, double underscore and all
            #[allow(non_snake_case)]
            #[unsafe(no_mangle)]
            pub fn $symbol() -> &'static $crate::__private::hot::preview::PreviewEntry {
                &ENTRY
            }
        };
    };
}

/// Any other build exports no preview — and keeps the function from
/// reading as dead code, since only a symbol table ever calls it.
#[cfg(not(all(feature = "preview", not(target_arch = "wasm32"))))]
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_preview_entry {
    ($ident:ident, $symbol:ident, $name:expr, $scope:expr, $example:expr $(,)?) => {
        const _: () = {
            let _ = $ident;
        };
    };
}

/// `#[preview]` without the attribute: the same entry, written by hand.
/// `$ident` is the function, `$symbol` the symbol to export (write
/// `bunny_preview__` and the function's name), then the component's
/// name, the scope and this preview's label, as string literals.
///
/// ```ignore
/// fn home() -> impl View { text("Hello") }
/// bunny_ui::declare_preview!(home, bunny_preview__home, "Home", "Screens", "home");
/// ```
#[macro_export]
macro_rules! declare_preview {
    (app, $($rest:tt)*) => {
        ::core::compile_error!(
            "`app` is the App scene's ident, exported by `app!`; rename the preview"
        );
    };
    ($ident:ident, $symbol:ident, $name:expr, $scope:expr, $example:expr $(,)?) => {
        $crate::__bunny_preview_entry!($ident, $symbol, $name, $scope, $example);
    };
}

/// No shell, or a target without one: an app has nowhere to start.
#[cfg(not(all(
    feature = "shell",
    any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "linux",
        target_os = "android",
        target_arch = "wasm32",
    )
)))]
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_entry {
    ($run:ident, $root:expr, $config:expr) => {
        ::core::compile_error!(
            "`bunny_ui::app!` needs the `shell` feature of bunny-ui and a target it has a \
             shell for: macOS, iOS, Windows, Linux, Android or the web"
        );
    };
}

/// What the macro expands to calls, so the app's crate names nothing
/// but `bunny_ui`.
#[doc(hidden)]
pub mod __private {
    use super::AppConfig;
    use bunny_ui_core::app::{Identity, set_identity};
    use bunny_ui_core::view::Views;

    /// Builds the app as a preview without opening its platform window.
    #[cfg(all(feature = "preview", not(target_arch = "wasm32")))]
    pub fn app_output(root: impl Views, config: AppConfig) -> hot::preview::Output {
        hot::preview::Output::of(bunny_ui_core::preview::Preview::new(root).size(config.size.width, config.size.height))
    }

    /// What the app's build said about its updater; every field `None`
    /// when it said nothing.
    #[derive(Clone, Copy, Debug)]
    pub struct UpdaterSettings {
        pub product: Option<&'static str>,
        pub feed: Option<&'static str>,
        pub server: Option<&'static str>,
        pub pubkeys: Option<&'static str>,
        pub channel: Option<&'static str>,
        pub version: &'static str,
    }

    /// The updater, before the window: a Windows update helper launch does
    /// its work and exits here, and an ordinary launch starts the checks
    /// when the build has an updater configuration. A configuration that
    /// is wrong is said on stderr, and the app runs with no updater.
    #[cfg(all(feature = "updater", any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    fn updater_host(settings: UpdaterSettings, checks: bool) {
        if bunny_ui_updater::run_helper_if_asked() {
            std::process::exit(0);
        }
        let build = bunny_ui_updater::BuildSettings {
            product: settings.product,
            feed: settings.feed,
            server: settings.server,
            pubkeys: settings.pubkeys,
            channel: settings.channel,
            version: settings.version,
        };
        match bunny_ui_updater::UpdaterConfig::from_build(&build) {
            Ok(Some(config)) => {
                let schedule =
                    if checks { bunny_ui_updater::Schedule::Automatic } else { bunny_ui_updater::Schedule::Manual };
                bunny_ui_updater::start(config, schedule);
            }
            Ok(None) => {}
            Err(error) => eprintln!("bunny-ui: the updater is off: {error}"),
        }
    }

    #[cfg(not(all(feature = "updater", any(target_os = "macos", target_os = "windows", target_os = "linux"))))]
    fn updater_host(_settings: UpdaterSettings, _checks: bool) {}

    /// The app's package and manifest directory, for the preview host.
    #[derive(Clone, Copy, Debug)]
    pub struct PreviewConfig {
        pub package: &'static str,
        pub manifest_dir: &'static str,
    }

    /// The preview host, when the environment asks for it: never returns
    /// when it runs. Only a `preview` build has one.
    #[cfg(all(feature = "preview", not(target_arch = "wasm32")))]
    fn preview_host(preview: PreviewConfig) {
        use bunny_ui_preview::host::{Config, Mode, serve_with};
        if let Some(mode) = Mode::from_env() {
            serve_with(
                mode,
                engines(),
                Config {
                    package: preview.package.to_string(),
                    manifest_dir: std::path::PathBuf::from(preview.manifest_dir),
                    framework: env!("CARGO_PKG_VERSION"),
                },
                pictures(),
            );
        }
    }

    #[cfg(not(all(feature = "preview", not(target_arch = "wasm32"))))]
    fn preview_host(_preview: PreviewConfig) {}

    /// The engines the preview host renders with: the platform's where
    /// the shell has them, the house ones elsewhere — and the house ones
    /// anywhere under `BUNNY_PREVIEW_ENGINE=house`, the deterministic
    /// pair a snapshot golden is made with on every OS.
    #[cfg(all(feature = "preview", feature = "shell", target_os = "macos"))]
    fn engines() -> bunny_ui_preview::host::Engines {
        if house() {
            return bunny_ui_preview::host::Engines::house();
        }
        bunny_ui_preview::host::Engines {
            text: std::rc::Rc::new(crate::platform::CoreTextEngine::new()),
            images: std::rc::Rc::new(crate::platform::CoreGraphicsImageEngine::new()),
        }
    }

    #[cfg(all(feature = "preview", not(all(feature = "shell", target_os = "macos")), not(target_arch = "wasm32")))]
    fn engines() -> bunny_ui_preview::host::Engines {
        bunny_ui_preview::host::Engines::house()
    }

    /// `BUNNY_PREVIEW_ENGINE=house`: the deterministic engines, and no
    /// door to the platform's views — a golden must be the same on
    /// every OS, and a page's pixels are the platform's.
    #[cfg(all(feature = "preview", feature = "shell", target_os = "macos"))]
    fn house() -> bool {
        std::env::var_os("BUNNY_PREVIEW_ENGINE").is_some_and(|engine| engine == "house")
    }

    /// The door to the pictures of the platform's views: the macOS
    /// shell's offscreen desk, where the shell is the Mac's — and none
    /// under the house engines, where a page stays the placeholder it
    /// is everywhere else.
    #[cfg(all(feature = "preview", feature = "shell", target_os = "macos"))]
    fn pictures() -> Option<Box<dyn bunny_ui_preview::host::Pictures>> {
        if house() {
            return None;
        }
        Some(Box::new(Desk(crate::platform::pictures::Desk::open())))
    }

    #[cfg(all(feature = "preview", not(all(feature = "shell", target_os = "macos")), not(target_arch = "wasm32")))]
    fn pictures() -> Option<Box<dyn bunny_ui_preview::host::Pictures>> {
        None
    }

    /// The macOS desk behind the host's door.
    #[cfg(all(feature = "preview", feature = "shell", target_os = "macos"))]
    struct Desk(crate::platform::pictures::Desk);

    #[cfg(all(feature = "preview", feature = "shell", target_os = "macos"))]
    impl bunny_ui_preview::host::Pictures for Desk {
        fn picture(
            &mut self,
            id: bunny_ui_preview::host::HostId<'_>,
            placement: &bunny_ui_core::layout::HostPlacement,
        ) -> Option<bunny_ui_core::image_engine::ImageSource> {
            self.0.picture(id.scene, placement)
        }

        fn turn(&mut self) -> bool {
            self.0.turn()
        }

        fn busy(&self) -> bool {
            self.0.busy()
        }

        fn sweep(&mut self, alive: &[bunny_ui_preview::host::HostId<'_>]) {
            self.0.sweep(|scene, path| alive.iter().any(|id| id.scene == scene && id.path == path));
        }
    }

    /// The part of hot reload inside the app — and the preview entries a
    /// `preview` build exports.
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "hot", feature = "preview")))]
    pub use bunny_ui_hot as hot;

    #[cfg(all(feature = "shell", not(target_arch = "wasm32"), any(feature = "hot", feature = "preview")))]
    pub use capture::{capture_mount, try_capture_mount};

    #[cfg(all(feature = "shell", not(target_arch = "wasm32"), any(feature = "hot", feature = "preview")))]
    mod capture {
        use std::cell::RefCell;

        use bunny_ui_core::view::Views;

        use super::{AppConfig, hot::Root};

        enum Capture {
            Inactive,
            AwaitingRoot,
            Mounted(Root, AppConfig),
        }

        thread_local! {
            static CAPTURE: RefCell<Capture> = const { RefCell::new(Capture::Inactive) };
        }

        struct Reset;

        impl Drop for Reset {
            fn drop(&mut self) {
                CAPTURE.set(Capture::Inactive);
            }
        }

        /// Runs the app entry to collect what its call to `run` would show.
        pub fn capture_mount(main: fn()) -> (Root, AppConfig) {
            CAPTURE.with_borrow_mut(|capture| {
                assert!(matches!(capture, Capture::Inactive), "cannot collect the app root recursively");
                *capture = Capture::AwaitingRoot;
            });
            let _reset = Reset;
            main();
            let Capture::Mounted(root, config) = CAPTURE.replace(Capture::Inactive) else {
                panic!("main() must call bunny_ui::run or bunny_ui::run_with_config to provide the app root");
            };
            (root, config)
        }

        /// Captures a configured view instead of opening a window during development.
        pub fn try_capture_mount<V: Views>(root: &impl Fn() -> V, config: &AppConfig) -> bool {
            CAPTURE.with_borrow_mut(|capture| match capture {
                Capture::Inactive => false,
                Capture::AwaitingRoot => {
                    *capture = Capture::Mounted(Root::new(root()), config.clone());
                    true
                }
                Capture::Mounted(_, _) => panic!("main() can only mount one app root"),
            })
        }
    }

    /// The app's window, with the bar the app asked for.
    #[cfg(all(feature = "shell", target_os = "macos"))]
    fn open(title: &str, config: &AppConfig, root: impl Views) {
        use crate::platform::{Chrome, CoreGraphicsImageEngine, CoreTextEngine, Lights, run_window_chrome};
        use std::rc::Rc;

        /// The diameter macOS draws one button at, and how far the first
        /// stands from the window's edge.
        const BUTTON: f64 = 14.0;
        const INSET: f64 = 16.0;

        let Some(height) = config.scene_bar else {
            return crate::run_window(title, config.size, root);
        };
        let runtime = bunny_ui_core::runtime::Runtime::new()
            .text_engine(Rc::new(CoreTextEngine::new()))
            .image_engine(Rc::new(CoreGraphicsImageEngine::new()));
        let lights = Lights::at(INSET, ((height - BUTTON) / 2.0).max(0.0));
        run_window_chrome(title, config.size, Chrome::SceneAt(lights), runtime, root);
    }

    #[cfg(all(
        feature = "shell",
        any(target_os = "ios", target_os = "windows", target_os = "linux", target_os = "android"),
    ))]
    fn open(title: &str, config: &AppConfig, root: impl Views) {
        crate::run_window(title, config.size, root)
    }

    /// Says who the app is, then opens its window with the first view.
    #[cfg(all(
        feature = "shell",
        any(
            target_os = "macos",
            target_os = "ios",
            target_os = "windows",
            target_os = "linux",
            target_os = "android",
        ),
        not(feature = "hot"),
    ))]
    pub fn run<V: Views>(
        identity: Identity,
        config: AppConfig,
        root: impl FnOnce() -> V,
        preview: PreviewConfig,
        updater: UpdaterSettings,
    ) {
        set_identity(identity);
        // a preview build asked to host: the previews resolve in this
        // very binary, and no window opens
        preview_host(preview);
        updater_host(updater, config.update_checks);
        let title = config.title.clone().unwrap_or_else(|| identity.name.to_string());
        open(&title, &config, root())
    }

    /// A hot build: the window opens on the view of the generation
    /// `bunny run` names, and each save brings the next one. The first
    /// view is built again with each generation's code, inside the pass,
    /// so the state it makes is found again — `root` runs more than once.
    #[cfg(all(feature = "shell", all(feature = "hot", any(target_os = "macos", target_os = "ios", target_os = "windows", target_os = "linux", target_os = "android"))))]
    pub fn run<V: Views>(
        identity: Identity,
        config: AppConfig,
        root: impl Fn() -> V + 'static,
        preview: PreviewConfig,
        // a hot run is a debug run under `bunny run`: it never replaces
        // itself with a release
        _updater: UpdaterSettings,
    ) {
        set_identity(identity);
        let title = config.title.clone().unwrap_or_else(|| identity.name.to_string());
        // Android names no folder an app may write but the activity's own
        #[cfg(target_os = "android")]
        let scratch = crate::platform::data_dir();
        #[cfg(not(target_os = "android"))]
        let scratch = None;
        let root = hot::start(move || hot::Root::new(root()), scratch);
        // hot is up — the generations `bunny preview` sends load into this
        // process — and a preview build asked to host renders them instead
        // of opening the window
        preview_host(preview);
        open(&title, &config, root)
    }

    /// The page starts from `start`; here there is only the name to say.
    #[cfg(not(all(
        feature = "shell",
        any(
            target_os = "macos",
            target_os = "ios",
            target_os = "windows",
            target_os = "linux",
            target_os = "android",
        )
    )))]
    pub fn run<V: Views>(
        identity: Identity,
        _config: AppConfig,
        _root: impl FnOnce() -> V,
        _preview: PreviewConfig,
        _updater: UpdaterSettings,
    ) {
        set_identity(identity);
    }

    /// The page's entry: who the app is, then the shell on the element
    /// the script measured.
    #[cfg(all(feature = "shell", target_arch = "wasm32"))]
    pub fn start<V: Views>(
        identity: Identity,
        _config: AppConfig,
        root: impl FnOnce() -> V,
        width: f64,
        height: f64,
        scale: f64,
    ) {
        set_identity(identity);
        crate::platform::start(width, height, scale, root())
    }
}
