//! A Worker whose only route runs the adapter contract suite against the Workers adapter and
//! reports it as plain text: `200` when every case passes, `500` otherwise.

use laravel_platform::sql_transport::register_d1;
use laravel_platform::workers::WorkersPlatform;
use worker::{Context, Env, Request, Response, Result, event};

#[path = "../../suite/cache.rs"]
mod cache;
#[path = "../../suite/database.rs"]
mod database;
#[path = "../../suite/queue.rs"]
mod queue;
#[path = "../../suite/schedule.rs"]
mod schedule;
#[path = "../../suite/storage.rs"]
mod storage;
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
    let platform = WorkersPlatform::new(env.clone());
    let (platform_ok, mut report) = suite::run(&platform, BINDINGS).await;
    let (db_ok, queue_ok, schedule_ok) = match register_d1(&env, BINDINGS.sql) {
        Ok(transport) => {
            let url = format!("d1://{}", BINDINGS.sql);
            let cfg = database::DbSuiteConfig {
                url: url.clone(),
                transport: transport.clone(),
                interactive_transactions: false,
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
            report.push_str(&format!("FAIL register_d1: {err}\n"));
            (false, false, false)
        }
    };
    let (cache_ok, cache_report) = cache::run(&platform, BINDINGS.kv).await;
    report.push_str(&cache_report);
    let (storage_ok, storage_report) = storage::run(&platform, "BUCKET").await;
    report.push_str(&storage_report);
    Ok(Response::ok(report)?.with_status(
        if platform_ok && db_ok && queue_ok && schedule_ok && cache_ok && storage_ok {
            200
        } else {
            500
        },
    ))
}
