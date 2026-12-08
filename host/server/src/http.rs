//! Zero-copy HTTP/1.1 keep-alive connection loop with fast-path sync read/write bypass.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio_rustls::server::TlsStream;

use crate::assets::AssetStore;
use crate::compress;
use crate::k8s::{
    AccessLogger, RequestProtocol, RuntimeState, extract_traceparent, format_json_access_log,
};
use crate::pool::{DispatchError, WorkerPool};
use crate::tenant::extract_host;

/// Per-tenant thread-local pool + shared asset store.
pub(crate) struct TenantSlot {
    pub(crate) pool: Rc<RefCell<WorkerPool>>,
    pub(crate) assets: Arc<AssetStore>,
}

/// Request router: single-tenant fast path (zero `Host` parsing) or multi-tenant `Host` map.
pub(crate) enum WorkerRouter {
    Single {
        pool: Rc<RefCell<WorkerPool>>,
        assets: Arc<AssetStore>,
    },
    Multi {
        tenants: HashMap<String, TenantSlot>,
        default: Option<TenantSlot>,
    },
}

const MAX_REQ_HEADER_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy)]
pub(crate) struct HttpTimeouts {
    pub(crate) read: Duration,
    pub(crate) idle: Duration,
    pub(crate) max_body_bytes: usize,
    pub(crate) compress: bool,
    pub(crate) alt_svc_port: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkedState {
    SizeLine,
    Data(usize),
    DataCrlf,
    Trailers,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChunkedStep {
    Complete { consumed: usize },
    Incomplete,
    TooLarge,
    Invalid,
}

/// Incremental O(N) HTTP/1.1 `Transfer-Encoding: chunked` decoder.
///
/// Advances `cursor` strictly forward across reads so large chunked uploads are never re-decoded
/// from the beginning on each socket read.
pub(crate) struct ChunkedDecoder {
    state: ChunkedState,
    cursor: usize,
    max_body: usize,
    pub(crate) body: Vec<u8>,
}

impl ChunkedDecoder {
    pub(crate) fn new(max_body: usize) -> Self {
        Self {
            state: ChunkedState::SizeLine,
            cursor: 0,
            max_body,
            body: Vec::new(),
        }
    }

    pub(crate) fn advance(&mut self, buf: &[u8]) -> ChunkedStep {
        loop {
            match self.state {
                ChunkedState::SizeLine => {
                    let Some(rel) = buf[self.cursor..].windows(2).position(|w| w == b"\r\n") else {
                        return ChunkedStep::Incomplete;
                    };
                    let line = &buf[self.cursor..self.cursor + rel];
                    let size_bytes = match line.iter().position(|&b| b == b';') {
                        Some(semi) => &line[..semi],
                        None => line,
                    };
                    let Ok(size_str) = std::str::from_utf8(size_bytes) else {
                        return ChunkedStep::Invalid;
                    };
                    let Ok(chunk_len) = usize::from_str_radix(size_str.trim(), 16) else {
                        return ChunkedStep::Invalid;
                    };
                    self.cursor += rel + 2;
                    if chunk_len == 0 {
                        self.state = ChunkedState::Trailers;
                    } else if self.body.len().saturating_add(chunk_len) > self.max_body {
                        return ChunkedStep::TooLarge;
                    } else {
                        self.state = ChunkedState::Data(chunk_len);
                    }
                }
                ChunkedState::Data(remaining) => {
                    let avail = buf.len().saturating_sub(self.cursor);
                    if avail == 0 {
                        return ChunkedStep::Incomplete;
                    }
                    let take = avail.min(remaining);
                    self.body
                        .extend_from_slice(&buf[self.cursor..self.cursor + take]);
                    self.cursor += take;
                    let left = remaining - take;
                    if left == 0 {
                        self.state = ChunkedState::DataCrlf;
                    } else {
                        self.state = ChunkedState::Data(left);
                        return ChunkedStep::Incomplete;
                    }
                }
                ChunkedState::DataCrlf => {
                    if buf.len().saturating_sub(self.cursor) < 2 {
                        return ChunkedStep::Incomplete;
                    }
                    if &buf[self.cursor..self.cursor + 2] != b"\r\n" {
                        return ChunkedStep::Invalid;
                    }
                    self.cursor += 2;
                    self.state = ChunkedState::SizeLine;
                }
                ChunkedState::Trailers => {
                    let Some(t_rel) = buf[self.cursor..].windows(2).position(|w| w == b"\r\n")
                    else {
                        return ChunkedStep::Incomplete;
                    };
                    self.cursor += t_rel + 2;
                    if t_rel == 0 {
                        self.state = ChunkedState::Done;
                        return ChunkedStep::Complete {
                            consumed: self.cursor,
                        };
                    }
                }
                ChunkedState::Done => {
                    return ChunkedStep::Complete {
                        consumed: self.cursor,
                    };
                }
            }
        }
    }
}

#[cfg(test)]
#[derive(Debug)]
pub(crate) enum ChunkedParse {
    Complete { consumed: usize, body: Vec<u8> },
    Incomplete,
    TooLarge,
    Invalid,
}

#[cfg(test)]
pub(crate) fn parse_chunked(buf: &[u8], max_body: usize) -> ChunkedParse {
    let mut dec = ChunkedDecoder::new(max_body);
    match dec.advance(buf) {
        ChunkedStep::Complete { consumed } => ChunkedParse::Complete {
            consumed,
            body: dec.body,
        },
        ChunkedStep::Incomplete => ChunkedParse::Incomplete,
        ChunkedStep::TooLarge => ChunkedParse::TooLarge,
        ChunkedStep::Invalid => ChunkedParse::Invalid,
    }
}

pub(crate) trait ConnStream: AsyncRead + AsyncWrite + Unpin {
    fn try_read_fast(&mut self, buf: &mut [u8]) -> std::io::Result<usize>;
    fn try_write_fast(&mut self, buf: &[u8]) -> std::io::Result<usize>;
    fn is_tls(&self) -> bool {
        false
    }
}

impl ConnStream for TcpStream {
    #[inline]
    fn try_read_fast(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.try_read(buf)
    }

    #[inline]
    fn try_write_fast(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.try_write(buf)
    }
}

impl ConnStream for TlsStream<TcpStream> {
    #[inline]
    fn try_read_fast(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))
    }

    #[inline]
    fn try_write_fast(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))
    }

    #[inline]
    fn is_tls(&self) -> bool {
        true
    }
}

async fn send_simple_error<S: ConnStream>(stream: &mut S, status: &str) {
    let msg = format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        let _ = stream.write_all(msg.as_bytes()).await;
        if stream.is_tls() {
            let _ = stream.flush().await;
        }
    })
    .await;
}

async fn write_all_with_timeout<S: ConnStream>(
    stream: &mut S,
    mut buf: &[u8],
    timeout: Duration,
    sleep: &mut std::pin::Pin<&mut tokio::time::Sleep>,
    sleep_deadline_ms: &mut u64,
) -> bool {
    while !buf.is_empty() {
        match stream.try_write_fast(buf) {
            Ok(0) => return false,
            Ok(n) => buf = &buf[n..],
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if timeout.is_zero() {
                    match stream.write(buf).await {
                        Ok(0) | Err(_) => return false,
                        Ok(n) => buf = &buf[n..],
                    }
                    continue;
                }
                *sleep_deadline_ms = 0;
                sleep.as_mut().reset(tokio::time::Instant::now() + timeout);
                tokio::select! {
                    biased;
                    res = stream.write(buf) => match res {
                        Ok(0) | Err(_) => return false,
                        Ok(n) => buf = &buf[n..],
                    },
                    () = &mut *sleep => return false,
                }
            }
            Err(_) => return false,
        }
    }
    if stream.is_tls() {
        if timeout.is_zero() {
            if stream.flush().await.is_err() {
                return false;
            }
        } else {
            *sleep_deadline_ms = 0;
            sleep.as_mut().reset(tokio::time::Instant::now() + timeout);
            tokio::select! {
                biased;
                res = stream.flush() => if res.is_err() { return false; },
                () = &mut *sleep => return false,
            }
        }
    }
    true
}

/// Per-connection zero-overhead lazy deadline guard.
///
/// Instead of registering and cancelling a Tokio timer-wheel `Sleep` on every keep-alive read,
/// each connection owns a single `Sleep` that is only re-armed if it actually expires while the
/// connection is still active. Activity timestamps come from a coarse per-worker `Rc<Cell<u64>>`
/// clock (zero syscalls on the hot path).
pub(crate) struct WorkerClock {
    now_ms: Rc<std::cell::Cell<u64>>,
}

impl WorkerClock {
    pub(crate) fn spawn() -> Self {
        let now_ms = Rc::new(std::cell::Cell::new(0u64));
        let tick_cell = Rc::clone(&now_ms);
        tokio::task::spawn_local(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(100));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                tick_cell.set(tick_cell.get().wrapping_add(100));
            }
        });
        Self { now_ms }
    }

    #[inline]
    pub(crate) fn clone_handle(&self) -> Self {
        Self {
            now_ms: Rc::clone(&self.now_ms),
        }
    }

    #[inline]
    fn now_ms(&self) -> u64 {
        self.now_ms.get()
    }
}

enum ReadOutcome {
    TimedOut,
    Error,
}

/// Read bytes from `stream` enforcing either a relative keep-alive idle timeout (via `WorkerClock`)
/// or an exact absolute per-request `tokio::time::Instant` deadline (`absolute_deadline`).
///
/// Using `tokio::time::Instant` for in-progress multi-fragment requests guarantees accurate short
/// `--read-timeout-ms` enforcement (e.g. 50 ms) without coarse 100 ms tick rounding, while keeping
/// single-packet keep-alive reads completely free of timer/clock syscalls.
#[inline]
#[allow(clippy::too_many_arguments)]
async fn read_with_lazy_timeout<S: ConnStream>(
    stream: &mut S,
    tmp: &mut [u8],
    timeout: Duration,
    absolute_deadline: Option<tokio::time::Instant>,
    clock: &WorkerClock,
    last_active_ms: &mut u64,
    sleep: &mut std::pin::Pin<&mut tokio::time::Sleep>,
    sleep_deadline_ms: &mut u64,
) -> Result<usize, ReadOutcome> {
    if let Some(deadline) = absolute_deadline {
        if tokio::time::Instant::now() >= deadline {
            return Err(ReadOutcome::TimedOut);
        }
        if let Ok(n) = stream.try_read_fast(tmp) {
            *last_active_ms = clock.now_ms();
            return Ok(n);
        }
        sleep.as_mut().reset(deadline);
        *sleep_deadline_ms = 0;
        return tokio::select! {
            biased;
            res = stream.read(tmp) => {
                let n = res.map_err(|_| ReadOutcome::Error)?;
                *last_active_ms = clock.now_ms();
                Ok(n)
            }
            () = &mut *sleep => Err(ReadOutcome::TimedOut),
        };
    }

    if let Ok(n) = stream.try_read_fast(tmp) {
        *last_active_ms = clock.now_ms();
        return Ok(n);
    }
    if timeout.is_zero() {
        let n = stream.read(tmp).await.map_err(|_| ReadOutcome::Error)?;
        *last_active_ms = clock.now_ms();
        return Ok(n);
    }

    let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
    let desired_deadline = last_active_ms.wrapping_add(timeout_ms);
    if *sleep_deadline_ms == 0
        || (sleep_deadline_ms.wrapping_sub(desired_deadline) < (1u64 << 63)
            && *sleep_deadline_ms != desired_deadline)
    {
        let now = clock.now_ms();
        if now.wrapping_sub(desired_deadline) < (1u64 << 63) {
            return Err(ReadOutcome::TimedOut);
        }
        let rem_ms = desired_deadline.wrapping_sub(now).max(50);
        sleep
            .as_mut()
            .reset(tokio::time::Instant::now() + Duration::from_millis(rem_ms));
        *sleep_deadline_ms = now.wrapping_add(rem_ms);
    }

    loop {
        tokio::select! {
            biased;
            res = stream.read(tmp) => {
                let n = res.map_err(|_| ReadOutcome::Error)?;
                *last_active_ms = clock.now_ms();
                return Ok(n);
            }
            () = &mut *sleep => {
                let now = clock.now_ms();
                let target_deadline = last_active_ms.wrapping_add(timeout_ms);
                if now.wrapping_sub(target_deadline) < (1u64 << 63) {
                    return Err(ReadOutcome::TimedOut);
                }
                let rem_ms = target_deadline.wrapping_sub(now).max(50);
                sleep
                    .as_mut()
                    .reset(tokio::time::Instant::now() + Duration::from_millis(rem_ms));
                *sleep_deadline_ms = now.wrapping_add(rem_ms);
            }
        }
    }
}

pub(crate) async fn handle_conn(
    stream: TcpStream,
    router: Rc<WorkerRouter>,
    timeouts: HttpTimeouts,
    clock: WorkerClock,
    state: Arc<RuntimeState>,
    access_log: Option<AccessLogger>,
) {
    let _ = stream.set_nodelay(true);
    handle_conn_io(stream, router, timeouts, clock, state, access_log).await;
}

pub(crate) async fn handle_conn_tls(
    mut stream: TlsStream<TcpStream>,
    router: Rc<WorkerRouter>,
    timeouts: HttpTimeouts,
    clock: WorkerClock,
    state: Arc<RuntimeState>,
    access_log: Option<AccessLogger>,
) {
    handle_conn_io(&mut stream, router, timeouts, clock, state, access_log).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), stream.shutdown()).await;
}

impl<S: ConnStream> ConnStream for &mut S {
    #[inline]
    fn try_read_fast(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        (**self).try_read_fast(buf)
    }

    #[inline]
    fn try_write_fast(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        (**self).try_write_fast(buf)
    }

    #[inline]
    fn is_tls(&self) -> bool {
        (**self).is_tls()
    }
}

async fn handle_conn_io<S: ConnStream>(
    mut stream: S,
    router: Rc<WorkerRouter>,
    timeouts: HttpTimeouts,
    clock: WorkerClock,
    state: Arc<RuntimeState>,
    access_log: Option<AccessLogger>,
) {
    let mut read_buf = Vec::<u8>::with_capacity(8192);
    let mut write_buf = Vec::<u8>::with_capacity(8192);
    let mut hdr_ranges: Vec<(std::ops::Range<usize>, std::ops::Range<usize>)> =
        Vec::with_capacity(32);
    let mut tmp = [0u8; 8192];
    let mut last_active_ms = clock.now_ms();
    let initial_wait = if !timeouts.idle.is_zero() {
        timeouts.idle
    } else if !timeouts.read.is_zero() {
        timeouts.read
    } else {
        Duration::from_secs(3600)
    };
    let mut sleep_deadline_ms =
        last_active_ms.wrapping_add(u64::try_from(initial_wait.as_millis()).unwrap_or(u64::MAX));
    let timer = tokio::time::sleep(initial_wait);
    tokio::pin!(timer);
    let observe = state.tracks_metrics() || access_log.is_some();

    loop {
        if state.is_draining() && read_buf.is_empty() {
            return;
        }
        let mut req_deadline: Option<tokio::time::Instant> = None;
        let (header_len, method_code, path_range, content_len, is_chunked, keep_alive) = loop {
            if !read_buf.is_empty() {
                let mut headers = [httparse::EMPTY_HEADER; 64];
                let mut req = httparse::Request::new(&mut headers);
                match req.parse(&read_buf) {
                    Ok(httparse::Status::Complete(hlen)) => {
                        if hlen > MAX_REQ_HEADER_BYTES {
                            send_simple_error(&mut stream, "431 Request Header Fields Too Large")
                                .await;
                            return;
                        }
                        let method_code = match req.method.unwrap_or("") {
                            "GET" => 0u32,
                            "HEAD" => 1,
                            "POST" => 2,
                            "PUT" => 3,
                            "DELETE" => 4,
                            "PATCH" => 5,
                            "OPTIONS" => 6,
                            _ => {
                                send_simple_error(&mut stream, "501 Not Implemented").await;
                                return;
                            }
                        };
                        let base_ptr = read_buf.as_ptr() as usize;
                        let path_str = req.path.unwrap_or("/");
                        let p_start = path_str.as_ptr() as usize - base_ptr;
                        let path_range = p_start..p_start + path_str.len();

                        let mut clen: Option<usize> = None;
                        let mut clen_conflict = false;
                        let mut chunked = false;
                        let mut ka = req.version.unwrap_or(1) == 1;
                        hdr_ranges.clear();

                        for h in req.headers.iter() {
                            if h.name.is_empty() {
                                break;
                            }
                            let nb = h.name.as_bytes();
                            // Fast first-byte filter: only inspect headers starting with C/c or T/t
                            // for Connection, Content-Length, and Transfer-Encoding.
                            match nb[0] {
                                b'c' | b'C' => {
                                    if h.name.eq_ignore_ascii_case("content-length") {
                                        if let Ok(s) = std::str::from_utf8(h.value)
                                            && let Ok(v) = s.trim().parse::<usize>()
                                        {
                                            if let Some(prev) = clen
                                                && prev != v
                                            {
                                                clen_conflict = true;
                                            }
                                            clen = Some(v);
                                        } else {
                                            clen_conflict = true;
                                        }
                                    } else if h.name.eq_ignore_ascii_case("connection")
                                        && let Ok(s) = std::str::from_utf8(h.value)
                                    {
                                        if s.eq_ignore_ascii_case("close") {
                                            ka = false;
                                        } else if s.eq_ignore_ascii_case("keep-alive") {
                                            ka = true;
                                        }
                                    }
                                }
                                b't' | b'T' => {
                                    if h.name.eq_ignore_ascii_case("transfer-encoding")
                                        && let Ok(s) = std::str::from_utf8(h.value)
                                        && s.to_ascii_lowercase().contains("chunked")
                                    {
                                        chunked = true;
                                    }
                                }
                                _ => {}
                            }
                            let k_start = h.name.as_ptr() as usize - base_ptr;
                            let v_start = h.value.as_ptr() as usize - base_ptr;
                            hdr_ranges.push((
                                k_start..k_start + h.name.len(),
                                v_start..v_start + h.value.len(),
                            ));
                        }

                        if clen_conflict {
                            send_simple_error(&mut stream, "400 Bad Request").await;
                            return;
                        }

                        break (
                            hlen,
                            method_code,
                            path_range,
                            clen.unwrap_or(0),
                            chunked,
                            ka,
                        );
                    }
                    Ok(httparse::Status::Partial) => {
                        if read_buf.len() >= MAX_REQ_HEADER_BYTES {
                            send_simple_error(&mut stream, "431 Request Header Fields Too Large")
                                .await;
                            return;
                        }
                    }
                    Err(httparse::Error::TooManyHeaders) => {
                        send_simple_error(&mut stream, "431 Request Header Fields Too Large").await;
                        return;
                    }
                    Err(_) => {
                        send_simple_error(&mut stream, "400 Bad Request").await;
                        return;
                    }
                }
            }

            let wait_timeout = if read_buf.is_empty() {
                timeouts.idle
            } else {
                if req_deadline.is_none() && !timeouts.read.is_zero() {
                    req_deadline = Some(tokio::time::Instant::now() + timeouts.read);
                }
                timeouts.read
            };
            match read_with_lazy_timeout(
                &mut stream,
                &mut tmp,
                wait_timeout,
                req_deadline,
                &clock,
                &mut last_active_ms,
                &mut timer,
                &mut sleep_deadline_ms,
            )
            .await
            {
                Ok(0) => return,
                Ok(n) => read_buf.extend_from_slice(&tmp[..n]),
                Err(ReadOutcome::TimedOut) => {
                    if !read_buf.is_empty() {
                        send_simple_error(&mut stream, "408 Request Timeout").await;
                    }
                    return;
                }
                Err(ReadOutcome::Error) => return,
            }
        };

        // Count the request as in-flight as soon as headers are parsed so SIGTERM drain waits
        // for in-progress request body uploads instead of dropping them mid-transfer.
        let _in_flight = state.track_in_flight();

        let (total_len, decoded_chunked) = if is_chunked {
            let mut decoder = ChunkedDecoder::new(timeouts.max_body_bytes);
            loop {
                match decoder.advance(&read_buf[header_len..]) {
                    ChunkedStep::Complete { consumed } => {
                        break (header_len + consumed, Some(decoder.body));
                    }
                    ChunkedStep::TooLarge => {
                        send_simple_error(&mut stream, "413 Payload Too Large").await;
                        return;
                    }
                    ChunkedStep::Invalid => {
                        send_simple_error(&mut stream, "400 Bad Request").await;
                        return;
                    }
                    ChunkedStep::Incomplete => {
                        if req_deadline.is_none() && !timeouts.read.is_zero() {
                            req_deadline = Some(tokio::time::Instant::now() + timeouts.read);
                        }
                        match read_with_lazy_timeout(
                            &mut stream,
                            &mut tmp,
                            timeouts.read,
                            req_deadline,
                            &clock,
                            &mut last_active_ms,
                            &mut timer,
                            &mut sleep_deadline_ms,
                        )
                        .await
                        {
                            Ok(0) => return,
                            Ok(n) => {
                                if read_buf.len() - header_len + n
                                    > timeouts.max_body_bytes.saturating_mul(2).max(16 * 1024)
                                {
                                    send_simple_error(&mut stream, "413 Payload Too Large").await;
                                    return;
                                }
                                read_buf.extend_from_slice(&tmp[..n]);
                            }
                            Err(ReadOutcome::TimedOut) => {
                                send_simple_error(&mut stream, "408 Request Timeout").await;
                                return;
                            }
                            Err(ReadOutcome::Error) => return,
                        }
                    }
                }
            }
        } else {
            if content_len > timeouts.max_body_bytes {
                send_simple_error(&mut stream, "413 Payload Too Large").await;
                return;
            }
            let total_len = header_len + content_len;
            while read_buf.len() < total_len {
                if req_deadline.is_none() && !timeouts.read.is_zero() {
                    req_deadline = Some(tokio::time::Instant::now() + timeouts.read);
                }
                match read_with_lazy_timeout(
                    &mut stream,
                    &mut tmp,
                    timeouts.read,
                    req_deadline,
                    &clock,
                    &mut last_active_ms,
                    &mut timer,
                    &mut sleep_deadline_ms,
                )
                .await
                {
                    Ok(0) => return,
                    Ok(n) => read_buf.extend_from_slice(&tmp[..n]),
                    Err(ReadOutcome::TimedOut) => {
                        send_simple_error(&mut stream, "408 Request Timeout").await;
                        return;
                    }
                    Err(ReadOutcome::Error) => return,
                }
            }
            (total_len, None)
        };

        let req_start = observe.then(Instant::now);
        let method_bytes: &[u8] = match method_code {
            0 => b"GET",
            1 => b"HEAD",
            2 => b"POST",
            3 => b"PUT",
            4 => b"DELETE",
            5 => b"PATCH",
            6 => b"OPTIONS",
            _ => b"UNKNOWN",
        };
        let target = &read_buf[path_range.clone()];
        let protocol = if stream.is_tls() {
            RequestProtocol::Https1
        } else {
            RequestProtocol::Http1
        };
        let record_and_log = |status: u16, tenant: Option<&str>| {
            if observe {
                let elapsed = req_start.map(|s| s.elapsed());
                state.record_completed_protocol(status, elapsed, protocol);
                if let Some(logger) = access_log.as_ref() {
                    let tp = extract_traceparent(&read_buf[..header_len]);
                    logger.try_log(format_json_access_log(
                        method_bytes,
                        target,
                        status,
                        elapsed.unwrap_or_default(),
                        tp,
                        tenant,
                    ));
                }
            }
        };

        let (slot_pool, slot_assets, tenant_label): (
            &Rc<RefCell<WorkerPool>>,
            &Arc<AssetStore>,
            Option<String>,
        ) = match router.as_ref() {
            WorkerRouter::Single { pool, assets } => (pool, assets, None),
            WorkerRouter::Multi { tenants, default } => {
                let host = match extract_host(&read_buf[..header_len]) {
                    Ok(h) => h,
                    Err(_) => {
                        send_simple_error(&mut stream, "400 Bad Request").await;
                        record_and_log(400, None);
                        return;
                    }
                };
                if let Some(slot) = tenants
                    .get(&host)
                    .or_else(|| host.strip_suffix('.').and_then(|h| tenants.get(h)))
                {
                    (&slot.pool, &slot.assets, Some(host))
                } else if let Some(slot) = default.as_ref() {
                    (&slot.pool, &slot.assets, Some(host))
                } else {
                    send_simple_error(&mut stream, "404 Not Found").await;
                    record_and_log(404, Some(host.as_str()));
                    return;
                }
            }
        };

        let mut response_status: u16 = 200;
        let served_static = if (method_code == 0 || method_code == 1) && !slot_assets.is_empty() {
            if let Ok(path_str) = std::str::from_utf8(target)
                && let Some(asset) = slot_assets.get(path_str)
            {
                let header_iter = hdr_ranges
                    .iter()
                    .map(|(kr, vr)| (&read_buf[kr.clone()], &read_buf[vr.clone()]));
                let slice = asset.select_response(method_code == 1, header_iter);
                if observe && slice.len() >= 12 {
                    response_status = std::str::from_utf8(&slice[9..12])
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(200);
                }
                let ok = if stream.is_tls()
                    && let Some(port) = timeouts.alt_svc_port
                    && let Some(sep) = slice.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    // Stream the static header block + injected Alt-Svc + shared RAM body slice
                    // without copying the file body into the per-connection `write_buf`.
                    let alt = format!("\r\nalt-svc: h3=\":{port}\"; ma=86400\r\n\r\n");
                    write_all_with_timeout(
                        &mut stream,
                        &slice[..sep],
                        timeouts.read,
                        &mut timer,
                        &mut sleep_deadline_ms,
                    )
                    .await
                        && write_all_with_timeout(
                            &mut stream,
                            alt.as_bytes(),
                            timeouts.read,
                            &mut timer,
                            &mut sleep_deadline_ms,
                        )
                        .await
                        && write_all_with_timeout(
                            &mut stream,
                            &slice[sep + 4..],
                            timeouts.read,
                            &mut timer,
                            &mut sleep_deadline_ms,
                        )
                        .await
                } else {
                    write_all_with_timeout(
                        &mut stream,
                        slice,
                        timeouts.read,
                        &mut timer,
                        &mut sleep_deadline_ms,
                    )
                    .await
                };
                if !ok {
                    return;
                }
                true
            } else {
                false
            }
        } else {
            false
        };

        if !served_static {
            let mut hdr_slices: [(&str, &[u8]); 64] = [("", &[]); 64];
            let mut hdr_count = 0usize;
            for (kr, vr) in &hdr_ranges {
                if hdr_count >= 64 {
                    break;
                }
                if let Ok(k) = std::str::from_utf8(&read_buf[kr.clone()]) {
                    hdr_slices[hdr_count] = (k, &read_buf[vr.clone()]);
                    hdr_count += 1;
                }
            }
            let body: &[u8] = match &decoded_chunked {
                Some(buf) => buf.as_slice(),
                None => &read_buf[header_len..total_len],
            };
            let dispatch_res = {
                let mut p = slot_pool.borrow_mut();
                p.dispatch(
                    method_code,
                    target,
                    &hdr_slices[..hdr_count],
                    body,
                    stream.is_tls(),
                    &mut write_buf,
                )
            };
            match dispatch_res {
                Ok(status) => {
                    response_status = status;
                    if timeouts.compress
                        && let Some(enc) = compress::maybe_compress_http1_buffer(
                            method_bytes,
                            &read_buf[..header_len],
                            &mut write_buf,
                        )
                    {
                        state.record_compressed(enc);
                    }
                    if stream.is_tls()
                        && let Some(port) = timeouts.alt_svc_port
                    {
                        inject_http1_alt_svc(&mut write_buf, port);
                    }
                    if !write_all_with_timeout(
                        &mut stream,
                        &write_buf,
                        timeouts.read,
                        &mut timer,
                        &mut sleep_deadline_ms,
                    )
                    .await
                    {
                        return;
                    }
                }
                Err(DispatchError::UriTooLong) => {
                    send_simple_error(&mut stream, "414 URI Too Long").await;
                    record_and_log(414, tenant_label.as_deref());
                    return;
                }
                Err(DispatchError::HeadersTooLarge) => {
                    send_simple_error(&mut stream, "431 Request Header Fields Too Large").await;
                    record_and_log(431, tenant_label.as_deref());
                    return;
                }
                Err(DispatchError::PayloadTooLarge) => {
                    send_simple_error(&mut stream, "413 Payload Too Large").await;
                    record_and_log(413, tenant_label.as_deref());
                    return;
                }
                Err(DispatchError::Timeout) => {
                    send_simple_error(&mut stream, "504 Gateway Timeout").await;
                    record_and_log(504, tenant_label.as_deref());
                    return;
                }
                Err(DispatchError::Trap) => {
                    send_simple_error(&mut stream, "500 Internal Server Error").await;
                    record_and_log(500, tenant_label.as_deref());
                    return;
                }
            }
        }

        record_and_log(response_status, tenant_label.as_deref());

        read_buf.drain(..total_len);
        if !keep_alive || state.is_draining() {
            return;
        }
        // Release oversized per-connection read buffers after large uploads so
        // idle keep-alive connections don't retain multi-MiB heap allocations.
        const READ_BUF_SHRINK_THRESHOLD: usize = 64 * 1024;
        const READ_BUF_RETAIN_CAP: usize = 8 * 1024;
        if read_buf.capacity() > READ_BUF_SHRINK_THRESHOLD && read_buf.len() <= READ_BUF_RETAIN_CAP
        {
            read_buf.shrink_to(READ_BUF_RETAIN_CAP);
        }
    }
}

#[cold]
#[inline(never)]
fn inject_http1_alt_svc(buf: &mut Vec<u8>, port: u16) {
    if let Some(sep) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
        let hdr = format!("\r\nalt-svc: h3=\":{port}\"; ma=86400");
        buf.splice(sep..sep, hdr.bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn complete(buf: &[u8], max_body: usize) -> (usize, Vec<u8>) {
        match parse_chunked(buf, max_body) {
            ChunkedParse::Complete { consumed, body } => (consumed, body),
            other => panic!("expected complete chunked body, got {other:?}"),
        }
    }

    #[test]
    fn chunked_body_is_decoded_and_framing_is_consumed() {
        let wire = b"4\r\nWiki\r\n5;ext=1\r\npedia\r\n0\r\n\r\nGET / HTTP/1.1\r\n";
        let (consumed, body) = complete(wire, 1024);
        assert_eq!(body, b"Wikipedia");
        assert_eq!(&wire[consumed..], b"GET / HTTP/1.1\r\n");
    }

    #[test]
    fn chunked_decoder_advances_incrementally_one_byte_at_a_time() {
        let wire = b"4\r\nWiki\r\n5;ext=1\r\npedia\r\n0\r\nX-Tr: 1\r\n\r\nNEXT";
        let mut dec = ChunkedDecoder::new(1024);
        let mut buf = Vec::new();
        let mut finished_at = None;
        for (i, &b) in wire.iter().enumerate() {
            buf.push(b);
            match dec.advance(&buf) {
                ChunkedStep::Complete { consumed } => {
                    finished_at = Some((i, consumed));
                    break;
                }
                ChunkedStep::Incomplete => {}
                other => panic!("unexpected step at byte {i}: {other:?}"),
            }
        }
        let (_, consumed) = finished_at.expect("decoder should finish");
        assert_eq!(dec.body, b"Wikipedia");
        assert_eq!(&wire[consumed..], b"NEXT");
    }

    #[test]
    fn chunked_trailers_are_consumed() {
        let wire = b"5\r\nhello\r\n0\r\nX-Checksum: abc\r\n\r\n";
        let (consumed, body) = complete(wire, 1024);
        assert_eq!(body, b"hello");
        assert_eq!(consumed, wire.len());
    }

    #[test]
    fn chunked_body_limit_counts_decoded_bytes() {
        assert!(matches!(
            parse_chunked(b"4\r\nWiki\r\n4\r\npedia\r\n0\r\n\r\n", 7),
            ChunkedParse::TooLarge
        ));
        let (_, body) = complete(b"4\r\nWiki\r\n4\r\npedi\r\n0\r\n\r\n", 8);
        assert_eq!(body, b"Wikipedi");
    }

    #[test]
    fn chunked_rejects_bad_framing_and_awaits_incomplete() {
        assert!(matches!(
            parse_chunked(b"4\r\nWikiXX", 1024),
            ChunkedParse::Invalid
        ));
        assert!(matches!(
            parse_chunked(b"4\r\nWi", 1024),
            ChunkedParse::Incomplete
        ));
    }
}
