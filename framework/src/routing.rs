//! Every request your application answers starts with a route that maps its method and URI to a
//! handler.
//!
//! Route files receive a [`Router`], which registers routes, groups, and resources. Handlers read
//! typed route parameters with [`Params`], and load models from them with [`RouteModel`] and
//! [`Bound`]. To generate a URL to a route from its handler, use the [`url`](crate::url) module.
//! To learn more, check out the
//! [routing guide](https://github.com/laravel/rust-framework/blob/0.x/docs/routing.md).
//!
//! ```
//! use laravel::routing::{Params, Router};
//!
//! async fn show(Params(id): Params<u64>) -> String {
//!     format!("User {id}")
//! }
//!
//! pub fn routes(route: &mut Router) {
//!     route.get("/users/{user}", show);
//! }
//! ```

pub(crate) use laravel_http::routing::*;
#[doc(hidden)]
pub use laravel_http::routing::{__AddAction, __Missing, __Parameter, __Probe, __SkipAction, __debug};
#[doc(inline)]
pub use laravel_http::routing::{
    Action, Actions, Bound, CurrentRoute, Handler, Params, Resource, ResourceRoutes, Route, RouteGroup, RouteHandler,
    RouteInfo, RouteModel, RouteTable, Router, Routing, debug_handler, resource,
};
