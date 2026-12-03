//! Part of Laravel for Rust: the scheduler and processes.
//!
//! This crate is internal. The `laravel-rust` package re-exports all of it, and applications depend
//! on that package. Its library is named `laravel`, as every crate of the framework is, so type
//! names and compiler errors read `laravel::…`.

extern crate self as laravel;

pub mod process;
pub mod schedule;

#[doc(hidden)]
pub use laravel_cache::cache;
#[doc(hidden)]
pub use laravel_cache::rate_limit;
#[doc(hidden)]
pub use laravel_console::console;
#[doc(hidden)]
pub use laravel_core::*;
#[doc(hidden)]
pub use laravel_events::broadcast;
#[doc(hidden)]
pub use laravel_events::event;
#[doc(hidden)]
pub use laravel_queue::queue;
