# Components

A component is a view that you write. It has a name, it can keep state,
and it has a `body` that builds its interface from other views.

There are three ways to write one. They build the same kind of view, so
you can mix them in one screen.

| You write | You get | Use it for |
|---|---|---|
| a struct and `impl View` | a component | a view with fields that you want to see in the code |
| a function with `#[component]` | the same component, written for you | a view that is simpler to read as a function |
| a plain function | a piece of a view, not a component | a small piece that keeps no state of its own |

## A struct with a body

```rust
use bunny_ui::prelude::*;

#[derive(Clone, Copy)]
struct Counter {
    count: State<i32>,
}

impl View for Counter {
    fn body(self) -> impl View {
        vstack((
            text!("Count: {}", self.count),
            button(text("Tap"), move || self.count.add(1)),
        ))
    }
}
```

`View` has one method that you write: `body`. The compiler tells you when
it is missing.

The body takes `self` by value. A closure in the body can use a field
directly: `move || self.count.add(1)`.

A component is one view. It takes modifiers, and it can be a child of
another view:

```rust
vstack((
    Counter { count: State::new(0) },
    Counter { count: State::new(10) }.padding(),
))
```

## The function that makes the struct

Add `Component` to the derives. The derive writes a function with the
name of the struct in `snake_case`, and one method for each field.

```rust
#[derive(Component, Clone)]
struct Badge {
    label: String,
    tone: Tone,
    count: Option<u32>,
}

badge()                                        // each field at its default
badge().label("Inbox".to_owned())              // one field set
badge().label("Inbox".to_owned()).count(Some(3))
Badge { label, tone, count }                   // the struct literal still works
```

The function returns the struct. Each method takes the struct and
returns the struct. There is no builder type and no `.build()`: the
value is a complete view at each step.

A field that you did not set has the value of `Default::default()`. A
`State<T>` starts at the default value of `T`.

Set the fields first, then add the modifiers. A modifier returns a
different type, and that type does not have the methods of your fields.

```rust
badge().label("Inbox".to_owned()).padding()    // correct
badge().padding().label("Inbox".to_owned())    // does not compile
```

### Attributes of a field

| Attribute | Effect |
|---|---|
| `#[required]` | The field has no default. You must give it a value with its method. |
| `#[component(into)]` | The method takes `impl Into<T>`. `.label("Inbox")` then sets a `String`. |
| `#[component(skip)]` | The field gets no method. |

```rust
#[derive(Component, Clone, Copy)]
struct Counter {
    count: State<i32>,
    #[required]
    step: i32,
}

counter().step(2)                    // `step` is required
counter().step(2).count(State::new(10))
```

### A required field

A required field has a method, as each other field has. The difference is
that the compiler does not accept the view until you call it:

```rust
#[derive(Component, Clone)]
struct Row {
    #[required]
    vm: RowModel,
    #[required]
    index: usize,
    muted: bool,
}

row().vm(vm).index(3)                    // a view
row().index(3).vm(vm).muted(true)        // the methods come in any order
row().vm(vm).index(3).padding()          // a modifier follows them
row().vm(vm)                             // does not compile: `index` is not set
```

There is no method that finishes the view. With each required field
set, the value is a view: it takes modifiers, and it is a child of a
stack.

A field that is not set is an error that names it:

```text
error[E0277]: `Row` needs `index`: call `.index(…)` to set it
  |
  |     row().vm(vm)
  |     ^^^^^^^^^^^^ `index` is not set
  = note: `index` is a required field of `Row`: its method must be called before the value is a view
```

In a tuple of children, or before a modifier, the compiler names the
type in place of that sentence: `Row_incomplete<_, Row_needs_index>`.

Until each required field is set, the value is a draft of the view, not
the struct. This has two effects:

- Where the code needs the struct itself, such as a field of type `Row`
  or a function that returns `Row`, write the struct literal, or
  `Row::from(row().vm(vm).index(3))`.
- A method that you wrote in `impl Row` is not a method of the draft.
  `row().vm(vm).index(3).highlighted()` does not compile. Write
  `Row::from(row().vm(vm).index(3)).highlighted()`. A view modifier,
  such as `padding`, has no such limit.

The derive writes the name of the crate as `bunny_ui`. If your crate
gives `bunny-ui` a different name in its `Cargo.toml`, add this line to
the root of the crate:

```rust
extern crate bunny_ui_app as bunny_ui;
```

### Attributes of the struct

| Attribute | Effect |
|---|---|
| `#[component(init = make_badge)]` | The function has this name. |
| `#[component(init = false)]` | The derive writes no function. Use this when you write the function yourself. |

### Names that the derive refuses

A field cannot have the name of a view modifier, such as `padding`,
`font`, `frame` or `id`. Its method would hide the modifier, and the
compiler would not tell you. The derive stops with an error that points
at the field. Give the field a different name, or add
`#[component(skip)]`.

A field whose type has no `Default` must be `#[required]`.

## A component written as a function

`#[component]` on a function writes the struct, its `impl View`, the
function and the methods. Each parameter is a field.

```rust
#[component]
fn badge(label: String, tone: Tone) -> impl View {
    let taps = State::new(0);
    button(text!("{} ({})", label, taps), move || taps.add(1))
        .foreground_color(tone.color())
}

badge().label("Inbox".to_owned()).tone(Tone::Info).padding()
```

The struct has the name of the function in `CamelCase`: `Badge`. To give
it a different name, write `#[component(name = InboxBadge)]`.

The function that you call has no parameters. You set each parameter
with its method. A parameter with `#[required]` must be set:

```rust
#[component]
fn counter(#[required] step: i32, #[component(into)] unit: String) -> impl View {
    /* ... */
}

counter().step(2).unit("px")
```

The body of the function is the body of the view. A `State::new` in it
belongs to that view: each `badge()` on the screen has its own `taps`.

A parameter becomes a field, so:

- its type is an owned type that is `Clone`: `String`, not `&str`;
- its type is not `impl Trait`. Make the function generic instead:
  `fn card<C: View>(content: C) -> impl View`;
- its name is not the name of a modifier.

The function cannot be `async`.

## A plain function

A function that returns a view is the simplest way to give a name to a
piece of an interface. It needs no macro.

```rust
fn title(label: impl Into<String>) -> impl View {
    text(label.into()).font(Font::Title)
}

vstack((title("Inbox"), counter(1)))
```

The caller passes the arguments directly, and can add modifiers to the
result: `title("Inbox").padding()`.

A view keeps what it shows, so a function takes an owned value
(`String`, `impl Into<String>`) or a `&'static str`, not a borrowed
`&str`.

A plain function is not a component. It runs when the body of the
caller runs, and it has no identity of its own.

### State in a plain function

A plain function can make state:

```rust
fn tally(label: &'static str) -> impl View {
    let count = State::new(0);
    button(text!("{}: {}", label, count), move || count.add(1))
}
```

This state belongs to the component that calls the function. The
framework finds it again by its order: the first `State<i32>` that the
component makes, then the second, and so on.

This order must not change between renders. If you call `tally` only when
a condition is true, each `State<i32>` after it gets the value of
a different one:

```rust
vstack((
    self.show_extra.get().then(|| tally("extra")),   // changes the order
    tally("a"),
    tally("b"),
))
```

In a debug build the framework prints a hint when a view makes a
different number of states than it did in the render before.
`bunny_ui::diagnostics::take_state_count_changes()` returns the same
hints to a test.

To correct this, add `#[component]` to the function. Its state is then
its own, and no other view can change its order. For the items of a
list, use `for_each` with a key.

## One view and a group

`View` is exactly one view. A tuple and a `Vec` of views are groups:
they implement `Views`, not `View`.

| | One view (`View`) | A group (`Views`) |
|---|---|---|
| Examples | `text("a")`, a stack, a component, a view with a modifier, an `Option` of a view | `(a, b)`, `vec![a, b]`, the output of `for_each` |
| A child of a stack | yes | yes |
| Takes a modifier | yes | no |
| The result of a `body` | yes | no |

A body returns one view. To return more than one, put them in a stack:

```rust
impl View for Pair {
    fn body(self) -> impl View {
        vstack((text("a"), text("b")))
    }
}
```

An `Option` of a view is one view: it shows the view, or nothing. A
body can return it directly:

```rust
impl View for Banner {
    fn body(self) -> impl View {
        self.message.map(|message| text(message).padding())
    }
}
```

The view inside the `Option` is one view. For more than one, put them
in a stack: `flag.then(|| vstack((a, b)))`.

A group has no node of its own, so a modifier has nothing to change.
`(a, b).padding()` does not compile, and the error tells you to put the
group in a stack.

A function that returns a group says so in its type:

```rust
fn rows(names: Vec<String>) -> impl Views {
    names.into_iter().map(|name| text(name)).collect::<Vec<_>>()
}
```

Each arm of `Either` and `OneOf3`…`OneOf8` is one view, so the result is
one view.

## Without the macros

`#[derive(Component)]` and `#[component]` come with the `derive` feature
of `bunny-ui`. The feature is on by default.

```toml
bunny-ui = { version = "0.7", default-features = false, features = ["shell", "canvas"] }
```

An application that depends on `bunny-ui-core` directly gets the same macros
from the `derive` feature of that crate. There the feature is off by default.

With the feature off, a component is still complete. Write the struct,
its `impl View`, and make it with the struct literal.

The macros run when the application builds. They add nothing to the
binary.
