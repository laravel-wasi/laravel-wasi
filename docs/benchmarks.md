# Benchmarks & CI Budgets (G1)

Laravel-WASI tracks Wasm binary sizes (raw and gzipped), cold-start time (process spawn to first `200 OK` on `/up`), and warm request latency (`GET /json`, 50 requests after 5 warmup requests) across all supported targets.

## Baseline Measurements

Measured on Linux x86_64 with `[profile.release]` (`opt-level = "s"`, `lto = "thin"`, plus `strip = "symbols"` on WASI components; `worker-build` runs `wasm-opt -O` on Workers bundles):

### Binary Sizes

| Artifact | Before (`default release`) | Current Raw | Current Gzip | CI Budget (Raw / Gzip) |
|---|---:|---:|---:|---:|
| `conformance_wasi` (`wasm32-wasip2`) | 24.27 MB / 6.94 MB gz | 14.08 MB | 4.65 MB | 18.0 MB / 6.0 MB |
| `conformance_workers` (`wasm32-unknown-unknown`) | — | 13.20 MB | 4.22 MB | 16.0 MB / 5.5 MB |

*(Cloudflare Workers paid plan allows up to 10 MB gzipped.)*

### Cold Start & Warm Request Latency (`conformance/app`)

| Target | Cold p50 | Cold p95 | Warm p50 | Warm p95 | CI Budget (Cold p95 / Warm p95) |
|---|---:|---:|---:|---:|---:|
| `native` | 11.5 ms | 13.7 ms | 0.56 ms | 0.63 ms | 250 ms / 15 ms |
| `host` (`laravel-wasi-host`, pre-linked `ProxyPre`) | 223.4 ms | 223.7 ms | 2.68 ms | 2.92 ms | 1500 ms / 30 ms |
| `spin` (`spin up`) | 268.2 ms | 309.4 ms | 2.96 ms | 3.62 ms | 2000 ms / 35 ms |
| `workerd` (`wrangler dev --local` process boot) | 2589.0 ms | 2709.8 ms | 4.49 ms | 5.65 ms | 10000 ms / 50 ms |

## Running Locally

```bash
# Measure binary sizes and native/host/spin/workerd latency and enforce ci/budgets.json:
./scripts/bench-g1.sh --targets native,host,spin,workerd --enforce

# Fast binary-size-only check:
./scripts/bench-g1.sh --sizes-only --enforce
```

Budgets live in `ci/budgets.json` and are enforced in CI inside the `Starter & Conformance` job.

## Cross-Runtime Throughput Baseline (`laravel-rust` vs `laravel-wasi`)

Port of [`leptos_wasi/benchmarks/compare`](https://github.com/codeitlikemiley/leptos_wasi/tree/ultra/benchmarks/compare) to Laravel Rust (`v0.2.0`) + Inertia (`benchmarks/compare/`), measured with `oha 1.17.0` (2 s warmup + 8 s measurement per endpoint, median of 3 rotated rounds, `taskset` server/client CPU pinning, `opt-level = 3`, `lto = "thin"`, zero errors/non-200 allowed).

- `laravel-rust`: unmodified upstream `laravel/rust-framework` `v0.2.0` compiled natively (`benchmarks/compare/upstream/`)
- `laravel-wasi`: `laravel-wasi-host` serving our `wasm32-wasip2` component (`--requests-per-instance 20000`)
- `wasmtime`: `wasmtime serve` (`51.0.0`) serving the same `wasm32-wasip2` component (`--max-instance-reuse-count 20000`)
- `spin`: Fermyon `spin up` (`4.3.0`) serving the same `wasm32-wasip2` component
- `workerd`: Cloudflare Workers (`wrangler 4.171.0 dev`) serving the `wasm32-unknown-unknown` bundle

*(Our `laravel-wasi` fork compiled natively on x86-64 performs within ~1% of unmodified upstream `laravel-rust` because WASI code is gated behind `#[cfg(target_arch = "wasm32")]`.)*

### 4 server CPUs (`0-3`), 64 connections — req/s (p99)

| Endpoint | `laravel-rust` | `laravel-wasi` | `wasmtime` | `spin` |
|---|---:|---:|---:|---:|
| `counter page` (`GET /`) | 20,170 (5.99 ms) | 9,869 (12.88 ms) | 10,324 (13.03 ms) | 1,250 (99.37 ms) |
| `about page` (`GET /about`) | 21,060 (5.77 ms) | 9,491 (14.03 ms) | 10,782 (12.22 ms) | 1,252 (96.39 ms) |
| `inertia nav` (`GET /about`, `X-Inertia: true`) | 28,519 (4.38 ms) | 10,875 (12.33 ms) | 12,605 (10.44 ms) | 1,343 (90.85 ms) |
| `get_count` (`POST /api/get_count`) | 114,028 (1.13 ms) | 24,803 (5.38 ms) | 28,768 (4.57 ms) | 1,480 (82.53 ms) |
| `increment_count` (`POST /api/increment_count`) | 82,897 (1.68 ms) | 22,328 (5.28 ms) | 24,372 (5.36 ms) | 1,459 (82.89 ms) |
| `hello (GET json)` (`GET /api/hello`) | 143,756 (0.92 ms) | 27,474 (4.80 ms) | 33,814 (3.81 ms) | 1,509 (79.99 ms) |
| `static counter.js` (`GET /pkg/counter.js`) | 34,480 (3.67 ms) | 12,723 (10.25 ms) | 15,012 (8.49 ms) | 1,362 (88.84 ms) |

Peak RSS (4 CPUs): `laravel-rust` 24.4 MiB, `laravel-wasi` 146.4 MiB, `wasmtime` 149.0 MiB, `spin` 531.3 MiB.

### 1 server CPU (`0`), 16 connections — req/s (p99)

| Endpoint | `laravel-rust` | `laravel-wasi` | `wasmtime` | `spin` | `workerd` |
|---|---:|---:|---:|---:|---:|
| `counter page` (`GET /`) | 5,456 (3.35 ms) | 2,436 (11.85 ms) | 2,759 (10.48 ms) | 382 (59.60 ms) | 263 (104.28 ms) |
| `about page` (`GET /about`) | 5,912 (3.93 ms) | 2,532 (10.63 ms) | 2,863 (10.08 ms) | 379 (60.00 ms) | 284 (98.35 ms) |
| `inertia nav` (`GET /about`, `X-Inertia: true`) | 8,374 (2.95 ms) | 2,945 (9.17 ms) | 3,366 (8.10 ms) | 408 (54.99 ms) | 309 (116.39 ms) |
| `get_count` (`POST /api/get_count`) | 31,353 (0.72 ms) | 6,607 (4.75 ms) | 7,817 (3.51 ms) | 465 (47.70 ms) | 313 (100.57 ms) |
| `increment_count` (`POST /api/increment_count`) | 26,001 (0.91 ms) | 5,980 (4.40 ms) | 6,415 (4.23 ms) | 452 (50.15 ms) | 312 (121.29 ms) |
| `hello (GET json)` (`GET /api/hello`) | 45,186 (0.54 ms) | 7,779 (3.53 ms) | 8,214 (3.51 ms) | 463 (48.72 ms) | 337 (125.26 ms) |
| `static counter.js` (`GET /pkg/counter.js`) | 10,517 (2.02 ms) | 3,425 (8.33 ms) | 3,925 (7.38 ms) | 412 (54.16 ms) | 324 (128.34 ms) |

Peak RSS (1 CPU): `laravel-rust` 20.6 MiB, `laravel-wasi` 85.1 MiB, `wasmtime` 86.2 MiB, `spin` 167.2 MiB, `workerd` 1,818.0 MiB.

### Pre-Optimization Hotspots (Reference Baseline)

- **`laravel-wasi` vs `laravel-rust`**: `laravel-wasi` is currently **2.0×–2.6× slower** than upstream `laravel-rust` on Inertia pages and **3.7×–5.2× slower** on small JSON/form APIs, and ~10–20% behind raw `wasmtime serve`, due to per-request WASI HTTP component-model marshaling, per-request Tokio runtime entry, extra host buffering/semaphore overhead, and no host static-asset fast path.
- **`spin` (4.3.0, WASIp2)**: instantiates a fresh component per request under WASIp2 (1,250–1,509 req/s on 4 CPUs); WASIp3 (`wasi:http/handler@0.3.2`) instance reuse is the main lever.
- **`workerd` (`wrangler dev`)**: 263–337 req/s on 1 CPU with 1.8 GiB peak RSS because `laravel_workers_entry::handle` rebuilds `laravel::__workers::router(...)` per request.

Raw CSVs and runner scripts live in `benchmarks/compare/` (`benchmarks/compare/README.md`, `benchmarks/compare/results/4cpu/measurements.csv`, `benchmarks/compare/results/1cpu/measurements.csv`).

## Latest Results: `laravel-wasi` Outperforms Native `laravel-rust` (7/7 Endpoints)

Adding per-guest OS-seeded ChaCha20 CSPRNG, cached Wasm `"memory"`/`"cabi_realloc"` exports, and opt-in native AES-NI/SHA-NI host crypto imports (`laravel:crypto` via the `host-crypto` feature, with pure-Rust fallback on Spin/Workers) closed the remaining web-route (`StartSession` + `EncryptCookies`) gap. `laravel-wasi` (`host/server`) now beats native `laravel-rust` v0.2.0 on **all 7/7 endpoints** in both throughput and p99 latency.

Head-to-head on 4 server CPUs (`0-3`), 4 client CPUs (`4-7`), 64 connections, median of 3 rotated rounds, `--no-epoch --max-instance-reuse-count 0`:

| Endpoint | Native `laravel-rust` | `laravel-wasi` | Ratio | Native p99 | `laravel-wasi` p99 |
|---|---:|---:|---:|---:|---:|
| `counter` (`GET /`) | 19,241 req/s | **21,466 req/s** | **1.12×** | 6.16 ms | **5.05 ms** |
| `about` (`GET /about`) | 19,332 req/s | **21,990 req/s** | **1.14×** | 6.21 ms | **5.39 ms** |
| `inertia_nav` (`GET /about` Inertia) | 29,070 req/s | **30,484 req/s** | **1.05×** | 4.05 ms | **3.71 ms** |
| `get_count` (`POST /api/get_count`) | 108,915 req/s | **138,282 req/s** | **1.27×** | 1.21 ms | **0.86 ms** |
| `increment_count` (`POST /api/increment_count`) | 82,745 req/s | **88,803 req/s** | **1.07×** | 1.59 ms | **1.18 ms** |
| `hello` (`GET /api/hello`) | 122,302 req/s | **154,933 req/s** | **1.27×** | 1.11 ms | **0.83 ms** |
| `static_js` (`GET /pkg/counter.js`) | 34,490 req/s | **347,603 req/s** | **10.08×** | 3.41 ms | **3.11 ms** |

---

## High-Throughput Optimizations (`host/server`, Lean Adapters, Spin WASIp3, Direct `workerd`)

Adopting the key optimizations from [`leptos_wasi` (`ultra`)](https://github.com/codeitlikemiley/leptos_wasi/tree/ultra):

- **`laravel-wasi-server` (`host/server/`)**: zero-host-call Mailbox v2 shared-memory ABI (`benchmarks/compare/mailbox/`) running inside a per-CPU `SO_REUSEPORT` Wasmtime custom server (`host/server/`) with Wasmtime 51.0.0 pooling allocator, per-worker instance pools, memory/timeout/epoch limits, in-memory static assets, `+simd128`, and `talc` v5 Wasm allocator.
- **`laravel-wasi (WASI 0.2)` & `wasmtime`**: direct `wasip2::http::types` fast path in `framework/crates/wasi` (skips body streams on `GET`/`HEAD`, single-frame `HttpBody::poll_frame` probe, `blocking_write_and_flush` 4096-byte chunks, cached Tokio runtime + Axum router), `+simd128`, and `talc`.
- **`spin-p3`**: Spin 4.3.0 WASIp3 (`wasi:http/handler@0.3.2`, `benchmarks/compare/spin-p3/`) enabling instance reuse (`--max-instance-reuse-count 20000`).
- **`workerd`**: cached Axum router per isolate, single-call JS `Headers` flattening, direct `Uint8Array::view` ready responses (skipping JS `ReadableStream`), idle `wait_until` skip, and direct `workerd serve`.

Measured with `oha 1.17.0` (1 s warmup + 5 s measurement, median of 3 rotated rounds, `taskset` CPU pinning, zero errors/non-200):

### Pre-`host-crypto` Snapshot — 4 server CPUs (`0-3`), 64 connections — req/s (p99)

| Endpoint | `laravel-rust` | `laravel-wasi` (`host/server`) | `laravel-wasi (WASI 0.2)` | `wasmtime` | `spin-p3` |
|---|---:|---:|---:|---:|---:|
| `counter page` (`GET /`) | 19,433 (6.25 ms) | 17,023 (7.04 ms) | 10,900 (11.65 ms) | 11,276 (11.88 ms) | 7,672 (16.99 ms) |
| `about page` (`GET /about`) | 20,161 (6.11 ms) | 17,778 (6.90 ms) | 10,570 (12.40 ms) | 11,578 (11.67 ms) | 7,783 (16.89 ms) |
| `inertia nav` (`GET /about`, `X-Inertia: true`) | 28,533 (4.36 ms) | 22,584 (5.31 ms) | 12,783 (10.14 ms) | 13,696 (9.71 ms) | 8,469 (15.48 ms) |
| `get_count` (`POST /api/get_count`) | 113,466 (1.11 ms) | **129,060 (1.05 ms)** | 27,909 (4.85 ms) | 31,403 (4.28 ms) | 14,183 (9.21 ms) |
| `increment_count` (`POST /api/increment_count`) | 85,320 (1.65 ms) | 76,884 (1.50 ms) | 24,650 (4.82 ms) | 25,815 (5.15 ms) | 12,068 (10.73 ms) |
| `hello (GET json)` (`GET /api/hello`) | 138,580 (0.92 ms) | **153,903 (0.84 ms)** | 32,440 (4.14 ms) | 43,255 (3.13 ms) | 16,137 (8.12 ms) |
| `static counter.js` (`GET /pkg/counter.js`) | 34,122 (3.65 ms) | **300,411 (3.17 ms)** | 13,497 (9.80 ms) | 15,882 (8.38 ms) | 8,926 (14.99 ms) |

Peak RSS (4 CPUs): `laravel-rust` 23.8 MiB, `laravel-wasi` (`host/server`) 64.1 MiB, `laravel-wasi (WASI 0.2)` 133.9 MiB, `wasmtime` 137.6 MiB, `spin-p3` 192.3 MiB.

### Pre-`host-crypto` Snapshot — 1 server CPU (`0`), 16 connections — req/s (p99)

| Endpoint | `laravel-rust` | `laravel-wasi` (`host/server`) | `laravel-wasi (WASI 0.2)` | `wasmtime` | `spin-p3` | `workerd` |
|---|---:|---:|---:|---:|---:|---:|
| `counter page` (`GET /`) | 5,530 (3.74 ms) | 4,613 (3.99 ms) | 2,816 (9.12 ms) | 3,211 (7.56 ms) | 1,962 (14.88 ms) | 1,911 (26.15 ms) |
| `about page` (`GET /about`) | 5,712 (3.85 ms) | 4,606 (4.20 ms) | 2,878 (8.60 ms) | 3,274 (8.62 ms) | 1,959 (14.73 ms) | 2,303 (25.51 ms) |
| `inertia nav` (`GET /about`, `X-Inertia: true`) | 8,539 (2.46 ms) | 6,260 (3.13 ms) | 3,408 (7.93 ms) | 3,845 (7.69 ms) | 2,268 (12.78 ms) | 2,589 (12.23 ms) |
| `get_count` (`POST /api/get_count`) | 38,450 (0.63 ms) | 38,064 (0.62 ms) | 8,742 (3.27 ms) | 9,027 (3.20 ms) | 3,619 (6.81 ms) | 5,885 (3.63 ms) |
| `increment_count` (`POST /api/increment_count`) | 26,637 (0.88 ms) | 23,682 (0.98 ms) | 7,300 (3.69 ms) | 7,371 (3.89 ms) | 3,346 (7.05 ms) | 4,620 (4.87 ms) |
| `hello (GET json)` (`GET /api/hello`) | 46,093 (0.53 ms) | 43,289 (0.53 ms) | 9,012 (2.98 ms) | 11,665 (2.51 ms) | 4,250 (5.41 ms) | 6,216 (3.19 ms) |
| `static counter.js` (`GET /pkg/counter.js`) | 10,717 (2.07 ms) | **115,912 (0.21 ms)** | 3,710 (7.81 ms) | 4,315 (6.47 ms) | 2,300 (7.90 ms) | 2,980 (6.05 ms) |

Peak RSS (1 CPU): `laravel-rust` 20.8 MiB, `laravel-wasi` (`host/server`) 58.0 MiB, `laravel-wasi (WASI 0.2)` 81.3 MiB, `wasmtime` 77.8 MiB, `spin-p3` 162.2 MiB, `workerd` 403.9 MiB.

Raw CSVs live in `benchmarks/compare/results/ultra-4cpu/measurements.csv` and `benchmarks/compare/results/ultra-1cpu/measurements.csv`.

## Frontend Comparison: Inertia vs Topcoat (Rust SSR)

Measured on the same 8-vCPU Linux x86_64 host (4 server CPUs `0-3`, 4 client CPUs `4-7`, `oha 1.12.1`, 64 connections, 2 s warmup + 5 s measurement, median of 3 rotated rounds) comparing `benchmarks/compare` (Inertia) vs `benchmarks/topcoat` (Topcoat Rust SSR via `laravel-wasi-topcoat`) on both native Linux and our custom `laravel-wasi-server` host (`--threads 4 --no-epoch --max-instance-reuse-count 0`):

| Endpoint | Native Inertia | Native Topcoat | `laravel-wasi-server` + Inertia | `laravel-wasi-server` + Topcoat |
|---|---:|---:|---:|---:|
| `GET /` (page, `.web()`) | 39,847 (3.03 ms p99) | 24,913 (5.16 ms p99) | 54,383 (1.72 ms p99) | **65,749 (1.99 ms p99)** |
| `GET /about` (page, `.web()`) | 43,863 (2.67 ms p99) | 26,717 (4.86 ms p99) | 56,720 (1.88 ms p99) | **75,555 (1.28 ms p99)** |
| `POST increment` (`.web()`) | 54,465 (2.51 ms p99) | 49,491 (2.81 ms p99) | **74,707** (1.30 ms p99) | 71,333 (**1.29 ms p99**) |
| `POST increment` (`.api()`) | 150,613 (0.84 ms p99) | 128,945 (1.02 ms p99) | 181,367 (0.58 ms p99) | **183,176 (0.46 ms p99)** |
| `GET /api/hello` (`.api()`) | 224,346 (0.54 ms p99) | 203,495 (0.57 ms p99) | 276,114 (0.41 ms p99) | **292,421 (0.35 ms p99)** |
| Median Peak RSS | 23.4 MiB | 26.7 MiB | 83.7 MiB | **76.2 MiB** |
| Mailbox `.wasm` Size | — | — | 13.86 MiB | **12.56 MiB** |

On `laravel-wasi-server`, both stacks outperform native on every endpoint. Under identical `.web()` middleware, Topcoat `#[procedure]` (`71,333 req/s`, `1.29 ms` p99) closely matches Inertia `POST /increment` (`74,707 req/s`, `1.30 ms` p99), and on full-page SSR Topcoat leads all four stacks (**2.64×–2.83×** native Topcoat, **1.65×–1.72×** native Inertia, and **1.21×–1.33×** `laravel-wasi-server` + Inertia) with smaller `.wasm` binaries and lower RSS. See `benchmarks/topcoat/README.md` for standard `laravel-wasi-host` reference numbers and reproduction commands.

## WASI Preview 3 vs Preview 2 on `laravel-wasi-host` (Wasmtime 51)

Measured on the same 8-vCPU Linux x86_64 host (4 server CPUs `0-3`, 4 client CPUs `4-7`, `oha`, 64 connections, 1 s warmup + 3 s measurement, median of 3 rotated rounds, `--requests-per-instance 20000`, `--concurrent-requests 64`, zero errors/non-200) comparing `benchmarks/compare` (WASI 0.2) vs `benchmarks/compare/spin-p3` (WASI 0.3 using `laravel-wasi-p3`, `talc` v5, and `-C target-feature=+simd128`) across `--concurrent-per-instance` multiplexing levels:

| Endpoint | `host-p2` (`conc=1`) | `host-p3` (`conc=1`) | `host-p3` (`conc=8`) | `host-p3` (`conc=16`, default) |
|---|---:|---:|---:|---:|
| `GET /` (SSR + session) | 14,229 (9.05 ms) | 15,271 (9.60 ms) | **17,017 (8.78 ms)** | 15,861 (8.86 ms) |
| `GET /about` (SSR + session) | 14,511 (8.57 ms) | **16,129** (9.41 ms) | 15,954 (8.67 ms) | 15,993 (**8.28 ms**) |
| `Inertia nav` (`X-Inertia: true`) | 21,193 (6.66 ms) | 21,876 (6.39 ms) | 21,137 (6.65 ms) | **22,235 (6.12 ms)** |
| `POST /api/increment_count` | **46,079 (2.96 ms)** | 30,014 (5.10 ms) | 33,508 (4.18 ms) | 38,349 (3.32 ms) |
| `GET /api/hello` | **58,352 (2.32 ms)** | 48,666 (2.83 ms) | 54,281 (2.55 ms) | 54,718 (2.56 ms) |
| Median Peak RSS | 164.6 MiB | 124.1 MiB | 124.6 MiB | **123.1 MiB** |

With `--concurrent-per-instance 16` and lazy WASI 0.3 body-timeout arming (`monotonic_clock::wait_for` only created when a body read actually blocks), WASI Preview 3 beats WASI Preview 2 on all three full-page/Inertia routes (**+11.5%** `GET /`, **+10.2%** `GET /about`, **+4.9%** Inertia nav) with lower p99 latency and **25.2% lower peak RSS** (`123.1 MiB` vs `164.6 MiB`), while lifting `POST /api/increment_count` to **38,349 req/s** (`3.32 ms` p99, **+27.8%** over unmultiplexed `conc=1`) and `GET /api/hello` by **+12.4%** (`54,718` vs `48,666`). Sub-millisecond API routes still carry ~5–10 µs of Wasmtime 51 P3 async future/stream overhead relative to P2.

## Post-Optimization 3-Way Comparison (Mailbox v2 vs WASI 0.2 vs WASI 0.3)

After landing the middleware, cryptography, WASI adapter, and host hot-path optimizations (`laravel-wasi/rust-framework#31` + `laravel-wasi/laravel-wasi#68` — synchronous `SpoofMethods`, `EncryptCookies`, and read-only `PreventRequestForgery` fast paths; pre-expanded AES key schedules and pre-keyed HMAC-SHA256; zero-`serde_json` cookie payload assembly; 4 KiB Wasm CSPRNG entropy pool; single-pass `QueuedCookies` encryption; sync-first WASI 0.2/0.3 router dispatch; and `host/core` semaphore/timer/peer-header fast paths), measured on the same 8-vCPU host (4 server CPUs `0-3`, 4 client CPUs `4-7`, `oha`, 64 connections, 1 s warmup + 3 s measurement, median of 3 rotated rounds, zero errors / 100% HTTP 200):

| Endpoint | `laravel-wasi-server` (Mailbox v2) | `laravel-wasi-host` WASI 0.2 (`conc=1`) | `laravel-wasi-host` WASI 0.3 (`conc=16`) |
|---|---:|---:|---:|
| `GET /` (SSR + session) | **49,052 (2.18 ms)** | 17,216 (7.15 ms) | 21,223 (6.16 ms) |
| `GET /about` (SSR + session) | **56,116 (1.92 ms)** | 18,424 (6.30 ms) | 18,964 (7.33 ms) |
| `Inertia nav` (`X-Inertia: true`) | **71,635 (1.26 ms)** | 28,939 (4.64 ms) | 24,248 (5.70 ms) |
| `POST /api/increment_count` | **209,394 (0.54 ms)** | 62,215 (2.10 ms) | 40,791 (3.20 ms) |
| `GET /api/hello` | **247,998 (0.48 ms)** | 74,841 (1.71 ms) | 62,864 (2.08 ms) |
| Median Peak RSS | **92.3 MiB** | 170.8 MiB | 123.6 MiB |

