//! `#[observable]`: a view model written as an ordinary struct with ordinary
//! methods.
//!
//! On the struct, the macro keeps the fields in a data struct and writes a
//! `Copy` handle with the name of the model. Each field of the handle is a
//! `State` of the field's type, so a view reads and writes it as it does
//! any state, and gives it to a function that takes a `State`.
//!
//! On the `impl`, the macro keeps the methods on the data struct and
//! writes one method on the handle for each. The method on the handle
//! lends the fields that the body names to that body, and tells the
//! readers of the fields that the body can write. A reader of one field
//! does not run when a different field changes.

use std::collections::BTreeSet;

use proc_macro2::{Delimiter, Group, Span, TokenStream as Tokens, TokenTree};
use quote::{format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    BinOp, Error, Expr, ExprField, ExprMacro, FnArg, Ident, ImplItem, ImplItemFn, ItemImpl, ItemStruct, Member, Pat,
    ReturnType, Token, Type, UnOp,
};

/// The name of the data struct of a model.
fn data_name(model: &Ident) -> Ident {
    format_ident!("{}Data", model)
}

/// The number that stands for the name of a field in `Named`. The struct
/// and the `impl` are two calls of the macro: each makes the number from
/// the name, so the `impl` can say the type of a field that it only knows
/// by name.
fn name_number(field: &Ident) -> u64 {
    let mut number: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in field.unraw().to_string().bytes() {
        number ^= u64::from(byte);
        number = number.wrapping_mul(0x0000_0100_0000_01b3);
    }
    number
}

/// The hidden method of the handle that lends one field to read it.
fn with_name(field: &Ident) -> Ident {
    format_ident!("__with_{}", field.unraw())
}

/// The hidden method of the handle that lends one field to change it.
fn update_name(field: &Ident) -> Ident {
    format_ident!("__update_{}", field.unraw())
}

/// `#[observable]` on a struct.
pub(crate) fn expand_struct(item: &ItemStruct) -> Result<Tokens, Error> {
    let syn::Fields::Named(fields) = &item.fields else {
        return Err(Error::new(item.span(), "#[observable] needs a struct with named fields"));
    };
    let model = &item.ident;
    let data = data_name(model);
    let visibility = &item.vis;
    let attributes = &item.attrs;
    let generics = &item.generics;
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();
    let kept = kept_clause(generics, &quote!(#data #type_generics));
    let default = derived(item).contains("Default").then(|| {
        let mut clause = kept.clone();
        clause.predicates.push(syn::parse_quote!(#data #type_generics: ::core::default::Default));
        quote! {
            impl #impl_generics ::core::default::Default for #model #type_generics #clause {
                #[track_caller]
                fn default() -> Self {
                    Self::__keep(<#data #type_generics as ::core::default::Default>::default())
                }
            }
        }
    });
    // The data struct has the fields as they are written, without the
    // attribute that only this macro reads.
    let mut kept_fields = fields.clone();
    for field in &mut kept_fields.named {
        field.attrs.retain(|attribute| !attribute.path().is_ident("nested"));
    }
    let mut types = Tokens::new();
    let mut handles = Tokens::new();
    let mut made = Tokens::new();
    let mut lent = Tokens::new();
    let mut settled = Tokens::new();
    let mut read = Tokens::new();
    let mut lenders = Tokens::new();
    for field in &fields.named {
        let name = field.ident.as_ref().expect("a named field");
        let ty = &field.ty;
        let field_visibility = &field.vis;
        let docs = field.attrs.iter().filter(|attribute| attribute.path().is_ident("doc"));
        let number = name_number(name);
        let with = with_name(name);
        let update = update_name(name);
        types.extend(quote_spanned! { field.span() =>
            impl #impl_generics ::bunny_ui::model::Named<#number> for #data #type_generics #where_clause {
                type Value = #ty;
            }
        });
        if field.attrs.iter().any(|attribute| attribute.path().is_ident("nested")) {
            // A model in a model: the field is a handle already. The
            // handle of this model has a copy of it, so a view reaches
            // the fields of the inner model with no step between.
            handles.extend(quote_spanned! { field.span() =>
                #(#docs)*
                #field_visibility #name: #ty,
            });
            made.extend(quote!(#name: data.#name,));
            lent.extend(quote!(#name: self.#name,));
            lenders.extend(quote_spanned! { field.span() =>
                #[doc(hidden)]
                #visibility fn #with<__R>(self, f: impl ::core::ops::FnOnce(&#ty) -> __R) -> __R {
                    f(&self.#name)
                }

                #[doc(hidden)]
                #visibility fn #update<__R>(self, _wrote: bool, f: impl ::core::ops::FnOnce(&mut #ty) -> __R) -> __R {
                    let mut copy = self.#name;
                    f(&mut copy)
                }
            });
            continue;
        }
        handles.extend(quote_spanned! { field.span() =>
            #(#docs)*
            #field_visibility #name: ::bunny_ui::model::State<#ty>,
        });
        made.extend(quote_spanned! { field.span() =>
            #name: ::bunny_ui::model::State::new(data.#name),
        });
        lent.extend(quote!(#name: self.#name.lend(),));
        settled.extend(quote!(self.#name.settle(data.#name, wrote);));
        read.extend(quote!(self.#name.with(|_| ());));
        lenders.extend(quote_spanned! { field.span() =>
            #[doc(hidden)]
            #visibility fn #with<__R>(self, f: impl ::core::ops::FnOnce(&#ty) -> __R) -> __R {
                self.#name.with(f)
            }

            #[doc(hidden)]
            #visibility fn #update<__R>(self, wrote: bool, f: impl ::core::ops::FnOnce(&mut #ty) -> __R) -> __R {
                self.#name.update_if(|value| (wrote, f(value)))
            }
        });
    }
    Ok(quote! {
        // The handle lends the fields to the methods, so in an application
        // nothing reads the data struct itself. A test does.
        #[allow(dead_code)]
        #(#attributes)*
        #visibility struct #data #generics #where_clause #kept_fields

        #types

        // A handle of a field that no view reads is not a defect.
        #[allow(dead_code)]
        #visibility struct #model #generics #where_clause {
            #handles
        }

        impl #impl_generics ::core::clone::Clone for #model #type_generics #where_clause {
            fn clone(&self) -> Self {
                *self
            }
        }

        impl #impl_generics ::core::marker::Copy for #model #type_generics #where_clause {}

        // The hidden functions are as visible as the model is: the `impl`
        // of the model, in any module that names it, calls them.
        #[allow(dead_code, clippy::used_underscore_items)]
        impl #impl_generics #model #type_generics #kept {
            /// Keeps `data` as a model: each field becomes a state.
            #[doc(hidden)]
            #[track_caller]
            #visibility fn __keep(data: #data #type_generics) -> Self {
                Self { #made }
            }

            /// Takes each field out of its state, as the data struct.
            #[doc(hidden)]
            #visibility fn __lend(self) -> #data #type_generics {
                #data { #lent }
            }

            /// Gives back the fields that `__lend` took.
            #[doc(hidden)]
            #visibility fn __settle(self, data: #data #type_generics, wrote: bool) {
                let _ = (&data, wrote);
                #settled
            }

            /// Makes the caller a reader of each field.
            #[doc(hidden)]
            #visibility fn __read(self) {
                #read
            }

            #lenders
        }

        #default
    })
}

/// The `where` clause of the handle's own `impl`: the clause of the model,
/// and the data kept by the framework.
fn kept_clause(generics: &syn::Generics, data: &Tokens) -> syn::WhereClause {
    let mut clause = generics
        .where_clause
        .clone()
        .unwrap_or_else(|| syn::WhereClause { where_token: Default::default(), predicates: Punctuated::new() });
    clause.predicates.push(syn::parse_quote!(#data: 'static));
    clause
}

/// The names in the `derive` attributes of the struct.
fn derived(item: &ItemStruct) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for attribute in &item.attrs {
        if attribute.path().is_ident("derive") {
            let _ = attribute.parse_nested_meta(|meta| {
                if let Some(name) = meta.path.segments.last() {
                    names.insert(name.ident.to_string());
                }
                Ok(())
            });
        }
    }
    names
}

/// `#[observable]` on an `impl`.
pub(crate) fn expand_impl(item: &ItemImpl) -> Result<Tokens, Error> {
    if let Some((_, path, _)) = &item.trait_ {
        return Err(Error::new(path.span(), "#[observable] goes on the model's own `impl`, not on a trait's"));
    }
    let needs_name = || Error::new(item.self_ty.span(), "#[observable] needs `impl` of a model by its name");
    let Type::Path(target) = &*item.self_ty else {
        return Err(needs_name());
    };
    if target.qself.is_some() {
        return Err(needs_name());
    }
    // The data struct has the generics of the model: `Portal<T>` keeps a
    // `PortalData<T>`.
    let mut data = target.clone();
    let last = data.path.segments.last_mut().ok_or_else(needs_name)?;
    last.ident = data_name(&last.ident);
    let data = quote!(#data);
    let model = &item.self_ty;
    let attributes = &item.attrs;
    let (impl_generics, _, where_clause) = item.generics.split_for_impl();
    let kept = kept_clause(&item.generics, &data);
    let mut inside = Tokens::new();
    let mut outside = Tokens::new();
    for inner in &item.items {
        match inner {
            ImplItem::Fn(method) if has_the_handle(method)? => outside.extend(quote!(#method)),
            ImplItem::Fn(method) => {
                inside.extend(quote!(#method));
                outside.extend(forward(method, &data, &item.generics)?);
            }
            other => inside.extend(quote!(#other)),
        }
    }
    Ok(quote! {
        // The handle runs the body of a method on the fields that it
        // lends, so in an application nothing calls these. A test does.
        #[allow(dead_code)]
        #(#attributes)*
        impl #impl_generics #data #where_clause {
            #inside
        }

        #[allow(dead_code, clippy::used_underscore_items)]
        impl #impl_generics #model #kept {
            #outside
        }
    })
}

/// Is `self` in this method the handle of the model, not its data? A
/// method that takes `self` by value has the handle: it can move it into a
/// closure or keep it across an `await`, and it reads and writes the model
/// as a view does. An `async` method cannot borrow the data, so it must be
/// one of these.
fn has_the_handle(method: &ImplItemFn) -> Result<bool, Error> {
    let by_value = match method.sig.inputs.first() {
        Some(FnArg::Receiver(receiver)) => Some(receiver.reference.is_none()),
        _ => None,
    };
    if method.sig.asyncness.is_some() {
        return match by_value {
            Some(false) => Err(Error::new(
                method.sig.span(),
                "an `async` method of a #[observable] takes `self`: it has the handle of the model, and it reads and writes the fields as a view does",
            )),
            _ => Ok(true),
        };
    }
    Ok(by_value == Some(true))
}

/// The method on the handle that runs one method of the model.
fn forward(method: &ImplItemFn, data: &Tokens, model_generics: &syn::Generics) -> Result<Tokens, Error> {
    let signature = &method.sig;
    let name = &signature.ident;
    let visibility = &method.vis;
    let output = &signature.output;
    let (generics, _, where_clause) = signature.generics.split_for_impl();
    let docs = method.attrs.iter().filter(|attribute| attribute.path().is_ident("doc"));
    let mut parameters = Vec::new();
    let mut arguments = Vec::new();
    let mut receiver = None;
    let mut opaque = false;
    for input in &signature.inputs {
        match input {
            FnArg::Receiver(own) => receiver = Some(own),
            FnArg::Typed(typed) => {
                let Pat::Ident(pattern) = &*typed.pat else {
                    return Err(Error::new(typed.pat.span(), "a parameter of a #[observable] method needs a plain name"));
                };
                let argument = &pattern.ident;
                let ty = &typed.ty;
                opaque |= names(quote!(#ty), "impl");
                parameters.push(quote!(#argument: #ty));
                arguments.push(quote!(#argument));
            }
        }
    }
    // The types of a generic method go to the call by name. A method with
    // an `impl Trait` parameter cannot take them that way; the arguments
    // say them.
    let chosen: Vec<_> = signature
        .generics
        .params
        .iter()
        .filter_map(|parameter| match parameter {
            syn::GenericParam::Type(parameter) => Some(&parameter.ident),
            syn::GenericParam::Const(parameter) => Some(&parameter.ident),
            syn::GenericParam::Lifetime(_) => None,
        })
        .collect();
    let chosen = (!opaque && !chosen.is_empty()).then(|| quote!(::<#(#chosen),*>));
    let Some(receiver) = receiver else {
        // A function with no `self`: one that returns `Self` makes a model.
        let makes = matches!(output, ReturnType::Type(_, ty) if is_self(ty));
        return Ok(if makes {
            quote! {
                #(#docs)*
                #[track_caller]
                #visibility fn #name #generics (#(#parameters),*) -> Self #where_clause {
                    Self::__keep(<#data>::#name #chosen (#(#arguments),*))
                }
            }
        } else {
            quote! {
                #(#docs)*
                #visibility fn #name #generics (#(#parameters),*) #output #where_clause {
                    <#data>::#name #chosen (#(#arguments),*)
                }
            }
        });
    };
    let changes = receiver.mutability.is_some();
    let mut uses = Uses::default();
    uses.visit_block(&method.block);
    let block = &method.block;
    // The body runs on the fields it names when the macro can follow it
    // and it does not name the type of the model. In any other case the
    // handle lends each field, and the method of the data struct runs.
    let followed =
        !uses.every_read && !uses.every_write && !names(quote!(#signature #block), "Self") && !defines(quote!(#block));
    let body = if followed {
        borrow(method, data, model_generics, &uses, changes, chosen.as_ref(), &arguments)
    } else if changes {
        quote! {
            let mut data = self.__lend();
            let result = data.#name #chosen (#(#arguments),*);
            self.__settle(data, true);
            result
        }
    } else {
        quote! {
            self.__read();
            let data = self.__lend();
            let result = data.#name #chosen (#(#arguments),*);
            self.__settle(data, false);
            result
        }
    };
    Ok(quote! {
        #(#docs)*
        #visibility fn #name #generics (self, #(#parameters),*) #output #where_clause {
            #body
        }
    })
}

/// The body of a handle's method that lends only the fields that the
/// method names. The fields go to a small struct of references, and the
/// method runs on that struct with `self.count` read as the field behind
/// the reference.
fn borrow(
    method: &ImplItemFn,
    data: &Tokens,
    model_generics: &syn::Generics,
    uses: &Uses,
    changes: bool,
    chosen: Option<&Tokens>,
    arguments: &[Tokens],
) -> Tokens {
    let name = &method.sig.ident;
    let signature = &method.sig;
    let kept_attributes = method.attrs.iter().filter(|attribute| !attribute.path().is_ident("doc"));
    let fields: Vec<&Ident> = uses.reads.iter().chain(uses.writes.difference(&uses.reads)).collect();
    let mut lent_generics = model_generics.clone();
    lent_generics.params.insert(0, syn::parse_quote!('__lent));
    let (lent_impl, lent_type, lent_where) = lent_generics.split_for_impl();
    let reference = if changes { quote!(&'__lent mut) } else { quote!(&'__lent) };
    let declared = fields.iter().map(|field| {
        let number = name_number(field);
        quote_spanned!(field.span() => #field: #reference <#data as ::bunny_ui::model::Named<#number>>::Value)
    });
    let locals: Vec<Ident> = fields.iter().map(|field| format_ident!("__lent_{}", field.unraw())).collect();
    let given = fields.iter().zip(&locals).map(|(field, local)| quote!(#field: #local));
    let wanted: BTreeSet<String> = fields.iter().map(|field| field.to_string()).collect();
    let original = &method.block;
    let block = through_references(quote!(#original), &wanted);
    // The type of a lent field does not say the parameters of the model,
    // so the struct takes them by name.
    let named: Vec<_> = model_generics
        .params
        .iter()
        .filter_map(|parameter| match parameter {
            syn::GenericParam::Type(parameter) => Some(&parameter.ident),
            syn::GenericParam::Const(parameter) => Some(&parameter.ident),
            syn::GenericParam::Lifetime(_) => None,
        })
        .collect();
    let named = (!named.is_empty()).then(|| quote!(::<#(#named),*>));
    let mut call = quote! {
        __Lent #named { #(#given,)* __model: ::core::marker::PhantomData }.#name #chosen (#(#arguments),*)
    };
    for (field, local) in fields.iter().zip(&locals).rev() {
        call = if changes {
            let update = Ident::new(&update_name(field).to_string(), field.span());
            let wrote = uses.writes.contains(*field);
            quote!(self.#update(#wrote, |#local| #call))
        } else {
            let with = Ident::new(&with_name(field).to_string(), field.span());
            quote!(self.#with(|#local| #call))
        };
    }
    quote! {
        struct __Lent #lent_generics #lent_where {
            #(#declared,)*
            __model: ::core::marker::PhantomData<(&'__lent (), fn() -> #data)>,
        }

        // `(*self.count)` has parentheses that a call's argument does not
        // need.
        #[allow(unused_parens)]
        impl #lent_impl __Lent #lent_type #lent_where {
            #(#kept_attributes)*
            #signature #block
        }

        #call
    }
}

/// The tokens with each `self.field` of a lent field read through its
/// reference: `(*self.field)`.
fn through_references(tokens: Tokens, fields: &BTreeSet<String>) -> Tokens {
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    let mut out = Vec::with_capacity(trees.len());
    let mut at = 0;
    while at < trees.len() {
        if let (Some(TokenTree::Ident(own)), Some(TokenTree::Punct(dot)), Some(TokenTree::Ident(field))) =
            (trees.get(at), trees.get(at + 1), trees.get(at + 2))
            && own == "self"
            && dot.as_char() == '.'
            && fields.contains(&field.to_string())
        {
            let star = proc_macro2::Punct::new('*', proc_macro2::Spacing::Alone);
            let inner: Tokens =
                [TokenTree::Punct(star), trees[at].clone(), trees[at + 1].clone(), trees[at + 2].clone()]
                    .into_iter()
                    .collect();
            let mut group = Group::new(Delimiter::Parenthesis, inner);
            group.set_span(field.span());
            out.push(TokenTree::Group(group));
            at += 3;
            continue;
        }
        match &trees[at] {
            TokenTree::Group(group) => {
                let mut inner = Group::new(group.delimiter(), through_references(group.stream(), fields));
                inner.set_span(group.span());
                out.push(TokenTree::Group(inner));
            }
            other => out.push(other.clone()),
        }
        at += 1;
    }
    out.into_iter().collect()
}

/// Does the body declare an item with a `self` of its own?
fn defines(tokens: Tokens) -> bool {
    names(tokens.clone(), "fn") || names(tokens, "impl")
}

fn is_self(ty: &Type) -> bool {
    matches!(ty, Type::Path(path) if path.path.is_ident("Self"))
}

/// What the start of a place expression is.
enum Root {
    Field(Ident),
    Whole,
    Other,
}

/// The field of `self` that a place expression starts at.
fn root(expression: &Expr) -> Root {
    match expression {
        Expr::Field(field) => {
            if is_self_path(&field.base) {
                match &field.member {
                    Member::Named(name) => Root::Field(name.clone()),
                    Member::Unnamed(_) => Root::Whole,
                }
            } else {
                root(&field.base)
            }
        }
        Expr::Index(index) => root(&index.expr),
        Expr::Paren(paren) => root(&paren.expr),
        Expr::Group(group) => root(&group.expr),
        Expr::Try(attempt) => root(&attempt.expr),
        Expr::MethodCall(call) => root(&call.receiver),
        Expr::Unary(unary) if matches!(unary.op, UnOp::Deref(_)) => root(&unary.expr),
        other if is_self_path(other) => Root::Whole,
        _ => Root::Other,
    }
}

fn is_self_path(expression: &Expr) -> bool {
    matches!(expression, Expr::Path(path) if path.qself.is_none() && path.path.is_ident("self"))
}

/// The fields of `self` that a method body reads and writes. When the
/// body does something that this reading cannot follow, it counts as every
/// field: more readers run than needed, and none is missed.
#[derive(Default)]
struct Uses {
    reads: BTreeSet<Ident>,
    writes: BTreeSet<Ident>,
    every_read: bool,
    every_write: bool,
}

impl Uses {
    fn write(&mut self, place: &Expr) {
        match root(place) {
            Root::Field(name) => {
                self.writes.insert(name);
            }
            Root::Whole => self.every_write = true,
            Root::Other => {}
        }
    }

    fn every(&mut self) {
        self.every_read = true;
        self.every_write = true;
    }
}

impl<'ast> Visit<'ast> for Uses {
    fn visit_expr(&mut self, expression: &'ast Expr) {
        match expression {
            Expr::Assign(assign) => self.write(&assign.left),
            Expr::Binary(binary) if is_assignment(&binary.op) => self.write(&binary.left),
            Expr::Reference(reference) if reference.mutability.is_some() => self.write(&reference.expr),
            Expr::MethodCall(call) => {
                if is_self_path(&call.receiver) {
                    // A different method of the model: this reading does
                    // not know what it touches.
                    self.every();
                    for argument in &call.args {
                        self.visit_expr(argument);
                    }
                    return;
                }
                // A method of a field can change the field.
                self.write(&call.receiver);
            }
            Expr::Path(_) if is_self_path(expression) => {
                self.every();
                return;
            }
            _ => {}
        }
        visit::visit_expr(self, expression);
    }

    fn visit_expr_field(&mut self, field: &'ast ExprField) {
        if is_self_path(&field.base) {
            match &field.member {
                Member::Named(name) => {
                    self.reads.insert(name.clone());
                }
                Member::Unnamed(_) => self.every(),
            }
            return;
        }
        visit::visit_expr_field(self, field);
    }

    fn visit_expr_macro(&mut self, invocation: &'ast ExprMacro) {
        self.tokens(&invocation.mac.tokens);
    }

    fn visit_stmt_macro(&mut self, invocation: &'ast syn::StmtMacro) {
        self.tokens(&invocation.mac.tokens);
    }
}

impl Uses {
    /// The arguments of a macro call. `format!`, `println!`, `vec!` and
    /// `assert!` take expressions with commas between them; any other
    /// shape that names `self` counts as every field.
    fn tokens(&mut self, tokens: &Tokens) {
        if !names_self(tokens.clone()) {
            return;
        }
        let parser = Punctuated::<Expr, Token![,]>::parse_terminated;
        match syn::parse::Parser::parse2(parser, tokens.clone()) {
            Ok(expressions) => {
                for expression in &expressions {
                    self.visit_expr(expression);
                }
            }
            Err(_) => self.every(),
        }
    }
}

fn names_self(tokens: Tokens) -> bool {
    names(tokens, "self")
}

/// Is the word `word` in these tokens, at any depth?
fn names(tokens: Tokens, word: &str) -> bool {
    tokens.into_iter().any(|token| match token {
        TokenTree::Ident(name) => name == word,
        TokenTree::Group(group) => names(group.stream(), word),
        _ => false,
    })
}

fn is_assignment(operator: &BinOp) -> bool {
    matches!(
        operator,
        BinOp::AddAssign(_)
            | BinOp::SubAssign(_)
            | BinOp::MulAssign(_)
            | BinOp::DivAssign(_)
            | BinOp::RemAssign(_)
            | BinOp::BitXorAssign(_)
            | BinOp::BitAndAssign(_)
            | BinOp::BitOrAssign(_)
            | BinOp::ShlAssign(_)
            | BinOp::ShrAssign(_)
    )
}

/// `#[observable]` on a struct or on an `impl`.
pub(crate) fn expand(item: Tokens) -> Result<Tokens, Error> {
    if let Ok(structure) = syn::parse2::<ItemStruct>(item.clone()) {
        return expand_struct(&structure);
    }
    match syn::parse2::<ItemImpl>(item) {
        Ok(implementation) => expand_impl(&implementation),
        Err(_) => Err(Error::new(Span::call_site(), "#[observable] goes on a struct or on its `impl`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fields a method body writes and the fields it reads, as text.
    fn masks(body: &str) -> (String, String) {
        let block: syn::Block = syn::parse_str(body).expect("a block");
        let mut uses = Uses::default();
        uses.visit_block(&block);
        let text = |every: bool, names: &BTreeSet<Ident>| {
            if every {
                return EVERY.to_owned();
            }
            format!("&[{}]", names.iter().map(ToString::to_string).collect::<Vec<_>>().join(","))
        };
        (text(uses.every_write, &uses.writes), text(uses.every_read, &uses.reads))
    }

    const EVERY: &str = "every";

    #[test]
    fn an_assignment_writes_the_field_it_starts_at() {
        let (writes, reads) =
            masks("{ self.count = n; self.items[0].name = x; self.total += self.count; }");
        assert_eq!(writes, "&[count,items,total]");
        assert_eq!(reads, "&[count,items,total]");
    }

    #[test]
    fn a_read_writes_nothing() {
        let (writes, reads) =
            masks("{ let big = self.count > 3; format!(\"{}: {}\", self.label, big) }");
        assert_eq!(writes, "&[]");
        assert_eq!(reads, "&[count,label]");
    }

    #[test]
    fn a_method_of_a_field_and_a_mutable_borrow_count_as_writes() {
        let (writes, _) = masks("{ self.items.push(1); fill(&mut self.label); }");
        assert_eq!(writes, "&[items,label]");
    }

    #[test]
    fn what_the_reading_cannot_follow_counts_as_every_field() {
        assert_eq!(masks("{ self.reset(); }"), (EVERY.to_owned(), EVERY.to_owned()));
        assert_eq!(masks("{ helper(self); }"), (EVERY.to_owned(), EVERY.to_owned()));
        assert_eq!(masks("{ *self = Self::default(); }"), (EVERY.to_owned(), EVERY.to_owned()));
        assert_eq!(masks("{ odd!(self => count); }"), (EVERY.to_owned(), EVERY.to_owned()));
    }

    #[test]
    fn a_closure_and_a_branch_are_read_through() {
        let (writes, _) =
            masks("{ if on { self.a = 1 } else { items.iter().for_each(|i| self.b += i) } }");
        assert_eq!(writes, "&[a,b]");
    }

    #[test]
    fn a_method_that_takes_self_by_value_has_the_handle() {
        let has = |text: &str| has_the_handle(&syn::parse_str(text).expect("a method"));
        assert!(has("fn load(self) {}").expect("fine"));
        assert!(has("async fn load(self) {}").expect("fine"));
        assert!(!has("fn load(&mut self) {}").expect("fine"));
        assert!(!has("fn new() -> Self { todo!() }").expect("fine"));
        assert!(has("async fn load(&self) {}").is_err());
    }

    #[test]
    fn a_lent_field_is_read_through_its_reference() {
        let fields: BTreeSet<String> = ["count".to_owned(), "items".to_owned()].into();
        let text = |body: &str| {
            through_references(body.parse().expect("tokens"), &fields).to_string().replace(' ', "")
        };
        assert_eq!(text("{ self.count += 1; }"), "{(*self.count)+=1;}");
        assert_eq!(text("{ self.items.push(self.count) }"), "{(*self.items).push((*self.count))}");
        assert_eq!(text("{ format!(\"{}\", self.count) }"), "{format!(\"{}\",(*self.count))}");
        assert_eq!(text("{ other.count; self.label }"), "{other.count;self.label}");
    }
}
