//! `#[derive(Component)]` — the function that makes a component, and one
//! method for each of its fields.
//!
//! ```ignore
//! #[derive(Component, Clone)]
//! struct Badge {
//!     label: String,
//!     tone: Tone,
//!     count: Option<u32>,
//! }
//!
//! badge()                                  // every field at its default
//! badge().label("Inbox".to_owned())        // one field set
//! badge().label("Inbox".to_owned()).count(Some(3))
//! Badge { label, tone, count }             // the struct literal still works
//! ```
//!
//! The derive writes two things next to the struct:
//!
//! - a function with the struct's name in `snake_case`. It returns the
//!   struct itself, with each field at `Default::default()`. There is no
//!   builder type and no `.build()`: the value is complete at every step.
//! - one method for each field, with the field's name. It takes the
//!   struct, sets the field and returns the struct.
//!
//! ## A component written as a function
//!
//! `#[component]` on a function writes the same component for you: the
//! struct, its `impl View`, the function and the methods. Each parameter
//! is a field.
//!
//! ```ignore
//! #[component]
//! fn badge(label: String, tone: Tone) -> impl View {
//!     let count = State::new(0);
//!     button(text!("{label}: {}", count), move || count.add(1))
//!         .foreground_color(tone.color())
//! }
//!
//! badge().label("Inbox".to_owned()).tone(Tone::Info).padding()
//! ```
//!
//! The struct takes the function's name in `CamelCase` (`Badge`), or the
//! name you give: `#[component(name = InboxBadge)]`. The body runs as the
//! body of that view: it has its own identity, so a `State::new` in it
//! belongs to it. A parameter takes the same attributes as a field.
//!
//! The function you call has no parameters: each parameter is set by its
//! method. A parameter is a field, so its
//! type is an owned type that is `Clone` (`String`, not `&str`), and it
//! cannot be `impl Trait`.
//!
//! ## Attributes
//!
//! On a field:
//!
//! - `#[required]` — the field has no default. Its method must be called
//!   before the value is a view: `counter().count(State::new(10))`. There
//!   is no method that finishes the view.
//! - `#[component(into)]` — the method takes `impl Into<T>`, so
//!   `.label("Inbox")` sets a `String`.
//! - `#[component(skip)]` — no method for this field.
//!
//! On the struct:
//!
//! - `#[component(init = name)]` — the function has this name.
//! - `#[component(init = false)]` — no function. Use it when you write
//!   the function yourself.
//!
//! ## What the derive refuses
//!
//! - A field with the name of a view modifier (`padding`, `font`, `id`…).
//!   Its method would hide the modifier, with no error. Give the field a
//!   different name, or add `#[component(skip)]`.
//! - A field whose type has no `Default`, unless it is `#[required]`.
//! - An enum, a union or a struct with unnamed fields.
//!
//! ```compile_fail
//! #[derive(bunny_ui_macros::Component)]
//! struct Card {
//!     padding: f64, // the name of a modifier
//! }
//! ```
//!
//! ```compile_fail
//! struct NoDefault;
//!
//! #[derive(bunny_ui_macros::Component)]
//! struct Card {
//!     content: NoDefault, // no default, and not `#[required]`
//! }
//! ```
//!
//! ```compile_fail
//! #[derive(bunny_ui_macros::Component)]
//! struct Pair(i32, i32); // unnamed fields
//! ```
//!
//! # `#[observable]`
//!
//! `#[observable]` on a struct and on its `impl` writes a view model from
//! ordinary Rust: the fields are plain values, and a method assigns them
//! with `self.count = n`. The guide is `docs/mvvm.md`.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as Tokens};
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Error, Fields, FnArg, Ident, ItemFn, LitBool, Pat, ReturnType, Type, TypeParamBound};

mod observable;
mod modifiers;

/// Writes a view model from an ordinary struct and its `impl`: a `Copy`
/// handle with the name of the model, one reader for each field, and one
/// method for each method of the `impl`.
#[proc_macro_attribute]
pub fn observable(_arguments: TokenStream, item: TokenStream) -> TokenStream {
    observable::expand(item.into()).unwrap_or_else(|error| error.to_compile_error()).into()
}

/// Writes the function that makes the component and one method for each
/// field — see the crate docs.
#[proc_macro_derive(Component, attributes(component, required))]
pub fn derive_component(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as DeriveInput);
    expand(&input).unwrap_or_else(|error| error.to_compile_error()).into()
}

/// Writes a component from a function: the struct, its `impl View`, the
/// function that makes it and one method for each parameter — see the
/// crate docs.
#[proc_macro_attribute]
pub fn component(arguments: TokenStream, item: TokenStream) -> TokenStream {
    let function = syn::parse_macro_input!(item as ItemFn);
    expand_function(arguments.into(), &function).unwrap_or_else(|error| error.to_compile_error()).into()
}

/// The function the derive writes: its name, or none.
enum Init {
    Named(Ident),
    None,
}

/// What the attributes of one field say.
#[derive(Default)]
struct FieldOptions {
    required: bool,
    into: bool,
    skip: bool,
}

fn expand(input: &DeriveInput) -> Result<Tokens, Error> {
    let name = &input.ident;
    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => fields.named.iter().collect::<Vec<_>>(),
            Fields::Unit => Vec::new(),
            Fields::Unnamed(fields) => {
                return Err(Error::new(
                    fields.span(),
                    "`Component` needs a struct with named fields: each field gives its name to a method",
                ));
            }
        },
        Data::Enum(data) => {
            return Err(Error::new(data.enum_token.span(), "`Component` is for a struct: an enum has no fields to set"));
        }
        Data::Union(data) => {
            return Err(Error::new(data.union_token.span(), "`Component` is for a struct: a union has no fields to set"));
        }
    };

    let init = struct_options(&input.attrs, name)?;
    let vis = &input.vis;
    let (impl_generics, type_generics, where_clause) = input.generics.split_for_impl();

    let mut errors: Option<Error> = None;
    let mut values = Vec::new();
    let mut setters = Vec::new();
    let mut defaulted_types = Vec::new();
    // every field, for the draft of a struct with required fields
    let mut parts: Vec<Part> = Vec::new();

    for field in &fields {
        let ident = field.ident.as_ref().expect("a named field has a name");
        let ty = &field.ty;
        let options = match field_options(&field.attrs) {
            Ok(options) => options,
            Err(error) => {
                push(&mut errors, error);
                continue;
            }
        };

        parts.push(Part { ident: ident.clone(), ty: ty.clone(), required: options.required, into: options.into, method: false, docs: quote!() });
        if options.required {
            values.push(quote!(#ident));
        } else {
            // the span is the field's type: a type with no default is
            // reported at the field, not at the derive
            values.push(quote_spanned!(ty.span()=> #ident: <#ty as ::core::default::Default>::default()));
            defaulted_types.push(ty);
        }

        if options.skip {
            continue;
        }
        let plain = ident.to_string();
        let plain = plain.strip_prefix("r#").unwrap_or(&plain);
        if let Some(why) = reserved(plain) {
            push(&mut errors, Error::new(ident.span(), why));
            continue;
        }

        let docs = field.attrs.iter().filter(|attribute| attribute.path().is_ident("doc")).collect::<Vec<_>>();
        let docs = if docs.is_empty() {
            let line = format!(" Sets `{plain}`.");
            quote!(#[doc = #line])
        } else {
            quote!(#(#docs)*)
        };
        let (parameter, value) = if options.into {
            (quote!(impl ::core::convert::Into<#ty>), quote!(::core::convert::Into::into(#ident)))
        } else {
            (quote!(#ty), quote!(#ident))
        };
        if let Some(part) = parts.last_mut() {
            part.method = true;
            part.docs = docs.clone();
        }
        setters.push(quote! {
            #docs
            #[must_use]
            #[inline]
            #vis fn #ident(mut self, #ident: #parameter) -> Self {
                self.#ident = #value;
                self
            }
        });
    }

    if let Some(errors) = errors {
        return Err(errors);
    }

    let required = parts.iter().filter(|part| part.required).count();
    let function = match init {
        Init::None => quote!(),
        Init::Named(function) if required > 0 => draft(input, &function, &parts)?,
        Init::Named(function) => {
            // A generic struct says which of its types need a default, so
            // the error names the type at the call. A struct with no
            // generics needs no such bound: the field's own value says it.
            let mut generics = input.generics.clone();
            if !generics.params.is_empty() {
                let clause = generics.make_where_clause();
                for ty in &defaulted_types {
                    clause.predicates.push(syn::parse_quote_spanned!(ty.span()=> #ty: ::core::default::Default));
                }
            }
            let (function_generics, _, function_where) = generics.split_for_impl();
            let doc = format!(" Makes a [`{name}`] with each field at its default value.");
            quote! {
                #[doc = #doc]
                #[must_use]
                #[inline]
                #[track_caller]
                // the struct may bound a type where it declares it; the
                // default bound of that type is added here, in the clause
                #[allow(clippy::multiple_bound_locations)]
                #vis fn #function #function_generics() -> #name #type_generics #function_where {
                    #name { #(#values),* }
                }
            }
        }
    };

    let methods = if setters.is_empty() {
        quote!()
    } else {
        quote! {
            #[automatically_derived]
            impl #impl_generics #name #type_generics #where_clause {
                #(#setters)*
            }
        }
    };

    Ok(quote! {
        #function
        #methods
    })
}

/// One field of the struct, as the draft needs it.
struct Part {
    ident: Ident,
    ty: Type,
    required: bool,
    into: bool,
    /// The field has a method (it is not `#[component(skip)]`).
    method: bool,
    docs: Tokens,
}

/// The function of a struct with required fields, and the draft it
/// returns.
///
/// A required field has no default, so the function cannot make the
/// struct. It makes a draft: a value with the same fields, where each
/// required field is a marker until its method gives it a value. When no
/// marker is left, the draft is a view. There is no method that finishes
/// it.
fn draft(input: &DeriveInput, function: &Ident, parts: &[Part]) -> Result<Tokens, Error> {
    let name = &input.ident;
    let vis = &input.vis;
    let draft = format_ident!("{}_incomplete", name);
    let lower = snake_case(&name.to_string());

    // the struct's own parameters, as the draft repeats them
    let own_params = input.generics.params.iter().collect::<Vec<_>>();
    let own_args = input
        .generics
        .params
        .iter()
        .map(|param| match param {
            syn::GenericParam::Lifetime(lifetime) => {
                let lifetime = &lifetime.lifetime;
                quote!(#lifetime)
            }
            syn::GenericParam::Type(ty) => {
                let ident = &ty.ident;
                quote!(#ident)
            }
            syn::GenericParam::Const(constant) => {
                let ident = &constant.ident;
                quote!(#ident)
            }
        })
        .collect::<Vec<_>>();
    let own_where = input.generics.where_clause.as_ref().map(|clause| clause.predicates.iter().collect::<Vec<_>>()).unwrap_or_default();

    let needed = parts.iter().filter(|part| part.required).collect::<Vec<_>>();
    let states = (0..needed.len()).map(|place| format_ident!("__S{}", place)).collect::<Vec<_>>();
    let markers = needed.iter().map(|part| format_ident!("{}_needs_{}", name, part.ident)).collect::<Vec<_>>();
    let needed_types = needed.iter().map(|part| &part.ty).collect::<Vec<_>>();
    // one trait for each required field: the field's type has it, the
    // marker does not, and its message says which field is not set
    let has = needed.iter().map(|part| format_ident!("__{}_has_{}", lower, part.ident)).collect::<Vec<_>>();
    let messages = needed.iter().map(|part| {
        let field = part.ident.to_string();
        let field = field.strip_prefix("r#").unwrap_or(&field).to_owned();
        (
            format!("`{name}` needs `{field}`: call `.{field}(…)` to set it"),
            format!("`{field}` is not set"),
            format!("`{field}` is a required field of `{name}`: its method must be called before the value is a view"),
        )
    });
    let message = messages.clone().map(|(message, _, _)| message);
    let label = messages.clone().map(|(_, label, _)| label);
    let note = messages.map(|(_, _, note)| note);

    // the fields of the draft: a state for a required field, the type for the others
    let mut place = 0;
    let mut draft_fields = Vec::new();
    let mut first_values = Vec::new();
    let mut finished = Vec::new();
    let mut default_bounds = Vec::new();
    for part in parts {
        let ident = &part.ident;
        let ty = &part.ty;
        if part.required {
            let state = &states[place];
            let marker = &markers[place];
            draft_fields.push(quote!(#ident: #state));
            first_values.push(quote!(#ident: #marker));
            place += 1;
        } else {
            draft_fields.push(quote!(#ident: #ty));
            first_values.push(quote_spanned!(ty.span()=> #ident: <#ty as ::core::default::Default>::default()));
            if !own_params.is_empty() {
                default_bounds.push(quote_spanned!(ty.span()=> #ty: ::core::default::Default));
            }
        }
        if part.required {
            let has = format_ident!("__{}_has_{}", lower, part.ident);
            finished.push(quote!(#ident: #has::__value(&draft.#ident)));
        } else {
            finished.push(quote!(#ident: ::core::clone::Clone::clone(&draft.#ident)));
        }
    }
    // the struct's type parameters stand in the draft even while the
    // field that names them is still a marker
    let own_types = input.generics.type_params().map(|ty| &ty.ident).collect::<Vec<_>>();
    let keeps = quote!(__types: ::core::marker::PhantomData<fn() -> (#(#own_types,)*)>);
    let kept = quote!(__types: ::core::marker::PhantomData);
    let moved = parts.iter().map(|part| {
        let ident = &part.ident;
        quote!(#ident: draft.#ident)
    });

    // one method for each field
    let mut methods = Vec::new();
    let mut place = 0;
    for part in parts {
        let ident = &part.ident;
        let ty = &part.ty;
        let docs = &part.docs;
        let (parameter, value) = if part.into {
            (quote!(impl ::core::convert::Into<#ty>), quote!(::core::convert::Into::into(#ident)))
        } else {
            (quote!(#ty), quote!(#ident))
        };
        if part.required {
            // the method gives the field its value: the state becomes the type
            let after = states.iter().enumerate().map(|(index, state)| if index == place { quote!(#ty) } else { quote!(#state) });
            let rest = parts.iter().filter(|other| other.ident != part.ident).map(|other| {
                let other = &other.ident;
                quote!(#other: self.#other)
            });
            let docs = if part.method { quote!(#docs) } else { quote!(#[doc(hidden)]) };
            // the short form when the value is the parameter itself
            let assigned = if part.into { quote!(#ident: #value) } else { quote!(#ident) };
            methods.push(quote! {
                #docs
                #[must_use]
                #[inline]
                #vis fn #ident(self, #ident: #parameter) -> #draft<#(#own_args,)* #(#after),*> {
                    #draft { #assigned, #(#rest,)* #kept }
                }
            });
            place += 1;
        } else if part.method {
            methods.push(quote! {
                #docs
                #[must_use]
                #[inline]
                #vis fn #ident(mut self, #ident: #parameter) -> Self {
                    self.#ident = #value;
                    self
                }
            });
        }
    }

    let doc = format!(
        " Starts a [`{name}`]. Give each required field its value with the method of its name; the result is then a view."
    );
    let draft_doc = format!(" A [`{name}`] that is not complete yet: see the function that makes it.");
    Ok(quote! {
        #(
            #[doc(hidden)]
            #[allow(non_camel_case_types)]
            #[derive(::core::clone::Clone, ::core::marker::Copy)]
            #vis struct #markers;
        )*

        #[doc = #draft_doc]
        #[doc(hidden)]
        #[allow(non_camel_case_types)]
        #[derive(::core::clone::Clone)]
        #vis struct #draft<#(#own_params,)* #(#states),*> where #(#own_where,)* {
            #(#draft_fields,)*
            #keeps,
        }

        #[doc = #doc]
        #[must_use]
        #[inline]
        #[track_caller]
        #[allow(clippy::multiple_bound_locations)]
        #vis fn #function<#(#own_params),*>() -> #draft<#(#own_args,)* #(#markers),*>
        where #(#own_where,)* #(#default_bounds,)*
        {
            #draft { #(#first_values,)* #kept }
        }

        #[automatically_derived]
        impl<#(#own_params,)* #(#states),*> #draft<#(#own_args,)* #(#states),*> where #(#own_where,)* {
            #(#methods)*
        }

        #[automatically_derived]
        impl<#(#own_params),*> ::core::convert::From<#draft<#(#own_args,)* #(#needed_types),*>> for #name<#(#own_args),*>
        where #(#own_where,)*
        {
            #[inline]
            fn from(draft: #draft<#(#own_args,)* #(#needed_types),*>) -> Self {
                #name { #(#moved),* }
            }
        }

        #(
            #[doc(hidden)]
            #[allow(non_camel_case_types)]
            #[diagnostic::on_unimplemented(message = #message, label = #label, note = #note)]
            #vis trait #has<__Value> {
                fn __value(&self) -> __Value;
            }

            #[automatically_derived]
            impl<__Value: ::core::clone::Clone> #has<__Value> for __Value {
                #[inline]
                fn __value(&self) -> __Value {
                    ::core::clone::Clone::clone(self)
                }
            }
        )*

        // with every required field given, the draft is the view; a
        // field that is not set fails its own trait, which names it
        #[automatically_derived]
        impl<#(#own_params,)* #(#states),*> ::bunny_ui::view::View for #draft<#(#own_args,)* #(#states),*>
        where
            #name<#(#own_args),*>: ::bunny_ui::view::View,
            #(#states: #has<#needed_types> + ::core::clone::Clone + 'static,)*
            #(#own_where,)*
        {
            ::bunny_ui::__draft_view!(#name<#(#own_args),*>, draft => #name { #(#finished),* });
        }
    })
}

/// `#[component] fn badge(label: String) -> impl View { … }` becomes a
/// struct `Badge { label }`, an `impl View for Badge` whose body is the
/// function's body, and what the derive writes for that struct.
fn expand_function(arguments: Tokens, function: &ItemFn) -> Result<Tokens, Error> {
    let signature = &function.sig;
    if let Some(token) = &signature.asyncness {
        return Err(Error::new(token.span(), "a component's body runs inside a frame: it cannot be `async`"));
    }
    if let Some(token) = &signature.constness {
        return Err(Error::new(token.span(), "a component cannot be `const`: its body makes a view at run time"));
    }
    if let Some(token) = &signature.unsafety {
        return Err(Error::new(token.span(), "a component cannot be `unsafe`"));
    }
    if let Some(variadic) = &signature.variadic {
        return Err(Error::new(variadic.span(), "a component takes named parameters only"));
    }

    // the trait is the one the function names: `-> impl View`
    let view = match &signature.output {
        ReturnType::Type(_, ty) => match &**ty {
            Type::ImplTrait(opaque) => opaque.bounds.iter().find_map(|bound| match bound {
                TypeParamBound::Trait(bound) => Some(&bound.path),
                _ => None,
            }),
            _ => None,
        },
        ReturnType::Default => None,
    };
    let Some(view) = view else {
        return Err(Error::new(
            signature.output.span().resolved_at(signature.ident.span()),
            "a component returns one view: write `-> impl View`",
        ));
    };

    let mut name = format_ident!("{}", camel_case(&signature.ident.to_string()), span = signature.ident.span());
    if !arguments.is_empty() {
        let parser = syn::meta::parser(|meta| {
            if meta.path.is_ident("name") {
                name = meta.value()?.parse()?;
                Ok(())
            } else {
                Err(meta.error("the function takes `name = TypeName`"))
            }
        });
        syn::parse::Parser::parse2(parser, arguments)?;
    }

    let mut errors: Option<Error> = None;
    let mut fields = Vec::new();
    let mut described = Vec::new();
    let mut bindings = Vec::new();
    for input in &signature.inputs {
        let typed = match input {
            FnArg::Typed(typed) => typed,
            FnArg::Receiver(receiver) => {
                push(&mut errors, Error::new(receiver.span(), "a component is a free function: it has no `self`"));
                continue;
            }
        };
        let Pat::Ident(pattern) = &*typed.pat else {
            push(
                &mut errors,
                Error::new(typed.pat.span(), "a parameter becomes a field: give it a plain name, such as `label: String`"),
            );
            continue;
        };
        if let Some(why) = field_type(&typed.ty) {
            push(&mut errors, Error::new(typed.ty.span(), why));
            continue;
        }
        let ident = &pattern.ident;
        let ty = &typed.ty;
        let attributes = &typed.attrs;
        fields.push(quote!(#ident: #ty));
        described.push(quote!(#(#attributes)* #ident: #ty));
        let mutability = &pattern.mutability;
        bindings.push(quote!(#mutability #ident));
    }
    if let Some(errors) = errors {
        return Err(errors);
    }

    let vis = &function.vis;
    let init = &signature.ident;
    let (impl_generics, type_generics, where_clause) = signature.generics.split_for_impl();
    let generics = &signature.generics;
    let docs = function.attrs.iter().filter(|attribute| attribute.path().is_ident("doc")).collect::<Vec<_>>();
    let others = function.attrs.iter().filter(|attribute| !attribute.path().is_ident("doc")).collect::<Vec<_>>();

    // what the derive reads: the struct with the attributes of its fields
    let described: DeriveInput = syn::parse_quote! {
        #[component(init = #init)]
        #vis struct #name #generics #where_clause { #(#described),* }
    };
    let written = expand(&described)?;

    let block = &function.block;
    let unpack = if bindings.is_empty() { quote!() } else { quote!(let #name { #(#bindings),* } = self;) };
    Ok(quote! {
        #(#docs)*
        #[derive(::core::clone::Clone)]
        #vis struct #name #generics #where_clause { #(#fields),* }

        #[automatically_derived]
        impl #impl_generics #view for #name #type_generics #where_clause {
            #(#others)*
            fn body(self) -> impl #view {
                #unpack
                #block
            }
        }

        #written
    })
}

/// Why this type cannot be the type of a field, if it cannot.
fn field_type(ty: &Type) -> Option<&'static str> {
    match ty {
        Type::ImplTrait(_) => Some(
            "a parameter becomes a field, and a field has a named type: \
             make the function generic (`fn card<C: View>(content: C)`) in place of `impl Trait`",
        ),
        Type::Reference(reference) if reference.lifetime.as_ref().is_none_or(|lifetime| lifetime.ident != "static") => {
            Some("a parameter becomes a field the view keeps: use an owned type, such as `String` in place of `&str`")
        }
        Type::Paren(inner) => field_type(&inner.elem),
        Type::Group(inner) => field_type(&inner.elem),
        _ => None,
    }
}

fn push(errors: &mut Option<Error>, error: Error) {
    match errors {
        Some(all) => all.combine(error),
        None => *errors = Some(error),
    }
}

/// Reads `#[component(init = …)]` on the struct.
fn struct_options(attributes: &[Attribute], name: &Ident) -> Result<Init, Error> {
    let mut init = Init::Named(format_ident!("{}", snake_case(&name.to_string()), span = Span::call_site()));
    for attribute in attributes.iter().filter(|attribute| attribute.path().is_ident("component")) {
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("init") {
                let value = meta.value()?;
                if value.peek(LitBool) {
                    let on: LitBool = value.parse()?;
                    if on.value {
                        return Err(Error::new(on.span(), "`init = true` is the default: remove it, or give the function a name"));
                    }
                    init = Init::None;
                } else {
                    init = Init::Named(value.parse()?);
                }
                Ok(())
            } else {
                Err(meta.error("the struct takes `init = name` or `init = false`"))
            }
        })?;
    }
    Ok(init)
}

/// Reads `#[required]` and `#[component(…)]` on a field.
fn field_options(attributes: &[Attribute]) -> Result<FieldOptions, Error> {
    let mut options = FieldOptions::default();
    for attribute in attributes {
        if attribute.path().is_ident("required") {
            attribute.meta.require_path_only()?;
            options.required = true;
        } else if attribute.path().is_ident("component") {
            attribute.parse_nested_meta(|meta| {
                if meta.path.is_ident("required") {
                    options.required = true;
                } else if meta.path.is_ident("into") {
                    options.into = true;
                } else if meta.path.is_ident("skip") {
                    options.skip = true;
                } else {
                    return Err(meta.error("a field takes `required`, `into` or `skip`"));
                }
                Ok(())
            })?;
        }
    }
    Ok(options)
}

/// Why a field of this name gets no method, if it gets none.
fn reserved(name: &str) -> Option<String> {
    if modifiers::MODIFIERS.binary_search(&name).is_ok() {
        return Some(format!(
            "`{name}` is the name of a view modifier. A method with this name would hide the modifier. \
             Give the field a different name, or add `#[component(skip)]` to make no method for it."
        ));
    }
    if matches!(name, "body" | "clone") {
        return Some(format!(
            "`{name}` is a method every component has. A method with this name would hide it. \
             Give the field a different name, or add `#[component(skip)]` to make no method for it."
        ));
    }
    None
}

/// `SearchField` → `search_field`, `HTTPBadge` → `http_badge`, `OneOf3` →
/// `one_of3`: a new word starts at an upper-case letter that follows a
/// lower-case letter or a digit, and at the last upper-case letter of a
/// run that a lower-case letter follows.
fn snake_case(name: &str) -> String {
    let letters = name.chars().collect::<Vec<_>>();
    let mut out = String::with_capacity(name.len() + 4);
    for (index, &letter) in letters.iter().enumerate() {
        if letter.is_uppercase() && index > 0 {
            let before = letters[index - 1];
            let after = letters.get(index + 1).copied();
            let starts_word = before.is_lowercase()
                || before.is_ascii_digit()
                || (before.is_uppercase() && after.is_some_and(char::is_lowercase));
            if starts_word && !out.ends_with('_') {
                out.push('_');
            }
        }
        out.extend(letter.to_lowercase());
    }
    out
}

/// `badge` → `Badge`, `search_field` → `SearchField`, `row_2up` → `Row2up`.
fn camel_case(name: &str) -> String {
    let name = name.strip_prefix("r#").unwrap_or(name);
    let mut out = String::with_capacity(name.len());
    for word in name.split('_').filter(|word| !word.is_empty()) {
        let mut letters = word.chars();
        if let Some(first) = letters.next() {
            out.extend(first.to_uppercase());
            out.push_str(letters.as_str());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{camel_case, modifiers::MODIFIERS, reserved, snake_case};

    #[test]
    fn a_function_name_becomes_a_type_name() {
        assert_eq!(camel_case("badge"), "Badge");
        assert_eq!(camel_case("search_field"), "SearchField");
        assert_eq!(camel_case("row_2up"), "Row2up");
        assert_eq!(camel_case("_private_row"), "PrivateRow");
    }

    #[test]
    fn a_type_name_becomes_a_function_name() {
        assert_eq!(snake_case("Counter"), "counter");
        assert_eq!(snake_case("SearchField"), "search_field");
        assert_eq!(snake_case("HTTPBadge"), "http_badge");
        assert_eq!(snake_case("OneOf3"), "one_of3");
        assert_eq!(snake_case("Row2Up"), "row2_up");
        assert_eq!(snake_case("URL"), "url");
        assert_eq!(snake_case("My_Odd"), "my_odd");
    }

    #[test]
    fn the_modifier_names_are_sorted_for_the_search() {
        assert!(MODIFIERS.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn a_modifier_name_is_refused_and_a_plain_name_is_not() {
        assert!(reserved("padding").is_some());
        assert!(reserved("body").is_some());
        assert!(reserved("label").is_none());
        assert!(reserved("count").is_none());
    }

    /// The list is a copy of the core's `ViewExt`. In the workspace the
    /// core is next to this crate, and the two must agree; a published
    /// copy of this crate has no core next to it and skips the check.
    #[test]
    fn modifier_names_match_the_core() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../bunny_ui/src/ext.rs");
        let Ok(source) = std::fs::read_to_string(path) else {
            return;
        };
        let start = source.find("pub trait ViewExt").expect("the core declares `ViewExt`");
        let body = &source[start..];
        let end = body.find("\n}\n").expect("the trait ends");
        let mut names = body[..end]
            .lines()
            .filter_map(|line| line.strip_prefix("    fn "))
            .filter_map(|rest| rest.split(['(', '<']).next())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        names.sort();
        names.dedup();
        assert_eq!(
            names, MODIFIERS,
            "`ViewExt` changed: write its method names again in `src/modifiers.rs`"
        );
    }
}
