//! Shared D2 queue suite exercising `laravel_queue`'s database driver and tick-based worker
//! (`work_tick`), retries, `failed_jobs`, batches, and push-delivery (`process_delivery`) over real
//! platform SQL transports: Spin SQLite, `laravel-wasi` host SQLite, and Cloudflare D1.

use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::config::Env;
use laravel::config::database::ConnectionConfig as DbConfig;
use laravel::config::queue::{
    ConnectionConfig as QueueConfig, DatabaseBatches, DatabaseFailedJobs, DatabaseQueue, FailedJobs,
};
use laravel::container::Inject;
use laravel::queue::events::JobOutcome;
use laravel::queue::{Attempt, BatchId, DeliveryAction, Queueable, TickOptions, callback, job};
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

/// Fails for good until the log says it's repaired. Then it succeeds and adds a job to its chain.
#[derive(Queueable)]
struct SuiteBrokenJob;

#[job(name = "d2.suite.broken")]
impl SuiteBrokenJob {
    async fn handle(self, log: Inject<Log>, attempt: &Attempt) -> laravel::Result<()> {
        if !log.all().contains(&"repaired".to_owned()) {
            return Err(laravel::abort_with(500, "broken"));
        }
        attempt.append_to_chain([SuiteRecordJob { label: "added".into() }]);
        Ok(())
    }
}

#[derive(Queueable)]
struct SuiteBatchNote;

#[callback]
impl SuiteBatchNote {
    async fn then(self, log: Inject<Log>) {
        log.push("then");
    }

    async fn catch(self, _error: &laravel::Error, log: Inject<Log>) {
        log.push("catch");
    }

    async fn finally(self, log: Inject<Log>) {
        log.push("finally");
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
    (
        "queue-d2 batches count their jobs through failures and retries",
        |cfg| Box::pin(batches_count_their_jobs(cfg)),
    ),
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
            config.queue.batches = DatabaseBatches::new()
                .table("d2_job_batches")
                .jobs_table("d2_job_batch_jobs");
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
        SuiteRecordJob { label: "second".into() }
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
        check(
            first.processed == 1 && first.failed == 0 && first.remaining_hint,
            || format!("unexpected first tick: {first:?}"),
        )?;

        let second = laravel::queue::work_tick(TickOptions::default()).await.map_err(text)?;
        check(
            second.processed == 1 && second.failed == 0 && !second.remaining_hint,
            || format!("unexpected second tick: {second:?}"),
        )?;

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
        SuiteRecordJob { label: "pushed".into() }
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

async fn reset_batch_tables(cfg: &QueueSuiteConfig) -> Result<(), String> {
    for sql in [
        "DROP TABLE IF EXISTS d2_job_batches",
        "DROP TABLE IF EXISTS d2_job_batch_jobs",
        "CREATE TABLE d2_job_batches (
            id VARCHAR(36) PRIMARY KEY,
            name VARCHAR(255),
            total_jobs INTEGER NOT NULL,
            pending_jobs INTEGER NOT NULL,
            failed_jobs INTEGER NOT NULL,
            options TEXT NOT NULL,
            created_at TIMESTAMP(6) NOT NULL,
            cancelled_at TIMESTAMP(6),
            finished_at TIMESTAMP(6)
        )",
        "CREATE TABLE d2_job_batch_jobs (
            batch_id VARCHAR(36) NOT NULL,
            job_id VARCHAR(36) NOT NULL,
            status VARCHAR(16) NOT NULL,
            PRIMARY KEY (batch_id, job_id)
        )",
    ] {
        cfg.transport.execute(sql, &[]).await.map_err(text)?;
    }
    Ok(())
}

/// Checks the batch's total, pending, and failed jobs, and whether it's finished.
async fn check_batch(id: BatchId, when: &str, expected: (u64, u64, u64, bool)) -> Result<(), String> {
    let batch = laravel::queue::find_batch(id)
        .await
        .map_err(text)?
        .ok_or_else(|| "the batch is gone".to_owned())?;
    let found = (
        batch.total_jobs(),
        batch.pending_jobs(),
        batch.failed_jobs(),
        batch.is_finished(),
    );
    check(found == expected, || {
        format!("{when}, the batch counts {found:?} instead of {expected:?}")
    })
}

async fn batches_count_their_jobs(cfg: &QueueSuiteConfig) -> Result<(), String> {
    reset_queue_tables(cfg).await?;
    reset_batch_tables(cfg).await?;
    let (app, log) = build_app(cfg);
    app.scope(async || -> Result<(), String> {
        let rest: Vec<_> = (0..100)
            .map(|label| SuiteRecordJob {
                label: label.to_string(),
            })
            .collect();
        let id = laravel::queue::batch([laravel::queue::chain(SuiteBrokenJob).then(rest)])
            .allow_failures()
            .then(SuiteBatchNote)
            .catch(SuiteBatchNote)
            .finally(SuiteBatchNote)
            .await
            .map_err(text)?;
        let jobs = laravel::db::default_connection().map_err(text)?.table("d2_jobs");
        let payload: String = jobs
            .clone()
            .value("payload")
            .await
            .map_err(text)?
            .ok_or_else(|| "missing dispatched job payload".to_owned())?;
        jobs.delete().await.map_err(text)?;
        let deliver = async || {
            laravel::queue::process_delivery("database", "default", payload.clone(), 1)
                .await
                .map_err(text)
        };

        // The first job fails for good and skips the rest of its chain, more jobs than one statement
        // to D1 can name. Its retry brings them back, and it adds a job.
        deliver().await?;
        check_batch(id, "after a failure", (101, 1, 1, true)).await?;
        log.push("repaired");
        deliver().await?;
        check_batch(id, "after the retry", (102, 101, 0, false)).await?;

        let tick = laravel::queue::work_tick(TickOptions {
            max_jobs: 110,
            max_time_ms: 20_000,
            ..Default::default()
        })
        .await
        .map_err(text)?;
        check(
            tick.processed == 101 && tick.failed == 0 && !tick.remaining_hint,
            || format!("unexpected batch tick: {tick:?}"),
        )?;
        check_batch(id, "after every job", (102, 0, 0, true)).await?;

        let mut entries = log.all();
        entries.retain(|entry| entry.parse::<u32>().is_err());
        check(
            entries == ["catch", "finally", "repaired", "added", "then", "finally"],
            || format!("unexpected batch callbacks: {entries:?}"),
        )
    })
    .await
}
