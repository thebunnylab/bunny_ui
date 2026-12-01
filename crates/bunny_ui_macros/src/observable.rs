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
    if fields.named.len() >= usize::from(u16::MAX) {
        return Err(Error::new(
            fields.span(),
            "#[observable] takes a struct of fewer than 65535 fields",
        ));
    }
    let model = &item.ident;
    let data = data_name(model);
    let visibility = &item.vis;
    let attributes = &item.attrs;
    let generics = &item.generics;
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();
    let kept = kept_clause(generics, &quote!(#data #type_generics));
    let derives = derived(item);
    let default = derives.contains("Default").then(|| {
        let mut clause = kept.clone();
        clause
            .predicates
            .push(syn::parse_quote!(#data #type_generics: ::core::default::Default));
        quote! {
            impl #impl_generics ::core::default::Default for #model #type_generics #clause {
                #[track_caller]
                fn default() -> Self {
                    Self::__keep(<#data #type_generics as ::core::default::Default>::default())
                }
            }
        }
    });
    let mut places = Tokens::new();
    let mut reaches = Tokens::new();
    let mut handles = Tokens::new();
    let mut made = Tokens::new();
    let mut copied = Tokens::new();
    // The data struct has the fields as they are written, without the
    // attribute that only this macro reads.
    let mut kept_fields = fields.clone();
    for field in &mut kept_fields.named {
        field.attrs.retain(|attribute| !attribute.path().is_ident("nested"));
    }
    for (place, field) in fields.named.iter().enumerate() {
        let name = field.ident.as_ref().expect("a named field");
        let ty = &field.ty;
        let field_visibility = &field.vis;
        let docs = field.attrs.iter().filter(|attribute| attribute.path().is_ident("doc"));
        let constant = place_name(name);
        let place = place as u16;
        places.extend(quote! {
            #[doc(hidden)]
            pub const #constant: u16 = #place;
        });
        if field.attrs.iter().any(|attribute| attribute.path().is_ident("nested")) {
            // A model in a model: the field is a handle already. The
            // handle of this model has a copy of it, so a view reaches
            // the fields of the inner model with no step between.
            handles.extend(quote_spanned! { field.span() =>
                #(#docs)*
                #field_visibility #name: #ty,
            });
            copied.extend(quote_spanned! { field.span() =>
                let #name: #ty = data.#name;
            });
            made.extend(quote!(#name,));
            continue;
        }
        reaches.extend(quote_spanned! { field.span() =>
            impl #impl_generics ::bunny_ui::model::Place<#place> for #data #type_generics #where_clause {
                type Value = #ty;

                fn place(&self) -> &#ty {
                    &self.#name
                }

                fn place_mut(&mut self) -> &mut #ty {
                    &mut self.#name
                }
            }
        });
        handles.extend(quote_spanned! { field.span() =>
            #(#docs)*
            #field_visibility #name: ::bunny_ui::model::Field<#data #type_generics, #ty, #place>,
        });
        made.extend(quote_spanned! { field.span() =>
            #name: model.field(),
        });
    }
    Ok(quote! {
        #(#attributes)*
        #visibility struct #data #generics #where_clause #kept_fields

        #[allow(non_upper_case_globals)]
        impl #impl_generics #data #type_generics #where_clause {
            #places
        }

        #reaches

        // A handle of a field that no view reads is not a defect.
        #[allow(dead_code)]
        #visibility struct #model #generics #where_clause {
            #handles
            #[doc(hidden)]
            __model: ::bunny_ui::model::Observable<#data #type_generics>,
        }

        impl #impl_generics ::core::clone::Clone for #model #type_generics #where_clause {
            fn clone(&self) -> Self {
                *self
            }
        }

        impl #impl_generics ::core::marker::Copy for #model #type_generics #where_clause {}

        #[allow(dead_code)]
        impl #impl_generics #model #type_generics #kept {
            #[doc(hidden)]
            #[track_caller]
            pub fn __keep(data: #data #type_generics) -> Self {
                #copied
                let model = ::bunny_ui::model::Observable::new(data);
                Self {
                    #made
                    __model: model,
                }
            }

            #[doc(hidden)]
            pub fn __model(self) -> ::bunny_ui::model::Observable<#data #type_generics> {
                self.__model
            }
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
        .unwrap_or_else(|| syn::WhereClause {
            where_token: Default::default(),
            predicates: Punctuated::new(),
        });
    clause
        .predicates
        .push(syn::parse_quote!(#data: 'static));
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
    let needs_name = || {
        Error::new(
            item.self_ty.span(),
            "#[observable] needs `impl` of a model by its name",
        )
    };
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
                outside.extend(forward(method, &data)?);
            }
            other => inside.extend(quote!(#other)),
        }
    }
    Ok(quote! {
        #(#attributes)*
        impl #impl_generics #data #where_clause {
            #inside
        }

        #[allow(dead_code)]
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

/// The method on the handle that calls one method of the data struct.
fn forward(method: &ImplItemFn, data: &Tokens) -> Result<Tokens, Error> {
    let signature = &method.sig;
    let name = &signature.ident;
    let visibility = &method.vis;
    let output = &signature.output;
    let (generics, _, where_clause) = signature.generics.split_for_impl();
    let docs = method
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("doc"));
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
    let mut uses = Uses::default();
    uses.visit_block(&method.block);
    let call = quote!(|model| model.#name #chosen (#(#arguments),*));
    let body = match (
        receiver.mutability.is_some(),
        uses.places(data, receiver.mutability.is_some()),
    ) {
        (true, Some(fields)) => quote!(self.__model().write(#fields, #call)),
        (true, None) => quote!(self.__model().write_all(#call)),
        (false, Some(fields)) => quote!(self.__model().read(#fields, #call)),
        (false, None) => quote!(self.__model().read_all(#call)),
    };
    Ok(quote! {
        #(#docs)*
        #visibility fn #name #generics (self, #(#parameters),*) #output #where_clause {
            #body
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

    /// The places of the fields that the body writes, or reads. `None`
    /// when it can reach every field.
    fn places(&self, data: &Tokens, writes: bool) -> Option<Tokens> {
        let (every, names) = if writes {
            (self.every_write, &self.writes)
        } else {
            (self.every_read, &self.reads)
        };
        if every {
            return None;
        }
        let places = names.iter().map(|name| {
            let constant = Ident::new(&place_name(name).to_string(), name.span());
            quote_spanned!(name.span() => <#data>::#constant)
        });
        Some(quote!(&[#(#places),*]))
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
        let data = quote!(D);
        let text = |tokens: Option<Tokens>| {
            tokens.map_or_else(
                || EVERY.to_owned(),
                |tokens| {
                    tokens
                        .to_string()
                        .replace([' ', '<', '>'], "")
                        .replace("D::__FIELD_", "")
                },
            )
        };
        (
            text(uses.places(&data, true)),
            text(uses.places(&data, false)),
        )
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
}
