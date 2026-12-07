//! Ultra-low-overhead custom host for `laravel-wasi` inspired by `leptos_wasi/host`:
//! - Per-CPU `SO_REUSEPORT` threads, each running a `current_thread` Tokio runtime
//!   with its own dedicated Wasmtime `Store` + `Instance` (zero cross-thread locks!).
//! - Zero-host-call Mailbox v2 shared-memory ABI (`laravel_mailbox_ptr` / `laravel_mailbox_handle`).
//! - Pre-loaded in-memory static assets (`--assets-dir`) served straight from RAM with zero Wasm calls.
//! - AOT `.cwasm` deserialization (or compile-once & reuse across threads).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use wasmtime::error::Context as _;
use wasmtime::{
    Caller, Config, Engine, Instance, Linker, Memory, Module, OptLevel, Result, Store, TypedFunc,
    bail,
};

const OFF_METHOD: usize = 4;
const OFF_TARGET_LEN: usize = 8;
const OFF_TARGET_CAP: usize = 12;
const OFF_REQ_HEADERS_LEN: usize = 16;
const OFF_REQ_HEADERS_CAP: usize = 20;
const OFF_REQ_BODY_LEN: usize = 24;
const OFF_REQ_BODY_CAP: usize = 28;
const OFF_RESP_STATUS: usize = 32;
const OFF_RESP_HEADERS_PTR: usize = 36;
const OFF_RESP_HEADERS_LEN: usize = 40;
const OFF_RESP_BODY_PTR: usize = 44;
const OFF_RESP_BODY_LEN: usize = 48;
const OFF_DATA: usize = 64;

const MAX_REQ_HEADER_BYTES: usize = 16 * 1024;
const MAX_REQ_BODY_BYTES: usize = 64 * 1024;

struct StaticAsset {
    response: Bytes,
    head_len: usize,
}

fn load_assets(dir: &Path) -> Result<HashMap<String, StaticAsset>> {
    let mut map = HashMap::new();
    fn walk(base: &Path, dir: &Path, out: &mut HashMap<String, StaticAsset>) -> Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out)?;
            } else if path.is_file() {
                let rel = path.strip_prefix(base)?;
                let url = format!("/{}", rel.to_string_lossy().replace('\\', "/"));
                let body = std::fs::read(&path)?;
                let ct = match path.extension().and_then(|e| e.to_str()) {
                    Some("js" | "mjs") => "text/javascript; charset=utf-8",
                    Some("css") => "text/css; charset=utf-8",
                    Some("json") => "application/json; charset=utf-8",
                    Some("html") => "text/html; charset=utf-8",
                    Some("svg") => "image/svg+xml",
                    Some("wasm") => "application/wasm",
                    _ => "application/octet-stream",
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {ct}\r\ncache-control: public, max-age=31536000, immutable\r\ncontent-length: {}\r\n\r\n",
                    body.len()
                );
                let head_len = head.len();
                let mut raw = Vec::with_capacity(head_len + body.len());
                raw.extend_from_slice(head.as_bytes());
                raw.extend_from_slice(&body);
                out.insert(
                    url,
                    StaticAsset {
                        response: Bytes::from(raw),
                        head_len,
                    },
                );
            }
        }
        Ok(())
    }
    if dir.is_dir() {
        walk(dir, dir, &mut map)?;
    }
    Ok(map)
}

struct GuestState {
    envs: Vec<(String, String)>,
    started: Instant,
}

fn csprng_fill(buf: &mut [u8]) -> Result<()> {
    getrandom::fill(buf).map_err(|e| wasmtime::format_err!("OS CSPRNG error: {e}"))
}

fn csprng_u64() -> Result<u64> {
    getrandom::u64().map_err(|e| wasmtime::format_err!("OS CSPRNG error: {e}"))
}

fn get_mem(cx: &mut Caller<'_, GuestState>) -> Result<Memory> {
    cx.get_export("memory")
        .and_then(|e| e.into_memory())
        .context("guest missing exported memory")
}

fn cabi_realloc(cx: &mut Caller<'_, GuestState>, size: u32, align: u32) -> Result<u32> {
    let f = cx
        .get_export("cabi_realloc")
        .and_then(|e| e.into_func())
        .context("guest missing cabi_realloc")?
        .typed::<(u32, u32, u32, u32), u32>(&mut *cx)?;
    f.call(&mut *cx, (0, 0, align, size))
}

fn w32(cx: &mut Caller<'_, GuestState>, addr: u32, val: u32) -> Result<()> {
    let mem = get_mem(cx)?;
    let off = addr as usize;
    mem.data_mut(cx)[off..off + 4].copy_from_slice(&val.to_le_bytes());
    Ok(())
}

fn w64(cx: &mut Caller<'_, GuestState>, addr: u32, val: u64) -> Result<()> {
    let mem = get_mem(cx)?;
    let off = addr as usize;
    mem.data_mut(cx)[off..off + 8].copy_from_slice(&val.to_le_bytes());
    Ok(())
}

fn register_wasi_shims(linker: &mut Linker<GuestState>) -> Result<()> {
    // Environment variables (both 0.2.0 and 0.2.12).
    for iface in ["wasi:cli/environment@0.2.0", "wasi:cli/environment@0.2.12"] {
        linker.func_wrap(
            iface,
            "get-environment",
            |mut cx: Caller<'_, GuestState>, ret: u32| -> Result<()> {
                let envs = cx.data().envs.clone();
                if envs.is_empty() {
                    w32(&mut cx, ret, 4)?;
                    w32(&mut cx, ret + 4, 0)?;
                    return Ok(());
                }
                let list_size = (envs.len() * 16) as u32;
                let list_ptr = cabi_realloc(&mut cx, list_size, 4)?;
                for (i, (k, v)) in envs.iter().enumerate() {
                    let k_ptr = if k.is_empty() {
                        0
                    } else {
                        let p = cabi_realloc(&mut cx, k.len() as u32, 1)?;
                        let mem = get_mem(&mut cx)?;
                        mem.data_mut(&mut cx)[p as usize..p as usize + k.len()]
                            .copy_from_slice(k.as_bytes());
                        p
                    };
                    let v_ptr = if v.is_empty() {
                        0
                    } else {
                        let p = cabi_realloc(&mut cx, v.len() as u32, 1)?;
                        let mem = get_mem(&mut cx)?;
                        mem.data_mut(&mut cx)[p as usize..p as usize + v.len()]
                            .copy_from_slice(v.as_bytes());
                        p
                    };
                    let entry = list_ptr + (i as u32) * 16;
                    w32(&mut cx, entry, k_ptr)?;
                    w32(&mut cx, entry + 4, k.len() as u32)?;
                    w32(&mut cx, entry + 8, v_ptr)?;
                    w32(&mut cx, entry + 12, v.len() as u32)?;
                }
                w32(&mut cx, ret, list_ptr)?;
                w32(&mut cx, ret + 4, envs.len() as u32)?;
                Ok(())
            },
        )?;
    }

    // Randomness (OS CSPRNG via getrandom).
    for iface in [
        "wasi:random/insecure-seed@0.2.0",
        "wasi:random/insecure-seed@0.2.12",
    ] {
        linker.func_wrap(
            iface,
            "insecure-seed",
            |mut cx: Caller<'_, GuestState>, ret: u32| -> Result<()> {
                let a = csprng_u64()?;
                let b = csprng_u64()?;
                w64(&mut cx, ret, a)?;
                w64(&mut cx, ret + 8, b)
            },
        )?;
    }
    for iface in ["wasi:random/random@0.2.0", "wasi:random/random@0.2.12"] {
        linker.func_wrap(
            iface,
            "get-random-u64",
            |_: Caller<'_, GuestState>| -> Result<u64> { csprng_u64() },
        )?;
        linker.func_wrap(
            iface,
            "get-random-bytes",
            |mut cx: Caller<'_, GuestState>, len: u64, ret: u32| -> Result<()> {
                let len32 = u32::try_from(len).context("get-random-bytes length exceeds u32")?;
                let ptr = if len32 == 0 {
                    0
                } else {
                    let p = cabi_realloc(&mut cx, len32, 1)?;
                    let mut buf = vec![0u8; len32 as usize];
                    csprng_fill(&mut buf)?;
                    let mem = get_mem(&mut cx)?;
                    mem.data_mut(&mut cx)[p as usize..p as usize + buf.len()].copy_from_slice(&buf);
                    p
                };
                w32(&mut cx, ret, ptr)?;
                w32(&mut cx, ret + 4, len32)
            },
        )?;
    }
    linker.func_wrap(
        "wasi_snapshot_preview1",
        "random_get",
        |mut cx: Caller<'_, GuestState>, buf_ptr: u32, buf_len: u32| -> Result<u32> {
            let mut tmp = vec![0u8; buf_len as usize];
            csprng_fill(&mut tmp)?;
            let mem = get_mem(&mut cx)?;
            mem.data_mut(&mut cx)[buf_ptr as usize..buf_ptr as usize + tmp.len()]
                .copy_from_slice(&tmp);
            Ok(0)
        },
    )?;

    // Clocks.
    for iface in [
        "wasi:clocks/monotonic-clock@0.2.0",
        "wasi:clocks/monotonic-clock@0.2.12",
    ] {
        linker.func_wrap(iface, "now", |cx: Caller<'_, GuestState>| -> u64 {
            cx.data().started.elapsed().as_nanos() as u64
        })?;
    }
    for iface in [
        "wasi:clocks/wall-clock@0.2.0",
        "wasi:clocks/wall-clock@0.2.12",
    ] {
        linker.func_wrap(
            iface,
            "now",
            |mut cx: Caller<'_, GuestState>, ret: u32| -> Result<()> {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default();
                w64(&mut cx, ret, now.as_secs())?;
                w32(&mut cx, ret + 8, now.subsec_nanos())
            },
        )?;
    }

    // Preopens (empty list).
    for iface in [
        "wasi:filesystem/preopens@0.2.0",
        "wasi:filesystem/preopens@0.2.12",
    ] {
        linker.func_wrap(
            iface,
            "get-directories",
            |mut cx: Caller<'_, GuestState>, ret: u32| -> Result<()> {
                w32(&mut cx, ret, 4)?;
                w32(&mut cx, ret + 4, 0)
            },
        )?;
    }

    // Stderr/stdout stream stubs so tracing/panic writes don't trap.
    for iface in ["wasi:cli/stderr@0.2.0", "wasi:cli/stderr@0.2.12"] {
        linker.func_wrap(iface, "get-stderr", |_: Caller<'_, GuestState>| -> u32 {
            2
        })?;
    }
    for iface in ["wasi:cli/stdout@0.2.0", "wasi:cli/stdout@0.2.12"] {
        linker.func_wrap(iface, "get-stdout", |_: Caller<'_, GuestState>| -> u32 {
            1
        })?;
    }
    for (iface, func) in [
        ("wasi:cli/terminal-stdin@0.2.0", "get-terminal-stdin"),
        ("wasi:cli/terminal-stdin@0.2.12", "get-terminal-stdin"),
        ("wasi:cli/terminal-stdout@0.2.0", "get-terminal-stdout"),
        ("wasi:cli/terminal-stdout@0.2.12", "get-terminal-stdout"),
        ("wasi:cli/terminal-stderr@0.2.0", "get-terminal-stderr"),
        ("wasi:cli/terminal-stderr@0.2.12", "get-terminal-stderr"),
    ] {
        linker.func_wrap(
            iface,
            func,
            |mut cx: Caller<'_, GuestState>, ret: u32| -> Result<()> {
                // Option<terminal-*>::None => discriminant byte 0.
                let mem = get_mem(&mut cx)?;
                mem.data_mut(&mut cx)[ret as usize] = 0;
                Ok(())
            },
        )?;
    }
    for iface in ["wasi:io/streams@0.2.0", "wasi:io/streams@0.2.12"] {
        linker.func_wrap(
            iface,
            "[method]output-stream.check-write",
            |mut cx: Caller<'_, GuestState>, _this: u32, ret: u32| -> Result<()> {
                let mem = get_mem(&mut cx)?;
                mem.data_mut(&mut cx)[ret as usize] = 0;
                w64(&mut cx, ret + 8, 65536)
            },
        )?;
        linker.func_wrap(
            iface,
            "[method]output-stream.write",
            |mut cx: Caller<'_, GuestState>,
             _this: u32,
             _ptr: u32,
             _len: u32,
             ret: u32|
             -> Result<()> {
                let mem = get_mem(&mut cx)?;
                mem.data_mut(&mut cx)[ret as usize] = 0;
                Ok(())
            },
        )?;
        linker.func_wrap(
            iface,
            "[method]output-stream.blocking-flush",
            |mut cx: Caller<'_, GuestState>, _this: u32, ret: u32| -> Result<()> {
                let mem = get_mem(&mut cx)?;
                mem.data_mut(&mut cx)[ret as usize] = 0;
                Ok(())
            },
        )?;
        linker.func_wrap(
            iface,
            "[resource-drop]output-stream",
            |_: Caller<'_, GuestState>, _this: u32| {},
        )?;
    }

    Ok(())
}

struct WorkerGuest {
    store: Store<GuestState>,
    memory: Memory,
    handle: TypedFunc<(), u32>,
    base: usize,
    target_cap: usize,
    req_headers_cap: usize,
    req_body_cap: usize,
}

impl WorkerGuest {
    fn new(engine: &Engine, module: &Module, envs: &[(String, String)]) -> Result<Self> {
        let state = GuestState {
            envs: envs.to_vec(),
            started: Instant::now(),
        };
        let mut store = Store::new(engine, state);
        let mut linker: Linker<GuestState> = Linker::new(engine);
        register_wasi_shims(&mut linker)?;
        linker.define_unknown_imports_as_traps(module)?;
        let instance: Instance = linker.instantiate(&mut store, module)?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .context("guest missing exported memory")?;
        let ptr_fn = instance.get_typed_func::<(), u32>(&mut store, "laravel_mailbox_ptr")?;
        let handle = instance.get_typed_func::<(), u32>(&mut store, "laravel_mailbox_handle")?;
        let base = ptr_fn.call(&mut store, ())? as usize;

        let data = memory.data(&store);
        let read_u32 = |off: usize| -> usize {
            u32::from_le_bytes(data[base + off..base + off + 4].try_into().unwrap()) as usize
        };
        let target_cap = read_u32(OFF_TARGET_CAP);
        let req_headers_cap = read_u32(OFF_REQ_HEADERS_CAP);
        let req_body_cap = read_u32(OFF_REQ_BODY_CAP);

        Ok(Self {
            store,
            memory,
            handle,
            base,
            target_cap,
            req_headers_cap,
            req_body_cap,
        })
    }

    fn dispatch(
        &mut self,
        method: u32,
        target: &[u8],
        headers: &[(&str, &[u8])],
        body: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let base = self.base;
        let t_off = base + OFF_DATA;
        let h_off = t_off + self.target_cap;
        let b_off = h_off + self.req_headers_cap;

        let data = self.memory.data_mut(&mut self.store);
        let t_len = target.len().min(self.target_cap);
        data[t_off..t_off + t_len].copy_from_slice(&target[..t_len]);

        let mut h_pos = 0usize;
        for &(k, v) in headers {
            let need = k.len() + 1 + v.len() + 1;
            if h_pos + need > self.req_headers_cap {
                break;
            }
            for &b in k.as_bytes() {
                data[h_off + h_pos] = b.to_ascii_lowercase();
                h_pos += 1;
            }
            data[h_off + h_pos] = 0;
            h_pos += 1;
            data[h_off + h_pos..h_off + h_pos + v.len()].copy_from_slice(v);
            h_pos += v.len();
            data[h_off + h_pos] = 0;
            h_pos += 1;
        }

        let b_len = body.len().min(self.req_body_cap);
        if b_len > 0 {
            data[b_off..b_off + b_len].copy_from_slice(&body[..b_len]);
        }

        data[base + OFF_METHOD..base + OFF_METHOD + 4].copy_from_slice(&method.to_le_bytes());
        data[base + OFF_TARGET_LEN..base + OFF_TARGET_LEN + 4]
            .copy_from_slice(&(t_len as u32).to_le_bytes());
        data[base + OFF_REQ_HEADERS_LEN..base + OFF_REQ_HEADERS_LEN + 4]
            .copy_from_slice(&(h_pos as u32).to_le_bytes());
        data[base + OFF_REQ_BODY_LEN..base + OFF_REQ_BODY_LEN + 4]
            .copy_from_slice(&(b_len as u32).to_le_bytes());

        let _ = self.handle.call(&mut self.store, ())?;

        let data = self.memory.data(&self.store);
        let read_u32 = |off: usize| -> usize {
            u32::from_le_bytes(data[base + off..base + off + 4].try_into().unwrap()) as usize
        };
        let status = read_u32(OFF_RESP_STATUS);
        let rh_ptr = read_u32(OFF_RESP_HEADERS_PTR);
        let rh_len = read_u32(OFF_RESP_HEADERS_LEN);
        let rb_ptr = read_u32(OFF_RESP_BODY_PTR);
        let rb_len = read_u32(OFF_RESP_BODY_LEN);

        let resp_headers = if rh_len > 0 {
            &data[rh_ptr..rh_ptr + rh_len]
        } else {
            &[]
        };
        let resp_body = if rb_len > 0 {
            &data[rb_ptr..rb_ptr + rb_len]
        } else {
            &[]
        };
        format_http_response(method, status, resp_headers, resp_body, out);
        Ok(())
    }
}

fn format_http_response(
    method: u32,
    status: usize,
    resp_headers: &[u8],
    body: &[u8],
    out: &mut Vec<u8>,
) {
    out.clear();
    let reason = match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "OK",
    };
    use std::io::Write as _;
    let _ = write!(out, "HTTP/1.1 {status} {reason}\r\n");
    if !resp_headers.is_empty() {
        out.extend_from_slice(resp_headers);
    }
    if method == 1 {
        out.extend_from_slice(b"\r\n");
    } else {
        let _ = write!(out, "content-length: {}\r\n\r\n", body.len());
        if !body.is_empty() {
            out.extend_from_slice(body);
        }
    }
}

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

enum ChunkedParse {
    Complete { consumed: usize, body: Vec<u8> },
    Incomplete,
    TooLarge,
    Invalid,
}

fn parse_chunked(buf: &[u8], max_body: usize) -> ChunkedParse {
    let mut pos = 0usize;
    let mut out = Vec::new();
    loop {
        let Some(rel) = buf[pos..].windows(2).position(|w| w == b"\r\n") else {
            return ChunkedParse::Incomplete;
        };
        let size_line = &buf[pos..pos + rel];
        let size_hex = size_line.split(|&b| b == b';').next().unwrap_or(size_line);
        let Ok(size_str) = std::str::from_utf8(size_hex) else {
            return ChunkedParse::Invalid;
        };
        let Ok(chunk_len) = usize::from_str_radix(size_str.trim(), 16) else {
            return ChunkedParse::Invalid;
        };
        pos += rel + 2;
        if chunk_len == 0 {
            // Consume trailing headers up to the terminating empty line.
            if buf.len() < pos + 2 {
                return ChunkedParse::Incomplete;
            }
            if &buf[pos..pos + 2] == b"\r\n" {
                return ChunkedParse::Complete {
                    consumed: pos + 2,
                    body: out,
                };
            }
            let Some(end_rel) = buf[pos..].windows(4).position(|w| w == b"\r\n\r\n") else {
                return ChunkedParse::Incomplete;
            };
            return ChunkedParse::Complete {
                consumed: pos + end_rel + 4,
                body: out,
            };
        }
        if out.len().saturating_add(chunk_len) > max_body {
            return ChunkedParse::TooLarge;
        }
        if buf.len() < pos + chunk_len + 2 {
            return ChunkedParse::Incomplete;
        }
        if &buf[pos + chunk_len..pos + chunk_len + 2] != b"\r\n" {
            return ChunkedParse::Invalid;
        }
        out.extend_from_slice(&buf[pos..pos + chunk_len]);
        pos += chunk_len + 2;
    }
}

async fn send_simple_error(stream: &mut TcpStream, status: &str) {
    let resp = format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    let _ = stream.write_all(resp.as_bytes()).await;
}

async fn handle_conn(
    mut stream: TcpStream,
    guest: std::rc::Rc<std::cell::RefCell<WorkerGuest>>,
    assets: Arc<HashMap<String, StaticAsset>>,
) {
    let _ = stream.set_nodelay(true);
    let mut read_buf = Vec::with_capacity(8192);
    let mut write_buf = Vec::with_capacity(8192);
    let mut tmp = [0u8; 4096];

    loop {
        let (header_len, method_code, path_range, headers_vec, content_len, is_chunked, keep_alive) = loop {
            if !read_buf.is_empty() {
                let mut hdrs = [httparse::EMPTY_HEADER; 32];
                let mut req = httparse::Request::new(&mut hdrs);
                match req.parse(&read_buf) {
                    Ok(httparse::Status::Complete(hlen)) => {
                        if hlen > MAX_REQ_HEADER_BYTES {
                            send_simple_error(&mut stream, "431 Request Header Fields Too Large")
                                .await;
                            return;
                        }
                        let Some(method_code) = (match req.method {
                            Some("GET") => Some(0u32),
                            Some("HEAD") => Some(1),
                            Some("POST") => Some(2),
                            Some("PUT") => Some(3),
                            Some("DELETE") => Some(4),
                            Some("PATCH") => Some(5),
                            Some("OPTIONS") => Some(6),
                            _ => None,
                        }) else {
                            send_simple_error(&mut stream, "501 Not Implemented").await;
                            return;
                        };
                        let path = req.path.unwrap_or("/");
                        let p_start = path.as_ptr() as usize - read_buf.as_ptr() as usize;
                        let p_end = p_start + path.len();
                        let mut clen = 0usize;
                        let mut chunked = false;
                        let mut keep = req.version.unwrap_or(1) == 1;
                        let mut hlist = Vec::with_capacity(req.headers.len());
                        for h in req.headers.iter() {
                            if h.name.eq_ignore_ascii_case("content-length") {
                                let Ok(s) = std::str::from_utf8(h.value) else {
                                    send_simple_error(&mut stream, "400 Bad Request").await;
                                    return;
                                };
                                let Ok(parsed) = s.trim().parse::<usize>() else {
                                    send_simple_error(&mut stream, "400 Bad Request").await;
                                    return;
                                };
                                clen = parsed;
                            } else if h.name.eq_ignore_ascii_case("transfer-encoding") {
                                if let Ok(s) = std::str::from_utf8(h.value)
                                    && s.to_ascii_lowercase().contains("chunked")
                                {
                                    chunked = true;
                                }
                            } else if h.name.eq_ignore_ascii_case("connection") {
                                if h.value.eq_ignore_ascii_case(b"close") {
                                    keep = false;
                                } else if h.value.eq_ignore_ascii_case(b"keep-alive") {
                                    keep = true;
                                }
                            }
                            let k_start = h.name.as_ptr() as usize - read_buf.as_ptr() as usize;
                            let v_start = h.value.as_ptr() as usize - read_buf.as_ptr() as usize;
                            hlist.push((
                                k_start..k_start + h.name.len(),
                                v_start..v_start + h.value.len(),
                            ));
                        }
                        break (
                            hlen,
                            method_code,
                            p_start..p_end,
                            hlist,
                            clen,
                            chunked,
                            keep,
                        );
                    }
                    Ok(httparse::Status::Partial) => {
                        if read_buf.len() > MAX_REQ_HEADER_BYTES {
                            send_simple_error(&mut stream, "431 Request Header Fields Too Large")
                                .await;
                            return;
                        }
                    }
                    Err(_) => {
                        send_simple_error(&mut stream, "400 Bad Request").await;
                        return;
                    }
                }
            }
            match stream.read(&mut tmp).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if read_buf.len() + n > MAX_REQ_HEADER_BYTES + MAX_REQ_BODY_BYTES {
                        send_simple_error(&mut stream, "413 Payload Too Large").await;
                        return;
                    }
                    read_buf.extend_from_slice(&tmp[..n]);
                }
            }
        };

        let (total_len, decoded_chunked) = if is_chunked {
            loop {
                match parse_chunked(&read_buf[header_len..], MAX_REQ_BODY_BYTES) {
                    ChunkedParse::Complete { consumed, body } => {
                        break (header_len + consumed, Some(body));
                    }
                    ChunkedParse::TooLarge => {
                        send_simple_error(&mut stream, "413 Payload Too Large").await;
                        return;
                    }
                    ChunkedParse::Invalid => {
                        send_simple_error(&mut stream, "400 Bad Request").await;
                        return;
                    }
                    ChunkedParse::Incomplete => {
                        if read_buf.len() - header_len > MAX_REQ_BODY_BYTES + 4096 {
                            send_simple_error(&mut stream, "413 Payload Too Large").await;
                            return;
                        }
                        match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => read_buf.extend_from_slice(&tmp[..n]),
                        }
                    }
                }
            }
        } else {
            if content_len > MAX_REQ_BODY_BYTES {
                send_simple_error(&mut stream, "413 Payload Too Large").await;
                return;
            }
            let total_len = header_len + content_len;
            while read_buf.len() < total_len {
                match stream.read(&mut tmp).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => {
                        if read_buf.len() + n
                            > total_len + MAX_REQ_HEADER_BYTES + MAX_REQ_BODY_BYTES
                        {
                            send_simple_error(&mut stream, "413 Payload Too Large").await;
                            return;
                        }
                        read_buf.extend_from_slice(&tmp[..n]);
                    }
                }
            }
            (total_len, None)
        };

        let target = &read_buf[path_range.clone()];
        let served_static = if method_code == 0 || method_code == 1 {
            if let Ok(path_str) = std::str::from_utf8(target) {
                let path_only = path_str.split('?').next().unwrap_or(path_str);
                if let Some(asset) = assets.get(path_only) {
                    let slice = if method_code == 1 {
                        &asset.response[..asset.head_len]
                    } else {
                        &asset.response[..]
                    };
                    if stream.write_all(slice).await.is_err() {
                        return;
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };

        if !served_static {
            let hdr_slices: Vec<(&str, &[u8])> = headers_vec
                .iter()
                .filter_map(|(kr, vr)| {
                    std::str::from_utf8(&read_buf[kr.clone()])
                        .ok()
                        .map(|k| (k, &read_buf[vr.clone()]))
                })
                .collect();
            let body: &[u8] = match &decoded_chunked {
                Some(buf) => buf.as_slice(),
                None => &read_buf[header_len..total_len],
            };
            {
                let mut g = guest.borrow_mut();
                if g.dispatch(method_code, target, &hdr_slices, body, &mut write_buf)
                    .is_err()
                {
                    return;
                }
            }
            if stream.write_all(&write_buf).await.is_err() {
                return;
            }
        }

        read_buf.drain(..total_len);
        if !keep_alive {
            return;
        }
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut listen: SocketAddr = "127.0.0.1:18180".parse()?;
    let mut threads: usize = std::env::var("TOKIO_WORKER_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        });
    let mut assets_dir: Option<PathBuf> = None;
    let mut wasm_path: Option<PathBuf> = None;
    let mut envs: Vec<(String, String)> = Vec::new();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--listen" => listen = args.next().context("--listen")?.parse()?,
            "--threads" => threads = args.next().context("--threads")?.parse()?,
            "--assets-dir" => {
                assets_dir = Some(PathBuf::from(args.next().context("--assets-dir")?))
            }
            "--env" => {
                let kv = args.next().context("--env")?;
                if let Some((k, v)) = kv.split_once('=') {
                    envs.push((k.to_owned(), v.to_owned()));
                }
            }
            other if !other.starts_with('-') => wasm_path = Some(PathBuf::from(other)),
            other => bail!("unknown arg: {other}"),
        }
    }
    let wasm_path =
        wasm_path.context("usage: laravel-wasi-ultra-host [options] <module.wasm|.cwasm>")?;

    let mut config = Config::new();
    config.cranelift_opt_level(OptLevel::Speed);
    config.wasm_simd(true);
    config.wasm_relaxed_simd(true);
    if let Ok(cache) = wasmtime::Cache::from_file(None) {
        config.cache(Some(cache));
    }
    let engine = Engine::new(&config)?;
    let module = if wasm_path.extension().and_then(|e| e.to_str()) == Some("cwasm") {
        // SAFETY: user-supplied precompiled AOT artifact for this exact Wasmtime version.
        unsafe { Module::deserialize_file(&engine, &wasm_path)? }
    } else {
        let raw = std::fs::read(&wasm_path)?;
        if raw.starts_with(b"\0asm\x0d\0\x01\0") {
            let mut core_bytes: Option<&[u8]> = None;
            for payload in wasmparser::Parser::new(0).parse_all(&raw) {
                if let Ok(wasmparser::Payload::ModuleSection {
                    unchecked_range, ..
                }) = payload
                {
                    core_bytes = Some(&raw[unchecked_range]);
                    break;
                }
            }
            let core = core_bytes.context("component contained no core module")?;
            Module::new(&engine, core)?
        } else {
            Module::new(&engine, &raw)?
        }
    };
    let assets = Arc::new(match assets_dir {
        Some(dir) => load_assets(&dir)?,
        None => HashMap::new(),
    });

    let mut handles = Vec::with_capacity(threads);
    for idx in 0..threads {
        let engine = engine.clone();
        let module = module.clone();
        let envs = envs.clone();
        let assets = Arc::clone(&assets);
        let handle = std::thread::Builder::new()
            .name(format!("ultra-{idx}"))
            .spawn(move || -> Result<()> {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                let local = tokio::task::LocalSet::new();
                rt.block_on(local.run_until(async move {
                    let guest = std::rc::Rc::new(std::cell::RefCell::new(WorkerGuest::new(
                        &engine, &module, &envs,
                    )?));
                    let listener = bind_reuseport(listen)?;
                    loop {
                        let (stream, _) = listener.accept().await?;
                        let guest = std::rc::Rc::clone(&guest);
                        let assets = Arc::clone(&assets);
                        tokio::task::spawn_local(handle_conn(stream, guest, assets));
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

#[cfg(test)]
mod tests {
    use super::{ChunkedParse, format_http_response, parse_chunked};

    fn complete(buf: &[u8], max_body: usize) -> (usize, Vec<u8>) {
        match parse_chunked(buf, max_body) {
            ChunkedParse::Complete { consumed, body } => (consumed, body),
            other => panic!("expected complete chunked body, got {}", kind(&other)),
        }
    }

    fn kind(parse: &ChunkedParse) -> &'static str {
        match parse {
            ChunkedParse::Complete { .. } => "complete",
            ChunkedParse::Incomplete => "incomplete",
            ChunkedParse::TooLarge => "too large",
            ChunkedParse::Invalid => "invalid",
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
    fn chunked_trailers_are_consumed() {
        let wire = b"1\r\nx\r\n0\r\nx-check: yes\r\n\r\nnext";
        let (consumed, body) = complete(wire, 1024);
        assert_eq!(body, b"x");
        assert_eq!(&wire[consumed..], b"next");
    }

    #[test]
    fn chunked_body_limit_counts_decoded_bytes() {
        assert!(matches!(
            parse_chunked(b"4\r\nWiki\r\n4\r\npedia\r\n0\r\n\r\n", 7),
            ChunkedParse::TooLarge
        ));
        assert!(matches!(
            parse_chunked(b"4\r\nWiki\r\n4\r\npedi\r\n0\r\n\r\n", 8),
            ChunkedParse::Complete { .. }
        ));
    }

    #[test]
    fn malformed_or_partial_chunks_are_not_consumed() {
        assert!(matches!(
            parse_chunked(b"4\r\nWikiXX", 1024),
            ChunkedParse::Invalid
        ));
        assert!(matches!(
            parse_chunked(b"4\r\nWi", 1024),
            ChunkedParse::Incomplete
        ));
    }

    #[test]
    fn head_without_known_content_length_omits_header_and_body() {
        let mut out = Vec::new();
        format_http_response(
            1,
            200,
            b"content-type: text/plain\r\n",
            b"ignored",
            &mut out,
        );
        assert_eq!(out, b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\n\r\n");
    }

    #[test]
    fn head_with_known_content_length_preserves_header_without_body() {
        let mut out = Vec::new();
        format_http_response(
            1,
            200,
            b"content-type: text/plain\r\ncontent-length: 42\r\n",
            b"",
            &mut out,
        );
        assert_eq!(
            out,
            b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 42\r\n\r\n"
        );
    }

    #[test]
    fn get_synthesizes_content_length_and_writes_body() {
        let mut out = Vec::new();
        format_http_response(0, 200, b"content-type: text/plain\r\n", b"hello", &mut out);
        assert_eq!(
            out,
            b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 5\r\n\r\nhello"
        );
    }
}
