//! The HTTP client of Laravel for Rust, for sending requests to other services and faking them in
//! tests.
//!
//! This crate is internal. The `laravel-rust` package re-exports all of it, and applications depend
//! on that package. Its library is named `laravel`, as every crate of the framework is, so type
//! names and compiler errors read `laravel::…`.

extern crate self as laravel;

pub mod http;

#[doc(hidden)]
pub use laravel_core::*;
