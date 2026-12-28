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
pub mod triggers;
pub use laravel_wasi_host_providers::Providers;
use laravel_wasi_host_providers::ProvidersCtx;
pub use laravel_wasi_manifest::AllowedHost;
pub use manifest::{ManifestConfig, RemoteConsoleConfig};
pub use triggers::{QueueTrigger, ScheduleTrigger, TriggersConfig};

/// How often the engine's epoch advances: the precision of [`Limits::request`] for a guest that is
/// computing.
const EPOCH: Duration = Duration::from_millis(50);

/// Default WASI Preview 3 request-body collection timeout when buffering uploads on the host
/// (matching `laravel_wasi_p3::DEFAULT_BODY_TIMEOUT`).
const P3_BODY_TIMEOUT: Duration = Duration::from_secs(10);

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
    /// Maximum concurrent in-flight requests multiplexed onto a single WASI Preview 3
    /// (`wasi:http/handler@0.3`) instance. WASI Preview 2 instances always run one request at a
    /// time regardless of this setting.
    pub concurrent_per_instance: usize,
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
            concurrent_per_instance: 16,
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
    /// Background triggers (queue polling and scheduler ticks) run by [`Host::serve`].
    pub triggers: TriggersConfig,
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
            .field("triggers", &self.triggers)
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
        wasmtime_wasi::p3::cli::add_to_linker(&mut linker)?;
        wasmtime_wasi::p3::clocks::add_to_linker(&mut linker)?;
        wasmtime_wasi::p3::filesystem::add_to_linker(&mut linker)?;
        wasmtime_wasi::p3::random::add_to_linker(&mut linker)?;
        if options.network {
            wasmtime_wasi::p3::sockets::add_to_linker(&mut linker)?;
        }
        outbound::add_to_linker(&mut linker)?;
        wasmtime_wasi_http::p2::add_only_http_to_linker_async(&mut linker)?;
        wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
        laravel_wasi_host_providers::add_to_linker(&mut linker, |guest: &mut Guest| {
            let deadline = guest.provider_deadline();
            ProvidersCtx {
                table: &mut guest.table,
                providers: &guest.providers,
                deadline,
            }
        })?;
        let instance_pre = linker.instantiate_pre(component)?;
        let pre = if let Ok(p2) =
            wasmtime_wasi_http::p2::bindings::ProxyPre::new(instance_pre.clone())
        {
            ProxyPre::P2(p2)
        } else if let Ok(p3) = wasmtime_wasi_http::p3::bindings::ServicePre::new(instance_pre) {
            ProxyPre::P3(p3)
        } else {
            wasmtime::bail!(
                "the component doesn't fit the host: it must export `wasi:http/incoming-handler@0.2` or `wasi:http/handler@0.3`"
            );
        };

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
                pre,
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
        let triggers = triggers::TriggerGuard::spawn(self)?;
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
            let peer_header = HeaderValue::from_str(&peer.to_string()).ok();
            let service = hyper::service::service_fn(move |request| {
                let host = host.clone();
                let peer_header = peer_header.clone();
                async move {
                    Ok::<_, std::convert::Infallible>(
                        host.respond_with_peer_header(request, peer_header).await,
                    )
                }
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
        triggers.signal_stop();

        let limit = self.handler.state().options.limits.shutdown;
        let http_drain = async {
            if tokio::time::timeout(limit, graceful.shutdown())
                .await
                .is_err()
            {
                tracing::warn!(
                    "requests were still in flight {limit:?} after shutdown started, and were dropped"
                );
            }
        };
        tokio::join!(http_drain, triggers.shutdown(limit));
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
        let peer_header = HeaderValue::from_str(&peer.to_string()).ok();
        self.respond_with_peer_header(request, peer_header).await
    }

    async fn respond_with_peer_header<B>(
        &self,
        request: http::Request<B>,
        peer_header: Option<HeaderValue>,
    ) -> Response<WasiBody>
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<wasmtime_wasi_http::Error>,
    {
        let state = self.handler.state();
        // One deadline covers the wait for a turn, the body, the guest, and the response's body.
        let now = tokio::time::Instant::now();
        let deadline = now
            .checked_add(state.options.limits.request)
            .unwrap_or_else(|| now + Duration::from_secs(86_400 * 365));
        let permit = match Arc::clone(&state.permits).try_acquire_owned() {
            Ok(permit) => permit,
            Err(tokio::sync::TryAcquireError::Closed) => {
                return plain(StatusCode::SERVICE_UNAVAILABLE);
            }
            Err(tokio::sync::TryAcquireError::NoPermits) => {
                match tokio::time::timeout_at(deadline, Arc::clone(&state.permits).acquire_owned())
                    .await
                {
                    Ok(Ok(permit)) => permit,
                    Ok(Err(_)) => return plain(StatusCode::SERVICE_UNAVAILABLE),
                    Err(_) => return plain(StatusCode::GATEWAY_TIMEOUT),
                }
            }
        };
        // A file under `/build/` takes a turn and its deadline as the guest's requests do.
        if let Some(assets_dir) = &state.options.assets_dir {
            let if_none_match = request
                .headers()
                .get(http::header::IF_NONE_MATCH)
                .and_then(|value| value.to_str().ok());
            let accept_encoding =
                join_header_values(request.headers(), http::header::ACCEPT_ENCODING);
            let asset = try_serve_asset(
                assets_dir,
                request.method(),
                request.uri().path(),
                if_none_match,
                accept_encoding.as_deref(),
            );
            match tokio::time::timeout_at(deadline, asset).await {
                Ok(Some(response)) => {
                    return response.map(|body| Held::new(body, deadline, permit).boxed_unsync());
                }
                Ok(None) => {}
                Err(_) => return plain(StatusCode::GATEWAY_TIMEOUT),
            }
        }
        // Reject invalid request targets at the host boundary before dispatching into a shared
        // WASI 0.3 worker; otherwise Wasmtime's `Prepared::new` exits the worker loop and drops
        // unrelated in-flight requests on the same multiplexed instance.
        if let Err(status) = validate_request_target(&request) {
            return plain(status);
        }
        let mut request = request.map(|body| body.map_err(Into::into).boxed_unsync());
        if let Some(limit) = state.options.limits.max_body {
            if http_body::Body::size_hint(request.body()).lower() > limit as u64 {
                return plain(StatusCode::PAYLOAD_TOO_LARGE);
            }
            let body_deadline = if matches!(state.pre, ProxyPre::P3(_)) {
                p3_body_collection_deadline(tokio::time::Instant::now(), deadline)
            } else {
                deadline
            };
            let (parts, body) = request.into_parts();
            let body =
                match tokio::time::timeout_at(body_deadline, Limited::new(body, limit).collect())
                    .await
                {
                    Ok(Ok(body)) => body,
                    Ok(Err(error)) if error.is::<LengthLimitError>() => {
                        return plain(StatusCode::PAYLOAD_TOO_LARGE);
                    }
                    Ok(Err(_)) => return plain(StatusCode::BAD_REQUEST),
                    Err(_) => {
                        return plain(body_collection_timeout_status(body_deadline, deadline));
                    }
                };
            request = http::Request::from_parts(
                parts,
                body.map_err(|never| match never {}).boxed_unsync(),
            );
        }
        if tokio::time::Instant::now() >= deadline {
            return plain(StatusCode::GATEWAY_TIMEOUT);
        }
        if let Some(peer) = peer_header {
            request
                .headers_mut()
                .insert(HeaderName::from_static(CLIENT_ADDR_HEADER), peer);
        }

        // The instance's boot also counts against the deadline.
        match tokio::time::timeout_at(deadline, self.handler.handle(deadline, request)).await {
            // The request's turn lasts until its response's body has been sent.
            Ok(Ok(response)) => {
                response.map(|body| Held::new(body, deadline, permit).boxed_unsync())
            }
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
///
/// The Tokio sleep timer is armed lazily only if the underlying body yields `Poll::Pending`, so
/// already-buffered responses avoid a heap allocation and timer-wheel registration.
struct Held {
    body: WasiBody,
    deadline_at: tokio::time::Instant,
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    expired: bool,
    _permit: OwnedSemaphorePermit,
}

impl Held {
    fn new(
        body: WasiBody,
        deadline_at: tokio::time::Instant,
        permit: OwnedSemaphorePermit,
    ) -> Self {
        Self {
            body,
            deadline_at,
            sleep: None,
            expired: false,
            _permit: permit,
        }
    }
}

impl http_body::Body for Held {
    type Data = Bytes;
    type Error = wasmtime_wasi_http::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        if self.expired {
            return Poll::Ready(None);
        }
        if tokio::time::Instant::now() >= self.deadline_at {
            self.expired = true;
            return Poll::Ready(Some(Err(wasmtime_wasi_http::Error::HttpResponseTimeout)));
        }
        match Pin::new(&mut self.body).poll_frame(cx) {
            Poll::Ready(ready) => Poll::Ready(ready),
            Poll::Pending => {
                let deadline_at = self.deadline_at;
                let sleep = self
                    .sleep
                    .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(deadline_at)));
                if sleep.as_mut().poll(cx).is_ready() {
                    self.expired = true;
                    return Poll::Ready(Some(Err(wasmtime_wasi_http::Error::HttpResponseTimeout)));
                }
                Poll::Pending
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.expired || self.body.is_end_stream()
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
    config.wasm_component_model_async(true);
    // Compiled components are kept on disk between starts. Without a usable cache directory the
    // component is compiled each time.
    if let Ok(cache) = wasmtime::Cache::from_file(None) {
        config.cache(Some(cache));
    }
    Engine::new(&config)
}

/// Answers a `GET` or `HEAD` for a file under `assets_dir` at `/build/...` or
/// `/_topcoat/assets/...`, or `None` for the guest to answer it. A file named with a content
/// hash, as Vite and Topcoat name their output, may be cached for good; any other is revalidated
/// against its `ETag`. Precompressed `.br` and `.gz` siblings are negotiated via `Accept-Encoding`
/// with `Vary: Accept-Encoding` and per-encoding ETags. The file is read off the async workers.
async fn try_serve_asset(
    assets_dir: &Path,
    method: &http::Method,
    uri_path: &str,
    if_none_match: Option<&str>,
    accept_encoding: Option<&str>,
) -> Option<Response<WasiBody>> {
    if *method != http::Method::GET && *method != http::Method::HEAD {
        return None;
    }
    let (raw_rel, is_topcoat) = if let Some(rel) = uri_path.strip_prefix("/build/") {
        (rel, false)
    } else {
        (uri_path.strip_prefix("/_topcoat/assets/")?, true)
    };
    let rel = if is_topcoat {
        decode_topcoat_rel_path(raw_rel)?
    } else {
        raw_rel.to_owned()
    };
    if rel.is_empty() || rel.contains('\0') {
        return None;
    }
    if Path::new(&rel).components().any(|c| {
        matches!(
            c,
            PathComponent::ParentDir | PathComponent::RootDir | PathComponent::Prefix(_)
        )
    }) {
        return None;
    }
    let immutable = Path::new(&rel)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            if is_topcoat {
                topcoat_fingerprinted(name)
            } else {
                fingerprinted(name)
            }
        });
    let root = assets_dir.to_path_buf();
    let head = *method == http::Method::HEAD;
    let if_none_match = if_none_match.map(ToOwned::to_owned);
    let accept_encoding = accept_encoding.map(ToOwned::to_owned);
    let asset = tokio::task::spawn_blocking(move || {
        read_asset(
            &root,
            &rel,
            is_topcoat,
            head,
            if_none_match.as_deref(),
            accept_encoding.as_deref(),
        )
    })
    .await
    .ok()??;

    if asset.not_acceptable {
        let mut response = plain(StatusCode::NOT_ACCEPTABLE);
        response.headers_mut().insert(
            http::header::VARY,
            HeaderValue::from_static("accept-encoding"),
        );
        if head {
            *response.body_mut() = Full::new(Bytes::new())
                .map_err(|never| match never {})
                .boxed_unsync();
        }
        return Some(response);
    }

    let mut response = Response::new(
        Full::new(Bytes::from(asset.body))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    let headers = response.headers_mut();
    headers.insert(
        http::header::CACHE_CONTROL,
        HeaderValue::from_static(if immutable {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        }),
    );
    if asset.vary_accept_encoding {
        headers.insert(
            http::header::VARY,
            HeaderValue::from_static("accept-encoding"),
        );
    }
    if let Some(etag) = asset
        .etag
        .and_then(|etag| HeaderValue::from_str(&etag).ok())
    {
        headers.insert(http::header::ETAG, etag);
    }
    if asset.not_modified {
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        return Some(response);
    }
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_str(&asset.content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    if let Some(enc) = asset.content_encoding {
        headers.insert(
            http::header::CONTENT_ENCODING,
            HeaderValue::from_static(enc),
        );
    }
    headers.insert(http::header::CONTENT_LENGTH, HeaderValue::from(asset.len));
    Some(response)
}

/// A file under the assets directory, as a response needs it.
struct Asset {
    /// Empty for `HEAD` and for a `304`.
    body: Vec<u8>,
    len: u64,
    etag: Option<String>,
    not_modified: bool,
    not_acceptable: bool,
    vary_accept_encoding: bool,
    content_encoding: Option<&'static str>,
    content_type: std::borrow::Cow<'static, str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AssetEncoding {
    Identity,
    Gzip,
    Brotli,
}

fn join_header_values(headers: &http::HeaderMap, name: http::HeaderName) -> Option<String> {
    let mut iter = headers.get_all(name).iter().filter_map(|v| v.to_str().ok());
    let first = iter.next()?;
    let mut joined = first.to_owned();
    for val in iter {
        joined.push_str(", ");
        joined.push_str(val);
    }
    Some(joined)
}

fn canonical_confined_file(canonical_root: &Path, path: PathBuf) -> Option<PathBuf> {
    let candidate = std::fs::canonicalize(path).ok()?;
    if !candidate.starts_with(canonical_root) {
        return None;
    }
    let metadata = std::fs::metadata(&candidate).ok()?;
    metadata.is_file().then_some(candidate)
}

fn negotiate_asset_encoding(
    accept_encoding: Option<&str>,
    has_br: bool,
    has_gz: bool,
) -> Option<AssetEncoding> {
    let mut br_q: Option<u16> = None;
    let mut gz_q: Option<u16> = None;
    let mut id_q: Option<u16> = None;
    let mut star_q: Option<u16> = None;
    if let Some(header) = accept_encoding {
        for item in header.split(',') {
            let mut parts = item.split(';');
            let coding = parts.next().unwrap_or_default().trim();
            if coding.is_empty() {
                continue;
            }
            let Some(q) = parse_qvalue(parts) else {
                continue;
            };
            if coding.eq_ignore_ascii_case("br") {
                br_q = Some(q);
            } else if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
                gz_q = Some(q);
            } else if coding.eq_ignore_ascii_case("identity") {
                id_q = Some(q);
            } else if coding == "*" {
                star_q = Some(q);
            }
        }
    }
    let br = if has_br {
        br_q.or(star_q).unwrap_or(0)
    } else {
        0
    };
    let gz = if has_gz {
        gz_q.or(star_q).unwrap_or(0)
    } else {
        0
    };
    let id_acceptable = match (id_q, star_q) {
        (Some(q), _) => q > 0,
        (None, Some(0)) => false,
        (None, _) => true,
    };
    let id = id_q.unwrap_or(0);
    if br > 0 && br >= gz && br >= id {
        Some(AssetEncoding::Brotli)
    } else if gz > 0 && gz >= id {
        Some(AssetEncoding::Gzip)
    } else if id_acceptable {
        Some(AssetEncoding::Identity)
    } else {
        None
    }
}

fn parse_qvalue<'a>(params: impl Iterator<Item = &'a str>) -> Option<u16> {
    let mut q = 1000u16;
    for param in params {
        let Some((k, v)) = param.split_once('=') else {
            continue;
        };
        if !k.trim().eq_ignore_ascii_case("q") {
            continue;
        }
        let v = v.trim();
        // RFC 9110 §12.4.2: qvalue = ( "0" [ "." 0*3DIGIT ] ) / ( "1" [ "." 0*3("0") ] )
        let parsed = if let Some(frac) = v.strip_prefix("1.") {
            if frac.len() > 3 || !frac.bytes().all(|b| b == b'0') {
                return None;
            }
            1000
        } else if v == "1" {
            1000
        } else if v == "0" {
            0
        } else {
            let frac = v.strip_prefix("0.")?;
            if frac.len() > 3 || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            if frac.is_empty() {
                0
            } else {
                let mut val = frac.parse::<u16>().ok()?;
                for _ in frac.len()..3 {
                    val *= 10;
                }
                val
            }
        };
        q = parsed;
    }
    Some(q)
}

/// Reads `rel` under `root`, unless it leaves `root` or isn't a file. Blocks.
fn read_asset(
    root: &Path,
    rel: &str,
    is_topcoat: bool,
    head: bool,
    if_none_match: Option<&str>,
    accept_encoding: Option<&str>,
) -> Option<Asset> {
    let canonical_root = std::fs::canonicalize(root).ok()?;
    let base_candidate = canonical_confined_file(&canonical_root, canonical_root.join(rel))?;

    let is_already_compressed = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("br") || ext.eq_ignore_ascii_case("gz"));
    let br_candidate = (!is_already_compressed)
        .then(|| canonical_confined_file(&canonical_root, canonical_root.join(format!("{rel}.br"))))
        .flatten();
    let gz_candidate = (!is_already_compressed)
        .then(|| canonical_confined_file(&canonical_root, canonical_root.join(format!("{rel}.gz"))))
        .flatten();

    let Some(encoding) = negotiate_asset_encoding(
        accept_encoding,
        br_candidate.is_some(),
        gz_candidate.is_some(),
    ) else {
        return Some(Asset {
            body: Vec::new(),
            len: 0,
            etag: None,
            not_modified: false,
            not_acceptable: true,
            vary_accept_encoding: true,
            content_encoding: None,
            content_type: std::borrow::Cow::Borrowed("text/plain; charset=utf-8"),
        });
    };
    let (candidate, content_encoding, etag_suffix) = match encoding {
        AssetEncoding::Brotli => (
            br_candidate.unwrap_or(base_candidate.clone()),
            Some("br"),
            "-br",
        ),
        AssetEncoding::Gzip => (
            gz_candidate.unwrap_or(base_candidate.clone()),
            Some("gzip"),
            "-gz",
        ),
        AssetEncoding::Identity => (base_candidate.clone(), None, ""),
    };

    let metadata = std::fs::metadata(&candidate).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let content_type: std::borrow::Cow<'static, str> = is_topcoat
        .then(|| topcoat_manifest_content_type(&canonical_root, rel))
        .flatten()
        .map(std::borrow::Cow::Owned)
        .unwrap_or_else(|| {
            std::borrow::Cow::Borrowed(match base_candidate.extension().and_then(|e| e.to_str()) {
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
            })
        });
    let mut ct_hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in content_type.as_bytes() {
        ct_hash ^= u64::from(*byte);
        ct_hash = ct_hash.wrapping_mul(0x0100_0000_01b3);
    }
    // Weak: equal size and modification time don't guarantee equal bytes.
    // Includes the effective MIME type hash so MIME-only manifest updates invalidate cached ETags.
    let etag = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|age| {
            format!(
                "W/\"{:x}-{:x}-{ct_hash:x}{etag_suffix}\"",
                metadata.len(),
                age.as_nanos()
            )
        });
    let not_modified = etag
        .as_deref()
        .zip(if_none_match)
        .is_some_and(|(etag, given)| etag_matches(given, etag));
    let body = if head || not_modified {
        Vec::new()
    } else {
        std::fs::read(&candidate).ok()?
    };
    let len = if body.is_empty() {
        metadata.len()
    } else {
        body.len() as u64
    };
    Some(Asset {
        body,
        len,
        etag,
        not_modified,
        not_acceptable: false,
        // Always emit `Vary: accept-encoding` on negotiated static assets so shared caches
        // never reuse an uncompressed 200/304 for an `identity;q=0` request (406).
        vary_accept_encoding: true,
        content_encoding,
        content_type,
    })
}

/// Whether a file name carries a content hash as Vite writes one by default, `name-<hash>.ext`: eight
/// letters, digits or `_`, with a digit or an uppercase letter past the first, so a word such as
/// `polyfill` isn't taken for one. A hash this misses is only revalidated.
fn fingerprinted(file_name: &str) -> bool {
    let Some((stem, _extensions)) = file_name.split_once('.') else {
        return false;
    };
    let Some((name, hash)) = stem.rsplit_once('-') else {
        return false;
    };
    !name.is_empty()
        && hash.len() == 8
        && hash.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && hash
            .chars()
            .enumerate()
            .any(|(index, c)| c.is_ascii_digit() || (index > 0 && c.is_ascii_uppercase()))
}

/// Whether a Topcoat bundled filename carries a content hash: either the 8-character runtime
/// digest (`topcoat-6769e191.js`) or Topcoat 0.12's 16-hex-character asset bundler suffix
/// (`app-0123456789abcdef.css`).
fn topcoat_fingerprinted(file_name: &str) -> bool {
    if fingerprinted(file_name) {
        return true;
    }
    let Some((stem, _extensions)) = file_name.split_once('.') else {
        return false;
    };
    let Some((name, hash)) = stem.rsplit_once('-') else {
        return false;
    };
    !name.is_empty() && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Percent-decodes each `/`-separated segment of a `/_topcoat/assets/...` path while rejecting
/// encoded path separators (`%2f`, `%5c`), NUL bytes (`%00`), empty segments, and invalid UTF-8.
fn decode_topcoat_rel_path(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(raw.len());
    for (idx, segment) in raw.split('/').enumerate() {
        if segment.is_empty() {
            return None;
        }
        let decoded = percent_decode_segment(segment)?;
        if decoded.contains('/') || decoded.contains('\\') || decoded.contains('\0') {
            return None;
        }
        if idx > 0 {
            out.push('/');
        }
        out.push_str(&decoded);
    }
    Some(out)
}

fn percent_decode_segment(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            decoded.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

#[derive(serde::Deserialize)]
struct TopcoatAssetManifest {
    version: u32,
    #[serde(default)]
    assets: Vec<TopcoatAssetManifestEntry>,
}

#[derive(serde::Deserialize)]
struct TopcoatAssetManifestEntry {
    file: String,
    content_type: String,
}

/// Looks up a validated `content_type` override from `<root>/manifest.toml` for Topcoat assets
/// (so custom extensions such as `.bundle` with `content_type = "text/javascript; charset=utf-8"`
/// are served with their declared media type instead of `application/octet-stream`).
fn topcoat_manifest_content_type(canonical_root: &Path, rel: &str) -> Option<String> {
    let manifest_path =
        canonical_confined_file(canonical_root, canonical_root.join("manifest.toml"))?;
    let raw = std::fs::read_to_string(manifest_path).ok()?;
    let manifest: TopcoatAssetManifest = toml::from_str(&raw).ok()?;
    if manifest.version != 1 {
        return None;
    }
    let mut matched = None;
    for entry in manifest.assets {
        if entry.file == rel {
            let trimmed = entry.content_type.trim();
            if !trimmed.is_empty()
                && !trimmed.contains('\r')
                && !trimmed.contains('\n')
                && HeaderValue::from_str(trimmed).is_ok()
            {
                matched = Some(trimmed.to_owned());
            }
        }
    }
    matched
}

/// Whether an `If-None-Match` value matches `etag`, compared weakly.
fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    let opaque = |tag: &str| {
        let tag = tag.trim();
        tag.strip_prefix("W/").unwrap_or(tag).to_owned()
    };
    let etag = opaque(etag);
    if_none_match
        .split(',')
        .any(|given| given.trim() == "*" || opaque(given) == etag)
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

/// Computes the WASI Preview 3 host body-collection deadline from the moment collection starts
/// (after any permit wait), clamped to the overall request deadline.
fn p3_body_collection_deadline(
    collection_start: tokio::time::Instant,
    request_deadline: tokio::time::Instant,
) -> tokio::time::Instant {
    collection_start
        .checked_add(P3_BODY_TIMEOUT)
        .unwrap_or(request_deadline)
        .min(request_deadline)
}

/// Distinguishes a body-collection timeout (`408 Request Timeout`) from the overall request
/// timeout (`504 Gateway Timeout`).
fn body_collection_timeout_status(
    body_deadline: tokio::time::Instant,
    request_deadline: tokio::time::Instant,
) -> StatusCode {
    if body_deadline < request_deadline {
        StatusCode::REQUEST_TIMEOUT
    } else {
        StatusCode::GATEWAY_TIMEOUT
    }
}

/// Validates a URI or `Host` authority per RFC 9110 section 7.2 / Wasmtime's `get_request_target`.
fn validate_authority(authority: &http::uri::Authority) -> Result<(), StatusCode> {
    if authority.as_str().contains('@') {
        return Err(StatusCode::BAD_REQUEST);
    }
    let host = authority.host();
    if host.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let rest = &authority.as_str()[host.len()..];
    if !rest.is_empty() && (!rest.starts_with(':') || rest[1..].parse::<u16>().is_err()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

/// Validates an incoming request's `Host` header and URI authority using the same rules as
/// `wasmtime-wasi-http`'s `get_request_target`.
fn validate_request_target<B>(request: &http::Request<B>) -> Result<(), StatusCode> {
    let mut hosts = request.headers().get_all(http::header::HOST).iter();
    let host = hosts.next();
    if hosts.next().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let host = match host {
        Some(value) => {
            let text = value.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
            let parsed = text
                .parse::<http::uri::Authority>()
                .map_err(|_| StatusCode::BAD_REQUEST)?;
            validate_authority(&parsed)?;
            Some(parsed)
        }
        None => None,
    };
    let authority = request.uri().authority();
    if let Some(authority) = authority {
        validate_authority(authority)?;
    }
    match (authority, host) {
        (Some(authority), Some(host)) => {
            if request.version() == http::Version::HTTP_2
                && !authority.as_str().eq_ignore_ascii_case(host.as_str())
            {
                return Err(StatusCode::BAD_REQUEST);
            }
            Ok(())
        }
        (Some(_), None) => {
            if request.version() == http::Version::HTTP_2 {
                Ok(())
            } else {
                Err(StatusCode::BAD_REQUEST)
            }
        }
        (None, Some(_)) => Ok(()),
        (None, None) => Err(StatusCode::BAD_REQUEST),
    }
}

/// Tracks active request deadlines on an instance so provider work (e.g. SQLite commit hooks) is
/// never extended by a stale boot deadline or a later overlapping request, while the store-wide
/// epoch backstop stays at the latest active deadline.
#[derive(Default)]
struct ActiveDeadlines {
    entries: Arc<std::sync::Mutex<Vec<(u64, std::time::Instant)>>>,
    next_id: AtomicU64,
}

impl ActiveDeadlines {
    fn register(&self, deadline: std::time::Instant) -> (u64, std::time::Instant) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.push((id, deadline));
        let epoch_deadline = guard.iter().map(|(_, d)| *d).max().unwrap_or(deadline);
        (id, epoch_deadline)
    }

    fn earliest(&self) -> Option<std::time::Instant> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().map(|(_, d)| *d).min()
    }

    fn handle(&self) -> Arc<std::sync::Mutex<Vec<(u64, std::time::Instant)>>> {
        Arc::clone(&self.entries)
    }
}

/// Request timeout future that unregisters its deadline from [`ActiveDeadlines`] when dropped.
struct RequestDeadlineFuture {
    sleep: tokio::time::Sleep,
    entries: Arc<std::sync::Mutex<Vec<(u64, std::time::Instant)>>>,
    id: u64,
}

impl Future for RequestDeadlineFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        // SAFETY: `sleep` is structurally pinned inside `RequestDeadlineFuture` (which is `!Unpin`
        // and only ever constructed inside `Box::pin`) and `Drop` never moves `sleep`.
        let sleep = unsafe { self.map_unchecked_mut(|this| &mut this.sleep) };
        sleep.poll(cx)
    }
}

impl Drop for RequestDeadlineFuture {
    fn drop(&mut self) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = guard.iter().position(|(id, _)| *id == self.id) {
            guard.swap_remove(pos);
        }
    }
}

/// What a store holds for its instance.
struct Guest {
    table: ResourceTable,
    providers: Arc<Providers>,
    /// Fallback deadline used only while instantiating the store, before any request starts.
    boot_deadline: Option<std::time::Instant>,
    /// Deadlines of all currently active requests on this store.
    active_deadlines: ActiveDeadlines,
    reach: outbound::Reach,
    wasi: WasiCtx,
    http: WasiHttpCtx,
    limits: StoreLimits,
}

impl Guest {
    fn provider_deadline(&self) -> Option<std::time::Instant> {
        self.active_deadlines.earliest().or(self.boot_deadline)
    }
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
        // A guest reads the first of two entries with one name, and a header the host doesn't write
        // would let clients choose their address.
        for (name, value) in &self.options.env {
            if name != "LARAVEL_CLIENT_ADDR_HEADER" {
                wasi.env(name, value);
            }
        }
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
                // Fallback deadline used only while booting the instance before `on_request_start`.
                boot_deadline: std::time::Instant::now().checked_add(limits.request),
                active_deadlines: ActiveDeadlines::default(),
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

        let max_concurrent = match &self.pre {
            ProxyPre::P2(_) => 1,
            ProxyPre::P3(_) => limits
                .concurrent_per_instance
                .max(1)
                .min(limits.requests_per_instance.max(1)),
        };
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
                max_concurrent,
            },
        })
    }
}

struct Worker {
    id: u64,
    requests: usize,
    max_concurrent: usize,
}

impl WorkerState for Worker {
    type StoreData = Guest;
    /// The request's deadline, set when it was admitted.
    type RequestData = tokio::time::Instant;

    fn should_accept_request(&self, concurrent: usize, total: usize) -> ShouldAccept {
        if total >= self.requests {
            ShouldAccept::Never
        } else if concurrent >= self.max_concurrent {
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
        let req_deadline = deadline.into_std();
        let (id, epoch_deadline) = store.data().active_deadlines.register(req_deadline);
        let entries = store.data().active_deadlines.handle();
        store.set_epoch_deadline(ticks(
            epoch_deadline.saturating_duration_since(std::time::Instant::now()),
        ));
        Box::pin(RequestDeadlineFuture {
            sleep: tokio::time::sleep_until(deadline),
            entries,
            id,
        })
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
    fn worker_accepts_concurrent_requests_up_to_p3_limit() {
        let p2 = Worker {
            id: 1,
            requests: 100,
            max_concurrent: 1,
        };
        assert!(matches!(p2.should_accept_request(0, 0), ShouldAccept::Yes));
        assert!(matches!(p2.should_accept_request(1, 1), ShouldAccept::No));
        assert!(matches!(
            p2.should_accept_request(0, 100),
            ShouldAccept::Never
        ));

        let p3 = Worker {
            id: 2,
            requests: 100,
            max_concurrent: 16,
        };
        assert!(matches!(p3.should_accept_request(0, 0), ShouldAccept::Yes));
        assert!(matches!(
            p3.should_accept_request(15, 15),
            ShouldAccept::Yes
        ));
        assert!(matches!(p3.should_accept_request(16, 16), ShouldAccept::No));
        assert!(matches!(
            p3.should_accept_request(0, 100),
            ShouldAccept::Never
        ));
    }

    #[tokio::test]
    async fn active_deadlines_override_boot_deadline_and_track_overlap() {
        let now = std::time::Instant::now();
        let boot_deadline = Some(now + Duration::from_secs(2));
        let active = ActiveDeadlines::default();

        // Before any request starts, the boot deadline applies.
        assert_eq!(active.earliest().or(boot_deadline), boot_deadline);

        // Fresh store with a partially spent first-request deadline (200 ms < 2 s boot deadline):
        // providers must see the shorter 200 ms deadline, not the later boot deadline.
        let req1_deadline = now + Duration::from_millis(200);
        let (id1, epoch1) = active.register(req1_deadline);
        let guard1 = RequestDeadlineFuture {
            sleep: tokio::time::sleep(Duration::from_secs(10)),
            entries: active.handle(),
            id: id1,
        };
        assert_eq!(active.earliest().or(boot_deadline), Some(req1_deadline));
        assert_eq!(epoch1, req1_deadline);

        // Overlapping request with a later deadline (1.5 s): providers stay bounded by the earliest
        // active request (req1), while the store-wide epoch backstop extends to req2.
        let req2_deadline = now + Duration::from_millis(1500);
        let (id2, epoch2) = active.register(req2_deadline);
        let guard2 = RequestDeadlineFuture {
            sleep: tokio::time::sleep(Duration::from_secs(10)),
            entries: active.handle(),
            id: id2,
        };
        assert_eq!(active.earliest().or(boot_deadline), Some(req1_deadline));
        assert_eq!(epoch2, req2_deadline);

        // Dropping req1's timeout future immediately advances the provider deadline to req2.
        drop(guard1);
        assert_eq!(active.earliest().or(boot_deadline), Some(req2_deadline));

        drop(guard2);
        assert_eq!(active.earliest(), None);
    }

    #[test]
    fn validate_request_target_rejects_bad_hosts_before_worker_dispatch() {
        let ok_h1 = http::Request::builder()
            .uri("/posts")
            .header(http::header::HOST, "example.test:8080")
            .body(())
            .unwrap();
        assert_eq!(validate_request_target(&ok_h1), Ok(()));

        let ok_h2 = http::Request::builder()
            .version(http::Version::HTTP_2)
            .uri("https://example.test/posts")
            .body(())
            .unwrap();
        assert_eq!(validate_request_target(&ok_h2), Ok(()));

        // Missing Host on HTTP/1.1
        let missing_host = http::Request::builder().uri("/posts").body(()).unwrap();
        assert_eq!(
            validate_request_target(&missing_host),
            Err(StatusCode::BAD_REQUEST)
        );

        // Duplicate Host headers
        let dup_host = http::Request::builder()
            .uri("/posts")
            .header(http::header::HOST, "a.test")
            .header(http::header::HOST, "b.test")
            .body(())
            .unwrap();
        assert_eq!(
            validate_request_target(&dup_host),
            Err(StatusCode::BAD_REQUEST)
        );

        // Userinfo in Host
        let userinfo = http::Request::builder()
            .uri("/posts")
            .header(http::header::HOST, "user@example.test")
            .body(())
            .unwrap();
        assert_eq!(
            validate_request_target(&userinfo),
            Err(StatusCode::BAD_REQUEST)
        );

        // Invalid port
        let bad_port = http::Request::builder()
            .uri("/posts")
            .header(http::header::HOST, "example.test:99999")
            .body(())
            .unwrap();
        assert_eq!(
            validate_request_target(&bad_port),
            Err(StatusCode::BAD_REQUEST)
        );

        // Mismatched HTTP/2 :authority vs Host
        let h2_mismatch = http::Request::builder()
            .version(http::Version::HTTP_2)
            .uri("https://a.test/posts")
            .header(http::header::HOST, "b.test")
            .body(())
            .unwrap();
        assert_eq!(
            validate_request_target(&h2_mismatch),
            Err(StatusCode::BAD_REQUEST)
        );
    }

    #[test]
    fn body_collection_timeout_distinguishes_408_from_504() {
        let arrival = tokio::time::Instant::now();
        let request_deadline = arrival + Duration::from_secs(30);
        // Queued upload waits 8s for a permit before collection starts: it still gets the full
        // 10s body budget (crossing the 10s arrival mark at +18s) while staying under 30s.
        let collection_start = arrival + Duration::from_secs(8);
        let body_deadline = p3_body_collection_deadline(collection_start, request_deadline);
        assert_eq!(body_deadline, collection_start + P3_BODY_TIMEOUT);
        assert_eq!(
            body_collection_timeout_status(body_deadline, request_deadline),
            StatusCode::REQUEST_TIMEOUT
        );

        // If the remaining overall request budget is shorter than 10s (e.g. 25s spent waiting),
        // collection clamps to the overall deadline and reports 504 Gateway Timeout.
        let late_start = arrival + Duration::from_secs(25);
        let clamped_deadline = p3_body_collection_deadline(late_start, request_deadline);
        assert_eq!(clamped_deadline, request_deadline);
        assert_eq!(
            body_collection_timeout_status(clamped_deadline, request_deadline),
            StatusCode::GATEWAY_TIMEOUT
        );
    }

    #[tokio::test]
    async fn assets_dir_serves_build_files_and_blocks_traversal() {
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
        std::fs::write(
            dir.join("assets/app-DiwrgTda.js"),
            b"console.log('hashed');",
        )
        .unwrap();
        std::fs::write(dir.join("manifest.json"), b"{}").unwrap();
        let get = |path: &'static str, if_none_match: Option<&str>| {
            let (dir, if_none_match) = (dir.clone(), if_none_match.map(str::to_owned));
            async move {
                try_serve_asset(
                    &dir,
                    &http::Method::GET,
                    path,
                    if_none_match.as_deref(),
                    None,
                )
                .await
            }
        };
        let header = |response: &Response<WasiBody>, name| {
            response
                .headers()
                .get(name)
                .map(|value| value.to_str().unwrap().to_owned())
        };

        let resp = get("/build/assets/app.js", None).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            header(&resp, http::header::CONTENT_TYPE).as_deref(),
            Some("application/javascript; charset=utf-8")
        );
        assert_eq!(
            header(&resp, http::header::CONTENT_LENGTH).as_deref(),
            Some("18")
        );

        // Topcoat static assets under `/_topcoat/assets/...` are served from the same `assets_dir`
        // with identical fingerprinting, ETag, and path-traversal rules, plus Topcoat's 16-hex-char
        // content hashes, percent-encoded filenames, and manifest `content_type` overrides.
        std::fs::write(
            dir.join("app-0123456789abcdef.css"),
            b"h1 { font-weight: 700; }",
        )
        .unwrap();
        std::fs::write(dir.join("brand logo-0123456789abcdef.svg"), b"<svg></svg>").unwrap();
        std::fs::write(
            dir.join("mod-0123456789abcdef.bundle"),
            b"export const ok = 1;",
        )
        .unwrap();
        std::fs::write(
            dir.join("manifest.toml"),
            r#"
version = 1

[[assets]]
id = 10432197580274207506
file = "mod-0123456789abcdef.bundle"
hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
content_type = "text/javascript; charset=utf-8"
"#,
        )
        .unwrap();

        let topcoat_resp = get("/_topcoat/assets/assets/app.js", None).await.unwrap();
        assert_eq!(topcoat_resp.status(), StatusCode::OK);
        assert_eq!(
            header(&topcoat_resp, http::header::CONTENT_TYPE).as_deref(),
            Some("application/javascript; charset=utf-8")
        );
        let topcoat_hashed = get("/_topcoat/assets/app-0123456789abcdef.css", None)
            .await
            .unwrap();
        assert_eq!(topcoat_hashed.status(), StatusCode::OK);
        assert_eq!(
            header(&topcoat_hashed, http::header::CACHE_CONTROL).as_deref(),
            Some("public, max-age=31536000, immutable")
        );
        let topcoat_escaped = get("/_topcoat/assets/brand%20logo-0123456789abcdef.svg", None)
            .await
            .unwrap();
        assert_eq!(topcoat_escaped.status(), StatusCode::OK);
        assert_eq!(
            header(&topcoat_escaped, http::header::CONTENT_TYPE).as_deref(),
            Some("image/svg+xml")
        );
        assert_eq!(
            header(&topcoat_escaped, http::header::CACHE_CONTROL).as_deref(),
            Some("public, max-age=31536000, immutable")
        );
        let topcoat_custom_ct = get("/_topcoat/assets/mod-0123456789abcdef.bundle", None)
            .await
            .unwrap();
        assert_eq!(topcoat_custom_ct.status(), StatusCode::OK);
        assert_eq!(
            header(&topcoat_custom_ct, http::header::CONTENT_TYPE).as_deref(),
            Some("text/javascript; charset=utf-8")
        );
        assert!(get("/_topcoat/assets/../secret.txt", None).await.is_none());
        assert!(
            get("/_topcoat/assets/%2e%2e/secret.txt", None)
                .await
                .is_none()
        );
        assert!(get("/_topcoat/assets/a%2fb.js", None).await.is_none());
        // An unversioned name may change content under the same URL: it is revalidated.
        assert_eq!(
            header(&resp, http::header::CACHE_CONTROL).as_deref(),
            Some("no-cache")
        );
        let etag = header(&resp, http::header::ETAG).expect("a validator");
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"console.log('ok');");

        let unchanged = get("/build/assets/app.js", Some(&etag)).await.unwrap();
        assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(header(&unchanged, http::header::ETAG), Some(etag));
        assert!(
            unchanged
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty()
        );
        let other = get("/build/assets/app.js", Some("W/\"other\", \"tags\""))
            .await
            .unwrap();
        assert_eq!(other.status(), StatusCode::OK);

        let hashed = get("/build/assets/app-DiwrgTda.js", None).await.unwrap();
        assert_eq!(
            header(&hashed, http::header::CACHE_CONTROL).as_deref(),
            Some("public, max-age=31536000, immutable")
        );
        let manifest = get("/build/manifest.json", None).await.unwrap();
        assert_eq!(
            header(&manifest, http::header::CACHE_CONTROL).as_deref(),
            Some("no-cache")
        );

        let head = try_serve_asset(
            &dir,
            &http::Method::HEAD,
            "/build/assets/app.js",
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            header(&head, http::header::CONTENT_LENGTH).as_deref(),
            Some("18")
        );
        assert!(
            head.into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty()
        );

        assert!(
            get("/build/../secret.txt", None).await.is_none(),
            "path traversal must be rejected"
        );
        assert!(get("/build/assets/missing.js", None).await.is_none());
        assert!(
            try_serve_asset(
                &dir,
                &http::Method::POST,
                "/build/assets/app.js",
                None,
                None
            )
            .await
            .is_none(),
            "non-GET/HEAD requests must fall through to guest"
        );

        // Precompressed .br and .gz sibling negotiation.
        std::fs::write(dir.join("assets/app.js.br"), b"BR_COMPRESSED").unwrap();
        std::fs::write(dir.join("assets/app.js.gz"), b"GZ_COMPRESSED").unwrap();

        let br_resp = try_serve_asset(
            &dir,
            &http::Method::GET,
            "/build/assets/app.js",
            None,
            Some("gzip, br"),
        )
        .await
        .unwrap();
        assert_eq!(br_resp.status(), StatusCode::OK);
        assert_eq!(
            header(&br_resp, http::header::CONTENT_TYPE).as_deref(),
            Some("application/javascript; charset=utf-8")
        );
        assert_eq!(
            header(&br_resp, http::header::CONTENT_ENCODING).as_deref(),
            Some("br")
        );
        assert_eq!(
            header(&br_resp, http::header::VARY).as_deref(),
            Some("accept-encoding")
        );
        let br_etag = header(&br_resp, http::header::ETAG).unwrap();
        assert!(br_etag.ends_with("-br\""), "{br_etag}");
        assert_eq!(
            &br_resp.into_body().collect().await.unwrap().to_bytes()[..],
            b"BR_COMPRESSED"
        );

        let gz_resp = try_serve_asset(
            &dir,
            &http::Method::GET,
            "/build/assets/app.js",
            None,
            Some("br;q=0.2, gzip;q=0.9"),
        )
        .await
        .unwrap();
        assert_eq!(
            header(&gz_resp, http::header::CONTENT_ENCODING).as_deref(),
            Some("gzip")
        );
        assert_eq!(
            &gz_resp.into_body().collect().await.unwrap().to_bytes()[..],
            b"GZ_COMPRESSED"
        );

        let br_not_mod = try_serve_asset(
            &dir,
            &http::Method::GET,
            "/build/assets/app.js",
            Some(&br_etag),
            Some("br"),
        )
        .await
        .unwrap();
        assert_eq!(br_not_mod.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            header(&br_not_mod, http::header::VARY).as_deref(),
            Some("accept-encoding")
        );

        let not_acc = try_serve_asset(
            &dir,
            &http::Method::GET,
            "/build/assets/app.js",
            None,
            Some("identity;q=0"),
        )
        .await
        .unwrap();
        assert_eq!(not_acc.status(), StatusCode::NOT_ACCEPTABLE);
        assert_eq!(
            header(&not_acc, http::header::VARY).as_deref(),
            Some("accept-encoding")
        );

        // Trailing decimal qvalues per RFC 9110 §12.4.2 (`q=0.`, `q=1.`).
        let trailing_zero = try_serve_asset(
            dir.as_path(),
            &http::Method::GET,
            "/build/assets/app.js",
            None,
            Some("identity;q=0."),
        )
        .await
        .unwrap();
        assert_eq!(trailing_zero.status(), StatusCode::NOT_ACCEPTABLE);
        let trailing_one = try_serve_asset(
            dir.as_path(),
            &http::Method::GET,
            "/build/assets/app.js",
            None,
            Some("gzip;q=1., br;q=0.5"),
        )
        .await
        .unwrap();
        assert_eq!(
            header(&trailing_one, http::header::CONTENT_ENCODING).as_deref(),
            Some("gzip")
        );

        // Uncompressed asset emits Vary: Accept-Encoding on both 200 and 304,
        // and still enforces identity;q=0 -> 406.
        let plain_200 = try_serve_asset(
            dir.as_path(),
            &http::Method::GET,
            "/build/assets/app-DiwrgTda.js",
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(plain_200.status(), StatusCode::OK);
        assert_eq!(
            header(&plain_200, http::header::VARY).as_deref(),
            Some("accept-encoding")
        );
        let plain_etag = header(&plain_200, http::header::ETAG).unwrap();
        let plain_304 = try_serve_asset(
            dir.as_path(),
            &http::Method::GET,
            "/build/assets/app-DiwrgTda.js",
            Some(plain_etag.as_str()),
            None,
        )
        .await
        .unwrap();
        assert_eq!(plain_304.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            header(&plain_304, http::header::VARY).as_deref(),
            Some("accept-encoding")
        );
        let plain_406 = try_serve_asset(
            dir.as_path(),
            &http::Method::GET,
            "/build/assets/app-DiwrgTda.js",
            None,
            Some("identity;q=0"),
        )
        .await
        .unwrap();
        assert_eq!(plain_406.status(), StatusCode::NOT_ACCEPTABLE);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_name_with_a_vite_content_hash_is_fingerprinted() {
        for name in [
            "app-DiwrgTda.js",
            "index-BvqQ0Zw3.css",
            "app-3f2a9c1b.js.map",
            "logo-a_b1c2d3.svg",
        ] {
            assert!(fingerprinted(name), "{name}");
        }
        for name in [
            "app.js",
            "app-polyfill.js",
            "app-Polyfill.js",
            "app-DiwrgTd.js",
            "app-DiwrgTdaX.js",
            "-DiwrgTda.js",
            "app-Diwr-Tda.js",
            "app-DiwrgTda",
            "manifest.json",
        ] {
            assert!(!fingerprinted(name), "{name}");
        }
    }

    #[test]
    fn if_none_match_compares_entity_tags_weakly() {
        assert!(etag_matches("W/\"1-2\"", "W/\"1-2\""));
        assert!(etag_matches("\"1-2\"", "W/\"1-2\""));
        assert!(etag_matches("\"a\", W/\"1-2\"", "W/\"1-2\""));
        assert!(etag_matches("*", "W/\"1-2\""));
        assert!(!etag_matches("W/\"1-3\"", "W/\"1-2\""));
    }
}
