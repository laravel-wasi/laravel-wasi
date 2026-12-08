//! CLI and environment configuration for `laravel-wasi-server`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use wasmtime::error::Context as _;
use wasmtime::{Result, bail};

use crate::k8s::{LogFormat, detect_threads};
use crate::tenant::{TenantConfig, parse_tenant_spec};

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
pub struct ServerConfig {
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
    /// Graceful drain deadline after `SIGTERM`/`SIGINT`.
    pub shutdown_timeout: Duration,
    /// Optional Kubernetes admin listener (`--admin-addr`) for `/healthz`, `/livez`, `/readyz`, `/metrics`.
    pub admin_addr: Option<SocketAddr>,
    /// Optional structured access-log format (`--log-format off|json`).
    pub log_format: LogFormat,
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
    /// Path to the default guest `.wasm` (core or component) or AOT `.cwasm` file.
    /// Optional when at least one `--tenant` is configured.
    pub module_path: Option<PathBuf>,
    /// Multi-tenant `Host`-routed modules (`--tenant`).
    pub tenants: Vec<TenantConfig>,
    /// If set, precompile `module_path` to this `.cwasm` path and exit without starting the server.
    pub precompile: Option<PathBuf>,
    /// Optional target triple for `--precompile` cross-compilation (e.g. `x86_64-unknown-linux-gnu`).
    pub target: Option<String>,
    /// Optional PEM certificate chain for direct TLS 1.2/1.3 + HTTP/2 (`--tls-cert`).
    pub tls_cert: Option<PathBuf>,
    /// Optional PEM private key for direct TLS 1.2/1.3 + HTTP/2 (`--tls-key`).
    pub tls_key: Option<PathBuf>,
    /// Optional interval in seconds to poll TLS cert/key files for atomic hot-reload
    /// (`--tls-reload-secs` / `LARAVEL_WASI_TLS_RELOAD_SECS`). `SIGHUP` also triggers immediate
    /// reload on Unix whenever TLS is enabled.
    pub tls_reload_secs: Option<u64>,
    /// Opt-in dynamic `br`/`gzip` compression for buffered responses >= 1 KiB
    /// (`--compress` / `LARAVEL_WASI_COMPRESS`).
    pub compress: bool,
    /// Opt-in HTTP/3 over QUIC transport (`--http3` / `LARAVEL_WASI_HTTP3`; requires TLS).
    pub http3: bool,
    /// Optional public UDP port advertised in `Alt-Svc: h3=":<port>"` when `--http3` is enabled
    /// (`--http3-alt-svc-port` / `LARAVEL_WASI_HTTP3_ALT_SVC_PORT`; defaults to `listen.port()`).
    pub http3_alt_svc_port: Option<u16>,
}

impl ServerConfig {
    /// Parse configuration from command-line arguments (excluding `argv[0]`) and process environment.
    pub fn from_args<I>(args: I) -> Result<Self>
    where
        I: IntoIterator<Item = String>,
    {
        Self::parse_with_env(|name| std::env::var(name).ok(), args, false)
    }

    /// Parse configuration from explicit OCI/container `KEY=VALUE` environment strings and CLI
    /// arguments. Non-`LARAVEL_WASI_*` container env vars (such as `APP_KEY`, `APP_URL`,
    /// `DATABASE_URL`) are forwarded into `config.envs` for the Laravel guest unless overridden
    /// by an explicit `--env` flag.
    pub fn from_env_and_args<I>(
        env_entries: &[String],
        args: I,
        allow_missing_module: bool,
    ) -> Result<Self>
    where
        I: IntoIterator<Item = String>,
    {
        let mut env_map: HashMap<String, String> = HashMap::with_capacity(env_entries.len());
        let mut guest_env_order: Vec<String> = Vec::new();
        for entry in env_entries {
            if let Some((k, v)) = entry.split_once('=') {
                if !k.starts_with("LARAVEL_WASI_")
                    && k != "TOKIO_WORKER_THREADS"
                    && !env_map.contains_key(k)
                {
                    guest_env_order.push(k.to_owned());
                }
                env_map.insert(k.to_owned(), v.to_owned());
            }
        }
        let mut cfg = Self::parse_with_env(
            |name| env_map.get(name).cloned(),
            args,
            allow_missing_module,
        )?;
        let cli_envs = std::mem::take(&mut cfg.envs);
        let mut merged: Vec<(String, String)> =
            Vec::with_capacity(guest_env_order.len() + cli_envs.len());
        for key in guest_env_order {
            if let Some(val) = env_map.get(&key) {
                merged.push((key, val.clone()));
            }
        }
        for (k, v) in cli_envs {
            if let Some(existing) = merged.iter_mut().find(|(ek, _)| *ek == k) {
                existing.1 = v;
            } else {
                merged.push((k, v));
            }
        }
        cfg.envs = merged;
        Ok(cfg)
    }

    fn parse_with_env<F, I>(get_env: F, args: I, allow_missing_module: bool) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
        I: IntoIterator<Item = String>,
    {
        let mut listen: SocketAddr = env_parse(&get_env, "LARAVEL_WASI_ADDR")?
            .unwrap_or_else(|| "127.0.0.1:18180".parse().expect("valid default addr"));
        let mut threads: usize = match get_env("LARAVEL_WASI_THREADS") {
            Some(v) if !v.is_empty() && !v.eq_ignore_ascii_case("auto") => v
                .parse()
                .map_err(|e| wasmtime::format_err!("invalid LARAVEL_WASI_THREADS=`{v}`: {e}"))?,
            _ => get_env("TOKIO_WORKER_THREADS")
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(detect_threads),
        };
        let mut instances_per_thread: usize =
            env_parse(&get_env, "LARAVEL_WASI_INSTANCES_PER_THREAD")?.unwrap_or(16);
        let mut max_instance_reuse_count: u64 =
            env_parse(&get_env, "LARAVEL_WASI_MAX_REUSE")?.unwrap_or(20_000);
        let mut max_memory_mib: usize =
            env_parse(&get_env, "LARAVEL_WASI_MAX_MEMORY_MIB")?.unwrap_or(256);
        let mut max_body_bytes: usize = env_parse::<usize>(&get_env, "LARAVEL_WASI_MAX_BODY_MIB")?
            .map(|mib| mib.saturating_mul(1024 * 1024))
            .unwrap_or(4 * 1024 * 1024);
        let mut timeout_ms: u64 = env_parse(&get_env, "LARAVEL_WASI_TIMEOUT_MS")?.unwrap_or(30_000);
        let mut read_timeout_ms: u64 =
            env_parse(&get_env, "LARAVEL_WASI_READ_TIMEOUT_MS")?.unwrap_or(10_000);
        let mut idle_timeout_ms: u64 =
            env_parse(&get_env, "LARAVEL_WASI_IDLE_TIMEOUT_MS")?.unwrap_or(60_000);
        let mut shutdown_timeout_ms: u64 =
            env_parse(&get_env, "LARAVEL_WASI_SHUTDOWN_TIMEOUT_MS")?.unwrap_or(15_000);
        let mut admin_addr: Option<SocketAddr> = env_parse(&get_env, "LARAVEL_WASI_ADMIN_ADDR")?;
        let mut log_format = match get_env("LARAVEL_WASI_LOG_FORMAT") {
            Some(v) if v.eq_ignore_ascii_case("json") => LogFormat::Json,
            Some(v) if v.is_empty() || v.eq_ignore_ascii_case("off") => LogFormat::Off,
            Some(v) => bail!("invalid LARAVEL_WASI_LOG_FORMAT=`{v}` (expected `off` or `json`)"),
            None => LogFormat::Off,
        };
        let mut assets: Vec<AssetMount> = Vec::new();
        if let Some(raw_assets) = get_env("LARAVEL_WASI_ASSETS") {
            for spec in raw_assets
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let (prefix, dir) = spec.split_once('=').ok_or_else(|| {
                    wasmtime::format_err!("LARAVEL_WASI_ASSETS expects /prefix=/path, got `{spec}`")
                })?;
                assets.push(AssetMount {
                    prefix: normalize_prefix(prefix)?,
                    dir: PathBuf::from(dir),
                });
            }
        }
        let mut assets_cache_control: Option<String> = get_env("LARAVEL_WASI_ASSETS_CACHE_CONTROL");
        let mut epoch_paths: Vec<String> = Vec::new();
        let mut no_epoch = false;
        let mut pooling = true;
        let mut envs: Vec<(String, String)> = Vec::new();
        let mut module_path: Option<PathBuf> = get_env("LARAVEL_WASI_MODULE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let mut tenants: Vec<TenantConfig> = Vec::new();
        if let Some(raw_tenants) = get_env("LARAVEL_WASI_TENANTS") {
            for spec in raw_tenants
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let tenant = parse_tenant_spec(spec)?;
                if tenants.iter().any(|existing| existing.host == tenant.host) {
                    bail!(
                        "duplicate tenant host `{}` in LARAVEL_WASI_TENANTS",
                        tenant.host
                    );
                }
                tenants.push(tenant);
            }
        }
        let mut precompile: Option<PathBuf> = None;
        let mut target: Option<String> = None;
        let mut tls_cert: Option<PathBuf> = get_env("LARAVEL_WASI_TLS_CERT")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let mut tls_key: Option<PathBuf> = get_env("LARAVEL_WASI_TLS_KEY")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let mut tls_reload_secs: Option<u64> = env_parse(&get_env, "LARAVEL_WASI_TLS_RELOAD_SECS")?;
        let mut compress: bool = env_bool(&get_env, "LARAVEL_WASI_COMPRESS")?;
        let mut http3: bool = env_bool(&get_env, "LARAVEL_WASI_HTTP3")?;
        let mut http3_alt_svc_port: Option<u16> =
            env_parse(&get_env, "LARAVEL_WASI_HTTP3_ALT_SVC_PORT")?;

        let mut iter = args.into_iter();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--listen" | "--addr" => {
                    listen = iter.next().context("--listen/--addr")?.parse()?;
                }
                "--threads" => {
                    let val = iter.next().context("--threads")?;
                    threads = if val.eq_ignore_ascii_case("auto") {
                        detect_threads()
                    } else {
                        val.parse()?
                    };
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
                "--shutdown-timeout-ms" => {
                    shutdown_timeout_ms = iter.next().context("--shutdown-timeout-ms")?.parse()?;
                }
                "--admin-addr" => {
                    admin_addr = Some(iter.next().context("--admin-addr")?.parse()?);
                }
                "--log-format" => {
                    let val = iter.next().context("--log-format")?;
                    log_format = if val.eq_ignore_ascii_case("json") {
                        LogFormat::Json
                    } else if val.eq_ignore_ascii_case("off") {
                        LogFormat::Off
                    } else {
                        bail!("--log-format expects `off` or `json`, got `{val}`");
                    };
                }
                "--tenant" => {
                    let spec = iter.next().context("--tenant")?;
                    let tenant = parse_tenant_spec(&spec)?;
                    if tenants.iter().any(|existing| existing.host == tenant.host) {
                        bail!("duplicate --tenant host `{}`", tenant.host);
                    }
                    tenants.push(tenant);
                }
                "--precompile" => {
                    precompile = Some(PathBuf::from(iter.next().context("--precompile")?));
                }
                "--target" => {
                    target = Some(iter.next().context("--target")?);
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
                "--tls-cert" => {
                    tls_cert = Some(PathBuf::from(iter.next().context("--tls-cert")?));
                }
                "--tls-key" => {
                    tls_key = Some(PathBuf::from(iter.next().context("--tls-key")?));
                }
                "--tls-reload-secs" => {
                    tls_reload_secs = Some(iter.next().context("--tls-reload-secs")?.parse()?);
                }
                "--compress" => compress = true,
                "--http3" => http3 = true,
                "--http3-alt-svc-port" => {
                    http3_alt_svc_port =
                        Some(iter.next().context("--http3-alt-svc-port")?.parse()?);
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

        if target.is_some() && precompile.is_none() {
            bail!("--target can only be used with --precompile");
        }
        if precompile.is_some() && module_path.is_none() {
            bail!("--precompile requires an input <module.wasm>");
        }
        if tls_cert.is_some() != tls_key.is_some() {
            bail!("--tls-cert and --tls-key must both be specified");
        }
        let has_tls = tls_cert.is_some() || tenants.iter().any(|t| t.tls_cert.is_some());
        if has_tls
            && tls_cert.is_none()
            && let Some(missing) = tenants.iter().find(|t| t.tls_cert.is_none())
        {
            bail!(
                "tenant {:?} has no TLS certificate/key and no global --tls-cert/--tls-key fallback is configured",
                missing.host
            );
        }
        if let Some(secs) = tls_reload_secs {
            if secs == 0 {
                bail!("--tls-reload-secs must be >= 1");
            }
            if !has_tls {
                bail!(
                    "--tls-reload-secs requires TLS (--tls-cert/--tls-key or per-tenant cert/key)"
                );
            }
        }
        if http3 && !has_tls {
            bail!("--http3 requires TLS (--tls-cert/--tls-key or per-tenant cert/key)");
        }
        if let Some(port) = http3_alt_svc_port {
            if port == 0 {
                bail!("--http3-alt-svc-port must be >= 1");
            }
            if !http3 {
                bail!("--http3-alt-svc-port requires --http3");
            }
        }
        if !allow_missing_module && module_path.is_none() && tenants.is_empty() {
            bail!("usage: laravel-wasi-server [options] <module.wasm|.cwasm> (or --tenant ...)");
        }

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
            shutdown_timeout: Duration::from_millis(shutdown_timeout_ms),
            admin_addr,
            log_format,
            assets,
            assets_cache_control,
            epoch_mode,
            pooling,
            envs,
            module_path,
            tenants,
            precompile,
            target,
            tls_cert,
            tls_key,
            tls_reload_secs,
            compress,
            http3,
            http3_alt_svc_port,
        })
    }
}

fn env_bool(get_env: &impl Fn(&str) -> Option<String>, name: &str) -> Result<bool> {
    match get_env(name) {
        None => Ok(false),
        Some(v) if v.is_empty() || v.eq_ignore_ascii_case("false") || v == "0" => Ok(false),
        Some(v) if v.eq_ignore_ascii_case("true") || v == "1" => Ok(true),
        Some(v) => bail!("invalid {name}=`{v}` (expected `true`/`false` or `1`/`0`)"),
    }
}

fn env_parse<T: std::str::FromStr>(
    get_env: &impl Fn(&str) -> Option<String>,
    name: &str,
) -> Result<Option<T>>
where
    T::Err: std::fmt::Display,
{
    match get_env(name) {
        Some(val) if !val.is_empty() => val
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
        let cfg = ServerConfig::from_args([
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
        let err = ServerConfig::from_args([
            "--no-epoch".into(),
            "--epoch-path".into(),
            "/api".into(),
            "app.wasm".into(),
        ])
        .unwrap_err();
        assert!(err.to_string().contains("--no-epoch"));
    }

    #[test]
    fn parses_k8s_aot_observability_and_tenant_flags() {
        let cfg = ServerConfig::from_args([
            "--threads".into(),
            "auto".into(),
            "--admin-addr".into(),
            "127.0.0.1:9090".into(),
            "--shutdown-timeout-ms".into(),
            "5000".into(),
            "--log-format".into(),
            "json".into(),
            "--tenant".into(),
            "a.local=/srv/a.wasm,max-memory-mib=64,instances=4".into(),
            "--tenant".into(),
            "b.local=/srv/b.wasm".into(),
        ])
        .expect("k8s config parses");
        assert!(cfg.threads >= 1);
        assert_eq!(cfg.admin_addr, Some("127.0.0.1:9090".parse().unwrap()));
        assert_eq!(cfg.shutdown_timeout, Duration::from_millis(5000));
        assert_eq!(cfg.log_format, LogFormat::Json);
        assert!(cfg.module_path.is_none());
        assert_eq!(cfg.tenants.len(), 2);
        assert_eq!(cfg.tenants[0].host, "a.local");
        assert_eq!(cfg.tenants[0].max_memory_mib, Some(64));

        let aot = ServerConfig::from_args([
            "--precompile".into(),
            "out.cwasm".into(),
            "--target".into(),
            "x86_64-unknown-linux-gnu".into(),
            "app.wasm".into(),
        ])
        .expect("precompile config parses");
        assert_eq!(aot.precompile, Some(PathBuf::from("out.cwasm")));
        assert_eq!(aot.target.as_deref(), Some("x86_64-unknown-linux-gnu"));

        assert!(
            ServerConfig::from_args([
                "--target".into(),
                "x86_64-unknown-linux-gnu".into(),
                "app.wasm".into()
            ])
            .is_err()
        );
        assert!(
            ServerConfig::from_args([
                "--tenant".into(),
                "a.local=/a.wasm".into(),
                "--tenant".into(),
                "A.LOCAL=/b.wasm".into(),
            ])
            .is_err()
        );
    }

    #[test]
    fn from_env_and_args_parses_assets_and_forwards_guest_envs() {
        let envs = vec![
            "LARAVEL_WASI_ADDR=0.0.0.0:8080".into(),
            "LARAVEL_WASI_ASSETS=/pkg=/public/pkg, /static=/var/static".into(),
            "APP_ENV=staging".into(),
            "APP_DEBUG=false".into(),
        ];
        let cfg = ServerConfig::from_env_and_args(
            &envs,
            ["--env".into(), "APP_ENV=production".into()],
            true,
        )
        .expect("from_env_and_args parses");
        assert_eq!(cfg.listen.to_string(), "0.0.0.0:8080");
        assert_eq!(cfg.assets.len(), 2);
        assert_eq!(cfg.assets[0].prefix, "/pkg");
        assert_eq!(cfg.assets[1].prefix, "/static");
        assert!(cfg.envs.contains(&("APP_ENV".into(), "production".into())));
        assert!(cfg.envs.contains(&("APP_DEBUG".into(), "false".into())));
        assert!(!cfg.envs.iter().any(|(k, _)| k.starts_with("LARAVEL_WASI_")));
    }

    #[test]
    fn parses_tenants_env_compress_tls_reload_and_http3_options() {
        let envs = vec![
            "LARAVEL_WASI_TENANTS=a.example.com=/srv/a.wasm,cert=/tls/a.pem,key=/tls/a.key,max-memory-mib=64; b.example.com=/srv/b.wasm,cert=/tls/b.pem,key=/tls/b.key,instances=8".into(),
            "LARAVEL_WASI_COMPRESS=true".into(),
            "LARAVEL_WASI_TLS_RELOAD_SECS=30".into(),
            "LARAVEL_WASI_HTTP3=true".into(),
            "LARAVEL_WASI_HTTP3_ALT_SVC_PORT=443".into(),
        ];
        let cfg = ServerConfig::from_env_and_args(&envs, std::iter::empty::<String>(), false)
            .expect("multi-tenant + compress + tls reload + http3 parses");
        assert_eq!(cfg.tenants.len(), 2);
        assert_eq!(cfg.tenants[0].host, "a.example.com");
        assert_eq!(cfg.tenants[0].tls_cert, Some(PathBuf::from("/tls/a.pem")));
        assert_eq!(cfg.tenants[0].tls_key, Some(PathBuf::from("/tls/a.key")));
        assert_eq!(cfg.tenants[1].host, "b.example.com");
        assert_eq!(cfg.tenants[1].tls_cert, Some(PathBuf::from("/tls/b.pem")));
        assert_eq!(cfg.tenants[1].tls_key, Some(PathBuf::from("/tls/b.key")));
        assert_eq!(cfg.tenants[1].instances_per_thread, Some(8));
        assert!(cfg.compress);
        assert_eq!(cfg.tls_reload_secs, Some(30));
        assert!(cfg.http3);
        assert_eq!(cfg.http3_alt_svc_port, Some(443));

        // Mixed per-tenant TLS without global fallback must fail.
        let mixed_envs = vec![
            "LARAVEL_WASI_TENANTS=a.example.com=/srv/a.wasm,cert=/tls/a.pem,key=/tls/a.key; b.example.com=/srv/b.wasm".into(),
        ];
        assert!(
            ServerConfig::from_env_and_args(&mixed_envs, std::iter::empty::<String>(), false)
                .is_err()
        );

        // --http3 without TLS must fail.
        assert!(ServerConfig::from_args(["--http3".into(), "app.wasm".into()]).is_err());
        // --http3-alt-svc-port without --http3 must fail.
        assert!(
            ServerConfig::from_args([
                "--http3-alt-svc-port".into(),
                "443".into(),
                "app.wasm".into()
            ])
            .is_err()
        );
        // --tls-reload-secs without TLS must fail.
        assert!(
            ServerConfig::from_args(["--tls-reload-secs".into(), "10".into(), "app.wasm".into()])
                .is_err()
        );
        // Half-configured per-tenant cert without key must fail.
        assert!(
            ServerConfig::from_args([
                "--tenant".into(),
                "a.example.com=/srv/a.wasm,cert=/tls/a.pem".into(),
            ])
            .is_err()
        );
    }
}
