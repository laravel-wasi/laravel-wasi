# laravel-wasi Documentation

**Laravel for Rust, compiled to WebAssembly.** Build one Laravel-style Rust application and ship it to `laravel-wasi-host` (Wasmtime), Fermyon Spin, Cloudflare Workers, or a plain native Linux server.

## Guide

- [Installation & Quick Start](install.md) — toolchain setup, `laravel-wasi doctor`, scaffolding a project, local dev server, and packaging.
- [Project Structure](structure.md) — application layout, `laravel.toml`, migrations, frontend assets, and the Workers wrapper crate.
- [Targets & Per-Target Limits](targets.md) — capabilities, runtime semantics, and hard limits across Native, WASI/Host, Spin, Cloudflare Workers, and cloud packagers.
- [Support Matrix](support-matrix.md) — **generated** feature × target matrix from the F1 conformance suite (`conformance/harness`).

## Reference

- [Host Runtime (`laravel-wasi-host`)](host.md) — serving, manifests, resource limits, console bridge, and background queue/schedule triggers.
- [Contracts & Request Signing](contracts.md) — reserved `/__laravel/*` routes, HMAC-SHA256 signing, and WIT world boundaries.
- [Database on WASI & Workers](database-wasi.md) — SQLite (`wasi-sqlite://`), Postgres over WASI sockets, and Cloudflare D1 (`d1://`).
- [Authentication & Sessions](auth.md) — password hashing, session drivers, CSRF protection, and guard behavior on Wasm.
- [Security Review (G2)](security.md) — audit of cookies, CSRF, reserved-route signing, outbound allow-lists, and host limits.
- [Benchmarks & Budgets](benchmarks.md) — CI latency/size budgets and cross-runtime `laravel-rust` vs `laravel-wasi` / `wasmtime` / `spin` / `workerd` throughput baselines.
- [Wasmer / WASIX Assessment (G-W)](wasmer-wasix.md) — empirical evaluation and blocking crate list for `wasm32-wasmer-wasi`.
