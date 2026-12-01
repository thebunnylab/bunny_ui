//! MVVM presentation state stays ordinary Rust, with explicit ownership.
//!
//! ## Wiring
//! Put independent `State` fields and command methods on a small presentation
//! struct and pass that model into the view's `vm` field. The body composes
//! the view from those properties and commands. Models constructed outside
//! rendering use `State`'s application lifetime. For component-owned state,
//! [`view_model`] remains available inside a body: it initializes once per
//! mounted identity and can supply a child view's field. Moving a model into
//! a field does not transfer its state ownership or change its subscriptions.
//! Domain services are normal constructor arguments; commands test headlessly.
//!
//! ## Production gotchas
//! A `view_model` initializer runs once. Changing its captured arguments does not
//! recreate it: give the owning view a new identity when its model must change.
//! Call this once at each declaration site; repeated rows need keyed identity.
//! Retained `State` handles become invalid when the owning view is unmounted.

use std::marker::PhantomData;
use std::panic::Location;
use std::rc::Rc;

/// Initializes and retains a presentation model at this component callsite.
///
/// The model is found again by its type and its place in the source, the
/// line left out: an edit that moves lines during a hot reload keeps it.
///
/// The model is an ordinary `Clone` struct; `State`-only models can be `Copy`.
/// A parent rerender keeps the model and its properties. Unmounting its owner
/// releases the model and all state created by its initializer.
///
/// # Panics
/// Panics outside a runtime render pass. Application-owned models may instead
/// be constructed explicitly before rendering, under `State`'s app lifetime.
#[track_caller]
pub fn view_model<M: Clone + 'static>(initialize: impl FnOnce() -> M) -> M {
    assert!(
        motor::identity::cursor_scope_rc().is_some(),
        "view_model() must be declared inside a component rendered by a Runtime"
    );
    // The model's scope is named by its type and its place in the source
    // without the line: an edit above the call moves the line, and a hot
    // reload keeps the model and the state its initializer made. The
    // count tells apart two calls the name alone does not.
    let site = Location::caller();
    let name = format!("@model({}@{}:{})", std::any::type_name::<M>(), site.file(), site.column());
    let segment = match motor::identity::ordinal(&name) {
        0 => name,
        nth => format!("{name}#{nth}"),
    };
    let _scope = motor::identity::enter(segment);
    let slot = motor::identity::scoped_effect_slot::<M>("model");
    let existing = slot.borrow().clone();
    if let Some(model) = existing {
        // Its initializer did not run, so the state's nested owners were not
        // visited. This retained scope protects them just as a kept view does.
        if let Some(path) = motor::identity::cursor_scope_rc() {
            motor::identity::mark_skipped(&path);
        }
        return model;
    }
    let model = initialize();
    *slot.borrow_mut() = Some(model.clone());
    model
}

/// A read-only derived property, evaluated in the subscribing reader's scope.
///
/// This describes a computation; it does not create an eager effect or a
/// whole-model subscription. A text node caches its result through the same
/// binding mechanism used by `text!`.
pub struct Derived<T>(Rc<dyn Fn() -> T>);

impl<T> Clone for Derived<T> {
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl<T> Derived<T> {
    /// Evaluates the property and records dependencies on its current reader.
    pub fn get(&self) -> T {
        (self.0)()
    }
}

/// Declares a derived presentation property without evaluating it.
pub fn derived<T>(read: impl Fn() -> T + 'static) -> Derived<T> {
    Derived(Rc::new(read))
}

impl<T: std::fmt::Display + 'static> crate::text_value::IntoText for Derived<T> {
    fn into_text(self) -> crate::views::Text {
        crate::views::text_with(move || crate::bind::shared_text(format_args!("{}", self.get())))
    }
}

/// The handle of a model that `#[observable]` wrote: one value, kept by the
/// framework, that the views read and change field by field.
///
/// The handle is `Copy`. A view keeps it in a field, and a closure takes
/// it by `move`. Application code does not use this type directly: the
/// macro writes a type with the name of the model around it.
pub struct Observable<T>(motor::state::State<T>);

impl<T> Clone for Observable<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Observable<T> {}

impl<T: Clone + 'static> Observable<T> {
    /// Keeps `value` as a model.
    #[track_caller]
    pub fn new(value: T) -> Self {
        Self(motor::state::State::new(value))
    }

    /// Reads the fields whose places `fields` has. The reader depends on
    /// those fields only.
    pub fn read<R>(self, fields: &[u16], f: impl FnOnce(&T) -> R) -> R {
        self.0.read_fields(fields, f)
    }

    /// Reads the model when the reader can read any field of it. The
    /// reader depends on the whole model.
    pub fn read_all<R>(self, f: impl FnOnce(&T) -> R) -> R {
        self.0.with(f)
    }

    /// Changes the fields whose places `fields` has.
    pub fn write<R>(self, fields: &[u16], f: impl FnOnce(&mut T) -> R) -> R {
        self.0.write_fields(fields, f)
    }

    /// Changes the model when the change can write any field of it.
    pub fn write_all<R>(self, f: impl FnOnce(&mut T) -> R) -> R {
        self.0.write_every_field(f)
    }

    /// The handle of the field at place `P`.
    pub fn field<V, const P: u16>(self) -> Field<T, V, P>
    where
        T: Place<P, Value = V>,
    {
        Field {
            model: self,
            value: PhantomData,
        }
    }
}

/// How a model reaches the field at place `P`. `#[observable]` writes one
/// of these for each field; application code does not.
pub trait Place<const P: u16> {
    /// The type of the field.
    type Value;

    /// The field.
    fn place(&self) -> &Self::Value;

    /// The field, to change it.
    fn place_mut(&mut self) -> &mut Self::Value;
}

/// One field of a model that `#[observable]` wrote, as a view sees it.
///
/// It reads and writes as a `State` does: `get`, `set`, `update`, `add`
/// and `binding`, and `text(field)` shows it. A reader depends on this
/// field only. The handle is as small as a `State`: the place of the field
/// is in its type.
pub struct Field<D, T, const P: u16> {
    model: Observable<D>,
    value: PhantomData<fn() -> T>,
}

impl<D, T, const P: u16> Clone for Field<D, T, P> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<D, T, const P: u16> Copy for Field<D, T, P> {}

impl<D: Place<P, Value = T> + Clone + 'static, T: 'static, const P: u16> Field<D, T, P> {
    /// Reads the value in place, with no copy.
    pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        self.model.read(&[P], |model| f(model.place()))
    }

    /// Reads the value.
    #[track_caller]
    pub fn get(&self) -> T
    where
        T: Clone,
    {
        crate::diagnostics::read();
        self.with(T::clone)
    }

    /// Writes the value.
    pub fn set(&self, value: T) {
        self.update(|held| *held = value);
    }

    /// Changes the value in place.
    pub fn update<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        self.model.write(&[P], |model| f(model.place_mut()))
    }

    /// `field.add(1)`: the `+=` that works in a closure.
    pub fn add(&self, delta: T)
    where
        T: std::ops::AddAssign<T>,
    {
        self.update(|value| *value += delta);
    }

    /// A two-way binding to this field, for a control that edits it.
    pub fn binding(&self) -> motor::state::Binding<T>
    where
        T: Clone,
    {
        let field = *self;
        motor::state::Binding::new(move || field.with(T::clone), move |value| field.set(value))
    }
}

/// Showing a field reads it: the dependency records itself, as a
/// `State`'s does.
impl<D: Place<P, Value = T> + Clone + 'static, T: std::fmt::Display + 'static, const P: u16>
    std::fmt::Display for Field<D, T, P>
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.with(|value| value.fmt(f))
    }
}

impl<D: Place<P, Value = T> + Clone + 'static, T: std::fmt::Display + 'static, const P: u16>
    crate::text_value::IntoText for Field<D, T, P>
{
    fn into_text(self) -> crate::views::Text {
        crate::views::text_with(move || crate::bind::shared_text(format_args!("{self}")))
    }
}
