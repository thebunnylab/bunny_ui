#![cfg(feature = "derive")]
#![forbid(unsafe_code)]
//! `#[derive(Component)]` on real components: the function, the methods,
//! a state at its default, and a modifier after the fields.

use bunny_ui::prelude::*;

#[derive(Component, Clone, Copy)]
struct Counter {
    count: State<i32>,
    #[required]
    step: i32,
}

impl View for Counter {
    fn body(self) -> impl View {
        vstack((
            text(format!("count {} step {}", self.count.get(), self.step)),
            button(text("add"), move || self.count.add(self.step)),
        ))
    }
}

#[derive(Component, Clone)]
struct Badge {
    #[component(into)]
    label: String,
    count: Option<u32>,
}

impl View for Badge {
    fn body(self) -> impl View {
        match self.count {
            Some(count) => text(format!("{} ({count})", self.label)),
            None => text(self.label),
        }
    }
}

#[derive(Component, Clone)]
struct Home {
    first: State<i32>,
}

impl View for Home {
    fn body(self) -> impl View {
        vstack((
            // the function, the struct literal and a modifier, side by side
            counter().step(2).count(self.first),
            Counter { count: State::new(40), step: 5 },
            badge().label("Inbox").count(Some(3)).padding(),
            badge(),
        ))
    }
}

#[test]
fn the_function_and_the_methods_make_a_component_that_renders() {
    let runtime = Runtime::scene("derive-home");
    let tree = runtime.render_stable(&home());
    assert!(tree.contains("count 0 step 2"), "{tree}");
    assert!(tree.contains("count 40 step 5"), "{tree}");
    assert!(tree.contains("Inbox (3)"), "{tree}");
}

#[test]
fn a_state_at_its_default_is_a_live_state() {
    let made: Counter = counter().step(3).into();
    assert_eq!(made.count.get(), 0);
    let runtime = Runtime::scene("derive-counter");
    assert!(runtime.render_stable(&made).contains("count 0 step 3"));
    made.count.add(made.step);
    assert!(runtime.render_stable(&made).contains("count 3 step 3"));
}

#[test]
fn a_state_made_by_default_in_a_body_keeps_its_value_between_renders() {
    let root = home();
    let runtime = Runtime::scene("derive-keeps");
    runtime.render_stable(&root);
    root.first.set(7);
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("count 7 step 2"), "{tree}");
    assert!(tree.contains("count 40 step 5"), "{tree}");
}

// MARK: - A component written as a function

thread_local! {
    static COUNTS: std::cell::RefCell<Vec<(String, State<i32>)>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn count_of(label: &str) -> State<i32> {
    COUNTS.with(|counts| counts.borrow().iter().rev().find(|(name, _)| name == label).expect("the row rendered").1)
}

/// A row that keeps its own count.
#[component]
fn tally(#[component(into)] label: String) -> impl View {
    let count = State::new(0);
    COUNTS.with(|counts| counts.borrow_mut().push((label.clone(), count)));
    hstack((text(format!("{label}: {}", count.get())), button(text("+"), move || count.add(1))))
}

#[derive(Component, Clone, Copy)]
struct Board {
    show_extra: State<bool>,
}

impl View for Board {
    fn body(self) -> impl View {
        vstack((
            // the same function three times, the first one conditional:
            // each call is a view with its own identity
            self.show_extra.get().then(|| tally().label("extra")),
            tally().label("a").padding(),
            tally().label("b"),
        ))
    }
}

fn rows(tree: &str) -> Vec<String> {
    tree.lines().filter(|line| line.contains(": ")).filter_map(|line| line.split('"').nth(1)).map(str::to_owned).collect()
}

#[test]
fn a_function_component_owns_its_state_whatever_stands_before_it() {
    let root = board();
    let runtime = Runtime::scene("derive-board");
    assert_eq!(rows(&runtime.render_stable(&root)), ["a: 0", "b: 0"]);

    count_of("a").set(5);
    assert_eq!(rows(&runtime.render_stable(&root)), ["a: 5", "b: 0"]);

    // a plain function here would hand the 5 to the new first row
    root.show_extra.set(true);
    assert_eq!(rows(&runtime.render_stable(&root)), ["extra: 0", "a: 5", "b: 0"]);

    count_of("extra").set(9);
    root.show_extra.set(false);
    assert_eq!(rows(&runtime.render_stable(&root)), ["a: 5", "b: 0"]);
}

// MARK: - A plain function with its own state

/// Not a component: its state belongs to the view that calls it.
fn plain_tally(label: &'static str) -> impl View {
    let count = State::new(0);
    COUNTS.with(|counts| counts.borrow_mut().push((label.to_owned(), count)));
    text(format!("{label}: {}", count.get()))
}

#[derive(Component, Clone, Copy)]
struct PlainBoard {
    show_extra: State<bool>,
}

impl View for PlainBoard {
    fn body(self) -> impl View {
        vstack((self.show_extra.get().then(|| plain_tally("extra")), plain_tally("a"), plain_tally("b")))
    }
}

#[cfg(debug_assertions)]
#[test]
fn a_view_that_makes_one_more_state_than_before_is_reported_once() {
    let root = plain_board();
    let runtime = Runtime::scene("derive-plain-board");
    runtime.render_stable(&root);
    let _ = bunny_ui::diagnostics::take_state_count_changes();

    count_of("a").set(5);
    runtime.render_stable(&root);
    assert!(bunny_ui::diagnostics::take_state_count_changes().is_empty(), "the same count is no change");

    // the conditional call comes first: the 5 goes to the wrong row,
    // and the framework says so
    root.show_extra.set(true);
    assert_eq!(rows(&runtime.render_stable(&root)), ["extra: 5", "a: 0", "b: 0"]);
    let changes = bunny_ui::diagnostics::take_state_count_changes();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!((changes[0].state, changes[0].before, changes[0].after), ("i32", 2, 3));
    assert!(changes[0].scope.contains("PlainBoard"), "{changes:?}");

    // a second change of the same view is not reported again
    root.show_extra.set(false);
    runtime.render_stable(&root);
    assert!(bunny_ui::diagnostics::take_state_count_changes().is_empty());
}

#[cfg(debug_assertions)]
#[test]
fn a_function_component_under_a_condition_is_not_reported() {
    let root = board();
    let runtime = Runtime::scene("derive-board-quiet");
    runtime.render_stable(&root);
    root.show_extra.set(true);
    runtime.render_stable(&root);
    root.show_extra.set(false);
    runtime.render_stable(&root);
    assert!(bunny_ui::diagnostics::take_state_count_changes().is_empty());
}

// MARK: - Required fields

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Host(u8);

/// A row: three fields with no default.
#[derive(Component, Clone)]
struct Row {
    #[required]
    name: &'static str,
    #[required]
    index: usize,
    #[required]
    host: Host,
    muted: bool,
}

impl View for Row {
    fn body(self) -> impl View {
        text(format!("{}#{} on {} muted={}", self.name, self.index, self.host.0, self.muted))
    }
}

#[test]
fn a_required_field_is_set_by_its_method_and_the_result_is_a_view() {
    let runtime = Runtime::scene("derive-required");
    let tree = runtime.render_stable(&row().name("a").index(2).host(Host(7)));
    assert!(tree.contains("a#2 on 7 muted=false"), "{tree}");
}

#[test]
fn the_methods_come_in_any_order_and_a_modifier_follows_them() {
    let runtime = Runtime::scene("derive-required-order");
    let made = row().host(Host(1)).muted(true).index(4).name("b").padding();
    assert!(runtime.render_stable(&made).contains("b#4 on 1 muted=true"));
    // in a stack, as any view
    let tree = runtime.render_stable(&vstack((row().name("c").index(0).host(Host(0)), row().name("d").index(1).host(Host(0)))));
    assert!(tree.contains("c#0") && tree.contains("d#1"), "{tree}");
}

#[test]
fn a_complete_draft_becomes_the_struct_and_the_literal_still_works() {
    let made: Row = row().name("e").index(5).host(Host(2)).into();
    assert_eq!((made.name, made.index, made.host, made.muted), ("e", 5, Host(2), false));
    let runtime = Runtime::scene("derive-required-literal");
    let literal = Row { name: "f", index: 6, host: Host(3), muted: false };
    assert!(runtime.render_stable(&literal).contains("f#6 on 3"));
}

/// A generic component with a required field.
#[derive(Component, Clone)]
struct Frame<C: View> {
    #[required]
    content: C,
    #[component(into)]
    title: String,
}

impl<C: View> View for Frame<C> {
    fn body(self) -> impl View {
        vstack((text(self.title), self.content))
    }
}

#[test]
fn a_generic_component_takes_its_required_field_by_method() {
    let runtime = Runtime::scene("derive-required-generic");
    let tree = runtime.render_stable(&frame().content(text("inside")).title("Top"));
    assert!(tree.contains("Top") && tree.contains("inside"), "{tree}");
}

/// A component with state keeps it when it is made by the function.
#[test]
fn a_view_made_by_its_function_keeps_its_state_between_renders() {
    let root = home();
    let runtime = Runtime::scene("derive-required-state");
    runtime.render_stable(&root);
    root.first.set(9);
    assert!(runtime.render_stable(&root).contains("count 9 step 2"));
}
