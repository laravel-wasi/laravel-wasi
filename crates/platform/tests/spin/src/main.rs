//! A `wasi:http` component whose only route runs the adapter contract suite against the Spin
//! adapter and reports it as plain text: `200` when every case passes, `500` otherwise.

use laravel_platform::spin::SpinPlatform;
use wstd::http::body::Body;
use wstd::http::{Error, Request, Response, StatusCode};

#[path = "../../suite/mod.rs"]
mod suite;

const BINDINGS: suite::Bindings = suite::Bindings {
    sql: "default",
    kv: "default",
    blob: if cfg!(feature = "host-blob") {
        Some("default")
    } else {
        None
    },
    missing: "unbound",
    variable: ("app_name", "laravel-wasi"),
};

#[wstd::http_server]
async fn main(_request: Request<Body>) -> Result<Response<Body>, Error> {
    let (passed, report) = laravel_rt::block_on(suite::run(&SpinPlatform::new(), BINDINGS));
    let status = if passed {
        StatusCode::OK
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    Ok(Response::builder().status(status).body(report.into())?)
}
