//! Laravel for Rust's procedural macros for models. Use them through the `laravel` crate, which re-exports and
//! documents them:
//!
//! - `#[laravel::model::model]`, `#[laravel::model::factory]`, `#[laravel::model::morph]` and
//!   `#[laravel::model::join_row]`
//! - `laravel::model::Fill`, and `laravel::model::{create!, row!, update!}`

mod factory;
mod fill;
mod join_row;
mod model;
mod morph;
mod relation;
mod search;
mod write;

use laravel_rust_macro_support::{self as syntax, NoArguments, attribute, expand};
use proc_macro::TokenStream;

/// Fail when `generics` declares parameters or a `where` clause, naming `item`, such as
/// "`#[model]` requires a struct".
fn without_generics(generics: &syn::Generics, item: &str) -> syn::Result<()> {
    if generics.params.is_empty() && generics.where_clause.is_none() {
        return Ok(());
    }

    Err(syn::Error::new_spanned(
        generics,
        format!("{item} without generic parameters"),
    ))
}

#[proc_macro_attribute]
pub fn model(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[model]` goes on a struct with named fields, as in `#[model] pub struct Post { pub id: i64 }`",
        model::expand,
    )
}

#[proc_macro_attribute]
pub fn factory(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[factory]` goes on a unit struct, as in `#[factory(User)] pub struct UserFactory;`",
        factory::expand,
    )
}

#[proc_macro_attribute]
pub fn morph(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[morph]` goes on an enum of models, as in `#[morph] pub enum Commentable { Post(Post) }`",
        |NoArguments, item| morph::expand(item),
    )
}

#[proc_macro_attribute]
pub fn join_row(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[join_row]` goes on a struct with a field per column of the join table",
        join_row::expand,
    )
}

#[proc_macro_derive(Fill, attributes(fill, fills))]
pub fn fill(input: TokenStream) -> TokenStream {
    expand(input, fill::expand)
}

#[proc_macro_derive(Document, attributes(search))]
pub fn document(input: TokenStream) -> TokenStream {
    if !cfg!(feature = "search") {
        return quote::quote! {
            ::core::compile_error!("`#[derive(search::Document)]` needs the `search` feature: enable it on `laravel-rust`");
        }
        .into();
    }
    expand(input, search::derive_document)
}

#[proc_macro]
pub fn create(input: TokenStream) -> TokenStream {
    expand(input, write::expand_create)
}

#[proc_macro]
pub fn row(input: TokenStream) -> TokenStream {
    expand(input, write::expand_row)
}

#[proc_macro]
pub fn update(input: TokenStream) -> TokenStream {
    expand(input, write::expand_update)
}
