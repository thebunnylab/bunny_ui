//! `#[observable]`: a view model written as an ordinary struct with ordinary
//! methods.
//!
//! On the struct, the macro keeps the fields in a data struct and writes a
//! `Copy` handle with the name of the model, with one field handle for
//! each field. On the `impl`, it keeps the
//! methods on the data struct and writes one method on the handle for
//! each. The method on the handle says which fields the method reads or
//! writes, so a reader of one field does not run when a different field
//! changes.

use std::collections::BTreeSet;

use proc_macro2::{Span, TokenStream as Tokens, TokenTree};
use quote::{format_ident, quote, quote_spanned};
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

/// The constant that holds the place of a field.
fn place_name(field: &Ident) -> Ident {
    format_ident!("__FIELD_{}", field)
}

/// `#[observable]` on a struct.
pub(crate) fn expand_struct(item: &ItemStruct) -> Result<Tokens, Error> {
    let syn::Fields::Named(fields) = &item.fields else {
        return Err(Error::new(item.span(), "#[observable] needs a struct with named fields"));
    };
    if !item.generics.params.is_empty() {
        return Err(Error::new(item.generics.span(), "#[observable] does not take a generic struct"));
    }
    if fields.named.len() > 63 {
        return Err(Error::new(fields.span(), "#[observable] takes a struct of 63 fields or fewer"));
    }
    let model = &item.ident;
    let data = data_name(model);
    let visibility = &item.vis;
    let attributes = &item.attrs;
    let derives = derived(item);
    let clone = (!derives.contains("Clone")).then(|| quote!(#[derive(Clone)]));
    let default = derives.contains("Default").then(|| {
        quote! {
            impl ::core::default::Default for #model {
                #[track_caller]
                fn default() -> Self {
                    Self::__keep(<#data as ::core::default::Default>::default())
                }
            }
        }
    });
    let count = fields.named.len() as u8;
    let mut places = Tokens::new();
    let mut handles = Tokens::new();
    let mut made = Tokens::new();
    for (place, field) in fields.named.iter().enumerate() {
        let name = field.ident.as_ref().expect("a named field");
        let ty = &field.ty;
        let field_visibility = &field.vis;
        let docs = field.attrs.iter().filter(|attribute| attribute.path().is_ident("doc"));
        let constant = place_name(name);
        let place = place as u8;
        places.extend(quote! {
            #[doc(hidden)]
            pub const #constant: u8 = #place;
        });
        handles.extend(quote_spanned! { field.span() =>
            #(#docs)*
            #field_visibility #name: ::bunny_ui::prelude::Field<#data, #ty>,
        });
        made.extend(quote_spanned! { field.span() =>
            #name: model.field(#place, #count, |data| &data.#name, |data| &mut data.#name),
        });
    }
    Ok(quote! {
        #clone
        #(#attributes)*
        #visibility struct #data #fields

        #[allow(non_upper_case_globals)]
        impl #data {
            #places
            #[doc(hidden)]
            pub const __FIELDS: u8 = #count;
        }

        #visibility struct #model {
            #handles
            #[doc(hidden)]
            __model: ::bunny_ui::prelude::Observable<#data>,
        }

        impl ::core::clone::Clone for #model {
            fn clone(&self) -> Self {
                *self
            }
        }

        impl ::core::marker::Copy for #model {}

        #[allow(dead_code)]
        impl #model {
            #[doc(hidden)]
            #[track_caller]
            pub fn __keep(data: #data) -> Self {
                let model = ::bunny_ui::prelude::Observable::new(data);
                Self {
                    #made
                    __model: model,
                }
            }

            #[doc(hidden)]
            pub fn __model(self) -> ::bunny_ui::prelude::Observable<#data> {
                self.__model
            }
        }

        #default
    })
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
    if !item.generics.params.is_empty() {
        return Err(Error::new(item.generics.span(), "#[observable] does not take a generic `impl`"));
    }
    let Type::Path(target) = &*item.self_ty else {
        return Err(Error::new(item.self_ty.span(), "#[observable] needs `impl` of a model by its name"));
    };
    let Some(model) = target.path.get_ident() else {
        return Err(Error::new(target.span(), "#[observable] needs `impl` of a model by its name"));
    };
    let data = data_name(model);
    let attributes = &item.attrs;
    let items = &item.items;
    let mut forwards = Tokens::new();
    for inner in items {
        if let ImplItem::Fn(method) = inner {
            forwards.extend(forward(method, &data)?);
        }
    }
    Ok(quote! {
        #(#attributes)*
        impl #data {
            #(#items)*
        }

        #[allow(dead_code)]
        impl #model {
            #forwards
        }
    })
}

/// The method on the handle that calls one method of the data struct.
fn forward(method: &ImplItemFn, data: &Ident) -> Result<Tokens, Error> {
    let signature = &method.sig;
    if signature.asyncness.is_some() {
        return Err(Error::new(signature.span(), "a method of a #[observable] cannot be `async`"));
    }
    if !signature.generics.params.is_empty() {
        return Err(Error::new(signature.generics.span(), "a method of a #[observable] cannot be generic"));
    }
    let name = &signature.ident;
    let visibility = &method.vis;
    let output = &signature.output;
    let docs = method.attrs.iter().filter(|attribute| attribute.path().is_ident("doc"));
    let mut parameters = Vec::new();
    let mut arguments = Vec::new();
    let mut receiver = None;
    for input in &signature.inputs {
        match input {
            FnArg::Receiver(own) => receiver = Some(own),
            FnArg::Typed(typed) => {
                let Pat::Ident(pattern) = &*typed.pat else {
                    return Err(Error::new(typed.pat.span(), "a parameter of a #[observable] method needs a plain name"));
                };
                let argument = &pattern.ident;
                let ty = &typed.ty;
                parameters.push(quote!(#argument: #ty));
                arguments.push(quote!(#argument));
            }
        }
    }
    let Some(receiver) = receiver else {
        // A function with no `self`: one that returns `Self` makes a model.
        let makes = matches!(output, ReturnType::Type(_, ty) if is_self(ty));
        return Ok(if makes {
            quote! {
                #(#docs)*
                #[track_caller]
                #visibility fn #name(#(#parameters),*) -> Self {
                    Self::__keep(#data::#name(#(#arguments),*))
                }
            }
        } else {
            quote! {
                #(#docs)*
                #visibility fn #name(#(#parameters),*) #output {
                    #data::#name(#(#arguments),*)
                }
            }
        });
    };
    if receiver.reference.is_none() {
        return Err(Error::new(
            receiver.span(),
            "a method of a #[observable] takes `&self` to read or `&mut self` to change",
        ));
    }
    let mut uses = Uses::default();
    uses.visit_block(&method.block);
    Ok(if receiver.mutability.is_some() {
        let fields = uses.mask(data, true);
        quote! {
            #(#docs)*
            #visibility fn #name(self, #(#parameters),*) #output {
                self.__model().write(#fields, #data::__FIELDS, |model| model.#name(#(#arguments),*))
            }
        }
    } else {
        let fields = uses.mask(data, false);
        quote! {
            #(#docs)*
            #visibility fn #name(self, #(#parameters),*) #output {
                self.__model().read(#fields, |model| model.#name(#(#arguments),*))
            }
        }
    })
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

    fn mask(&self, data: &Ident, writes: bool) -> Tokens {
        let (every, names) = if writes { (self.every_write, &self.writes) } else { (self.every_read, &self.reads) };
        if every {
            return quote!(u64::MAX);
        }
        let places = names.iter().map(|name| {
            let constant = Ident::new(&place_name(name).to_string(), name.span());
            quote_spanned!(name.span() => (1u64 << #data::#constant))
        });
        quote!(0u64 #(| #places)*)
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
    tokens.into_iter().any(|token| match token {
        TokenTree::Ident(name) => name == "self",
        TokenTree::Group(group) => names_self(group.stream()),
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

    /// The write mask and the read mask of a method body, as text.
    fn masks(body: &str) -> (String, String) {
        let block: syn::Block = syn::parse_str(body).expect("a block");
        let mut uses = Uses::default();
        uses.visit_block(&block);
        let data = format_ident!("D");
        let text = |tokens: Tokens| tokens.to_string().replace(' ', "");
        (text(uses.mask(&data, true)), text(uses.mask(&data, false)))
    }

    const EVERY: &str = "u64::MAX";

    #[test]
    fn an_assignment_writes_the_field_it_starts_at() {
        let (writes, reads) = masks("{ self.count = n; self.items[0].name = x; self.total += self.count; }");
        assert_eq!(writes, "0u64|(1u64<<D::__FIELD_count)|(1u64<<D::__FIELD_items)|(1u64<<D::__FIELD_total)");
        assert_eq!(reads, "0u64|(1u64<<D::__FIELD_count)|(1u64<<D::__FIELD_items)|(1u64<<D::__FIELD_total)");
    }

    #[test]
    fn a_read_writes_nothing() {
        let (writes, reads) = masks("{ let big = self.count > 3; format!(\"{}: {}\", self.label, big) }");
        assert_eq!(writes, "0u64");
        assert_eq!(reads, "0u64|(1u64<<D::__FIELD_count)|(1u64<<D::__FIELD_label)");
    }

    #[test]
    fn a_method_of_a_field_and_a_mutable_borrow_count_as_writes() {
        let (writes, _) = masks("{ self.items.push(1); fill(&mut self.label); }");
        assert_eq!(writes, "0u64|(1u64<<D::__FIELD_items)|(1u64<<D::__FIELD_label)");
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
        let (writes, _) = masks("{ if on { self.a = 1 } else { items.iter().for_each(|i| self.b += i) } }");
        assert_eq!(writes, "0u64|(1u64<<D::__FIELD_a)|(1u64<<D::__FIELD_b)");
    }
}
