//! A `wasi:http` component whose only route runs the adapter contract suite against the Spin
//! adapter and reports it as plain text: `200` when every case passes, `500` otherwise.

use laravel_platform::spin::SpinPlatform;
use laravel_platform::sql_transport::register_spin_sqlite;
use wstd::http::body::Body;
use wstd::http::{Error, Request, Response, StatusCode};

#[path = "../../suite/cache.rs"]
mod cache;
#[path = "../../suite/database.rs"]
mod database;
#[path = "../../suite/queue.rs"]
mod queue;
#[path = "../../suite/schedule.rs"]
mod schedule;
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
    let (passed, report) = laravel_rt::block_on(async {
        let platform = SpinPlatform::new();
        let (platform_ok, mut report) = suite::run(&platform, BINDINGS).await;
        let (db_ok, queue_ok, schedule_ok) = match register_spin_sqlite(BINDINGS.sql) {
            Ok(transport) => {
                let url = format!("wasi-sqlite://{}", BINDINGS.sql);
                let cfg = database::DbSuiteConfig {
                    url: url.clone(),
                    transport: transport.clone(),
                    interactive_transactions: true,
                };
                let (ok, db_report) = database::run(&cfg).await;
                report.push_str(&db_report);
                let qcfg = queue::QueueSuiteConfig {
                    url: url.clone(),
                    transport: transport.clone(),
                };
                let (q_ok, q_report) = queue::run(&qcfg).await;
                report.push_str(&q_report);
                let scfg = schedule::ScheduleSuiteConfig { url, transport };
                let (s_ok, s_report) = schedule::run(&scfg).await;
                report.push_str(&s_report);
                (ok, q_ok, s_ok)
            }
            Err(err) => {
                report.push_str(&format!("FAIL register_spin_sqlite: {err}\n"));
                (false, false, false)
            }
        };
        let (cache_ok, cache_report) = cache::run(&platform, BINDINGS.kv).await;
        report.push_str(&cache_report);
        (platform_ok && db_ok && queue_ok && schedule_ok && cache_ok, report)
    });
    let status = if passed {
        StatusCode::OK
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    Ok(Response::builder().status(status).body(report.into())?)
}
