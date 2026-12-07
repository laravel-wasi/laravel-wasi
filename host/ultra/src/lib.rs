//! Production-ready ultra-low-overhead Wasmtime custom host for `laravel-wasi` Mailbox v2 guests.
//!
//! Architecture:
//! - Per-CPU `SO_REUSEPORT` worker threads, each running a `current_thread` Tokio runtime with its
//!   own thread-local instance pool (zero cross-thread locks on the request hot path).
//! - Wasmtime 51.0.0 pooling allocator (on by default), per-instance linear memory limits,
//!   configurable reuse/recycling, and optional path-scoped epoch interruption (`--epoch-path`).
//! - Zero-host-call Mailbox v2 shared-memory ABI with direct wire formatting from Wasm linear
//!   memory into the connection write buffer.
//! - Pre-loaded in-memory static assets served with zero guest calls.

mod assets;
mod config;
mod http;
mod imports;
mod pool;

use std::cell::RefCell;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::TcpListener;
use wasmtime::Result;

pub use crate::config::{AssetMount, EpochMode, UltraConfig};

use crate::assets::AssetStore;
use crate::http::{HttpTimeouts, WorkerClock, handle_conn};
use crate::pool::{EngineSet, WorkerPool};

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

/// Run the ultra host until all worker threads exit.
pub fn run(config: UltraConfig) -> Result<()> {
    let engines = EngineSet::load(&config)?;
    let assets = Arc::new(AssetStore::load(
        &config.assets,
        config.assets_cache_control.as_deref(),
    )?);
    let timeouts = HttpTimeouts {
        read: config.read_timeout,
        idle: config.idle_timeout,
        max_body_bytes: config.max_body_bytes,
    };

    let mut handles = Vec::with_capacity(config.threads);
    for idx in 0..config.threads {
        let primary = Arc::clone(&engines.primary);
        let epoch_only = engines.epoch_only.as_ref().map(Arc::clone);
        let epoch_paths = engines.epoch_paths.clone();
        let epoch_ticks = engines.epoch_ticks;
        let cfg = config.clone();
        let assets = Arc::clone(&assets);

        let handle = std::thread::Builder::new()
            .name(format!("ultra-{idx}"))
            .spawn(move || -> Result<()> {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                let local = tokio::task::LocalSet::new();
                rt.block_on(local.run_until(async move {
                    let pool = Rc::new(RefCell::new(WorkerPool::new(
                        primary,
                        epoch_only,
                        epoch_paths,
                        &cfg,
                        epoch_ticks,
                    )?));
                    let clock = WorkerClock::spawn();
                    let listener = bind_reuseport(cfg.listen)?;
                    loop {
                        let (stream, _) = listener.accept().await?;
                        let pool = Rc::clone(&pool);
                        let assets = Arc::clone(&assets);
                        let clock = clock.clone_handle();
                        tokio::task::spawn_local(handle_conn(
                            stream, pool, assets, timeouts, clock,
                        ));
                    }
                }))
            })?;
        handles.push(handle);
    }

    for h in handles {
        h.join()
            .map_err(|_| wasmtime::format_err!("worker panicked"))??;
    }
    Ok(())
}
