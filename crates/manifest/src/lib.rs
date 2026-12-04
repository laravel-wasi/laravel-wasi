//! Shared `laravel.toml` manifest schema for the `laravel-wasi` CLI and Wasmtime host.
//!
//! Frozen in Wave 0 (W0-6). Both `cli/` and `host/` depend on this crate so manifest loading,
//! validation, and packager generation (`spin.toml`, `wrangler.toml`, OCI, Azure, GCP, Lambda)
//! share one authoritative schema.

use std::collections::BTreeMap;

use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Current supported `laravel.toml` schema version.
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// Errors returned while parsing, serializing, or validating `laravel.toml`.
#[derive(Debug, Error)]
pub enum ManifestError {
    /// Failed to parse TOML syntax or types.
    #[error("failed to parse laravel.toml: {0}")]
    Parse(#[from] toml::de::Error),
    /// Failed to serialize manifest to TOML.
    #[error("failed to serialize laravel.toml: {0}")]
    Serialize(#[from] toml::ser::Error),
    /// Semantic validation failed.
    #[error("invalid laravel.toml: {0}")]
    Validation(String),
}

impl ManifestError {
    /// Reports a binding or validation error at a key in the original TOML.
    /// If the final key is absent, uses its nearest enclosing item.
    pub fn invalid_at(input: &str, keys: &[&str], message: impl std::fmt::Display) -> Self {
        Issue::new(keys, message.to_string()).at(input)
    }
}

/// Top-level `laravel.toml` application manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Manifest format version (currently `1`).
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Application identity and entry metadata.
    pub app: AppConfig,
    /// Build targets and profile settings.
    #[serde(default)]
    pub build: BuildConfig,
    /// Named database bindings (e.g. `[database.default]`).
    #[serde(default)]
    pub database: BTreeMap<String, DatabaseBinding>,
    /// Named key-value stores (e.g. `[kv.default]`).
    #[serde(default)]
    pub kv: BTreeMap<String, KvBinding>,
    /// Cache store binding.
    #[serde(default)]
    pub cache: Option<CacheBinding>,
    /// File/object storage disks.
    #[serde(default)]
    pub storage: StorageConfig,
    /// Queue worker tick configuration.
    #[serde(default)]
    pub queue: Option<QueueBinding>,
    /// Scheduler trigger configuration.
    #[serde(default)]
    pub schedule: Option<ScheduleConfig>,
    /// Application configuration and secret variables.
    #[serde(default)]
    pub variables: BTreeMap<String, VariableSpec>,
    /// Outbound network allow-list.
    #[serde(default)]
    pub outbound: OutboundConfig,
    /// Resource and execution limits enforced by the host.
    #[serde(default)]
    pub limits: LimitsConfig,
    /// Target-specific deployment overrides (`[deploy.<target>]`).
    #[serde(default)]
    pub deploy: DeployConfig,
}

const fn default_schema_version() -> u32 {
    CURRENT_SCHEMA_VERSION
}

impl Manifest {
    /// Parses and validates a `laravel.toml` document.
    ///
    /// # Errors
    ///
    /// Returns [`ManifestError::Parse`] on invalid TOML or [`ManifestError::Validation`] on
    /// semantic errors.
    pub fn from_toml_str(input: &str) -> Result<Self, ManifestError> {
        let manifest: Self = toml::from_str(input)?;
        manifest.check().map_err(|issue| issue.at(input))?;
        Ok(manifest)
    }

    /// Serializes this manifest to pretty-printed TOML.
    ///
    /// # Errors
    ///
    /// Returns [`ManifestError::Serialize`] if TOML serialization fails.
    pub fn to_toml_string(&self) -> Result<String, ManifestError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Validates semantic constraints on the manifest.
    ///
    /// # Errors
    ///
    /// Returns [`ManifestError::Validation`] if any constraint is violated.
    pub fn validate(&self) -> Result<(), ManifestError> {
        self.check()
            .map_err(|issue| ManifestError::Validation(issue.message))
    }

    fn check(&self) -> Result<(), Issue<'_>> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(invalid(
                &["schema_version"],
                format!(
                    "unsupported schema_version {}; expected {CURRENT_SCHEMA_VERSION}",
                    self.schema_version
                ),
            ));
        }
        if self.app.name.trim().is_empty() {
            return Err(invalid(&["app", "name"], "app.name must not be empty"));
        }
        if !self
            .app
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(invalid(
                &["app", "name"],
                format!(
                    "app.name `{}` may only contain ASCII letters, digits, `-`, and `_`",
                    self.app.name
                ),
            ));
        }
        if let Some(default_disk) = &self.storage.default_disk
            && !self.storage.disks.contains_key(default_disk)
        {
            return Err(invalid(
                &["storage", "default_disk"],
                format!(
                    "storage.default_disk `{default_disk}` is not defined in [storage.disks.*]"
                ),
            ));
        }
        for (name, disk) in &self.storage.disks {
            if disk
                .root
                .as_deref()
                .is_some_and(|root| root.trim().is_empty())
            {
                return Err(invalid(
                    &["storage", "disks", name, "root"],
                    format!(
                        "storage.disks.{name}.root must not be empty; leave it out for the default"
                    ),
                ));
            }
            if disk.driver != DiskDriver::S3 {
                if disk.conditional_delete.is_some() {
                    return Err(invalid(
                        &["storage", "disks", name, "conditional_delete"],
                        format!(
                            "storage.disks.{name}.conditional_delete applies to the `s3` driver only"
                        ),
                    ));
                }
                continue;
            }
            for (field, value) in [
                ("bucket", &disk.bucket),
                ("access_key_env", &disk.access_key_env),
                ("secret_key_env", &disk.secret_key_env),
            ] {
                if value.as_deref().is_none_or(|value| value.trim().is_empty()) {
                    let at = if value.is_none() { "driver" } else { field };
                    return Err(invalid(
                        &["storage", "disks", name, at],
                        format!("storage.disks.{name}.{field} is required for the `s3` driver"),
                    ));
                }
            }
        }
        if self.limits.max_memory_mb == 0 {
            return Err(invalid(
                &["limits", "max_memory_mb"],
                "limits.max_memory_mb must be > 0",
            ));
        }
        if self.limits.request_timeout_ms == 0 {
            return Err(invalid(
                &["limits", "request_timeout_ms"],
                "limits.request_timeout_ms must be > 0",
            ));
        }
        if self.limits.max_concurrent_instances == 0 {
            return Err(invalid(
                &["limits", "max_concurrent_instances"],
                "limits.max_concurrent_instances must be > 0",
            ));
        }
        if self.limits.max_body_bytes == 0 {
            return Err(invalid(
                &["limits", "max_body_bytes"],
                "limits.max_body_bytes must be > 0",
            ));
        }
        for (name, db) in &self.database {
            if matches!(db.max_connections, Some(0)) {
                return Err(invalid(
                    &["database", name, "max_connections"],
                    format!("database.{name}.max_connections must be > 0"),
                ));
            }
            if db.driver == DatabaseDriver::Postgres
                && db.url_env.as_deref().is_none_or(str::is_empty)
            {
                let field = if db.url_env.is_none() {
                    "driver"
                } else {
                    "url_env"
                };
                return Err(invalid(
                    &["database", name, field],
                    format!("database.{name}.url_env is required for the `postgres` driver"),
                ));
            }
            if db.driver == DatabaseDriver::Sqlite
                && db
                    .path
                    .as_deref()
                    .is_some_and(|path| path.trim().is_empty())
            {
                return Err(invalid(
                    &["database", name, "path"],
                    format!("database.{name}.path must not be empty; leave it out for the default"),
                ));
            }
        }
        for (label, store) in &self.kv {
            if store
                .path
                .as_deref()
                .is_some_and(|path| path.trim().is_empty())
            {
                return Err(invalid(
                    &["kv", label, "path"],
                    format!("kv.{label}.path must not be empty; leave it out for the default"),
                ));
            }
        }
        if let Some(cache) = &self.cache
            && cache.driver == CacheDriver::Database
            && let Some(store) = &cache.store
            && !self.database.contains_key(store)
        {
            return Err(invalid(
                &["cache", "store"],
                format!("cache.store `{store}` is not defined in [database.*]"),
            ));
        }
        if let Some(queue) = &self.queue {
            if queue.poll_interval_ms == 0 {
                return Err(invalid(
                    &["queue", "poll_interval_ms"],
                    "queue.poll_interval_ms must be > 0",
                ));
            }
            if queue.max_jobs == 0 {
                return Err(invalid(
                    &["queue", "max_jobs"],
                    "queue.max_jobs must be > 0",
                ));
            }
            if queue.max_time_ms == 0 {
                return Err(invalid(
                    &["queue", "max_time_ms"],
                    "queue.max_time_ms must be > 0",
                ));
            }
        }
        if let Some(schedule) = &self.schedule {
            if schedule.tick_interval_secs == 0 {
                return Err(invalid(
                    &["schedule", "tick_interval_secs"],
                    "schedule.tick_interval_secs must be > 0",
                ));
            }
            for (index, cron) in schedule.crons.iter().enumerate() {
                if cron.split_whitespace().count() != 5 {
                    let mut issue = invalid(
                        &["schedule", "crons"],
                        format!("schedule.crons entry `{cron}` must have five fields"),
                    );
                    issue.index = Some(index);
                    return Err(issue);
                }
            }
        }
        for (index, entry) in self.outbound.allowed_hosts.iter().enumerate() {
            if let Err(reason) = AllowedHost::parse(entry) {
                let mut issue = invalid(
                    &["outbound", "allowed_hosts"],
                    format!("outbound.allowed_hosts: {reason}"),
                );
                issue.index = Some(index);
                return Err(issue);
            }
        }
        for (name, variable) in &self.variables {
            if let VariableSpec::Detailed(binding) = variable
                && binding.env.is_none()
                && binding.default.is_none()
            {
                return Err(invalid(
                    &["variables", name],
                    format!("variables.{name} needs `env` or `default`"),
                ));
            }
        }
        Ok(())
    }

    /// Generates the JSON Schema for `laravel.toml`.
    #[must_use]
    pub fn json_schema() -> serde_json::Value {
        serde_json::to_value(schema_for!(Self)).expect("manifest schema serializes to JSON")
    }
}

struct Issue<'a> {
    keys: Vec<&'a str>,
    index: Option<usize>,
    message: String,
}

impl<'a> Issue<'a> {
    fn new(keys: &[&'a str], message: String) -> Self {
        Self {
            keys: keys.to_vec(),
            index: None,
            message,
        }
    }

    fn at(self, input: &str) -> ManifestError {
        let offset = input
            .parse::<toml_edit::ImDocument<_>>()
            .ok()
            .and_then(|document| {
                let mut item = document.as_item();
                let mut span = None;
                for key in self.keys {
                    let Some(child) = item.get(key) else { break };
                    item = child;
                    span = item.span().or(span);
                }
                let element = self
                    .index
                    .and_then(|index| item.as_array()?.get(index)?.span());
                element.or(span).map(|span| span.start)
            });
        match offset {
            Some(offset) => {
                let prefix = &input[..offset];
                let line = prefix.bytes().filter(|&byte| byte == b'\n').count() + 1;
                let column = prefix
                    .rsplit('\n')
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .count()
                    + 1;
                ManifestError::Validation(format!("line {line}, column {column}: {}", self.message))
            }
            None => ManifestError::Validation(self.message),
        }
    }
}

fn invalid<'a>(keys: &[&'a str], message: impl Into<String>) -> Issue<'a> {
    Issue::new(keys, message.into())
}

/// `[app]` section.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    /// Application slug used for binary/component names and generated deploy manifests.
    pub name: String,
    /// Semantic version of the application.
    #[serde(default = "default_app_version")]
    pub version: String,
    /// Optional path to the compiled `.wasm` component (defaults to build output path).
    #[serde(default)]
    pub component: Option<String>,
    /// Directory containing compiled static frontend assets (e.g. `public/build`).
    #[serde(default)]
    pub assets_dir: Option<String>,
}

fn default_app_version() -> String {
    "0.1.0".into()
}

/// Supported build targets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TargetKind {
    /// `wasm32-wasip2` component (Wasmtime host, Spin, OCI, Azure, GCP, Lambda).
    #[default]
    Wasi,
    /// `wasm32-unknown-unknown` Cloudflare Workers bundle.
    Workers,
    /// Standard native Rust executable.
    Native,
}

/// `[build]` section.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BuildConfig {
    /// Default target used when `--target` is omitted.
    #[serde(default)]
    pub default_target: TargetKind,
    /// Cargo build profile.
    #[serde(default)]
    pub profile: BuildProfile,
    /// Optional custom build command override.
    #[serde(default)]
    pub command: Option<String>,
    /// Paths watched by `laravel-wasi serve`.
    #[serde(default = "default_watch_paths")]
    pub watch: Vec<String>,
}

impl Default for BuildConfig {
    fn default() -> Self {
        Self {
            default_target: TargetKind::Wasi,
            profile: BuildProfile::Release,
            command: None,
            watch: default_watch_paths(),
        }
    }
}

/// Cargo build profile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum BuildProfile {
    /// Optimized build.
    #[default]
    Release,
    /// Unoptimized build with debug information.
    Dev,
}

fn default_watch_paths() -> Vec<String> {
    vec!["src".into(), "Cargo.toml".into(), "laravel.toml".into()]
}

/// Database driver selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DatabaseDriver {
    /// Direct SQLx Postgres over `wasi:sockets` (or native TCP).
    Postgres,
    /// Host/Spin SQLite over `sqlx-wasi`.
    Sqlite,
    /// Cloudflare D1 over `sqlx-wasi`.
    D1,
}

/// TLS verification mode for direct database connections.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TlsMode {
    /// No TLS (local development only).
    Disable,
    /// Require TLS without certificate or hostname verification. An attacker on the network path
    /// can impersonate the server.
    Require,
    /// Require TLS with full CA and hostname verification.
    #[default]
    VerifyFull,
}

/// `[database.<name>]` binding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DatabaseBinding {
    /// Database backend driver.
    pub driver: DatabaseDriver,
    /// Environment/variable name holding the connection URL (e.g. `DATABASE_URL`).
    #[serde(default)]
    pub url_env: Option<String>,
    /// Local file path for SQLite databases.
    #[serde(default)]
    pub path: Option<String>,
    /// Per-instance guest pool cap (recommended 1–2 for per-request WASI instances).
    #[serde(default)]
    pub max_connections: Option<u32>,
    /// TLS mode for direct network databases.
    #[serde(default)]
    pub tls: TlsMode,
}

/// Cache driver selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CacheDriver {
    /// Database-backed cache table.
    Database,
    /// Host/Spin/Cloudflare KV store.
    Kv,
    /// In-memory per-instance cache (dev/testing).
    Memory,
    /// Redis (native or host-proxied).
    Redis,
}

/// Key-value store backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum KvDriver {
    /// A SQLite file on the host.
    #[default]
    Sqlite,
}

/// `[kv.<label>]` binding, opened by the guest by its label.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KvBinding {
    /// Store backend.
    #[serde(default)]
    pub driver: KvDriver,
    /// File path for `sqlite` stores, relative to the manifest.
    #[serde(default)]
    pub path: Option<String>,
}

/// `[cache]` binding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CacheBinding {
    /// Cache backend driver.
    pub driver: CacheDriver,
    /// Named KV store or database connection label.
    #[serde(default)]
    pub store: Option<String>,
}

/// `[storage]` section.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StorageConfig {
    /// Name of the default disk under `[storage.disks.*]`.
    #[serde(default)]
    pub default_disk: Option<String>,
    /// Named storage disks.
    #[serde(default)]
    pub disks: BTreeMap<String, DiskBinding>,
}

/// Storage disk driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DiskDriver {
    /// Local filesystem / WASI preopened directory.
    Local,
    /// Host blob provider.
    Blob,
    /// S3-compatible object store.
    S3,
    /// Cloudflare R2 bucket.
    R2,
}

/// `[storage.disks.<name>]` binding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskBinding {
    /// Disk driver.
    pub driver: DiskDriver,
    /// Root directory for `local` disks.
    #[serde(default)]
    pub root: Option<String>,
    /// Bucket name for `blob`, `s3`, or `r2` disks.
    #[serde(default)]
    pub bucket: Option<String>,
    /// Region of an `s3` bucket; `us-east-1` when left out.
    #[serde(default)]
    pub region: Option<String>,
    /// URL of an S3-compatible endpoint, such as MinIO's, for an `s3` disk.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Addresses an `s3` bucket in the URL's path instead of its host name.
    #[serde(default)]
    pub path_style: bool,
    /// Host environment variable holding an `s3` disk's access key id.
    #[serde(default)]
    pub access_key_env: Option<String>,
    /// Host environment variable holding an `s3` disk's secret access key.
    #[serde(default)]
    pub secret_key_env: Option<String>,
    /// Host environment variable holding an `s3` disk's session token, if it has one.
    #[serde(default)]
    pub session_token_env: Option<String>,
    /// How an `s3` disk's endpoint treats `If-Match` on deletes; found out on the first
    /// conditional delete when left out.
    #[serde(default)]
    pub conditional_delete: Option<ConditionalDelete>,
}

/// How an `s3` disk deletes an object only if it is still the version a move copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ConditionalDelete {
    /// The endpoint enforces `If-Match` on deletes, as AWS S3 does; nothing is probed.
    Enforced,
    /// The endpoint ignores it, as MinIO does: a `head` comes before an unconditional delete, so a
    /// write landing between the two is lost. Without this, such a disk refuses conditional
    /// deletes.
    BestEffort,
}

/// Queue driver selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum QueueDriver {
    /// Database-backed queue driven by `/__laravel/queue/work` ticks.
    Database,
    /// Cloudflare Queues binding.
    CloudflareQueues,
    /// Synchronous in-request execution.
    Sync,
}

/// `[queue]` section.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueueBinding {
    /// Queue driver.
    pub driver: QueueDriver,
    /// Host polling interval in milliseconds (host trigger only).
    #[serde(default = "default_poll_interval_ms")]
    pub poll_interval_ms: u64,
    /// Maximum jobs processed per tick.
    #[serde(default = "default_max_jobs")]
    pub max_jobs: u32,
    /// Maximum wall time per tick in milliseconds.
    #[serde(default = "default_max_time_ms")]
    pub max_time_ms: u64,
}

const fn default_poll_interval_ms() -> u64 {
    1_000
}
const fn default_max_jobs() -> u32 {
    10
}
const fn default_max_time_ms() -> u64 {
    20_000
}

/// `[schedule]` section.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScheduleConfig {
    /// Enables host/platform cron triggers calling `/__laravel/schedule/run`.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Host tick interval in seconds (default 60).
    #[serde(default = "default_tick_interval_secs")]
    pub tick_interval_secs: u64,
    /// Cron expressions generated into platform manifests (e.g. Cloudflare `triggers.crons`).
    #[serde(default = "default_crons")]
    pub crons: Vec<String>,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            tick_interval_secs: default_tick_interval_secs(),
            crons: default_crons(),
        }
    }
}

const fn default_true() -> bool {
    true
}
const fn default_tick_interval_secs() -> u64 {
    60
}
fn default_crons() -> Vec<String> {
    vec!["* * * * *".into()]
}

/// `[variables]` entry: either a literal value or a structured reference/secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum VariableSpec {
    /// Static literal value.
    Literal(String),
    /// Structured binding.
    Detailed(VariableBinding),
}

/// A structured `[variables]` entry. It names a host environment variable, a default, or both.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VariableBinding {
    /// Host environment variable to read from.
    #[serde(default)]
    pub env: Option<String>,
    /// Marks the value as a secret (excluded from logs and generated plaintext manifests).
    #[serde(default)]
    pub secret: bool,
    /// Optional fallback value if the env var is unset.
    #[serde(default)]
    pub default: Option<String>,
}

/// `[outbound]` network allow-list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutboundConfig {
    /// Allowed outbound hosts (e.g. `https://api.resend.com`, `postgres://db.internal:5432`).
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
}

/// One `[outbound].allowed_hosts` entry, `scheme://host[:port]`.
///
/// The host is a name, `*.` and a name for any of its subdomains, an IPv4 address or an IPv6
/// address in brackets. The port defaults to the scheme's: 80 for `http`, 443 for `https`, 5432 for
/// `postgres`, 3306 for `mysql` and 6379 for `redis`; other schemes, such as `tcp`, need one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowedHost {
    /// The scheme, lowercased.
    pub scheme: String,
    /// The host, lowercased, without brackets.
    pub host: String,
    /// The port.
    pub port: u16,
}

impl AllowedHost {
    /// Parses an entry.
    ///
    /// # Errors
    ///
    /// Why `entry` is not `scheme://host[:port]`.
    pub fn parse(entry: &str) -> Result<Self, String> {
        let shape = || format!("`{entry}` is not `scheme://host[:port]`");
        let (scheme, rest) = entry.split_once("://").ok_or_else(shape)?;
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let scheme = scheme.to_ascii_lowercase();
        if !scheme.starts_with(|c: char| c.is_ascii_lowercase())
            || !scheme
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "+-.".contains(c))
        {
            return Err(shape());
        }
        let (host, port) = if let Some(v6) = rest.strip_prefix('[') {
            let (host, after) = v6.split_once(']').ok_or_else(shape)?;
            if host.parse::<std::net::Ipv6Addr>().is_err() {
                return Err(format!("`{entry}`: `{host}` is not an IPv6 address"));
            }
            match after {
                "" => (host, None),
                _ => (host, Some(after.strip_prefix(':').ok_or_else(shape)?)),
            }
        } else {
            match rest.rsplit_once(':') {
                Some((host, _)) if host.contains(':') => {
                    return Err(format!("`{entry}`: an IPv6 address goes in brackets"));
                }
                Some((host, port)) => (host, Some(port)),
                None => (rest, None),
            }
        };
        let host = match host.parse::<std::net::IpAddr>() {
            // A mapped IPv4 address is the IPv4 address, as sockets see it.
            Ok(ip) => ip.to_canonical().to_string(),
            Err(_) => host.to_ascii_lowercase(),
        };
        let name = host.strip_prefix("*.").unwrap_or(&host);
        let label = |label: &str| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        };
        // A name ending in a number, such as `127.1`, would be read as an IPv4 address.
        let numeric = |name: &str| {
            name.rsplit('.')
                .next()
                .is_some_and(|last| last.chars().all(|c| c.is_ascii_digit()))
        };
        let address = host.parse::<std::net::IpAddr>().is_ok();
        if !(address || name.split('.').all(label) && !numeric(name)) {
            return Err(format!(
                "`{entry}`: `{host}` is not a host name or IP address"
            ));
        }
        let port = match port {
            Some(port) => port
                .parse::<u16>()
                .ok()
                .filter(|&port| port != 0)
                .ok_or_else(|| format!("`{entry}`: `{port}` is not a port"))?,
            None => match scheme.as_str() {
                "http" => 80,
                "https" => 443,
                "postgres" | "postgresql" => 5432,
                "mysql" => 3306,
                "redis" => 6379,
                _ => return Err(format!("`{entry}` needs a port: `{scheme}` has no default")),
            },
        };
        Ok(Self { scheme, host, port })
    }

    /// Whether `name`, a lowercased host name or IP address, is this entry's host.
    #[must_use]
    pub fn matches(&self, name: &str) -> bool {
        match self.host.strip_prefix("*.") {
            Some(parent) => name
                .strip_suffix(parent)
                .is_some_and(|sub| sub.len() > 1 && sub.ends_with('.')),
            None => match self.host.parse::<std::net::IpAddr>() {
                Ok(ip) => name
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|name| name.to_canonical() == ip),
                Err(_) => self.host == name,
            },
        }
    }
}

/// `[limits]` section enforced by the host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LimitsConfig {
    /// Per-instance linear memory cap in MiB.
    #[serde(default = "default_max_memory_mb")]
    pub max_memory_mb: u64,
    /// Maximum HTTP request execution time in milliseconds.
    #[serde(default = "default_request_timeout_ms")]
    pub request_timeout_ms: u64,
    /// Maximum concurrent guest instances in the host pool.
    #[serde(default = "default_max_concurrent_instances")]
    pub max_concurrent_instances: u32,
    /// Maximum request body size in bytes.
    #[serde(default = "default_max_body_bytes")]
    pub max_body_bytes: u64,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            max_memory_mb: default_max_memory_mb(),
            request_timeout_ms: default_request_timeout_ms(),
            max_concurrent_instances: default_max_concurrent_instances(),
            max_body_bytes: default_max_body_bytes(),
        }
    }
}

const fn default_max_memory_mb() -> u64 {
    128
}
const fn default_request_timeout_ms() -> u64 {
    30_000
}
const fn default_max_concurrent_instances() -> u32 {
    64
}
const fn default_max_body_bytes() -> u64 {
    10 * 1024 * 1024
}

/// `[deploy]` section containing optional per-platform packager settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeployConfig {
    /// `[deploy.spin]` overrides for `spin.toml`.
    #[serde(default)]
    pub spin: Option<SpinDeploy>,
    /// `[deploy.cloudflare]` overrides for `wrangler.toml`.
    #[serde(default)]
    pub cloudflare: Option<CloudflareDeploy>,
    /// `[deploy.oci]` overrides for container packaging (Cloud Run, EC2, Lambda).
    #[serde(default)]
    pub oci: Option<OciDeploy>,
    /// `[deploy.azure]` overrides for Azure Functions custom handler.
    #[serde(default)]
    pub azure: Option<AzureDeploy>,
}

/// `[deploy.spin]` settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpinDeploy {
    /// Route prefix in `spin.toml` (defaults to `/...`).
    #[serde(default)]
    pub route: Option<String>,
}

/// `[deploy.cloudflare]` settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloudflareDeploy {
    /// Cloudflare Workers compatibility date (e.g. `2026-12-01`).
    #[serde(default)]
    pub compatibility_date: Option<String>,
    /// Optional D1 database ID override.
    #[serde(default)]
    pub d1_database_id: Option<String>,
    /// Optional KV namespace ID override.
    #[serde(default)]
    pub kv_namespace_id: Option<String>,
    /// Optional R2 bucket name override.
    #[serde(default)]
    pub r2_bucket_name: Option<String>,
}

/// `[deploy.oci]` settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OciDeploy {
    /// Base image for generated Dockerfiles.
    #[serde(default)]
    pub base_image: Option<String>,
    /// Default HTTP port.
    #[serde(default)]
    pub port: Option<u16>,
}

/// `[deploy.azure]` settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AzureDeploy {
    /// Route prefix in `host.json` (defaults to empty string `""`).
    #[serde(default)]
    pub route_prefix: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL_MANIFEST: &str = r#"
schema_version = 1

[app]
name = "my-laravel-app"
version = "0.2.0"
assets_dir = "public/build"

[build]
default_target = "wasi"
profile = "release"
watch = ["src", "resources", "laravel.toml"]

[database.default]
driver = "postgres"
url_env = "DATABASE_URL"
max_connections = 2
tls = "verify-full"

[kv.default]
path = ".laravel/kv/default.sqlite"

[cache]
driver = "kv"
store = "default"

[storage]
default_disk = "uploads"

[storage.disks.uploads]
driver = "r2"
bucket = "app-uploads"

[queue]
driver = "database"
poll_interval_ms = 500
max_jobs = 20
max_time_ms = 15000

[schedule]
enabled = true
tick_interval_secs = 60
crons = ["* * * * *"]

[variables]
APP_ENV = "production"
APP_KEY = { env = "APP_KEY", secret = true }

[outbound]
allowed_hosts = ["postgres://db.internal:5432", "https://api.resend.com"]

[limits]
max_memory_mb = 256
request_timeout_ms = 25000
max_concurrent_instances = 32
max_body_bytes = 5242880

[deploy.spin]
route = "/..."

[deploy.cloudflare]
compatibility_date = "2026-12-01"
d1_database_id = "00000000-0000-0000-0000-000000000000"

[deploy.oci]
base_image = "debian:bookworm-slim"
port = 8080

[deploy.azure]
route_prefix = ""
"#;

    #[test]
    fn full_manifest_round_trips() {
        let parsed = Manifest::from_toml_str(FULL_MANIFEST).expect("parse full manifest");
        let serialized = parsed.to_toml_string().expect("serialize");
        let reparsed = Manifest::from_toml_str(&serialized).expect("reparse");
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn minimal_manifest_uses_sensible_defaults() {
        let m = Manifest::from_toml_str("[app]\nname = \"demo\"\n").expect("parse minimal");
        assert_eq!(m.schema_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(m.build.default_target, TargetKind::Wasi);
        assert_eq!(m.limits.max_memory_mb, 128);
        assert_eq!(m.limits.request_timeout_ms, 30_000);
    }

    #[test]
    fn rejects_invalid_manifests() {
        for (reason, body) in [
            ("an empty name", "[app]\nname = \"\"\n"),
            (
                "a name with other characters",
                "[app]\nname = \"bad name!\"\n",
            ),
            (
                "an unknown schema version",
                "schema_version = 99\n[app]\nname = \"ok\"\n",
            ),
            (
                "an unknown field",
                "[app]\nname = \"ok\"\nunknown_field = 1\n",
            ),
            (
                "a missing default disk",
                "[app]\nname = \"ok\"\n[storage]\ndefault_disk = \"missing\"\n",
            ),
            (
                "an s3 disk without a bucket",
                "[app]\nname = \"ok\"\n[storage.disks.s3]\ndriver = \"s3\"\naccess_key_env = \"K\"\nsecret_key_env = \"S\"\n",
            ),
            (
                "an s3 disk without a secret key",
                "[app]\nname = \"ok\"\n[storage.disks.s3]\ndriver = \"s3\"\nbucket = \"b\"\naccess_key_env = \"K\"\n",
            ),
            (
                "a local disk with a conditional delete mode",
                "[app]\nname = \"ok\"\n[storage.disks.files]\ndriver = \"local\"\nconditional_delete = \"enforced\"\n",
            ),
            (
                "a disk with an empty root",
                "[app]\nname = \"ok\"\n[storage.disks.files]\ndriver = \"local\"\nroot = \"\"\n",
            ),
            (
                "no memory",
                "[app]\nname = \"ok\"\n[limits]\nmax_memory_mb = 0\n",
            ),
            (
                "no body",
                "[app]\nname = \"ok\"\n[limits]\nmax_body_bytes = 0\n",
            ),
            (
                "an unknown profile",
                "[app]\nname = \"ok\"\n[build]\nprofile = \"bogus\"\n",
            ),
            (
                "Postgres without a URL",
                "[app]\nname = \"ok\"\n[database.default]\ndriver = \"postgres\"\n",
            ),
            (
                "a cache on an undefined database",
                "[app]\nname = \"ok\"\n[cache]\ndriver = \"database\"\nstore = \"nope\"\n",
            ),
            (
                "a queue that takes no jobs",
                "[app]\nname = \"ok\"\n[queue]\ndriver = \"database\"\nmax_jobs = 0\n",
            ),
            (
                "a schedule that never ticks",
                "[app]\nname = \"ok\"\n[schedule]\ntick_interval_secs = 0\n",
            ),
            (
                "a malformed cron",
                "[app]\nname = \"ok\"\n[schedule]\ncrons = [\"garbage\"]\n",
            ),
            (
                "a misspelled variable key",
                "[app]\nname = \"ok\"\n[variables]\nK = { envv = \"X\" }\n",
            ),
            (
                "a variable with no source",
                "[app]\nname = \"ok\"\n[variables]\nK = {}\n",
            ),
        ] {
            assert!(Manifest::from_toml_str(body).is_err(), "accepted {reason}");
        }
    }

    #[test]
    fn semantic_errors_point_to_the_original_value() {
        for (input, diagnostic) in [
            (
                "# name = \"ignored\"\r\n\r\n[app]\r\nname = \"\"\r\n",
                "invalid laravel.toml: line 4, column 8: app.name must not be empty",
            ),
            (
                "app = { name = \"demo\" }\n[database.\"reporting.db\"]\n# no URL\ndriver = \"postgres\"\n",
                "invalid laravel.toml: line 4, column 10: database.reporting.db.url_env is required for the `postgres` driver",
            ),
            (
                "[app]\nname = \"demo\"\n[schedule]\ncrons = [\n  \"* * * * *\",\n  \"bad cron\",\n]\n",
                "invalid laravel.toml: line 6, column 3: schedule.crons entry `bad cron` must have five fields",
            ),
            (
                "app.name = \"demo\"\nvariables.\"été.key\" = {}\n",
                "invalid laravel.toml: line 2, column 23: variables.été.key needs `env` or `default`",
            ),
            (
                "[app]\nname = \"demo\"\n[database.default]\ndriver = \"sqlite\"\npath = \"\"\n",
                "invalid laravel.toml: line 5, column 8: database.default.path must not be empty; leave it out for the default",
            ),
            (
                "[app]\nname = \"demo\"\n[kv.cache]\npath = \" \"\n",
                "invalid laravel.toml: line 4, column 8: kv.cache.path must not be empty; leave it out for the default",
            ),
        ] {
            assert_eq!(
                Manifest::from_toml_str(input).unwrap_err().to_string(),
                diagnostic
            );
        }
    }

    #[test]
    fn database_tls_verifies_the_server_by_default() {
        let manifest = Manifest::from_toml_str(
            "[app]\nname = \"ok\"\n[database.default]\ndriver = \"postgres\"\nurl_env = \"DATABASE_URL\"\n",
        )
        .expect("parse");
        assert_eq!(manifest.database["default"].tls, TlsMode::VerifyFull);
    }

    #[test]
    fn allowed_hosts_are_scheme_host_and_port() {
        for (entry, scheme, host, port) in [
            ("https://api.resend.com", "https", "api.resend.com", 443),
            ("HTTP://Example.COM:8080/", "http", "example.com", 8080),
            ("postgres://db.internal", "postgres", "db.internal", 5432),
            ("tcp://127.0.0.1:55435", "tcp", "127.0.0.1", 55435),
            ("redis://[::1]", "redis", "::1", 6379),
            ("https://*.example.com", "https", "*.example.com", 443),
            ("tcp://[::FFFF:10.0.0.5]:5432", "tcp", "10.0.0.5", 5432),
            ("tcp://[0:0::1]:80", "tcp", "::1", 80),
        ] {
            let allowed = AllowedHost::parse(entry).unwrap();
            assert_eq!(
                (allowed.scheme.as_str(), allowed.host.as_str(), allowed.port),
                (scheme, host, port)
            );
        }
        for entry in [
            "api.resend.com",
            "tcp://127.0.0.1",
            "https://exa mple.com",
            "https://example.com:0",
            "https://example.com/path",
            "https://*",
            "https://[127.0.0.1]",
            "https://",
            "tcp://fe80::1:5432",
            "tcp://::1",
            "http://127.1",
            "https://*.0.0.1",
        ] {
            assert!(AllowedHost::parse(entry).is_err(), "accepted {entry}");
        }
        let wildcard = AllowedHost::parse("https://*.example.com").unwrap();
        assert!(wildcard.matches("api.example.com") && wildcard.matches("a.b.example.com"));
        assert!(!wildcard.matches("example.com") && !wildcard.matches("badexample.com"));
        assert_eq!(
            Manifest::from_toml_str("[app]\nname = \"ok\"\n[outbound]\nallowed_hosts = [\n  \"https://ok.com\",\n  \"tcp://db\",\n]\n")
                .unwrap_err()
                .to_string(),
            "invalid laravel.toml: line 6, column 3: outbound.allowed_hosts: `tcp://db` needs a port: `tcp` has no default"
        );
    }

    #[test]
    fn an_empty_path_matters_only_to_sqlite() {
        Manifest::from_toml_str(
            "[app]\nname = \"ok\"\n[database.default]\ndriver = \"postgres\"\nurl_env = \"DATABASE_URL\"\npath = \"\"\n",
        )
        .expect("a PostgreSQL binding doesn't use `path`");
    }

    #[test]
    fn generates_json_schema() {
        let schema = Manifest::json_schema();
        assert_eq!(schema["title"], "Manifest");
        assert!(schema["properties"]["app"].is_object());
        assert!(schema["properties"]["database"].is_object());
        assert!(schema["properties"]["limits"].is_object());
    }
}
