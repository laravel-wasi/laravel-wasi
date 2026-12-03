//! A Worker whose only route runs the adapter contract suite against the Workers adapter and
//! reports it as plain text: `200` when every case passes, `500` otherwise.

use laravel_platform::workers::WorkersPlatform;
use worker::{Context, Env, Request, Response, Result, event};

#[path = "../../suite/mod.rs"]
mod suite;

const BINDINGS: suite::Bindings = suite::Bindings {
    sql: "DB",
    kv: "KV",
    blob: Some("BUCKET"),
    missing: "UNBOUND",
    variable: ("app_name", "laravel-wasi"),
};

#[event(fetch)]
async fn fetch(_request: Request, env: Env, _context: Context) -> Result<Response> {
    console_error_panic_hook::set_once();
    let (passed, report) = suite::run(&WorkersPlatform::new(env), BINDINGS).await;
    Ok(Response::ok(report)?.with_status(if passed { 200 } else { 500 }))
}
