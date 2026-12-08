//! Production-ready low-overhead Wasmtime custom host for `laravel-wasi` Mailbox v2 guests.
//!
//! Architecture:
//! - Per-CPU `SO_REUSEPORT` worker threads (cgroup v2/v1 quota-aware via `--threads auto`), each
//!   running a `current_thread` Tokio runtime with its own thread-local instance pool (zero
//!   cross-thread locks on the request hot path).
//! - Wasmtime 51.0.0 pooling allocator (on by default), AOT `.cwasm` precompilation (`--precompile`
//!   and `--target`), per-instance linear memory limits, configurable reuse/recycling, and optional
//!   path-scoped epoch interruption (`--epoch-path`).
//! - Zero-host-call Mailbox v2 shared-memory ABI with direct wire formatting from Wasm linear
//!   memory into the connection write buffer.
//! - Pre-loaded in-memory static assets with `.br`/`.gz` negotiation served with zero guest calls.
//! - Kubernetes lifecycle: `--admin-addr` (`/healthz`, `/livez`, `/readyz`, Prometheus `/metrics`),
//!   graceful `SIGTERM`/`SIGINT` drain (`--shutdown-timeout-ms`), structured `--log-format json`
//!   with W3C `traceparent`, and `--tenant` multi-tenant `Host` routing.

mod assets;
mod compress;
mod config;
mod h2;
mod h3;
mod http;
mod imports;
mod k8s;
mod pool;
mod tenant;
mod tls;

use std::cell::RefCell;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::{Arc, mpsc};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use wasmtime::Result;

pub use crate::config::{AssetMount, EpochMode, ServerConfig};
pub use crate::k8s::{LogFormat, MetricsMode, RuntimeState, detect_threads};
pub use crate::pool::{ModuleSource, precompile_bytes, precompile_module};
pub use crate::tenant::TenantConfig;

use crate::assets::AssetStore;
use crate::http::{
    HttpTimeouts, TenantSlot, WorkerClock, WorkerRouter, handle_conn, handle_conn_tls,
};
use crate::k8s::{AccessLogger, serve_admin_listener, wait_for_shutdown_signal};
use crate::pool::{CompiledEngine, EngineSet, WorkerPool};

fn bind_reuseport(addr: SocketAddr) -> Result<TcpListener> {
    let domain = if addr.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let sock = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    sock.set_reuse_address(true)?;
    sock.set_reuse_port(true)?;
    sock.set_nonblocking(true)?;
    sock.bind(&addr.into())?;
    sock.listen(1024)?;
    let std_listener: std::net::TcpListener = sock.into();
    Ok(TcpListener::from_std(std_listener)?)
}

#[derive(Clone)]
struct SharedEngineBundle {
    primary: Arc<CompiledEngine>,
    epoch_only: Option<Arc<CompiledEngine>>,
    epoch_paths: Vec<String>,
    epoch_ticks: u64,
    max_memory_mib: usize,
    instances_per_thread: usize,
    assets: Arc<AssetStore>,
}

/// Run `laravel-wasi-server` (or precompile a `.cwasm` artifact and exit if `--precompile` is set).
pub fn run(config: ServerConfig) -> Result<()> {
    run_with_source(config, None)
}

/// Run `laravel-wasi-server` using an explicit [`ModuleSource`] (such as an in-memory OCI Wasm
/// layer or node-side AOT artifact from `containerd-shim-laravel-v1`).
pub fn run_with_source(config: ServerConfig, source: Option<&ModuleSource>) -> Result<()> {
    if let Some(ref output_path) = config.precompile {
        let input_path = config
            .module_path
            .as_deref()
            .ok_or_else(|| wasmtime::format_err!("--precompile requires an input <module.wasm>"))?;
        let epoch_enabled = !matches!(config.epoch_mode, EpochMode::Disabled);
        return precompile_module(
            input_path,
            output_path,
            config.target.as_deref(),
            epoch_enabled,
        );
    }

    let mut _engine_sets: Vec<EngineSet> = Vec::new();
    let default_bundle: Option<SharedEngineBundle> = if let Some(src) = source {
        let set = EngineSet::load_from_source(
            src,
            &config,
            config.max_memory_mib,
            config.instances_per_thread,
        )?;
        let assets = Arc::new(AssetStore::load(
            &config.assets,
            config.assets_cache_control.as_deref(),
        )?);
        let bundle = SharedEngineBundle {
            primary: Arc::clone(&set.primary),
            epoch_only: set.epoch_only.as_ref().map(Arc::clone),
            epoch_paths: set.epoch_paths.clone(),
            epoch_ticks: set.epoch_ticks,
            max_memory_mib: config.max_memory_mib,
            instances_per_thread: config.instances_per_thread,
            assets,
        };
        _engine_sets.push(set);
        Some(bundle)
    } else if let Some(ref path) = config.module_path {
        let set = EngineSet::load_for(
            path,
            &config,
            config.max_memory_mib,
            config.instances_per_thread,
        )?;
        let assets = Arc::new(AssetStore::load(
            &config.assets,
            config.assets_cache_control.as_deref(),
        )?);
        let bundle = SharedEngineBundle {
            primary: Arc::clone(&set.primary),
            epoch_only: set.epoch_only.as_ref().map(Arc::clone),
            epoch_paths: set.epoch_paths.clone(),
            epoch_ticks: set.epoch_ticks,
            max_memory_mib: config.max_memory_mib,
            instances_per_thread: config.instances_per_thread,
            assets,
        };
        _engine_sets.push(set);
        Some(bundle)
    } else {
        None
    };

    let mut tenant_bundles: Vec<(String, SharedEngineBundle)> =
        Vec::with_capacity(config.tenants.len());
    for tenant in &config.tenants {
        let mem = tenant.max_memory_mib.unwrap_or(config.max_memory_mib);
        let inst = tenant
            .instances_per_thread
            .unwrap_or(config.instances_per_thread);
        let set = EngineSet::load_for(&tenant.module_path, &config, mem, inst)?;
        let assets = Arc::new(AssetStore::load(
            &tenant.assets,
            config.assets_cache_control.as_deref(),
        )?);
        let bundle = SharedEngineBundle {
            primary: Arc::clone(&set.primary),
            epoch_only: set.epoch_only.as_ref().map(Arc::clone),
            epoch_paths: set.epoch_paths.clone(),
            epoch_ticks: set.epoch_ticks,
            max_memory_mib: mem,
            instances_per_thread: inst,
            assets,
        };
        _engine_sets.push(set);
        tenant_bundles.push((tenant.host.clone(), bundle));
    }

    let metrics_mode = if config.admin_addr.is_some() {
        MetricsMode::Enabled
    } else {
        MetricsMode::Disabled
    };
    let state = RuntimeState::new(config.threads, metrics_mode);
    let access_log = match config.log_format {
        LogFormat::Json => Some(AccessLogger::spawn_stderr(Arc::clone(&state))),
        LogFormat::Off => None,
    };
    let timeouts = HttpTimeouts {
        read: config.read_timeout,
        idle: config.idle_timeout,
        max_body_bytes: config.max_body_bytes,
        compress: config.compress,
        alt_svc_port: config
            .http3
            .then(|| config.http3_alt_svc_port.unwrap_or(config.listen.port())),
    };

    // Load optional TLS bundle (global + per-tenant SNI certs) before spawning workers so invalid
    // cert/key pairs or mismatched tenant SANs fail fast.
    let mut tenant_certs: Vec<(String, std::path::PathBuf, std::path::PathBuf)> = Vec::new();
    for t in &config.tenants {
        match (&t.tls_cert, &t.tls_key) {
            (Some(c), Some(k)) => tenant_certs.push((t.host.clone(), c.clone(), k.clone())),
            (None, None) => {}
            _ => wasmtime::bail!("tenant {:?} must specify both TLS cert and key", t.host),
        }
    }
    if config.tls_cert.is_none()
        && !tenant_certs.is_empty()
        && let Some(missing) = config.tenants.iter().find(|t| t.tls_cert.is_none())
    {
        wasmtime::bail!(
            "tenant {:?} has no TLS certificate/key and no global --tls-cert/--tls-key fallback is configured",
            missing.host
        );
    }
    let tls_bundle = tls::from_config(
        config.tls_cert.as_deref(),
        config.tls_key.as_deref(),
        &tenant_certs,
    )?;
    let quic_server_config = if config.http3 {
        let bundle = tls_bundle.as_ref().ok_or_else(|| {
            wasmtime::format_err!(
                "--http3 requires TLS (--tls-cert/--tls-key or per-tenant cert/key)"
            )
        })?;
        Some(bundle.build_quic_server_config(config.threads, config.idle_timeout)?)
    } else {
        None
    };

    // Bind the optional admin listener synchronously before spawning workers so port conflicts
    // fail fast instead of leaving HTTP workers running without probes.
    let std_admin_listener = if let Some(addr) = config.admin_addr {
        let l = std::net::TcpListener::bind(addr)?;
        l.set_nonblocking(true)?;
        Some(l)
    } else {
        None
    };

    // Spawn control thread for SIGTERM/SIGINT graceful drain, SIGHUP/poll TLS hot-reload, and
    // optional Kubernetes admin server.
    let control_state = Arc::clone(&state);
    let control_reloader = tls_bundle.as_ref().map(|b| Arc::clone(&b.reloader));
    let tls_reload_secs = config.tls_reload_secs;
    let control_thread = std::thread::Builder::new()
        .name("laravel-control".into())
        .spawn(move || -> Result<()> {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            rt.block_on(async move {
                let sig_state = Arc::clone(&control_state);
                tokio::spawn(async move {
                    wait_for_shutdown_signal().await;
                    sig_state.begin_drain();
                });
                if let Some(reloader) = control_reloader {
                    let reload_state = Arc::clone(&control_state);
                    tokio::spawn(async move {
                        run_tls_reloader(reloader, reload_state, tls_reload_secs).await;
                    });
                }
                if let Some(std_listener) = std_admin_listener {
                    let listener = TcpListener::from_std(std_listener)?;
                    serve_admin_listener(listener, Arc::clone(&control_state)).await?;
                } else {
                    control_state.notified_finished().await;
                }
                Ok(())
            })
        })?;

    let (ready_tx, ready_rx) = mpsc::channel::<std::result::Result<(), String>>();
    let mut handles = Vec::with_capacity(config.threads);
    for idx in 0..config.threads {
        let cfg = config.clone();
        let default_bundle = default_bundle.clone();
        let tenant_bundles = tenant_bundles.clone();
        let state = Arc::clone(&state);
        let access_log = access_log.clone();
        let tls_acceptor = tls_bundle.as_ref().map(|b| b.acceptor.clone());
        let quic_cfg = quic_server_config.clone();
        let tx = ready_tx.clone();

        let handle = std::thread::Builder::new()
            .name(format!("laravel-w-{idx}"))
            .spawn(move || -> Result<()> {
                let err_tx = tx.clone();
                let init_and_run = || -> Result<()> {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    let local = tokio::task::LocalSet::new();
                    rt.block_on(local.run_until(async move {
                        let router = if tenant_bundles.is_empty() {
                            let b = default_bundle.expect("validated non-empty default bundle");
                            let pool = Rc::new(RefCell::new(WorkerPool::new_with_limits(
                                b.primary,
                                b.epoch_only,
                                b.epoch_paths,
                                &cfg,
                                b.epoch_ticks,
                                b.max_memory_mib,
                                b.instances_per_thread,
                            )?));
                            Rc::new(WorkerRouter::Single {
                                pool,
                                assets: b.assets,
                            })
                        } else {
                            let mut map = HashMap::with_capacity(tenant_bundles.len());
                            for (host, b) in tenant_bundles {
                                let pool = Rc::new(RefCell::new(WorkerPool::new_with_limits(
                                    b.primary,
                                    b.epoch_only,
                                    b.epoch_paths,
                                    &cfg,
                                    b.epoch_ticks,
                                    b.max_memory_mib,
                                    b.instances_per_thread,
                                )?));
                                map.insert(
                                    host,
                                    TenantSlot {
                                        pool,
                                        assets: b.assets,
                                    },
                                );
                            }
                            let default = if let Some(b) = default_bundle {
                                let pool = Rc::new(RefCell::new(WorkerPool::new_with_limits(
                                    b.primary,
                                    b.epoch_only,
                                    b.epoch_paths,
                                    &cfg,
                                    b.epoch_ticks,
                                    b.max_memory_mib,
                                    b.instances_per_thread,
                                )?));
                                Some(TenantSlot {
                                    pool,
                                    assets: b.assets,
                                })
                            } else {
                                None
                            };
                            Rc::new(WorkerRouter::Multi {
                                tenants: map,
                                default,
                            })
                        };

                        let clock = WorkerClock::spawn();
                        let h2_tracker = Rc::new(h2::ConnTracker::new());
                        let tls_handshakes = tls_acceptor
                            .as_ref()
                            .map(|_| Arc::new(Semaphore::new(tls::MAX_CONCURRENT_HANDSHAKES)));
                        let listener = bind_reuseport(cfg.listen)?;
                        let h3_task = if let Some(quic_cfg) = quic_cfg {
                            let endpoint = h3::bind_endpoint(cfg.listen, quic_cfg)?;
                            Some(tokio::task::spawn_local(h3::serve_endpoint(
                                endpoint,
                                Rc::clone(&router),
                                timeouts,
                                Arc::clone(&state),
                                access_log.clone(),
                                cfg.shutdown_timeout,
                                Rc::clone(&h2_tracker),
                            )))
                        } else {
                            None
                        };
                        let _ = tx.send(Ok(()));

                        loop {
                            tokio::select! {
                                biased;
                                () = state.notified_shutdown() => break,
                                accepted = listener.accept() => {
                                    let (stream, _) = accepted?;
                                    let router = Rc::clone(&router);
                                    let clock = clock.clone_handle();
                                    let conn_state = Arc::clone(&state);
                                    let conn_log = access_log.clone();
                                    if let Some(ref acceptor) = tls_acceptor {
                                        let acceptor = acceptor.clone();
                                        let hs_slots = Arc::clone(
                                            tls_handshakes.as_ref().expect("semaphore initialized"),
                                        );
                                        let tracker = Rc::clone(&h2_tracker);
                                        let shutdown_timeout = cfg.shutdown_timeout;
                                        let _ = stream.set_nodelay(true);
                                        tokio::task::spawn_local(async move {
                                            let Ok(_permit) = hs_slots.try_acquire_owned() else {
                                                drop(stream);
                                                return;
                                            };
                                            let hs_timeout = tls::handshake_timeout(timeouts.read);
                                            let hs_res = tokio::select! {
                                                biased;
                                                () = conn_state.notified_shutdown() => return,
                                                res = tokio::time::timeout(
                                                    hs_timeout,
                                                    acceptor.accept(stream),
                                                ) => res,
                                            };
                                            let Ok(Ok(tls_stream)) = hs_res else {
                                                return;
                                            };
                                            drop(_permit);
                                            let is_h2 = tls_stream.get_ref().1.alpn_protocol()
                                                == Some(b"h2".as_slice());
                                            if is_h2 {
                                                Box::pin(h2::serve_connection(
                                                    tls_stream,
                                                    router,
                                                    timeouts,
                                                    conn_state,
                                                    conn_log,
                                                    shutdown_timeout,
                                                    tracker,
                                                ))
                                                .await;
                                            } else {
                                                Box::pin(handle_conn_tls(
                                                    tls_stream,
                                                    router,
                                                    timeouts,
                                                    clock,
                                                    conn_state,
                                                    conn_log,
                                                ))
                                                .await;
                                            }
                                        });
                                    } else {
                                        tokio::task::spawn_local(handle_conn(
                                            stream, router, timeouts, clock, conn_state, conn_log,
                                        ));
                                    }
                                }
                            }
                        }

                        // Drain in-flight requests and active HTTP/2 + HTTP/3 connections up to
                        // the shared shutdown deadline.
                        let _ = state.wait_drained(cfg.shutdown_timeout).await;
                        let h2_deadline = tokio::time::Instant::now()
                            + state.remaining_drain(cfg.shutdown_timeout);
                        h2_tracker.wait_closed(h2_deadline).await;
                        if let Some(task) = h3_task {
                            let _ = tokio::time::timeout_at(h2_deadline, task).await;
                        }
                        Ok(())
                    }))
                };
                let res = init_and_run();
                if let Err(ref e) = res {
                    let _ = err_tx.send(Err(e.to_string()));
                }
                res
            })?;
        handles.push(handle);
    }
    drop(ready_tx);

    let mut startup_err: Option<String> = None;
    for _ in 0..config.threads {
        match ready_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(msg)) => {
                startup_err.get_or_insert(msg);
                state.begin_drain();
            }
            Err(_) => {
                startup_err.get_or_insert_with(|| "worker exited during startup".into());
                state.begin_drain();
                break;
            }
        }
    }

    if startup_err.is_none() {
        state.set_ready();
    }

    let mut first_worker_err: Option<wasmtime::Error> = None;
    for h in handles {
        match h.join() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                if first_worker_err.is_none() {
                    first_worker_err = Some(e);
                }
            }
            Err(_) => {
                if first_worker_err.is_none() {
                    first_worker_err = Some(wasmtime::format_err!("worker panicked"));
                }
            }
        }
    }
    state.mark_finished();
    let control_res = control_thread
        .join()
        .map_err(|_| wasmtime::format_err!("control thread panicked"))?;

    if let Some(err) = first_worker_err {
        return Err(err);
    }
    if let Some(msg) = startup_err {
        return Err(wasmtime::format_err!("{msg}"));
    }
    control_res
}

async fn run_tls_reloader(
    reloader: Arc<tls::DynamicCertResolver>,
    state: Arc<RuntimeState>,
    poll_secs: Option<u64>,
) {
    let mut interval = poll_secs.map(|s| {
        let mut iv = tokio::time::interval(std::time::Duration::from_secs(s));
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        iv
    });
    if let Some(ref mut iv) = interval {
        // Consume the immediate first tick so polling waits one full interval after startup.
        iv.tick().await;
    }

    #[cfg(unix)]
    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();

    loop {
        #[cfg(unix)]
        {
            tokio::select! {
                biased;
                () = state.notified_shutdown() => break,
                _ = async {
                    match sighup.as_mut() {
                        Some(sig) => { sig.recv().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    match reloader.reload() {
                        Ok(()) => state.record_tls_reload(true),
                        Err(err) => {
                            state.record_tls_reload(false);
                            eprintln!("laravel-wasi-server: SIGHUP TLS reload failed (keeping previous certs): {err}");
                        }
                    }
                }
                _ = async {
                    match interval.as_mut() {
                        Some(iv) => { iv.tick().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    if let Some(res) = reloader.reload_if_changed() {
                        match res {
                            Ok(()) => state.record_tls_reload(true),
                            Err(err) => {
                                state.record_tls_reload(false);
                                eprintln!("laravel-wasi-server: TLS poll reload failed (keeping previous certs): {err}");
                            }
                        }
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            tokio::select! {
                biased;
                () = state.notified_shutdown() => break,
                _ = async {
                    match interval.as_mut() {
                        Some(iv) => { iv.tick().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    if let Some(res) = reloader.reload_if_changed() {
                        match res {
                            Ok(()) => state.record_tls_reload(true),
                            Err(err) => {
                                state.record_tls_reload(false);
                                eprintln!("laravel-wasi-server: TLS poll reload failed (keeping previous certs): {err}");
                            }
                        }
                    }
                }
            }
        }
    }
}
