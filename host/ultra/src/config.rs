//! CLI and environment configuration for `laravel-wasi-ultra-host`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use wasmtime::error::Context as _;
use wasmtime::{Result, bail};

/// Static asset mount: serves files from `dir` under URL `prefix` (e.g. `"/pkg"` or `"/"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetMount {
    /// URL prefix beginning with `/` (no trailing slash unless root `"/"`).
    pub prefix: String,
    /// Local directory containing static files.
    pub dir: PathBuf,
}

/// Epoch interruption policy for guest execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EpochMode {
    /// Epoch interruption enabled for every request (default).
    Always,
    /// Epoch interruption enabled only for request paths matching one of these prefixes;
    /// all other paths run on a fast non-epoch engine.
    Paths(Vec<String>),
    /// Epoch interruption disabled globally (maximum throughput; CPU loops are not interrupted).
    Disabled,
}

/// Complete runtime configuration for [`crate::run`].
#[derive(Debug, Clone)]
pub struct UltraConfig {
    /// HTTP/1.1 listen address.
    pub listen: SocketAddr,
    /// Number of `SO_REUSEPORT` worker threads.
    pub threads: usize,
    /// Maximum Wasm guest instances pooled per worker thread.
    pub instances_per_thread: usize,
    /// Requests served by one instance before it is recycled (0 = unlimited).
    pub max_instance_reuse_count: u64,
    /// Linear memory limit per guest instance in MiB.
    pub max_memory_mib: usize,
    /// Maximum request body size in bytes (413 above this).
    pub max_body_bytes: usize,
    /// Wall-clock timeout per guest execution (504 on expiry).
    pub request_timeout: Duration,
    /// Deadline to finish reading an incoming request once started (408 on expiry).
    pub read_timeout: Duration,
    /// Close keep-alive connections idle longer than this (`Duration::ZERO` disables).
    pub idle_timeout: Duration,
    /// Static asset directories mounted into RAM at startup.
    pub assets: Vec<AssetMount>,
    /// Optional `Cache-Control` header value for mounted static assets.
    pub assets_cache_control: Option<String>,
    /// Epoch interruption policy (`Always`, `Paths(...)`, or `Disabled`).
    pub epoch_mode: EpochMode,
    /// Enable Wasmtime's pooling allocator (default: `true`).
    pub pooling: bool,
    /// Guest environment variables (`K=V`).
    pub envs: Vec<(String, String)>,
    /// Path to the guest `.wasm` (core or component) or AOT `.cwasm` file.
    pub module_path: PathBuf,
}

impl UltraConfig {
    /// Parse configuration from command-line arguments (excluding `argv[0]`) and environment variables.
    pub fn from_args<I>(args: I) -> Result<Self>
    where
        I: IntoIterator<Item = String>,
    {
        let mut listen: SocketAddr = env_parse("LARAVEL_ULTRA_ADDR")?
            .unwrap_or_else(|| "127.0.0.1:18180".parse().expect("valid default addr"));
        let mut threads: usize = env_parse("LARAVEL_ULTRA_THREADS")?
            .or_else(|| {
                std::env::var("TOKIO_WORKER_THREADS")
                    .ok()
                    .and_then(|v| v.parse().ok())
            })
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(1)
            });
        let mut instances_per_thread: usize =
            env_parse("LARAVEL_ULTRA_INSTANCES_PER_THREAD")?.unwrap_or(16);
        let mut max_instance_reuse_count: u64 =
            env_parse("LARAVEL_ULTRA_MAX_REUSE")?.unwrap_or(20_000);
        let mut max_memory_mib: usize = env_parse("LARAVEL_ULTRA_MAX_MEMORY_MIB")?.unwrap_or(256);
        let mut max_body_bytes: usize = env_parse::<usize>("LARAVEL_ULTRA_MAX_BODY_MIB")?
            .map(|mib| mib.saturating_mul(1024 * 1024))
            .unwrap_or(64 * 1024);
        let mut timeout_ms: u64 = env_parse("LARAVEL_ULTRA_TIMEOUT_MS")?.unwrap_or(30_000);
        let mut read_timeout_ms: u64 =
            env_parse("LARAVEL_ULTRA_READ_TIMEOUT_MS")?.unwrap_or(10_000);
        let mut idle_timeout_ms: u64 =
            env_parse("LARAVEL_ULTRA_IDLE_TIMEOUT_MS")?.unwrap_or(60_000);
        let mut assets: Vec<AssetMount> = Vec::new();
        let mut assets_cache_control: Option<String> =
            std::env::var("LARAVEL_ULTRA_ASSETS_CACHE_CONTROL").ok();
        let mut epoch_paths: Vec<String> = Vec::new();
        let mut no_epoch = false;
        let mut pooling = true;
        let mut envs: Vec<(String, String)> = Vec::new();
        let mut module_path: Option<PathBuf> = std::env::var("LARAVEL_ULTRA_MODULE")
            .ok()
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);

        let mut iter = args.into_iter();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--listen" | "--addr" => {
                    listen = iter.next().context("--listen/--addr")?.parse()?;
                }
                "--threads" => {
                    threads = iter.next().context("--threads")?.parse()?;
                }
                "--instances-per-thread" => {
                    instances_per_thread =
                        iter.next().context("--instances-per-thread")?.parse()?;
                }
                "--max-instance-reuse-count" => {
                    max_instance_reuse_count =
                        iter.next().context("--max-instance-reuse-count")?.parse()?;
                }
                "--max-memory-mib" => {
                    max_memory_mib = iter.next().context("--max-memory-mib")?.parse()?;
                }
                "--max-body-mib" => {
                    let mib: usize = iter.next().context("--max-body-mib")?.parse()?;
                    max_body_bytes = mib.saturating_mul(1024 * 1024);
                }
                "--timeout-ms" => {
                    timeout_ms = iter.next().context("--timeout-ms")?.parse()?;
                }
                "--read-timeout-ms" => {
                    read_timeout_ms = iter.next().context("--read-timeout-ms")?.parse()?;
                }
                "--idle-timeout-ms" => {
                    idle_timeout_ms = iter.next().context("--idle-timeout-ms")?.parse()?;
                }
                "--assets-dir" => {
                    let dir = PathBuf::from(iter.next().context("--assets-dir")?);
                    assets.push(AssetMount {
                        prefix: "/".to_owned(),
                        dir,
                    });
                }
                "--assets" => {
                    let spec = iter.next().context("--assets")?;
                    let (prefix, dir) = spec
                        .split_once('=')
                        .context("--assets expects /prefix=/path/to/dir")?;
                    assets.push(AssetMount {
                        prefix: normalize_prefix(prefix)?,
                        dir: PathBuf::from(dir),
                    });
                }
                "--assets-cache-control" => {
                    assets_cache_control = Some(iter.next().context("--assets-cache-control")?);
                }
                "--epoch-path" => {
                    let prefix = iter.next().context("--epoch-path")?;
                    epoch_paths.push(normalize_prefix(&prefix)?);
                }
                "--no-epoch" => no_epoch = true,
                "--no-pooling" => pooling = false,
                "--env" => {
                    let kv = iter.next().context("--env")?;
                    if let Some((k, v)) = kv.split_once('=') {
                        envs.push((k.to_owned(), v.to_owned()));
                    } else {
                        bail!("--env expects KEY=VALUE, got `{kv}`");
                    }
                }
                other if !other.starts_with('-') => {
                    module_path = Some(PathBuf::from(other));
                }
                other => bail!("unknown arg: {other}"),
            }
        }

        if threads == 0 {
            bail!("--threads must be >= 1");
        }
        if instances_per_thread == 0 {
            bail!("--instances-per-thread must be >= 1");
        }
        if max_memory_mib == 0 {
            bail!("--max-memory-mib must be >= 1");
        }
        if no_epoch && !epoch_paths.is_empty() {
            bail!("--no-epoch cannot be combined with --epoch-path");
        }

        let module_path =
            module_path.context("usage: laravel-wasi-ultra-host [options] <module.wasm|.cwasm>")?;

        let epoch_mode = if no_epoch {
            EpochMode::Disabled
        } else if !epoch_paths.is_empty() {
            EpochMode::Paths(epoch_paths)
        } else {
            EpochMode::Always
        };

        Ok(Self {
            listen,
            threads,
            instances_per_thread,
            max_instance_reuse_count,
            max_memory_mib,
            max_body_bytes,
            request_timeout: Duration::from_millis(timeout_ms),
            read_timeout: Duration::from_millis(read_timeout_ms),
            idle_timeout: Duration::from_millis(idle_timeout_ms),
            assets,
            assets_cache_control,
            epoch_mode,
            pooling,
            envs,
            module_path,
        })
    }
}

fn env_parse<T: std::str::FromStr>(name: &str) -> Result<Option<T>>
where
    T::Err: std::fmt::Display,
{
    match std::env::var(name) {
        Ok(val) if !val.is_empty() => val
            .parse::<T>()
            .map(Some)
            .map_err(|e| wasmtime::format_err!("invalid {name}=`{val}`: {e}")),
        _ => Ok(None),
    }
}

fn normalize_prefix(raw: &str) -> Result<String> {
    if !raw.starts_with('/') {
        bail!("prefix must start with `/`, got `{raw}`");
    }
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        Ok("/".to_owned())
    } else {
        Ok(trimmed.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_and_production_flags() {
        let cfg = UltraConfig::from_args([
            "--listen".into(),
            "127.0.0.1:9000".into(),
            "--threads".into(),
            "2".into(),
            "--instances-per-thread".into(),
            "8".into(),
            "--max-instance-reuse-count".into(),
            "5000".into(),
            "--max-memory-mib".into(),
            "128".into(),
            "--timeout-ms".into(),
            "15000".into(),
            "--epoch-path".into(),
            "/api/".into(),
            "--assets-dir".into(),
            "public".into(),
            "--env".into(),
            "APP_ENV=production".into(),
            "app.wasm".into(),
        ])
        .expect("config parses");

        assert_eq!(cfg.listen, "127.0.0.1:9000".parse::<SocketAddr>().unwrap());
        assert_eq!(cfg.threads, 2);
        assert_eq!(cfg.instances_per_thread, 8);
        assert_eq!(cfg.max_instance_reuse_count, 5000);
        assert_eq!(cfg.max_memory_mib, 128);
        assert_eq!(cfg.request_timeout, Duration::from_millis(15_000));
        assert_eq!(cfg.epoch_mode, EpochMode::Paths(vec!["/api".into()]));
        assert_eq!(cfg.assets.len(), 1);
        assert_eq!(cfg.assets[0].prefix, "/");
        assert!(cfg.pooling);
    }

    #[test]
    fn rejects_conflicting_epoch_flags() {
        let err = UltraConfig::from_args([
            "--no-epoch".into(),
            "--epoch-path".into(),
            "/api".into(),
            "app.wasm".into(),
        ])
        .unwrap_err();
        assert!(err.to_string().contains("--no-epoch"));
    }
}
