//! Laravel for Rust's `Validate` derive. Use it through the `laravel` crate, which re-exports and documents it as
//! `laravel::validation::Validate`.

mod validation;

use laravel_rust_macro_support::{self as syntax, expand};
use proc_macro::TokenStream;

#[proc_macro_derive(Validate, attributes(validate, transform, serde))]
pub fn validate(input: TokenStream) -> TokenStream {
    expand(input, validation::expand)
}

#[proc_macro_derive(QueryInput, attributes(validate, transform, serde))]
pub fn query_input(input: TokenStream) -> TokenStream {
    expand(input, validation::expand_query)
}
