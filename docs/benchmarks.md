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
