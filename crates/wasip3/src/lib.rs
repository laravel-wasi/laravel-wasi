//! WASI Preview 3 (`wasi:http/handler@0.3`) guest adapter for `laravel-wasi`.
//!
//! Bridges incoming WASI 0.3 HTTP requests (`wasip3::http::types::Request`) to an in-process
//! [`axum::Router`] using a persistent current-thread Tokio runtime so components can reuse
//! initialized application state across concurrent requests on `laravel-wasi-host` (Wasmtime 51+)
//! and Spin 4.3+.
//!
//! `wasi:http` has no peer address. As in the framework's WASI 0.2 entry, the component's
//! `LARAVEL_CLIENT_ADDR_HEADER` names the header the host reports it in: `laravel-wasi-host` sets
//! that itself, and on Spin it has to be `spin-client-addr`. The adapter turns the header into
//! Axum's `ConnectInfo<SocketAddr>` and removes it.
//!
//! # Example (`cdylib` entrypoint)
//!
//! ```ignore
//! laravel_wasi_p3::export!(|| {
//!     laravel::__wasi::router(my_app::configure())
//! });
//! ```

use std::net::SocketAddr;
use std::sync::OnceLock;
use std::time::Duration;

use http::{HeaderMap, HeaderName, HeaderValue, Method, Uri, header};
use tokio::runtime::Runtime;

/// Default maximum incoming HTTP request body size accepted by the WASI 0.3 adapter (4 MiB).
pub const DEFAULT_MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Default maximum time spent reading an incoming WASI 0.3 request body before returning `408`.
pub const DEFAULT_BODY_TIMEOUT: Duration = Duration::from_secs(10);

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// Returns the shared current-thread Tokio runtime used to drive Axum handlers inside the guest.
///
/// Enables both the I/O driver (for outbound WASI TCP sockets such as PostgreSQL via SQLx) and
/// timers.
pub fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("current-thread tokio runtime")
    })
}

/// Normalizes raw WASI 0.3 request headers into an `http::HeaderMap`, backfilling `Host` from
/// `authority` when absent.
pub fn build_header_map(
    raw_headers: impl IntoIterator<Item = (String, Vec<u8>)>,
    authority: Option<&str>,
) -> HeaderMap {
    let iter = raw_headers.into_iter();
    let (lower, _) = iter.size_hint();
    let mut headers = HeaderMap::with_capacity(lower + 1);
    for (name, value) in iter {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_bytes(&value),
        ) {
            headers.append(name, value);
        }
    }
    if !headers.contains_key(header::HOST)
        && let Some(auth) = authority
        && let Ok(value) = HeaderValue::from_str(auth)
    {
        headers.insert(header::HOST, value);
    }
    headers
}

/// Constructs the Axum request [`Uri`] from WASI 0.3 `path_with_query`, `scheme`, and `authority`.
///
/// Preserves `https://` and custom non-`http` schemes so Laravel's URL generator and secure-cookie
/// checks observe the original scheme.
pub fn build_uri(
    path_and_query: &str,
    scheme: Option<&str>,
    authority: Option<&str>,
    headers: &HeaderMap,
) -> Result<Uri, http::uri::InvalidUri> {
    if path_and_query == "*" {
        return Uri::try_from("*");
    }
    let non_http_scheme = scheme.filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("http"));
    if let Some(scheme) = non_http_scheme {
        let host = authority.or_else(|| headers.get(header::HOST).and_then(|v| v.to_str().ok()));
        if let Some(host) = host {
            let full = if path_and_query.starts_with('/') {
                format!("{scheme}://{host}{path_and_query}")
            } else {
                format!("{scheme}://{host}/{path_and_query}")
            };
            return Uri::try_from(full);
        }
    }
    path_and_query.parse()
}

/// Removes the header a host reports the client's address in, and returns that address.
///
/// Spin appends its value after one the client sent, so the host's is the last.
pub fn take_client_addr(headers: &mut HeaderMap, name: &HeaderName) -> Option<SocketAddr> {
    let address = headers
        .get_all(name)
        .iter()
        .next_back()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok());
    headers.remove(name);
    address
}

/// Returns whether an incoming request may carry a body worth reading from the WASI stream.
pub fn request_has_body(method: &Method, headers: &HeaderMap, declared_len: Option<usize>) -> bool {
    (!matches!(*method, Method::GET | Method::HEAD) && declared_len != Some(0))
        || declared_len.is_some_and(|n| n > 0)
        || headers.contains_key(header::TRANSFER_ENCODING)
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::convert::Infallible;
    use std::future::Future as _;
    use std::pin::Pin;
    use std::sync::OnceLock;
    use std::task::{Context, Poll, Waker};

    use axum::Router;
    use axum::extract::ConnectInfo;
    use bytes::Bytes;
    use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header};
    use http_body::Body as _;
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;
    use wasip3::http::types::{
        ErrorCode, Fields, Method as P3Method, Request as P3Request, Response as P3Response, Scheme,
    };

    use crate::{
        DEFAULT_BODY_TIMEOUT, DEFAULT_MAX_BODY_BYTES, build_header_map, build_uri,
        request_has_body, runtime, take_client_addr,
    };

    static CLIENT_ADDR: OnceLock<Option<HeaderName>> = OnceLock::new();

    pub use wasip3;

    enum Either<A, B> {
        Left(A),
        Right(B),
    }

    struct LazyTimeout<F, T, M> {
        fut: F,
        timer: Option<Pin<Box<T>>>,
        make_timer: Option<M>,
    }

    impl<F, T, M> std::future::Future for LazyTimeout<F, T, M>
    where
        F: std::future::Future + Unpin,
        T: std::future::Future<Output = ()>,
        M: FnOnce() -> T + Unpin,
    {
        type Output = Either<F::Output, ()>;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            if let Poll::Ready(v) = Pin::new(&mut self.fut).poll(cx) {
                return Poll::Ready(Either::Left(v));
            }
            if self.timer.is_none()
                && let Some(make) = self.make_timer.take()
            {
                self.timer = Some(Box::pin(make()));
            }
            if let Some(timer) = self.timer.as_mut()
                && timer.as_mut().poll(cx).is_ready()
            {
                return Poll::Ready(Either::Right(()));
            }
            Poll::Pending
        }
    }

    fn convert_method(method: &P3Method) -> Method {
        match method {
            P3Method::Get => Method::GET,
            P3Method::Head => Method::HEAD,
            P3Method::Post => Method::POST,
            P3Method::Put => Method::PUT,
            P3Method::Delete => Method::DELETE,
            P3Method::Connect => Method::CONNECT,
            P3Method::Options => Method::OPTIONS,
            P3Method::Trace => Method::TRACE,
            P3Method::Patch => Method::PATCH,
            P3Method::Other(name) => Method::from_bytes(name.as_bytes()).unwrap_or(Method::GET),
        }
    }

    enum DecodeError {
        PayloadTooLarge,
        TimedOut,
        Wasi(ErrorCode),
    }

    async fn decode_request(
        request: P3Request,
        max_body_bytes: usize,
        body_timeout: Option<std::time::Duration>,
    ) -> Result<Request<axum::body::Body>, DecodeError> {
        let method = convert_method(&request.get_method());
        let path_and_query = request
            .get_path_with_query()
            .unwrap_or_else(|| "/".to_owned());

        let mut headers = build_header_map(request.get_headers().copy_all(), None);
        let authority = if !headers.contains_key(header::HOST) {
            let auth = request.get_authority();
            if let Some(ref auth) = auth
                && let Ok(value) = HeaderValue::from_str(auth)
            {
                headers.insert(header::HOST, value);
            }
            auth
        } else {
            None
        };

        let scheme_owned = match request.get_scheme() {
            Some(Scheme::Https) => Some("https".to_owned()),
            Some(Scheme::Http) | None => None,
            Some(Scheme::Other(other)) => Some(other),
        };
        let uri = build_uri(
            &path_and_query,
            scheme_owned.as_deref(),
            authority.as_deref(),
            &headers,
        )
        .map_err(|_| DecodeError::Wasi(ErrorCode::HttpRequestUriInvalid))?;

        let declared_len = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok());

        if declared_len.is_some_and(|n| n > max_body_bytes) {
            return Err(DecodeError::PayloadTooLarge);
        }

        let body = if !request_has_body(&method, &headers, declared_len) {
            axum::body::Body::empty()
        } else {
            let (res_tx, res_rx) = wasip3::wit_future::new(|| Ok(()));
            let (mut reader, trailers_rx) = P3Request::consume_body(request, res_rx);
            let collect = async {
                let cap = declared_len.unwrap_or(0).min(max_body_bytes);
                let mut buf = Vec::new();
                loop {
                    let chunk_cap = if cap > buf.len() {
                        (cap - buf.len()).min(64 * 1024)
                    } else {
                        16 * 1024
                    };
                    let (status, chunk) = reader.read(Vec::with_capacity(chunk_cap)).await;
                    if !chunk.is_empty() {
                        if buf.len().saturating_add(chunk.len()) > max_body_bytes {
                            drop(reader);
                            drop(trailers_rx);
                            drop(res_tx);
                            return Err(DecodeError::PayloadTooLarge);
                        }
                        if buf.is_empty() {
                            buf = chunk;
                        } else {
                            if cap > buf.len() && buf.capacity() < cap.min(64 * 1024) {
                                buf.reserve((cap - buf.len()).min(64 * 1024));
                            }
                            buf.extend_from_slice(&chunk);
                        }
                    }
                    match status {
                        wasip3::wit_bindgen::StreamResult::Complete(_) => {}
                        wasip3::wit_bindgen::StreamResult::Dropped => break,
                        wasip3::wit_bindgen::StreamResult::Cancelled => {
                            drop(reader);
                            drop(trailers_rx);
                            drop(res_tx);
                            return Err(DecodeError::Wasi(ErrorCode::HttpRequestBodySize(None)));
                        }
                    }
                }
                drop(reader);
                if trailers_rx.await.is_err() {
                    drop(res_tx);
                    return Err(DecodeError::Wasi(ErrorCode::HttpProtocolError));
                }
                let _ = res_tx.write(Ok(())).await;
                Ok(axum::body::Body::from(Bytes::from(buf)))
            };

            if let Some(timeout) = body_timeout {
                let ns = u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX);
                let mut collect = std::pin::pin!(collect);
                match (LazyTimeout {
                    fut: collect.as_mut(),
                    timer: None,
                    make_timer: Some(move || wasip3::clocks::monotonic_clock::wait_for(ns)),
                })
                .await
                {
                    Either::Left(result) => result?,
                    Either::Right(()) => return Err(DecodeError::TimedOut),
                }
            } else {
                collect.await?
            }
        };

        let client_addr = CLIENT_ADDR
            .get_or_init(|| {
                let name = std::env::var("LARAVEL_CLIENT_ADDR_HEADER").ok()?;
                HeaderName::try_from(name).ok()
            })
            .as_ref()
            .and_then(|name| take_client_addr(&mut headers, name));

        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(map) = builder.headers_mut() {
            *map = headers;
        }
        if let Some(address) = client_addr {
            builder = builder.extension(ConnectInfo(address));
        }
        builder
            .body(body)
            .map_err(|_| DecodeError::Wasi(ErrorCode::InternalError(None)))
    }

    /// Builds a WASI 0.3 [`P3Response`] from a status code, headers, and optional complete body.
    pub fn build_p3_response(
        status: StatusCode,
        headers: &HeaderMap,
        bytes: Option<Bytes>,
    ) -> Result<P3Response, ErrorCode> {
        let mut entries = Vec::with_capacity(headers.len());
        for (k, v) in headers {
            entries.push((k.as_str().to_owned(), v.as_bytes().to_vec()));
        }
        let fields = Fields::from_list(&entries).map_err(|_| ErrorCode::InternalError(None))?;

        match bytes {
            Some(bytes) if !bytes.is_empty() => {
                let (mut stream_tx, stream_rx) = wasip3::wit_stream::new();
                let (trailers_tx, trailers_rx) = wasip3::wit_future::new(|| Ok(None));
                let (response, _result_rx) = P3Response::new(fields, Some(stream_rx), trailers_rx);
                if status != StatusCode::OK {
                    let _ = response.set_status_code(status.as_u16());
                }
                wasip3::spawn_local(async move {
                    let _ = stream_tx.write_all(Vec::from(bytes)).await;
                    drop(stream_tx);
                    let _ = trailers_tx.write(Ok(None)).await;
                });
                Ok(response)
            }
            _ => {
                let (trailers_tx, trailers_rx) = wasip3::wit_future::new(|| Ok(None));
                let (response, _result_rx) = P3Response::new(fields, None, trailers_rx);
                if status != StatusCode::OK {
                    let _ = response.set_status_code(status.as_u16());
                }
                wasip3::spawn_local(async move {
                    let _ = trailers_tx.write(Ok(None)).await;
                });
                Ok(response)
            }
        }
    }

    fn build_p3_streaming_response(
        status: StatusCode,
        headers: &HeaderMap,
        first: Option<Bytes>,
        mut rest: axum::body::Body,
    ) -> Result<P3Response, ErrorCode> {
        let mut entries = Vec::with_capacity(headers.len());
        for (k, v) in headers {
            entries.push((k.as_str().to_owned(), v.as_bytes().to_vec()));
        }
        let fields = Fields::from_list(&entries).map_err(|_| ErrorCode::InternalError(None))?;

        let (mut stream_tx, stream_rx) = wasip3::wit_stream::new();
        let (trailers_tx, trailers_rx) = wasip3::wit_future::new(|| Ok(None));
        let (response, _result_rx) = P3Response::new(fields, Some(stream_rx), trailers_rx);
        if status != StatusCode::OK {
            let _ = response.set_status_code(status.as_u16());
        }
        wasip3::spawn_local(async move {
            let mut stream_err = false;
            if let Some(bytes) = first
                && !bytes.is_empty()
                && !stream_tx.write_all(Vec::from(bytes)).await.is_empty()
            {
                stream_err = true;
            }
            if !stream_err {
                loop {
                    match runtime().block_on(rest.frame()) {
                        Some(Ok(frame)) => {
                            if let Ok(chunk) = frame.into_data()
                                && !chunk.is_empty()
                                && !stream_tx.write_all(Vec::from(chunk)).await.is_empty()
                            {
                                break;
                            }
                        }
                        Some(Err(_)) => {
                            drop(stream_tx);
                            let _ = trailers_tx.write(Err(ErrorCode::InternalError(None))).await;
                            return;
                        }
                        None => break,
                    }
                }
            }
            drop(stream_tx);
            let _ = trailers_tx.write(Ok(None)).await;
        });
        Ok(response)
    }

    /// Dispatches a WASI 0.3 incoming HTTP request to `router` using [`DEFAULT_MAX_BODY_BYTES`]
    /// and [`DEFAULT_BODY_TIMEOUT`].
    pub async fn handle(router: &Router, request: P3Request) -> Result<P3Response, ErrorCode> {
        handle_with_limits(
            router,
            request,
            DEFAULT_MAX_BODY_BYTES,
            Some(DEFAULT_BODY_TIMEOUT),
        )
        .await
    }

    /// Dispatches a WASI 0.3 incoming HTTP request to `router` with an explicit request body limit.
    pub async fn handle_with_limit(
        router: &Router,
        request: P3Request,
        max_body_bytes: usize,
    ) -> Result<P3Response, ErrorCode> {
        handle_with_limits(router, request, max_body_bytes, Some(DEFAULT_BODY_TIMEOUT)).await
    }

    /// Dispatches a WASI 0.3 incoming HTTP request to `router` with explicit body size and timeout
    /// limits.
    pub async fn handle_with_limits(
        router: &Router,
        request: P3Request,
        max_body_bytes: usize,
        body_timeout: Option<std::time::Duration>,
    ) -> Result<P3Response, ErrorCode> {
        let req = match decode_request(request, max_body_bytes, body_timeout).await {
            Ok(req) => req,
            Err(DecodeError::PayloadTooLarge) => {
                return build_p3_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    &HeaderMap::new(),
                    Some(Bytes::from_static(b"Payload Too Large")),
                );
            }
            Err(DecodeError::TimedOut) => {
                return build_p3_response(
                    StatusCode::REQUEST_TIMEOUT,
                    &HeaderMap::new(),
                    Some(Bytes::from_static(b"Request Timeout")),
                );
            }
            Err(DecodeError::Wasi(code)) => return Err(code),
        };
        let is_head = *req.method() == Method::HEAD;

        let response = {
            let mut fut = std::pin::pin!(router.clone().oneshot(req));
            let mut cx = Context::from_waker(Waker::noop());
            let first = {
                let _guard = runtime().enter();
                fut.as_mut().poll(&mut cx)
            };
            match first {
                Poll::Ready(res) => res,
                Poll::Pending => runtime().block_on(fut),
            }
            .unwrap_or_else(|never: Infallible| match never {})
        };

        let (parts, mut body) = response.into_parts();
        if is_head || body.is_end_stream() {
            return build_p3_response(parts.status, &parts.headers, None);
        }

        // Fast path: single-frame ready body without spinning up Tokio again.
        let mut cx = Context::from_waker(Waker::noop());
        if let Poll::Ready(first) = Pin::new(&mut body).poll_frame(&mut cx) {
            match first {
                None => return build_p3_response(parts.status, &parts.headers, None),
                Some(Ok(frame)) if body.is_end_stream() => {
                    return build_p3_response(parts.status, &parts.headers, frame.into_data().ok());
                }
                Some(Ok(frame)) => {
                    return build_p3_streaming_response(
                        parts.status,
                        &parts.headers,
                        frame.into_data().ok(),
                        body,
                    );
                }
                Some(Err(_)) => return Err(ErrorCode::InternalError(None)),
            }
        }

        build_p3_streaming_response(parts.status, &parts.headers, None, body)
    }

    /// Exports a `wasi:http/service@0.3` component backed by a lazily initialized Axum router.
    ///
    /// Pass an expression returning a `Future<Output = Result<axum::Router, E>>` (where
    /// `E: std::fmt::Display`). The router is booted once per Wasm instance and reused across all
    /// subsequent requests.
    #[macro_export]
    macro_rules! export {
        ($build_router:expr) => {
            struct __LaravelWasiP3Handler;

            static __LARAVEL_WASI_P3_ROUTER: ::std::sync::OnceLock<
                ::std::result::Result<::axum::Router, ::std::string::String>,
            > = ::std::sync::OnceLock::new();

            fn __laravel_wasi_p3_router()
            -> ::std::result::Result<&'static ::axum::Router, &'static str> {
                __LARAVEL_WASI_P3_ROUTER
                    .get_or_init(|| {
                        $crate::runtime()
                            .block_on($build_router)
                            .map_err(|e| e.to_string())
                    })
                    .as_ref()
                    .map_err(::std::string::String::as_str)
            }

            impl $crate::wasip3::exports::http::handler::Guest for __LaravelWasiP3Handler {
                async fn handle(
                    request: $crate::wasip3::http::types::Request,
                ) -> ::std::result::Result<
                    $crate::wasip3::http::types::Response,
                    $crate::wasip3::http::types::ErrorCode,
                > {
                    let router = match __laravel_wasi_p3_router() {
                        ::std::result::Result::Ok(router) => router,
                        ::std::result::Result::Err(err) => {
                            ::std::eprintln!("laravel-wasi-p3 startup error: {err}");
                            return $crate::build_p3_response(
                                ::http::StatusCode::INTERNAL_SERVER_ERROR,
                                &::http::HeaderMap::new(),
                                ::std::option::Option::Some(::bytes::Bytes::from_static(
                                    b"The application failed to start.",
                                )),
                            );
                        }
                    };
                    $crate::handle(router, request).await
                }
            }

            $crate::wasip3::http::service::export!(
                __LaravelWasiP3Handler with_types_in $crate::wasip3
            );
        };
    }
}

#[cfg(target_arch = "wasm32")]
pub use wasm::{build_p3_response, handle, handle_with_limit, handle_with_limits, wasip3};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_header_map_backfills_host_from_authority() {
        let headers = build_header_map(
            vec![("accept".to_owned(), b"text/html".to_vec())],
            Some("example.test:8443"),
        );
        assert_eq!(headers.get(header::HOST).unwrap(), "example.test:8443");
        assert_eq!(headers.get(header::ACCEPT).unwrap(), "text/html");

        let explicit = build_header_map(
            vec![("host".to_owned(), b"explicit.test".to_vec())],
            Some("fallback.test"),
        );
        assert_eq!(explicit.get(header::HOST).unwrap(), "explicit.test");
    }

    #[test]
    fn build_uri_preserves_https_scheme_and_authority() {
        let headers = build_header_map(vec![], Some("app.example.com"));
        let https = build_uri(
            "/posts?page=2",
            Some("https"),
            Some("app.example.com"),
            &headers,
        )
        .unwrap();
        assert_eq!(https.to_string(), "https://app.example.com/posts?page=2");

        let http = build_uri(
            "/posts?page=2",
            Some("http"),
            Some("app.example.com"),
            &headers,
        )
        .unwrap();
        assert_eq!(http.to_string(), "/posts?page=2");

        let star = build_uri("*", Some("https"), Some("app.example.com"), &headers).unwrap();
        assert_eq!(star.to_string(), "*");
    }

    #[test]
    fn request_has_body_skips_empty_get_and_zero_length_post() {
        let empty = HeaderMap::new();
        assert!(!request_has_body(&Method::GET, &empty, None));
        assert!(!request_has_body(&Method::HEAD, &empty, None));
        assert!(request_has_body(&Method::POST, &empty, None));
        assert!(!request_has_body(&Method::POST, &empty, Some(0)));
        assert!(request_has_body(&Method::GET, &empty, Some(5)));
    }

    #[test]
    fn the_client_address_is_the_last_one_and_its_header_is_removed() {
        let name = HeaderName::from_static("spin-client-addr");
        let mut headers = HeaderMap::new();
        assert_eq!(take_client_addr(&mut headers, &name), None);

        headers.append(&name, HeaderValue::from_static("203.0.113.9:1"));
        headers.append(&name, HeaderValue::from_static("198.51.100.7:4321"));
        assert_eq!(
            take_client_addr(&mut headers, &name),
            Some(SocketAddr::from(([198, 51, 100, 7], 4321)))
        );
        assert!(!headers.contains_key(&name));

        headers.append(&name, HeaderValue::from_static("not an address"));
        assert_eq!(take_client_addr(&mut headers, &name), None);
        assert!(!headers.contains_key(&name));
    }
}
