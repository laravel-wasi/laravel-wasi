# Topcoat vs Inertia Benchmark (`benchmarks/topcoat`)

Same-run, apples-to-apples benchmark comparing `benchmarks/compare` (Laravel Rust + Inertia) against an equivalent Topcoat Rust SSR application (`benchmarks/topcoat`, using `laravel-wasi-topcoat`) on both native Linux and `laravel-wasi-server` (custom Wasmtime mailbox + `host-crypto` AES-NI/SHA-NI host), as well as standard WASI 0.2 (`laravel-wasi-host`).

## Setup

- **Hardware / pinning:** 4 server CPUs (`taskset -c 0-3`, `TOKIO_WORKER_THREADS=4` / `--threads 4`), 4 client CPUs (`taskset -c 4-7`)
- **Load generator:** `oha 1.12.1` (`-w` wait for in-flight requests, strict zero-error check), concurrency `64`, `2s` warmup + `5s` measurement per endpoint, `3` rotated rounds (medians reported below)
- **App parity:**
  - `GET /` — Counter page (`.web()` middleware: Inertia JSON-prop HTML shell vs Topcoat full Rust SSR HTML + `#[shard]` + `Signal`)
  - `GET /about` — About page (`.web()` middleware)
  - `POST increment (web)` — Inertia `POST /increment` vs Topcoat `POST /_topcoat/runtime/procedures/<id>` (both through Laravel `.web()` middleware: `EncryptCookies` + `StartSession` + `VerifyCsrfToken`)
  - `POST increment (api)` — `POST /api/increment_count` on both apps (Laravel `.api()` middleware, stateless)
  - `GET /api/hello` — Laravel JSON control endpoint (`{"message":"Hello, World!"}`)

## Measured Results — Custom Host (`laravel-wasi-server`, Median of 3 Rotated Rounds)

| Endpoint | Native Inertia | Native Topcoat | `laravel-wasi-server` + Inertia | `laravel-wasi-server` + Topcoat |
|---|---:|---:|---:|---:|
| `GET /` (page, `.web()`) | 39,847 req/s (`3.03ms` p99) | 24,913 req/s (`5.16ms` p99) | 54,383 req/s (`1.72ms` p99) | **65,749 req/s** (`1.99ms` p99) |
| `GET /about` (page, `.web()`) | 43,863 req/s (`2.67ms` p99) | 26,717 req/s (`4.86ms` p99) | 56,720 req/s (`1.88ms` p99) | **75,555 req/s** (`1.28ms` p99) |
| `POST increment` (`.web()`) | 54,465 req/s (`2.51ms` p99) | 49,491 req/s (`2.81ms` p99) | **74,707 req/s** (`1.30ms` p99) | 71,333 req/s (**`1.29ms` p99**) |
| `POST increment` (`.api()`) | 150,613 req/s (`0.84ms` p99) | 128,945 req/s (`1.02ms` p99) | 181,367 req/s (`0.58ms` p99) | **183,176 req/s** (`0.46ms` p99) |
| `GET /api/hello` (`.api()`) | 224,346 req/s (`0.54ms` p99) | 203,495 req/s (`0.57ms` p99) | 276,114 req/s (`0.41ms` p99) | **292,421 req/s** (`0.35ms` p99) |
| Median Peak RSS | 23.4 MiB | 26.7 MiB | 83.7 MiB | **76.2 MiB** |
| Artifact Size | 29.35 MiB | 32.01 MiB | 13.86 MiB `.wasm` | **12.56 MiB** `.wasm` |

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
   - `laravel-wasi-server` + Topcoat hits **65,749 req/s** on `GET /` (**2.64×** native Topcoat, **1.65×** native Inertia, **1.21×** `laravel-wasi-server` + Inertia) and **75,555 req/s** on `GET /about` (**2.83×** native Topcoat, **1.72×** native Inertia, **1.33×** `laravel-wasi-server` + Inertia).
   - `laravel-wasi-server` + Inertia beats native Inertia across all 5 endpoints (`1.20×`–`1.37×`).
2. **Zero middleware clash between Laravel and Topcoat:** Under identical `.web()` middleware (`EncryptCookies`, `StartSession`, `VerifyCsrfToken`), Topcoat `#[procedure]` (`71,333 req/s`, `1.29 ms` p99) closely matches Inertia `POST /increment` (`74,707 req/s`, `1.30 ms` p99). Under `.api()` middleware, both hit `181k–183k req/s` (`POST /api/increment_count`) and `276k–292k req/s` (`GET /api/hello`).
3. **Smaller `.wasm` and lower RSS with Topcoat:** `12.56 MiB` vs `13.86 MiB` mailbox `.wasm` (`76.2 MiB` vs `83.7 MiB` RSS) because Topcoat compiles `view!` macros directly to Rust without `minijinja` or `inertia-laravel-rust`.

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
