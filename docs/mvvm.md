# Presentation models

A ViewModel is a Rust struct containing presentation properties and command
methods. Each `State<T>` is an independent reactive property; domain services
remain constructor arguments and need not depend on Bunny UI.

Prefer a `vm` field on the view: the struct declares the dependency, and its
body composes the interface from the model's properties and commands. Both
field-based models and body-local `view_model` declarations are supported.

## A model supplied to the view

```rust
#[derive(Clone, Copy)]
struct CounterModel {
    count: State<i32>,
}

impl CounterModel {
    fn new() -> Self {
        Self { count: State::new(0) }
    }

    fn increment(self) {
        self.count.add(1);
    }

    fn caption(self) -> Derived<String> {
        derived(move || format!("Count: {}", self.count))
    }
}

#[derive(Clone, Copy)]
struct Counter {
    vm: CounterModel,
}

impl View for Counter {
    fn body(self) -> impl View {
        vstack((
            text(self.vm.caption()),
            button(text("Increment"), move || self.vm.increment()),
        ))
    }
}

// Application assembly, outside rendering:
let counter = Counter { vm: CounterModel::new() };
```

The model above uses `State`'s application lifetime. The view can be recreated
or temporarily hidden without disposing of that externally owned state. A
`vm` field stores the supplied handles; it does not implicitly initialize,
reinitialize or adopt them into the receiving component's lifetime.

## A model written with `#[observable]`

`#[observable]` is a second way to write the same model. The fields are
ordinary values, not `State` handles, and a method reads and assigns them as
plain Rust.

```rust
#[observable]
#[derive(Default)]
struct CounterModel {
    count: i32,
    label: String,
}

#[observable]
impl CounterModel {
    fn new(label: String) -> Self {
        Self { count: 0, label }
    }

    fn increment(&mut self) {
        self.count += 1;
    }

    fn new_value(&mut self, n: i32) {
        self.count = n;
    }

    fn caption(&self) -> String {
        format!("{}: {}", self.label, self.count)
    }
}
```

Put the attribute on the struct and on its `impl`. The view does not change:

```rust
#[derive(Clone, Copy)]
struct Counter {
    vm: CounterModel,
}

impl View for Counter {
    fn body(self) -> impl View {
        vstack((
            text(self.vm.caption()),
            button(text("Increment"), move || self.vm.increment()),
        ))
    }
}

let counter = Counter { vm: CounterModel::new("Count".to_owned()) };
```

### What the macro writes

`CounterModel` becomes a `Copy` handle. The fields go to a struct with the
name `CounterModelData`, and the methods that you wrote stay on it.

| For | The handle gets |
|---|---|
| each field `count: i32` | a field `count` that is a `State<i32>` |
| a method with `&mut self` | the same method. It changes the model and tells the readers. |
| a method with `&self` | the same method. Its caller becomes a reader. |
| a method with `self` | the method as you wrote it. Its `self` is the handle. |
| a function that returns `Self` | the same function. It returns the handle. |
| `#[derive(Default)]` on the struct | `CounterModel::default()` |

A method of the handle takes `self` by value, so a closure can take the
handle with `move`.

### A field from outside the model

In a method of the model, `self.count` is the value. In a view, `vm.count` is
a `State` of that value. It reads and writes as each state does, and a
function that takes a `State<i32>` takes it:

```rust
text(vm.count)                 // shows the field, and follows it
vm.count.get()                 // reads the value
vm.count.set(5)                // writes the value
vm.count.add(1)
vm.count.update(|count| *count *= 2)
text_field("Label", vm.label.binding())
count_badge(vm.count)          // your own `fn count_badge(count: State<i32>)`
```

A write from outside tells the same readers as a write in a method: the
readers of that field, and no others.

### One field at a time

The macro reads the body of each method and finds the fields of `self` that
it reads and writes. `increment` writes `count`, so only the readers of
`count` run. A view that shows `label` stays as it is.

The handle lends to the body only the fields that it names. The other
fields stay where they are, and a view can read them while the method runs.

When the macro cannot follow what a method does, the handle lends each
field of the model, and it counts each field as read or written. More
readers run than necessary, but none is missed. This occurs when a method:

- calls a different method of the model: `self.reset()`;
- gives `self` to a function: `helper(self)`;
- names `Self`;
- names `self` in a macro that is not a list of expressions.

For a model with many fields, keep such a method out of the code that runs
for each frame: it moves each field out of its state and back.

A method call on a field in a `&mut self` method, such as
`self.items.len()`, counts as a write to that field.

### Work that ends later

A method with `&mut self` has the data only while it runs. Work that ends
later needs the handle: a closure that a button keeps, or a request that
waits for an answer. A method that takes `self` by value has it. In that
method, `self` is the handle, and it reads and writes the model as a view
does:

```rust
#[observable]
impl Shelf {
    fn load(&mut self, items: Vec<String>) {
        self.items = items;
        self.loading = false;
    }

    async fn refresh(self) {
        self.loading.set(true);
        let items = fetch_items().await;
        self.load(items);
    }
}

row.task(async move || vm.refresh().await)
```

An `async` method always takes `self` by value: it cannot hold the data
while it waits.

### A generic model

The struct and the `impl` can have generic parameters. The data struct has
the same parameters:

```rust
#[observable]
struct Shelf<S: Source> {
    source: S,
    items: Vec<String>,
}

#[observable]
impl<S: Source> Shelf<S> {
    fn load(&mut self) {
        self.items = self.source.fetch();
    }
}
```

The framework keeps the data, so each parameter must be `'static`.

### A model in a model

A large model has smaller models in it. Mark such a field `#[nested]`. Its
type is a model, which is a handle already, so the handle of the outer
model has a copy of it. A view reaches the fields of the inner model with
no step between:

```rust
#[observable]
struct Desk {
    #[nested]
    badge: Badge,
    title: String,
}

#[observable]
impl Desk {
    fn new() -> Self {
        Self { badge: Badge::new(), title: "Desk".to_owned() }
    }

    fn clear(&self) {
        self.badge.reset();
    }
}

text(desk.badge.count)         // a field of the inner model
desk.badge.bump()              // a method of the inner model
```

A reader of `desk.badge.count` follows that field of the inner model only.
A `#[nested]` field is set when the model is made. Do not assign a
different model to it later: the handle keeps the first one.

### Test the model with no framework

The data struct is an ordinary struct. A test can make it and call its methods
directly:

```rust
let mut model = CounterModelData { count: 1, label: "n".to_owned() };
model.increment();
assert_eq!(model.caption(), "n: 2");
```

### Limits

- The type of a `#[nested]` field is `Copy`, as each model is.
- The struct has named fields.
- A method with `&self` or `&mut self` cannot return a reference to a field.
  Return a copy.
- A method with `&self` or `&mut self` cannot call a method that takes
  `self` by value. The method with the handle is the one that calls.
- While a method with `&mut self` runs, the fields that it names have no
  value in their states. Code that the method calls must not read them
  through the handle.
- An `impl` of the model in a different module imports the data struct with
  the model: `use super::{CounterModel, CounterModelData};`.
- `#[observable]` comes with the `derive` feature of `bunny-ui`.

### Which one to use

| | `State` fields | `#[observable]` |
|---|---|---|
| A field in a method | `self.count.get()`, `self.count.set(n)` | `self.count`, `self.count = n` |
| A field in a view | `text(self.vm.count)`, `self.vm.count.set(n)` | the same |
| Needs a macro | no | yes |
| A reader depends on | the `State` that it reads | the fields that it reads |

Both forms work with a `vm` field and with `view_model`.

## A model owned by a component

Declaring a model in a body remains valid when that component should manage
its lifetime. It can still pass the result into a child view's `vm` field:

```rust
#[derive(Clone, Copy)]
struct CounterScreen;

impl View for CounterScreen {
    fn body(self) -> impl View {
        let vm = view_model(CounterModel::new);
        Counter { vm }
    }
}
```

Here `CounterScreen` owns the model; `Counter` declares its dependency and
composes the controls. A component may also use the local `vm` directly in its
body. The initialization scope determines ownership in either form, not the
presence of a field, and each property keeps the same granular subscriptions.

`view_model` initializes once at that callsite for the mounted component.
Parent rebuilds preserve it. Removing the owning view releases the model and
state constructed inside its initializer; a retained state handle fails loudly
if used after that. Child views may receive the model by value. Keyed rows keep
their models with their keys. Repeated declarations in one loop need separate
keyed views; calling the same declaration site twice does not create two models.

Initializer arguments seed the first mount. Use a new view identity to recreate
a model for a different document or account within the same root or window
scene (`Runtime::scene`). Work attached with `.task` still
belongs to the view and is cancelled by unmounting; the ViewModel introduces no
executor. `.task(async move || { ... })` can borrow its owned captures across
await. The running task keeps its factory alive until completion or cancellation;
no `Clone` or `Send` bound is required. `.task_id` restarts only when its id changes.
The earlier `move || async move { ... }` syntax remains valid. Generic helpers
forwarding a task factory now declare `F: AsyncFn() + 'static` rather than
separate `Fn() -> Fut` and `Future` bounds.

A model created explicitly outside rendering follows `State`'s
application lifetime, so that construction is for app-owned state, not rows.

`derived` declares a read-only computation. Reads subscribe wherever the derived
property is used; `text(derived_property)` caches through the text node's existing
binding. It is not a global memo: calling `.get()` evaluates the computation.
Use `property.binding()` for two-way fields and normal methods for commands.
`counter_mvvm` demonstrates both and tests the commands without a window.
`profile_mvvm` adds a two-way editable form, a derived status, and a pure domain
smart constructor that rejects invalid names before saving.

# Context and text migration

Change `fn body(self, _ctx: &Context)` to `fn body(self)`. Read ambient values
with `environment::<Locale>()`, `environment::<Viewport>()`, or another
`FromEnvironment` implementation, inside the body or a synchronous helper.
Capture the resulting value for callbacks. Low-level render, effect, sheet,
paint and event callbacks keep their explicit context parameters.

`text(state)` and `text(binding)` read at the node. `text!` still formats
reactively; `text_with` accepts a custom reader. Fixed strings remain fixed.
A generic helper accepting `Into<Arc<str>>` can explicitly convert to `Arc<str>`
before calling `text`, or accept `IntoText` to preserve reactive inputs too.

`text(state.get())` is an intentional-or-accidental snapshot: Rust evaluates
`get()` before calling `text`. Debug builds print a bounded, once-per-callsite
hint when fixed text changes on a later body execution and its source line also
reads state with `get()`. `diagnostics::take_eager_text()` exposes the same hints.
This is not data-flow analysis: multiline reads may be missed, and intentional
snapshots may be reported. It never changes behavior. Release builds collect
nothing and print no hints.
