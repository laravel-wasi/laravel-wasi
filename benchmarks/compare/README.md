# Cross-runtime baseline comparison (`laravel-rust` vs `laravel-wasi`)

Port of [`leptos_wasi/benchmarks/compare`](https://github.com/codeitlikemiley/leptos_wasi/tree/ultra/benchmarks/compare) to Laravel Rust (`laravel-rust` v0.2.0) with Inertia (`inertia-laravel-rust`), measured with the same `oha` methodology so future performance work has an apples-to-apples baseline against unmodified upstream `laravel-rust`.

## Runtimes compared

| Label | What it runs |
|---|---|
| `laravel-rust` | Unmodified upstream [`laravel/rust-framework` `v0.2.0`](https://github.com/laravel/rust-framework/tree/v0.2.0) compiled natively (`upstream/src/main.rs`) |
| `laravel-wasi` | `laravel-wasi-host` serving our `wasm32-wasip2` component (`src/lib.rs`, `--requests-per-instance 20000`) |
| `wasmtime` | `wasmtime serve` serving the same `wasm32-wasip2` component (`--max-instance-reuse-count 20000`) |
| `spin` | Fermyon `spin up` serving the same `wasm32-wasip2` component (`spin.toml`) |
| `workerd` | Cloudflare Workers (`wrangler dev`) serving the `wasm32-unknown-unknown` bundle (`workers/`) |

*(Our `laravel-wasi` fork compiled natively on x86-64 performs within ~1% of unmodified upstream `laravel-rust` because all WASI additions are gated behind `#[cfg(target_arch = "wasm32")]`.)*

## Shared application & endpoints

One Laravel + Inertia application (`upstream/src/main.rs` for unmodified upstream `laravel-rust`, `src/lib.rs` for `wasm32-wasip2` and Workers):

| Endpoint | Request | Expected | Equivalent in `leptos_wasi` |
|---|---|---|---|
| `counter page` | `GET /` | `200`, Inertia HTML with `"component":"Counter"` | `GET /` (SSR counter page) |
| `about page` | `GET /about` | `200`, Inertia HTML with `"component":"About"` | `GET /about` (SSR about page) |
| `inertia nav` | `GET /about` (`X-Inertia: true`, `X-Inertia-Version: bench-v1`) | `200`, Inertia JSON `{"component":"About",...}` | `GET /about` (`Islands-Router: true`) |
| `get_count` | `POST /api/get_count` (`application/x-www-form-urlencoded`) | `200`, `0` | `POST /api/get_count` |
| `increment_count` | `POST /api/increment_count` (`current=41&operation_id=bench`) | `200`, `42` | `POST /api/increment_count` |
| `hello (GET json)` | `GET /api/hello` | `200`, `{"message":"Hello, World!"}` | `GET /api/hello` |
| `static counter.js` | `GET /pkg/counter.js` | `200`, JS containing `initCounter` | `GET /pkg/counter.js` |

## Run it

```sh
./build.sh
python3 bench.py --oha /path/to/oha --output results/local-4cpu
python3 bench.py --oha /path/to/oha --server-cpus 0 --concurrency 16 --include-workerd --output results/local-1cpu
python3 summarize.py results/local-4cpu/measurements.csv
python3 summarize.py results/local-1cpu/measurements.csv
```

`bench.py` pins each server to `--server-cpus` (with `TOKIO_WORKER_THREADS` equal to server CPU count) and `oha` to `--client-cpus` (`4-7`), verifies HTTP 200 and expected body substring on every endpoint before loading, then runs a 2 s warmup and an 8 s measurement per endpoint across 3 rotated rounds. Any run with errors or a non-200 status is rejected.

## Baseline results

8-CPU x86-64 Linux VM, `rustc 1.100.0`, `wasmtime 51.0.0`, `spin 4.3.0`, `wrangler 4.171.0` (`workerd`), `oha 1.17.0`, `opt-level = 3`, `lto = "thin"`, median of 3 rotated rounds (`bench.py`), **req/s (p99)**.

### 4 server CPUs (`0-3`), 64 connections

| Endpoint | laravel-rust | laravel-wasi | wasmtime | spin |
|---|---:|---:|---:|---:|
| counter page | 20,170 (5.99 ms) | 9,869 (12.88 ms) | 10,324 (13.03 ms) | 1,250 (99.37 ms) |
| about page | 21,060 (5.77 ms) | 9,491 (14.03 ms) | 10,782 (12.22 ms) | 1,252 (96.39 ms) |
| inertia nav | 28,519 (4.38 ms) | 10,875 (12.33 ms) | 12,605 (10.44 ms) | 1,343 (90.85 ms) |
| get_count | 114,028 (1.13 ms) | 24,803 (5.38 ms) | 28,768 (4.57 ms) | 1,480 (82.53 ms) |
| increment_count | 82,897 (1.68 ms) | 22,328 (5.28 ms) | 24,372 (5.36 ms) | 1,459 (82.89 ms) |
| hello (GET json) | 143,756 (0.92 ms) | 27,474 (4.80 ms) | 33,814 (3.81 ms) | 1,509 (79.99 ms) |
| static counter.js | 34,480 (3.67 ms) | 12,723 (10.25 ms) | 15,012 (8.49 ms) | 1,362 (88.84 ms) |

Peak RSS (4 CPUs): `laravel-rust` 24.4 MiB, `laravel-wasi` 146.4 MiB, `wasmtime` 149.0 MiB, `spin` 531.3 MiB.

### 1 server CPU (`0`), 16 connections

| Endpoint | laravel-rust | laravel-wasi | wasmtime | spin | workerd |
|---|---:|---:|---:|---:|---:|
| counter page | 5,456 (3.35 ms) | 2,436 (11.85 ms) | 2,759 (10.48 ms) | 382 (59.60 ms) | 263 (104.28 ms) |
| about page | 5,912 (3.93 ms) | 2,532 (10.63 ms) | 2,863 (10.08 ms) | 379 (60.00 ms) | 284 (98.35 ms) |
| inertia nav | 8,374 (2.95 ms) | 2,945 (9.17 ms) | 3,366 (8.10 ms) | 408 (54.99 ms) | 309 (116.39 ms) |
| get_count | 31,353 (0.72 ms) | 6,607 (4.75 ms) | 7,817 (3.51 ms) | 465 (47.70 ms) | 313 (100.57 ms) |
| increment_count | 26,001 (0.91 ms) | 5,980 (4.40 ms) | 6,415 (4.23 ms) | 452 (50.15 ms) | 312 (121.29 ms) |
| hello (GET json) | 45,186 (0.54 ms) | 7,779 (3.53 ms) | 8,214 (3.51 ms) | 463 (48.72 ms) | 337 (125.26 ms) |
| static counter.js | 10,517 (2.02 ms) | 3,425 (8.33 ms) | 3,925 (7.38 ms) | 412 (54.16 ms) | 324 (128.34 ms) |

Peak RSS (1 CPU): `laravel-rust` 20.6 MiB, `laravel-wasi` 85.1 MiB, `wasmtime` 86.2 MiB, `spin` 167.2 MiB, `workerd` 1,818.0 MiB.

Raw data: `results/4cpu/measurements.csv`, `results/1cpu/measurements.csv`.

### Artifact sizes (`opt-level = 3`, `lto = "thin"`)

| Artifact | Raw | Gzip (`-9`) |
|---|---:|---:|
| `laravel-rust` (`laravel-rust-bench-upstream`) | 29.34 MiB | 9.81 MiB |
| `laravel-wasi` component (`laravel-wasi-bench-compare.wasm`) | 18.16 MiB | 5.17 MiB |
| `laravel-wasi-host` | 49.50 MiB | 14.15 MiB |
| `workerd` (`index_bg.wasm`) | 12.81 MiB | 4.03 MiB |

## Runtime notes & baseline hotspots

- **`laravel-wasi` vs `laravel-rust` (`wasmtime` alongside)**: Both `laravel-wasi` (`laravel-wasi-host`) and `wasmtime` (`wasmtime serve`) run with 20,000 requests per instance. Today `laravel-wasi` is **2.0×–2.6× slower** than upstream `laravel-rust` on Inertia pages and **3.7×–5.2× slower** on small JSON/form API endpoints, mainly due to per-request WASI HTTP component-model marshaling, per-request Tokio current-thread runtime entry, and lack of a host static-asset fast path (`static counter.js` currently traverses the guest). `laravel-wasi-host` is also ~10–20% behind raw `wasmtime serve` due to extra per-request host work (concurrency semaphore, timeout wrapper, request/response buffering).
- **`spin` (4.3.0, WASIp2)**: Instantiates a fresh component per request under WASIp2 (1,250–1,509 req/s on 4 CPUs). Moving to WASIp3 (`wasi:http/handler@0.3.2`) with instance reuse is the primary Spin lever.
- **`workerd` (`wrangler dev`)**: 263–337 req/s on 1 CPU with RSS growing to 1.8 GiB across a round because `laravel_workers_entry::handle` currently rebuilds `laravel::__workers::router(...)` per request (plus `wrangler dev`'s local proxy overhead). Caching the router once per isolate and avoiding per-request `ApplicationBuilder` reconstruction is the single largest Workers win.
- **Wasmer/WASIX**: Not benchmarked; blocked on `wasix-org/rust` MSRV (`1.97` vs `1.99`), `getrandom`, and upstream `tokio`/`mio`/`socket2` networking (see [`docs/wasmer-wasix.md`](../../docs/wasmer-wasix.md)).
- **Kubernetes / OCI**: `laravel-wasi package oci` packages `laravel-wasi-host` into an OCI image (see [`docs/targets.md`](../../docs/targets.md)); in-cluster K8s measurements are out of scope for single-VM loopback baselines.
