//! The parts of the application that the core needs: Laravel Cloud's socket, shutdown, the
//! process's host, and the tracing targets.

pub mod cloud;
mod hosting;
pub mod shutdown;
pub mod telemetry;

pub use self::hosting::Host;
