//! Files compiled into the binary with [`embed!`](crate::embed!), such as a package's views and
//! assets.
//!
//! A Rust binary is deployed without the sources of its dependencies, so packages embed the files
//! they need at runtime, and a deployed application still has them.

#[doc(inline)]
pub use laravel_core::embed::Embedded;
