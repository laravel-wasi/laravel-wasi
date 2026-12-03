//! Part of Laravel for Rust: full-text search over models, with the index kept in sync with
//! model writes.
//!
//! This crate is internal. The `laravel-rust` package re-exports all of it, and applications depend
//! on that package. Its library is named `laravel`, as every crate of the framework is, so type
//! names and compiler errors read `laravel::…`.

extern crate self as laravel;

pub mod search;

#[doc(hidden)]
pub use laravel_cache::cache;
#[doc(hidden)]
pub use laravel_cache::rate_limit;
#[doc(hidden)]
pub use laravel_client::http;
#[doc(hidden)]
pub use laravel_console::console;
#[doc(hidden)]
pub use laravel_core::*;
#[doc(hidden)]
pub use laravel_database::crypt;
#[doc(hidden)]
pub use laravel_database::db;
#[doc(hidden)]
pub use laravel_database::model;
#[doc(hidden)]
pub use laravel_database::pagination;
#[doc(hidden)]
pub use laravel_events::broadcast;
#[doc(hidden)]
pub use laravel_events::event;
#[doc(hidden)]
pub use laravel_queue::queue;
