//! `bunny_ui` — the typed layer over the `motor` engine.
//!
//! The same instrumented runtime (render tree, `render_stable`,
//! per-site effects), now monomorphic: views are generic values
//! (`VStack<(Text, Button<…>)>`), `body` returns `impl View` and
//! erasure lives only at the borders of real dynamism — [`Erased`] for
//! sheets and `ViewModifier`s, the effect queue and the per-site slots.
//!
//! ```ignore
//! #[derive(Clone, Copy)]
//! struct Counter {
//!     count: State<i32>,
//! }
//!
//! impl Component for Counter {
//!     fn body(self) -> impl View {
//!         vstack!(
//!             text!("count: {}", self.count),
//!             button(text("increment"), move || self.count.add(1)),
//!         )
//!     }
//! }
//! ```
//!
//! Three guarantees from this layer, on top of the engine:
//!
//! - `State<T>` is `Copy` — state-only views derive `Copy` and closures
//!   capture `self` without ceremony, like Swift structs;
//! - `on_change`/`on_receive` sites come from `#[track_caller]` — each
//!   callsite is its own slot, no manual string;
//! - arity in the type ([`Single`]/[`Many`]) — a modifier on a raw tuple
//!   does not compile, instead of silently decorating the wrong node.
//!
//! [`Erased`]: crate::erased::Erased
//! [`Single`]: crate::view::Single
//! [`Many`]: crate::view::Many

#![forbid(unsafe_code)]

pub mod accessibility;
pub mod action;
pub mod angle;
pub mod anim;
pub mod app;
pub mod audio;
pub mod autofill;
pub mod beat;
pub mod bind;
mod blur;
pub mod calendar;
pub mod catalog;
pub mod choice;
pub mod clipboard;
#[cfg(feature = "codec")]
pub mod codec;
pub mod custom;
pub mod date;
pub mod diagnostics;
pub mod dom;
mod dom_flow;
pub mod effects;
pub mod erased;
pub mod ext;
pub mod font_file;
pub mod form;
pub mod glass;
#[cfg(feature = "gpu")]
pub mod gpu;
pub mod host;
pub mod icon;
pub mod image_engine;
pub mod layout;
#[cfg(feature = "canvas")]
pub mod line_chart;
mod loans;
pub mod menu;
pub mod model;
pub mod modifier;
pub mod nav;
pub mod one_of;
pub mod pacing;
mod paranoid;
pub mod presentation;
/// The preview vocabulary — a view with the traits it is shown under (Studio).
pub mod preview;
/// Where a node was written — the sites a tool maps frames to (Studio).
pub mod provenance;
#[cfg(feature = "canvas")]
pub mod raster;
mod reconciler;
mod shapes;
pub mod window;
pub use shapes::{BorderStyle, Stripes};
mod field_history;
mod grapheme;
pub mod picker;
pub mod progress;
pub mod render;
pub mod runtime;
pub mod search_field;
#[cfg(feature = "canvas")]
pub mod slider;
pub mod ssr;
pub mod state_ext;
pub mod stats;
#[cfg(feature = "canvas")]
pub mod stepper;
pub mod tabs;
pub mod text_engine;
pub mod text_geometry;
pub mod text_input;
pub mod text_value;
pub mod theme;
pub mod toggle;
pub mod touch;
pub mod view;
pub(crate) mod viewport;
pub mod views;
pub mod vsync;
pub mod words;
#[cfg(feature = "3d")]
pub mod world;

pub use runtime::{code_changed, request_frame};

/// `text!("Count: {}", self.count)` — the built-in `format!` of text,
/// and a text that reads for itself: the format runs in a closure the
/// NODE keeps, so a `State` it displays registers on the node and a
/// write to it moves the text alone, with no body re-run. Any value
/// the format names is captured by move, like a `.on_click` closure's.
/// `text!(label)` is the one-value form.
///
/// Reading nothing (a plain literal) costs nothing: the text is fixed.
///
/// Each reading formats into one buffer the thread keeps
/// ([`bind::shared_text`]) and shares the result: the text a node shows
/// is one allocation, where a `format!` and its copy were two.
#[macro_export]
macro_rules! text {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {
        $crate::views::text_with(move || $crate::bind::shared_text(::std::format_args!($fmt $(, $arg)*)))
    };
    ($value:expr $(,)?) => {
        $crate::views::text_with(move || $crate::bind::shared_text(::std::format_args!("{}", $value)))
    };
}

/// Packs a macro's children in typed chunks while retaining a flat identity index.
/// Ordinary short stacks keep their existing tuple type; longer lists add no View nodes.
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_children {
    ($a:expr, $b:expr, $c:expr, $d:expr, $e:expr, $f:expr,
     $g:expr, $h:expr, $i:expr, $j:expr, $k:expr, $l:expr, $($rest:expr),+ $(,)?) => {
        $crate::view::JoinedChildren::new(
            ($a, $b, $c, $d, $e, $f, $g, $h, $i, $j, $k, $l),
            $crate::__bunny_children!($($rest),+),
        )
    };
    ($($child:expr),* $(,)?) => { ($($child,)*) };
}

/// `vstack!(a, b, c)` — the children without the tuple's doubled parentheses.
#[macro_export]
macro_rules! vstack {
    ($($child:expr),* $(,)?) => {
        $crate::views::vstack($crate::__bunny_children!($($child),*))
    };
}

/// `hstack!(a, b, c)` — see [`vstack!`].
#[macro_export]
macro_rules! hstack {
    ($($child:expr),* $(,)?) => {
        $crate::views::hstack($crate::__bunny_children!($($child),*))
    };
}

/// `zstack!(a, b, c)` — see [`vstack!`].
#[macro_export]
macro_rules! zstack {
    ($($child:expr),* $(,)?) => {
        $crate::views::zstack($crate::__bunny_children!($($child),*))
    };
}

/// `form!(a, b, c)` — the rows of a form without the tuple's doubled
/// parentheses; see [`form`](crate::form).
#[macro_export]
macro_rules! form {
    ($($row:expr),* $(,)?) => {
        $crate::form::form($crate::__bunny_children!($($row),*))
    };
}

/// `grid!(a, b, c)` — equal columns, optional per-child spans.
#[macro_export]
macro_rules! grid {
    ($($child:expr),* $(,)?) => { $crate::views::grid($crate::__bunny_children!($($child),*)) };
}

/// What `#[preview]` expands to where the core stands alone — a crate
/// that consumes `bunny-ui-core` under the `bunny_ui` name, with no
/// facade to mint a symbol: the entry is nothing, and the function is
/// kept from reading as dead code, since the attribute still marks it
/// for the scan (`bunny preview --list`, an IDE's gallery). The facade's
/// own arm, under its `preview` feature, exports the symbol a host
/// loads; its definition shadows this one for every app.
#[doc(hidden)]
#[macro_export]
macro_rules! __bunny_preview_entry {
    ($ident:ident, $symbol:ident, $name:expr, $scope:expr, $example:expr $(,)?) => {
        const _: () = {
            let _ = $ident;
        };
    };
}

/// The engine's task queue: what `.task` runs on, and the channel a
/// worker thread (or a browser callback) hands its results over.
pub mod task {
    pub use motor::task::{
        Receiver, Recv, SendError, Sender, Sleep, Spawned, advance, channel, now, poll_ready,
        set_wake_hook, sleep, spawn,
    };
}

pub mod prelude {
    pub use crate::action::{ActionId, Key, KeyPattern};
    pub use crate::anim::{FramePace, Loop, Spring, Ticked};
    pub use crate::beat::Beat;
    pub use crate::calendar::{Calendar, DatePicker, calendar, date_picker};
    pub use crate::choice::{Choice, IntoChoices, Segmented, segmented};
    pub use crate::date::{Date, DateNames, Weekday};
    pub use crate::ext::ViewExt;
    pub use crate::form::{Form, Labeled, labeled};
    pub use crate::nav::{
        IntoLabel, IntoRoutes, NavLink, NavPathExt, NavigationStack, NavigationStackContent,
        ToolbarItem, ToolbarItems, nav_link, nav_link_value, navigation_stack,
        navigation_stack_content, toolbar_item,
    };
    pub use crate::picker::{Picker, picker};
    pub use crate::search_field::{SearchField, search_field};
    pub use crate::tabs::{TabItem, TabPages, TabView, Tabs, tab, tab_view, tabs};
    pub use crate::toggle::{Toggle, toggle};
    pub use crate::{form, grid, hstack, text, vstack, zstack};
    // the app's strings: `catalog::Table` and `catalog::Key` stay
    // qualified, as the views have a `Table` and the actions a `Key`
    pub use crate::angle::{Angle, QuarterTurn};
    pub use crate::catalog::{self, Catalog, Strings};
    pub use crate::custom::{
        Custom, CustomElement, ElementEvent, EventCtx, ImeContext, Metrics, PaintCtx, Painter,
        Response,
    };
    #[cfg(feature = "canvas")]
    pub use crate::custom::{canvas, custom};
    pub use crate::erased::{CustomModifier, Erased, erased};
    pub use crate::host::{
        ColorScheme, EditorCommand, HostSpec, MediaHandle, NetworkPolicy, VideoView, WebviewHandle,
        video, webview, webview_html,
    };
    pub use crate::icon::house as symbol;
    pub use crate::icon::{Cap, Dash, ICON_GRID, Ink, Paint, Rule, Symbol, Verb};
    pub use crate::image_engine::{
        FeedBytes, FeedKey, ImageEngine, ImageFeed, ImageRaster, ImageSource, PixelFormat,
        RawImages, Yuv, YuvMatrix, file_icon,
    };
    pub use crate::shapes::{BorderStyle, Stripes};
    pub use crate::touch::{Gesture, TouchScene};
    // geometry is app vocabulary the moment the app paints a box of
    // its own (`custom(…)` / `canvas(…)`)
    pub use crate::layout::{
        AlertSpec, BackgroundBlend, Color, CrossAlign, DialogChrome, DialogSpec, Edges, Fraction,
        Glass, Gradient, OverlaySurface, Point, Proposal, Px, Rect, Rendering, ScrollIndicators,
        Side, Size, Truncation, UnitPoint, VisualProps,
    };
    pub use crate::theme::{self, Theme};
    // `Device` stays qualified (`preview::Device`): a shell's own `Device` meets the prelude in its tests
    pub use crate::model::{Derived, derived, view_model};
    pub use crate::one_of::{OneOf3, OneOf4, OneOf5, OneOf6, OneOf7, OneOf8};
    pub use crate::preview::{Preview, Scheme, Sizing, Traits};
    pub use crate::runtime::{Edited, FrameNeed, ImeSnapshot, LiveBlit, Runtime};
    pub use crate::state_ext::{BindingExt, StateExt};
    pub use crate::task;
    pub use crate::text_engine::{FontDesign, FontSpec, PixelFont, TextEngine, Tracking, Weight};
    pub use crate::text_input::{Autocomplete, CaretState, EditCommand, KeyboardType};
    pub use crate::text_value::IntoText;
    pub use crate::view::{Component, Either, Many, Single, UnaryView, View};
    pub use crate::views::*;
    pub use crate::words::{self, Word, Words};

    // The engine, re-exported: the app only needs this prelude. Nominal
    // names from the mirrored port do not cross the public border.
    pub use motor::combine::{AnyPublisher, IntoPublisher, PassthroughSubject, Store};
    pub use motor::loadable::{LoadError, Loadable, LoadableSubject};
    pub use motor::runtime::Site;
    pub use motor::state::{
        Binding, Context, Environment, EnvironmentValues, FromEnvironment, KeyboardInset,
        LayoutDirection, Locale, Navigator, ProvidesQueries, SafeAreaInsets, SizeClass, State,
        Viewport, WindowState, environment,
    };
    pub use motor::views::{
        ContentMode, Edge, Font, ListStyle, ProgressViewStyle, Query, TextAlignment,
    };
    pub use std::rc::Rc;
}

#[cfg(test)]
mod tests {
    use crate::prelude::*;
    use std::cell::RefCell;

    #[test]
    fn renders_the_same_tree_through_the_facade() {
        struct Cell;

        impl Component for Cell {
            fn body(self) -> impl View {
                vstack((
                    text("United States").font(Font::Title),
                    text("Population 125000000").font(Font::Caption),
                ))
                .alignment(HorizontalAlignment::Leading)
                .padding()
            }
        }

        impl Clone for Cell {
            fn clone(&self) -> Self {
                Cell
            }
        }

        let printed = Runtime::new().render_stable(&Cell);
        assert!(printed.contains("Cell"));
        assert!(printed.contains("VStack (alignment: .leading) [.padding()]"));
        assert!(printed.contains("Text(\"United States\") [.font(.title)]"));
    }

    #[test]
    fn state_handles_are_copy_so_views_can_be_too() {
        // The handle is Copy: each closure captures its own implicit copy —
        // no `let this = self.clone()` named per role. (State-only views
        // derive `Copy` whole; see the on_change tests.)
        let count = State::new(0);
        let increment = button(text("increment"), move || count.update(|c| *c += 1));
        increment.tap();
        increment.tap();
        assert_eq!(count.get(), 2);
    }

    #[test]
    fn on_change_fires_only_when_the_value_moves() {
        #[derive(Clone, Copy)]
        struct Probe {
            flag: State<bool>,
            seen: State<Vec<bool>>,
        }

        impl Component for Probe {
            fn body(self) -> impl View {
                text("probe").on_change(
                    move || self.flag.get(),
                    false,
                    move |_, new| self.seen.update(|seen| seen.push(*new)),
                )
            }
        }

        let probe = Probe {
            flag: State::new(false),
            seen: State::new(Vec::new()),
        };
        let runtime = Runtime::new();

        // initial: false → the slot just learns the value, nothing fires
        runtime.render_stable(&probe);
        assert!(probe.seen.get().is_empty());

        // the value moves → fires once, and settles
        probe.flag.set(true);
        runtime.render_stable(&probe);
        assert_eq!(probe.seen.get(), vec![true]);
    }

    #[test]
    fn distinct_callsites_get_distinct_slots() {
        // Two `on_change` of the same type, no manual site: `#[track_caller]`
        // gives each line its own slot — neither leaks into the other's.
        #[derive(Clone, Copy)]
        struct Pair {
            value: State<i32>,
            first: State<i32>,
            second: State<i32>,
        }

        impl Component for Pair {
            fn body(self) -> impl View {
                (
                    text("a").on_change(
                        move || self.value.get(),
                        false,
                        move |_, new| self.first.set(*new),
                    ),
                    text("b").on_change(
                        move || self.value.get(),
                        false,
                        move |_, new| self.second.set(*new),
                    ),
                )
            }
        }

        let pair = Pair {
            value: State::new(0),
            first: State::new(-1),
            second: State::new(-1),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&pair);
        pair.value.set(7);
        runtime.render_stable(&pair);
        assert_eq!(pair.first.get(), 7);
        assert_eq!(pair.second.get(), 7);
    }

    #[test]
    fn row_state_follows_the_item_key_and_dies_with_it() {
        // The proof of the three ownership semantics: row state (a) survives
        // across renders, (b) follows the key through a reorder, (c) dies
        // with the identity and comes back zeroed on a remount. The onAppear
        // log is the detector: one mount = one appear.
        #[derive(Clone)]
        struct LoadRow {
            name: String,
            loaded: State<bool>,
            appeared: Rc<RefCell<Vec<String>>>,
        }

        impl Component for LoadRow {
            fn body(self) -> impl View {
                if self.loaded.get() {
                    Either::First(text(format!("{} ready", self.name)))
                } else {
                    let loaded = self.loaded;
                    let log = self.appeared.clone();
                    let name = self.name.clone();
                    Either::Second(text(format!("{} loading", self.name)).on_appear(move || {
                        log.borrow_mut().push(name.clone());
                        loaded.set(true);
                    }))
                }
            }
        }

        #[derive(Clone)]
        struct Board {
            items: State<Vec<&'static str>>,
            appeared: Rc<RefCell<Vec<String>>>,
        }

        impl Component for Board {
            fn body(self) -> impl View {
                let appeared = self.appeared.clone();
                list(
                    self.items.get(),
                    |item| item.to_string(),
                    move |item| LoadRow {
                        name: item.to_string(),
                        // built INSIDE the row: anchors to the item's key
                        loaded: State::new(false),
                        appeared: appeared.clone(),
                    },
                )
            }
        }

        let board = Board {
            items: State::new(vec!["A", "B"]),
            appeared: Rc::new(RefCell::new(Vec::new())),
        };
        let runtime = Runtime::new();

        let printed = runtime.render_stable(&board);
        assert!(printed.contains("A ready") && printed.contains("B ready"));
        assert_eq!(*board.appeared.borrow(), vec!["A", "B"]);

        // reordering does not reset: the state followed the key, no new appear
        board.items.set(vec!["B", "A"]);
        let printed = runtime.render_stable(&board);
        assert!(printed.contains("A ready") && printed.contains("B ready"));
        assert_eq!(*board.appeared.borrow(), vec!["A", "B"]);

        // removing unmounts; putting back is a new mount — state zeroed, appear again
        board.items.set(vec!["B"]);
        runtime.render_stable(&board);
        board.items.set(vec!["B", "A"]);
        let printed = runtime.render_stable(&board);
        assert!(printed.contains("A ready"));
        assert_eq!(*board.appeared.borrow(), vec!["A", "B", "A"]);
    }

    #[test]
    fn set_dirties_only_the_views_that_read() {
        #[derive(Clone, Copy)]
        struct Digit {
            n: State<i32>,
        }

        impl Component for Digit {
            fn body(self) -> impl View {
                text(format!("{}", self.n.get()))
            }
        }

        #[derive(Clone, Copy)]
        struct Duo {
            a: Digit,
            b: Digit,
        }

        impl Component for Duo {
            fn body(self) -> impl View {
                vstack((self.a, self.b))
            }
        }

        let duo = Duo {
            a: Digit { n: State::new(0) },
            b: Digit { n: State::new(0) },
        };
        let runtime = Runtime::new();
        runtime.render_stable(&duo);

        // writing to `a`'s state dirties ONLY who read it — the Digit at
        // position #0 — never the sibling. This is the fine-grained
        // invalidation the real engine will use to re-run only the hit bodies.
        duo.a.n.set(1);
        let dirty = runtime.take_dirty();
        assert_eq!(dirty.len(), 1, "exactly one dirty view: {dirty:?}");
        assert!(
            dirty[0].contains("#0"),
            "the tuple position identifies the sibling: {dirty:?}"
        );
        assert!(dirty[0].ends_with("Digit"));
    }

    /// A write made during a pass reaches a view whose body already ran in
    /// that pass (T2-BUNNY-277): the view was dirty at the pass's start, so
    /// the pass consumed its dirt — and with it the write that came after
    /// its body, which left it showing the old value until something else
    /// dirtied it. The write schedules the next pass for it instead.
    #[test]
    fn a_write_after_a_body_ran_in_the_pass_reruns_it_next_pass() {
        #[derive(Clone, Copy)]
        struct Reader {
            shown: State<i32>,
            poke: State<u32>,
        }
        impl Component for Reader {
            fn body(self) -> impl View {
                let _ = self.poke.get();
                text(format!("{}", self.shown.get()))
            }
        }
        // writes what the reader shows, from its own body, every run
        #[derive(Clone, Copy)]
        struct Writer {
            shown: State<i32>,
            poke: State<u32>,
        }
        impl Component for Writer {
            fn body(self) -> impl View {
                let poked = self.poke.get();
                self.shown.set(i32::try_from(poked).unwrap_or(i32::MAX));
                text("writer")
            }
        }
        #[derive(Clone, Copy)]
        struct Pair {
            reader: Reader,
            writer: Writer,
        }
        impl Component for Pair {
            fn body(self) -> impl View {
                // the reader first: its body runs before the writer's
                vstack((self.reader, self.writer))
            }
        }

        let (shown, poke) = (State::new(0), State::new(0));
        let pair = Pair {
            reader: Reader { shown, poke },
            writer: Writer { shown, poke },
        };
        let runtime = Runtime::new();
        runtime.render_stable(&pair);

        // both read `poke`: both are dirty when the pass starts, the reader
        // runs first, and the writer then writes what it shows
        poke.set(7);
        let printed = runtime.render(&pair);
        assert!(
            printed.contains("Text(\"0\")"),
            "this pass's reader ran before the write: {printed}"
        );
        let printed = runtime.render(&pair);
        assert_eq!(
            runtime.body_runs(),
            vec!["Pair/#0/Reader".to_string()],
            "the write reran the reader"
        );
        assert!(
            printed.contains("Text(\"7\")"),
            "and it shows the write: {printed}"
        );
        let _ = runtime.render(&pair);
        assert!(
            runtime.body_runs().is_empty(),
            "and the frame is still again"
        );
    }

    /// A write made during a pass BEFORE its reader's body runs is served by
    /// that same pass: the reader reads the new value when it runs, so no
    /// pass follows for it.
    #[test]
    fn a_write_before_a_body_runs_in_the_pass_costs_no_further_pass() {
        #[derive(Clone, Copy)]
        struct Reader {
            shown: State<i32>,
            poke: State<u32>,
        }
        impl Component for Reader {
            fn body(self) -> impl View {
                let _ = self.poke.get();
                text(format!("{}", self.shown.get()))
            }
        }
        #[derive(Clone, Copy)]
        struct Writer {
            shown: State<i32>,
            poke: State<u32>,
        }
        impl Component for Writer {
            fn body(self) -> impl View {
                let poked = self.poke.get();
                self.shown.set(i32::try_from(poked).unwrap_or(i32::MAX));
                text("writer")
            }
        }
        #[derive(Clone, Copy)]
        struct Pair {
            writer: Writer,
            reader: Reader,
        }
        impl Component for Pair {
            fn body(self) -> impl View {
                // the writer first: the reader runs after the write
                vstack((self.writer, self.reader))
            }
        }

        let (shown, poke) = (State::new(0), State::new(0));
        let pair = Pair {
            writer: Writer { shown, poke },
            reader: Reader { shown, poke },
        };
        let runtime = Runtime::new();
        runtime.render_stable(&pair);

        poke.set(7);
        let printed = runtime.render(&pair);
        assert!(
            printed.contains("Text(\"7\")"),
            "the reader ran after the write: {printed}"
        );
        let _ = runtime.render(&pair);
        assert!(
            runtime.body_runs().is_empty(),
            "the pass served it; nothing runs again"
        );
    }

    /// A body that writes what it reads, inside its own frame, is not sent
    /// round again for it: it would write again on every pass, and a write
    /// always notifies, so the frame would never be still.
    #[test]
    fn a_body_writing_what_it_reads_in_its_own_frame_is_not_rerun_for_it() {
        #[derive(Clone, Copy)]
        struct Clamp {
            value: State<i32>,
        }
        impl Component for Clamp {
            fn body(self) -> impl View {
                let value = self.value.get();
                self.value.set(value.min(10));
                text(format!("{}", value.min(10)))
            }
        }

        let clamp = Clamp {
            value: State::new(3),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&clamp);
        clamp.value.set(40);
        let printed = runtime.render(&clamp);
        assert!(printed.contains("Text(\"10\")"), "{printed}");
        let _ = runtime.render(&clamp);
        assert!(
            runtime.body_runs().is_empty(),
            "its own write does not send it round again"
        );
    }

    #[test]
    fn only_the_dirty_body_reruns_and_the_rest_comes_from_cache() {
        #[derive(Clone, Copy)]
        struct Digit {
            n: State<i32>,
        }

        impl Component for Digit {
            fn body(self) -> impl View {
                text(format!("{}", self.n.get()))
            }
        }

        #[derive(Clone, Copy)]
        struct Duo {
            a: Digit,
            b: Digit,
        }

        impl Component for Duo {
            fn body(self) -> impl View {
                vstack((self.a, self.b))
            }
        }

        let duo = Duo {
            a: Digit { n: State::new(0) },
            b: Digit { n: State::new(0) },
        };
        let runtime = Runtime::new();
        runtime.render_stable(&duo);

        // a set on `a`'s state: the parent (Duo) stays SKIPPED — only Digit #0
        // re-runs, isolated, from the retained value; the sibling comes from the cache
        duo.a.n.set(5);
        let printed = runtime.render(&duo);
        assert_eq!(runtime.body_runs(), vec!["Duo/#0/Digit".to_string()]);
        assert!(printed.contains("Text(\"5\")"));
        assert!(
            printed.contains("Text(\"0\")"),
            "the untouched sibling, from the cache"
        );

        // and the pass with no dirt at all runs no body
        let printed = runtime.render(&duo);
        assert!(runtime.body_runs().is_empty());
        assert!(printed.contains("Text(\"5\")"));

        // oracle: the incremental prints byte for byte what the full prints
        let incremental = runtime.render(&duo);
        let full = runtime.render_full(&duo);
        assert_eq!(incremental, full);
    }

    #[test]
    fn animated_colors_move_then_snap_and_the_skip_reconverges() {
        use crate::anim::Spring;
        use crate::layout::Color;

        const OFF: Color = Color {
            r: 40,
            g: 40,
            b: 200,
            a: 255,
        };
        const ON: Color = Color {
            r: 200,
            g: 40,
            b: 40,
            a: 255,
        };

        #[derive(Clone, Copy)]
        struct Chip {
            on: State<bool>,
        }

        impl Component for Chip {
            fn body(self) -> impl View {
                let color = if self.on.get() { ON } else { OFF };
                text("chip")
                    .background_color(color)
                    .animated(Spring::smooth())
            }
        }

        // the control: the same scene, never animated — the oracle for
        // both endpoints of the motion
        #[derive(Clone, Copy)]
        struct Plain {
            on: State<bool>,
        }

        impl Component for Plain {
            fn body(self) -> impl View {
                let color = if self.on.get() { ON } else { OFF };
                text("chip").background_color(color)
            }
        }

        let size = crate::layout::Size {
            width: 120.0,
            height: 40.0,
        };
        let fill_of = |display: &crate::layout::DisplayList| {
            display
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::FillRect { color, .. } => Some(*color),
                    _ => None,
                })
                .expect("the chip paints a background")
        };

        let chip = Chip {
            on: State::new(false),
        };
        let runtime = Runtime::new();
        // mount seeds silently: the animated frame IS the plain frame
        let mounted = runtime.display_frame(&chip, size);
        assert_eq!(fill_of(&mounted), OFF, "first appearance does not animate");
        assert!(!runtime.wants_frame());

        // the state flips: the same frame still paints the OLD color —
        // motion starts on the next tick, not with a jump
        chip.on.set(true);
        let flipped = runtime.display_frame(&chip, size);
        assert_eq!(
            fill_of(&flipped),
            OFF,
            "the flip frame holds the start value"
        );
        assert!(runtime.wants_frame(), "the spring is armed");

        // one tick: the color is in flight, strictly between the ends
        assert!(runtime.tick(1.0 / 120.0).scene);
        let moving = fill_of(&runtime.animation_frame(&chip, size));
        assert_ne!(moving, OFF);
        assert_ne!(moving, ON);

        // run it dry: bounded, and the settle SNAPS bit-exact
        let mut guard = 0;
        while runtime.wants_frame() && guard < 600 {
            runtime.tick(1.0 / 120.0);
            let _ = runtime.animation_frame(&chip, size);
            guard += 1;
        }
        assert!(guard < 600, "the spring settles");
        let settled = runtime.animation_frame(&chip, size);

        let plain = Plain {
            on: State::new(true),
        };
        let control = Runtime::new();
        let target = control.display_frame(&plain, size);
        assert_eq!(
            settled.as_slice(),
            target.as_slice(),
            "a finished animation repaints byte-for-byte the plain frame — the skip reconverges"
        );
    }

    #[test]
    fn dead_identities_release_their_input_state() {
        #[derive(Clone, Copy)]
        struct Swap {
            editing: State<bool>,
            value: State<String>,
        }

        impl Component for Swap {
            fn body(self) -> impl View {
                if self.editing.get() {
                    Either::First(list(
                        vec![1],
                        |row| format!("row{row}"),
                        move |_| text_field("type…", self.value.binding()),
                    ))
                } else {
                    Either::Second(text("plain"))
                }
            }
        }

        let size = crate::layout::Size {
            width: 200.0,
            height: 100.0,
        };
        let swap = Swap {
            editing: State::new(true),
            value: State::new("hi".into()),
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&swap, size);
        let field = runtime
            .layout(&swap, crate::layout::Proposal::exact(size))
            .fields
            .first()
            .expect("field placed")
            .clone();
        runtime.focus(&field.path);
        assert!(runtime.focused().is_some());
        // the list retains a scroll offset at its region site
        runtime.set_scroll_offset("Swap/@First", crate::layout::Point { x: 0.0, y: 3.0 });

        // the arm swaps: the field's identity dies — focus and caret go
        swap.editing.set(false);
        let _ = runtime.display_frame(&swap, size);
        assert_eq!(
            runtime.focused(),
            None,
            "a dead field cannot own the keyboard"
        );

        // the offset SURVIVES the unmount: remounting restores it
        swap.editing.set(true);
        let _ = runtime.display_frame(&swap, size);
        assert_eq!(runtime.scroll_offset("Swap/@First").y, 3.0);
    }

    #[test]
    fn the_input_system_reads_indices_and_rects_from_the_live_field() {
        #[derive(Clone, Copy)]
        struct Form {
            value: State<String>,
        }

        impl Component for Form {
            fn body(self) -> impl View {
                text_field("type…", self.value.binding())
            }
        }

        let size = crate::layout::Size {
            width: 200.0,
            height: 60.0,
        };
        let form = Form {
            value: State::new("hello".to_string()),
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&form, size);
        let field = runtime
            .layout(&form, crate::layout::Proposal::exact(size))
            .fields
            .first()
            .expect("the field placed")
            .clone();
        runtime.focus(&field.path);
        let _ = runtime.display_frame(&form, size);

        // pixel font: 8px per glyph — 20px in sits inside glyph 2
        let index = runtime
            .ime_index_at(field.text_origin.x + 20.0, field.frame.origin.y + 4.0)
            .expect("inside the field");
        assert_eq!(index, 2);
        // outside the field there is no index
        assert!(
            runtime
                .ime_index_at(field.frame.origin.x - 5.0, 500.0)
                .is_none()
        );

        // the rect for index 2 sits two glyphs in
        let rect = runtime.ime_rect_for(2).expect("focused field answers");
        assert_eq!(rect.origin.x, field.text_origin.x + 16.0);
        assert!(rect.size.height > 0.0);
    }

    /// PAIN-87: the band is the unit. An ink painted through the row
    /// hook is ONE box per row — as wide as the table, exactly the row's
    /// height — and never one box per cell with the padding showing
    /// through between them.
    #[test]
    fn a_table_row_is_one_band_and_not_a_row_of_stripes() {
        const BAND: Color = Color::hex(0xFF0000);

        #[derive(Clone, Copy)]
        struct Sheet;

        impl Component for Sheet {
            fn body(self) -> impl View {
                table(
                    vec![column("Name", 100.0), column("Size", 60.0)],
                    3,
                    |row| row.to_string(),
                    |row, col| text(format!("r{row}c{col}")),
                )
                .row_height(32.0)
                .header_height(28.0)
                .row(|_, band| band.background_color(BAND))
            }
        }

        let runtime = Runtime::new();
        let frame = runtime.display_frame(
            &Sheet,
            crate::layout::Size {
                width: 300.0,
                height: 200.0,
            },
        );
        let bands: Vec<crate::layout::Rect> = frame
            .iter()
            .filter_map(|command| match command {
                crate::layout::DrawCommand::FillRect { rect, color, .. } if *color == BAND => {
                    Some(*rect)
                }
                _ => None,
            })
            .collect();

        assert_eq!(
            bands.len(),
            3,
            "one band per row, not one per cell: {bands:?}"
        );
        for (index, band) in bands.iter().enumerate() {
            assert_eq!(band.size.width, 160.0, "the band is as wide as the table");
            assert_eq!(band.size.height, 32.0, "and exactly the row's own height");
            assert_eq!(band.origin.x, 0.0, "no gap at the head of the first column");
            assert_eq!(
                band.origin.y,
                28.0 + index as f64 * 32.0,
                "the rows step by the height they declared, under the header's own",
            );
        }
    }

    /// The header wears its own ink and size, and neither reaches the
    /// rows: one wrapper over the strip, and inheritance does the rest.
    #[test]
    fn the_header_strip_dresses_itself_and_leaves_the_rows_alone() {
        const HEAD: Color = Color::hex(0x808080);

        #[derive(Clone, Copy)]
        struct Sheet;

        impl Component for Sheet {
            fn body(self) -> impl View {
                table(
                    vec![column("Name", 100.0)],
                    2,
                    |row| row.to_string(),
                    |row, _| text(format!("row{row}")),
                )
                .row_height(32.0)
                .header_height(28.0)
                .header(|strip| strip.font_size(10.0).foreground_color(HEAD))
            }
        }

        let runtime = Runtime::new();
        let frame = runtime.display_frame(
            &Sheet,
            crate::layout::Size {
                width: 300.0,
                height: 200.0,
            },
        );
        let run = |needle: &str| {
            frame
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine {
                        content,
                        color,
                        font,
                        ..
                    } if content.as_ref() == needle => Some((*color, font.size)),
                    _ => None,
                })
                .expect("the run paints")
        };

        assert_eq!(run("Name"), (HEAD, 10.0), "the strip's own ink and size");
        assert_ne!(run("row0").0, HEAD, "and the rows keep the scene's");
        assert_ne!(run("row0").1, 10.0);
    }

    /// A lane that takes the slack spans the pane, and a table that has
    /// one does not travel sideways — the slack is exactly what a
    /// travelling axis does not have. And the rule under a row rides
    /// INSIDE its band, so the rows below it do not drift.
    #[test]
    fn a_flexible_lane_takes_the_slack_and_the_rule_rides_inside() {
        const BAND: Color = Color::hex(0xFF0000);
        const RULE: Color = Color::hex(0x00FF00);

        #[derive(Clone, Copy)]
        struct Sheet(bool);

        impl Component for Sheet {
            fn body(self) -> impl View {
                let columns = if self.0 {
                    vec![column("Name", 100.0), column_flex("Notes")]
                } else {
                    vec![column("Name", 100.0), column("Notes", 60.0)]
                };
                table(
                    columns,
                    2,
                    |row| row.to_string(),
                    |row, col| text(format!("r{row}c{col}")),
                )
                .row_height(32.0)
                .header_height(28.0)
                .row_divider(RULE)
                .row(|_, band| band.background_color(BAND))
            }
        }

        let boxes = |sheet: Sheet, ink: Color| {
            let runtime = Runtime::new();
            runtime
                .display_frame(
                    &sheet,
                    crate::layout::Size {
                        width: 300.0,
                        height: 200.0,
                    },
                )
                .iter()
                .filter_map(|command| match command {
                    crate::layout::DrawCommand::FillRect { rect, color, .. } if *color == ink => {
                        Some(*rect)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let fixed = boxes(Sheet(false), BAND);
        assert_eq!(
            fixed[0].size.width, 160.0,
            "every lane is a number: the table is its columns"
        );

        let flexible = boxes(Sheet(true), BAND);
        assert_eq!(
            flexible[0].size.width, 300.0,
            "the slack lane fills the pane"
        );
        assert_eq!(
            flexible[1].origin.y - flexible[0].origin.y,
            32.0,
            "rows still step by 32"
        );

        // the rule is a hairline at the FOOT of each band, inside it
        let rules = boxes(Sheet(true), RULE);
        assert_eq!(rules.len(), 2);
        for (band, rule) in flexible.iter().zip(&rules) {
            assert_eq!(rule.size.height, 1.0);
            assert_eq!(
                rule.origin.y + rule.size.height,
                band.origin.y + band.size.height
            );
        }
    }

    /// The other half of the same pain: ONE click for the row, and a
    /// column that reads from the trailing edge.
    #[test]
    fn a_table_row_takes_one_click_and_a_column_picks_its_edge() {
        #[derive(Clone)]
        struct Sheet {
            opened: Rc<RefCell<Vec<usize>>>,
        }

        impl Component for Sheet {
            fn body(self) -> impl View {
                let opened = Rc::clone(&self.opened);
                table(
                    vec![
                        column("Name", 100.0),
                        column("Size", 60.0).aligned(Alignment::Trailing),
                    ],
                    3,
                    |row| row.to_string(),
                    |row, col| {
                        text(if col == 0 {
                            format!("name{row}")
                        } else {
                            "9".into()
                        })
                    },
                )
                .row_height(32.0)
                .header_height(28.0)
                .row(move |index, band| {
                    let opened = Rc::clone(&opened);
                    band.on_click(move || opened.borrow_mut().push(index))
                })
            }
        }

        let opened = Rc::new(RefCell::new(Vec::new()));
        let runtime = Runtime::new();
        let sheet = Sheet {
            opened: Rc::clone(&opened),
        };
        let size = crate::layout::Size {
            width: 300.0,
            height: 200.0,
        };
        let frame = runtime.display_frame(&sheet, size);

        // the trailing column ends on its lane's edge, one padding in:
        // lane 100..160, the run of one character 8 wide, 8 of padding
        let nine = frame
            .iter()
            .find_map(|command| match command {
                crate::layout::DrawCommand::TextLine {
                    origin, content, ..
                } if content.as_ref() == "9" => Some(origin.x),
                _ => None,
            })
            .expect("the number paints");
        assert_eq!(nine + 8.0, 152.0, "the number reads from the trailing edge");

        // a press in the SECOND column still opens the row: the click is
        // the band's, not the cell's
        let (x, y) = (130.0, 28.0 + 32.0 + 16.0);
        runtime.pointer_clicked(x, y, 1, false);
        runtime.pointer_released(x, y);
        assert_eq!(
            &*opened.borrow(),
            &[1],
            "one closure, one row, wherever it was pressed"
        );
    }

    #[test]
    fn tracking_closes_a_line_the_column_could_not_hold() {
        // PAIN-92's own arithmetic, in the house font: 21 characters at
        // 8pt measure 168, and a column of 160 cannot hold them. Closed
        // by -0.5 per character the same run measures 157.5 and fits —
        // one line, where without it there would be two.
        #[derive(Clone, Copy)]
        struct Headline(bool);

        impl Component for Headline {
            fn body(self) -> impl View {
                let run = text("No server in between.");
                if self.0 {
                    Either::First(run.tracking(-0.5))
                } else {
                    Either::Second(run)
                }
            }
        }

        let wide = Runtime::new()
            .layout(&Headline(false), crate::layout::Proposal::unspecified())
            .size;
        let closed = Runtime::new()
            .layout(&Headline(true), crate::layout::Proposal::unspecified())
            .size;

        assert_eq!(wide.width, 168.0);
        assert_eq!(
            closed.width, 157.5,
            "21 characters, half a point closer each"
        );

        // and in a 160pt column the loose one takes a second line while
        // the closed one stays on the first — which is the whole case
        let column = crate::layout::Proposal {
            width: Some(160.0),
            height: None,
        };
        let loose_h = Runtime::new().layout(&Headline(false), column).size.height;
        let closed_h = Runtime::new().layout(&Headline(true), column).size.height;
        assert!(
            loose_h > closed_h,
            "{loose_h} > {closed_h}: the loose run wraps"
        );
    }

    #[test]
    fn tracking_in_em_resolves_against_the_size_it_lands_on() {
        // The design token is `.22em`, not "8.8pt": it must follow the
        // size wherever the run is used, and it must not care whether
        // the size was named before or after it.
        let base = FontSpec {
            size: 40.0,
            ..FontSpec::DEFAULT
        };
        let em = crate::text_engine::FontPatch {
            tracking: Some(Tracking::Em(0.22)),
            ..crate::text_engine::FontPatch::default()
        };
        assert_eq!(em.apply_over(base).tracking, 8.8);

        // named together with a size, the em resolves against THAT size
        let resized = crate::text_engine::FontPatch {
            size: Some(10.0),
            tracking: Some(Tracking::Em(0.22)),
            ..crate::text_engine::FontPatch::default()
        };
        assert_eq!(resized.apply_over(base).tracking, 2.2);

        // and two trackings are two cache entries, or the second run
        // would be drawn with the first one's raster
        let loose = FontSpec {
            tracking: 1.0,
            ..base
        };
        let tight = FontSpec {
            tracking: -1.0,
            ..base
        };
        assert_ne!(loose.key(), tight.key());
    }

    #[test]
    fn an_exact_frame_hands_a_column_its_reading_edge() {
        // The grid's case, measured the way the photograph measured it: a
        // fixed lane needs the exact box AND the value on the reading
        // edge. Centred, two values of different lengths start at two
        // different x — a column with no edge to read from.
        #[derive(Clone, Copy)]
        struct Lane(Alignment);

        impl Component for Lane {
            fn body(self) -> impl View {
                let cell =
                    move |value: &'static str| text(value).frame_width_aligned(132.0, self.0);
                vstack!(cell("Ada"), cell("Augusta Ada King"))
            }
        }

        // and the modifier that reads like the answer and is not: it
        // aligns a run's LINES among themselves, so a one-line cell comes
        // out where it started
        #[derive(Clone, Copy)]
        struct Multiline;

        impl Component for Multiline {
            fn body(self) -> impl View {
                let cell = |value: &'static str| {
                    text(value)
                        .frame_width(132.0)
                        .multiline_text_alignment(TextAlignment::Leading)
                };
                vstack!(cell("Ada"), cell("Augusta Ada King"))
            }
        }

        let size = crate::layout::Size {
            width: 400.0,
            height: 100.0,
        };
        // a Runtime memoizes its root: one per component VALUE, or the
        // second alignment reads the first one's tree
        let text_x = |component: &dyn Fn(&Runtime) -> crate::layout::DisplayList, needle: &str| {
            let runtime = Runtime::new();
            component(&runtime)
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine {
                        origin, content, ..
                    } if content.as_ref() == needle => Some(origin.x),
                    _ => None,
                })
                .expect("the cell paints")
        };
        let lane =
            |align: Alignment| move |runtime: &Runtime| runtime.display_frame(&Lane(align), size);
        let multiline = move |runtime: &Runtime| runtime.display_frame(&Multiline, size);

        // one edge, every row — a 3-character value and a 16-character
        // one begin at the same x
        assert_eq!(text_x(&lane(Alignment::Leading), "Ada"), 0.0);
        assert_eq!(text_x(&lane(Alignment::Leading), "Augusta Ada King"), 0.0);

        // centred, the lane has no reading edge: the two rows begin 52pt
        // apart, one per pair of characters they differ by
        assert_eq!(text_x(&lane(Alignment::Center), "Ada"), 54.0);
        assert_eq!(text_x(&lane(Alignment::Center), "Augusta Ada King"), 2.0);

        // and the modifier that reads like the answer leaves them there
        assert_eq!(text_x(&multiline, "Ada"), 54.0);
        assert_eq!(text_x(&multiline, "Augusta Ada King"), 2.0);
    }

    #[test]
    fn rows_share_a_first_baseline_and_boxes_sit_on_their_bottom() {
        #[derive(Clone, Copy)]
        struct Rowline;

        impl Component for Rowline {
            fn body(self) -> impl View {
                hstack!(
                    // a baselineless 20px box: its baseline IS its bottom
                    spacer().frame(10.0, 20.0),
                    // pixel font: ascent 13 — the text drops 20−13 = 7
                    text("hi"),
                    // padded text: ascent 13 + 5 of top inset = 18 —
                    // the whole padded box drops 2, the glyph lands at 7
                    text("pad").padding_edge(motor::views::Edge::Top, 5.0),
                )
                .alignment(VerticalAlignment::Baseline)
            }
        }

        let size = crate::layout::Size {
            width: 200.0,
            height: 60.0,
        };
        let runtime = Runtime::new();
        let frame = runtime.display_frame(&Rowline, size);
        let line_y = |needle: &str| {
            frame
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine {
                        origin, content, ..
                    } if content.as_ref() == needle => Some(origin.y),
                    _ => None,
                })
                .expect("the text paints")
        };
        assert_eq!(line_y("hi"), 7.0, "ascent 13 on a shared baseline of 20");
        assert_eq!(line_y("pad"), 7.0, "padding forwards the baseline");
    }

    #[test]
    fn a_virtual_list_materializes_only_the_window() {
        #[derive(Clone, Copy)]
        struct Big;

        impl Component for Big {
            fn body(self) -> impl View {
                virtual_list(
                    10_000,
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
            }
        }

        let size = crate::layout::Size {
            width: 200.0,
            height: 100.0,
        };
        let lines = |display: &crate::layout::DisplayList| {
            display
                .iter()
                .filter(|command| matches!(command, crate::layout::DrawCommand::TextLine { .. }))
                .count()
        };

        let runtime = Runtime::new();
        // first frame: no geometry yet — the fixed first window rules
        let mounted = runtime.display_frame(&Big, size);
        assert!(lines(&mounted) <= 256, "first window is bounded");
        // second frame: the retained geometry shrinks the window to the
        // viewport plus one viewport of buffer on each side
        let settled = runtime.display_frame(&Big, size);
        let visible = lines(&settled);
        assert!(visible < 40, "window-sized, not count-sized: {visible}");
        // the scroll geometry still sees ALL ten thousand rows
        let result = runtime.layout(&Big, crate::layout::Proposal::exact(size));
        let region = result.scrolls.first().expect("the region exists");
        assert_eq!(region.content.height, 16.0 * 10_000.0);
        assert_eq!(region.row_extent, Some(16.0));
    }

    /// Scrolling a UNIFORM virtual list deep must keep the viewport
    /// COVERED — not merely busy. The window counts rows by one extent
    /// and the placement lays them out by another, so a mismatch of a
    /// single pixel walks the window off the screen one row at a time:
    /// at nine hundred rows it has drifted nine hundred pixels, and
    /// what is left is the handful of rows the two bands still share.
    ///
    /// Counting painted rows does not catch it. The window is still
    /// full of rows; they are simply above the viewport. So this asks
    /// the question the eye asks: is anything drawn near the BOTTOM?
    #[test]
    fn a_deep_window_still_covers_the_bottom_of_the_viewport() {
        #[derive(Clone, Copy)]
        struct Deep;
        impl Component for Deep {
            fn body(self) -> impl View {
                virtual_list(
                    10_000,
                    |row| format!("row{row}"),
                    |row| text(format!("file_{row:04}.rs")).frame_height(28.0),
                )
                // the shape the finder ships: a row that MEASURES 28
                // and a declaration that says 29
                .row_height(29.0)
            }
        }
        let size = crate::layout::Size {
            width: 300.0,
            height: 640.0,
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&Deep, size);
        let result = runtime.layout(&Deep, crate::layout::Proposal::exact(size));
        let region = result.scrolls.first().expect("the region exists").clone();

        for step in 1..=40 {
            let offset = step as f64 * size.height;
            runtime.set_scroll_offset(&region.path, crate::layout::Point { x: 0.0, y: offset });
            let display = runtime.display_frame(&Deep, size);
            // the deepest text the frame drew, in the region's own space
            let lowest = display
                .iter()
                .filter_map(|command| match command {
                    crate::layout::DrawCommand::TextLine { origin, .. } => Some(origin.y),
                    _ => None,
                })
                .fold(f64::MIN, f64::max);
            assert!(
                lowest >= region.frame.origin.y + region.frame.size.height - 40.0,
                "step {step} at offset {offset}: the lowest row painted sits at {lowest}, \
                 leaving the bottom of the region (ends at {}) empty",
                region.frame.origin.y + region.frame.size.height,
            );
        }
    }

    #[test]
    fn variable_rows_keep_the_geometry_honest() {
        #[derive(Clone, Copy)]
        struct Varied;
        impl Component for Varied {
            fn body(self) -> impl View {
                virtual_list(
                    300,
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
                .row_height_with(|row| if row % 3 == 0 { 40.0 } else { 20.0 })
            }
        }
        let size = crate::layout::Size {
            width: 200.0,
            height: 100.0,
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&Varied, size);
        let result = runtime.layout(&Varied, crate::layout::Proposal::exact(size));
        let region = result.scrolls.first().expect("the region exists");
        // one hundred tall rows, two hundred short ones — the closure
        // is the authority and the extent stays honest to all of them
        assert_eq!(region.content.height, 100.0 * 40.0 + 200.0 * 20.0);
        let offsets = region
            .row_offsets
            .as_ref()
            .expect("variable offsets ride the region");
        assert_eq!(offsets.len(), 301);
        assert_eq!(offsets[1], 40.0, "row zero is tall");
        assert_eq!(offsets[2], 60.0, "row one is short");

        // roll deep: the fresh window finds its rows by binary search
        // and places them by prefix sums — bounded, covering, exact
        let region_path = region.path.clone();
        runtime.set_scroll_offset(&region_path, crate::layout::Point { x: 0.0, y: 4000.0 });
        let result = runtime.layout(&Varied, crate::layout::Proposal::exact(size));
        // offset 4000 = fifty groups of (40+20+20) — row 150 starts there
        let frame = result
            .frames
            .find("[row150]")
            .expect("the row under the offset is materialized");
        assert_eq!(frame.origin.y, 0.0, "placed at its prefix-sum offset");
        let lines = result
            .display
            .iter()
            .filter(|command| matches!(command, crate::layout::DrawCommand::TextLine { .. }))
            .count();
        assert!(lines < 40, "window-sized, not count-sized: {lines}");
    }

    /// A transcript: bubbles, cards and diffs no one can declare a height
    /// for. The rows measure themselves — each counted at what it came out
    /// on the glass, and one that grows re-counted in the frame it grew.
    #[test]
    fn rows_that_measure_themselves_are_placed_at_what_they_measured() {
        #[derive(Clone, Copy)]
        struct Transcript {
            reply: State<f64>,
        }
        impl Component for Transcript {
            fn body(self) -> impl View {
                let reply = self.reply.get();
                virtual_list(
                    2000,
                    |row| format!("entry{row}"),
                    move |row| {
                        let height = match row {
                            1 => reply,
                            _ => 20.0 * (1 + row % 3) as f64,
                        };
                        spacer().frame_height(height)
                    },
                )
                .measured_rows(30.0)
            }
        }
        let size = crate::layout::Size {
            width: 200.0,
            height: 300.0,
        };
        let transcript = Transcript {
            reply: State::new(40.0),
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&transcript, size);
        let result = runtime.layout(&transcript, crate::layout::Proposal::exact(size));
        let top = |result: &crate::layout::LayoutResult, row: usize| {
            result
                .frames
                .find(&format!("[entry{row}]"))
                .expect("the row is on the glass")
                .origin
                .y
        };
        // 20, 40 (the reply), 60, 20, 40, …: each row starts where the
        // ones above it really end, not where an estimate put them
        assert_eq!(top(&result, 1), 20.0);
        assert_eq!(top(&result, 2), 60.0);
        assert_eq!(top(&result, 4), 140.0);
        let region = result.scrolls.first().expect("the region exists");
        let offsets = region
            .row_offsets
            .as_ref()
            .expect("the heights ride the region");
        assert_eq!(offsets[5] - offsets[4], 40.0, "a measured row's own height");
        // the first frame materializes a generous window before any
        // geometry is known; far past it, a row was never seen
        assert_eq!(
            offsets[1501] - offsets[1500],
            30.0,
            "a row never seen stands at the estimate"
        );

        // the reply streams in and grows: the rows under it move in the
        // frame it grew, with nobody asking for a remeasure
        transcript.reply.set(100.0);
        let _ = runtime.display_frame(&transcript, size);
        let result = runtime.layout(&transcript, crate::layout::Proposal::exact(size));
        assert_eq!(top(&result, 2), 120.0);
    }

    /// Scrolled into the middle, a row just above the glass comes out
    /// taller than it was counted: the offset moves by the difference and
    /// the row the reader is looking at does not.
    #[test]
    fn a_row_that_changes_above_the_glass_leaves_the_reader_where_they_were() {
        #[derive(Clone, Copy)]
        struct Transcript {
            grown: State<bool>,
        }
        impl Component for Transcript {
            fn body(self) -> impl View {
                let grown = self.grown.get();
                virtual_list(
                    100,
                    |row| format!("entry{row}"),
                    move |row| spacer().frame_height(if row == 9 && grown { 90.0 } else { 30.0 }),
                )
                .measured_rows(30.0)
            }
        }
        let size = crate::layout::Size {
            width: 200.0,
            height: 150.0,
        };
        let transcript = Transcript {
            grown: State::new(false),
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&transcript, size);
        let result = runtime.layout(&transcript, crate::layout::Proposal::exact(size));
        let path = result
            .scrolls
            .first()
            .expect("the region exists")
            .path
            .clone();
        // row 10 at the top of the glass
        runtime.set_scroll_offset(&path, crate::layout::Point { x: 0.0, y: 300.0 });
        let _ = runtime.display_frame(&transcript, size);
        let result = runtime.layout(&transcript, crate::layout::Proposal::exact(size));
        let on_glass = |result: &crate::layout::LayoutResult| {
            result
                .frames
                .find("[entry10]")
                .expect("row 10 is on the glass")
                .origin
                .y
        };
        assert_eq!(on_glass(&result), 0.0);

        // row 9, just above, grows by sixty points
        transcript.grown.set(true);
        let _ = runtime.display_frame(&transcript, size);
        let result = runtime.layout(&transcript, crate::layout::Proposal::exact(size));
        assert_eq!(
            runtime.scroll_offset(&path).y,
            360.0,
            "the offset took the difference"
        );
        assert_eq!(
            on_glass(&result),
            0.0,
            "and row 10 stayed where the reader was looking"
        );
    }

    /// The tail follow: the transcript keeps to its end as it grows, lets
    /// go when the reader scrolls up, and takes the tail back when the
    /// reader returns to it.
    #[test]
    fn a_list_that_follows_its_tail_keeps_to_the_end_until_the_reader_leaves() {
        #[derive(Clone, Copy)]
        struct Transcript {
            entries: State<usize>,
            following: State<bool>,
        }
        impl Component for Transcript {
            fn body(self) -> impl View {
                virtual_list(
                    self.entries.get(),
                    |row| format!("entry{row}"),
                    |_| spacer().frame_height(40.0),
                )
                .measured_rows(40.0)
                .follow_tail(self.following.binding())
            }
        }
        let size = crate::layout::Size {
            width: 200.0,
            height: 200.0,
        };
        let transcript = Transcript {
            entries: State::new(20),
            following: State::new(true),
        };
        let runtime = Runtime::new();
        let frame = |runtime: &Runtime| {
            let _ = runtime.display_frame(&transcript, size);
            runtime.layout(&transcript, crate::layout::Proposal::exact(size))
        };
        let result = frame(&runtime);
        let path = result
            .scrolls
            .first()
            .expect("the region exists")
            .path
            .clone();
        let _ = frame(&runtime);
        assert_eq!(
            runtime.scroll_offset(&path).y,
            20.0 * 40.0 - 200.0,
            "at the end"
        );

        // the reply lands: five more entries, and the list follows
        transcript.entries.set(25);
        let _ = frame(&runtime);
        let _ = frame(&runtime);
        assert_eq!(
            runtime.scroll_offset(&path).y,
            25.0 * 40.0 - 200.0,
            "still at the end"
        );
        assert!(transcript.following.get());

        // the reader scrolls up: the follow ends, and the app hears it
        runtime.wheel(100.0, 100.0, 0.0, 300.0);
        let _ = frame(&runtime);
        assert!(!transcript.following.get(), "the reader left the tail");
        let parked = runtime.scroll_offset(&path).y;
        transcript.entries.set(30);
        let _ = frame(&runtime);
        assert_eq!(
            runtime.scroll_offset(&path).y,
            parked,
            "and new entries do not pull them down"
        );

        // back to the end by hand: the tail is followed again
        runtime.wheel(100.0, 100.0, 0.0, -5000.0);
        let _ = frame(&runtime);
        assert!(transcript.following.get(), "at the end, following");
    }

    /// A long transcript opened on a following list: the glass is headed
    /// for the end, so the first frame builds the tail — never the head's
    /// window, which would be built, measured and thrown away in the same
    /// frame (a session of two thousand entries paid two hundred and
    /// fifty-six of its oldest on every mount).
    #[test]
    fn a_list_that_follows_its_tail_opens_at_its_tail() {
        #[derive(Clone)]
        struct Transcript {
            built: std::rc::Rc<RefCell<Vec<usize>>>,
            following: State<bool>,
        }
        impl Component for Transcript {
            fn body(self) -> impl View {
                let built = std::rc::Rc::clone(&self.built);
                virtual_list(
                    2000,
                    |row| format!("entry{row}"),
                    move |row| {
                        built.borrow_mut().push(row);
                        spacer().frame_height(40.0)
                    },
                )
                .measured_rows(40.0)
                .follow_tail(self.following.binding())
            }
        }
        let size = crate::layout::Size {
            width: 200.0,
            height: 300.0,
        };
        let transcript = Transcript {
            built: std::rc::Rc::default(),
            following: State::new(true),
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&transcript, size);
        let result = runtime.layout(&transcript, crate::layout::Proposal::exact(size));
        let built = transcript.built.borrow();
        let oldest = built.iter().copied().min().expect("rows were built");
        // a tall screen and its buffer of the tail, at forty points a row
        assert!(
            oldest >= 2000 - 4096 / 40 - 1,
            "the head was built: row {oldest}"
        );
        assert!(
            built.len() < 256,
            "{} rows built for a screen of eight",
            built.len()
        );
        let path = result
            .scrolls
            .first()
            .expect("the region exists")
            .path
            .clone();
        assert_eq!(
            runtime.scroll_offset(&path).y,
            2000.0 * 40.0 - 300.0,
            "the glass is at the end"
        );
        assert!(
            result.frames.find("[entry1999]").is_some(),
            "the newest row is on the glass"
        );
    }

    /// A bounded transcript drops its oldest rows as new ones arrive, and
    /// every index moves up by what it dropped. Told the ordinal of its
    /// first row, the list lets the dropped rows' heights go with them —
    /// kept by index they would be lent to the rows that moved into their
    /// places — and the scroll takes their sum: the reader parked on a row
    /// keeps looking at it.
    #[test]
    fn a_list_that_drops_its_head_keeps_the_reader_where_they_were() {
        #[derive(Clone, Copy)]
        struct Transcript {
            first: State<usize>,
        }
        impl Component for Transcript {
            fn body(self) -> impl View {
                let first = self.first.get();
                // a row is as tall as what it holds, wherever the window puts it
                virtual_list(
                    100,
                    move |row| format!("entry{}", first + row),
                    move |row| spacer().frame_height(20.0 * (1 + (first + row) % 3) as f64),
                )
                .measured_rows(40.0)
                .first_row(first)
            }
        }
        let tall = |ordinal: usize| 20.0 * (1 + ordinal % 3) as f64;
        let size = crate::layout::Size {
            width: 200.0,
            height: 150.0,
        };
        let transcript = Transcript {
            first: State::new(0),
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&transcript, size);
        let result = runtime.layout(&transcript, crate::layout::Proposal::exact(size));
        let path = result
            .scrolls
            .first()
            .expect("the region exists")
            .path
            .clone();
        // ordinal ten at the top of the glass
        let above: f64 = (0..10).map(tall).sum();
        runtime.set_scroll_offset(&path, crate::layout::Point { x: 0.0, y: above });
        let _ = runtime.display_frame(&transcript, size);
        let result = runtime.layout(&transcript, crate::layout::Proposal::exact(size));
        let on_glass = |result: &crate::layout::LayoutResult| {
            result
                .frames
                .find("[entry10]")
                .expect("ordinal ten is on the glass")
                .origin
                .y
        };
        assert_eq!(on_glass(&result), 0.0);

        // three rows leave the head
        transcript.first.set(3);
        let _ = runtime.display_frame(&transcript, size);
        let result = runtime.layout(&transcript, crate::layout::Proposal::exact(size));
        let dropped: f64 = (0..3).map(tall).sum();
        assert_eq!(
            runtime.scroll_offset(&path).y,
            above - dropped,
            "the scroll took the dropped rows"
        );
        assert_eq!(
            on_glass(&result),
            0.0,
            "and the reader's row stayed where they were looking"
        );
    }

    /// A bounded transcript at its cap, followed: every new row drops the
    /// oldest, and the list keeps following — the scroll the dropped head
    /// owes is its own doing, never the reader leaving the tail.
    #[test]
    fn a_list_that_drops_its_head_while_following_keeps_following() {
        #[derive(Clone, Copy)]
        struct Transcript {
            first: State<usize>,
            following: State<bool>,
        }
        impl Component for Transcript {
            fn body(self) -> impl View {
                let first = self.first.get();
                virtual_list(
                    50,
                    move |row| format!("entry{}", first + row),
                    move |row| spacer().frame_height(20.0 * (1 + (first + row) % 3) as f64),
                )
                .measured_rows(40.0)
                .first_row(first)
                .follow_tail(self.following.binding())
            }
        }
        let size = crate::layout::Size {
            width: 200.0,
            height: 200.0,
        };
        let transcript = Transcript {
            first: State::new(0),
            following: State::new(true),
        };
        let runtime = Runtime::new();
        let frame = |runtime: &Runtime| {
            let _ = runtime.display_frame(&transcript, size);
            runtime.layout(&transcript, crate::layout::Proposal::exact(size))
        };
        let _ = frame(&runtime);
        let _ = frame(&runtime);
        for step in 1..=5 {
            transcript.first.set(step);
            let _ = frame(&runtime);
            let result = frame(&runtime);
            assert!(
                transcript.following.get(),
                "step {step}: the list still follows its tail"
            );
            let newest = result
                .frames
                .find(&format!("[entry{}]", step + 49))
                .expect("the newest row is on the glass");
            assert!(
                (newest.origin.y + newest.size.height - 200.0).abs() < 0.5,
                "step {step}: the glass is at the end, the newest row's bottom at {}",
                newest.origin.y + newest.size.height
            );
        }
    }

    /// A transcript of ten thousand entries, settled: a layout that
    /// measured nothing new — the second of a frame, or a keystroke's in a
    /// composer beside the list — works out no row's start. The sums are
    /// kept with the heights, and only a row that changed makes the rows
    /// under it add up again: the reply streaming into the newest entry
    /// re-sums that entry alone.
    #[test]
    fn a_settled_transcript_sums_none_of_its_rows() {
        #[derive(Clone, Copy)]
        struct Transcript {
            reply: State<f64>,
            following: State<bool>,
        }
        impl Component for Transcript {
            fn body(self) -> impl View {
                let reply = self.reply.get();
                virtual_list(
                    10_000,
                    |row| format!("entry{row}"),
                    move |row| {
                        let height = match row {
                            9_999 => reply,
                            _ => 20.0 * (1 + row % 3) as f64,
                        };
                        spacer().frame_height(height)
                    },
                )
                .measured_rows(30.0)
                .follow_tail(self.following.binding())
            }
        }
        let size = crate::layout::Size {
            width: 200.0,
            height: 300.0,
        };
        let transcript = Transcript {
            reply: State::new(40.0),
            following: State::new(true),
        };
        let runtime = Runtime::new();
        let frame = |runtime: &Runtime| {
            let _ = runtime.display_frame(&transcript, size);
            runtime.layout(&transcript, crate::layout::Proposal::exact(size))
        };
        let at_the_end = |result: &crate::layout::LayoutResult| {
            let newest = result
                .frames
                .find("[entry9999]")
                .expect("the newest entry is on the glass");
            (newest.origin.y + newest.size.height - size.height).abs() < 0.5
        };
        let _ = frame(&runtime);
        let _ = frame(&runtime);

        // settled: a frame and a layout more, and nothing on the glass moved
        let _ = crate::stats::take();
        let result = frame(&runtime);
        let settled = crate::stats::take();
        assert!(
            settled.layout_passes >= 2,
            "the layouts walked: {}",
            settled.layout_passes
        );
        assert_eq!(
            settled.rows_summed, 0,
            "a settled layout sums none of the ten thousand"
        );
        assert!(at_the_end(&result), "the glass is at the end");

        // the reply streams into the newest entry: the starts above it are
        // kept, and its end is the one sum that moves
        transcript.reply.set(100.0);
        let _ = crate::stats::take();
        let result = frame(&runtime);
        let streamed = crate::stats::take();
        assert_eq!(streamed.rows_summed, 1, "the newest entry alone");
        let region = result.scrolls.first().expect("the region exists");
        let offsets = region
            .row_offsets
            .as_ref()
            .expect("the heights ride the region");
        assert_eq!(
            offsets[10_000] - offsets[9_999],
            100.0,
            "counted at what it grew to"
        );
        assert!(at_the_end(&result), "and the tail is still followed");
    }

    /// A transcript at rest keeps the measure of every boundary above it.
    /// Rows that measure themselves used to poison the measure on every
    /// frame — "the glass answers the heights: not ours to keep" — so the
    /// panel, the dock and the window above Trinity's transcript measured
    /// afresh on every caret frame with nothing changed (2026-10-03). A
    /// measure whose rows confirm what the cache knew is a function of its
    /// key; one that moved a height is asked again, once.
    #[test]
    fn a_settled_transcript_keeps_the_measures_above_it() {
        #[derive(Clone, Copy)]
        struct Transcript {
            reply: State<f64>,
        }
        impl Component for Transcript {
            fn body(self) -> impl View {
                let reply = self.reply.get();
                virtual_list(
                    200,
                    |row| format!("entry{row}"),
                    move |row| {
                        let height = match row {
                            199 => reply,
                            _ => 20.0 * (1 + row % 3) as f64,
                        };
                        spacer().frame_height(height)
                    },
                )
                .measured_rows(30.0)
            }
        }
        #[derive(Clone, Copy)]
        struct Panel {
            reply: State<f64>,
        }
        impl Component for Panel {
            fn body(self) -> impl View {
                vstack!(text("Agents"), Transcript { reply: self.reply })
            }
        }
        let size = crate::layout::Size {
            width: 200.0,
            height: 300.0,
        };
        let panel = Panel {
            reply: State::new(40.0),
        };
        crate::paranoid::force(crate::paranoid::MEMO);
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&panel, size);
        let _ = runtime.display_frame(&panel, size);

        // at rest: three frames, and no boundary above the list is asked
        // again — the paranoid check confirms every kept answer against
        // a fresh measure
        let _ = crate::stats::take();
        for _ in 0..3 {
            let _ = runtime.display_frame(&panel, size);
        }
        let stats = crate::stats::take();
        assert_eq!(
            stats.measures_made, 0,
            "a transcript at rest measured a boundary afresh: {stats:?}"
        );
        assert!(
            stats.measures_kept > 0,
            "the panel's own measure was the kept one"
        );

        // the reply streams into the newest entry: the list's body re-runs,
        // the boundaries above measure again, and settle again after
        panel.reply.set(100.0);
        let _ = crate::stats::take();
        let _ = runtime.display_frame(&panel, size);
        let stats = crate::stats::take();
        assert!(
            stats.measures_made >= 1,
            "a grown row re-measured the boundaries above: {stats:?}"
        );
        let _ = runtime.display_frame(&panel, size);
        let _ = crate::stats::take();
        let _ = runtime.display_frame(&panel, size);
        let stats = crate::stats::take();
        assert_eq!(
            stats.measures_made, 0,
            "and the list settled again: {stats:?}"
        );
    }

    #[test]
    fn a_reveal_lands_on_a_variable_row() {
        #[derive(Clone, Copy)]
        struct Pinned;
        impl Component for Pinned {
            fn body(self) -> impl View {
                virtual_list(
                    300,
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
                .row_height_with(|row| if row % 3 == 0 { 40.0 } else { 20.0 })
                .reveal(250)
            }
        }
        let size = crate::layout::Size {
            width: 200.0,
            height: 100.0,
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&Pinned, size);
        let result = runtime.layout(&Pinned, crate::layout::Proposal::exact(size));
        let frame = result
            .frames
            .find("[row250]")
            .expect("the pinned row exists");
        assert!(
            frame.origin.y >= -1.0 && frame.origin.y < 100.0,
            "the reveal scrolled the row into the viewport: {frame:?}"
        );
    }

    #[test]
    fn a_variable_list_survives_a_count_change() {
        #[derive(Clone)]
        struct Shrinking {
            count: State<usize>,
        }
        impl Component for Shrinking {
            fn body(self) -> impl View {
                virtual_list(
                    self.count.get(),
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
                .row_height_with(|row| if row % 3 == 0 { 40.0 } else { 20.0 })
            }
        }
        let size = crate::layout::Size {
            width: 200.0,
            height: 100.0,
        };
        let runtime = Runtime::new();
        let view = Shrinking {
            count: State::new(300),
        };
        let _ = runtime.display_frame(&view, size);
        let _ = runtime.display_frame(&view, size);

        // stale offsets (len 301) no longer describe count 50 — the
        // window falls back and the geometry re-answers honestly
        view.count.set(50);
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        let region = result.scrolls.first().expect("the region survives");
        assert_eq!(region.content.height, 17.0 * 40.0 + 33.0 * 20.0);
    }

    #[test]
    fn a_small_virtual_list_paints_like_the_dense_one() {
        #[derive(Clone, Copy)]
        struct VirtualTen;

        impl Component for VirtualTen {
            fn body(self) -> impl View {
                virtual_list(
                    10,
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
            }
        }

        #[derive(Clone, Copy)]
        struct DenseTen;

        impl Component for DenseTen {
            fn body(self) -> impl View {
                list(
                    (0..10).collect::<Vec<_>>(),
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
            }
        }

        let size = crate::layout::Size {
            width: 200.0,
            height: 400.0,
        };
        let virtual_runtime = Runtime::new();
        let dense_runtime = Runtime::new();
        let virtual_frame = virtual_runtime.display_frame(&VirtualTen, size);
        let dense_frame = dense_runtime.display_frame(&DenseTen, size);
        assert_eq!(
            virtual_frame.as_slice(),
            dense_frame.as_slice(),
            "everything fits: the virtual list IS the dense list, byte for byte"
        );
    }

    #[test]
    fn empty_and_tiny_virtual_lists_hold() {
        #[derive(Clone, Copy)]
        struct Empty;

        impl Component for Empty {
            fn body(self) -> impl View {
                virtual_list(
                    0,
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
            }
        }

        #[derive(Clone, Copy)]
        struct One;

        impl Component for One {
            fn body(self) -> impl View {
                virtual_list(
                    1,
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
            }
        }

        let size = crate::layout::Size {
            width: 200.0,
            height: 100.0,
        };
        let runtime = Runtime::new();
        let empty = runtime.display_frame(&Empty, size);
        assert_eq!(
            empty
                .iter()
                .filter(|command| {
                    matches!(command, crate::layout::DrawCommand::TextLine { .. })
                })
                .count(),
            0
        );
        let one = Runtime::new().display_frame(&One, size);
        assert!(
            one.iter()
                .any(|command| matches!(command, crate::layout::DrawCommand::TextLine { .. }))
        );
        // degenerate viewport: nothing to see, nothing to break
        let flat = Runtime::new().display_frame(
            &One,
            crate::layout::Size {
                width: 200.0,
                height: 0.0,
            },
        );
        let _ = flat.len();
    }

    #[test]
    fn a_nested_panel_with_a_scroll_stays_inside_the_window() {
        #[derive(Clone, Copy)]
        struct Launcher;

        impl Component for Launcher {
            fn body(self) -> impl View {
                // the launcher shape: a padded, styled panel WRAPPING a
                // scroll — the stack must stay flexible through the
                // nesting, never freeze at the content's full extent
                crate::vstack!(
                    crate::vstack!(
                        text("header"),
                        virtual_list(
                            10_000,
                            |row| format!("row{row}"),
                            |row| { text(format!("item {row}")) }
                        )
                    )
                    .background_color(crate::layout::Color::WHITE)
                    .corner_radius(12.0)
                )
                .padding_length(20.0)
            }
        }

        let size = crate::layout::Size {
            width: 400.0,
            height: 300.0,
        };
        let runtime = Runtime::new();
        let result = runtime.layout(&Launcher, crate::layout::Proposal::exact(size));
        let region = result.scrolls.first().expect("the list scrolls");
        assert!(
            region.frame.size.height <= 300.0,
            "the panel's scroll is bounded by the window: {:?}",
            region.frame
        );
        assert!(
            region.content.height > 100_000.0,
            "the content is still the honest full extent: {:?}",
            region.content
        );
    }

    #[test]
    fn a_window_resize_snaps_animated_origins() {
        use crate::anim::Spring;

        // the spacer pushes the text to the trailing edge — every width
        // change moves the animated view
        #[derive(Clone, Copy)]
        struct Trailing;

        impl Component for Trailing {
            fn body(self) -> impl View {
                crate::hstack!(
                    spacer(),
                    text("steady")
                        .background_color(crate::layout::Color::hex(0x334455))
                        .animated(Spring::smooth())
                )
            }
        }

        let narrow = crate::layout::Size {
            width: 300.0,
            height: 100.0,
        };
        let wide = crate::layout::Size {
            width: 500.0,
            height: 100.0,
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&Trailing, narrow);
        let _ = runtime.display_frame(&Trailing, narrow);

        // a resize is not an animation: the very first frame at the new
        // size paints exactly where a fresh runtime would — no flight,
        // no trail behind a live-resizing window
        let resized = runtime.display_frame(&Trailing, wide);
        let fresh = Runtime::new().display_frame(&Trailing, wide);
        assert_eq!(
            resized.as_slice(),
            fresh.as_slice(),
            "the resized frame snapped to the new geometry"
        );
        assert!(
            !runtime.wants_frame(),
            "nothing left mid-flight after the snap"
        );
    }

    #[test]
    fn web_shaped_fixture_heals_after_a_violent_wheel() {
        use crate::anim::Spring;
        use std::rc::Rc as StdRc;

        #[derive(Clone)]
        struct WebFinder {
            selected: State<usize>,
            visible: State<StdRc<Vec<usize>>>,
        }

        impl Component for WebFinder {
            fn body(self) -> impl View {
                let visible = self.visible.get();
                let count = visible.len();
                let selected = self.selected;
                let selected_index = selected.get().min(count.saturating_sub(1));
                virtual_list(
                    count,
                    move |row| format!("row{row}"),
                    move |row| {
                        let on = row == selected_index;
                        text(format!("item {row}"))
                            .background_color(if on {
                                crate::layout::Color {
                                    r: 9,
                                    g: 9,
                                    b: 9,
                                    a: 255,
                                }
                            } else {
                                crate::layout::Color {
                                    r: 0,
                                    g: 0,
                                    b: 0,
                                    a: 0,
                                }
                            })
                            .animated(Spring::snappy())
                            .on_click(move || selected.set(row))
                    },
                )
                .reveal(selected_index)
            }
        }

        let size = crate::layout::Size {
            width: 300.0,
            height: 200.0,
        };
        let finder = WebFinder {
            selected: State::new(0),
            visible: State::new(StdRc::new((0..10_000).collect())),
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&finder, size);
        let _ = runtime.display_frame(&finder, size);
        // a violent wheel: thousands of px in one event
        assert!(runtime.wheel(50.0, 100.0, 0.0, -50000.0));
        let frame = runtime.display_frame(&finder, size);
        let lines = frame
            .iter()
            .filter_map(|command| match command {
                crate::layout::DrawCommand::TextLine { content, .. } => {
                    Some(content.as_ref().to_string())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(!lines.is_empty(), "the band re-materialized: {lines:?}");
        assert!(
            lines.iter().any(|line| line.contains("item 312")),
            "rows near the far offset painted: {lines:?}"
        );
    }

    #[test]
    fn a_jump_past_the_buffer_heals_in_the_same_frame() {
        #[derive(Clone, Copy)]
        struct Big;

        impl Component for Big {
            fn body(self) -> impl View {
                virtual_list(
                    10_000,
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
            }
        }

        let size = crate::layout::Size {
            width: 200.0,
            height: 100.0,
        };
        let has_line = |display: &crate::layout::DisplayList, needle: &str| {
            display.iter().any(|command| match command {
                crate::layout::DrawCommand::TextLine { content, .. } => content.as_ref() == needle,
                _ => false,
            })
        };

        let runtime = Runtime::new();
        let _ = runtime.display_frame(&Big, size);
        let _ = runtime.display_frame(&Big, size);
        // a jump FAR past the buffer: the retained window cannot cover
        // it — the miss invalidates the boundary and the same frame
        // re-materializes around the new offset
        runtime.set_scroll_offset("Big", crate::layout::Point { x: 0.0, y: 8000.0 });
        let jumped = runtime.display_frame(&Big, size);
        assert!(
            has_line(&jumped, "item 500"),
            "the window re-materialized around row 500"
        );
        assert!(!has_line(&jumped, "item 0"), "the old window is gone");
    }

    #[test]
    fn reveal_reaches_a_row_far_outside_the_window() {
        #[derive(Clone, Copy)]
        struct Picker {
            selected: State<usize>,
        }

        impl Component for Picker {
            fn body(self) -> impl View {
                virtual_list(
                    10_000,
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
                .reveal(self.selected.get())
            }
        }

        let size = crate::layout::Size {
            width: 200.0,
            height: 100.0,
        };
        let picker = Picker {
            selected: State::new(0),
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&picker, size);
        assert_eq!(runtime.scroll_offset("Picker").y, 0.0);

        // the selection jumps to row 9000: the pin gives the follow-up
        // a real frame, the offset bottom-aligns it, and the window
        // re-materializes around it — all inside one frame
        picker.selected.set(9000);
        let jumped = runtime.display_frame(&picker, size);
        assert_eq!(
            runtime.scroll_offset("Picker").y,
            9000.0 * 16.0 + 16.0 - 100.0,
            "the region bottom-aligns the revealed row"
        );
        assert!(jumped.iter().any(|command| match command {
            crate::layout::DrawCommand::TextLine { content, .. } => {
                content.as_ref() == "item 9000"
            }
            _ => false,
        }));
        // the wheel stays sovereign afterwards
        assert!(runtime.wheel(10.0, 10.0, 0.0, 32.0));
        let _ = runtime.display_frame(&picker, size);
        assert_eq!(
            runtime.scroll_offset("Picker").y,
            9000.0 * 16.0 + 16.0 - 132.0
        );
    }

    #[test]
    fn off_window_rows_die_and_are_born_again() {
        use std::cell::RefCell;

        thread_local! {
            static APPEARED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
        }

        #[derive(Clone, Copy)]
        struct Lazy;

        impl Component for Lazy {
            fn body(self) -> impl View {
                virtual_list(
                    10_000,
                    |row| format!("row{row}"),
                    |row| {
                        text(format!("item {row}"))
                            .on_appear(move || APPEARED.with(|log| log.borrow_mut().push(row)))
                    },
                )
            }
        }

        let size = crate::layout::Size {
            width: 200.0,
            height: 100.0,
        };
        let runtime = Runtime::new();
        APPEARED.with(|log| log.borrow_mut().clear());
        let _ = runtime.display_frame(&Lazy, size);
        runtime.pump();
        let first_mount = APPEARED.with(|log| log.borrow().iter().filter(|row| **row == 0).count());
        assert!(first_mount >= 1, "row 0 appeared on mount");

        // jump far away: the old window unmounts (lazy, by contract)…
        runtime.set_scroll_offset("Lazy", crate::layout::Point { x: 0.0, y: 8000.0 });
        let _ = runtime.display_frame(&Lazy, size);
        runtime.pump();
        // …and coming back REMOUNTS row 0: onAppear fires again
        runtime.set_scroll_offset("Lazy", crate::layout::Point { x: 0.0, y: 0.0 });
        let _ = runtime.display_frame(&Lazy, size);
        runtime.pump();
        let reborn = APPEARED.with(|log| log.borrow().iter().filter(|row| **row == 0).count());
        assert!(
            reborn > first_mount,
            "the row was born again: {first_mount} then {reborn}"
        );
    }

    #[test]
    fn a_shrinking_count_clamps_the_window_and_the_offset() {
        #[derive(Clone, Copy)]
        struct Shrinker {
            count: State<usize>,
        }

        impl Component for Shrinker {
            fn body(self) -> impl View {
                let count = self.count.get();
                virtual_list(
                    count,
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
            }
        }

        let size = crate::layout::Size {
            width: 200.0,
            height: 100.0,
        };
        let shrinker = Shrinker {
            count: State::new(10_000),
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&shrinker, size);
        runtime.set_scroll_offset("Shrinker", crate::layout::Point { x: 0.0, y: 8000.0 });
        let _ = runtime.display_frame(&shrinker, size);

        // the filter empties almost everything: the window clamps, the
        // retained offset re-clamps at place, the content shrinks
        shrinker.count.set(5);
        let shrunk = runtime.display_frame(&shrinker, size);
        assert!(shrunk.iter().any(|command| match command {
            crate::layout::DrawCommand::TextLine { content, .. } => {
                content.as_ref() == "item 0"
            }
            _ => false,
        }));
        let result = runtime.layout(&shrinker, crate::layout::Proposal::exact(size));
        assert_eq!(result.scrolls.first().expect("region").content.height, 80.0);
    }

    #[test]
    fn a_dynamic_collection_lays_itself_out_on_either_axis() {
        use crate::layout::{DrawCommand, Proposal};

        let runtime = Runtime::new();
        let items = vec!["one", "two"];
        // a tab strip: the items sit side by side, the taller one sets
        // the height and the shorter one centers against it
        let strip = for_each(
            items.clone(),
            |id| id.to_string(),
            |id| match *id {
                "one" => Either::First(text(*id)),
                _ => Either::Second(text(*id).padding_length(4.0)),
            },
        )
        .horizontal()
        .spacing(6.0);

        let ink: Vec<(f64, f64)> = runtime
            .layout(&strip, Proposal::unspecified())
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine { origin, .. } => Some((origin.x, origin.y)),
                _ => None,
            })
            .collect();
        // PixelFont: 8px a glyph, 16 tall. "one" is 24 wide, the gap is
        // 6, the padded "two" starts its ink 4 further in — and both
        // sit at y = 4, the centered offset inside a 24pt strip
        assert_eq!(ink, vec![(0.0, 4.0), (34.0, 4.0)]);

        let printed = runtime.render_stable(&strip);
        assert!(
            printed.contains("ForEach (2, axis: .horizontal, spacing: 6)"),
            "the print says how it lays out: {printed}"
        );
        let column = for_each(items, |id| id.to_string(), |id| text(*id));
        assert!(
            runtime.render_stable(&column).contains("ForEach (2)"),
            "the default column prints as it always did"
        );
        // a cross alignment of its own — the frame-per-row a page used to
        // write to center a column of headings, said once on the run
        let rows = vec!["a", "b"];
        let centered = for_each(rows, |id| id.to_string(), |id| text(*id))
            .cross_alignment(crate::layout::CrossAlign::Center);
        assert!(
            runtime
                .render_stable(&centered)
                .contains("ForEach (2, alignment: Center)"),
            "a cross alignment of its own says so"
        );
    }

    /// A look whose face is this text's, as a stream would define it.
    fn look_with(text: crate::dom::DomText) -> crate::dom::DomPatch {
        crate::dom::DomPatch::DefineRule {
            rule: 0,
            kind: crate::dom::CreateKind::Text,
            flags: 0,
            style: Box::default(),
            layout: Box::default(),
            text: Some(Box::new(text)),
        }
    }

    #[test]
    fn the_weight_scale_travels_as_a_number() {
        use crate::text_engine::Weight;
        // the nine the vocabulary can now spell, and the code each one
        // travels as — the glue's table is indexed by exactly this. The
        // light end joined after the first six, so it follows them
        let scale = [
            Weight::Thin,
            Weight::ExtraLight,
            Weight::Light,
            Weight::Regular,
            Weight::Medium,
            Weight::Semibold,
            Weight::Bold,
            Weight::ExtraBold,
            Weight::Black,
        ];
        let code_of = |weight: Weight| -> u8 {
            let text = crate::dom::DomText {
                content: std::sync::Arc::from("x"),
                color: Color::BLACK,
                inherits_ink: false,
                font: crate::text_engine::FontSpec {
                    weight,
                    ..crate::text_engine::FontSpec::DEFAULT
                },
                line_height: None,
                text_align: None,
                highlights: None,
                truncation: None,
                inherits_face: false,
            };
            let bytes = crate::dom::encode(&[look_with(text)]);
            // count(4), op(1), rule(8), kind(1), flags(1), a bare style
            // mask(4), a bare flow mask(2), the text flag(1) — then the
            // face: color(4), inherits(1), size(4), and the weight
            bytes[4 + 1 + 8 + 1 + 1 + 4 + 2 + 1 + 4 + 1 + 4]
        };
        let codes: Vec<u8> = scale.iter().map(|weight| code_of(*weight)).collect();
        assert_eq!(codes, vec![6, 7, 8, 0, 1, 2, 3, 4, 5]);
        // the glue mirrors them by hand: one CSS number per code
        let glue = include_str!("../../bunny_ui_web/glue/glue_dom.js");
        assert!(
            glue.contains("const CSS_WEIGHTS = [400, 500, 600, 700, 800, 900, 100, 200, 300];"),
            "the glue's weight table drifted from the engine's scale"
        );
        // and the modifier carries the name through to the printed tree
        let runtime = Runtime::new();
        let printed = runtime.render_stable(&text("heavy").font_weight(Weight::ExtraBold));
        assert!(printed.contains("[.fontWeight(.ExtraBold)]"), "{printed}");
    }

    #[test]
    fn a_vec_of_views_flattens_like_a_tuple() {
        let runtime = Runtime::new();
        // the same three children, spelled two ways — a Vec says what a
        // tuple says, which is what lets a list of unknown length exist
        let tupled = runtime.render_stable(&vstack((text("a"), text("b"), text("c"))));
        let listed = runtime.render_stable(&vstack(vec![text("a"), text("b"), text("c")]));
        assert_eq!(tupled, listed);
        // and it is Many, so it flattens INTO the stack rather than
        // wrapping itself in one
        assert_eq!(listed.matches("Text").count(), 3);
    }

    #[test]
    fn line_height_steps_the_lines_and_centres_them() {
        use crate::layout::{DrawCommand, Proposal};
        let runtime = Runtime::new();
        let line_tops = |display: &crate::layout::DisplayList| -> Vec<f64> {
            display
                .iter()
                .filter_map(|command| match command {
                    DrawCommand::TextLine { origin, .. } => Some(origin.y),
                    _ => None,
                })
                .collect()
        };
        // PixelFont is 8px a glyph, 16 tall; "aaa bbb" is 56 wide and
        // wraps in a 30pt column into "aaa" and "bbb". A 24pt line box
        // steps the lines by 24 and splits the 8pt of extra leading, so
        // the first line sits 4 down.
        let para = text("aaa bbb").line_height(24.0).frame_width(30.0);
        let stepped = line_tops(&runtime.layout(&para, Proposal::unspecified()).display);
        assert_eq!(
            stepped,
            vec![4.0, 28.0],
            "each line steps by 24, centred by a 4pt half-leading"
        );
        // and with no line height the lines step by the face's own 16
        let plain = text("aaa bbb").frame_width(30.0);
        let bare = line_tops(&runtime.layout(&plain, Proposal::unspecified()).display);
        assert_eq!(bare, vec![0.0, 16.0], "unset, the old face box stands");
    }

    #[test]
    fn field_line_height_steps_and_centres_the_inherited_editor_lines() {
        use crate::layout::{DrawCommand, Proposal};
        let runtime = Runtime::new();
        let note = State::new("alpha\nbeta\ngamma".to_string());
        let runs = |result: &crate::layout::LayoutResult| {
            result
                .display
                .iter()
                .filter_map(|command| match command {
                    DrawCommand::TextLine { origin, .. } => Some(origin.y),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        for (pitch, tops) in [(24.0, vec![9.0, 33.0, 57.0]), (12.0, vec![3.0, 15.0, 27.0])] {
            let view = vstack((text_editor("", note.binding()),)).line_height(pitch);
            let result = runtime.layout(&view, Proposal::unspecified());
            let field = result.fields.first().expect("the editor is placed");
            assert_eq!(
                field.line_height, pitch,
                "the editor inherits its column's line box"
            );
            assert_eq!(
                field.frame.size.height,
                3.0 * pitch + 10.0,
                "natural size uses the same pitch"
            );
            assert_eq!(
                runs(&result),
                tops,
                "each glyph splits the positive or negative half-leading"
            );
        }
        let plain = runtime.layout(
            &vstack((text_editor("", note.binding()),)),
            Proposal::unspecified(),
        );
        assert_eq!(plain.fields[0].line_height, 16.0);
        assert_eq!(plain.fields[0].frame.size.height, 58.0);
        assert_eq!(runs(&plain), vec![5.0, 21.0, 37.0]);
        let one = runtime.layout(
            &vstack((text_field("", note.binding()),)).line_height(24.0),
            Proposal::unspecified(),
        );
        assert_eq!(one.fields[0].line_height, 24.0);
        assert_eq!(one.fields[0].frame.size.height, 34.0);
        assert_eq!(runs(&one), vec![9.0]);
    }

    #[test]
    fn field_line_height_keeps_pointer_caret_and_reveal_on_the_line_box() {
        use crate::layout::{DrawCommand, Proposal, Size};
        use crate::text_input::EditCommand;
        #[derive(Clone, Copy)]
        struct Panel {
            note: State<String>,
        }
        impl Component for Panel {
            fn body(self) -> impl View {
                text_editor("", self.note.binding())
                    .line_height(24.0)
                    .frame(120.0, 56.0)
            }
        }
        let runtime = Runtime::new();
        let view = Panel {
            note: State::new("alpha\nbeta\ngamma".to_string()),
        };
        runtime.render_stable(&view);
        let viewport = Proposal::exact(Size {
            width: 120.0,
            height: 56.0,
        });
        let result = runtime.layout(&view, viewport);
        let field = result.fields.first().expect("the editor is placed").clone();
        assert!(runtime.pointer_clicked(field.run.origin.x, field.run.origin.y + 26.0, 1, false));
        assert_eq!(
            runtime.ime_snapshot().expect("focused editor").selected,
            (6, 0)
        );
        assert!(runtime.key(EditCommand::End(false)).applied);
        let tail = runtime.layout(&view, viewport);
        assert_eq!(
            runtime.ime_snapshot().expect("focused editor").selected,
            (16, 0)
        );
        assert_eq!(
            runtime.scroll_offset(&field.path).y,
            26.0,
            "the last line fits the padded viewport"
        );
        let caret = tail
            .display
            .iter()
            .find_map(|command| match command {
                DrawCommand::FillRect { rect, color, .. }
                    if *color == crate::theme::current().caret =>
                {
                    Some(*rect)
                }
                _ => None,
            })
            .expect("the focused editor paints a caret");
        assert_eq!(caret.origin.y, 27.0);
        assert_eq!(
            caret.size.height, 24.0,
            "caret covers the declared line box"
        );
        assert_eq!(
            runtime.ime_snapshot().expect("focused editor").caret_rect,
            caret
        );
        assert!(runtime.key(EditCommand::SelectAll).applied);
        let selected = runtime.layout(&view, viewport);
        let bands = selected
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::FillRect { rect, color, .. }
                    if *color == crate::theme::current().selection =>
                {
                    Some(rect.size.height)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(!bands.is_empty());
        assert!(
            bands.iter().all(|height| *height == 24.0),
            "selection uses the same line box"
        );
    }

    #[test]
    fn field_line_height_keeps_overlapping_glyphs_at_the_clip() {
        use crate::layout::{DrawCommand, Point, Proposal, Size};
        #[derive(Clone, Copy)]
        struct Panel {
            note: State<String>,
        }
        impl Component for Panel {
            fn body(self) -> impl View {
                text_editor("", self.note.binding())
                    .line_height(1.0)
                    .frame(120.0, 20.0)
            }
        }
        let runtime = Runtime::new();
        let panel = Panel {
            note: State::new("a\n".repeat(20)),
        };
        runtime.render_stable(&panel);
        let viewport = Proposal::exact(Size {
            width: 120.0,
            height: 20.0,
        });
        let first = runtime.layout(&panel, viewport);
        let path = first
            .fields
            .first()
            .expect("the editor is placed")
            .path
            .clone();
        runtime.set_scroll_offset(&path, Point { x: 0.0, y: 10.0 });
        let scrolled = runtime.layout(&panel, viewport);
        let tops = scrolled
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine { origin, .. } => Some(origin.y),
                _ => None,
            })
            .collect::<Vec<_>>();
        // Sixteen-point glyphs overlap their one-point line boxes. A glyph
        // whose box is above the viewport still paints into it; row culling
        // must include that ink, including more than one preceding row.
        assert_eq!(
            tops,
            (0..20).map(|row| f64::from(row) - 12.5).collect::<Vec<_>>()
        );
    }

    #[test]
    fn what_a_task_lands_reaches_the_next_frame() {
        #[derive(Clone, Copy)]
        struct Panel {
            lines: State<usize>,
        }

        impl Component for Panel {
            fn body(self) -> impl View {
                text(format!("{} lines", self.lines.get()))
            }
        }

        let runtime = Runtime::new();
        let view = Panel {
            lines: State::new(0),
        };
        assert!(runtime.render_stable(&view).contains("0 lines"));

        // the APP owns the work and the thread; the bridge is the
        // channel, and the engine only learns the result
        let (sender, receiver) = motor::task::channel::<usize>();
        let lines = view.lines;
        let task = runtime.spawn(async move {
            while let Some(count) = receiver.recv().await {
                lines.set(count);
            }
        });
        std::thread::spawn(move || {
            sender.send(3).expect("the panel is reading");
            sender.send(7).expect("the panel is reading");
        })
        .join()
        .expect("the worker");

        // one settle drains what landed and renders with it
        assert!(runtime.render_stable(&view).contains("7 lines"));

        // and the view stops hearing when the task is gone
        drop(task);
        assert_eq!(motor::task::pending(), 0);
    }

    #[test]
    fn a_task_starts_once_and_dies_with_its_view() {
        use std::cell::Cell;

        #[derive(Clone)]
        struct Screen {
            open: State<bool>,
            other: State<usize>,
            starts: Rc<Cell<usize>>,
        }

        impl Component for Screen {
            fn body(self) -> impl View {
                let starts = Rc::clone(&self.starts);
                if self.open.get() {
                    Either::First(
                        text(format!("watching {}", self.other.get())).task(move || {
                            starts.set(starts.get() + 1);
                            // a job that never finishes: what matters
                            // here is who ends it
                            std::future::pending::<()>()
                        }),
                    )
                } else {
                    Either::Second(text("closed"))
                }
            }
        }

        let runtime = Runtime::new();
        let view = Screen {
            open: State::new(true),
            other: State::new(0),
            starts: Rc::new(Cell::new(0)),
        };

        let printed = runtime.render_stable(&view);
        assert!(
            printed.contains("[.task()]"),
            "the print says it: {printed}"
        );
        assert_eq!(view.starts.get(), 1, "the task started on appearance");
        assert_eq!(motor::task::pending(), 1);

        // a re-render for another reason never restarts it
        view.other.set(1);
        runtime.render_stable(&view);
        assert_eq!(view.starts.get(), 1, "a re-render is not a restart");
        assert_eq!(motor::task::pending(), 1);

        // the view leaves the tree: the identity sweep drops the slot,
        // and dropping the handle cancels
        view.open.set(false);
        runtime.render_stable(&view);
        assert_eq!(motor::task::pending(), 0, "the task died with the view");
    }

    #[test]
    fn a_named_view_is_addressed_by_its_name_not_its_place() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Stripe {
            extra: State<bool>,
        }

        impl Component for Stripe {
            fn body(self) -> impl View {
                // a slot arrives above the named one; without the name
                // the hit path of the git slot would shift with it
                let head = if self.extra.get() {
                    Either::First(text("search").on_click(|| {}))
                } else {
                    Either::Second(empty())
                };
                vstack((
                    head,
                    text("files").on_click(|| {}).id("explorer"),
                    text("branch").on_click(|| {}).id("git"),
                ))
            }
        }

        let runtime = Runtime::new();
        let view = Stripe {
            extra: State::new(false),
        };
        let viewport = Proposal::exact(Size {
            width: 40.0,
            height: 200.0,
        });
        let path_of = |result: &crate::layout::LayoutResult, name: &str| {
            result
                .hits
                .iter()
                .find(|(path, _)| path.contains(name))
                .map(|(path, _)| path.clone())
                .unwrap_or_default()
        };

        let before = runtime.layout(&view, viewport);
        let git = path_of(&before, "[git]");
        assert!(git.contains("[git]"), "the name is in the address: {git}");

        view.extra.set(true);
        let after = runtime.layout(&view, viewport);
        assert_eq!(
            path_of(&after, "[git]"),
            git,
            "a new sibling above renames nothing"
        );
        assert!(
            runtime.render_stable(&view).contains("[.id(\"git\")]"),
            "the print says the name"
        );
    }

    #[test]
    fn a_sleeping_task_wakes_on_the_engines_clock() {
        #[derive(Clone, Copy)]
        struct Debounced {
            typed: State<usize>,
            searched: State<usize>,
        }

        impl Component for Debounced {
            fn body(self) -> impl View {
                let searched = self.searched;
                let typed = self.typed;
                // the search field's recipe: every keystroke restarts
                // the task, so only the last one reaches the work
                text(format!("searched {}", searched.get())).task_id(
                    typed.get(),
                    move || async move {
                        task::sleep(std::time::Duration::from_millis(250)).await;
                        searched.set(typed.get());
                    },
                )
            }
        }

        let runtime = Runtime::new();
        let view = Debounced {
            typed: State::new(1),
            searched: State::new(0),
        };
        runtime.render_stable(&view);
        assert!(runtime.wants_frame(), "a sleeper keeps the clock moving");

        // 200ms of frames: still waiting
        for _ in 0..12 {
            runtime.tick(1.0 / 60.0);
        }
        runtime.render_stable(&view);
        assert_eq!(view.searched.get(), 0, "not yet");

        // a keystroke restarts the wait
        view.typed.set(2);
        runtime.render_stable(&view);
        for _ in 0..12 {
            runtime.tick(1.0 / 60.0);
        }
        runtime.render_stable(&view);
        assert_eq!(view.searched.get(), 0, "the restart threw the wait away");

        for _ in 0..4 {
            runtime.tick(1.0 / 60.0);
        }
        runtime.render_stable(&view);
        assert_eq!(
            view.searched.get(),
            2,
            "the last keystroke is the one that searched"
        );
        assert!(!runtime.wants_frame(), "and the driver goes back to sleep");
    }

    #[test]
    fn the_driver_beats_at_the_sleepers_pace_and_not_the_displays() {
        use crate::anim::FramePace;

        #[derive(Clone, Copy)]
        struct Polling {
            millis: State<u64>,
        }

        impl Component for Polling {
            fn body(self) -> impl View {
                let millis = self.millis;
                // the shape every poll loop has: wake, look, wait again
                text("polling").task_id(millis.get(), move || async move {
                    loop {
                        task::sleep(std::time::Duration::from_millis(millis.get())).await;
                    }
                })
            }
        }

        let runtime = Runtime::new();
        let view = Polling {
            millis: State::new(33),
        };
        runtime.render_stable(&view);
        assert!(runtime.wants_frame(), "a sleeper keeps the clock moving");
        let FramePace::Slow(step) = runtime.frame_pace() else {
            panic!("a sleeper alone never asks for the display link")
        };
        assert!(
            (step - 0.033).abs() < 1e-6,
            "the beat is the sleeper's own deadline: {step}"
        );

        // the id that changes throws the old wait away and starts a
        // shorter one the display link already outruns
        view.millis.set(5);
        runtime.render_stable(&view);
        assert_eq!(
            runtime.frame_pace(),
            FramePace::Display,
            "under one display frame the link is the better driver"
        );
    }

    #[test]
    fn an_empty_virtual_list_asks_for_no_row() {
        use crate::layout::{Proposal, Size};
        use std::cell::Cell;

        let asked = Rc::new(Cell::new(0));
        let list = {
            let asked = Rc::clone(&asked);
            virtual_list(
                0,
                move |index| {
                    asked.set(asked.get() + 1);
                    index.to_string()
                },
                |index| text(format!("row {index}")),
            )
        };

        let runtime = Runtime::new();
        runtime.layout(
            &list,
            Proposal::exact(Size {
                width: 200.0,
                height: 100.0,
            }),
        );
        assert_eq!(
            asked.get(),
            0,
            "a list still waiting for its data has no row to ask about"
        );
    }

    #[test]
    fn a_skipped_view_keeps_its_task() {
        use std::cell::Cell;

        #[derive(Clone)]
        struct Watcher {
            starts: Rc<Cell<usize>>,
        }

        impl Component for Watcher {
            fn body(self) -> impl View {
                let starts = Rc::clone(&self.starts);
                text("watching").task(move || {
                    starts.set(starts.get() + 1);
                    std::future::pending::<()>()
                })
            }
        }

        #[derive(Clone)]
        struct Screen {
            ticks: State<usize>,
            starts: Rc<Cell<usize>>,
        }

        impl Component for Screen {
            fn body(self) -> impl View {
                vstack((
                    text(format!("tick {}", self.ticks.get())),
                    Watcher {
                        starts: Rc::clone(&self.starts),
                    },
                ))
            }
        }

        let runtime = Runtime::new();
        let view = Screen {
            ticks: State::new(0),
            starts: Rc::new(Cell::new(0)),
        };
        runtime.render_stable(&view);
        assert_eq!(motor::task::pending(), 1);

        // the parent re-renders and the child is SKIPPED — its effects
        // still come from the retention, so the task is still declared
        view.ticks.set(1);
        runtime.render_stable(&view);
        assert!(
            !runtime
                .body_runs()
                .iter()
                .any(|path| path.contains("Watcher")),
            "the child was skipped: {:?}",
            runtime.body_runs()
        );
        assert_eq!(view.starts.get(), 1, "and it was not restarted");
        assert_eq!(motor::task::pending(), 1, "nor cancelled by the sweep");
    }

    #[test]
    fn a_task_restarts_when_its_id_moves() {
        use std::cell::Cell;

        #[derive(Clone)]
        struct Detail {
            file: State<usize>,
            starts: Rc<Cell<usize>>,
        }

        impl Component for Detail {
            fn body(self) -> impl View {
                let starts = Rc::clone(&self.starts);
                // the id is the file being read: another file, another
                // read, and the one in flight is cancelled
                text("detail").task_id(self.file.get(), move || {
                    starts.set(starts.get() + 1);
                    std::future::pending::<()>()
                })
            }
        }

        let runtime = Runtime::new();
        let view = Detail {
            file: State::new(0),
            starts: Rc::new(Cell::new(0)),
        };
        let printed = runtime.render_stable(&view);
        assert!(printed.contains("[.task(id:)]"), "{printed}");
        assert_eq!(view.starts.get(), 1);

        runtime.render_stable(&view);
        assert_eq!(view.starts.get(), 1, "the same id keeps the same task");

        view.file.set(1);
        runtime.render_stable(&view);
        assert_eq!(view.starts.get(), 2, "a new id starts the work again");
        assert_eq!(motor::task::pending(), 1, "and the old one is gone");
    }

    #[test]
    fn a_layered_stack_hugs_the_edge_it_was_given() {
        use crate::layout::{DrawCommand, Proposal, Size};

        let accent = Color::hex(0xFF6600);
        let runtime = Runtime::new();
        // the active row: a 2pt accent bar layered over a background
        // that fills the whole row
        let bar_x = |alignment| {
            let row = zstack!(
                spacer().background_color(theme::panel()),
                spacer().frame(2.0, 20.0).background_color(accent),
            )
            .alignment(alignment);
            runtime
                .layout(
                    &row,
                    Proposal::exact(Size {
                        width: 120.0,
                        height: 20.0,
                    }),
                )
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::FillRect { rect, color, .. } if *color == accent => {
                        Some(rect.origin.x)
                    }
                    _ => None,
                })
                .expect("the bar paints")
        };

        assert_eq!(bar_x(Alignment::Leading), 0.0, "hugs the leading edge");
        assert_eq!(bar_x(Alignment::Center), 59.0, "centered, as always");
        assert_eq!(bar_x(Alignment::Trailing), 118.0, "hugs the trailing edge");
    }

    #[test]
    fn animated_rows_slide_on_reorder_and_settle_on_the_real_frame() {
        use crate::anim::Spring;

        #[derive(Clone, Copy)]
        struct Board {
            flipped: State<bool>,
        }

        impl Component for Board {
            fn body(self) -> impl View {
                let items = if self.flipped.get() {
                    vec!["b", "a"]
                } else {
                    vec!["a", "b"]
                };
                for_each(
                    items,
                    |id| id.to_string(),
                    |id| text(*id).animated(Spring::smooth()),
                )
            }
        }

        let size = crate::layout::Size {
            width: 80.0,
            height: 64.0,
        };
        let line_of = |display: &crate::layout::DisplayList, needle: &str| {
            display
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine {
                        origin, content, ..
                    } if content.as_ref() == needle => Some(origin.y),
                    _ => None,
                })
                .expect("the row paints its text")
        };

        let board = Board {
            flipped: State::new(false),
        };
        let runtime = Runtime::new();
        let mounted = runtime.display_frame(&board, size);
        assert_eq!(line_of(&mounted, "a"), 0.0);
        assert_eq!(line_of(&mounted, "b"), 16.0);
        assert!(!runtime.wants_frame(), "mount seeds at rest");

        // the flip: same frame still paints the OLD positions
        board.flipped.set(true);
        let held = runtime.display_frame(&board, size);
        assert_eq!(line_of(&held, "a"), 0.0, "the flight starts from rest");
        assert_eq!(line_of(&held, "b"), 16.0);
        assert!(runtime.wants_frame());

        // in flight: strictly between the endpoints
        runtime.tick(1.0 / 120.0);
        let flying = runtime.animation_frame(&board, size);
        let a = line_of(&flying, "a");
        let b = line_of(&flying, "b");
        assert!(a > 0.0 && a < 16.0, "a slides down: {a}");
        assert!(b > 0.0 && b < 16.0, "b slides up: {b}");

        // run dry: the settled frame IS the plain frame
        let mut guard = 0;
        while runtime.wants_frame() && guard < 600 {
            runtime.tick(1.0 / 120.0);
            let _ = runtime.animation_frame(&board, size);
            guard += 1;
        }
        assert!(guard < 600, "the slide settles");
        let settled = runtime.animation_frame(&board, size);
        let control = Runtime::new();
        let target = control.display_frame(
            &Board {
                flipped: State::new(true),
            },
            size,
        );
        assert_eq!(settled.as_slice(), target.as_slice());
    }

    #[test]
    fn a_looping_box_reads_the_phase_and_a_step_repaints_it_alone() {
        use crate::anim::Loop;
        use crate::custom::canvas;

        // a box whose picture IS the phase: the red channel counts it
        #[derive(Clone, Copy)]
        struct Mark;
        impl Component for Mark {
            fn body(self) -> impl View {
                canvas(|ctx, p| {
                    let red = (ctx.phase * 255.0).round() as u8;
                    p.fill(ctx.bounds(), crate::layout::Color::rgba(red, 0, 0, 255));
                })
                .looping(Loop::secs(1.0).fps(4.0))
                .frame(20.0, 20.0)
            }
        }

        let red_of = |display: &crate::layout::DisplayList| {
            display
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::FillRect { color, .. } => Some(color.r),
                    _ => None,
                })
                .expect("the box paints its fill")
        };

        let size = crate::layout::Size {
            width: 20.0,
            height: 20.0,
        };
        let runtime = Runtime::new();
        let mounted = runtime.display_frame(&Mark, size);
        assert_eq!(red_of(&mounted), 0, "the clock seeds on the still frame");
        assert!(runtime.wants_frame(), "a live loop keeps frames coming");
        assert_eq!(
            runtime.frame_pace(),
            crate::anim::FramePace::Slow(0.25),
            "loops alone ask one frame per step"
        );

        // inside the first step: nothing anywhere
        assert!(!runtime.tick(0.1).any());
        assert!(runtime.live_islands(1).is_empty());

        // crossing a step: the island repaints, the scene never asked
        let moved = runtime.tick(0.16);
        assert!(
            moved.islands && !moved.scene,
            "a loop never asks for layout"
        );
        let blits = runtime.live_islands(1);
        assert_eq!(blits.len(), 1);
        let first = &blits[0];
        assert_eq!((first.width, first.height), (20, 20));
        assert_eq!(first.frame.size.width, 20.0);
        assert_eq!(
            first.premultiplied[0], 64,
            "the pixels carry the quarter phase"
        );
        assert!(runtime.live_islands(1).is_empty(), "the step was drained");

        // the next step paints a DIFFERENT picture
        assert!(runtime.tick(0.25).islands);
        let second = runtime.live_islands(1);
        assert_eq!(second.len(), 1);
        assert_ne!(second[0].premultiplied[0], first.premultiplied[0]);

        // an ordinary scene frame paints the CURRENT phase — the box
        // never jumps back when the app changes around it
        let scene = runtime.animation_frame(&Mark, size);
        assert_eq!(red_of(&scene), second[0].premultiplied[0]);
    }

    #[test]
    fn the_scene_without_the_live_slices_keeps_everything_else() {
        use crate::anim::Loop;
        use crate::custom::canvas;

        #[derive(Clone, Copy)]
        struct Bar;
        impl Component for Bar {
            fn body(self) -> impl View {
                hstack!(
                    canvas(|ctx, p| {
                        p.fill(ctx.bounds(), crate::layout::Color::rgba(1, 2, 3, 255));
                    })
                    .looping(Loop::secs(1.0))
                    .frame(10.0, 10.0),
                    text("beside the mark")
                )
            }
        }

        let runtime = Runtime::new();
        let size = crate::layout::Size {
            width: 120.0,
            height: 20.0,
        };
        let full = runtime.display_frame(&Bar, size);
        let slices = runtime.live_slices();
        assert_eq!(slices.len(), 1, "one live box, one slice");
        // the scene DOES hold the box — carving is a choice, and a
        // shell that declines it (a window mid-resize, where a layer of
        // its own would land in a different beat) draws the box like
        // anything else
        assert!(full.iter().any(|command| matches!(
            command,
            crate::layout::DrawCommand::FillRect { color, .. }
                if color.r == 1 && color.g == 2 && color.b == 3
        )));
        let carved = full.without_slices(&slices);
        // the box's commands (its clip pair and its fill) leave; the
        // text beside it stays
        let (start, end) = slices[0];
        assert_eq!(
            carved.as_slice().len(),
            full.as_slice().len() - (end - start)
        );
        assert!(carved.iter().all(|command| !matches!(
            command,
            crate::layout::DrawCommand::FillRect { color, .. }
                if color.r == 1 && color.g == 2 && color.b == 3
        )));
        assert!(
            carved
                .iter()
                .any(|command| matches!(command, crate::layout::DrawCommand::TextLine { .. }))
        );
    }

    #[test]
    fn a_step_that_paints_the_same_picture_blits_nothing() {
        use crate::anim::Loop;
        use crate::custom::canvas;

        // alive, but blind to the phase: steps arrive, pixels never move
        #[derive(Clone, Copy)]
        struct Steady;
        impl Component for Steady {
            fn body(self) -> impl View {
                canvas(|ctx, p| {
                    p.fill(ctx.bounds(), crate::layout::Color::rgba(9, 9, 9, 255));
                })
                .looping(Loop::secs(1.0).fps(10.0))
                .frame(8.0, 8.0)
            }
        }

        let runtime = Runtime::new();
        let size = crate::layout::Size {
            width: 8.0,
            height: 8.0,
        };
        let _ = runtime.display_frame(&Steady, size);
        assert!(runtime.tick(0.15).islands);
        assert_eq!(
            runtime.live_islands(1).len(),
            1,
            "the first step seeds the ledger"
        );
        assert!(runtime.tick(0.1).islands);
        assert!(
            runtime.live_islands(1).is_empty(),
            "the ledger drops a step that paints the same picture"
        );
    }

    #[test]
    fn an_ordinary_frame_never_repaints_an_unchanged_live_box() {
        use crate::anim::Loop;
        use crate::custom::canvas;

        #[derive(Clone, Copy)]
        struct Mark;
        impl Component for Mark {
            fn body(self) -> impl View {
                canvas(|ctx, p| {
                    let red = (ctx.phase * 255.0).round() as u8;
                    p.fill(ctx.bounds(), crate::layout::Color::rgba(red, 0, 0, 255));
                })
                .looping(Loop::secs(1.0).fps(4.0))
                .frame(12.0, 12.0)
            }
        }

        let runtime = Runtime::new();
        let size = crate::layout::Size {
            width: 12.0,
            height: 12.0,
        };
        let _ = runtime.display_frame(&Mark, size);
        // the first ordinary present seeds the surface...
        assert_eq!(runtime.live_islands_all(1).len(), 1);
        // ...and the next one (a wake, a poll — no step between them)
        // rasters NOTHING: the ledger answers for the app's chatter
        assert!(runtime.live_islands_all(1).is_empty());
        // the placement is still re-announced for the layer to follow
        assert_eq!(runtime.live_frames().len(), 1);
        // a real step still repaints exactly once
        assert!(runtime.tick(0.3).islands);
        assert_eq!(runtime.live_islands(1).len(), 1);
    }

    /// A live box owns a surface, and a surface holds the pixels it was
    /// handed: place it bigger without new pixels and it STRETCHES the
    /// old ones. The window resize is where that shows — the editor
    /// deforms while the chrome around it stays sharp.
    #[test]
    fn a_live_box_that_grows_owes_its_surface_new_pixels() {
        use crate::anim::Loop;
        use crate::custom::canvas;

        // the paint does NOT depend on the box's width: a caret is a
        // caret whatever the window does. That is precisely the box the
        // old ledger dropped on a resize.
        #[derive(Clone, Copy)]
        struct Caret;
        impl Component for Caret {
            fn body(self) -> impl View {
                canvas(|ctx, p| {
                    let on = ctx.phase < 0.5;
                    p.fill(
                        crate::layout::Rect {
                            origin: crate::layout::Point { x: 0.0, y: 0.0 },
                            size: crate::layout::Size {
                                width: 2.0,
                                height: 12.0,
                            },
                        },
                        crate::layout::Color::rgba(0, 0, 0, if on { 255 } else { 0 }),
                    );
                })
                .looping(Loop::secs(1.0).fps(2.0))
            }
        }

        let runtime = Runtime::new();
        let narrow = crate::layout::Size {
            width: 100.0,
            height: 40.0,
        };
        let _ = runtime.display_frame(&Caret, narrow);
        let seed = runtime.live_islands_all(1);
        assert_eq!(seed.len(), 1, "the first present seeds the surface");
        assert_eq!(seed[0].width, 2, "only the opaque caret needs storage");
        // an unchanged frame still costs no raster — the whole point of
        // the ledger, and it must survive this fix
        assert!(runtime.live_islands_all(1).is_empty());

        // the window grows. The box paints the SAME two-by-twelve bar,
        // so the cropped picture is unchanged. The ledger still owes a
        // fresh size decision instead of stretching the preceding texture.
        let wide = crate::layout::Size {
            width: 300.0,
            height: 40.0,
        };
        let _ = runtime.display_frame(&Caret, wide);
        let grown = runtime.live_islands_all(1);
        assert_eq!(grown.len(), 1, "a box that grew owes new pixels");
        assert_eq!(
            grown[0].width, 2,
            "the new size still contains the whole caret"
        );
        assert_eq!(grown[0].frame.size.width, 2.0, "placed without stretching");
        assert_eq!(grown[0].premultiplied, seed[0].premultiplied);
        // and settling at the new size goes quiet again
        assert!(runtime.live_islands_all(1).is_empty());

        // the same law for the SCALE: dragging the window to a retina
        // screen re-rasters, because those are new pixels too
        let retina = runtime.live_islands_all(2);
        assert_eq!(retina.len(), 1, "a new scale is new pixels");
        assert_eq!(retina[0].width, 4);
        assert_eq!(retina[0].height, 24);
        assert_eq!(retina[0].frame, grown[0].frame);
        assert!(runtime.live_islands_all(2).is_empty());

        // Same physical canvas, different device scale: the caret still
        // occupies two logical points and needs a different number of pixels.
        let double = crate::layout::Size {
            width: 600.0,
            height: 80.0,
        };
        let _ = runtime.display_frame(&Caret, double);
        let low_density = runtime.live_islands_all(1);
        assert_eq!(low_density.len(), 1);
        assert_eq!((low_density[0].width, low_density[0].height), (2, 12));
        assert_eq!(low_density[0].frame, retina[0].frame);
    }

    /// A mark anchored to the TOP does not move when the window grows
    /// taller — its layout position is the same number before and
    /// after. Whatever a shell does with its surface has to preserve
    /// that: a world where the mark's position depends on the window's
    /// height is a world where a placement that has not happened yet is
    /// already wrong, and the error grows with the drag.
    #[test]
    fn a_top_anchored_live_box_does_not_move_when_the_window_grows() {
        use crate::anim::Loop;
        use crate::custom::canvas;

        #[derive(Clone, Copy)]
        struct Bar;
        impl Component for Bar {
            fn body(self) -> impl View {
                vstack!(
                    canvas(|ctx, p| {
                        p.fill(ctx.bounds(), crate::layout::Color::BLACK);
                    })
                    .looping(Loop::secs(4.8).fps(5.0))
                    .frame(24.0, 24.0),
                    spacer(),
                )
            }
        }

        let runtime = Runtime::new();
        let short = runtime.display_frame(
            &Bar,
            crate::layout::Size {
                width: 400.0,
                height: 300.0,
            },
        );
        let _ = short;
        let before = runtime.live_frames();
        assert_eq!(before.len(), 1);

        let _ = runtime.display_frame(
            &Bar,
            crate::layout::Size {
                width: 400.0,
                height: 900.0,
            },
        );
        let after = runtime.live_frames();
        assert_eq!(
            after[0].1.origin, before[0].1.origin,
            "three hundred points of window later, the mark is where it was",
        );
        assert_eq!(after[0].1.size, before[0].1.size);
    }

    /// A shell that dissolves a live box's surface (a window mid-resize
    /// draws the box into the scene instead) has to say so, or the
    /// ledger keeps answering for a surface that holds nothing and the
    /// box comes back empty.
    #[test]
    fn a_dissolved_surface_is_seeded_again_on_the_next_present() {
        use crate::anim::Loop;
        use crate::custom::canvas;

        #[derive(Clone, Copy)]
        struct Mark;
        impl Component for Mark {
            fn body(self) -> impl View {
                canvas(|ctx, p| {
                    p.fill(ctx.bounds(), crate::layout::Color::BLACK);
                })
                .looping(Loop::secs(1.0).fps(4.0))
                .frame(24.0, 24.0)
            }
        }

        let runtime = Runtime::new();
        let size = crate::layout::Size {
            width: 200.0,
            height: 60.0,
        };
        let _ = runtime.display_frame(&Mark, size);
        assert_eq!(
            runtime.live_islands_all(1).len(),
            1,
            "the first present seeds it"
        );
        assert!(
            runtime.live_islands_all(1).is_empty(),
            "and the next one costs nothing"
        );

        // the shell took the surfaces away — the box was drawn into the
        // scene while the window changed size
        runtime.forget_live_surfaces();
        assert_eq!(
            runtime.live_islands_all(1).len(),
            1,
            "the surface is gone, so the picture is owed again",
        );
        assert!(
            runtime.live_islands_all(1).is_empty(),
            "and then it settles"
        );
    }

    #[test]
    fn the_last_viewport_is_the_world_a_live_layer_flips_into() {
        use crate::anim::Loop;
        use crate::custom::canvas;

        #[derive(Clone, Copy)]
        struct Mark;
        impl Component for Mark {
            fn body(self) -> impl View {
                canvas(|ctx, p| {
                    p.fill(ctx.bounds(), crate::layout::Color::BLACK);
                })
                .looping(Loop::secs(1.0).fps(4.0))
                .frame(10.0, 10.0)
            }
        }

        let runtime = Runtime::new();
        assert_eq!(runtime.last_viewport(), None, "nothing was laid out yet");
        let size = crate::layout::Size {
            width: 220.0,
            height: 140.0,
        };
        let _ = runtime.display_frame(&Mark, size);
        assert_eq!(
            runtime.last_viewport(),
            Some(size),
            "the shell flips a live layer into THIS height, not the view's",
        );
    }

    #[test]
    fn reduce_motion_holds_a_looping_box_on_its_resting_frame() {
        use crate::anim::Loop;
        use crate::custom::canvas;

        #[derive(Clone, Copy)]
        struct Mark;
        impl Component for Mark {
            fn body(self) -> impl View {
                canvas(|ctx, p| {
                    let red = (ctx.phase * 255.0).round() as u8;
                    p.fill(ctx.bounds(), crate::layout::Color::rgba(red, 0, 0, 255));
                })
                .looping(Loop::secs(1.0).fps(4.0).still_at(0.5))
                .frame(20.0, 20.0)
            }
        }

        let runtime = Runtime::new();
        runtime.set_reduce_motion(true);
        let size = crate::layout::Size {
            width: 20.0,
            height: 20.0,
        };
        let mounted = runtime.display_frame(&Mark, size);
        let red = mounted
            .iter()
            .find_map(|command| match command {
                crate::layout::DrawCommand::FillRect { color, .. } => Some(color.r),
                _ => None,
            })
            .expect("the box paints its fill");
        assert_eq!(red, 128, "the resting frame, not the start of the loop");
        assert!(
            !runtime.wants_frame(),
            "no clock runs for a reduced-motion user"
        );
        assert!(!runtime.tick(1.0).any());
        assert_eq!(runtime.frame_pace(), crate::anim::FramePace::Idle);
    }

    #[test]
    fn scrolling_never_bends_an_animated_row() {
        use crate::anim::Spring;

        #[derive(Clone, Copy)]
        struct Rows;

        impl Component for Rows {
            fn body(self) -> impl View {
                list(
                    (0..10).collect::<Vec<_>>(),
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")).animated(Spring::smooth()),
                )
            }
        }

        #[derive(Clone, Copy)]
        struct Plain;

        impl Component for Plain {
            fn body(self) -> impl View {
                list(
                    (0..10).collect::<Vec<_>>(),
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
            }
        }

        let size = crate::layout::Size {
            width: 100.0,
            height: 100.0,
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&Rows, size);
        assert!(!runtime.wants_frame());

        // a wheel scroll moves the anchor, not the springs
        assert!(runtime.wheel(10.0, 10.0, 0.0, -40.0));
        let scrolled = runtime.display_frame(&Rows, size);
        assert!(
            !runtime.wants_frame(),
            "scrolling is 1:1 — no spring armed by the offset"
        );

        let control = Runtime::new();
        let _ = control.display_frame(&Plain, size);
        assert!(control.wheel(10.0, 10.0, 0.0, -40.0));
        let plain = control.display_frame(&Plain, size);
        assert_eq!(scrolled.as_slice(), plain.as_slice());
    }

    #[test]
    fn an_animated_region_reveals_over_ticks_and_the_wheel_cancels() {
        use crate::anim::Spring;

        #[derive(Clone, Copy)]
        struct Revealer {
            selected: State<usize>,
        }

        impl Component for Revealer {
            fn body(self) -> impl View {
                list(
                    (0..10).collect::<Vec<_>>(),
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
                .animated(Spring::smooth())
                .scroll_target(format!("row{}", self.selected.get()))
            }
        }

        let size = crate::layout::Size {
            width: 100.0,
            height: 48.0,
        };
        let revealer = Revealer {
            selected: State::new(0),
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&revealer, size);
        assert_eq!(runtime.scroll_offset("Revealer").y, 0.0);

        // the reveal flies instead of snapping
        revealer.selected.set(8);
        let _ = runtime.display_frame(&revealer, size);
        assert_eq!(
            runtime.scroll_offset("Revealer").y,
            0.0,
            "the offset has not jumped"
        );
        assert!(runtime.wants_frame(), "the flight is armed");
        runtime.tick(1.0 / 120.0);
        let mid = runtime.scroll_offset("Revealer").y;
        assert!(mid > 0.0, "the offset is moving: {mid}");

        let mut guard = 0;
        while runtime.wants_frame() && guard < 600 {
            runtime.tick(1.0 / 120.0);
            let _ = runtime.animation_frame(&revealer, size);
            guard += 1;
        }
        assert!(guard < 600, "the reveal settles");
        // the settled offset equals the snap the plain path would take:
        // row 8 bottom (144) minus the viewport (48) = 96
        assert_eq!(runtime.scroll_offset("Revealer").y, 96.0);

        // a new flight, and the wheel kills it mid-air
        revealer.selected.set(2);
        let _ = runtime.display_frame(&revealer, size);
        assert!(runtime.wants_frame());
        assert!(runtime.wheel(10.0, 10.0, 0.0, 8.0));
        assert!(!runtime.wants_frame(), "the wheel is sovereign");
        assert_eq!(runtime.scroll_offset("Revealer").y, 88.0);
    }

    #[test]
    fn borders_animate_and_a_boundary_closes_the_color_scope() {
        use crate::anim::Spring;
        use crate::layout::Color;

        const OFF: Color = Color {
            r: 40,
            g: 40,
            b: 200,
            a: 255,
        };
        const ON: Color = Color {
            r: 200,
            g: 40,
            b: 40,
            a: 255,
        };

        // the border color moves through the spring…
        #[derive(Clone, Copy)]
        struct Framed {
            on: State<bool>,
        }

        impl Component for Framed {
            fn body(self) -> impl View {
                let color = if self.on.get() { ON } else { OFF };
                text("x").border(color, 1.0).animated(Spring::smooth())
            }
        }

        let size = crate::layout::Size {
            width: 80.0,
            height: 32.0,
        };
        let framed = Framed {
            on: State::new(false),
        };
        let runtime = Runtime::new();
        let _ = runtime.display_frame(&framed, size);
        framed.on.set(true);
        let _ = runtime.display_frame(&framed, size);
        assert!(runtime.wants_frame(), "the border is in flight");

        // …but a child component's colors are its own business: the
        // scope closes at the boundary
        #[derive(Clone, Copy)]
        struct Inner {
            on: State<bool>,
        }

        impl Component for Inner {
            fn body(self) -> impl View {
                let color = if self.on.get() { ON } else { OFF };
                text("i").background_color(color)
            }
        }

        #[derive(Clone, Copy)]
        struct Outer {
            inner: Inner,
        }

        impl Component for Outer {
            fn body(self) -> impl View {
                self.inner.animated(Spring::smooth())
            }
        }

        let outer = Outer {
            inner: Inner {
                on: State::new(false),
            },
        };
        let sealed = Runtime::new();
        let _ = sealed.display_frame(&outer, size);
        outer.inner.on.set(true);
        let flipped = sealed.display_frame(&outer, size);
        let fill = flipped
            .iter()
            .find_map(|command| match command {
                crate::layout::DrawCommand::FillRect { color, .. } => Some(*color),
                _ => None,
            })
            .expect("the inner chip paints");
        assert_eq!(fill, ON, "the child's color jumps — the scope closed");
        assert!(!sealed.wants_frame());
    }

    #[test]
    fn reduce_motion_completes_instantly() {
        use crate::anim::Spring;
        use crate::layout::Color;

        const OFF: Color = Color {
            r: 40,
            g: 40,
            b: 200,
            a: 255,
        };
        const ON: Color = Color {
            r: 200,
            g: 40,
            b: 40,
            a: 255,
        };

        #[derive(Clone, Copy)]
        struct Chip {
            on: State<bool>,
        }

        impl Component for Chip {
            fn body(self) -> impl View {
                let color = if self.on.get() { ON } else { OFF };
                text("chip")
                    .background_color(color)
                    .animated(Spring::smooth())
            }
        }

        let size = crate::layout::Size {
            width: 120.0,
            height: 40.0,
        };
        let chip = Chip {
            on: State::new(false),
        };
        let runtime = Runtime::new();
        runtime.set_reduce_motion(true);
        let _ = runtime.display_frame(&chip, size);
        chip.on.set(true);
        let flipped = runtime.display_frame(&chip, size);
        let fill = flipped
            .iter()
            .find_map(|command| match command {
                crate::layout::DrawCommand::FillRect { color, .. } => Some(*color),
                _ => None,
            })
            .expect("the chip paints a background");
        assert_eq!(fill, ON, "reduce motion jumps to the target");
        assert!(!runtime.wants_frame());
        assert!(!runtime.tick(1.0 / 120.0).any());
    }

    #[test]
    fn a_tick_without_animations_asks_for_nothing() {
        // the frame-driver contract: a tick on a runtime with no live
        // animation reports no repaint and no wish for a next frame —
        // the shell parks the display link on this answer
        let runtime = Runtime::new();
        assert!(!runtime.tick(1.0 / 120.0).any());
        assert!(!runtime.wants_frame());
    }

    #[test]
    fn the_animation_frame_runs_zero_bodies_on_a_stable_tree() {
        #[derive(Clone, Copy)]
        struct Label;

        impl Component for Label {
            fn body(self) -> impl View {
                text("steady")
            }
        }

        let runtime = Runtime::new();
        let size = crate::layout::Size {
            width: 200.0,
            height: 100.0,
        };
        // a real event frame mounts the tree (settle + layout)
        let event_frame = runtime.display_frame(&Label, size);
        // the tick frame: layout only — same pixels, zero bodies
        let tick_frame = runtime.animation_frame(&Label, size);
        assert!(runtime.body_runs().is_empty(), "a tick never runs a body");
        assert_eq!(tick_frame.as_slice(), event_frame.as_slice());
    }

    #[test]
    fn a_named_scene_takes_the_stable_frame() {
        // every window of a shell is a NAMED scene: the pass root is the
        // scene's own segment, and the boundary is one level below it.
        // The stable frame must find that boundary, or a wheel, a hover
        // and a tick all pay a whole pass in every real window.
        #[derive(Clone, Copy)]
        struct Page {
            count: State<usize>,
        }

        impl Component for Page {
            fn body(self) -> impl View {
                text(format!("count {}", self.count.get()))
            }
        }

        let page = Page {
            count: State::new(0),
        };
        let size = crate::layout::Size {
            width: 200.0,
            height: 100.0,
        };
        for runtime in [Runtime::new(), Runtime::scene("w0")] {
            let mounted = runtime.display_frame(&page, size);
            let _ = crate::stats::take();
            let again = runtime.animation_frame(&page, size);
            let stats = crate::stats::take();
            assert_eq!(stats.body_passes, 0, "a stable frame runs no pass");
            assert_eq!(stats.assemblies, 0, "and rebuilds no table");
            assert_eq!(again.as_slice(), mounted.as_slice(), "the same pixels");

            // a change still gets its pass, and the picture follows
            page.count.set(page.count.get() + 1);
            let changed = runtime.display_frame(&page, size);
            assert_ne!(
                changed.as_slice(),
                mounted.as_slice(),
                "the new count is on screen"
            );
        }
    }

    #[test]
    fn a_pass_with_no_body_assembles_nothing() {
        use std::cell::Cell;

        // the tables the input doors read come from the retention. A pass
        // that ran no body and swept nothing left the retention as it
        // was, and must not rebuild them — and a body that DID run must
        // have its new closure answer the very same frame.
        #[derive(Clone)]
        struct Counter {
            label: State<usize>,
            pressed: Rc<Cell<usize>>,
        }

        impl Component for Counter {
            fn body(self) -> impl View {
                let label = self.label.get();
                let pressed = Rc::clone(&self.pressed);
                // the closure captures what THIS body read: an old table
                // would answer with the old number
                button(text(format!("at {label}")), move || pressed.set(label)).frame(200.0, 60.0)
            }
        }

        let counter = Counter {
            label: State::new(1),
            pressed: Rc::new(Cell::new(0)),
        };
        let size = crate::layout::Size {
            width: 200.0,
            height: 60.0,
        };
        crate::paranoid::force(crate::paranoid::ASSEMBLE);
        for runtime in [Runtime::new(), Runtime::scene("w0")] {
            counter.label.set(1);
            let _ = runtime.display_frame(&counter, size);
            let _ = crate::stats::take();
            for _ in 0..3 {
                let _ = runtime.display_frame(&counter, size);
            }
            assert_eq!(
                crate::stats::take().assemblies,
                0,
                "three clean frames, no table rebuilt"
            );

            runtime.pointer_clicked(100.0, 30.0, 1, false);
            runtime.pointer_released(100.0, 30.0);
            assert_eq!(counter.pressed.get(), 1, "the kept table still answers");

            counter.label.set(7);
            let _ = runtime.display_frame(&counter, size);
            assert!(
                crate::stats::take().entries_indexed >= 1,
                "a body ran: its registrations entered the tables"
            );
            runtime.pointer_clicked(100.0, 30.0, 1, false);
            runtime.pointer_released(100.0, 30.0);
            assert_eq!(
                counter.pressed.get(),
                7,
                "the new closure answers the same frame"
            );
        }
        crate::paranoid::release();
    }

    #[test]
    fn a_wake_with_no_news_needs_no_frame() {
        use std::cell::Cell;

        // a shell asks `needs_frame` after a turn of tasks. A poll that
        // found nothing must answer no; every way the scene can really
        // change must answer yes, with its reason.
        #[derive(Clone)]
        struct Feed {
            seen: State<usize>,
            quiet: State<usize>,
            heard: Rc<Cell<usize>>,
        }

        impl Component for Feed {
            fn body(self) -> impl View {
                let quiet = self.quiet;
                let heard = Rc::clone(&self.heard);
                // `quiet` has NO reader in any view: only this watcher
                text(format!("seen {}", self.seen.get())).on_change(
                    move || quiet.get(),
                    false,
                    move |_: &usize, now: &usize| heard.set(*now),
                )
            }
        }

        let feed = Feed {
            seen: State::new(0),
            quiet: State::new(0),
            heard: Rc::new(Cell::new(0)),
        };
        let size = crate::layout::Size {
            width: 200.0,
            height: 60.0,
        };
        let runtime = Runtime::scene("w0");
        assert!(
            runtime.needs_frame(),
            "a newborn scene needs its first frame"
        );
        let _ = runtime.display_frame(&feed, size);

        // a turn of tasks that wrote nothing
        runtime.poll_tasks();
        assert_eq!(
            runtime.frame_need(),
            crate::runtime::FrameNeed::default(),
            "no news, no frame"
        );

        // a write a view reads
        feed.seen.set(1);
        let need = runtime.frame_need();
        assert!(need.dirty && need.wrote, "{need:?}");
        let _ = runtime.display_frame(&feed, size);
        assert!(!runtime.needs_frame(), "the frame served it");

        // a write NO view reads, that an `on_change` watches: only a
        // frame's pump can find out
        feed.quiet.set(5);
        let need = runtime.frame_need();
        assert!(need.wrote && !need.dirty, "{need:?}");
        let _ = runtime.display_frame(&feed, size);
        assert_eq!(feed.heard.get(), 5, "the watcher fired on that frame");

        // the engine doors that move what a frame shows
        runtime.set_scroll_offset("w0/Feed", crate::layout::Point { x: 0.0, y: 4.0 });
        assert!(runtime.frame_need().asked, "a programmatic scroll");
        let _ = runtime.display_frame(&feed, size);
        assert!(!runtime.needs_frame());

        // …and the ones a shell calls on EVERY frame ask only when the
        // answer is new, or a frame would always ask for the next
        runtime.set_device_scale(2.0);
        assert!(runtime.frame_need().asked);
        let _ = runtime.display_frame(&feed, size);
        runtime.set_device_scale(2.0);
        runtime.set_overlay_bounds(None);
        assert!(!runtime.needs_frame(), "the same answers ask for nothing");

        // a task that changed data the engine cannot see says so
        crate::request_frame();
        assert!(runtime.frame_need().asked);
        let _ = runtime.display_frame(&feed, size);
        assert!(!runtime.needs_frame());

        // the environment, the insets
        runtime.set_environment(|_| {});
        assert!(runtime.frame_need().environment);
        let _ = runtime.display_frame(&feed, size);
        runtime.set_keyboard_inset(120.0);
        let need = runtime.frame_need();
        assert!(need.insets || need.environment, "{need:?}");
        let _ = runtime.display_frame(&feed, size);
        assert!(!runtime.needs_frame());
    }

    #[test]
    fn a_frame_lays_out_again_for_a_hover_only_when_a_box_paints_it() {
        // a page that scrolls under a pointer at rest changes the hovered
        // target on nearly every frame. The re-read keeps the target
        // honest either way; the SECOND layout is for a new picture.
        #[derive(Clone, Copy)]
        struct Rows {
            lit: bool,
        }

        impl Component for Rows {
            fn body(self) -> impl View {
                let lit = self.lit;
                let rows: Vec<_> = (0..40)
                    .map(|row| {
                        let label = text(format!("row {row}")).frame(200.0, 20.0);
                        let label = if lit {
                            erased(label.background_hovered(Color::rgba(255, 0, 0, 255)))
                        } else {
                            erased(label)
                        };
                        erased(label.on_click(|| {}).id(format!("row-{row}")))
                    })
                    .collect();
                scroll(vstack!(rows).spacing(0.0)).id("rows")
            }
        }

        let size = crate::layout::Size {
            width: 200.0,
            height: 100.0,
        };
        let hot = crate::layout::DrawCommand::FillRect {
            rect: crate::layout::Rect {
                origin: crate::layout::Point { x: 0.0, y: 0.0 },
                size: crate::layout::Size {
                    width: 0.0,
                    height: 0.0,
                },
            },
            color: Color::rgba(255, 0, 0, 255),
            corner_radius: Default::default(),
        };
        let paints_hot = |display: &crate::layout::DisplayList| {
            display.as_slice().iter().any(|command| {
                matches!((command, &hot), (
                    crate::layout::DrawCommand::FillRect { color, .. },
                    crate::layout::DrawCommand::FillRect { color: wanted, .. },
                ) if color == wanted)
            })
        };
        crate::paranoid::force(crate::paranoid::HOVER);
        for lit in [false, true] {
            let rows = Rows { lit };
            let runtime = Runtime::scene("w0");
            let _ = runtime.display_frame(&rows, size);
            runtime.pointer_moved(100.0, 50.0, false);
            let first = runtime.display_frame(&rows, size);
            assert_eq!(
                paints_hot(&first),
                lit,
                "the row under the pointer is lit only when it can be"
            );
            let before = runtime.interaction().hovered;

            // one whole row of travel: another row is under the pointer
            let _ = crate::stats::take();
            assert!(runtime.wheel(100.0, 50.0, 0.0, -20.0));
            let scrolled = runtime.display_frame(&rows, size);
            let stats = crate::stats::take();
            let after = runtime.interaction().hovered;
            assert_ne!(
                before, after,
                "the target stays honest: the re-read always runs"
            );
            if lit {
                assert_eq!(
                    stats.hover_relayouts, 1,
                    "a lit row is a new picture: laid out again"
                );
                assert!(paints_hot(&scrolled), "and the NEW row is the lit one");
            } else {
                assert_eq!(
                    stats.hover_relayouts, 0,
                    "no box paints the hover: one layout"
                );
            }
        }
        crate::paranoid::release();
    }

    /// A boundary is asked a few ways in one frame — a stack measures a
    /// flexible child twice, a stack of stacks doubles that, and each
    /// phase comes with and without a width — and it keeps every answer.
    /// At four kept, a tree asked six ways evicted two answers every
    /// frame and measured afresh at rest (Trinity's agent panel,
    /// 2026-10-03).
    #[test]
    fn a_boundary_asked_six_ways_keeps_all_six_answers() {
        use crate::layout::{Fit, MeasureKey, Proposal, Size};
        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                text("page")
            }
        }
        let runtime = Runtime::new();
        let _ = runtime.display_frame(
            &Page,
            Size {
                width: 200.0,
                height: 100.0,
            },
        );
        let slot = crate::reconciler::slot_of("Page");
        let font = crate::text_engine::FontSpec {
            size: 13.0,
            ..crate::text_engine::FontSpec::DEFAULT
        };
        let keys: Vec<MeasureKey> = [
            (Some(360.0), Some(699.0)),
            (Some(360.0), Some(1152.0)),
            (None, Some(699.0)),
            (None, Some(1152.0)),
            (Some(360.0), None),
            (None, None),
        ]
        .into_iter()
        .map(|(width, height)| MeasureKey {
            proposal: Proposal { width, height },
            font,
            line_height: None,
        })
        .collect();
        let answer = |_: &crate::layout::LayoutNode| {
            (
                Size {
                    width: 360.0,
                    height: 42.0,
                },
                Fit::Leaf,
            )
        };

        let _ = crate::stats::take();
        for key in &keys {
            let _ = crate::reconciler::measure_retained(&slot, "Page", *key, answer);
        }
        let first = crate::stats::take();
        assert_eq!(
            first.measures_made, 6,
            "six questions, six measures the first time: {first:?}"
        );

        let _ = crate::stats::take();
        for key in &keys {
            let _ = crate::reconciler::measure_retained(&slot, "Page", *key, answer);
        }
        let again = crate::stats::take();
        assert_eq!(
            again.measures_made, 0,
            "the same six questions are all answered from what was kept: {again:?}"
        );
        assert_eq!(again.measures_kept, 6);
    }

    #[test]
    fn a_clean_frame_measures_nothing_and_a_rerun_below_is_measured_again() {
        // a boundary that did not re-run holds the same tree, so the same
        // question has the same answer: the measure is kept with the
        // entry. A body that re-runs BELOW a kept boundary must clear what
        // the boundaries above it kept — their size may hang on its own.
        #[derive(Clone, Copy)]
        struct Leaf {
            wide: State<bool>,
        }
        impl Component for Leaf {
            fn body(self) -> impl View {
                text(if self.wide.get() {
                    "a much, much wider label"
                } else {
                    "narrow"
                })
            }
        }

        #[derive(Clone, Copy)]
        struct Middle {
            wide: State<bool>,
        }
        impl Component for Middle {
            fn body(self) -> impl View {
                // hugs its child: its own size IS the leaf's
                hstack!(Leaf { wide: self.wide }, text("|"))
            }
        }

        #[derive(Clone, Copy)]
        struct Page {
            wide: State<bool>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                vstack!(text("title"), Middle { wide: self.wide })
            }
        }

        let page = Page {
            wide: State::new(false),
        };
        let size = crate::layout::Size {
            width: 600.0,
            height: 200.0,
        };
        crate::paranoid::force(crate::paranoid::MEMO);
        let runtime = Runtime::scene("w0");
        let narrow = runtime.display_frame(&page, size);

        // clean frames: one question at the root, answered from what was kept
        let _ = crate::stats::take();
        for _ in 0..3 {
            let again = runtime.display_frame(&page, size);
            assert_eq!(again.as_slice(), narrow.as_slice());
        }
        let stats = crate::stats::take();
        assert_eq!(
            stats.measures_made, 0,
            "nothing re-ran: nothing is measured"
        );
        assert!(stats.measures_kept >= 3, "{stats:?}");

        // ONLY the leaf re-runs (it alone reads the state). The page and
        // the middle keep their entries — and must not keep their measures
        page.wide.set(true);
        let _ = crate::stats::take();
        let wide = runtime.display_frame(&page, size);
        let stats = crate::stats::take();
        assert!(
            stats.measures_made >= 1,
            "the boundaries above the leaf were measured again: {stats:?}"
        );
        assert_ne!(
            wide.as_slice(),
            narrow.as_slice(),
            "the wider label moved the bar beside it"
        );

        // the bar sits right of the label: it moved by the label's growth
        let bar_x = |display: &crate::layout::DisplayList| {
            display
                .as_slice()
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine {
                        origin, content, ..
                    } if &**content == "|" => Some(origin.x),
                    _ => None,
                })
                .expect("the bar is drawn")
        };
        assert!(
            bar_x(&wide) > bar_x(&narrow) + 50.0,
            "{} vs {}",
            bar_x(&wide),
            bar_x(&narrow)
        );
        crate::paranoid::release();
    }

    #[test]
    fn a_box_that_measures_itself_is_asked_every_frame() {
        use std::cell::Cell;

        // an app box can answer its measure from anything — a document
        // that grew. Nothing above such a box is kept, unless the box says
        // its answer depends on the question alone.
        struct Growing {
            height: Rc<Cell<f64>>,
            asked: Rc<Cell<u32>>,
            stable: bool,
        }
        impl CustomElement for Growing {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn measure(&self, proposal: Proposal, _metrics: &Metrics) -> Size {
                self.asked.set(self.asked.get() + 1);
                Size {
                    width: proposal.width.unwrap_or(0.0),
                    height: self.height.get(),
                }
            }
            fn stable_measure(&self) -> bool {
                self.stable
            }
        }

        #[derive(Clone)]
        struct Holder {
            height: Rc<Cell<f64>>,
            asked: Rc<Cell<u32>>,
            stable: bool,
        }
        impl Component for Holder {
            fn body(self) -> impl View {
                vstack!(
                    custom(Growing {
                        height: Rc::clone(&self.height),
                        asked: Rc::clone(&self.asked),
                        stable: self.stable,
                    }),
                    text("below"),
                )
            }
        }

        let size = crate::layout::Size {
            width: 200.0,
            height: 400.0,
        };
        for stable in [false, true] {
            let holder = Holder {
                height: Rc::new(Cell::new(40.0)),
                asked: Rc::new(Cell::new(0)),
                stable,
            };
            let runtime = Runtime::scene("w0");
            let first = runtime.display_frame(&holder, size);
            let asked = holder.asked.get();
            if stable {
                // it promised its answer hangs on the question alone, and
                // it keeps the promise: it is not asked again
                let second = runtime.display_frame(&holder, size);
                // (the paranoid check measures again on purpose: it is the
                // one reader allowed to ask twice)
                if !crate::paranoid::on(crate::paranoid::MEMO) {
                    assert_eq!(holder.asked.get(), asked, "a stable box is not asked again");
                }
                assert_eq!(second.as_slice(), first.as_slice());
            } else {
                // the document grows with NO state write
                holder.height.set(120.0);
                let second = runtime.display_frame(&holder, size);
                assert!(
                    holder.asked.get() > asked,
                    "its own measure: asked on every frame"
                );
                assert_ne!(
                    second.as_slice(),
                    first.as_slice(),
                    "the label below moved down"
                );
            }
        }
    }

    #[test]
    fn a_box_that_keeps_its_picture_is_painted_once_for_each_version() {
        use std::cell::Cell;

        // a chart's paint is not small, and a page that scrolls places it
        // again on every frame with the same data at the same size. A box
        // that asks keeps its picture: painted once for each version and
        // size, replayed at each new place — the same commands, moved.
        #[derive(Clone)]
        struct Page {
            version: State<u64>,
            painted: Rc<Cell<u32>>,
            kept: bool,
        }

        impl Component for Page {
            fn body(self) -> impl View {
                let painted = Rc::clone(&self.painted);
                let chart = canvas(move |ctx, painter| {
                    painted.set(painted.get() + 1);
                    let size = ctx.size();
                    painter.fill(
                        Rect {
                            origin: Point { x: 4.0, y: 4.0 },
                            size: Size {
                                width: size.width - 8.0,
                                height: 20.0,
                            },
                        },
                        Color::rgba(200, 40, 40, 255),
                    );
                    painter.text(
                        Point { x: 6.0, y: 30.0 },
                        "a label",
                        Color::rgba(240, 240, 240, 255),
                    );
                })
                .frame(180.0, 60.0);
                let chart = if self.kept {
                    chart_kept(self.version.get(), self.painted.clone())
                } else {
                    erased(chart)
                };
                scroll(vstack!(
                    text("above").frame(180.0, 100.0),
                    chart,
                    text("below").frame(180.0, 600.0)
                ))
                .id("page")
            }
        }

        fn chart_kept(version: u64, painted: Rc<Cell<u32>>) -> Erased {
            erased(
                canvas(move |ctx, painter| {
                    painted.set(painted.get() + 1);
                    let size = ctx.size();
                    painter.fill(
                        Rect {
                            origin: Point { x: 4.0, y: 4.0 },
                            size: Size {
                                width: size.width - 8.0,
                                height: 20.0,
                            },
                        },
                        Color::rgba(200, 40, 40, 255),
                    );
                    painter.text(
                        Point { x: 6.0, y: 30.0 },
                        "a label",
                        Color::rgba(240, 240, 240, 255),
                    );
                })
                .cached(version)
                .frame(180.0, 60.0),
            )
        }

        let size = crate::layout::Size {
            width: 200.0,
            height: 300.0,
        };
        let frames = |kept: bool| {
            let page = Page {
                version: State::new(1),
                painted: Rc::new(Cell::new(0)),
                kept,
            };
            let runtime = Runtime::scene(if kept { "kept" } else { "plain" });
            let mut pictures = vec![runtime.display_frame(&page, size)];
            for _ in 0..4 {
                assert!(runtime.wheel(100.0, 150.0, 0.0, -10.0));
                pictures.push(runtime.display_frame(&page, size));
            }
            let painted_while_scrolling = page.painted.get();
            // the data moved: the app says so with a new version
            page.version.set(2);
            pictures.push(runtime.display_frame(&page, size));
            (pictures, painted_while_scrolling, page.painted.get())
        };

        let (plain, plain_scrolling, _) = frames(false);
        let (kept, kept_scrolling, kept_after_a_new_version) = frames(true);
        assert!(
            plain_scrolling >= 5,
            "painted on every frame: {plain_scrolling}"
        );
        assert_eq!(kept_scrolling, 1, "kept: painted once, replayed four times");
        assert_eq!(
            kept_after_a_new_version, 2,
            "a new version is a new picture"
        );
        for (index, (plain, kept)) in plain.iter().zip(&kept).enumerate() {
            assert_eq!(
                plain.as_slice(),
                kept.as_slice(),
                "frame {index}: the replay is the same picture"
            );
        }
    }

    #[test]
    fn a_focused_box_keeps_its_picture_only_when_it_says_focus_changes_nothing() {
        use crate::custom::{CustomElement, PaintCtx, Painter, custom};
        use crate::layout::{Color, Point, Rect, Size};
        use std::cell::Cell;
        use std::rc::Rc;

        // a web page draws its own caret from its own state: holding the
        // keyboard changes nothing it paints, so its picture can be kept
        struct Grid(Rc<Cell<u32>>);

        impl CustomElement for Grid {
            fn paint(&self, _ctx: &PaintCtx<'_>, painter: &mut Painter<'_>) {
                self.0.set(self.0.get() + 1);
                let area = Rect {
                    origin: Point { x: 2.0, y: 2.0 },
                    size: Size {
                        width: 40.0,
                        height: 10.0,
                    },
                };
                painter.fill(area, Color::rgba(20, 20, 200, 255));
            }

            fn accepts_keys(&self) -> bool {
                true
            }
        }

        #[derive(Clone)]
        struct Page {
            painted: Rc<Cell<u32>>,
            blind: bool,
        }

        impl Component for Page {
            fn body(self) -> impl View {
                let grid = custom(Grid(Rc::clone(&self.painted)));
                let grid = if self.blind {
                    grid.cached_while_focused(1)
                } else {
                    grid.cached(1)
                };
                vstack!(grid.frame(120.0, 40.0).id("grid"), text("chrome"))
            }
        }

        let painted = |blind: bool| {
            let page = Page {
                painted: Rc::new(Cell::new(0)),
                blind,
            };
            let runtime = Runtime::scene(if blind { "blind" } else { "focus" });
            let size = crate::layout::Size {
                width: 200.0,
                height: 120.0,
            };
            runtime.display_frame(&page, size);
            assert!(runtime.focus_named("grid"), "the grid takes the keyboard");
            runtime.display_frame(&page, size);
            let before = page.painted.get();
            for _ in 0..3 {
                runtime.display_frame(&page, size);
            }
            page.painted.get() - before
        };
        assert!(
            painted(false) >= 3,
            "a focused box is painted on every frame"
        );
        assert_eq!(
            painted(true),
            0,
            "focus changes nothing it paints: the picture is replayed"
        );
    }

    #[test]
    fn a_runtime_handed_another_root_forgets_the_old_boundary() {
        #[derive(Clone, Copy)]
        struct First;
        #[derive(Clone, Copy)]
        struct Second;

        impl Component for First {
            fn body(self) -> impl View {
                text("first")
            }
        }
        impl Component for Second {
            fn body(self) -> impl View {
                text("second, and wider")
            }
        }

        let runtime = Runtime::scene("w0");
        let size = crate::layout::Size {
            width: 300.0,
            height: 100.0,
        };
        let first = runtime.display_frame(&First, size);
        // the stable frame of the NEW root must not answer with the old
        // boundary, which the retention still holds
        runtime.render_stable(&Second);
        let second = runtime.animation_frame(&Second, size);
        assert_ne!(
            second.as_slice(),
            first.as_slice(),
            "the second root is what is laid out"
        );
    }

    #[test]
    fn store_reads_in_the_body_are_dependencies_too() {
        // Object granularity: whoever read `store.value()` in the body depends
        // on the whole store — `send` re-runs the view, even with no State in
        // between (the sheet/blur case: dispatched bindings read the store directly).
        #[derive(Clone)]
        struct Badge {
            store: Store<i32>,
        }

        impl Component for Badge {
            fn body(self) -> impl View {
                text(format!("badge {}", self.store.value()))
            }
        }

        let badge = Badge {
            store: Store::new(1),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&badge);

        badge.store.send(2);
        let printed = runtime.render(&badge);
        assert_eq!(runtime.body_runs(), vec!["Badge".to_string()]);
        assert!(printed.contains("badge 2"));
    }

    #[test]
    fn on_receive_delivers_once_per_value_change() {
        #[derive(Clone)]
        struct Watcher {
            store: Store<i32>,
            seen: Rc<RefCell<Vec<i32>>>,
        }

        impl Component for Watcher {
            fn body(self) -> impl View {
                // the publisher is recomputed on every body — as in the real app
                text("w").on_receive(self.store.updates(|value| *value), move |value| {
                    self.seen.borrow_mut().push(value)
                })
            }
        }

        let watcher = Watcher {
            store: Store::new(1),
            seen: Rc::new(RefCell::new(Vec::new())),
        };
        let runtime = Runtime::new();

        // two full render_stable passes: the initial value delivers ONCE,
        // however short the life of the publisher recreated per body
        runtime.render_stable(&watcher);
        runtime.render_stable(&watcher);
        assert_eq!(*watcher.seen.borrow(), vec![1]);

        // the value moves → delivers again
        watcher.store.send(5);
        runtime.render_stable(&watcher);
        assert_eq!(*watcher.seen.borrow(), vec![1, 5]);
    }

    #[test]
    fn a_real_view_tree_lays_out_through_the_runtime() {
        use crate::layout::{LINE_H, Proposal};

        // The screen: title + spacer + button, in a 200×100 viewport — the
        // whole path (body-eval → layout tree → retention →
        // expansion → frames) in a view with real state.
        #[derive(Clone, Copy)]
        struct Title {
            count: State<i32>,
        }

        impl Component for Title {
            fn body(self) -> impl View {
                text(format!("count: {}", self.count.get()))
            }
        }

        #[derive(Clone, Copy)]
        struct Screen {
            title: Title,
        }

        impl Component for Screen {
            fn body(self) -> impl View {
                let count = self.title.count;
                vstack((
                    self.title,
                    spacer(),
                    button(text("increment"), move || count.update(|n| *n += 1)),
                ))
            }
        }

        let screen = Screen {
            title: Title {
                count: State::new(0),
            },
        };
        let runtime = Runtime::new();
        runtime.render_stable(&screen);

        let viewport = Proposal {
            width: Some(200.0),
            height: Some(100.0),
        };
        let result = runtime.layout(&screen, viewport);

        assert_eq!(result.size.height, 100.0);
        let screen_frame = result.frames.get("Screen").unwrap();
        assert_eq!(screen_frame.size.height, 100.0);
        let title = result.frames.get("Screen/#0/Title").unwrap();
        assert_eq!(title.origin.y, 0.0);
        assert_eq!(title.size.height, LINE_H);

        // change the state → only the Title re-runs (fine invalidation) and
        // the next layout reflects the new text — with the REST from the cache
        screen.title.count.set(42);
        let result = runtime.layout(&screen, viewport);
        assert_eq!(runtime.body_runs(), vec!["Screen/#0/Title".to_string()]);
        let title = result.frames.get("Screen/#0/Title").unwrap();
        // "count: 42" = 9 chars × 8px — the frame follows the content
        assert_eq!(title.size.width, 72.0);
    }

    #[test]
    fn a_divider_drag_writes_the_binding_and_moves_the_seam() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Bench {
            seam: State<f64>,
        }

        impl Component for Bench {
            fn body(self) -> impl View {
                hsplit(self.seam.binding(), text("panel"), text("editor")).min_sizes(120.0, 200.0)
            }
        }

        let bench = Bench {
            seam: State::new(260.0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&bench);
        let viewport = Proposal::exact(Size {
            width: 1200.0,
            height: 700.0,
        });
        let result = runtime.layout(&bench, viewport);

        // the grip is where the seam is
        let (grip_path, grip) = result
            .hits
            .iter()
            .find(|(path, _)| path.ends_with("/#split"))
            .expect("the seam registers a grip")
            .clone();
        let grip_center_x = grip.origin.x + grip.size.width / 2.0;

        // press the grip, drag right: the binding follows the pointer
        assert!(runtime.pointer_pressed(grip_center_x, 300.0));
        assert!(runtime.pointer_moved(400.0, 300.0, false));
        assert_eq!(bench.seam.get(), 400.0);
        let dragged = runtime.layout(&bench, viewport);
        let moved = dragged
            .hits
            .iter()
            .find(|(path, _)| path.ends_with("/#split"))
            .expect("the seam persists")
            .clone();
        assert!((moved.1.origin.x + moved.1.size.width / 2.0 - 400.5).abs() < 0.75);

        // past the floor the clamp holds — and a release fires nothing
        runtime.pointer_moved(5.0, 300.0, false);
        assert_eq!(bench.seam.get(), 120.0);
        assert_eq!(runtime.pointer_released(5.0, 300.0), None);

        // after the release the pointer is free again: moving does not drag
        runtime.pointer_moved(700.0, 300.0, false);
        assert_eq!(bench.seam.get(), 120.0);
        let _ = grip_path;
    }

    /// Dragging a TRAILING seam writes back the lane the app is holding.
    ///
    /// The pointer lands where it lands; what changes is which side of it
    /// the binding names. Get this backwards and a dock resizes the wrong
    /// way under the hand — the grip goes left and the dock grows — which
    /// is the kind of wrong that reads as the whole workbench being broken.
    #[test]
    fn dragging_a_trailing_seam_writes_the_far_lane() {
        #[derive(Clone)]
        struct Bench {
            seam: State<f64>,
        }
        impl Component for Bench {
            fn body(self) -> impl View {
                hsplit(self.seam.binding(), text("editor"), text("dock"))
                    .min_sizes(320.0, 180.0)
                    .seam_on_trailing()
            }
        }

        let bench = Bench {
            seam: State::new(248.0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&bench);
        let viewport = Proposal::exact(Size {
            width: 1200.0,
            height: 700.0,
        });
        let result = runtime.layout(&bench, viewport);

        // The seam sits 248 from the TRAILING edge, not from the leading one.
        let grip = result
            .hits
            .iter()
            .find(|(path, _)| path.ends_with("/#split"))
            .expect("the seam registers a grip")
            .1;
        let centre = grip.origin.x + grip.size.width / 2.0;
        assert!(
            (centre - (1200.0 - 248.0)).abs() < 1.0,
            "the grip rides the dock's edge: {centre}"
        );

        // Drag it LEFT and the dock gets wider — the pointer names the
        // dock's edge, and the dock is what the binding holds.
        assert!(runtime.pointer_pressed(centre, 300.0));
        assert!(runtime.pointer_moved(800.0, 300.0, false));
        assert!(
            (bench.seam.get() - (1199.0 - 800.0)).abs() < 1.0,
            "the far lane is what was written: {}",
            bench.seam.get(),
        );

        // The floors still name the lanes: pushing the grip at the window's
        // edge cannot squeeze the LEADING lane under its own floor.
        runtime.pointer_moved(10.0, 300.0, false);
        assert!(
            (bench.seam.get() - (1199.0 - 320.0)).abs() < 1.0,
            "the editor keeps its 320: {}",
            bench.seam.get(),
        );
        runtime.pointer_released(10.0, 300.0);
    }

    #[test]
    fn a_fractional_seam_keeps_its_share_when_the_window_moves() {
        use crate::layout::{Fraction, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Panes {
            share: State<Fraction>,
        }

        impl Component for Panes {
            fn body(self) -> impl View {
                hsplit(self.share.binding(), text("left"), text("right"))
            }
        }

        let panes = Panes {
            share: State::new(Fraction(0.25)),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&panes);
        // the divider is one point, so the lanes share what is left —
        // and the grip sits on its middle, half a point past the lane
        let lane = |width: f64| {
            let result = runtime.layout(
                &panes,
                Proposal::exact(Size {
                    width,
                    height: 400.0,
                }),
            );
            let grip = result
                .hits
                .iter()
                .find(|(path, _)| path.ends_with("/#split"))
                .expect("the seam registers a grip")
                .1;
            grip.origin.x + grip.size.width / 2.0 - 0.5
        };
        assert_eq!(lane(801.0), 200.0, "a quarter of eight hundred");
        assert_eq!(lane(401.0), 100.0, "still a quarter when the window halves");

        // the same seam in POINTS does the opposite, on purpose: lane A
        // is a number and lane B eats every point the window gains
        #[derive(Clone, Copy)]
        struct Pinned {
            seam: State<f64>,
        }

        impl Component for Pinned {
            fn body(self) -> impl View {
                hsplit(self.seam.binding(), text("left"), text("right")).min_sizes(50.0, 50.0)
            }
        }

        let pinned = Pinned {
            seam: State::new(200.0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&pinned);
        let pinned_lane = |width: f64| {
            let result = runtime.layout(
                &pinned,
                Proposal::exact(Size {
                    width,
                    height: 400.0,
                }),
            );
            let grip = result
                .hits
                .iter()
                .find(|(path, _)| path.ends_with("/#split"))
                .expect("the seam registers a grip")
                .1;
            grip.origin.x + grip.size.width / 2.0 - 0.5
        };
        assert_eq!(pinned_lane(801.0), 200.0);
        assert_eq!(pinned_lane(401.0), 200.0);
    }

    #[test]
    fn a_seam_names_the_axis_it_resizes() {
        use crate::layout::{Axis, Proposal, Size};

        // a workbench is seams in BOTH directions: a dock beside the
        // editor, and a pane split downwards inside it
        #[derive(Clone, Copy)]
        struct Bench {
            dock: State<f64>,
            pane: State<f64>,
        }

        impl Component for Bench {
            fn body(self) -> impl View {
                hsplit(
                    self.dock.binding(),
                    text("dock"),
                    vsplit(self.pane.binding(), text("editor"), text("terminal")),
                )
            }
        }

        let bench = Bench {
            dock: State::new(200.0),
            pane: State::new(200.0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&bench);
        let result = runtime.layout(
            &bench,
            Proposal::exact(Size {
                width: 800.0,
                height: 400.0,
            }),
        );
        let grips: Vec<_> = result
            .hits
            .iter()
            .filter(|(path, _)| path.ends_with("/#split"))
            .cloned()
            .collect();
        assert_eq!(grips.len(), 2, "two seams: {grips:?}");
        // the tall one divides lanes side by side; the wide one, lanes
        // stacked — the geometry names them, not the order
        let centre = |rect: crate::layout::Rect| {
            (
                rect.origin.x + rect.size.width / 2.0,
                rect.origin.y + rect.size.height / 2.0,
            )
        };
        let (side_by_side, _) = grips
            .iter()
            .find(|(_, rect)| rect.size.height > rect.size.width)
            .cloned()
            .expect("a seam between lanes side by side stands tall");
        let (stacked, stacked_rect) = grips
            .iter()
            .find(|(_, rect)| rect.size.width > rect.size.height)
            .cloned()
            .expect("a seam between stacked lanes lies flat");
        let _ = side_by_side;

        // nothing under the pointer, nothing to dress
        assert_eq!(runtime.seam_axis(), None);

        // hovering a grip names the way THAT seam travels
        for (path, rect) in &grips {
            let (x, y) = centre(*rect);
            runtime.pointer_moved(x, y, false);
            let want = match rect.size.height > rect.size.width {
                true => Axis::Horizontal,
                false => Axis::Vertical,
            };
            assert_eq!(runtime.seam_axis(), Some(want), "over {path}");
        }

        // and a drag under way keeps it, even while the hand runs
        // ahead of the seam and off every hit in the scene
        let (x, y) = centre(stacked_rect);
        runtime.pointer_pressed(x, y);
        // the drag holds the SPLIT's path; the grip's suffix was the hit
        assert_eq!(
            runtime.interaction().split_drag.as_deref(),
            stacked.strip_suffix("/#split"),
        );
        runtime.pointer_moved(x, y - 90.0, false);
        assert_eq!(
            runtime.seam_axis(),
            Some(Axis::Vertical),
            "the drag keeps the resizer"
        );
        runtime.pointer_released(x, y - 90.0);
        runtime.pointer_moved(5.0, 5.0, false);
        assert_eq!(runtime.seam_axis(), None, "and the release gives it back");
    }

    #[test]
    fn a_fractional_drag_writes_a_share_and_stops_at_a_tenth() {
        use crate::layout::{Fraction, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Panes {
            share: State<Fraction>,
        }

        impl Component for Panes {
            fn body(self) -> impl View {
                hsplit(self.share.binding(), text("left"), text("right"))
            }
        }

        let panes = Panes {
            share: State::new(Fraction(0.5)),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&panes);
        let viewport = Proposal::exact(Size {
            width: 1001.0,
            height: 700.0,
        });
        let result = runtime.layout(&panes, viewport);
        let grip = result
            .hits
            .iter()
            .find(|(path, _)| path.ends_with("/#split"))
            .expect("the seam registers a grip")
            .1;
        let grip_center_x = grip.origin.x + grip.size.width / 2.0;

        assert!(runtime.pointer_pressed(grip_center_x, 300.0));
        // the pointer names points; what lands in the binding is a share
        assert!(runtime.pointer_moved(250.0, 300.0, false));
        assert_eq!(panes.share.get(), Fraction(0.25));

        // the floor is RELATIVE — a tenth of the pair, not a number of
        // points, so it holds at every window size
        runtime.pointer_moved(1.0, 300.0, false);
        assert_eq!(panes.share.get(), Fraction(0.1));
        runtime.pointer_moved(2000.0, 300.0, false);
        assert_eq!(panes.share.get(), Fraction(0.9));
        assert_eq!(runtime.pointer_released(2000.0, 300.0), None);
    }

    #[test]
    fn a_fade_covers_the_paint_and_never_the_layout() {
        use crate::layout::{DrawCommand, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Card {
            fade: State<f64>,
        }

        impl Component for Card {
            fn body(self) -> impl View {
                text("half")
                    .foreground_color(Color {
                        r: 10,
                        g: 20,
                        b: 30,
                        a: 200,
                    })
                    .background_color(Color {
                        r: 0,
                        g: 0,
                        b: 0,
                        a: 100,
                    })
                    .opacity(self.fade.get())
            }
        }

        let viewport = Proposal::exact(Size {
            width: 200.0,
            height: 60.0,
        });
        let card = Card {
            fade: State::new(1.0),
        };
        let runtime = Runtime::new();
        let read = || {
            runtime.render_stable(&card);
            let result = runtime.layout(&card, viewport);
            let alphas: Vec<u8> = result
                .display
                .iter()
                .filter_map(|command| match command {
                    DrawCommand::FillRect { color, .. } | DrawCommand::TextLine { color, .. } => {
                        Some(color.a)
                    }
                    _ => None,
                })
                .collect();
            (alphas, result.hits.clone())
        };

        let (solid, solid_hits) = read();
        card.fade.set(0.5);
        let (half, half_hits) = read();
        assert_eq!(
            solid,
            vec![100, 200],
            "untouched, the paint keeps its own alpha"
        );
        assert_eq!(
            half,
            vec![50, 100],
            "the veil multiplies the background AND the ink"
        );
        // the LAW: paint only. a box at half fade lays out — and hits —
        // exactly like a box at none
        assert_eq!(solid_hits, half_hits);
    }

    #[test]
    fn a_mark_lights_by_the_hover_of_its_group() {
        use crate::layout::{DrawCommand, Proposal, Size};

        // the product's tab chip: a slot holds a mark that is a target
        // of its OWN (it closes the tab), and what reveals it is the
        // pointer over the CHIP — never over the mark
        #[derive(Clone, Copy)]
        struct Chip {
            follows: State<bool>,
        }

        impl Component for Chip {
            fn body(self) -> impl View {
                let mark = text("x")
                    .foreground_color(Color {
                        r: 200,
                        g: 200,
                        b: 200,
                        a: 255,
                    })
                    .opacity(0.0)
                    .opacity_hovered(1.0);
                let mark = if self.follows.get() {
                    Either::First(mark.group_hovered())
                } else {
                    Either::Second(mark)
                };
                hstack((text("file.rs"), mark.on_click(|| {})))
                    .on_click(|| {})
                    .hover_group()
            }
        }

        let viewport = Proposal::exact(Size {
            width: 300.0,
            height: 40.0,
        });
        let chip = Chip {
            follows: State::new(false),
        };
        let runtime = Runtime::new();
        let mark_alpha = || {
            runtime.render_stable(&chip);
            // the pointer sits over the label, well clear of the mark
            runtime.pointer_moved(6.0, 8.0, false);
            let result = runtime.layout(&chip, viewport);
            result
                .display
                .iter()
                .filter_map(|command| match command {
                    DrawCommand::TextLine { content, color, .. } if &**content == "x" => {
                        Some(color.a)
                    }
                    _ => None,
                })
                .next()
                .expect("the mark paints, faded or not")
        };

        assert_eq!(
            mark_alpha(),
            0,
            "on its own the mark waits for its OWN hover"
        );
        chip.follows.set(true);
        assert_eq!(
            mark_alpha(),
            255,
            "following the group, the chip's hover reveals it"
        );

        // and the pointer can REACH it: a group is hovered while the
        // hovered target is the group or anything under it, so the mark
        // does not blink out from under the pointer on its way there
        runtime.render_stable(&chip);
        let result = runtime.layout(&chip, viewport);
        let mark_rect = result
            .hits
            .iter()
            .filter(|(_, rect)| rect.size.width < 100.0)
            .map(|(_, rect)| *rect)
            .next_back()
            .expect("the mark is a target of its own");
        runtime.pointer_moved(mark_rect.origin.x + 2.0, mark_rect.origin.y + 2.0, false);
        let over = runtime.layout(&chip, viewport);
        let alpha = over
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine { content, color, .. } if &**content == "x" => Some(color.a),
                _ => None,
            })
            .next()
            .expect("the mark paints");
        assert_eq!(
            alpha, 255,
            "the mark stays lit under the pointer that reached it"
        );
    }

    #[test]
    fn a_box_that_declares_its_content_rides_the_region() {
        use crate::layout::{Proposal, Size};

        // the contract of dor 21: on an OPEN axis the box answers the
        // extent of its CONTENT, and the framework's region owns the
        // rest — thumb, wheel, travel and reveal
        #[derive(Clone, Copy)]
        struct Ledger {
            caret: State<f64>,
        }

        struct Surface {
            caret: f64,
        }

        impl CustomElement for Surface {
            fn measure(&self, proposal: Proposal, _metrics: &Metrics) -> Size {
                Size {
                    width: proposal.width.unwrap_or(0.0),
                    // 200 rows of 20pt: four thousand points of content
                    height: proposal.height.unwrap_or(4000.0),
                }
            }

            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}

            fn reveal(&self) -> Option<Rect> {
                Some(Rect {
                    origin: Point {
                        x: 0.0,
                        y: self.caret * 20.0,
                    },
                    size: Size {
                        width: 2.0,
                        height: 20.0,
                    },
                })
            }
        }

        impl Component for Ledger {
            fn body(self) -> impl View {
                scroll(custom(Surface {
                    caret: self.caret.get(),
                }))
                .id("region")
            }
        }

        let ledger = Ledger {
            caret: State::new(0.0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&ledger);
        let viewport = Proposal::exact(Size {
            width: 300.0,
            height: 200.0,
        });
        let result = runtime.layout(&ledger, viewport);

        let region = result
            .scrolls
            .first()
            .expect("the box sits in a region")
            .clone();
        assert_eq!(
            region.content.height, 4000.0,
            "the region sees the CONTENT extent"
        );
        let thumb = result
            .hits
            .iter()
            .find(|(path, _)| path.ends_with("/#thumb-v"))
            .expect("the thumb is a target")
            .1;

        // the wheel travels, because the geometry is honest
        assert!(runtime.wheel(150.0, 100.0, 0.0, -120.0));
        assert!(runtime.scroll_offset(&region.path).y > 0.0);
        runtime.set_scroll_offset(&region.path, Point::ZERO);

        // the thumb travels WITH the hand: the press remembers where
        // inside the band it landed, so nothing jumps on the first move
        let grab_y = thumb.origin.y + 4.0;
        assert!(runtime.pointer_pressed(thumb.origin.x + 2.0, grab_y));
        assert!(runtime.pointer_moved(thumb.origin.x + 2.0, grab_y + 1.0, false));
        let after_one = runtime.scroll_offset(&region.path).y;
        assert!(
            after_one > 0.0 && after_one < 100.0,
            "one point of thumb is a small step: {after_one}"
        );
        assert!(runtime.pointer_moved(thumb.origin.x + 2.0, 10_000.0, false));
        assert_eq!(
            runtime.scroll_offset(&region.path).y,
            3800.0,
            "and the far end is the far end"
        );
        assert_eq!(
            runtime.pointer_released(thumb.origin.x + 2.0, 10_000.0),
            None
        );
        // after the release the pointer is free again
        runtime.pointer_moved(150.0, 100.0, false);
        assert_eq!(runtime.scroll_offset(&region.path).y, 3800.0);
    }

    #[test]
    fn a_box_asks_the_region_to_reveal_what_it_holds() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Ledger {
            caret: State<f64>,
        }

        struct Surface {
            caret: f64,
        }

        impl CustomElement for Surface {
            fn measure(&self, proposal: Proposal, _metrics: &Metrics) -> Size {
                Size {
                    width: proposal.width.unwrap_or(0.0),
                    height: 4000.0,
                }
            }

            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}

            fn reveal(&self) -> Option<Rect> {
                Some(Rect {
                    origin: Point {
                        x: 0.0,
                        y: self.caret * 20.0,
                    },
                    size: Size {
                        width: 2.0,
                        height: 20.0,
                    },
                })
            }
        }

        impl Component for Ledger {
            fn body(self) -> impl View {
                scroll(custom(Surface {
                    caret: self.caret.get(),
                }))
                .id("region")
            }
        }

        let ledger = Ledger {
            caret: State::new(0.0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&ledger);
        let viewport = Proposal::exact(Size {
            width: 300.0,
            height: 200.0,
        });
        let result = runtime.layout(&ledger, viewport);
        let path = result.scrolls.first().expect("a region").path.clone();
        assert_eq!(
            runtime.scroll_offset(&path).y,
            0.0,
            "row zero already shows"
        );

        // the caret walks off the bottom: the region travels the
        // SHORTEST way that shows it
        ledger.caret.set(80.0);
        runtime.render_stable(&ledger);
        runtime.layout(&ledger, viewport);
        assert_eq!(
            runtime.scroll_offset(&path).y,
            1420.0,
            "bottom-aligned, not centred"
        );

        // the hand turns the wheel with the caret where it was: a
        // reveal that did not CHANGE never fights the wheel
        runtime.wheel(150.0, 100.0, 0.0, 120.0);
        let after_wheel = runtime.scroll_offset(&path).y;
        assert!(after_wheel < 1420.0, "the wheel moved: {after_wheel}");
        runtime.render_stable(&ledger);
        runtime.layout(&ledger, viewport);
        assert_eq!(
            runtime.scroll_offset(&path).y,
            after_wheel,
            "and it stayed moved"
        );
    }

    #[test]
    fn the_island_of_a_tall_box_is_only_a_screen() {
        // element mode: the box becomes a canvas, and a box that
        // declared four thousand points of content must not mint a
        // canvas four thousand points tall
        struct Surface;
        impl CustomElement for Surface {
            fn measure(&self, proposal: crate::layout::Proposal, _metrics: &Metrics) -> Size {
                Size {
                    width: proposal.width.unwrap_or(0.0),
                    height: 4000.0,
                }
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
        }

        #[derive(Clone, Copy)]
        struct Ledger;
        impl Component for Ledger {
            fn body(self) -> impl View {
                scroll(custom(Surface))
            }
        }

        let runtime = Runtime::new();
        let patches = runtime.dom_frame(
            &Ledger,
            Size {
                width: 300.0,
                height: 200.0,
            },
        );
        let canvas = patches
            .iter()
            .find_map(|patch| match patch {
                crate::dom::DomPatch::Create { id, kind, .. }
                    if *kind == crate::dom::CreateKind::Canvas =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .expect("the box lowers to an island");
        // the flow lowering carries the island's own box: the height
        // is PINNED to one screen, and the width belongs to the
        // browser — the island stretches and reports its real box back
        let height = patches
            .iter()
            .find_map(|patch| match patch {
                crate::dom::DomPatch::SetBox {
                    id,
                    width: None,
                    height,
                    ..
                } if *id == canvas => Some(*height),
                _ => None,
            })
            .expect("the island is sized");
        assert_eq!(
            height,
            Some(200.0),
            "the island is the window, not the content"
        );
    }

    #[test]
    fn a_click_hands_the_platforms_own_count() {
        use crate::layout::{Proposal, Size};
        use std::cell::RefCell;

        #[derive(Clone)]
        struct Row {
            seen: Rc<RefCell<Vec<u8>>>,
        }

        impl Component for Row {
            fn body(self) -> impl View {
                let seen = Rc::clone(&self.seen);
                text("file.rs").on_click_count(move |clicks| seen.borrow_mut().push(clicks))
            }
        }

        let row = Row {
            seen: Rc::new(RefCell::new(Vec::new())),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&row);
        let result = runtime.layout(
            &row,
            Proposal::exact(Size {
                width: 200.0,
                height: 40.0,
            }),
        );
        let (_, rect) = result.hits.first().expect("the row is a target").clone();
        let (x, y) = (rect.origin.x + 2.0, rect.origin.y + 2.0);

        // a real double click is TWO press/release pairs, and the
        // platform's count climbs across them
        runtime.pointer_clicked(x, y, 1, false);
        runtime.pointer_released(x, y);
        runtime.pointer_clicked(x, y, 2, false);
        runtime.pointer_released(x, y);
        assert_eq!(*row.seen.borrow(), vec![1, 2]);
    }

    #[test]
    fn the_old_click_door_fires_twice_on_a_double() {
        use crate::layout::{Proposal, Size};
        use std::cell::Cell;

        // the semantics an app must be told about: `.on_click` knows
        // nothing of counts, so a double click fires it TWICE
        #[derive(Clone)]
        struct Row {
            plain: Rc<Cell<u32>>,
            doubled: Rc<Cell<u32>>,
        }

        impl Component for Row {
            fn body(self) -> impl View {
                let plain = Rc::clone(&self.plain);
                let doubled = Rc::clone(&self.doubled);
                hstack((
                    text("plain").on_click(move || plain.set(plain.get() + 1)),
                    text("doubled").on_double_click(move || doubled.set(doubled.get() + 1)),
                ))
                .spacing(20.0)
            }
        }

        let row = Row {
            plain: Rc::new(Cell::new(0)),
            doubled: Rc::new(Cell::new(0)),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&row);
        let result = runtime.layout(
            &row,
            Proposal::exact(Size {
                width: 300.0,
                height: 40.0,
            }),
        );
        let targets: Vec<_> = result.hits.iter().map(|(_, rect)| *rect).collect();
        let double_click = |rect: crate::layout::Rect| {
            let (x, y) = (rect.origin.x + 2.0, rect.origin.y + 2.0);
            for clicks in [1, 2] {
                runtime.pointer_clicked(x, y, clicks, false);
                runtime.pointer_released(x, y);
            }
        };

        double_click(targets[0]);
        assert_eq!(row.plain.get(), 2, "the plain door hears both presses");
        double_click(targets[1]);
        assert_eq!(
            row.doubled.get(),
            1,
            "the double door hears only the second"
        );

        // and a TRIPLE does not fire the double door again: 1, 2, 3 and
        // only the 2 lands
        let rect = targets[1];
        let (x, y) = (rect.origin.x + 2.0, rect.origin.y + 2.0);
        for clicks in [1, 2, 3] {
            runtime.pointer_clicked(x, y, clicks, false);
            runtime.pointer_released(x, y);
        }
        assert_eq!(
            row.doubled.get(),
            2,
            "one more double inside the triple, not two"
        );
    }

    #[test]
    fn a_count_never_leaks_to_the_next_target() {
        use crate::layout::{Proposal, Size};
        use std::cell::RefCell;

        #[derive(Clone)]
        struct Board {
            seen: Rc<RefCell<Vec<(char, u8)>>>,
        }

        impl Component for Board {
            fn body(self) -> impl View {
                let left = Rc::clone(&self.seen);
                let right = Rc::clone(&self.seen);
                hstack((
                    text("left")
                        .on_click_count(move |clicks| left.borrow_mut().push(('l', clicks))),
                    text("right")
                        .on_click_count(move |clicks| right.borrow_mut().push(('r', clicks))),
                ))
                .spacing(20.0)
            }
        }

        let board = Board {
            seen: Rc::new(RefCell::new(Vec::new())),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&board);
        let result = runtime.layout(
            &board,
            Proposal::exact(Size {
                width: 300.0,
                height: 40.0,
            }),
        );
        let targets: Vec<_> = result.hits.iter().map(|(_, rect)| *rect).collect();
        let click = |rect: crate::layout::Rect, clicks: u8| {
            let (x, y) = (rect.origin.x + 2.0, rect.origin.y + 2.0);
            runtime.pointer_clicked(x, y, clicks, false);
            runtime.pointer_released(x, y);
        };

        click(targets[0], 1);
        click(targets[0], 2);
        // the hand moves to the other target and starts over
        click(targets[1], 1);
        assert_eq!(*board.seen.borrow(), vec![('l', 1), ('l', 2), ('r', 1)]);
    }

    #[test]
    fn both_click_doors_print_the_same() {
        // the two doors are ONE registration, and the printed tree must
        // not tell them apart — this is what buys the goldens
        #[derive(Clone, Copy)]
        struct Plain;
        impl Component for Plain {
            fn body(self) -> impl View {
                text("a").on_click(|| {})
            }
        }
        #[derive(Clone, Copy)]
        struct Counted;
        impl Component for Counted {
            fn body(self) -> impl View {
                text("a").on_click_count(|_| {})
            }
        }
        let plain = Runtime::new().render_stable(&Plain).replace("Plain", "X");
        let counted = Runtime::new()
            .render_stable(&Counted)
            .replace("Counted", "X");
        assert_eq!(plain, counted);
        assert!(
            plain.contains("[.onClick()]"),
            "and it is the click suffix: {plain}"
        );
    }

    /// The split that makes a TWIN: after it, two live boxes wear the
    /// same name and the projection cannot choose. The hold must not
    /// stay pointing at the box that died — an app that is told `None`
    /// can focus again, and one that is told a ghost cannot even find
    /// out. This is the second of the two answers the port asked for,
    /// and the case the first one declines.
    #[test]
    fn an_ambiguous_name_after_a_split_kills_the_hold_honestly() {
        use crate::layout::{Proposal, Size};
        use std::cell::Cell;

        struct Pane {
            typed: Rc<Cell<usize>>,
        }

        impl CustomElement for Pane {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> crate::custom::Response {
                if let ElementEvent::Text(text) = event {
                    self.typed.set(self.typed.get() + text.len());
                    return crate::custom::Response::handled();
                }
                crate::custom::Response::ignored()
            }
        }

        #[derive(Clone)]
        struct Bench {
            split: State<bool>,
            seam: State<f64>,
            typed: Rc<Cell<usize>>,
        }

        impl Component for Bench {
            fn body(self) -> impl View {
                let one = custom(Pane {
                    typed: Rc::clone(&self.typed),
                })
                .id("code");
                if self.split.get() {
                    // the split duplicates the pane — and its name with
                    // it, which is what makes the projection ambiguous
                    let two = custom(Pane {
                        typed: Rc::clone(&self.typed),
                    })
                    .id("code");
                    Either::First(hsplit(self.seam.binding(), one, two))
                } else {
                    Either::Second(one)
                }
            }
        }

        let bench = Bench {
            split: State::new(false),
            seam: State::new(300.0),
            typed: Rc::new(Cell::new(0)),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 600.0,
            height: 400.0,
        });
        runtime.render_stable(&bench);
        let result = runtime.layout(&bench, viewport);
        let pane = result.customs.first().expect("the box is placed").frame;
        runtime.pointer_pressed(pane.origin.x + 10.0, pane.origin.y + 10.0);
        runtime.pointer_released(pane.origin.x + 10.0, pane.origin.y + 10.0);
        let held = runtime.focused().expect("the click focused the pane");

        bench.split.set(true);
        runtime.render_stable(&bench);
        runtime.layout(&bench, viewport);

        // two twins wear the name, so nobody inherits the keyboard —
        // and the hold does NOT stay on the box that is gone
        assert_eq!(
            runtime.focused(),
            None,
            "an ambiguous name is answered with silence, never with a ghost",
        );
        assert_ne!(runtime.focused().as_deref(), Some(held.as_str()));

        // and the app can act on that: focusing again lands for real
        let split = runtime.layout(&bench, viewport);
        let left = split.customs.first().expect("the panes are placed").frame;
        runtime.pointer_pressed(left.origin.x + 10.0, left.origin.y + 10.0);
        runtime.pointer_released(left.origin.x + 10.0, left.origin.y + 10.0);
        assert!(runtime.focused().is_some(), "a fresh click still focuses");
    }

    /// A modal box declines text while its command mode is on, and the
    /// bare stroke reaches the keymap — the whole of a vim layer is
    /// bare keys, and none of them would arrive otherwise.
    #[test]
    fn a_modal_box_declines_text_and_the_bare_stroke_reaches_the_map() {
        use crate::action::{ActionId, Key, KeyPattern};
        use crate::layout::{Proposal, Size};
        use std::cell::Cell;

        #[derive(Clone, Copy, PartialEq)]
        enum Mode {
            Insert,
            Command,
        }

        struct Modal {
            mode: Rc<Cell<Mode>>,
            typed: Rc<Cell<usize>>,
        }

        impl CustomElement for Modal {
            fn accepts_keys(&self) -> bool {
                true
            }

            // the whole pain: only the box knows that `d` is a command
            // right now and not a letter
            fn takes_text(&self) -> bool {
                self.mode.get() == Mode::Insert
            }

            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}

            fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> crate::custom::Response {
                if let ElementEvent::Text(text) = event {
                    self.typed.set(self.typed.get() + text.len());
                    return crate::custom::Response::handled();
                }
                // a stroke the box does not want goes back to the scene
                crate::custom::Response::ignored()
            }
        }

        const DELETE_LINE: ActionId = ActionId("vim.delete_line");

        #[derive(Clone)]
        struct Bench {
            mode: Rc<Cell<Mode>>,
            typed: Rc<Cell<usize>>,
            deleted: Rc<Cell<usize>>,
        }

        impl Component for Bench {
            fn body(self) -> impl View {
                let deleted = Rc::clone(&self.deleted);
                custom(Modal {
                    mode: Rc::clone(&self.mode),
                    typed: Rc::clone(&self.typed),
                })
                .id("editor")
                .on_action(DELETE_LINE, move || deleted.set(deleted.get() + 1))
            }
        }

        let bench = Bench {
            mode: Rc::new(Cell::new(Mode::Insert)),
            typed: Rc::new(Cell::new(0)),
            deleted: Rc::new(Cell::new(0)),
        };
        let deleted = Rc::clone(&bench.deleted);
        let runtime = Runtime::new();
        runtime.bind(KeyPattern::key(Key::Char('d')), DELETE_LINE);

        let viewport = Proposal::exact(Size {
            width: 400.0,
            height: 200.0,
        });
        runtime.render_stable(&bench);
        let result = runtime.layout(&bench, viewport);
        let box_rect = result.customs.first().expect("the box is placed").frame;
        runtime.pointer_pressed(box_rect.origin.x + 5.0, box_rect.origin.y + 5.0);
        runtime.pointer_released(box_rect.origin.x + 5.0, box_rect.origin.y + 5.0);
        assert!(runtime.focused().is_some(), "the click focused the box");

        // INSERT: the box is typing, so the gate hands `d` to it and
        // the binding never hears the stroke
        assert!(runtime.focus_takes_text(), "an inserting box types");

        // COMMAND: the same box, the same focus, the same key — and now
        // the gate steps aside
        bench.mode.set(Mode::Command);
        assert!(
            !runtime.focus_takes_text(),
            "a commanding box declines text"
        );
        // the shells' gate is `focus_takes_text() && is_text_input()`;
        // with the box declining, the stroke walks the ordinary road
        let pattern = KeyPattern::key(Key::Char('d'));
        assert!(pattern.is_text_input(), "`d` is a bare character");
        assert!(
            !runtime.key_stroke(pattern).handled,
            "the box ignores it, so the keymap gets its turn",
        );
        let action = match runtime.chord(pattern) {
            crate::action::KeyMatch::Action(action) => action,
            other => panic!("the map answers the bare key, got {other:?}"),
        };
        assert!(runtime.dispatch_action(action), "and the binding runs");
        assert_eq!(deleted.get(), 1);
        assert_eq!(bench.typed.get(), 0, "nothing was typed in command mode");

        // nothing focused is nobody typing — the gate never fires on an
        // empty keyboard
        runtime.blur();
        assert!(!runtime.focus_takes_text());
    }

    /// The keyboard follows the NAME, not the position: wrapping a
    /// pane in a split shifts every positional segment below it, and
    /// the focused box must keep typing across the edit.
    #[test]
    fn the_keyboard_survives_a_split_above_it() {
        use crate::layout::{Proposal, Size};
        use std::cell::Cell;

        struct Editor {
            typed: Rc<Cell<usize>>,
        }

        impl CustomElement for Editor {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> crate::custom::Response {
                if let ElementEvent::Text(text) = event {
                    self.typed.set(self.typed.get() + text.len());
                    return crate::custom::Response::handled();
                }
                crate::custom::Response::ignored()
            }
        }

        #[derive(Clone)]
        struct Bench {
            split: State<bool>,
            seam: State<f64>,
            typed: Rc<Cell<usize>>,
        }

        impl Component for Bench {
            fn body(self) -> impl View {
                let typed = Rc::clone(&self.typed);
                let pane = custom(Editor { typed }).id("code");
                if self.split.get() {
                    Either::First(hsplit(self.seam.binding(), pane, text("other")))
                } else {
                    Either::Second(pane)
                }
            }
        }

        let bench = Bench {
            split: State::new(false),
            seam: State::new(200.0),
            typed: Rc::new(Cell::new(0)),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 600.0,
            height: 400.0,
        });
        runtime.render_stable(&bench);
        let result = runtime.layout(&bench, viewport);
        let box_rect = result.customs.first().expect("the box is placed").frame;
        runtime.pointer_pressed(box_rect.origin.x + 10.0, box_rect.origin.y + 10.0);
        runtime.pointer_released(box_rect.origin.x + 10.0, box_rect.origin.y + 10.0);
        assert!(runtime.focused().is_some(), "the click focused the box");
        assert!(
            runtime.key(EditCommand::Insert("a".into())).applied,
            "and it types"
        );

        // the tree edit ABOVE: the pane gets wrapped in a split
        bench.split.set(true);
        runtime.render_stable(&bench);
        runtime.layout(&bench, viewport);
        assert!(
            runtime.key(EditCommand::Insert("b".into())).applied,
            "PAIN 23: the keyboard survives a tree edit above"
        );
    }

    #[test]
    fn a_field_keeps_its_caret_and_its_name_through_a_split_above() {
        use crate::layout::{Proposal, Size};

        // the other half of PAIN 23: the port's editor is a box, but a
        // FIELD is the same promise — and the reported symptom was not
        // only that typing stopped, it was that `focused()` went on
        // answering an address that no longer existed
        #[derive(Clone, Copy)]
        struct Bench {
            split: State<bool>,
            seam: State<f64>,
            name: State<String>,
        }

        impl Component for Bench {
            fn body(self) -> impl View {
                let field = text_field("name", self.name.binding()).id("subject");
                if self.split.get() {
                    Either::First(hsplit(self.seam.binding(), field, text("other")))
                } else {
                    Either::Second(field)
                }
            }
        }

        let bench = Bench {
            split: State::new(false),
            seam: State::new(200.0),
            name: State::new(String::new()),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 600.0,
            height: 400.0,
        });
        runtime.render_stable(&bench);
        let result = runtime.layout(&bench, viewport);
        let (path, rect) = result.hits.last().expect("the field is a target").clone();
        runtime.pointer_clicked(rect.origin.x + 8.0, rect.origin.y + 8.0, 1, false);
        runtime.pointer_released(rect.origin.x + 8.0, rect.origin.y + 8.0);
        assert_eq!(runtime.focused(), Some(path.clone()));
        assert!(runtime.key(EditCommand::Insert("deco".into())).applied);
        assert!(runtime.key(EditCommand::Left(false)).applied);
        assert!(runtime.key(EditCommand::Left(false)).applied);

        // the tree edit ABOVE: every positional segment below it shifts
        bench.split.set(true);
        runtime.render_stable(&bench);
        runtime.layout(&bench, viewport);

        let moved = runtime.focused().expect("the keyboard stayed somewhere");
        assert_ne!(moved, path, "the address moved with the tree");
        assert!(
            runtime.key(EditCommand::Insert("!".into())).applied,
            "PAIN 23: the field types through a split above it",
        );
        // and the CARET went with it — the keyboard surviving in the
        // wrong place would be its own bug
        assert_eq!(
            bench.name.get(),
            "de!co",
            "two lefts, then the edit, all held"
        );

        // the honest half: an input that truly dies leaves NO stale
        // address behind — the app can see it went
        #[derive(Clone, Copy)]
        struct Gone {
            here: State<bool>,
            name: State<String>,
        }

        impl Component for Gone {
            fn body(self) -> impl View {
                self.here
                    .get()
                    .then(|| text_field("name", self.name.binding()).id("only"))
            }
        }

        let gone = Gone {
            here: State::new(true),
            name: State::new(String::new()),
        };
        runtime.render_stable(&gone);
        let result = runtime.layout(&gone, viewport);
        let rect = result.hits.last().expect("the field is a target").1;
        runtime.pointer_clicked(rect.origin.x + 8.0, rect.origin.y + 8.0, 1, false);
        runtime.pointer_released(rect.origin.x + 8.0, rect.origin.y + 8.0);
        assert!(runtime.focused().is_some());
        gone.here.set(false);
        runtime.render_stable(&gone);
        runtime.layout(&gone, viewport);
        assert_eq!(
            runtime.focused(),
            None,
            "a dead field answers None, never its old path"
        );
    }

    #[test]
    fn a_moved_box_never_hears_that_it_lost_the_keyboard() {
        use crate::layout::{Proposal, Size};
        use std::cell::RefCell;

        // the re-point must be SILENT: as far as the box knows it never
        // lost the keyboard, which is the truth
        struct Editor {
            log: Rc<RefCell<Vec<bool>>>,
        }

        impl CustomElement for Editor {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> crate::custom::Response {
                if let ElementEvent::Focused(on) = event {
                    self.log.borrow_mut().push(*on);
                }
                crate::custom::Response::handled()
            }
        }

        #[derive(Clone)]
        struct Bench {
            split: State<bool>,
            seam: State<f64>,
            log: Rc<RefCell<Vec<bool>>>,
        }

        impl Component for Bench {
            fn body(self) -> impl View {
                let log = Rc::clone(&self.log);
                let pane = custom(Editor { log }).id("code");
                if self.split.get() {
                    Either::First(hsplit(self.seam.binding(), pane, text("other")))
                } else {
                    Either::Second(pane)
                }
            }
        }

        let bench = Bench {
            split: State::new(false),
            seam: State::new(200.0),
            log: Rc::new(RefCell::new(Vec::new())),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 600.0,
            height: 400.0,
        });
        runtime.render_stable(&bench);
        let result = runtime.layout(&bench, viewport);
        let rect = result.customs.first().expect("the box is placed").frame;
        runtime.pointer_pressed(rect.origin.x + 10.0, rect.origin.y + 10.0);
        runtime.pointer_released(rect.origin.x + 10.0, rect.origin.y + 10.0);
        assert_eq!(*bench.log.borrow(), vec![true], "one focus, on the click");

        bench.split.set(true);
        runtime.render_stable(&bench);
        runtime.layout(&bench, viewport);
        assert_eq!(
            *bench.log.borrow(),
            vec![true],
            "and nothing at all on the split"
        );
    }

    #[test]
    fn a_name_that_two_boxes_share_hands_the_keyboard_to_neither() {
        use crate::layout::{Proposal, Size};

        // an ambiguous name must never hand the keyboard over on a
        // guess: the honest answer is that the focus died
        struct Editor;
        impl CustomElement for Editor {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
        }

        #[derive(Clone, Copy)]
        struct Bench {
            twin: State<bool>,
            seam: State<f64>,
        }

        impl Component for Bench {
            fn body(self) -> impl View {
                let one = custom(Editor).id("code");
                if self.twin.get() {
                    // the edit above AND a second box wearing the name
                    Either::First(hsplit(self.seam.binding(), one, custom(Editor).id("code")))
                } else {
                    Either::Second(one)
                }
            }
        }

        let bench = Bench {
            twin: State::new(false),
            seam: State::new(200.0),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 600.0,
            height: 400.0,
        });
        runtime.render_stable(&bench);
        let result = runtime.layout(&bench, viewport);
        let rect = result.customs.first().expect("a box").frame;
        runtime.pointer_pressed(rect.origin.x + 10.0, rect.origin.y + 10.0);
        runtime.pointer_released(rect.origin.x + 10.0, rect.origin.y + 10.0);
        assert!(runtime.focused().is_some());

        bench.twin.set(true);
        runtime.render_stable(&bench);
        runtime.layout(&bench, viewport);
        assert_eq!(runtime.focused(), None, "two names, no winner");
    }

    #[test]
    fn a_box_with_no_name_of_its_own_still_dies_honestly() {
        use crate::layout::{Proposal, Size};

        struct Editor;
        impl CustomElement for Editor {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
        }

        #[derive(Clone, Copy)]
        struct Bench {
            split: State<bool>,
            seam: State<f64>,
        }

        impl Component for Bench {
            fn body(self) -> impl View {
                if self.split.get() {
                    Either::First(hsplit(self.seam.binding(), custom(Editor), text("other")))
                } else {
                    Either::Second(custom(Editor))
                }
            }
        }

        let bench = Bench {
            split: State::new(false),
            seam: State::new(200.0),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 600.0,
            height: 400.0,
        });
        runtime.render_stable(&bench);
        let result = runtime.layout(&bench, viewport);
        let rect = result.customs.first().expect("a box").frame;
        runtime.pointer_pressed(rect.origin.x + 10.0, rect.origin.y + 10.0);
        runtime.pointer_released(rect.origin.x + 10.0, rect.origin.y + 10.0);
        assert!(runtime.focused().is_some());

        // no name, nothing to follow — the keyboard goes, honestly
        bench.split.set(true);
        runtime.render_stable(&bench);
        runtime.layout(&bench, viewport);
        assert_eq!(runtime.focused(), None);
    }

    #[test]
    fn a_named_field_takes_its_caret_with_it() {
        use crate::layout::{Proposal, Size};

        // the caret column is the FIELD's memory, and it is keyed by
        // path — so it has to move house with the field
        #[derive(Clone, Copy)]
        struct Bench {
            split: State<bool>,
            seam: State<f64>,
            query: State<String>,
        }

        impl Component for Bench {
            fn body(self) -> impl View {
                let field = text_field("search", self.query.binding()).id("query");
                if self.split.get() {
                    Either::First(hsplit(self.seam.binding(), field, text("other")))
                } else {
                    Either::Second(field)
                }
            }
        }

        let bench = Bench {
            split: State::new(false),
            seam: State::new(200.0),
            query: State::new("hello".to_string()),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 600.0,
            height: 400.0,
        });
        runtime.render_stable(&bench);
        let result = runtime.layout(&bench, viewport);
        let field = result.fields.first().expect("the field is placed").clone();
        runtime.focus(&field.path);
        runtime.key(EditCommand::Insert("!".into()));
        assert_eq!(bench.query.get(), "hello!");

        // the tree above changes shape: the field keeps the keyboard
        // AND the column, so the next keystroke lands where the last
        // one did instead of at the start
        bench.split.set(true);
        runtime.render_stable(&bench);
        runtime.layout(&bench, viewport);
        assert!(
            runtime.focused().is_some(),
            "the keyboard followed the name"
        );
        runtime.key(EditCommand::Insert("?".into()));
        assert_eq!(bench.query.get(), "hello!?", "and so did the caret");
    }

    #[test]
    fn a_layer_takes_the_box_and_gives_it_nothing() {
        use crate::layout::{DrawCommand, Proposal, Size, UnitPoint};

        // the pain itself: a rule wide enough to CROSS a chip must not
        // make the chip flexible, or every tab eats half the strip
        #[derive(Clone, Copy)]
        struct Strip {
            ruled: State<bool>,
        }

        impl Component for Strip {
            fn body(self) -> impl View {
                let chip = text("file.rs").padding_length(8.0);
                let one = if self.ruled.get() {
                    Either::First(
                        chip.overlay(
                            UnitPoint::BOTTOM,
                            spacer()
                                .frame_height(2.0)
                                .background_color(Color::hex(0x3B82F6)),
                        ),
                    )
                } else {
                    Either::Second(chip)
                };
                hstack((one, text("other"), spacer())).spacing(4.0)
            }
        }

        let strip = Strip {
            ruled: State::new(false),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 400.0,
            height: 40.0,
        });
        // where the SIBLING starts is where the chip ends
        let sibling_x = |ruled: bool| {
            strip.ruled.set(ruled);
            runtime.render_stable(&strip);
            runtime
                .layout(&strip, viewport)
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::TextLine {
                        content, origin, ..
                    } if &**content == "other" => Some(origin.x),
                    _ => None,
                })
                .expect("the sibling is drawn")
        };

        let plain = sibling_x(false);
        let ruled = sibling_x(true);
        assert_eq!(
            ruled, plain,
            "the rule never moved the sibling: the chip still hugs"
        );
        assert!(plain < 100.0, "and the chip really is hugging: {plain}");
    }

    #[test]
    fn a_layer_hangs_where_the_unit_point_says() {
        use crate::layout::{DrawCommand, Proposal, Size, UnitPoint};

        // ONE runtime: two of them on a thread share the retention, so
        // the second body would never run and the badge would never move
        #[derive(Clone, Copy)]
        struct Card {
            at: State<UnitPoint>,
        }

        impl Component for Card {
            fn body(self) -> impl View {
                rectangle()
                    .frame(200.0, 100.0)
                    .background_color(Color::hex(0x111111))
                    .overlay(
                        self.at.get(),
                        spacer()
                            .frame(20.0, 10.0)
                            .background_color(Color::hex(0xFF0000)),
                    )
            }
        }

        let card = Card {
            at: State::new(UnitPoint::TOP_LEADING),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 200.0,
            height: 100.0,
        });
        let badge = |at: UnitPoint| {
            card.at.set(at);
            runtime.render_stable(&card);
            runtime
                .layout(&card, viewport)
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::FillRect { rect, color, .. } if color.r == 255 && color.g == 0 => {
                        Some(*rect)
                    }
                    _ => None,
                })
                .expect("the badge paints")
        };

        assert_eq!(
            badge(UnitPoint::TOP_LEADING).origin,
            Point { x: 0.0, y: 0.0 }
        );
        assert_eq!(
            badge(UnitPoint::BOTTOM_TRAILING).origin,
            Point { x: 180.0, y: 90.0 },
            "the badge's corner meets the box's corner"
        );
        assert_eq!(badge(UnitPoint::CENTER).origin, Point { x: 90.0, y: 45.0 });
        assert_eq!(badge(UnitPoint::BOTTOM).origin, Point { x: 90.0, y: 90.0 });
    }

    #[test]
    fn a_layer_that_fills_an_axis_crosses_the_whole_box() {
        use crate::layout::{DrawCommand, Proposal, Size, UnitPoint};

        // the 2pt bar of the active tab: it must cross the box the
        // PARENT finally handed it, not the one measure guessed
        #[derive(Clone, Copy)]
        struct Bar;
        impl Component for Bar {
            fn body(self) -> impl View {
                text("tab").frame(300.0, 40.0).overlay(
                    UnitPoint::BOTTOM,
                    spacer()
                        .frame_height(2.0)
                        .background_color(Color::hex(0x00FF00)),
                )
            }
        }

        let runtime = Runtime::new();
        runtime.render_stable(&Bar);
        let result = runtime.layout(
            &Bar,
            Proposal::exact(Size {
                width: 400.0,
                height: 60.0,
            }),
        );
        let rule = result
            .display
            .iter()
            .find_map(|command| match command {
                DrawCommand::FillRect { rect, color, .. } if color.g == 255 => Some(*rect),
                _ => None,
            })
            .expect("the rule paints");
        assert_eq!(
            rule.size,
            Size {
                width: 300.0,
                height: 2.0
            }
        );
        assert_eq!(rule.origin.y, 38.0, "and it hangs on the bottom edge");
    }

    #[test]
    fn a_layer_paints_over_and_a_background_paints_under() {
        use crate::layout::{DrawCommand, Proposal, Size, UnitPoint};

        #[derive(Clone, Copy)]
        struct Both;
        impl Component for Both {
            fn body(self) -> impl View {
                text("middle")
                    .background(
                        UnitPoint::CENTER,
                        spacer().background_color(Color::hex(0x0000FF)),
                    )
                    .overlay(
                        UnitPoint::CENTER,
                        spacer().background_color(Color::hex(0xFF0000)),
                    )
            }
        }

        let runtime = Runtime::new();
        runtime.render_stable(&Both);
        let result = runtime.layout(
            &Both,
            Proposal::exact(Size {
                width: 200.0,
                height: 40.0,
            }),
        );
        let index = |red: bool| {
            result
                .display
                .iter()
                .position(|command| match command {
                    DrawCommand::FillRect { color, .. } => {
                        if red {
                            color.r == 255
                        } else {
                            color.b == 255
                        }
                    }
                    _ => false,
                })
                .expect("both layers paint")
        };
        let label = result
            .display
            .iter()
            .position(|command| matches!(command, DrawCommand::TextLine { .. }))
            .expect("the label paints");
        assert!(index(false) < label, "the background is under the box");
        assert!(index(true) > label, "and the overlay is over it");
    }

    #[test]
    fn in_element_mode_a_decorative_layer_lets_the_click_through() {
        use crate::layout::UnitPoint;

        // the browser routes by ELEMENT there, so a rule covering a row
        // would eat the row's click unless it says it must not
        #[derive(Clone, Copy)]
        struct Row;
        impl Component for Row {
            fn body(self) -> impl View {
                text("row")
                    .background_color(Color::hex(0x202020))
                    .on_click(|| {})
                    .overlay(
                        UnitPoint::BOTTOM,
                        spacer()
                            .frame_height(2.0)
                            .background_color(Color::hex(0x3B82F6)),
                    )
            }
        }

        let runtime = Runtime::new();
        let patches = runtime.dom_frame(
            &Row,
            Size {
                width: 200.0,
                height: 40.0,
            },
        );
        let styles: Vec<crate::dom::DomLook> = patches
            .iter()
            .filter_map(|patch| match patch {
                crate::dom::DomPatch::DefineRule { style, .. } => Some((**style).clone()),
                _ => None,
            })
            .collect();
        assert!(
            styles.iter().any(|style| style.pass_through),
            "the rule lets the pointer through: {styles:#?}"
        );
        assert!(
            patches
                .iter()
                .any(|patch| matches!(patch, crate::dom::DomPatch::SetPath { path: Some(_), .. })),
            "and the row keeps its own click"
        );
    }

    #[test]
    fn a_layer_never_hides_a_rewrite_from_the_base() {
        use crate::layout::UnitPoint;

        // modifier order stays irrelevant: `.scroll_target` descends to
        // the Scroll node through the wrappers, and the overlay is one
        #[derive(Clone, Copy)]
        struct Panel;
        impl Component for Panel {
            fn body(self) -> impl View {
                let rows: Vec<usize> = (0..30).collect();
                scroll(for_each(
                    rows,
                    |row| format!("row{row}"),
                    |row| text(format!("row {row}")).frame_height(20.0),
                ))
                .overlay(
                    UnitPoint::TOP,
                    spacer()
                        .frame_height(2.0)
                        .background_color(Color::hex(0x3B82F6)),
                )
                .scroll_target("row20")
                .id("panel")
            }
        }

        let runtime = Runtime::new();
        runtime.render_stable(&Panel);
        let result = runtime.layout(
            &Panel,
            crate::layout::Proposal::exact(Size {
                width: 200.0,
                height: 100.0,
            }),
        );
        let region = result
            .scrolls
            .first()
            .expect("the region survived the layer");
        assert_eq!(
            region.target.as_ref().map(|target| target.id.as_str()),
            Some("row20"),
            "the rewrite reached the Scroll through the overlay"
        );
    }

    #[test]
    fn a_click_routes_through_hit_test_to_the_action_and_repaints() {
        use crate::layout::{Proposal, Size, hit_test};

        #[derive(Clone, Copy)]
        struct Tapper {
            count: State<i32>,
        }

        impl Component for Tapper {
            fn body(self) -> impl View {
                vstack((
                    text(format!("count: {}", self.count.get())),
                    button(text("tap!"), move || self.count.update(|n| *n += 1)),
                ))
            }
        }

        let tapper = Tapper {
            count: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&tapper);

        let viewport = Proposal::exact(Size {
            width: 200.0,
            height: 100.0,
        });
        let result = runtime.layout(&tapper, viewport);

        // the button is among the hit-test targets; a "click" at its center
        // resolves to the action key
        let (path, rect) = result
            .hits
            .last()
            .expect("the button registers a target")
            .clone();
        let key = hit_test(
            &result.hits,
            rect.origin.x + rect.size.width / 2.0,
            rect.origin.y + rect.size.height / 2.0,
        )
        .expect("the click hits the button");
        assert_eq!(key, path);

        // a click outside hits nothing
        assert!(hit_test(&result.hits, 199.0, 99.0).is_none());

        // firing the action changes the state; the next frame re-runs ONLY the
        // Tapper and the layout reflects the new text — the live loop, headless
        assert!(runtime.activate(key));
        let result = runtime.layout(&tapper, viewport);
        assert_eq!(runtime.body_runs(), vec!["Tapper".to_string()]);
        let title = result.frames.get("Tapper").unwrap();
        // with nothing flexible in the body, the root answers its natural
        // size, not the viewport — a proposal is an offer, not an imposition.
        // Natural = title line (16) + button with chrome (16 label + 2×6 built-in padding = 28)
        assert_eq!(title.size.height, 44.0);
        assert!(runtime.render(&tapper).contains("count: 1"));

        // and a click on a SKIPPED view's frame keeps working (the
        // action is retained like the effects)
        let result = runtime.layout(&tapper, viewport);
        assert!(runtime.body_runs().is_empty(), "everything from the cache");
        let (path, _) = result.hits.last().unwrap().clone();
        assert!(runtime.activate(&path));
        assert!(runtime.render(&tapper).contains("count: 2"));
    }

    /// The pair (settled runtime, button center) that the pointer tests
    /// share.
    fn pressable() -> (Runtime, TapperFixture, f64, f64) {
        use crate::layout::{Proposal, Size};

        let tapper = TapperFixture {
            count: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&tapper);
        let result = runtime.layout(
            &tapper,
            Proposal::exact(Size {
                width: 200.0,
                height: 100.0,
            }),
        );
        let (_, rect) = result
            .hits
            .last()
            .expect("the button registers a target")
            .clone();
        let cx = rect.origin.x + rect.size.width / 2.0;
        let cy = rect.origin.y + rect.size.height / 2.0;
        (runtime, tapper, cx, cy)
    }

    #[derive(Clone, Copy)]
    struct TapperFixture {
        count: State<i32>,
    }

    impl Component for TapperFixture {
        fn body(self) -> impl View {
            vstack((
                text(format!("count: {}", self.count.get())),
                button(text("tap!"), move || self.count.update(|n| *n += 1)),
            ))
        }
    }

    #[test]
    fn hover_repaints_without_running_a_single_body() {
        use crate::layout::{DrawCommand, Proposal, Size};

        let (runtime, tapper, cx, cy) = pressable();
        let viewport = Proposal::exact(Size {
            width: 200.0,
            height: 100.0,
        });
        let cold = runtime.layout(&tapper, viewport);

        assert!(
            runtime.pointer_moved(cx, cy, false),
            "entering the target changes the state"
        );
        let hot = runtime.layout(&tapper, viewport);
        assert!(
            runtime.body_runs().is_empty(),
            "hover repaints with ZERO bodies"
        );

        // the LAW: byte-identical frames under any interaction
        for (path, frame) in cold.frames.iter() {
            assert_eq!(Some(frame), hot.frames.get(path));
        }
        let backgrounds = |result: &crate::layout::LayoutResult| -> Vec<Color> {
            result
                .display
                .iter()
                .filter_map(|command| match command {
                    DrawCommand::FillRect { color, .. } => Some(*color),
                    _ => None,
                })
                .collect()
        };
        assert_ne!(backgrounds(&cold), backgrounds(&hot), "the paint changes");

        // 1px within the same target: nothing to repaint
        assert!(!runtime.pointer_moved(cx + 1.0, cy, false));
    }

    #[test]
    fn the_ink_answers_to_hover_and_press() {
        use crate::layout::{DrawCommand, LayoutResult, Proposal, Size};

        const FAINT: Color = Color::hex(0x8A8A8A);
        const BRIGHT: Color = Color::hex(0xF5F5F5);
        const SUNK: Color = Color::hex(0x3B82F6);

        #[derive(Clone, Copy)]
        struct CloseGlyph;

        impl Component for CloseGlyph {
            fn body(self) -> impl View {
                // the tab's ✕: faint until the pointer arrives
                text("x")
                    .foreground_color(FAINT)
                    .foreground_hovered(BRIGHT)
                    .foreground_pressed(SUNK)
                    .padding_length(4.0)
                    .on_click(|| {})
            }
        }

        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 60.0,
            height: 30.0,
        });
        let ink = |result: &LayoutResult| {
            result
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::TextLine { color, .. } => Some(*color),
                    _ => None,
                })
                .expect("the glyph paints")
        };

        let cold = runtime.layout(&CloseGlyph, viewport);
        assert_eq!(ink(&cold), FAINT, "at rest the glyph stays faint");
        let (_, target) = cold.hits.last().expect("the glyph is a target").clone();
        let cx = target.origin.x + target.size.width / 2.0;
        let cy = target.origin.y + target.size.height / 2.0;

        runtime.pointer_moved(cx, cy, false);
        let hot = runtime.layout(&CloseGlyph, viewport);
        assert_eq!(ink(&hot), BRIGHT, "the pointer brightens it");
        // the LAW: ink is paint — no frame moves under the pointer
        for (path, frame) in cold.frames.iter() {
            assert_eq!(Some(frame), hot.frames.get(path));
        }

        runtime.pointer_pressed(cx, cy);
        assert_eq!(
            ink(&runtime.layout(&CloseGlyph, viewport)),
            SUNK,
            "press sinks it"
        );
    }

    #[test]
    fn up_inside_fires_and_down_alone_does_not() {
        let (runtime, tapper, cx, cy) = pressable();

        assert!(runtime.pointer_pressed(cx, cy));
        assert!(
            runtime.render_stable(&tapper).contains("count: 0"),
            "down alone does not fire"
        );
        assert!(
            runtime.pointer_released(cx, cy).is_some(),
            "up-inside fires"
        );
        assert!(runtime.render_stable(&tapper).contains("count: 1"));
    }

    #[test]
    fn release_outside_never_fires() {
        let (runtime, tapper, cx, cy) = pressable();

        runtime.pointer_pressed(cx, cy);
        assert_eq!(
            runtime.pointer_released(199.0, 99.0),
            None,
            "released outside"
        );
        runtime.pointer_pressed(199.0, 99.0);
        assert_eq!(
            runtime.pointer_released(cx, cy),
            None,
            "press outside, up inside"
        );
        assert!(runtime.render_stable(&tapper).contains("count: 0"));
    }

    #[test]
    fn drag_out_and_back_rearms_the_press() {
        let (runtime, tapper, cx, cy) = pressable();

        runtime.pointer_pressed(cx, cy);
        runtime.pointer_moved(199.0, 99.0, false);
        assert!(
            runtime.interaction().hovered.is_none(),
            "dragging out releases the visual"
        );
        runtime.pointer_moved(cx, cy, false);
        assert_eq!(
            runtime.interaction().hovered,
            runtime.interaction().pressed,
            "coming back re-arms"
        );
        assert!(runtime.pointer_released(cx, cy).is_some());
        assert!(runtime.render_stable(&tapper).contains("count: 1"));
    }

    #[test]
    fn pointer_exited_clears_the_hover() {
        let (runtime, _tapper, cx, cy) = pressable();

        runtime.pointer_moved(cx, cy, false);
        assert!(runtime.pointer_exited());
        assert!(runtime.interaction().hovered.is_none());
        assert!(
            !runtime.pointer_exited(),
            "already clear — nothing to repaint"
        );
    }

    #[test]
    fn style_modifiers_merge_into_one_styled() {
        use crate::layout::{DrawCommand, Proposal};

        let runtime = Runtime::new();
        let view = text("ab")
            .corner_radius(5.0)
            .background_color(Color::hex(0x123456));
        let result = runtime.layout(&view, Proposal::unspecified());

        let fills: Vec<(Color, crate::layout::Corners)> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::FillRect {
                    color,
                    corner_radius,
                    ..
                } => Some((*color, *corner_radius)),
                _ => None,
            })
            .collect();
        assert_eq!(
            fills,
            vec![(Color::hex(0x123456), crate::layout::Corners::all(5.0))],
            "a single Styled — the radius rounds THIS background"
        );
    }

    /// What a view paints for its box, by kind, in paint order.
    fn box_paint(result: &crate::layout::LayoutResult) -> Vec<&'static str> {
        use crate::layout::DrawCommand;
        result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::Shadow { .. } => Some("shadow"),
                DrawCommand::Knockout { .. } => Some("knockout"),
                DrawCommand::FillRect { .. } => Some("fill"),
                DrawCommand::Gradient { .. } => Some("ramp"),
                DrawCommand::Backdrop { .. } => Some("pane"),
                _ => None,
            })
            .collect()
    }

    /// A background that replaces returns its shape to the ground and
    /// THEN paints: the halo stays under the knockout, so it shows only
    /// outside the shape, and the fill lands on the ground alone.
    #[test]
    fn a_background_that_replaces_knocks_out_before_it_paints() {
        use crate::layout::{BackgroundBlend, Corners, DrawCommand, Proposal};

        let runtime = Runtime::new();
        let veil = Color::rgba(255, 255, 255, 128);
        let view = text("ab")
            .background_color(veil)
            .corner_radius(6.0)
            .shadow(4.0)
            .background_blend(BackgroundBlend::Replace);
        let result = runtime.layout(&view, Proposal::unspecified());
        assert_eq!(box_paint(&result), vec!["shadow", "knockout", "fill"]);
        let shapes: Vec<(crate::layout::Rect, Corners)> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::Knockout {
                    rect,
                    corner_radius,
                    opacity,
                } => {
                    assert_eq!(*opacity, 1.0);
                    Some((*rect, *corner_radius))
                }
                DrawCommand::FillRect {
                    rect,
                    corner_radius,
                    ..
                } => Some((*rect, *corner_radius)),
                _ => None,
            })
            .collect();
        assert_eq!(
            shapes[0], shapes[1],
            "the knockout is the shape the fill covers"
        );

        // a ramp alone replaces too, and without the word nothing is taken away
        let ramp = text("ab")
            .background_gradient(crate::layout::Gradient::linear(veil, veil.fade()))
            .background_blend(BackgroundBlend::Replace);
        assert_eq!(
            box_paint(&runtime.layout(&ramp, Proposal::unspecified())),
            vec!["knockout", "ramp"]
        );
        let plain = text("ab").background_color(veil);
        assert_eq!(
            box_paint(&runtime.layout(&plain, Proposal::unspecified())),
            vec!["fill"]
        );
        let over = text("ab")
            .background_color(veil)
            .background_blend(BackgroundBlend::Over);
        assert_eq!(
            box_paint(&runtime.layout(&over, Proposal::unspecified())),
            vec!["fill"]
        );
        // the word with nothing to paint takes nothing away
        let bare = text("ab").background_blend(BackgroundBlend::Replace);
        assert!(box_paint(&runtime.layout(&bare, Proposal::unspecified())).is_empty());
    }

    /// The word is a box's own. A veil inside a panel that replaces still
    /// lies over it: inherited, a hover veil would take its panel away.
    #[test]
    fn replacing_is_a_box_s_own_word_and_is_not_inherited() {
        use crate::layout::{BackgroundBlend, Proposal};

        let runtime = Runtime::new();
        let veil = Color::rgba(255, 255, 255, 128);
        let view = text("ab")
            .background_color(veil)
            .padding_length(8.0)
            .background_color(veil)
            .background_blend(BackgroundBlend::Replace);
        let result = runtime.layout(&view, Proposal::unspecified());
        assert_eq!(box_paint(&result), vec!["knockout", "fill", "fill"]);
    }

    /// A pane of glass reads the scene under it; a scene taken away is
    /// nothing to read. With glass the word asks for no knockout.
    #[test]
    fn glass_that_replaces_takes_nothing_away() {
        use crate::layout::{BackgroundBlend, Glass, Proposal};

        let runtime = Runtime::new();
        let view = text("ab")
            .glass(Glass::regular())
            .background_color(Color::rgba(255, 255, 255, 40))
            .background_blend(BackgroundBlend::Replace);
        let result = runtime.layout(&view, Proposal::unspecified());
        assert_eq!(box_paint(&result), vec!["pane", "fill"]);
    }

    /// Which panes of a scene share the capture of the pane around them,
    /// in paint order.
    fn pane_shares(view: &impl View) -> Vec<bool> {
        use crate::layout::{DrawCommand, Proposal};
        Runtime::new()
            .layout(view, Proposal::unspecified())
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::Backdrop { glass, .. } => Some(glass.shares),
                _ => None,
            })
            .collect()
    }

    /// On glass, replacing means one blur and one tint at any depth: a
    /// pane inside a pane reads the scene the pane around it read. It
    /// shares only while that capture is the last one taken.
    #[test]
    fn a_pane_that_replaces_shares_the_capture_of_the_pane_around_it() {
        use crate::layout::{BackgroundBlend, Glass};

        let pane =
            |blend: BackgroundBlend| text("ab").glass(Glass::clear()).background_blend(blend);
        let around = |inside: Vec<BackgroundBlend>| {
            let panes: Vec<_> = inside.into_iter().enumerate().collect();
            for_each(
                panes,
                |(index, _)| index.to_string(),
                move |(_, blend)| pane(*blend),
            )
            .vertical()
            .glass(Glass::regular())
        };
        use BackgroundBlend::{Over, Replace};
        // two panes that replace, in one pane: both share its capture
        assert_eq!(
            pane_shares(&around(vec![Replace, Replace])),
            vec![false, true, true]
        );
        // the default reads the scene as it stands
        assert_eq!(
            pane_shares(&around(vec![Over, Over])),
            vec![false, false, false]
        );
        // a pane that captured in between left a newer scene: the next
        // one has nothing of the outer pane's to share
        assert_eq!(
            pane_shares(&around(vec![Over, Replace])),
            vec![false, false, false]
        );
        assert_eq!(
            pane_shares(&around(vec![Replace, Over, Replace])),
            vec![false, true, false, false]
        );
        // and a pane with no pane around it shares nothing
        assert_eq!(pane_shares(&pane(Replace)), vec![false]);
    }

    /// A knockout has no colour to fade, so a fade scales how much it
    /// takes away: a view at half opacity leaves half the scene under it,
    /// and one at zero leaves all of it.
    #[test]
    fn a_fade_scales_what_a_knockout_takes() {
        use crate::layout::{BackgroundBlend, DrawCommand, Proposal};

        let runtime = Runtime::new();
        let view = |opacity: f64| {
            text("ab")
                .background_color(Color::rgba(255, 255, 255, 200))
                .background_blend(BackgroundBlend::Replace)
                .opacity(opacity)
        };
        let taken = |opacity: f64| {
            runtime
                .layout(&view(opacity), Proposal::unspecified())
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::Knockout { opacity, .. } => Some(*opacity),
                    _ => None,
                })
        };
        assert_eq!(taken(0.5), Some(0.5));
        assert_eq!(taken(0.0), Some(0.0));
    }

    #[test]
    fn the_nearest_background_wins_within_one_view() {
        use crate::layout::{DrawCommand, Proposal};

        let runtime = Runtime::new();
        let view = text("ab")
            .background_color(Color::hex(0x111111))
            .background_color(Color::hex(0x222222));
        let result = runtime.layout(&view, Proposal::unspecified());

        let fills: Vec<Color> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::FillRect { color, .. } => Some(*color),
                _ => None,
            })
            .collect();
        assert_eq!(
            fills,
            vec![Color::hex(0x111111)],
            "the one nearest the view wins; a single command"
        );
    }

    #[test]
    fn padding_and_background_order_mirror_the_api() {
        use crate::layout::{DrawCommand, Proposal, Rect};

        let runtime = Runtime::new();
        let outer = runtime.layout(
            &text("ab")
                .padding_length(10.0)
                .background_color(Color::BLACK),
            Proposal::unspecified(),
        );
        let inner = runtime.layout(
            &text("ab")
                .background_color(Color::BLACK)
                .padding_length(10.0),
            Proposal::unspecified(),
        );

        let fill_rect = |result: &crate::layout::LayoutResult| -> Rect {
            result
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::FillRect { rect, .. } => Some(*rect),
                    _ => None,
                })
                .unwrap()
        };
        // background outside the padding covers the padded area; inside,
        // only the content — total size does not change, who paints what does
        assert_eq!(fill_rect(&outer).size.width, 36.0);
        assert_eq!(fill_rect(&inner).size.width, 16.0);
        assert_eq!(outer.size, inner.size);
    }

    #[test]
    fn visual_modifiers_print_their_suffixes() {
        let runtime = Runtime::new();
        let printed = runtime.render(
            &text("x")
                .background_color(Color::hex(0xAA69FB))
                .foreground_color(Color::hex(0x070510))
                .border(Color::hex(0x2A1B3F), 1.0)
                .corner_radius(6.0)
                .clipped(),
        );
        assert!(printed.contains("[.background(#AA69FB)]"), "{printed}");
        assert!(printed.contains("[.foregroundColor(#070510)]"), "{printed}");
        assert!(
            printed.contains("[.border(#2A1B3F, width: 1)]"),
            "{printed}"
        );
        assert!(printed.contains("[.cornerRadius(6)]"), "{printed}");
        assert!(printed.contains("[.clipped()]"), "{printed}");
    }

    #[test]
    fn button_chrome_shows_up_in_the_display_list() {
        use crate::layout::{DrawCommand, Proposal};

        #[derive(Clone, Copy)]
        struct One;

        impl Component for One {
            fn body(self) -> impl View {
                button(text("go"), || {})
            }
        }

        let runtime = Runtime::new();
        runtime.render_stable(&One);
        let result = runtime.layout(&One, Proposal::unspecified());

        // the chrome background comes before the label text, with the corners
        let mut fill_before_text = false;
        let mut saw_text = false;
        for command in result.display.iter() {
            match command {
                DrawCommand::FillRect { corner_radius, .. } if !saw_text => {
                    assert_eq!(*corner_radius, crate::layout::Corners::all(6.0));
                    fill_before_text = true;
                }
                DrawCommand::TextLine { .. } => saw_text = true,
                _ => {}
            }
        }
        assert!(fill_before_text && saw_text);

        // the hit-rect is the whole chrome: label + built-in padding
        let (_, rect) = result.hits.last().unwrap().clone();
        assert_eq!(rect.size.height, 28.0, "16 from the label + 2×6");
        assert_eq!(rect.size.width, 44.0, "2 chars × 8 + 2×14");
    }

    #[test]
    fn wheel_scrolls_clamps_and_persists_by_identity() {
        use crate::layout::{DrawCommand, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Rows {
            flip: State<bool>,
        }

        impl Component for Rows {
            fn body(self) -> impl View {
                let _ = self.flip.get(); // read: set() invalidates this body
                list(
                    (0..10).map(|index| index.to_string()).collect(),
                    |item: &String| item.clone(),
                    |item: &String| text(format!("row {item}")),
                )
            }
        }

        let rows = Rows {
            flip: State::new(false),
        };
        let runtime = Runtime::new();
        // as a shell mounts it: the list holds what the glass can show
        runtime.drop_unseen();
        runtime.render_stable(&rows);
        let viewport = Proposal::exact(Size {
            width: 120.0,
            height: 100.0,
        });
        let result = runtime.layout(&rows, viewport);

        assert_eq!(
            result.scrolls.len(),
            1,
            "the List is a region with identity"
        );
        let path = result.scrolls[0].path.clone();

        // negative delta (content moves up) → offset grows
        assert!(runtime.wheel(10.0, 10.0, 0.0, -30.0));
        assert_eq!(runtime.scroll_offset(&path).y, 30.0);
        // clamp snapped at the end of travel: 10×16 − 100 = 60
        assert!(runtime.wheel(10.0, 10.0, 0.0, -500.0));
        assert_eq!(runtime.scroll_offset(&path).y, 60.0);
        assert!(
            !runtime.wheel(10.0, 10.0, 0.0, -1.0),
            "no repaint at the end of travel"
        );
        assert!(
            !runtime.wheel(500.0, 500.0, 0.0, -10.0),
            "outside any region"
        );

        // the offset applies in layout: every row moved up 60 — row 5 sits
        // where row 1.25 sat — and the rows that left the window left the
        // list with it
        let scrolled = runtime.layout(&rows, viewport);
        let line_y = |wanted: &str| {
            scrolled.display.iter().find_map(|command| match command {
                DrawCommand::TextLine {
                    origin, content, ..
                } if &**content == wanted => Some(origin.y),
                _ => None,
            })
        };
        assert_eq!(line_y("row 5"), Some(5.0 * 16.0 - 60.0));
        assert_eq!(line_y("row 0"), None, "a row above the window is not drawn");

        // invalidation and re-render do NOT lose the position — restoration
        // by structural identity
        rows.flip.set(true);
        runtime.render_stable(&rows);
        let after = runtime.layout(&rows, viewport);
        assert_eq!(runtime.scroll_offset(&path).y, 60.0);
        let row_5 = after.display.iter().find_map(|command| match command {
            DrawCommand::TextLine {
                origin, content, ..
            } if &**content == "row 5" => Some(origin.y),
            _ => None,
        });
        assert_eq!(row_5, Some(5.0 * 16.0 - 60.0));

        // programmatic scrolling counts in the SAME frame
        runtime.set_scroll_offset(&path, crate::layout::Point { x: 0.0, y: 8.0 });
        let programmatic = runtime.layout(&rows, viewport);
        let line_y = programmatic
            .display
            .iter()
            .find_map(|command| match command {
                DrawCommand::TextLine { origin, .. } => Some(origin.y),
                _ => None,
            })
            .unwrap();
        assert_eq!(line_y, -8.0);
    }

    #[test]
    fn a_text_field_edits_through_focus_and_the_binding() {
        use crate::layout::{DrawCommand, Proposal, Size};
        use crate::text_input::EditCommand;

        #[derive(Clone, Copy)]
        struct Form {
            name: State<String>,
        }

        impl Component for Form {
            fn body(self) -> impl View {
                vstack((
                    text(format!("hello {}", self.name.get())),
                    text_field("Your name", self.name.binding()),
                ))
            }
        }

        let form = Form {
            name: State::new(String::new()),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&form);
        let viewport = Proposal::exact(Size {
            width: 240.0,
            height: 100.0,
        });
        let result = runtime.layout(&form, viewport);

        // empty: the placeholder paints in its own color, no focus
        let has_placeholder = result.display.iter().any(|command| {
            matches!(
                command,
                DrawCommand::TextLine { color, content, range, .. }
                    if *color == Color::PLACEHOLDER && &content[range.0..range.1] == "Your name"
            )
        });
        assert!(has_placeholder);

        // clicking the field focuses (up-inside → editor → focus)
        let (field_path, rect) = result.hits.last().expect("the field is a target").clone();
        let (cx, cy) = (
            rect.origin.x + rect.size.width / 2.0,
            rect.origin.y + rect.size.height / 2.0,
        );
        runtime.pointer_pressed(cx, cy);
        assert_eq!(runtime.pointer_released(cx, cy), Some(field_path.clone()));
        assert_eq!(runtime.focused(), Some(field_path.clone()));

        // typing flows through the binding: the TITLE (another view) sees the change
        assert!(runtime.key(EditCommand::Insert("Deco".into())).applied);
        let printed = runtime.render_stable(&form);
        assert!(printed.contains("hello Deco"), "{printed}");

        // the focused frame paints caret and focus border
        let focused_frame = runtime.layout(&form, viewport);
        assert!(focused_frame.display.iter().any(|command| matches!(
            command,
            DrawCommand::FillRect { rect, color, .. }
                if *color == Color::BLACK && rect.size.width < 2.0
        )));
        assert!(focused_frame.display.iter().any(|command| matches!(
            command,
            DrawCommand::StrokeRect { color, .. } if *color == Color::FOCUS
        )));

        // editing continues: backspace eats the "o"
        assert!(runtime.key(EditCommand::Backspace).applied);
        assert!(runtime.render_stable(&form).contains("hello Dec"));

        // copy/cut extract through the output (the clipboard bridge)
        assert!(runtime.key(EditCommand::SelectAll).applied);
        assert_eq!(
            runtime.key(EditCommand::Copy).output.as_deref(),
            Some("Dec")
        );
        assert_eq!(runtime.key(EditCommand::Cut).output.as_deref(), Some("Dec"));
        assert!(
            !runtime.render_stable(&form).contains("hello Dec"),
            "the cut removed it"
        );
        assert!(runtime.key(EditCommand::Insert("Dec".into())).applied);

        // clicking outside removes focus; keying without focus does nothing
        runtime.pointer_pressed(239.0, 99.0);
        runtime.pointer_released(239.0, 99.0);
        assert_eq!(runtime.focused(), None);
        assert!(!runtime.key(EditCommand::Insert("x".into())).applied);
        assert!(runtime.render_stable(&form).contains("hello Dec"));
    }

    #[test]
    fn the_field_cuts_its_text_and_the_run_follows_the_caret() {
        use crate::layout::{DrawCommand, Point, Proposal, Size};
        use crate::text_input::EditCommand;

        #[derive(Clone, Copy)]
        struct Form {
            name: State<String>,
        }

        impl Component for Form {
            fn body(self) -> impl View {
                text_field("name", self.name.binding()).frame_width(120.0)
            }
        }

        // 120 wide, 8 of padding each side: thirteen cells of run
        let form = Form {
            name: State::new(String::new()),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&form);
        let viewport = Proposal::exact(Size {
            width: 240.0,
            height: 60.0,
        });
        let result = runtime.layout(&form, viewport);

        // the box cuts what it holds: a clip with the field's own
        // corner, around the field's own frame
        let (field_path, frame) = result.hits.last().expect("the field is a target").clone();
        let clip = result
            .display
            .iter()
            .find_map(|command| match command {
                DrawCommand::PushClip {
                    rect,
                    corner_radius,
                } => Some((*rect, *corner_radius)),
                _ => None,
            })
            .expect("the field pushes a clip");
        assert_eq!(clip.0, frame, "the cut IS the box");
        assert_eq!(
            clip.1,
            crate::layout::Corners::all(5.0),
            "and it follows the corner"
        );

        // the border is drawn OUTSIDE the cut — a clipped stroke would
        // eat its own outer half
        let order: Vec<&str> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::PushClip { .. } => Some("push"),
                DrawCommand::PopClip => Some("pop"),
                DrawCommand::StrokeRect { .. } => Some("border"),
                _ => None,
            })
            .collect();
        assert_eq!(order, ["push", "pop", "border"]);

        let text_x = |result: &crate::layout::LayoutResult| {
            result
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::TextLine { origin, .. } => Some(origin.x),
                    _ => None,
                })
                .expect("the field paints its run")
        };
        let home = text_x(&result);

        // a string that fits leaves the run at home
        runtime.pointer_pressed(frame.origin.x + 4.0, frame.origin.y + 4.0);
        runtime.pointer_released(frame.origin.x + 4.0, frame.origin.y + 4.0);
        assert_eq!(runtime.focused(), Some(field_path.clone()));
        assert!(runtime.key(EditCommand::Insert("short".into())).applied);
        assert_eq!(
            text_x(&runtime.layout(&form, viewport)),
            home,
            "five cells fit"
        );

        // past the right edge the run walks left, and the caret stays
        // inside the box that holds it
        assert!(
            runtime
                .key(EditCommand::Insert(" and then some more".into()))
                .applied
        );
        let scrolled = runtime.layout(&form, viewport);
        let offset = runtime.scroll_offset(&field_path).x;
        assert!(offset > 0.0, "the run moved: {offset}");
        assert_eq!(text_x(&scrolled), home - offset);
        let caret_x = scrolled
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::FillRect {
                    rect,
                    corner_radius,
                    ..
                } if rect.size.width < 2.0 && !corner_radius.is_zero() => Some(rect.origin.x),
                _ => None,
            })
            .last()
            .expect("a focused field paints its caret");
        assert!(
            caret_x >= frame.origin.x && caret_x <= frame.origin.x + frame.size.width,
            "the caret stayed in sight at {caret_x}",
        );

        // Home walks the caret back and the run comes home with it
        assert!(runtime.key(EditCommand::Home(false)).applied);
        assert_eq!(runtime.scroll_offset(&field_path).x, 0.0);
        assert_eq!(text_x(&runtime.layout(&form, viewport)), home);

        // and a run scrolled to the end never leaves a gap when the
        // text shrinks under it: the clamp is the placement's, so it
        // holds even for an offset written against an older string
        assert!(runtime.key(EditCommand::End(false)).applied);
        let end = runtime.scroll_offset(&field_path).x;
        assert!(end > 0.0);
        runtime.set_scroll_offset(
            &field_path,
            Point {
                x: end + 500.0,
                y: 0.0,
            },
        );
        let clamped = runtime.layout(&form, viewport);
        assert_eq!(
            text_x(&clamped),
            home - end,
            "the clamp is the box's, not the caret's"
        );
    }

    #[test]
    fn the_mouse_sweeps_a_selection_and_the_count_picks_the_unit() {
        use crate::layout::{DrawCommand, Proposal, Size};
        use crate::text_input::EditCommand;

        #[derive(Clone, Copy)]
        struct Form {
            note: State<String>,
        }

        impl Component for Form {
            fn body(self) -> impl View {
                text_field("note", self.note.binding()).frame_width(200.0)
            }
        }

        // eight points per cell in the test font: byte i sits at 8i
        let form = Form {
            note: State::new("hello world".to_string()),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&form);
        let viewport = Proposal::exact(Size {
            width: 240.0,
            height: 60.0,
        });
        let result = runtime.layout(&form, viewport);
        let (path, frame) = result.hits.last().expect("the field is a target").clone();
        let run_x = frame.origin.x + 8.0;
        let y = frame.origin.y + frame.size.height / 2.0;
        let at = |byte: usize| run_x + 8.0 * byte as f64;
        let selected = || {
            let snapshot = runtime
                .ime_snapshot()
                .expect("a focused field answers the platform");
            snapshot.selected
        };

        // the press focuses and puts the caret under the pointer — a
        // field acts on the DOWN, and there is nothing selected yet
        assert!(runtime.pointer_clicked(at(2), y, 1, false));
        assert_eq!(runtime.focused(), Some(path.clone()));
        assert_eq!(
            selected(),
            (2, 0),
            "the anchor is armed, the selection empty"
        );

        // the hand sweeps: the anchor holds and the caret walks
        assert!(runtime.pointer_moved(at(9), y, false));
        assert_eq!(selected(), (2, 7));
        // backwards past the anchor still reads as one range
        assert!(runtime.pointer_moved(at(0), y, false));
        assert_eq!(selected(), (0, 2));
        assert!(runtime.pointer_moved(at(9), y, false));

        // the release changes nothing — and it still names the field
        assert_eq!(runtime.pointer_released(at(9), y), Some(path.clone()));
        assert_eq!(selected(), (2, 7), "what the sweep took, it keeps");
        assert_eq!(
            runtime.focused(),
            Some(path.clone()),
            "and the keyboard stayed"
        );

        // the selection is PAINTED, not just held
        let painted = runtime.layout(&form, viewport);
        assert!(painted.display.iter().any(|command| matches!(
            command,
            DrawCommand::FillRect { rect, color, .. }
                if *color == Color::SELECTION && rect.size.width == 56.0
        )));

        // a move with the button up sweeps nothing
        assert_eq!(selected(), (2, 7));
        runtime.pointer_moved(at(1), y, false);
        assert_eq!(selected(), (2, 7), "the sweep ended with the button");

        // two clicks take the word under the pointer, three take the line
        runtime.pointer_clicked(at(8), y, 2, false);
        runtime.pointer_moved(at(8) + 0.5, y, false);
        assert_eq!(selected(), (6, 5), "held jitter preserves the entire word");
        runtime.layout(&form, viewport);
        assert_eq!(
            selected(),
            (6, 5),
            "layout replay preserves the entire word"
        );
        runtime.pointer_moved(at(2), y, false);
        assert_eq!(selected(), (0, 11), "backward drag takes whole words");
        runtime.pointer_moved(at(8), y, false);
        assert_eq!(
            selected(),
            (6, 5),
            "returning to the original word restores it"
        );
        runtime.pointer_released(at(8), y);
        assert_eq!(selected(), (6, 5), "the word `world`");
        runtime.pointer_clicked(at(8), y, 3, false);
        runtime.pointer_moved(at(8) + 0.5, y, false);
        assert_eq!(selected(), (0, 11), "held jitter preserves the entire line");
        runtime.layout(&form, viewport);
        assert_eq!(
            selected(),
            (0, 11),
            "layout replay preserves the entire line"
        );
        runtime.pointer_released(at(8), y);
        assert_eq!(selected(), (0, 11), "and a one-line field IS the line");

        // shift+click extends from where the selection stood instead of
        // dropping a fresh caret
        runtime.pointer_clicked(at(2), y, 1, false);
        runtime.pointer_released(at(2), y);
        runtime.pointer_clicked(at(5), y, 1, true);
        runtime.pointer_released(at(5), y);
        assert_eq!(selected(), (2, 3), "shift kept the anchor at 2");

        // typing replaces what the mouse took — the two halves are one
        // caret, not two
        assert!(runtime.key(EditCommand::Insert("HEY".into())).applied);
        assert!(runtime.render_stable(&form).contains("heHEY world"));

        // and a sweep that leaves the box rolls the run under it
        assert!(runtime.key(EditCommand::SelectAll).applied);
        const LONG: &str = "a string far longer than the box can hold";
        assert!(runtime.key(EditCommand::Insert(LONG.into())).applied);
        // typing at the tail left the run scrolled; Home brings it back
        assert!(runtime.key(EditCommand::Home(false)).applied);
        runtime.layout(&form, viewport);
        assert_eq!(runtime.scroll_offset(&path).x, 0.0);
        runtime.pointer_clicked(frame.origin.x + 12.0, y, 1, false);
        assert_eq!(
            runtime.scroll_offset(&path).x,
            0.0,
            "the press is inside the box"
        );
        let out = frame.origin.x + frame.size.width + 400.0;
        assert!(runtime.pointer_moved(out, y, false));
        assert!(
            runtime.scroll_offset(&path).x > 0.0,
            "the run followed the hand out of the box",
        );
        assert_eq!(
            selected(),
            (0, LONG.len()),
            "and the sweep took everything it passed"
        );
        runtime.pointer_released(out, y);
    }

    #[test]
    fn a_many_line_field_takes_the_box_and_wraps_inside_it() {
        use crate::layout::{DrawCommand, Proposal, Size};
        use crate::text_input::EditCommand;

        #[derive(Clone, Copy)]
        struct Panel {
            note: State<String>,
            name: State<String>,
        }

        impl Component for Panel {
            fn body(self) -> impl View {
                vstack((
                    text_editor("write a note", self.note.binding()).frame(120.0, 72.0),
                    text_field("name", self.name.binding()).frame_width(120.0),
                ))
            }
        }

        // 120 wide is thirteen cells of run; the line is sixteen tall
        const NOTE: &str = "one two three four five six";
        let panel = Panel {
            note: State::new(NOTE.to_string()),
            name: State::new(String::new()),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&panel);
        let viewport = Proposal::exact(Size {
            width: 240.0,
            height: 200.0,
        });
        let result = runtime.layout(&panel, viewport);

        let box_of = |result: &crate::layout::LayoutResult, tall: bool| {
            result
                .hits
                .iter()
                .find(|(_, rect)| (rect.size.height > 40.0) == tall)
                .cloned()
                .expect("both fields are targets")
        };
        let (note_path, note_frame) = box_of(&result, true);
        let (name_path, _) = box_of(&result, false);

        // the height the parent gave IS the box — not a hole with one
        // line centred in it
        assert_eq!(note_frame.size.height, 72.0);
        assert_eq!(
            note_frame.size.width, 120.0,
            "and a long line never widened it"
        );

        // the note wraps by word: two runs, one line apart
        let runs = |result: &crate::layout::LayoutResult| {
            result
                .display
                .iter()
                .filter_map(|command| match command {
                    DrawCommand::TextLine {
                        origin,
                        content,
                        range,
                        ..
                    } if content.starts_with("one two") => {
                        Some((origin.y, content[range.0..range.1].to_string()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let wrapped = runs(&result);
        assert_eq!(wrapped.len(), 2, "{wrapped:?}");
        assert_eq!(wrapped[0].1, "one two three ");
        assert_eq!(wrapped[1].1, "four five six");
        assert_eq!(wrapped[1].0 - wrapped[0].0, 16.0, "one line apart");

        // a press picks the line by its Y — the second run, not the first
        let second = note_frame.origin.y + 5.0 + 20.0;
        assert!(runtime.pointer_clicked(note_frame.origin.x + 8.0, second, 1, false));
        assert_eq!(runtime.focused(), Some(note_path.clone()));
        assert_eq!(
            runtime.ime_snapshot().expect("focused").selected,
            (14, 0),
            "the caret landed at the start of the second line",
        );

        // and a third click takes THAT line, not the whole note
        runtime.pointer_clicked(note_frame.origin.x + 8.0, second, 3, false);
        runtime.pointer_released(note_frame.origin.x + 8.0, second);
        assert_eq!(runtime.ime_snapshot().expect("focused").selected, (14, 13));

        // more text does not grow the box: it rolls inside it
        assert!(runtime.key(EditCommand::SelectAll).applied);
        assert!(
            runtime
                .key(EditCommand::Insert(
                    "alpha bravo charlie delta echo foxtrot golf hotel india".into()
                ))
                .applied
        );
        let grown = runtime.layout(&panel, viewport);
        assert_eq!(box_of(&grown, true).1.size.height, 72.0, "the box held");
        assert!(
            runtime.scroll_offset(&note_path).y > 0.0,
            "the caret at the tail rolled the note under the box",
        );
        // and the rolled offset is a whole number of lines' worth, never
        // past the end of the text
        let offset = runtime.scroll_offset(&note_path).y;
        assert!(runtime.key(EditCommand::Home(false)).applied);
        assert_eq!(
            runtime.scroll_offset(&note_path).y,
            0.0,
            "Home brought it back"
        );
        assert!(offset > 0.0);

        // the one-line field beside it kept its own natural height
        let (_, name_frame) = box_of(&runtime.layout(&panel, viewport), false);
        assert_eq!(name_frame.size.height, 26.0);
        assert_eq!(name_path, name_path);
    }

    #[test]
    fn a_many_line_field_fills_the_height_the_stack_offers() {
        use crate::layout::{Proposal, Size};

        // two components, so the two trees never share an identity —
        // and neither does anything the reconciler retains under it
        #[derive(Clone, Copy)]
        struct Note {
            text: State<String>,
        }
        #[derive(Clone, Copy)]
        struct Name {
            text: State<String>,
        }

        impl Component for Note {
            fn body(self) -> impl View {
                vstack((text("head"), text_editor("note", self.text.binding())))
            }
        }
        impl Component for Name {
            fn body(self) -> impl View {
                vstack((text("head"), text_field("note", self.text.binding())))
            }
        }

        let viewport = Proposal::exact(Size {
            width: 240.0,
            height: 200.0,
        });
        fn box_of(root: &impl View, viewport: Proposal) -> crate::layout::Rect {
            let runtime = Runtime::new();
            runtime.render_stable(root);
            runtime
                .layout(root, viewport)
                .hits
                .last()
                .expect("the field is a target")
                .1
        }

        // the many-line field is the only flexible one in the stack, so
        // the leftover is all its own — it reaches the bottom
        let many = box_of(
            &Note {
                text: State::new(String::new()),
            },
            viewport,
        );
        assert!(
            many.size.height > 100.0,
            "took the leftover: {}",
            many.size.height
        );
        assert_eq!(
            many.origin.y + many.size.height,
            200.0,
            "down to the last point"
        );

        // the one-line field in the same place keeps its natural height:
        // flexible is a DECLARATION, never a side effect of the room
        assert_eq!(
            box_of(
                &Name {
                    text: State::new(String::new())
                },
                viewport
            )
            .size
            .height,
            26.0
        );
    }

    /// ⌘V with a screenshot on the clipboard: the composer's attachment
    /// queue takes the picture and no text follows; a field that opened
    /// no door pastes the text; a box may take the picture or let it go.
    #[test]
    fn a_paste_offers_the_picture_first_to_whoever_takes_one() {
        use crate::clipboard::ClipboardImage;
        use crate::layout::{Proposal, Size};
        use std::cell::RefCell;

        let png = ClipboardImage {
            media_type: "image/png".into(),
            bytes: vec![0x89, b'P', b'N', b'G'],
        };
        {
            let png = png.clone();
            crate::clipboard::install(|_| {}, || Some("pasted text".to_string()));
            crate::clipboard::install_image_reader(move || Some(png.clone()));
        }

        struct Canvas {
            takes: bool,
            heard: Rc<RefCell<Vec<String>>>,
        }
        impl CustomElement for Canvas {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> crate::custom::Response {
                match event {
                    ElementEvent::PasteImage(image) if self.takes => {
                        self.heard.borrow_mut().push(image.media_type.clone());
                        crate::custom::Response::handled()
                    }
                    ElementEvent::Text(text) => {
                        self.heard.borrow_mut().push(text.clone());
                        crate::custom::Response::handled()
                    }
                    _ => crate::custom::Response::ignored(),
                }
            }
        }

        #[derive(Clone)]
        struct Panel {
            prompt: State<String>,
            note: State<String>,
            attached: Rc<RefCell<Vec<ClipboardImage>>>,
            heard: Rc<RefCell<Vec<String>>>,
            box_takes: bool,
        }
        impl Component for Panel {
            fn body(self) -> impl View {
                let attached = Rc::clone(&self.attached);
                vstack!(
                    text_editor("ask", self.prompt.binding())
                        .on_paste_image(move |image| attached.borrow_mut().push(image))
                        .id("composer")
                        .frame(200.0, 40.0),
                    text_field("note", self.note.binding()).id("note"),
                    custom(Canvas {
                        takes: self.box_takes,
                        heard: Rc::clone(&self.heard)
                    })
                    .id("canvas")
                    .frame(100.0, 100.0),
                )
            }
        }

        for box_takes in [true, false] {
            let panel = Panel {
                prompt: State::new(String::new()),
                note: State::new(String::new()),
                attached: Rc::default(),
                heard: Rc::default(),
                box_takes,
            };
            let runtime = Runtime::new();
            runtime.render_stable(&panel);
            let result = runtime.layout(
                &panel,
                Proposal::exact(Size {
                    width: 300.0,
                    height: 300.0,
                }),
            );

            assert!(runtime.focus_named("composer"));
            assert!(runtime.paste(), "the picture landed");
            assert_eq!(
                panel.attached.borrow().as_slice(),
                std::slice::from_ref(&png)
            );
            assert_eq!(panel.prompt.get(), "", "and no text followed it");

            assert!(runtime.focus_named("note"));
            assert!(runtime.paste());
            assert_eq!(
                panel.note.get(),
                "pasted text",
                "a field with no door pastes the text"
            );

            let canvas = result.customs.first().expect("the box is placed").frame;
            runtime.pointer_pressed(canvas.origin.x + 5.0, canvas.origin.y + 5.0);
            runtime.pointer_released(canvas.origin.x + 5.0, canvas.origin.y + 5.0);
            assert!(runtime.paste());
            let expected = if box_takes {
                "image/png"
            } else {
                "pasted text"
            };
            assert_eq!(panel.heard.borrow().as_slice(), [expected.to_string()]);
        }
    }

    /// A composer with a completion open: the list walks with ↑ and ↓ and
    /// accepts on Enter, so the field of many lines must stand aside for
    /// those three — and only those three, and only while the list is up.
    #[test]
    fn a_field_hands_its_navigation_to_the_app_while_it_intercepts() {
        use crate::layout::{Proposal, Size};
        use crate::text_input::EditCommand;

        #[derive(Clone, Copy)]
        struct Composer {
            prompt: State<String>,
            completing: State<bool>,
        }

        impl Component for Composer {
            fn body(self) -> impl View {
                text_editor("ask", self.prompt.binding())
                    .nav_intercept(self.completing.binding())
                    .id("composer")
                    .frame(240.0, 80.0)
            }
        }

        let composer = Composer {
            prompt: State::new("@re".to_string()),
            completing: State::new(true),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&composer);
        runtime.layout(
            &composer,
            Proposal::exact(Size {
                width: 300.0,
                height: 120.0,
            }),
        );
        assert!(runtime.focus_named("composer"));

        assert!(
            !runtime.key(EditCommand::Up(false)).applied,
            "↑ walks the list"
        );
        assert!(
            !runtime.key(EditCommand::Down(false)).applied,
            "↓ walks the list"
        );
        assert!(
            !runtime.key(EditCommand::Newline).applied,
            "Enter accepts the row"
        );
        assert!(
            runtime.key(EditCommand::Insert("a".into())).applied,
            "the query keeps growing"
        );
        assert!(
            runtime.key(EditCommand::Up(true)).applied,
            "a shifted arrow still selects"
        );
        assert_eq!(composer.prompt.get(), "@rea");

        // the list closes: the three come back, read at the stroke
        composer.completing.set(false);
        assert!(
            runtime.key(EditCommand::Newline).applied,
            "the break is the field's again"
        );
        assert!(runtime.key(EditCommand::Up(false)).applied);
        assert!(composer.prompt.get().contains('\n'));
    }

    /// ⌘F in a keymap editor: the grid (a box) holds the keys since the
    /// tab opened, and the filter field is mounted under a beat. A field's
    /// `.auto_focus()` waits for a keyboard nobody holds; a beat takes it.
    #[test]
    fn a_field_beat_takes_the_keyboard_from_the_box_that_holds_it() {
        use crate::layout::{Proposal, Size};

        struct Grid;

        impl CustomElement for Grid {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
        }

        #[derive(Clone, Copy)]
        struct Tab {
            filter: State<String>,
            beat: State<u64>,
            first_only: State<bool>,
        }

        impl Component for Tab {
            fn body(self) -> impl View {
                let field = text_field("filter", self.filter.binding()).id("filter");
                let field = if self.first_only.get() {
                    Either::First(field.auto_focus())
                } else {
                    Either::Second(field.auto_focus_beat(self.beat.get()))
                };
                vstack!(field, custom(Grid).id("grid").frame(300.0, 200.0))
            }
        }

        let tab = Tab {
            filter: State::new(String::new()),
            beat: State::new(0),
            first_only: State::new(true),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 320.0,
            height: 260.0,
        });
        let lay = || {
            runtime.render_stable(&tab);
            runtime.layout(&tab, viewport)
        };
        let press_grid = |result: &crate::layout::LayoutResult| {
            let grid = result.customs.first().expect("the grid is placed").frame;
            runtime.pointer_pressed(grid.origin.x + 10.0, grid.origin.y + 10.0);
            runtime.pointer_released(grid.origin.x + 10.0, grid.origin.y + 10.0);
            runtime
                .focused()
                .expect("a press on the grid holds the keys")
        };
        let focused_field = || {
            runtime
                .focused()
                .is_some_and(|path| path.ends_with("[filter]"))
        };

        // the first appearance focused the field; the grid takes the keys
        let result = lay();
        assert!(
            focused_field(),
            "nobody held the keyboard: the first ask lands"
        );
        let grid = press_grid(&result);

        // a first-only ask never comes back to take them
        lay();
        assert_eq!(
            runtime.focused(),
            Some(grid.clone()),
            "the first ask was spent"
        );

        // ⌘F: the field is mounted under a beat — it takes the keyboard
        tab.first_only.set(false);
        tab.beat.set(1);
        let result = lay();
        assert!(focused_field(), "the beat takes the keys from the grid");

        // the reader goes back to the grid, and the same beat stays spent
        let grid = press_grid(&result);
        lay();
        assert_eq!(
            runtime.focused(),
            Some(grid),
            "each (field, beat) fires once"
        );

        // the next ⌘F beats again
        tab.beat.set(2);
        lay();
        assert!(focused_field(), "a new beat is a new intent");
    }

    /// The picker over an editor, from the keyboard's side: ⌘⇧P mounts a
    /// query under a beat, which takes the keys from the box that held
    /// them, and Escape unmounts it STILL HOLDING them. A beat borrows:
    /// the keys go home, so a picker that closes never strands them.
    #[test]
    fn a_field_beat_gives_back_the_keyboard_it_borrowed() {
        use crate::layout::{Proposal, Size};

        struct Pane;

        impl CustomElement for Pane {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
        }

        #[derive(Clone, Copy)]
        struct Desk {
            query: State<String>,
            open: State<bool>,
        }

        impl Component for Desk {
            fn body(self) -> impl View {
                let picker = self.open.get().then(|| {
                    text_field("query", self.query.binding())
                        .id("query")
                        .auto_focus_beat(1)
                });
                vstack!(
                    picker,
                    custom(Pane).id("editor").frame(300.0, 100.0),
                    custom(Pane).id("terminal").frame(300.0, 100.0),
                )
            }
        }

        let desk = Desk {
            query: State::new(String::new()),
            open: State::new(false),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 320.0,
            height: 280.0,
        });
        let lay = || {
            runtime.render_stable(&desk);
            runtime.layout(&desk, viewport)
        };
        let press = |result: &crate::layout::LayoutResult, name: &str| {
            let tail = format!("[{name}]");
            let pane = result
                .customs
                .iter()
                .find(|placement| placement.path.ends_with(&tail))
                .expect("the pane is placed")
                .frame;
            runtime.pointer_pressed(pane.origin.x + 10.0, pane.origin.y + 10.0);
            runtime.pointer_released(pane.origin.x + 10.0, pane.origin.y + 10.0);
            runtime.focused().expect("a press on a pane holds the keys")
        };
        let holds_query = || {
            runtime
                .focused()
                .is_some_and(|path| path.ends_with("[query]"))
        };

        // the reader works in the editor
        let result = lay();
        let editor = press(&result, "editor");

        // ⌘⇧P: the query borrows the keys …
        desk.open.set(true);
        lay();
        assert!(holds_query(), "the beat takes the keys from the editor");

        // … and Escape closes it while it holds them: they go home
        desk.open.set(false);
        lay();
        assert_eq!(
            runtime.focused(),
            Some(editor),
            "the borrowed keyboard went back"
        );

        // the reader moved on before the close: that move stands
        desk.open.set(true);
        let result = lay();
        assert!(
            holds_query(),
            "a new mount claims again under the same beat"
        );
        let terminal = press(&result, "terminal");
        desk.open.set(false);
        lay();
        assert_eq!(
            runtime.focused(),
            Some(terminal),
            "a borrower the keys already left gives nothing back",
        );

        // nobody held the keys: nobody is owed them
        runtime.blur();
        desk.open.set(true);
        lay();
        assert!(holds_query(), "a beat takes a free keyboard too");
        desk.open.set(false);
        lay();
        assert_eq!(
            runtime.focused(),
            None,
            "a free keyboard is not owed to anyone"
        );
    }

    /// A browser's address field selects its whole text when a click
    /// brings it the keyboard: the app answers the focus with a selecting
    /// beat while the button is still down. The press's sweep ends there,
    /// so the hand moving a hair before the release does not pull the
    /// caret back to the click and leave only the text before it selected.
    #[test]
    fn a_selecting_beat_during_a_press_keeps_the_whole_text_selected() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Bar {
            address: State<String>,
            beat: State<u64>,
        }

        impl Component for Bar {
            fn body(self) -> impl View {
                vstack!(
                    text_field("address", self.address.binding())
                        .select_on_beat(self.beat.get())
                        .id("address")
                )
                .frame(320.0, 40.0)
            }
        }

        let bar = Bar {
            address: State::new("https://example.com/notifications/".to_owned()),
            beat: State::new(0),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 320.0,
            height: 40.0,
        });
        let lay = || {
            runtime.render_stable(&bar);
            runtime.layout(&bar, viewport)
        };
        let result = lay();
        let field = result.fields.first().expect("the address is placed").frame;
        let (x, y) = (
            field.origin.x + field.size.width / 2.0,
            field.origin.y + field.size.height / 2.0,
        );
        runtime.pointer_pressed(x, y);
        assert!(
            runtime
                .focused()
                .is_some_and(|path| path.ends_with("[address]")),
            "the press takes the keys"
        );

        // the app answers the focus with a selecting beat, the button still down
        bar.beat.set(1);
        lay();
        runtime.pointer_moved(x + 1.0, y, false);
        runtime.pointer_released(x + 1.0, y);

        assert!(runtime.key(EditCommand::Insert("hop".into())).applied);
        assert_eq!(
            bar.address.get(),
            "hop",
            "typing replaced the whole address"
        );
    }

    /// ⌘F on a find bar already open (Trinity T2-BUNNY-257): a selecting
    /// beat takes the keys AND selects the query, so typing replaces it —
    /// whether the beat moved the keyboard to the field or found it there.
    /// A plain beat moves the keys and leaves the caret where it was.
    #[test]
    fn a_selecting_beat_selects_the_field_whether_or_not_it_holds_the_keys() {
        use crate::layout::{Proposal, Size};

        struct Pane;

        impl CustomElement for Pane {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
        }

        #[derive(Clone, Copy)]
        struct Bar {
            query: State<String>,
            beat: State<u64>,
            selecting: State<bool>,
        }

        impl Component for Bar {
            fn body(self) -> impl View {
                let field = text_field("find", self.query.binding()).id("query");
                let field = if self.selecting.get() {
                    erased(field.select_on_beat(self.beat.get()))
                } else {
                    erased(field.auto_focus_beat(self.beat.get()))
                };
                vstack!(field, custom(Pane).id("editor").frame(300.0, 100.0))
            }
        }

        let bar = Bar {
            query: State::new("foo".to_owned()),
            beat: State::new(0),
            selecting: State::new(true),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 320.0,
            height: 200.0,
        });
        let lay = || {
            runtime.render_stable(&bar);
            runtime.layout(&bar, viewport)
        };
        let result = lay();
        let pane = result
            .customs
            .iter()
            .find(|p| p.path.ends_with("[editor]"))
            .expect("placed")
            .frame;
        runtime.pointer_pressed(pane.origin.x + 10.0, pane.origin.y + 10.0);
        runtime.pointer_released(pane.origin.x + 10.0, pane.origin.y + 10.0);
        let holds_query = || {
            runtime
                .focused()
                .is_some_and(|path| path.ends_with("[query]"))
        };

        // the editor holds the keys; ⌘F beats: the query takes them, selected
        bar.beat.set(1);
        lay();
        assert!(holds_query(), "the beat takes the keys from the editor");
        assert!(runtime.key(EditCommand::Insert("b".into())).applied);
        assert_eq!(bar.query.get(), "b", "typing replaced the selected query");

        // the query already holds the keys; ⌘F again: selected again
        assert!(runtime.key(EditCommand::Insert("ar".into())).applied);
        assert_eq!(bar.query.get(), "bar");
        bar.beat.set(2);
        lay();
        assert!(holds_query());
        assert!(runtime.key(EditCommand::Insert("baz".into())).applied);
        assert_eq!(
            bar.query.get(),
            "baz",
            "a beat on the holder selects as well"
        );

        // a plain beat moves the keys and selects nothing
        bar.selecting.set(false);
        bar.beat.set(3);
        lay();
        assert!(runtime.key(EditCommand::Insert("!".into())).applied);
        assert_eq!(
            bar.query.get(),
            "baz!",
            "a plain beat leaves the caret where it was"
        );
    }

    /// Enter in a find bar is commit-and-go (Trinity T2-BUNNY-257): the
    /// submit runs, and a field that yields on submit hands the keyboard it
    /// borrowed back to its lender — the editor under it — so the next keys
    /// walk the matches instead of typing into the query. The field stays on
    /// screen; one that does not yield keeps the keys.
    #[test]
    fn a_field_that_yields_on_submit_hands_the_keys_back() {
        use crate::layout::{Proposal, Size};

        struct Pane;

        impl CustomElement for Pane {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
        }

        #[derive(Clone, Copy)]
        struct Bar {
            query: State<String>,
            beat: State<u64>,
            yields: State<bool>,
            committed: State<i32>,
        }

        impl Component for Bar {
            fn body(self) -> impl View {
                let field = text_field("find", self.query.binding())
                    .on_submit(move || self.committed.add(1));
                let field = if self.yields.get() {
                    field.yield_on_submit()
                } else {
                    field
                };
                vstack!(
                    field.id("query").auto_focus_beat(self.beat.get()),
                    custom(Pane).id("editor").frame(300.0, 100.0),
                )
            }
        }

        let bar = Bar {
            query: State::new(String::new()),
            beat: State::new(0),
            yields: State::new(true),
            committed: State::new(0),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 320.0,
            height: 200.0,
        });
        let lay = || {
            runtime.render_stable(&bar);
            runtime.layout(&bar, viewport)
        };
        let result = lay();
        let pane = result
            .customs
            .iter()
            .find(|p| p.path.ends_with("[editor]"))
            .expect("placed")
            .frame;
        runtime.pointer_pressed(pane.origin.x + 10.0, pane.origin.y + 10.0);
        runtime.pointer_released(pane.origin.x + 10.0, pane.origin.y + 10.0);
        let editor = runtime.focused().expect("the editor holds the keys");
        let holds_query = || {
            runtime
                .focused()
                .is_some_and(|path| path.ends_with("[query]"))
        };

        bar.beat.set(1);
        lay();
        assert!(holds_query(), "⌘F borrowed the keys");
        assert!(runtime.key(EditCommand::Insert("foo".into())).applied);
        assert!(
            runtime.key(EditCommand::Newline).applied,
            "the field took its own key"
        );
        assert_eq!(bar.committed.get(), 1, "the submit ran");
        assert_eq!(
            runtime.focused(),
            Some(editor.clone()),
            "and the keys went back to the editor"
        );
        lay();
        assert_eq!(
            runtime.focused(),
            Some(editor),
            "the field, still on screen, did not take them again"
        );

        // a field that does not yield keeps the keys after its submit
        bar.yields.set(false);
        bar.beat.set(2);
        lay();
        assert!(holds_query());
        assert!(runtime.key(EditCommand::Newline).applied);
        assert_eq!(bar.committed.get(), 2);
        assert!(holds_query(), "no yield, no hand-back");
    }

    /// A borrower can lend in turn — a picker's query opens another picker
    /// over it. The road home walks to the first input still on screen:
    /// past a borrower that left WITH the keys' holder, past one that left
    /// first, and to nobody when the lender itself is gone.
    #[test]
    fn a_borrowed_keyboard_walks_home_past_borrowers_that_left() {
        use crate::layout::{Proposal, Size};

        struct Pane;

        impl CustomElement for Pane {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
        }

        #[derive(Clone, Copy)]
        struct Desk {
            query: State<String>,
            outer: State<bool>,
            inner: State<bool>,
            editor: State<bool>,
        }

        impl Component for Desk {
            fn body(self) -> impl View {
                let outer = self.outer.get().then(|| {
                    text_field("outer", self.query.binding())
                        .id("outer")
                        .auto_focus_beat(1)
                });
                let inner = self.inner.get().then(|| {
                    text_field("inner", self.query.binding())
                        .id("inner")
                        .auto_focus_beat(1)
                });
                let editor = self
                    .editor
                    .get()
                    .then(|| custom(Pane).id("editor").frame(300.0, 100.0));
                vstack!(outer, inner, editor)
            }
        }

        let desk = Desk {
            query: State::new(String::new()),
            outer: State::new(false),
            inner: State::new(false),
            editor: State::new(true),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 320.0,
            height: 280.0,
        });
        let lay = || {
            runtime.render_stable(&desk);
            runtime.layout(&desk, viewport)
        };
        let holds = |name: &str| {
            let tail = format!("[{name}]");
            runtime.focused().is_some_and(|path| path.ends_with(&tail))
        };
        let open = |outer: bool, inner: bool| {
            desk.outer.set(outer);
            desk.inner.set(inner);
            lay();
        };

        let result = lay();
        let pane = result.customs.first().expect("the editor is placed").frame;
        runtime.pointer_pressed(pane.origin.x + 10.0, pane.origin.y + 10.0);
        runtime.pointer_released(pane.origin.x + 10.0, pane.origin.y + 10.0);
        let editor = runtime.focused().expect("the editor holds the keys");

        // the outer borrows from the editor, the inner from the outer —
        // and both close in one pass: the inner's lender left with it
        open(true, false);
        open(true, true);
        assert!(holds("inner"), "the inner borrowed from the outer");
        open(false, false);
        assert_eq!(
            runtime.focused(),
            Some(editor.clone()),
            "home is the first lender still here"
        );

        // the middle of the chain leaves FIRST, without the keys: it hands
        // its own lender down to the one that borrowed from it
        open(true, false);
        open(true, true);
        open(false, true);
        assert!(holds("inner"), "the outer left without the keys");
        open(false, false);
        assert_eq!(
            runtime.focused(),
            Some(editor),
            "the outer's lender was handed down"
        );

        // the lender itself is gone: nothing is revived
        open(true, false);
        desk.editor.set(false);
        lay();
        assert!(holds("outer"));
        open(false, false);
        assert_eq!(runtime.focused(), None, "a lender that left is not revived");
    }

    #[test]
    fn the_many_line_field_owns_the_break_and_the_vertical_arrows() {
        use crate::layout::{Proposal, Size};
        use crate::text_input::EditCommand;

        #[derive(Clone, Copy)]
        struct Panel {
            note: State<String>,
            name: State<String>,
        }

        impl Component for Panel {
            fn body(self) -> impl View {
                vstack((
                    text_editor("write a note", self.note.binding()).frame(120.0, 72.0),
                    text_field("name", self.name.binding()).frame_width(120.0),
                ))
            }
        }

        let panel = Panel {
            note: State::new(String::new()),
            name: State::new("deco".to_string()),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&panel);
        let viewport = Proposal::exact(Size {
            width: 240.0,
            height: 200.0,
        });
        let result = runtime.layout(&panel, viewport);
        let box_of = |result: &crate::layout::LayoutResult, tall: bool| {
            result
                .hits
                .iter()
                .find(|(_, rect)| (rect.size.height > 40.0) == tall)
                .cloned()
                .expect("both fields are targets")
        };
        let (_, note_frame) = box_of(&result, true);
        let (_, name_frame) = box_of(&result, false);
        let into = |frame: crate::layout::Rect| {
            (
                frame.origin.x + 8.0,
                frame.origin.y + frame.size.height / 2.0,
            )
        };

        // the break belongs to the many-line field
        let (x, y) = into(note_frame);
        runtime.pointer_clicked(x, y, 1, false);
        runtime.pointer_released(x, y);
        assert!(runtime.key(EditCommand::Insert("ab".into())).applied);
        assert!(
            runtime.key(EditCommand::Newline).applied,
            "the note takes a break"
        );
        assert!(runtime.key(EditCommand::Insert("cd".into())).applied);
        assert_eq!(
            panel.note.get(),
            "ab\ncd",
            "the break landed in the app's own string"
        );

        // and NOT to the one-line one: it declines, so the app's binding
        // hears the stroke and `\u{2318}\u{21a9}` keeps meaning commit
        let (x, y) = into(name_frame);
        runtime.pointer_clicked(x, y, 1, false);
        runtime.pointer_released(x, y);
        assert!(
            !runtime.key(EditCommand::Newline).applied,
            "a one-line field declines"
        );
        assert!(
            !runtime.key(EditCommand::Up(false)).applied,
            "and the arrows too"
        );
        assert_eq!(panel.name.get(), "deco", "untouched");

        // a paste of many lines into the one-line field arrives flat
        assert!(runtime.key(EditCommand::SelectAll).applied);
        assert!(
            runtime
                .key(EditCommand::Insert("two\nlines".into()))
                .applied
        );
        assert_eq!(panel.name.get(), "two lines");

        // the vertical arrows walk the note's visual lines and KEEP the
        // column across a short one
        let (x, y) = into(note_frame);
        runtime.pointer_clicked(x, y, 1, false);
        runtime.pointer_released(x, y);
        // three lines of twelve, one and twelve cells — none of them
        // wide enough to wrap inside the box
        assert!(runtime.key(EditCommand::SelectAll).applied);
        assert!(
            runtime
                .key(EditCommand::Insert("first line x\ny\nthird line z".into()))
                .applied
        );
        let selected = || runtime.ime_snapshot().expect("focused").selected;
        assert_eq!(
            selected(),
            (27, 0),
            "at the tail of the third line, column twelve"
        );
        assert!(runtime.key(EditCommand::Up(false)).applied);
        assert_eq!(
            selected(),
            (14, 0),
            "the short line has no column twelve — its end"
        );
        assert!(runtime.key(EditCommand::Up(false)).applied);
        assert_eq!(
            selected(),
            (12, 0),
            "and the column came back on the long one"
        );
        assert!(runtime.key(EditCommand::Down(true)).applied);
        assert_eq!(selected(), (12, 2), "shift extends the walk");

        // off the top is the start of the note; off the bottom, the end
        assert!(runtime.key(EditCommand::Up(false)).applied);
        assert!(runtime.key(EditCommand::Up(false)).applied);
        assert_eq!(selected(), (0, 0));
        for _ in 0..4 {
            assert!(runtime.key(EditCommand::Down(false)).applied);
        }
        assert_eq!(selected(), (27, 0));
    }

    #[test]
    fn a_view_hears_the_pointer_arrive_and_leave() {
        use crate::layout::{Proposal, Size};
        use std::cell::RefCell;
        use std::rc::Rc;

        // ONE log, written by both rows, because the ORDER is the law
        // under test: a flyout handing over to the next one must hear
        // it closed before the next hears it opened
        #[derive(Clone)]
        struct Menu {
            log: Rc<RefCell<Vec<&'static str>>>,
        }

        impl Component for Menu {
            fn body(self) -> impl View {
                let first = Rc::clone(&self.log);
                let second = Rc::clone(&self.log);
                vstack((
                    text("Language Servers")
                        .frame(200.0, 40.0)
                        .on_hover(move |inside| {
                            first.borrow_mut().push(if inside {
                                "servers in"
                            } else {
                                "servers out"
                            });
                        }),
                    text("Extensions")
                        .frame(200.0, 40.0)
                        .on_hover(move |inside| {
                            second.borrow_mut().push(if inside {
                                "extensions in"
                            } else {
                                "extensions out"
                            });
                        }),
                ))
            }
        }

        let menu = Menu {
            log: Rc::new(RefCell::new(Vec::new())),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&menu);
        runtime.layout(
            &menu,
            Proposal::exact(Size {
                width: 200.0,
                height: 100.0,
            }),
        );

        // the pointer arrives on the first row: the flyout opens, which
        // is the whole gesture a submenu is made of
        runtime.pointer_moved(100.0, 20.0, false);
        assert_eq!(menu.log.borrow().as_slice(), &["servers in"]);

        // moving INSIDE the same row says nothing new: it fires on the
        // CHANGE, not on the pointer
        runtime.pointer_moved(120.0, 30.0, false);
        assert_eq!(menu.log.borrow().len(), 1, "still once");

        // onto the second row, and the ORDER is the point: the row the
        // pointer left hears it FIRST, so two flyouts are never open at
        // the same moment
        runtime.pointer_moved(100.0, 60.0, false);
        assert_eq!(
            menu.log.borrow().as_slice(),
            &["servers in", "servers out", "extensions in"],
            "left before arrived"
        );

        // and off the menu entirely
        runtime.pointer_exited();
        assert_eq!(
            menu.log.borrow().as_slice(),
            &[
                "servers in",
                "servers out",
                "extensions in",
                "extensions out"
            ],
        );
    }

    #[test]
    fn content_sliding_under_a_still_pointer_is_an_arrival() {
        use crate::layout::{Point, Proposal, Size};
        use std::cell::RefCell;
        use std::rc::Rc;

        // the pointer never moves. The LIST does — and a row that
        // slides under a hand is a row the hand is on, which is what
        // every list in every editor already looks like
        #[derive(Clone)]
        struct Rows {
            log: Rc<RefCell<Vec<String>>>,
        }

        impl Component for Rows {
            fn body(self) -> impl View {
                let log = Rc::clone(&self.log);
                scroll(for_each(
                    (0..20).collect::<Vec<usize>>(),
                    |row| format!("row{row}"),
                    move |row| {
                        let (log, row) = (Rc::clone(&log), *row);
                        text(format!("row {row}"))
                            .frame(200.0, 20.0)
                            .on_hover(move |inside| {
                                if inside {
                                    log.borrow_mut().push(format!("row {row}"));
                                }
                            })
                    },
                ))
                .id("rows")
            }
        }

        let rows = Rows {
            log: Rc::new(RefCell::new(Vec::new())),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&rows);
        let viewport = Proposal::exact(Size {
            width: 200.0,
            height: 100.0,
        });
        runtime.layout(&rows, viewport);

        // the hand lands on the third row and STAYS there
        runtime.pointer_moved(100.0, 50.0, false);
        assert_eq!(rows.log.borrow().as_slice(), &["row 2".to_string()]);

        // the wheel slides the list by two rows under it. Nothing about
        // the pointer changed; what it is over did
        assert!(runtime.wheel(100.0, 50.0, 0.0, -40.0));
        assert_eq!(
            runtime.scroll_offset("Rows/[rows]"),
            Point { x: 0.0, y: 40.0 }
        );
        let _ = runtime.frame(
            &rows,
            Size {
                width: 200.0,
                height: 100.0,
            },
            1,
            crate::layout::Color::rgb(0, 0, 0),
        );
        assert_eq!(
            rows.log.borrow().as_slice(),
            &["row 2".to_string(), "row 4".to_string()],
            "the row that slid under the hand is the row the hand is on"
        );
    }

    #[test]
    fn a_binding_spelled_as_the_character_finds_the_key_that_types_it() {
        use crate::action::{ActionId, Key, KeyMatch, KeyPattern, Stroke};

        const PUSH_INDENT: ActionId = ActionId("test.push_indent");
        const REPEAT: ActionId = ActionId("test.repeat");
        const SPELLED_BY_KEY: ActionId = ActionId("test.spelled_by_key");

        let runtime = Runtime::new();
        // how a hand writes a keymap: the character, not the key and
        // the modifier that make it. Nobody spells `shift-.` when they
        // mean `>` — and until now those bindings were dead, because no
        // keyboard produces a bare `>`
        runtime.bind(KeyPattern::key(Key::Char('>')), PUSH_INDENT);
        runtime.bind(KeyPattern::key(Key::Char('.')), REPEAT);

        // the physical stroke: shift and the period key, which types `>`
        let shifted = KeyPattern {
            shift: true,
            ..KeyPattern::key(Key::Char('.'))
        };
        assert_eq!(
            runtime.chord(Stroke::new(shifted, Some('>'))),
            KeyMatch::Action(PUSH_INDENT),
            "the character spelling found it"
        );

        // and the bare key still answers its own binding: one stroke,
        // one reading, and the two never trade places
        assert_eq!(
            runtime.chord(Stroke::new(KeyPattern::key(Key::Char('.')), Some('.'))),
            KeyMatch::Action(REPEAT),
        );

        // an app that spelled BOTH gets the one it was more precise
        // about: the key's own spelling wins, always
        runtime.bind(shifted, SPELLED_BY_KEY);
        assert_eq!(
            runtime.chord(Stroke::new(shifted, Some('>'))),
            KeyMatch::Action(SPELLED_BY_KEY),
            "the key beats the character it typed"
        );

        // a modifier the layout IGNORED leaves no second spelling: the
        // space bar with shift still makes a space, and a binding on
        // the space bar must not fire for shift-space. This is the same
        // shape as a plain Alt on a platform where Alt types nothing —
        // the character comes back unchanged, and an unchanged
        // character is the key's own name said twice
        const LEADER: ActionId = ActionId("test.leader");
        let runtime = Runtime::new();
        runtime.bind(KeyPattern::key(Key::Char(' ')), LEADER);
        let shift_space = KeyPattern {
            shift: true,
            ..KeyPattern::key(Key::Char(' '))
        };
        assert_eq!(
            runtime.chord(Stroke::new(shift_space, Some(' '))),
            KeyMatch::None,
            "shift-space is not the space bar"
        );
        assert_eq!(
            runtime.chord(Stroke::new(KeyPattern::key(Key::Char(' ')), Some(' '))),
            KeyMatch::Action(LEADER),
            "and the space bar still is"
        );
        // shift and a letter only change its case, and a keymap spells
        // a letter in ONE case: no second reading there either
        runtime.bind(KeyPattern::key(Key::Char('a')), REPEAT);
        let shift_a = KeyPattern {
            shift: true,
            ..KeyPattern::key(Key::Char('a'))
        };
        assert_eq!(
            runtime.chord(Stroke::new(shift_a, Some('A'))),
            KeyMatch::None
        );

        // a chord types nothing, so nothing answers for it by character
        let runtime = Runtime::new();
        runtime.bind(KeyPattern::key(Key::Char('$')), PUSH_INDENT);
        let chord = KeyPattern {
            shift: true,
            ..KeyPattern::command(Key::Char('4'))
        };
        assert_eq!(
            runtime.chord(Stroke::new(chord, Some('$'))),
            KeyMatch::None,
            "cmd-shift-4 is a chord, and a chord types nothing"
        );

        // the same key with no chord modifier DOES answer
        let plain = KeyPattern {
            shift: true,
            ..KeyPattern::key(Key::Char('4'))
        };
        assert_eq!(
            runtime.chord(Stroke::new(plain, Some('$'))),
            KeyMatch::Action(PUSH_INDENT),
        );
    }

    #[test]
    fn a_field_strategy_retains_native_editing_and_owns_modal_strokes() {
        use crate::action::{Key, KeyPattern, Stroke};
        use crate::layout::{Proposal, Size};
        use crate::text_input::{CaretState, EditCommand, EditingStrategy};
        use std::{cell::Cell, rc::Rc};
        struct Modal(Cell<bool>);
        impl EditingStrategy for Modal {
            fn takes_text(&self) -> bool {
                self.0.get()
            }
            fn key(&self, stroke: &Stroke, text: &mut String, caret: &mut CaretState) -> bool {
                if stroke.pattern.key == Key::Escape {
                    self.0.set(false);
                    return true;
                }
                if !self.0.get() && stroke.typed == Some('x') {
                    crate::text_input::apply(text, caret, EditCommand::Backspace);
                    return true;
                }
                false
            }
        }
        #[derive(Clone)]
        struct Panel {
            note: State<String>,
            policy: Rc<Modal>,
            sent: State<i32>,
        }
        impl Component for Panel {
            fn body(self) -> impl View {
                text_editor("note", self.note.binding())
                    .editing_strategy(Some(self.policy.clone()))
                    .on_submit(move || self.sent.add(1))
                    .frame(200.0, 80.0)
            }
        }
        let panel = Panel {
            note: State::new(String::new()),
            policy: Rc::new(Modal(Cell::new(true))),
            sent: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&panel);
        let layout = runtime.layout(
            &panel,
            Proposal::exact(Size {
                width: 200.0,
                height: 80.0,
            }),
        );
        let path = &layout.hits.first().expect("field target").0;
        runtime.focus(path);
        assert!(runtime.focus_takes_text());
        runtime.key(EditCommand::Insert("é🦀".into()));
        assert!(runtime.key_stroke(KeyPattern::key(Key::Escape)).handled);
        assert!(!runtime.focus_takes_text());
        assert!(
            runtime
                .key_stroke(Stroke::new(KeyPattern::key(Key::Char('x')), Some('x')))
                .handled
        );
        assert_eq!(panel.note.get(), "é");
        runtime.render_stable(&panel);
        assert!(!runtime.focus_takes_text(), "redraw retains the policy");
        assert!(runtime.key_stroke(KeyPattern::command(Key::Enter)).handled);
        assert_eq!(panel.sent.get(), 1);
    }

    #[test]
    fn an_edit_that_keeps_the_length_still_writes_and_a_move_never_does() {
        use crate::layout::{Proposal, Size};
        #[derive(Clone)]
        struct Panel {
            note: State<String>,
            writes: State<i32>,
        }
        impl Component for Panel {
            fn body(self) -> impl View {
                let writes = self.writes;
                text_editor("note", self.note.binding().onSet(move |_| writes.add(1)))
                    .frame(200.0, 80.0)
            }
        }
        let panel = Panel {
            note: State::new("abc".to_string()),
            writes: State::new(0),
        };
        let runtime = Runtime::new();
        let proposal = Proposal::exact(Size {
            width: 200.0,
            height: 80.0,
        });
        runtime.render_stable(&panel);
        let layout = runtime.layout(&panel, proposal);
        let path = layout.hits.first().expect("field target").0.clone();
        runtime.focus(&path);
        // the caret goes home, then a shift-move selects the "a"
        runtime.key(EditCommand::Home(false));
        runtime.key(EditCommand::Right(true));
        assert_eq!(panel.writes.get(), 0, "moves and selections write nothing");
        let _ = runtime.ime_snapshot();
        assert_eq!(panel.writes.get(), 0, "a read writes nothing");
        // one byte over one byte: the length stands, the text does not
        assert!(runtime.key(EditCommand::Insert("x".into())).applied);
        assert_eq!(panel.note.get(), "xbc");
        assert_eq!(panel.writes.get(), 1, "the equal-length edit was written");
        // a backspace at the start changes nothing and writes nothing
        runtime.key(EditCommand::Home(false));
        runtime.key(EditCommand::Backspace);
        assert_eq!(panel.note.get(), "xbc");
        assert_eq!(
            panel.writes.get(),
            1,
            "an edit that changed nothing wrote nothing"
        );
    }

    #[test]
    fn the_input_method_counts_stay_true_through_edits_moves_and_outside_writes() {
        use crate::layout::{Proposal, Size};
        #[derive(Clone)]
        struct Panel {
            note: State<String>,
        }
        impl Component for Panel {
            fn body(self) -> impl View {
                text_editor("note", self.note.binding()).frame(400.0, 300.0)
            }
        }
        let note: String = (0..300)
            .map(|line| format!("line {line} — é 日本 🦀\n"))
            .collect();
        let panel = Panel {
            note: State::new(note),
        };
        let runtime = Runtime::new();
        let proposal = Proposal::exact(Size {
            width: 400.0,
            height: 300.0,
        });
        runtime.render_stable(&panel);
        let layout = runtime.layout(&panel, proposal);
        let path = layout.hits.first().expect("field target").0.clone();
        runtime.focus(&path);
        let mut seed: u64 = 0x0071_6f75_6e74;
        let mut roll = move |n: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let words = ["x", "é", "日", "🦀", "\n", "ab"];
        for step in 0..400 {
            match roll(9) {
                0..=2 => {
                    let word = words[roll(words.len() as u64) as usize];
                    runtime.key(EditCommand::Insert(word.into()));
                }
                3 | 4 => {
                    runtime.key(EditCommand::Backspace);
                }
                5 => {
                    runtime.key(EditCommand::Left(false));
                }
                6 => {
                    runtime.key(EditCommand::Right(false));
                }
                7 => {
                    for _ in 0..roll(40) {
                        runtime.key(EditCommand::Left(false));
                    }
                }
                _ => {
                    // the app writes the note itself: no edit of the field's
                    // may carry a count over it
                    panel.note.update(|text| text.insert_str(0, "outside "));
                }
            }
            runtime.render_stable(&panel);
            let _ = runtime.layout(&panel, proposal);
            let snapshot = runtime
                .ime_snapshot()
                .expect("the focused note answers the input method");
            let text = panel.note.get();
            let caret = crate::text_input::clamp_index(&text, runtime.caret_for(&path).caret);
            let units: usize = text[..caret].chars().map(char::len_utf16).sum();
            assert_eq!(
                snapshot.selected.0, units,
                "step {step}: the caret's UTF-16 offset"
            );
            assert_eq!(
                &*snapshot.text,
                text.as_str(),
                "step {step}: the snapshot is the note"
            );
        }
    }

    #[test]
    fn a_note_is_never_shaped_whole_while_it_is_typed_into() {
        use crate::layout::{Proposal, Size};
        use crate::text_engine::{FontSpec, LineMetrics, PixelFont, TextEngine, TextRaster};
        use std::cell::Cell;
        // a text engine that remembers the longest string it was asked to shape
        struct Longest(Cell<usize>);
        impl TextEngine for Longest {
            fn measure_line(&self, text: &str, font: &FontSpec) -> LineMetrics {
                self.0.set(self.0.get().max(text.len()));
                PixelFont.measure_line(text, font)
            }
            fn raster_line(
                &self,
                text: &str,
                font: &FontSpec,
                color: crate::layout::Color,
                scale: usize,
            ) -> Option<TextRaster> {
                PixelFont.raster_line(text, font, color, scale)
            }
        }
        #[derive(Clone)]
        struct Panel {
            note: State<String>,
        }
        impl Component for Panel {
            fn body(self) -> impl View {
                text_editor("note", self.note.binding()).frame(400.0, 300.0)
            }
        }
        // two thousand lines, some of them long enough to wrap
        let note: String = (0..2000)
            .map(|line| {
                if line % 9 == 0 {
                    format!("{} {line}\n", "a long line that wraps".repeat(4))
                } else {
                    format!("line {line}\n")
                }
            })
            .collect();
        let engine = Rc::new(Longest(Cell::new(0)));
        let panel = Panel {
            note: State::new(note.clone()),
        };
        let runtime = Runtime::new().text_engine(engine.clone());
        let proposal = Proposal::exact(Size {
            width: 400.0,
            height: 300.0,
        });
        runtime.render_stable(&panel);
        let layout = runtime.layout(&panel, proposal);
        let path = layout.hits.first().expect("field target").0.clone();
        runtime.focus(&path);
        for stroke in 0..20 {
            runtime.key(EditCommand::Insert(if stroke % 5 == 4 {
                "\n".into()
            } else {
                "x".into()
            }));
            runtime.render_stable(&panel);
            let _ = runtime.layout(&panel, proposal);
            let snapshot = runtime
                .ime_snapshot()
                .expect("the focused note answers the input method");
            assert!(snapshot.caret_rect.size.height > 0.0);
        }
        assert_eq!(
            panel.note.get().len(),
            note.len() + 20,
            "every stroke landed"
        );
        assert!(
            engine.0.get() < 200,
            "the longest string shaped was {} bytes: a line, never the note",
            engine.0.get()
        );
    }

    #[test]
    fn native_inputs_request_a_text_pointer_inside_clickable_chrome() {
        use crate::layout::{Cursor, Proposal, Size};
        #[derive(Clone, Copy)]
        struct Panel {
            note: State<String>,
        }
        impl Component for Panel {
            fn body(self) -> impl View {
                vstack!(
                    text_field("name", self.note.binding()).frame(200.0, 30.0),
                    text_editor("message", self.note.binding()).frame(200.0, 60.0),
                    zstack!(
                        text_field("covered", self.note.binding()).frame(200.0, 30.0),
                        button(text("Overlay action"), || {}).frame(200.0, 30.0),
                    ),
                )
                .on_click(|| {})
            }
        }
        let panel = Panel {
            note: State::new(String::new()),
        };
        let runtime = Runtime::new();
        let laid = runtime.settled_layout(
            &panel,
            Proposal::exact(Size {
                width: 200.0,
                height: 160.0,
            }),
        );
        assert_eq!(laid.fields.len(), 3);
        for field in laid.fields.iter().take(2) {
            runtime.pointer_moved(
                field.frame.origin.x + 10.0,
                field.frame.origin.y + 10.0,
                false,
            );
            assert_eq!(runtime.hovered_cursor(), Some(Cursor::Text));
        }
        let covered = &laid.fields[2];
        runtime.pointer_moved(
            covered.frame.origin.x + covered.frame.size.width / 2.0,
            covered.frame.origin.y + covered.frame.size.height / 2.0,
            false,
        );
        assert_ne!(
            runtime.hovered_cursor(),
            Some(Cursor::Text),
            "overlay button wins over covered input"
        );
        runtime.pointer_moved(10.0, 150.0, false);
        assert_ne!(
            runtime.hovered_cursor(),
            Some(Cursor::Text),
            "chrome is not text"
        );
        runtime.pointer_moved(500.0, 500.0, false);
        assert_eq!(runtime.hovered_cursor(), None);
    }

    #[test]
    fn modal_caret_repaints_its_shape_without_changing_field_text() {
        use crate::action::{Key, KeyPattern, Stroke};
        use crate::layout::{DrawCommand, Proposal, Size};
        use crate::text_input::{CaretShape, CaretState, EditingStrategy};
        use std::{cell::Cell, rc::Rc};
        struct Modal(Cell<CaretShape>);
        impl EditingStrategy for Modal {
            fn takes_text(&self) -> bool {
                self.0.get() == CaretShape::Bar
            }
            fn caret_shape(&self) -> CaretShape {
                self.0.get()
            }
            fn key(&self, stroke: &Stroke, _: &mut String, _: &mut CaretState) -> bool {
                self.0.set(match stroke.pattern.key {
                    Key::Escape => CaretShape::Block,
                    Key::Char('R') => CaretShape::Underline,
                    Key::Char('i') => CaretShape::Bar,
                    _ => return false,
                });
                true
            }
        }
        #[derive(Clone)]
        struct Field {
            note: State<String>,
            policy: Rc<Modal>,
        }
        impl Component for Field {
            fn body(self) -> impl View {
                text_editor("placeholder", self.note.binding())
                    .editing_strategy(Some(self.policy))
                    .frame(40.0, 26.0)
            }
        }
        for value in ["", "é", "🦀", "one\ntwo", "abcdef"] {
            let note = State::new(value.to_string());
            let view = Field {
                note,
                policy: Rc::new(Modal(Cell::new(CaretShape::Bar))),
            };
            let runtime = Runtime::new();
            let proposal = Proposal::exact(Size {
                width: 40.0,
                height: 26.0,
            });
            let laid = runtime.settled_layout(&view, proposal);
            runtime.focus(&laid.fields[0].path);
            runtime.key(crate::text_input::EditCommand::Home(false));
            if value == "abcdef" {
                let field = &laid.fields[0];
                let lines = crate::text_engine::break_lines(
                    value,
                    &field.font,
                    field.run.size.width,
                    &*runtime.text(),
                    &crate::text_engine::MeasureCache::default(),
                );
                assert!(lines.len() > 1, "fixture must wrap: {field:?}");
                for _ in 0..lines[1].0 {
                    runtime.key(crate::text_input::EditCommand::Right(false));
                }
            }
            for (key, block, underline) in [
                (Key::Char('i'), false, false),
                (Key::Escape, true, false),
                (Key::Char('R'), false, true),
                (Key::Char('i'), false, false),
            ] {
                assert!(runtime.key_stroke(KeyPattern::key(key)).handled);
                let laid = runtime.settled_layout(&view, proposal);
                let rect = laid
                    .display
                    .iter()
                    .find_map(|op| match op {
                        DrawCommand::FillRect { rect, color, .. }
                            if *color == crate::theme::current().caret =>
                        {
                            Some(rect)
                        }
                        _ => None,
                    })
                    .expect("focused caret is painted");
                assert_eq!(
                    rect.size.width > 2.0,
                    block || underline,
                    "{value:?}: {rect:?}"
                );
                assert_eq!(rect.size.height > 2.0, !underline, "{value:?}: {rect:?}");
                let frame = laid.fields[0].frame;
                assert!(
                    rect.origin.y >= frame.origin.y
                        && rect.origin.y + rect.size.height <= frame.origin.y + frame.size.height,
                    "caret stays visible at the wrap: {value:?}: {rect:?}, {frame:?}"
                );
                assert_eq!(note.get(), value, "mode changes do not edit the draft");
            }
        }
    }

    #[test]
    fn external_files_drop_only_inside_the_accepting_target() {
        use crate::layout::{Proposal, Size};
        use crate::runtime::ExternalPaths;
        #[derive(Clone, Copy)]
        struct Panel {
            count: State<usize>,
        }
        impl Component for Panel {
            fn body(self) -> impl View {
                text("drop here")
                    .frame(100.0, 40.0)
                    .on_drop::<ExternalPaths>(move |files| self.count.set(files.0.len()))
            }
        }
        let panel = Panel {
            count: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&panel);
        runtime.layout(
            &panel,
            Proposal::exact(Size {
                width: 100.0,
                height: 40.0,
            }),
        );
        let files = ExternalPaths(vec!["/tmp/é.png".into(), "/tmp/note.txt".into()]);
        assert!(runtime.external_drag(20.0, 20.0, &files));
        assert_eq!(panel.count.get(), 0, "hover never attaches");
        assert!(!runtime.external_drop(500.0, 20.0, files.clone()));
        assert!(runtime.external_drop(20.0, 20.0, files));
        assert_eq!(panel.count.get(), 2);
        assert!(!runtime.external_drop(20.0, 20.0, ExternalPaths(vec![])));
    }

    #[test]
    fn multiline_multiclick_keeps_units_through_jitter_and_reverse_drag() {
        use crate::layout::{Proposal, Size};
        #[derive(Clone, Copy)]
        struct Note(State<String>);
        impl Component for Note {
            fn body(self) -> impl View {
                text_editor("note", self.0.binding()).frame(400.0, 100.0)
            }
        }
        let note = Note(State::new("alpha café gamma\nsecond line\nlast".into()));
        let runtime = Runtime::new();
        let proposal = Proposal::exact(Size {
            width: 400.0,
            height: 100.0,
        });
        runtime.render_stable(&note);
        let laid = runtime.layout(&note, proposal);
        let (_, frame) = laid.hits.last().expect("field");
        let x = frame.origin.x + 8.0;
        let y = frame.origin.y + 9.0;
        let selected = || runtime.ime_snapshot().expect("focused").selected;
        // The previous caret is on another line, not at the selected word.
        runtime.pointer_clicked(x + 24.0, y + 32.0, 1, false);
        runtime.pointer_released(x + 24.0, y + 32.0);
        runtime.pointer_clicked(x + 64.0, y, 2, false);
        runtime.pointer_moved(x + 64.5, y, false);
        runtime.layout(&note, proposal);
        assert_eq!(selected(), (6, 4), "the entire accented word, in UTF-16");
        runtime.pointer_moved(x + 96.0, y, false);
        assert_eq!(selected(), (6, 10), "forward word drag");
        runtime.pointer_moved(x + 16.0, y, false);
        assert_eq!(
            selected(),
            (0, 10),
            "reverse word drag keeps the original word"
        );
        runtime.pointer_released(x + 16.0, y);
        runtime.pointer_clicked(x + 24.0, y + 16.0, 3, false);
        runtime.pointer_moved(x + 24.5, y + 16.0, false);
        runtime.layout(&note, proposal);
        assert_eq!(selected(), (17, 11), "only the clicked line, in full");
        runtime.pointer_moved(x + 8.0, y, false);
        assert_eq!(selected(), (0, 28), "reverse drag keeps complete lines");
        runtime.pointer_moved(x + 8.0, y + 32.0, false);
        assert_eq!(selected(), (17, 16), "forward drag keeps complete lines");
        runtime.pointer_cancelled();
        runtime.pointer_clicked(x + 16.0, y, 1, false);
        runtime.pointer_moved(x + 32.0, y, false);
        assert_eq!(
            selected(),
            (2, 2),
            "cancel clears the previous gesture unit"
        );
    }

    #[test]
    fn chat_enter_and_native_navigation_preserve_text_and_selection() {
        use crate::action::{Key, KeyPattern};
        use crate::layout::{Proposal, Size};
        use crate::text_input::EditCommand;
        #[derive(Clone, Copy)]
        struct Chat {
            value: State<String>,
            sends: State<i32>,
        }
        impl Component for Chat {
            fn body(self) -> impl View {
                text_editor("message", self.value.binding())
                    .submit_on_enter()
                    .on_submit(move || self.sends.add(1))
                    .auto_focus()
                    .frame(300.0, 100.0)
            }
        }
        let chat = Chat {
            value: State::new(String::new()),
            sends: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.settled_layout(
            &chat,
            Proposal::exact(Size {
                width: 300.0,
                height: 100.0,
            }),
        );
        runtime.key(EditCommand::Insert("one café\nlast line".into()));
        assert!(runtime.key_stroke(KeyPattern::command(Key::Left)).handled);
        let mut select_end = KeyPattern::command(Key::Right);
        select_end.shift = true;
        assert!(runtime.key_stroke(select_end).handled);
        assert_eq!(
            runtime.key(EditCommand::Copy).output.as_deref(),
            Some("last line")
        );
        let mut word = KeyPattern::key(Key::Left);
        word.option = true;
        assert!(runtime.key_stroke(word).handled);
        word.shift = true;
        assert!(runtime.key_stroke(word).handled);
        assert_eq!(
            runtime.key(EditCommand::Copy).output.as_deref(),
            Some("last ")
        );
        runtime.key_stroke(KeyPattern::command(Key::Up));
        let mut word = KeyPattern::key(Key::Right);
        word.option = true;
        runtime.key_stroke(word);
        word.shift = true;
        runtime.key_stroke(word);
        assert_eq!(
            runtime.key(EditCommand::Copy).output.as_deref(),
            Some(" café")
        );
        runtime.key_stroke(KeyPattern::command(Key::Down));
        let mut newline = KeyPattern::key(Key::Enter);
        newline.shift = true;
        assert!(runtime.key_stroke(newline).handled);
        assert_eq!(chat.value.get(), "one café\nlast line\n");
        assert_eq!(chat.sends.get(), 0);
        assert!(runtime.key_stroke(KeyPattern::key(Key::Enter)).handled);
        assert_eq!(chat.sends.get(), 1);
        assert_eq!(chat.value.get(), "one café\nlast line\n");
        // Native input bridges can deliver the command rather than a stroke.
        assert!(runtime.key(EditCommand::Newline).applied);
        assert_eq!(chat.sends.get(), 2);
    }

    #[test]
    fn command_arrows_keep_logical_line_boundaries_when_wrapped() {
        use crate::action::{Key, KeyPattern};
        use crate::layout::{Proposal, Size};
        use crate::text_input::EditCommand;
        #[derive(Clone, Copy)]
        struct Note(State<String>);
        impl Component for Note {
            fn body(self) -> impl View {
                text_editor("", self.0.binding())
                    .auto_focus()
                    .frame(80.0, 200.0)
            }
        }
        let note = Note(State::new(String::new()));
        let runtime = Runtime::new();
        runtime.settled_layout(
            &note,
            Proposal::exact(Size {
                width: 80.0,
                height: 200.0,
            }),
        );
        runtime.key(EditCommand::Insert(
            "first line\nsecond third fourth".into(),
        ));
        runtime.settled_layout(
            &note,
            Proposal::exact(Size {
                width: 80.0,
                height: 200.0,
            }),
        );
        runtime.key_stroke(KeyPattern::command(Key::Left));
        let mut end = KeyPattern::command(Key::Right);
        end.shift = true;
        runtime.key_stroke(end);
        let selected = runtime
            .key(EditCommand::Copy)
            .output
            .expect("last logical line");
        assert_eq!(selected, "second third fourth");
        assert!(
            selected.len() < note.0.get().len(),
            "line movement is not document movement"
        );
    }

    #[test]
    fn a_field_answers_its_own_key_and_only_where_the_app_asked() {
        use crate::action::{Key, KeyPattern};
        use crate::layout::{Proposal, Size};
        use crate::text_input::EditCommand;

        #[derive(Clone, Copy)]
        struct Panel {
            note: State<String>,
            name: State<String>,
            bare: State<String>,
            sent: State<i32>,
            committed: State<i32>,
        }

        impl Component for Panel {
            fn body(self) -> impl View {
                vstack((
                    text_editor("write a note", self.note.binding())
                        .on_submit(move || self.committed.add(1))
                        .frame(120.0, 72.0),
                    text_field("name", self.name.binding())
                        .on_submit(move || self.sent.add(1))
                        .frame(120.0, 26.0),
                    text_field("nothing", self.bare.binding()).frame_width(120.0),
                ))
            }
        }

        let panel = Panel {
            note: State::new(String::new()),
            name: State::new(String::new()),
            bare: State::new(String::new()),
            sent: State::new(0),
            committed: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&panel);
        let result = runtime.layout(
            &panel,
            Proposal::exact(Size {
                width: 240.0,
                height: 240.0,
            }),
        );
        // by the slot each field holds in the body — a one-line field
        // keeps its natural height whatever box it is given, so the
        // three cannot be told apart by size
        let field_of = |slot: &str| {
            result
                .hits
                .iter()
                .find(|(path, _)| path.ends_with(slot))
                .map(|(_, rect)| (rect.origin.x + 8.0, rect.origin.y + rect.size.height / 2.0))
                .expect("the field is a target")
        };
        let click = |(x, y): (f64, f64)| {
            runtime.pointer_clicked(x, y, 1, false);
            runtime.pointer_released(x, y);
        };
        let (note, name, bare) = (field_of("#0"), field_of("#1"), field_of("#2"));

        // the one-line field: the bare Enter IS its submit
        click(name);
        assert!(runtime.key(EditCommand::Insert("deco".into())).applied);
        assert!(
            runtime.key(EditCommand::Newline).applied,
            "the field took its own key"
        );
        assert_eq!(panel.sent.get(), 1, "and the app heard it");
        assert_eq!(panel.name.get(), "deco", "a submit is not an edit");

        // and the chord stays the app's there: one door per field
        assert!(
            !runtime.key_stroke(KeyPattern::command(Key::Enter)).handled,
            "the chord over a one-line field belongs to the app"
        );
        assert_eq!(panel.sent.get(), 1);

        // a field that named no handler declines exactly as it always did
        click(bare);
        assert!(
            !runtime.key(EditCommand::Newline).applied,
            "no handler, no door"
        );

        // the many-line field keeps Enter for its break...
        click(note);
        assert!(runtime.key(EditCommand::Insert("ab".into())).applied);
        assert!(runtime.key(EditCommand::Newline).applied);
        assert_eq!(panel.note.get(), "ab\n", "Enter is still the break");
        assert_eq!(panel.committed.get(), 0, "and a break is not a submit");

        // ...and puts its own key on the chord, before the keymap
        assert!(runtime.key_stroke(KeyPattern::command(Key::Enter)).handled);
        assert_eq!(panel.committed.get(), 1);
        assert_eq!(panel.note.get(), "ab\n", "the chord left the note alone");
    }

    #[test]
    fn actions_register_dispatch_and_the_innermost_wins() {
        const PING: ActionId = ActionId("test.ping");

        #[derive(Clone, Copy)]
        struct Inner {
            hits: State<i32>,
        }

        impl Component for Inner {
            fn body(self) -> impl View {
                text("inner").on_action(PING, move || self.hits.add(10))
            }
        }

        #[derive(Clone, Copy)]
        struct Outer {
            hits: State<i32>,
        }

        impl Component for Outer {
            fn body(self) -> impl View {
                vstack!(Inner { hits: self.hits }).on_action(PING, move || self.hits.add(1))
            }
        }

        let outer = Outer {
            hits: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&outer);

        // the DEEPEST handler (Inner) beats Outer's
        assert!(runtime.dispatch_action(PING));
        assert_eq!(outer.hits.get(), 10);
        assert!(
            !runtime.dispatch_action(ActionId("test.nope")),
            "id with no handler"
        );

        // bind + match compose; the modifier is exact
        const NEXT: ActionId = ActionId("test.next");
        runtime.bind(KeyPattern::key(Key::Down), NEXT);
        assert_eq!(runtime.match_key(&KeyPattern::key(Key::Down)), Some(NEXT));
        assert_eq!(runtime.match_key(&KeyPattern::command(Key::Down)), None);
        // a binding with no mounted handler does NOT consume — the property
        // that lets the key flow on to the field
        assert!(!runtime.dispatch_action(NEXT));
    }

    #[test]
    fn a_skipped_views_handler_stays_alive_and_dies_with_it() {
        const POKE: ActionId = ActionId("test.poke");

        #[derive(Clone, Copy)]
        struct Holder {
            mounted: State<bool>,
            other: State<i32>,
            hits: State<i32>,
        }

        #[derive(Clone, Copy)]
        struct Palette {
            hits: State<i32>,
        }

        impl Component for Palette {
            fn body(self) -> impl View {
                text("palette").on_action(POKE, move || self.hits.add(1))
            }
        }

        impl Component for Holder {
            fn body(self) -> impl View {
                let _ = self.other.get();
                if self.mounted.get() {
                    Either::First(Palette { hits: self.hits })
                } else {
                    Either::Second(text("closed"))
                }
            }
        }

        let holder = Holder {
            mounted: State::new(true),
            other: State::new(0),
            hits: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&holder);

        // stable pass (Palette SKIPPED): the retained handler stays alive
        runtime.render(&holder);
        assert!(runtime.dispatch_action(POKE));
        assert_eq!(holder.hits.get(), 1);

        // unmounting the Palette sweeps the entry — the handler dies with it
        holder.mounted.set(false);
        runtime.render_stable(&holder);
        eprintln!("POST-UNMOUNT PRINT: {}", runtime.render(&holder));
        assert!(
            !runtime.dispatch_action(POKE),
            "an unmounted handler does not respond"
        );
    }

    /// Two rows that pick themselves on a click, under a table that answers
    /// a copy with the picked row — the fixture the `.on_copy` probes share.
    #[derive(Clone, Copy)]
    struct CopyTable {
        picked: State<Option<usize>>,
    }

    const COPY_ROWS: [&str; 2] = ["alpha\t1", "beta\t2"];

    impl Component for CopyTable {
        fn body(self) -> impl View {
            let picked = self.picked;
            vstack((
                text(COPY_ROWS[0]).on_click(move || picked.set(Some(0))),
                text(COPY_ROWS[1]).on_click(move || picked.set(Some(1))),
            ))
            .on_copy(move || picked.get().map(|row| COPY_ROWS[row].to_owned()))
        }
    }

    /// The table's own target and its rows' centres, top first.
    fn copy_targets(
        hits: &[(String, crate::layout::Rect)],
    ) -> (String, Vec<(crate::layout::Px, crate::layout::Px)>) {
        let (table, _) = hits
            .iter()
            .find(|(path, _)| {
                hits.iter()
                    .any(|(row, _)| row.starts_with(&format!("{path}/")))
            })
            .cloned()
            .expect("the table is a target over its rows");
        let mut rows: Vec<_> = hits
            .iter()
            .filter(|(path, _)| path.starts_with(&format!("{table}/")))
            .map(|(_, rect)| *rect)
            .collect();
        rows.sort_by(|a, b| a.origin.y.total_cmp(&b.origin.y));
        let centres = rows
            .iter()
            .map(|rect| {
                (
                    rect.origin.x + rect.size.width / 2.0,
                    rect.origin.y + rect.size.height / 2.0,
                )
            })
            .collect();
        (table, centres)
    }

    #[test]
    fn a_click_inside_a_copy_target_leaves_it_the_keyboard_and_copy_answers() {
        use crate::layout::{Proposal, Size};

        let table = CopyTable {
            picked: State::new(None),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&table);
        let viewport = Proposal::exact(Size {
            width: 300.0,
            height: 200.0,
        });
        let result = runtime.layout(&table, viewport);
        let (table_path, rows) = copy_targets(&result.hits);
        assert_eq!(rows.len(), 2);

        // nothing holds the keyboard yet: a copy answers nothing
        let copied = runtime.key(EditCommand::Copy);
        assert!(!copied.applied);
        assert_eq!(copied.output, None);

        // the row's click picks it, and the keyboard stays on its TABLE
        let (x, y) = rows[1];
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);
        assert_eq!(table.picked.get(), Some(1));
        assert_eq!(
            runtime.focused(),
            Some(table_path.clone()),
            "first responder follows the click"
        );
        // a frame goes by, as one always does between a click and a key:
        // the keyboard is still the table's
        runtime.render_stable(&table);
        runtime.layout(&table, viewport);
        assert_eq!(
            runtime.focused(),
            Some(table_path.clone()),
            "a frame does not take the keyboard away"
        );
        let copied = runtime.key(EditCommand::Copy);
        assert!(copied.applied);
        assert_eq!(copied.output.as_deref(), Some("beta\t2"));

        // read-only: a cut takes nothing, and there is no caret to blink
        let cut = runtime.key(EditCommand::Cut);
        assert!(!cut.applied);
        assert_eq!(cut.output, None);
        assert!(!runtime.blink(), "a copy target asks for no caret repaint");
        runtime.collect_garbage();
        assert!(
            !runtime.slow_tick_needed(),
            "a copy target does not keep the clock awake"
        );

        // another row, another answer
        runtime.layout(&table, viewport);
        let (x, y) = rows[0];
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);
        assert_eq!(
            runtime.key(EditCommand::Copy).output.as_deref(),
            Some("alpha\t1")
        );

        // a click on nothing lets the keyboard go, and a copy answers nothing
        runtime.pointer_pressed(299.0, 199.0);
        runtime.pointer_released(299.0, 199.0);
        assert_eq!(runtime.focused(), None);
        assert_eq!(runtime.key(EditCommand::Copy).output, None);

        // and Escape (the shells' blur) lets it go too
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);
        assert!(runtime.blur());
        assert_eq!(runtime.key(EditCommand::Copy).output, None);
    }

    #[test]
    fn a_copy_target_with_nothing_selected_writes_nothing() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Empty;

        impl Component for Empty {
            fn body(self) -> impl View {
                text("no rows").on_copy(|| None)
            }
        }

        let runtime = Runtime::new();
        runtime.render_stable(&Empty);
        let result = runtime.layout(
            &Empty,
            Proposal::exact(Size {
                width: 200.0,
                height: 100.0,
            }),
        );
        let (path, rect) = result
            .hits
            .last()
            .expect("the copy target is a pointer target")
            .clone();
        let (x, y) = (
            rect.origin.x + rect.size.width / 2.0,
            rect.origin.y + rect.size.height / 2.0,
        );
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);
        assert_eq!(
            runtime.focused(),
            Some(path),
            "the keyboard lands even with nothing selected"
        );
        let copied = runtime.key(EditCommand::Copy);
        assert!(!copied.applied, "nothing selected is not a copy");
        assert_eq!(copied.output, None, "and the clipboard keeps what it had");
    }

    // =========================================================================
    // Menus — what a chosen item asks of the window
    // =========================================================================

    /// An item is dark exactly while nothing answers its action: the tree's
    /// handler or the host's, and it goes dark with the view that mounted
    /// it. Chosen while dark, it runs nothing.
    #[test]
    fn a_menu_command_answers_while_its_handler_lives() {
        use crate::menu::Pick;
        use std::cell::Cell;

        const SAVE: ActionId = ActionId("page.save");
        const QUIT: ActionId = ActionId("host.quit");
        const NOBODY: ActionId = ActionId("page.nobody");

        #[derive(Clone, Copy)]
        struct Page {
            mounted: State<bool>,
            saved: State<i32>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let saved = self.saved;
                if self.mounted.get() {
                    Either::First(text("page").on_action(SAVE, move || saved.add(1)))
                } else {
                    Either::Second(text("nothing here"))
                }
            }
        }

        let runtime = Runtime::new();
        let quits = Rc::new(Cell::new(0));
        runtime.on_action(QUIT, {
            let quits = Rc::clone(&quits);
            move || quits.set(quits.get() + 1)
        });
        let page = Page {
            mounted: State::new(true),
            saved: State::new(0),
        };
        runtime.render_stable(&page);

        assert!(
            runtime.menu_answers(Pick::Command(SAVE)),
            "the tree's handler answers"
        );
        assert!(
            runtime.menu_answers(Pick::Command(QUIT)),
            "and so does the host's"
        );
        assert!(
            !runtime.menu_answers(Pick::Command(NOBODY)),
            "nothing mounted: dark"
        );

        assert!(runtime.menu_pick(Pick::Command(SAVE)));
        assert_eq!(page.saved.get(), 1, "the item ran its action");
        assert!(runtime.menu_pick(Pick::Command(QUIT)));
        assert_eq!(quits.get(), 1);
        assert!(
            !runtime.menu_pick(Pick::Command(NOBODY)),
            "a dark item runs nothing"
        );

        page.mounted.set(false);
        runtime.render_stable(&page);
        assert!(
            !runtime.menu_answers(Pick::Command(SAVE)),
            "gone with its view"
        );
        assert!(!runtime.menu_pick(Pick::Command(SAVE)));
        assert_eq!(page.saved.get(), 1);
        assert!(
            runtime.menu_answers(Pick::Command(QUIT)),
            "the host's outlives the view"
        );
    }

    /// An alert is modal to the menus as it is to the keys: while it asks,
    /// no command answers from the bar, and once it is answered the page's
    /// commands are back.
    #[test]
    fn an_alert_darkens_the_menus_commands_while_it_asks() {
        use crate::layout::{AlertSpec, Proposal, Size};
        use crate::menu::Pick;

        const SAVE: ActionId = ActionId("page.save");
        const WINDOW: Size = Size {
            width: 800.0,
            height: 600.0,
        };

        #[derive(Clone, Copy)]
        struct Page {
            open: State<bool>,
            saved: State<i32>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let (open, saved) = (self.open, self.saved);
                text("the page")
                    .frame(WINDOW.width, WINDOW.height)
                    .on_action(SAVE, move || saved.add(1))
                    .alert(
                        Binding::new(move || open.get(), move |shown: bool| open.set(shown)),
                        AlertSpec::new("Unsaved", 300.0),
                        move |_| erased(text("Save your changes?").frame(200.0, 60.0)),
                    )
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            open: State::new(false),
            saved: State::new(0),
        };
        let lay = || {
            runtime.render_stable(&page);
            runtime.layout(&page, Proposal::exact(WINDOW))
        };
        lay();
        assert!(runtime.menu_answers(Pick::Command(SAVE)));

        page.open.set(true);
        lay();
        assert!(
            !runtime.menu_answers(Pick::Command(SAVE)),
            "the ask holds the bar"
        );
        assert!(!runtime.menu_pick(Pick::Command(SAVE)));
        assert_eq!(page.saved.get(), 0, "nothing decided behind the ask's back");

        page.open.set(false);
        lay();
        assert!(
            runtime.menu_pick(Pick::Command(SAVE)),
            "answered, the bar is the page's again"
        );
        assert_eq!(page.saved.get(), 1);
    }

    /// The Edit menu acts on the field that holds the keyboard, and the
    /// clipboard is the runtime's business: a copy writes it, a paste reads
    /// it. Undo restores the field's last local edit and its selection.
    #[test]
    fn an_edit_item_reaches_the_field_that_holds_the_keyboard() {
        use crate::layout::{Proposal, Size};
        use crate::menu::{Edit, Pick};

        #[derive(Clone, Copy)]
        struct Form {
            name: State<String>,
        }
        impl Component for Form {
            fn body(self) -> impl View {
                text_field("Your name", self.name.binding()).frame_width(200.0)
            }
        }

        let form = Form {
            name: State::new("Deco".to_owned()),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&form);
        let result = runtime.layout(
            &form,
            Proposal::exact(Size {
                width: 240.0,
                height: 80.0,
            }),
        );
        let answers = |edit: Edit| runtime.menu_answers(Pick::Edit(edit));

        assert!(
            Edit::ALL.into_iter().all(|edit| !answers(edit)),
            "nobody holds the keyboard"
        );
        assert!(!runtime.menu_pick(Pick::Edit(Edit::Copy)));

        let (_, rect) = result.hits.last().expect("the field is a target").clone();
        let (x, y) = (
            rect.origin.x + rect.size.width / 2.0,
            rect.origin.y + rect.size.height / 2.0,
        );
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);
        for edit in [Edit::Cut, Edit::Copy, Edit::Paste, Edit::SelectAll] {
            assert!(answers(edit), "{edit:?} answers in a field");
        }
        assert!(
            !answers(Edit::Undo) && !answers(Edit::Redo),
            "the field has not been edited yet"
        );

        assert!(runtime.menu_pick(Pick::Edit(Edit::SelectAll)));
        assert!(runtime.menu_pick(Pick::Edit(Edit::Copy)));
        assert_eq!(
            crate::clipboard::read().as_deref(),
            Some("Deco"),
            "the copy reached the clipboard"
        );
        assert!(runtime.menu_pick(Pick::Edit(Edit::Cut)));
        runtime.render_stable(&form);
        assert_eq!(form.name.get(), "", "the cut took the text");
        assert!(runtime.menu_pick(Pick::Edit(Edit::Paste)));
        runtime.render_stable(&form);
        assert_eq!(form.name.get(), "Deco", "the paste read it back");
        assert!(runtime.menu_pick(Pick::Edit(Edit::Undo)));
        assert_eq!(form.name.get(), "", "Undo reversed this field's paste");
        assert!(runtime.menu_pick(Pick::Edit(Edit::Redo)));
        assert_eq!(form.name.get(), "Deco");
    }

    /// A read-only view that copies answers Copy from the menu, and nothing
    /// else: there is nothing in it to cut, paste over or select whole.
    #[test]
    fn an_edit_item_reaches_a_read_only_view_that_copies() {
        use crate::layout::{Proposal, Size};
        use crate::menu::{Edit, Pick};

        let table = CopyTable {
            picked: State::new(None),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&table);
        let result = runtime.layout(
            &table,
            Proposal::exact(Size {
                width: 300.0,
                height: 200.0,
            }),
        );
        let (_, rows) = copy_targets(&result.hits);
        let (x, y) = rows[1];
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);

        assert!(runtime.menu_answers(Pick::Edit(Edit::Copy)));
        for edit in [
            Edit::Undo,
            Edit::Redo,
            Edit::Cut,
            Edit::Paste,
            Edit::SelectAll,
        ] {
            assert!(
                !runtime.menu_answers(Pick::Edit(edit)),
                "{edit:?} is dark over a read-only view"
            );
        }
        assert!(runtime.menu_pick(Pick::Edit(Edit::Copy)));
        assert_eq!(crate::clipboard::read().as_deref(), Some("beta\t2"));
    }

    /// A secret field is refused the copy and the cut from the menu as from
    /// the keys; a paste into it is still a paste.
    #[test]
    fn a_secret_field_answers_no_copy_from_the_menu() {
        use crate::layout::{Proposal, Size};
        use crate::menu::{Edit, Pick};

        #[derive(Clone, Copy)]
        struct Form {
            key: State<String>,
        }
        impl Component for Form {
            fn body(self) -> impl View {
                text_field("API key", self.key.binding())
                    .secret(true)
                    .frame_width(200.0)
            }
        }

        let form = Form {
            key: State::new("sk-secret".to_owned()),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&form);
        let result = runtime.layout(
            &form,
            Proposal::exact(Size {
                width: 240.0,
                height: 80.0,
            }),
        );
        let (_, rect) = result.hits.last().expect("the field is a target").clone();
        let (x, y) = (
            rect.origin.x + rect.size.width / 2.0,
            rect.origin.y + rect.size.height / 2.0,
        );
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);

        assert!(!runtime.menu_answers(Pick::Edit(Edit::Copy)));
        assert!(!runtime.menu_answers(Pick::Edit(Edit::Cut)));
        assert!(
            runtime.menu_answers(Pick::Edit(Edit::Paste)),
            "what enters is not what leaks"
        );
        assert!(!runtime.menu_pick(Pick::Edit(Edit::Copy)));
        assert_eq!(crate::clipboard::read(), None, "nothing left the box");
    }

    /// A box that reads strokes hears an edit item as the stroke it stands
    /// for — the editor's own undo answers Edit ▸ Undo — and what it hands
    /// back from a copy goes to the clipboard.
    #[test]
    fn an_edit_item_reaches_a_box_as_its_stroke() {
        use crate::layout::{Proposal, Size};
        use crate::menu::{Edit, Pick};
        use std::cell::RefCell;

        struct Editor {
            heard: Rc<RefCell<Vec<KeyPattern>>>,
        }
        impl CustomElement for Editor {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> crate::custom::Response {
                let ElementEvent::Key(stroke) = event else {
                    return crate::custom::Response::ignored();
                };
                self.heard.borrow_mut().push(stroke.pattern);
                if stroke.pattern == Edit::Copy.stroke() {
                    return crate::custom::Response::text("fn main() {}");
                }
                if stroke.pattern == Edit::Undo.stroke() {
                    return crate::custom::Response::handled();
                }
                crate::custom::Response::ignored()
            }
        }

        #[derive(Clone)]
        struct Bench {
            heard: Rc<RefCell<Vec<KeyPattern>>>,
        }
        impl Component for Bench {
            fn body(self) -> impl View {
                custom(Editor { heard: self.heard }).id("code")
            }
        }

        let bench = Bench {
            heard: Rc::new(RefCell::new(Vec::new())),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&bench);
        let result = runtime.layout(
            &bench,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let frame = result.customs.first().expect("the box is placed").frame;
        runtime.pointer_pressed(frame.origin.x + 10.0, frame.origin.y + 10.0);
        runtime.pointer_released(frame.origin.x + 10.0, frame.origin.y + 10.0);

        assert!(
            Edit::ALL
                .into_iter()
                .all(|edit| runtime.menu_answers(Pick::Edit(edit))),
            "a box may take any edit"
        );
        assert!(
            runtime.menu_pick(Pick::Edit(Edit::Undo)),
            "its own undo answered"
        );
        assert!(runtime.menu_pick(Pick::Edit(Edit::Copy)));
        assert_eq!(crate::clipboard::read().as_deref(), Some("fn main() {}"));
        assert!(
            !runtime.menu_pick(Pick::Edit(Edit::Redo)),
            "declined, and no field stands behind it"
        );
        assert_eq!(
            *bench.heard.borrow(),
            [
                Edit::Undo.stroke(),
                Edit::Copy.stroke(),
                Edit::Redo.stroke()
            ],
            "each item arrived as its stroke",
        );
    }

    /// A menu key reaches the app's handler, which says whether the bar took
    /// it; with no handler installed nothing takes it and the platform's own
    /// road runs.
    #[test]
    fn a_menu_key_reaches_the_bar_that_answers_it() {
        use crate::menu::MenuKey;
        use std::cell::RefCell;

        let runtime = Runtime::new();
        assert!(
            !runtime.menu_key(MenuKey::Bar),
            "no bar: the key is the platform's"
        );
        let heard = Rc::new(RefCell::new(Vec::new()));
        runtime.on_menu_key({
            let heard = Rc::clone(&heard);
            move |key| {
                heard.borrow_mut().push(key);
                key != MenuKey::Access('z')
            }
        });
        assert!(runtime.menu_key(MenuKey::Bar));
        assert!(runtime.menu_key(MenuKey::Access('f')));
        assert!(
            !runtime.menu_key(MenuKey::Access('z')),
            "an access key no menu wears is not taken"
        );
        assert_eq!(
            *heard.borrow(),
            [MenuKey::Bar, MenuKey::Access('f'), MenuKey::Access('z')]
        );
    }

    /// A box that BORROWS the keyboard on a beat — a menu over an editor —
    /// hands it back to the field that held it when the box leaves the scene;
    /// a box that TAKES it (`auto_focus`) keeps the old rule, and gives
    /// nothing back.
    #[test]
    fn a_box_that_borrows_the_keyboard_hands_it_home_when_it_goes() {
        use crate::layout::{Proposal, Size};
        use std::cell::Cell;

        struct Keys;
        impl CustomElement for Keys {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
        }

        #[derive(Clone)]
        struct Page {
            name: State<String>,
            open: State<bool>,
            borrows: Rc<Cell<bool>>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let keys = self.open.get().then(|| {
                    let keys = custom(Keys);
                    let keys = if self.borrows.get() {
                        keys.borrow_focus(1)
                    } else {
                        keys.auto_focus(1)
                    };
                    keys.id("menu-keys")
                });
                vstack((
                    text_field("name", self.name.binding())
                        .id("name")
                        .frame_width(200.0),
                    keys,
                ))
            }
        }

        for borrows in [true, false] {
            let page = Page {
                name: State::new(String::new()),
                open: State::new(false),
                borrows: Rc::new(Cell::new(borrows)),
            };
            let runtime = Runtime::new();
            let viewport = Proposal::exact(Size {
                width: 300.0,
                height: 200.0,
            });
            let lay = || {
                runtime.render_stable(&page);
                runtime.layout(&page, viewport)
            };
            let result = lay();
            let (field, rect) = result
                .hits
                .iter()
                .find(|(path, _)| path.contains("name"))
                .cloned()
                .expect("the field");
            runtime.pointer_pressed(rect.origin.x + 4.0, rect.origin.y + 4.0);
            runtime.pointer_released(rect.origin.x + 4.0, rect.origin.y + 4.0);
            assert_eq!(
                runtime.focused().as_deref(),
                Some(field.as_str()),
                "the field holds the keys"
            );

            page.open.set(true);
            lay();
            assert!(
                runtime
                    .focused()
                    .is_some_and(|path| path.contains("menu-keys")),
                "the box took them"
            );

            page.open.set(false);
            lay();
            lay();
            if borrows {
                assert_eq!(
                    runtime.focused().as_deref(),
                    Some(field.as_str()),
                    "borrowed: they went home"
                );
            } else {
                assert_eq!(runtime.focused(), None, "taken: nobody is owed them");
            }
        }
    }

    /// A click on chrome (`.leaves_keyboard()`) moves no keyboard: the field
    /// that held it still holds it, and the button's action still runs. A
    /// plain button beside it takes the keyboard away, as the scene's rule
    /// says.
    #[test]
    fn a_click_on_chrome_leaves_the_keyboard_where_it_was() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Page {
            name: State<String>,
            chrome: State<i32>,
            plain: State<i32>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let (chrome, plain) = (self.chrome, self.plain);
                vstack((
                    text_field("name", self.name.binding())
                        .id("name")
                        .frame_width(200.0),
                    vstack((text("Edit")
                        .frame(60.0, 20.0)
                        .on_click(move || chrome.add(1)),))
                    .leaves_keyboard(),
                    text("Plain")
                        .frame(60.0, 20.0)
                        .on_click(move || plain.add(1)),
                ))
            }
        }

        let page = Page {
            name: State::new(String::new()),
            chrome: State::new(0),
            plain: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&page);
        let result = runtime.layout(
            &page,
            Proposal::exact(Size {
                width: 300.0,
                height: 200.0,
            }),
        );
        let centre = |rect: &crate::layout::Rect| {
            (
                rect.origin.x + rect.size.width / 2.0,
                rect.origin.y + rect.size.height / 2.0,
            )
        };
        let (field, field_rect) = result
            .hits
            .iter()
            .find(|(path, _)| path.contains("name"))
            .cloned()
            .expect("the field");
        let mut targets: Vec<_> = result
            .hits
            .iter()
            .filter(|(path, _)| !path.contains("name"))
            .cloned()
            .collect();
        targets.sort_by(|a, b| a.1.origin.y.total_cmp(&b.1.origin.y));
        let (x, y) = centre(&field_rect);
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);
        assert_eq!(runtime.focused().as_deref(), Some(field.as_str()));

        let (x, y) = centre(&targets[0].1);
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);
        assert_eq!(page.chrome.get(), 1, "the chrome's action ran");
        assert_eq!(
            runtime.focused().as_deref(),
            Some(field.as_str()),
            "and the field kept the keyboard"
        );

        let (x, y) = centre(&targets[1].1);
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);
        assert_eq!(page.plain.get(), 1);
        assert_eq!(
            runtime.focused(),
            None,
            "a plain button takes the keyboard away"
        );
    }

    /// A borrowed keyboard goes back on request, before its borrower leaves:
    /// what a menu's pick does so the editor under it is who the pick acts on.
    #[test]
    fn a_borrowed_keyboard_goes_back_when_asked() {
        use crate::layout::{Proposal, Size};

        struct Keys;
        impl CustomElement for Keys {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
        }

        #[derive(Clone, Copy)]
        struct Page {
            name: State<String>,
            open: State<bool>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let keys = self
                    .open
                    .get()
                    .then(|| custom(Keys).borrow_focus(1).id("menu-keys"));
                vstack((
                    text_field("name", self.name.binding())
                        .id("name")
                        .frame_width(200.0),
                    keys,
                ))
            }
        }

        let page = Page {
            name: State::new(String::new()),
            open: State::new(false),
        };
        let runtime = Runtime::new();
        let lay = || {
            runtime.render_stable(&page);
            runtime.layout(
                &page,
                Proposal::exact(Size {
                    width: 300.0,
                    height: 200.0,
                }),
            )
        };
        let result = lay();
        let (field, rect) = result
            .hits
            .iter()
            .find(|(path, _)| path.contains("name"))
            .cloned()
            .expect("the field");
        runtime.pointer_pressed(rect.origin.x + 4.0, rect.origin.y + 4.0);
        runtime.pointer_released(rect.origin.x + 4.0, rect.origin.y + 4.0);
        assert!(
            !runtime.give_back_keyboard(),
            "nothing borrowed, nothing to give back"
        );

        page.open.set(true);
        lay();
        assert!(
            runtime
                .focused()
                .is_some_and(|path| path.contains("menu-keys"))
        );
        assert!(runtime.give_back_keyboard());
        assert_eq!(
            runtime.focused().as_deref(),
            Some(field.as_str()),
            "the keys are the field's again"
        );
    }

    #[test]
    fn a_skipped_copy_target_still_answers_and_dies_with_its_view() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Holder {
            mounted: State<bool>,
            other: State<i32>,
            table: CopyTable,
        }

        impl Component for Holder {
            fn body(self) -> impl View {
                let _ = self.other.get();
                if self.mounted.get() {
                    Either::First(self.table)
                } else {
                    Either::Second(text("closed"))
                }
            }
        }

        let holder = Holder {
            mounted: State::new(true),
            other: State::new(0),
            table: CopyTable {
                picked: State::new(None),
            },
        };
        let runtime = Runtime::new();
        runtime.render_stable(&holder);
        let viewport = Proposal::exact(Size {
            width: 300.0,
            height: 200.0,
        });
        let result = runtime.layout(&holder, viewport);
        let (table_path, rows) = copy_targets(&result.hits);
        let (x, y) = rows[1];
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);
        assert_eq!(runtime.focused(), Some(table_path));

        // the holder re-runs and the table is SKIPPED: its answer is retained
        holder.other.set(1);
        runtime.render(&holder);
        assert!(
            !runtime.body_runs().iter().any(|run| run == "CopyTable"),
            "the table was skipped"
        );
        assert_eq!(
            runtime.key(EditCommand::Copy).output.as_deref(),
            Some("beta\t2")
        );

        // unmounted, the answer is swept with the entry
        holder.mounted.set(false);
        runtime.render_stable(&holder);
        assert_eq!(
            runtime.key(EditCommand::Copy).output,
            None,
            "an unmounted table does not answer"
        );
    }

    /// A host mounts a TABLE outside the tree: the shape ninety actions
    /// from a shared `const` arrive in. It answers when nothing in the
    /// tree claims the id, and it stands across passes.
    #[test]
    fn a_host_mounts_a_table_outside_the_tree() {
        const LEFT: ActionId = ActionId("test.vim.left");
        const RIGHT: ActionId = ActionId("test.vim.right");

        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                text("a page that claims nothing")
            }
        }

        let runtime = Runtime::new();
        let log = Rc::new(std::cell::RefCell::new(Vec::new()));
        for (id, verb) in [(LEFT, "left"), (RIGHT, "right")] {
            let log = Rc::clone(&log);
            runtime.on_action(id, move || log.borrow_mut().push(verb));
        }
        runtime.render_stable(&Page);

        assert!(runtime.dispatch_action(LEFT));
        assert!(runtime.dispatch_action(RIGHT));
        assert_eq!(*log.borrow(), vec!["left", "right"]);

        // a pass does not sweep it: the host mounted it, not the tree
        runtime.render(&Page);
        assert!(runtime.dispatch_action(LEFT));
        assert_eq!(log.borrow().len(), 3);

        // an id nobody took still answers nobody — the key walks on
        assert!(!runtime.dispatch_action(ActionId("test.vim.nowhere")));

        // and the host takes its own table down
        runtime.clear_action_handlers();
        assert!(!runtime.dispatch_action(LEFT), "the table came down whole");
    }

    /// The host's table is the FLOOR: a mounted view claiming the same
    /// id shadows it, and the floor comes back when that view leaves.
    /// It is the same law the tree keeps among its own.
    #[test]
    fn a_mounted_view_shadows_the_hosts_table() {
        const JUMP: ActionId = ActionId("test.vim.jump");

        #[derive(Clone, Copy)]
        struct Pane {
            focused: State<bool>,
            local: State<i32>,
        }
        impl Component for Pane {
            fn body(self) -> impl View {
                let local = self.local;
                if self.focused.get() {
                    Either::First(text("pane").on_action(JUMP, move || local.add(1)))
                } else {
                    Either::Second(text("pane"))
                }
            }
        }

        let runtime = Runtime::new();
        let pane = Pane {
            focused: State::new(false),
            local: State::new(0),
        };
        let host = Rc::new(std::cell::Cell::new(0));
        {
            let host = Rc::clone(&host);
            runtime.on_action(JUMP, move || host.set(host.get() + 1));
        }
        runtime.render_stable(&pane);

        assert!(runtime.dispatch_action(JUMP));
        assert_eq!((host.get(), pane.local.get()), (1, 0), "the floor answers");

        pane.focused.set(true);
        runtime.render_stable(&pane);
        assert!(runtime.dispatch_action(JUMP));
        assert_eq!(
            (host.get(), pane.local.get()),
            (1, 1),
            "the view shadows it"
        );

        pane.focused.set(false);
        runtime.render_stable(&pane);
        assert!(runtime.dispatch_action(JUMP));
        assert_eq!(
            (host.get(), pane.local.get()),
            (2, 1),
            "and the floor comes back"
        );
    }

    /// Mounting an id twice REPLACES it, the way a rebind does — a
    /// cascade re-installed must not fire the layer it replaced.
    #[test]
    fn mounting_a_host_handler_twice_replaces_it() {
        const VERB: ActionId = ActionId("test.vim.verb");

        #[derive(Clone, Copy)]
        struct Blank;
        impl Component for Blank {
            fn body(self) -> impl View {
                text("blank")
            }
        }

        let runtime = Runtime::new();
        runtime.render_stable(&Blank);
        let log = Rc::new(std::cell::RefCell::new(Vec::new()));
        for layer in ["first", "second"] {
            let log = Rc::clone(&log);
            runtime.on_action(VERB, move || log.borrow_mut().push(layer));
        }
        assert!(runtime.dispatch_action(VERB));
        assert_eq!(*log.borrow(), vec!["second"]);
    }

    /// A field's content can carry runs of another ink — the same
    /// record and the same splitter a `text(…)` uses, so a template
    /// variable stays yellow while the line is being edited.
    #[test]
    fn a_field_tints_runs_of_its_own_content() {
        use crate::layout::{DrawCommand, Proposal, Size};
        const TEMPLATE: Color = Color::hex(0xE5C07B);

        #[derive(Clone, Copy)]
        struct Bar {
            url: State<String>,
        }
        impl Component for Bar {
            fn body(self) -> impl View {
                // "https://{{host}}/v1" — the braces are the run
                let text = self.url.get();
                let start = text.find("{{").unwrap_or(0);
                let end = text.find("}}").map(|at| at + 2).unwrap_or(start);
                text_field("url", self.url.binding()).highlight(vec![(start, end)], TEMPLATE)
            }
        }

        let runtime = Runtime::new();
        let bar = Bar {
            url: State::new("https://{{host}}/v1".to_string()),
        };
        let result = runtime.settled_layout(
            &bar,
            Proposal::exact(Size {
                width: 400.0,
                height: 40.0,
            }),
        );
        let inks: Vec<(Color, String)> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine {
                    content,
                    range,
                    color,
                    ..
                } => Some((*color, content[range.0..range.1].to_string())),
                _ => None,
            })
            .collect();
        assert_eq!(inks.len(), 3, "three runs, not one line: {inks:?}");
        assert_eq!(inks[0].1, "https://");
        assert_eq!(
            inks[1],
            (TEMPLATE, "{{host}}".to_string()),
            "the variable is tinted"
        );
        assert_eq!(inks[2].1, "/v1");
        assert_ne!(inks[0].0, TEMPLATE, "the rest keeps the inherited ink");
    }

    /// The ranges index the CONTENT, so an empty field showing its
    /// placeholder ignores them — otherwise a stale range would tint a
    /// slice of a string it never named.
    #[test]
    fn an_empty_field_ignores_the_runs_of_a_content_it_has_not_got() {
        use crate::layout::{DrawCommand, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Bar {
            url: State<String>,
        }
        impl Component for Bar {
            fn body(self) -> impl View {
                text_field("type a url here", self.url.binding())
                    .highlight(vec![(0, 4)], Color::hex(0xE5C07B))
            }
        }

        let runtime = Runtime::new();
        let bar = Bar {
            url: State::new(String::new()),
        };
        let result = runtime.settled_layout(
            &bar,
            Proposal::exact(Size {
                width: 400.0,
                height: 40.0,
            }),
        );
        let runs = result
            .display
            .iter()
            .filter(|command| matches!(command, DrawCommand::TextLine { .. }))
            .count();
        assert_eq!(runs, 1, "the placeholder is one run in the placeholder ink");
    }

    /// A bare field paints no ground, no edge and no rounding, so what
    /// is behind it is the ground — a grid cell that is editable
    /// without wearing a box the design never had.
    #[test]
    fn a_bare_field_wears_no_chrome_of_its_own() {
        use crate::layout::{Corners, DrawCommand, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Cell {
            value: State<String>,
            bare: bool,
        }
        impl Component for Cell {
            fn body(self) -> impl View {
                let field = text_field("", self.value.binding());
                if self.bare {
                    Either::First(field.bare())
                } else {
                    Either::Second(field)
                }
            }
        }

        let room = Proposal::exact(Size {
            width: 200.0,
            height: 30.0,
        });
        let boxes = |bare: bool| {
            let runtime = Runtime::new();
            let cell = Cell {
                value: State::new("value".to_string()),
                bare,
            };
            let result = runtime.settled_layout(&cell, room);
            let fills = result
                .display
                .iter()
                .filter(|command| matches!(command, DrawCommand::FillRect { .. }))
                .count();
            let strokes = result
                .display
                .iter()
                .filter(|command| matches!(command, DrawCommand::StrokeRect { .. }))
                .count();
            let round = result.display.iter().any(|command| match command {
                DrawCommand::FillRect { corner_radius, .. }
                | DrawCommand::StrokeRect { corner_radius, .. } => *corner_radius != Corners::ZERO,
                _ => false,
            });
            (fills, strokes, round)
        };

        let (themed_fills, themed_strokes, themed_round) = boxes(false);
        assert!(themed_fills >= 1, "the themed field paints its ground");
        assert_eq!(themed_strokes, 1, "and its edge");
        assert!(themed_round, "with the field radius");

        let (bare_fills, bare_strokes, bare_round) = boxes(true);
        assert_eq!(bare_strokes, 0, "a bare field draws no edge");
        assert!(bare_fills < themed_fills, "and no ground of its own");
        // the field is not focused here, so there is no caret — which
        // IS rounded by design, and is not chrome
        assert!(!bare_round, "and no corner of its own is rounded");
    }

    /// A lane that HUGS beside a spacer takes what it needs, not half
    /// the row.
    ///
    /// The waterfall only ever hands surplus DOWNWARD: a child that
    /// takes less than its quota releases the rest. Nothing lets a
    /// child that wants MORE take from a filler that wants nothing in
    /// particular — so a hug and a spacer both answered "I took the
    /// whole quota" on the first round and the loop stopped there, with
    /// the hug pinned at half the row and the other half blank.
    #[test]
    fn a_hugging_lane_beside_a_spacer_takes_what_it_needs() {
        use crate::layout::{Proposal, Size};

        const ROW: f64 = 1000.0;
        const CONTENT: f64 = 720.0;

        #[derive(Clone, Copy)]
        struct Strip {
            lane: State<f64>,
        }
        impl Component for Strip {
            fn body(self) -> impl View {
                let lane = self.lane;
                hstack((
                    scroll(empty().frame(CONTENT, 24.0))
                        .horizontal()
                        .hugging()
                        .on_measure(move |size| lane.set(size.width)),
                    spacer(),
                ))
            }
        }

        let runtime = Runtime::new();
        let strip = Strip {
            lane: State::new(0.0),
        };
        let _ = runtime.settled_layout(
            &strip,
            Proposal::exact(Size {
                width: ROW,
                height: 40.0,
            }),
        );
        assert_eq!(
            strip.lane.get(),
            CONTENT,
            "the hug asked for {CONTENT} of a {ROW} row and the spacer wanted nothing",
        );
    }

    /// A sheet leaves the scene, the way a popover does.
    ///
    /// A native child view — a web page, a video surface — sits ABOVE
    /// everything the scene paints; that is the island contract. A
    /// popover already answers it by construction: it presents its own
    /// slice on its own surface, so it crosses the island. A sheet was
    /// an in-scene pile, so a palette opened over a page rendered
    /// UNDERNEATH the page, and there was nothing an app could write to
    /// get out of the way.
    ///
    /// Now it rides the same machinery: its own slice, its own
    /// placement, and the window presents only what came before it.
    #[test]
    fn a_sheet_leaves_the_scene_like_a_popover_does() {
        use crate::layout::{Proposal, Size};

        const WINDOW: Size = Size {
            width: 800.0,
            height: 600.0,
        };

        #[derive(Clone, Copy)]
        struct Page {
            open: State<bool>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                text("the page under it")
                    .frame(WINDOW.width, WINDOW.height)
                    .sheet(self.open.binding(), |_| {
                        crate::erased::erased(text("the palette").frame(300.0, 200.0))
                    })
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            open: State::new(false),
        };

        let shut = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert!(
            shut.overlays.is_empty(),
            "nothing is presented while it is closed"
        );

        page.open.set(true);
        let open = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert_eq!(open.overlays.len(), 1, "the sheet is presented on its own");

        let sheet = &open.overlays[0];
        assert_eq!(
            sheet.frame.size,
            Size {
                width: 300.0,
                height: 200.0
            }
        );
        assert_eq!(
            (sheet.frame.origin.x, sheet.frame.origin.y),
            (250.0, 200.0),
            "centred in the window, not anchored to anything",
        );
        // the slice is what a shell re-presents; the window draws only
        // what came BEFORE it, which is how the page stays below
        let (start, end) = sheet.display;
        assert!(start < end, "the slice holds the sheet's own commands");
        assert_eq!(end, open.display.len(), "and it is the last thing placed");
    }

    /// Content too wide for its box starts at the LEADING edge. It
    /// never centres its own overflow.
    ///
    /// A centring offset is a share of the LEFTOVER, and when there is
    /// no leftover the share is negative — so a row wider than the dock
    /// lane holding it slid half of itself out the left side, behind
    /// the dock's own border. A reader saw "ttings" where the panel is
    /// titled "Settings": not a clipped end, a missing beginning.
    ///
    /// It is the same defect wrapped text had going up and down, on the
    /// other axis and for any content. A clip cannot rescue it either:
    /// cutting something centred on its overflow shows the middle.
    #[test]
    fn content_too_wide_for_its_box_starts_at_the_leading_edge() {
        use crate::layout::{DrawCommand, Proposal, Size};

        const LANE: f64 = 180.0;

        #[derive(Clone, Copy)]
        struct Dock;
        impl Component for Dock {
            fn body(self) -> impl View {
                // a header row that needs more than the lane has
                vstack(
                    hstack((
                        text("Settings").frame(150.0, 20.0),
                        text("New Thread").frame(150.0, 20.0),
                    ))
                    .frame(LANE, 20.0),
                )
            }
        }

        let runtime = Runtime::new();
        let result = runtime.settled_layout(
            &Dock,
            Proposal::exact(Size {
                width: LANE,
                height: 60.0,
            }),
        );
        let leftmost = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine { origin, .. } => Some(origin.x),
                _ => None,
            })
            .fold(f64::INFINITY, f64::min);
        assert!(
            leftmost >= 0.0,
            "nothing is painted left of the lane; the leftmost glyph sits at {leftmost}",
        );
    }

    /// A label that knows how to ELLIPSIZE yields under pressure, and
    /// never pushes the button beside it off the row.
    ///
    /// The three spellings a composer could reach for all missed: a
    /// `frame_max(∞)` reads as a filler and truncates with room to
    /// spare; a FINITE `frame_max` was not flexible at all, so the row
    /// overflowed and the send button was clipped away; and a hug
    /// yields correctly but cuts the word in half where the product
    /// writes "…". A text that carries a truncation already knows how
    /// to be smaller — it just was not allowed to say so.
    #[test]
    fn a_truncating_label_yields_before_the_button_does() {
        use crate::layout::{DrawCommand, Proposal, Size, Truncation};

        const LABEL: &str = "Default (recommended) — a model name of arbitrary length";
        const SEND: f64 = 80.0;

        #[derive(Clone, Copy)]
        struct Composer {
            label: State<f64>,
            send: State<f64>,
        }
        impl Component for Composer {
            fn body(self) -> impl View {
                let (label, send) = (self.label, self.send);
                hstack((
                    text(LABEL)
                        .truncation_mode(Truncation::End)
                        .on_measure(move |size| label.set(size.width)),
                    spacer(),
                    empty()
                        .frame(SEND, 24.0)
                        .on_measure(move |size| send.set(size.width)),
                ))
            }
        }

        let row = |width: f64| {
            let runtime = Runtime::new();
            let composer = Composer {
                label: State::new(0.0),
                send: State::new(0.0),
            };
            let result = runtime.settled_layout(
                &composer,
                Proposal::exact(Size {
                    width,
                    height: 40.0,
                }),
            );
            let painted = result
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::TextLine { content, range, .. } => {
                        Some(content[range.0..range.1].to_string())
                    }
                    _ => None,
                })
                .unwrap_or_default();
            (composer.label.get(), composer.send.get(), painted)
        };

        // wide: the label takes its natural and the spacer eats the rest
        let (wide_label, wide_send, wide_text) = row(900.0);
        assert_eq!(wide_send, SEND, "the button keeps its size");
        assert!(!wide_text.ends_with('…'), "nothing to cut: {wide_text:?}");

        // narrow: the LABEL gives way, and says so
        let (tight_label, tight_send, tight_text) = row(260.0);
        assert_eq!(tight_send, SEND, "the button is never pushed off the row");
        assert!(
            tight_label < wide_label,
            "the label yielded: {tight_label} < {wide_label}"
        );
        assert!(tight_label + SEND <= 260.0 + 0.5, "the row holds them both");
        assert!(
            tight_text.ends_with('…'),
            "and it says it was cut: {tight_text:?}"
        );
    }

    /// A text taller than its room paints what FITS, inside the box,
    /// and says it was cut.
    ///
    /// A paragraph used to answer the height it wished it had. The
    /// parent centres what it is told, so an answer bigger than the room
    /// leaked half of itself UPWARD — into the sibling above it — and
    /// half below. A clip could not even rescue that: cutting a block
    /// centred on its overflow shows the middle of the text.
    #[test]
    fn a_text_taller_than_its_room_paints_what_fits() {
        use crate::layout::{DrawCommand, Proposal, Size};

        const BOX: f64 = 36.0;

        #[derive(Clone, Copy)]
        struct Card;
        impl Component for Card {
            fn body(self) -> impl View {
                vstack(
                    text(
                        "um dek bastante longo que quebra em varias linhas quando a coluna \
                         e estreita e o cartao nao tem altura para todas elas",
                    )
                    .frame_max(f64::INFINITY, BOX, Alignment::Leading),
                )
                .frame(200.0, BOX)
            }
        }

        let runtime = Runtime::new();
        let result = runtime.settled_layout(
            &Card,
            Proposal::exact(Size {
                width: 200.0,
                height: BOX,
            }),
        );
        let painted: Vec<(f64, String)> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine {
                    origin,
                    content,
                    range,
                    ..
                } => Some((origin.y, content[range.0..range.1].to_string())),
                _ => None,
            })
            .collect();

        assert!(!painted.is_empty(), "the text paints");
        for (y, line) in &painted {
            assert!(
                *y >= 0.0 && *y <= BOX,
                "every line sits inside the box, and {line:?} is at {y}",
            );
        }
        assert!(
            painted.last().is_some_and(|(_, line)| line.ends_with('…')),
            "the last one says there is more: {painted:?}",
        );
    }

    #[test]
    fn a_quiet_settle_rebuilds_after_the_thread_world_is_reset() {
        use std::cell::Cell;

        #[derive(Clone)]
        struct Page {
            runs: Rc<Cell<usize>>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                self.runs.set(self.runs.get() + 1);
                text("a retained page")
            }
        }

        crate::paranoid::force(crate::paranoid::SETTLE);
        let page = Page {
            runs: Rc::new(Cell::new(0)),
        };
        let runtime = Runtime::new();
        runtime.settle(&page);
        let ran = page.runs.get();
        assert!(ran > 0);
        let observer = Runtime::new();
        observer.poll_tasks();
        runtime.settle(&page);
        assert_eq!(
            page.runs.get(),
            ran + 1,
            "a reset world must rebuild the old runtime's root"
        );
        crate::paranoid::release();
    }

    #[test]
    fn paranoid_seen_preserves_the_probes_complete_draw_list() {
        use crate::layout::{Color, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                let rows: Vec<_> = (0..20)
                    .map(|row| text(format!("probe row {row}")).frame_height(24.0))
                    .collect();
                scroll(vstack!(rows)).frame(240.0, 60.0)
            }
        }

        crate::paranoid::force(crate::paranoid::SEEN);
        let size = Size {
            width: 240.0,
            height: 60.0,
        };
        let whole = Runtime::new();
        let shell = Runtime::new();
        shell.drop_unseen();
        let whole = whole.settled_layout(&Page, Proposal::exact(size));
        let shell = shell.settled_layout(&Page, Proposal::exact(size));
        let has_last_row = |list: &crate::layout::DisplayList| {
            list.iter().any(|command| {
                matches!(command,
                crate::layout::DrawCommand::TextLine { content, range, .. }
                    if &content[range.0..range.1] == "probe row 19")
            })
        };
        assert!(
            has_last_row(&whole.display),
            "paranoid checks must retain the probe's offscreen words"
        );
        assert!(
            !has_last_row(&shell.display),
            "the shell still drops unseen draw commands"
        );
        assert!(whole.display.len() > shell.display.len());
        let paint = |list: &crate::layout::DisplayList| {
            crate::raster::rasterize_scaled(list, 240, 60, 1, Color::WHITE)
        };
        assert_eq!(
            paint(&whole.display).pixels(),
            paint(&shell.display).pixels()
        );
        crate::paranoid::release();
    }

    /// What the placement drops is what the clip would have erased: the
    /// SAME pixels, byte for byte.
    ///
    /// The scene is the hard one for a cut — rows with a shadow that
    /// reaches past their box, a border that straddles its edge, a rounded
    /// fill, a line of text that starts inside the window and one that
    /// starts outside it, a sideways region inside the vertical one — at
    /// offsets that leave a row half under each edge, whole points and
    /// fractions of one. One runtime places with the cut and one keeps
    /// every command; both lists go through the same raster, at 1× and 2×.
    #[test]
    fn what_the_placement_drops_is_what_the_clip_would_have_erased() {
        use crate::layout::{Color, Point, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                let rows: Vec<_> = (0..40)
                    .map(|row| {
                        let chips: Vec<_> = (0..12)
                            .map(|chip| {
                                erased(
                                    text(format!("chip {row}.{chip}"))
                                        .padding_length(4.0)
                                        .background_color(Color::rgba(40, 90, 160, 255))
                                        .corner_radius(6.0),
                                )
                            })
                            .collect();
                        erased(
                            vstack!(
                                text(format!("row {row} — a line of text that is wider than the card it sits in"))
                                    .truncation_mode(Truncation::End),
                                scroll(hstack!(chips).spacing(6.0)).horizontal().frame_height(28.0),
                            )
                            .spacing(4.0)
                            .alignment(HorizontalAlignment::Leading)
                            .padding_length(8.0)
                            .background_color(Color::rgba(30, 30, 36, 255))
                            .corner_radius(8.0)
                            .border(Color::rgba(200, 80, 80, 255), 3.0)
                            .shadow(9.0)
                            .id(format!("row-{row}")),
                        )
                    })
                    .collect();
                vstack!(
                    text("a header that does not scroll"),
                    scroll(
                        vstack!(rows)
                            .spacing(10.0)
                            .alignment(HorizontalAlignment::Leading)
                    )
                    .id("rows"),
                )
                .spacing(6.0)
                .alignment(HorizontalAlignment::Leading)
                .padding_length(12.0)
            }
        }

        let size = Size {
            width: 300.0,
            height: 220.0,
        };
        let (cut, whole) = (Runtime::new(), Runtime::new());
        cut.drop_unseen();
        let mut dropped = 0usize;
        for offset in [0.0, 7.0, 33.5, 120.25, 611.0, 100_000.0] {
            let mut lists = Vec::new();
            for runtime in [&cut, &whole] {
                let first = runtime.settled_layout(&Page, Proposal::exact(size));
                let region = first
                    .scrolls
                    .iter()
                    .find(|region| region.path.ends_with("[rows]"))
                    .expect("the rows scroll")
                    .path
                    .clone();
                runtime.set_scroll_offset(&region, Point { x: 0.0, y: offset });
                lists.push(runtime.settled_layout(&Page, Proposal::exact(size)).display);
            }
            assert!(
                lists[0].len() < lists[1].len(),
                "offset {offset}: the cut dropped nothing"
            );
            dropped += lists[1].len() - lists[0].len();
            for scale in [1usize, 2] {
                let (width, height) = (size.width as usize * scale, size.height as usize * scale);
                let ground = Color::rgba(12, 12, 14, 255);
                let seen = crate::raster::rasterize_scaled(&lists[0], width, height, scale, ground);
                let all = crate::raster::rasterize_scaled(&lists[1], width, height, scale, ground);
                assert!(
                    seen.pixels() == all.pixels(),
                    "offset {offset} at {scale}×: the cut changed a pixel ({} commands against {})",
                    lists[0].len(),
                    lists[1].len(),
                );
            }
        }
        assert!(
            dropped > 1000,
            "forty rows behind two hundred points of glass: {dropped} dropped"
        );
    }

    /// A row that is only paint is left UNPLACED while it sits far off the
    /// glass — and everything a placement owes is still paid.
    ///
    /// Three hundred rows behind two hundred points of glass. The far ones
    /// are not walked; their frames are still in the table, so a scroll-to
    /// finds row 250 and the wheel brings it. One row holds an app's box, and
    /// an app may read its own `paint` as "this frame happened": that row is
    /// placed on every frame however far away it sits, because a row with
    /// more than paint in it is not quiet.
    #[test]
    fn a_quiet_row_far_off_the_glass_is_left_unplaced() {
        use crate::layout::{Proposal, Size};
        use std::cell::Cell;
        use std::rc::Rc;

        #[derive(Clone, Copy)]
        struct Row(usize);
        impl Component for Row {
            fn body(self) -> impl View {
                hstack!(
                    rectangle().frame(8.0, 8.0),
                    text(format!("row {}", self.0)),
                    spacer()
                )
                .on_click(|| {})
                .tooltip(format!("row {}", self.0))
            }
        }

        #[derive(Clone)]
        struct Page {
            target: State<String>,
            painted: Rc<Cell<usize>>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let painted = Rc::clone(&self.painted);
                list(
                    (0..300usize).collect(),
                    |row| format!("row-{row}"),
                    move |row| {
                        if *row == 280 {
                            let painted = Rc::clone(&painted);
                            erased(
                                canvas(move |_, _| painted.set(painted.get() + 1))
                                    .frame(40.0, 16.0),
                            )
                        } else {
                            erased(Row(*row))
                        }
                    },
                )
                .scroll_target(self.target.get())
            }
        }

        let page = Page {
            target: State::new("row-0".to_string()),
            painted: Rc::new(Cell::new(0)),
        };
        let runtime = Runtime::new();
        runtime.drop_unseen();
        let size = Proposal::exact(Size {
            width: 240.0,
            height: 200.0,
        });
        let _ = runtime.settled_layout(&page, size);
        let _ = crate::stats::take();
        let before = page.painted.get();
        let result = runtime.settled_layout(&page, size);
        let stats = crate::stats::take();
        if !crate::paranoid::on(crate::paranoid::SEEN) {
            // (the paranoid check places every scene a second time, whole)
            assert!(
                stats.children_unplaced > 250,
                "{} rows left unplaced",
                stats.children_unplaced
            );
            assert_eq!(
                page.painted.get(),
                before + 1,
                "the app's box, far off the glass, was painted"
            );
        }
        // a row far away still says where it is…
        let far = result
            .frames
            .find("[row-250]")
            .expect("row 250 has a frame");
        assert!(far.origin.y > 3000.0, "{far:?}");
        // …so a scroll-to finds it, and the wheel's region brings it
        page.target.set("row-250".to_string());
        let revealed = runtime.settled_layout(&page, size);
        let shown = revealed
            .frames
            .find("[row-250]")
            .expect("row 250 has a frame");
        assert!(
            shown.origin.y >= 0.0 && shown.origin.y + shown.size.height <= 200.0,
            "row 250 was not revealed: {shown:?}"
        );
        let words: Vec<&str> = revealed
            .display
            .iter()
            .filter_map(|command| match command {
                crate::layout::DrawCommand::TextLine { content, .. } => Some(&**content),
                _ => None,
            })
            .collect();
        assert!(words.contains(&"row 250"), "{words:?}");
        assert!(
            !words.contains(&"row 0"),
            "a row above the window was drawn"
        );
    }

    /// Proposed no height, a paragraph still answers every line.
    ///
    /// That is not a small room — it is the question not asked, and it is
    /// exactly what a scrolling region asks, which is how a column of
    /// text keeps growing past the window.
    #[test]
    fn a_text_asked_for_no_height_keeps_every_line() {
        use crate::layout::{DrawCommand, Proposal, Size};

        const BODY: &str = "um dek bastante longo que quebra em varias linhas quando a coluna \
                            e estreita e o cartao nao tem altura para todas elas";

        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                scroll(text(BODY).frame_max(f64::INFINITY, f64::INFINITY, Alignment::Leading))
            }
        }

        let runtime = Runtime::new();
        // as a shell mounts it: the list holds what the glass can show
        runtime.drop_unseen();
        let result = runtime.settled_layout(
            &Page,
            Proposal::exact(Size {
                width: 200.0,
                height: 36.0,
            }),
        );
        // the paragraph is there to scroll through: the region's extent is
        // every line of it. The LIST holds the lines its window shows and
        // no more — what no pixel can show is not drawn
        let extent = result.scrolls[0].content.height;
        assert!(
            extent >= 6.0 * 16.0,
            "the whole paragraph is there to scroll through, got {extent}"
        );
        let lines = |result: &crate::layout::LayoutResult| {
            result
                .display
                .iter()
                .filter(|command| matches!(command, DrawCommand::TextLine { .. }))
                .count()
        };
        let shown = lines(&result);
        assert!(
            (1..6).contains(&shown),
            "a window of 36 points shows a few lines, got {shown}"
        );
        // …and the lines further down are drawn when the wheel brings them
        assert!(runtime.wheel(100.0, 18.0, 0.0, -48.0));
        let scrolled = runtime.settled_layout(
            &Page,
            Proposal::exact(Size {
                width: 200.0,
                height: 36.0,
            }),
        );
        let first = |result: &crate::layout::LayoutResult| {
            result.display.iter().find_map(|command| match command {
                DrawCommand::TextLine { content, range, .. } => {
                    Some(content[range.0..range.1].to_string())
                }
                _ => None,
            })
        };
        assert_ne!(
            first(&result),
            first(&scrolled),
            "the wheel showed other lines"
        );
    }

    /// The same row, too NARROW for the content. The hug still takes
    /// the room instead of half of it.
    ///
    /// This is the regime the first pass missed. It classified a child
    /// by what it did with the whole budget — and a hug whose content
    /// is BIGGER than the budget clamps at the budget, which reads
    /// exactly like swallowing it. The trap the fix was written against,
    /// one storey up.
    #[test]
    fn a_hugging_lane_takes_a_narrow_row_whole() {
        use crate::layout::{Proposal, Size};

        const ROW: f64 = 300.0;
        const SPACING: f64 = 16.0;

        #[derive(Clone, Copy)]
        struct Strip {
            lane: State<f64>,
        }
        impl Component for Strip {
            fn body(self) -> impl View {
                let lane = self.lane;
                hstack((
                    scroll(empty().frame(720.0, 24.0))
                        .horizontal()
                        .hugging()
                        .on_measure(move |size| lane.set(size.width)),
                    spacer(),
                ))
                .spacing(SPACING)
            }
        }

        let runtime = Runtime::new();
        let strip = Strip {
            lane: State::new(0.0),
        };
        let _ = runtime.settled_layout(
            &strip,
            Proposal::exact(Size {
                width: ROW,
                height: 40.0,
            }),
        );
        assert_eq!(
            strip.lane.get(),
            ROW - SPACING,
            "content past the room takes the room; the spacer wanted nothing",
        );
    }

    /// A child that says it FILLS is not served an ideal it never had.
    ///
    /// The discriminator is whether an appetite has a ceiling, and the
    /// natural size alone cannot say: a `.frame_max(∞)` around narrow
    /// text has a natural, and still wants everything. Reading the
    /// natural as an ideal would pin it at its content and hand the row
    /// to the spacer beside it.
    #[test]
    fn a_filler_with_a_natural_size_is_still_a_filler() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Strip {
            lane: State<f64>,
        }
        impl Component for Strip {
            fn body(self) -> impl View {
                let lane = self.lane;
                hstack((
                    empty()
                        .frame(120.0, 24.0)
                        .frame_max(f64::INFINITY, 24.0, Alignment::Center)
                        .on_measure(move |size| lane.set(size.width)),
                    spacer(),
                ))
            }
        }

        let runtime = Runtime::new();
        let strip = Strip {
            lane: State::new(0.0),
        };
        let _ = runtime.settled_layout(
            &strip,
            Proposal::exact(Size {
                width: 1000.0,
                height: 40.0,
            }),
        );
        assert_eq!(
            strip.lane.get(),
            500.0,
            "two children that both want everything share it, as they always did",
        );
    }

    /// Two lanes that both want more than half still split it evenly.
    ///
    /// The tier only moves surplus that EXISTS. When every ideal cannot
    /// fit, the children are in genuine contention and the quota is the
    /// fair answer — the same one this stack has always given.
    #[test]
    fn two_hugging_lanes_that_do_not_fit_still_share_the_row() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Strip {
            left: State<f64>,
            right: State<f64>,
        }
        impl Component for Strip {
            fn body(self) -> impl View {
                let (left, right) = (self.left, self.right);
                let lane = |width: f64| scroll(empty().frame(width, 24.0)).horizontal().hugging();
                hstack((
                    lane(700.0).on_measure(move |size| left.set(size.width)),
                    lane(900.0).on_measure(move |size| right.set(size.width)),
                ))
            }
        }

        let runtime = Runtime::new();
        let strip = Strip {
            left: State::new(0.0),
            right: State::new(0.0),
        };
        let _ = runtime.settled_layout(
            &strip,
            Proposal::exact(Size {
                width: 1000.0,
                height: 40.0,
            }),
        );
        assert_eq!(
            (strip.left.get(), strip.right.get()),
            (500.0, 500.0),
            "1600 of ideal into a 1000 row is contention, and the quota is fair",
        );
    }

    /// The size a view resolved to reaches the app, and reaches it in
    /// the SAME frame — a body that turns the measurement into a frame
    /// runs before anything is painted.
    #[test]
    fn a_view_reports_the_size_it_resolved_to() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Page {
            lines: State<usize>,
            measured: State<Size>,
            reports: State<usize>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let measured = self.measured;
                let reports = self.reports;
                vstack(for_each(
                    (0..self.lines.get()).collect::<Vec<usize>>(),
                    |line| line.to_string(),
                    |line| text(format!("line {line}")).frame(200.0, 20.0),
                ))
                .on_measure(move |size| {
                    measured.set(size);
                    reports.set(reports.get() + 1);
                })
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            lines: State::new(3),
            measured: State::new(Size::default()),
            reports: State::new(0),
        };
        let room = Proposal::exact(Size {
            width: 400.0,
            height: 400.0,
        });

        let _ = runtime.settled_layout(&page, room);
        assert_eq!(page.measured.get().height, 60.0, "three lines of twenty");
        assert_eq!(page.reports.get(), 1);

        // a view at REST says nothing: a probe that fired every frame
        // would dirty the world forever
        let _ = runtime.settled_layout(&page, room);
        assert_eq!(
            page.reports.get(),
            1,
            "a size that did not change is not news"
        );

        // and a size that changes reports the new one, once
        page.lines.set(5);
        let _ = runtime.settled_layout(&page, room);
        assert_eq!(page.measured.get().height, 100.0);
        assert_eq!(page.reports.get(), 2);
    }

    /// The reaction lands in the same frame as the report: a body that
    /// turns a measured height into a FRAME shows the right size on the
    /// first paint, never a wrong one corrected on the next.
    #[test]
    fn a_body_that_reacts_to_a_measure_runs_before_the_paint() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Card {
            natural: State<f64>,
        }
        impl Component for Card {
            fn body(self) -> impl View {
                let natural = self.natural;
                // the document measures freely; the card caps it
                let document = vstack(for_each(
                    (0..9).collect::<Vec<usize>>(),
                    |line| line.to_string(),
                    |line| text(format!("line {line}")).frame(200.0, 20.0),
                ))
                .on_measure(move |size| natural.set(size.height));
                let capped = self.natural.get().min(120.0);
                vstack(document).frame(200.0, if capped > 0.0 { capped } else { 400.0 })
            }
        }

        let runtime = Runtime::new();
        let card = Card {
            natural: State::new(0.0),
        };
        let result = runtime.settled_layout(
            &card,
            Proposal::exact(Size {
                width: 400.0,
                height: 400.0,
            }),
        );
        assert_eq!(
            card.natural.get(),
            180.0,
            "nine lines of twenty, unrestricted"
        );
        // the FRAME this pass produced already carries the cap — the
        // 400 the first pass used never reaches a pixel
        let root = result.frames.get("Card").expect("the card is placed");
        assert_eq!(root.size.height, 120.0, "capped, in the same frame");
    }

    /// Two probes in one body are two addresses. They sit at different
    /// positions, and a position is what the identity is made of — but
    /// the segment is fixed, so this is the collision worth pinning.
    #[test]
    fn two_probes_in_one_body_do_not_share_an_address() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Page {
            top: State<f64>,
            bottom: State<f64>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let (top, bottom) = (self.top, self.bottom);
                vstack((
                    text("a")
                        .frame(100.0, 30.0)
                        .on_measure(move |s| top.set(s.height)),
                    text("b")
                        .frame(100.0, 70.0)
                        .on_measure(move |s| bottom.set(s.height)),
                ))
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            top: State::new(0.0),
            bottom: State::new(0.0),
        };
        let _ = runtime.settled_layout(
            &page,
            Proposal::exact(Size {
                width: 400.0,
                height: 400.0,
            }),
        );
        assert_eq!((page.top.get(), page.bottom.get()), (30.0, 70.0));
    }

    /// A webview is a box the scene keeps a hole for: the runtime
    /// hands the shell its box and its url, and the display list gets
    /// no command for it — the platform's own engine draws there.
    #[test]
    fn a_webview_is_a_box_the_shell_mounts_by() {
        use crate::host::{HostSpec, webview};
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                hstack((
                    text("side").frame(100.0, 300.0),
                    webview("https://example.test/docs"),
                ))
            }
        }

        let runtime = Runtime::new();
        let _ = runtime.settled_layout(
            &Page,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let hosts = runtime.hosts();
        assert_eq!(hosts.len(), 1);
        let HostSpec::Webview { url, .. } = &hosts[0].spec else {
            panic!("a webview rides in the spec: {:?}", hosts[0].spec)
        };
        assert_eq!(&**url, "https://example.test/docs");
        // the page takes the leftover beside the rigid column
        assert_eq!(hosts[0].frame.origin.x, 100.0);
        assert_eq!(hosts[0].frame.size.width, 300.0);
    }

    /// Inside a scroll region the host's window is what the clip lets
    /// through — the shell clips the platform view by it, so a page
    /// taller than the region shows the region's worth and nothing
    /// escapes it.
    #[test]
    fn a_webview_inside_a_scroll_learns_its_window() {
        use crate::host::webview;
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                scroll(webview("https://example.test/").frame(200.0, 400.0)).frame(200.0, 150.0)
            }
        }

        let runtime = Runtime::new();
        let _ = runtime.settled_layout(
            &Page,
            Proposal::exact(Size {
                width: 200.0,
                height: 150.0,
            }),
        );
        let hosts = runtime.hosts();
        assert_eq!(hosts.len(), 1);
        assert_eq!(
            hosts[0].frame.size.height, 400.0,
            "the box keeps its declared height"
        );
        assert_eq!(
            hosts[0].visible.size.height, 150.0,
            "the window is the region's worth"
        );
        assert_eq!(hosts[0].visible.origin.y, 0.0);
    }

    /// A video host is placed by the same walk as a webview: the same
    /// box, the same window the clip lets through, the same region and
    /// the same mark in the display list — and no command of its own,
    /// the browser draws there. The spec carries what the builder said.
    #[test]
    fn a_video_host_places_and_marks_like_a_webview() {
        use crate::host::{HostSpec, MediaHandle, video, webview};
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Call;
        impl Component for Call {
            fn body(self) -> impl View {
                vstack!(
                    text("in a call").frame(300.0, 40.0),
                    scroll(
                        video(MediaHandle(3))
                            .mirrored()
                            .aspect_ratio(motor::views::ContentMode::Fit)
                            .corner_radius(12.0)
                            .frame(300.0, 400.0)
                    )
                    .frame(300.0, 150.0)
                )
            }
        }
        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                vstack!(
                    text("in a call").frame(300.0, 40.0),
                    scroll(webview("https://example.test/").frame(300.0, 400.0))
                        .frame(300.0, 150.0)
                )
            }
        }

        let window = Proposal::exact(Size {
            width: 300.0,
            height: 190.0,
        });
        let runtime = Runtime::new();
        let result = runtime.settled_layout(&Call, window);
        let hosts = runtime.hosts();
        assert_eq!(hosts.len(), 1);
        let feed = &hosts[0];
        let HostSpec::Video {
            stream,
            mirrored,
            cover,
            corner_radius,
        } = &feed.spec
        else {
            panic!("a video rides in the spec: {:?}", feed.spec)
        };
        assert_eq!(
            *stream,
            MediaHandle(3),
            "the handle rides as the page minted it"
        );
        assert!(*mirrored, "the selfie rides");
        assert!(!*cover, "Fit is `contain`");
        assert_eq!(*corner_radius, 12.0);
        assert_eq!(
            feed.frame.size.height, 400.0,
            "the box keeps its declared height"
        );
        assert_eq!(
            feed.visible.size.height, 150.0,
            "the window is the region's worth"
        );
        assert!(feed.region.is_some(), "the region it scrolls in is named");
        assert!(
            feed.mark > 0,
            "the label painted before it stands under the mark"
        );
        assert!(feed.mark <= result.display.len());

        // the webview twin in the same scene places identically
        let twin = Runtime::new();
        let _ = twin.settled_layout(&Page, window);
        let page = &twin.hosts()[0];
        assert_eq!(
            (feed.frame, feed.visible, feed.region.is_some(), feed.mark),
            (page.frame, page.visible, page.region.is_some(), page.mark),
            "the walk places a video exactly where it places a webview"
        );
        assert_eq!(
            video(MediaHandle(1)),
            video(MediaHandle(1)),
            "the builder is a value"
        );
    }

    /// A shell that owns its page pixels routes the hand itself: the
    /// host under a point answers by name, a target beside it is not a
    /// page, the clip cuts what the box reaches, and a sheet over the
    /// page puts it out of reach.
    #[test]
    fn the_host_under_a_point_answers_unless_the_floor_or_a_target_covers_it() {
        use crate::host::webview;
        use crate::layout::{Proposal, Size};

        const WINDOW: Size = Size {
            width: 400.0,
            height: 300.0,
        };

        #[derive(Clone, Copy)]
        struct Page {
            open: State<bool>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                hstack((
                    button(text("act"), || {}).frame(100.0, 300.0),
                    scroll(webview("https://example.test/").frame(300.0, 600.0))
                        .frame(300.0, 150.0),
                ))
                .sheet(self.open.binding(), |_| {
                    crate::erased::erased(text("the palette").frame(200.0, 100.0))
                })
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            open: State::new(false),
        };
        let _ = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        let path = runtime.hosts()[0].path.clone();
        // the region is 150 tall, centred in the 300 of the window:
        // rows 75 to 225 are the page's window, the box below is cut
        assert_eq!(
            runtime.host_at(200.0, 100.0).as_deref(),
            Some(path.as_str())
        );
        assert_eq!(
            runtime.host_at(50.0, 100.0),
            None,
            "the button beside it is not a page"
        );
        assert_eq!(
            runtime.host_at(200.0, 250.0),
            None,
            "the region's window ends at 225"
        );

        page.open.set(true);
        let _ = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert_eq!(
            runtime.host_at(200.0, 100.0),
            None,
            "under a sheet the page is out of reach"
        );
    }

    /// The scene interleaves with the island: what paints AFTER the
    /// host is a segment the shell composites above it — and a scene
    /// with nothing after its hosts answers nothing, which is the
    /// price everyone else pays.
    #[test]
    fn what_paints_after_a_host_is_a_segment_above_it() {
        use crate::host::webview;
        use crate::layout::{Color, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Layered;
        impl Component for Layered {
            fn body(self) -> impl View {
                zstack!(
                    webview("https://example.test/"),
                    text("saving…").padding_length(8.0).background_color(Color {
                        r: 30,
                        g: 30,
                        b: 30,
                        a: 255
                    })
                )
            }
        }

        let runtime = Runtime::new();
        let result = runtime.settled_layout(
            &Layered,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let segments = runtime.host_segments(result.display.len());
        assert_eq!(segments.len(), 1, "one host, one tail: {segments:?}");
        let (path, (start, end)) = segments[0].clone();
        assert_eq!(
            path,
            runtime.hosts()[0].path,
            "the segment names the host it covers"
        );
        assert!(end > start, "the toast's commands live in the tail");
        assert_eq!(
            end,
            result.display.len(),
            "the tail runs to the end of the scene"
        );

        #[derive(Clone, Copy)]
        struct Plain;
        impl Component for Plain {
            fn body(self) -> impl View {
                hstack!(text("side"), webview("https://example.test/"))
            }
        }
        let runtime = Runtime::new();
        let result = runtime.settled_layout(
            &Plain,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        assert!(
            runtime.host_segments(result.display.len()).is_empty(),
            "nothing painted after the host — nothing to lift, nothing to pay"
        );
    }

    /// A webview under a SKIPPED body still places: the retained tree
    /// keeps the node, so the shell keeps the box — a page must not
    /// unmount because a body above it went quiet.
    #[test]
    fn a_webview_under_a_skipped_body_still_places() {
        use crate::host::webview;
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Pane;
        impl Component for Pane {
            fn body(self) -> impl View {
                webview("https://example.test/")
            }
        }

        #[derive(Clone, Copy)]
        struct Outer {
            room: State<f64>,
        }
        impl Component for Outer {
            fn body(self) -> impl View {
                vstack(Pane).frame(self.room.get(), 300.0)
            }
        }

        let runtime = Runtime::new();
        let page = Outer {
            room: State::new(300.0),
        };
        let proposal = Proposal::exact(Size {
            width: 400.0,
            height: 300.0,
        });
        let _ = runtime.settled_layout(&page, proposal);
        assert_eq!(runtime.hosts()[0].frame.size.width, 300.0);

        // the outer re-runs and hands down a different width; the
        // pane's body is skipped, and the host still places, resized
        page.room.set(180.0);
        let _ = runtime.settled_layout(&page, proposal);
        let runs = runtime.body_runs();
        assert!(
            !runs.iter().any(|path| path.ends_with("Pane")),
            "the pane body was skipped, which is the case under test: {runs:?}"
        );
        let hosts = runtime.hosts();
        assert_eq!(hosts.len(), 1, "the retained tree keeps the box");
        assert_eq!(hosts[0].frame.size.width, 180.0);
    }

    /// The page's reports reach the app through retained writers, by
    /// the path the shell reads off the placement — and they keep
    /// reaching it after the body is skipped, like every writer.
    #[test]
    fn a_page_report_reaches_the_retained_writers() {
        use crate::host::{HostSpec, webview};
        use crate::layout::{Proposal, Size};

        #[derive(Clone)]
        struct Page {
            landed: State<String>,
            heard: State<String>,
            spoke: State<String>,
            fetched: State<String>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let (landed, heard) = (self.landed, self.heard);
                let (spoke, fetched) = (self.spoke, self.fetched);
                webview("https://example.test/")
                    .user_script("window.early = true")
                    .full_motion()
                    .on_navigate(move |url| landed.set(url.to_string()))
                    .on_message(move |body| heard.set(body.to_string()))
                    .on_console(move |line| spoke.set(line.to_string()))
                    .on_request(move |line| fetched.set(line.to_string()))
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            landed: State::new(String::new()),
            heard: State::new(String::new()),
            spoke: State::new(String::new()),
            fetched: State::new(String::new()),
        };
        let _ = runtime.settled_layout(
            &page,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let hosts = runtime.hosts();
        let path = hosts[0].path.clone();
        let HostSpec::Webview {
            scripts,
            console,
            requests,
            full_motion,
            ..
        } = &hosts[0].spec
        else {
            panic!("a webview rides in the spec: {:?}", hosts[0].spec)
        };
        assert_eq!(scripts.len(), 1, "the user script rides in the spec");
        assert!(
            *console && *requests,
            "the declared hooks ride in the spec — the shell only injects what is watched"
        );
        assert!(*full_motion, "the visitor's motion rides in the spec");

        assert!(runtime.webview_navigated(&path, "https://example.test/docs"));
        assert_eq!(page.landed.get(), "https://example.test/docs");
        assert!(runtime.webview_posted(&path, "loaded"));
        assert_eq!(page.heard.get(), "loaded");
        assert!(runtime.webview_console(&path, "warn: low"));
        assert_eq!(page.spoke.get(), "warn: low");
        assert!(runtime.webview_requested(&path, "GET https://example.test/api 200"));
        assert_eq!(page.fetched.get(), "GET https://example.test/api 200");
        assert!(
            !runtime.webview_navigated("nobody/here", "x"),
            "no writer, no lie"
        );
    }

    /// An editable document rides its asks in the spec, its reports
    /// reach the retained writers, and the handle's editor doors queue
    /// as the ops the shell spends — the allowlist's script, and the
    /// raw eval the html comes back through.
    #[test]
    fn an_editable_document_reports_and_is_commanded() {
        use crate::host::{
            ColorScheme, EditorAction, EditorCommand, HostSpec, NetworkPolicy, WebviewHandle,
            WebviewOp, webview_html,
        };
        use crate::layout::{Proposal, Size};

        #[derive(Clone)]
        struct Composer {
            handle: WebviewHandle,
            body: State<String>,
            pasted: State<String>,
        }
        impl Component for Composer {
            fn body(self) -> impl View {
                let (body, pasted) = (self.body, self.pasted);
                webview_html("<p>dear</p>", "", NetworkPolicy::Deny)
                    .editable()
                    .focus_on_appear()
                    .color_scheme(ColorScheme::Dark)
                    .on_html_change(move |html| body.set(html.to_string()))
                    .on_paste(move |html, text| pasted.set(format!("{html}|{text}")))
                    .handle(&self.handle)
            }
        }

        let runtime = Runtime::new();
        let composer = Composer {
            handle: WebviewHandle::new(),
            body: State::new(String::new()),
            pasted: State::new(String::new()),
        };
        let _ = runtime.settled_layout(
            &composer,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let hosts = runtime.hosts();
        let path = hosts[0].path.clone();
        let HostSpec::Webview { url, document, .. } = &hosts[0].spec else {
            panic!("a webview rides in the spec: {:?}", hosts[0].spec)
        };
        assert_eq!(
            &**url, "about:blank",
            "a document never carries a url to fetch"
        );
        let document = document.as_ref().expect("the document rides");
        assert!(document.editable && document.paste && document.focus);
        assert_eq!(document.scheme, Some(ColorScheme::Dark));
        assert!(document.sealed().contains("color-scheme:dark"));

        assert!(runtime.webview_changed(&path, "<p>dear reader</p>"));
        assert_eq!(composer.body.get(), "<p>dear reader</p>");
        assert!(runtime.webview_pasted(&path, "<b>x</b>", "x"));
        assert_eq!(composer.pasted.get(), "<b>x</b>|x");
        assert!(
            !runtime.webview_changed("nobody/here", "x"),
            "no writer, no lie"
        );

        composer.handle.exec(EditorCommand::Bold);
        composer.handle.exec_link("https://a.test/");
        composer.handle.get_html(|_| {});
        let ops = runtime.webview_commands();
        assert_eq!(ops.len(), 3);
        assert!(matches!(
            &ops[0],
            WebviewOp::Edit { path: at, action: EditorAction::Exec(EditorCommand::Bold) }
                if *at == path
        ));
        assert!(matches!(
            &ops[1],
            WebviewOp::Edit { action: EditorAction::Link(url), .. } if &**url == "https://a.test/"
        ));
        assert!(matches!(
            &ops[2],
            WebviewOp::Eval { raw: true, js, .. } if &**js == "document.body.innerHTML"
        ));
    }

    #[test]
    fn a_hugged_field_wears_its_own_height_inside_the_row() {
        use crate::layout::{Proposal, Size};

        // the 22-cap lesson: a finite `frame_max` caps the FRAME but
        // places the child at its own size, so a field whose face
        // measures taller pokes out the bottom of its row — a
        // platform-dependent overlap, because the face is the one
        // input layout takes from the machine. The hug cannot
        // overflow: the content's answer IS the frame.
        #[derive(Clone)]
        struct Page {
            url: State<String>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                hstack!(text_field("where to", self.url.binding()).hug_height())
                    .alignment(VerticalAlignment::Center)
                    .frame_height(30.0)
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            url: State::new(String::new()),
        };
        let result = runtime.settled_layout(
            &page,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let field = &result.fields[0];
        assert!(field.frame.size.height > 0.0, "the field has a box");
        let bottom = field.frame.origin.y + field.frame.size.height;
        assert!(
            bottom <= 30.0 + 1e-6,
            "the field ends inside its 30pt row on EVERY face: bottom {bottom}"
        );
    }

    /// A handle's commands drain addressed to the bound page, an eval
    /// gets a token, and the answer finds its way back to the app's
    /// own callback — the whole imperative loop, headless.
    #[test]
    fn an_eval_answer_finds_its_way_back_by_token() {
        use crate::host::{WebviewHandle, WebviewOp, webview};
        use crate::layout::{Proposal, Size};

        #[derive(Clone)]
        struct Page {
            handle: WebviewHandle,
            title: State<String>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                webview("https://example.test/").handle(&self.handle)
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            handle: WebviewHandle::new(),
            title: State::new(String::new()),
        };
        let _ = runtime.settled_layout(
            &page,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let path = runtime.hosts()[0].path.clone();

        page.handle.navigate("https://example.test/next");
        let title = page.title;
        page.handle.eval("document.title", move |result| {
            title.set(result.unwrap_or_else(|error| format!("thrown: {error}")));
        });

        let ops = runtime.webview_commands();
        assert_eq!(ops.len(), 2, "both commands drain, in order");
        assert!(matches!(&ops[0], WebviewOp::Navigate { path: at, url }
                if *at == path && &**url == "https://example.test/next"));
        let WebviewOp::Eval {
            path: at,
            token,
            js,
            raw: false,
        } = &ops[1]
        else {
            panic!("the second op is the eval");
        };
        assert_eq!(*at, path);
        assert_eq!(&**js, "document.title");

        // a second drain finds the queue spent
        assert!(runtime.webview_commands().is_empty());

        assert!(runtime.webview_eval_done(*token, Ok("\"a page\"".into())));
        assert_eq!(page.title.get(), "\"a page\"");
        // the token was spent with the answer
        assert!(!runtime.webview_eval_done(*token, Ok("again".into())));

        // the snapshot walks the same road, with its own ledger
        use crate::host::WebviewSnapshot;
        let seen = State::new(0_usize);
        page.handle.snapshot(move |result| {
            seen.set(result.map(|shot| shot.rgba.len()).unwrap_or(0));
        });
        let ops = runtime.webview_commands();
        let WebviewOp::Snapshot { token, .. } = &ops[0] else {
            panic!("the snapshot drains as its own op");
        };
        assert!(runtime.webview_snapshot_done(
            *token,
            Ok(WebviewSnapshot {
                width: 2,
                height: 1,
                rgba: vec![0; 8]
            }),
        ));
        assert_eq!(seen.get(), 8, "the pixels reached the app's own callback");
    }

    /// Every load answers in exactly ONE of the pair. The commit door
    /// is the happy one; the refusal door carries two words — where
    /// the load was going, and why it never arrived — because an app
    /// that only hears commits waits for ever on a dead host.
    #[test]
    fn a_refused_load_answers_where_the_commit_would_have() {
        use crate::host::webview;
        use crate::layout::{Proposal, Size};

        #[derive(Clone)]
        struct Page {
            landed: State<String>,
            refused: State<String>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let (landed, refused) = (self.landed, self.refused);
                webview("https://example.test/")
                    .on_navigate(move |url| landed.set(url.to_string()))
                    .on_navigate_failed(move |url, why| refused.set(format!("{url}: {why}")))
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            landed: State::new(String::new()),
            refused: State::new(String::new()),
        };
        let _ = runtime.settled_layout(
            &page,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let path = runtime.hosts()[0].path.clone();

        assert!(runtime.webview_navigate_failed(
            &path,
            "https://gone.test/",
            "the host was not found"
        ));
        assert_eq!(
            page.refused.get(),
            "https://gone.test/: the host was not found"
        );
        assert!(page.landed.get().is_empty(), "a refusal is not a commit");
        assert!(
            !runtime.webview_navigate_failed("nobody/here", "x", "y"),
            "no writer, no lie"
        );

        // and the failure hook ALONE is enough to register the page:
        // an app may watch only for what goes wrong
        #[derive(Clone)]
        struct Watcher {
            refused: State<String>,
        }
        impl Component for Watcher {
            fn body(self) -> impl View {
                let refused = self.refused;
                webview("https://example.test/")
                    .on_navigate_failed(move |_, why| refused.set(why.to_string()))
            }
        }
        let runtime = Runtime::new();
        let watcher = Watcher {
            refused: State::new(String::new()),
        };
        let _ = runtime.settled_layout(
            &watcher,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let path = runtime.hosts()[0].path.clone();
        assert!(runtime.webview_navigate_failed(&path, "https://gone.test/", "no route"));
        assert_eq!(watcher.refused.get(), "no route");
    }

    /// The hand the app lends the page. Every word of the vocabulary
    /// drains addressed to the bound page, in the order it was
    /// queued, and NONE of them parks an answer: a hand gets no
    /// receipt.
    #[test]
    fn the_hand_the_app_lends_the_page_drains_in_order() {
        use crate::action::Modifiers;
        use crate::host::{MouseButton, WebviewHandle, WebviewInput, WebviewOp, webview};
        use crate::layout::{Proposal, Size};

        #[derive(Clone)]
        struct Page {
            handle: WebviewHandle,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                webview("https://example.test/").handle(&self.handle)
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            handle: WebviewHandle::new(),
        };
        let _ = runtime.settled_layout(
            &page,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let path = runtime.hosts()[0].path.clone();

        page.handle.click(12.0, 40.0);
        page.handle.hover(12.0, 41.0);
        page.handle.scroll(12.0, 41.0, 0.0, 240.0);
        page.handle.type_text("a page");
        page.handle.key("Enter");
        // the half the short doors do not spell: a held right press
        page.handle.input(WebviewInput::Down {
            x: 12.0,
            y: 40.0,
            button: MouseButton::Right,
            clicks: 2,
            modifiers: Modifiers::SHIFT,
        });

        let ops = runtime.webview_commands();
        assert_eq!(ops.len(), 6, "the whole hand drains");
        let events: Vec<WebviewInput> = ops
            .iter()
            .map(|op| {
                let WebviewOp::Input { path: at, event } = op else {
                    panic!("a hand never takes a token");
                };
                assert_eq!(*at, path, "every event is addressed to the bound page");
                event.clone()
            })
            .collect();
        assert_eq!(
            events[0],
            WebviewInput::Click {
                x: 12.0,
                y: 40.0,
                clicks: 1,
                button: MouseButton::Left
            },
            "the short door means one press of the primary button"
        );
        assert_eq!(events[1], WebviewInput::Hover { x: 12.0, y: 41.0 });
        assert_eq!(
            events[2],
            WebviewInput::Scroll {
                x: 12.0,
                y: 41.0,
                dx: 0.0,
                dy: 240.0
            }
        );
        assert_eq!(
            events[3],
            WebviewInput::Type {
                text: "a page".into()
            }
        );
        assert_eq!(
            events[4],
            WebviewInput::Key {
                key: "Enter".into()
            }
        );
        assert_eq!(
            events[5],
            WebviewInput::Down {
                x: 12.0,
                y: 40.0,
                button: MouseButton::Right,
                clicks: 2,
                modifiers: Modifiers::SHIFT,
            }
        );

        // the queue is spent, and nothing is parked waiting to answer
        assert!(runtime.webview_commands().is_empty());
    }

    /// A probe under a SKIPPED body still reports. The retained tree is
    /// what the frame is laid out from, so the node is still placed —
    /// and the writer is retained beside it, like every other one.
    #[test]
    fn a_probe_under_a_skipped_body_still_reports() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Inner {
            seen: State<f64>,
        }
        impl Component for Inner {
            fn body(self) -> impl View {
                let seen = self.seen;
                // the WIDTH follows the room the outer hands down, so
                // the measured size can move while this body does not
                empty()
                    .frame_max(f64::INFINITY, 40.0, Alignment::Center)
                    .on_measure(move |size| seen.set(size.width))
            }
        }

        #[derive(Clone, Copy)]
        struct Outer {
            room: State<f64>,
            seen: State<f64>,
        }
        impl Component for Outer {
            fn body(self) -> impl View {
                // the outer re-runs on `room`; the inner's payload never
                // changes, so its body is skipped
                vstack(Inner { seen: self.seen }).frame(self.room.get(), 400.0)
            }
        }

        let runtime = Runtime::new();
        let page = Outer {
            room: State::new(300.0),
            seen: State::new(0.0),
        };
        let room = Proposal::exact(Size {
            width: 400.0,
            height: 400.0,
        });
        let _ = runtime.settled_layout(&page, room);
        assert_eq!(page.seen.get(), 300.0);

        // the outer re-runs and hands down a different width; the inner
        // body is SKIPPED, and the probe still reports the new size
        page.room.set(180.0);
        let _ = runtime.settled_layout(&page, room);
        let runs = runtime.body_runs();
        assert!(
            !runs.iter().any(|path| path.ends_with("Inner")),
            "the inner body was skipped, which is the case under test: {runs:?}"
        );
        assert_eq!(
            page.seen.get(),
            180.0,
            "the probe reported through the retention"
        );
    }

    /// A region can hold its offset in the app's own state, both ways:
    /// the app WRITES where to go, and the wheel tells it where the
    /// region landed. It is what an anchor that names a POSITION needs
    /// — "put this line in the middle" is not a visibility.
    #[test]
    fn an_app_can_command_and_read_a_regions_offset() {
        use crate::layout::{Point, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Page {
            at: State<Point>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                scroll(for_each(
                    (0..40).collect::<Vec<i32>>(),
                    |line| line.to_string(),
                    |line| text(format!("line {line}")).frame(200.0, 20.0),
                ))
                .offset(self.at.binding())
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            at: State::new(Point::default()),
        };
        let size = Size {
            width: 200.0,
            height: 100.0,
        };
        let path = "Page";
        let _ = runtime.settled_layout(&page, Proposal::exact(size));

        // the wheel is sovereign, and the binding hears where it landed
        assert!(runtime.wheel(100.0, 50.0, 0.0, -60.0));
        let _ = runtime.settled_layout(&page, Proposal::exact(size));
        assert_eq!(runtime.scroll_offset(path).y, 60.0);
        assert_eq!(page.at.get().y, 60.0, "the app reads a true offset");

        // and the app can say WHERE: the middle of the window, which
        // no reveal could express
        page.at.set(Point { x: 0.0, y: 320.0 });
        let _ = runtime.settled_layout(&page, Proposal::exact(size));
        assert_eq!(
            runtime.scroll_offset(path).y,
            320.0,
            "the region went there"
        );

        // a value past the end comes home already clamped: the app's
        // state and the region never disagree about where it is
        page.at.set(Point { x: 0.0, y: 9000.0 });
        let _ = runtime.settled_layout(&page, Proposal::exact(size));
        let travel = 40.0 * 20.0 - 100.0;
        assert_eq!(runtime.scroll_offset(path).y, travel);
        assert_eq!(page.at.get().y, travel, "clamped, and the app was told");

        // a frame that changes nothing writes nothing — a region at
        // rest must not dirty the world every pass
        let before = page.at.get();
        let _ = runtime.settled_layout(&page, Proposal::exact(size));
        assert_eq!(page.at.get(), before);
    }

    /// A region with no binding is untouched: the offset stays the
    /// engine's, and nothing is written anywhere.
    #[test]
    fn a_region_without_a_binding_keeps_the_offset_to_itself() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                scroll(for_each(
                    (0..40).collect::<Vec<i32>>(),
                    |line| line.to_string(),
                    |line| text(format!("line {line}")).frame(200.0, 20.0),
                ))
            }
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 200.0,
            height: 100.0,
        };
        let _ = runtime.settled_layout(&Page, Proposal::exact(size));
        assert!(runtime.wheel(100.0, 50.0, 0.0, -40.0));
        let _ = runtime.settled_layout(&Page, Proposal::exact(size));
        assert_eq!(runtime.scroll_offset("Page").y, 40.0);
    }

    /// The other end of the bridge, walked whole: a bare stroke reaches
    /// the keymap, the keymap names an action, and the host's table
    /// ANSWERS it — which is what makes the stroke consumed.
    #[test]
    fn a_stroke_crosses_the_keymap_into_the_hosts_table() {
        const NEXT_WORD: ActionId = ActionId("test.vim.next_word");

        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                text("no view claims a thing")
            }
        }

        let runtime = Runtime::new();
        runtime.render_stable(&Page);
        let moved = Rc::new(std::cell::Cell::new(0));
        {
            let moved = Rc::clone(&moved);
            runtime.on_action(NEXT_WORD, move || moved.set(moved.get() + 1));
        }
        runtime.bind(KeyPattern::key(Key::Char('w')), NEXT_WORD);

        let stroke = KeyPattern::key(Key::Char('w'));
        let action = match runtime.chord(stroke) {
            crate::action::KeyMatch::Action(action) => action,
            other => panic!("the map answers the bare key, got {other:?}"),
        };
        assert!(runtime.dispatch_action(action), "the stroke is consumed");
        assert_eq!(moved.get(), 1);

        // an action the host never took leaves the stroke alone, so a
        // field downstream still types it
        runtime.bind(
            KeyPattern::key(Key::Char('q')),
            ActionId("test.vim.unmounted"),
        );
        let orphan = match runtime.chord(KeyPattern::key(Key::Char('q'))) {
            crate::action::KeyMatch::Action(action) => action,
            other => panic!("bound, got {other:?}"),
        };
        assert!(
            !runtime.dispatch_action(orphan),
            "a binding with no handler walks on"
        );
    }

    #[test]
    fn handlers_reregister_with_fresh_captures() {
        use crate::layout::{Proposal, Size};
        const NEXT: ActionId = ActionId("test.select_next");
        const DISMISS: ActionId = ActionId("test.dismiss");

        // the whole finder shape: field + filtered list + selection with
        // wrap capturing the COUNT of the current body
        #[derive(Clone, Copy)]
        struct MiniPalette {
            query: State<String>,
            selected: State<usize>,
        }

        impl Component for MiniPalette {
            fn body(self) -> impl View {
                let query = self.query.get();
                let all = ["alpha", "beta", "gamma"];
                let count = all.iter().filter(|name| name.contains(&query)).count();
                let selected = self.selected;
                vstack!(
                    text_field("filter", self.query.binding()),
                    text!("{count} items"),
                )
                .on_action(NEXT, move || {
                    if count > 0 {
                        selected.set((selected.get() + 1) % count)
                    }
                })
                .on_action(DISMISS, move || self.query.set(String::new()))
            }
        }

        let palette = MiniPalette {
            query: State::new(String::new()),
            selected: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.bind(KeyPattern::key(Key::Down), NEXT);
        runtime.bind(KeyPattern::key(Key::Escape), DISMISS);
        runtime.render_stable(&palette);

        // focus the field and type — the filter shrinks to 1 ("beta")
        let result = runtime.layout(
            &palette,
            Proposal::exact(Size {
                width: 200.0,
                height: 80.0,
            }),
        );
        let (_, rect) = result.hits.first().unwrap().clone();
        runtime.pointer_pressed(rect.origin.x + 4.0, rect.origin.y + 4.0);
        runtime.pointer_released(rect.origin.x + 4.0, rect.origin.y + 4.0);
        runtime.key(EditCommand::Insert("bet".into()));
        runtime.render_stable(&palette);

        // the re-registered handler captured the NEW count: wrap at 1
        let action = runtime.match_key(&KeyPattern::key(Key::Down)).unwrap();
        assert!(runtime.dispatch_action(action));
        assert_eq!(
            palette.selected.get(),
            0,
            "wrap with count=1 goes back to 0"
        );

        // Esc dispatches the action and FOCUS stays (blur is the shell's fallback)
        let action = runtime.match_key(&KeyPattern::key(Key::Escape)).unwrap();
        assert!(runtime.dispatch_action(action));
        runtime.render_stable(&palette);
        assert_eq!(palette.query.get(), "");
        assert!(
            runtime.focused().is_some(),
            "dismiss does not steal the focus"
        );
    }

    #[test]
    fn installing_a_theme_reskins_retained_views() {
        use crate::layout::{DrawCommand, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Chip;

        impl Component for Chip {
            fn body(self) -> impl View {
                // a token read in the BODY gets baked into the retained scene —
                // install has to rebuild with no dirty state at all
                button(text("go").foreground_color(theme::accent()), || {})
            }
        }

        let runtime = Runtime::new();
        runtime.render_stable(&Chip);
        let viewport = Proposal::exact(Size {
            width: 200.0,
            height: 60.0,
        });

        let control_of = |result: &crate::layout::LayoutResult| {
            result
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::FillRect { color, .. } => Some(*color),
                    _ => None,
                })
                .unwrap()
        };
        let text_of = |result: &crate::layout::LayoutResult| {
            result
                .display
                .iter()
                .find_map(|command| match command {
                    DrawCommand::TextLine { color, .. } => Some(*color),
                    _ => None,
                })
                .unwrap()
        };

        let light = runtime.layout(&Chip, viewport);
        assert_eq!(control_of(&light), Theme::light().control);
        assert_eq!(text_of(&light), Theme::light().accent);

        theme::install(Theme::dark());
        let dark = runtime.layout(&Chip, viewport);
        assert_eq!(control_of(&dark), Theme::dark().control, "chrome re-read");
        assert_eq!(text_of(&dark), Theme::dark().accent, "body token re-read");

        theme::install(Theme::light());
    }

    #[test]
    fn the_dream_snippet_compiles_and_reacts() {
        use crate::layout::{Proposal, Size};

        // The code the ergonomics LAW demands: no `let this`, no
        // `.get()`, no `format!`, no doubled parentheses — and underneath,
        // the SAME incremental pipeline as always.
        #[derive(Clone, Copy)]
        struct Counter {
            count: State<i32>,
        }

        impl Component for Counter {
            fn body(self) -> impl View {
                vstack!(
                    text!("Count: {}", self.count),
                    button(text("Tap"), move || self.count.add(1)),
                )
            }
        }

        let counter = Counter {
            count: State::new(0),
        };
        let runtime = Runtime::new();
        assert!(runtime.render_stable(&counter).contains("Count: 0"));

        let result = runtime.layout(
            &counter,
            Proposal::exact(Size {
                width: 200.0,
                height: 100.0,
            }),
        );
        let (_, rect) = result.hits.last().unwrap().clone();
        let cx = rect.origin.x + rect.size.width / 2.0;
        let cy = rect.origin.y + rect.size.height / 2.0;
        runtime.pointer_pressed(cx, cy);
        runtime.pointer_released(cx, cy);

        // `text!` reads for itself: the click moves the label, and NO body
        // runs for it — the node read the count, so the node is what the
        // write reaches, and the print reads it live
        runtime.render(&counter);
        assert_eq!(
            runtime.body_runs(),
            Vec::<String>::new(),
            "a bound label costs no body"
        );
        assert!(runtime.render_stable(&counter).contains("Count: 1"));
    }

    #[test]
    fn ime_composition_flows_through_the_runtime() {
        use crate::layout::{DrawCommand, Proposal, Size};
        use crate::text_input::EditCommand;

        #[derive(Clone, Copy)]
        struct Form {
            name: State<String>,
        }

        impl Component for Form {
            fn body(self) -> impl View {
                text_field("name", self.name.binding())
            }
        }

        let form = Form {
            name: State::new(String::new()),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&form);
        let viewport = Proposal::exact(Size {
            width: 240.0,
            height: 40.0,
        });
        let result = runtime.layout(&form, viewport);
        let (path, rect) = result.hits.last().unwrap().clone();
        let _ = path;
        runtime.pointer_pressed(rect.origin.x + 4.0, rect.origin.y + 4.0);
        runtime.pointer_released(rect.origin.x + 4.0, rect.origin.y + 4.0);

        // live composition: the text enters MARKED (underlined, in the binding)
        let mark = EditCommand::SetMarked {
            text: "にほん".into(),
            caret_utf16: (3, 0),
        };
        assert!(runtime.key(mark).applied);
        assert!(runtime.render_stable(&form).contains("にほん"));
        let composing = runtime.layout(&form, viewport);
        let underline = |result: &crate::layout::LayoutResult| {
            result
                .display
                .iter()
                .filter(|command| {
                    matches!(
                        command,
                        DrawCommand::FillRect { rect, color, .. }
                            if *color == Color::BLACK && rect.size.height == 1.0
                    )
                })
                .count()
        };
        assert_eq!(
            underline(&composing),
            1,
            "the composition paints underlined"
        );

        // the snapshot speaks UTF-16 with the platform
        let snapshot = runtime.ime_snapshot().expect("focused field");
        assert_eq!(snapshot.marked, Some((0, 3)));
        assert_eq!(
            snapshot.selected,
            (3, 0),
            "caret collapsed at the end of the composition"
        );

        // the commit swaps the marked text for the final text and the underline goes away
        assert!(runtime.key(EditCommand::Insert("日本".into())).applied);
        let committed = runtime.render_stable(&form);
        assert!(committed.contains("日本"), "{committed}");
        assert!(!committed.contains("にほん"));
        let after = runtime.layout(&form, viewport);
        assert_eq!(underline(&after), 0);
        assert_eq!(runtime.ime_snapshot().unwrap().marked, None);
    }

    #[test]
    fn click_positions_the_caret_and_blink_toggles_it() {
        use crate::layout::{DrawCommand, Proposal, Size};
        use crate::text_input::EditCommand;

        #[derive(Clone, Copy)]
        struct Form {
            name: State<String>,
        }

        impl Component for Form {
            fn body(self) -> impl View {
                text_field("name", self.name.binding())
            }
        }

        let form = Form {
            name: State::new("abcdef".to_string()),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&form);
        let viewport = Proposal::exact(Size {
            width: 240.0,
            height: 40.0,
        });
        let result = runtime.layout(&form, viewport);
        let field = result.fields.first().expect("field placed").clone();

        // click in the middle of "abcdef" (PixelFont: 8px/char): between c and d
        runtime.collect_garbage();
        assert!(
            !runtime.slow_tick_needed(),
            "an unfocused field has no clock work"
        );
        let x = field.text_origin.x + 3.0 * 8.0 + 2.0;
        let y = field.frame.origin.y + field.frame.size.height / 2.0;
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);
        assert_eq!(runtime.focused(), Some(field.path.clone()));
        assert!(
            runtime.slow_tick_needed(),
            "the focused caret arms the clock"
        );
        // typing at the clicked point proves the position without exposing the index
        runtime.key(EditCommand::Insert("X".into()));
        assert!(runtime.render_stable(&form).contains("abcXdef"));

        // blink: the tick toggles the caret paint without touching anything else
        let caret_count = |result: &crate::layout::LayoutResult| {
            result
                .display
                .iter()
                .filter(|command| {
                    matches!(
                        command,
                        DrawCommand::FillRect { rect, color, .. }
                            if *color == Color::BLACK && rect.size.width < 2.0
                    )
                })
                .count()
        };
        let visible = runtime.layout(&form, viewport);
        assert_eq!(caret_count(&visible), 1);
        assert!(
            !runtime.blink(),
            "the first beat after typing keeps the caret solid"
        );
        assert!(runtime.blink(), "a quiet field starts its idle blink");
        let hidden = runtime.layout(&form, viewport);
        assert_eq!(caret_count(&hidden), 0, "off half-period");
        assert!(runtime.blink());
        let back = runtime.layout(&form, viewport);
        assert_eq!(caret_count(&back), 1);
        // typing goes back to solid even in the off half-period
        runtime.blink();
        runtime.key(EditCommand::Insert("!".into()));
        let typing = runtime.layout(&form, viewport);
        assert_eq!(caret_count(&typing), 1, "an active caret does not blink");
        // without focus, the tick requests no repaint
        runtime.blur();
        assert!(!runtime.blink());
        runtime.collect_garbage();
        assert!(
            !runtime.slow_tick_needed(),
            "blur parks the clock after its garbage is freed"
        );
    }

    #[test]
    fn text_measures_through_the_engine() {
        use crate::layout::{Proposal, Size};
        use crate::text_engine::{LineMetrics, TextRaster};

        // a 10px/char engine proves the pluggable border: the frame changes
        // with NO component knowing which engine is active
        struct Wide;
        impl TextEngine for Wide {
            fn measure_line(&self, text: &str, _font: &FontSpec) -> LineMetrics {
                LineMetrics {
                    width: text.chars().count() as f64 * 10.0,
                    ascent: 15.0,
                    descent: 5.0,
                }
            }
            fn raster_line(
                &self,
                _text: &str,
                _font: &FontSpec,
                _color: Color,
                _scale: usize,
            ) -> Option<TextRaster> {
                None
            }
        }

        let runtime = Runtime::new().text_engine(Rc::new(Wide));
        let result = runtime.layout(&text("abcd"), Proposal::unspecified());
        assert_eq!(
            result.size,
            Size {
                width: 40.0,
                height: 20.0
            }
        );
    }

    #[test]
    fn the_wheel_goes_to_the_region_that_paints_last_under_the_point() {
        use crate::layout::{Point, Proposal, Side, Size};

        // a page that fills the window, and a panel over it that
        // travels too — the shape of a settings modal over a document
        #[derive(Clone, Copy)]
        struct Stacked;

        impl Component for Stacked {
            fn body(self) -> impl View {
                zstack!(
                    scroll(text("page").frame(400.0, 4000.0)).id("page"),
                    scroll(text("panel").frame(180.0, 900.0))
                        .id("panel")
                        .frame(200.0, 100.0),
                )
            }
        }

        let runtime = Runtime::new();
        runtime.render_stable(&Stacked);
        let result = runtime.layout(
            &Stacked,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let region = |suffix: &str| {
            result
                .scrolls
                .iter()
                .find(|region| region.path.ends_with(suffix))
                .unwrap_or_else(|| panic!("{suffix} is a region"))
                .clone()
        };
        let (page, panel) = (region("[page]"), region("[panel]"));
        // the page's frame contains the panel WHOLE — which is what
        // made a first-match-wins pick answer with the wrong one
        assert!(page.frame.contains(200.0, 150.0) && panel.frame.contains(200.0, 150.0));

        assert!(runtime.wheel(200.0, 150.0, 0.0, -60.0));
        assert!(
            runtime.scroll_offset(&panel.path).y > 0.0,
            "the panel under the pointer moves"
        );
        assert_eq!(
            runtime.scroll_offset(&page.path),
            Point::ZERO,
            "the page behind holds still"
        );

        // ...and beside the panel the page is what the pointer is over,
        // so the page is what moves. A layer answers for what it covers
        // and for nothing else.
        assert!(runtime.wheel(20.0, 20.0, 0.0, -60.0));
        assert!(
            runtime.scroll_offset(&page.path).y > 0.0,
            "beside it, the page is the one under the point"
        );

        // a popover's own list is the same law: it places AFTER the
        // root, so it paints last and it answers
        #[derive(Clone, Copy)]
        struct Anchored {
            open: State<bool>,
        }

        impl Component for Anchored {
            fn body(self) -> impl View {
                scroll(text("page").frame(400.0, 4000.0))
                    .id("page")
                    .popover(self.open.binding(), Side::Trailing, move |_| {
                        erased(
                            scroll(text("list").frame(160.0, 900.0))
                                .id("pop")
                                .frame(180.0, 120.0),
                        )
                    })
            }
        }

        let anchored = Anchored {
            open: State::new(true),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&anchored);
        let result = runtime.layout(
            &anchored,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let find = |suffix: &str| {
            result
                .scrolls
                .iter()
                .find(|r| r.path.ends_with(suffix))
                .expect("region")
                .clone()
        };
        let (page, pop) = (find("[page]"), find("[pop]"));
        let at = (
            pop.frame.origin.x + pop.frame.size.width / 2.0,
            pop.frame.origin.y + pop.frame.size.height / 2.0,
        );
        assert!(
            page.frame.contains(at.0, at.1),
            "the page runs under the card"
        );
        assert!(runtime.wheel(at.0, at.1, 0.0, -60.0));
        assert!(
            runtime.scroll_offset(&pop.path).y > 0.0,
            "the card's own list moves"
        );
        assert_eq!(
            runtime.scroll_offset(&page.path),
            Point::ZERO,
            "the page under it holds still"
        );
    }

    #[test]
    fn a_region_that_slides_under_the_pointer_does_not_take_the_wheel() {
        use crate::layout::{Point, Proposal, Size};

        // a dashboard: a tall page, and a chart's legend down the page
        // that scrolls too
        #[derive(Clone, Copy)]
        struct Dashboard;

        impl Component for Dashboard {
            fn body(self) -> impl View {
                scroll(vstack!(
                    text("charts").frame(400.0, 200.0),
                    scroll(text("legend").frame(400.0, 900.0))
                        .id("legend")
                        .frame(400.0, 100.0),
                    text("more charts").frame(400.0, 3000.0),
                ))
                .id("page")
            }
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 400.0,
            height: 300.0,
        };
        let layout = || runtime.layout(&Dashboard, Proposal::exact(size));
        runtime.render_stable(&Dashboard);
        let result = layout();
        let path = |suffix: &str| {
            let region = result
                .scrolls
                .iter()
                .find(|region| region.path.ends_with(suffix));
            region
                .unwrap_or_else(|| panic!("{suffix} is a region"))
                .path
                .clone()
        };
        let (page, legend) = (path("[page]"), path("[legend]"));
        let legend_frame = || {
            let result = layout();
            result
                .scrolls
                .iter()
                .find(|region| region.path == legend)
                .expect("legend")
                .frame
        };

        // the pointer rests over the page, above the legend; the page
        // scrolls until the legend is under it
        let (x, y) = (200.0, 50.0);
        assert!(!legend_frame().contains(x, y));
        assert!(runtime.wheel(x, y, 0.0, -200.0));
        assert!(
            runtime.slow_tick_needed(),
            "the wheel latch needs its expiry ticks"
        );
        assert!(
            legend_frame().contains(x, y),
            "the legend slid under the pointer"
        );

        // the same gesture goes on: the page has it, the legend is quiet
        assert!(runtime.wheel(x, y, 0.0, -30.0));
        assert_eq!(
            runtime.scroll_offset(&page).y,
            230.0,
            "the page keeps the wheel"
        );
        assert_eq!(
            runtime.scroll_offset(&legend),
            Point::ZERO,
            "the legend did not take it"
        );

        // a hand that turns a wheel moves the mouse a little, and one
        // slow tick is not the end of a gesture
        runtime.wheel_tick();
        assert!(runtime.wheel(x + 4.0, y - 3.0, 0.0, -10.0));
        assert_eq!(runtime.scroll_offset(&page).y, 240.0);
        assert_eq!(runtime.scroll_offset(&legend), Point::ZERO);

        // two slow ticks with no wheel: the gesture is over, and the
        // next wheel is for what is under the pointer NOW
        runtime.wheel_tick();
        assert!(
            runtime.slow_tick_needed(),
            "one tick cannot park a live gesture"
        );
        runtime.wheel_tick();
        runtime.collect_garbage();
        assert!(
            !runtime.slow_tick_needed(),
            "the expired wheel latch lets the clock park"
        );
        layout();
        assert!(legend_frame().contains(x, y));
        assert!(runtime.wheel(x, y, 0.0, -40.0));
        assert_eq!(
            runtime.scroll_offset(&legend).y,
            40.0,
            "the legend answers a new gesture"
        );
        assert_eq!(runtime.scroll_offset(&page).y, 240.0);

        // a pointer that moves away starts a new gesture with no wait
        assert!(runtime.wheel(x, y + 150.0, 0.0, -25.0));
        assert_eq!(
            runtime.scroll_offset(&page).y,
            265.0,
            "beside the legend the page answers"
        );
        assert_eq!(runtime.scroll_offset(&legend).y, 40.0);

        // ...and so does a press: the page has the latch, the press
        // lets it go, and the legend under the pointer answers
        runtime.set_scroll_offset(&page, Point { x: 0.0, y: 0.0 });
        layout();
        assert!(runtime.wheel(x, y, 0.0, -200.0));
        layout();
        runtime.pointer_clicked(x, y, 1, crate::action::Modifiers::NONE);
        runtime.pointer_released(x, y);
        assert!(runtime.wheel(x, y, 0.0, -10.0));
        assert_eq!(
            runtime.scroll_offset(&legend).y,
            50.0,
            "a press ends the gesture"
        );
        assert_eq!(runtime.scroll_offset(&page).y, 200.0);
    }

    #[test]
    fn a_sheet_owns_what_it_covers() {
        use crate::layout::{Point, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Stage {
            behind: State<i32>,
            open: State<bool>,
        }

        impl Component for Stage {
            fn body(self) -> impl View {
                let behind = self.behind;
                scroll(text("the page behind").frame(400.0, 4000.0))
                    .id("page")
                    .on_click(move || behind.add(1))
                    .sheet(self.open.binding(), move |_| {
                        erased(text("panel").frame(120.0, 80.0))
                    })
            }
        }

        let stage = Stage {
            behind: State::new(0),
            open: State::new(true),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&stage);
        let result = runtime.layout(
            &stage,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let page = result
            .scrolls
            .iter()
            .find(|region| region.path.ends_with("[page]"))
            .expect("the page is a region")
            .path
            .clone();

        // the wheel over the sheet's own card, where the card has
        // nothing scrollable: it stops there, it does not fall through
        assert!(!runtime.wheel(200.0, 150.0, 0.0, -60.0), "nothing moved");
        assert_eq!(runtime.scroll_offset(&page), Point::ZERO);

        // and BESIDE the card too — a modal covers the window, not just
        // the rectangle it paints. This is the half a frame test cannot
        // do, because there is nothing drawn out here at all
        assert!(!runtime.wheel(20.0, 20.0, 0.0, -60.0), "still nothing");
        assert_eq!(
            runtime.scroll_offset(&page),
            Point::ZERO,
            "the page behind holds still"
        );

        // the pointer stops at the same line: a press straight through
        // the card used to reach the page's own action
        runtime.pointer_pressed(200.0, 150.0);
        runtime.pointer_released(200.0, 150.0);
        assert_eq!(
            stage.behind.get(),
            0,
            "the card is not a window onto what it covers"
        );
        runtime.pointer_pressed(20.0, 20.0);
        runtime.pointer_released(20.0, 20.0);
        assert_eq!(stage.behind.get(), 0, "and neither is the room beside it");

        // a right press does not reach through it either: the line is
        // ONE line, across every list the pointer consults, because a
        // layer that eats the wheel and not the menu is a modal with
        // holes and the holes are where the bugs live
        assert!(
            !runtime.context_click(200.0, 150.0),
            "no menu from what it covers"
        );

        // closed, everything answers again — the capture lives exactly
        // as long as the sheet does
        stage.open.set(false);
        runtime.render_stable(&stage);
        let _ = runtime.layout(
            &stage,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        assert!(
            runtime.wheel(200.0, 150.0, 0.0, -60.0),
            "the page takes the wheel back"
        );
        assert!(runtime.scroll_offset(&page).y > 0.0);
        runtime.pointer_pressed(200.0, 150.0);
        runtime.pointer_released(200.0, 150.0);
        assert_eq!(stage.behind.get(), 1, "and its action fires again");
    }

    /// The sheet's own content still answers the pointer.
    ///
    /// The modal line is drawn before the sheet is placed, so
    /// everything the sheet records lands ABOVE it. Get that backwards
    /// and the sheet blocks the world including itself — a dialog whose
    /// buttons are dead, which is worse than the defect it came from.
    #[test]
    fn a_sheet_answers_inside_the_line_it_draws() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Stage {
            behind: State<i32>,
            confirmed: State<i32>,
        }

        impl Component for Stage {
            fn body(self) -> impl View {
                let (behind, confirmed) = (self.behind, self.confirmed);
                text("the page behind")
                    .frame(400.0, 300.0)
                    .on_click(move || behind.add(1))
                    .sheet(State::new(true).binding(), move |_| {
                        erased(
                            text("Confirm")
                                .frame(120.0, 40.0)
                                .on_click(move || confirmed.add(1)),
                        )
                    })
            }
        }

        let stage = Stage {
            behind: State::new(0),
            confirmed: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&stage);
        let _ = runtime.layout(
            &stage,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );

        // dead centre is the card: its own action fires
        runtime.pointer_pressed(200.0, 150.0);
        runtime.pointer_released(200.0, 150.0);
        assert_eq!(stage.confirmed.get(), 1, "the sheet's own button works");
        assert_eq!(stage.behind.get(), 0, "and nothing reached the page");
    }

    /// A press beside the card does not close a sheet.
    ///
    /// A popover on this road dismisses when the press lands outside
    /// it — that is what a popover is. A sheet is not: it closes when
    /// its own content says so, and a modal that a stray click can
    /// dismiss is not modal. Riding the same machinery must not lend
    /// it the same manners.
    #[test]
    fn a_press_beside_a_sheet_does_not_close_it() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Stage {
            open: State<bool>,
            behind: State<i32>,
        }
        impl Component for Stage {
            fn body(self) -> impl View {
                let behind = self.behind;
                text("the page behind")
                    .frame(400.0, 300.0)
                    .on_click(move || behind.add(1))
                    .sheet(self.open.binding(), |_| {
                        erased(text("panel").frame(120.0, 80.0))
                    })
            }
        }

        let stage = Stage {
            open: State::new(true),
            behind: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&stage);
        let _ = runtime.layout(
            &stage,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );

        // the far corner: outside the card, inside the window
        runtime.pointer_pressed(20.0, 20.0);
        runtime.pointer_released(20.0, 20.0);
        runtime.render_stable(&stage);
        assert!(stage.open.get(), "the sheet is still up");
        assert_eq!(
            stage.behind.get(),
            0,
            "and the press reached nothing behind it"
        );
    }

    /// Two windows on one thread are two SCENES, and a scene owns its
    /// world.
    ///
    /// The trees here are IDENTICAL — same view, same paths under it —
    /// which is exactly the case a second window of the same app is.
    /// Three things have to hold at once: the state anchored inside a
    /// body belongs to its own scene, a pass by one scene does not sweep
    /// the other's, and a click lands in the window the hand is in even
    /// when the last frame drawn on this thread was the other one's.
    #[test]
    fn two_scenes_on_one_thread_keep_their_own_state_and_their_own_buttons() {
        use crate::layout::Size;

        const VIEWPORT: Size = Size {
            width: 200.0,
            height: 60.0,
        };

        #[derive(Clone, Copy)]
        struct Pane;
        impl Component for Pane {
            fn body(self) -> impl View {
                // anchored INSIDE the body: this is the state a sweep
                // from the wrong root would free
                let count = State::new(0u32);
                button(text(format!("count {}", count.get())), move || {
                    count.set(count.get() + 1);
                })
                .frame(VIEWPORT.width, VIEWPORT.height)
            }
        }

        fn label(runtime: &Runtime) -> String {
            runtime
                .display_frame(&Pane, VIEWPORT)
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine { content, .. } => {
                        Some(content.as_ref().to_string())
                    }
                    _ => None,
                })
                .unwrap_or_default()
        }

        fn press(runtime: &Runtime) {
            runtime.pointer_pressed(100.0, 30.0);
            runtime.pointer_released(100.0, 30.0);
        }

        let first = Runtime::scene("w0");
        let second = Runtime::scene("w1");

        assert_eq!(label(&first), "count 0");
        press(&first);
        assert_eq!(label(&first), "count 1", "the press reached its own scene");

        // the second window's first frame: its own anchor, its own zero
        assert_eq!(label(&second), "count 0", "a new scene starts from nothing");

        // and the first window did not lose its world to it
        assert_eq!(
            label(&first),
            "count 1",
            "the neighbour's pass swept nothing here"
        );

        // the last frame on this thread was the SECOND window's — the
        // press still belongs to the first
        assert_eq!(label(&second), "count 0");
        press(&first);
        assert_eq!(
            label(&first),
            "count 2",
            "the click map followed the hand, not the frame"
        );
        assert_eq!(label(&second), "count 0", "and never crossed over");
    }

    /// A scene that becomes current again re-arms NOTHING.
    ///
    /// `pump` TAKES the effect queue and runs what is in it, so the queue
    /// belongs to the pass that produced it. When the scene guard rebuilt the
    /// whole assembly — the effect queue with it — every input event on a
    /// scene that was not the last to render re-armed every `.task` under it,
    /// and a task is a thread. Two windows alternating frames turned that into
    /// thousands of threads in about four seconds, and the process died on
    /// `failed to spawn thread`.
    #[test]
    fn a_scene_that_becomes_current_again_re_arms_nothing() {
        use std::cell::Cell;
        use std::rc::Rc;

        use crate::layout::{Proposal, Size};

        const VIEWPORT: Size = Size {
            width: 200.0,
            height: 60.0,
        };

        #[derive(Clone)]
        struct Pane {
            arms: Rc<Cell<u32>>,
        }
        impl Component for Pane {
            fn body(self) -> impl View {
                let arms = Rc::clone(&self.arms);
                button(text("press"), || {})
                    .frame(VIEWPORT.width, VIEWPORT.height)
                    .task_id("work", move || {
                        arms.set(arms.get() + 1);
                        async {}
                    })
            }
        }

        let first = Runtime::scene("w0");
        let second = Runtime::scene("w1");
        let one = Pane {
            arms: Rc::new(Cell::new(0)),
        };
        let two = Pane {
            arms: Rc::new(Cell::new(0)),
        };

        let settle = |runtime: &Runtime, pane: &Pane| {
            let _ = runtime.settled_layout(pane, Proposal::exact(VIEWPORT));
            runtime.pump();
            runtime.poll_tasks();
        };

        settle(&first, &one);
        settle(&second, &two);
        assert_eq!((one.arms.get(), two.arms.get()), (1, 1), "each armed once");

        // …and now the hand goes back to the FIRST window, over and over,
        // while the second is the one that rendered last. Every one of these
        // makes the first scene current again.
        for _ in 0..20 {
            first.pointer_pressed(100.0, 30.0);
            first.pointer_released(100.0, 30.0);
            first.pump();
            first.poll_tasks();
        }
        assert_eq!(
            (one.arms.get(), two.arms.get()),
            (1, 1),
            "becoming current is not a pass, and re-arms nothing",
        );

        // …and the same holds for the case a running app actually lives in:
        // two windows drawing, turn and turn about, for as long as they are
        // both open.
        for _ in 0..10 {
            settle(&first, &one);
            settle(&second, &two);
        }
        assert_eq!(
            (one.arms.get(), two.arms.get()),
            (1, 1),
            "a frame is not a re-arm, whoever drew the one before it",
        );
    }

    /// A secret field draws bullets, keeps the string the app holds,
    /// and refuses to hand it to the platform.
    ///
    /// The password is deliberately NOT ASCII: the mask has one bullet
    /// per character and three bytes per bullet, so every index that
    /// crosses between the two — the caret, the selection, the click —
    /// is wrong the moment it is treated as a byte offset into the
    /// other string.
    #[test]
    fn a_secret_field_shows_bullets_and_refuses_to_hand_them_over() {
        use crate::layout::{DrawCommand, Proposal, Size};
        use crate::text_input::EditCommand;

        const SECRET: &str = "senh\u{e3}o";
        const VIEWPORT: Size = Size {
            width: 240.0,
            height: 60.0,
        };

        #[derive(Clone, Copy)]
        struct Form {
            password: State<String>,
            revealed: State<bool>,
        }

        impl Component for Form {
            fn body(self) -> impl View {
                text_field("password", self.password.binding())
                    .secret(!self.revealed.get())
                    .frame_width(200.0)
            }
        }

        fn runs(runtime: &Runtime, form: &Form) -> Vec<String> {
            runtime
                .settled_layout(form, Proposal::exact(VIEWPORT))
                .display
                .iter()
                .filter_map(|command| match command {
                    DrawCommand::TextLine { content, .. } => Some(content.as_ref().to_string()),
                    _ => None,
                })
                .collect()
        }

        let form = Form {
            password: State::new(String::new()),
            revealed: State::new(false),
        };
        let runtime = Runtime::new();
        let _ = runs(&runtime, &form);

        // the press takes the keyboard, and the typing lands
        runtime.pointer_pressed(60.0, 20.0);
        runtime.pointer_released(60.0, 20.0);
        assert!(runtime.focused().is_some(), "the press took the keyboard");
        assert!(runtime.key(EditCommand::Insert(SECRET.into())).applied);

        let painted = runs(&runtime, &form);
        assert!(
            !painted.iter().any(|run| run.contains("senh")),
            "the scene must not carry the secret: {painted:?}",
        );
        assert!(
            painted
                .iter()
                .any(|run| run.chars().all(|glyph| glyph == '\u{2022}')
                    && run.chars().count() == SECRET.chars().count()),
            "one bullet per character: {painted:?}",
        );
        assert_eq!(
            form.password.get(),
            SECRET,
            "the app still holds the real thing"
        );

        // a click at the very start of the run puts the caret at the
        // front of the STRING — the mask is measured, the answer is
        // carried home
        runtime.pointer_pressed(10.0, 20.0);
        runtime.pointer_released(10.0, 20.0);
        assert!(runtime.key(EditCommand::Insert("+".into())).applied);
        assert_eq!(
            form.password.get(),
            format!("+{SECRET}"),
            "the caret landed at the front"
        );

        // the two commands that would carry it out are refused, and a
        // refused cut deletes nothing
        assert!(runtime.key(EditCommand::SelectAll).applied);
        assert_eq!(runtime.key(EditCommand::Copy).output, None, "no copy");
        assert_eq!(runtime.key(EditCommand::Cut).output, None, "no cut");
        assert_eq!(
            form.password.get(),
            format!("+{SECRET}"),
            "half a cut is worse than none",
        );

        // the reveal is the same field with the flag off
        form.revealed.set(true);
        let painted = runs(&runtime, &form);
        assert!(
            painted.iter().any(|run| run.contains(SECRET)),
            "revealed, it reads: {painted:?}",
        );
    }

    /// An app that named a field can put the keyboard in it — a form's Tab
    /// walk owns the NAME and never the structural path.
    #[test]
    fn a_named_field_can_be_focused_without_spelling_its_path() {
        use crate::layout::{Proposal, Size};

        const VIEWPORT: Size = Size {
            width: 300.0,
            height: 120.0,
        };

        #[derive(Clone, Copy)]
        struct Form {
            first: State<String>,
            second: State<String>,
        }
        impl Component for Form {
            fn body(self) -> impl View {
                vstack!(
                    text_field("one", self.first.binding()).id("one"),
                    text_field("two", self.second.binding()).id("two"),
                )
            }
        }

        let form = Form {
            first: State::new(String::new()),
            second: State::new(String::new()),
        };
        let runtime = Runtime::scene("w9");
        // before the first layout there is nothing laid out to reach
        assert!(!runtime.focus_named("two"), "no frame, no field");

        let _ = runtime.settled_layout(&form, Proposal::exact(VIEWPORT));
        assert!(runtime.focus_named("two"), "the name resolved");
        let focused = runtime.focused().expect("something holds the keyboard");
        assert!(
            focused.contains("[two]"),
            "and it is the one asked for: {focused}"
        );
        assert!(focused.starts_with("w9/"), "under its own scene: {focused}");

        assert!(
            !runtime.focus_named("third"),
            "a name nothing wears is refused"
        );
    }

    /// A field names the keys a software keyboard lays out for it, and the
    /// runtime answers for whatever holds the keyboard: an email's field asks
    /// for the address keys, a field that named nothing for the letters, and
    /// so does no focus at all.
    #[test]
    fn the_focused_field_names_its_keyboard() {
        use crate::layout::{Proposal, Size};
        use crate::text_input::KeyboardType;

        #[derive(Clone, Copy)]
        struct Form {
            email: State<String>,
            note: State<String>,
        }
        impl Component for Form {
            fn body(self) -> impl View {
                vstack!(
                    text_field("email", self.email.binding())
                        .keyboard_type(KeyboardType::Email)
                        .id("email"),
                    text_field("note", self.note.binding()).id("note"),
                )
            }
        }

        let form = Form {
            email: State::new(String::new()),
            note: State::new(String::new()),
        };
        let runtime = Runtime::new();
        let _ = runtime.settled_layout(
            &form,
            Proposal::exact(Size {
                width: 300.0,
                height: 120.0,
            }),
        );
        assert_eq!(
            runtime.focus_keyboard_type(),
            KeyboardType::Text,
            "no focus, the letters"
        );
        assert!(runtime.focus_named("email"));
        assert_eq!(
            runtime.focus_keyboard_type(),
            KeyboardType::Email,
            "the address keys"
        );
        assert!(runtime.focus_named("note"));
        assert_eq!(
            runtime.focus_keyboard_type(),
            KeyboardType::Text,
            "a field that named nothing"
        );
    }

    /// A field names what it holds for the platform's autofill, and the
    /// runtime answers for whatever holds the keyboard — the shells that
    /// own an input system hand it over with the focus: the address box
    /// is the username, the password box a secret current password, and a
    /// field that named nothing (or no focus at all) says nothing.
    #[test]
    fn the_focused_field_names_what_it_holds() {
        use crate::layout::{Proposal, Size};
        use crate::text_input::Autocomplete;

        #[derive(Clone, Copy)]
        struct SignIn {
            email: State<String>,
            password: State<String>,
            note: State<String>,
        }
        impl Component for SignIn {
            fn body(self) -> impl View {
                vstack!(
                    text_field("email", self.email.binding())
                        .autocomplete(Autocomplete::Username)
                        .id("email"),
                    text_field("password", self.password.binding())
                        .secret(true)
                        .autocomplete(Autocomplete::CurrentPassword)
                        .id("password"),
                    text_field("note", self.note.binding()).id("note"),
                )
            }
        }

        let form = SignIn {
            email: State::new(String::new()),
            password: State::new(String::new()),
            note: State::new(String::new()),
        };
        let runtime = Runtime::new();
        let _ = runtime.settled_layout(
            &form,
            Proposal::exact(Size {
                width: 300.0,
                height: 160.0,
            }),
        );
        assert_eq!(runtime.focus_autocomplete(), None, "no focus says nothing");
        assert!(!runtime.focus_is_secret(), "no focus hides nothing");
        assert!(runtime.focus_named("email"));
        assert_eq!(runtime.focus_autocomplete(), Some(Autocomplete::Username));
        assert!(!runtime.focus_is_secret(), "an address is shown");
        assert!(runtime.focus_named("password"));
        assert_eq!(
            runtime.focus_autocomplete(),
            Some(Autocomplete::CurrentPassword)
        );
        assert!(
            runtime.focus_is_secret(),
            "the password box hides what it holds"
        );
        assert!(runtime.focus_named("note"));
        assert_eq!(
            runtime.focus_autocomplete(),
            None,
            "a field that named nothing"
        );
        assert!(!runtime.focus_is_secret());
    }

    /// The form a platform's AutoFill fills from one pick: every box of
    /// the scene that says what it holds, or hides it, read while one of
    /// them holds the keyboard. A box that named nothing, and one that
    /// asked for no suggestion, stay out; with the keyboard in either, or
    /// nowhere, there is no form at all.
    #[derive(Clone, Copy)]
    struct AutofillForm {
        email: State<String>,
        password: State<String>,
        pin: State<String>,
        note: State<String>,
        search: State<String>,
    }

    impl AutofillForm {
        fn new() -> Self {
            Self {
                email: State::new(String::new()),
                password: State::new(String::from("old")),
                pin: State::new(String::new()),
                note: State::new(String::new()),
                search: State::new(String::new()),
            }
        }
    }

    impl Component for AutofillForm {
        fn body(self) -> impl View {
            use crate::text_input::Autocomplete;
            vstack!(
                text_field("email", self.email.binding())
                    .autocomplete(Autocomplete::Username)
                    .id("email"),
                text_field("password", self.password.binding())
                    .secret(true)
                    .autocomplete(Autocomplete::CurrentPassword)
                    .id("password"),
                text_field("pin", self.pin.binding()).secret(true).id("pin"),
                text_field("note", self.note.binding()).id("note"),
                text_field("search", self.search.binding())
                    .autocomplete(Autocomplete::Off)
                    .id("search"),
            )
        }
    }

    #[test]
    fn the_focused_fields_form_is_every_box_that_says_what_it_holds() {
        use crate::layout::{Proposal, Size};
        use crate::text_input::Autocomplete;

        let form = AutofillForm::new();
        let runtime = Runtime::new();
        let _ = runtime.settled_layout(
            &form,
            Proposal::exact(Size {
                width: 300.0,
                height: 240.0,
            }),
        );
        assert!(runtime.autofill_group().is_empty(), "no focus, no form");

        assert!(runtime.focus_named("email"));
        let group = runtime.autofill_group();
        let named: Vec<_> = group
            .iter()
            .map(|member| {
                (
                    member.path.rsplit('/').next().unwrap_or(""),
                    member.holds,
                    member.secret,
                )
            })
            .collect();
        assert_eq!(
            named,
            [
                ("[email]", Some(Autocomplete::Username), false),
                ("[password]", Some(Autocomplete::CurrentPassword), true),
                ("[pin]", None, true),
            ],
            "the address, the password and the secret that named nothing, in layout order",
        );
        assert_eq!(&*group[1].text, "old", "a member carries what it holds now");
        assert!(
            group
                .windows(2)
                .all(|pair| pair[0].frame.origin.y < pair[1].frame.origin.y)
                && group.iter().all(|member| member.frame.size.width > 0.0),
            "each member stands where its box stands",
        );

        assert!(runtime.focus_named("password"));
        assert_eq!(
            runtime.autofill_group(),
            group,
            "the same form from any of its boxes"
        );

        assert!(runtime.focus_named("note"));
        assert!(
            runtime.autofill_group().is_empty(),
            "a box that named nothing has no form"
        );
        assert!(runtime.focus_named("search"));
        assert!(
            runtime.autofill_group().is_empty(),
            "a box that asked for no suggestion has none"
        );
    }

    /// What the system writes into a box beside the one being typed into
    /// reaches that box by its path, and the keyboard stays where it was.
    #[test]
    fn a_fill_writes_a_box_by_its_path_and_leaves_the_keyboard() {
        use crate::layout::{Proposal, Size};
        use crate::text_input::EditCommand;

        let form = AutofillForm::new();
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 300.0,
            height: 240.0,
        });
        let _ = runtime.settled_layout(&form, viewport);
        assert!(runtime.focus_named("email"));
        let typing = runtime.focused();
        let password = runtime.autofill_group().remove(1).path;

        assert!(
            runtime.autofill(&password, "hunter2"),
            "the whole text is replaced"
        );
        assert_eq!(form.password.get(), "hunter2");
        assert_eq!(runtime.focused(), typing, "the keyboard did not move");
        assert!(
            runtime
                .key(EditCommand::Insert(String::from("me@")))
                .applied
        );
        assert_eq!(
            form.email.get(),
            "me@",
            "typing still lands in the focused box"
        );
        assert_eq!(form.password.get(), "hunter2");

        let _ = runtime.settled_layout(&form, viewport);
        assert_eq!(
            &*runtime.autofill_group()[1].text,
            "hunter2",
            "the form reads the fill back"
        );
        assert!(
            !runtime.autofill(&password, "hunter2"),
            "a text the box holds is no change"
        );
        assert!(
            !runtime.autofill("root/[nowhere]", "x"),
            "a path that holds no field"
        );
    }

    /// A form that paints its own focus ring hears the keyboard move,
    /// whichever road moved it: a click on the field's own line — which a
    /// handler on the box around the field never hears — the app's
    /// `focus_named`, a blur. The word comes on the next turn, never inside
    /// the press, and a field that already holds the keyboard hears nothing
    /// again.
    #[test]
    fn a_field_says_when_the_keyboard_reaches_it_and_leaves_it() {
        use crate::layout::{Proposal, Size};

        const VIEWPORT: Size = Size {
            width: 300.0,
            height: 120.0,
        };
        type Heard = Rc<std::cell::RefCell<Vec<(&'static str, bool)>>>;

        #[derive(Clone)]
        struct Form {
            first: State<String>,
            second: State<String>,
            heard: Heard,
        }
        impl Component for Form {
            fn body(self) -> impl View {
                let (one, two) = (self.heard.clone(), self.heard.clone());
                vstack!(
                    text_field("one", self.first.binding())
                        .on_focus(move |taken| one.borrow_mut().push(("one", taken)))
                        .id("one"),
                    text_field("two", self.second.binding())
                        .on_focus(move |taken| two.borrow_mut().push(("two", taken)))
                        .id("two"),
                )
            }
        }

        let heard = Heard::default();
        let form = Form {
            first: State::new(String::new()),
            second: State::new(String::new()),
            heard: Rc::clone(&heard),
        };
        let runtime = Runtime::new();
        let laid = runtime.settled_layout(&form, Proposal::exact(VIEWPORT));
        let two = laid
            .fields
            .iter()
            .find(|field| field.path.contains("[two]"))
            .expect("the second field laid out")
            .frame;
        let (x, y) = (two.origin.x + 8.0, two.origin.y + two.size.height / 2.0);

        // a click on the field's own line
        runtime.pointer_clicked(x, y, 1, false);
        runtime.pointer_released(x, y);
        assert!(
            heard.borrow().is_empty(),
            "the word never comes inside the press"
        );
        runtime.poll_tasks();
        assert_eq!(
            *heard.borrow(),
            vec![("two", true)],
            "the field the keyboard reached"
        );

        // the same field again: the keyboard did not move
        runtime.pointer_clicked(x, y, 1, false);
        runtime.pointer_released(x, y);
        runtime.poll_tasks();
        assert_eq!(
            heard.borrow().len(),
            1,
            "a field that holds the keyboard hears nothing new"
        );

        // the app's own road
        assert!(runtime.focus_named("one"));
        runtime.poll_tasks();
        assert_eq!(
            *heard.borrow(),
            vec![("two", true), ("two", false), ("one", true)],
            "the field it left, then the one it reached",
        );

        // and the keyboard leaving
        assert!(runtime.blur());
        runtime.poll_tasks();
        assert_eq!(heard.borrow().last(), Some(&("one", false)));
    }

    /// A scene names its own paths, so an app can ask for one by name
    /// without guessing the window's prefix.
    #[test]
    fn a_scene_spells_the_path_of_what_lives_under_it() {
        assert_eq!(
            Runtime::scene("w3").scene_path("Gate/password"),
            "w3/Gate/password"
        );
        assert_eq!(Runtime::new().scene_path("Gate/password"), "Gate/password");
    }

    /// A `.dialog` is the sheet's lowering asking for a real WINDOW:
    /// same centring, same capture, and the placement carries the spec
    /// a shell raises the window from.
    #[test]
    fn a_dialog_asks_for_a_real_window_and_opens_centered_at_its_minimum() {
        use crate::layout::{DialogSpec, OverlaySurface, Proposal, Size};

        const WINDOW: Size = Size {
            width: 800.0,
            height: 600.0,
        };

        #[derive(Clone, Copy)]
        struct Page {
            open: State<bool>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                text("the page under it")
                    .frame(WINDOW.width, WINDOW.height)
                    .dialog(
                        self.open.binding(),
                        DialogSpec::titled("Settings").min_size(300.0, 200.0),
                        |_| erased(text("the settings")),
                    )
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            open: State::new(true),
        };
        let result = runtime.settled_layout(&page, Proposal::exact(WINDOW));

        assert_eq!(
            result.overlays.len(),
            1,
            "the dialog is presented on its own"
        );
        let dialog = &result.overlays[0];
        match &dialog.surface {
            OverlaySurface::Window(spec) => {
                assert_eq!(&*spec.title, "Settings", "the bar wears the app's title");
                assert_eq!(
                    spec.min,
                    Size {
                        width: 300.0,
                        height: 200.0
                    }
                );
            }
            OverlaySurface::Layer => panic!("a dialog asks for a window, not a layer"),
            OverlaySurface::Alert(_) => panic!("a dialog is a workspace, not an ask"),
        }
        assert_eq!(
            dialog.frame.size,
            Size {
                width: 300.0,
                height: 200.0
            },
            "it opens at its minimum",
        );
        assert_eq!(
            (dialog.frame.origin.x, dialog.frame.origin.y),
            (250.0, 200.0),
            "centred over the parent, like the sheet it degrades to",
        );
    }

    /// A dialog designed at one size and dragged down to another: it
    /// OPENS at what `opens_at` names, centred, and the floor stays the
    /// smaller number the window may shrink to — two facts, not one.
    #[test]
    fn a_dialog_opens_at_its_named_size_over_a_smaller_floor() {
        use crate::layout::{DialogSpec, Point, Proposal, Rect, Size};

        const WINDOW: Size = Size {
            width: 1400.0,
            height: 1000.0,
        };

        #[derive(Clone, Copy)]
        struct Page {
            open: State<bool>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                text("the page").frame(WINDOW.width, WINDOW.height).dialog(
                    self.open.binding(),
                    DialogSpec::titled("Settings")
                        .min_size(300.0, 200.0)
                        .opens_at(900.0, 600.0),
                    |_| erased(text("the settings")),
                )
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            open: State::new(true),
        };
        let first = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        let dialog = &first.overlays[0];
        assert_eq!(
            dialog.frame.size,
            Size {
                width: 900.0,
                height: 600.0
            },
            "opens at the named size"
        );
        assert_eq!(
            (dialog.frame.origin.x, dialog.frame.origin.y),
            (250.0, 200.0),
            "centred at THAT size, not the floor's",
        );
        let OverlaySurface::Window(spec) = &dialog.surface else {
            panic!("a dialog asks for a window")
        };
        assert_eq!(
            spec.min,
            Size {
                width: 300.0,
                height: 200.0
            },
            "the floor is still the floor"
        );

        // the reader shrank it under the opening size but over the floor
        let path = dialog.path.clone();
        runtime.set_dialog_frame(
            &path,
            Rect {
                origin: Point { x: 10.0, y: 10.0 },
                size: Size {
                    width: 400.0,
                    height: 300.0,
                },
            },
        );
        let shrunk = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert_eq!(
            shrunk.overlays[0].frame.size,
            Size {
                width: 400.0,
                height: 300.0
            },
            "the opening size is not a cage",
        );

        // and an opening size under the floor is the floor
        let spec = DialogSpec::titled("x")
            .min_size(300.0, 200.0)
            .opens_at(100.0, 500.0);
        assert_eq!(
            spec.opening_size(),
            Size {
                width: 300.0,
                height: 500.0
            }
        );
        assert_eq!(
            DialogSpec::titled("x").opening_size(),
            Size {
                width: 320.0,
                height: 240.0
            }
        );
    }

    /// The window drives, the content follows: the frame the shell
    /// reports (`set_dialog_frame`) is the frame the dialog lays out
    /// in — and it never goes under the spec's minimum, because the
    /// window itself refuses to.
    #[test]
    fn the_shell_drives_a_dialogs_frame_and_the_content_follows() {
        use crate::layout::{DialogSpec, Point, Proposal, Rect, Size};

        const WINDOW: Size = Size {
            width: 800.0,
            height: 600.0,
        };

        #[derive(Clone, Copy)]
        struct Page {
            open: State<bool>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                text("the page").frame(WINDOW.width, WINDOW.height).dialog(
                    self.open.binding(),
                    DialogSpec::titled("Settings").min_size(300.0, 200.0),
                    |_| erased(text("the settings")),
                )
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            open: State::new(true),
        };
        let first = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        let path = first.overlays[0].path.clone();

        // the reader dragged and grew the window
        let held = Rect {
            origin: Point { x: 40.0, y: 50.0 },
            size: Size {
                width: 500.0,
                height: 400.0,
            },
        };
        runtime.set_dialog_frame(&path, held);
        let moved = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert_eq!(moved.overlays[0].frame, held, "layout follows the window");

        // a frame under the minimum floors at it — the origin is
        // still the window's own
        runtime.set_dialog_frame(
            &path,
            Rect {
                origin: Point { x: 40.0, y: 50.0 },
                size: Size {
                    width: 100.0,
                    height: 80.0,
                },
            },
        );
        let floored = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert_eq!(
            floored.overlays[0].frame.size,
            Size {
                width: 300.0,
                height: 200.0
            },
            "never under the spec's minimum",
        );
        assert_eq!(
            (
                floored.overlays[0].frame.origin.x,
                floored.overlays[0].frame.origin.y
            ),
            (40.0, 50.0),
        );
    }

    /// Closing a dialog does not forget where the reader left it: the
    /// runtime holds the frame for as long as it lives, so a reopen
    /// lands on the same spot — the session's memory, no disk.
    #[test]
    fn a_closed_dialog_reopens_where_the_reader_left_it() {
        use crate::layout::{DialogSpec, Point, Proposal, Rect, Size};

        const WINDOW: Size = Size {
            width: 800.0,
            height: 600.0,
        };

        #[derive(Clone, Copy)]
        struct Page {
            open: State<bool>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                text("the page").frame(WINDOW.width, WINDOW.height).dialog(
                    self.open.binding(),
                    DialogSpec::titled("Settings").min_size(300.0, 200.0),
                    |_| erased(text("the settings")),
                )
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            open: State::new(true),
        };
        let first = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        let path = first.overlays[0].path.clone();

        let held = Rect {
            origin: Point { x: 120.0, y: 90.0 },
            size: Size {
                width: 460.0,
                height: 340.0,
            },
        };
        runtime.set_dialog_frame(&path, held);

        page.open.set(false);
        let shut = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert!(shut.overlays.is_empty(), "closed is closed");

        page.open.set(true);
        let reopened = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert_eq!(
            reopened.overlays[0].frame, held,
            "the reopen lands where it left"
        );
    }

    /// An app switch closes popovers — that is what `ResignKey` means —
    /// but a dialog is a WINDOW, and windows survive it. Its own
    /// popovers still close. Without the skip the dialog would dismiss
    /// itself on the very key-swap that opens it.
    #[test]
    fn an_app_switch_leaves_a_dialog_standing_and_closes_its_popovers() {
        use crate::layout::{DialogSpec, Proposal, Side, Size};

        const WINDOW: Size = Size {
            width: 800.0,
            height: 600.0,
        };

        #[derive(Clone, Copy)]
        struct Page {
            open: State<bool>,
            menu: State<bool>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let menu = self.menu;
                text("the page").frame(WINDOW.width, WINDOW.height).dialog(
                    self.open.binding(),
                    DialogSpec::titled("Settings").min_size(300.0, 200.0),
                    move |_| {
                        erased(text("Theme").frame(80.0, 24.0).popover(
                            menu.binding(),
                            Side::Bottom,
                            |_| erased(text("Islands Dark").frame(120.0, 60.0)),
                        ))
                    },
                )
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            open: State::new(true),
            menu: State::new(true),
        };
        let both = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert_eq!(
            both.overlays.len(),
            2,
            "the dialog, then its dropdown above it"
        );

        assert!(runtime.dismiss_all_overlays(), "something closed");
        runtime.render_stable(&page);
        assert!(!page.menu.get(), "the dropdown went with the switch");
        assert!(page.open.get(), "the dialog is a window, and it stands");
    }

    /// The red button's road: the shell hears `windowShouldClose`,
    /// fires the overlay's dismissal, and the flipped BINDING is what
    /// closes the window — one door out, never a terminate.
    #[test]
    fn the_red_button_road_flips_the_binding() {
        use crate::layout::{DialogSpec, Proposal, Size};

        const WINDOW: Size = Size {
            width: 800.0,
            height: 600.0,
        };

        #[derive(Clone, Copy)]
        struct Page {
            open: State<bool>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                text("the page").frame(WINDOW.width, WINDOW.height).dialog(
                    self.open.binding(),
                    DialogSpec::titled("Settings").min_size(300.0, 200.0),
                    |_| erased(text("the settings")),
                )
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            open: State::new(true),
        };
        let result = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        let path = result.overlays[0].path.clone();

        assert!(runtime.dismiss_overlay(&path), "the dismissal answered");
        runtime.render_stable(&page);
        assert!(!page.open.get(), "the binding closed");
        let after = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert!(after.overlays.is_empty(), "and the dialog is gone");
    }

    /// A press beside a dialog closes nothing and reaches nothing: the
    /// parent underneath is inert (the modal floor), and outside is
    /// not dismissal — a dialog is not a popover, even though it
    /// registers the same `#dismiss` road for its own close button.
    #[test]
    fn a_press_beside_a_dialog_does_not_close_it_or_reach_the_page() {
        use crate::layout::{DialogSpec, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Stage {
            open: State<bool>,
            behind: State<i32>,
        }
        impl Component for Stage {
            fn body(self) -> impl View {
                let behind = self.behind;
                text("the page behind")
                    .frame(400.0, 300.0)
                    .on_click(move || behind.add(1))
                    .dialog(
                        self.open.binding(),
                        DialogSpec::titled("Settings").min_size(120.0, 80.0),
                        |_| erased(text("panel")),
                    )
            }
        }

        let stage = Stage {
            open: State::new(true),
            behind: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&stage);
        let _ = runtime.layout(
            &stage,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );

        // the far corner: outside the dialog, on the inert parent
        runtime.pointer_pressed(20.0, 20.0);
        runtime.pointer_released(20.0, 20.0);
        runtime.render_stable(&stage);
        assert!(stage.open.get(), "the dialog is still up");
        assert_eq!(
            stage.behind.get(),
            0,
            "and the press reached nothing behind it"
        );
    }

    /// An `.alert` is the dialog's lowering asking for an ALERT's window,
    /// and it has one size: the spec's width and the content's own height
    /// there, centred like the sheet it degrades to. The reader may move
    /// it — the window's travels land in `set_dialog_frame` — but no
    /// reported size resizes it; a taller content grows it where it
    /// stands. An app switch leaves it standing, and once answered it
    /// forgets the spot: the next ask opens centred again.
    #[test]
    fn an_alert_is_one_size_its_content_fits_and_opens_centred_every_time() {
        use crate::layout::{AlertSpec, OverlaySurface, Point, Proposal, Rect, Size};

        const WINDOW: Size = Size {
            width: 800.0,
            height: 600.0,
        };

        #[derive(Clone, Copy)]
        struct Page {
            open: State<bool>,
            tall: State<bool>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let tall = self.tall;
                text("the page").frame(WINDOW.width, WINDOW.height).alert(
                    self.open.binding(),
                    AlertSpec::new("Unsaved Changes", 300.0),
                    move |_| {
                        erased(text("ask").frame(200.0, if tall.get() { 140.0 } else { 90.0 }))
                    },
                )
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            open: State::new(true),
            tall: State::new(false),
        };
        let first = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert_eq!(first.overlays.len(), 1, "the ask is presented on its own");
        let alert = &first.overlays[0];
        let OverlaySurface::Alert(spec) = &alert.surface else {
            panic!(
                "an alert asks for an alert's window, got {:?}",
                alert.surface
            )
        };
        assert_eq!(*spec, AlertSpec::new("Unsaved Changes", 300.0));
        assert_eq!(
            alert.frame,
            Rect {
                origin: Point { x: 250.0, y: 255.0 },
                size: Size {
                    width: 300.0,
                    height: 90.0
                }
            },
            "the spec's width, the content's height, centred",
        );

        // the reader dragged it, and the shell reported a size it never had
        let path = alert.path.clone();
        runtime.set_dialog_frame(
            &path,
            Rect {
                origin: Point { x: 40.0, y: 50.0 },
                size: Size {
                    width: 900.0,
                    height: 20.0,
                },
            },
        );
        let moved = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert_eq!(
            moved.overlays[0].frame,
            Rect {
                origin: Point { x: 40.0, y: 50.0 },
                size: Size {
                    width: 300.0,
                    height: 90.0
                }
            },
            "the spot is the reader's, the size the content's",
        );

        // a taller ask grows the window where it stands
        page.tall.set(true);
        let grown = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert_eq!(
            grown.overlays[0].frame.size,
            Size {
                width: 300.0,
                height: 140.0
            }
        );
        assert_eq!(grown.overlays[0].frame.origin, Point { x: 40.0, y: 50.0 });

        // an app switch closes popovers; an ask is a window, and stands
        runtime.dismiss_all_overlays();
        runtime.render_stable(&page);
        assert!(page.open.get(), "an app switch is not an answer");

        // answered, it forgets the spot: the next ask opens centred
        page.open.set(false);
        assert!(
            runtime
                .settled_layout(&page, Proposal::exact(WINDOW))
                .overlays
                .is_empty()
        );
        page.open.set(true);
        let again = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert_eq!(
            again.overlays[0].frame.origin,
            Point { x: 250.0, y: 230.0 },
            "a question appears where questions appear",
        );
    }

    /// An open alert's keys are its own. Return runs what the content
    /// mounted under `ALERT_DEFAULT`; Escape, ⌘. and the window's close
    /// button all write `false` to the binding — the app's cancel answer.
    /// And the page under it is DEAF: its ⌘W would close the very tab an
    /// unsaved-work ask is about, and a chord it began before the ask
    /// cannot finish beneath it. Answered, the page hears its keys again.
    #[test]
    fn an_alert_answers_its_own_keys_and_the_page_under_it_hears_none() {
        use crate::action::{ALERT_CANCEL, ALERT_DEFAULT, KeyMatch};
        use crate::layout::{AlertSpec, Proposal, Size};

        const CLOSE_TAB: ActionId = ActionId("page.close_tab");
        const THEMES: ActionId = ActionId("page.themes");
        const WINDOW: Size = Size {
            width: 800.0,
            height: 600.0,
        };

        #[derive(Clone, Copy)]
        struct Page {
            open: State<bool>,
            answer: State<&'static str>,
            heard: State<i32>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let (open, answer, heard) = (self.open, self.answer, self.heard);
                text("the page")
                    .frame(WINDOW.width, WINDOW.height)
                    .on_action(CLOSE_TAB, move || heard.add(1))
                    .on_action(THEMES, move || heard.add(10))
                    .alert(
                        Binding::new(
                            move || open.get(),
                            move |shown: bool| {
                                if !shown {
                                    open.set(false);
                                    answer.set("cancel");
                                }
                            },
                        ),
                        AlertSpec::new("Delete", 300.0),
                        move |_| {
                            erased(text("Delete the file?").frame(200.0, 60.0).on_action(
                                ALERT_DEFAULT,
                                move || {
                                    open.set(false);
                                    answer.set("default");
                                },
                            ))
                        },
                    )
            }
        }

        let runtime = Runtime::new();
        runtime.bind(KeyPattern::command(Key::Char('w')), CLOSE_TAB);
        runtime.bind_sequence(
            &[
                KeyPattern::command(Key::Char('k')),
                KeyPattern::command(Key::Char('t')),
            ],
            THEMES,
        );
        let page = Page {
            open: State::new(false),
            answer: State::new("none"),
            heard: State::new(0),
        };
        let lay = || {
            runtime.render_stable(&page);
            runtime.layout(&page, Proposal::exact(WINDOW))
        };
        let press = |pattern: KeyPattern| match runtime.chord(pattern) {
            KeyMatch::Action(action) => {
                runtime.dispatch_action(action);
                runtime.render_stable(&page);
                Some(action)
            }
            KeyMatch::Pending | KeyMatch::Disabled | KeyMatch::None => None,
        };
        let ask = |answer: &'static str| {
            page.open.set(true);
            page.answer.set(answer);
            lay()
        };

        // the page begins a chord, then the ask arrives
        lay();
        assert_eq!(
            runtime.chord(KeyPattern::command(Key::Char('k'))),
            KeyMatch::Pending
        );
        ask("none");
        assert_eq!(
            press(KeyPattern::command(Key::Char('t'))),
            None,
            "the chord died under the ask"
        );
        assert_eq!(
            press(KeyPattern::command(Key::Char('w'))),
            None,
            "⌘W reaches nothing under it"
        );
        assert_eq!(page.heard.get(), 0, "the page heard neither");

        // Return presses the default button
        assert_eq!(press(KeyPattern::key(Key::Enter)), Some(ALERT_DEFAULT));
        assert_eq!(page.answer.get(), "default");
        assert!(!page.open.get(), "and the answer closed the ask");

        // Escape is the cancel answer, and so is the mac's ⌘.
        for cancel in [
            KeyPattern::key(Key::Escape),
            KeyPattern::command(Key::Char('.')),
        ] {
            ask("none");
            assert_eq!(press(cancel), Some(ALERT_CANCEL), "{cancel:?}");
            assert_eq!(page.answer.get(), "cancel", "{cancel:?}");
            assert!(!page.open.get(), "{cancel:?}");
        }

        // the window's close button takes the same road
        let placed = ask("none");
        assert!(
            runtime.dismiss_overlay(&placed.overlays[0].path),
            "the dismissal answered"
        );
        runtime.render_stable(&page);
        assert_eq!(page.answer.get(), "cancel", "closing is the cancel answer");

        // answered, the page hears its own keys again
        lay();
        assert_eq!(press(KeyPattern::command(Key::Char('w'))), Some(CLOSE_TAB));
        assert_eq!(page.heard.get(), 1);
    }

    /// An alert holds the keyboard ITSELF while it asks — nothing types
    /// into the box under an unsaved-work ask — and it holds it on LOAN:
    /// answered, the keys go back to the box that held them, without a
    /// click. Nobody held them? Then nobody is owed them.
    #[test]
    fn an_alert_holds_the_keyboard_while_it_asks_and_gives_it_back() {
        use crate::layout::{AlertSpec, Proposal, Size};

        struct Pane;

        impl CustomElement for Pane {
            fn accepts_keys(&self) -> bool {
                true
            }
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
        }

        #[derive(Clone, Copy)]
        struct Desk {
            open: State<bool>,
        }

        impl Component for Desk {
            fn body(self) -> impl View {
                custom(Pane).id("editor").frame(300.0, 200.0).alert(
                    self.open.binding(),
                    AlertSpec::new("Unsaved Changes", 260.0),
                    |_| erased(text("a.rs has unsaved changes").frame(200.0, 60.0)),
                )
            }
        }

        let desk = Desk {
            open: State::new(false),
        };
        let runtime = Runtime::new();
        let viewport = Proposal::exact(Size {
            width: 320.0,
            height: 240.0,
        });
        let lay = || {
            runtime.render_stable(&desk);
            runtime.layout(&desk, viewport)
        };
        let result = lay();
        let pane = result.customs.first().expect("the pane is placed").frame;
        runtime.pointer_pressed(pane.origin.x + 10.0, pane.origin.y + 10.0);
        runtime.pointer_released(pane.origin.x + 10.0, pane.origin.y + 10.0);
        let editor = runtime
            .focused()
            .expect("a press on the pane holds the keys");

        // the ask opens: the alert takes the keys, and holds them itself
        desk.open.set(true);
        let result = lay();
        let alert = result.overlays[0].path.clone();
        assert_eq!(
            runtime.focused(),
            Some(alert.clone()),
            "the alert holds the keyboard"
        );
        assert!(!runtime.focus_takes_text(), "and types nothing");
        assert!(
            !runtime.key_stroke(KeyPattern::key(Key::Enter)).handled,
            "no box under the ask hears a stroke",
        );
        lay();
        assert_eq!(
            runtime.focused(),
            Some(alert),
            "it keeps them from pass to pass"
        );

        // answered: the keys go home
        desk.open.set(false);
        lay();
        assert_eq!(
            runtime.focused(),
            Some(editor),
            "the lent keyboard went back"
        );

        // nobody held them: nobody is owed them
        runtime.blur();
        desk.open.set(true);
        lay();
        assert!(
            runtime.focused().is_some(),
            "the ask takes a free keyboard too"
        );
        desk.open.set(false);
        lay();
        assert_eq!(runtime.focused(), None, "and owes it to nobody");
    }

    /// A modal question closes what floated over the page: a dropdown left
    /// open closes through its OWN dismissal the pass the ask opens, so
    /// nothing transient stands beside the alert or stays clickable above
    /// its floor — the way a system alert closes the menus.
    #[test]
    fn an_alert_closes_the_popovers_floating_over_the_page() {
        use crate::layout::{AlertSpec, OverlaySurface, Proposal, Side, Size};

        const WINDOW: Size = Size {
            width: 800.0,
            height: 600.0,
        };

        #[derive(Clone, Copy)]
        struct Page {
            menu: State<bool>,
            asking: State<bool>,
            dismissed: State<i32>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let dismissed = self.dismissed;
                text("Theme")
                    .frame(80.0, 24.0)
                    .popover_on_dismiss(
                        self.menu.binding(),
                        Side::Bottom,
                        move || dismissed.add(1),
                        |_| erased(text("Islands Dark").frame(120.0, 60.0)),
                    )
                    .frame(WINDOW.width, WINDOW.height)
                    .alert(
                        self.asking.binding(),
                        AlertSpec::new("Delete", 300.0),
                        |_| erased(text("Delete the file?").frame(200.0, 60.0)),
                    )
            }
        }

        let runtime = Runtime::new();
        let page = Page {
            menu: State::new(true),
            asking: State::new(false),
            dismissed: State::new(0),
        };
        let open = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert_eq!(open.overlays.len(), 1, "the dropdown floats over the page");

        page.asking.set(true);
        let asked = runtime.settled_layout(&page, Proposal::exact(WINDOW));
        assert!(!page.menu.get(), "the ask closed the dropdown");
        assert_eq!(
            page.dismissed.get(),
            1,
            "through the dropdown's own dismissal"
        );
        assert_eq!(asked.overlays.len(), 1, "and the alert stands alone");
        assert!(matches!(
            asked.overlays[0].surface,
            OverlaySurface::Alert(_)
        ));
    }

    #[test]
    fn a_modal_covers_what_it_paints_over_and_not_the_window() {
        use crate::layout::{Proposal, Size};

        // the sheet hangs on the HEADER of a column, so the list below
        // is placed after it — drawn ON TOP of the card, not behind it
        #[derive(Clone, Copy)]
        struct Misplaced {
            open: State<bool>,
        }

        impl Component for Misplaced {
            fn body(self) -> impl View {
                vstack((
                    text("header")
                        .frame(400.0, 40.0)
                        .sheet(self.open.binding(), move |_| {
                            erased(text("panel").frame(120.0, 80.0))
                        }),
                    scroll(text("list").frame(400.0, 4000.0)).id("list"),
                ))
            }
        }

        let stage = Misplaced {
            open: State::new(true),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&stage);
        let result = runtime.layout(
            &stage,
            Proposal::exact(Size {
                width: 400.0,
                height: 300.0,
            }),
        );
        let list = result
            .scrolls
            .iter()
            .find(|region| region.path.ends_with("[list]"))
            .expect("the list is a region")
            .path
            .clone();

        // and so it still answers. "Covers" is paint: a thing drawn on
        // top of a modal was never behind it, and pretending otherwise
        // would make capture depend on nothing the reader can see.
        // A sheet that means to be modal to a scene hangs over that
        // scene — this shape is the honest edge of the law, not a hole
        // in it.
        assert!(
            runtime.wheel(200.0, 200.0, 0.0, -60.0),
            "drawn after the sheet, so not covered"
        );
        assert!(runtime.scroll_offset(&list).y > 0.0);
    }

    #[test]
    fn a_nested_region_still_beats_the_one_around_it() {
        use crate::layout::{Point, Proposal, Size};

        #[derive(Clone, Copy)]
        struct Nest;

        impl Component for Nest {
            fn body(self) -> impl View {
                scroll(vstack((
                    text("head").frame(300.0, 50.0),
                    scroll(text("inner").frame(280.0, 900.0))
                        .id("inner")
                        .frame(300.0, 100.0),
                    text("tail").frame(300.0, 2000.0),
                )))
                .id("outer")
            }
        }

        let runtime = Runtime::new();
        runtime.render_stable(&Nest);
        let result = runtime.layout(
            &Nest,
            Proposal::exact(Size {
                width: 300.0,
                height: 300.0,
            }),
        );
        let find = |suffix: &str| {
            result
                .scrolls
                .iter()
                .find(|r| r.path.ends_with(suffix))
                .expect("region")
                .clone()
        };
        let (outer, inner) = (find("[outer]"), find("[inner]"));
        let (x, y) = (150.0, inner.frame.origin.y + 50.0);
        assert!(outer.frame.contains(x, y), "the outer runs under the inner");

        // a child paints over its parent, so the same rule that puts a
        // layer above what it covers puts the inner list above the page
        // it sits in — nothing here needs a second law
        assert!(runtime.wheel(x, y, 0.0, -60.0));
        assert!(
            runtime.scroll_offset(&inner.path).y > 0.0,
            "the inner list takes it"
        );
        assert_eq!(
            runtime.scroll_offset(&outer.path),
            Point::ZERO,
            "the page around it holds still"
        );

        // and where only the outer travels, the outer answers
        assert!(runtime.wheel(150.0, 20.0, 0.0, -60.0));
        assert!(runtime.scroll_offset(&outer.path).y > 0.0);
    }

    #[test]
    fn a_named_family_travels_to_the_engine_and_names_only_the_face() {
        use crate::layout::{Proposal, Size};
        use crate::text_engine::{Family, FontPatch, LineMetrics, TextRaster, Weight};

        // the table: one number per name, for the life of the process
        let menlo = Family::named("Menlo");
        assert_eq!(
            menlo,
            Family::named("Menlo"),
            "the same name is the same face"
        );
        assert_ne!(menlo, Family::named("Georgia"));
        assert_eq!(menlo.name().as_deref(), Some("Menlo"));
        assert_eq!(
            Family::SYSTEM.name(),
            None,
            "the system's face has no name of its own"
        );
        assert_eq!(
            Family::named(""),
            Family::SYSTEM,
            "and no name IS the system's face"
        );

        // two families are two cache keys — one raster must never
        // answer for the other
        let base = FontSpec::DEFAULT;
        assert_ne!(base.family("Menlo").key(), base.family("Georgia").key());

        // the patch names ONLY the face: a size and a weight on either
        // side of it survive, like every other font modifier
        let over = FontSpec {
            size: 11.0,
            weight: Weight::Bold,
            ..base
        };
        let patched = FontPatch {
            family: Some(menlo),
            ..FontPatch::default()
        }
        .apply_over(over);
        assert_eq!(patched.family, menlo);
        assert_eq!(patched.size, 11.0, "the size around it survives");
        assert_eq!(patched.weight, Weight::Bold, "and the weight");

        // and it reaches the engine through the scene: this one gives
        // the named family twice the room, so the frame says whether
        // the face crossed the border
        struct ByFamily;
        impl TextEngine for ByFamily {
            fn measure_line(&self, text: &str, font: &FontSpec) -> LineMetrics {
                let wide = font.family.name().is_some_and(|name| &*name == "Menlo");
                LineMetrics {
                    width: text.chars().count() as f64 * if wide { 20.0 } else { 10.0 },
                    ascent: 15.0,
                    descent: 5.0,
                }
            }
            fn raster_line(
                &self,
                _text: &str,
                _font: &FontSpec,
                _color: Color,
                _scale: usize,
            ) -> Option<TextRaster> {
                None
            }
        }

        let runtime = Runtime::new().text_engine(Rc::new(ByFamily));
        let plain = runtime.layout(&text("abcd"), Proposal::unspecified());
        assert_eq!(
            plain.size,
            Size {
                width: 40.0,
                height: 20.0
            }
        );
        let named = runtime.layout(&text("abcd").font_family("Menlo"), Proposal::unspecified());
        assert_eq!(
            named.size,
            Size {
                width: 80.0,
                height: 20.0
            },
            "the face crossed"
        );

        // the roster is the ENGINE's word, and an engine with one face
        // answers nothing rather than making a name up
        assert!(runtime.font_families().is_empty());
    }

    #[test]
    fn font_style_inherits_and_overrides() {
        use crate::layout::{DrawCommand, Proposal};

        let runtime = Runtime::new();
        let view = vstack((text("big"), text("small").font(Font::Caption))).font(Font::Title);
        let result = runtime.layout(&view, Proposal::unspecified());

        let sizes: Vec<f64> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine { font, .. } => Some(font.size),
                _ => None,
            })
            .collect();
        assert_eq!(
            sizes,
            vec![22.0, 10.0],
            "Title inherited; Caption wins in the child"
        );
    }

    #[test]
    fn a_size_off_the_scale_keeps_the_rest_of_the_font() {
        use crate::layout::{DrawCommand, Proposal};
        use crate::text_engine::Weight;

        let runtime = Runtime::new();
        // 9pt and 26pt are not on the preset scale; the weight still
        // comes from the font around each one
        let view = vstack((
            text("badge").font_size(9.0).bold(),
            text("mark").font_size(26.0),
        ));
        let result = runtime.layout(&view, Proposal::unspecified());

        let fonts: Vec<(f64, Weight)> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::TextLine { font, .. } => Some((font.size, font.weight)),
                _ => None,
            })
            .collect();
        assert_eq!(fonts, vec![(9.0, Weight::Bold), (26.0, Weight::Regular)]);
    }

    #[cfg(feature = "canvas")]
    #[test]
    fn a_box_rounds_only_the_corners_it_names() {
        use crate::layout::{Color, Corners, DrawCommand, Proposal, Size};

        // one number still spreads to four — every call that had a
        // radius means exactly what it meant
        assert_eq!(Corners::from(8.0), Corners::all(8.0));
        assert_eq!(Corners::all(8.0).uniform(), Some(8.0));
        assert_eq!(Corners::top(6.0).uniform(), None);

        let runtime = Runtime::new();
        let view = vstack((
            empty()
                .frame(40.0, 20.0)
                .background_color(Color::hex(0x112233))
                .corner_radius(Corners::top(6.0)),
            empty()
                .frame(40.0, 20.0)
                .background_color(Color::hex(0x112233)),
            empty()
                .frame(40.0, 20.0)
                .background_color(Color::hex(0x112233))
                .corner_radius(Corners::bottom(6.0)),
        ));
        let result = runtime.layout(&view, Proposal::unspecified());
        let radii: Vec<Corners> = result
            .display
            .iter()
            .filter_map(|command| match command {
                DrawCommand::FillRect { corner_radius, .. } => Some(*corner_radius),
                _ => None,
            })
            .collect();
        assert_eq!(
            radii,
            vec![Corners::top(6.0), Corners::ZERO, Corners::bottom(6.0)],
            "the band carries the corners that END it, and no others",
        );

        // and the pixels agree: the first band's TOP corner is bitten
        // out while its BOTTOM one is square, so the two bands meet on
        // a full edge
        let sheet = Corners {
            top_left: 6.0,
            top_right: 6.0,
            bottom_right: 0.0,
            bottom_left: 0.0,
        };
        let band = empty()
            .frame(40.0, 20.0)
            .background_color(Color::BLACK)
            .corner_radius(sheet)
            .padding_length(4.0);
        let bitmap = runtime.paint(
            &band,
            Size {
                width: 48.0,
                height: 28.0,
            },
        );
        let ink = |x: usize, y: usize| bitmap.pixel(x, y) != bitmap.pixel(47, 27);
        assert!(!ink(4, 4), "the top left corner is cut away");
        assert!(!ink(43, 4), "so is the top right");
        assert!(
            ink(4, 23),
            "the bottom left is SQUARE — the band continues below"
        );
        assert!(ink(43, 23), "and so is the bottom right");
    }

    #[test]
    fn the_paint_knows_the_screen_scale_and_can_land_on_a_whole_pixel() {
        use crate::custom::custom;
        use crate::custom::{CustomElement, Metrics, PaintCtx, Painter};
        use crate::layout::{Point, Proposal, Rect, Size};
        use std::cell::Cell;
        use std::rc::Rc;

        // a box made of parts that TOUCH: the app puts the shared edge
        // on a whole physical pixel, which needs the screen's scale
        struct Bands {
            seen: Rc<Cell<f64>>,
        }

        impl CustomElement for Bands {
            fn measure(&self, proposal: Proposal, _metrics: &Metrics) -> Size {
                Size {
                    width: proposal.width.unwrap_or(0.0),
                    height: proposal.height.unwrap_or(0.0),
                }
            }

            fn paint(&self, ctx: &PaintCtx, painter: &mut Painter) {
                self.seen.set(ctx.scale);
                // the hairline the product wants: ONE physical pixel,
                // whatever the screen is worth
                let top = ctx.snap(4.0);
                painter.fill(
                    Rect {
                        origin: Point { x: 0.0, y: top },
                        size: Size {
                            width: ctx.size().width,
                            height: 1.0 / ctx.scale,
                        },
                    },
                    crate::layout::Color::BLACK,
                );
            }
        }

        #[derive(Clone, Copy)]
        struct Sheet {
            seen: &'static std::thread::LocalKey<Rc<Cell<f64>>>,
        }

        thread_local! {
            static SEEN: Rc<Cell<f64>> = Rc::new(Cell::new(0.0));
        }

        impl Component for Sheet {
            fn body(self) -> impl View {
                custom(Bands {
                    seen: self.seen.with(Rc::clone),
                })
            }
        }

        let sheet = Sheet { seen: &SEEN };
        let runtime = Runtime::new();
        runtime.render_stable(&sheet);
        let size = Size {
            width: 16.0,
            height: 16.0,
        };

        // no shell said anything: one point is one pixel
        let plain = runtime.paint(&sheet, size);
        assert_eq!(SEEN.with(|seen| seen.get()), 1.0, "the default scale is 1");
        let rows = |bitmap: &crate::raster::Bitmap, height: usize| {
            (0..height)
                .filter(|&y| bitmap.pixel(0, y) != bitmap.pixel(0, 0))
                .count()
        };
        assert_eq!(rows(&plain, 16), 1, "a hairline is one row at 1x");

        // a retina screen: the SAME code paints a thinner line, still
        // exactly one physical row — the half point of sharpness the
        // app cannot ask for without the number
        let retina = runtime.paint_at_scale(&sheet, size, 2);
        assert_eq!(
            SEEN.with(|seen| seen.get()),
            2.0,
            "the shell's scale reaches the paint"
        );
        assert_eq!(retina.height(), 32, "the bitmap is physical");
        assert_eq!(rows(&retina, 32), 1, "still one row, now half a point tall");
        // and it starts where the snap put it: 4pt is physical row 8
        assert_ne!(
            retina.pixel(0, 8),
            retina.pixel(0, 0),
            "the band opens on the snapped row"
        );
        assert_eq!(
            retina.pixel(0, 9),
            retina.pixel(0, 0),
            "and closes after ONE row"
        );
    }

    #[test]
    fn a_snapped_box_keeps_the_edge_two_neighbours_share() {
        use crate::custom::{Metrics, PaintCtx};
        use crate::layout::{Point, Rect, Size};
        use crate::text_engine::{FontSpec, MeasureCache, PixelFont};

        let engine = PixelFont;
        let cache = MeasureCache::default();
        let ctx = PaintCtx {
            overlay_layered: false,
            frame: Rect {
                origin: Point::ZERO,
                size: Size {
                    width: 100.0,
                    height: 100.0,
                },
            },
            visible: Rect {
                origin: Point::ZERO,
                size: Size {
                    width: 100.0,
                    height: 100.0,
                },
            },
            metrics: Metrics::new(&engine, &cache, FontSpec::DEFAULT),
            focused: false,
            caret_visible: false,
            phase: 0.0,
            scale: 2.0,
            touch: false,
            direction: LayoutDirection::LeftToRight,
            anchor: None,
        };

        // the product's own line, `(v * scale).round() / scale`
        assert_eq!(ctx.snap(10.4), 10.5, "a retina screen keeps the half point");
        assert_eq!(ctx.snap(10.1), 10.0);

        // the LAW of a figure made of parts: snapping moves EDGES, so
        // two boxes that shared one still do. Snapping the size instead
        // would open a gap here — a translucent tint would show it.
        let top = Rect {
            origin: Point { x: 0.0, y: 0.0 },
            size: Size {
                width: 20.0,
                height: 10.4,
            },
        };
        let bottom = Rect {
            origin: Point { x: 0.0, y: 10.4 },
            size: Size {
                width: 20.0,
                height: 9.6,
            },
        };
        let top = ctx.snap_rect(top);
        let bottom = ctx.snap_rect(bottom);
        assert_eq!(
            top.origin.y + top.size.height,
            bottom.origin.y,
            "the seam stays ONE edge",
        );
        assert_eq!(bottom.origin.y, 10.5, "and it sits on a whole pixel");
    }

    #[test]
    fn paint_puts_ink_where_the_layout_put_the_text() {
        use crate::layout::Size;

        #[derive(Clone, Copy)]
        struct Badge {
            n: State<i32>,
        }

        impl Component for Badge {
            fn body(self) -> impl View {
                text(format!("n: {}", self.n.get()))
            }
        }

        let badge = Badge { n: State::new(0) };
        let runtime = Runtime::new();
        runtime.render_stable(&badge);

        let size = Size {
            width: 64.0,
            height: 16.0,
        };
        let bitmap = runtime.paint(&badge, size);

        let white = bitmap.pixel(63, 15).unwrap();
        let ink_count = |bitmap: &crate::raster::Bitmap| {
            (0..16)
                .flat_map(|y| (0..64).map(move |x| (x, y)))
                .filter(|&(x, y)| bitmap.pixel(x, y) != Some(white))
                .count()
        };
        let before = ink_count(&bitmap);
        assert!(before > 0, "the text paints ink");

        // the state changes → incremental re-render → the bitmap changes with it
        badge.n.set(42);
        let after = ink_count(&runtime.paint(&badge, size));
        assert!(after > before, "\"n: 42\" has more ink than \"n: 0\"");
    }

    #[test]
    fn state_and_binding_read_through_get() {
        let state = State::new(7);
        assert_eq!(state.get(), 7);

        let binding = state.binding();
        binding.set(9);
        assert_eq!(binding.get(), 9);
        assert_eq!(state.get(), 9);
    }

    #[test]
    fn tuples_option_and_one_of_compose_statically() {
        #[derive(Clone)]
        struct Row;

        impl Component for Row {
            fn body(self) -> impl View {
                // Option None does not print; Either/OneOf pick the arm at
                // compile time — the type is the sum, the discriminant is runtime
                vstack((
                    None::<Text>,
                    text("kept"),
                    Either::<Text, Text>::First(text("first")),
                    OneOf3::<Text, Text, Text>::C(text("third")),
                ))
            }
        }

        let printed = Runtime::new().render_stable(&Row);
        assert!(printed.contains("Row"));
        assert!(printed.contains("Text(\"kept\")"));
        assert!(printed.contains("Text(\"first\")"));
        assert!(printed.contains("Text(\"third\")"));
        assert!(!printed.contains("TupleView"));
    }

    #[test]
    fn scroll_target_reveals_the_selection_and_leaves_the_wheel_alone() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Rows {
            selected: State<usize>,
        }

        impl Component for Rows {
            fn body(self) -> impl View {
                let items: Vec<usize> = (0..10).collect();
                let selected = self.selected.get();
                list(
                    items,
                    |index| format!("row{index}"),
                    |index| text(format!("r{index}")),
                )
                .scroll_target(format!("row{selected}"))
            }
        }

        // 10 rows × 16px in an 48px viewport: three rows visible
        let viewport = Proposal::exact(Size {
            width: 120.0,
            height: 48.0,
        });
        let rows = Rows {
            selected: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.settle(&rows);
        let result = runtime.layout(&rows, viewport);
        let region = result.scrolls.first().expect("scroll region").path.clone();
        assert_eq!(
            runtime.scroll_offset(&region).y,
            0.0,
            "row0 already visible: no scroll"
        );

        // selection jumps below the fold: the region follows, bottom-aligned
        rows.selected.set(8);
        runtime.settle(&rows);
        runtime.layout(&rows, viewport);
        let offset = runtime.scroll_offset(&region).y;
        assert_eq!(
            offset,
            8.0 * 16.0 + 16.0 - 48.0,
            "row8 bottom-aligned into view"
        );

        // the wheel is sovereign while the target stays put
        runtime.wheel(60.0, 24.0, 0.0, 30.0);
        let wheeled = runtime.scroll_offset(&region).y;
        assert_ne!(wheeled, offset, "the wheel moved the region");
        runtime.layout(&rows, viewport);
        assert_eq!(
            runtime.scroll_offset(&region).y,
            wheeled,
            "an unchanged target never drags the wheel back"
        );

        // target changes again: reveal wins again
        rows.selected.set(0);
        runtime.settle(&rows);
        runtime.layout(&rows, viewport);
        assert_eq!(
            runtime.scroll_offset(&region).y,
            0.0,
            "row0 top-aligned back into view"
        );
    }

    #[test]
    fn horizontal_scroll_target_reveals_tabs_without_fighting_the_wheel() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Tabs {
            selected: State<usize>,
        }

        #[derive(Clone, Copy)]
        struct Tab(usize);

        impl Component for Tab {
            fn body(self) -> impl View {
                text(format!("tab {}", self.0)).frame(64.0, 24.0)
            }
        }

        impl Component for Tabs {
            fn body(self) -> impl View {
                scroll(
                    for_each(
                        (0..10).collect::<Vec<_>>(),
                        |index| format!("tab{index}"),
                        |index| Tab(*index),
                    )
                    .horizontal()
                    .spacing(0.0),
                )
                .horizontal()
                .scroll_target(format!("tab{}", self.selected.get()))
            }
        }

        let viewport = Proposal::exact(Size {
            width: 120.0,
            height: 24.0,
        });
        let tabs = Tabs {
            selected: State::new(0),
        };
        let runtime = Runtime::new();
        let layout = runtime.settled_layout(&tabs, viewport);
        let region = layout.scrolls[0].path.clone();
        assert_eq!(runtime.scroll_offset(&region).x, 0.0);
        tabs.selected.set(8);
        runtime.settled_layout(&tabs, viewport);
        assert_eq!(runtime.scroll_offset(&region).x, 9.0 * 64.0 - 120.0);
        runtime.wheel(60.0, 12.0, 30.0, 0.0);
        let wheeled = runtime.scroll_offset(&region);
        assert_ne!(wheeled.x, 456.0);
        runtime.settled_layout(&tabs, viewport);
        assert_eq!(runtime.scroll_offset(&region), wheeled);
        tabs.selected.set(0);
        runtime.settled_layout(&tabs, viewport);
        assert_eq!(runtime.scroll_offset(&region).x, 0.0);
        assert_eq!(runtime.scroll_offset(&region).y, 0.0);
    }

    #[test]
    fn auto_focus_takes_the_keyboard_once_and_respects_blur() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone, Copy)]
        struct Form {
            name: State<String>,
        }

        impl Component for Form {
            fn body(self) -> impl View {
                text_field("Your name", self.name.binding())
                    .monospaced()
                    .auto_focus()
            }
        }

        let viewport = Proposal::exact(Size {
            width: 200.0,
            height: 60.0,
        });
        let form = Form {
            name: State::new(String::new()),
        };
        let runtime = Runtime::new();
        runtime.settle(&form);
        runtime.layout(&form, viewport);
        let path = runtime
            .focused()
            .expect("first appearance focuses the field");

        // typing goes straight in — the field already owns the keyboard
        assert!(runtime.key(EditCommand::Insert("d".into())).applied);
        assert_eq!(form.name.get(), "d");

        // a user blur is final: the next frames never steal focus back
        runtime.blur();
        runtime.settle(&form);
        runtime.layout(&form, viewport);
        assert_eq!(
            runtime.focused(),
            None,
            "auto focus fires once per identity"
        );
        let _ = path;
    }

    #[test]
    fn scoped_bindings_answer_only_while_their_context_is_mounted() {
        use crate::layout::{Proposal, Size};

        const CLOSE: ActionId = ActionId("palette.close");
        const GLOBAL: ActionId = ActionId("app.global");

        #[derive(Clone, Copy)]
        struct App {
            palette_open: State<bool>,
        }

        impl Component for App {
            fn body(self) -> impl View {
                let palette = self
                    .palette_open
                    .get()
                    .then(|| text("palette").key_context("palette"));
                vstack!(text("app"), palette)
            }
        }

        let viewport = Proposal::exact(Size {
            width: 200.0,
            height: 100.0,
        });
        let app = App {
            palette_open: State::new(false),
        };
        let runtime = Runtime::new();
        let escape = KeyPattern::key(Key::Escape);
        runtime.bind(escape, GLOBAL);
        runtime.bind_in("palette", escape, CLOSE);

        // palette closed: the scoped binding is silent, the global answers
        runtime.settle(&app);
        runtime.layout(&app, viewport);
        assert_eq!(
            runtime.match_key(&escape),
            Some(GLOBAL),
            "context down, global wins"
        );

        // palette mounts: its binding takes the same key over the global
        app.palette_open.set(true);
        runtime.settle(&app);
        runtime.layout(&app, viewport);
        assert_eq!(
            runtime.match_key(&escape),
            Some(CLOSE),
            "mounted context wins the key"
        );

        // palette unmounts: the sweep deactivates the context
        app.palette_open.set(false);
        runtime.settle(&app);
        runtime.layout(&app, viewport);
        assert_eq!(
            runtime.match_key(&escape),
            Some(GLOBAL),
            "unmounted context goes quiet"
        );
    }

    /// The agent's Escape: the composer sits in a dock that is open
    /// beside the editor. Its chain — deny the oldest request, interrupt
    /// the turn — must run for an Escape given IN the composer and never
    /// for one given in the editor, although both are mounted.
    #[test]
    fn a_focused_context_answers_only_while_the_keyboard_is_inside_it() {
        use crate::layout::{Proposal, Size};

        const DENY: ActionId = ActionId("agent.escape");
        const EDITOR_ESCAPE: ActionId = ActionId("editor.escape");

        #[derive(Clone, Copy)]
        struct Bench {
            code: State<String>,
            prompt: State<String>,
        }

        impl Component for Bench {
            fn body(self) -> impl View {
                vstack!(
                    text_field("code", self.code.binding()).id("editor"),
                    vstack!(
                        text("Agent"),
                        text_field("ask", self.prompt.binding()).id("composer")
                    )
                    .key_context_focused("agent")
                    .key_context("dock"),
                )
            }
        }

        let viewport = Proposal::exact(Size {
            width: 400.0,
            height: 200.0,
        });
        let bench = Bench {
            code: State::new(String::new()),
            prompt: State::new(String::new()),
        };
        let runtime = Runtime::new();
        let escape = KeyPattern::key(Key::Escape);
        runtime.bind(escape, EDITOR_ESCAPE);
        runtime.bind_in("agent", escape, DENY);
        runtime.settle(&bench);
        runtime.layout(&bench, viewport);

        assert_eq!(
            runtime.match_key(&escape),
            Some(EDITOR_ESCAPE),
            "nobody holds the keyboard"
        );
        assert_eq!(
            runtime.active_contexts(),
            vec!["dock"],
            "mounted, and nothing more"
        );

        assert!(runtime.focus_named("editor"));
        assert_eq!(
            runtime.match_key(&escape),
            Some(EDITOR_ESCAPE),
            "the editor's Escape is its own"
        );
        assert_eq!(runtime.active_contexts(), vec!["dock"]);

        assert!(runtime.focus_named("composer"));
        assert_eq!(
            runtime.match_key(&escape),
            Some(DENY),
            "the composer's Escape runs the chain"
        );
        assert_eq!(
            runtime.active_contexts(),
            vec!["agent", "dock"],
            "declared on one view, in order"
        );

        runtime.blur();
        assert_eq!(
            runtime.match_key(&escape),
            Some(EDITOR_ESCAPE),
            "a blur takes the chain away"
        );
    }

    /// The key-context debugger's door: every stroke the keymap reads,
    /// with the contexts in force and what it resolved to.
    #[test]
    fn a_key_sink_hears_the_stroke_its_contexts_and_its_answer() {
        use std::cell::RefCell;
        use std::rc::Rc;

        use crate::action::{KeyMatch, KeyReport, Stroke};
        use crate::layout::{Proposal, Size};

        const CLOSE: ActionId = ActionId("palette.close");
        const KEYMAP: ActionId = ActionId("workbench.keymap");

        #[derive(Clone, Copy)]
        struct App;

        impl Component for App {
            fn body(self) -> impl View {
                vstack!(text("bench"), text("palette").key_context("palette"))
                    .key_context("workbench")
            }
        }

        let runtime = Runtime::new();
        let escape = KeyPattern::key(Key::Escape);
        let k = KeyPattern::command(Key::Char('k'));
        let s_key = KeyPattern::command(Key::Char('s'));
        runtime.bind_in("palette", escape, CLOSE);
        runtime.bind_sequence(&[k, s_key], KEYMAP);
        runtime.settle(&App);
        runtime.layout(
            &App,
            Proposal::exact(Size {
                width: 200.0,
                height: 100.0,
            }),
        );
        let heard: Rc<RefCell<Vec<KeyReport>>> = Rc::default();
        {
            let heard = Rc::clone(&heard);
            runtime.observe_keys(move |report| heard.borrow_mut().push(report.clone()));
        }

        let _ = runtime.chord(escape);
        let _ = runtime.chord(k);
        let _ = runtime.chord(s_key);
        let _ = runtime.chord(KeyPattern::key(Key::F(12)));

        let heard = heard.borrow();
        let answers: Vec<KeyMatch> = heard.iter().map(|report| report.matched).collect();
        assert_eq!(
            answers,
            [
                KeyMatch::Action(CLOSE),
                KeyMatch::Pending,
                KeyMatch::Action(KEYMAP),
                KeyMatch::None
            ],
        );
        assert_eq!(heard[0].stroke, Stroke::from(escape));
        assert_eq!(
            heard[0].contexts,
            vec!["workbench", "palette"],
            "outermost first"
        );
    }

    #[test]
    fn a_sequence_holds_the_keyboard_until_the_second_stroke() {
        use crate::action::KeyMatch;
        use crate::layout::{Proposal, Size};

        const KEYMAP: ActionId = ActionId("workbench.open_keymap");
        const QUICK_DOC: ActionId = ActionId("editor.quick_doc");
        const LONE_K: ActionId = ActionId("app.lone_k");
        const SAVE: ActionId = ActionId("app.save");
        const ZEN: ActionId = ActionId("editor.zen");

        #[derive(Clone, Copy)]
        struct App {
            editing: State<bool>,
        }

        impl Component for App {
            fn body(self) -> impl View {
                let editor = self
                    .editing
                    .get()
                    .then(|| text("code").key_context("editor"));
                vstack!(text("bench"), editor)
            }
        }

        let viewport = Proposal::exact(Size {
            width: 200.0,
            height: 100.0,
        });
        let app = App {
            editing: State::new(false),
        };
        let runtime = Runtime::new();
        runtime.settle(&app);
        runtime.layout(&app, viewport);

        let k = KeyPattern::command(Key::Char('k'));
        let s_key = KeyPattern::command(Key::Char('s'));
        let i = KeyPattern::command(Key::Char('i'));
        let x = KeyPattern::command(Key::Char('x'));
        let escape = KeyPattern::key(Key::Escape);

        runtime.bind_sequence(&[k, s_key], KEYMAP);
        runtime.bind_sequence_in("editor", &[k, i], QUICK_DOC);
        runtime.bind(s_key, SAVE);
        // a single stroke that is also a PREFIX waits: the sequence wins
        // while it can, and the stroke alone runs when the wait ends
        runtime.bind(k, LONE_K);
        let lone = Rc::new(std::cell::Cell::new(0));
        {
            let lone = Rc::clone(&lone);
            runtime.on_action(LONE_K, move || lone.set(lone.get() + 1));
        }

        // the first stroke fires nothing and is spent — the keyboard is
        // held, and a which-key panel can read what is on offer
        assert_eq!(runtime.chord(k), KeyMatch::Pending);
        assert_eq!(runtime.pending_chord(), vec![k]);
        // the second completes it
        assert_eq!(runtime.chord(s_key), KeyMatch::Action(KEYMAP));
        assert!(
            runtime.pending_chord().is_empty(),
            "and the sequence is over"
        );

        // that same second stroke on its OWN is the single binding
        assert_eq!(runtime.chord(s_key), KeyMatch::Action(SAVE));

        // a sequence that leads nowhere UNWINDS: the prefix means what it
        // means alone — here the single binding, which runs — and the
        // stroke after it is offered again, fresh. It is spent here
        // because it was answered there.
        assert_eq!(runtime.chord(k), KeyMatch::Pending);
        assert_eq!(
            lone.get(),
            0,
            "nothing runs while the sequence can still complete"
        );
        assert_eq!(runtime.chord(x), KeyMatch::Pending);
        assert_eq!(
            lone.get(),
            1,
            "the dead end gave the prefix its own meaning"
        );
        assert!(runtime.pending_chord().is_empty());

        // Escape is the way out, and it CONSUMES — a chord abandoned
        // must not also close the palette standing behind it
        assert_eq!(runtime.chord(k), KeyMatch::Pending);
        assert_eq!(runtime.chord(escape), KeyMatch::Pending);
        assert!(runtime.pending_chord().is_empty());
        // with nothing in the air, Escape is the app's again
        runtime.bind(escape, ZEN);
        assert_eq!(runtime.chord(escape), KeyMatch::Action(ZEN));

        // the hand leaving for the pointer drops it too
        assert_eq!(runtime.chord(k), KeyMatch::Pending);
        runtime.pointer_pressed(10.0, 10.0);
        assert!(runtime.pending_chord().is_empty(), "a press ends the chord");

        // and the slow clock ages it out: the SECOND tick ends the wait,
        // the tooltip's own idiom — and the prefix alone runs then
        assert_eq!(runtime.chord(k), KeyMatch::Pending);
        assert!(!runtime.chord_tick(), "one tick only ages it");
        assert!(
            runtime.slow_tick_needed(),
            "a pending chord needs its second tick"
        );
        assert_eq!(runtime.pending_chord(), vec![k]);
        assert!(runtime.chord_tick(), "the second lets the keyboard go");
        assert!(runtime.pending_chord().is_empty());
        assert_eq!(
            lone.get(),
            2,
            "and the wait ending is the stroke's own meaning, not its loss"
        );
        assert!(!runtime.chord_tick(), "and an empty hand ticks for free");
        runtime.collect_garbage();
        assert!(
            !runtime.slow_tick_needed(),
            "an expired chord has no clock work"
        );

        // a scoped sequence answers only while its context is mounted
        assert_eq!(runtime.chord(k), KeyMatch::Pending);
        assert_eq!(
            runtime.chord(i),
            KeyMatch::Pending,
            "the editor is not up: a dead end, unwound"
        );
        assert_eq!(lone.get(), 3, "and the prefix ran on its own");
        app.editing.set(true);
        runtime.settle(&app);
        runtime.layout(&app, viewport);
        assert_eq!(runtime.chord(k), KeyMatch::Pending);
        assert_eq!(runtime.chord(i), KeyMatch::Action(QUICK_DOC));

        // and emptying the table takes the sequences with it
        runtime.clear_bindings();
        assert_eq!(runtime.chord(k), KeyMatch::None, "no prefix left to hold");
        assert!(runtime.pending_chord().is_empty());
    }

    /// The sink hears every move of the sequence: the stroke that opens
    /// it, the one that ends it (an action or a dead end), Escape, and the
    /// slow tick — and hears nothing about a plain stroke that started
    /// nothing.
    #[test]
    fn a_chord_sink_hears_every_change_of_the_sequence() {
        use std::cell::RefCell;
        use std::rc::Rc;

        use crate::action::KeyMatch;
        const KEYMAP: ActionId = ActionId("open keymap");
        const SAVE: ActionId = ActionId("save");
        let runtime = Runtime::new();
        let k = KeyPattern::command(Key::Char('k'));
        let s_key = KeyPattern::command(Key::Char('s'));
        let x = KeyPattern::command(Key::Char('x'));
        runtime.bind_sequence(&[k, s_key], KEYMAP);
        runtime.bind(s_key, SAVE);
        let heard: Rc<RefCell<Vec<Vec<KeyPattern>>>> = Rc::default();
        let sink = Rc::clone(&heard);
        runtime.observe_chord(move |pending| sink.borrow_mut().push(pending.to_vec()));

        assert_eq!(runtime.chord(s_key), KeyMatch::Action(SAVE));
        assert!(
            heard.borrow().is_empty(),
            "a plain stroke opens nothing, and says nothing"
        );

        assert_eq!(runtime.chord(k), KeyMatch::Pending);
        assert_eq!(heard.borrow().as_slice(), [vec![k]], "the opener is heard");
        assert_eq!(runtime.chord(s_key), KeyMatch::Action(KEYMAP));
        assert_eq!(
            heard.borrow().last().map(Vec::len),
            Some(0),
            "the end is heard as empty"
        );

        assert_eq!(runtime.chord(k), KeyMatch::Pending);
        assert_eq!(
            runtime.chord(x),
            KeyMatch::Pending,
            "a dead end unwinds, and its stroke is spent"
        );
        assert_eq!(
            heard.borrow().last().map(Vec::len),
            Some(0),
            "a dead end too"
        );

        assert_eq!(runtime.chord(k), KeyMatch::Pending);
        let _ = runtime.chord_tick();
        assert_eq!(heard.borrow().last(), Some(&vec![k]), "one tick keeps it");
        assert!(runtime.chord_tick());
        assert_eq!(
            heard.borrow().last().map(Vec::len),
            Some(0),
            "the second lets go, and says so"
        );
    }

    /// The ⌘P cycle in miniature: the finder opens under a held command,
    /// a second ⌘P walks the list, and LETTING GO of the command key is
    /// what confirms — an event no stroke carries.
    #[test]
    fn letting_go_of_command_confirms_a_cycling_finder() {
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;

        use crate::action::Modifiers;
        const FINDER: ActionId = ActionId("finder.open_or_cycle");
        let runtime = Runtime::new();
        runtime.bind(KeyPattern::command(Key::Char('p')), FINDER);
        let selected = Rc::new(Cell::new(None::<usize>));
        let opened: Rc<RefCell<Vec<usize>>> = Rc::default();
        {
            let selected = Rc::clone(&selected);
            runtime.on_action(FINDER, move || {
                selected.set(Some(selected.get().map_or(0, |line| line + 1)));
            });
        }
        {
            let (selected, opened) = (Rc::clone(&selected), Rc::clone(&opened));
            runtime.observe_modifiers(move |was, now| {
                if was.command
                    && !now.command
                    && let Some(line) = selected.take()
                {
                    opened.borrow_mut().push(line);
                }
            });
        }
        let command = Modifiers {
            command: true,
            ..Modifiers::NONE
        };

        assert!(
            runtime.modifiers_changed(command).present,
            "the press is heard"
        );
        assert!(
            !runtime.modifiers_changed(command).present,
            "the same state twice is no change"
        );
        assert_eq!(runtime.held_modifiers(), command);
        for _ in 0..3 {
            let crate::action::KeyMatch::Action(id) =
                runtime.chord(KeyPattern::command(Key::Char('p')))
            else {
                panic!("⌘P is bound");
            };
            assert!(runtime.dispatch_action(id));
        }
        assert_eq!(
            selected.get(),
            Some(2),
            "the walk moved twice after opening"
        );
        assert!(
            opened.borrow().is_empty(),
            "nothing opens while the key is down"
        );

        // shift joins and leaves — the command key never came up
        assert!(
            runtime
                .modifiers_changed(Modifiers {
                    shift: true,
                    ..command
                })
                .present
        );
        assert!(runtime.modifiers_changed(command).present);
        assert!(opened.borrow().is_empty());

        assert!(
            runtime.modifiers_changed(Modifiers::NONE).present,
            "the release is heard"
        );
        assert_eq!(
            opened.borrow().as_slice(),
            [2],
            "and it opens the line the walk stopped on"
        );
        assert_eq!(selected.get(), None, "the finder closed with it");
    }

    #[test]
    fn a_modifier_change_nobody_hears_asks_for_no_frame() {
        let runtime = Runtime::new();
        let shift = crate::action::Modifiers::SHIFT;
        assert!(
            !runtime.modifiers_changed(shift).present,
            "no sink: nothing to redraw for"
        );
        assert_eq!(runtime.held_modifiers(), shift, "the state still moved");
    }

    #[test]
    fn the_key_table_can_be_emptied_so_a_cascade_re_installs() {
        use crate::layout::{Proposal, Size};

        const SAVE: ActionId = ActionId("app.save");
        const OLD: ActionId = ActionId("app.removed_by_the_user");

        #[derive(Clone, Copy)]
        struct App {
            card: State<bool>,
        }
        impl Component for App {
            fn body(self) -> impl View {
                text("editor").key_context("editor").popover(
                    self.card.binding(),
                    crate::layout::Side::Trailing,
                    |_| erased(text("card")),
                )
            }
        }

        let viewport = Proposal::exact(Size {
            width: 200.0,
            height: 100.0,
        });
        let app = App {
            card: State::new(true),
        };
        let runtime = Runtime::new();
        runtime.settle(&app);
        runtime.layout(&app, viewport);

        // a cascade goes in: one global layer and one scoped
        let save = KeyPattern::command(Key::Char('s'));
        let old = KeyPattern::command(Key::Char('j'));
        runtime.bind(save, SAVE);
        runtime.bind(old, OLD);
        runtime.bind_in("editor", old, OLD);
        assert_eq!(runtime.match_key(&save), Some(SAVE));
        assert_eq!(runtime.match_key(&old), Some(OLD));

        // the user edits the keymap and the host re-installs it. The
        // binding the edit REMOVED has nothing to overwrite it, so
        // only an empty table can make it go
        runtime.clear_bindings();
        runtime.bind(save, SAVE);
        assert_eq!(
            runtime.match_key(&save),
            Some(SAVE),
            "the layer went back in"
        );
        assert_eq!(
            runtime.match_key(&old),
            None,
            "and what the edit dropped is gone"
        );

        // the house's own context stood through it: a popover is still
        // dismissible, which is not the app's to take away
        assert_eq!(
            runtime.match_key(&KeyPattern::key(Key::Escape)),
            Some(crate::action::OVERLAY_DISMISS),
            "the reserved context survives an app's clear",
        );

        // and one layer can be re-stacked on its own
        runtime.bind_in("editor", old, OLD);
        assert_eq!(runtime.match_key(&old), Some(OLD));
        runtime.clear_bindings_in("editor");
        assert_eq!(runtime.match_key(&old), None);
        assert_eq!(
            runtime.match_key(&save),
            Some(SAVE),
            "the other layers stayed"
        );
    }

    #[test]
    fn one_click_swaps_the_theme_scene_and_one_click_swaps_it_back() {
        use crate::layout::{DrawCommand, Proposal, Size};

        #[derive(Clone, Copy)]
        struct App {
            dark: State<bool>,
        }

        impl Component for App {
            fn body(self) -> impl View {
                let dark_on = self.dark.get();
                vstack!(
                    text("hello").foreground_color(theme::fg()),
                    button(text(if dark_on { "light" } else { "dark" }), move || {
                        let next = !self.dark.get();
                        self.dark.set(next);
                        theme::install(if next { Theme::dark() } else { Theme::light() });
                    }),
                )
                .background_color(theme::panel())
            }
        }

        theme::install(Theme::light());
        let size = Size {
            width: 200.0,
            height: 120.0,
        };
        let app = App {
            dark: State::new(false),
        };
        let runtime = Runtime::new();
        runtime.settle(&app);
        let target = runtime
            .layout(&app, Proposal::exact(size))
            .hits
            .first()
            .expect("toggle")
            .1;
        let (x, y) = (target.origin.x + 4.0, target.origin.y + 4.0);
        let panel = |runtime: &Runtime| {
            runtime
                .display_frame(&app, size)
                .iter()
                .find_map(|command| match command {
                    DrawCommand::FillRect { color, .. } => Some(*color),
                    _ => None,
                })
                .expect("panel fill")
        };

        let light = panel(&runtime);
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);
        let dark = panel(&runtime);
        assert_ne!(dark, light, "ONE click reskins the scene");
        assert_eq!(dark, Theme::dark().panel, "the dark panel token landed");

        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);
        assert_eq!(panel(&runtime), light, "one more click swaps it back");
        theme::install(Theme::light());
    }

    #[cfg(feature = "canvas")]
    #[test]
    fn a_surface_repaints_a_real_hover_incrementally() {
        use crate::layout::{Proposal, Size};
        use crate::raster::{Surface, rasterize_scaled};
        use crate::text_engine::PixelFont;

        #[derive(Clone, Copy)]
        struct Rows;

        impl Component for Rows {
            fn body(self) -> impl View {
                vstack!(
                    text("alpha")
                        .padding_length(6.0)
                        .background_color(Color::hex(0xEEEEF2))
                        .background_hovered(Color::hex(0xD8DCE6))
                        .on_click(|| {}),
                    text("beta")
                        .padding_length(6.0)
                        .background_color(Color::hex(0xEEEEF2))
                        .background_hovered(Color::hex(0xD8DCE6))
                        .on_click(|| {}),
                )
            }
        }

        let viewport = Proposal::exact(Size {
            width: 120.0,
            height: 80.0,
        });
        let runtime = Runtime::new();
        runtime.settle(&Rows);

        let mut surface = Surface::new(120, 80, 1, Color::CANVAS);
        let first = surface.frame(
            runtime.layout(&Rows, viewport).display,
            &PixelFont,
            &RawImages::default(),
        );
        assert_eq!(
            first,
            vec![(0, 0, 120, 80)],
            "first frame damages everything"
        );

        // hover the second row: the frame through the REAL pipeline
        // (stamp → layout → surface) damages only that row, and the
        // pixels match a full repaint byte for byte
        let target = runtime
            .layout(&Rows, viewport)
            .hits
            .get(1)
            .expect("second row is a pointer target")
            .1;
        runtime.pointer_moved(target.origin.x + 4.0, target.origin.y + 4.0, false);
        let result = runtime.layout(&Rows, viewport);
        let oracle = rasterize_scaled(&result.display, 120, 80, 1, Color::CANVAS);
        let damage = surface.frame(result.display, &PixelFont, &RawImages::default());

        assert_eq!(
            surface.bitmap().pixels(),
            oracle.pixels(),
            "golden: incremental == full"
        );
        assert_eq!(damage.len(), 1, "one row hovered, one rect: {damage:?}");
        let (_, y0, _, y1) = damage[0];
        let row_height = (y1 - y0) as f64;
        assert!(
            row_height <= target.size.height + 4.0,
            "damage is row-sized ({row_height}px tall), not the window"
        );
    }

    // MARK: - Window controls

    #[test]
    fn a_window_control_marks_the_button_and_wins_by_design() {
        use crate::layout::WindowControl;
        #[derive(Clone)]
        struct Crowned;
        impl Component for Crowned {
            fn body(self) -> impl View {
                vstack!(
                    hstack!(
                        text("title"),
                        spacer(),
                        text("x")
                            .frame(46.0, 40.0)
                            .window_control(WindowControl::Close),
                    )
                    .frame(200.0, 40.0)
                    .window_drag_region(),
                    spacer().frame(200.0, 160.0),
                )
            }
        }
        let runtime = Runtime::new();
        let result = runtime.layout(
            &Crowned,
            crate::layout::Proposal::exact(crate::layout::Size {
                width: 200.0,
                height: 200.0,
            }),
        );
        assert_eq!(result.control_regions.len(), 1, "one button, one region");
        let (control, region) = result.control_regions[0];
        assert_eq!(control, WindowControl::Close);
        assert_eq!((region.size.width, region.size.height), (46.0, 40.0));

        // inside the button the control answers; outside it is silent;
        // the bar around it still drags
        let center = (
            region.origin.x + region.size.width / 2.0,
            region.origin.y + region.size.height / 2.0,
        );
        assert_eq!(
            runtime.window_control_at(center.0, center.1),
            Some(WindowControl::Close)
        );
        assert_eq!(
            runtime.window_control_at(10.0, 20.0),
            None,
            "the bare bar is no button"
        );
        assert!(
            runtime.window_drag_at(10.0, 20.0),
            "the bar still drags around it"
        );
        assert_eq!(
            runtime.window_control_at(100.0, 120.0),
            None,
            "the body is no button"
        );
    }

    // MARK: - Window drag regions

    #[test]
    fn a_drag_region_reports_its_frame_and_yields_to_buttons() {
        #[derive(Clone)]
        struct Barred;
        impl Component for Barred {
            fn body(self) -> impl View {
                vstack!(
                    hstack!(text("title"), spacer(), button(text("act"), || {}))
                        .frame(200.0, 40.0)
                        .window_drag_region(),
                    spacer().frame(200.0, 160.0),
                )
            }
        }
        let runtime = Runtime::new();
        let result = runtime.layout(
            &Barred,
            crate::layout::Proposal::exact(crate::layout::Size {
                width: 200.0,
                height: 200.0,
            }),
        );
        assert_eq!(result.drag_regions.len(), 1, "one bar, one region");
        let bar = result.drag_regions[0];
        assert_eq!((bar.size.width, bar.size.height), (200.0, 40.0));

        // empty bar space drags; the button on it still clicks; the
        // body below never drags
        assert!(runtime.window_drag_at(10.0, 20.0), "bare bar drags");
        let (_, button_rect) = result.hits.last().expect("the bar's button").clone();
        assert!(
            !runtime.window_drag_at(
                button_rect.origin.x + button_rect.size.width / 2.0,
                button_rect.origin.y + button_rect.size.height / 2.0,
            ),
            "an interactive target wins over the drag"
        );
        assert!(
            !runtime.window_drag_at(100.0, 120.0),
            "the body is not a handle"
        );
    }

    // MARK: - Popovers

    use crate::action::{Key, KeyPattern, OVERLAY_DISMISS};
    use crate::layout::Rect;

    #[derive(Clone)]
    struct Anchored {
        open: State<bool>,
        side: Side,
        /// Height of the filler ABOVE the anchor — moves it around.
        above: f64,
    }

    impl Component for Anchored {
        fn body(self) -> impl View {
            vstack!(
                spacer().frame(180.0, self.above),
                spacer()
                    .frame(20.0, 20.0)
                    .popover(self.open.binding(), self.side, |_| {
                        erased(spacer().frame(40.0, 30.0))
                    }),
            )
        }
    }

    fn opened(side: Side, above: f64) -> (Runtime, Anchored) {
        let runtime = Runtime::new();
        let view = Anchored {
            open: State::new(true),
            side,
            above,
        };
        (runtime, view)
    }

    fn window() -> crate::layout::Proposal {
        crate::layout::Proposal::exact(crate::layout::Size {
            width: 200.0,
            height: 200.0,
        })
    }

    #[test]
    fn a_popover_hangs_off_every_side_with_the_gap() {
        // ONE runtime, the side in state: retention is thread-local by
        // identity, so a fresh runtime with the same component type
        // would keep the FIRST side's tree — the set marks dirty and
        // the body re-runs for real
        #[derive(Clone)]
        struct Turning {
            side: State<usize>,
        }
        impl Component for Turning {
            fn body(self) -> impl View {
                let side =
                    [Side::Bottom, Side::Top, Side::Trailing, Side::Leading][self.side.get()];
                vstack!(
                    spacer().frame(180.0, 80.0),
                    spacer()
                        .frame(20.0, 20.0)
                        .popover(State::new(true).binding(), side, |_| erased(
                            spacer().frame(40.0, 30.0)
                        ),),
                )
            }
        }
        let runtime = Runtime::new();
        let view = Turning {
            side: State::new(0),
        };
        // the anchor sits at (80, 80)–(100, 100); the overlay is 40×30
        let frame = |index: usize| {
            view.side.set(index);
            let result = runtime.layout(&view, window());
            assert_eq!(result.overlays.len(), 1, "one open popover");
            result.overlays[0].frame
        };
        let bottom = frame(0);
        assert_eq!(
            (bottom.origin.x, bottom.origin.y),
            (70.0, 106.0),
            "below, centered"
        );
        let top = frame(1);
        assert_eq!(
            (top.origin.x, top.origin.y),
            (70.0, 44.0),
            "above, centered"
        );
        let trailing = frame(2);
        assert_eq!(
            (trailing.origin.x, trailing.origin.y),
            (106.0, 75.0),
            "after, centered"
        );
        let leading = frame(3);
        assert_eq!(
            (leading.origin.x, leading.origin.y),
            (34.0, 75.0),
            "before, centered"
        );
    }

    #[test]
    fn a_popover_flips_when_its_side_has_no_room() {
        // anchor at y 160–180: below wants 186..216, past the window —
        // the frame flips above instead
        let (runtime, view) = opened(Side::Bottom, 160.0);
        let result = runtime.layout(&view, window());
        assert_eq!(
            result.overlays[0].frame.origin.y, 124.0,
            "flipped above the anchor"
        );
    }

    #[test]
    fn a_popover_clamps_inside_its_container() {
        let runtime = Runtime::new();
        let view = {
            #[derive(Clone)]
            struct Wide {
                open: State<bool>,
            }
            impl Component for Wide {
                fn body(self) -> impl View {
                    vstack!(
                        spacer().frame(180.0, 80.0),
                        spacer().frame(20.0, 20.0).popover(
                            self.open.binding(),
                            Side::Bottom,
                            |_| erased(spacer().frame(190.0, 30.0)),
                        ),
                    )
                }
            }
            Wide {
                open: State::new(true),
            }
        };
        let result = runtime.layout(&view, window());
        // centered would start at -5; the clamp holds the left edge
        assert_eq!(
            result.overlays[0].frame.origin.x, 0.0,
            "clamped to the container"
        );
    }

    #[test]
    fn overlay_bounds_let_a_popover_leave_the_window() {
        // the mac shape, headless: the container is the SCREEN, larger
        // than the window — the same anchor no longer flips, it spills
        let (runtime, view) = opened(Side::Bottom, 160.0);
        runtime.set_overlay_bounds(Some(Rect {
            origin: crate::layout::Point {
                x: -100.0,
                y: -100.0,
            },
            size: crate::layout::Size {
                width: 400.0,
                height: 400.0,
            },
        }));
        let result = runtime.layout(&view, window());
        let frame = result.overlays[0].frame;
        assert_eq!(frame.origin.y, 186.0, "no flip — the screen has room");
        assert!(
            frame.origin.y + frame.size.height > 200.0,
            "the popover overflows the window: {frame:?}"
        );
    }

    #[test]
    fn a_popover_paints_on_top_and_wins_the_hit() {
        #[derive(Clone)]
        struct Covered {
            open: State<bool>,
        }
        impl Component for Covered {
            fn body(self) -> impl View {
                zstack!(
                    button(text("under"), || {}).frame(120.0, 120.0),
                    spacer()
                        .frame(20.0, 20.0)
                        .popover(self.open.binding(), Side::Bottom, |_| {
                            erased(button(text("over"), || {}).frame(60.0, 30.0))
                        }),
                )
            }
        }
        let runtime = Runtime::new();
        let view = Covered {
            open: State::new(true),
        };
        let result = runtime.layout(&view, window());

        let overlay = &result.overlays[0];
        // the slice is a SUFFIX of the display list
        assert_eq!(
            overlay.display.1,
            result.display.len(),
            "the popover paints last"
        );
        assert!(
            overlay.display.0 < overlay.display.1,
            "and it painted something"
        );
        // the hit inside the overlay resolves to the popover's button
        let inside = (
            overlay.frame.origin.x + overlay.frame.size.width / 2.0,
            overlay.frame.origin.y + overlay.frame.size.height / 2.0,
        );
        let path = crate::layout::hit_test(&result.hits, inside.0, inside.1)
            .expect("the popover is clickable");
        assert!(
            path.contains("popover"),
            "the popover's own button wins: {path}"
        );
    }

    /// A list whose FIRST row anchors a popover — the scroll shape of
    /// the scroll tests.
    #[derive(Clone)]
    struct RowAnchored {
        open: State<bool>,
    }

    impl Component for RowAnchored {
        fn body(self) -> impl View {
            let open = self.open;
            vstack!(
                list(
                    (0..20).collect::<Vec<_>>(),
                    |row| row.to_string(),
                    move |row| {
                        if *row == 0 {
                            erased(spacer().frame(20.0, 20.0).popover(
                                open.binding(),
                                Side::Trailing,
                                |_| {
                                    erased(
                                        spacer()
                                            .frame(20.0, 20.0)
                                            .background_color(Color::hex(0x123456)),
                                    )
                                },
                            ))
                        } else {
                            erased(spacer().frame(120.0, 20.0))
                        }
                    },
                )
                .frame(160.0, 60.0)
            )
        }
    }

    #[test]
    fn a_popover_escapes_a_scroll_clip() {
        let runtime = Runtime::new();
        let view = RowAnchored {
            open: State::new(true),
        };
        let result = runtime.layout(&view, window());
        let overlay = &result.overlays[0];
        // the popover paints, and its slice sits AFTER every clip of
        // the walk — the scroll viewport cannot cut it
        assert!(overlay.display.0 < overlay.display.1, "the popover painted");
        let clips_before_overlay =
            result.display.as_slice()[..overlay.display.0]
                .iter()
                .fold(0i32, |depth, command| match command {
                    crate::layout::DrawCommand::PushClip { .. } => depth + 1,
                    crate::layout::DrawCommand::PopClip => depth - 1,
                    _ => depth,
                });
        assert_eq!(
            clips_before_overlay, 0,
            "no clip is open where the popover paints"
        );
    }

    #[test]
    fn a_press_outside_closes_and_consumes() {
        let (runtime, view) = opened(Side::Bottom, 80.0);
        let _ = runtime.layout(&view, window());

        // outside the popover (and over nothing clickable): closes
        assert!(runtime.pointer_pressed(5.0, 5.0), "the press repaints");
        assert!(!view.open.get(), "the popover closed");
        // the press was CONSUMED: nothing armed, so the release fires
        // nothing either
        assert_eq!(runtime.pointer_released(5.0, 5.0), None);

        // reopen; a press INSIDE stays open
        view.open.set(true);
        let result = runtime.layout(&view, window());
        let frame = result.overlays[0].frame;
        runtime.pointer_pressed(
            frame.origin.x + frame.size.width / 2.0,
            frame.origin.y + frame.size.height / 2.0,
        );
        assert!(view.open.get(), "a press inside never dismisses");
    }

    #[test]
    fn escape_closes_from_the_inside_out() {
        #[derive(Clone)]
        struct Nested {
            outer: State<bool>,
            inner: State<bool>,
        }
        impl Component for Nested {
            fn body(self) -> impl View {
                let inner = self.inner;
                vstack!(
                    spacer().frame(180.0, 80.0),
                    spacer().frame(20.0, 20.0).popover(
                        self.outer.binding(),
                        Side::Bottom,
                        move |_| {
                            erased(spacer().frame(30.0, 20.0).popover(
                                inner.binding(),
                                Side::Trailing,
                                |_| erased(spacer().frame(20.0, 20.0)),
                            ))
                        },
                    ),
                )
            }
        }
        let runtime = Runtime::new();
        let view = Nested {
            outer: State::new(true),
            inner: State::new(true),
        };
        let result = runtime.layout(&view, window());
        assert_eq!(result.overlays.len(), 2, "both popovers open");

        let escape = KeyPattern::key(Key::Escape);
        let action = runtime
            .match_key(&escape)
            .expect("escape binds while a popover is open");
        assert_eq!(action, OVERLAY_DISMISS);
        assert!(runtime.dispatch_action(action));
        assert!(!view.inner.get(), "the INNERMOST closes first");
        assert!(view.outer.get(), "the outer stays");

        let _ = runtime.layout(&view, window());
        assert!(runtime.dispatch_action(runtime.match_key(&escape).expect("still bound")));
        assert!(!view.outer.get(), "the second escape closes the outer");

        // with nothing open, escape stops matching (the context died)
        let _ = runtime.layout(&view, window());
        assert_eq!(runtime.match_key(&escape), None, "no popover, no binding");
    }

    #[test]
    fn a_scrolled_away_anchor_dismisses_its_popover() {
        let runtime = Runtime::new();
        let view = RowAnchored {
            open: State::new(true),
        };
        let result = runtime.layout(&view, window());
        assert!(view.open.get());

        // roll the anchor out of the viewport; the follow-up closes it
        let region = result
            .scrolls
            .first()
            .expect("a scroll region")
            .path
            .clone();
        runtime.set_scroll_offset(&region, crate::layout::Point { x: 0.0, y: 300.0 });
        let result = runtime.layout(&view, window());
        assert!(!view.open.get(), "the orphaned popover closed");
        assert!(result.overlays.is_empty(), "and the relayout dropped it");
    }

    #[test]
    fn dismissal_tells_the_app_through_every_door() {
        #[derive(Clone)]
        struct Told {
            open: State<bool>,
            told: State<usize>,
        }
        impl Component for Told {
            fn body(self) -> impl View {
                let told = self.told;
                vstack!(
                    spacer().frame(180.0, 80.0),
                    spacer().frame(20.0, 20.0).popover_on_dismiss(
                        self.open.binding(),
                        Side::Bottom,
                        move || told.set(told.get() + 1),
                        |_| erased(spacer().frame(40.0, 30.0)),
                    ),
                )
            }
        }
        let runtime = Runtime::new();
        let view = Told {
            open: State::new(true),
            told: State::new(0),
        };
        let _ = runtime.layout(&view, window());

        // door one: the outside press
        runtime.pointer_pressed(5.0, 5.0);
        assert_eq!(view.told.get(), 1);
        assert!(!view.open.get());

        // door two: escape
        view.open.set(true);
        let _ = runtime.layout(&view, window());
        let escape = KeyPattern::key(Key::Escape);
        assert!(runtime.dispatch_action(runtime.match_key(&escape).expect("bound")));
        assert_eq!(view.told.get(), 2);

        // door three: the app switch — every open popover closes
        view.open.set(true);
        let _ = runtime.layout(&view, window());
        assert!(runtime.dismiss_all_overlays());
        assert_eq!(view.told.get(), 3);
        assert!(!view.open.get());

        // the app clearing the binding itself does not count — it
        // already knows
        view.open.set(true);
        let _ = runtime.layout(&view, window());
        view.open.set(false);
        let _ = runtime.layout(&view, window());
        assert_eq!(
            view.told.get(),
            3,
            "self-service closing is not a dismissal"
        );
    }

    #[test]
    fn a_closed_popover_costs_nothing() {
        let closed = {
            let (runtime, view) = opened(Side::Bottom, 80.0);
            view.open.set(false);
            runtime.layout(&view, window()).display
        };
        let bare = {
            #[derive(Clone)]
            struct Bare;
            impl Component for Bare {
                fn body(self) -> impl View {
                    vstack!(spacer().frame(180.0, 80.0), spacer().frame(20.0, 20.0))
                }
            }
            Runtime::new().layout(&Bare, window()).display
        };
        assert_eq!(
            closed.as_slice(),
            bare.as_slice(),
            "closed = not there, byte for byte"
        );
    }

    // MARK: - Images

    #[test]
    fn the_image_measure_table_holds() {
        use crate::layout::{LayoutNode, Proposal, Size, layout};
        let wide = ImageSource::from_bytes(RawImages::encode(4, 2, &[255u8; 32]));
        let node = |resizable: bool, fit: Option<ContentMode>| LayoutNode::Image {
            source: Some(wide.clone()),
            resizable,
            fit,
        };
        let size = |node: &LayoutNode, width: Option<f64>, height: Option<f64>| {
            layout(node, Proposal { width, height }).size
        };

        // rigid: the intrinsic size, 1 pixel = 1 point, proposal ignored
        assert_eq!(
            size(&node(false, None), Some(100.0), Some(100.0)),
            Size {
                width: 4.0,
                height: 2.0
            }
        );
        // resizable stretches to the box; an open axis stays intrinsic
        assert_eq!(
            size(&node(true, None), Some(100.0), Some(50.0)),
            Size {
                width: 100.0,
                height: 50.0
            }
        );
        assert_eq!(
            size(&node(true, None), Some(100.0), None),
            Size {
                width: 100.0,
                height: 2.0
            }
        );
        // Fit contains, keeping the ratio; an open axis derives
        assert_eq!(
            size(
                &node(true, Some(ContentMode::Fit)),
                Some(100.0),
                Some(100.0)
            ),
            Size {
                width: 100.0,
                height: 50.0
            }
        );
        assert_eq!(
            size(&node(true, Some(ContentMode::Fit)), Some(100.0), None),
            Size {
                width: 100.0,
                height: 50.0
            }
        );
        assert_eq!(
            size(&node(true, Some(ContentMode::Fit)), None, None),
            Size {
                width: 4.0,
                height: 2.0
            }
        );
        // Fill answers the box exactly (the paint covers and clips)
        assert_eq!(
            size(&node(true, Some(ContentMode::Fill)), Some(60.0), Some(60.0)),
            Size {
                width: 60.0,
                height: 60.0
            }
        );
        // undecoded measures zero on every path — reflow on ready
        let broken = ImageSource::from_bytes(&b"junk"[..]);
        let pending = LayoutNode::Image {
            source: Some(broken),
            resizable: true,
            fit: Some(ContentMode::Fit),
        };
        assert_eq!(size(&pending, Some(100.0), Some(100.0)), Size::default());
        // the stub keeps the classic rigid box
        let stub = LayoutNode::Image {
            source: None,
            resizable: false,
            fit: None,
        };
        assert_eq!(
            size(&stub, Some(100.0), Some(100.0)),
            Size {
                width: 40.0,
                height: 40.0
            }
        );
    }

    #[test]
    fn an_async_engine_reflows_when_it_reports_in() {
        use crate::image_engine::{ImageEngine, ImageRaster, ImageSource};
        use crate::layout::{Proposal, Size};

        // the web shape: intrinsic answers None until the platform
        // reports in — the same scene then measures for real
        struct Late {
            ready: std::cell::Cell<bool>,
        }
        impl ImageEngine for Late {
            fn intrinsic(&self, _: &ImageSource) -> Option<(u32, u32)> {
                self.ready.get().then_some((30, 10))
            }
            fn raster(&self, _: &ImageSource, _: usize, _: usize) -> Option<Rc<ImageRaster>> {
                None
            }
        }

        let engine = Rc::new(Late {
            ready: std::cell::Cell::new(false),
        });
        let runtime = Runtime::new().image_engine(engine.clone());
        let root = image(ImageSource::bytes_keyed(1, &b"pending"[..]))
            .resizable()
            .aspect_ratio(ContentMode::Fit);

        let proposal = Proposal {
            width: Some(60.0),
            height: None,
        };
        let before = runtime.layout(&root, proposal);
        assert_eq!(before.size, Size::default(), "undecoded measures zero");

        engine.ready.set(true);
        let after = runtime.layout(&root, proposal);
        assert_eq!(
            after.size,
            Size {
                width: 60.0,
                height: 20.0
            },
            "the ready callback reflows to the real ratio"
        );
    }

    #[cfg(feature = "canvas")]
    #[test]
    fn a_fill_image_covers_and_clips_inside_its_frame() {
        use crate::layout::{DrawCommand, LayoutNode, Proposal, layout};
        // a wide red 4×2 inside a TALL 20×40 frame: cover scales by
        // height (×20) and spills horizontally — the built-in clip eats
        // the spill, no `.clipped()` anywhere
        let red: Vec<u8> = [[255u8, 0, 0, 255]; 8].concat();
        let source = ImageSource::from_bytes(RawImages::encode(4, 2, &red));
        let node = LayoutNode::Frame {
            width: Some(20.0),
            height: Some(40.0),
            align: CrossAlign::Center,
            vertical: CrossAlign::Center,
            child: Box::new(LayoutNode::Image {
                source: Some(source),
                resizable: true,
                fit: Some(ContentMode::Fill),
            }),
        };
        let result = layout(
            &node,
            Proposal {
                width: Some(60.0),
                height: Some(40.0),
            },
        );
        let rect = result
            .display
            .iter()
            .find_map(|command| match command {
                DrawCommand::Image { rect, .. } => Some(*rect),
                _ => None,
            })
            .expect("the image painted");
        assert_eq!(
            (rect.size.width, rect.size.height),
            (80.0, 40.0),
            "cover spills: {rect:?}"
        );
        assert!(rect.origin.x < 0.0, "spills left of the frame: {rect:?}");

        let bitmap = crate::raster::rasterize_scaled(&result.display, 60, 40, 1, Color::WHITE);
        assert_eq!(
            bitmap.pixel(10, 20),
            Some(0xFF00_00FF),
            "inside the frame: red"
        );
        assert_eq!(
            bitmap.pixel(30, 20),
            Some(0xFFFF_FFFF),
            "outside the frame: canvas"
        );
    }

    #[test]
    fn a_tooltip_waits_two_beats_and_shows() {
        use crate::layout::TOOLTIP_PATH;

        #[derive(Clone, Copy)]
        struct Rail;
        impl Component for Rail {
            fn body(self) -> impl View {
                vstack!(text("gear").tooltip("Settings"), text("below"),).spacing(20.0)
            }
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 200.0,
            height: 120.0,
        };
        let overlay_count = |runtime: &Runtime| {
            runtime
                .layout(&Rail, crate::layout::Proposal::exact(size))
                .overlays
                .iter()
                .filter(|overlay| overlay.path == TOOLTIP_PATH)
                .count()
        };
        // prime the retained geometry, then hover the labelled view
        let _ = runtime.layout(&Rail, crate::layout::Proposal::exact(size));
        runtime.pointer_moved(10.0, 8.0, false);
        assert!(
            runtime.slow_tick_needed(),
            "the tooltip wait arms the clock"
        );
        assert_eq!(overlay_count(&runtime), 0, "no bubble before the wait");
        // the first beat only ages the wait
        assert!(!runtime.tooltip_tick(), "one beat is not the delay");
        assert!(
            runtime.slow_tick_needed(),
            "the tooltip still needs its second tick"
        );
        assert_eq!(overlay_count(&runtime), 0);
        // the second beat shows — and asks for a repaint
        assert!(runtime.tooltip_tick(), "the second beat shows the bubble");
        runtime.collect_garbage();
        assert!(
            !runtime.slow_tick_needed(),
            "a shown tooltip no longer waits on the clock"
        );
        let result = runtime.layout(&Rail, crate::layout::Proposal::exact(size));
        let bubble = result
            .overlays
            .iter()
            .find(|overlay| overlay.path == TOOLTIP_PATH)
            .expect("the bubble is an overlay");
        // below the anchor, past the gap, painted at the very end
        assert!(bubble.frame.origin.y > 8.0);
        assert_eq!(bubble.display.1, result.display.len());
        let says: Vec<String> = result
            .display
            .iter()
            .skip(bubble.display.0)
            .take(bubble.display.1 - bubble.display.0)
            .filter_map(|command| match command {
                crate::layout::DrawCommand::TextLine { content, .. } => Some(content.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(says, vec!["Settings".to_string()]);

        // moving OFF the anchor takes the bubble with it
        assert!(runtime.pointer_moved(10.0, 60.0, false), "leaving repaints");
        assert_eq!(
            overlay_count(&runtime),
            0,
            "the bubble left with the pointer"
        );
    }

    #[test]
    fn a_tooltip_never_eats_the_click() {
        #[derive(Clone)]
        struct Two {
            count: State<usize>,
        }
        impl Component for Two {
            fn body(self) -> impl View {
                let count = self.count;
                vstack!(
                    text("hover me").tooltip("An explanation"),
                    text("press me").on_click(move || count.set(count.get() + 1)),
                )
                .spacing(30.0)
            }
        }

        let runtime = Runtime::new();
        let view = Two {
            count: State::new(0),
        };
        let size = Size {
            width: 200.0,
            height: 120.0,
        };
        let _ = runtime.layout(&view, crate::layout::Proposal::exact(size));
        // show the bubble over the first line
        runtime.pointer_moved(10.0, 8.0, false);
        runtime.tooltip_tick();
        assert!(runtime.tooltip_tick(), "the bubble is up");
        // pressing the OTHER line must still arm and fire — a popover
        // would have eaten this press; the tooltip must not
        let button = runtime
            .layout(&view, crate::layout::Proposal::exact(size))
            .hits
            .last()
            .map(|(_, rect)| {
                (
                    rect.origin.x + rect.size.width / 2.0,
                    rect.origin.y + rect.size.height / 2.0,
                )
            })
            .expect("the button is a target");
        runtime.pointer_pressed(button.0, button.1);
        runtime.pointer_released(button.0, button.1);
        assert_eq!(view.count.get(), 1, "the press reached the button");
    }

    #[test]
    fn a_press_or_a_wheel_ends_the_wait() {
        #[derive(Clone, Copy)]
        struct One;
        impl Component for One {
            fn body(self) -> impl View {
                text("label").tooltip("Explains")
            }
        }
        let runtime = Runtime::new();
        let size = Size {
            width: 100.0,
            height: 40.0,
        };
        let _ = runtime.layout(&One, crate::layout::Proposal::exact(size));
        runtime.pointer_moved(10.0, 8.0, false);
        runtime.pointer_pressed(10.0, 8.0);
        assert!(!runtime.tooltip_tick(), "a press ends the wait");
        assert!(!runtime.tooltip_tick());
        runtime.pointer_released(10.0, 8.0);
        runtime.pointer_moved(10.0, 8.0, false);
        runtime.wheel(10.0, 8.0, 0.0, 3.0);
        assert!(!runtime.tooltip_tick(), "a wheel ends the wait");
        assert!(!runtime.tooltip_tick());
    }

    #[test]
    fn a_tooltip_survives_the_modifier_stack() {
        // the exact shape the demos write: paint modifiers BETWEEN the
        // view and the tooltip — the attribute must still land
        #[derive(Clone, Copy)]
        struct Chevron;
        impl Component for Chevron {
            fn body(self) -> impl View {
                icon(symbol::CHEVRON_RIGHT)
                    .foreground_color(Color::hex(0x3B82F6))
                    .tooltip("The selected file opens here")
            }
        }
        let runtime = Runtime::new();
        let patches = runtime.dom_frame(
            &Chevron,
            Size {
                width: 100.0,
                height: 40.0,
            },
        );
        let landed = patches.iter().any(|patch| {
            matches!(
                patch,
                crate::dom::DomPatch::SetMarks {
                    tooltip: Some(_),
                    ..
                }
            )
        });
        assert!(
            landed,
            "the attribute lands under paint modifiers: {patches:#?}"
        );
    }

    #[test]
    fn in_element_mode_the_browser_owns_the_fade_and_the_group() {
        #[derive(Clone, Copy)]
        struct Chip;
        impl Component for Chip {
            fn body(self) -> impl View {
                hstack((
                    text("file.rs"),
                    text("x")
                        .opacity(0.0)
                        .opacity_hovered(1.0)
                        .group_hovered()
                        .on_click(|| {}),
                ))
                .on_click(|| {})
                .hover_group()
            }
        }
        let runtime = Runtime::new();
        let size = Size {
            width: 300.0,
            height: 40.0,
        };
        let patches = runtime.dom_frame(&Chip, size);
        let faded = patches
            .iter()
            .find_map(|patch| match patch {
                crate::dom::DomPatch::DefineRule { style, .. } if style.opacity.is_some() => {
                    Some(style.clone())
                }
                _ => None,
            })
            .expect("the fade reaches the element");
        assert_eq!(faded.opacity, Some(0.0));
        assert_eq!(faded.hover_opacity, Some(1.0));
        // the mark names the ancestor whose :hover drives it — and that
        // ancestor is a real box in the scene, which is the one thing a
        // selector can name
        let group = faded.group.expect("the mark carries its group");
        let owner = patches.iter().any(|patch| {
            matches!(patch, crate::dom::DomPatch::SetMarks { group_owner: Some(owner), .. }
                if *owner == group)
        });
        assert!(owner, "the group owns a box of its own: {patches:#?}");

        // and the LAW holds: hovering the chip moves nothing — the
        // browser flips the rules on its own
        let hit = runtime
            .layout(&Chip, crate::layout::Proposal::exact(size))
            .hits
            .first()
            .expect("the chip is a target")
            .1;
        assert!(runtime.pointer_moved(hit.origin.x + 2.0, hit.origin.y + 2.0, false));
        assert_eq!(
            runtime.dom_frame(&Chip, size),
            vec![],
            "a group hover is zero patches"
        );
    }

    #[test]
    fn in_element_mode_the_browser_owns_the_tooltip() {
        #[derive(Clone, Copy)]
        struct Labelled;
        impl Component for Labelled {
            fn body(self) -> impl View {
                text("gear").tooltip("Settings")
            }
        }
        let runtime = Runtime::new();
        let size = Size {
            width: 100.0,
            height: 40.0,
        };
        let patches = runtime.dom_frame(&Labelled, size);
        let tooltip = patches
            .iter()
            .find_map(|patch| match patch {
                crate::dom::DomPatch::SetMarks {
                    tooltip: Some(tooltip),
                    ..
                } => Some(tooltip.clone()),
                _ => None,
            })
            .expect("the text lands as a data attribute");
        assert_eq!(&*tooltip, "Settings");
        // and the wire says so: the marks' first bit, u16 len + utf8
        let bytes = crate::dom::encode(&[crate::dom::DomPatch::SetMarks {
            id: 3,
            tooltip: Some(std::sync::Arc::from("Hi")),
            group_owner: None,
        }]);
        let expected: Vec<u8> = [
            &1u32.to_le_bytes()[..],
            &[24],
            &3u32.to_le_bytes()[..],
            &[1],
            &2u16.to_le_bytes()[..],
            b"Hi",
        ]
        .concat();
        assert_eq!(bytes, expected);
    }

    /// A terminal copies on the secondary press over its selection — its
    /// own menu, at the point, the selection untouched — and an editor
    /// pastes the primary selection on the middle one. Neither is a left
    /// press, and a box that never answers them keeps the menu around it.
    #[test]
    fn a_box_hears_the_buttons_past_the_primary_before_the_menu_around_it() {
        use crate::action::Modifiers;
        use crate::custom::PointerButton;
        use std::cell::RefCell;

        #[derive(Default)]
        struct Heard {
            buttons: Vec<(PointerButton, Modifiers)>,
            left: usize,
        }

        struct Terminal {
            heard: Rc<RefCell<Heard>>,
            answers: bool,
        }

        impl CustomElement for Terminal {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> crate::custom::Response {
                match event {
                    ElementEvent::ButtonDown {
                        button, modifiers, ..
                    } => {
                        self.heard.borrow_mut().buttons.push((*button, *modifiers));
                        if self.answers {
                            return crate::custom::Response::handled();
                        }
                    }
                    ElementEvent::PointerDown { .. } => self.heard.borrow_mut().left += 1,
                    _ => {}
                }
                crate::custom::Response::ignored()
            }
        }

        #[derive(Clone)]
        struct Pane {
            heard: Rc<RefCell<Heard>>,
            answers: bool,
        }

        impl Component for Pane {
            fn body(self) -> impl View {
                custom(Terminal {
                    heard: Rc::clone(&self.heard),
                    answers: self.answers,
                })
                .frame(200.0, 100.0)
                .context_menu(vec![menu_item("Inspect", || {})])
            }
        }

        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        for answers in [true, false] {
            let heard = Rc::new(RefCell::new(Heard::default()));
            let pane = Pane {
                heard: Rc::clone(&heard),
                answers,
            };
            let runtime = Runtime::new();
            runtime.render_stable(&pane);
            let result = runtime.layout(&pane, crate::layout::Proposal::exact(size));
            let frame = result.customs.first().expect("the box is placed").frame;
            let (x, y) = (frame.origin.x + 20.0, frame.origin.y + 20.0);

            let held = Modifiers {
                option: true,
                ..Modifiers::NONE
            };
            assert!(runtime.button_pressed(x, y, PointerButton::Secondary, held));
            assert_eq!(
                runtime.interaction().menu.is_some(),
                !answers,
                "the menu around the box opens only for a box that let the press go",
            );
            // any press closes an open menu first, the middle one too
            runtime.button_pressed(x, y, PointerButton::Middle, Modifiers::NONE);
            assert!(runtime.interaction().menu.is_none());
            let heard = heard.borrow();
            assert_eq!(
                heard.buttons,
                [
                    (PointerButton::Secondary, held),
                    (PointerButton::Middle, Modifiers::NONE)
                ],
            );
            assert_eq!(heard.left, 0, "neither press is a left one");
        }
    }

    /// A box that takes the press of a button past the primary one holds
    /// the pointer until that button lifts: every move reaches it as that
    /// button's, wherever the hand runs, then the lift — and the hover of
    /// the rest of the scene waits. A taken-back press ends the drag too.
    #[test]
    fn a_box_that_takes_a_middle_press_holds_the_pointer_until_it_lifts() {
        use crate::action::Modifiers;
        use crate::custom::PointerButton;
        use std::cell::RefCell;

        struct Canvas {
            heard: Rc<RefCell<Vec<String>>>,
        }

        impl CustomElement for Canvas {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> crate::custom::Response {
                let line = match event {
                    ElementEvent::ButtonDown { at, button, .. } => {
                        format!("down {button:?} {} {}", at.x, at.y)
                    }
                    ElementEvent::ButtonMoved { at, button, .. } => {
                        format!("moved {button:?} {} {}", at.x, at.y)
                    }
                    ElementEvent::ButtonUp { at, button } => {
                        format!("up {button:?} {} {}", at.x, at.y)
                    }
                    ElementEvent::PointerMoved { pressed: false, .. } => "hover".to_string(),
                    _ => return crate::custom::Response::ignored(),
                };
                self.heard.borrow_mut().push(line);
                crate::custom::Response::handled()
            }
        }

        #[derive(Clone)]
        struct Page {
            heard: Rc<RefCell<Vec<String>>>,
        }

        impl Component for Page {
            fn body(self) -> impl View {
                custom(Canvas {
                    heard: Rc::clone(&self.heard),
                })
                .frame(200.0, 100.0)
            }
        }

        let heard = Rc::new(RefCell::new(Vec::new()));
        let page = Page {
            heard: Rc::clone(&heard),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&page);
        let size = Size {
            width: 400.0,
            height: 300.0,
        };
        let result = runtime.layout(&page, crate::layout::Proposal::exact(size));
        let frame = result.customs.first().expect("the box is placed").frame;
        let (x, y) = (frame.origin.x + 20.0, frame.origin.y + 20.0);

        assert!(runtime.button_pressed(x, y, PointerButton::Middle, Modifiers::NONE));
        // far outside the frame, the move is still the box's, as the button's
        runtime.pointer_moved(x + 300.0, y + 150.0, Modifiers::NONE);
        assert!(runtime.button_released(x + 300.0, y + 150.0, PointerButton::Middle));
        assert_eq!(
            *heard.borrow(),
            [
                "down Middle 20 20",
                "moved Middle 320 170",
                "up Middle 320 170"
            ],
        );
        // the drag is over: a move over the box is a hover again, and a
        // lift with nothing held answers nothing
        heard.borrow_mut().clear();
        runtime.pointer_moved(x + 5.0, y, Modifiers::NONE);
        assert_eq!(*heard.borrow(), ["hover"]);
        assert!(!runtime.button_released(x, y, PointerButton::Middle));
        // a press taken back hears its lift all the same
        heard.borrow_mut().clear();
        runtime.button_pressed(x, y, PointerButton::Middle, Modifiers::NONE);
        runtime.pointer_cancelled();
        assert_eq!(
            heard.borrow().last().map(String::as_str),
            Some("up Middle 20 20")
        );
        assert!(runtime.interaction().button_grab.is_none());
    }

    /// Shift turns a vertical wheel sideways and a trackpad gesture locks
    /// its axis: the box hears what the hand holds and where the turn sits.
    #[test]
    fn a_box_hears_what_the_hand_holds_while_the_wheel_turns() {
        use crate::action::Modifiers;
        use crate::custom::WheelPhase;
        use std::cell::RefCell;

        struct Surface {
            heard: Rc<RefCell<Vec<(Modifiers, WheelPhase)>>>,
        }

        impl CustomElement for Surface {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> crate::custom::Response {
                if let ElementEvent::Wheel {
                    modifiers, phase, ..
                } = event
                {
                    self.heard.borrow_mut().push((*modifiers, *phase));
                    return crate::custom::Response::handled();
                }
                crate::custom::Response::ignored()
            }
        }

        #[derive(Clone)]
        struct Root {
            heard: Rc<RefCell<Vec<(Modifiers, WheelPhase)>>>,
        }

        impl Component for Root {
            fn body(self) -> impl View {
                custom(Surface {
                    heard: Rc::clone(&self.heard),
                })
                .frame(200.0, 100.0)
            }
        }

        let heard: Rc<RefCell<Vec<(Modifiers, WheelPhase)>>> = Rc::default();
        let root = Root {
            heard: Rc::clone(&heard),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&root);
        runtime.layout(
            &root,
            crate::layout::Proposal::exact(Size {
                width: 300.0,
                height: 200.0,
            }),
        );

        runtime.wheel_with(20.0, 20.0, 0.0, -12.0, Modifiers::SHIFT, WheelPhase::Began);
        runtime.wheel_with(20.0, 20.0, 0.0, -4.0, Modifiers::SHIFT, WheelPhase::Ended);
        // the plain door reads the state the shell reported last
        runtime.modifiers_changed(Modifiers {
            command: true,
            ..Modifiers::NONE
        });
        runtime.wheel(20.0, 20.0, 0.0, -16.0);
        assert_eq!(
            heard.borrow().as_slice(),
            [
                (Modifiers::SHIFT, WheelPhase::Began),
                (Modifiers::SHIFT, WheelPhase::Ended),
                (
                    Modifiers {
                        command: true,
                        ..Modifiers::NONE
                    },
                    WheelPhase::Changed
                ),
            ],
        );
    }

    #[test]
    fn a_right_press_offers_the_menu_and_a_row_fires_on_the_down() {
        use crate::layout::MENU_PATH;

        #[derive(Clone)]
        struct Row {
            opened: State<usize>,
        }
        impl Component for Row {
            fn body(self) -> impl View {
                let opened = self.opened;
                vstack!(
                    text("file_0001.rs").context_menu(vec![
                        menu_item("Open", move || opened.set(opened.get() + 1)),
                        menu_divider(),
                        menu_item("Delete", || {}),
                    ]),
                    text("below"),
                )
                .spacing(30.0)
            }
        }

        let runtime = Runtime::new();
        let view = Row {
            opened: State::new(0),
        };
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let _ = runtime.layout(&view, crate::layout::Proposal::exact(size));

        // a right press outside every region changes nothing
        assert!(!runtime.context_click(200.0, 150.0));

        // inside: the menu opens at the pointer
        assert!(runtime.context_click(30.0, 8.0));
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        let menu = result
            .overlays
            .iter()
            .find(|overlay| overlay.path == MENU_PATH)
            .expect("the menu is an overlay");
        assert_eq!(menu.frame.origin.x, 30.0);
        assert_eq!(menu.frame.origin.y, 8.0);
        let labels: Vec<String> = result
            .display
            .iter()
            .skip(menu.display.0)
            .filter_map(|command| match command {
                crate::layout::DrawCommand::TextLine { content, .. } => Some(content.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(labels, vec!["Open".to_string(), "Delete".to_string()]);

        // hovering the first row highlights it and quiets the scene
        let row_y = menu.frame.origin.y + 5.0 + 12.0;
        runtime.pointer_moved(menu.frame.origin.x + 20.0, row_y, false);
        let stamped = runtime.interaction();
        assert_eq!(stamped.menu.as_ref().and_then(|open| open.hovered), Some(0));
        assert_eq!(stamped.hovered, None, "the scene under the menu goes quiet");

        // the pick fires ON THE DOWN and the menu closes
        assert!(runtime.pointer_pressed(menu.frame.origin.x + 20.0, row_y));
        assert_eq!(view.opened.get(), 1, "the action ran");
        assert!(runtime.interaction().menu.is_none(), "the menu closed");

        // reopen, then a press OUTSIDE closes, consumes, and fires
        // nothing — AppKit manners
        runtime.context_click(30.0, 8.0);
        let _ = runtime.layout(&view, crate::layout::Proposal::exact(size));
        assert!(runtime.pointer_pressed(250.0, 180.0));
        assert_eq!(view.opened.get(), 1, "nothing underneath activated");
        assert!(runtime.interaction().menu.is_none());

        // reopen, Escape closes through the stroke gate
        runtime.context_click(30.0, 8.0);
        let handled =
            runtime.key_stroke(crate::action::KeyPattern::key(crate::action::Key::Escape));
        assert!(handled.handled, "Escape closed the menu");
        assert!(runtime.interaction().menu.is_none());

        // reopen, a wheel closes (content would slide under it)
        runtime.context_click(30.0, 8.0);
        let _ = runtime.layout(&view, crate::layout::Proposal::exact(size));
        runtime.wheel(150.0, 100.0, 0.0, 5.0);
        assert!(runtime.interaction().menu.is_none());
    }

    /// `.on_context_click` hands the press to the APP, at the point, and the
    /// runtime opens nothing of its own.
    ///
    /// It exists because a menu row in a real app is rarely a label and an
    /// action — Trinity's carry a keybind hint, a status dot, a checked mark,
    /// a submenu — and a host that draws its own panel needs the one thing
    /// only the runtime has: the press, and where it landed.
    #[test]
    fn a_right_press_can_be_the_apps_instead() {
        #[derive(Clone)]
        struct Row {
            at: State<Option<(f64, f64)>>,
        }
        impl Component for Row {
            fn body(self) -> impl View {
                let at = self.at;
                vstack!(
                    text("file_0001.rs")
                        .on_context_click(move |point| at.set(Some((point.x, point.y)))),
                    text("below"),
                )
                .spacing(30.0)
            }
        }

        let runtime = Runtime::new();
        let view = Row {
            at: State::new(None),
        };
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let _ = runtime.layout(&view, crate::layout::Proposal::exact(size));

        // Outside every region: nothing, as before.
        assert!(!runtime.context_click(200.0, 150.0));
        assert_eq!(view.at.get(), None);

        // Inside: the app hears the point, in WINDOW coordinates…
        assert!(runtime.context_click(30.0, 8.0));
        assert_eq!(view.at.get(), Some((30.0, 8.0)));
        // …and no menu of the runtime's own opened over it.
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        assert!(
            !result
                .overlays
                .iter()
                .any(|overlay| overlay.path == crate::layout::MENU_PATH),
            "the runtime opened nothing",
        );
        assert!(runtime.interaction().menu.is_none());
    }

    /// The two doors are ONE gesture with two answers: whichever region is
    /// inner wins the press, and an app-drawn menu inside a card that offers
    /// its own items is the app's.
    #[test]
    fn the_innermost_region_answers_whichever_door_it_is() {
        #[derive(Clone)]
        struct Nest {
            heard: State<usize>,
            picked: State<usize>,
        }
        impl Component for Nest {
            fn body(self) -> impl View {
                let (heard, picked) = (self.heard, self.picked);
                vstack!(
                    text("inner").on_context_click(move |_| heard.set(heard.get() + 1)),
                    text("outer"),
                )
                .spacing(30.0)
                .context_menu(vec![menu_item("Card", move || {
                    picked.set(picked.get() + 1);
                })])
            }
        }

        let runtime = Runtime::new();
        let view = Nest {
            heard: State::new(0),
            picked: State::new(0),
        };
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let _ = runtime.layout(&view, crate::layout::Proposal::exact(size));

        // Over the inner row: the app's door.
        assert!(runtime.context_click(30.0, 8.0));
        assert_eq!(view.heard.get(), 1);
        assert!(
            runtime.interaction().menu.is_none(),
            "and no panel of the runtime's"
        );

        // Over the card but not the row: the items the card offered. (The
        // card hugs its children, so a point far to the right is outside it —
        // the second row is what "inside the card, outside the row" means.)
        assert!(runtime.context_click(10.0, 45.0));
        assert_eq!(
            view.heard.get(),
            1,
            "the inner region did not hear this one"
        );
        assert!(
            runtime.interaction().menu.is_some(),
            "the card's own menu opened"
        );
    }

    #[test]
    fn a_divider_is_never_a_pick() {
        #[derive(Clone)]
        struct One {
            fired: State<usize>,
        }
        impl Component for One {
            fn body(self) -> impl View {
                let fired = self.fired;
                text("target").context_menu(vec![
                    menu_item("First", move || fired.set(fired.get() + 1)),
                    menu_divider(),
                    menu_item("Second", || {}),
                ])
            }
        }
        let runtime = Runtime::new();
        let view = One {
            fired: State::new(0),
        };
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let _ = runtime.layout(&view, crate::layout::Proposal::exact(size));
        runtime.context_click(20.0, 8.0);
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        let menu = result
            .overlays
            .iter()
            .find(|overlay| overlay.path == crate::layout::MENU_PATH)
            .expect("open");
        // the divider band: past the first row, inside the gap
        let divider_y = menu.frame.origin.y + 5.0 + 24.0 + 4.0;
        assert!(runtime.pointer_pressed(menu.frame.origin.x + 20.0, divider_y));
        assert_eq!(view.fired.get(), 0, "a divider fires nothing");
        assert!(
            runtime.interaction().menu.is_none(),
            "but the press still closes"
        );
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    struct TabDrag {
        index: usize,
    }

    #[derive(Clone)]
    struct DragBoard {
        clicked: State<usize>,
        landed: State<usize>,
        wrong: State<usize>,
    }

    impl Component for DragBoard {
        fn body(self) -> impl View {
            let clicked = self.clicked;
            let landed = self.landed;
            let wrong = self.wrong;
            vstack!(
                text("tab 2")
                    .on_drag(|| drag(TabDrag { index: 2 }, "tab 2"))
                    .on_click(move || clicked.set(clicked.get() + 1)),
                text("pane").on_drop(move |tab: &TabDrag| landed.set(tab.index)),
                text("trash").on_drop(move |_: &String| wrong.set(wrong.get() + 1)),
            )
            .spacing(30.0)
        }
    }

    #[test]
    fn the_innermost_explanation_wins_the_hover() {
        // the same disease the drop had: a tooltip on a chip inside a
        // card must be the CHIP's, not the card's
        #[derive(Clone, Copy)]
        struct Card;
        impl Component for Card {
            fn body(self) -> impl View {
                vstack!(text("chip").frame(60.0, 20.0).tooltip("the chip"), spacer())
                    .frame(200.0, 80.0)
                    .tooltip("the card")
            }
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let result = runtime.layout(&Card, crate::layout::Proposal::exact(size));
        let chip = result
            .tooltips
            .iter()
            .find(|region| region.rect.size.width == 60.0)
            .expect("the chip explains itself")
            .rect;
        runtime.pointer_moved(chip.origin.x + 4.0, chip.origin.y + 4.0, false);
        for _ in 0..40 {
            runtime.tooltip_tick();
        }
        let shown = runtime
            .interaction()
            .tooltip
            .map(|(text, _, _)| text.to_string());
        assert_eq!(shown.as_deref(), Some("the chip"));
    }

    #[test]
    fn the_innermost_source_is_what_the_hand_lifts() {
        // and again for the lift: pressing a chip inside a draggable
        // card carries the CHIP
        #[derive(Clone, Copy)]
        struct Card;
        impl Component for Card {
            fn body(self) -> impl View {
                vstack!(
                    text("chip")
                        .frame(60.0, 20.0)
                        .on_drag(|| drag(TabDrag { index: 1 }, "chip")),
                    spacer(),
                )
                .frame(200.0, 80.0)
                .on_drag(|| drag(TabDrag { index: 9 }, "card"))
            }
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let result = runtime.layout(&Card, crate::layout::Proposal::exact(size));
        let chip = result
            .drag_sources
            .iter()
            .find(|region| region.rect.size.width == 60.0)
            .expect("the chip lifts")
            .rect;
        runtime.pointer_pressed(chip.origin.x + 4.0, chip.origin.y + 4.0);
        runtime.pointer_moved(chip.origin.x + 4.0, chip.origin.y + 40.0, false);
        let label = runtime
            .interaction()
            .drag
            .map(|live| live.label.to_string());
        assert_eq!(label.as_deref(), Some("chip"));
    }

    /// The nested fixture of PAIN 36: a pane whose strip holds a chip,
    /// both taking the same drag. The chip is strictly inside.
    #[derive(Clone)]
    struct NestedBoard {
        on_chip: State<usize>,
        on_pane: State<usize>,
    }

    impl Component for NestedBoard {
        fn body(self) -> impl View {
            let on_chip = self.on_chip;
            let on_pane = self.on_pane;
            vstack!(
                text("tab 7").on_drag(|| drag(TabDrag { index: 7 }, "tab 7")),
                vstack!(
                    text("chip")
                        .frame(60.0, 20.0)
                        .on_drop(move |tab: &TabDrag| on_chip.set(tab.index)),
                    spacer(),
                )
                .frame(200.0, 80.0)
                .on_drop(move |tab: &TabDrag| on_pane.set(tab.index)),
            )
            .spacing(10.0)
        }
    }

    /// PAIN 36's OTHER shape, and the one the dock actually has: a
    /// transparent catcher laid OVER the pane's body, both accepting
    /// the same drag, and the two the SAME size. Nothing tells them
    /// apart but which is inside which.
    #[derive(Clone)]
    struct CaughtBoard {
        on_catcher: State<usize>,
        on_pane: State<usize>,
    }

    impl Component for CaughtBoard {
        fn body(self) -> impl View {
            let on_catcher = self.on_catcher;
            let on_pane = self.on_pane;
            vstack!(
                text("tab 7").on_drag(|| drag(TabDrag { index: 7 }, "tab 7")),
                zstack!(
                    text("body"),
                    spacer().on_drop(move |tab: &TabDrag| on_catcher.set(tab.index)),
                )
                .frame(200.0, 80.0)
                .on_drop(move |tab: &TabDrag| on_pane.set(tab.index)),
            )
            .spacing(10.0)
        }
    }

    #[test]
    fn a_transparent_catcher_over_a_body_takes_the_drop() {
        use crate::layout::{Proposal, Size};

        let board = CaughtBoard {
            on_catcher: State::new(0),
            on_pane: State::new(0),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&board);
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let result = runtime.layout(&board, Proposal::exact(size));

        // both regions cover the same 200x80 box: only the nesting can
        // decide, which is the whole of pain 36
        let same: Vec<_> = result
            .drops
            .iter()
            .filter(|region| {
                region.frame.size
                    == (Size {
                        width: 200.0,
                        height: 80.0,
                    })
            })
            .collect();
        assert_eq!(
            same.len(),
            2,
            "the catcher and the pane share a box: {same:?}"
        );
        let target = same[0].frame;

        let chip = result.drag_sources.first().expect("the tab lifts").rect;
        runtime.pointer_pressed(chip.origin.x + 2.0, chip.origin.y + 2.0);
        runtime.pointer_moved(chip.origin.x + 2.0, chip.origin.y + 30.0, false);
        let (x, y) = (
            target.origin.x + target.size.width / 2.0,
            target.origin.y + target.size.height / 2.0,
        );
        runtime.pointer_moved(x, y, false);
        runtime.pointer_released(x, y);

        assert_eq!(
            board.on_catcher.get(),
            7,
            "the catcher is inside, so it catches"
        );
        assert_eq!(
            board.on_pane.get(),
            0,
            "and the pane under it hears nothing"
        );
    }

    /// The two targets by their GEOMETRY — never by their index in the
    /// vector, which is the very thing under test.
    fn chip_and_pane(
        result: &crate::layout::LayoutResult,
    ) -> (crate::layout::Rect, crate::layout::Rect) {
        let by_width = |width: f64| {
            result
                .drops
                .iter()
                .find(|region| region.frame.size.width == width)
                .unwrap_or_else(|| panic!("no drop target {width} wide"))
                .frame
        };
        (by_width(60.0), by_width(200.0))
    }

    fn nested_board() -> (Runtime, NestedBoard, Size) {
        let runtime = Runtime::new();
        let view = NestedBoard {
            on_chip: State::new(usize::MAX),
            on_pane: State::new(usize::MAX),
        };
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let _ = runtime.layout(&view, crate::layout::Proposal::exact(size));
        (runtime, view, size)
    }

    #[test]
    fn the_drops_run_outer_before_inner() {
        // the invariant itself, with no pointer in sight: an ancestor is
        // recorded BEFORE the subtree it holds
        let (runtime, view, size) = nested_board();
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        assert_eq!(result.drops.len(), 2);
        let (pane, chip) = (result.drops[0].frame, result.drops[1].frame);
        assert_eq!(
            pane.size,
            Size {
                width: 200.0,
                height: 80.0
            },
            "the outer comes first"
        );
        assert_eq!(
            chip.size,
            Size {
                width: 60.0,
                height: 20.0
            },
            "the inner comes second"
        );
        assert!(
            chip.origin.x >= pane.origin.x
                && chip.origin.y >= pane.origin.y
                && chip.origin.x + chip.size.width <= pane.origin.x + pane.size.width
                && chip.origin.y + chip.size.height <= pane.origin.y + pane.size.height,
            "and the second really sits inside the first"
        );
    }

    #[test]
    fn the_innermost_drop_target_takes_the_drop() {
        let (runtime, view, size) = nested_board();
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        let source = result.drag_sources.first().expect("the chip lifts").rect;
        let (chip, _) = chip_and_pane(&result);

        runtime.pointer_pressed(source.origin.x + 4.0, source.origin.y + 4.0);
        runtime.pointer_moved(source.origin.x + 4.0, source.origin.y + 40.0, false);
        let (x, y) = (chip.origin.x + 4.0, chip.origin.y + 4.0);
        runtime.pointer_moved(x, y, false);
        runtime.pointer_released(x, y);

        assert_eq!(view.on_chip.get(), 7, "the chip took its own drop");
        assert_eq!(view.on_pane.get(), usize::MAX, "and the pane never saw it");
    }

    #[test]
    fn a_drop_outside_the_inner_target_still_reaches_the_ancestor() {
        // the ancestor keeps the ground its children do not cover
        let (runtime, view, size) = nested_board();
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        let source = result.drag_sources.first().expect("the chip lifts").rect;
        let (_, pane) = chip_and_pane(&result);

        runtime.pointer_pressed(source.origin.x + 4.0, source.origin.y + 4.0);
        runtime.pointer_moved(source.origin.x + 4.0, source.origin.y + 40.0, false);
        let (x, y) = (pane.origin.x + 4.0, pane.origin.y + pane.size.height - 4.0);
        runtime.pointer_moved(x, y, false);
        runtime.pointer_released(x, y);

        assert_eq!(view.on_pane.get(), 7);
        assert_eq!(view.on_chip.get(), usize::MAX);
    }

    #[test]
    fn an_inner_target_of_the_wrong_type_lets_the_ancestor_catch() {
        // the depth rule never eats the TYPE filter: an inner target
        // that cannot take this drag is not in the way
        #[derive(Clone)]
        struct Mixed {
            landed: State<usize>,
        }

        impl Component for Mixed {
            fn body(self) -> impl View {
                let landed = self.landed;
                vstack!(
                    text("tab 3").on_drag(|| drag(TabDrag { index: 3 }, "tab 3")),
                    vstack!(
                        text("chip").frame(60.0, 20.0).on_drop(move |_: &String| {}),
                        spacer(),
                    )
                    .frame(200.0, 80.0)
                    .on_drop(move |tab: &TabDrag| landed.set(tab.index)),
                )
                .spacing(10.0)
            }
        }

        let runtime = Runtime::new();
        let view = Mixed {
            landed: State::new(usize::MAX),
        };
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        let source = result.drag_sources.first().expect("it lifts").rect;
        let chip = result
            .drops
            .iter()
            .find(|region| region.frame.size.width == 60.0)
            .expect("the wrong-typed chip is still a region")
            .frame;

        runtime.pointer_pressed(source.origin.x + 4.0, source.origin.y + 4.0);
        runtime.pointer_moved(source.origin.x + 4.0, source.origin.y + 40.0, false);
        let (x, y) = (chip.origin.x + 4.0, chip.origin.y + 4.0);
        runtime.pointer_moved(x, y, false);
        runtime.pointer_released(x, y);

        assert_eq!(
            view.landed.get(),
            3,
            "the pane caught what the chip cannot take"
        );
    }

    #[test]
    fn the_ring_follows_the_innermost_target_and_paints_over_the_child() {
        let (runtime, view, size) = nested_board();
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        let source = result.drag_sources.first().expect("the chip lifts").rect;
        let (chip, _) = chip_and_pane(&result);

        runtime.pointer_pressed(source.origin.x + 4.0, source.origin.y + 4.0);
        runtime.pointer_moved(source.origin.x + 4.0, source.origin.y + 40.0, false);
        runtime.pointer_moved(chip.origin.x + 4.0, chip.origin.y + 4.0, false);
        let over = runtime.layout(&view, crate::layout::Proposal::exact(size));

        let accent = crate::theme::current().accent;
        let rings: Vec<(usize, crate::layout::Rect)> = over
            .display
            .iter()
            .enumerate()
            .filter_map(|(index, command)| match command {
                crate::layout::DrawCommand::StrokeRect {
                    rect, color, width, ..
                } if *color == accent && *width == 2.0 => Some((index, *rect)),
                _ => None,
            })
            .collect();
        assert_eq!(rings.len(), 1, "one target, one ring");
        assert_eq!(rings[0].1, chip, "and it is the INNERMOST target's box");

        // the ring is paint: it covers the child it rings
        let label = over
            .display
            .iter()
            .position(|command| {
                matches!(command, crate::layout::DrawCommand::TextLine { content, .. }
                    if &**content == "chip")
            })
            .expect("the chip's own text is drawn");
        assert!(rings[0].0 > label, "the ring paints AFTER what it rings");
    }

    fn drag_board() -> (Runtime, DragBoard, Size) {
        let runtime = Runtime::new();
        let view = DragBoard {
            clicked: State::new(0),
            landed: State::new(usize::MAX),
            wrong: State::new(0),
        };
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let _ = runtime.layout(&view, crate::layout::Proposal::exact(size));
        (runtime, view, size)
    }

    #[test]
    fn a_click_that_never_moves_stays_a_click() {
        let (runtime, view, _) = drag_board();
        runtime.pointer_pressed(20.0, 8.0);
        runtime.pointer_released(20.0, 8.0);
        assert_eq!(view.clicked.get(), 1, "the press never lifted");
        assert!(runtime.interaction().drag.is_none());
    }

    #[test]
    fn a_lift_carries_the_typed_value_to_its_target() {
        use crate::layout::DRAG_LABEL_PATH;
        let (runtime, view, size) = drag_board();
        // press on the tab, move past the threshold: the drag lifts
        runtime.pointer_pressed(20.0, 8.0);
        assert!(
            runtime.pointer_moved(30.0, 20.0, false),
            "the lift repaints"
        );
        let live = runtime.interaction().drag.expect("a drag is live");
        assert_eq!(&*live.label, "tab 2");
        // the chip follows the cursor as an overlay
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        let chip = result
            .overlays
            .iter()
            .find(|overlay| overlay.path == DRAG_LABEL_PATH)
            .expect("the label rides the pointer");
        let says: Vec<String> = result
            .display
            .iter()
            .skip(chip.display.0)
            .filter_map(|command| match command {
                crate::layout::DrawCommand::TextLine { content, .. } => Some(content.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(says, vec!["tab 2".to_string()]);
        // over the compatible pane: the target rings
        let target = result
            .drops
            .iter()
            .find(|region| region.accepts == std::any::TypeId::of::<TabDrag>())
            .expect("the pane is a target")
            .rect;
        let (cx, cy) = (
            target.origin.x + target.size.width / 2.0,
            target.origin.y + target.size.height / 2.0,
        );
        assert!(runtime.pointer_moved(cx, cy, false));
        assert_eq!(runtime.interaction().drag.unwrap().over, Some(target));
        let ringed = runtime.layout(&view, crate::layout::Proposal::exact(size));
        let accent = crate::theme::current().accent;
        assert!(
            ringed.display.iter().any(|command| matches!(
                command,
                crate::layout::DrawCommand::StrokeRect { color, width, .. }
                    if *color == accent && *width == 2.0
            )),
            "the framework rings the target"
        );
        // the release lands the value, typed — and the click never fired
        runtime.pointer_released(cx, cy);
        assert_eq!(view.landed.get(), 2, "the pane took TabDrag {{ index: 2 }}");
        assert_eq!(view.clicked.get(), 0, "the click died at the lift");
        assert!(runtime.interaction().drag.is_none(), "the drag went home");
        assert_eq!(view.wrong.get(), 0);
    }

    #[test]
    fn a_wrong_type_never_lights_nor_lands() {
        let (runtime, view, size) = drag_board();
        runtime.pointer_pressed(20.0, 8.0);
        runtime.pointer_moved(30.0, 20.0, false);
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        let trash = result
            .drops
            .iter()
            .find(|region| region.accepts == std::any::TypeId::of::<String>())
            .expect("the decoy is a target")
            .rect;
        let (cx, cy) = (
            trash.origin.x + trash.size.width / 2.0,
            trash.origin.y + trash.size.height / 2.0,
        );
        runtime.pointer_moved(cx, cy, false);
        assert_eq!(
            runtime.interaction().drag.unwrap().over,
            None,
            "the types do not meet"
        );
        runtime.pointer_released(cx, cy);
        assert_eq!(view.wrong.get(), 0, "nothing landed");
        assert_eq!(view.landed.get(), usize::MAX);
    }

    #[test]
    fn escape_sends_the_drag_home() {
        let (runtime, view, _) = drag_board();
        runtime.pointer_pressed(20.0, 8.0);
        runtime.pointer_moved(60.0, 40.0, false);
        assert!(runtime.interaction().drag.is_some());
        let handled =
            runtime.key_stroke(crate::action::KeyPattern::key(crate::action::Key::Escape));
        assert!(handled.handled);
        assert!(runtime.interaction().drag.is_none());
        runtime.pointer_released(60.0, 40.0);
        assert_eq!(
            view.landed.get(),
            usize::MAX,
            "a cancelled drag lands nowhere"
        );
        assert_eq!(view.clicked.get(), 0, "and the click stayed dead");
    }

    #[test]
    fn a_rising_press_reaches_the_pane_around_the_box() {
        use std::cell::Cell;

        use crate::custom::{CustomElement, ElementEvent, EventCtx, PaintCtx, Painter, Response};

        struct Surface {
            rises: bool,
            downs: Rc<Cell<usize>>,
        }
        impl CustomElement for Surface {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> Response {
                match event {
                    ElementEvent::PointerDown { .. } => {
                        self.downs.set(self.downs.get() + 1);
                        if self.rises {
                            Response::handled_rising()
                        } else {
                            Response::handled()
                        }
                    }
                    _ => Response::ignored(),
                }
            }
            fn name(&self) -> &str {
                "surface"
            }
        }

        #[derive(Clone)]
        struct Pane {
            rises: State<bool>,
            focused: State<usize>,
            downs: Rc<Cell<usize>>,
        }
        impl Component for Pane {
            fn body(self) -> impl View {
                let focused = self.focused;
                custom(Surface {
                    rises: self.rises.get(),
                    downs: Rc::clone(&self.downs),
                })
                .frame(120.0, 80.0)
                .on_click(move || focused.set(focused.get() + 1))
            }
        }

        let size = Size {
            width: 160.0,
            height: 100.0,
        };
        let runtime = Runtime::new();
        let pane = Pane {
            rises: State::new(false),
            focused: State::new(0),
            downs: Rc::new(Cell::new(0)),
        };
        let _ = runtime.layout(&pane, crate::layout::Proposal::exact(size));
        // the old manners: the box swallows, the pane never hears
        runtime.pointer_pressed(60.0, 40.0);
        runtime.pointer_released(60.0, 40.0);
        assert_eq!(pane.downs.get(), 1, "the box heard the press");
        assert_eq!(pane.focused.get(), 0, "a handled press stops, as ever");

        // the new answer: handled AND rising — one click does both
        pane.rises.set(true);
        let _ = runtime.layout(&pane, crate::layout::Proposal::exact(size));
        runtime.pointer_pressed(60.0, 40.0);
        let fired = runtime.pointer_released(60.0, 40.0);
        assert_eq!(pane.downs.get(), 2, "the box still heard the press");
        assert_eq!(pane.focused.get(), 1, "and the pane's click fired");
        assert!(fired.is_some());

        // released OUTSIDE the pane: the risen press dies quietly
        runtime.pointer_pressed(60.0, 40.0);
        runtime.pointer_released(150.0, 95.0);
        assert_eq!(pane.focused.get(), 1, "up-outside is button manners");
    }

    #[test]
    fn a_region_can_travel_sideways_and_both_ways() {
        #[derive(Clone, Copy)]
        struct Sheet;
        impl Component for Sheet {
            fn body(self) -> impl View {
                scroll(
                    vstack!(
                        text("a wide row that runs far past the viewport edge"),
                        text("and a second one below it"),
                        text("and a third"),
                    )
                    .spacing(30.0),
                )
                .both_axes()
                .frame(120.0, 60.0)
            }
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 140.0,
            height: 80.0,
        };
        let result = runtime.layout(&Sheet, crate::layout::Proposal::exact(size));
        let region = result.scrolls.first().expect("the region registered");
        assert!(region.content.width > 120.0, "the content keeps its width");
        assert!(region.content.height > 60.0, "and its height");

        // the wheel travels BOTH ways and clamps per axis
        assert!(runtime.wheel(60.0, 30.0, -4.0, -6.0));
        runtime
            .layout(&Sheet, crate::layout::Proposal::exact(size))
            .scrolls
            .first()
            .map(|_| ())
            .expect("still there");
        // a huge wheel pins to the far corner instead of flying off
        runtime.wheel(60.0, 30.0, -100_000.0, -100_000.0);
        let pinned = runtime.layout(&Sheet, crate::layout::Proposal::exact(size));
        let region = pinned.scrolls.first().unwrap();
        // both thumbs paint: the vertical lane hugs the right edge,
        // the horizontal one lies along the bottom
        let scrollbar = crate::theme::current().scrollbar;
        let thumbs: Vec<crate::layout::Rect> = pinned
            .display
            .iter()
            .filter_map(|command| match command {
                crate::layout::DrawCommand::FillRect { rect, color, .. } if *color == scrollbar => {
                    Some(*rect)
                }
                _ => None,
            })
            .collect();
        assert_eq!(thumbs.len(), 2, "one thumb per travelling axis");
        assert!(
            thumbs.iter().any(|rect| rect.size.height > rect.size.width),
            "the tall one"
        );
        assert!(
            thumbs.iter().any(|rect| rect.size.width > rect.size.height),
            "the flat one"
        );
        let _ = region;
    }

    #[test]
    fn a_sideways_only_region_ignores_the_vertical_wheel() {
        #[derive(Clone, Copy)]
        struct Line;
        impl Component for Line {
            fn body(self) -> impl View {
                scroll(text("one very long unwrapped line of code that overflows"))
                    .horizontal()
                    .frame(100.0, 24.0)
            }
        }
        let runtime = Runtime::new();
        let size = Size {
            width: 120.0,
            height: 40.0,
        };
        let _ = runtime.layout(&Line, crate::layout::Proposal::exact(size));
        // dy alone finds no travel; dx moves it
        assert!(
            !runtime.wheel(50.0, 12.0, 0.0, -5.0),
            "no vertical travel to take"
        );
        assert!(
            runtime.wheel(50.0, 12.0, -5.0, 0.0),
            "sideways is the whole point"
        );
    }

    #[test]
    fn a_table_stands_on_columns_and_windows_its_rows() {
        #[derive(Clone, Copy)]
        struct Sheet;
        impl Component for Sheet {
            fn body(self) -> impl View {
                table(
                    vec![
                        column("Name", 200.0),
                        column("Kind", 90.0),
                        column("Size", 80.0),
                        column("Modified", 140.0),
                    ],
                    10_000,
                    |row| row.to_string(),
                    |row, col| text(format!("r{row}c{col}")),
                )
                .frame(260.0, 120.0)
            }
        }

        let runtime = Runtime::new();
        // as a shell mounts it: the list holds what the glass can show
        runtime.drop_unseen();
        let size = Size {
            width: 280.0,
            height: 140.0,
        };
        let result = runtime.layout(&Sheet, crate::layout::Proposal::exact(size));

        // two regions: the sideways sheet and the vertical rows
        assert_eq!(result.scrolls.len(), 2, "{:?}", result.scrolls);
        let across = result
            .scrolls
            .iter()
            .find(|region| region.content.width > 400.0)
            .expect("the sideways region spans the columns");
        assert_eq!(across.content.width, 510.0, "the columns add up");
        let down = result
            .scrolls
            .iter()
            .find(|region| region.content.height > 1000.0)
            .expect("the rows make the tall region");
        assert!(
            down.content.height >= 10_000.0 * 26.0,
            "every row exists in geometry"
        );

        // ten thousand rows, a SCREENFUL of text painted
        let cells = result
            .display
            .iter()
            .filter(|command| {
                matches!(command, crate::layout::DrawCommand::TextLine { content, .. }
                    if content.starts_with('r'))
            })
            .count();
        assert!(cells < 200, "the window stays a screenful: {cells}");
        // the header paints the titles its window shows: the sheet is 510
        // points of columns behind 260 of glass, so `Name` and the near
        // edge of `Kind` — the other two are geometry until a wheel
        // brings them
        let headers = |result: &crate::layout::LayoutResult| {
            result
                .display
                .iter()
                .filter_map(|command| match command {
                    crate::layout::DrawCommand::TextLine { content, .. }
                        if ["Name", "Kind", "Size", "Modified"].contains(&&**content) =>
                    {
                        Some(content.to_string())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(headers(&result), ["Name", "Kind"]);

        // a vertical wheel moves the rows and leaves the header put
        assert!(runtime.wheel(100.0, 80.0, 0.0, -52.0));
        let scrolled = runtime.layout(&Sheet, crate::layout::Proposal::exact(size));
        let first_cell_y = scrolled.display.iter().find_map(|command| match command {
            crate::layout::DrawCommand::TextLine {
                origin, content, ..
            } if content.starts_with("r2c") => Some(origin.y),
            _ => None,
        });
        assert!(first_cell_y.is_some(), "row 2 rode into view");
        let header_y = scrolled
            .display
            .iter()
            .find_map(|command| match command {
                crate::layout::DrawCommand::TextLine {
                    origin, content, ..
                } if &**content == "Name" => Some(origin.y),
                _ => None,
            })
            .expect("the header stays");
        assert!(header_y < 26.0, "the header never scrolls away: {header_y}");

        // a sideways wheel slides header AND rows together, in step
        let name_x = |result: &crate::layout::LayoutResult| {
            result
                .display
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine {
                        origin, content, ..
                    } if &**content == "Name" => Some(origin.x),
                    _ => None,
                })
                .expect("the header is painted")
        };
        let cell_x = |result: &crate::layout::LayoutResult| {
            result
                .display
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine {
                        origin, content, ..
                    } if content.starts_with("r2c0") => Some(origin.x),
                    _ => None,
                })
                .expect("the cell is painted")
        };
        let before = (name_x(&scrolled), cell_x(&scrolled));
        assert!(runtime.wheel(100.0, 80.0, -60.0, 0.0));
        let slid = runtime.layout(&Sheet, crate::layout::Proposal::exact(size));
        assert_eq!(
            name_x(&slid),
            before.0 - 60.0,
            "the header slid with its columns"
        );
        assert_eq!(cell_x(&slid), before.1 - 60.0, "and the rows slid in step");
        assert_eq!(
            headers(&slid),
            ["Name", "Kind", "Size"],
            "and the wheel brought a third title"
        );
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    struct Tab {
        index: usize,
    }

    /// The three questions pain 31 asks of one drop: WHERE it landed,
    /// where the hand is WHILE it moves, and whether a target that is
    /// half scrolled away still tells the truth.
    #[test]
    fn a_drop_says_where_it_landed() {
        #[derive(Clone)]
        struct Board {
            landed: State<(usize, usize)>,
            zone: State<Option<(usize, usize)>>,
        }
        impl Component for Board {
            fn body(self) -> impl View {
                let landed = self.landed;
                let zone = self.zone;
                // a pane body: 200x100, dropped on by quadrant
                vstack!(
                    text("tab").on_drag(|| drag(Tab { index: 7 }, "tab 7")),
                    empty()
                        .frame(200.0, 100.0)
                        .on_drop_at(move |_: &Tab, at| {
                            let (x, y) = at.fraction();
                            landed.set(((x * 100.0) as usize, (y * 100.0) as usize));
                        })
                        .preview(move |at| {
                            zone.set(at.map(|at| {
                                let (x, y) = at.fraction();
                                ((x * 100.0) as usize, (y * 100.0) as usize)
                            }))
                        }),
                )
                .spacing(0.0)
            }
        }

        let runtime = Runtime::new();
        let view = Board {
            landed: State::new((0, 0)),
            zone: State::new(None),
        };
        let size = Size {
            width: 220.0,
            height: 160.0,
        };
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        let target = result.drops.first().expect("the body accepts").frame;
        let source = result.drag_sources.first().expect("the tab lifts").rect;

        // lift the tab, then travel to the target's own quarter point
        runtime.pointer_pressed(
            source.origin.x + source.size.width / 2.0,
            source.origin.y + source.size.height / 2.0,
        );
        runtime.pointer_moved(source.origin.x + 30.0, source.origin.y + 30.0, false);
        assert!(runtime.interaction().drag.is_some(), "the drag lifted");
        let quarter = (
            target.origin.x + target.size.width * 0.25,
            target.origin.y + target.size.height * 0.75,
        );
        runtime.pointer_moved(quarter.0, quarter.1, false);
        // the preview heard the place WHILE the drag moves — this is
        // the whole of pain 31: the veil can be painted now
        assert_eq!(
            view.zone.get(),
            Some((25, 75)),
            "the hand reports its quarter"
        );

        // the framework's ring stands down for a box that previews
        let ringed = runtime
            .layout(&view, crate::layout::Proposal::exact(size))
            .display
            .iter()
            .any(|command| {
                matches!(command,
                crate::layout::DrawCommand::StrokeRect { color, width, .. }
                    if *color == crate::theme::current().accent && *width == 2.0)
            });
        assert!(
            !ringed,
            "the app paints its own preview, so the ring keeps quiet"
        );

        // the release lands the value AND the place, and closes the
        // preview before the action runs
        runtime.pointer_released(quarter.0, quarter.1);
        assert_eq!(view.landed.get(), (25, 75), "the drop knows its quadrant");
        assert_eq!(view.zone.get(), None, "the preview closed with the gesture");
    }

    #[test]
    fn a_preview_hears_the_leave_and_the_escape() {
        #[derive(Clone)]
        struct Board {
            seen: State<Vec<String>>,
        }
        impl Component for Board {
            fn body(self) -> impl View {
                let seen = self.seen;
                vstack!(
                    text("tab").on_drag(|| drag(Tab { index: 1 }, "tab")),
                    empty()
                        .frame(80.0, 40.0)
                        .on_drop_at(|_: &Tab, _| {})
                        .preview({
                            move |at| {
                                let mut log = seen.get();
                                log.push(match at {
                                    Some(_) => "over".to_string(),
                                    None => "left".to_string(),
                                });
                                seen.set(log);
                            }
                        }),
                    empty().frame(80.0, 40.0),
                )
                .spacing(0.0)
            }
        }

        let runtime = Runtime::new();
        let view = Board {
            seen: State::new(Vec::new()),
        };
        let size = Size {
            width: 120.0,
            height: 200.0,
        };
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        let target = result.drops.first().expect("a target").frame;
        let source = result.drag_sources.first().expect("the tab lifts").rect;
        let inside = (
            target.origin.x + target.size.width / 2.0,
            target.origin.y + target.size.height / 2.0,
        );

        runtime.pointer_pressed(
            source.origin.x + source.size.width / 2.0,
            source.origin.y + source.size.height / 2.0,
        );
        // lift sideways, away from the target below
        runtime.pointer_moved(source.origin.x + 40.0, source.origin.y, false);
        runtime.pointer_moved(inside.0, inside.1, false);
        assert_eq!(
            view.seen.get(),
            vec!["over".to_string()],
            "entering speaks once"
        );

        // moving WITHIN the same box does not re-enter, it just moves
        runtime.pointer_moved(inside.0 + 4.0, inside.1 + 4.0, false);
        assert_eq!(
            view.seen.get(),
            vec!["over".to_string(), "over".to_string()]
        );

        // leaving the box: exactly ONE None, no matter how far it goes
        runtime.pointer_moved(inside.0, target.origin.y + target.size.height + 30.0, false);
        runtime.pointer_moved(inside.0, target.origin.y + target.size.height + 40.0, false);
        let log = view.seen.get();
        assert_eq!(log.last().map(String::as_str), Some("left"));
        assert_eq!(
            log.iter().filter(|entry| *entry == "left").count(),
            1,
            "leaving speaks once, not once per move: {log:?}"
        );

        // back in, then Escape — the preview must not be left hanging
        runtime.pointer_moved(inside.0, inside.1, false);
        assert_eq!(view.seen.get().last().map(String::as_str), Some("over"));
        let handled =
            runtime.key_stroke(crate::action::KeyPattern::key(crate::action::Key::Escape));
        assert!(handled.handled, "escape cancelled the drag");
        assert_eq!(
            view.seen.get().last().map(String::as_str),
            Some("left"),
            "a cancelled drag closes the preview"
        );
    }

    /// The trap: a target half scrolled out of view. The rect a drop
    /// HITS is the visible slice; the box it reports against must be
    /// the whole one, or every quadrant lies.
    #[test]
    fn a_scrolled_target_still_tells_the_truth() {
        #[derive(Clone)]
        struct Board {
            at: State<Option<(i64, i64)>>,
        }
        impl Component for Board {
            fn body(self) -> impl View {
                let at = self.at;
                vstack!(
                    text("tab").on_drag(|| drag(Tab { index: 0 }, "t")),
                    scroll(
                        vstack!(
                            empty().frame(100.0, 60.0),
                            empty()
                                .frame(100.0, 100.0)
                                .on_drop_at(move |_: &Tab, place| {
                                    at.set(Some((place.local.y as i64, place.size.height as i64)))
                                }),
                        )
                        .spacing(0.0)
                    )
                    .frame(100.0, 80.0),
                )
                .spacing(0.0)
            }
        }

        let runtime = Runtime::new();
        let view = Board {
            at: State::new(None),
        };
        let size = Size {
            width: 120.0,
            height: 200.0,
        };
        let _ = runtime.layout(&view, crate::layout::Proposal::exact(size));
        // scroll the target halfway up under its clip
        let region = runtime
            .layout(&view, crate::layout::Proposal::exact(size))
            .scrolls
            .first()
            .map(|region| region.path.clone())
            .expect("a region");
        // all the way down: the target's top now sits ABOVE the clip,
        // so its visible slice starts twenty points into its own box
        runtime.set_scroll_offset(&region, crate::layout::Point { x: 0.0, y: 80.0 });
        let result = runtime.layout(&view, crate::layout::Proposal::exact(size));
        let target = result.drops.first().expect("the target is placed");
        assert!(
            target.rect.size.height < target.frame.size.height,
            "the visible slice IS smaller: {:?} vs {:?}",
            target.rect.size,
            target.frame.size
        );

        // drop at the top edge of what is VISIBLE — which is 20pt down
        // the target's own box, not zero
        let source = result.drag_sources.first().expect("the tab lifts").rect;
        runtime.pointer_pressed(
            source.origin.x + source.size.width / 2.0,
            source.origin.y + source.size.height / 2.0,
        );
        runtime.pointer_moved(source.origin.x + 30.0, source.origin.y + 20.0, false);
        let visible_top = (target.rect.origin.x + 10.0, target.rect.origin.y + 1.0);
        runtime.pointer_released(visible_top.0, visible_top.1);
        let (local_y, height) = view.at.get().expect("it landed");
        assert_eq!(height, 100, "the box it reports against is the WHOLE one");
        assert!(
            (20..=22).contains(&local_y),
            "the place is measured down the target's own box, not the slice: {local_y}"
        );
    }

    /// Element mode never reads the draw list, so the drop ring had to
    /// become an ELEMENT there — and a drag has to be possible in that
    /// mode at all, which needs the pointer-move door the glue opens
    /// only for an armed press.
    #[test]
    fn in_element_mode_the_ring_is_a_box_and_the_drag_still_lifts() {
        #[derive(Clone, Copy)]
        struct Board;
        impl Component for Board {
            fn body(self) -> impl View {
                vstack!(
                    text("tab").on_drag(|| drag(Tab { index: 3 }, "tab 3")),
                    // NO preview declared: this one wears the
                    // framework's ring, and must wear it in the browser
                    text("pane").frame(80.0, 40.0).on_drop(|_: &Tab| {}),
                )
                .spacing(0.0)
            }
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 120.0,
            height: 120.0,
        };
        let mount = runtime.dom_frame(&Board, size);
        let accent = crate::theme::current().accent;
        let ringed = |patches: &[crate::dom::DomPatch]| {
            patches.iter().any(|patch| {
                matches!(patch,
                crate::dom::DomPatch::DefineRule { style, .. }
                    if style.border == Some((accent, 2.0)))
            })
        };
        assert!(!ringed(&mount), "no drag, no ring");

        // the drag lifts through the very door the element mode opens
        let geometry = runtime.layout(&Board, crate::layout::Proposal::exact(size));
        let source = geometry.drag_sources.first().expect("the tab lifts").rect;
        let target = geometry.drops.first().expect("the pane accepts").rect;
        runtime.pointer_pressed(
            source.origin.x + source.size.width / 2.0,
            source.origin.y + source.size.height / 2.0,
        );
        assert!(
            runtime.drag_armed(),
            "the press armed it — this is what the glue asks"
        );
        runtime.pointer_moved(source.origin.x + 40.0, source.origin.y, false);
        runtime.pointer_moved(
            target.origin.x + target.size.width / 2.0,
            target.origin.y + target.size.height / 2.0,
            false,
        );
        assert!(
            runtime.interaction().drag.is_some(),
            "the drag is live in this mode too"
        );

        // the ring reached the browser as a bordered box
        let over = runtime.dom_frame(&Board, size);
        assert!(ringed(&over), "the ring is an element: {over:#?}");

        // and it leaves with the gesture
        runtime.pointer_released(
            target.origin.x + target.size.width / 2.0,
            target.origin.y + target.size.height / 2.0,
        );
        let after = runtime.dom_frame(&Board, size);
        assert!(
            after
                .iter()
                .any(|patch| matches!(patch, crate::dom::DomPatch::Remove { .. })),
            "the ring element dies with the drag: {after:#?}"
        );
    }

    #[test]
    fn the_text_can_lean_and_the_lean_is_its_own_font() {
        use crate::text_engine::{FontSpec, Slant, Weight};

        #[derive(Clone, Copy)]
        struct Tabs;
        impl Component for Tabs {
            fn body(self) -> impl View {
                vstack!(
                    // the preview tab of an editor: leaning says "you
                    // are only looking"
                    text("preview.rs").italic(),
                    text("pinned.rs"),
                    text("both").bold().italic(),
                    // the same sentence, written the two ways a hand
                    // writes it. The second is the one that comes out
                    // first: the face belongs to the view, the lean to
                    // the state — and neither order may lose one
                    text("lean first").italic().font(Font::Callout),
                    text("role first").font(Font::Callout).italic(),
                    text("mono").font(Font::Callout).monospaced(),
                )
                .spacing(0.0)
            }
        }

        let runtime = Runtime::new();
        let result = runtime.layout(
            &Tabs,
            crate::layout::Proposal::exact(Size {
                width: 200.0,
                height: 180.0,
            }),
        );
        let fonts: Vec<(String, FontSpec)> = result
            .display
            .iter()
            .filter_map(|command| match command {
                crate::layout::DrawCommand::TextLine { content, font, .. } => {
                    Some((content.to_string(), *font))
                }
                _ => None,
            })
            .collect();
        assert_eq!(fonts[0].1.slant, Slant::Italic, "the preview leans");
        assert_eq!(fonts[1].1.slant, Slant::Upright, "the pinned one does not");
        // the two modifiers compose: each carries only its own field
        assert_eq!(fonts[2].1.slant, Slant::Italic);
        assert_eq!(fonts[2].1.weight, Weight::Bold);
        // and the ORDER cannot matter, because a modifier can only undo
        // what it names: a role names a size and a weight, never a lean
        // and never a face design
        assert_eq!(fonts[3].1.slant, Slant::Italic, "lean, then role");
        assert_eq!(fonts[3].1.size, 12.0, "and the role still sized it");
        assert_eq!(
            fonts[4].1.slant,
            Slant::Italic,
            "role, then lean — the silent one"
        );
        assert_eq!(fonts[4].1.size, 12.0);
        assert_eq!(
            fonts[3].1, fonts[4].1,
            "the same sentence, either way round"
        );
        assert_eq!(
            fonts[5].1.design,
            crate::text_engine::FontDesign::Mono,
            "and a role does not undo a face either",
        );

        // the LEAN is part of the font's identity: an upright and a
        // leaning line are two cache entries, never one answering for
        // the other
        let upright = FontSpec::DEFAULT;
        let leaning = FontSpec {
            slant: Slant::Italic,
            ..FontSpec::DEFAULT
        };
        assert_ne!(upright.key(), leaning.key());

        // and the print says it, beside .bold()
        let printed = runtime.render(&text("x").italic());
        assert!(printed.contains("[.italic()]"), "{printed}");
    }

    #[test]
    fn a_wrapped_line_sits_where_the_alignment_puts_it() {
        use crate::layout::{DrawCommand, Proposal};
        use motor::views::TextAlignment;
        let runtime = Runtime::new();
        let line_lefts = |display: &crate::layout::DisplayList| -> Vec<f64> {
            display
                .iter()
                .filter_map(|command| match command {
                    DrawCommand::TextLine { origin, .. } => Some(origin.x),
                    _ => None,
                })
                .collect()
        };
        // PixelFont: 8px a glyph. "aa bbbb" wraps in a 40pt column into
        // "aa" (16 wide) and "bbbb" (32) — centred, they start at 12 and
        // 4; trailing, at 24 and 8.
        let centred = text("aa bbbb")
            .multiline_text_alignment(TextAlignment::Center)
            .frame_width(40.0);
        assert_eq!(
            line_lefts(&runtime.layout(&centred, Proposal::unspecified()).display),
            vec![12.0, 4.0],
            "each line centres on its own width"
        );
        let trailing = text("aa bbbb")
            .multiline_text_alignment(TextAlignment::Trailing)
            .frame_width(40.0);
        assert_eq!(
            line_lefts(&runtime.layout(&trailing, Proposal::unspecified()).display),
            vec![24.0, 8.0]
        );
        // unset, every line starts at the leading edge, as they always did
        let plain = text("aa bbbb").frame_width(40.0);
        assert_eq!(
            line_lefts(&runtime.layout(&plain, Proposal::unspecified()).display),
            vec![0.0, 0.0]
        );
    }

    #[test]
    fn the_line_box_reaches_the_browser_on_the_wire() {
        use crate::text_engine::FontSpec;

        let stepped = crate::dom::DomText {
            content: std::sync::Arc::from("a paragraph"),
            color: Color::hex(0x202531),
            inherits_ink: false,
            font: FontSpec::DEFAULT,
            line_height: Some(24.0),
            text_align: None,
            highlights: None,
            truncation: None,
            inherits_face: false,
        };
        let with = crate::dom::encode(&[look_with(stepped)]);
        let plain = crate::dom::DomText {
            content: std::sync::Arc::from("a paragraph"),
            color: Color::hex(0x202531),
            inherits_ink: false,
            font: FontSpec::DEFAULT,
            line_height: None,
            text_align: None,
            highlights: None,
            truncation: None,
            inherits_face: false,
        };
        let without = crate::dom::encode(&[look_with(plain)]);

        // the same stream, four bytes apart — the line box is an f32
        // beside the family, and NONE travels as a plain zero
        assert_eq!(with.len(), without.len());
        assert_ne!(with, without);
        assert!(
            without
                .windows(4)
                .any(|window| window == 0f32.to_le_bytes())
        );
        assert!(with.windows(4).any(|window| window == 24f32.to_le_bytes()));
    }

    #[test]
    fn the_lean_reaches_the_browser_on_the_wire() {
        use crate::text_engine::{FontSpec, Slant};

        let leaning = crate::dom::DomText {
            content: std::sync::Arc::from("preview.rs"),
            color: Color::hex(0x202531),
            inherits_ink: false,
            font: FontSpec {
                slant: Slant::Italic,
                ..FontSpec::DEFAULT
            },
            line_height: None,
            text_align: None,
            highlights: None,
            truncation: None,
            inherits_face: false,
        };
        let bytes = crate::dom::encode(&[look_with(leaning)]);
        let upright = crate::dom::DomText {
            content: std::sync::Arc::from("preview.rs"),
            color: Color::hex(0x202531),
            inherits_ink: false,
            font: FontSpec::DEFAULT,
            line_height: None,
            text_align: None,
            highlights: None,
            truncation: None,
            inherits_face: false,
        };
        let plain = crate::dom::encode(&[look_with(upright)]);

        // the same stream, ONE byte apart — the slant is a flag beside
        // mono, not a payload that grows the wire
        assert_eq!(plain.len(), bytes.len(), "one byte either way");
        let differing: Vec<usize> = plain
            .iter()
            .zip(&bytes)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            differing.len(),
            1,
            "exactly one byte says it leans: {differing:?}"
        );
        let at = differing[0];
        assert_eq!((plain[at], bytes[at]), (0, 1));
        // and it rides right after the mono flag
        assert_eq!(bytes[at - 1], 0, "mono sits before it");
    }

    /// The contract pain 34 was missing: `Key::Char` names the key by
    /// what it types with NO modifier, so a chord on shifted
    /// punctuation is spellable at all. The engine cannot press a real
    /// key — what it CAN pin is that the vocabulary is unambiguous and
    /// that a shell reporting the shifted twin produces a pattern that
    /// does not match, which is exactly the bug the port hit.
    #[test]
    fn a_chord_names_the_key_not_the_character_it_types() {
        use crate::action::{Key, KeyPattern};

        let spec = KeyPattern::command_shift(Key::Char('\\'));
        // what a shell that reports the SHIFTED character would build
        let shifted_twin = KeyPattern::command_shift(Key::Char('|'));
        assert_ne!(
            spec, shifted_twin,
            "the twin is a DIFFERENT pattern — hence the dead chord"
        );

        // the keymap matches on the pattern whole, so the spec answers
        // only for the spec
        let runtime = Runtime::new();
        let split = crate::action::ActionId("test.split");
        runtime.bind(spec, split);
        assert_eq!(runtime.match_key(&spec), Some(split));
        assert_eq!(
            runtime.match_key(&shifted_twin),
            None,
            "a shell that hands over the shifted char finds nothing bound"
        );

        // and the letters that survived by accident: lowercasing is why
        // command-shift-G lives, and it says nothing about punctuation
        assert_eq!(
            KeyPattern::command_shift(Key::Char('g')),
            KeyPattern::command_shift(Key::Char('G'.to_ascii_lowercase()))
        );
    }

    // MARK: - Touch: the finger speaks the pointer's vocabulary

    /// A static screen: the finger lands on a button and lifts. The
    /// press shows at once (nothing under it can pan), the lift fires,
    /// and afterwards NOTHING hovers — a lifted finger is not there.
    /// **The chrome follows the hand, not the machine.** A box that
    /// paints selection pins a thumb can grab, or a bar of actions over
    /// them, must not paint them for a cursor — and one device is a
    /// mouse this minute and a finger the next, so the question is what
    /// the LAST input was.
    ///
    /// The answer has to be right from inside the app's own handler,
    /// which is the moment a box asks it; the touch road spends its
    /// gestures through the pointer's own doors, so the naive reading
    /// would be a mouse every time.
    #[test]
    fn the_modality_follows_the_last_hand_on_the_machine() {
        use std::cell::Cell;
        use std::rc::Rc;

        struct Asking {
            saw: Rc<Cell<Option<bool>>>,
        }

        impl crate::custom::CustomElement for Asking {
            fn name(&self) -> &'static str {
                "asking"
            }

            fn measure(
                &self,
                proposal: crate::layout::Proposal,
                _metrics: &crate::custom::Metrics<'_>,
            ) -> Size {
                Size {
                    width: proposal.width.unwrap_or(40.0),
                    height: proposal.height.unwrap_or(40.0),
                }
            }

            fn event(
                &self,
                event: &crate::custom::ElementEvent,
                ctx: &crate::custom::EventCtx<'_>,
            ) -> crate::custom::Response {
                if matches!(event, crate::custom::ElementEvent::PointerDown { .. }) {
                    // asked from INSIDE the event, which is the only
                    // moment the answer decides anything
                    self.saw.set(Some(ctx.touch));
                }
                crate::custom::Response::handled()
            }

            fn paint(
                &self,
                _ctx: &crate::custom::PaintCtx<'_>,
                _painter: &mut crate::custom::Painter<'_>,
            ) {
            }
        }

        #[derive(Clone)]
        struct Board {
            saw: Rc<Cell<Option<bool>>>,
        }

        impl Component for Board {
            fn body(self) -> impl View {
                custom(Asking { saw: self.saw })
            }
        }

        let saw = Rc::new(Cell::new(None));
        let view = Board {
            saw: Rc::clone(&saw),
        };
        let runtime = Runtime::new();
        let size = Size {
            width: 100.0,
            height: 100.0,
        };
        let _ = runtime.display_frame(&view, size);

        assert!(
            !runtime.last_input_was_touch(),
            "a runtime nobody has touched reads as a mouse"
        );

        runtime.touch_began(1, 50.0, 50.0, 1);
        runtime.touch_ended(1, 50.0, 50.0);
        assert_eq!(
            saw.get(),
            Some(true),
            "the finger's press says so to the box"
        );
        assert!(
            runtime.last_input_was_touch(),
            "and the modality outlives the gesture"
        );

        saw.set(None);
        runtime.pointer_clicked(50.0, 50.0, 1, crate::action::Modifiers::NONE);
        assert_eq!(saw.get(), Some(false), "a mouse click is a mouse");
        assert!(
            !runtime.last_input_was_touch(),
            "the hand changed and the chrome follows"
        );

        // …and back, because the machine did not change — the hand did
        runtime.touch_began(2, 50.0, 50.0, 1);
        assert!(runtime.last_input_was_touch());
        runtime.touch_ended(2, 50.0, 50.0);
    }

    /// **A frame does not speak for the hand.** A finger is down and a
    /// box has it; the frame the press asked for must not announce that a
    /// mouse arrived, and the gesture must survive the frame.
    ///
    /// A frame re-reads the pointer so hover stays honest when content
    /// moves under a STILL MOUSE. Entered on a touch surface that re-read
    /// is a lie — `note_pointer_source` reads any pointer door outside a
    /// touch spend as a mouse — and the lie is expensive: a view that
    /// shapes itself on the modality (pins for a finger, a menu region for
    /// a cursor) rebuilds mid-gesture, the grabbed box lands at another
    /// path, and the drag dies in the air with the finger still on the
    /// glass. That is what it did to the phone's selection pins
    /// (owner-reported 2026-09-12: *"ela fica piscando quando puxo mas nao
    /// muda de lugar"*).
    #[test]
    fn a_frame_does_not_speak_for_the_hand() {
        use std::cell::Cell;
        use std::rc::Rc;

        /// A box that takes the finger at any point and counts the moves
        /// it hears while it holds it.
        struct Held {
            moves: Rc<Cell<usize>>,
        }

        impl crate::custom::CustomElement for Held {
            fn name(&self) -> &'static str {
                "held"
            }

            fn measure(
                &self,
                proposal: crate::layout::Proposal,
                _metrics: &crate::custom::Metrics<'_>,
            ) -> Size {
                Size {
                    width: proposal.width.unwrap_or(40.0),
                    height: proposal.height.unwrap_or(40.0),
                }
            }

            fn grabs_at(&self, _at: crate::layout::Point) -> bool {
                true
            }

            fn event(
                &self,
                event: &crate::custom::ElementEvent,
                _ctx: &crate::custom::EventCtx<'_>,
            ) -> crate::custom::Response {
                if matches!(event, crate::custom::ElementEvent::PointerMoved { .. }) {
                    self.moves.set(self.moves.get() + 1);
                }
                crate::custom::Response::handled()
            }

            fn paint(
                &self,
                _ctx: &crate::custom::PaintCtx<'_>,
                _painter: &mut crate::custom::Painter<'_>,
            ) {
            }
        }

        #[derive(Clone)]
        struct Board {
            moves: Rc<Cell<usize>>,
        }

        impl Component for Board {
            fn body(self) -> impl View {
                custom(Held { moves: self.moves })
            }
        }

        let moves = Rc::new(Cell::new(0));
        let view = Board {
            moves: Rc::clone(&moves),
        };
        let runtime = Runtime::new();
        let size = Size {
            width: 100.0,
            height: 100.0,
        };
        let _ = runtime.display_frame(&view, size);

        runtime.touch_began(1, 50.0, 50.0, 1);
        assert!(runtime.last_input_was_touch(), "the finger is on the glass");

        // every step of a drag paints, and the paint is where this broke
        let _ = runtime.display_frame(&view, size);
        assert!(
            runtime.last_input_was_touch(),
            "a frame is not an input: the hand is still the one that pressed",
        );

        runtime.touch_moved(1, 40.0, 50.0);
        let _ = runtime.display_frame(&view, size);
        runtime.touch_moved(1, 30.0, 50.0);
        assert_eq!(
            moves.get(),
            2,
            "and the box that took the press hears every move"
        );
        runtime.touch_ended(1, 30.0, 50.0);
    }

    #[test]
    fn a_tap_fires_the_button_and_leaves_nothing_hovered() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone)]
        struct Tapper {
            count: State<usize>,
        }
        impl Component for Tapper {
            fn body(self) -> impl View {
                let count = self.count;
                vstack!(button(text("tap"), move || count.add(1)), spacer())
            }
        }

        let view = Tapper {
            count: State::new(0),
        };
        let runtime = Runtime::new();
        let size = Size {
            width: 200.0,
            height: 100.0,
        };
        let _ = runtime.display_frame(&view, size);
        let (_, rect) = runtime
            .layout(&view, Proposal::exact(size))
            .hits
            .first()
            .cloned()
            .expect("the button is a target");
        let (x, y) = (
            rect.origin.x + rect.size.width / 2.0,
            rect.origin.y + rect.size.height / 2.0,
        );

        assert!(runtime.touch_began(1, x, y, 1), "the press paints at once");
        assert!(
            runtime.interaction().pressed.is_some(),
            "nothing here pans: the press is sure"
        );
        assert!(
            runtime.wants_frame(),
            "a still press listens for a menu until the hold is spent"
        );
        runtime.touch_ended(1, x, y);
        assert_eq!(view.count.get(), 1, "the lift fired");
        let after = runtime.interaction();
        assert_eq!(after.pressed, None);
        assert_eq!(after.hovered, None, "a lifted finger hovers nothing");
        assert_eq!(after.pointer, None);
        assert!(!runtime.wants_frame(), "and the clock rests after the lift");
    }

    /// A finger over a list: within the slop nothing is said; past it
    /// the content slides with the finger, and the row under the finger
    /// never fires — the press it waited with is never sent.
    #[test]
    fn a_pan_over_a_list_scrolls_and_the_row_never_fires() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone)]
        struct Rows {
            fired: State<usize>,
        }
        impl Component for Rows {
            fn body(self) -> impl View {
                let fired = self.fired;
                list(
                    (0..100).collect::<Vec<usize>>(),
                    |row| format!("row{row}"),
                    move |row| button(text(format!("item {row}")), move || fired.add(1)),
                )
            }
        }

        let view = Rows {
            fired: State::new(0),
        };
        let runtime = Runtime::new();
        let size = Size {
            width: 200.0,
            height: 100.0,
        };
        let _ = runtime.display_frame(&view, size);
        let region = runtime
            .layout(&view, Proposal::exact(size))
            .scrolls
            .first()
            .expect("the list is a region")
            .path
            .clone();

        assert!(
            !runtime.touch_began(1, 10.0, 80.0, 1),
            "over a list the press waits"
        );
        assert!(runtime.wants_frame(), "the hold is on the clock");
        assert_eq!(
            runtime.frame_pace(),
            FramePace::Display,
            "and on the LINK: nothing animates and nothing sleeps, but the clock is what              decides what this touch turns out to be — a hold, a drag, a fling — and a beat              of its own would decide it late"
        );
        assert!(
            !runtime.touch_moved(1, 10.0, 78.0),
            "inside the slop nothing moves"
        );
        assert_eq!(runtime.scroll_offset(&region).y, 0.0);
        assert!(
            runtime.touch_moved(1, 10.0, 60.0),
            "past the slop the content slides"
        );
        assert_eq!(
            runtime.scroll_offset(&region).y,
            20.0,
            "the whole excursion, not the rest of it"
        );
        runtime.touch_ended(1, 10.0, 60.0);
        assert_eq!(view.fired.get(), 0, "the row never fired");
        assert_eq!(runtime.interaction().pressed, None);
        assert_eq!(
            runtime.frame_pace(),
            FramePace::Idle,
            "a slow lift has no fling"
        );
    }

    /// A finger that lands on a button OUTSIDE every region presses at
    /// once; a drag on that press is the pointer's drag, and the list
    /// below never scrolls for it.
    #[test]
    fn a_press_drag_over_a_button_outside_a_region_does_not_scroll() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone)]
        struct Page {
            fired: State<usize>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let fired = self.fired;
                vstack!(
                    button(text("go"), move || fired.add(1)).frame(200.0, 30.0),
                    list(
                        (0..100).collect::<Vec<usize>>(),
                        |row| format!("row{row}"),
                        |row| { text(format!("item {row}")) }
                    ),
                )
            }
        }

        let view = Page {
            fired: State::new(0),
        };
        let runtime = Runtime::new();
        let size = Size {
            width: 200.0,
            height: 200.0,
        };
        let _ = runtime.display_frame(&view, size);
        let result = runtime.layout(&view, Proposal::exact(size));
        let region = result
            .scrolls
            .first()
            .expect("the list is a region")
            .path
            .clone();
        let (_, rect) = result
            .hits
            .first()
            .cloned()
            .expect("the button is a target");
        let (x, y) = (
            rect.origin.x + rect.size.width / 2.0,
            rect.origin.y + rect.size.height / 2.0,
        );

        assert!(runtime.touch_began(1, x, y, 1));
        assert!(
            runtime.interaction().pressed.is_some(),
            "no region under the button: sure press"
        );
        // a drag well past the slop, ending inside the button's own box
        let edge = rect.origin.x + rect.size.width - 1.0;
        runtime.touch_moved(1, x + 300.0, y + 300.0);
        assert_eq!(
            runtime.interaction().hovered,
            None,
            "dragged out: the pressed paint drops"
        );
        runtime.touch_moved(1, edge, y);
        runtime.touch_ended(1, edge, y);
        assert_eq!(
            view.fired.get(),
            1,
            "released inside: the button fires once"
        );
        assert_eq!(
            runtime.scroll_offset(&region),
            Point::ZERO,
            "the list below never moved"
        );
    }

    /// A finger held still over a row with a context menu: half a second
    /// on the clock opens the menu, the lift after it changes nothing,
    /// and the next tap picks a row.
    /// The Android emulator's workbench drew at about eight frames a
    /// second, and half a second of hold took four seconds of finger. The
    /// hand's clock is the wall's now — and the first beat after the
    /// finger lands never counts a nap the driver took before it.
    #[test]
    fn a_long_press_is_half_a_second_of_finger_on_a_slow_scene() {
        #[derive(Clone)]
        struct Row;
        impl Component for Row {
            fn body(self) -> impl View {
                scroll(vstack!(
                    text("file_0001.rs").context_menu(vec![menu_item("Open", || {})]),
                    text("tall").frame_height(1000.0),
                ))
            }
        }

        let runtime = Runtime::new();
        let _ = runtime.display_frame(
            &Row,
            Size {
                width: 300.0,
                height: 200.0,
            },
        );
        let (step, beat) = (1.0 / 30.0, 1.0 / 8.0);

        runtime.touch_began(1, 30.0, 8.0, 1);
        // the driver slept five seconds before the finger came: one step of
        // that gap counts, never the nap
        runtime.tick_clocked(step, 5.0);
        assert!(
            runtime.interaction().menu.is_none(),
            "a fresh touch is not a long press"
        );
        for _ in 0..3 {
            runtime.tick_clocked(step, beat);
        }
        assert!(
            runtime.interaction().menu.is_none(),
            "0.41 seconds of finger"
        );
        runtime.tick_clocked(step, beat);
        assert!(
            runtime.interaction().menu.is_some(),
            "0.53: the menu opens under the finger"
        );
    }

    #[test]
    fn a_long_press_opens_the_context_menu_and_the_lift_keeps_it() {
        use crate::layout::{MENU_PATH, Proposal, Size};

        #[derive(Clone)]
        struct Row {
            opened: State<usize>,
        }
        impl Component for Row {
            fn body(self) -> impl View {
                let opened = self.opened;
                scroll(vstack!(
                    text("file_0001.rs").context_menu(vec![
                        menu_item("Open", move || opened.set(opened.get() + 1)),
                        menu_item("Delete", || {}),
                    ]),
                    text("tall").frame_height(1000.0),
                ))
            }
        }

        let view = Row {
            opened: State::new(0),
        };
        let runtime = Runtime::new();
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let _ = runtime.display_frame(&view, size);

        assert!(
            !runtime.touch_began(1, 30.0, 8.0, 1),
            "over a scroll the press waits"
        );
        let early = runtime.tick(0.3);
        assert!(!early.input, "not yet");
        assert!(runtime.interaction().menu.is_none());
        let held = runtime.tick(0.3);
        assert!(
            held.input,
            "the clock reached the app: a settled frame is due"
        );
        assert!(
            runtime.interaction().menu.is_some(),
            "the menu opened where the finger holds"
        );
        runtime.touch_ended(1, 30.0, 8.0);
        assert!(
            runtime.interaction().menu.is_some(),
            "the lift after a menu is spent"
        );
        assert_eq!(view.opened.get(), 0);

        // the next tap picks the first row
        let result = runtime.layout(&view, Proposal::exact(size));
        let menu = result
            .overlays
            .iter()
            .find(|overlay| overlay.path == MENU_PATH)
            .expect("the menu is an overlay");
        let (x, y) = (menu.frame.origin.x + 20.0, menu.frame.origin.y + 5.0 + 12.0);
        runtime.touch_began(2, x, y, 1);
        runtime.touch_ended(2, x, y);
        assert_eq!(view.opened.get(), 1, "the row fired");
        assert!(runtime.interaction().menu.is_none(), "and the menu closed");
    }

    /// A finger held still where no menu answers becomes a press — mouse
    /// mode: on a field the press focuses it and opens the sweep, so the
    /// drag that follows selects.
    #[test]
    fn a_long_press_without_a_menu_becomes_a_press() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone)]
        struct Form {
            value: State<String>,
        }
        impl Component for Form {
            fn body(self) -> impl View {
                scroll(vstack!(
                    text_field("type…", self.value.binding()),
                    text("tall").frame_height(1000.0),
                ))
            }
        }

        let view = Form {
            value: State::new("hello world".into()),
        };
        let runtime = Runtime::new();
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let _ = runtime.display_frame(&view, size);
        let field = runtime
            .layout(&view, Proposal::exact(size))
            .fields
            .first()
            .expect("the field is placed")
            .frame;
        let (x, y) = (
            field.origin.x + 10.0,
            field.origin.y + field.size.height / 2.0,
        );

        runtime.touch_began(1, x, y, 1);
        assert_eq!(
            runtime.focused(),
            None,
            "a finger that may pan focuses nothing yet"
        );
        let _ = runtime.tick(0.3);
        let held = runtime.tick(0.3);
        assert!(held.input);
        assert!(
            runtime.focused().is_some(),
            "the hold pressed: the field took the keyboard"
        );
        assert!(
            runtime.interaction().field_drag.is_some(),
            "and the sweep is open"
        );
        runtime.touch_ended(1, x, y);
        assert!(runtime.focused().is_some(), "the lift keeps the focus");
    }

    /// Runs a fast pan on a list of `rows` and lifts; the fling then
    /// runs on the clock until it rests. Returns (offset at the lift,
    /// offset at rest).
    fn fling(rows: usize) -> (f64, f64) {
        use crate::layout::{Proposal, Size};

        #[derive(Clone)]
        struct Rows {
            rows: usize,
        }
        impl Component for Rows {
            fn body(self) -> impl View {
                list(
                    (0..self.rows).collect::<Vec<usize>>(),
                    |row| format!("row{row}"),
                    |row| text(format!("item {row}")),
                )
            }
        }

        let view = Rows { rows };
        let runtime = Runtime::new();
        let size = Size {
            width: 200.0,
            height: 100.0,
        };
        let _ = runtime.display_frame(&view, size);
        let region = runtime
            .layout(&view, Proposal::exact(size))
            .scrolls
            .first()
            .expect("the list is a region")
            .path
            .clone();

        runtime.touch_began(1, 10.0, 90.0, 1);
        let mut y = 90.0;
        for _ in 0..3 {
            y -= 20.0;
            runtime.touch_moved(1, 10.0, y);
            let _ = runtime.tick(1.0 / 60.0);
        }
        runtime.touch_ended(1, 10.0, y);
        let lifted = runtime.scroll_offset(&region).y;
        assert!(runtime.wants_frame(), "a fast lift flings");
        assert_eq!(runtime.frame_pace(), FramePace::Display);

        let mut last = lifted;
        let mut ticks = 0;
        while runtime.wants_frame() {
            let _ = runtime.tick(1.0 / 60.0);
            let now = runtime.scroll_offset(&region).y;
            assert!(now >= last, "a fling never turns back");
            last = now;
            ticks += 1;
            assert!(ticks < 600, "a fling comes to rest");
        }
        assert_eq!(runtime.frame_pace(), FramePace::Idle);
        (lifted, last)
    }

    #[test]
    fn a_fling_continues_after_the_lift_and_decays_to_rest() {
        let (lifted, rested) = fling(300);
        assert_eq!(lifted, 60.0, "three moves of twenty");
        assert!(
            rested > lifted + 100.0,
            "the content kept sliding after the lift: {rested}"
        );
        assert!(
            rested < 300.0 * 16.0 - 100.0,
            "and stopped short of the end"
        );
    }

    #[test]
    fn a_fling_stops_at_the_edge() {
        // ten rows of sixteen in a hundred: sixty points of travel
        let (_, rested) = fling(10);
        assert_eq!(rested, 60.0, "the clamp is where the fling dies");
    }

    /// The system takes the finger mid-press: nothing fires, the
    /// pressed paint clears, and the field that had the keyboard keeps it.
    #[test]
    fn a_cancelled_press_fires_nothing_and_keeps_the_focus() {
        use crate::layout::{Proposal, Size};

        #[derive(Clone)]
        struct Form {
            value: State<String>,
            count: State<usize>,
        }
        impl Component for Form {
            fn body(self) -> impl View {
                let count = self.count;
                vstack!(
                    text_field("type…", self.value.binding()),
                    button(text("go"), move || count.add(1)).frame(200.0, 30.0),
                    spacer(),
                )
            }
        }

        let view = Form {
            value: State::new("hi".into()),
            count: State::new(0),
        };
        let runtime = Runtime::new();
        let size = Size {
            width: 200.0,
            height: 200.0,
        };
        let _ = runtime.display_frame(&view, size);
        let result = runtime.layout(&view, Proposal::exact(size));
        let placed = result.fields.first().expect("the field is placed");
        let field = placed.path.clone();
        runtime.focus(&field);
        let (_, rect) = result
            .hits
            .iter()
            .find(|(_, rect)| rect.origin.y >= placed.frame.origin.y + placed.frame.size.height)
            .cloned()
            .expect("the button is a target below the field");
        let (x, y) = (
            rect.origin.x + rect.size.width / 2.0,
            rect.origin.y + rect.size.height / 2.0,
        );

        assert!(runtime.touch_began(1, x, y, 1));
        assert!(runtime.interaction().pressed.is_some());
        assert!(runtime.touch_cancelled(1), "the pressed paint clears");
        assert_eq!(runtime.interaction().pressed, None);
        assert_eq!(view.count.get(), 0, "nothing fired");
        assert_eq!(
            runtime.focused().as_deref(),
            Some(field.as_str()),
            "the focus stayed"
        );
    }

    /// Two fingers over an app's box: the change of their distance
    /// reaches the box as a ratio at the point between them — and so
    /// does a trackpad, through the same door.
    #[test]
    fn magnify_reaches_the_box_under_the_fingers() {
        use crate::layout::Size;
        use std::cell::Cell;
        use std::rc::Rc;

        struct Zoomable {
            scale: Rc<Cell<f64>>,
            at: Rc<Cell<Point>>,
        }
        impl CustomElement for Zoomable {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> Response {
                if let ElementEvent::Magnify { at, scale } = event {
                    self.scale.set(self.scale.get() * scale);
                    self.at.set(*at);
                    return Response {
                        handled: true,
                        ..Response::default()
                    };
                }
                Response::default()
            }
        }

        #[derive(Clone)]
        struct Map {
            scale: Rc<Cell<f64>>,
            at: Rc<Cell<Point>>,
        }
        impl Component for Map {
            fn body(self) -> impl View {
                custom(Zoomable {
                    scale: self.scale.clone(),
                    at: self.at.clone(),
                })
            }
        }

        let scale = Rc::new(Cell::new(1.0));
        let at = Rc::new(Cell::new(Point::ZERO));
        let view = Map {
            scale: scale.clone(),
            at: at.clone(),
        };
        let runtime = Runtime::new();
        let size = Size {
            width: 400.0,
            height: 300.0,
        };
        let _ = runtime.display_frame(&view, size);

        // two fingers a hundred apart spread to two hundred: twice
        runtime.touch_began(1, 100.0, 100.0, 1);
        runtime.touch_began(2, 200.0, 100.0, 1);
        assert!(
            runtime.touch_moved(2, 300.0, 100.0),
            "the box took the zoom"
        );
        assert_eq!(scale.get(), 2.0);
        assert_eq!(
            at.get(),
            Point { x: 200.0, y: 100.0 },
            "at the point between the fingers"
        );
        runtime.touch_ended(1, 100.0, 100.0);
        runtime.touch_ended(2, 300.0, 100.0);

        // the trackpad speaks the same door
        assert!(runtime.magnify(150.0, 150.0, 1.5));
        assert_eq!(scale.get(), 3.0);
        // and nothing zooms where no box listens
        assert!(!Runtime::new().magnify(10.0, 10.0, 2.0));
    }

    /// **A pinch takes the first finger's press back; it does not release
    /// it.** The first finger pressed a map and the second made the pair a
    /// zoom: the box hears its press cancelled — a map that walks where a
    /// press lifts must not walk to where the pinch began — and the zoom
    /// follows. A box with no word for a cancel hears the release it always
    /// heard, so a drag that ends on the release still ends. And the
    /// fingers lifting one by one end the pinch with no tap, on a box that
    /// takes the drag or not.
    #[test]
    fn a_pinch_takes_the_first_fingers_press_back() {
        use crate::layout::Size;
        use std::cell::RefCell;
        use std::rc::Rc;

        struct Map {
            heard: Rc<RefCell<Vec<&'static str>>>,
            knows_cancel: bool,
            grabs: bool,
        }
        impl CustomElement for Map {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn takes_drag(&self) -> bool {
                self.grabs
            }
            fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> Response {
                let word = match event {
                    ElementEvent::PointerDown { .. } => "down",
                    ElementEvent::PointerUp { .. } => "up",
                    ElementEvent::PointerCancelled { .. } if self.knows_cancel => "cancelled",
                    ElementEvent::Magnify { .. } => "magnify",
                    _ => return Response::default(),
                };
                self.heard.borrow_mut().push(word);
                Response::handled()
            }
        }

        #[derive(Clone)]
        struct Office {
            heard: Rc<RefCell<Vec<&'static str>>>,
            knows_cancel: bool,
            grabs: bool,
        }
        impl Component for Office {
            fn body(self) -> impl View {
                custom(Map {
                    heard: self.heard.clone(),
                    knows_cancel: self.knows_cancel,
                    grabs: self.grabs,
                })
            }
        }

        for (grabs, knows_cancel, heard_then) in [
            (true, true, vec!["down", "cancelled", "magnify"]),
            (true, false, vec!["down", "up", "magnify"]),
            // a box a finger only scrolls was never pressed: the zoom alone
            (false, true, vec!["magnify"]),
        ] {
            let heard = Rc::new(RefCell::new(Vec::new()));
            let view = Office {
                heard: heard.clone(),
                knows_cancel,
                grabs,
            };
            let runtime = Runtime::new();
            let _ = runtime.display_frame(
                &view,
                Size {
                    width: 400.0,
                    height: 300.0,
                },
            );

            runtime.touch_began(1, 100.0, 100.0, 1);
            runtime.touch_began(2, 200.0, 100.0, 1);
            assert!(runtime.touch_moved(2, 300.0, 100.0), "the pair zooms");
            runtime.touch_ended(1, 100.0, 100.0);
            runtime.touch_ended(2, 300.0, 100.0);
            assert_eq!(
                *heard.borrow(),
                heard_then,
                "grabs {grabs}, knows a cancel {knows_cancel}"
            );
        }
    }

    /// A box that takes the drag, inside a scroll region: the finger is
    /// a hand on the box at once — the box hears the press and every
    /// move, and the region around it never scrolls.
    #[test]
    fn a_box_that_takes_the_drag_presses_at_once_inside_a_scroll() {
        use crate::layout::{Proposal, Size};
        use std::cell::Cell;
        use std::rc::Rc;

        struct Canvas {
            downs: Rc<Cell<usize>>,
            drags: Rc<Cell<usize>>,
        }
        impl CustomElement for Canvas {
            fn paint(&self, _ctx: &PaintCtx, _painter: &mut Painter) {}
            fn takes_drag(&self) -> bool {
                true
            }
            fn event(&self, event: &ElementEvent, _ctx: &EventCtx) -> Response {
                match event {
                    ElementEvent::PointerDown { .. } => self.downs.set(self.downs.get() + 1),
                    ElementEvent::PointerMoved { pressed: true, .. } => {
                        self.drags.set(self.drags.get() + 1)
                    }
                    _ => {}
                }
                Response {
                    handled: true,
                    ..Response::default()
                }
            }
        }

        #[derive(Clone)]
        struct Sketch {
            downs: Rc<Cell<usize>>,
            drags: Rc<Cell<usize>>,
        }
        impl Component for Sketch {
            fn body(self) -> impl View {
                scroll(vstack!(
                    custom(Canvas {
                        downs: self.downs.clone(),
                        drags: self.drags.clone()
                    })
                    .frame(200.0, 150.0),
                    text("tall").frame_height(1000.0),
                ))
            }
        }

        let downs = Rc::new(Cell::new(0));
        let drags = Rc::new(Cell::new(0));
        let view = Sketch {
            downs: downs.clone(),
            drags: drags.clone(),
        };
        let runtime = Runtime::new();
        let size = Size {
            width: 200.0,
            height: 200.0,
        };
        let _ = runtime.display_frame(&view, size);
        let region = runtime
            .layout(&view, Proposal::exact(size))
            .scrolls
            .first()
            .expect("the scroll is a region")
            .path
            .clone();

        runtime.touch_began(1, 50.0, 50.0, 1);
        assert_eq!(downs.get(), 1, "the box heard the press at once");
        runtime.touch_moved(1, 50.0, 80.0);
        runtime.touch_moved(1, 50.0, 120.0);
        assert_eq!(drags.get(), 2, "and every move, pressed");
        assert_eq!(
            runtime.scroll_offset(&region),
            Point::ZERO,
            "the region never scrolled"
        );
        runtime.touch_ended(1, 50.0, 120.0);
    }

    // MARK: - The safe area: the root lays out inside it

    /// A phone's insets: the notch above, the home indicator below. The
    /// root lays out between them, and every table the pass records stays
    /// in window coordinates — the first line of text starts at the
    /// safe area's top, and the background paints the safe rect.
    #[test]
    fn the_root_lays_out_inside_the_safe_area() {
        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                vstack!(text("hello"), spacer()).background_color(Color::hex(0xFF0000))
            }
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 390.0,
            height: 844.0,
        };
        runtime.set_safe_area(Edges {
            top: 59.0,
            bottom: 34.0,
            leading: 0.0,
            trailing: 0.0,
        });
        let display = runtime.display_frame(&Page, size);
        let fill = display
            .iter()
            .find_map(|command| match command {
                crate::layout::DrawCommand::FillRect { rect, color, .. }
                    if *color == Color::hex(0xFF0000) =>
                {
                    Some(*rect)
                }
                _ => None,
            })
            .expect("the background paints");
        assert_eq!(fill.origin, Point { x: 0.0, y: 59.0 });
        assert_eq!(
            fill.size,
            Size {
                width: 390.0,
                height: 844.0 - 59.0 - 34.0
            }
        );
        let line = display
            .iter()
            .find_map(|command| match command {
                crate::layout::DrawCommand::TextLine { origin, .. } => Some(*origin),
                _ => None,
            })
            .expect("the text paints");
        assert_eq!(line.y, 59.0, "the first line starts at the safe area's top");
    }

    /// The root wearing `.ignores_safe_area()` reclaims the whole window:
    /// its background reaches every edge, and its content starts at zero.
    #[test]
    fn ignores_safe_area_on_the_root_reclaims_the_window() {
        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                vstack!(text("hello"), spacer())
                    .background_color(Color::hex(0xFF0000))
                    .ignores_safe_area()
            }
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 390.0,
            height: 844.0,
        };
        runtime.set_safe_area(Edges {
            top: 59.0,
            bottom: 34.0,
            leading: 0.0,
            trailing: 0.0,
        });
        let display = runtime.display_frame(&Page, size);
        let fill = display
            .iter()
            .find_map(|command| match command {
                crate::layout::DrawCommand::FillRect { rect, color, .. }
                    if *color == Color::hex(0xFF0000) =>
                {
                    Some(*rect)
                }
                _ => None,
            })
            .expect("the background paints");
        assert_eq!(
            fill,
            Rect {
                origin: Point::ZERO,
                size
            }
        );
        let line = display
            .iter()
            .find_map(|command| match command {
                crate::layout::DrawCommand::TextLine { origin, .. } => Some(*origin),
                _ => None,
            })
            .expect("the text paints");
        assert_eq!(line.y, 0.0, "the content reaches the window's own top");
    }

    /// No insets: three walks are one walk. The runtime that never heard
    /// of a safe area, the one told it is zero, and the root wearing
    /// `.ignores_safe_area()` under zero insets all paint the same bytes
    /// — every desktop golden stands on this.
    #[test]
    fn zero_insets_are_byte_stable() {
        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                vstack!(text("hello"), text("world"), spacer())
                    .background_color(Color::hex(0x336699))
            }
        }
        #[derive(Clone, Copy)]
        struct Reclaiming;
        impl Component for Reclaiming {
            fn body(self) -> impl View {
                vstack!(text("hello"), text("world"), spacer())
                    .background_color(Color::hex(0x336699))
                    .ignores_safe_area()
            }
        }

        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let untouched = Runtime::new().display_frame(&Page, size);
        let told = Runtime::new();
        told.set_safe_area(Edges::ZERO);
        let told = told.display_frame(&Page, size);
        let reclaiming = Runtime::new().display_frame(&Reclaiming, size);
        assert_eq!(untouched.as_slice(), told.as_slice());
        assert_eq!(untouched.as_slice(), reclaiming.as_slice());
    }

    /// The keyboard rises: its height joins the bottom inset and the
    /// content shrinks above the keys; it hides, and the room comes back.
    #[test]
    fn the_keyboard_inset_takes_the_bottom_and_gives_it_back() {
        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                vstack!(text("hello"), spacer()).background_color(Color::hex(0xFF0000))
            }
        }
        fn height_of(display: &crate::layout::DisplayList) -> f64 {
            display
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::FillRect { rect, color, .. }
                        if *color == Color::hex(0xFF0000) =>
                    {
                        Some(rect.size.height)
                    }
                    _ => None,
                })
                .expect("the background paints")
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 390.0,
            height: 844.0,
        };
        runtime.set_safe_area(Edges {
            top: 59.0,
            bottom: 34.0,
            leading: 0.0,
            trailing: 0.0,
        });
        assert_eq!(height_of(&runtime.display_frame(&Page, size)), 751.0);
        runtime.set_keyboard_inset(336.0);
        assert_eq!(
            height_of(&runtime.display_frame(&Page, size)),
            844.0 - 59.0 - 336.0
        );
        // a keyboard shorter than the home indicator changes nothing
        runtime.set_keyboard_inset(20.0);
        assert_eq!(height_of(&runtime.display_frame(&Page, size)), 751.0);
        runtime.set_keyboard_inset(0.0);
        assert_eq!(height_of(&runtime.display_frame(&Page, size)), 751.0);
    }

    /// The tables are in window coordinates: a button first in the root
    /// answers a press at the safe area's top, and not at the window's.
    #[test]
    fn hits_follow_the_inset_root() {
        #[derive(Clone)]
        struct Page {
            count: State<usize>,
        }
        impl Component for Page {
            fn body(self) -> impl View {
                let count = self.count;
                vstack!(button(text("tap"), move || count.add(1)), spacer())
            }
        }

        let view = Page {
            count: State::new(0),
        };
        let runtime = Runtime::new();
        let size = Size {
            width: 390.0,
            height: 844.0,
        };
        runtime.set_safe_area(Edges {
            top: 59.0,
            bottom: 34.0,
            leading: 0.0,
            trailing: 0.0,
        });
        let _ = runtime.display_frame(&view, size);
        let (_, rect) = runtime
            .layout(&view, crate::layout::Proposal::exact(size))
            .hits
            .first()
            .cloned()
            .expect("the button is a target");
        assert_eq!(
            rect.origin.y, 59.0,
            "the button's hit sits under the safe area's top"
        );
        runtime.pointer_pressed(10.0, 30.0);
        runtime.pointer_released(10.0, 30.0);
        assert_eq!(
            view.count.get(),
            0,
            "a press in the notch's band reaches nothing"
        );
        let (x, y) = (
            rect.origin.x + rect.size.width / 2.0,
            rect.origin.y + rect.size.height / 2.0,
        );
        runtime.pointer_pressed(x, y);
        runtime.pointer_released(x, y);
        assert_eq!(view.count.get(), 1, "a press on the button fires");
    }

    /// A header wearing `.ignores_safe_area()` at the top of the root
    /// reclaims the band above it and nothing else: its background
    /// starts at zero, the body below it stays where the root put it.
    #[test]
    fn a_nested_ignores_safe_area_extends_only_where_it_touches() {
        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                vstack!(
                    text("header")
                        .frame(390.0, 40.0)
                        .background_color(Color::hex(0x00FF00))
                        .ignores_safe_area(),
                    text("body")
                        .frame(390.0, 100.0)
                        .background_color(Color::hex(0x0000FF)),
                    spacer(),
                )
                .spacing(0.0)
            }
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 390.0,
            height: 844.0,
        };
        runtime.set_safe_area(Edges {
            top: 59.0,
            bottom: 34.0,
            leading: 0.0,
            trailing: 0.0,
        });
        let display = runtime.display_frame(&Page, size);
        let rect_of = |wanted: Color| {
            display
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::FillRect { rect, color, .. }
                        if *color == wanted =>
                    {
                        Some(*rect)
                    }
                    _ => None,
                })
                .expect("the box paints")
        };
        let header = rect_of(Color::hex(0x00FF00));
        assert_eq!(
            header.origin.y, 0.0,
            "the header reclaims the band above it"
        );
        assert_eq!(
            header.size.height,
            59.0 + 40.0,
            "and keeps its own height below it"
        );
        let body = rect_of(Color::hex(0x0000FF));
        assert_eq!(
            body.origin.y,
            59.0 + 40.0,
            "the body stays where the root put it"
        );
    }

    // MARK: - The environment moves at runtime

    /// The chassis asks the window's shape the way a product asks
    /// `Form::of(window)`: it reads the viewport, and it is the only body
    /// a resize runs again — in the same frame, with no sensor beside it.
    #[test]
    fn a_body_reads_the_viewport_and_only_its_readers_follow_a_resize() {
        #[derive(Clone, Copy)]
        struct Workbench;
        impl Component for Workbench {
            fn body(self) -> impl View {
                vstack!(Chassis, Still)
            }
        }
        #[derive(Clone, Copy)]
        struct Chassis;
        impl Component for Chassis {
            fn body(self) -> impl View {
                let window = environment::<Viewport>();
                let portrait = window.width < 600.0 && window.width < window.height;
                text(if portrait { "portrait" } else { "desktop" })
            }
        }
        #[derive(Clone, Copy)]
        struct Still;
        impl Component for Still {
            fn body(self) -> impl View {
                text("the rest of the tree")
            }
        }
        fn first_line(display: &crate::layout::DisplayList) -> String {
            display
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine { content, .. } => {
                        Some(content.to_string())
                    }
                    _ => None,
                })
                .expect("a line paints")
        }

        let runtime = Runtime::new();
        let desktop = Size {
            width: 1280.0,
            height: 800.0,
        };
        let phone = Size {
            width: 390.0,
            height: 844.0,
        };
        assert_eq!(
            first_line(&runtime.display_frame(&Workbench, desktop)),
            "desktop"
        );
        let _ = runtime.display_frame(&Workbench, desktop);
        assert!(
            runtime.body_runs().is_empty(),
            "a still window runs no body"
        );
        assert!(!runtime.needs_frame(), "and asks for none");

        // the resize is read in the frame it happens in, by its reader
        // alone, once — the size was written before the frame settled
        let _ = crate::reconciler::take_frame_runs();
        assert_eq!(
            first_line(&runtime.display_frame(&Workbench, phone)),
            "portrait"
        );
        let ran = crate::reconciler::take_frame_runs();
        assert_eq!(ran.len(), 1, "one body ran, once: {ran:?}");
        assert!(ran[0].ends_with("Chassis"), "the reader: {ran:?}");
        let _ = runtime.display_frame(&Workbench, phone);
        assert!(runtime.body_runs().is_empty(), "and settled");
    }

    /// The scene's caption draws the middle button as the platform's own
    /// state: a square, or the restore glyph.
    #[test]
    fn the_window_state_reaches_the_body_that_draws_the_caption() {
        #[derive(Clone, Copy)]
        struct Caption;
        impl Component for Caption {
            fn body(self) -> impl View {
                text(if environment::<WindowState>().maximized {
                    "restore"
                } else {
                    "maximize"
                })
            }
        }
        let runtime = Runtime::new();
        let size = Size {
            width: 800.0,
            height: 40.0,
        };
        let line = |runtime: &Runtime| {
            runtime
                .display_frame(&Caption, size)
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine { content, .. } => {
                        Some(content.to_string())
                    }
                    _ => None,
                })
                .expect("the caption paints")
        };
        assert_eq!(line(&runtime), "maximize");
        assert!(
            runtime.set_window_state(WindowState { maximized: true }),
            "news"
        );
        assert!(
            !runtime.set_window_state(WindowState { maximized: true }),
            "the same state is none"
        );
        assert_eq!(line(&runtime), "restore");
        assert!(runtime.set_window_state(WindowState::default()));
        assert_eq!(line(&runtime), "maximize");
    }

    /// The size class reaches a body through the environment; the shell
    /// moving it re-runs the bodies that read it — once — and a pass with
    /// nothing moved runs none. A subtree can force its own class.
    #[test]
    fn the_size_class_reaches_the_body_and_a_change_reruns_it() {
        #[derive(Clone, Copy)]
        struct Adaptive;
        impl Component for Adaptive {
            fn body(self) -> impl View {
                let label = match environment::<SizeClass>() {
                    SizeClass::Compact => "narrow",
                    SizeClass::Regular => "wide",
                };
                vstack!(text(label), spacer())
            }
        }
        fn first_line(display: &crate::layout::DisplayList) -> String {
            display
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine { content, .. } => {
                        Some(content.to_string())
                    }
                    _ => None,
                })
                .expect("a line paints")
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 390.0,
            height: 844.0,
        };
        assert_eq!(
            first_line(&runtime.display_frame(&Adaptive, size)),
            "wide",
            "regular by default"
        );
        // a still frame runs no body
        let _ = runtime.display_frame(&Adaptive, size);
        assert!(runtime.body_runs().is_empty(), "nothing moved, nothing ran");

        // the move rebuilds the retention: the body that read the class
        // runs again inside the settle, and the scene says so
        runtime.set_environment(|values| values.horizontalSizeClass = SizeClass::Compact);
        assert_eq!(
            first_line(&runtime.display_frame(&Adaptive, size)),
            "narrow"
        );
        let _ = runtime.display_frame(&Adaptive, size);
        assert!(runtime.body_runs().is_empty(), "and settled");

        // a subtree forces its own answer
        #[derive(Clone, Copy)]
        struct Preview;
        impl Component for Preview {
            fn body(self) -> impl View {
                Adaptive.environment(|values| values.horizontalSizeClass = SizeClass::Compact)
            }
        }
        assert_eq!(
            first_line(&Runtime::new().display_frame(&Preview, size)),
            "narrow"
        );
    }

    // MARK: - The locale reaches the body

    /// The shell's report moves the environment once: the first report
    /// is news, the same report again is not, and only news asks for a
    /// frame.
    #[test]
    fn a_system_locale_moves_the_environment_once() {
        let runtime = Runtime::new();
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let _ = runtime.display_frame(&text("hi"), size);
        assert!(!runtime.frame_need().environment);
        assert!(
            runtime.set_system_locale(Locale::parse("pt-BR,en")),
            "the first report is news"
        );
        assert!(runtime.frame_need().environment);
        assert_eq!(runtime.locale().as_str(), "pt-BR,en");
        let _ = runtime.display_frame(&text("hi"), size);
        assert!(
            !runtime.set_system_locale(Locale::parse("pt-BR,en")),
            "the same report is not"
        );
        assert!(!runtime.frame_need().environment, "and costs no frame");
    }

    /// The app's pin outranks the system's report: while pinned, a
    /// system that moves changes nothing a body sees; unpinned, the
    /// environment follows the system again.
    #[test]
    fn a_pinned_locale_outranks_the_systems() {
        let runtime = Runtime::new();
        runtime.set_system_locale(Locale::new("en-US"));
        assert!(runtime.set_locale(Some(Locale::new("pt-BR"))));
        assert_eq!(runtime.locale().identifier(), "pt-BR");
        assert!(
            !runtime.set_system_locale(Locale::new("fr")),
            "a system move under a pin is no news"
        );
        assert_eq!(runtime.locale().identifier(), "pt-BR");
        assert!(
            !runtime.set_locale(Some(Locale::new("pt-BR"))),
            "the same pin again is no news"
        );
        assert!(
            runtime.set_locale(None),
            "unpinned, the system's word stands"
        );
        assert_eq!(runtime.locale().identifier(), "fr");
    }

    /// A locale brings its direction, and a pinned direction overrides
    /// it without touching the language.
    #[test]
    fn a_locale_brings_its_direction_and_a_pin_overrides_it() {
        let runtime = Runtime::new();
        assert_eq!(runtime.layout_direction(), LayoutDirection::LeftToRight);
        runtime.set_system_locale(Locale::new("ar"));
        assert_eq!(runtime.layout_direction(), LayoutDirection::RightToLeft);
        assert_eq!(
            runtime.context().environment::<LayoutDirection>(),
            LayoutDirection::RightToLeft,
            "a body reads the same"
        );
        assert!(runtime.set_layout_direction(Some(LayoutDirection::LeftToRight)));
        assert_eq!(runtime.layout_direction(), LayoutDirection::LeftToRight);
        assert_eq!(runtime.locale().identifier(), "ar", "the language stayed");
        assert!(!runtime.set_layout_direction(Some(LayoutDirection::LeftToRight)));
        assert!(
            runtime.set_layout_direction(None),
            "the locale decides again"
        );
        assert_eq!(runtime.layout_direction(), LayoutDirection::RightToLeft);
    }

    /// A body that reads the locale runs again when it moves — inside
    /// the settle, once — and a still frame runs no body.
    #[test]
    fn a_body_that_reads_the_locale_runs_again_when_it_moves() {
        #[derive(Clone, Copy)]
        struct Greeting;
        impl Component for Greeting {
            fn body(self) -> impl View {
                let word = match environment::<Locale>().language() {
                    "pt" => "oi",
                    _ => "hello",
                };
                vstack!(text(word), spacer())
            }
        }
        fn first_line(display: &crate::layout::DisplayList) -> String {
            display
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine { content, .. } => {
                        Some(content.to_string())
                    }
                    _ => None,
                })
                .expect("a line paints")
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        assert_eq!(first_line(&runtime.display_frame(&Greeting, size)), "hello");
        let _ = runtime.display_frame(&Greeting, size);
        assert!(runtime.body_runs().is_empty(), "nothing moved, nothing ran");
        runtime.set_system_locale(Locale::parse("pt-BR,en"));
        assert_eq!(first_line(&runtime.display_frame(&Greeting, size)), "oi");
        let _ = runtime.display_frame(&Greeting, size);
        assert!(runtime.body_runs().is_empty(), "and settled");
    }

    /// A seed is the locale until a shell speaks: headless and in a
    /// preview the app's `with_environment` stands, and a direction the
    /// seed did not name is the seed's own.
    #[test]
    fn a_headless_seed_is_the_locale_until_a_shell_speaks() {
        let values = EnvironmentValues {
            locale: Locale::new("he"),
            ..EnvironmentValues::default()
        };
        let runtime = Runtime::with_environment(values);
        assert_eq!(runtime.locale().identifier(), "he");
        assert_eq!(
            runtime.layout_direction(),
            LayoutDirection::RightToLeft,
            "derived from the seed"
        );
        assert!(
            !runtime.frame_need().environment,
            "a derivation at birth moves nothing"
        );
        assert!(runtime.set_system_locale(Locale::new("en")));
        assert_eq!(runtime.locale().identifier(), "en");
        assert_eq!(runtime.layout_direction(), LayoutDirection::LeftToRight);

        // a seed that names a direction keeps it
        let values = EnvironmentValues {
            layoutDirection: LayoutDirection::RightToLeft,
            ..EnvironmentValues::default()
        };
        let runtime = Runtime::with_environment(values);
        assert_eq!(runtime.layout_direction(), LayoutDirection::RightToLeft);
        assert_eq!(runtime.locale().identifier(), "en");
    }

    /// The typed doors compare first: a size class that stands is not
    /// written, and the retention is not rebuilt for it.
    #[test]
    fn a_size_class_that_did_not_move_costs_nothing() {
        let runtime = Runtime::new();
        let size = Size {
            width: 390.0,
            height: 844.0,
        };
        let _ = runtime.display_frame(&text("hi"), size);
        assert!(
            !runtime.set_size_class(SizeClass::Regular),
            "regular already"
        );
        assert!(!runtime.frame_need().environment);
        assert!(runtime.set_size_class(SizeClass::Compact));
        assert!(runtime.frame_need().environment);
        assert_eq!(
            runtime.context().environment::<SizeClass>(),
            SizeClass::Compact
        );
    }

    // MARK: - The direction reaches the layout

    /// Where each text line starts, by its words — the probe the
    /// direction tests read the scene through.
    fn text_lefts(display: &crate::layout::DisplayList) -> Vec<(String, f64)> {
        display
            .iter()
            .filter_map(|command| match command {
                crate::layout::DrawCommand::TextLine {
                    content, origin, ..
                } => Some((content.to_string(), origin.x)),
                _ => None,
            })
            .collect()
    }

    #[derive(Clone, Copy)]
    struct Pair;
    impl Component for Pair {
        fn body(self) -> impl View {
            hstack!(text("a"), text("bb"))
        }
    }

    /// An `.environment` that turns the direction turns it for its
    /// subtree alone: the island reads from the right inside a scene
    /// that reads from the left.
    #[test]
    fn an_rtl_island_inside_an_ltr_tree_mirrors_only_itself() {
        #[derive(Clone, Copy)]
        struct Scene;
        impl Component for Scene {
            fn body(self) -> impl View {
                vstack!(
                    Pair,
                    Pair.environment(|values| values.layoutDirection = LayoutDirection::RightToLeft),
                )
            }
        }
        let runtime = Runtime::new();
        let lefts = text_lefts(&runtime.display_frame(
            &Scene,
            Size {
                width: 100.0,
                height: 100.0,
            },
        ));
        assert_eq!(
            lefts,
            [
                ("a".into(), 0.0),
                ("bb".into(), 8.0),
                ("a".into(), 16.0),
                ("bb".into(), 0.0)
            ],
            "the plain row reads left to right, the island right to left"
        );
    }

    /// The other way round: a scene pinned right to left stands at the
    /// window's right edge and reads from it, and an island turned back
    /// reads from its own left.
    #[test]
    fn an_ltr_island_inside_an_rtl_app_reads_from_the_left() {
        #[derive(Clone, Copy)]
        struct Scene;
        impl Component for Scene {
            fn body(self) -> impl View {
                vstack!(
                    Pair,
                    Pair.environment(|values| values.layoutDirection = LayoutDirection::LeftToRight),
                )
            }
        }
        let runtime = Runtime::new();
        assert!(runtime.set_layout_direction(Some(LayoutDirection::RightToLeft)));
        let lefts = text_lefts(&runtime.display_frame(
            &Scene,
            Size {
                width: 100.0,
                height: 100.0,
            },
        ));
        assert_eq!(
            lefts,
            [
                ("a".into(), 92.0),
                ("bb".into(), 76.0),
                ("a".into(), 76.0),
                ("bb".into(), 84.0)
            ],
            "the scene hugs the right edge; the plain row reads right to left, the island left to right"
        );
    }

    /// Three words in a horizontal strip, 240 wide, in a window of 100.
    #[derive(Clone, Copy)]
    struct Strip;
    impl Component for Strip {
        fn body(self) -> impl View {
            scroll(hstack!(
                text("aaaaaaaaaa"),
                text("bbbbbbbbbb"),
                text("cccccccccc")
            ))
            .horizontal()
            .id("strip")
        }
    }

    /// The wheel reveals the TRAILING content of a right-to-left strip:
    /// the strip starts at the right, a turn toward the right has nothing
    /// earlier to show, a turn toward the left shows the rest — and the
    /// offset still counts from the leading edge.
    #[test]
    fn the_wheel_reveals_the_trailing_content_in_rtl() {
        use crate::layout::{Proposal, Size};
        let size = Size {
            width: 100.0,
            height: 50.0,
        };
        let left_of = |runtime: &Runtime, word: &str| {
            text_lefts(&runtime.display_frame(&Strip, size))
                .into_iter()
                .find(|(content, _)| content == word)
                .map(|(_, x)| x)
                .unwrap_or_else(|| panic!("{word} paints"))
        };
        let ltr = Runtime::new();
        ltr.render_stable(&Strip);
        let path = ltr.layout(&Strip, Proposal::exact(size)).scrolls[0]
            .path
            .clone();
        assert_eq!(
            left_of(&ltr, "aaaaaaaaaa"),
            0.0,
            "left to right, the strip starts at the left"
        );
        assert!(
            ltr.wheel(50.0, 8.0, -40.0, 0.0),
            "a turn toward the right shows the rest"
        );
        assert_eq!(ltr.scroll_offset(&path).x, 40.0);
        assert_eq!(left_of(&ltr, "aaaaaaaaaa"), -40.0);

        let rtl = Runtime::new();
        rtl.set_layout_direction(Some(LayoutDirection::RightToLeft));
        rtl.render_stable(&Strip);
        let _ = rtl.layout(&Strip, Proposal::exact(size));
        assert_eq!(
            left_of(&rtl, "aaaaaaaaaa"),
            20.0,
            "the first word ends at the right edge"
        );
        assert_eq!(
            left_of(&rtl, "cccccccccc"),
            -140.0,
            "the last hangs out past the left"
        );
        assert!(
            !rtl.wheel(50.0, 8.0, -40.0, 0.0),
            "a turn toward the right has nothing earlier to show"
        );
        assert_eq!(rtl.scroll_offset(&path).x, 0.0);
        assert!(
            rtl.wheel(50.0, 8.0, 40.0, 0.0),
            "a turn toward the left shows the rest"
        );
        assert_eq!(
            rtl.scroll_offset(&path).x,
            40.0,
            "and the offset counts from the leading edge"
        );
        assert_eq!(
            left_of(&rtl, "aaaaaaaaaa"),
            60.0,
            "the strip moved right by it"
        );
    }

    /// Dragging the horizontal thumb in a right-to-left strip moves the
    /// content with the hand: the thumb starts at the right end, and a
    /// pointer going left scrolls toward the trailing content.
    #[test]
    fn dragging_the_horizontal_thumb_in_rtl_moves_the_content_with_the_hand() {
        use crate::layout::{Proposal, Size};
        let runtime = Runtime::new();
        runtime.set_layout_direction(Some(LayoutDirection::RightToLeft));
        runtime.render_stable(&Strip);
        let viewport = Proposal::exact(Size {
            width: 100.0,
            height: 50.0,
        });
        let result = runtime.layout(&Strip, viewport);
        let path = result.scrolls[0].path.clone();
        let thumb = result
            .hits
            .iter()
            .find(|(path, _)| path.ends_with("/#thumb-h"))
            .expect("the thumb is a target")
            .1;
        assert_eq!(
            thumb.origin.x + thumb.size.width,
            100.0 - crate::layout::SCROLLBAR_INSET,
            "the thumb starts at the right end of its track"
        );
        let (grab_x, y) = (thumb.origin.x + 4.0, thumb.origin.y + 2.0);
        assert!(runtime.pointer_pressed(grab_x, y));
        assert!(
            runtime.pointer_moved(grab_x - 1.0, y, false),
            "a point to the left is a step"
        );
        let after_one = runtime.scroll_offset(&path).x;
        assert!(
            after_one > 0.0 && after_one < 50.0,
            "one point of thumb is a small step: {after_one}"
        );
        assert!(runtime.pointer_moved(-10_000.0, y, false));
        assert_eq!(
            runtime.scroll_offset(&path).x,
            140.0,
            "the far end is the far end"
        );
        assert_eq!(runtime.pointer_released(-10_000.0, y), None);
    }

    /// Dragging a split in a right-to-left scene writes the lane on the
    /// right — the first one — as the pointer's distance from the
    /// frame's right edge.
    #[test]
    fn dragging_a_split_in_rtl_writes_the_lane_on_the_right() {
        use crate::layout::{Proposal, Size};
        #[derive(Clone, Copy)]
        struct Bench {
            seam: State<f64>,
        }
        impl Component for Bench {
            fn body(self) -> impl View {
                hsplit(self.seam.binding(), text("panel"), text("editor")).min_sizes(120.0, 200.0)
            }
        }
        let bench = Bench {
            seam: State::new(260.0),
        };
        let runtime = Runtime::new();
        runtime.set_layout_direction(Some(LayoutDirection::RightToLeft));
        runtime.render_stable(&bench);
        let viewport = Proposal::exact(Size {
            width: 1200.0,
            height: 700.0,
        });
        let grip_center = |result: &crate::layout::LayoutResult| {
            let (_, grip) = result
                .hits
                .iter()
                .find(|(path, _)| path.ends_with("/#split"))
                .expect("the seam registers a grip");
            grip.origin.x + grip.size.width / 2.0
        };
        let center = grip_center(&runtime.layout(&bench, viewport));
        assert!(
            (center - 939.5).abs() < 1.0,
            "the seam stands 260 from the RIGHT edge: {center}"
        );
        assert!(runtime.pointer_pressed(center, 300.0));
        assert!(runtime.pointer_moved(800.0, 300.0, false));
        assert_eq!(
            bench.seam.get(),
            400.0,
            "the lane on the right is as wide as the pointer's reach from the right"
        );
        let moved = grip_center(&runtime.layout(&bench, viewport));
        assert!(
            (moved - 799.5).abs() < 1.0,
            "and the seam followed: {moved}"
        );
    }

    /// A popover's side is named from the leading edge: right to left,
    /// a leading popover opens to the RIGHT of its anchor and a trailing
    /// one to the left; above and below stay centred. The mirror of
    /// `a_popover_hangs_off_every_side_with_the_gap`.
    #[test]
    fn a_popover_on_the_leading_side_opens_to_the_right_in_rtl() {
        #[derive(Clone)]
        struct Turning {
            side: State<usize>,
        }
        impl Component for Turning {
            fn body(self) -> impl View {
                let side =
                    [Side::Bottom, Side::Top, Side::Trailing, Side::Leading][self.side.get()];
                vstack!(
                    spacer().frame(180.0, 80.0),
                    spacer()
                        .frame(20.0, 20.0)
                        .popover(State::new(true).binding(), side, |_| erased(
                            spacer().frame(40.0, 30.0)
                        ),),
                )
            }
        }
        let runtime = Runtime::new();
        runtime.set_layout_direction(Some(LayoutDirection::RightToLeft));
        let view = Turning {
            side: State::new(0),
        };
        let window = crate::layout::Proposal::exact(Size {
            width: 200.0,
            height: 200.0,
        });
        // the column hugs the right edge, so the anchor sits at (100, 80)–(120, 100)
        let frame = |index: usize| {
            view.side.set(index);
            let result = runtime.layout(&view, window);
            assert_eq!(result.overlays.len(), 1, "one open popover");
            result.overlays[0].frame
        };
        let bottom = frame(0);
        assert_eq!(
            (bottom.origin.x, bottom.origin.y),
            (90.0, 106.0),
            "below, centred"
        );
        let top = frame(1);
        assert_eq!((top.origin.x, top.origin.y), (90.0, 44.0), "above, centred");
        let trailing = frame(2);
        assert_eq!(
            (trailing.origin.x, trailing.origin.y),
            (54.0, 75.0),
            "trailing is the left"
        );
        let leading = frame(3);
        assert_eq!(
            (leading.origin.x, leading.origin.y),
            (126.0, 75.0),
            "leading is the right"
        );
    }

    /// A tooltip asked for on the leading side shows on the right of
    /// its anchor in a right-to-left scene.
    #[test]
    fn a_tooltip_on_the_leading_side_opens_to_the_right_in_rtl() {
        use crate::layout::TOOLTIP_PATH;
        #[derive(Clone, Copy)]
        struct Rail;
        impl Component for Rail {
            fn body(self) -> impl View {
                // centred in a wide window, so either side has room
                vstack!(
                    text("gear")
                        .tooltip_side("Settings", Side::Leading)
                        .frame(40.0, 20.0),
                    spacer().frame(40.0, 60.0),
                )
                .frame(400.0, 120.0)
            }
        }
        let bubble = |direction: LayoutDirection| {
            let runtime = Runtime::new();
            runtime.set_layout_direction(Some(direction));
            let size = Size {
                width: 400.0,
                height: 120.0,
            };
            let result = runtime.layout(&Rail, crate::layout::Proposal::exact(size));
            let anchor = result
                .tooltips
                .first()
                .expect("the gear explains itself")
                .rect;
            runtime.pointer_moved(anchor.origin.x + 5.0, anchor.origin.y + 5.0, false);
            runtime.tooltip_tick();
            assert!(runtime.tooltip_tick(), "the second beat shows the bubble");
            let result = runtime.layout(&Rail, crate::layout::Proposal::exact(size));
            let bubble = result
                .overlays
                .iter()
                .find(|overlay| overlay.path == TOOLTIP_PATH)
                .expect("the bubble is an overlay")
                .frame;
            (anchor, bubble)
        };
        let (anchor, left_of) = bubble(LayoutDirection::LeftToRight);
        assert!(
            left_of.origin.x + left_of.size.width <= anchor.origin.x,
            "left to right, before the anchor"
        );
        let (anchor, right_of) = bubble(LayoutDirection::RightToLeft);
        assert!(
            right_of.origin.x >= anchor.origin.x + anchor.size.width,
            "right to left, after it"
        );
    }

    /// A context menu hangs down-LEFT of the press in a right-to-left
    /// scene, and lays its rows out from the right.
    #[test]
    fn a_context_menu_hangs_down_left_in_rtl() {
        use crate::action::Modifiers;
        use crate::custom::PointerButton;
        use crate::layout::MENU_PATH;
        #[derive(Clone, Copy)]
        struct Pane;
        impl Component for Pane {
            fn body(self) -> impl View {
                text("file")
                    .frame(400.0, 100.0)
                    .context_menu(vec![menu_item("Open", || {})])
            }
        }
        let size = Size {
            width: 500.0,
            height: 200.0,
        };
        let menu = |direction: LayoutDirection| {
            let runtime = Runtime::new();
            runtime.set_layout_direction(Some(direction));
            runtime.render_stable(&Pane);
            let _ = runtime.layout(&Pane, crate::layout::Proposal::exact(size));
            assert!(runtime.button_pressed(250.0, 50.0, PointerButton::Secondary, Modifiers::NONE));
            let result = runtime.layout(&Pane, crate::layout::Proposal::exact(size));
            let panel = result
                .overlays
                .iter()
                .find(|overlay| overlay.path == MENU_PATH)
                .expect("the menu is an overlay");
            let label = result
                .display
                .iter()
                .skip(panel.display.0)
                .take(panel.display.1 - panel.display.0)
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine { origin, .. } => Some(origin.x),
                    _ => None,
                })
                .expect("the row paints its label");
            (panel.frame, label)
        };
        let (frame, label) = menu(LayoutDirection::LeftToRight);
        assert_eq!(
            frame.origin.x, 250.0,
            "left to right, the panel hangs right of the press"
        );
        assert!(
            label < frame.origin.x + frame.size.width / 2.0,
            "and its label reads from the left"
        );
        let (frame, label) = menu(LayoutDirection::RightToLeft);
        assert_eq!(
            frame.origin.x + frame.size.width,
            250.0,
            "right to left, it hangs left of the press"
        );
        assert!(
            label > frame.origin.x + frame.size.width / 2.0,
            "and its label reads from the right"
        );
    }

    /// The window's bands are physical and a body's are its own: right to
    /// left, the environment's `leading` inset is the right band, while
    /// the root still stands inside the window's left one.
    #[test]
    fn the_environments_safe_area_swaps_leading_and_trailing_in_rtl() {
        #[derive(Clone, Copy)]
        struct Reader;
        impl Component for Reader {
            fn body(self) -> impl View {
                let insets = environment::<SafeAreaInsets>();
                hstack!(text!("{}:{}", insets.leading, insets.trailing), spacer())
            }
        }
        let size = Size {
            width: 100.0,
            height: 50.0,
        };
        let bands = crate::layout::Edges {
            top: 0.0,
            trailing: 30.0,
            bottom: 0.0,
            leading: 10.0,
        };
        let ltr = Runtime::new();
        ltr.set_safe_area(bands);
        assert_eq!(
            text_lefts(&ltr.display_frame(&Reader, size)),
            [("10:30".into(), 10.0)]
        );

        let rtl = Runtime::new();
        rtl.set_layout_direction(Some(LayoutDirection::RightToLeft));
        rtl.set_safe_area(bands);
        // the body reads the right band as leading; the row still fills the
        // window's inner width, 10 from the left and 30 from the right, and
        // its first word ends on the right band
        assert_eq!(
            text_lefts(&rtl.display_frame(&Reader, size)),
            [("30:10".into(), 70.0 - 40.0)]
        );
    }

    /// A box hears which way the scene around it reads — in its paint and
    /// in its events — and the leading-edge formula is offered to it, in
    /// its own left-origin coordinates.
    #[test]
    fn a_box_hears_the_direction_it_paints_in() {
        use std::cell::RefCell;
        #[derive(Default)]
        struct Heard {
            painted_rtl: Option<bool>,
            gutter_x: Option<f64>,
            event_rtl: Option<bool>,
        }
        struct Gutter {
            heard: Rc<RefCell<Heard>>,
        }
        impl CustomElement for Gutter {
            fn paint(&self, ctx: &PaintCtx, _painter: &mut Painter) {
                let mut heard = self.heard.borrow_mut();
                heard.painted_rtl = Some(ctx.rtl());
                // a gutter of 10 on the leading edge
                heard.gutter_x = Some(ctx.leading_x(0.0, 10.0));
            }
            fn event(&self, _event: &ElementEvent, ctx: &EventCtx) -> crate::custom::Response {
                self.heard.borrow_mut().event_rtl = Some(ctx.direction.is_rtl());
                crate::custom::Response::ignored()
            }
        }
        #[derive(Clone)]
        struct Pane {
            heard: Rc<RefCell<Heard>>,
        }
        impl Component for Pane {
            fn body(self) -> impl View {
                custom(Gutter {
                    heard: Rc::clone(&self.heard),
                })
                .frame(200.0, 100.0)
            }
        }
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        for direction in [LayoutDirection::LeftToRight, LayoutDirection::RightToLeft] {
            let heard = Rc::new(RefCell::new(Heard::default()));
            let pane = Pane {
                heard: Rc::clone(&heard),
            };
            let runtime = Runtime::new();
            runtime.set_layout_direction(Some(direction));
            runtime.render_stable(&pane);
            let _ = runtime.display_frame(&pane, size);
            let result = runtime.layout(&pane, crate::layout::Proposal::exact(size));
            let frame = result.customs.first().expect("the box is placed").frame;
            runtime.pointer_moved(frame.origin.x + 20.0, frame.origin.y + 20.0, false);
            let heard = heard.borrow();
            let rtl = direction.is_rtl();
            assert_eq!(heard.painted_rtl, Some(rtl), "the paint knows");
            assert_eq!(
                heard.gutter_x,
                Some(if rtl { 190.0 } else { 0.0 }),
                "the gutter sits on the leading edge"
            );
            assert_eq!(heard.event_rtl, Some(rtl), "and so does the event");
        }
    }

    /// The picture sources a scene draws, in order.
    fn image_sources(display: &crate::layout::DisplayList) -> Vec<ImageSource> {
        display
            .iter()
            .filter_map(|command| match command {
                crate::layout::DrawCommand::Image { source, .. } => Some(source.clone()),
                _ => None,
            })
            .collect()
    }

    /// A chevron that said it flips points the other way in a
    /// right-to-left scene — its source is the same glyph in a mirror —
    /// and stays as drawn left to right.
    #[test]
    fn a_flipped_chevron_points_the_other_way_only_in_rtl() {
        #[derive(Clone, Copy)]
        struct Disclosure;
        impl Component for Disclosure {
            fn body(self) -> impl View {
                icon(symbol::CHEVRON_RIGHT).flips_for_right_to_left_layout_direction(true)
            }
        }
        let size = Size {
            width: 40.0,
            height: 40.0,
        };
        let plain = Runtime::new();
        let drawn = image_sources(&plain.display_frame(&Disclosure, size));
        assert_eq!(drawn.len(), 1, "one glyph");
        assert!(
            matches!(drawn[0], ImageSource::Symbol { .. }),
            "left to right, the glyph itself"
        );

        let mirrored = Runtime::new();
        mirrored.set_layout_direction(Some(LayoutDirection::RightToLeft));
        let flipped = image_sources(&mirrored.display_frame(&Disclosure, size));
        assert_eq!(flipped.len(), 1, "one glyph");
        assert!(
            matches!(flipped[0], ImageSource::Mirrored { .. }),
            "right to left, in a mirror"
        );
        assert_eq!(flipped[0].mirrored(), drawn[0], "of the same glyph");
    }

    /// A picture keeps its face unless its view asked to flip, and a view
    /// below can turn an ancestor's flip off again.
    #[test]
    fn a_picture_keeps_its_face_in_rtl() {
        #[derive(Clone, Copy)]
        struct Rail;
        impl Component for Rail {
            fn body(self) -> impl View {
                vstack!(
                    icon(symbol::CHEVRON_RIGHT),
                    vstack!(
                        icon(symbol::CHEVRON_RIGHT),
                        icon(symbol::CHEVRON_RIGHT).flips_for_right_to_left_layout_direction(false),
                    )
                    .flips_for_right_to_left_layout_direction(true),
                )
            }
        }
        let runtime = Runtime::new();
        runtime.set_layout_direction(Some(LayoutDirection::RightToLeft));
        let sources = image_sources(&runtime.display_frame(
            &Rail,
            Size {
                width: 40.0,
                height: 120.0,
            },
        ));
        assert_eq!(sources.len(), 3);
        assert!(
            matches!(sources[0], ImageSource::Symbol { .. }),
            "nobody asked: the face stays"
        );
        assert!(
            matches!(sources[1], ImageSource::Mirrored { .. }),
            "the parent asked"
        );
        assert!(
            matches!(sources[2], ImageSource::Symbol { .. }),
            "and the child said no"
        );
    }

    #[derive(Clone, Copy)]
    struct Form {
        name: State<String>,
    }
    impl Component for Form {
        fn body(self) -> impl View {
            text_field("name", self.name.binding()).frame_width(120.0)
        }
    }

    /// The field's run — where its text line starts — and its placement.
    fn field_run(runtime: &Runtime, form: &Form) -> (f64, crate::layout::FieldPlacement) {
        use crate::layout::{DrawCommand, Proposal, Size};
        let result = runtime.layout(
            form,
            Proposal::exact(Size {
                width: 240.0,
                height: 60.0,
            }),
        );
        let field = result.fields.first().expect("the field is placed").clone();
        let x = result
            .display
            .iter()
            .find_map(|command| match command {
                DrawCommand::TextLine { origin, .. } => Some(origin.x),
                _ => None,
            })
            .expect("the field paints its run");
        (x, field)
    }

    /// A field anchors a line that fits at the scene's leading edge: the
    /// right one in a right-to-left scene.
    #[test]
    fn a_field_reads_from_the_right_in_rtl() {
        let form = Form {
            name: State::new("abc".to_string()),
        };
        let ltr = Runtime::new();
        ltr.render_stable(&form);
        let (x, field) = field_run(&ltr, &form);
        assert_eq!(
            x, field.run.origin.x,
            "left to right, at the run's left edge"
        );

        let rtl = Runtime::new();
        rtl.set_layout_direction(Some(LayoutDirection::RightToLeft));
        rtl.render_stable(&form);
        let (x, field) = field_run(&rtl, &form);
        assert_eq!(field.direction, LayoutDirection::RightToLeft);
        assert_eq!(
            x + 24.0,
            field.run.origin.x + field.run.size.width,
            "right to left, ending at its right edge"
        );
    }

    /// A Hebrew line reads right to left whatever the scene does: its
    /// logical start is its right end, the caret after the last letter
    /// stands at the LEFT, and a step back walks right.
    #[test]
    fn a_hebrew_line_puts_the_caret_at_its_logical_place() {
        use crate::text_input::EditCommand;
        // four letters, 8 px each in the house font: a run of 32
        let form = Form {
            name: State::new("שלום".to_string()),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&form);
        let (x, field) = field_run(&runtime, &form);
        assert_eq!(x, field.run.origin.x, "anchored at the scene's left edge");
        let y = field.frame.origin.y + field.frame.size.height / 2.0;
        // a click at the LEFT end of the line is a click at its end
        runtime.pointer_pressed(field.run.origin.x + 1.0, y);
        runtime.pointer_released(field.run.origin.x + 1.0, y);
        let caret = runtime.ime_snapshot().expect("focused").caret_rect.origin.x;
        assert_eq!(
            caret, field.run.origin.x,
            "after the last letter: the left end"
        );
        // one step back toward the start walks RIGHT, one letter
        runtime.key(EditCommand::Left(false));
        let caret = runtime.ime_snapshot().expect("focused").caret_rect.origin.x;
        assert_eq!(caret, field.run.origin.x + 8.0);
        assert_eq!(
            runtime.ime_rect_for(3).expect("a rect").origin.x,
            field.run.origin.x + 8.0
        );
    }

    /// A click in a right-to-left line lands on the byte under the hand:
    /// near the right end it is the start, and what is typed goes there.
    #[test]
    fn a_click_in_an_rtl_field_lands_on_the_byte_under_the_hand() {
        use crate::text_input::EditCommand;
        let form = Form {
            name: State::new("שלום".to_string()),
        };
        let runtime = Runtime::new();
        runtime.render_stable(&form);
        let (_, field) = field_run(&runtime, &form);
        let y = field.frame.origin.y + field.frame.size.height / 2.0;
        // a point just inside the right end: before the first letter
        let start = field.run.origin.x + 31.0;
        runtime.pointer_pressed(start, y);
        runtime.pointer_released(start, y);
        runtime.key(EditCommand::Insert("א".into()));
        assert_eq!(form.name.get(), "אשלום");
        // five letters now, a run of 40: a point between the second and
        // the third letter from the right
        let (_, field) = field_run(&runtime, &form);
        let between = field.run.origin.x + 40.0 - 17.0;
        runtime.pointer_pressed(between, y);
        runtime.pointer_released(between, y);
        runtime.key(EditCommand::Insert("ב".into()));
        assert_eq!(form.name.get(), "אשבלום");
        // six letters now: three stand to the right of the same point
        assert_eq!(
            runtime.ime_index_at(between, y),
            Some(3),
            "the index under the hand, in UTF-16"
        );
    }

    /// The shell's insets reach a BODY, and the keyboard's band stays its
    /// own number.
    ///
    /// The root is laid out inside them either way; what needs to read them
    /// is a view that paints THROUGH a band and holds its content clear by
    /// hand. And the two are separate because they mean opposite things to
    /// such a view: the keyboard covers what cannot be used, while the home
    /// indicator's band is a place a surface may paint.
    #[test]
    fn the_insets_reach_the_body_and_the_keyboard_keeps_its_own_band() {
        use crate::layout::{Edges, Size};
        use motor::state::{KeyboardInset, SafeAreaInsets};

        #[derive(Clone, Copy)]
        struct Reader;
        impl Component for Reader {
            fn body(self) -> impl View {
                let safe = environment::<SafeAreaInsets>();
                let keys = environment::<KeyboardInset>();
                vstack!(
                    text(format!("{} {} {}", safe.top, safe.bottom, keys.0)),
                    spacer()
                )
            }
        }
        fn first_line(display: &crate::layout::DisplayList) -> String {
            display
                .iter()
                .find_map(|command| match command {
                    crate::layout::DrawCommand::TextLine { content, .. } => {
                        Some(content.to_string())
                    }
                    _ => None,
                })
                .expect("a line paints")
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 390.0,
            height: 844.0,
        };
        assert_eq!(
            first_line(&runtime.display_frame(&Reader, size)),
            "0 0 0",
            "a desktop has none"
        );

        runtime.set_safe_area(Edges {
            top: 59.0,
            trailing: 0.0,
            bottom: 34.0,
            leading: 0.0,
        });
        assert_eq!(
            first_line(&runtime.display_frame(&Reader, size)),
            "59 34 0",
            "the phone's bands reach the body",
        );
        let _ = runtime.display_frame(&Reader, size);
        assert!(runtime.body_runs().is_empty(), "and settle");

        // The keyboard rises: its own number moves and the safe area's does
        // not — the merger the layout uses is `frame_insets`, and a body that
        // needed the merged number could compute it and a body that needs
        // them apart could not recover them.
        runtime.set_keyboard_inset(291.0);
        assert_eq!(
            first_line(&runtime.display_frame(&Reader, size)),
            "59 34 291"
        );

        // An unchanged value costs nothing: no environment move, no re-run.
        let _ = runtime.display_frame(&Reader, size);
        runtime.set_safe_area(Edges {
            top: 59.0,
            trailing: 0.0,
            bottom: 34.0,
            leading: 0.0,
        });
        runtime.set_keyboard_inset(291.0);
        let _ = runtime.display_frame(&Reader, size);
        assert!(runtime.body_runs().is_empty(), "nothing moved, nothing ran");
    }

    /// The same hold on a row OUTSIDE any scroll: the press went down at
    /// once (nothing here pans), and half a second later it is taken
    /// back for the menu — the row never fired, the menu is open, and
    /// the lift keeps it.
    #[test]
    fn a_long_press_on_a_flat_row_opens_the_menu() {
        use crate::layout::Size;

        #[derive(Clone)]
        struct Row {
            opened: State<usize>,
        }
        impl Component for Row {
            fn body(self) -> impl View {
                let opened = self.opened;
                vstack!(
                    text("file_0001.rs").context_menu(vec![
                        menu_item("Open", move || opened.set(opened.get() + 1)),
                    ]),
                    text("below"),
                )
            }
        }

        let view = Row {
            opened: State::new(0),
        };
        let runtime = Runtime::new();
        let size = Size {
            width: 300.0,
            height: 200.0,
        };
        let _ = runtime.display_frame(&view, size);

        runtime.touch_began(1, 30.0, 8.0, 1);
        assert!(
            runtime.wants_frame(),
            "a still press listens for the menu on the clock"
        );
        let _ = runtime.tick(0.3);
        assert!(runtime.interaction().menu.is_none());
        let held = runtime.tick(0.3);
        assert!(held.input, "the clock reached the app");
        assert!(
            runtime.interaction().menu.is_some(),
            "the menu opened under the finger"
        );
        assert_eq!(
            runtime.interaction().pressed,
            None,
            "the press was taken back"
        );
        runtime.touch_ended(1, 30.0, 8.0);
        assert!(
            runtime.interaction().menu.is_some(),
            "the lift after a menu is spent"
        );
        assert_eq!(view.opened.get(), 0);
    }

    /// The playground's bands: a stack of two fixed bands around a spacer,
    /// wearing `.ignores_safe_area()` INSIDE a zstack with the content.
    /// The stack fills the safe rect, so it touches every edge and
    /// reclaims the window — the top band paints at zero, the bottom one
    /// ends at the window's bottom.
    #[test]
    fn bands_in_a_zstack_reclaim_the_window() {
        #[derive(Clone, Copy)]
        struct Page;
        impl Component for Page {
            fn body(self) -> impl View {
                let band = |color: u32, height: f64| {
                    // a height of its own, then the whole width: `frame_max` caps
                    // and grows only toward an infinite edge
                    empty()
                        .frame_height(height)
                        .frame_max(f64::INFINITY, height, Alignment::Center)
                        .background_color(Color::hex_a(color))
                };
                zstack!(
                    vstack!(text("content"), spacer()),
                    vstack!(band(0xFF3B3080, 44.0), spacer(), band(0x34C75980, 20.0))
                        .ignores_safe_area(),
                )
            }
        }

        let runtime = Runtime::new();
        let size = Size {
            width: 402.0,
            height: 874.0,
        };
        runtime.set_safe_area(Edges {
            top: 62.0,
            bottom: 34.0,
            leading: 0.0,
            trailing: 0.0,
        });
        let display = runtime.display_frame(&Page, size);
        let rect_of = |wanted: Color| {
            display.iter().find_map(|command| match command {
                crate::layout::DrawCommand::FillRect { rect, color, .. } if *color == wanted => {
                    Some(*rect)
                }
                _ => None,
            })
        };
        let top = rect_of(Color::hex_a(0xFF3B3080)).expect("the top band paints");
        assert_eq!(
            top,
            Rect {
                origin: Point::ZERO,
                size: Size {
                    width: 402.0,
                    height: 44.0
                }
            }
        );
        let bottom = rect_of(Color::hex_a(0x34C75980)).expect("the bottom band paints");
        assert_eq!(bottom.origin.y, 874.0 - 20.0);
        assert_eq!(bottom.size.width, 402.0);
    }
}

#[cfg(test)]
mod input_focus_policy_tests {
    use crate::prelude::*;
    use crate::text_input::{CaretState, EditingStrategy};
    use std::{cell::RefCell, rc::Rc};

    #[derive(Default)]
    struct Policy(RefCell<Vec<bool>>);
    impl EditingStrategy for Policy {
        fn focus_changed(&self, focused: bool) {
            self.0.borrow_mut().push(focused);
        }
        fn takes_text(&self) -> bool {
            true
        }
        fn key(&self, _: &crate::action::Stroke, _: &mut String, _: &mut CaretState) -> bool {
            false
        }
    }

    #[derive(Clone)]
    struct Fields {
        first: Rc<Policy>,
        second: Rc<Policy>,
        enabled: State<bool>,
        shown: State<bool>,
        wrapped: State<bool>,
    }
    impl Component for Fields {
        fn body(self) -> impl View {
            let first = text_editor("one", State::new(String::new()).binding())
                .editing_strategy(
                    self.enabled
                        .get()
                        .then(|| self.first.clone() as Rc<dyn EditingStrategy>),
                )
                .id("one");
            vstack!(
                self.shown.get().then(|| if self.wrapped.get() {
                    erased(hstack!(first))
                } else {
                    erased(first)
                }),
                text_field("two", State::new(String::new()).binding())
                    .editing_strategy(Some(self.second.clone()))
                    .id("two"),
            )
        }
    }

    #[test]
    fn policies_follow_focus_replacement_migration_and_unmount() {
        let runtime = Runtime::new();
        let first = Rc::new(Policy::default());
        let second = Rc::new(Policy::default());
        let view = Fields {
            first: first.clone(),
            second: second.clone(),
            enabled: State::new(true),
            shown: State::new(true),
            wrapped: State::new(false),
        };
        let proposal = crate::layout::Proposal::exact(crate::layout::Size {
            width: 400.0,
            height: 200.0,
        });
        let _ = runtime.settled_layout(&view, proposal);
        assert!(runtime.focus_named("one"));
        assert!(runtime.focus_named("one"));
        assert_eq!(*first.0.borrow(), [true]);
        assert!(runtime.focus_named("two"));
        assert_eq!(*first.0.borrow(), [true, false]);
        assert_eq!(*second.0.borrow(), [true]);
        runtime.blur();
        assert_eq!(*second.0.borrow(), [true, false]);
        runtime.focus_named("one");
        view.wrapped.set(true);
        let _ = runtime.settled_layout(&view, proposal);
        assert_eq!(
            *first.0.borrow(),
            [true, false, true],
            "migration preserves focus"
        );
        view.enabled.set(false);
        let _ = runtime.settled_layout(&view, proposal);
        assert_eq!(*first.0.borrow(), [true, false, true, false]);
        view.enabled.set(true);
        let _ = runtime.settled_layout(&view, proposal);
        assert_eq!(*first.0.borrow(), [true, false, true, false, true]);
        view.shown.set(false);
        let _ = runtime.settled_layout(&view, proposal);
        assert_eq!(*first.0.borrow(), [true, false, true, false, true, false]);
        assert!(runtime.focused().is_none());
    }
}

#[cfg(test)]
mod mount_tests;
