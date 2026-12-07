//! Minimal WASI Preview 2 + Preview 1 shims and per-store memory limiter for Mailbox v2 guests.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use wasmtime::error::Context as _;
use wasmtime::{Caller, Linker, Memory, Result, StoreLimits, StoreLimitsBuilder};

/// Per-instance Wasmtime store state.
#[derive(Debug)]
pub(crate) struct GuestState {
    pub(crate) envs: Vec<(String, String)>,
    pub(crate) started: Instant,
    pub(crate) limits: StoreLimits,
}

impl GuestState {
    pub(crate) fn new(envs: &[(String, String)], max_memory_mib: usize) -> Self {
        let max_bytes = max_memory_mib.saturating_mul(1024 * 1024);
        let limits = StoreLimitsBuilder::new().memory_size(max_bytes).build();
        Self {
            envs: envs.to_vec(),
            started: Instant::now(),
            limits,
        }
    }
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

/// Register the minimal WASI shims needed by `laravel-wasi` Mailbox v2 core modules.
pub(crate) fn register_wasi_shims(linker: &mut Linker<GuestState>) -> Result<()> {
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
