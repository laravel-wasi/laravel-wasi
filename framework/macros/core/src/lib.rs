//! Laravel for Rust's procedural macros for the container, configuration, the console, and tests.
//!
//! Use these macros through the `laravel` crate, which re-exports and documents them:
//!
//! - `laravel::embed!`, `#[laravel::once]` and `#[laravel::test]`
//! - `laravel::config::Section` and `#[laravel::config::section]`
//! - `#[laravel::console::command]`
//! - `#[laravel::container::singleton]` and `#[laravel::container::bind]`
//! - `laravel::errors::Status`
//! - `#[laravel::feature::flag]`
//! - `#[laravel::schedule::tasks]`

mod command;
mod embed;
mod feature;
mod once;
mod schedule;
mod section;
mod service;
mod status;
mod testing;

use laravel_rust_macro_support::{self as syntax, NoArguments, attribute, expand};
use proc_macro::TokenStream;

#[proc_macro_attribute]
pub fn command(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[command]` goes on an async function, or on the impl of a command struct",
        command::expand,
    )
}

#[proc_macro_attribute]
pub fn flag(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[flag]` goes on the function that resolves a feature",
        feature::expand,
    )
}

#[proc_macro_derive(Status, attributes(status))]
pub fn status(input: TokenStream) -> TokenStream {
    expand(input, status::expand)
}

#[proc_macro_derive(Section, attributes(env, section))]
pub fn section(input: TokenStream) -> TokenStream {
    expand(input, section::expand)
}

#[proc_macro_attribute]
pub fn config_section(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[config::section]` goes on a function, such as `fn cache(env: &Env) -> Cache`",
        |NoArguments, function| section::expand_function(function),
    )
}

#[proc_macro_attribute]
pub fn schedule_tasks(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[schedule::tasks]` goes on a function, such as `fn schedule(schedule: &mut Schedule)`",
        |NoArguments, function| schedule::expand(function),
    )
}

#[proc_macro_attribute]
pub fn singleton(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[singleton]` goes on an async function that returns the service, or on a struct",
        |args, item| service::expand(args, item, service::Lifetime::Singleton),
    )
}

#[proc_macro_attribute]
pub fn bind(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[bind]` goes on an async function that returns the service, or on a struct",
        |args, item| service::expand(args, item, service::Lifetime::Transient),
    )
}

#[proc_macro_attribute]
pub fn once(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[laravel::once]` goes on a function",
        |NoArguments, function| once::expand(function),
    )
}

#[proc_macro_attribute]
pub fn test(args: TokenStream, input: TokenStream) -> TokenStream {
    attribute(
        args,
        input,
        "`#[laravel::test]` goes on a test function",
        testing::expand,
    )
}

#[proc_macro]
pub fn embed(input: TokenStream) -> TokenStream {
    expand(input, embed::expand)
}
