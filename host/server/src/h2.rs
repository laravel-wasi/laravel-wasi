//! HTTP/2 over TLS connection driver (`h2` crate, RFC 9113).
//!
//! Only used when TLS is configured AND the peer negotiates ALPN `h2`.
//! Cleartext HTTP/1.1 and TLS HTTP/1.1 connections never enter this module.
//!
//! Hot-path optimizations:
//! - Guest responses are dispatched via `WorkerPool::dispatch_raw` directly into `http::Response`
//!   + `Bytes`, bypassing HTTP/1.1 wire formatting and re-parsing completely.
//! - RFC 9113 §8.2.3 split `cookie` headers are rejoined with `"; "` so Laravel `XSRF-TOKEN` and
//!   `laravel_session` cookies never break over HTTP/2.
//! - `:authority` is normalized into `Host` for multi-tenant `WorkerRouter` matching and
//!   mismatched `:authority` vs `Host` headers are rejected with `400`.

use std::cell::{Cell, RefCell};
use std::future::poll_fn;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use h2::server::{self, SendResponse};
use h2::{Reason, RecvStream, SendStream};
use http::header::{HeaderName, HeaderValue};
use http::{Response, StatusCode};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio_rustls::server::TlsStream;

use crate::assets::AssetStore;
use crate::compress;
use crate::http::{HttpTimeouts, WorkerRouter};
use crate::k8s::{AccessLogger, RequestProtocol, RuntimeState, format_json_access_log};
use crate::pool::{DispatchError, WorkerPool};
use crate::tenant::normalize_host;

const MAX_REQ_HEADER_BYTES: usize = 64 * 1024;
const MAX_CONCURRENT_STREAMS: u32 = 128;
const INITIAL_STREAM_WINDOW: u32 = 1 << 20;
const INITIAL_CONNECTION_WINDOW: u32 = 2 << 20;
const MAX_SEND_BUFFER_SIZE: usize = 256 * 1024;
const GRACEFUL_CLOSE_CAP: Duration = Duration::from_secs(5);

/// Tracks active HTTP/2 connections on a worker so graceful shutdown waits for `GOAWAY` and
/// queued `DATA` frames to flush before exiting the `LocalSet`.
pub(crate) struct ConnTracker {
    active: Cell<usize>,
    notify: Notify,
}

impl ConnTracker {
    pub(crate) fn new() -> Self {
        Self {
            active: Cell::new(0),
            notify: Notify::new(),
        }
    }

    pub(crate) fn track(self: &Rc<Self>) -> ConnGuard {
        self.active.set(self.active.get().saturating_add(1));
        ConnGuard {
            tracker: Rc::clone(self),
        }
    }

    pub(crate) async fn wait_closed(&self, deadline: tokio::time::Instant) {
        loop {
            let notified = self.notify.notified();
            if self.active.get() == 0 {
                return;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return;
            }
        }
    }
}

pub(crate) struct ConnGuard {
    tracker: Rc<ConnTracker>,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        let next = self.tracker.active.get().saturating_sub(1);
        self.tracker.active.set(next);
        if next == 0 {
            self.tracker.notify.notify_waiters();
        }
    }
}

struct StreamCountGuard {
    active: Rc<Cell<usize>>,
    idle_notify: Rc<Notify>,
}

impl Drop for StreamCountGuard {
    fn drop(&mut self) {
        let next = self.active.get().saturating_sub(1);
        self.active.set(next);
        if next == 0 {
            self.idle_notify.notify_one();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrainMode {
    Graceful,
    PeerClosed,
}

/// Runs a single HTTP/2 over TLS connection until client close, idle timeout, or server drain.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn serve_connection(
    tls_stream: TlsStream<TcpStream>,
    router: Rc<WorkerRouter>,
    timeouts: HttpTimeouts,
    state: Arc<RuntimeState>,
    access_log: Option<AccessLogger>,
    shutdown_timeout: Duration,
    tracker: Rc<ConnTracker>,
) {
    let _conn_guard = tracker.track();
    let mut builder = server::Builder::new();
    builder
        .max_concurrent_streams(MAX_CONCURRENT_STREAMS)
        .max_header_list_size(u32::try_from(MAX_REQ_HEADER_BYTES).unwrap_or(65_536))
        .initial_window_size(INITIAL_STREAM_WINDOW)
        .initial_connection_window_size(INITIAL_CONNECTION_WINDOW)
        .max_send_buffer_size(MAX_SEND_BUFFER_SIZE);

    let handshake_wait = if timeouts.read.is_zero() {
        Duration::from_secs(10)
    } else {
        timeouts.read
    };
    let handshake = tokio::select! {
        biased;
        () = state.notified_shutdown() => return,
        result = tokio::time::timeout(handshake_wait, builder.handshake(tls_stream)) => result,
    };
    let Ok(Ok(mut h2_conn)) = handshake else {
        return;
    };

    let active_streams = Rc::new(Cell::new(0usize));
    let idle_notify = Rc::new(Notify::new());
    let mut drain_mode = DrainMode::PeerClosed;

    loop {
        if state.is_draining() {
            drain_mode = DrainMode::Graceful;
            break;
        }
        let next = if active_streams.get() == 0 {
            if !timeouts.idle.is_zero() {
                let sleep = tokio::time::sleep(timeouts.idle);
                tokio::pin!(sleep);
                tokio::select! {
                    biased;
                    () = state.notified_shutdown() => {
                        drain_mode = DrainMode::Graceful;
                        break;
                    }
                    item = h2_conn.accept() => item,
                    () = &mut sleep => {
                        drain_mode = DrainMode::Graceful;
                        break;
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    () = state.notified_shutdown() => {
                        drain_mode = DrainMode::Graceful;
                        break;
                    }
                    item = h2_conn.accept() => item,
                }
            }
        } else {
            tokio::select! {
                biased;
                () = state.notified_shutdown() => {
                    drain_mode = DrainMode::Graceful;
                    break;
                }
                item = h2_conn.accept() => item,
                () = idle_notify.notified() => continue,
            }
        };

        let Some(accepted) = next else {
            break;
        };
        let Ok((request, respond)) = accepted else {
            break;
        };

        active_streams.set(active_streams.get().saturating_add(1));
        let stream_guard = StreamCountGuard {
            active: Rc::clone(&active_streams),
            idle_notify: Rc::clone(&idle_notify),
        };
        let in_flight_guard = state.track_in_flight();
        tokio::task::spawn_local(serve_stream(
            Rc::clone(&router),
            timeouts,
            Arc::clone(&state),
            access_log.clone(),
            request,
            respond,
            in_flight_guard,
            stream_guard,
        ));
    }

    let close_bound = if state.is_draining() {
        state.remaining_drain(shutdown_timeout)
    } else {
        shutdown_timeout.min(GRACEFUL_CLOSE_CAP)
    };
    let drain_deadline = tokio::time::Instant::now() + close_bound;
    if drain_mode == DrainMode::Graceful {
        h2_conn.graceful_shutdown();
        while let Ok(Some(accepted)) =
            tokio::time::timeout_at(drain_deadline, h2_conn.accept()).await
        {
            let Ok((_req, mut respond)) = accepted else {
                break;
            };
            respond.send_reset(Reason::REFUSED_STREAM);
        }
    }
    let _ = tokio::time::timeout_at(drain_deadline, poll_fn(|cx| h2_conn.poll_closed(cx))).await;
}

#[allow(clippy::too_many_arguments)]
async fn serve_stream(
    router: Rc<WorkerRouter>,
    timeouts: HttpTimeouts,
    state: Arc<RuntimeState>,
    access_log: Option<AccessLogger>,
    request: http::Request<RecvStream>,
    mut respond: SendResponse<Bytes>,
    _in_flight: crate::k8s::InFlightGuard,
    _stream_guard: StreamCountGuard,
) {
    let observe = state.tracks_metrics() || access_log.is_some();
    let req_start = observe.then(Instant::now);
    let write_timeout = if timeouts.read.is_zero() {
        Duration::from_secs(30)
    } else {
        timeouts.read
    };

    let (parts, recv_body) = request.into_parts();
    let method_str = parts.method.as_str();
    let method_code = match method_str {
        "GET" => 0u32,
        "HEAD" => 1,
        "POST" => 2,
        "PUT" => 3,
        "DELETE" => 4,
        "PATCH" => 5,
        "OPTIONS" => 6,
        _ => {
            send_simple_h2(&mut respond, 501, false, write_timeout).await;
            record_and_log(
                observe,
                &state,
                access_log.as_ref(),
                req_start,
                method_str.as_bytes(),
                b"/",
                501,
                None,
                None,
            );
            return;
        }
    };
    let is_head = method_code == 1;
    let target = parts
        .uri
        .path_and_query()
        .map_or("/", http::uri::PathAndQuery::as_str);

    let converted = match convert_headers(&parts, timeouts.max_body_bytes) {
        Ok(c) => c,
        Err(status) => {
            send_simple_h2(&mut respond, status, is_head, write_timeout).await;
            record_and_log(
                observe,
                &state,
                access_log.as_ref(),
                req_start,
                method_str.as_bytes(),
                target.as_bytes(),
                status,
                None,
                None,
            );
            return;
        }
    };

    let traceparent = converted.traceparent.as_deref();

    let (slot_pool, slot_assets, tenant_label): (
        &Rc<RefCell<WorkerPool>>,
        &Arc<AssetStore>,
        Option<String>,
    ) = match router.as_ref() {
        WorkerRouter::Single { pool, assets } => (pool, assets, None),
        WorkerRouter::Multi { tenants, default } => {
            let Some(ref raw_host) = converted.host else {
                send_simple_h2(&mut respond, 400, is_head, write_timeout).await;
                record_and_log(
                    observe,
                    &state,
                    access_log.as_ref(),
                    req_start,
                    method_str.as_bytes(),
                    target.as_bytes(),
                    400,
                    traceparent,
                    None,
                );
                return;
            };
            let Some(norm_host) = normalize_host(raw_host) else {
                send_simple_h2(&mut respond, 400, is_head, write_timeout).await;
                record_and_log(
                    observe,
                    &state,
                    access_log.as_ref(),
                    req_start,
                    method_str.as_bytes(),
                    target.as_bytes(),
                    400,
                    traceparent,
                    None,
                );
                return;
            };
            if let Some(slot) = tenants
                .get(&norm_host)
                .or_else(|| norm_host.strip_suffix('.').and_then(|h| tenants.get(h)))
            {
                (&slot.pool, &slot.assets, Some(norm_host))
            } else if let Some(slot) = default.as_ref() {
                (&slot.pool, &slot.assets, Some(norm_host))
            } else {
                send_simple_h2(&mut respond, 404, is_head, write_timeout).await;
                record_and_log(
                    observe,
                    &state,
                    access_log.as_ref(),
                    req_start,
                    method_str.as_bytes(),
                    target.as_bytes(),
                    404,
                    traceparent,
                    Some(norm_host.as_str()),
                );
                return;
            }
        }
    };

    // Fast path: static asset served straight from RAM with zero guest calls.
    if (method_code == 0 || method_code == 1)
        && !slot_assets.is_empty()
        && let Some(asset) = slot_assets.get(target)
    {
        let header_iter = converted
            .headers
            .iter()
            .map(|(k, v)| (k.as_bytes(), v.as_slice()));
        let raw_h1 = asset.select_response(is_head, header_iter);
        let status = match send_http1_as_h2(
            &mut respond,
            raw_h1,
            is_head,
            timeouts.alt_svc_port,
            write_timeout,
        )
        .await
        {
            Ok(s) => s,
            Err(_) => return,
        };
        record_and_log(
            observe,
            &state,
            access_log.as_ref(),
            req_start,
            method_str.as_bytes(),
            target.as_bytes(),
            status,
            traceparent,
            tenant_label.as_deref(),
        );
        return;
    }

    // RFC 9110 §10.1.1: acknowledge Expect: 100-continue before awaiting an open request body
    // so clients waiting for approval do not stall until the read deadline.
    if converted.expect_continue && !recv_body.is_end_stream() {
        let interim = Response::builder()
            .status(StatusCode::CONTINUE)
            .body(())
            .expect("valid 100 Continue response");
        if respond.send_informational(interim).is_err() {
            return;
        }
    }

    // Read request body with size & timeout bounds.
    let body = match read_h2_body(recv_body, timeouts.max_body_bytes, timeouts.read).await {
        Ok(b) => b,
        Err(status) => {
            send_simple_h2(&mut respond, status, is_head, write_timeout).await;
            record_and_log(
                observe,
                &state,
                access_log.as_ref(),
                req_start,
                method_str.as_bytes(),
                target.as_bytes(),
                status,
                traceparent,
                tenant_label.as_deref(),
            );
            return;
        }
    };

    let mut hdr_slices: Vec<(&str, &[u8])> = Vec::with_capacity(converted.headers.len());
    for (k, v) in &converted.headers {
        hdr_slices.push((k.as_str(), v.as_slice()));
    }

    let dispatch_res = {
        let mut p = slot_pool.borrow_mut();
        p.dispatch_raw(method_code, target.as_bytes(), &hdr_slices, &body, true)
    };

    match dispatch_res {
        Ok(mut raw) => {
            let status = raw.status;
            if timeouts.compress {
                let accepted = compress::negotiate_header_map(&parts.headers);
                if let Some(enc) = compress::maybe_compress_raw_headers(
                    method_str.as_bytes(),
                    accepted,
                    raw.status,
                    &mut raw.headers_raw,
                    &mut raw.body,
                ) {
                    state.record_compressed(enc);
                }
            }
            if send_buffered_h2(
                &mut respond,
                raw.status,
                &raw.headers_raw,
                raw.body,
                is_head,
                timeouts.alt_svc_port,
                write_timeout,
            )
            .await
            .is_err()
            {
                return;
            }
            record_and_log(
                observe,
                &state,
                access_log.as_ref(),
                req_start,
                method_str.as_bytes(),
                target.as_bytes(),
                status,
                traceparent,
                tenant_label.as_deref(),
            );
        }
        Err(err) => {
            let status = match err {
                DispatchError::UriTooLong => 414,
                DispatchError::HeadersTooLarge => 431,
                DispatchError::PayloadTooLarge => 413,
                DispatchError::Timeout => 504,
                DispatchError::Trap => 500,
            };
            send_simple_h2(&mut respond, status, is_head, write_timeout).await;
            record_and_log(
                observe,
                &state,
                access_log.as_ref(),
                req_start,
                method_str.as_bytes(),
                target.as_bytes(),
                status,
                traceparent,
                tenant_label.as_deref(),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn record_and_log(
    observe: bool,
    state: &RuntimeState,
    access_log: Option<&AccessLogger>,
    req_start: Option<Instant>,
    method: &[u8],
    target: &[u8],
    status: u16,
    traceparent: Option<&str>,
    tenant: Option<&str>,
) {
    record_and_log_protocol(
        observe,
        state,
        access_log,
        req_start,
        method,
        target,
        status,
        traceparent,
        tenant,
        RequestProtocol::H2,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_and_log_protocol(
    observe: bool,
    state: &RuntimeState,
    access_log: Option<&AccessLogger>,
    req_start: Option<Instant>,
    method: &[u8],
    target: &[u8],
    status: u16,
    traceparent: Option<&str>,
    tenant: Option<&str>,
    protocol: RequestProtocol,
) {
    if !observe {
        return;
    }
    let elapsed = req_start.map(|s| s.elapsed());
    state.record_completed_protocol(status, elapsed, protocol);
    if let Some(logger) = access_log {
        logger.try_log(format_json_access_log(
            method,
            target,
            status,
            elapsed.unwrap_or_default(),
            traceparent,
            tenant,
        ));
    }
}

pub(crate) struct ConvertedHeaders {
    pub(crate) headers: Vec<(String, Vec<u8>)>,
    pub(crate) host: Option<String>,
    pub(crate) traceparent: Option<String>,
    pub(crate) expect_continue: bool,
    pub(crate) content_length: Option<usize>,
}

/// Constructs an authenticated `https://<authority><path>` guest target for direct TLS requests
/// (both HTTP/2 and TLS HTTP/1.1) while leaving non-origin targets (such as `*`) untouched.
pub(crate) fn build_https_guest_target<'a>(
    target: &'a [u8],
    authority: Option<&str>,
    scratch: &'a mut Vec<u8>,
) -> &'a [u8] {
    if target.starts_with(b"/")
        && let Some(raw_auth) = authority
    {
        let auth = raw_auth.trim();
        if !auth.is_empty() && http::uri::Authority::try_from(auth).is_ok() {
            scratch.clear();
            scratch.reserve(8 + auth.len() + target.len());
            scratch.extend_from_slice(b"https://");
            scratch.extend_from_slice(auth.as_bytes());
            scratch.extend_from_slice(target);
            return scratch.as_slice();
        }
    } else if target.len() > 7 && target[..7].eq_ignore_ascii_case(b"http://") {
        // Prevent an absolute-form `http://` request target over TLS from downgrading the scheme.
        scratch.clear();
        scratch.reserve(target.len() + 1);
        scratch.extend_from_slice(b"https://");
        scratch.extend_from_slice(&target[7..]);
        return scratch.as_slice();
    }
    target
}

pub(crate) fn convert_headers(
    parts: &http::request::Parts,
    max_body: usize,
) -> std::result::Result<ConvertedHeaders, u16> {
    let authority = parts.uri.authority().map(http::uri::Authority::as_str);
    let mut headers: Vec<(String, Vec<u8>)> = Vec::with_capacity(parts.headers.len() + 2);
    let mut seen_host: Option<&str> = None;
    let mut content_length: Option<usize> = None;
    let mut traceparent: Option<String> = None;
    let mut expect_continue = false;
    let mut total_bytes: usize = 0;

    for (name, value) in &parts.headers {
        if name == http::header::COOKIE {
            continue;
        }
        let name_str = name.as_str();
        let val_bytes = value.as_bytes();
        if name == http::header::HOST {
            let host_str = value.to_str().map_err(|_| 400u16)?;
            if let Some(prev) = seen_host
                && !prev.eq_ignore_ascii_case(host_str)
            {
                return Err(400);
            }
            if let Some(auth) = authority
                && !auth.eq_ignore_ascii_case(host_str)
            {
                return Err(400);
            }
            seen_host = Some(host_str);
        } else if name == http::header::CONTENT_LENGTH {
            let cl_str = value.to_str().map_err(|_| 400u16)?;
            let parsed: usize = cl_str.trim().parse().map_err(|_| 400u16)?;
            if let Some(prev) = content_length
                && prev != parsed
            {
                return Err(400);
            }
            if parsed > max_body {
                return Err(413);
            }
            content_length = Some(parsed);
        } else if name == http::header::EXPECT {
            let exp = value.to_str().map_err(|_| 417u16)?;
            if exp.trim().eq_ignore_ascii_case("100-continue") {
                expect_continue = true;
            } else {
                return Err(417);
            }
        } else if name_str.eq_ignore_ascii_case("traceparent")
            && traceparent.is_none()
            && let Ok(tp) = value.to_str()
        {
            let trimmed = tp.trim();
            if !trimmed.is_empty() {
                traceparent = Some(trimmed.to_owned());
            }
        }
        total_bytes = total_bytes
            .saturating_add(name_str.len())
            .saturating_add(val_bytes.len())
            .saturating_add(4);
        if total_bytes > MAX_REQ_HEADER_BYTES {
            return Err(431);
        }
        headers.push((name_str.to_owned(), val_bytes.to_vec()));
    }

    let resolved_host = seen_host.or(authority).map(str::to_owned);
    if seen_host.is_none()
        && let Some(auth) = authority
    {
        total_bytes = total_bytes.saturating_add(auth.len() + 8);
        if total_bytes > MAX_REQ_HEADER_BYTES {
            return Err(431);
        }
        headers.push(("host".to_owned(), auth.as_bytes().to_vec()));
    }

    // RFC 9113 §8.2.3: rejoin split HTTP/2 Cookie fields with "; " before exposing to Laravel.
    let mut cookies = parts.headers.get_all(http::header::COOKIE).iter();
    if let Some(first) = cookies.next() {
        let mut joined = Vec::from(first.as_bytes());
        for next in cookies {
            joined.extend_from_slice(b"; ");
            joined.extend_from_slice(next.as_bytes());
            if total_bytes.saturating_add(joined.len()) > MAX_REQ_HEADER_BYTES {
                return Err(431);
            }
        }
        total_bytes = total_bytes.saturating_add(joined.len() + 10);
        if total_bytes > MAX_REQ_HEADER_BYTES {
            return Err(431);
        }
        headers.push(("cookie".to_owned(), joined));
    }

    Ok(ConvertedHeaders {
        headers,
        host: resolved_host,
        traceparent,
        expect_continue,
        content_length,
    })
}

async fn read_h2_body(
    mut recv: RecvStream,
    max_body: usize,
    read_timeout: Duration,
) -> std::result::Result<Vec<u8>, u16> {
    if recv.is_end_stream() {
        return Ok(Vec::new());
    }
    let mut body = Vec::new();
    let deadline = (!read_timeout.is_zero()).then(|| tokio::time::Instant::now() + read_timeout);
    loop {
        let next = if let Some(dl) = deadline {
            match tokio::time::timeout_at(dl, recv.data()).await {
                Ok(item) => item,
                Err(_) => return Err(408),
            }
        } else {
            recv.data().await
        };
        let Some(chunk_res) = next else {
            break;
        };
        let chunk = chunk_res.map_err(|_| 400u16)?;
        let len = chunk.len();
        if body.len().saturating_add(len) > max_body {
            return Err(413);
        }
        body.extend_from_slice(&chunk);
        let _ = recv.flow_control().release_capacity(len);
    }
    Ok(body)
}

async fn send_buffered_h2(
    respond: &mut SendResponse<Bytes>,
    status: u16,
    headers_raw: &[u8],
    body: Bytes,
    is_head: bool,
    alt_svc_port: Option<u16>,
    write_timeout: Duration,
) -> std::io::Result<()> {
    let no_body = is_head || status == 204 || status == 304 || (100..200).contains(&status);
    let extra_len = if no_body {
        None
    } else {
        u64::try_from(body.len()).ok()
    };
    let response = build_response(status, headers_raw, extra_len, alt_svc_port)?;
    let end_of_stream = no_body || body.is_empty();
    let mut stream = respond
        .send_response(response, end_of_stream)
        .map_err(h2_to_io)?;
    if !end_of_stream {
        send_bytes_with_backpressure(&mut stream, body, write_timeout).await?;
    }
    Ok(())
}

async fn send_http1_as_h2(
    respond: &mut SendResponse<Bytes>,
    raw: &[u8],
    is_head: bool,
    alt_svc_port: Option<u16>,
    write_timeout: Duration,
) -> std::io::Result<u16> {
    let (status, headers_raw, body) = parse_http1_response(raw)?;
    let response = build_response(status, headers_raw, None, alt_svc_port)?;
    let no_body = is_head || status == 204 || status == 304 || (100..200).contains(&status);
    let end_of_stream = no_body || body.is_empty();
    let mut stream = respond
        .send_response(response, end_of_stream)
        .map_err(h2_to_io)?;
    if !end_of_stream {
        send_slice_with_backpressure(&mut stream, body, write_timeout).await?;
    }
    Ok(status)
}

async fn send_simple_h2(
    respond: &mut SendResponse<Bytes>,
    status: u16,
    is_head: bool,
    write_timeout: Duration,
) {
    let _ = send_buffered_h2(
        respond,
        status,
        b"",
        Bytes::new(),
        is_head,
        None,
        write_timeout,
    )
    .await;
}

fn h2_to_io(error: h2::Error) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::BrokenPipe, error)
}

pub(crate) fn parse_http1_response(raw: &[u8]) -> std::io::Result<(u16, &[u8], &[u8])> {
    let head_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "missing HTTP/1.1 header terminator",
            )
        })?;
    let head = &raw[..head_end];
    let body = &raw[head_end + 4..];
    let first_eol = head
        .windows(2)
        .position(|w| w == b"\r\n")
        .unwrap_or(head.len());
    let status_line = &head[..first_eol];
    let sp = status_line.iter().position(|b| *b == b' ').ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid HTTP/1.1 status line",
        )
    })?;
    let status: u16 = status_line
        .get(sp + 1..sp + 4)
        .and_then(|s| std::str::from_utf8(s).ok())
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid HTTP/1.1 status code",
            )
        })?;
    let headers_raw = if first_eol + 2 <= head.len() {
        &head[first_eol + 2..]
    } else {
        &[]
    };
    Ok((status, headers_raw, body))
}

/// Returns true for HTTP/1.1 connection-specific headers forbidden in HTTP/2 (RFC 9113 §8.2.2).
fn is_h2_forbidden_response_header(name: &[u8], value: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b"connection")
        || name.eq_ignore_ascii_case(b"keep-alive")
        || name.eq_ignore_ascii_case(b"proxy-connection")
        || name.eq_ignore_ascii_case(b"transfer-encoding")
        || name.eq_ignore_ascii_case(b"upgrade")
        || (name.eq_ignore_ascii_case(b"te") && !value.eq_ignore_ascii_case(b"trailers"))
}

pub(crate) fn build_response(
    status: u16,
    headers_raw: &[u8],
    extra_content_length: Option<u64>,
    alt_svc_port: Option<u16>,
) -> std::io::Result<Response<()>> {
    let status_code = StatusCode::from_u16(status).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid HTTP status code")
    })?;
    let forbid_content_length = status == 204 || (100..200).contains(&status);
    let mut builder = Response::builder().status(status_code);
    if let Some(headers) = builder.headers_mut() {
        let mut has_content_length = false;
        for line in headers_raw.split(|b| *b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            let Some(colon) = line.iter().position(|b| *b == b':') else {
                continue;
            };
            let name_bytes = trim_ascii_ows(&line[..colon]);
            let val_bytes = trim_ascii_ows(&line[colon + 1..]);
            if is_h2_forbidden_response_header(name_bytes, val_bytes) {
                continue;
            }
            if name_bytes.eq_ignore_ascii_case(b"content-length") {
                if forbid_content_length {
                    continue;
                }
                has_content_length = true;
            }
            let Ok(name) = HeaderName::from_bytes(name_bytes) else {
                continue;
            };
            let Ok(value) = HeaderValue::from_bytes(val_bytes) else {
                continue;
            };
            headers.append(name, value);
        }
        if !has_content_length
            && !forbid_content_length
            && let Some(len) = extra_content_length
            && let Ok(value) = HeaderValue::from_str(&len.to_string())
        {
            headers.insert(http::header::CONTENT_LENGTH, value);
        }
        if let Some(port) = alt_svc_port
            && let Ok(value) = HeaderValue::from_str(&format!("h3=\":{port}\"; ma=86400"))
        {
            headers.append(HeaderName::from_static("alt-svc"), value);
        }
    }
    builder
        .body(())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

fn trim_ascii_ows(mut bytes: &[u8]) -> &[u8] {
    while let Some(&first) = bytes.first() {
        if first == b' ' || first == b'\t' {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = bytes.last() {
        if last == b' ' || last == b'\t' {
            bytes = &bytes[..bytes.len() - 1];
        } else {
            break;
        }
    }
    bytes
}

async fn send_slice_with_backpressure(
    stream: &mut SendStream<Bytes>,
    mut remaining: &[u8],
    timeout: Duration,
) -> std::io::Result<()> {
    const MAX_CHUNK: usize = 64 * 1024;
    if remaining.is_empty() {
        stream.send_data(Bytes::new(), true).map_err(h2_to_io)?;
        return Ok(());
    }
    while !remaining.is_empty() {
        let want = remaining.len().min(MAX_CHUNK);
        stream.reserve_capacity(want);
        let mut cap = stream.capacity();
        if cap == 0 {
            let waited = tokio::time::timeout(timeout, poll_fn(|cx| stream.poll_capacity(cx)))
                .await
                .map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "h2 flow-control window timed out",
                    )
                })?;
            let Some(waited) = waited else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "h2 stream closed while waiting for capacity",
                ));
            };
            cap = waited.map_err(h2_to_io)?;
            if cap == 0 {
                continue;
            }
        }
        let take = cap.min(want);
        let (head, tail) = remaining.split_at(take);
        remaining = tail;
        let eos = remaining.is_empty();
        stream
            .send_data(Bytes::copy_from_slice(head), eos)
            .map_err(h2_to_io)?;
    }
    Ok(())
}

async fn send_bytes_with_backpressure(
    stream: &mut SendStream<Bytes>,
    mut remaining: Bytes,
    timeout: Duration,
) -> std::io::Result<()> {
    if remaining.is_empty() {
        stream.send_data(Bytes::new(), true).map_err(h2_to_io)?;
        return Ok(());
    }
    while !remaining.is_empty() {
        stream.reserve_capacity(remaining.len());
        let mut cap = stream.capacity();
        if cap == 0 {
            let waited = tokio::time::timeout(timeout, poll_fn(|cx| stream.poll_capacity(cx)))
                .await
                .map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "h2 flow-control window timed out",
                    )
                })?;
            let Some(waited) = waited else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "h2 stream closed while waiting for capacity",
                ));
            };
            cap = waited.map_err(h2_to_io)?;
            if cap == 0 {
                continue;
            }
        }
        let chunk = remaining.split_to(cap.min(remaining.len()));
        let eos = remaining.is_empty();
        stream.send_data(chunk, eos).map_err(h2_to_io)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_split_h2_cookie_headers_and_synthesizes_host_from_authority() {
        let req = http::Request::builder()
            .uri("https://App.Example.com:8443/dashboard?tab=1")
            .header("cookie", "XSRF-TOKEN=abc")
            .header("cookie", "laravel_session=xyz")
            .header(
                "traceparent",
                "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            )
            .body(())
            .unwrap();
        let (parts, ()) = req.into_parts();
        let converted = convert_headers(&parts, 1024 * 1024).unwrap();
        assert_eq!(converted.host.as_deref(), Some("App.Example.com:8443"));
        assert_eq!(
            converted.traceparent.as_deref(),
            Some("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01")
        );
        let cookie = converted
            .headers
            .iter()
            .find(|(k, _)| k == "cookie")
            .map(|(_, v)| std::str::from_utf8(v).unwrap());
        assert_eq!(cookie, Some("XSRF-TOKEN=abc; laravel_session=xyz"));
        let host = converted
            .headers
            .iter()
            .find(|(k, _)| k == "host")
            .map(|(_, v)| std::str::from_utf8(v).unwrap());
        assert_eq!(host, Some("App.Example.com:8443"));
    }

    #[test]
    fn rejects_mismatched_authority_and_host_headers() {
        let req = http::Request::builder()
            .uri("https://a.example.com/")
            .header("host", "b.example.com")
            .body(())
            .unwrap();
        let (parts, ()) = req.into_parts();
        assert_eq!(convert_headers(&parts, 1024).err(), Some(400));
    }

    #[test]
    fn strips_forbidden_h2_response_headers_and_preserves_content_length() {
        let resp = build_response(
            200,
            b"content-type: text/html\r\nconnection: keep-alive\r\ntransfer-encoding: chunked\r\nset-cookie: a=1\r\nset-cookie: b=2\r\n",
            Some(42),
            Some(8443),
        )
        .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.headers().get("connection").is_none());
        assert!(resp.headers().get("transfer-encoding").is_none());
        assert_eq!(resp.headers().get("content-length").unwrap(), "42");
        assert_eq!(
            resp.headers().get("alt-svc").unwrap(),
            "h3=\":8443\"; ma=86400"
        );
        assert_eq!(resp.headers().get_all("set-cookie").iter().count(), 2);
    }

    #[test]
    fn omits_content_length_on_204_and_preserves_optional_304_length() {
        let resp_204 = build_response(204, b"content-length: 0\r\n", Some(0), None).unwrap();
        assert_eq!(resp_204.status(), StatusCode::NO_CONTENT);
        assert!(resp_204.headers().get("content-length").is_none());

        let resp_304_empty = build_response(304, b"etag: \"abc\"\r\n", None, None).unwrap();
        assert_eq!(resp_304_empty.status(), StatusCode::NOT_MODIFIED);
        assert!(resp_304_empty.headers().get("content-length").is_none());

        let resp_304_rep = build_response(
            304,
            b"etag: \"abc\"\r\ncontent-length: 1234\r\n",
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            resp_304_rep.headers().get("content-length").unwrap(),
            "1234"
        );
    }

    #[test]
    fn builds_authenticated_https_guest_target() {
        let mut buf = Vec::new();
        assert_eq!(
            build_https_guest_target(b"/about?tab=1", Some("app.example:8443"), &mut buf),
            b"https://app.example:8443/about?tab=1"
        );
        assert_eq!(
            build_https_guest_target(b"http://app.example/about", Some("app.example"), &mut buf),
            b"https://app.example/about"
        );
        assert_eq!(
            build_https_guest_target(b"*", Some("app.example"), &mut buf),
            b"*"
        );
    }

    #[test]
    fn parses_expect_100_continue_and_rejects_unknown_expect() {
        let req = http::Request::builder()
            .method("POST")
            .uri("https://app.example/upload")
            .header("expect", "100-continue")
            .body(())
            .unwrap();
        let (parts, ()) = req.into_parts();
        let converted = convert_headers(&parts, 1024).unwrap();
        assert!(converted.expect_continue);

        let bad = http::Request::builder()
            .method("POST")
            .uri("https://app.example/upload")
            .header("expect", "something-else")
            .body(())
            .unwrap();
        let (bad_parts, ()) = bad.into_parts();
        assert_eq!(convert_headers(&bad_parts, 1024).err(), Some(417));
    }

    #[tokio::test]
    async fn h2_sends_100_continue_before_client_uploads_body() {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);

        let server = tokio::spawn(async move {
            let mut conn = server::handshake(server_io).await.unwrap();
            let (req, mut respond) = conn.accept().await.unwrap().unwrap();
            let stream_task = tokio::spawn(async move {
                let (parts, recv) = req.into_parts();
                let converted = convert_headers(&parts, 1024 * 1024).unwrap();
                assert!(converted.expect_continue);
                assert!(!recv.is_end_stream());

                let interim = Response::builder()
                    .status(StatusCode::CONTINUE)
                    .body(())
                    .unwrap();
                respond.send_informational(interim).unwrap();

                let body = read_h2_body(recv, 1024 * 1024, Duration::from_secs(2))
                    .await
                    .unwrap();
                assert_eq!(body, b"uploaded-after-continue");
                send_buffered_h2(
                    &mut respond,
                    200,
                    b"content-type: text/plain\r\n",
                    Bytes::from_static(b"ok"),
                    false,
                    None,
                    Duration::from_secs(2),
                )
                .await
                .unwrap();
            });
            while let Some(Ok(_)) = conn.accept().await {}
            stream_task.await.unwrap();
        });

        let (mut send_req, conn) = h2::client::handshake(client_io).await.unwrap();
        let drive = tokio::spawn(async move {
            let _ = conn.await;
        });

        let req = http::Request::builder()
            .method("POST")
            .uri("https://app.example/upload")
            .header("expect", "100-continue")
            .body(())
            .unwrap();
        let (mut resp_fut, mut send_stream) = send_req.send_request(req, false).unwrap();

        // Client waits for 100 Continue BEFORE sending DATA.
        let interim = tokio::time::timeout(
            Duration::from_secs(2),
            poll_fn(|cx| resp_fut.poll_informational(cx)),
        )
        .await
        .expect("timed out waiting for 100 Continue")
        .expect("expected 100 Continue")
        .unwrap();
        assert_eq!(interim.status(), StatusCode::CONTINUE);

        send_stream
            .send_data(Bytes::from_static(b"uploaded-after-continue"), true)
            .unwrap();
        drop(send_stream);

        let resp = resp_fut.await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let mut recv_body = resp.into_body();
        let mut resp_bytes = Vec::new();
        while let Some(chunk) = recv_body.data().await {
            resp_bytes.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(resp_bytes, b"ok");
        drop(recv_body);
        drop(send_req);
        server.await.unwrap();
        drive.await.unwrap();
    }
}
