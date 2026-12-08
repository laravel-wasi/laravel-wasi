//! Wasmtime engine builder, pooling allocator, epoch interruption, and per-worker instance pool.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use wasmtime::error::Context as _;
use wasmtime::{
    Config, Engine, Instance, InstanceAllocationStrategy, Linker, Memory, Module, OptLevel,
    PoolingAllocationConfig, Result, Store, Trap, TypedFunc,
};

use crate::config::{EpochMode, ServerConfig};
use crate::imports::{GuestState, register_wasi_shims};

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
const OFF_FLAGS: usize = 52;
const OFF_DATA: usize = 64;
const FLAG_STREAM_REQ_BODY: u32 = 1;
const FLAG_TLS_SCHEME: u32 = 1 << 1;
const REQ_FLAG_TLS: u32 = 1 << 31;

/// Precision of epoch interruption ticks (10 ms).
pub(crate) const EPOCH_TICK: Duration = Duration::from_millis(10);

/// Compiled Wasm engine + module + pre-populated linker (one for normal, optional second for epoch).
pub(crate) struct CompiledEngine {
    pub(crate) engine: Engine,
    pub(crate) module: Module,
    pub(crate) linker: Linker<GuestState>,
    pub(crate) epoch_enabled: bool,
}

fn extract_core_module(raw: Vec<u8>) -> Result<Vec<u8>> {
    if raw.starts_with(b"\0asm\x0d\0\x01\0") {
        let mut core_range = None;
        for payload in wasmparser::Parser::new(0).parse_all(&raw) {
            if let Ok(wasmparser::Payload::ModuleSection {
                unchecked_range, ..
            }) = payload
            {
                core_range = Some(unchecked_range);
                break;
            }
        }
        let range = core_range.context("component contained no core module")?;
        let start = usize::try_from(range.start).context("core module start overflow")?;
        let end = usize::try_from(range.end).context("core module end overflow")?;
        Ok(raw[start..end].to_vec())
    } else {
        Ok(raw)
    }
}

/// Input source for loading a Mailbox v2 Wasm module into [`crate::run_with_source`].
#[derive(Debug, Clone)]
pub enum ModuleSource {
    /// Load a `.wasm` or precompiled `.cwasm` module from disk.
    File(PathBuf),
    /// Load a module directly from memory (e.g. an OCI `application/wasm` layer or
    /// containerd node-side AOT cache artifact when `precompiled` is true).
    Bytes {
        /// Raw `.wasm` bytes or trusted node-side `.cwasm` bytes.
        bytes: Vec<u8>,
        /// True when `bytes` is a trusted precompiled Wasmtime `.cwasm` artifact.
        precompiled: bool,
    },
}

/// AOT-compiles raw `.wasm` (core or component) bytes into a native `.cwasm` artifact using the
/// exact Cranelift/SIMD/epoch flags used at runtime.
pub fn precompile_bytes(raw: &[u8], target: Option<&str>, epoch_enabled: bool) -> Result<Vec<u8>> {
    let core_bytes = extract_core_module(raw.to_vec())?;

    let mut wcfg = Config::new();
    wcfg.cranelift_opt_level(OptLevel::Speed);
    wcfg.wasm_simd(true);
    wcfg.wasm_relaxed_simd(true);
    wcfg.epoch_interruption(epoch_enabled);
    if let Some(triple) = target {
        wcfg.target(triple)
            .with_context(|| format!("invalid --target `{triple}`"))?;
    }

    let engine = Engine::new(&wcfg)?;
    engine.precompile_module(&core_bytes)
}

/// AOT-compiles `input_path` (core `.wasm` or component `.wasm`) to a native `.cwasm` artifact at
/// `output_path` using the exact Cranelift/SIMD/epoch flags used at runtime.
pub fn precompile_module(
    input_path: &Path,
    output_path: &Path,
    target: Option<&str>,
    epoch_enabled: bool,
) -> Result<()> {
    let raw = std::fs::read(input_path)
        .with_context(|| format!("failed to read {}", input_path.display()))?;
    let artifact = precompile_bytes(&raw, target, epoch_enabled)?;
    let tmp = output_path.with_extension("cwasm.tmp");
    std::fs::write(&tmp, &artifact)
        .with_context(|| format!("failed to write {}", tmp.display()))?;
    std::fs::rename(&tmp, output_path).with_context(|| {
        format!(
            "failed to move {} -> {}",
            tmp.display(),
            output_path.display()
        )
    })?;
    Ok(())
}

enum CompiledInput<'a> {
    CoreBytes(&'a [u8]),
    PrecompiledFile(&'a Path),
    PrecompiledBytes(&'a [u8]),
}

impl CompiledEngine {
    fn build(
        input: CompiledInput<'_>,
        cfg: &ServerConfig,
        epoch_enabled: bool,
        max_memory_mib: usize,
        instances_per_thread: usize,
    ) -> Result<Self> {
        let mut wcfg = Config::new();
        wcfg.cranelift_opt_level(OptLevel::Speed);
        wcfg.wasm_simd(true);
        wcfg.wasm_relaxed_simd(true);
        wcfg.epoch_interruption(epoch_enabled);

        if cfg.pooling {
            let total_instances =
                u32::try_from(cfg.threads.saturating_mul(instances_per_thread).max(1))
                    .unwrap_or(u32::MAX);
            let max_memory_bytes = max_memory_mib.saturating_mul(1024 * 1024);
            let mut pooling = PoolingAllocationConfig::default();
            pooling.total_core_instances(total_instances);
            pooling.total_memories(total_instances);
            pooling.total_tables(total_instances);
            pooling.max_memory_size(max_memory_bytes);
            wcfg.allocation_strategy(InstanceAllocationStrategy::Pooling(pooling));
        }

        if let Ok(cache) = wasmtime::Cache::from_file(None) {
            wcfg.cache(Some(cache));
        }

        let engine = Engine::new(&wcfg)?;
        let module = match input {
            CompiledInput::PrecompiledFile(path) => {
                // SAFETY: operator-supplied precompiled AOT artifact for this exact Wasmtime version.
                unsafe { Module::deserialize_file(&engine, path)? }
            }
            CompiledInput::PrecompiledBytes(bytes) => {
                // SAFETY: trusted node-side AOT cache artifact compiled by this exact Wasmtime version.
                unsafe { Module::deserialize(&engine, bytes)? }
            }
            CompiledInput::CoreBytes(bytes) => Module::new(&engine, bytes)?,
        };

        let mut linker: Linker<GuestState> = Linker::new(&engine);
        register_wasi_shims(&mut linker)?;
        linker.define_unknown_imports_as_traps(&module)?;

        Ok(Self {
            engine,
            module,
            linker,
            epoch_enabled,
        })
    }
}

/// Shared compiled engine set across all worker threads.
pub(crate) struct EngineSet {
    /// Primary engine (epoch-enabled if `EpochMode::Always`, fast non-epoch otherwise).
    pub(crate) primary: Arc<CompiledEngine>,
    /// Secondary epoch-enabled engine used only for `--epoch-path` matches.
    pub(crate) epoch_only: Option<Arc<CompiledEngine>>,
    /// Prefixes routed to `epoch_only`.
    pub(crate) epoch_paths: Vec<String>,
    /// Epoch deadline ticks per request (always >= 2 to pad partial first tick).
    pub(crate) epoch_ticks: u64,
    /// Stop signal for the background epoch ticker thread.
    stop_ticker: Arc<AtomicBool>,
    ticker_thread: Option<std::thread::JoinHandle<()>>,
}

impl EngineSet {
    pub(crate) fn load_for(
        module_path: &Path,
        cfg: &ServerConfig,
        max_memory_mib: usize,
        instances_per_thread: usize,
    ) -> Result<Self> {
        let is_cwasm = module_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext == "cwasm");

        let owned_core: Option<Vec<u8>> = if is_cwasm {
            None
        } else {
            let raw = std::fs::read(module_path)?;
            Some(extract_core_module(raw)?)
        };

        let input = if is_cwasm {
            CompiledInput::PrecompiledFile(module_path)
        } else {
            CompiledInput::CoreBytes(owned_core.as_deref().context("missing Wasm module bytes")?)
        };
        Self::load_input(input, is_cwasm, cfg, max_memory_mib, instances_per_thread)
    }

    pub(crate) fn load_from_source(
        source: &ModuleSource,
        cfg: &ServerConfig,
        max_memory_mib: usize,
        instances_per_thread: usize,
    ) -> Result<Self> {
        match source {
            ModuleSource::File(path) => {
                Self::load_for(path, cfg, max_memory_mib, instances_per_thread)
            }
            ModuleSource::Bytes { bytes, precompiled } => {
                if *precompiled {
                    Self::load_input(
                        CompiledInput::PrecompiledBytes(bytes),
                        true,
                        cfg,
                        max_memory_mib,
                        instances_per_thread,
                    )
                } else {
                    let core = extract_core_module(bytes.clone())?;
                    Self::load_input(
                        CompiledInput::CoreBytes(&core),
                        false,
                        cfg,
                        max_memory_mib,
                        instances_per_thread,
                    )
                }
            }
        }
    }

    fn load_input(
        input: CompiledInput<'_>,
        is_cwasm: bool,
        cfg: &ServerConfig,
        max_memory_mib: usize,
        instances_per_thread: usize,
    ) -> Result<Self> {
        let (primary, epoch_only, epoch_paths) = match &cfg.epoch_mode {
            EpochMode::Always => {
                let eng = CompiledEngine::build(
                    input,
                    cfg,
                    true,
                    max_memory_mib,
                    instances_per_thread,
                )
                .map_err(|e| {
                    if is_cwasm {
                        e.context(
                            "failed to deserialize .cwasm with epoch interruption enabled; \
                             recompile the .cwasm with epoch interruption enabled or pass --no-epoch",
                        )
                    } else {
                        e
                    }
                })?;
                (Arc::new(eng), None, Vec::new())
            }
            EpochMode::Disabled => {
                let eng =
                    CompiledEngine::build(input, cfg, false, max_memory_mib, instances_per_thread)
                        .map_err(|e| {
                            if is_cwasm {
                                e.context(
                                    "failed to deserialize .cwasm with --no-epoch; \
                             recompile the .cwasm without epoch interruption or omit --no-epoch",
                                )
                            } else {
                                e
                            }
                        })?;
                (Arc::new(eng), None, Vec::new())
            }
            EpochMode::Paths(paths) => {
                if is_cwasm {
                    let guarded = CompiledEngine::build(
                        input,
                        cfg,
                        true,
                        max_memory_mib,
                        instances_per_thread,
                    )
                    .map_err(|e| {
                        e.context(
                            "failed to deserialize .cwasm with --epoch-path; \
                             .cwasm artifacts used with --epoch-path must be compiled with \
                             epoch interruption enabled",
                        )
                    })?;
                    (Arc::new(guarded), None, paths.clone())
                } else {
                    let core = match input {
                        CompiledInput::CoreBytes(b) => b,
                        CompiledInput::PrecompiledFile(_) | CompiledInput::PrecompiledBytes(_) => {
                            unreachable!("handled by is_cwasm branch")
                        }
                    };
                    let fast = Arc::new(CompiledEngine::build(
                        CompiledInput::CoreBytes(core),
                        cfg,
                        false,
                        max_memory_mib,
                        instances_per_thread,
                    )?);
                    let guarded = Arc::new(CompiledEngine::build(
                        CompiledInput::CoreBytes(core),
                        cfg,
                        true,
                        max_memory_mib,
                        instances_per_thread,
                    )?);
                    (fast, Some(guarded), paths.clone())
                }
            }
        };

        let epoch_ticks = ticks_for(cfg.request_timeout);
        let stop_ticker = Arc::new(AtomicBool::new(false));
        let epoch_engine = if primary.epoch_enabled {
            Some(primary.engine.clone())
        } else {
            epoch_only.as_ref().map(|e| e.engine.clone())
        };

        let ticker_thread = if let Some(eng) = epoch_engine {
            let stop = Arc::clone(&stop_ticker);
            Some(
                std::thread::Builder::new()
                    .name("wasi-epoch".into())
                    .spawn(move || {
                        while !stop.load(Ordering::Relaxed) {
                            std::thread::sleep(EPOCH_TICK);
                            eng.increment_epoch();
                        }
                    })?,
            )
        } else {
            None
        };

        Ok(Self {
            primary,
            epoch_only,
            epoch_paths,
            epoch_ticks,
            stop_ticker,
            ticker_thread,
        })
    }
}

impl Drop for EngineSet {
    fn drop(&mut self) {
        self.stop_ticker.store(true, Ordering::Relaxed);
        if let Some(h) = self.ticker_thread.take() {
            let _ = h.join();
        }
    }
}

/// Compute epoch ticks covering `duration` (rounded up + 1 tick pad for partial first interval).
pub(crate) fn ticks_for(duration: Duration) -> u64 {
    let tick_ms = EPOCH_TICK.as_millis().max(1);
    let dur_ms = duration.as_millis();
    let ticks = dur_ms.div_ceil(tick_ms).saturating_add(1);
    u64::try_from(ticks).unwrap_or(u64::MAX).max(2)
}

/// Outcome of dispatching one HTTP request to a pooled Wasm guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DispatchError {
    /// Request target exceeds the guest mailbox target capacity (HTTP 414).
    UriTooLong,
    /// Encoded request headers exceed the guest mailbox header capacity (HTTP 431).
    HeadersTooLarge,
    /// Request body exceeds the guest mailbox body capacity (HTTP 413).
    PayloadTooLarge,
    /// Guest hit its epoch deadline (HTTP 504).
    Timeout,
    /// Guest trapped, ran out of memory, or violated mailbox bounds (HTTP 500).
    Trap,
}

impl DispatchError {
    /// True if the guest was never invoked and remains clean/reusable.
    #[inline]
    fn guest_is_clean(self) -> bool {
        matches!(
            self,
            Self::UriTooLong | Self::HeadersTooLarge | Self::PayloadTooLarge
        )
    }
}

/// One instantiated Mailbox v2 guest bound to a single worker thread.
pub(crate) struct WorkerGuest {
    store: Store<GuestState>,
    memory: Memory,
    handle: TypedFunc<(), u32>,
    base: usize,
    target_cap: usize,
    req_headers_cap: usize,
    req_body_cap: usize,
    supports_stream_req_body: bool,
    supports_tls_scheme: bool,
    requests_served: u64,
    epoch_enabled: bool,
}

/// Raw HTTP response extracted directly from Wasm linear memory for HTTP/2 without formatting
/// or re-parsing an intermediate HTTP/1.1 wire buffer.
pub(crate) struct RawResponse {
    pub(crate) status: u16,
    pub(crate) headers_raw: Vec<u8>,
    pub(crate) body: bytes::Bytes,
}

impl WorkerGuest {
    fn new(
        compiled: &CompiledEngine,
        envs: &[(String, String)],
        max_memory_mib: usize,
        epoch_ticks: u64,
    ) -> Result<Self> {
        let state = GuestState::new(envs, max_memory_mib);
        let mut store = Store::new(&compiled.engine, state);
        store.limiter(|s| &mut s.limits);
        if compiled.epoch_enabled {
            store.epoch_deadline_trap();
            store.set_epoch_deadline(epoch_ticks);
        }

        let instance: Instance = compiled.linker.instantiate(&mut store, &compiled.module)?;
        if let Ok(init) = instance.get_typed_func::<(), ()>(&mut store, "_initialize") {
            init.call(&mut store, ())?;
        }
        let memory = instance
            .get_memory(&mut store, "memory")
            .context("guest missing exported memory")?;
        let ptr_fn = instance.get_typed_func::<(), u32>(&mut store, "laravel_mailbox_ptr")?;
        let handle = instance.get_typed_func::<(), u32>(&mut store, "laravel_mailbox_handle")?;
        let base = ptr_fn.call(&mut store, ())? as usize;

        let data = memory.data(&store);
        if base + OFF_DATA > data.len() {
            wasmtime::bail!("mailbox header out of guest memory bounds");
        }
        let read_u32 = |off: usize| -> usize {
            u32::from_le_bytes(data[base + off..base + off + 4].try_into().unwrap()) as usize
        };
        let target_cap = read_u32(OFF_TARGET_CAP);
        let req_headers_cap = read_u32(OFF_REQ_HEADERS_CAP);
        let req_body_cap = read_u32(OFF_REQ_BODY_CAP);
        let flags = read_u32(OFF_FLAGS) as u32;
        let supports_stream_req_body = (flags & FLAG_STREAM_REQ_BODY) != 0;
        let supports_tls_scheme = (flags & FLAG_TLS_SCHEME) != 0;

        let required_end = base
            .saturating_add(OFF_DATA)
            .saturating_add(target_cap)
            .saturating_add(req_headers_cap)
            .saturating_add(req_body_cap);
        if required_end > data.len() {
            wasmtime::bail!("mailbox buffers exceed guest linear memory");
        }

        Ok(Self {
            store,
            memory,
            handle,
            base,
            target_cap,
            req_headers_cap,
            req_body_cap,
            supports_stream_req_body,
            supports_tls_scheme,
            requests_served: 0,
            epoch_enabled: compiled.epoch_enabled,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_with<T>(
        &mut self,
        method: u32,
        target: &[u8],
        headers: &[(&str, &[u8])],
        body: &[u8],
        is_tls: bool,
        epoch_ticks: u64,
        on_response: impl FnOnce(usize, &[u8], &[u8]) -> T,
    ) -> std::result::Result<T, DispatchError> {
        let base = self.base;
        let t_off = base + OFF_DATA;
        let h_off = t_off + self.target_cap;
        let b_off = h_off + self.req_headers_cap;

        // When the guest advertises FLAG_TLS_SCHEME, pass the authenticated TLS transport flag in
        // OFF_METHOD and preserve the full `target_cap` budget for the original path+query.
        // Older guests fall back to rewriting the target with `https://<host>`.
        let mut legacy_tls_target = Vec::new();
        let (wire_method, wire_target): (u32, &[u8]) = if is_tls {
            if self.supports_tls_scheme {
                (method | REQ_FLAG_TLS, target)
            } else {
                let host = headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("host"))
                    .and_then(|(_, v)| std::str::from_utf8(v).ok());
                (
                    method,
                    crate::h2::build_https_guest_target(target, host, &mut legacy_tls_target),
                )
            }
        } else {
            (method, target)
        };

        if wire_target.len() > self.target_cap {
            return Err(DispatchError::UriTooLong);
        }
        let use_ext_body = if body.len() > self.req_body_cap {
            if !self.supports_stream_req_body || u32::try_from(body.len()).is_err() {
                return Err(DispatchError::PayloadTooLarge);
            }
            true
        } else {
            false
        };
        let mut total_hdr_bytes = 0usize;
        for &(k, v) in headers {
            total_hdr_bytes = total_hdr_bytes.saturating_add(k.len() + 1 + v.len() + 1);
            if total_hdr_bytes > self.req_headers_cap {
                return Err(DispatchError::HeadersTooLarge);
            }
        }

        if self.epoch_enabled {
            self.store.set_epoch_deadline(epoch_ticks);
        }

        if use_ext_body {
            let ext = &mut self.store.data_mut().ext_req_body;
            ext.clear();
            ext.extend_from_slice(body);
        }

        let data = self.memory.data_mut(&mut self.store);
        let t_len = wire_target.len();
        data[t_off..t_off + t_len].copy_from_slice(wire_target);

        let mut h_pos = 0usize;
        for &(k, v) in headers {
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

        let b_len = body.len();
        if b_len > 0 && !use_ext_body {
            data[b_off..b_off + b_len].copy_from_slice(body);
        }

        data[base + OFF_METHOD..base + OFF_METHOD + 4].copy_from_slice(&wire_method.to_le_bytes());
        data[base + OFF_TARGET_LEN..base + OFF_TARGET_LEN + 4]
            .copy_from_slice(&(t_len as u32).to_le_bytes());
        data[base + OFF_REQ_HEADERS_LEN..base + OFF_REQ_HEADERS_LEN + 4]
            .copy_from_slice(&(h_pos as u32).to_le_bytes());
        data[base + OFF_REQ_BODY_LEN..base + OFF_REQ_BODY_LEN + 4]
            .copy_from_slice(&(b_len as u32).to_le_bytes());

        let call_res = self.handle.call(&mut self.store, ());
        if use_ext_body {
            self.store.data_mut().clear_ext_req_body();
        }
        if let Err(err) = call_res {
            if err.downcast_ref::<Trap>() == Some(&Trap::Interrupt) {
                return Err(DispatchError::Timeout);
            }
            return Err(DispatchError::Trap);
        }

        self.requests_served += 1;

        let data = self.memory.data(&self.store);
        let read_u32 = |off: usize| -> usize {
            u32::from_le_bytes(data[base + off..base + off + 4].try_into().unwrap()) as usize
        };
        let status = read_u32(OFF_RESP_STATUS);
        let rh_ptr = read_u32(OFF_RESP_HEADERS_PTR);
        let rh_len = read_u32(OFF_RESP_HEADERS_LEN);
        let rb_ptr = read_u32(OFF_RESP_BODY_PTR);
        let rb_len = read_u32(OFF_RESP_BODY_LEN);

        let rh_end = rh_ptr.checked_add(rh_len).ok_or(DispatchError::Trap)?;
        let rb_end = rb_ptr.checked_add(rb_len).ok_or(DispatchError::Trap)?;
        if rh_end > data.len() || rb_end > data.len() {
            return Err(DispatchError::Trap);
        }

        let resp_headers = if rh_len > 0 {
            &data[rh_ptr..rh_end]
        } else {
            &[]
        };
        let resp_body = if rb_len > 0 {
            &data[rb_ptr..rb_end]
        } else {
            &[]
        };

        Ok(on_response(status, resp_headers, resp_body))
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch(
        &mut self,
        method: u32,
        target: &[u8],
        headers: &[(&str, &[u8])],
        body: &[u8],
        is_tls: bool,
        epoch_ticks: u64,
        out: &mut Vec<u8>,
    ) -> std::result::Result<u16, DispatchError> {
        self.dispatch_with(
            method,
            target,
            headers,
            body,
            is_tls,
            epoch_ticks,
            |status, resp_headers, resp_body| {
                // Zero-copy wire formatting straight from Wasm linear memory into the connection buffer.
                format_http_response(method, status, resp_headers, resp_body, out);
                u16::try_from(status).unwrap_or(500)
            },
        )
    }

    fn dispatch_raw(
        &mut self,
        method: u32,
        target: &[u8],
        headers: &[(&str, &[u8])],
        body: &[u8],
        is_tls: bool,
        epoch_ticks: u64,
    ) -> std::result::Result<RawResponse, DispatchError> {
        self.dispatch_with(
            method,
            target,
            headers,
            body,
            is_tls,
            epoch_ticks,
            |status, resp_headers, resp_body| RawResponse {
                status: u16::try_from(status).unwrap_or(500),
                headers_raw: resp_headers.to_vec(),
                body: bytes::Bytes::copy_from_slice(resp_body),
            },
        )
    }
}

/// Per-worker thread-local instance pool (zero cross-thread synchronization).
pub(crate) struct WorkerPool {
    primary_engine: Arc<CompiledEngine>,
    primary_idle: Vec<WorkerGuest>,
    epoch_engine: Option<Arc<CompiledEngine>>,
    epoch_idle: Vec<WorkerGuest>,
    epoch_paths: Vec<String>,
    envs: Vec<(String, String)>,
    max_instances: usize,
    max_reuse: u64,
    max_memory_mib: usize,
    epoch_ticks: u64,
}

impl WorkerPool {
    pub(crate) fn new_with_limits(
        primary_engine: Arc<CompiledEngine>,
        epoch_engine: Option<Arc<CompiledEngine>>,
        epoch_paths: Vec<String>,
        cfg: &ServerConfig,
        epoch_ticks: u64,
        max_memory_mib: usize,
        instances_per_thread: usize,
    ) -> Result<Self> {
        let mut primary_idle = Vec::with_capacity(instances_per_thread);
        // Pre-warm one instance per worker so the first HTTP request pays zero instantiation cost.
        primary_idle.push(WorkerGuest::new(
            &primary_engine,
            &cfg.envs,
            max_memory_mib,
            epoch_ticks,
        )?);

        let mut epoch_idle = Vec::new();
        if let Some(ref ee) = epoch_engine {
            epoch_idle.reserve(instances_per_thread);
            epoch_idle.push(WorkerGuest::new(
                ee,
                &cfg.envs,
                max_memory_mib,
                epoch_ticks,
            )?);
        }

        Ok(Self {
            primary_engine,
            primary_idle,
            epoch_engine,
            epoch_idle,
            epoch_paths,
            envs: cfg.envs.clone(),
            max_instances: instances_per_thread,
            max_reuse: cfg.max_instance_reuse_count,
            max_memory_mib,
            epoch_ticks,
        })
    }

    #[inline]
    fn matches_epoch_path(&self, target: &[u8]) -> bool {
        matches_epoch_path_list(&self.epoch_paths, target)
    }

    pub(crate) fn dispatch(
        &mut self,
        method: u32,
        target: &[u8],
        headers: &[(&str, &[u8])],
        body: &[u8],
        is_tls: bool,
        out: &mut Vec<u8>,
    ) -> std::result::Result<u16, DispatchError> {
        self.run_on_guest(target, |guest, ticks| {
            guest.dispatch(method, target, headers, body, is_tls, ticks, out)
        })
    }

    pub(crate) fn dispatch_raw(
        &mut self,
        method: u32,
        target: &[u8],
        headers: &[(&str, &[u8])],
        body: &[u8],
        is_tls: bool,
    ) -> std::result::Result<RawResponse, DispatchError> {
        self.run_on_guest(target, |guest, ticks| {
            guest.dispatch_raw(method, target, headers, body, is_tls, ticks)
        })
    }

    fn run_on_guest<T>(
        &mut self,
        target: &[u8],
        f: impl FnOnce(&mut WorkerGuest, u64) -> std::result::Result<T, DispatchError>,
    ) -> std::result::Result<T, DispatchError> {
        let path_matched = self.matches_epoch_path(target);
        let use_epoch_engine = self.epoch_engine.is_some() && path_matched;
        let (engine, idle) = if use_epoch_engine {
            (
                self.epoch_engine
                    .as_ref()
                    .expect("epoch engine checked above"),
                &mut self.epoch_idle,
            )
        } else {
            (&self.primary_engine, &mut self.primary_idle)
        };

        // In single-engine .cwasm + --epoch-path mode, `primary_engine` has epoch_enabled == true
        // and `epoch_paths` is non-empty: apply the configured deadline to matched paths and an
        // effectively unbounded deadline to non-matched paths.
        let req_epoch_ticks =
            if !self.epoch_paths.is_empty() && self.epoch_engine.is_none() && !path_matched {
                u64::MAX / 2
            } else {
                self.epoch_ticks
            };

        if idle.is_empty() {
            let fresh = WorkerGuest::new(engine, &self.envs, self.max_memory_mib, self.epoch_ticks)
                .map_err(|_| DispatchError::Trap)?;
            idle.push(fresh);
        }

        let guest = idle.last_mut().expect("non-empty idle pool");
        let res = f(guest, req_epoch_ticks);
        match res {
            Ok(val) => {
                if (self.max_reuse != 0 && guest.requests_served >= self.max_reuse)
                    || idle.len() > self.max_instances
                {
                    let _ = idle.pop();
                }
                Ok(val)
            }
            Err(err) => {
                // Only drop the guest if it actually executed and trapped/timed out.
                if !err.guest_is_clean() {
                    let _ = idle.pop();
                }
                Err(err)
            }
        }
    }
}

/// Format an HTTP/1.1 response directly from Wasm linear memory slices into `out`.
pub(crate) fn format_http_response(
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
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "OK",
    };

    // Fast status-line write without std::fmt overhead for common 200 OK.
    if status == 200 {
        out.extend_from_slice(b"HTTP/1.1 200 OK\r\n");
    } else {
        use std::io::Write as _;
        let _ = write!(out, "HTTP/1.1 {status} {reason}\r\n");
    }

    if !resp_headers.is_empty() {
        out.extend_from_slice(resp_headers);
    }

    let no_body_status = (100..200).contains(&status) || status == 204 || status == 304;
    if method == 1 || no_body_status {
        out.extend_from_slice(b"\r\n");
    } else {
        use std::io::Write as _;
        let _ = write!(out, "content-length: {}\r\n\r\n", body.len());
        if !body.is_empty() {
            out.extend_from_slice(body);
        }
    }
}

fn target_path(target: &str) -> &str {
    let no_query = target.split('?').next().unwrap_or(target);
    if no_query.starts_with('/') {
        return no_query;
    }
    if let Some((_, rest)) = no_query.split_once("://") {
        match rest.find('/') {
            Some(idx) => &rest[idx..],
            None => "/",
        }
    } else {
        no_query
    }
}

fn matches_epoch_path_list(epoch_paths: &[String], target: &[u8]) -> bool {
    if epoch_paths.is_empty() {
        return false;
    }
    let Ok(raw) = std::str::from_utf8(target) else {
        return true;
    };
    let path_only = target_path(raw);
    epoch_paths.iter().any(|prefix| {
        prefix == "/"
            || path_only == prefix
            || path_only
                .strip_prefix(prefix.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn matches_epoch_path_handles_origin_and_absolute_form_targets() {
        let paths = vec!["/api".to_string()];
        assert!(matches_epoch_path_list(&paths, b"/api"));
        assert!(matches_epoch_path_list(&paths, b"/api/slow?x=1"));
        assert!(matches_epoch_path_list(
            &paths,
            b"http://example.com/api/slow?x=1"
        ));
        assert!(matches_epoch_path_list(&paths, b"https://example.com/api"));
        assert!(!matches_epoch_path_list(
            &paths,
            b"http://example.com/apiv2"
        ));
        assert!(!matches_epoch_path_list(
            &paths,
            b"http://example.com/about"
        ));
        assert!(!matches_epoch_path_list(&paths, b"http://example.com"));
    }

    #[test]
    fn ticks_for_rounds_up_and_pads() {
        assert_eq!(ticks_for(Duration::from_millis(1)), 2);
        assert_eq!(ticks_for(Duration::from_millis(10)), 2);
        assert_eq!(ticks_for(Duration::from_millis(11)), 3);
        assert_eq!(ticks_for(Duration::from_millis(30_000)), 3001);
    }

    #[test]
    fn format_http_response_handles_head_and_no_body_statuses() {
        let mut out = Vec::new();
        format_http_response(
            1,
            200,
            b"content-type: application/json\r\ncontent-length: 27\r\n",
            b"",
            &mut out,
        );
        assert_eq!(
            out,
            b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 27\r\n\r\n"
        );

        format_http_response(0, 204, b"", b"", &mut out);
        assert_eq!(out, b"HTTP/1.1 204 No Content\r\n\r\n");
    }

    #[test]
    fn cwasm_loads_with_epoch_path_using_single_engine() {
        // Minimal valid core Wasm module header (version 1, empty sections).
        let minimal_wasm = b"\0asm\x01\0\0\0";
        let wasm_path = std::env::temp_dir().join(format!(
            "laravel-wasi-cwasm-test-{}.wasm",
            std::process::id()
        ));
        let path = std::env::temp_dir().join(format!(
            "laravel-wasi-cwasm-test-{}.cwasm",
            std::process::id()
        ));
        std::fs::write(&wasm_path, minimal_wasm).unwrap();
        precompile_module(&wasm_path, &path, None, true).expect("precompile_module should succeed");

        let cfg = ServerConfig::from_args([
            "--epoch-path".into(),
            "/api".into(),
            "--no-pooling".into(),
            path.to_string_lossy().into_owned(),
        ])
        .unwrap();

        let engines = EngineSet::load_for(
            cfg.module_path.as_deref().unwrap(),
            &cfg,
            cfg.max_memory_mib,
            cfg.instances_per_thread,
        )
        .expect("cwasm + --epoch-path should load");
        assert!(engines.primary.epoch_enabled);
        assert!(engines.epoch_only.is_none());
        assert_eq!(engines.epoch_paths, vec!["/api"]);

        drop(engines);
        let _ = std::fs::remove_file(&wasm_path);
        let _ = std::fs::remove_file(&path);
    }

    pub(crate) fn minimal_test_mailbox_wasm() -> Vec<u8> {
        let mut hdr = [0u8; 64];
        hdr[0..4].copy_from_slice(&2u32.to_le_bytes()); // version = 2
        hdr[12..16].copy_from_slice(&4096u32.to_le_bytes()); // target_cap
        hdr[20..24].copy_from_slice(&256u32.to_le_bytes()); // req_headers_cap
        hdr[28..32].copy_from_slice(&256u32.to_le_bytes()); // req_body_cap
        hdr[52..56].copy_from_slice(&FLAG_TLS_SCHEME.to_le_bytes()); // flags

        let mut wasm = Vec::new();
        wasm.extend_from_slice(b"\0asm\x01\0\0\0");
        wasm.extend_from_slice(&[1, 5, 1, 0x60, 0, 1, 0x7f]);
        wasm.extend_from_slice(&[3, 3, 2, 0, 0]);
        wasm.extend_from_slice(&[5, 3, 1, 0, 1]);
        let mut exp = Vec::new();
        exp.push(3);
        for (name, kind, idx) in [
            ("memory", 2u8, 0u8),
            ("laravel_mailbox_ptr", 0u8, 0u8),
            ("laravel_mailbox_handle", 0u8, 1u8),
        ] {
            exp.push(name.len() as u8);
            exp.extend_from_slice(name.as_bytes());
            exp.push(kind);
            exp.push(idx);
        }
        wasm.push(7);
        wasm.push(exp.len() as u8);
        wasm.extend_from_slice(&exp);
        let f0: &[u8] = &[0, 0x41, 0x00, 0x0b];
        let f1: &[u8] = &[0, 0x41, 32, 0x41, 0xc8, 0x01, 0x36, 2, 0, 0x41, 0, 0x0b];
        let code_payload_len = 1 + (1 + f0.len()) + (1 + f1.len());
        wasm.push(10);
        wasm.push(code_payload_len as u8);
        wasm.push(2);
        wasm.push(f0.len() as u8);
        wasm.extend_from_slice(f0);
        wasm.push(f1.len() as u8);
        wasm.extend_from_slice(f1);
        let mut data_sec = Vec::new();
        data_sec.push(1);
        data_sec.push(0);
        data_sec.extend_from_slice(&[0x41, 0, 0x0b]);
        data_sec.push(hdr.len() as u8);
        data_sec.extend_from_slice(&hdr);
        wasm.push(11);
        wasm.push(data_sec.len() as u8);
        wasm.extend_from_slice(&data_sec);
        wasm
    }

    #[test]
    fn tls_flag_preserves_full_4096_byte_target_budget() {
        // Hand-assembled minimal core Wasm module exporting:
        // - memory (1 page = 64 KiB) with Mailbox v2 header at offset 0:
        //     target_cap=4096, req_headers_cap=256, req_body_cap=256, flags=FLAG_TLS_SCHEME (2)
        // - laravel_mailbox_ptr() -> i32 { 0 }
        // - laravel_mailbox_handle() -> i32: sets resp_status = 200 iff
        //     (method & 0x8000_0000) != 0 && target_len == 4096, else 400.
        let mut hdr = [0u8; 64];
        hdr[0..4].copy_from_slice(&2u32.to_le_bytes()); // version = 2
        hdr[12..16].copy_from_slice(&4096u32.to_le_bytes()); // target_cap
        hdr[20..24].copy_from_slice(&256u32.to_le_bytes()); // req_headers_cap
        hdr[28..32].copy_from_slice(&256u32.to_le_bytes()); // req_body_cap
        hdr[52..56].copy_from_slice(&FLAG_TLS_SCHEME.to_le_bytes()); // flags

        let mut wasm = Vec::new();
        wasm.extend_from_slice(b"\0asm\x01\0\0\0");
        // Type section (id=1): 1 type: () -> i32
        wasm.extend_from_slice(&[1, 5, 1, 0x60, 0, 1, 0x7f]);
        // Function section (id=3): 2 funcs of type 0
        wasm.extend_from_slice(&[3, 3, 2, 0, 0]);
        // Memory section (id=5): 1 memory, min 1 page
        wasm.extend_from_slice(&[5, 3, 1, 0, 1]);
        // Export section (id=7): memory(0), laravel_mailbox_ptr(func 0), laravel_mailbox_handle(func 1)
        let mut exp = Vec::new();
        exp.push(3); // 3 exports
        for (name, kind, idx) in [
            ("memory", 2u8, 0u8),
            ("laravel_mailbox_ptr", 0u8, 0u8),
            ("laravel_mailbox_handle", 0u8, 1u8),
        ] {
            exp.push(name.len() as u8);
            exp.extend_from_slice(name.as_bytes());
            exp.push(kind);
            exp.push(idx);
        }
        wasm.push(7);
        wasm.push(exp.len() as u8);
        wasm.extend_from_slice(&exp);

        // Code section (id=10):
        // func 0 (ptr): i32.const 0; end
        let f0: &[u8] = &[0, 0x41, 0x00, 0x0b];
        // func 1 (handle):
        //   i32.const 32 (OFF_RESP_STATUS)
        //   i32.const 200
        //   i32.const 400
        //   (i32.load 4) & 0x8000_0000 != 0 && (i32.load 8) == 4096
        //   select
        //   i32.store 0
        //   i32.const 0; end
        let f1: &[u8] = &[
            0, // 0 locals
            0x41, 32, // i32.const 32
            0x41, 0xc8, 0x01, // i32.const 200
            0x41, 0x90, 0x03, // i32.const 400
            // (i32.load offset=4 (i32.const 0)) < 0  (signed < 0 iff bit 31 is set)
            0x41, 0, 0x28, 2, 4, 0x41, 0, 0x48, // i32.lt_s
            // (i32.load offset=8 (i32.const 0)) == 4096
            0x41, 0, 0x28, 2, 8, 0x41, 0x80, 0x20, 0x46, // i32.eq
            0x71, // i32.and
            0x1b, // select
            0x36, 2, 0, // i32.store align=2 offset=0
            0x41, 0, // return 0
            0x0b,
        ];
        let code_payload_len = 1 + (1 + f0.len()) + (1 + f1.len());
        wasm.push(10);
        wasm.push(code_payload_len as u8);
        wasm.push(2); // 2 bodies
        wasm.push(f0.len() as u8);
        wasm.extend_from_slice(f0);
        wasm.push(f1.len() as u8);
        wasm.extend_from_slice(f1);

        // Data section (id=11): active segment at offset 0 with 64-byte header
        let mut data_sec = Vec::new();
        data_sec.push(1); // 1 segment
        data_sec.push(0); // mem 0 active
        data_sec.extend_from_slice(&[0x41, 0, 0x0b]); // offset 0
        data_sec.push(hdr.len() as u8);
        data_sec.extend_from_slice(&hdr);
        wasm.push(11);
        wasm.push(data_sec.len() as u8);
        wasm.extend_from_slice(&data_sec);

        let engine = Engine::default();
        let module = Module::new(&engine, &wasm).expect("valid test wasm");
        let linker = Linker::new(&engine);
        let compiled = Arc::new(CompiledEngine {
            engine,
            module,
            linker,
            epoch_enabled: false,
        });
        let cfg = ServerConfig::from_args(["app.wasm".into()]).unwrap();
        let mut pool = WorkerPool::new_with_limits(compiled, None, Vec::new(), &cfg, 0, 64, 1)
            .expect("pool initializes");

        // Exact 4,096-byte target that would overflow if `https://app.example` were prepended.
        let mut long_target = Vec::with_capacity(4096);
        long_target.extend_from_slice(b"/hello?q=");
        long_target.resize(4096, b'a');
        let headers = [("host", b"app.example".as_slice())];

        // TLS HTTP/1.1 path
        let mut out = Vec::new();
        let status = pool
            .dispatch(0, &long_target, &headers, b"", true, &mut out)
            .expect("4096-byte target should succeed over TLS HTTP/1.1");
        assert_eq!(status, 200);

        // HTTP/2 path
        let raw = pool
            .dispatch_raw(0, &long_target, &headers, b"", true)
            .expect("4096-byte target should succeed over HTTP/2");
        assert_eq!(raw.status, 200);

        // Cleartext path must NOT set REQ_FLAG_TLS (guest returns 400).
        let clear_status = pool
            .dispatch(0, &long_target, &headers, b"", false, &mut out)
            .expect("cleartext dispatch succeeds");
        assert_eq!(clear_status, 400);
    }

    #[test]
    fn precompile_bytes_roundtrips_via_module_source_bytes() {
        let minimal_wasm = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        let artifact = precompile_bytes(&minimal_wasm, None, true).expect("precompile_bytes");
        assert!(artifact.starts_with(b"\x7fELF"), "expected ELF .cwasm");

        let cfg = ServerConfig::from_env_and_args(&[], std::iter::empty::<String>(), true)
            .expect("default config");
        let src = ModuleSource::Bytes {
            bytes: artifact,
            precompiled: true,
        };
        let set = EngineSet::load_from_source(&src, &cfg, 64, 1)
            .expect("EngineSet deserializes precompiled ModuleSource::Bytes");
        assert!(set.primary.epoch_enabled);
    }
}
