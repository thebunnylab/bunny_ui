#![cfg(feature = "derive")]
#![forbid(unsafe_code)]
//! `#[observable]` on the models that an application of some size has: a
//! generic model, a model with many fields, and a method that keeps the
//! handle of the model for work that ends later.

use std::cell::Cell;
use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use bunny_ui::prelude::*;

/// Where a shelf gets its items.
trait Source: Clone + 'static {
    fn fetch(&self) -> Vec<String>;
}

#[derive(Clone)]
struct Fixed(&'static [&'static str]);

impl Source for Fixed {
    fn fetch(&self) -> Vec<String> {
        self.0.iter().map(ToString::to_string).collect()
    }
}

#[observable]
struct Shelf<S: Source> {
    source: S,
    items: Vec<String>,
    title: String,
    loads: u32,
}

#[observable]
impl<S: Source> Shelf<S> {
    fn new(source: S) -> Self {
        Self {
            source,
            items: Vec::new(),
            title: "Shelf".to_owned(),
            loads: 0,
        }
    }

    fn load(&mut self) {
        self.items = self.source.fetch();
        self.loads += 1;
    }

    fn count(&self) -> usize {
        self.items.len()
    }

    /// A generic method with a type that the caller names.
    fn count_as<N: TryFrom<usize> + Default>(&self) -> N {
        N::try_from(self.items.len()).unwrap_or_default()
    }

    /// A generic method with a type that the argument says.
    fn extend(&mut self, more: impl IntoIterator<Item = String>) {
        self.items.extend(more);
    }

    /// `self` by value is the handle: the closure keeps it and writes the
    /// model later.
    fn loader(self) -> impl Fn() {
        move || self.load()
    }

    /// An `async` method has the handle too. It reads and writes the
    /// fields as a view does.
    async fn rename_later(self, title: String) -> usize {
        Pause(false).await;
        self.title.set(title);
        self.count()
    }
}

/// A future that is not ready the first time.
struct Pause(bool);

impl Future for Pause {
    type Output = ();

    fn poll(mut self: std::pin::Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            return Poll::Ready(());
        }
        self.0 = true;
        context.waker().wake_by_ref();
        Poll::Pending
    }
}

fn finish<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

#[test]
fn a_generic_model_keeps_its_parameter() {
    let shelf = Shelf::new(Fixed(&["a", "b"]));
    assert_eq!(shelf.count(), 0);
    shelf.load();
    assert_eq!(shelf.count(), 2);
    assert_eq!(shelf.items.get(), ["a", "b"]);
    assert_eq!(shelf.title.get(), "Shelf");

    // the data struct has the same parameter, and it needs no framework
    let mut data = ShelfData::new(Fixed(&["x"]));
    data.load();
    assert_eq!(data.count(), 1);
}

#[test]
fn a_method_can_be_generic() {
    let shelf = Shelf::new(Fixed(&["a"]));
    shelf.load();
    shelf.extend(["b".to_owned(), "c".to_owned()]);
    assert_eq!(shelf.count_as::<u8>(), 3);
    assert_eq!(shelf.count_as::<i64>(), 3);
}

#[test]
fn a_method_that_takes_self_by_value_keeps_the_handle() {
    let shelf = Shelf::new(Fixed(&["a", "b", "c"]));
    let load = shelf.loader();
    assert_eq!(shelf.loads.get(), 0);
    load();
    load();
    assert_eq!((shelf.count(), shelf.loads.get()), (3, 2));
}

#[test]
fn an_async_method_writes_the_model_after_it_waits() {
    let shelf = Shelf::new(Fixed(&["a"]));
    shelf.load();
    let work = shelf.rename_later("Later".to_owned());
    assert_eq!(shelf.title.get(), "Shelf", "nothing ran yet");
    assert_eq!(finish(work), 1);
    assert_eq!(shelf.title.get(), "Later");
}

#[derive(Clone)]
struct Line<S: Source> {
    shelf: Shelf<S>,
    runs: Rc<Cell<u32>>,
    title: bool,
}

impl<S: Source> View for Line<S> {
    fn body(self) -> impl View {
        self.runs.set(self.runs.get() + 1);
        if self.title {
            text(format!("title={}", self.shelf.title.get()))
        } else {
            text(format!("count={}", self.shelf.count()))
        }
    }
}

#[derive(Clone)]
struct Lines<S: Source> {
    shelf: Shelf<S>,
    runs: [Rc<Cell<u32>>; 2],
}

impl<S: Source> View for Lines<S> {
    fn body(self) -> impl View {
        let [title, count] = self.runs;
        vstack((
            Line {
                shelf: self.shelf,
                runs: title,
                title: true,
            },
            Line {
                shelf: self.shelf,
                runs: count,
                title: false,
            },
        ))
    }
}

#[test]
fn a_reader_of_a_generic_model_follows_its_field_only() {
    let shelf = Shelf::new(Fixed(&["a", "b"]));
    let runs: [Rc<Cell<u32>>; 2] = Default::default();
    let seen = |runs: &[Rc<Cell<u32>>; 2]| (runs[0].get(), runs[1].get());
    let root = Lines {
        shelf,
        runs: runs.clone(),
    };
    let runtime = Runtime::scene("observable-generic");
    let tree = runtime.render_stable(&root);
    assert!(
        tree.contains("count=0") && tree.contains("title=Shelf"),
        "{tree}"
    );
    let first = seen(&runs);

    shelf.load();
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("count=2"), "{tree}");
    let second = seen(&runs);
    assert_eq!(second.0, first.0, "the title's reader did not run");
    assert!(second.1 > first.1, "the count's reader ran");

    // the write comes from the `async` method, through the handle
    finish(shelf.rename_later("Books".to_owned()));
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("title=Books"), "{tree}");
    let third = seen(&runs);
    assert!(third.0 > second.0, "the title's reader ran");
    assert_eq!(third.1, second.1, "the count's reader did not run");
}

/// A model with more fields than a machine word has bits.
#[allow(dead_code, reason = "the test reads three of the fields")]
#[observable]
#[derive(Default)]
struct Wide {
    f00: i32,
    f01: i32,
    f02: i32,
    f03: i32,
    f04: i32,
    f05: i32,
    f06: i32,
    f07: i32,
    f08: i32,
    f09: i32,
    f10: i32,
    f11: i32,
    f12: i32,
    f13: i32,
    f14: i32,
    f15: i32,
    f16: i32,
    f17: i32,
    f18: i32,
    f19: i32,
    f20: i32,
    f21: i32,
    f22: i32,
    f23: i32,
    f24: i32,
    f25: i32,
    f26: i32,
    f27: i32,
    f28: i32,
    f29: i32,
    f30: i32,
    f31: i32,
    f32: i32,
    f33: i32,
    f34: i32,
    f35: i32,
    f36: i32,
    f37: i32,
    f38: i32,
    f39: i32,
    f40: i32,
    f41: i32,
    f42: i32,
    f43: i32,
    f44: i32,
    f45: i32,
    f46: i32,
    f47: i32,
    f48: i32,
    f49: i32,
    f50: i32,
    f51: i32,
    f52: i32,
    f53: i32,
    f54: i32,
    f55: i32,
    f56: i32,
    f57: i32,
    f58: i32,
    f59: i32,
    f60: i32,
    f61: i32,
    f62: i32,
    f63: i32,
    f64: i32,
    f65: i32,
    f66: i32,
    f67: i32,
    f68: i32,
    f69: i32,
}

#[observable]
impl Wide {
    fn set_low(&mut self, value: i32) {
        self.f01 = value;
    }

    fn set_high(&mut self, value: i32) {
        self.f68 = value;
    }

    /// A call of a different method: the macro cannot follow it, so the
    /// write counts as a write of every field.
    fn set_both(&mut self, value: i32) {
        self.set_low(value);
        self.set_high(value);
    }

    fn sum(&self) -> i32 {
        self.f01 + self.f68
    }
}

#[derive(Clone)]
struct Cell01 {
    wide: Wide,
    runs: Rc<Cell<u32>>,
}

impl View for Cell01 {
    fn body(self) -> impl View {
        self.runs.set(self.runs.get() + 1);
        text(format!("low={}", self.wide.f01.get()))
    }
}

#[derive(Clone)]
struct Cell68 {
    wide: Wide,
    runs: Rc<Cell<u32>>,
}

impl View for Cell68 {
    fn body(self) -> impl View {
        self.runs.set(self.runs.get() + 1);
        text(format!("high={}", self.wide.f68.get()))
    }
}

#[derive(Clone)]
struct Cell00 {
    wide: Wide,
    runs: Rc<Cell<u32>>,
}

impl View for Cell00 {
    fn body(self) -> impl View {
        self.runs.set(self.runs.get() + 1);
        text(format!("zero={}", self.wide.f00.get()))
    }
}

#[derive(Clone)]
struct WideBoard {
    wide: Wide,
    runs: [Rc<Cell<u32>>; 3],
}

impl View for WideBoard {
    fn body(self) -> impl View {
        let [low, high, zero] = self.runs;
        vstack((
            Cell01 {
                wide: self.wide,
                runs: low,
            },
            Cell68 {
                wide: self.wide,
                runs: high,
            },
            Cell00 {
                wide: self.wide,
                runs: zero,
            },
        ))
    }
}

#[test]
fn a_model_with_many_fields_tells_each_field_apart() {
    let wide = Wide::default();
    let runs: [Rc<Cell<u32>>; 3] = Default::default();
    let seen = |runs: &[Rc<Cell<u32>>; 3]| (runs[0].get(), runs[1].get(), runs[2].get());
    let root = WideBoard {
        wide,
        runs: runs.clone(),
    };
    let runtime = Runtime::scene("observable-wide");
    runtime.render_stable(&root);
    let first = seen(&runs);

    // field 68 is past the 64th: its reader runs, and no other does
    wide.set_high(7);
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("high=7") && tree.contains("low=0"), "{tree}");
    let second = seen(&runs);
    assert_eq!(
        (second.0, second.2),
        (first.0, first.2),
        "only the reader of field 68 ran"
    );
    assert!(second.1 > first.1);

    wide.f01.set(3);
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("low=3"), "{tree}");
    let third = seen(&runs);
    assert!(third.0 > second.0);
    assert_eq!(
        (third.1, third.2),
        (second.1, second.2),
        "only the reader of field 1 ran"
    );
    assert_eq!(wide.sum(), 10);

    // a write that can reach every field wakes the reader of each field
    wide.set_both(9);
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("low=9") && tree.contains("high=9"), "{tree}");
    let fourth = seen(&runs);
    assert!(
        fourth.0 > third.0 && fourth.1 > third.1 && fourth.2 > third.2,
        "each reader ran"
    );
}

#[test]
fn the_handle_of_a_model_is_a_state_for_each_field() {
    let wide = Wide::default();
    assert_eq!(
        std::mem::size_of_val(&wide.f00),
        std::mem::size_of::<State<i32>>()
    );
    assert_eq!(
        std::mem::size_of::<Wide>(),
        // the handle of the model is its fields, and no more
        70 * std::mem::size_of::<State<i32>>()
    );
}

/// A value that is not `Clone`.
struct Token(u32);

#[observable]
struct Badge {
    count: u32,
}

#[observable]
impl Badge {
    fn new() -> Self {
        Self { count: 0 }
    }

    fn bump(&mut self) {
        self.count += 1;
    }
}

/// A model with a model in it, and with a field that is not `Clone`.
#[observable]
struct Desk {
    #[nested]
    badge: Badge,
    title: String,
    token: Token,
}

#[observable]
impl Desk {
    fn new() -> Self {
        Self { badge: Badge::new(), title: "Desk".to_owned(), token: Token(7) }
    }

    /// A method of the outer model calls a method of the inner one.
    fn bump_twice(&self) {
        self.badge.bump();
        self.badge.bump();
    }

    fn spend(&mut self) -> u32 {
        self.token.0 -= 1;
        self.token.0
    }
}

#[test]
fn a_model_keeps_a_value_that_is_not_clone() {
    let desk = Desk::new();
    assert_eq!(desk.spend(), 6);
    assert_eq!(desk.token.with(|token| token.0), 6);
}

#[derive(Clone)]
struct DeskLine {
    desk: Desk,
    runs: Rc<Cell<u32>>,
    title: bool,
}

impl View for DeskLine {
    fn body(self) -> impl View {
        self.runs.set(self.runs.get() + 1);
        if self.title {
            text(format!("title={}", self.desk.title.get()))
        } else {
            // the field of the inner model, with no step between
            text(format!("badge={}", self.desk.badge.count.get()))
        }
    }
}

#[derive(Clone)]
struct DeskBoard {
    desk: Desk,
    runs: [Rc<Cell<u32>>; 2],
}

impl View for DeskBoard {
    fn body(self) -> impl View {
        let [title, badge] = self.runs;
        vstack((
            DeskLine { desk: self.desk, runs: title, title: true },
            DeskLine { desk: self.desk, runs: badge, title: false },
        ))
    }
}

#[test]
fn a_model_in_a_model_is_reached_with_no_step_between() {
    let desk = Desk::new();
    let runs: [Rc<Cell<u32>>; 2] = Default::default();
    let seen = |runs: &[Rc<Cell<u32>>; 2]| (runs[0].get(), runs[1].get());
    let root = DeskBoard { desk, runs: runs.clone() };
    let runtime = Runtime::scene("observable-nested");
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("badge=0") && tree.contains("title=Desk"), "{tree}");
    let first = seen(&runs);

    // a write from the outer model's method
    desk.bump_twice();
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("badge=2"), "{tree}");
    let second = seen(&runs);
    assert_eq!(second.0, first.0, "the title's reader did not run");
    assert!(second.1 > first.1, "the badge's reader ran");

    // a write through the handle of the inner model
    desk.badge.bump();
    desk.badge.count.add(10);
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("badge=13"), "{tree}");
    assert_eq!(seen(&runs).0, second.0, "the title's reader did not run");
}

/// A function of an application that takes a state, as many do.
fn doubled(count: State<u32>) -> u32 {
    count.get() * 2
}

#[test]
fn a_field_is_a_state_that_a_function_takes() {
    let badge = Badge::new();
    badge.bump();
    let count: State<u32> = badge.count;
    assert_eq!(doubled(badge.count), 2);
    count.set(5);
    assert_eq!(badge.count.get(), 5, "the state and the field are one value");
    badge.bump();
    assert_eq!(count.get(), 6);
}

#[test]
fn a_method_that_reads_runs_while_a_state_of_the_same_type_is_read() {
    let shelf = Shelf::new(Fixed(&["a"]));
    shelf.load();
    let other = State::new(vec!["outside".to_owned()]);
    // `items` is a `Vec<String>` too: `count` reads it while `other` is read
    let count = other.with(|outside| outside.len() + shelf.count());
    assert_eq!(count, 2);
}

/// A model that only its crate sees. What the macro writes for it is no
/// more visible than the model is.
mod within {
    #![deny(unreachable_pub)]

    use bunny_ui::prelude::*;

    #[observable]
    pub(crate) struct Tag {
        pub(crate) name: String,
        uses: u32,
    }

    #[observable]
    impl Tag {
        pub(crate) fn new(name: &str) -> Self {
            Self { name: name.to_owned(), uses: 0 }
        }

        pub(crate) fn uses(&self) -> u32 {
            self.uses
        }
    }

    /// The `impl` of a model can be in a different module from the struct.
    /// It names the data struct too.
    pub(crate) mod more {
        use bunny_ui::prelude::*;

        use super::{Tag, TagData};

        #[observable]
        impl Tag {
            pub(crate) fn rename(&mut self, name: &str) {
                self.name = name.to_owned();
                self.uses += 1;
            }
        }
    }
}

#[test]
fn a_model_of_the_crate_keeps_what_the_macro_writes_in_the_crate() {
    let tag = within::Tag::new("draft");
    tag.rename("final");
    assert_eq!((tag.name.get().as_str(), tag.uses()), ("final", 1));
}
