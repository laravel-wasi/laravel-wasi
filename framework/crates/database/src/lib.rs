//! The database layer of Laravel for Rust: connections, the query builder, models, and pagination.
//!
//! This crate is internal. The `laravel-rust` package re-exports all of it, and applications depend
//! on that package. Its library is named `laravel`, as every crate of the framework is, so type
//! names and compiler errors read `laravel::…`.

extern crate self as laravel;

pub mod crypt;
#[cfg(feature = "database")]
pub mod db;
#[cfg(feature = "database")]
pub mod model;
pub mod pagination;

#[doc(hidden)]
pub use laravel_core::*;
