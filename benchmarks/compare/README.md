# Cross-runtime benchmark comparison (`laravel-rust` vs `laravel-wasi`)

Port of [`leptos_wasi/benchmarks/compare`](https://github.com/codeitlikemiley/leptos_wasi/tree/ultra/benchmarks/compare) to Laravel Rust (`laravel-rust` v0.2.0) with Inertia (`inertia-laravel-rust`), measured with the same `oha` methodology so every optimization is verified apples-to-apples against unmodified upstream `laravel-rust`.

## Latest Results: `laravel-wasi` Beats Native `laravel-rust` (7/7 Endpoints)

4 server CPUs (`0-3`), 4 client CPUs (`4-7`), 64 connections, 3 rotated rounds, median throughput and p99 latency, `--no-epoch --max-instance-reuse-count 0` (using `host/server` with per-guest OS-seeded ChaCha20 CSPRNG + opt-in native AES-NI/SHA-NI `host-crypto` imports + in-RAM static assets + `lto = "fat"`):

| Endpoint | Native `laravel-rust` | `laravel-wasi` | Ratio | Native p99 | `laravel-wasi` p99 |
|---|---:|---:|---:|---:|---:|
| `counter` (`GET /`) | 19,241 req/s | **21,466 req/s** | **1.12×** | 6.16 ms | **5.05 ms** |
| `about` (`GET /about`) | 19,332 req/s | **21,990 req/s** | **1.14×** | 6.21 ms | **5.39 ms** |
| `inertia_nav` (`GET /about` Inertia) | 29,070 req/s | **30,484 req/s** | **1.05×** | 4.05 ms | **3.71 ms** |
| `get_count` (`POST /api/get_count`) | 108,915 req/s | **138,282 req/s** | **1.27×** | 1.21 ms | **0.86 ms** |
| `increment_count` (`POST /api/increment_count`) | 82,745 req/s | **88,803 req/s** | **1.07×** | 1.59 ms | **1.18 ms** |
| `hello` (`GET /api/hello`) | 122,302 req/s | **154,933 req/s** | **1.27×** | 1.11 ms | **0.83 ms** |
| `static_js` (`GET /pkg/counter.js`) | 34,490 req/s | **347,603 req/s** | **10.08×** | 3.41 ms | **3.11 ms** |

**What changed to beat native:**
- **Thread-pinned server (`host/server`)**: share-nothing per-CPU `SO_REUSEPORT` workers with a zero-host-call Mailbox v2 shared-memory ABI (`mailbox/`), Wasmtime 51 pooling allocator, in-RAM static asset serving, `+simd128`, and `talc` v5 Wasm allocator.
- **Hardware-accelerated host crypto (`host-crypto`)**: per-guest OS-seeded `ChaCha20Rng` CSPRNG, cached Wasm `"memory"`/`"cabi_realloc"` exports, and native AES-NI / SHA-NI host imports (`laravel:crypto`) for Laravel's `EncryptCookies` and `StartSession` hot path (with pure-Rust fallback on Spin and Cloudflare Workers).

## Runtimes compared

| Label | What it runs |
|---|---|
| `laravel-rust` | Unmodified upstream [`laravel/rust-framework` `v0.2.0`](https://github.com/laravel/rust-framework/tree/v0.2.0) compiled natively (`upstream/src/main.rs`) |
| `laravel-wasi` (`host/server`) | `laravel-wasi-server` (`host/server/`) serving the Mailbox v2 core Wasm module (`mailbox/`, `host-crypto`, in-RAM static assets) |
| `laravel-wasi (WASI 0.2)` | `laravel-wasi-host` serving our `wasm32-wasip2` component (`src/lib.rs`, `--requests-per-instance 20000`) |
| `wasmtime` | `wasmtime serve` serving the same `wasm32-wasip2` component (`--max-instance-reuse-count 20000`) |
| `spin-p3` | Fermyon `spin up` (4.3.0) serving the WASIp3 (`wasi:http/handler@0.3.2`) component (`spin-p3/`, `--max-instance-reuse-count 20000`) |
| `workerd` | Direct `workerd serve` serving the `wasm32-unknown-unknown` bundle (`workers/`, cached Axum router per isolate) |

*(Our `laravel-wasi` fork compiled natively on x86-64 performs within ~1% of unmodified upstream `laravel-rust` because all WASI additions are gated behind `#[cfg(target_arch = "wasm32")]`.)*

## Shared application & endpoints

One Laravel + Inertia application (`upstream/src/main.rs` for unmodified upstream `laravel-rust`, `mailbox/src/lib.rs` for `host/server`, `src/lib.rs` for `wasm32-wasip2` and Workers, `spin-p3/src/lib.rs` for Spin WASIp3):

| Endpoint | Request | Expected | Equivalent in `leptos_wasi` |
|---|---|---|---|
| `counter` | `GET /` | `200`, Inertia HTML with `"component":"Counter"` | `GET /` (SSR counter page) |
| `about` | `GET /about` | `200`, Inertia HTML with `"component":"About"` | `GET /about` (SSR about page) |
| `inertia_nav` | `GET /about` (`X-Inertia: true`, `X-Inertia-Version: bench-v1`) | `200`, Inertia JSON `{"component":"About",...}` | `GET /about` (`Islands-Router: true`) |
| `get_count` | `POST /api/get_count` (`application/x-www-form-urlencoded`) | `200`, `0` | `POST /api/get_count` |
| `increment_count` | `POST /api/increment_count` (`current=41&operation_id=bench`) | `200`, `42` | `POST /api/increment_count` |
| `hello` | `GET /api/hello` | `200`, `{"message":"Hello, World!"}` | `GET /api/hello` |
| `static_js` | `GET /pkg/counter.js` | `200`, JS containing `initCounter` | `GET /pkg/counter.js` |

## Run it

```sh
./build.sh
python3 bench.py --oha /path/to/oha --output results/local-4cpu
python3 bench.py --oha /path/to/oha --server-cpus 0 --concurrency 16 --include-workerd --output results/local-1cpu
python3 summarize.py results/local-4cpu/measurements.csv
python3 summarize.py results/local-1cpu/measurements.csv

# A/B regression check for host/server changes:
./ab-custom-host.sh <baseline-bin> <candidate-bin>
```

`bench.py` pins each server to `--server-cpus` (with `TOKIO_WORKER_THREADS` equal to server CPU count) and `oha` to `--client-cpus` (`4-7`), verifies HTTP 200 and expected body substring on every endpoint before loading, then runs a warmup and measurement window per endpoint across 3 rotated rounds. Any run with errors or a non-200 status is rejected.

## Full Cross-Runtime Matrix (Pre-`host-crypto` Snapshot)

Measured on an 8-CPU x86-64 Linux VM (`rustc 1.100.0`, `wasmtime 51.0.0`, `spin 4.3.0`, `workerd`, `oha 1.17.0`, median of 3 rotated rounds, **req/s (p99)**):

### 4 server CPUs (`0-3`), 64 connections

| Endpoint | `laravel-rust` | `laravel-wasi` (pre-`host-crypto`) | `laravel-wasi (WASI 0.2)` | `wasmtime` | `spin-p3` |
|---|---:|---:|---:|---:|---:|
| `counter` (`GET /`) | 19,433 (6.25 ms) | 17,023 (7.04 ms) | 10,900 (11.65 ms) | 11,276 (11.88 ms) | 7,672 (16.99 ms) |
| `about` (`GET /about`) | 20,161 (6.11 ms) | 17,778 (6.90 ms) | 10,570 (12.40 ms) | 11,578 (11.67 ms) | 7,783 (16.89 ms) |
| `inertia_nav` (`GET /about` Inertia) | 28,533 (4.36 ms) | 22,584 (5.31 ms) | 12,783 (10.14 ms) | 13,696 (9.71 ms) | 8,469 (15.48 ms) |
| `get_count` (`POST /api/get_count`) | 113,466 (1.11 ms) | 129,060 (1.05 ms) | 27,909 (4.85 ms) | 31,403 (4.28 ms) | 14,183 (9.21 ms) |
| `increment_count` (`POST /api/increment_count`) | 85,320 (1.65 ms) | 76,884 (1.50 ms) | 24,650 (4.82 ms) | 25,815 (5.15 ms) | 12,068 (10.73 ms) |
| `hello` (`GET /api/hello`) | 138,580 (0.92 ms) | 153,903 (0.84 ms) | 32,440 (4.14 ms) | 43,255 (3.13 ms) | 16,137 (8.12 ms) |
| `static_js` (`GET /pkg/counter.js`) | 34,122 (3.65 ms) | 300,411 (3.17 ms) | 13,497 (9.80 ms) | 15,882 (8.38 ms) | 8,926 (14.99 ms) |

Peak RSS (4 CPUs): `laravel-rust` 23.8 MiB, `laravel-wasi` (`host/server`) 64.1 MiB, `laravel-wasi (WASI 0.2)` 133.9 MiB, `wasmtime` 137.6 MiB, `spin-p3` 192.3 MiB.

### 1 server CPU (`0`), 16 connections

| Endpoint | `laravel-rust` | `laravel-wasi` (pre-`host-crypto`) | `laravel-wasi (WASI 0.2)` | `wasmtime` | `spin-p3` | `workerd` |
|---|---:|---:|---:|---:|---:|---:|
| `counter` (`GET /`) | 5,530 (3.74 ms) | 4,613 (3.99 ms) | 2,816 (9.12 ms) | 3,211 (7.56 ms) | 1,962 (14.88 ms) | 1,911 (26.15 ms) |
| `about` (`GET /about`) | 5,712 (3.85 ms) | 4,606 (4.20 ms) | 2,878 (8.60 ms) | 3,274 (8.62 ms) | 1,959 (14.73 ms) | 2,303 (25.51 ms) |
| `inertia_nav` (`GET /about` Inertia) | 8,539 (2.46 ms) | 6,260 (3.13 ms) | 3,408 (7.93 ms) | 3,845 (7.69 ms) | 2,268 (12.78 ms) | 2,589 (12.23 ms) |
| `get_count` (`POST /api/get_count`) | 38,450 (0.63 ms) | 38,064 (0.62 ms) | 8,742 (3.27 ms) | 9,027 (3.20 ms) | 3,619 (6.81 ms) | 5,885 (3.63 ms) |
| `increment_count` (`POST /api/increment_count`) | 26,637 (0.88 ms) | 23,682 (0.98 ms) | 7,300 (3.69 ms) | 7,371 (3.89 ms) | 3,346 (7.05 ms) | 4,620 (4.87 ms) |
| `hello` (`GET /api/hello`) | 46,093 (0.53 ms) | 43,289 (0.53 ms) | 9,012 (2.98 ms) | 11,665 (2.51 ms) | 4,250 (5.41 ms) | 6,216 (3.19 ms) |
| `static_js` (`GET /pkg/counter.js`) | 10,717 (2.07 ms) | 115,912 (0.21 ms) | 3,710 (7.81 ms) | 4,315 (6.47 ms) | 2,300 (7.90 ms) | 2,980 (6.05 ms) |

Peak RSS (1 CPU): `laravel-rust` 20.8 MiB, `laravel-wasi` (`host/server`) 58.0 MiB, `laravel-wasi (WASI 0.2)` 81.3 MiB, `wasmtime` 77.8 MiB, `spin-p3` 162.2 MiB, `workerd` 403.9 MiB.

*(Historical pre-optimization baseline CSVs remain archived in `results/4cpu/measurements.csv`, `results/1cpu/measurements.csv`, `results/ultra-4cpu/measurements.csv`, and `results/ultra-1cpu/measurements.csv`; see [`docs/benchmarks.md`](../../docs/benchmarks.md) for the full progression.)*
