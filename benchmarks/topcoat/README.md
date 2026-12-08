# Topcoat vs Inertia Benchmark (`benchmarks/topcoat`)

Same-run, apples-to-apples benchmark comparing `benchmarks/compare` (Laravel Rust + Inertia) against an equivalent Topcoat Rust SSR application (`benchmarks/topcoat`, using `laravel-wasi-topcoat`) on both native Linux and `laravel-wasi-server` (custom Wasmtime mailbox + `host-crypto` AES-NI/SHA-NI host), as well as standard WASI 0.2 (`laravel-wasi-host`).

## Setup

- **Hardware / pinning:** 4 server CPUs (`taskset -c 0-3`, `TOKIO_WORKER_THREADS=4` / `--threads 4`), 4 client CPUs (`taskset -c 4-7`)
- **Load generator:** `oha 1.12.1`, concurrency `64`, `2s` warmup + `5s` measurement per endpoint, `3` rotated rounds (medians reported below)
- **App parity:**
  - `GET /` — Counter page (Inertia JSON-prop HTML shell vs Topcoat full Rust SSR HTML + `#[shard]` + `Signal`)
  - `GET /about` — About page
  - `POST increment` — Inertia `POST /api/increment_count` (API middleware, no session/CSRF) vs Topcoat `POST /_topcoat/runtime/procedures/<id>` (full `web` middleware: `EncryptCookies` + `StartSession` + `VerifyCsrfToken`)
  - `GET /api/hello` — Laravel JSON control endpoint (`{"message":"Hello, World!"}`)

## Measured Results — Custom Host (`laravel-wasi-server`, Median of 3 Rotated Rounds)

| Endpoint | Native Inertia | Native Topcoat | `laravel-wasi-server` + Inertia | `laravel-wasi-server` + Topcoat |
|---|---:|---:|---:|---:|
| `GET /` (page) | 37,756 req/s (`3.24ms` p99) | 24,155 req/s (`5.00ms` p99) | 49,856 req/s (`2.75ms` p99) | **56,617 req/s** (`2.38ms` p99) |
| `GET /about` (page) | 34,265 req/s (`4.05ms` p99) | 26,511 req/s (`4.78ms` p99) | 51,421 req/s (`2.41ms` p99) | **70,924 req/s** (`1.44ms` p99) |
| `POST increment` | 132,200 req/s (`1.02ms` p99) | 49,208 req/s (`2.72ms` p99) | **157,512 req/s** (`0.54ms` p99) | 68,416 req/s (`1.95ms` p99) |
| `GET /api/hello` (control) | 204,459 req/s (`0.60ms` p99) | 194,142 req/s (`0.62ms` p99) | **248,019 req/s** (`0.46ms` p99) | 242,576 req/s (`0.43ms` p99) |
| Median Peak RSS | 23.3 MiB | 26.6 MiB | 83.7 MiB | **76.7 MiB** |
| Artifact Size | 29.35 MiB | 32.12 MiB | 13.86 MiB `.wasm` | **12.63 MiB** `.wasm` |

## Standard WASI 0.2 Component Host (`laravel-wasi-host`, Reference)

| Endpoint | `laravel-wasi-host` + Inertia | `laravel-wasi-host` + Topcoat |
|---|---:|---:|
| `GET /` (page) | 15,505 req/s (`8.28ms` p99) | **24,689 req/s** (`5.79ms` p99) |
| `GET /about` (page) | 14,978 req/s (`8.48ms` p99) | **23,424 req/s** (`5.89ms` p99) |
| `POST increment` | 52,426 req/s (`2.59ms` p99) | 21,604 req/s (`7.09ms` p99) |
| `GET /api/hello` (control) | 71,946 req/s (`1.86ms` p99) | 71,601 req/s (`1.89ms` p99) |
| Warm Peak RSS | 168.2 MiB | **113.0 MiB** |
| `.wasm` Component Size | 18.63 MiB | **16.79 MiB** |

## Key Findings

1. **`laravel-wasi-server` beats native on every endpoint for both Inertia and Topcoat:**
   - `laravel-wasi-server` + Topcoat hits **56,617 req/s** on `GET /` (**2.34×** native Topcoat, **1.50×** native Inertia, **1.14×** `laravel-wasi-server` + Inertia) and **70,924 req/s** on `GET /about` (**2.68×** native Topcoat, **2.07×** native Inertia, **1.38×** `laravel-wasi-server` + Inertia).
   - `laravel-wasi-server` + Inertia beats native Inertia across all 4 endpoints (`1.19×`–`1.50×`).
2. **Smaller `.wasm` and lower RSS with Topcoat:** `12.63 MiB` vs `13.86 MiB` mailbox `.wasm` (`76.7 MiB` vs `83.7 MiB` RSS) because Topcoat compiles `view!` macros directly to Rust without `minijinja` or `inertia-laravel-rust`.
3. **Zero `/api/*` overhead:** `GET /api/hello` measures `242,576` vs `248,019 req/s` on `laravel-wasi-server`, confirming Topcoat mounted as the `web` fallback adds negligible cost to Laravel API routes.
4. **Interactive POST trade-off:** Topcoat `#[procedure]` requests pass through Laravel's `web` middleware (`EncryptCookies`, `StartSession`, `VerifyCsrfToken`), hitting `68,416 req/s` (`1.39×` native Topcoat), whereas `POST /api/increment_count` bypasses session/CSRF middleware (`157,512 req/s`).

## Reproducing

```bash
# Build laravel-wasi-server, native binaries, and Mailbox v2 Wasm modules
cargo build --release -p laravel-wasi-server --bin laravel-wasi-server
cargo build --release --manifest-path benchmarks/compare/Cargo.toml
cargo build --release --manifest-path benchmarks/topcoat/Cargo.toml

WASI_SDK_PATH=.wasi-sdk \
CC_wasm32_wasip2="$WASI_SDK_PATH/bin/clang" \
AR_wasm32_wasip2="$WASI_SDK_PATH/bin/llvm-ar" \
CFLAGS_wasm32_wasip2="--sysroot=$WASI_SDK_PATH/share/wasi-sysroot" \
RUSTFLAGS="--cfg tokio_unstable -C target-feature=+simd128 -C link-arg=--skip-wit-component" \
  cargo build --release --target wasm32-wasip2 --manifest-path benchmarks/compare/mailbox/Cargo.toml

WASI_SDK_PATH=.wasi-sdk \
CC_wasm32_wasip2="$WASI_SDK_PATH/bin/clang" \
AR_wasm32_wasip2="$WASI_SDK_PATH/bin/llvm-ar" \
CFLAGS_wasm32_wasip2="--sysroot=$WASI_SDK_PATH/share/wasi-sysroot" \
RUSTFLAGS="--cfg tokio_unstable -C target-feature=+simd128 -C link-arg=--skip-wit-component" \
  cargo build --release --target wasm32-wasip2 --manifest-path benchmarks/topcoat/mailbox/Cargo.toml

# Run 3-round pinned comparison
python3 benchmarks/topcoat/bench.py --oha /tmp/oha --server-cpus 0-3 --client-cpus 4-7 --concurrency 64 --warmup 2 --duration 5 --rounds 3
```
