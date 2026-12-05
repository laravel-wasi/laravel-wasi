//! Shared D3 scheduler suite exercised against Spin SQLite, laravel-wasi host SQLite, and
//! Cloudflare workerd D1 via `laravel::schedule::run_tick`.

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::config::Env;
use laravel::config::cache::{DatabaseStore, StoreConfig};
use laravel::config::database::ConnectionConfig as DbConfig;
use laravel::container::Inject;
use laravel::db;
use laravel::db::sqlx_wasi::SqlTransport;
use laravel::schedule::{ScheduleTickOptions, run_tick};

pub struct ScheduleSuiteConfig {
    pub url: String,
    pub transport: Arc<dyn SqlTransport>,
}

#[derive(Clone, Default)]
struct SuiteScheduleLog(Arc<Mutex<Vec<String>>>);

impl SuiteScheduleLog {
    fn push(&self, entry: impl Into<String>) {
        self.0.lock().unwrap().push(entry.into());
    }

    fn snapshot(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

fn check(report: &mut String, ok: &mut bool, name: &str, result: Result<(), String>) {
    match result {
        Ok(()) => {
            let _ = writeln!(report, "PASS schedule-d3::{name}");
        }
        Err(msg) => {
            *ok = false;
            let _ = writeln!(report, "FAIL schedule-d3::{name}: {msg}");
        }
    }
}

async fn setup_tables() -> Result<(), String> {
    let conn = db::connection("wasi").map_err(|e| format!("connection: {e}"))?;
    let _ = conn.schema().drop_if_exists("d3_cache_locks").await;
    let _ = conn.schema().drop_if_exists("d3_cache").await;
    conn.schema()
        .create("d3_cache", |table| {
            table.string("key").primary();
            table.text("value");
            table.timestamp("expiration").index();
        })
        .await
        .map_err(|e| format!("create d3_cache: {e}"))?;
    conn.schema()
        .create("d3_cache_locks", |table| {
            table.string("key").primary();
            table.string("owner");
            table.timestamp("expiration").index();
        })
        .await
        .map_err(|e| format!("create d3_cache_locks: {e}"))?;
    Ok(())
}

pub async fn run(cfg: &ScheduleSuiteConfig) -> (bool, String) {
    let mut report = String::new();
    let mut ok = true;

    let log = SuiteScheduleLog::default();
    let log_for_app = log.clone();
    let url = cfg.url.clone();
    let transport = Arc::clone(&cfg.transport);

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.env = laravel::config::app::Environment::Local;
            config.app.key = Some("base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into());
            config.database.default = "wasi".into();
            config
                .database
                .connections
                .insert("wasi".into(), DbConfig::wasi_transport(url, Arc::clone(&transport)));
            config.cache.default = "database".into();
            config.cache.stores.insert(
                "database".into(),
                StoreConfig::Database(DatabaseStore {
                    connection: Some("wasi".into()),
                    table: "d3_cache".into(),
                    lock_connection: Some("wasi".into()),
                    lock_table: "d3_cache_locks".into(),
                    prune_every: None,
                }),
            );
        })
        .with_services(move |services| {
            services.instance(log_for_app);
        })
        .with_schedule(|schedule, _| {
            schedule.use_cache("database");
            schedule
                .call(|log: Inject<SuiteScheduleLog>| async move {
                    log.push("every_minute");
                })
                .name("d3_every_minute")
                .every_minute()
                .without_overlapping();
            schedule
                .call(|log: Inject<SuiteScheduleLog>| async move {
                    log.push("hourly_once");
                })
                .name("d3_hourly_once")
                .hourly()
                .on_one_runner();
        })
        .create();

    app.scope(async || {
        let setup_res = setup_tables().await;
        check(&mut report, &mut ok, "setup_tables", setup_res.clone());
        if setup_res.is_err() {
            return;
        }

        // 2026-01-01T00:15:00Z -> only d3_every_minute is due
        let at_15 = 1_767_226_500_000_i64;
        let r1 = run_tick(ScheduleTickOptions {
            now_unix_ms: Some(at_15),
        })
        .await
        .map_err(|e| format!("tick at :15: {e}"));
        check(
            &mut report,
            &mut ok,
            "due_at_quarter_hour",
            r1.and_then(|rep| {
                if rep.due == 1 && rep.ran == 1 && rep.skipped_locked == 0 && rep.failed == 0 {
                    Ok(())
                } else {
                    Err(format!("unexpected report: {rep:?}"))
                }
            }),
        );

        // 2026-01-01T01:00:00Z -> both d3_every_minute and d3_hourly_once are due
        let at_00 = 1_767_229_200_000_i64;
        let r2 = run_tick(ScheduleTickOptions {
            now_unix_ms: Some(at_00),
        })
        .await
        .map_err(|e| format!("tick at :00: {e}"));
        check(
            &mut report,
            &mut ok,
            "due_at_top_of_hour",
            r2.and_then(|rep| {
                if rep.due == 2 && rep.ran == 2 && rep.skipped_locked == 0 && rep.failed == 0 {
                    Ok(())
                } else {
                    Err(format!("unexpected report: {rep:?}"))
                }
            }),
        );

        // Repeat at same :00 minute -> d3_hourly_once skipped by on_one_runner lock, d3_every_minute runs again (its overlap lock was released)
        let r3 = run_tick(ScheduleTickOptions {
            now_unix_ms: Some(at_00),
        })
        .await
        .map_err(|e| format!("repeat tick at :00: {e}"));
        check(
            &mut report,
            &mut ok,
            "on_one_runner_and_overlap_release",
            r3.and_then(|rep| {
                if rep.due == 2 && rep.ran == 1 && rep.skipped_locked == 1 && rep.failed == 0 {
                    Ok(())
                } else {
                    Err(format!("unexpected report: {rep:?}"))
                }
            }),
        );

        let mut entries = log.snapshot();
        entries.sort();
        check(
            &mut report,
            &mut ok,
            "recorded_executions",
            if entries == vec!["every_minute", "every_minute", "every_minute", "hourly_once"] {
                Ok(())
            } else {
                Err(format!("unexpected log: {entries:?}"))
            },
        );
    })
    .await;

    (ok, report)
}
