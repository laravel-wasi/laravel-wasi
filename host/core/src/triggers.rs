//! Host-driven background triggers for queue polling (`POST /__laravel/queue/work`) and
//! scheduled tasks (`POST /__laravel/schedule/run`), per `docs/contracts.md` sections 2.2, 2.3,
//! and 3.
//!
//! When configured in [`crate::Options::triggers`] (populated from `[queue]` and `[schedule]` in
//! `laravel.toml`), [`Host::serve`] runs lightweight background loops that dispatch signed
//! loopback requests directly to the served component and stop cleanly on shutdown.

use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::StatusCode;
use http_body_util::BodyExt as _;
use tokio::sync::watch;
use tokio::task::JoinSet;
use wasmtime::error::Context as _;

use crate::{Host, console};

/// Reserved route for bounded queue worker ticks.
pub const QUEUE_WORK: &str = "/__laravel/queue/work";
/// Reserved route for scheduled task ticks.
pub const SCHEDULE_RUN: &str = "/__laravel/schedule/run";

/// Minimum interval enforced on background loops to prevent zero-duration panics or busy loops.
const MIN_INTERVAL: Duration = Duration::from_millis(10);

/// Background triggers enabled on a [`Host`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TriggersConfig {
    /// Periodic queue worker polling (`POST /__laravel/queue/work`).
    pub queue: Option<QueueTrigger>,
    /// Periodic scheduler tick (`POST /__laravel/schedule/run`).
    pub schedule: Option<ScheduleTrigger>,
}

impl TriggersConfig {
    /// Whether at least one background trigger is enabled.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.queue.is_some() || self.schedule.is_some()
    }
}

/// Configuration for the host's queue polling trigger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueTrigger {
    /// Wait time between idle ticks.
    pub poll_interval: Duration,
    /// Maximum jobs processed per tick.
    pub max_jobs: u32,
    /// Maximum wall-clock budget per tick in milliseconds.
    pub max_time_ms: u64,
    /// Optional queue connection name (falls back to the app default when `None`).
    pub connection: Option<String>,
    /// Optional queue names to poll (falls back to the app default when empty).
    pub queues: Vec<String>,
}

impl Default for QueueTrigger {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(1),
            max_jobs: 10,
            max_time_ms: 20_000,
            connection: None,
            queues: Vec::new(),
        }
    }
}

/// Configuration for the host's scheduler trigger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduleTrigger {
    /// Interval between `/__laravel/schedule/run` ticks (default 60s).
    pub tick_interval: Duration,
}

impl Default for ScheduleTrigger {
    fn default() -> Self {
        Self {
            tick_interval: Duration::from_secs(60),
        }
    }
}

/// Parsed response from `POST /__laravel/queue/work`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueTickReport {
    pub processed: u64,
    pub failed: u64,
    pub remaining_hint: bool,
    pub elapsed_ms: u64,
}

/// Parsed response from `POST /__laravel/schedule/run`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduleTickReport {
    pub due: u64,
    pub ran: u64,
    pub skipped_locked: u64,
    pub failed: u64,
    pub elapsed_ms: u64,
}

/// Runs one signed `POST /__laravel/queue/work` tick against `host`.
///
/// # Errors
///
/// When the guest has no signing key, the route returns a non-200 status, or the response body is
/// not a valid queue tick report.
pub async fn queue_work_tick(
    host: &Host,
    trigger: &QueueTrigger,
) -> wasmtime::Result<QueueTickReport> {
    let key = console::signing_key(&host.handler.state().options.env)?;
    queue_work_tick_with_key(host, &key, trigger).await
}

async fn queue_work_tick_with_key(
    host: &Host,
    key: &[u8],
    trigger: &QueueTrigger,
) -> wasmtime::Result<QueueTickReport> {
    let body = queue_request_body(trigger);
    let request = console::signed_post(key, QUEUE_WORK, body, "localhost")?;
    let response = host
        .respond(request, SocketAddr::from(([127, 0, 0, 1], 0)))
        .await;
    let (parts, body) = response.into_parts();
    let bytes = body
        .collect()
        .await
        .map_err(|error| wasmtime::format_err!("queue tick response cut short: {error}"))?
        .to_bytes();
    parse_queue_report(parts.status, &bytes)
}

/// Runs one signed `POST /__laravel/schedule/run` tick against `host`.
///
/// When `now_unix_ms` is `None`, the guest uses its own `Clock::now_unix_millis()`.
///
/// # Errors
///
/// When the guest has no signing key, the route returns a non-200 status, or the response body is
/// not a valid schedule tick report.
pub async fn schedule_run_tick(
    host: &Host,
    now_unix_ms: Option<i64>,
) -> wasmtime::Result<ScheduleTickReport> {
    let key = console::signing_key(&host.handler.state().options.env)?;
    schedule_run_tick_with_key(host, &key, now_unix_ms).await
}

async fn schedule_run_tick_with_key(
    host: &Host,
    key: &[u8],
    now_unix_ms: Option<i64>,
) -> wasmtime::Result<ScheduleTickReport> {
    let body = schedule_request_body(now_unix_ms);
    let request = console::signed_post(key, SCHEDULE_RUN, body, "localhost")?;
    let response = host
        .respond(request, SocketAddr::from(([127, 0, 0, 1], 0)))
        .await;
    let (parts, body) = response.into_parts();
    let bytes = body
        .collect()
        .await
        .map_err(|error| wasmtime::format_err!("schedule tick response cut short: {error}"))?
        .to_bytes();
    parse_schedule_report(parts.status, &bytes)
}

fn queue_request_body(trigger: &QueueTrigger) -> Vec<u8> {
    let mut map = serde_json::Map::new();
    if let Some(connection) = &trigger.connection {
        map.insert(
            "connection".to_owned(),
            serde_json::Value::String(connection.clone()),
        );
    }
    if !trigger.queues.is_empty() {
        map.insert(
            "queues".to_owned(),
            serde_json::Value::Array(
                trigger
                    .queues
                    .iter()
                    .cloned()
                    .map(serde_json::Value::String)
                    .collect(),
            ),
        );
    }
    map.insert(
        "max_jobs".to_owned(),
        serde_json::Value::from(trigger.max_jobs),
    );
    map.insert(
        "max_time_ms".to_owned(),
        serde_json::Value::from(trigger.max_time_ms),
    );
    serde_json::to_vec(&serde_json::Value::Object(map)).expect("JSON object always serializes")
}

fn schedule_request_body(now_unix_ms: Option<i64>) -> Vec<u8> {
    match now_unix_ms {
        Some(ms) => serde_json::to_vec(&serde_json::json!({ "now_unix_ms": ms }))
            .expect("JSON object always serializes"),
        None => b"{}".to_vec(),
    }
}

fn check_trigger_status(route: &str, status: StatusCode, body: &[u8]) -> wasmtime::Result<()> {
    if status == StatusCode::OK {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(body);
    let detail = detail.trim();
    if detail.is_empty() {
        wasmtime::bail!("`{route}` returned {status}");
    }
    wasmtime::bail!("`{route}` returned {status}: {detail}");
}

fn parse_queue_report(status: StatusCode, body: &[u8]) -> wasmtime::Result<QueueTickReport> {
    check_trigger_status(QUEUE_WORK, status, body)?;
    let value: serde_json::Value = serde_json::from_slice(body)
        .context("`/__laravel/queue/work` did not return valid JSON")?;
    Ok(QueueTickReport {
        processed: value["processed"]
            .as_u64()
            .context("missing integer `processed` in queue tick report")?,
        failed: value["failed"]
            .as_u64()
            .context("missing integer `failed` in queue tick report")?,
        remaining_hint: value["remaining_hint"]
            .as_bool()
            .context("missing boolean `remaining_hint` in queue tick report")?,
        elapsed_ms: value["elapsed_ms"]
            .as_u64()
            .context("missing integer `elapsed_ms` in queue tick report")?,
    })
}

fn parse_schedule_report(status: StatusCode, body: &[u8]) -> wasmtime::Result<ScheduleTickReport> {
    check_trigger_status(SCHEDULE_RUN, status, body)?;
    let value: serde_json::Value = serde_json::from_slice(body)
        .context("`/__laravel/schedule/run` did not return valid JSON")?;
    Ok(ScheduleTickReport {
        due: value["due"]
            .as_u64()
            .context("missing integer `due` in schedule tick report")?,
        ran: value["ran"]
            .as_u64()
            .context("missing integer `ran` in schedule tick report")?,
        skipped_locked: value["skipped_locked"]
            .as_u64()
            .context("missing integer `skipped_locked` in schedule tick report")?,
        failed: value["failed"]
            .as_u64()
            .context("missing integer `failed` in schedule tick report")?,
        elapsed_ms: value["elapsed_ms"]
            .as_u64()
            .context("missing integer `elapsed_ms` in schedule tick report")?,
    })
}

/// Running background trigger loops owned by [`Host::serve`].
pub(crate) struct TriggerGuard {
    stop: watch::Sender<bool>,
    tasks: JoinSet<()>,
}

impl TriggerGuard {
    /// Starts configured queue and schedule loops for `host`.
    ///
    /// Returns immediately with no spawned tasks when neither trigger is enabled.
    ///
    /// # Errors
    ///
    /// When triggers are enabled but the guest has neither `LARAVEL_WASI_INTERNAL_KEY` nor
    /// `APP_KEY` configured to sign internal route requests.
    pub(crate) fn spawn(host: &Host) -> wasmtime::Result<Self> {
        let (stop, rx) = watch::channel(false);
        let triggers = &host.handler.state().options.triggers;
        if !triggers.is_enabled() {
            return Ok(Self {
                stop,
                tasks: JoinSet::new(),
            });
        }
        let key = console::signing_key(&host.handler.state().options.env)?;
        let mut tasks = JoinSet::new();

        if let Some(queue) = triggers.queue.clone() {
            let host = host.clone();
            let key = key.clone();
            let rx = rx.clone();
            tasks.spawn(run_queue_loop(host, key, queue, rx));
        }

        if let Some(schedule) = triggers.schedule.clone() {
            let host = host.clone();
            tasks.spawn(run_schedule_loop(host, key, schedule, rx));
        }

        Ok(Self { stop, tasks })
    }

    /// Signals all trigger loops to stop starting new ticks immediately.
    pub(crate) fn signal_stop(&self) {
        let _ = self.stop.send(true);
    }

    /// Signals all trigger loops to stop and waits up to `limit` for any in-flight tick to finish.
    /// Any trigger task still running after `limit` is aborted so it cannot outlive shutdown.
    pub(crate) async fn shutdown(mut self, limit: Duration) {
        self.signal_stop();
        if self.tasks.is_empty() {
            return;
        }
        let wait_all = async { while self.tasks.join_next().await.is_some() {} };
        if tokio::time::timeout(limit, wait_all).await.is_err() {
            self.tasks.abort_all();
            while self.tasks.join_next().await.is_some() {}
            tracing::warn!(
                "background triggers were still in flight {limit:?} after shutdown started, and were aborted"
            );
        }
    }
}

async fn run_queue_loop(
    host: Host,
    key: Vec<u8>,
    trigger: QueueTrigger,
    mut stop: watch::Receiver<bool>,
) {
    let interval = trigger.poll_interval.max(MIN_INTERVAL);
    tracing::info!(
        poll_interval_ms = interval.as_millis(),
        max_jobs = trigger.max_jobs,
        max_time_ms = trigger.max_time_ms,
        "started host queue polling trigger"
    );
    loop {
        if *stop.borrow() {
            break;
        }
        let drain_again = match queue_work_tick_with_key(&host, &key, &trigger).await {
            Ok(report) => {
                if report.processed > 0 || report.failed > 0 {
                    tracing::info!(
                        processed = report.processed,
                        failed = report.failed,
                        remaining_hint = report.remaining_hint,
                        elapsed_ms = report.elapsed_ms,
                        "queue worker tick completed"
                    );
                } else {
                    tracing::debug!(elapsed_ms = report.elapsed_ms, "queue worker tick idle");
                }
                report.remaining_hint && report.processed > 0
            }
            Err(error) => {
                tracing::warn!("queue worker tick failed: {error:#}");
                false
            }
        };
        if drain_again {
            tokio::task::yield_now().await;
            continue;
        }
        tokio::select! {
            () = tokio::time::sleep(interval) => {}
            _ = stop.changed() => break,
        }
    }
}

fn current_utc_minute() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    i64::try_from(secs / 60).unwrap_or(i64::MAX)
}

/// Returns `Some(minute * 60_000)` if `now_minute` has not been ticked yet, updating `last_minute`.
/// Prevents sub-minute `tick_interval` values from firing duplicate schedule runs in the same minute.
fn next_schedule_minute_ms(last_minute: &mut Option<i64>, now_minute: i64) -> Option<i64> {
    if *last_minute == Some(now_minute) {
        return None;
    }
    *last_minute = Some(now_minute);
    now_minute.checked_mul(60_000)
}

async fn run_schedule_loop(
    host: Host,
    key: Vec<u8>,
    trigger: ScheduleTrigger,
    mut stop: watch::Receiver<bool>,
) {
    let period = trigger.tick_interval.max(MIN_INTERVAL);
    tracing::info!(
        tick_interval_secs = period.as_secs(),
        "started host schedule trigger"
    );
    let mut interval = tokio::time::interval(period);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_minute: Option<i64> = None;
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = interval.tick() => {}
        }
        if *stop.borrow() {
            break;
        }
        let Some(now_unix_ms) = next_schedule_minute_ms(&mut last_minute, current_utc_minute())
        else {
            continue;
        };
        match schedule_run_tick_with_key(&host, &key, Some(now_unix_ms)).await {
            Ok(report) => {
                if report.due > 0 || report.failed > 0 {
                    tracing::info!(
                        due = report.due,
                        ran = report.ran,
                        skipped_locked = report.skipped_locked,
                        failed = report.failed,
                        elapsed_ms = report.elapsed_ms,
                        "schedule tick completed"
                    );
                } else {
                    tracing::debug!(elapsed_ms = report.elapsed_ms, "schedule tick idle");
                }
            }
            Err(error) => {
                tracing::warn!("schedule tick failed: {error:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_request_body_omits_default_connection_and_queues() {
        let trigger = QueueTrigger::default();
        let json: serde_json::Value =
            serde_json::from_slice(&queue_request_body(&trigger)).expect("valid json");
        assert_eq!(
            json,
            serde_json::json!({
                "max_jobs": 10,
                "max_time_ms": 20_000,
            })
        );
    }

    #[test]
    fn queue_request_body_includes_explicit_connection_and_queues() {
        let trigger = QueueTrigger {
            poll_interval: Duration::from_millis(250),
            max_jobs: 5,
            max_time_ms: 5_000,
            connection: Some("database".into()),
            queues: vec!["high".into(), "default".into()],
        };
        let json: serde_json::Value =
            serde_json::from_slice(&queue_request_body(&trigger)).expect("valid json");
        assert_eq!(
            json,
            serde_json::json!({
                "connection": "database",
                "queues": ["high", "default"],
                "max_jobs": 5,
                "max_time_ms": 5_000,
            })
        );
    }

    #[test]
    fn schedule_request_body_handles_optional_now() {
        assert_eq!(schedule_request_body(None), b"{}");
        let json: serde_json::Value =
            serde_json::from_slice(&schedule_request_body(Some(1_767_226_500_000)))
                .expect("valid json");
        assert_eq!(
            json,
            serde_json::json!({ "now_unix_ms": 1_767_226_500_000i64 })
        );
    }

    #[test]
    fn parse_reports_and_errors() {
        let queue = parse_queue_report(
            StatusCode::OK,
            br#"{"processed":3,"failed":1,"remaining_hint":true,"elapsed_ms":42}"#,
        )
        .expect("queue report");
        assert_eq!(
            queue,
            QueueTickReport {
                processed: 3,
                failed: 1,
                remaining_hint: true,
                elapsed_ms: 42,
            }
        );

        let schedule = parse_schedule_report(
            StatusCode::OK,
            br#"{"due":2,"ran":1,"skipped_locked":1,"failed":0,"elapsed_ms":17}"#,
        )
        .expect("schedule report");
        assert_eq!(
            schedule,
            ScheduleTickReport {
                due: 2,
                ran: 1,
                skipped_locked: 1,
                failed: 0,
                elapsed_ms: 17,
            }
        );

        let err = parse_queue_report(StatusCode::UNAUTHORIZED, b"bad sig").unwrap_err();
        assert!(err.to_string().contains("401"));
        assert!(err.to_string().contains("bad sig"));
    }

    #[test]
    fn schedule_loop_deduplicates_within_same_utc_minute() {
        let mut last = None;
        assert_eq!(next_schedule_minute_ms(&mut last, 1_000), Some(60_000_000));
        assert_eq!(next_schedule_minute_ms(&mut last, 1_000), None);
        assert_eq!(next_schedule_minute_ms(&mut last, 1_001), Some(60_060_000));
        assert_eq!(next_schedule_minute_ms(&mut last, 1_001), None);
    }

    #[tokio::test]
    async fn shutdown_aborts_stuck_trigger_tasks_after_partial_drain() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (stop, mut rx) = watch::channel(false);
        let fast_stopped = Arc::new(AtomicBool::new(false));
        let fast_flag = Arc::clone(&fast_stopped);
        let stuck_completed = Arc::new(AtomicBool::new(false));
        let stuck_flag = Arc::clone(&stuck_completed);

        let mut tasks = JoinSet::new();
        tasks.spawn(async move {
            let _ = rx.changed().await;
            fast_flag.store(true, Ordering::SeqCst);
        });
        tasks.spawn(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            stuck_flag.store(true, Ordering::SeqCst);
        });

        let guard = TriggerGuard { stop, tasks };
        guard.shutdown(Duration::from_millis(20)).await;
        assert!(fast_stopped.load(Ordering::SeqCst));
        assert!(!stuck_completed.load(Ordering::SeqCst));
    }
}
