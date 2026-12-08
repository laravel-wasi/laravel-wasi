# Topcoat vs Inertia Benchmark (`benchmarks/topcoat`)

Same-run, apples-to-apples benchmark comparing `benchmarks/compare` (Laravel Rust + Inertia) against an equivalent Topcoat Rust SSR application (`benchmarks/topcoat`, using `laravel-wasi-topcoat`) on both native Linux and `wasm32-wasip2` (`laravel-wasi-host`).

## Setup

- **Hardware / pinning:** 4 server CPUs (`taskset -c 0-3`, `TOKIO_WORKER_THREADS=4`), 4 client CPUs (`taskset -c 4-7`)
- **Load generator:** `oha 1.12.1`, concurrency `64`, `2s` warmup + `5s` measurement per endpoint, `3` rotated rounds (medians reported below)
- **App parity:**
  - `GET /` — Counter page (Inertia JSON-prop HTML shell vs Topcoat full Rust SSR HTML + `#[shard]` + `Signal`)
  - `GET /about` — About page
  - `POST increment` — Inertia `POST /api/increment_count` (API middleware, no session/CSRF) vs Topcoat `POST /_topcoat/runtime/procedures/<id>` (full `web` middleware: `EncryptCookies` + `StartSession` + `VerifyCsrfToken`)
  - `GET /api/hello` — Laravel JSON control endpoint (`{"message":"Hello, World!"}`)

## Measured Results (Median of 3 Rotated Rounds)

| Endpoint | Native Inertia | Native Topcoat | WASI Inertia | WASI Topcoat |
|---|---:|---:|---:|---:|
| `GET /` (page) | 34,347 req/s (`1.81ms` p50 / `4.04ms` p99) | 24,876 req/s (`2.53ms` p50 / `4.82ms` p99) | 15,505 req/s (`4.04ms` p50 / `8.28ms` p99) | **24,689 req/s** (`2.51ms` p50 / `5.79ms` p99) |
| `GET /about` (page) | 36,775 req/s (`1.70ms` p50 / `3.69ms` p99) | 27,094 req/s (`2.29ms` p50 / `4.55ms` p99) | 14,978 req/s (`4.18ms` p50 / `8.48ms` p99) | **23,424 req/s** (`2.68ms` p50 / `5.89ms` p99) |
| `POST increment` | 135,677 req/s (`0.45ms` p50 / `0.97ms` p99) | 44,898 req/s (`1.35ms` p50 / `3.03ms` p99) | 52,426 req/s (`1.20ms` p50 / `2.59ms` p99) | 21,604 req/s (`2.85ms` p50 / `7.09ms` p99) |
| `GET /api/hello` (control) | 198,288 req/s (`0.31ms` p50 / `0.66ms` p99) | 184,773 req/s (`0.33ms` p50 / `0.67ms` p99) | 71,946 req/s (`0.87ms` p50 / `1.86ms` p99) | 71,601 req/s (`0.87ms` p50 / `1.89ms` p99) |
| Warm Peak RSS (steady-state) | 23.7 MiB | 26.7 MiB | 168.2 MiB | **113.0 MiB** *(cold JIT round 1: 434.7 MiB)* |
| Artifact Size | 29.35 MiB | 32.12 MiB | 18.63 MiB `.wasm` | **16.79 MiB** `.wasm` |

## Key Findings

1. **On WASI (`wasm32-wasip2`), Topcoat Rust SSR is 1.56×–1.59× faster than Inertia on HTML page routes** (`24,689` vs `15,505 req/s` on `/`), nearly matching native Topcoat (`24,876 req/s`). Compiled Rust `view!` macros avoid MiniJinja template interpretation and Inertia's JSON-in-HTML double serialization inside Wasm.
2. **Smaller Wasm module and lower warm RSS on WASI:** `wasi-topcoat` produces a 10% smaller `.wasm` (`16.79 MiB` vs `18.63 MiB`, no `minijinja`/`inertia-laravel-rust`) and uses 33% less steady-state RSS (`113.0 MiB` vs `168.2 MiB` once Wasmtime's Cranelift compilation cache is warm).
3. **Zero `/api/*` overhead:** `GET /api/hello` measures `71,601` vs `71,946 req/s` on WASI, confirming Topcoat mounted as the `web` fallback adds zero cost to Laravel API routes.
4. **Interactive POST trade-off:** Topcoat `#[procedure]` requests pass through Laravel's `web` middleware (`EncryptCookies`, `StartSession`, `VerifyCsrfToken`), whereas `POST /api/increment_count` bypasses session/CSRF middleware — explaining the throughput gap on `POST increment`.
5. **Native trade-off:** On native Linux, client-only Inertia (`34,347 req/s`) is 1.38× faster than Topcoat SSR (`24,876 req/s`) because client-only Inertia delegates HTML rendering to the browser, whereas Topcoat renders full HTML on the server without needing a Node.js SSR sidecar.

## Reproducing

```bash
# Build native + wasm32-wasip2 release artifacts and laravel-wasi-host
cargo build --release --bin laravel-wasi-host
cargo build --release --manifest-path benchmarks/compare/Cargo.toml
cargo build --release --manifest-path benchmarks/topcoat/Cargo.toml
RUSTFLAGS="--cfg tokio_unstable" cargo build --release --target wasm32-wasip2 --manifest-path benchmarks/compare/Cargo.toml
RUSTFLAGS="--cfg tokio_unstable" cargo build --release --target wasm32-wasip2 --manifest-path benchmarks/topcoat/Cargo.toml

# Run 3-round pinned comparison
python3 benchmarks/topcoat/bench.py --oha /tmp/oha --server-cpus 0-3 --client-cpus 4-7 --concurrency 64 --warmup 2 --duration 5 --rounds 3
```
