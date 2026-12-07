# Cross-runtime baseline comparison (`laravel-wasi` + Inertia)

Port of [`leptos_wasi/benchmarks/compare`](https://github.com/codeitlikemiley/leptos_wasi/tree/ultra/benchmarks/compare) to Laravel Rust (`laravel-rust` v0.2.0) with Inertia (`inertia-laravel-rust`), measured with the same `oha` methodology so future performance work has an apples-to-apples baseline.

## Shared application & endpoints

One Laravel + Inertia application (`src/lib.rs`) compiled for native, `wasm32-wasip2`, and Cloudflare Workers (`wasm32-unknown-unknown`):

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
python3 bench.py --oha /path/to/oha --output results/4cpu
python3 bench.py --oha /path/to/oha --server-cpus 0 --concurrency 16 --include-workerd --output results/1cpu
python3 summarize.py results/4cpu/measurements.csv
python3 summarize.py results/1cpu/measurements.csv
```

`bench.py` pins each server to `--server-cpus` (with `TOKIO_WORKER_THREADS` equal to server CPU count) and `oha` to `--client-cpus` (`4-7`), verifies HTTP 200 and expected body substring on every endpoint before loading, then runs a 2 s warmup and an 8 s measurement per endpoint across 3 rotated rounds. Any run with errors or a non-200 status is rejected.

## Baseline results

8-CPU x86-64 Linux VM, `rustc 1.100.0`, `wasmtime 51.0.0`, `spin 4.3.0`, `wrangler 4.171.0` (`workerd`), `oha 1.17.0`, `opt-level = 3`, `lto = "thin"`, median of 3 rotated rounds (`bench.py`), **req/s (p99)**.

### 4 server CPUs (`0-3`), 64 connections

| Endpoint | native | wasmtime serve | laravel-wasi-host | spin |
|---|---:|---:|---:|---:|
| counter page | 22,328 (5.39 ms) | 11,266 (11.24 ms) | 9,478 (13.91 ms) | 1,393 (85.44 ms) |
| about page | 23,650 (4.92 ms) | 10,698 (12.27 ms) | 9,553 (13.85 ms) | 1,395 (85.37 ms) |
| inertia nav | 31,925 (3.69 ms) | 12,692 (10.45 ms) | 11,097 (12.00 ms) | 1,476 (81.93 ms) |
| get_count | 136,499 (0.87 ms) | 29,178 (4.51 ms) | 26,814 (4.91 ms) | 1,671 (71.55 ms) |
| increment_count | 96,746 (1.35 ms) | 24,201 (5.45 ms) | 23,271 (5.07 ms) | 1,643 (72.19 ms) |
| hello (GET json) | 166,152 (0.71 ms) | 32,730 (4.00 ms) | 32,395 (3.89 ms) | 1,705 (69.92 ms) |
| static counter.js | 38,694 (3.02 ms) | 14,899 (8.91 ms) | 13,336 (9.72 ms) | 1,521 (78.90 ms) |

Peak RSS (4 CPUs): `native` 23.8 MiB, `wasmtime serve` 163.3 MiB, `laravel-wasi-host` 148.4 MiB, `spin` 534.5 MiB.

### 1 server CPU (`0`), 16 connections

| Endpoint | native | wasmtime serve | laravel-wasi-host | spin | workerd |
|---|---:|---:|---:|---:|---:|
| counter page | 5,915 (3.44 ms) | 2,782 (9.87 ms) | 2,448 (10.72 ms) | 427 (51.88 ms) | 289 (90.46 ms) |
| about page | 6,094 (3.48 ms) | 2,740 (10.42 ms) | 2,444 (12.22 ms) | 422 (53.01 ms) | 317 (93.72 ms) |
| inertia nav | 8,927 (2.03 ms) | 3,362 (8.48 ms) | 2,908 (9.32 ms) | 457 (48.46 ms) | 343 (92.78 ms) |
| get_count | 39,847 (0.46 ms) | 8,037 (3.27 ms) | 6,910 (4.05 ms) | 522 (43.01 ms) | 354 (93.82 ms) |
| increment_count | 27,639 (0.65 ms) | 6,399 (4.12 ms) | 6,114 (4.20 ms) | 512 (43.84 ms) | 349 (114.51 ms) |
| hello (GET json) | 47,440 (0.39 ms) | 8,920 (3.01 ms) | 7,603 (3.30 ms) | 533 (40.85 ms) | 399 (96.99 ms) |
| static counter.js | 10,902 (1.67 ms) | 3,774 (7.26 ms) | 3,306 (7.99 ms) | 468 (47.42 ms) | 367 (113.44 ms) |

Peak RSS (1 CPU): `native` 20.9 MiB, `wasmtime serve` 87.2 MiB, `laravel-wasi-host` 85.1 MiB, `spin` 167.5 MiB, `workerd` 1,817.3 MiB.

Raw data: `results/4cpu/measurements.csv`, `results/1cpu/measurements.csv`.

### Artifact sizes (`opt-level = 3`, `lto = "thin"`)

| Artifact | Raw | Gzip (`-9`) |
|---|---:|---:|
| `native` (`laravel-wasi-bench-compare`) | 29.33 MiB | 9.81 MiB |
| `wasm32-wasip2` (`laravel-wasi-bench-compare.wasm`) | 18.16 MiB | 5.17 MiB |
| `laravel-wasi-host` | 49.50 MiB | 14.15 MiB |
| `workers` (`index_bg.wasm`) | 12.81 MiB | 4.03 MiB |

## Runtime notes & baseline hotspots

- **`wasmtime serve` & `laravel-wasi-host`**: Both ran with `--max-instance-reuse-count 20000` / `--requests-per-instance 20000`. They reach 2.0×–2.5× behind native on Inertia pages and 4.0×–5.1× behind native on small JSON/form API endpoints, mainly due to per-request WASI HTTP component-model marshaling, per-request Tokio current-thread runtime entry, and lack of a host static-asset fast path (`static counter.js` currently traverses the guest).
- **`spin` (4.3.0, WASIp2)**: Instantiates a fresh component per request under WASIp2 (1,393–1,705 req/s on 4 CPUs). Moving to WASIp3 (`wasi:http/handler@0.3.2`) with instance reuse is the primary Spin lever.
- **`workerd` (`wrangler dev`)**: 289–399 req/s on 1 CPU with RSS growing to 1.8 GiB across a round because `laravel_workers_entry::handle` currently rebuilds `laravel::__workers::router(...)` per request (plus `wrangler dev`'s local proxy overhead). Caching the router once per isolate and avoiding per-request `ApplicationBuilder` reconstruction is the single largest Workers win.
- **Wasmer/WASIX**: Not benchmarked; blocked on `wasix-org/rust` MSRV (`1.97` vs `1.99`), `getrandom`, and upstream `tokio`/`mio`/`socket2` networking (see [`docs/wasmer-wasix.md`](../../docs/wasmer-wasix.md)).
- **Kubernetes / OCI**: `laravel-wasi package oci` packages `laravel-wasi-host` into an OCI image (see [`docs/targets.md`](../../docs/targets.md)); in-cluster K8s measurements are out of scope for single-VM loopback baselines.
