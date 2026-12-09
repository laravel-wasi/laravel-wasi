# laravel-wasi Documentation

**Keep your `laravel-rust` app as-is. Run faster than native `laravel-rust`, and deploy anywhere.** Build one Laravel-style Rust application and ship it to `laravel-wasi-server`, `laravel-wasi-host` (Wasmtime), Fermyon Spin, Cloudflare Workers, EC2, Kubernetes, or a plain native Linux server.

## Guide

- [Installation & Quick Start](install.md) — toolchain setup, `laravel-wasi doctor`, scaffolding a project, local dev server, `laravel-wasi-server`, and packaging.
- [Project Structure](structure.md) — application layout, `laravel.toml`, migrations, frontend assets, and the Workers wrapper crate.
- [Targets & Per-Target Limits](targets.md) — capabilities, runtime semantics, and hard limits across Native, `laravel-wasi-server`, `laravel-wasi-host`, Spin, Cloudflare Workers, and cloud packagers.
- [Support Matrix](support-matrix.md) — **generated** feature × target matrix from the F1 conformance suite (`conformance/harness`).

## Reference

- [Host Runtimes (`laravel-wasi-host` & `laravel-wasi-server`)](host.md) — serving, manifests, resource limits, console bridge, background queue/schedule triggers, and the high-throughput `host/server` binary.
- [Contracts & Request Signing](contracts.md) — reserved `/__laravel/*` routes, HMAC-SHA256 signing, and WIT world boundaries.
- [Database on WASI & Workers](database-wasi.md) — SQLite (`wasi-sqlite://`), Postgres over WASI sockets, and Cloudflare D1 (`d1://`).
- [Authentication & Sessions](auth.md) — password hashing, session drivers, CSRF protection, and guard behavior on Wasm.
- [Topcoat Rust SSR](topcoat.md) — `laravel-wasi-topcoat` setup, `.web()` vs `.api()` middleware boundaries, `Auth<U>` bridging, Wasm hosted assets, and overhead pitfalls.
- [WASI Preview 3 (`wasi:http/handler@0.3`)](wasip3.md) — `laravel-wasi-p3` guest adapter, dual P2/P3 `laravel-wasi-host`, `laravel-wasi package wasip3`, and Spin 4.3+ usage.
- [Security Review (G2)](security.md) — audit of cookies, CSRF, reserved-route signing, outbound allow-lists, and host limits.
- [Benchmarks & Budgets](benchmarks.md) — CI latency/size budgets and native `laravel-rust` vs `laravel-wasi` / `wasmtime` / `spin-p3` / `workerd` throughput results.
- [Releasing](releasing.md) — release artifacts, local dry-run packaging (`scripts/package-release.sh`), and tagging workflow.
- [Wasmer / WASIX Assessment (G-W)](wasmer-wasix.md) — empirical evaluation and blocking crate list for `wasm32-wasmer-wasi`.
