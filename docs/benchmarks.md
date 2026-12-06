# Benchmarks & CI Budgets (G1)

Laravel-WASI tracks Wasm binary sizes (raw and gzipped), cold-start time (process spawn to first `200 OK` on `/up`), and warm request latency (`GET /json`, 50 requests after 5 warmup requests) across all supported targets.

## Baseline Measurements

Measured on Linux x86_64 with `[profile.release]` (`opt-level = "s"`, `lto = "thin"`, plus `strip = "symbols"` on WASI components; `worker-build` runs `wasm-opt -O` on Workers bundles):

### Binary Sizes

| Artifact | Before (`default release`) | Current Raw | Current Gzip | CI Budget (Raw / Gzip) |
|---|---:|---:|---:|---:|
| `conformance_wasi` (`wasm32-wasip2`) | 24.27 MB / 6.94 MB gz | 14.08 MB | 4.65 MB | 18.0 MB / 6.0 MB |
| `conformance_workers` (`wasm32-unknown-unknown`) | — | 10.17 MB | 3.81 MB | 13.0 MB / 5.0 MB |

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
