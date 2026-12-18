//! Zero-host-call Mailbox v2 Wasm core module entrypoint for `laravel-wasi-server`.
//!
//! Layout (all little-endian u32 at `laravel_mailbox_ptr()`):
//!   0:  version (= 2)
//!   4:  method (0=GET, 1=HEAD, 2=POST, 3=PUT, 4=DELETE, 5=PATCH, 6=OPTIONS)
//!   8:  target_len
//!   12: target_cap (= 4096)
//!   16: req_headers_len
//!   20: req_headers_cap (= 16384)
//!   24: req_body_len
//!   28: req_body_cap (= 65536)
//!   32: resp_status
//!   36: resp_headers_ptr
//!   40: resp_headers_len
//!   44: resp_body_ptr
//!   48: resp_body_len
//!   64..: target[4096], req_headers[16384], req_body[65536]

use std::cell::RefCell;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::OnceLock;
use std::task::{Context, Poll, Waker};

use axum::Router;
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Uri};
use http_body::Body as _;
use http_body_util::BodyExt as _;
use tokio::runtime::Runtime;
use tower::ServiceExt as _;

const TARGET_CAP: usize = 4096;
const REQ_HEADERS_CAP: usize = 16384;
const REQ_BODY_CAP: usize = 65536;
const FLAG_STREAM_REQ_BODY: u32 = 1;
const FLAG_TLS_SCHEME: u32 = 1 << 1;
const REQ_METHOD_MASK: u32 = 0x7FFF_FFFF;
const REQ_FLAG_TLS: u32 = 1 << 31;

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "laravel:body")]
unsafe extern "C" {
    fn read_req_body(offset: u32, dst_ptr: u32, max_len: u32) -> i32;
}

/// On-demand streaming body pulling >64 KiB request payloads in chunks from `laravel-wasi-server`.
struct HostStreamBody {
    offset: usize,
    total: usize,
}

impl http_body::Body for HostStreamBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        if self.offset >= self.total {
            return Poll::Ready(None);
        }
        let remaining = self.total - self.offset;
        let to_read = remaining.min(REQ_BODY_CAP);
        let mut buf = vec![0u8; to_read];
        #[cfg(target_arch = "wasm32")]
        let n = unsafe { read_req_body(self.offset as u32, buf.as_mut_ptr() as u32, to_read as u32) };
        #[cfg(not(target_arch = "wasm32"))]
        let n: i32 = 0;
        if n < 0 {
            return Poll::Ready(Some(Err(std::io::Error::other("host read_req_body failed"))));
        }
        if n == 0 {
            self.offset = self.total;
            return Poll::Ready(None);
        }
        let n = (n as usize).min(to_read);
        buf.truncate(n);
        self.offset += n;
        Poll::Ready(Some(Ok(http_body::Frame::data(Bytes::from(buf)))))
    }

    fn is_end_stream(&self) -> bool {
        self.offset >= self.total
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact((self.total.saturating_sub(self.offset)) as u64)
    }
}

#[repr(C, align(8))]
struct Mailbox {
    version: u32,
    method: u32,
    target_len: u32,
    target_cap: u32,
    req_headers_len: u32,
    req_headers_cap: u32,
    req_body_len: u32,
    req_body_cap: u32,
    resp_status: u32,
    resp_headers_ptr: u32,
    resp_headers_len: u32,
    resp_body_ptr: u32,
    resp_body_len: u32,
    flags: u32,
    _pad: [u32; 2],
    target: [u8; TARGET_CAP],
    req_headers: [u8; REQ_HEADERS_CAP],
    req_body: [u8; REQ_BODY_CAP],
}

static mut MAILBOX: Mailbox = Mailbox {
    version: 2,
    method: 0,
    target_len: 0,
    target_cap: TARGET_CAP as u32,
    req_headers_len: 0,
    req_headers_cap: REQ_HEADERS_CAP as u32,
    req_body_len: 0,
    req_body_cap: REQ_BODY_CAP as u32,
    resp_status: 200,
    resp_headers_ptr: 0,
    resp_headers_len: 0,
    resp_body_ptr: 0,
    resp_body_len: 0,
    flags: FLAG_STREAM_REQ_BODY | FLAG_TLS_SCHEME,
    _pad: [0; 2],
    target: [0; TARGET_CAP],
    req_headers: [0; REQ_HEADERS_CAP],
    req_body: [0; REQ_BODY_CAP],
};

struct RespBuffers {
    headers: Vec<u8>,
    body: Bytes,
    body_vec: Vec<u8>,
}

thread_local! {
    static RESP: RefCell<RespBuffers> = RefCell::new(RespBuffers {
        headers: Vec::with_capacity(512),
        body: Bytes::new(),
        body_vec: Vec::new(),
    });
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
static ROUTER: OnceLock<Result<Router, String>> = OnceLock::new();

fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("current-thread tokio runtime")
    })
}

fn router() -> Result<&'static Router, &'static str> {
    ROUTER
        .get_or_init(|| {
            runtime()
                .block_on(laravel::__wasi::router(topcoat_bench::configure()))
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(String::as_str)
}

#[unsafe(no_mangle)]
pub extern "C" fn laravel_mailbox_ptr() -> u32 {
    // Warm up router + runtime once during instance initialization if desired.
    let _ = router();
    core::ptr::addr_of!(MAILBOX) as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn laravel_mailbox_handle() -> u32 {
    // SAFETY: Wasm core module is single-threaded; host does not touch MAILBOX during call.
    let mb = unsafe { &mut *core::ptr::addr_of_mut!(MAILBOX) };

    let Ok(router) = router() else {
        mb.resp_status = 500;
        mb.resp_headers_ptr = 0;
        mb.resp_headers_len = 0;
        mb.resp_body_ptr = 0;
        mb.resp_body_len = 0;
        return 1;
    };

    let is_tls = (mb.method & REQ_FLAG_TLS) != 0;
    let method = match mb.method & REQ_METHOD_MASK {
        0 => Method::GET,
        1 => Method::HEAD,
        2 => Method::POST,
        3 => Method::PUT,
        4 => Method::DELETE,
        5 => Method::PATCH,
        6 => Method::OPTIONS,
        _ => Method::GET,
    };
    let is_head = method == Method::HEAD;

    let req_headers_len = (mb.req_headers_len as usize).min(REQ_HEADERS_CAP);
    let mut headers = HeaderMap::with_capacity(8);
    if req_headers_len > 0 {
        let mut iter = mb.req_headers[..req_headers_len].split(|&b| b == 0);
        while let (Some(k), Some(v)) = (iter.next(), iter.next()) {
            if k.is_empty() {
                break;
            }
            if let (Ok(name), Ok(val)) = (HeaderName::from_bytes(k), HeaderValue::from_bytes(v)) {
                headers.append(name, val);
            }
        }
    }

    let target_len = (mb.target_len as usize).min(TARGET_CAP);
    let target_bytes = &mb.target[..target_len];
    let parsed_uri = match Uri::try_from(target_bytes) {
        Ok(u) => u,
        Err(_) => {
            mb.resp_status = 400;
            mb.resp_headers_ptr = 0;
            mb.resp_headers_len = 0;
            mb.resp_body_ptr = 0;
            mb.resp_body_len = 0;
            return 0;
        }
    };
    let uri = if is_tls && target_bytes != b"*" {
        let mut parts = parsed_uri.clone().into_parts();
        if parts.authority.is_none()
            && let Some(host) = headers
                .get(http::header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|h| !h.is_empty())
            && let Ok(auth) = http::uri::Authority::try_from(host)
        {
            parts.authority = Some(auth);
        }
        if parts.authority.is_some() {
            parts.scheme = Some(http::uri::Scheme::HTTPS);
            Uri::from_parts(parts).unwrap_or(parsed_uri)
        } else {
            parsed_uri
        }
    } else {
        parsed_uri
    };

    let req_body_len = mb.req_body_len as usize;
    let body = if req_body_len == 0 {
        axum::body::Body::empty()
    } else if req_body_len <= REQ_BODY_CAP {
        axum::body::Body::from(Bytes::copy_from_slice(&mb.req_body[..req_body_len]))
    } else {
        axum::body::Body::new(HostStreamBody {
            offset: 0,
            total: req_body_len,
        })
    };

    let mut req = Request::new(body);
    *req.method_mut() = method;
    *req.uri_mut() = uri;
    *req.headers_mut() = headers;

    // Fast path: poll the router future synchronously with Waker::noop() first to avoid
    // entering Tokio's block_on for synchronous handlers (Inertia, JSON, static).
    // Enter the runtime context so `tokio::time::timeout` (e.g. body-read deadlines)
    // has a timer driver when polled synchronously, then drop the guard before `block_on`.
    let mut fut = router.clone().oneshot(req);
    let mut cx = Context::from_waker(Waker::noop());
    let fast = {
        let _guard = runtime().enter();
        Pin::new(&mut fut).poll(&mut cx)
    };
    let response = match fast {
        Poll::Ready(Ok(resp)) => resp,
        Poll::Ready(Err(never)) => match never {},
        Poll::Pending => runtime()
            .block_on(async move { fut.await.unwrap_or_else(|never: Infallible| match never {}) }),
    };

    let (parts, mut body) = response.into_parts();
    mb.resp_status = parts.status.as_u16() as u32;

    RESP.with(|cell| {
        let mut bufs = cell.borrow_mut();
        bufs.headers.clear();
        let mut has_content_length = false;
        for (name, value) in &parts.headers {
            if name == http::header::CONTENT_LENGTH {
                if !is_head {
                    continue;
                }
                has_content_length = true;
            }
            bufs.headers.extend_from_slice(name.as_str().as_bytes());
            bufs.headers.extend_from_slice(b": ");
            bufs.headers.extend_from_slice(value.as_bytes());
            bufs.headers.extend_from_slice(b"\r\n");
        }
        if is_head
            && !has_content_length
            && let Some(exact) = body.size_hint().exact()
        {
            use std::fmt::Write as _;
            let mut line = String::new();
            let _ = write!(line, "content-length: {exact}\r\n");
            bufs.headers.extend_from_slice(line.as_bytes());
        }
        mb.resp_headers_ptr = bufs.headers.as_ptr() as u32;
        mb.resp_headers_len = bufs.headers.len() as u32;

        if is_head || body.is_end_stream() {
            mb.resp_body_ptr = 0;
            mb.resp_body_len = 0;
            return;
        }

        let mut cx = Context::from_waker(Waker::noop());
        match Pin::new(&mut body).poll_frame(&mut cx) {
            Poll::Ready(None) => {
                mb.resp_body_ptr = 0;
                mb.resp_body_len = 0;
                return;
            }
            Poll::Ready(Some(Ok(frame))) if body.is_end_stream() => {
                if let Ok(bytes) = frame.into_data() {
                    mb.resp_body_ptr = bytes.as_ptr() as u32;
                    mb.resp_body_len = bytes.len() as u32;
                    bufs.body = bytes;
                } else {
                    mb.resp_body_ptr = 0;
                    mb.resp_body_len = 0;
                }
                return;
            }
            Poll::Ready(Some(Ok(frame))) => {
                bufs.body_vec.clear();
                if let Ok(chunk) = frame.into_data() {
                    bufs.body_vec.extend_from_slice(&chunk);
                }
                let ok = runtime().block_on(async {
                    while let Some(res) = body.frame().await {
                        match res {
                            Ok(next) => {
                                if let Ok(chunk) = next.into_data() {
                                    bufs.body_vec.extend_from_slice(&chunk);
                                }
                            }
                            Err(_) => return false,
                        }
                    }
                    true
                });
                if ok {
                    mb.resp_body_ptr = bufs.body_vec.as_ptr() as u32;
                    mb.resp_body_len = bufs.body_vec.len() as u32;
                } else {
                    mb.resp_body_ptr = 0;
                    mb.resp_body_len = 0;
                }
                return;
            }
            Poll::Ready(Some(Err(_))) => {
                mb.resp_body_ptr = 0;
                mb.resp_body_len = 0;
                return;
            }
            Poll::Pending => {}
        }

        let collected = runtime().block_on(body.collect());
        if let Ok(collected) = collected {
            let bytes = collected.to_bytes();
            mb.resp_body_ptr = bytes.as_ptr() as u32;
            mb.resp_body_len = bytes.len() as u32;
            bufs.body = bytes;
        } else {
            mb.resp_body_ptr = 0;
            mb.resp_body_len = 0;
        }
    });

    0
}
