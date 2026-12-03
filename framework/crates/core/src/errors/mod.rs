//! The parts of error handling that the core needs: panics as errors, and reporting.

pub mod panic;
pub mod report;

pub use laravel_rust_macros::Status;

pub use self::report::__Status;
