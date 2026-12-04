//! The core of the laravel-wasi host: a Wasmtime engine that serves one `wasi:http` component, the
//! one `laravel::main!` builds for `wasm32-wasip2`.
//!
//! ```no_run
//! # async fn serve() -> Result<(), Box<dyn std::error::Error>> {
//! use laravel_wasi_host_core::{Host, Options};
//!
//! let host = Host::load("app.wasm", Options::default())?;
//! let listener = tokio::net::TcpListener::bind("127.0.0.1:8000").await?;
//! host.serve(listener, laravel_wasi_host_core::shutdown_signal()).await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Instances
//!
//! A request is answered by an instance of the component, which answers one request at a time. An
//! instance answers [`Limits::requests_per_instance`] requests and is then dropped; while it waits
//! for its next one it is dropped after [`Limits::idle`]. Requests beyond
//! [`Limits::concurrent_requests`] wait for their turn.
//!
//! # Limits
//!
//! An instance whose memory would grow past [`Limits::memory`] is refused the growth, which a Rust
//! guest turns into a trap. A request that has no response after [`Limits::request`] is answered
//! `504`, and its instance is dropped, whether the guest was computing or waiting. A trap is answered
//! `500`. Neither takes the host down: the next request gets a new instance. The limit on a request
//! covers its response's body, so a stream such as server-sent events ends when it is reached.
//!
//! # The client's address
//!
//! `wasi:http` has no peer address, so the host writes it in the [`CLIENT_ADDR_HEADER`] header, over
//! anything the client sent there, and names that header in the guest's `LARAVEL_CLIENT_ADDR_HEADER`.

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Component as PathComponent, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{HeaderName, HeaderValue, Response, StatusCode};
use http_body_util::{BodyExt as _, Full, LengthLimitError, Limited};
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use hyper_util::server::graceful::GracefulShutdown;
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use wasmtime::component::{Component, Linker, ResourceTable, TaskGroupId};
use wasmtime::error::Context as _;
use wasmtime::{Config, Engine, Store, StoreContextMut, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_http::handler::{
    ExpirationError, HandlerState, Instance, ProxyHandler, ProxyPre, ShouldAccept,
    WorkerExpiration, WorkerState, WorkerStatus,
};
use wasmtime_wasi_http::{ErrorResponse, WasiBody, WasiHttpCtx, WasiHttpCtxView, WasiHttpView};

/// The header the host reports the client's address in, as `ip:port`.
pub const CLIENT_ADDR_HEADER: &str = "laravel-client-addr";

pub mod console;
mod manifest;
mod outbound;
pub use laravel_wasi_host_providers::Providers;
use laravel_wasi_host_providers::ProvidersCtx;
pub use laravel_wasi_manifest::AllowedHost;
pub use manifest::{ManifestConfig, RemoteConsoleConfig};

/// How often the engine's epoch advances: the precision of [`Limits::request`] for a guest that is
/// computing.
const EPOCH: Duration = Duration::from_millis(50);

/// What an instance and its requests may use.
#[derive(Debug, Clone)]
pub struct Limits {
    /// The most linear memory an instance may have, in bytes.
    pub memory: usize,
    /// How long a request may take, booting its instance included.
    pub request: Duration,
    /// How long an instance waits for its next request before it is dropped.
    pub idle: Duration,
    /// How many requests an instance answers before it is dropped. With `1`, every request gets a
    /// fresh instance, as under `wasmtime serve` and Spin.
    pub requests_per_instance: usize,
    /// How many requests are answered at once, and so how many instances exist at once.
    pub concurrent_requests: usize,
    /// The maximum request body size in bytes, or no host limit.
    pub max_body: Option<usize>,
    /// How long requests in flight are given to finish once shutdown starts.
    pub shutdown: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory: 512 * 1024 * 1024,
            request: Duration::from_secs(30),
            idle: Duration::from_secs(60),
            requests_per_instance: 1,
            concurrent_requests: 64,
            max_body: None,
            shutdown: Duration::from_secs(30),
        }
    }
}

/// What the guest is given.
#[derive(Clone, Default)]
pub struct Options {
    /// The guest's environment. The host's own is never inherited.
    pub env: Vec<(String, String)>,
    /// Whether the guest may reach any host, over sockets or `wasi:http`'s outgoing handler. This
    /// overrides [`Options::allowed_hosts`].
    pub network: bool,
    /// The only hosts the guest may reach otherwise: see the `outbound` module. Empty, it reaches
    /// none.
    pub allowed_hosts: Vec<AllowedHost>,
    /// See [`Limits`].
    pub limits: Limits,
    /// The databases, key-value stores and variables behind Spin's interfaces.
    pub providers: Arc<Providers>,
    /// Optional local directory containing built frontend assets (from `app.assets_dir`) served
    /// under `/build/...` before falling through to the guest.
    pub assets_dir: Option<PathBuf>,
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field(
                "env_names",
                &self.env.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            )
            .field("network", &self.network)
            .field("allowed_hosts", &self.allowed_hosts)
            .field("limits", &self.limits)
            .field("providers", &self.providers)
            .field("assets_dir", &self.assets_dir)
            .finish()
    }
}

/// A component, ready to serve.
#[derive(Clone)]
pub struct Host {
    handler: ProxyHandler<Served>,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host")
            .field("options", &self.handler.state().options)
            .finish_non_exhaustive()
    }
}

impl Host {
    /// Compiles the component at `path`. Compiled code is kept in Wasmtime's cache, so the next
    /// start of the same file is fast.
    ///
    /// # Errors
    ///
    /// When the file isn't a component exporting `wasi:http/incoming-handler`, or imports
    /// something the host doesn't provide.
    pub fn load(path: impl AsRef<Path>, options: Options) -> wasmtime::Result<Self> {
        let path = path.as_ref();
        let engine = engine()?;
        let component = Component::from_file(&engine, path)
            .with_context(|| format!("couldn't load the component `{}`", path.display()))?;
        Self::new(&engine, &component, options)
    }

    /// As [`Host::load`], from the component's bytes.
    ///
    /// # Errors
    ///
    /// As [`Host::load`].
    pub fn from_bytes(bytes: &[u8], options: Options) -> wasmtime::Result<Self> {
        let engine = engine()?;
        let component = Component::new(&engine, bytes)?;
        Self::new(&engine, &component, options)
    }

    fn new(engine: &Engine, component: &Component, options: Options) -> wasmtime::Result<Self> {
        wasmtime::ensure!(
            options.limits.requests_per_instance > 0
                && (1..=Semaphore::MAX_PERMITS).contains(&options.limits.concurrent_requests),
            "`requests_per_instance` must be at least 1 and `concurrent_requests` must be in 1..={}",
            Semaphore::MAX_PERMITS
        );
        let mut linker = Linker::<Guest>::new(engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)?;
        outbound::add_to_linker(&mut linker)?;
        wasmtime_wasi_http::p2::add_only_http_to_linker_async(&mut linker)?;
        laravel_wasi_host_providers::add_to_linker(&mut linker, |guest: &mut Guest| {
            ProvidersCtx {
                table: &mut guest.table,
                providers: &guest.providers,
                deadline: guest.deadline,
            }
        })?;
        let pre = linker
            .instantiate_pre(component)
            .and_then(wasmtime_wasi_http::p2::bindings::ProxyPre::new)
            .context("the component doesn't fit the host: it must export `wasi:http/incoming-handler@0.2`")?;

        // Advances the epoch for as long as an engine is alive, which is what interrupts a guest that
        // computes past its deadline.
        let weak = engine.weak();
        std::thread::Builder::new()
            .name("laravel-wasi-epoch".into())
            .spawn(move || {
                while let Some(engine) = weak.upgrade() {
                    engine.increment_epoch();
                    drop(engine);
                    std::thread::sleep(EPOCH);
                }
            })
            .context("couldn't start the epoch thread")?;

        Ok(Self {
            handler: ProxyHandler::new(Served {
                engine: engine.clone(),
                pre: ProxyPre::P2(pre),
                permits: Arc::new(Semaphore::new(options.limits.concurrent_requests)),
                allowed_hosts: options.allowed_hosts.clone().into(),
                options,
                next_instance: AtomicU64::new(1),
            }),
        })
    }

    /// Serves connections accepted on `listener` until `shutdown` resolves, then stops accepting,
    /// lets the requests in flight finish for at most [`Limits::shutdown`], and returns.
    ///
    /// # Errors
    ///
    /// When the listener fails.
    pub async fn serve(
        &self,
        listener: TcpListener,
        shutdown: impl Future<Output = ()>,
    ) -> wasmtime::Result<()> {
        let graceful = GracefulShutdown::new();
        let mut shutdown = std::pin::pin!(shutdown);
        loop {
            let (stream, peer) = tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok(accepted) => accepted,
                    // A connection that failed before it was accepted, or a full descriptor table:
                    // neither is the listener's end.
                    Err(error) => {
                        tracing::warn!("couldn't accept a connection: {error}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                },
                () = &mut shutdown => break,
            };
            let _ = stream.set_nodelay(true);
            let host = self.clone();
            let service = hyper::service::service_fn(move |request| {
                let host = host.clone();
                async move { Ok::<_, std::convert::Infallible>(host.respond(request, peer).await) }
            });
            let connection = auto::Builder::new(TokioExecutor::new())
                .serve_connection_with_upgrades(TokioIo::new(stream), service)
                .into_owned();
            let connection = graceful.watch(connection);
            tokio::spawn(async move {
                if let Err(error) = connection.await {
                    tracing::debug!("a connection ended with an error: {error}");
                }
            });
        }
        drop(listener);

        let limit = self.handler.state().options.limits.shutdown;
        if tokio::time::timeout(limit, graceful.shutdown())
            .await
            .is_err()
        {
            tracing::warn!(
                "requests were still in flight {limit:?} after shutdown started, and were dropped"
            );
        }
        Ok(())
    }

    /// Answers one request, as from `peer`.
    pub async fn respond<B>(
        &self,
        request: http::Request<B>,
        peer: SocketAddr,
    ) -> Response<WasiBody>
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<wasmtime_wasi_http::Error>,
    {
        let state = self.handler.state();
        if let Some(assets_dir) = &state.options.assets_dir
            && let Some(response) =
                try_serve_asset(assets_dir, request.method(), request.uri().path())
        {
            return response;
        }
        // One deadline covers the wait for a turn, the body, the guest, and the response's body.
        let now = tokio::time::Instant::now();
        let deadline = now
            .checked_add(state.options.limits.request)
            .unwrap_or_else(|| now + Duration::from_secs(86_400 * 365));
        let Ok(permit) = Arc::clone(&state.permits).acquire_owned().await else {
            return plain(StatusCode::SERVICE_UNAVAILABLE);
        };
        let mut request = request.map(|body| body.map_err(Into::into).boxed_unsync());
        if let Some(limit) = state.options.limits.max_body {
            if http_body::Body::size_hint(request.body()).lower() > limit as u64 {
                return plain(StatusCode::PAYLOAD_TOO_LARGE);
            }
            let (parts, body) = request.into_parts();
            let body = match tokio::time::timeout_at(deadline, Limited::new(body, limit).collect())
                .await
            {
                Ok(Ok(body)) => body,
                Ok(Err(error)) if error.is::<LengthLimitError>() => {
                    return plain(StatusCode::PAYLOAD_TOO_LARGE);
                }
                Ok(Err(_)) => return plain(StatusCode::BAD_REQUEST),
                Err(_) => return plain(StatusCode::GATEWAY_TIMEOUT),
            };
            request = http::Request::from_parts(
                parts,
                body.map_err(|never| match never {}).boxed_unsync(),
            );
        }
        if tokio::time::Instant::now() >= deadline {
            return plain(StatusCode::GATEWAY_TIMEOUT);
        }
        if let Ok(peer) = HeaderValue::from_str(&peer.to_string()) {
            request
                .headers_mut()
                .insert(HeaderName::from_static(CLIENT_ADDR_HEADER), peer);
        }

        // The instance's boot also counts against the deadline.
        match tokio::time::timeout_at(deadline, self.handler.handle(deadline, request)).await {
            // The request's turn lasts until its response's body has been sent.
            Ok(Ok(response)) => response.map(|body| {
                Held {
                    body,
                    deadline: Some(Box::pin(tokio::time::sleep_until(deadline))),
                    _permit: permit,
                }
                .boxed_unsync()
            }),
            Ok(Err(error)) => {
                // A guest computing at the deadline is stopped by the epoch, a trap rather than an
                // expiration.
                let status =
                    if error.is::<ExpirationError>() || tokio::time::Instant::now() >= deadline {
                        StatusCode::GATEWAY_TIMEOUT
                    } else if let Some(response) = error.downcast_ref::<ErrorResponse>() {
                        response.status()
                    } else {
                        tracing::error!("a request failed: {error:?}");
                        StatusCode::INTERNAL_SERVER_ERROR
                    };
                plain(status)
            }
            Err(_) => plain(StatusCode::GATEWAY_TIMEOUT),
        }
    }
}

/// A response's body, and the turn its request holds while the body is sent. The body ends with an
/// error at the request's deadline.
struct Held {
    body: WasiBody,
    deadline: Option<Pin<Box<tokio::time::Sleep>>>,
    _permit: OwnedSemaphorePermit,
}

impl http_body::Body for Held {
    type Data = Bytes;
    type Error = wasmtime_wasi_http::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        let Some(deadline) = self.deadline.as_mut() else {
            return Poll::Ready(None);
        };
        if deadline.as_mut().poll(cx).is_ready() {
            self.deadline = None;
            return Poll::Ready(Some(Err(wasmtime_wasi_http::Error::HttpResponseTimeout)));
        }
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.deadline.is_none() || self.body.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}

/// Resolves on ctrl-c and, on Unix, on `SIGTERM`, which is what systemd and Docker send.
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn engine() -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config.epoch_interruption(true);
    // Compiled components are kept on disk between starts. Without a usable cache directory the
    // component is compiled each time.
    if let Ok(cache) = wasmtime::Cache::from_file(None) {
        config.cache(Some(cache));
    }
    Engine::new(&config)
}

fn try_serve_asset(
    assets_dir: &Path,
    method: &http::Method,
    uri_path: &str,
) -> Option<Response<WasiBody>> {
    if *method != http::Method::GET && *method != http::Method::HEAD {
        return None;
    }
    let rel = uri_path.strip_prefix("/build/")?;
    if rel.is_empty() || rel.contains('\0') {
        return None;
    }
    let rel_path = Path::new(rel);
    if rel_path.components().any(|c| {
        matches!(
            c,
            PathComponent::ParentDir | PathComponent::RootDir | PathComponent::Prefix(_)
        )
    }) {
        return None;
    }
    let canonical_root = std::fs::canonicalize(assets_dir).ok()?;
    let candidate = std::fs::canonicalize(canonical_root.join(rel_path)).ok()?;
    if !candidate.starts_with(&canonical_root) || !candidate.is_file() {
        return None;
    }
    let bytes = if *method == http::Method::HEAD {
        Vec::new()
    } else {
        std::fs::read(&candidate).ok()?
    };
    let len = std::fs::metadata(&candidate)
        .map(|m| m.len())
        .unwrap_or(bytes.len() as u64);
    let content_type = match candidate.extension().and_then(|e| e.to_str()) {
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("map") => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    };
    let mut response = Response::new(
        Full::new(Bytes::from(bytes))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static(content_type),
    );
    if let Ok(len_val) = HeaderValue::from_str(&len.to_string()) {
        response
            .headers_mut()
            .insert(http::header::CONTENT_LENGTH, len_val);
    }
    if rel.starts_with("assets/") {
        response.headers_mut().insert(
            http::header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }
    Some(response)
}

fn plain(status: StatusCode) -> Response<WasiBody> {
    let body = status.canonical_reason().unwrap_or("Error");
    let mut response = Response::new(
        Full::new(Bytes::from_static(body.as_bytes()))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    *response.status_mut() = status;
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

/// The epoch ticks that pass `duration` for certain: the next tick may come at any moment.
fn ticks(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis().div_ceil(EPOCH.as_millis()))
        .unwrap_or(u64::MAX)
        .saturating_add(1)
}

/// What a store holds for its instance.
struct Guest {
    table: ResourceTable,
    providers: Arc<Providers>,
    /// When the request the instance is answering ends, which bounds its providers' work.
    deadline: Option<std::time::Instant>,
    reach: outbound::Reach,
    wasi: WasiCtx,
    http: WasiHttpCtx,
    limits: StoreLimits,
}

impl WasiView for Guest {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl WasiHttpView for Guest {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: &mut self.reach,
        }
    }
}

struct Served {
    engine: Engine,
    pre: ProxyPre<Guest>,
    permits: Arc<Semaphore>,
    options: Options,
    allowed_hosts: Arc<[AllowedHost]>,
    next_instance: AtomicU64,
}

impl HandlerState for Served {
    type StoreData = Guest;
    type WorkerExpiration = Expiration;
    type WorkerState = Worker;

    async fn instantiate(&self) -> wasmtime::Result<Instance<Guest, Expiration, Worker>> {
        let limits = &self.options.limits;
        let mut wasi = WasiCtxBuilder::new();
        wasi.inherit_stdout().inherit_stderr();
        wasi.envs(&self.options.env);
        wasi.env("LARAVEL_CLIENT_ADDR_HEADER", CLIENT_ADDR_HEADER);
        let reach = outbound::Reach::new(self.options.network, Arc::clone(&self.allowed_hosts));
        if self.options.network {
            wasi.allow_udp(true);
        }
        if reach.any() {
            let check = reach.clone();
            wasi.allow_tcp(true)
                .allow_ip_name_lookup(true)
                .socket_addr_check(move |addr, using| {
                    let allowed = check.allows(addr, using);
                    Box::pin(async move { allowed })
                });
        }

        let mut store = Store::new(
            &self.engine,
            Guest {
                table: ResourceTable::new(),
                providers: Arc::clone(&self.options.providers),
                // The instance boots inside its first request's time.
                deadline: std::time::Instant::now().checked_add(limits.request),
                reach,
                wasi: wasi.build(),
                http: WasiHttpCtx::new(),
                limits: StoreLimitsBuilder::new().memory_size(limits.memory).build(),
            },
        );
        store.limiter(|guest| &mut guest.limits);
        // A guest past its deadline traps. The deadline is set again as each request starts.
        store.epoch_deadline_trap();
        store.set_epoch_deadline(ticks(limits.request));
        let proxy = self.pre.instantiate_async(&mut store).await?;

        Ok(Instance {
            store,
            proxy,
            view: WasiHttpView::http,
            expiration: Expiration {
                idle: limits.idle,
                request: limits.request,
                sleep: Box::pin(tokio::time::sleep(Duration::MAX)),
            },
            state: Worker {
                id: self.next_instance.fetch_add(1, Ordering::Relaxed),
                requests: limits.requests_per_instance,
            },
        })
    }
}

struct Worker {
    id: u64,
    requests: usize,
}

impl WorkerState for Worker {
    type StoreData = Guest;
    /// The request's deadline, set when it was admitted.
    type RequestData = tokio::time::Instant;

    fn should_accept_request(&self, concurrent: usize, total: usize) -> ShouldAccept {
        if total >= self.requests {
            ShouldAccept::Never
        } else if concurrent >= 1 {
            // The entry answers one request at a time.
            ShouldAccept::No
        } else {
            ShouldAccept::Yes
        }
    }

    fn on_request_start(
        &self,
        mut store: StoreContextMut<'_, Guest>,
        deadline: tokio::time::Instant,
        _: TaskGroupId,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + Sync + 'static>> {
        store.data_mut().deadline = Some(deadline.into_std());
        store.set_epoch_deadline(ticks(
            deadline.saturating_duration_since(tokio::time::Instant::now()),
        ));
        Box::pin(tokio::time::sleep_until(deadline))
    }

    fn drop(&self, store: Store<Guest>, result: wasmtime::Result<()>) {
        if let Err(error) = result {
            tracing::error!("instance {} failed: {error:?}", self.id);
        }
        drop(store);
    }
}

/// Drops an instance that has been idle, or on one request, for too long. The second is a backstop:
/// the request's own timer may not be polled while the guest computes.
struct Expiration {
    idle: Duration,
    request: Duration,
    sleep: Pin<Box<tokio::time::Sleep>>,
}

impl WorkerExpiration for Expiration {
    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        status: WorkerStatus,
        start: Instant,
    ) -> Poll<()> {
        let timeout = match status {
            WorkerStatus::Idle => self.idle,
            // A little after the request's own timer, which answers the client.
            WorkerStatus::Requests | WorkerStatus::PostReturn => {
                self.request.saturating_add(Duration::from_secs(1))
            }
        };
        let Some(deadline) = start.checked_add(timeout) else {
            return Poll::Pending;
        };
        let deadline = deadline.into();
        if self.sleep.deadline() != deadline {
            self.sleep.as_mut().reset(deadline);
        }
        self.sleep.as_mut().poll(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_that_are_not_a_component_are_refused() {
        assert!(Host::from_bytes(b"not a component", Options::default()).is_err());
    }

    #[test]
    fn a_core_module_is_refused() {
        assert!(Host::from_bytes(b"\0asm\x01\0\0\0", Options::default()).is_err());
    }

    #[test]
    fn a_component_without_the_handler_is_refused() {
        let error = Host::from_bytes(b"\0asm\x0d\0\x01\0", Options::default()).unwrap_err();
        assert!(
            format!("{error:#}").contains("wasi:http/incoming-handler"),
            "{error:#}"
        );
    }

    #[test]
    fn a_deadline_is_at_least_one_tick_away() {
        assert_eq!(ticks(Duration::ZERO), 1);
        assert_eq!(ticks(Duration::from_secs(1)), 21);
        assert_eq!(ticks(Duration::MAX), u64::MAX);
    }

    #[test]
    fn assets_dir_serves_build_files_and_blocks_traversal() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "laravel-wasi-host-assets-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("assets/app.js"), b"console.log('ok');").unwrap();

        let resp = try_serve_asset(&dir, &http::Method::GET, "/build/assets/app.js").unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(http::header::CONTENT_TYPE).unwrap(),
            "application/javascript; charset=utf-8"
        );
        assert!(
            try_serve_asset(&dir, &http::Method::GET, "/build/../secret.txt").is_none(),
            "path traversal must be rejected"
        );
        assert!(
            try_serve_asset(&dir, &http::Method::POST, "/build/assets/app.js").is_none(),
            "non-GET/HEAD requests must fall through to guest"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
