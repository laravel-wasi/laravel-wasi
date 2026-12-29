# Changelog

All notable changes to `laravel-wasi` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.7.1] - 2026-12-30

The framework is still `laravel-rust` `v0.7.0`.

### Changed

- **Login limits in new applications**: `laravel-wasi new` sets up a database (SQLite, or D1 on Workers), `CACHE_STORE=database` and the cache's tables, so that the login limit holds between instances once the tables are migrated. Containers, Cloud Run, Azure Functions, Lambda and `wasmtime serve` need another database than SQLite, or none: see [Targets](https://github.com/laravel-wasi/laravel-wasi/blob/main/docs/targets.md).
- **`package workers`**: It says when `laravel.toml` has no `d1_database_id`, which `wrangler deploy` needs.
- **`package oci`, `package gcp` and `package azure`** warn about a SQLite database, which each instance would have for itself.

### Fixed

- **`package ec2`**: The `systemd` unit lets the host write its SQLite databases, without which it didn't start.
- **`package wasmer`**: `CACHE_STORE=database` becomes `memory`, as each request starts with an empty database.

### Upgrade Notes

- **Existing applications**: Updating the CLI doesn't change them. One made by `v0.7.0` or earlier has no database unless you added it, and without one logins fail if you set `CACHE_STORE=database`. Follow [Adding the login limit to an existing application](https://github.com/laravel-wasi/laravel-wasi/blob/main/docs/auth.md#adding-the-login-limit-to-an-existing-application).
- **New applications**: Run `laravel-wasi build && laravel-wasi migrate` before anyone logs in, since the login limit needs the cache's tables. In production, `migrate` needs `--force`. [Login limits](https://github.com/laravel-wasi/laravel-wasi/blob/main/docs/auth.md#login-limits) has the steps for Spin and Workers.

## [0.7.0] - 2026-12-28

### Highlights

- **Version aligned with upstream `laravel-rust` `v0.7.0`**: Upgraded the `framework/` submodule from `v0.5.0` to `v0.7.0`, which includes `v0.6.0`, on native, WASI and Cloudflare Workers.
- **New applications build for Cloudflare Workers**: `laravel-wasi new` creates a `workers/` crate, which `build --target workers` and `package workers` use. [Structure](https://github.com/laravel-wasi/laravel-wasi/blob/main/docs/structure.md) has the steps to add one to an existing application.
- **Login limits**: The framework now allows five login attempts a minute for each login and client network. `laravel-wasi-host`, Spin and Workers tell the application the client's address, and the starter keeps its cache in the database so that the limit holds between instances. Every other application with a login needs a few settings, also one that `laravel-wasi new` creates, and the limit doesn't work on every host yet: see [Login limits](https://github.com/laravel-wasi/laravel-wasi/blob/main/docs/auth.md#login-limits).

### Fixed

- **Generators**:
  - `make:policy`, `make:model --policy`, `make:job` and `make:middleware` wrote code that didn't compile or couldn't be used. New policies deny everything until they are filled in.
  - `make:model` works in a new application, and names tables by the framework's new rules. With `--migration` it also writes the table's name on the model.
  - Names that Rust or the build can't use are refused.
- **Cargo's target directory**: `serve`, `console` and `package` find the component when Cargo builds it somewhere other than `target/`, as with `CARGO_TARGET_DIR` or in a Cargo workspace. They warn when the component they use is out of date.
- **`package workers`**: It left out the `public/` directory, so a packaged application's JavaScript answered 404.
- **Queue**: A batch's callbacks are no longer lost when a worker stops before calling them, and jobs on SQS and Laravel Cloud no longer lose an attempt when a tick runs out of time. On a FIFO queue, that needs a cache store that the workers share.

### Upgrade Notes

Applications created with `laravel-wasi new` get the framework's new version on their next `cargo update`. Read its [upgrade guide](https://github.com/laravel-wasi/rust-framework/blob/wasi/docs/upgrade.md#v0-7-0) first, for `v0.7.0` and `v0.6.0`: some changes still compile.

- **Table names**: Some models read from another table by default, such as `feedback` instead of `feedbacks`. To keep a table, name it on the model with `#[model(table = "feedbacks")]`. Some resource route parameters changed too.
- **Login limits**: The framework now limits logins by itself. For that to work, an application needs a shared cache store and the client's address. Without the store, the limit doesn't hold. Without the address, all clients share one limit for each email, so anyone can lock another user out. **Before you deploy, follow [Login limits](https://github.com/laravel-wasi/laravel-wasi/blob/main/docs/auth.md#login-limits)**, which says what to set on each host and behind a proxy. An existing `spin.toml` always needs a change, and on `laravel-wasi-server`, `wasmtime serve` and Wasmer you have to limit logins in front of the application.
- **Client address header**: `laravel-wasi-host` and `laravel-wasi package spin` ignore `LARAVEL_CLIENT_ADDR_HEADER` from `laravel.toml`, since another header there would let clients choose their address.
- **Names of packaged Workers**: They now use dashes instead of underscores. If you deployed a packaged Worker whose name has an underscore, the next deployment creates a second one under the new name.
- **Batch callbacks**: A callback can run more than once if a worker stops halfway, so write callbacks to be idempotent. If a job failed for good and its worker stopped before the callbacks ran, retry the job to run them.
- **FIFO queues on SQS or Laravel Cloud**: Set `CACHE_STORE` to a store that the workers share. Without one, a job still loses an attempt each time a tick runs out of time.
- **Raw SQL on WASI and D1**: Some queries that used to be accepted now return an error: several statements in a query that returns rows (use `select_result_sets`), and several statements that leave bindings over or have numbered or named parameters. On D1, so does every form of `PRAGMA foreign_keys` that switches it.
- **Logins that are throttled**: JSON clients get a `429` response instead of a `422`.
- **IP address columns on PostgreSQL**: `table.ip_address(..)` creates an `inet` column, which a `String` field can't read. Use `std::net::IpAddr` in databases you migrate from scratch.

## [0.5.0] - 2026-12-24

### Highlights

- **Version aligned with upstream `laravel-rust` `v0.5.0`**: Upgraded the `framework/` submodule to upstream `laravel/rust-framework` `v0.5.0` across native Tokio, WASI Preview 2 (`wasm32-wasip2`), WASI Preview 3 (`wasi:http/handler@0.3`), WASI Preview 1 / Wasmer WCGI (`wasm32-wasip1`), and Cloudflare Workers (`wasm32-unknown-unknown`).
- **AI SDK on WebAssembly**: Upstream's new `ai` feature also builds for WASI and Workers. Its test suite passes on WASI, except two tests that need a temporary directory. On Workers it compiles but hasn't been run yet.
- **Translations**: Applications can now be shown in other languages, with each language's own plural rules. On WebAssembly, translations have to be compiled in with `embed!`, and nothing reports it when they're missing: see [All WebAssembly targets](https://github.com/laravel-wasi/laravel-wasi/blob/main/docs/targets.md#all-webassembly-targets).
- **Default disk on WebAssembly**: `storage::put`, `storage::get`, and the other module functions that use the default disk now exist on WASI and Workers too.

### Upgrade Notes

Applications created with `laravel-wasi new` get this version on their next `cargo update`. The framework's [upgrade guide](https://github.com/laravel-wasi/rust-framework/blob/wasi/docs/upgrade.md#v0-5-0) shows what to change.

- **Job dispatch results**: `queue::dispatch` returns `Option<JobId>`, `queue::bulk` returns `Vec<Option<JobId>>`, and `queue::chain` returns `Option<ChainDispatched>`. `None` means a unique job was skipped because another dispatch held its lock.
- **Lost database connections**: `retry_on_lost_connection()` is gone. Reads and writes are now retried once on a new connection, except cursors and queries inside transactions. If the database had already committed a write, the retry can apply it twice, so protect writes that must not repeat with a unique index.
- **`config::app::App`**: It has two new fields, `locale` and `fallback_locale`. A struct literal that lists every field no longer compiles without them.
- **IPv6 rate limits**: Guest limits and login throttling now count all addresses in an IPv6 `/64` network together. IPv4 limits still apply per address.

## [0.4.0] - 2026-12-18

### Highlights

- **Version aligned with upstream `laravel-rust` `v0.4.0`**: Upgraded the `framework/` submodule to upstream `laravel/rust-framework` `v0.4.0` (`--no-ff` merge commit on `laravel-wasi/rust-framework`'s `wasi` branch) across native Tokio, WASI Preview 2 (`wasm32-wasip2`), WASI Preview 3 (`wasi:http/handler@0.3`), WASI Preview 1 / Wasmer WCGI (`wasm32-wasip1`), and Cloudflare Workers (`wasm32-unknown-unknown`).
- **Target-split TLS crypto providers**: Native builds adopt upstream `aws-lc-rs` with `prefer-post-quantum`, `wasm32-wasip2` uses `ring` (avoiding an `aws-lc-sys` out-of-bounds memory trap during classical ECDHE in WASI release builds), and Cloudflare Workers remains TLS-free.
- **WASI & Workers runtime parity for `v0.4.0`**:
  - Routed `v0.4.0`'s HTTP body-read deadline (`within_body_timeout`) and database pool clocks/deadlines through `laravel_rt` so Workers does not trap on `tokio::time`.
  - Added `WasiConn::transaction_active()` backed by `SqlTransport::is_autocommit()` (failing closed when a transport cannot prove an open backend transaction) and `Disk::path` parity on WebAssembly.
  - Updated `laravel-wasi` mailbox fast paths (`benchmarks/{compare,topcoat}/mailbox`) to enter Tokio's runtime context around the synchronous `Waker::noop()` poll so `within_body_timeout` has a timer driver.

### Upgrade Notes

- **Remember-me cookies**: Upstream `laravel-rust` `v0.4.0` updated remember-me cookie handling; existing pre-`0.4.0` remember-me cookies will require users to sign in again once their active sessions expire.

## [0.3.0] - 2026-12-10

### Highlights

- **Version aligned with upstream `laravel-rust` `v0.3.0`**: Jumped `laravel-wasi` to `v0.3.0` to match the underlying `laravel-rust` `v0.3.0` release across native Tokio, WASI Preview 2 (`wasm32-wasip2`), WASI Preview 3 (`wasi:http/handler@0.3`), WASI Preview 1 / Wasmer WCGI (`wasm32-wasip1`), and Cloudflare Workers (`wasm32-unknown-unknown`).
- **New `laravel-rust` v0.3.0 database driver layer across WASI & Workers**: Ported `database-wasi` and WASI Postgres to upstream's internal driver layer (`Driver`/`Connection`/`Pool` replacing SQLx), retaining SQLite (`wasi-sqlite://`), Postgres over WASI sockets, and Cloudflare D1 transaction/savepoint coverage.
- **Multi-method fallback routing for Topcoat**: Added `Router::fallback_on` in `laravel-rust-http` and switched `laravel-wasi-topcoat`'s `routes` / `routes_with_auth` to `fallback_on(&[GET, HEAD, POST], ...)`, preserving explicit Laravel `GET /` routes, `public/` static file serving, `/api` JSON 404s, browser navigation history, and immutable cached runtime scripts.

### Fixed

- **PostgreSQL schema tools (`pg_dump`, `psql`, `pg_restore`)**:
  - Preserved writer-host targeting for address-only and mixed writer lists (`PGHOSTADDR`).
  - Defaulted implicit database names to the PostgreSQL username and preserved client mTLS certificate/key paths (`PGSSLCERT`, `PGSSLKEY`).
  - Suppressed libpq's fallback root CA check in `sslmode=prefer`/`require` using a static null-device path (compatible with read-only `/tmp`), while continuing to forward configured `PGSSLROOTCERT` in `verify-ca`/`verify-full`.
- **Topcoat runtime POST routing under Laravel v0.3.0**:
  - Restored Topcoat shard and page-rerun `POST` dispatch alongside explicit Laravel web and API routes without claiming `GET /` or a catch-all wildcard.

## [0.1.0] - 2026-12-09

### Highlights

- **Single `laravel-rust` API across every target**: Preserve upstream `laravel-rust` (`v0.2.0`) application APIs across native Tokio, WASI Preview 2 (`wasm32-wasip2`), WASI Preview 3 (`wasi:http/handler@0.3`), WASI Preview 1 / Wasmer WCGI (`wasm32-wasip1`), and Cloudflare Workers (`wasm32-unknown-unknown`).
- **Four release binaries**:
  - `laravel-wasi` — CLI for scaffolding, building, local serving, diagnostics, console commands, and deployment packaging.
  - `laravel-wasi-host` — Wasmtime 51 standard WASI HTTP (`0.2` and `0.3`) runtime host with `laravel.toml` manifests, providers, and signed console bridge.
  - `laravel-wasi-server` — High-throughput custom Mailbox v2 Wasmtime server (`SO_REUSEPORT`, AOT `.cwasm`, TLS/H2/H3, SNI multi-tenancy, Kubernetes health/metrics).
  - `containerd-shim-laravel-v1` (Linux) — `containerd-shim-wasm` (`runwasi`) runtime for `FROM scratch` Wasm OCI images.

### Added

- **Host runtimes (`host/core`, `host/server`, `host/providers`, `host/shim`)**
  - Dual WASI HTTP `0.2` and `0.3` component serving in `laravel-wasi-host` with `--concurrent-per-instance` multiplexing, `--requests-per-instance` pooling, memory/timeout/concurrency/body limits, outbound host allow-lists, and `laravel.toml` manifest support.
  - Host capability providers for SQLite (`wasi-sqlite://`), Postgres over WASI sockets, KV, S3/filesystem blob storage, background queues, and scheduled jobs.
  - Signed `/__laravel/console` administrative bridge (`laravel-wasi-host console`) for running `migrate`, `db:seed`, and `route:list` against local or remote components.
  - `laravel-wasi-server` Mailbox v2 shared-memory ABI with per-CPU `SO_REUSEPORT` workers, Wasmtime 51 pooling allocator, optional AOT `.cwasm`, native AES-NI/SHA-NI `host-crypto`, precompressed Brotli/gzip static assets, TLS 1.2/1.3 + HTTP/2 + HTTP/3 (QUIC), SNI multi-tenant routing, and `/healthz` + `/metrics`.
  - `containerd-shim-laravel-v1` (`host/shim`) for running `FROM scratch` Wasm OCI images on Kubernetes / containerd.
- **Guest adapters & frontend bridges (`crates/`)**
  - `laravel-wasi-p3` (`crates/wasip3`) adapter for WASI Preview 3 (`wasi:http/handler@0.3`) with lazy body timeouts, `talc` v5 allocator, and `+simd128` support.
  - `laravel-wasi-topcoat` (`crates/topcoat`) bridge for Topcoat Rust SSR with `.web()`/`.api()` middleware boundaries, `Auth<U>` bridging, CSRF forwarding, and content-hashed Wasm static asset serving.
  - `laravel-wasi-wcgi` (`crates/wcgi`) adapter for Wasmer / Wasmer Edge WCGI (`wasm32-wasip1`).
  - `laravel-wasi-manifest` and `laravel-wasi-platform` shared contracts + WIT validation (`crates/wit-check`).
- **CLI & deployment packagers (`cli/`)**
  - `laravel-wasi new` with `--frontend inertia|topcoat`, `build`, `serve`, `doctor`, `console`, and `package` for `spin`, `workers`, `oci`, `ec2`, `azure`, `gcp`, `wasmer`, and `wasip3`.
- **Verification, conformance, and benchmarks**
  - Multi-target conformance suite (`conformance/`) with generated support matrix (`docs/support-matrix.md`), G1 binary-size/latency budgets (`ci/budgets.json`), and end-to-end smoke suites (`scripts/smoke-g3.sh`, `scripts/smoke-topcoat.sh`, `scripts/smoke-wasip3.sh`).
  - Cross-runtime throughput benchmarks (`benchmarks/compare`, `benchmarks/topcoat`, `docs/benchmarks.md`).
- **Release packaging**
  - Automated multi-platform release workflow (`.github/workflows/release.yml`) and local packager (`scripts/package-release.sh`) producing `.tar.gz` archives and `SHA256SUMS.txt`.

### Performance

- `laravel-wasi-server` (Mailbox v2, 4 CPUs / 64 connections, Inertia): **49,052 req/s** (`GET /`), **56,116 req/s** (`GET /about`), **71,635 req/s** (`Inertia nav`), **209,394 req/s** (`POST /api/increment_count`), **247,998 req/s** (`GET /api/hello`), **92.3 MiB** peak RSS — outperforming native `laravel-rust` across all endpoints.
- `laravel-wasi-server` + Topcoat Rust SSR: up to **65,749 req/s** (`GET /`), **75,555 req/s** (`GET /about`), and **292,421 req/s** (`GET /api/hello`).
- `laravel-wasi-host` standard WASI HTTP (4 CPUs / 64 connections): **17,216–74,841 req/s** on WASI 0.2 and **18,964–62,864 req/s** on WASI 0.3 (`conc=16`, **123.6 MiB** peak RSS).
- Framework and host hot-path optimizations: synchronous `SpoofMethods`, `EncryptCookies`, and read-only `PreventRequestForgery` fast paths; pre-expanded AES key schedules and pre-keyed HMAC-SHA256; zero-`serde_json` cookie payload assembly; 4 KiB Wasm CSPRNG entropy pool; single-pass `QueuedCookies` encryption; sync-first WASI 0.2/0.3 router dispatch; and `host/core` semaphore/timer/peer-header fast paths.
