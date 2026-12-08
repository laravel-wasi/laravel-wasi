//! Kubernetes lifecycle, health/readiness probes, Prometheus metrics, JSON access logging,
//! and cgroup-aware thread sizing for `laravel-wasi-server`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, Semaphore};
use wasmtime::Result;

const MAX_ADMIN_CONNECTIONS: usize = 64;
const MAX_ADMIN_CONNECTIONS_PER_IP: usize = 8;
const ADMIN_IO_TIMEOUT: Duration = Duration::from_secs(2);

const HISTOGRAM_BOUNDS_US: [u64; 12] = [
    500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000, 500_000, 1_000_000,
    5_000_000,
];
const HISTOGRAM_LABELS: [&str; 12] = [
    "0.0005", "0.001", "0.0025", "0.005", "0.01", "0.025", "0.05", "0.1", "0.25", "0.5", "1", "5",
];

/// Format for optional per-request access logs written to `stderr`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LogFormat {
    /// Disable access logging (zero overhead on the request path).
    #[default]
    Off,
    /// Emit one structured JSON line per completed request (including `traceparent` when present).
    Json,
}

/// Whether Prometheus counters and histograms are tracked per request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricsMode {
    /// Skip request/error/duration updates (zero atomic overhead on benchmarks).
    Disabled,
    /// Record request, status class, and latency histogram metrics for `/metrics`.
    Enabled,
}

/// Wire transport protocol recorded in Prometheus `laravel_wasi_requests_by_protocol_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestProtocol {
    Http1,
    Https1,
    H2,
    H3,
}

/// Shared runtime health, graceful-shutdown state, and Prometheus metrics.
#[derive(Debug)]
pub struct RuntimeState {
    ready: AtomicBool,
    draining: AtomicBool,
    finished: AtomicBool,
    in_flight: AtomicUsize,
    requests_total: AtomicU64,
    requests_http1: AtomicU64,
    requests_https1: AtomicU64,
    requests_h2: AtomicU64,
    requests_h3: AtomicU64,
    compressed_br: AtomicU64,
    compressed_gzip: AtomicU64,
    tls_reloads_ok: AtomicU64,
    tls_reloads_err: AtomicU64,
    tls_reload_ts_secs: AtomicU64,
    responses_4xx: AtomicU64,
    responses_5xx: AtomicU64,
    access_logs_dropped: AtomicU64,
    duration_buckets: [AtomicU64; 13],
    duration_sum_us: AtomicU64,
    duration_count: AtomicU64,
    worker_threads: usize,
    track_metrics: bool,
    drain_started: Mutex<Option<std::time::Instant>>,
    shutdown: Notify,
    drained: Notify,
    finished_notify: Notify,
}

impl RuntimeState {
    /// Creates a new runtime state with `ready = false` until all workers have bound.
    pub fn new(worker_threads: usize, metrics: MetricsMode) -> Arc<Self> {
        Arc::new(Self {
            ready: AtomicBool::new(false),
            draining: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            in_flight: AtomicUsize::new(0),
            requests_total: AtomicU64::new(0),
            requests_http1: AtomicU64::new(0),
            requests_https1: AtomicU64::new(0),
            requests_h2: AtomicU64::new(0),
            requests_h3: AtomicU64::new(0),
            compressed_br: AtomicU64::new(0),
            compressed_gzip: AtomicU64::new(0),
            tls_reloads_ok: AtomicU64::new(0),
            tls_reloads_err: AtomicU64::new(0),
            tls_reload_ts_secs: AtomicU64::new(0),
            responses_4xx: AtomicU64::new(0),
            responses_5xx: AtomicU64::new(0),
            access_logs_dropped: AtomicU64::new(0),
            duration_buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            duration_sum_us: AtomicU64::new(0),
            duration_count: AtomicU64::new(0),
            worker_threads,
            track_metrics: metrics == MetricsMode::Enabled,
            drain_started: Mutex::new(None),
            shutdown: Notify::new(),
            drained: Notify::new(),
            finished_notify: Notify::new(),
        })
    }

    /// Returns whether per-request Prometheus metrics are enabled.
    #[inline]
    pub(crate) fn tracks_metrics(&self) -> bool {
        self.track_metrics
    }

    /// Marks the server ready to receive Kubernetes traffic (`/readyz` = 200).
    pub fn set_ready(&self) {
        self.ready.store(true, Ordering::Release);
    }

    /// Returns whether the server is ready and not draining.
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire) && !self.draining.load(Ordering::Acquire)
    }

    /// Returns whether graceful shutdown has started.
    #[inline]
    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::Acquire)
    }

    /// Returns whether all worker threads have finished shutting down.
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// Marks all workers finished, allowing the admin server to exit cleanly after drain.
    pub fn mark_finished(&self) {
        if !self.finished.swap(true, Ordering::AcqRel) {
            self.finished_notify.notify_waiters();
        }
    }

    /// Waits until all workers have finished shutting down.
    pub async fn notified_finished(&self) {
        let notified = self.finished_notify.notified();
        if self.is_finished() {
            return;
        }
        notified.await;
    }

    /// Initiates graceful shutdown: flips `/readyz` to 503 and wakes workers.
    pub fn begin_drain(&self) {
        if !self.draining.swap(true, Ordering::AcqRel) {
            *self
                .drain_started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(std::time::Instant::now());
            self.shutdown.notify_waiters();
            if self.in_flight.load(Ordering::Acquire) == 0 {
                self.drained.notify_waiters();
            }
        }
    }

    /// Waits until graceful shutdown is requested.
    pub async fn notified_shutdown(&self) {
        let notified = self.shutdown.notified();
        if self.is_draining() {
            return;
        }
        notified.await;
    }

    /// Returns the remaining graceful-drain budget from when `begin_drain()` was called.
    pub(crate) fn remaining_drain(&self, timeout: Duration) -> Duration {
        self.drain_started
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map_or(timeout, |started| timeout.saturating_sub(started.elapsed()))
    }

    /// Waits until all in-flight requests finish or the shared shutdown deadline elapses.
    ///
    /// Computes the remaining budget from when `begin_drain()` was called so synchronous guest
    /// work that delays a worker's return to the event loop cannot extend the pod's drain window.
    /// Returns the number of requests still in flight (`0` on clean drain).
    pub async fn wait_drained(&self, timeout: Duration) -> usize {
        let remaining = self.remaining_drain(timeout);
        if !remaining.is_zero() {
            let _ = tokio::time::timeout(remaining, async {
                loop {
                    let notified = self.drained.notified();
                    if self.in_flight.load(Ordering::Acquire) == 0 {
                        return;
                    }
                    notified.await;
                }
            })
            .await;
        }
        self.in_flight.load(Ordering::Acquire)
    }

    /// Tracks one active request; decrements `in_flight` on drop.
    #[inline]
    pub(crate) fn track_in_flight(self: &Arc<Self>) -> InFlightGuard {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        InFlightGuard {
            state: Arc::clone(self),
        }
    }

    /// Records one completed HTTP request, status class, and duration when metrics are enabled.
    #[cfg(test)]
    #[inline]
    pub(crate) fn record_completed(&self, status: u16, elapsed: Option<Duration>) {
        self.record_completed_protocol(status, elapsed, RequestProtocol::Http1);
    }

    /// Records one completed HTTP request with its transport protocol when metrics are enabled.
    #[inline]
    pub(crate) fn record_completed_protocol(
        &self,
        status: u16,
        elapsed: Option<Duration>,
        protocol: RequestProtocol,
    ) {
        if !self.track_metrics {
            return;
        }
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        match protocol {
            RequestProtocol::Http1 => {
                self.requests_http1.fetch_add(1, Ordering::Relaxed);
            }
            RequestProtocol::Https1 => {
                self.requests_https1.fetch_add(1, Ordering::Relaxed);
            }
            RequestProtocol::H2 => {
                self.requests_h2.fetch_add(1, Ordering::Relaxed);
            }
            RequestProtocol::H3 => {
                self.requests_h3.fetch_add(1, Ordering::Relaxed);
            }
        }
        match status {
            400..=499 => {
                self.responses_4xx.fetch_add(1, Ordering::Relaxed);
            }
            500..=599 => {
                self.responses_5xx.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
        if let Some(elapsed) = elapsed {
            let us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
            let idx = HISTOGRAM_BOUNDS_US
                .iter()
                .position(|&bound| us <= bound)
                .unwrap_or(HISTOGRAM_BOUNDS_US.len());
            self.duration_buckets[idx].fetch_add(1, Ordering::Relaxed);
            self.duration_sum_us.fetch_add(us, Ordering::Relaxed);
            self.duration_count.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Records one dynamically compressed response (`br` or `gzip`) when metrics are enabled.
    #[inline]
    pub(crate) fn record_compressed(&self, encoding: crate::compress::Encoding) {
        if !self.track_metrics {
            return;
        }
        match encoding {
            crate::compress::Encoding::Brotli => {
                self.compressed_br.fetch_add(1, Ordering::Relaxed);
            }
            crate::compress::Encoding::Gzip => {
                self.compressed_gzip.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Records the outcome of a TLS certificate hot-reload attempt (`SIGHUP` or poll).
    pub(crate) fn record_tls_reload(&self, ok: bool) {
        if ok {
            self.tls_reloads_ok.fetch_add(1, Ordering::Relaxed);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            self.tls_reload_ts_secs.store(now, Ordering::Relaxed);
        } else {
            self.tls_reloads_err.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Records a dropped access-log line (when the bounded log queue is full).
    pub(crate) fn record_access_log_dropped(&self) {
        self.access_logs_dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// Formats metrics in Prometheus text exposition format (version 0.0.4).
    pub fn render_prometheus(&self) -> String {
        let ready = u8::from(self.is_ready());
        let draining = u8::from(self.is_draining());
        let in_flight = self.in_flight.load(Ordering::Relaxed);
        let requests = self.requests_total.load(Ordering::Relaxed);
        let req_http1 = self.requests_http1.load(Ordering::Relaxed);
        let req_https1 = self.requests_https1.load(Ordering::Relaxed);
        let req_h2 = self.requests_h2.load(Ordering::Relaxed);
        let req_h3 = self.requests_h3.load(Ordering::Relaxed);
        let comp_br = self.compressed_br.load(Ordering::Relaxed);
        let comp_gzip = self.compressed_gzip.load(Ordering::Relaxed);
        let tls_ok = self.tls_reloads_ok.load(Ordering::Relaxed);
        let tls_err = self.tls_reloads_err.load(Ordering::Relaxed);
        let tls_ts = self.tls_reload_ts_secs.load(Ordering::Relaxed);
        let errors_4xx = self.responses_4xx.load(Ordering::Relaxed);
        let errors_5xx = self.responses_5xx.load(Ordering::Relaxed);
        let logs_dropped = self.access_logs_dropped.load(Ordering::Relaxed);
        let mut out = String::with_capacity(2048);
        let _ = writeln!(
            out,
            "# HELP laravel_wasi_ready Whether the server is ready to serve traffic (1 = ready, 0 = not ready).\n\
             # TYPE laravel_wasi_ready gauge\n\
             laravel_wasi_ready {ready}\n\
             # HELP laravel_wasi_draining Whether graceful shutdown drain is active (1 = draining, 0 = normal).\n\
             # TYPE laravel_wasi_draining gauge\n\
             laravel_wasi_draining {draining}\n\
             # HELP laravel_wasi_in_flight_requests Number of HTTP requests currently in flight.\n\
             # TYPE laravel_wasi_in_flight_requests gauge\n\
             laravel_wasi_in_flight_requests {in_flight}\n\
             # HELP laravel_wasi_requests_total Total HTTP requests handled since startup.\n\
             # TYPE laravel_wasi_requests_total counter\n\
             laravel_wasi_requests_total {requests}\n\
             # HELP laravel_wasi_requests_by_protocol_total Total HTTP requests handled per transport protocol.\n\
             # TYPE laravel_wasi_requests_by_protocol_total counter\n\
             laravel_wasi_requests_by_protocol_total{{protocol=\"http1\"}} {req_http1}\n\
             laravel_wasi_requests_by_protocol_total{{protocol=\"https1\"}} {req_https1}\n\
             laravel_wasi_requests_by_protocol_total{{protocol=\"h2\"}} {req_h2}\n\
             laravel_wasi_requests_by_protocol_total{{protocol=\"h3\"}} {req_h3}\n\
             # HELP laravel_wasi_compressed_responses_total Total dynamic responses compressed on the fly.\n\
             # TYPE laravel_wasi_compressed_responses_total counter\n\
             laravel_wasi_compressed_responses_total{{encoding=\"br\"}} {comp_br}\n\
             laravel_wasi_compressed_responses_total{{encoding=\"gzip\"}} {comp_gzip}\n\
             # HELP laravel_wasi_tls_cert_reloads_total Total TLS certificate hot-reload attempts.\n\
             # TYPE laravel_wasi_tls_cert_reloads_total counter\n\
             laravel_wasi_tls_cert_reloads_total{{result=\"ok\"}} {tls_ok}\n\
             laravel_wasi_tls_cert_reloads_total{{result=\"error\"}} {tls_err}\n\
             # HELP laravel_wasi_tls_cert_reload_timestamp_seconds Unix timestamp of the last successful TLS certificate reload.\n\
             # TYPE laravel_wasi_tls_cert_reload_timestamp_seconds gauge\n\
             laravel_wasi_tls_cert_reload_timestamp_seconds {tls_ts}\n\
             # HELP laravel_wasi_responses_4xx_total Total 4xx responses returned by the server.\n\
             # TYPE laravel_wasi_responses_4xx_total counter\n\
             laravel_wasi_responses_4xx_total {errors_4xx}\n\
             # HELP laravel_wasi_responses_5xx_total Total 5xx responses returned by the server.\n\
             # TYPE laravel_wasi_responses_5xx_total counter\n\
             laravel_wasi_responses_5xx_total {errors_5xx}\n\
             # HELP laravel_wasi_access_logs_dropped_total Total access log lines dropped due to a full log queue.\n\
             # TYPE laravel_wasi_access_logs_dropped_total counter\n\
             laravel_wasi_access_logs_dropped_total {logs_dropped}\n\
             # HELP laravel_wasi_worker_threads Number of SO_REUSEPORT worker threads.\n\
             # TYPE laravel_wasi_worker_threads gauge\n\
             laravel_wasi_worker_threads {}\n\
             # HELP laravel_wasi_request_duration_seconds HTTP request duration in seconds.\n\
             # TYPE laravel_wasi_request_duration_seconds histogram",
            self.worker_threads
        );
        let mut cumulative = 0u64;
        for (idx, label) in HISTOGRAM_LABELS.iter().enumerate() {
            cumulative += self.duration_buckets[idx].load(Ordering::Relaxed);
            let _ = writeln!(
                out,
                "laravel_wasi_request_duration_seconds_bucket{{le=\"{label}\"}} {cumulative}"
            );
        }
        cumulative += self.duration_buckets[HISTOGRAM_LABELS.len()].load(Ordering::Relaxed);
        let count = self.duration_count.load(Ordering::Relaxed).max(cumulative);
        let sum_us = self.duration_sum_us.load(Ordering::Relaxed);
        let whole_s = sum_us / 1_000_000;
        let frac_us = sum_us % 1_000_000;
        let _ = writeln!(
            out,
            "laravel_wasi_request_duration_seconds_bucket{{le=\"+Inf\"}} {count}\n\
             laravel_wasi_request_duration_seconds_sum {whole_s}.{frac_us:06}\n\
             laravel_wasi_request_duration_seconds_count {count}"
        );
        out
    }
}

pub(crate) struct InFlightGuard {
    state: Arc<RuntimeState>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let prev = self.state.in_flight.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 && self.state.is_draining() {
            self.state.drained.notify_waiters();
        }
    }
}

const ACCESS_LOG_QUEUE_CAPACITY: usize = 4096;

/// Non-blocking bounded-queue JSON access logger that writes lines to `stderr` on a dedicated
/// background thread so HTTP workers never block on a slow/full pipe.
#[derive(Clone, Debug)]
pub(crate) struct AccessLogger {
    tx: std::sync::mpsc::SyncSender<String>,
    state: Arc<RuntimeState>,
}

impl AccessLogger {
    /// Spawns a background writer thread draining up to [`ACCESS_LOG_QUEUE_CAPACITY`] queued log
    /// lines to `stderr`.
    pub(crate) fn spawn_stderr(state: Arc<RuntimeState>) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel::<String>(ACCESS_LOG_QUEUE_CAPACITY);
        let _ = std::thread::Builder::new()
            .name("laravel-access-log".into())
            .spawn(move || {
                let mut writer = std::io::stderr();
                for line in rx {
                    let _ = std::io::Write::write_all(&mut writer, line.as_bytes());
                    let _ = std::io::Write::write_all(&mut writer, b"\n");
                }
            });
        Self { tx, state }
    }

    /// Enqueues `line` without blocking; drops and counts the line if the queue is full.
    pub(crate) fn try_log(&self, line: String) {
        if self.tx.try_send(line).is_err() {
            self.state.record_access_log_dropped();
        }
    }
}

/// Extracts the W3C `traceparent` header value from raw HTTP/1.1 headers.
pub(crate) fn extract_traceparent(headers: &[u8]) -> Option<&str> {
    headers.split(|b| *b == b'\n').find_map(|line| {
        let line = std::str::from_utf8(line).ok()?;
        let (key, value) = line.split_once(':')?;
        key.trim()
            .eq_ignore_ascii_case("traceparent")
            .then(|| value.trim())
            .filter(|v| !v.is_empty())
    })
}

/// Formats one structured JSON access-log line (no trailing newline).
pub(crate) fn format_json_access_log(
    method: &[u8],
    target: &[u8],
    status: u16,
    elapsed: Duration,
    traceparent: Option<&str>,
    tenant: Option<&str>,
) -> String {
    let us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
    let whole_ms = us / 1_000;
    let frac_ms = us % 1_000;
    let mut out = String::with_capacity(160);
    out.push_str("{\"method\":\"");
    push_json_escaped(&mut out, &String::from_utf8_lossy(method));
    out.push_str("\",\"target\":\"");
    push_json_escaped(&mut out, &String::from_utf8_lossy(target));
    let _ = write!(
        out,
        "\",\"status\":{status},\"duration_ms\":{whole_ms}.{frac_ms:03}"
    );
    if let Some(tenant) = tenant {
        out.push_str(",\"tenant\":\"");
        push_json_escaped(&mut out, tenant);
        out.push('"');
    }
    if let Some(tp) = traceparent {
        out.push_str(",\"traceparent\":\"");
        push_json_escaped(&mut out, tp);
        out.push('"');
    }
    out.push('}');
    out
}

fn push_json_escaped(out: &mut String, input: &str) {
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
}

/// Detects the effective CPU thread count, honoring Linux cgroup v2/v1 CPU quotas and cpusets
/// when running inside a container, falling back to [`std::thread::available_parallelism`].
pub fn detect_threads() -> usize {
    if let Some(quota) = read_cgroup_v2_cpus().or_else(read_cgroup_v1_cpus) {
        let capped = match read_cpuset_cpus() {
            Some(cpuset) => quota.min(cpuset),
            None => quota,
        };
        return capped.max(1);
    }
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .max(1)
}

fn read_cpuset_cpus() -> Option<usize> {
    let content = std::fs::read_to_string("/sys/fs/cgroup/cpuset.cpus.effective")
        .or_else(|_| std::fs::read_to_string("/sys/fs/cgroup/cpuset/cpuset.cpus"))
        .ok()?;
    parse_cpuset_list(&content)
}

/// Parses a Linux cpuset list (e.g. `"0-3"`, `"0,2,4-5"`) into a CPU count.
pub(crate) fn parse_cpuset_list(content: &str) -> Option<usize> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut total = 0usize;
    for part in trimmed.split(',') {
        let part = part.trim();
        if let Some((start, end)) = part.split_once('-') {
            let start: usize = start.parse().ok()?;
            let end: usize = end.parse().ok()?;
            if end < start {
                return None;
            }
            total = total.checked_add(end - start + 1)?;
        } else {
            let _: usize = part.parse().ok()?;
            total = total.checked_add(1)?;
        }
    }
    (total > 0).then_some(total)
}

fn read_cgroup_v2_cpus() -> Option<usize> {
    let content = std::fs::read_to_string("/sys/fs/cgroup/cpu.max").ok()?;
    parse_cgroup_v2_cpu_max(&content)
}

fn read_cgroup_v1_cpus() -> Option<usize> {
    let quota = std::fs::read_to_string("/sys/fs/cgroup/cpu/cpu.cfs_quota_us").ok()?;
    let period = std::fs::read_to_string("/sys/fs/cgroup/cpu/cpu.cfs_period_us").ok()?;
    parse_cgroup_v1_quota(&quota, &period)
}

/// Parses Linux cgroup v2 `cpu.max` (`"<quota> <period>"` or `"max <period>"`).
pub(crate) fn parse_cgroup_v2_cpu_max(content: &str) -> Option<usize> {
    let mut parts = content.split_whitespace();
    let quota = parts.next()?;
    if quota == "max" {
        return None;
    }
    let quota: u64 = quota.parse().ok()?;
    let period: u64 = parts.next()?.parse().ok()?;
    if quota == 0 || period == 0 {
        return None;
    }
    let cpus = quota.div_ceil(period);
    usize::try_from(cpus).ok().map(|n| n.max(1))
}

/// Parses Linux cgroup v1 `cpu.cfs_quota_us` and `cpu.cfs_period_us`.
pub(crate) fn parse_cgroup_v1_quota(quota_str: &str, period_str: &str) -> Option<usize> {
    let quota: i64 = quota_str.trim().parse().ok()?;
    let period: i64 = period_str.trim().parse().ok()?;
    if quota <= 0 || period <= 0 {
        return None;
    }
    let quota = u64::try_from(quota).ok()?;
    let period = u64::try_from(period).ok()?;
    let cpus = quota.div_ceil(period);
    usize::try_from(cpus).ok().map(|n| n.max(1))
}

/// Waits for `SIGTERM` (on Unix) or `SIGINT` (`Ctrl+C`).
pub async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(signal) => Some(signal),
                Err(error) => {
                    eprintln!("failed to install SIGTERM handler: {error}");
                    None
                }
            };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = async {
                if let Some(signal) = sigterm.as_mut() {
                    signal.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

struct PeerSlots {
    counts: Mutex<HashMap<IpAddr, usize>>,
}

struct PeerSlotGuard {
    slots: Arc<PeerSlots>,
    ip: IpAddr,
}

impl PeerSlots {
    fn new() -> Self {
        Self {
            counts: Mutex::new(HashMap::new()),
        }
    }

    fn try_acquire(self: &Arc<Self>, ip: IpAddr) -> Option<PeerSlotGuard> {
        let mut counts = self
            .counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = counts.entry(ip).or_insert(0);
        if *entry >= MAX_ADMIN_CONNECTIONS_PER_IP {
            return None;
        }
        *entry += 1;
        Some(PeerSlotGuard {
            slots: Arc::clone(self),
            ip,
        })
    }
}

impl Drop for PeerSlotGuard {
    fn drop(&mut self) {
        let mut counts = self
            .slots
            .counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = counts.get_mut(&self.ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.ip);
            }
        }
    }
}

/// Runs the lightweight Kubernetes admin server (`/healthz`, `/livez`, `/readyz`, `/metrics`) on
/// `addr` until all workers finish shutting down.
#[allow(dead_code)]
pub async fn run_admin(addr: SocketAddr, state: Arc<RuntimeState>) -> Result<()> {
    let listener = TcpListener::bind(addr).await?;
    serve_admin_listener(listener, state).await
}

/// Serves the admin HTTP endpoints on a pre-bound `TcpListener` until all workers finish.
pub(crate) async fn serve_admin_listener(
    listener: TcpListener,
    state: Arc<RuntimeState>,
) -> Result<()> {
    let slots = Arc::new(Semaphore::new(MAX_ADMIN_CONNECTIONS));
    let per_ip = Arc::new(PeerSlots::new());
    loop {
        tokio::select! {
            () = state.notified_finished() => break,
            accepted = listener.accept() => {
                let (stream, peer) = accepted?;
                let Ok(permit) = Arc::clone(&slots).try_acquire_owned() else {
                    drop(stream);
                    continue;
                };
                let Some(peer_guard) = per_ip.try_acquire(peer.ip()) else {
                    drop(stream);
                    continue;
                };
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    let _permit = permit;
                    let _peer_guard = peer_guard;
                    let _ = tokio::time::timeout(ADMIN_IO_TIMEOUT, handle_admin_conn(stream, state)).await;
                });
            }
        }
    }
    Ok(())
}

async fn handle_admin_conn(mut stream: TcpStream, state: Arc<RuntimeState>) {
    let mut buf = [0u8; 2048];
    let mut len = 0usize;
    loop {
        if len >= buf.len() {
            break;
        }
        match stream.read(&mut buf[len..]).await {
            Ok(0) => break,
            Ok(n) => {
                len += n;
                if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") || buf[..len].contains(&b'\n') {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    if len == 0 {
        return;
    }
    let line = buf[..len].split(|&b| b == b'\n').next().unwrap_or(&[]);
    let mut parts = std::str::from_utf8(line).unwrap_or("").split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("");
    let path = raw_target.split('?').next().unwrap_or(raw_target);

    if method != "GET" && method != "HEAD" {
        let _ = stream
            .write_all(
                b"HTTP/1.1 405 Method Not Allowed\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            )
            .await;
        return;
    }

    let is_head = method == "HEAD";
    let (status_line, content_type, body): (&str, &str, String) = match path {
        "/healthz" | "/livez" => ("200 OK", "text/plain; charset=utf-8", "ok\n".into()),
        "/readyz" => {
            if state.is_ready() {
                ("200 OK", "text/plain; charset=utf-8", "ready\n".into())
            } else {
                (
                    "503 Service Unavailable",
                    "text/plain; charset=utf-8",
                    "not ready\n".into(),
                )
            }
        }
        "/metrics" => (
            "200 OK",
            "text/plain; version=0.0.4; charset=utf-8",
            state.render_prometheus(),
        ),
        _ => (
            "404 Not Found",
            "text/plain; charset=utf-8",
            "not found\n".into(),
        ),
    };

    let header = format!(
        "HTTP/1.1 {status_line}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    if !is_head {
        let _ = stream.write_all(body.as_bytes()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cgroup_v2_v1_and_cpuset() {
        assert_eq!(parse_cgroup_v2_cpu_max("200000 100000\n"), Some(2));
        assert_eq!(parse_cgroup_v2_cpu_max("150000 100000"), Some(2));
        assert_eq!(parse_cgroup_v2_cpu_max("max 100000"), None);
        assert_eq!(parse_cgroup_v2_cpu_max("0 100000"), None);

        assert_eq!(parse_cgroup_v1_quota("400000", "100000"), Some(4));
        assert_eq!(parse_cgroup_v1_quota("-1", "100000"), None);

        assert_eq!(parse_cpuset_list("0-3\n"), Some(4));
        assert_eq!(parse_cpuset_list("0,2,4-5"), Some(4));
        assert_eq!(parse_cpuset_list("3-1"), None);
        assert_eq!(parse_cpuset_list(""), None);
    }

    #[test]
    fn renders_prometheus_metrics_and_tracks_drain() {
        let state = RuntimeState::new(4, MetricsMode::Enabled);
        assert!(!state.is_ready());
        state.set_ready();
        assert!(state.is_ready());
        state.record_completed(200, Some(Duration::from_micros(750)));
        state.record_completed(404, Some(Duration::from_millis(2)));
        state.record_completed(503, Some(Duration::from_millis(12)));

        let body = state.render_prometheus();
        assert!(body.contains("laravel_wasi_ready 1"));
        assert!(body.contains("laravel_wasi_draining 0"));
        assert!(body.contains("laravel_wasi_worker_threads 4"));
        assert!(body.contains("laravel_wasi_requests_total 3"));
        assert!(body.contains("laravel_wasi_responses_4xx_total 1"));
        assert!(body.contains("laravel_wasi_responses_5xx_total 1"));
        assert!(body.contains("laravel_wasi_request_duration_seconds_count 3"));

        state.begin_drain();
        assert!(!state.is_ready());
        assert!(state.is_draining());
    }

    #[test]
    fn formats_json_access_log_with_traceparent_and_escaping() {
        let tp = extract_traceparent(
            b"Host: example.com\r\nTraceparent: 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01\r\n",
        );
        assert_eq!(
            tp,
            Some("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01")
        );
        let line = format_json_access_log(
            b"GET",
            b"/hello?q=\"a\\b\"",
            200,
            Duration::from_micros(1_250),
            tp,
            Some("tenant-a.example.com"),
        );
        assert!(line.contains("\"method\":\"GET\""));
        assert!(line.contains("\"target\":\"/hello?q=\\\"a\\\\b\\\"\""));
        assert!(line.contains("\"status\":200"));
        assert!(line.contains("\"duration_ms\":1.250"));
        assert!(line.contains("\"tenant\":\"tenant-a.example.com\""));
        assert!(line.contains(
            "\"traceparent\":\"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01\""
        ));
    }

    #[tokio::test]
    async fn admin_server_serves_probes_and_metrics() {
        let state = RuntimeState::new(2, MetricsMode::Enabled);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_state = Arc::clone(&state);
        let task = tokio::spawn(async move {
            let _ = serve_admin_listener(listener, server_state).await;
        });

        async fn get(addr: SocketAddr, path: &str) -> String {
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
                .await
                .unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).await.unwrap();
            out
        }

        assert!(get(addr, "/livez").await.starts_with("HTTP/1.1 200 OK"));
        assert!(
            get(addr, "/readyz")
                .await
                .starts_with("HTTP/1.1 503 Service Unavailable")
        );
        state.set_ready();
        assert!(get(addr, "/readyz").await.starts_with("HTTP/1.1 200 OK"));
        // Fragmented TCP request line across two writes must still succeed.
        {
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(b"GET /re").await.unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
            s.write_all(b"adyz HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).await.unwrap();
            assert!(out.starts_with("HTTP/1.1 200 OK"));
        }
        assert!(get(addr, "/metrics").await.contains("laravel_wasi_ready 1"));
        state.begin_drain();
        assert!(
            get(addr, "/readyz")
                .await
                .starts_with("HTTP/1.1 503 Service Unavailable")
        );

        state.mark_finished();
        task.await.unwrap();
    }
}
