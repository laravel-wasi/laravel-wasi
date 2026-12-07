//! Minimal WASI Preview 2 + Preview 1 shims, per-guest ChaCha20 CSPRNG, optional native
//! hardware-accelerated crypto imports, and per-store memory limiter for Mailbox v2 guests.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use aes::Aes256;
use aes::cipher::{
    BlockModeDecrypt as _, BlockModeEncrypt as _, KeyIvInit as _, block_padding::Pkcs7,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hmac::{Hmac, KeyInit as _, Mac as _};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{RngCore as _, SeedableRng as _};
use sha2::Sha256;
use wasmtime::error::Context as _;
use wasmtime::{Caller, Linker, Memory, Result, StoreLimits, StoreLimitsBuilder, TypedFunc};

/// Per-instance Wasmtime store state.
pub(crate) struct GuestState {
    pub(crate) envs: Vec<(String, String)>,
    pub(crate) started: Instant,
    pub(crate) limits: StoreLimits,
    rng: ChaCha20Rng,
    cached_mem: Option<Memory>,
    cached_realloc: Option<TypedFunc<(u32, u32, u32, u32), u32>>,
    crypto_scratch: Vec<u8>,
    json_scratch: Vec<u8>,
    pub(crate) ext_req_body: Vec<u8>,
}

impl std::fmt::Debug for GuestState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuestState")
            .field("envs_len", &self.envs.len())
            .field("started", &self.started)
            .finish_non_exhaustive()
    }
}

impl GuestState {
    pub(crate) fn new(envs: &[(String, String)], max_memory_mib: usize) -> Self {
        let max_bytes = max_memory_mib.saturating_mul(1024 * 1024);
        let limits = StoreLimitsBuilder::new().memory_size(max_bytes).build();
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).expect("OS CSPRNG unavailable for guest seed");
        Self {
            envs: envs.to_vec(),
            started: Instant::now(),
            limits,
            rng: ChaCha20Rng::from_seed(seed),
            cached_mem: None,
            cached_realloc: None,
            crypto_scratch: Vec::with_capacity(1024),
            json_scratch: Vec::with_capacity(1024),
            ext_req_body: Vec::new(),
        }
    }

    pub(crate) fn clear_ext_req_body(&mut self) {
        const MAX_RETAINED_EXT_BODY: usize = 256 * 1024;
        if self.ext_req_body.capacity() > MAX_RETAINED_EXT_BODY {
            self.ext_req_body = Vec::new();
        } else {
            self.ext_req_body.clear();
        }
    }
}

#[inline]
fn get_mem(cx: &mut Caller<'_, GuestState>) -> Result<Memory> {
    if let Some(mem) = cx.data().cached_mem {
        return Ok(mem);
    }
    let mem = cx
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .context("guest missing exported memory")?;
    cx.data_mut().cached_mem = Some(mem);
    Ok(mem)
}

#[inline]
fn cabi_realloc(cx: &mut Caller<'_, GuestState>, size: u32, align: u32) -> Result<u32> {
    let f = if let Some(ref f) = cx.data().cached_realloc {
        f.clone()
    } else {
        let f = cx
            .get_export("cabi_realloc")
            .and_then(|e| e.into_func())
            .context("guest missing cabi_realloc")?
            .typed::<(u32, u32, u32, u32), u32>(&mut *cx)?;
        cx.data_mut().cached_realloc = Some(f.clone());
        f
    };
    f.call(&mut *cx, (0, 0, align, size))
}

#[inline]
fn w32(cx: &mut Caller<'_, GuestState>, addr: u32, val: u32) -> Result<()> {
    let mem = get_mem(cx)?;
    let off = addr as usize;
    let end = off.checked_add(4).context("w32 address overflow")?;
    let data = mem.data_mut(cx);
    if end > data.len() {
        wasmtime::bail!("w32 out of bounds");
    }
    data[off..end].copy_from_slice(&val.to_le_bytes());
    Ok(())
}

#[inline]
fn w64(cx: &mut Caller<'_, GuestState>, addr: u32, val: u64) -> Result<()> {
    let mem = get_mem(cx)?;
    let off = addr as usize;
    let end = off.checked_add(8).context("w64 address overflow")?;
    let data = mem.data_mut(cx);
    if end > data.len() {
        wasmtime::bail!("w64 out of bounds");
    }
    data[off..end].copy_from_slice(&val.to_le_bytes());
    Ok(())
}

#[inline]
fn checked_range(ptr: u32, len: u32, mem_len: usize) -> Option<std::ops::Range<usize>> {
    let start = ptr as usize;
    let end = start.checked_add(len as usize)?;
    (end <= mem_len).then_some(start..end)
}

/// Register the minimal WASI shims and optional native crypto host imports needed by
/// `laravel-wasi` Mailbox v2 core modules.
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

    // Randomness: per-guest OS-seeded ChaCha20 CSPRNG (zero syscalls, zero host heap allocs).
    for iface in [
        "wasi:random/insecure-seed@0.2.0",
        "wasi:random/insecure-seed@0.2.12",
    ] {
        linker.func_wrap(
            iface,
            "insecure-seed",
            |mut cx: Caller<'_, GuestState>, ret: u32| -> Result<()> {
                let a = cx.data_mut().rng.next_u64();
                let b = cx.data_mut().rng.next_u64();
                w64(&mut cx, ret, a)?;
                w64(&mut cx, ret + 8, b)
            },
        )?;
    }
    for iface in ["wasi:random/random@0.2.0", "wasi:random/random@0.2.12"] {
        linker.func_wrap(
            iface,
            "get-random-u64",
            |mut cx: Caller<'_, GuestState>| -> u64 { cx.data_mut().rng.next_u64() },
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
                    let mem = get_mem(&mut cx)?;
                    let (data, state) = mem.data_and_store_mut(&mut cx);
                    let range = checked_range(p, len32, data.len())
                        .context("get-random-bytes write out of bounds")?;
                    state.rng.fill_bytes(&mut data[range]);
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
            let mem = get_mem(&mut cx)?;
            let (data, state) = mem.data_and_store_mut(&mut cx);
            let range =
                checked_range(buf_ptr, buf_len, data.len()).context("random_get out of bounds")?;
            state.rng.fill_bytes(&mut data[range]);
            Ok(0)
        },
    )?;

    // Optional native hardware-accelerated crypto imports (AES-NI / SHA-NI on x86_64 & ARM64).
    // Opt-in for Mailbox v2 guests compiled with `host-crypto`; standard WASI guests ignore these.
    linker.func_wrap(
        "laravel:crypto",
        "random_bytes",
        |mut cx: Caller<'_, GuestState>, out_ptr: u32, out_len: u32| -> Result<i32> {
            let mem = get_mem(&mut cx)?;
            let (data, state) = mem.data_and_store_mut(&mut cx);
            Ok(random_bytes_in_mem(data, state, out_ptr, out_len))
        },
    )?;

    linker.func_wrap(
        "laravel:crypto",
        "aes256_cbc_encrypt",
        |mut cx: Caller<'_, GuestState>,
         key_ptr: u32,
         key_len: u32,
         iv_ptr: u32,
         pt_ptr: u32,
         pt_len: u32,
         out_ptr: u32,
         out_cap: u32|
         -> Result<i32> {
            let mem = get_mem(&mut cx)?;
            let data = mem.data_mut(&mut cx);
            Ok(aes256_cbc_encrypt_in_mem(
                data, key_ptr, key_len, iv_ptr, pt_ptr, pt_len, out_ptr, out_cap,
            ))
        },
    )?;

    linker.func_wrap(
        "laravel:crypto",
        "aes256_cbc_decrypt",
        |mut cx: Caller<'_, GuestState>,
         key_ptr: u32,
         key_len: u32,
         iv_ptr: u32,
         ct_ptr: u32,
         ct_len: u32,
         out_ptr: u32,
         out_cap: u32|
         -> Result<i32> {
            let mem = get_mem(&mut cx)?;
            let data = mem.data_mut(&mut cx);
            Ok(aes256_cbc_decrypt_in_mem(
                data, key_ptr, key_len, iv_ptr, ct_ptr, ct_len, out_ptr, out_cap,
            ))
        },
    )?;

    linker.func_wrap(
        "laravel:crypto",
        "hmac_sha256_2",
        |mut cx: Caller<'_, GuestState>,
         key_ptr: u32,
         key_len: u32,
         a_ptr: u32,
         a_len: u32,
         b_ptr: u32,
         b_len: u32,
         out_ptr: u32|
         -> Result<i32> {
            let mem = get_mem(&mut cx)?;
            let data = mem.data_mut(&mut cx);
            Ok(hmac_sha256_2_in_mem(
                data, key_ptr, key_len, a_ptr, a_len, b_ptr, b_len, out_ptr,
            ))
        },
    )?;

    linker.func_wrap(
        "laravel:crypto",
        "encrypt_aes256_cbc_payload",
        |mut cx: Caller<'_, GuestState>,
         key_ptr: u32,
         key_len: u32,
         pt_ptr: u32,
         pt_len: u32,
         out_ptr: u32,
         out_cap: u32|
         -> Result<i32> {
            let mem = get_mem(&mut cx)?;
            let (data, state) = mem.data_and_store_mut(&mut cx);
            Ok(encrypt_aes256_cbc_payload_in_mem(
                data, state, key_ptr, key_len, pt_ptr, pt_len, out_ptr, out_cap,
            ))
        },
    )?;

    // Optional streaming request-body reader for Mailbox v2 guests handling payloads > 64 KiB.
    linker.func_wrap(
        "laravel:body",
        "read_req_body",
        |mut cx: Caller<'_, GuestState>, offset: u32, dst_ptr: u32, max_len: u32| -> Result<i32> {
            let mem = get_mem(&mut cx)?;
            let (data, state) = mem.data_and_store_mut(&mut cx);
            Ok(read_req_body_in_mem(
                data,
                &state.ext_req_body,
                offset,
                dst_ptr,
                max_len,
            ))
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

#[inline]
fn random_bytes_in_mem(data: &mut [u8], state: &mut GuestState, out_ptr: u32, out_len: u32) -> i32 {
    let Some(range) = checked_range(out_ptr, out_len, data.len()) else {
        return -1;
    };
    state.rng.fill_bytes(&mut data[range]);
    0
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn aes256_cbc_encrypt_in_mem(
    data: &mut [u8],
    key_ptr: u32,
    key_len: u32,
    iv_ptr: u32,
    pt_ptr: u32,
    pt_len: u32,
    out_ptr: u32,
    out_cap: u32,
) -> i32 {
    if key_len != 32 {
        return -1;
    }
    let mem_len = data.len();
    let (Some(kr), Some(ir), Some(pr), Some(or)) = (
        checked_range(key_ptr, key_len, mem_len),
        checked_range(iv_ptr, 16, mem_len),
        checked_range(pt_ptr, pt_len, mem_len),
        checked_range(out_ptr, out_cap, mem_len),
    ) else {
        return -1;
    };
    let mut key = [0u8; 32];
    key.copy_from_slice(&data[kr]);
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&data[ir]);
    let pt_len_usize = pt_len as usize;
    let Some(padded_len) = (pt_len_usize / 16)
        .checked_add(1)
        .and_then(|blocks| blocks.checked_mul(16))
    else {
        return -1;
    };
    if padded_len > (out_cap as usize) {
        return -1;
    }
    // Copy plaintext into output buffer (handles overlapping or disjoint ranges safely).
    data.copy_within(pr, or.start);
    let out_slice = &mut data[or.start..or.start + padded_len];
    let Ok(enc) = cbc::Encryptor::<Aes256>::new_from_slices(&key, &iv) else {
        return -1;
    };
    let Ok(ct) = enc.encrypt_padded::<Pkcs7>(out_slice, pt_len_usize) else {
        return -1;
    };
    i32::try_from(ct.len()).unwrap_or(-1)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn aes256_cbc_decrypt_in_mem(
    data: &mut [u8],
    key_ptr: u32,
    key_len: u32,
    iv_ptr: u32,
    ct_ptr: u32,
    ct_len: u32,
    out_ptr: u32,
    out_cap: u32,
) -> i32 {
    if key_len != 32 || ct_len == 0 || !ct_len.is_multiple_of(16) || ct_len > out_cap {
        return -1;
    }
    let mem_len = data.len();
    let (Some(kr), Some(ir), Some(cr), Some(or)) = (
        checked_range(key_ptr, key_len, mem_len),
        checked_range(iv_ptr, 16, mem_len),
        checked_range(ct_ptr, ct_len, mem_len),
        checked_range(out_ptr, ct_len, mem_len),
    ) else {
        return -1;
    };
    let mut key = [0u8; 32];
    key.copy_from_slice(&data[kr]);
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&data[ir]);
    data.copy_within(cr, or.start);
    let out_slice = &mut data[or];
    let Ok(dec) = cbc::Decryptor::<Aes256>::new_from_slices(&key, &iv) else {
        return -1;
    };
    let Ok(pt) = dec.decrypt_padded::<Pkcs7>(out_slice) else {
        return -1;
    };
    i32::try_from(pt.len()).unwrap_or(-1)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn hmac_sha256_2_in_mem(
    data: &mut [u8],
    key_ptr: u32,
    key_len: u32,
    a_ptr: u32,
    a_len: u32,
    b_ptr: u32,
    b_len: u32,
    out_ptr: u32,
) -> i32 {
    let mem_len = data.len();
    let (Some(kr), Some(ar), Some(br), Some(or)) = (
        checked_range(key_ptr, key_len, mem_len),
        checked_range(a_ptr, a_len, mem_len),
        checked_range(b_ptr, b_len, mem_len),
        checked_range(out_ptr, 32, mem_len),
    ) else {
        return -1;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(&data[kr]) else {
        return -1;
    };
    if a_len > 0 {
        mac.update(&data[ar]);
    }
    if b_len > 0 {
        mac.update(&data[br]);
    }
    let tag = mac.finalize().into_bytes();
    data[or].copy_from_slice(&tag);
    0
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn encrypt_aes256_cbc_payload_in_mem(
    data: &mut [u8],
    state: &mut GuestState,
    key_ptr: u32,
    key_len: u32,
    pt_ptr: u32,
    pt_len: u32,
    out_ptr: u32,
    out_cap: u32,
) -> i32 {
    if key_len != 32 {
        return -1;
    }
    let mem_len = data.len();
    let (Some(kr), Some(pr), Some(or)) = (
        checked_range(key_ptr, key_len, mem_len),
        checked_range(pt_ptr, pt_len, mem_len),
        checked_range(out_ptr, out_cap, mem_len),
    ) else {
        return -1;
    };
    let mut key = [0u8; 32];
    key.copy_from_slice(&data[kr]);
    let mut iv = [0u8; 16];
    state.rng.fill_bytes(&mut iv);

    let pt_len_usize = pt_len as usize;
    let Some(padded_len) = (pt_len_usize / 16)
        .checked_add(1)
        .and_then(|blocks| blocks.checked_mul(16))
    else {
        return -1;
    };
    state.crypto_scratch.clear();
    state.crypto_scratch.resize(padded_len, 0);
    state.crypto_scratch[..pt_len_usize].copy_from_slice(&data[pr]);
    let Ok(enc) = cbc::Encryptor::<Aes256>::new_from_slices(&key, &iv) else {
        return -1;
    };
    let Ok(ct) = enc.encrypt_padded::<Pkcs7>(&mut state.crypto_scratch, pt_len_usize) else {
        return -1;
    };

    let mut iv_b64 = [0u8; 24];
    let Ok(iv_b64_len) = BASE64.encode_slice(iv, &mut iv_b64) else {
        return -1;
    };
    let iv_b64 = &iv_b64[..iv_b64_len];

    let Some(val_b64_cap) = ct.len().div_ceil(3).checked_mul(4) else {
        return -1;
    };
    state.json_scratch.clear();
    state.json_scratch.reserve(136 + val_b64_cap);
    state.json_scratch.extend_from_slice(br#"{"iv":""#);
    state.json_scratch.extend_from_slice(iv_b64);
    state.json_scratch.extend_from_slice(br#"","value":""#);
    let val_start = state.json_scratch.len();
    state.json_scratch.resize(val_start + val_b64_cap, 0);
    let Ok(val_b64_len) = BASE64.encode_slice(ct, &mut state.json_scratch[val_start..]) else {
        return -1;
    };
    state.json_scratch.truncate(val_start + val_b64_len);

    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(&key) else {
        return -1;
    };
    mac.update(iv_b64);
    mac.update(&state.json_scratch[val_start..val_start + val_b64_len]);
    let tag = mac.finalize().into_bytes();
    let mut mac_hex = [0u8; 64];
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (i, &b) in tag.iter().enumerate() {
        mac_hex[i * 2] = HEX[(b >> 4) as usize];
        mac_hex[i * 2 + 1] = HEX[(b & 0x0f) as usize];
    }

    state.json_scratch.extend_from_slice(br#"","mac":""#);
    state.json_scratch.extend_from_slice(&mac_hex);
    state.json_scratch.extend_from_slice(br#"","tag":""}"#);

    let Some(final_len) = state.json_scratch.len().div_ceil(3).checked_mul(4) else {
        return -1;
    };
    if final_len > (out_cap as usize) {
        return -1;
    }
    let Ok(written) = BASE64.encode_slice(&state.json_scratch, &mut data[or]) else {
        return -1;
    };
    // Avoid retaining multi-megabyte scratch buffers across pooled guest requests.
    const MAX_RETAINED_SCRATCH: usize = 64 * 1024;
    if state.crypto_scratch.capacity() > MAX_RETAINED_SCRATCH {
        state.crypto_scratch = Vec::with_capacity(1024);
    }
    if state.json_scratch.capacity() > MAX_RETAINED_SCRATCH {
        state.json_scratch = Vec::with_capacity(1024);
    }
    i32::try_from(written).unwrap_or(-1)
}

#[inline]
fn read_req_body_in_mem(
    data: &mut [u8],
    body: &[u8],
    offset: u32,
    dst_ptr: u32,
    max_len: u32,
) -> i32 {
    let Some(dst) = checked_range(dst_ptr, max_len, data.len()) else {
        return -1;
    };
    let off = offset as usize;
    if off >= body.len() || max_len == 0 {
        return 0;
    }
    let avail = body.len() - off;
    let n = avail.min(max_len as usize).min(i32::MAX as usize);
    data[dst.start..dst.start + n].copy_from_slice(&body[off..off + n]);
    n as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_bytes_produces_distinct_output_and_checks_bounds() {
        let mut state = GuestState::new(&[], 16);
        let mut mem = vec![0u8; 64];
        assert_eq!(random_bytes_in_mem(&mut mem, &mut state, 0, 32), 0);
        assert_eq!(random_bytes_in_mem(&mut mem, &mut state, 32, 32), 0);
        assert_ne!(&mem[..32], &mem[32..64]);
        // Out of bounds returns -1.
        assert_eq!(random_bytes_in_mem(&mut mem, &mut state, 48, 32), -1);
        assert_eq!(random_bytes_in_mem(&mut mem, &mut state, u32::MAX, 4), -1);
    }

    #[test]
    fn aes256_cbc_round_trip_and_bounds_checks() {
        let key = [0x42u8; 32];
        let iv = [0x11u8; 16];
        for plaintext in [&b""[..], b"a", b"0123456789abcdef", b"hello laravel-wasi!"] {
            let mut mem = vec![0u8; 512];
            mem[0..32].copy_from_slice(&key);
            mem[32..48].copy_from_slice(&iv);
            mem[64..64 + plaintext.len()].copy_from_slice(plaintext);

            let ct_len = aes256_cbc_encrypt_in_mem(
                &mut mem,
                0,
                32,
                32,
                64,
                plaintext.len() as u32,
                128,
                128,
            );
            assert!(ct_len > 0 && ct_len % 16 == 0);

            let pt_len =
                aes256_cbc_decrypt_in_mem(&mut mem, 0, 32, 32, 128, ct_len as u32, 300, 128);
            assert_eq!(pt_len, plaintext.len() as i32);
            assert_eq!(&mem[300..300 + plaintext.len()], plaintext);
        }

        // Invalid key length, insufficient capacity, and non-multiple-of-16 ciphertext.
        let mut mem = vec![0u8; 128];
        assert_eq!(
            aes256_cbc_encrypt_in_mem(&mut mem, 0, 16, 32, 48, 4, 64, 32),
            -1
        );
        assert_eq!(
            aes256_cbc_encrypt_in_mem(&mut mem, 0, 32, 32, 48, 4, 64, 8),
            -1
        );
        assert_eq!(
            aes256_cbc_decrypt_in_mem(&mut mem, 0, 32, 32, 48, 15, 64, 32),
            -1
        );
        assert_eq!(
            aes256_cbc_decrypt_in_mem(&mut mem, 0, 32, 32, 48, 0, 64, 32),
            -1
        );
    }

    #[test]
    fn hmac_sha256_2_matches_standard_hmac() {
        let key = b"super-secret-laravel-app-key-32b";
        let a = b"base64iv==";
        let b = b"base64ciphertext==";
        let mut mem = vec![0u8; 256];
        mem[0..key.len()].copy_from_slice(key);
        mem[64..64 + a.len()].copy_from_slice(a);
        mem[96..96 + b.len()].copy_from_slice(b);

        assert_eq!(
            hmac_sha256_2_in_mem(
                &mut mem,
                0,
                key.len() as u32,
                64,
                a.len() as u32,
                96,
                b.len() as u32,
                160
            ),
            0
        );

        let mut expected = Hmac::<Sha256>::new_from_slice(key).unwrap();
        expected.update(a);
        expected.update(b);
        assert_eq!(&mem[160..192], expected.finalize().into_bytes().as_slice());

        // Out of bounds output returns -1.
        assert_eq!(hmac_sha256_2_in_mem(&mut mem, 0, 32, 64, 4, 96, 4, 240), -1);
    }

    #[test]
    fn encrypt_aes256_cbc_payload_matches_laravel_format_and_decrypts() {
        let mut state = GuestState::new(&[], 16);
        let key = [0x7au8; 32];
        let plaintext = br#"{"_token":"abc123","count":42}"#;
        let mut mem = vec![0u8; 2048];
        mem[0..32].copy_from_slice(&key);
        mem[64..64 + plaintext.len()].copy_from_slice(plaintext);

        let written = encrypt_aes256_cbc_payload_in_mem(
            &mut mem,
            &mut state,
            0,
            32,
            64,
            plaintext.len() as u32,
            256,
            1024,
        );
        assert!(written > 0);

        let json_bytes = BASE64
            .decode(&mem[256..256 + written as usize])
            .expect("valid outer base64");
        let json = std::str::from_utf8(&json_bytes).expect("utf-8 json");
        assert!(json.starts_with(r#"{"iv":""#));
        assert!(json.ends_with(r#"","tag":""}"#));

        // Extract iv, value, mac and verify HMAC + AES-256-CBC decryption.
        let iv_b64 = json
            .split(r#""iv":""#)
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        let val_b64 = json
            .split(r#""value":""#)
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        let mac_hex = json
            .split(r#""mac":""#)
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();

        let mut expected_mac = Hmac::<Sha256>::new_from_slice(&key).unwrap();
        expected_mac.update(iv_b64.as_bytes());
        expected_mac.update(val_b64.as_bytes());
        let expected_hex: String = expected_mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(mac_hex, expected_hex);

        let iv = BASE64.decode(iv_b64).unwrap();
        let ct = BASE64.decode(val_b64).unwrap();
        assert_eq!(iv.len(), 16);
        mem[1400..1416].copy_from_slice(&iv);
        mem[1420..1420 + ct.len()].copy_from_slice(&ct);
        let pt_len =
            aes256_cbc_decrypt_in_mem(&mut mem, 0, 32, 1400, 1420, ct.len() as u32, 1600, 256);
        assert_eq!(pt_len, plaintext.len() as i32);
        assert_eq!(&mem[1600..1600 + plaintext.len()], plaintext);

        // Rejects too-small output buffer and invalid key length.
        assert_eq!(
            encrypt_aes256_cbc_payload_in_mem(&mut mem, &mut state, 0, 32, 64, 16, 256, 32),
            -1
        );
        assert_eq!(
            encrypt_aes256_cbc_payload_in_mem(&mut mem, &mut state, 0, 16, 64, 16, 256, 1024),
            -1
        );
    }

    #[test]
    fn read_req_body_streams_in_chunks_and_checks_bounds() {
        let body: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let mut mem = vec![0u8; 256];
        let mut collected = Vec::new();
        let mut off = 0u32;
        loop {
            let n = read_req_body_in_mem(&mut mem, &body, off, 16, 128);
            assert!(n >= 0);
            if n == 0 {
                break;
            }
            collected.extend_from_slice(&mem[16..16 + n as usize]);
            off += n as u32;
        }
        assert_eq!(collected, body);
        // Past EOF returns 0; out-of-bounds destination returns -1.
        assert_eq!(read_req_body_in_mem(&mut mem, &body, 2000, 0, 64), 0);
        assert_eq!(read_req_body_in_mem(&mut mem, &body, 0, 200, 128), -1);
    }

    #[test]
    fn register_wasi_shims_links_all_imports_cleanly() {
        let engine = wasmtime::Engine::default();
        let mut linker = Linker::<GuestState>::new(&engine);
        register_wasi_shims(&mut linker).expect("register_wasi_shims should succeed");
    }
}
