//! Shared D2 queue suite exercising `laravel_queue`'s database driver and tick-based worker
//! (`work_tick`), retries, `failed_jobs`, and push-delivery (`process_delivery`) over real
//! platform SQL transports: Spin SQLite, `laravel-wasi` host SQLite, and Cloudflare D1.

use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::config::Env;
use laravel::config::database::ConnectionConfig as DbConfig;
use laravel::config::queue::{
    ConnectionConfig as QueueConfig, DatabaseFailedJobs, DatabaseQueue, FailedJobs,
};
use laravel::container::Inject;
use laravel::queue::events::JobOutcome;
use laravel::queue::{Attempt, DeliveryAction, Queueable, TickOptions, job};
use sqlx_wasi::SqlTransport;

/// Connection parameters for the queue suite on a given host.
pub struct QueueSuiteConfig {
    /// Connection name registered with `DbConfig::wasi_transport`.
    pub url: String,
    /// Real transport handle backing `url`.
    pub transport: Arc<dyn SqlTransport>,
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    fn push(&self, entry: impl Into<String>) {
        self.0.lock().expect("log lock").push(entry.into());
    }

    fn all(&self) -> Vec<String> {
        self.0.lock().expect("log lock").clone()
    }
}

#[derive(Queueable)]
struct SuiteRecordJob {
    label: String,
}

#[job(name = "d2.suite.record")]
impl SuiteRecordJob {
    async fn handle(self, log: Inject<Log>) {
        log.push(self.label);
    }
}

#[derive(Queueable)]
struct SuiteFlakyJob {
    label: String,
    fail_until: u32,
}

#[job(name = "d2.suite.flaky", tries = 2)]
impl SuiteFlakyJob {
    async fn handle(self, log: Inject<Log>, attempt: &Attempt) -> laravel::Result<()> {
        let num = attempt.number();
        if num <= self.fail_until {
            return Err(laravel::abort_with(500, format!("attempt {num} failed")));
        }
        log.push(format!("{}:ok@{num}", self.label));
        Ok(())
    }
}

type Outcome<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + 'a>>;
type Case = for<'a> fn(&'a QueueSuiteConfig) -> Outcome<'a>;

const CASES: &[(&str, Case)] = &[
    ("queue-d2 dispatch and bounded work_tick on real SQL", |cfg| {
        Box::pin(dispatch_and_work_tick(cfg))
    }),
    ("queue-d2 retries, failed_jobs, and push delivery", |cfg| {
        Box::pin(retries_failed_jobs_and_push_delivery(cfg))
    }),
];

/// Runs every D2 queue case against the real SQL transport in `cfg`.
pub async fn run(cfg: &QueueSuiteConfig) -> (bool, String) {
    let mut report = String::new();
    let mut failed = 0;
    for (name, case) in CASES {
        match case(cfg).await {
            Ok(()) => _ = writeln!(report, "ok   {name}"),
            Err(error) => {
                failed += 1;
                _ = writeln!(report, "FAIL {name}: {error}");
            }
        }
    }
    _ = writeln!(report, "queue-d2: {} passed, {failed} failed", CASES.len() - failed);
    (failed == 0, report)
}

fn check(condition: bool, message: impl FnOnce() -> String) -> Result<(), String> {
    if condition { Ok(()) } else { Err(message()) }
}

fn text<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

fn build_app(cfg: &QueueSuiteConfig) -> (Application, Log) {
    let log = Log::default();
    let log_for_app = log.clone();
    let name = cfg.url.clone();
    let transport = Arc::clone(&cfg.transport);

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.database.default = "wasi".into();
            config.database.connections.insert(
                "wasi".into(),
                DbConfig::wasi_transport(name.clone(), Arc::clone(&transport)),
            );

            config.queue.default = "database".into();
            config.queue.connections.insert(
                "database".into(),
                QueueConfig::Database(DatabaseQueue {
                    connection: Some("wasi".into()),
                    table: "d2_jobs".into(),
                    queue: "default".into(),
                }),
            );
            config.queue.failed = FailedJobs::Database(DatabaseFailedJobs {
                connection: Some("wasi".into()),
                table: "d2_failed_jobs".into(),
            });
        })
        .with_services(move |services| {
            services.instance(log_for_app);
        })
        .create();

    (app, log)
}

async fn reset_queue_tables(cfg: &QueueSuiteConfig) -> Result<(), String> {
    cfg.transport
        .execute("DROP TABLE IF EXISTS d2_jobs", &[])
        .await
        .map_err(text)?;
    cfg.transport
        .execute("DROP TABLE IF EXISTS d2_failed_jobs", &[])
        .await
        .map_err(text)?;
    cfg.transport
        .execute(
            "CREATE TABLE d2_jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                queue VARCHAR(255) NOT NULL,
                payload TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                reserved_at TIMESTAMP(6),
                available_at TIMESTAMP(6) NOT NULL,
                created_at TIMESTAMP(6) NOT NULL
            )",
            &[],
        )
        .await
        .map_err(text)?;
    cfg.transport
        .execute(
            "CREATE TABLE d2_failed_jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                job_id VARCHAR(36) NOT NULL UNIQUE,
                connection VARCHAR(255) NOT NULL,
                queue VARCHAR(255) NOT NULL,
                payload TEXT NOT NULL,
                error TEXT NOT NULL,
                failed_at TIMESTAMP(6) NOT NULL
            )",
            &[],
        )
        .await
        .map_err(text)?;
    Ok(())
}

async fn dispatch_and_work_tick(cfg: &QueueSuiteConfig) -> Result<(), String> {
    reset_queue_tables(cfg).await?;
    let (app, log) = build_app(cfg);
    app.scope(async || -> Result<(), String> {
        SuiteRecordJob { label: "first".into() }
            .dispatch()
            .await
            .map_err(text)?;
        SuiteRecordJob {
            label: "second".into(),
        }
        .dispatch()
        .await
        .map_err(text)?;

        let first = laravel::queue::work_tick(TickOptions {
            max_jobs: 1,
            max_time_ms: 10_000,
            ..Default::default()
        })
        .await
        .map_err(text)?;
        check(first.processed == 1 && first.failed == 0 && first.remaining_hint, || {
            format!("unexpected first tick: {first:?}")
        })?;

        let second = laravel::queue::work_tick(TickOptions::default())
            .await
            .map_err(text)?;
        check(second.processed == 1 && second.failed == 0 && !second.remaining_hint, || {
            format!("unexpected second tick: {second:?}")
        })?;

        let recorded = log.all();
        check(recorded == ["first", "second"], || {
            format!("unexpected recorded jobs: {recorded:?}")
        })?;
        Ok(())
    })
    .await
}

async fn retries_failed_jobs_and_push_delivery(cfg: &QueueSuiteConfig) -> Result<(), String> {
    reset_queue_tables(cfg).await?;
    let (app, log) = build_app(cfg);
    app.scope(async || -> Result<(), String> {
        // Fails once, succeeds on attempt 2.
        SuiteFlakyJob {
            label: "recover".into(),
            fail_until: 1,
        }
        .dispatch()
        .await
        .map_err(text)?;
        // Exhausts both attempts -> recorded in d2_failed_jobs.
        SuiteFlakyJob {
            label: "perm".into(),
            fail_until: 5,
        }
        .dispatch()
        .await
        .map_err(text)?;

        let tick = laravel::queue::work_tick(TickOptions {
            max_jobs: 10,
            max_time_ms: 10_000,
            ..Default::default()
        })
        .await
        .map_err(text)?;
        check(tick.processed == 4 && tick.failed == 1 && !tick.remaining_hint, || {
            format!("unexpected retry tick: {tick:?}")
        })?;
        check(log.all() == ["recover:ok@2"], || {
            format!("unexpected recovered log: {:?}", log.all())
        })?;

        let failed_count: i64 = laravel::db::default_connection()
            .map_err(text)?
            .query("SELECT COUNT(*) FROM d2_failed_jobs")
            .scalar()
            .await
            .map_err(text)?
            .unwrap_or(0);
        check(failed_count == 1, || {
            format!("expected 1 failed_jobs row, got {failed_count}")
        })?;

        // Push-delivery path (Workers Queues consumer settlement).
        SuiteRecordJob {
            label: "pushed".into(),
        }
        .dispatch()
        .await
        .map_err(text)?;
        let payload: String = laravel::db::default_connection()
            .map_err(text)?
            .table("d2_jobs")
            .order_by("id")
            .value("payload")
            .await
            .map_err(text)?
            .ok_or_else(|| "missing dispatched job payload".to_owned())?;
        let delivered = laravel::queue::process_delivery("workers", "default", payload, 1)
            .await
            .map_err(text)?;
        check(
            delivered.outcome == JobOutcome::Succeeded && delivered.action == DeliveryAction::Ack,
            || format!("unexpected push delivery result: {delivered:?}"),
        )?;
        check(log.all().iter().any(|entry| entry == "pushed"), || {
            format!("pushed job did not run: {:?}", log.all())
        })?;
        Ok(())
    })
    .await
}
