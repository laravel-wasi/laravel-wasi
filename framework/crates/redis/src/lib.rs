//! Part of Laravel for Rust: named Redis connections, commands, pipelines, and pub/sub.
//!
//! This crate is internal. The `laravel-rust` package re-exports all of it, and applications depend
//! on that package. Its library is named `laravel`, as every crate of the framework is, so type
//! names and compiler errors read `laravel::…`.

extern crate self as laravel;

#[cfg(feature = "redis")]
pub mod redis;

#[doc(hidden)]
pub use laravel_core::*;
