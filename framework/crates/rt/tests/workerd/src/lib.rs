//! A Worker whose only route runs the shared `laravel_rt` suite and reports it as plain text:
//! `200` when every case passes, `500` otherwise.

use worker::{Context, Env, Request, Response, Result, event};

#[path = "../../suite/mod.rs"]
mod suite;

#[event(fetch)]
async fn fetch(_request: Request, _env: Env, _context: Context) -> Result<Response> {
    console_error_panic_hook::set_once();
    let (passed, report) = suite::run().await;
    Ok(Response::ok(report)?.with_status(if passed { 200 } else { 500 }))
}
