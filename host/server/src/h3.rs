//! Opt-in HTTP/3 over QUIC connection driver (`quinn` + `h3` + `h3-quinn`, RFC 9114).
//!
//! Only entered when TLS and `--http3` (`LARAVEL_WASI_HTTP3=true`) are configured. Cleartext
//! HTTP/1.1, TLS HTTP/1.1, and HTTP/2 connections never touch this module.

use std::cell::{Cell, RefCell};
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Buf, Bytes};
use h3::server::{RequestResolver, RequestStream};
use http::{Response, StatusCode};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::sync::{Notify, Semaphore};
use wasmtime::Result;

use crate::assets::AssetStore;
use crate::compress;
use crate::h2::{
    ConnTracker, build_response, convert_headers, parse_http1_response, record_and_log_protocol,
};
use crate::http::{HttpTimeouts, WorkerRouter};
use crate::k8s::{AccessLogger, RequestProtocol, RuntimeState};
use crate::pool::{DispatchError, WorkerPool};
use crate::tenant::normalize_host;

const MAX_CONCURRENT_H3_HANDSHAKES: usize = 128;
const MAX_REQ_HEADER_BYTES: u64 = 64 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const GRACEFUL_CLOSE_CAP: Duration = Duration::from_secs(5);

type H3SendStream = RequestStream<h3_quinn::SendStream<Bytes>, Bytes>;
type H3RecvStream = RequestStream<h3_quinn::RecvStream, Bytes>;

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

/// Binds a `SO_REUSEPORT` UDP socket for a worker's QUIC/HTTP/3 endpoint.
pub(crate) fn bind_reuseport_udp(addr: SocketAddr) -> Result<std::net::UdpSocket> {
    let domain = if addr.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    sock.set_reuse_port(true)?;
    sock.set_nonblocking(true)?;
    sock.bind(&addr.into())?;
    Ok(sock.into())
}

/// Builds a per-worker [`quinn::Endpoint`] bound to `addr` via `SO_REUSEPORT`.
pub(crate) fn bind_endpoint(
    addr: SocketAddr,
    server_config: quinn::ServerConfig,
) -> Result<quinn::Endpoint> {
    let std_udp = bind_reuseport_udp(addr)?;
    let runtime = quinn::default_runtime()
        .ok_or_else(|| wasmtime::format_err!("no async runtime available for QUIC/HTTP/3"))?;
    let endpoint = quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        Some(server_config),
        std_udp,
        runtime,
    )?;
    Ok(endpoint)
}

/// Accepts incoming QUIC/HTTP/3 connections on one worker thread until graceful shutdown.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn serve_endpoint(
    endpoint: quinn::Endpoint,
    router: Rc<WorkerRouter>,
    timeouts: HttpTimeouts,
    state: Arc<RuntimeState>,
    access_log: Option<AccessLogger>,
    shutdown_timeout: Duration,
    tracker: Rc<ConnTracker>,
) {
    let hs_slots = Arc::new(Semaphore::new(MAX_CONCURRENT_H3_HANDSHAKES));
    loop {
        let incoming = tokio::select! {
            biased;
            () = state.notified_shutdown() => break,
            inc = endpoint.accept() => inc,
        };
        let Some(incoming) = incoming else {
            break;
        };
        let Ok(permit) = Arc::clone(&hs_slots).try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let router = Rc::clone(&router);
        let conn_state = Arc::clone(&state);
        let conn_log = access_log.clone();
        let conn_tracker = Rc::clone(&tracker);
        tokio::task::spawn_local(async move {
            let _conn_guard = conn_tracker.track();
            let connecting = match incoming.accept() {
                Ok(c) => c,
                Err(_) => return,
            };
            let hs_wait = if timeouts.read.is_zero() {
                HANDSHAKE_TIMEOUT
            } else {
                timeouts.read.min(HANDSHAKE_TIMEOUT)
            };
            let conn = tokio::select! {
                biased;
                () = conn_state.notified_shutdown() => return,
                res = tokio::time::timeout(hs_wait, connecting) => match res {
                    Ok(Ok(c)) => c,
                    _ => return,
                },
            };
            drop(permit);
            serve_connection(
                conn,
                router,
                timeouts,
                conn_state,
                conn_log,
                shutdown_timeout,
            )
            .await;
        });
    }
    // Stop accepting new QUIC connections immediately, but wait for in-flight H3 transfers
    // to finish draining up to the shutdown deadline before hard-closing the endpoint.
    endpoint.set_server_config(None);
    let drain_deadline = tokio::time::Instant::now() + state.remaining_drain(shutdown_timeout);
    tracker.wait_closed(drain_deadline).await;
    endpoint.close(0u32.into(), b"server shutting down");
}

#[allow(clippy::too_many_arguments)]
async fn serve_connection(
    quic_conn: quinn::Connection,
    router: Rc<WorkerRouter>,
    timeouts: HttpTimeouts,
    state: Arc<RuntimeState>,
    access_log: Option<AccessLogger>,
    shutdown_timeout: Duration,
) {
    let h3_quinn_conn = h3_quinn::Connection::new(quic_conn.clone());
    let mut builder = h3::server::builder();
    builder.max_field_section_size(MAX_REQ_HEADER_BYTES);
    let Ok(mut h3_conn) = builder.build(h3_quinn_conn).await else {
        return;
    };

    let active_streams = Rc::new(Cell::new(0usize));
    let idle_notify = Rc::new(Notify::new());
    let mut graceful = false;

    loop {
        if state.is_draining() {
            graceful = true;
            break;
        }
        let next = if active_streams.get() == 0 {
            if !timeouts.idle.is_zero() {
                let sleep = tokio::time::sleep(timeouts.idle);
                tokio::pin!(sleep);
                tokio::select! {
                    biased;
                    () = state.notified_shutdown() => {
                        graceful = true;
                        break;
                    }
                    () = &mut sleep => {
                        graceful = true;
                        break;
                    }
                    req = h3_conn.accept() => req,
                }
            } else {
                tokio::select! {
                    biased;
                    () = state.notified_shutdown() => {
                        graceful = true;
                        break;
                    }
                    req = h3_conn.accept() => req,
                }
            }
        } else {
            let became_idle = idle_notify.notified();
            tokio::select! {
                biased;
                () = state.notified_shutdown() => {
                    graceful = true;
                    break;
                }
                () = became_idle => continue,
                req = h3_conn.accept() => req,
            }
        };

        match next {
            Ok(Some(resolver)) => {
                active_streams.set(active_streams.get().saturating_add(1));
                let guard = StreamCountGuard {
                    active: Rc::clone(&active_streams),
                    idle_notify: Rc::clone(&idle_notify),
                };
                let router = Rc::clone(&router);
                let stream_state = Arc::clone(&state);
                let stream_log = access_log.clone();
                let stream_conn = quic_conn.clone();
                tokio::task::spawn_local(async move {
                    let _stream_guard = guard;
                    serve_stream(
                        resolver,
                        stream_conn,
                        router,
                        timeouts,
                        stream_state,
                        stream_log,
                    )
                    .await;
                });
            }
            Ok(None) | Err(_) => break,
        }
    }

    if graceful {
        // RFC 9114 §5.2: GOAWAY stream ID is the first stream ID that will NOT be processed.
        // In `h3`, `shutdown(1)` advertises `last_accepted_stream + 4` so the client knows every
        // already-accepted request (including writes) is being processed and must not be retried.
        let _ = h3_conn.shutdown(1).await;
        let drain_budget = state
            .remaining_drain(shutdown_timeout)
            .min(GRACEFUL_CLOSE_CAP);
        if !drain_budget.is_zero() {
            let deadline = tokio::time::Instant::now() + drain_budget;
            loop {
                let notified = idle_notify.notified();
                if active_streams.get() == 0 {
                    break;
                }
                if tokio::time::timeout_at(deadline, notified).await.is_err() {
                    break;
                }
            }
            // Let Quinn flush queued response frames/FINs and let the peer close cleanly
            // after receiving GOAWAY; only force-close if the drain deadline expires.
            let _ = tokio::time::timeout_at(deadline, quic_conn.closed()).await;
        }
        quic_conn.close(0u32.into(), b"graceful shutdown");
    }
}

async fn serve_stream(
    resolver: RequestResolver<h3_quinn::Connection, Bytes>,
    quic_conn: quinn::Connection,
    router: Rc<WorkerRouter>,
    timeouts: HttpTimeouts,
    state: Arc<RuntimeState>,
    access_log: Option<AccessLogger>,
) {
    let resolve_wait = if timeouts.read.is_zero() {
        HANDSHAKE_TIMEOUT
    } else {
        timeouts.read
    };
    let (req, stream) = match tokio::time::timeout(resolve_wait, resolver.resolve_request()).await {
        Ok(Ok(resolved)) => resolved,
        Ok(Err(_)) => return,
        Err(_) => {
            // Drop stale unresolved h3 stream state by closing the stalled connection
            // (RFC 9114 §8.1 H3_REQUEST_CANCELLED = 0x010c).
            quic_conn.close(0x010cu32.into(), b"header timeout");
            return;
        }
    };
    let (mut send, recv) = stream.split();
    let _in_flight = state.track_in_flight();
    let observe = state.tracks_metrics() || access_log.is_some();
    let req_start = observe.then(Instant::now);
    let write_timeout = if timeouts.read.is_zero() {
        Duration::from_secs(30)
    } else {
        timeouts.read
    };

    let (parts, ()) = req.into_parts();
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
            send_simple_h3(&mut send, 501, false, write_timeout).await;
            record_and_log_protocol(
                observe,
                &state,
                access_log.as_ref(),
                req_start,
                method_str.as_bytes(),
                b"/",
                501,
                None,
                None,
                RequestProtocol::H3,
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
            send_simple_h3(&mut send, status, is_head, write_timeout).await;
            record_and_log_protocol(
                observe,
                &state,
                access_log.as_ref(),
                req_start,
                method_str.as_bytes(),
                target.as_bytes(),
                status,
                None,
                None,
                RequestProtocol::H3,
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
                send_simple_h3(&mut send, 400, is_head, write_timeout).await;
                record_and_log_protocol(
                    observe,
                    &state,
                    access_log.as_ref(),
                    req_start,
                    method_str.as_bytes(),
                    target.as_bytes(),
                    400,
                    traceparent,
                    None,
                    RequestProtocol::H3,
                );
                return;
            };
            let Some(norm_host) = normalize_host(raw_host) else {
                send_simple_h3(&mut send, 400, is_head, write_timeout).await;
                record_and_log_protocol(
                    observe,
                    &state,
                    access_log.as_ref(),
                    req_start,
                    method_str.as_bytes(),
                    target.as_bytes(),
                    400,
                    traceparent,
                    None,
                    RequestProtocol::H3,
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
                send_simple_h3(&mut send, 404, is_head, write_timeout).await;
                record_and_log_protocol(
                    observe,
                    &state,
                    access_log.as_ref(),
                    req_start,
                    method_str.as_bytes(),
                    target.as_bytes(),
                    404,
                    traceparent,
                    Some(norm_host.as_str()),
                    RequestProtocol::H3,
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
        let status = match send_http1_as_h3(&mut send, raw_h1, is_head, write_timeout).await {
            Ok(s) => s,
            Err(_) => return,
        };
        record_and_log_protocol(
            observe,
            &state,
            access_log.as_ref(),
            req_start,
            method_str.as_bytes(),
            target.as_bytes(),
            status,
            traceparent,
            tenant_label.as_deref(),
            RequestProtocol::H3,
        );
        return;
    }

    if converted.expect_continue {
        let interim = Response::builder()
            .status(StatusCode::CONTINUE)
            .body(())
            .expect("valid 100 Continue response");
        let _ = send_response_timed(&mut send, interim, write_timeout).await;
    }

    let body = match read_h3_body(
        recv,
        timeouts.max_body_bytes,
        converted.content_length,
        timeouts.read,
    )
    .await
    {
        Ok(b) => b,
        Err(status) => {
            send_simple_h3(&mut send, status, is_head, write_timeout).await;
            record_and_log_protocol(
                observe,
                &state,
                access_log.as_ref(),
                req_start,
                method_str.as_bytes(),
                target.as_bytes(),
                status,
                traceparent,
                tenant_label.as_deref(),
                RequestProtocol::H3,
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
            if send_buffered_h3(
                &mut send,
                raw.status,
                &raw.headers_raw,
                raw.body,
                is_head,
                write_timeout,
            )
            .await
            .is_err()
            {
                return;
            }
            record_and_log_protocol(
                observe,
                &state,
                access_log.as_ref(),
                req_start,
                method_str.as_bytes(),
                target.as_bytes(),
                status,
                traceparent,
                tenant_label.as_deref(),
                RequestProtocol::H3,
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
            send_simple_h3(&mut send, status, is_head, write_timeout).await;
            record_and_log_protocol(
                observe,
                &state,
                access_log.as_ref(),
                req_start,
                method_str.as_bytes(),
                target.as_bytes(),
                status,
                traceparent,
                tenant_label.as_deref(),
                RequestProtocol::H3,
            );
        }
    }
}

async fn read_h3_body(
    mut recv: H3RecvStream,
    max_body: usize,
    expected_len: Option<usize>,
    read_timeout: Duration,
) -> std::result::Result<Vec<u8>, u16> {
    let mut body = Vec::new();
    let deadline = (!read_timeout.is_zero()).then(|| tokio::time::Instant::now() + read_timeout);
    loop {
        let next = if let Some(dl) = deadline {
            match tokio::time::timeout_at(dl, recv.recv_data()).await {
                Ok(item) => item,
                Err(_) => return Err(408),
            }
        } else {
            recv.recv_data().await
        };
        let chunk = match next {
            Ok(Some(buf)) => buf,
            Ok(None) => break,
            Err(_) => return Err(400),
        };
        let len = chunk.remaining();
        if body.len().saturating_add(len) > max_body {
            return Err(413);
        }
        if let Some(expected) = expected_len
            && body.len().saturating_add(len) > expected
        {
            return Err(400);
        }
        let mut cursor = chunk;
        while cursor.has_remaining() {
            let slice = cursor.chunk();
            body.extend_from_slice(slice);
            let n = slice.len();
            cursor.advance(n);
        }
    }
    if let Some(expected) = expected_len
        && body.len() != expected
    {
        return Err(400);
    }
    Ok(body)
}

async fn send_buffered_h3(
    send: &mut H3SendStream,
    status: u16,
    headers_raw: &[u8],
    body: Bytes,
    is_head: bool,
    write_timeout: Duration,
) -> std::io::Result<()> {
    let no_body = is_head || status == 204 || status == 304 || (100..200).contains(&status);
    let extra_len = if no_body {
        None
    } else {
        u64::try_from(body.len()).ok()
    };
    let response = build_response(status, headers_raw, extra_len, None)?;
    send_response_timed(send, response, write_timeout).await?;
    if !no_body && !body.is_empty() {
        send_data_timed(send, body, write_timeout).await?;
    }
    finish_timed(send, write_timeout).await
}

async fn send_http1_as_h3(
    send: &mut H3SendStream,
    raw: &[u8],
    is_head: bool,
    write_timeout: Duration,
) -> std::io::Result<u16> {
    let (status, headers_raw, body) = parse_http1_response(raw)?;
    let response = build_response(status, headers_raw, None, None)?;
    send_response_timed(send, response, write_timeout).await?;
    let no_body = is_head || status == 204 || status == 304 || (100..200).contains(&status);
    if !no_body && !body.is_empty() {
        send_data_timed(send, Bytes::copy_from_slice(body), write_timeout).await?;
    }
    finish_timed(send, write_timeout).await?;
    Ok(status)
}

async fn send_simple_h3(
    send: &mut H3SendStream,
    status: u16,
    is_head: bool,
    write_timeout: Duration,
) {
    let _ = send_buffered_h3(send, status, b"", Bytes::new(), is_head, write_timeout).await;
}

fn h3_to_io(error: &h3::error::StreamError) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::BrokenPipe, error.to_string())
}

async fn send_response_timed(
    send: &mut H3SendStream,
    response: Response<()>,
    timeout: Duration,
) -> std::io::Result<()> {
    tokio::time::timeout(timeout, send.send_response(response))
        .await
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "h3 send_response timed out")
        })?
        .map_err(|e| h3_to_io(&e))
}

async fn send_data_timed(
    send: &mut H3SendStream,
    data: Bytes,
    timeout: Duration,
) -> std::io::Result<()> {
    tokio::time::timeout(timeout, send.send_data(data))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "h3 send_data timed out"))?
        .map_err(|e| h3_to_io(&e))
}

async fn finish_timed(send: &mut H3SendStream, timeout: Duration) -> std::io::Result<()> {
    tokio::time::timeout(timeout, send.finish())
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "h3 finish timed out"))?
        .map_err(|e| h3_to_io(&e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AssetMount, ServerConfig};
    use crate::k8s::MetricsMode;
    use crate::pool::{EngineSet, ModuleSource};
    use crate::tls;
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "laravel-wasi-h3-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn serves_http3_static_asset_over_quic_and_records_h3_metric() {
        let dir = temp_dir("loopback");
        let assets_dir = dir.join("public");
        std::fs::create_dir_all(&assets_dir).unwrap();
        std::fs::write(assets_dir.join("hello.txt"), b"hello-over-http3").unwrap();

        let cert = tls::tests::generate_ephemeral_cert("h3-loopback");
        let bundle = tls::from_config(Some(&cert.cert_path), Some(&cert.key_path), &[])
            .unwrap()
            .unwrap();
        let quic_cfg = bundle
            .build_quic_server_config(1, Duration::from_secs(30))
            .unwrap();

        let endpoint = bind_endpoint("127.0.0.1:0".parse().unwrap(), quic_cfg).unwrap();
        let addr = endpoint.local_addr().unwrap();

        let assets = Arc::new(
            AssetStore::load(
                &[AssetMount {
                    prefix: "/static".to_string(),
                    dir: assets_dir,
                }],
                None,
            )
            .unwrap(),
        );
        // Minimal valid Wasm module (never invoked on the static-asset path).
        let cfg = ServerConfig::from_args(["--no-epoch".into(), "app.wasm".into()]).unwrap();
        let src = ModuleSource::Bytes {
            bytes: crate::pool::tests::minimal_test_mailbox_wasm(),
            precompiled: false,
        };
        let engine_set = EngineSet::load_from_source(&src, &cfg, 16, 1).unwrap();
        let pool = Rc::new(RefCell::new(
            WorkerPool::new_with_limits(
                Arc::clone(&engine_set.primary),
                None,
                Vec::new(),
                &cfg,
                0,
                16,
                0,
            )
            .unwrap(),
        ));
        let router = Rc::new(WorkerRouter::Single { pool, assets });
        let state = RuntimeState::new(1, MetricsMode::Enabled);
        state.set_ready();
        let timeouts = HttpTimeouts {
            read: Duration::from_secs(5),
            idle: Duration::from_secs(5),
            max_body_bytes: 1024 * 1024,
            compress: true,
            alt_svc_port: Some(addr.port()),
        };

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let tracker = Rc::new(ConnTracker::new());
                let server_state = Arc::clone(&state);
                let server_task = tokio::task::spawn_local(serve_endpoint(
                    endpoint,
                    router,
                    timeouts,
                    server_state,
                    None,
                    Duration::from_secs(2),
                    tracker,
                ));

                // Build a QUIC/H3 client trusting our self-signed cert.
                let mut roots = rustls::RootCertStore::empty();
                for c in CertificateDer::pem_file_iter(&cert.cert_path).unwrap() {
                    roots.add(c.unwrap()).unwrap();
                }
                #[allow(deprecated)]
                let provider = Arc::new(rustls::crypto::ring::default_provider());
                let mut client_tls = rustls::ClientConfig::builder_with_provider(provider)
                    .with_protocol_versions(&[&rustls::version::TLS13])
                    .unwrap()
                    .with_root_certificates(roots)
                    .with_no_client_auth();
                client_tls.alpn_protocols = vec![b"h3".to_vec()];
                let quic_client =
                    quinn::crypto::rustls::QuicClientConfig::try_from(client_tls).unwrap();
                let mut client_ep =
                    quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
                client_ep
                    .set_default_client_config(quinn::ClientConfig::new(Arc::new(quic_client)));

                let conn = client_ep.connect(addr, "localhost").unwrap().await.unwrap();
                let (mut driver, mut send_req) = h3::client::new(h3_quinn::Connection::new(conn))
                    .await
                    .unwrap();
                let driver_task = tokio::spawn(async move {
                    let _ = std::future::poll_fn(|cx| driver.poll_close(cx)).await;
                });

                let req = http::Request::builder()
                    .method("GET")
                    .uri("https://localhost/static/hello.txt")
                    .body(())
                    .unwrap();
                let mut stream = send_req.send_request(req).await.unwrap();
                stream.finish().await.unwrap();

                let resp = stream.recv_response().await.unwrap();
                assert_eq!(resp.status(), StatusCode::OK);
                let mut body = Vec::new();
                while let Some(mut chunk) = stream.recv_data().await.unwrap() {
                    while chunk.has_remaining() {
                        let s = chunk.chunk();
                        body.extend_from_slice(s);
                        let n = s.len();
                        chunk.advance(n);
                    }
                }
                assert_eq!(body, b"hello-over-http3");

                state.begin_drain();
                let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
                driver_task.abort();
                client_ep.wait_idle().await;

                let prom = state.render_prometheus();
                assert!(
                    prom.contains("laravel_wasi_requests_by_protocol_total{protocol=\"h3\"} 1"),
                    "{prom}"
                );
            })
            .await;

        let _ = std::fs::remove_dir_all(&dir);
    }
}
