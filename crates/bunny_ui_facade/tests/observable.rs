#![cfg(feature = "derive")]
#![forbid(unsafe_code)]
//! `#[observable]`: a view model written as an ordinary struct. The methods
//! read and assign fields as plain Rust, and a reader of one field does
//! not run when a different field changes.

use std::cell::Cell;
use std::rc::Rc;

use bunny_ui::prelude::*;

#[observable]
#[derive(Default)]
struct CounterModel {
    count: i32,
    label: String,
    history: Vec<i32>,
}

#[observable]
impl CounterModel {
    fn new(count: i32) -> Self {
        Self { count, label: "Count".to_owned(), history: Vec::new() }
    }

    fn increment(&mut self) {
        self.count += 1;
    }

    fn new_value(&mut self, n: i32) {
        self.count = n;
    }

    // the long form on purpose: a field is read and assigned in one line
    #[allow(clippy::assign_op_pattern)]
    fn double(&mut self) {
        self.count = self.count * 2;
    }

    fn rename(&mut self, label: String) {
        self.label = label;
    }

    fn remember(&mut self) {
        self.history.push(self.count);
    }

    fn caption(&self) -> String {
        format!("{}: {}", self.label, self.count)
    }

    fn is_big(&self) -> bool {
        let limit: i32 = 10;
        self.count > limit
    }
}

#[test]
fn a_method_reads_and_assigns_fields_as_plain_rust() {
    let vm = CounterModel::new(1);
    vm.increment();
    assert_eq!(vm.count.get(), 2);
    vm.new_value(7);
    assert_eq!(vm.count.get(), 7);
    vm.double();
    assert_eq!(vm.count.get(), 14);
    assert!(vm.is_big());
    vm.rename("Total".to_owned());
    assert_eq!(vm.caption(), "Total: 14");
    vm.remember();
    assert_eq!(vm.history.get(), vec![14]);
    // from outside the model, a field is a handle, as a `State` is
    vm.count.set(3);
    assert_eq!(vm.count.get(), 3);
    vm.count.add(2);
    assert_eq!(vm.count.get(), 5);
    vm.history.update(|history| history.clear());
    assert_eq!(vm.history.with(Vec::len), 0);
}

#[test]
fn the_data_struct_is_tested_with_no_framework() {
    let mut data = CounterModelData { count: 1, label: "n".to_owned(), history: Vec::new() };
    data.increment();
    assert_eq!(data.caption(), "n: 2");
}

#[test]
fn a_derived_default_makes_a_model() {
    let vm = CounterModel::default();
    assert_eq!(vm.count.get(), 0);
}

#[derive(Clone)]
struct CountLine {
    vm: CounterModel,
    runs: Rc<Cell<u32>>,
}

impl View for CountLine {
    fn body(self) -> impl View {
        self.runs.set(self.runs.get() + 1);
        // read in the body: the body runs again when `count` changes
        text(format!("n={}", self.vm.count.get()))
    }
}

#[derive(Clone)]
struct LabelLine {
    vm: CounterModel,
    runs: Rc<Cell<u32>>,
}

impl View for LabelLine {
    fn body(self) -> impl View {
        self.runs.set(self.runs.get() + 1);
        // read at the text node: the text changes and the body does not run
        text!("label={}", self.vm.label)
    }
}

#[derive(Clone)]
struct CaptionLine {
    vm: CounterModel,
    runs: Rc<Cell<u32>>,
}

impl View for CaptionLine {
    fn body(self) -> impl View {
        self.runs.set(self.runs.get() + 1);
        text(self.vm.caption())
    }
}

#[derive(Clone)]
struct Board {
    vm: CounterModel,
    runs: [Rc<Cell<u32>>; 3],
}

impl View for Board {
    fn body(self) -> impl View {
        let [count, label, caption] = self.runs;
        vstack((
            CountLine { vm: self.vm, runs: count },
            LabelLine { vm: self.vm, runs: label },
            CaptionLine { vm: self.vm, runs: caption },
        ))
    }
}

#[test]
fn a_reader_of_one_field_does_not_run_when_a_different_field_changes() {
    let vm = CounterModel::new(0);
    let runs: [Rc<Cell<u32>>; 3] = Default::default();
    let seen = |runs: &[Rc<Cell<u32>>; 3]| (runs[0].get(), runs[1].get(), runs[2].get());
    let root = Board { vm, runs: runs.clone() };
    let runtime = Runtime::scene("observable-board");
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("Count: 0"), "{tree}");
    let first = seen(&runs);

    // `increment` writes `count`: the label's reader stays as it is.
    vm.increment();
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("Count: 1") && tree.contains("n=1"), "{tree}");
    let second = seen(&runs);
    assert!(second.0 > first.0, "the count's reader ran");
    assert_eq!(second.1, first.1, "the label's reader did not run");
    assert!(second.2 > first.2, "the caption's reader ran");

    // `rename` writes `label`: the count's reader stays as it is.
    vm.rename("Total".to_owned());
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("Total: 1") && tree.contains("label=Total"), "{tree}");
    let third = seen(&runs);
    assert_eq!(third.0, second.0, "the count's reader did not run");
    assert_eq!(third.1, second.1, "the label's text changed with no run of its body");
    assert!(third.2 > second.2, "the caption's reader ran");

    // `remember` writes `history`, which no view reads.
    vm.remember();
    runtime.render_stable(&root);
    assert_eq!(seen(&runs), third, "no reader ran");
}

#[derive(Clone, Copy)]
struct Owner;

impl View for Owner {
    fn body(self) -> impl View {
        let vm = view_model(|| CounterModel::new(5));
        KEPT.with(|kept| kept.set(Some(vm)));
        text(vm.caption())
    }
}

thread_local! {
    static KEPT: Cell<Option<CounterModel>> = const { Cell::new(None) };
}

#[test]
fn a_component_owns_a_model_with_view_model() {
    let runtime = Runtime::scene("observable-owner");
    assert!(runtime.render_stable(&Owner).contains("Count: 5"));
    let vm = KEPT.with(Cell::get).expect("the body ran");
    vm.increment();
    assert!(runtime.render_stable(&Owner).contains("Count: 6"));
}

#[test]
fn a_binding_reads_and_writes_one_field() {
    let vm = CounterModel::new(1);
    let label = vm.label.binding();
    label.set("Total".to_owned());
    assert_eq!(vm.label.get(), "Total");
    assert_eq!(label.wrappedValue(), "Total");
}

/// The sample of the README: a view with a model in a `vm` field.
#[derive(Clone, Copy)]
struct Counter {
    vm: CounterModel,
}

impl View for Counter {
    fn body(self) -> impl View {
        vstack((
            text(self.vm.count),
            button(text("Increment"), move || self.vm.increment()),
        ))
    }
}

#[test]
fn the_sample_of_the_readme_renders_and_follows_the_model() {
    let vm = CounterModel::new(41);
    let runtime = Runtime::scene("observable-readme");
    assert!(runtime.render_stable(&Counter { vm }).contains("41"));
    vm.increment();
    assert!(runtime.render_stable(&Counter { vm }).contains("42"));
}

#[test]
fn a_write_from_outside_wakes_the_readers_of_that_field_only() {
    let vm = CounterModel::new(0);
    let runs: [Rc<Cell<u32>>; 3] = Default::default();
    let seen = |runs: &[Rc<Cell<u32>>; 3]| (runs[0].get(), runs[1].get(), runs[2].get());
    let root = Board { vm, runs: runs.clone() };
    let runtime = Runtime::scene("observable-outside");
    runtime.render_stable(&root);
    let first = seen(&runs);

    vm.label.set("Total".to_owned());
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("Total: 0"), "{tree}");
    let second = seen(&runs);
    assert_eq!(second.0, first.0, "the count's reader did not run");
    assert!(second.2 > first.2, "the caption's reader ran");

    vm.count.add(4);
    let tree = runtime.render_stable(&root);
    assert!(tree.contains("Total: 4"), "{tree}");
}
