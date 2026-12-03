//! Part of Laravel for Rust: the cache, atomic locks, and rate limiting.
//!
//! This crate is internal. The `laravel-rust` package re-exports all of it, and applications depend
//! on that package. Its library is named `laravel`, as every crate of the framework is, so type
//! names and compiler errors read `laravel::…`.

extern crate self as laravel;

pub mod cache;
pub mod rate_limit;

#[doc(hidden)]
pub use laravel_core::*;
#[cfg(feature = "redis")]
#[doc(hidden)]
pub use laravel_redis::redis;
