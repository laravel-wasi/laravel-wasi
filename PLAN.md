# laravel-wasi: build plan (v3, after verification)

Snapshot: 2026-12-03. v3 adds the verification run in section 2.1 and the changes it forced (marked **v3**).
No framework code has been written. Everything under "Evidence" was run on a Linux x86-64 box on this date; everything else is design and is marked as such.

Pinned inputs: `laravel/rust-framework` 0.1.5 (`8e5cd9b`), `laravel/rust` (`53c0ea1`), rustc 1.100.1, Wasmtime 51.0.0, Spin 4.3.0, wrangler 4.170.0 / `worker` 0.9, wasi-sdk 25, `wstd`/`wstd-axum` 0.6.8, sqlx 0.9.1, tokio 1.54.1, inventory 0.3, Wasmer 7.5.0, wasix-org/rust `v2026-09-18.1+rust-1.97`.

---

## 1. What changed from v1

v1 said "rebuild a Laravel-like framework from scratch on a capability layer". The second review tested the real framework against the WASI targets and the result is better than v1 assumed:

**Port the framework, do not rewrite it.** laravel-wasi is a fork of `laravel/rust-framework` (MIT) with a third runtime mode next to native, plus a Spin-style host and CLI. App code written for `laravel/rust` (`src/app.rs`, routes, handlers, models, migrations) stays the same; only `src/main.rs` changes.

```
Routes · Models · Controllers · Migrations · Frontend      <- unchanged app code (laravel/rust layout)
------------------------------------------------------------
laravel-wasi framework  (fork of laravel/rust-framework)   <- same `laravel::` API
ORM · Router · Validation · Queues · Auth · Sessions
------------------------------------------------------------
native:  Tokio(full) · SQLx(tokio) · Hyper · axum::serve   <- upstream path, untouched
wasi:    Tokio(full feature list, `--cfg tokio_unstable`, current-thread runtime per request)
         SQLx(tokio) Postgres over wasi:sockets, unmodified · axum Router · wstd (WASI 0.2)
workers: Tokio(sync,macros only; no runtime, no timers) · rt shim on JS promises
         sqlx-core(no runtime) + D1 driver · axum Router · worker (Cloudflare)
------------------------------------------------------------
Hosts:   laravel-wasi host (Wasmtime) · wasmtime serve · Spin · Cloudflare Workers · native binary
```

## 2. Evidence (what was actually run)

| # | Experiment | Result |
|---|---|---|
| E1 | `cargo check --target wasm32-wasip2 --no-default-features` on each framework crate, unmodified | All fail, but only in third-party crates: `ring` needs a WASI C compiler; `tokio` rejects features outside `sync,macros,io-util,rt,time`. |
| E2 | Same, with wasi-sdk 25 as `CC_wasm32_wasip2` and the workspace `tokio` features cut to `io-util,macros,rt,sync,time` (one line in root `Cargo.toml`) | **`laravel-rust-core`, `-cache`, `-redis`, `-database` (without the `database` feature) compile for wasm32-wasip2 with zero source changes.** |
| E3 | Same build of the whole `laravel-rust` facade, `--keep-going` | Remaining failing third-party crates are exactly four: `tokio` (pulled back to `net`/`fs` by `reqwest`, `axum`'s `tokio` feature, `tower-http`'s `fs`), `io-lifetimes` (via `cap-std`), `crossterm` (via `cliclack` in the console crate), `tracing-appender`. With a `database-*` feature, `sqlx-core`'s tokio runtime adds `tokio/fs,net`. |
| E4 | `sqlx` + `sqlx-core` 0.9 with `default-features = false` (no runtime, no TLS) | Compiles for **both** `wasm32-wasip2` and `wasm32-unknown-unknown`. A custom `sqlx::Database` backend is therefore possible on wasm. |
| E5 | Spike: axum 0.8 `Router` + `middleware::from_fn` + `tokio::task_local!` + `tokio::sync::oneshot` + `bcrypt` (cost 10), built with `wstd-axum` for `wasm32-wasip2` (667 KB) | `wasmtime serve` 51.0.0: HTTP 200, correct JSON, ~0.18 s per request (bcrypt hash + verify). |
| E6 | The **same `.wasm` file, unchanged**, in a `spin.toml` | Spin 4.3.0 `spin up`: HTTP 200, same body, ~0.18 s. |
| E7 | Same router code as a Cloudflare Worker (`worker` 0.9 `http`+`axum` features, `wasm32-unknown-unknown`, `worker-build`, 441 KB) | `wrangler dev` 4.170.0 (local workerd): HTTP 200, same body, ~0.18 s. |
| E8 | Source scan of the framework (non-test lines) | Sockets exist only in the facade: `axum::serve`/`TcpListener` in `src/foundation/console.rs` and `connections.rs`. `Application::into_router()` already returns an `axum::Router` and the test client drives it with `tower::ServiceExt::oneshot`, with no socket. Session store, cache store, queue driver and mail transport are **public traits with custom-driver support**. The database `Backend` trait is **sealed** to sqlx Postgres/MySQL/SQLite, and the storage `Store` is a **closed enum** (Local, S3, LaravelCloud). |

### 2.1 Verification run (v3, 2026-12-03)

Evidence classes: **cloud** = real deployment, **local** = ran in the real runtime on this box, **compile** = built only, **tooling** = failure of this machine or toolchain, not of the product.

| ID | What was run | Class | Result |
|---|---|---|---|
| V1a | `tokio::spawn` and `tokio::time::sleep` in an axum handler on `wasm32-wasip2` with only wstd's executor (`wasmtime serve` 51.0.0, Spin 4.3.0) | local | **Fails.** Panic `there is no reactor running, must be called from the context of a Tokio 1.x runtime`, HTTP 500. |
| V1b | Same handlers behind one axum layer that runs `RT.block_on(next.run(req))` on a current-thread Tokio runtime (`enable_all`) | local | **Works** on Wasmtime and Spin: spawned task returned 42, `timeout` fired at 20 ms, `interval` ticked, 52–53 ms total for a 50 ms sleep. |
| V1c | Same on Cloudflare (`wasm32-unknown-unknown`, wrangler 4.170.0 local workerd) | local | **Fails in every form.** Bare `tokio::spawn`: no-reactor panic. `tokio::time::sleep` and building a runtime with `enable_time`: panic inside `std::time::Instant::now`, which does not exist on this target. `wasm_bindgen_futures::spawn_local` + `worker::Delay` + `tokio::sync::oneshot`, wrapped in `#[worker::send]`: **works** (42 after 52 ms). |
| V2 | `inventory::collect!` + three `inventory::submit!` (two modules), iterated in a handler | local + cloud | **Works** on `wasmtime serve`, Spin, local workerd, deployed Cloudflare, `wasm32-wasip1` under Wasmtime and Wasmer, and WASIX under Wasmer. All three entries found on every request. Order differs per target, so nothing may depend on it. |
| V3a | `sqlx_core::rt::timeout` with no runtime feature, on `wasm32-wasip2` | local | **Fails.** Panic `one of the runtime features of SQLx must be enabled`. `Pool` calls `rt::timeout`, `rt::spawn` and `rt::sleep` on acquire, connect and drop, so **`sqlx::Pool` cannot run without a runtime feature.** E4 was compile-only and stays compile-only. |
| V3b | `sqlx` 0.9.1 with `postgres` + `runtime-tokio`, built for `wasm32-wasip2` with `RUSTFLAGS="--cfg tokio_unstable"`; run with `wasmtime run -S inherit-network` against Postgres 16 | local | **Works, unmodified SQLx.** `PgPool` (max 3), DDL, commit, rollback, 6 concurrent `tokio::spawn` queries over 3 connections: correct results, 0.23 s wall. Without the network grant: `PermissionDenied`. |
| V3c | Same pool inside a `wasi:http` handler (V1b layer), `wasmtime serve -S inherit-network` and Spin with `allowed_outbound_hosts = ["postgres://127.0.0.1:55432"]` | local | **Works** on both: HTTP 200, transaction + 6 concurrent queries, about 0.14 s per request. A static counter read 1 on every request, so each request gets a fresh instance and **opens its own connections** (3 here). |
| V3d | `sqlx` `sqlite-bundled` + `runtime-tokio` on `wasm32-wasip2` (wasi-sdk 25) | local | Compiles and links; **fails at connect** with `Unsupported` because SQLx's SQLite driver starts a worker thread. `sqlite` with `load-extension` does not link. In-guest SQLite through SQLx is out. |
| V3e | Whole framework, **unmodified `Cargo.toml`**, `--features database-postgres`, `wasm32-wasip2`, `--cfg tokio_unstable`, `--keep-going` | compile | `tokio` no longer fails. `laravel-rust-core`, `-cache`, `-redis`, `-client` compile. `laravel-rust-database` with real SQLx has **one** error: `tokio::process` in `migrations/schema_dump.rs`. Third-party failures left: `io-lifetimes`, `crossterm`, `tracing-appender`. This replaces E2/E3: the one-line Tokio feature cut is not needed on wasi. |
| V4a | Wasmer 7.5.0 inside an Ubuntu 24.04 container (the v2 failure was this box's glibc 2.35) | tooling fixed | Starts. |
| V4b | The `wasm32-wasip2` component from E5 under Wasmer | local | **Rejected**: `encoded as a component but the WebAssembly component model feature is not enabled`. The `wasi` artifact cannot run on Wasmer. |
| V4c | `wasm32-wasip1` command module (inventory, Tokio current-thread runtime, spawn, timeout, bcrypt) | local | Runs on Wasmer and on Wasmtime with identical output. No sockets on this target, so no HTTP. |
| V4d | WCGI package (`runner = "wcgi"`) | local | `Unable to find a runner that supports .../runner/wcgi` in Wasmer 7.5.0. |
| V4e | WASIX build (`cargo +wasix`, target `wasm32-wasmer-wasi`, rustc 1.97.1-dev): `std::net::TcpListener` + axum `Router` via `oneshot` + Tokio runtime + `spawn_blocking` + `std::thread` + inventory; `wasmer run --net` | local | **Works**: HTTP 200 in about 23 ms, 404 for unknown routes. Two blockers for the framework: `getrandom` 0.4 fails to compile on this target (`Unknown version of WASI`), which takes `bcrypt` with it, and the toolchain is rustc 1.97 while the framework declares `rust-version = 1.99`. Tokio `net` on WASIX was not tested. |
| V5a | `wrangler deploy --temporary` of the Workers spike (519 KiB upload, 167 KiB gzip, startup 4 ms) to a throwaway Cloudflare preview account | **cloud** | Served from `cfspike.congruous-tarantula.workers.dev` (`cf-ray ...-PDX`): `/inv` 200 in 0.12 s, JS-timer route 200 in 0.15 s, the bare-Tokio route returned Cloudflare error 1101 as in V1c. The account expires unless claimed within 60 minutes; nothing to clean up. No bindings (D1, KV, R2) were exercised. |
| V5b | Fermyon Cloud | not run, by decision | The project owner accepts the Spin CLI runs (E6, V1b, V3c) as the proof for Fermyon. |
| V5c | Cloudflare bindings in local workerd (wrangler 4.170.0): D1 `exec`, bound insert, 2-statement `batch`, `first`; KV put/get; R2 put/get | **emulator** | **Works.** `{"d1_batch":2,"d1_rows":{"c":3},"kv":"v1","r2":"hello"}`, HTTP 200, state kept between requests. The bindings were called from the fetch entry, not from inside an axum handler, so the `Send` gap (B3) is still open. |
| V5d | AWS Lambda: container with `aws-lambda-rie` (Runtime Interface Emulator) + AWS Lambda Web Adapter 0.9.1 + `wasmtime serve` running the wasi component; API Gateway v2 event POSTed to the invoke endpoint | **emulator** | **Works.** `statusCode: 200` with the app's JSON body; init 187 ms, invoke 1.3 ms. |
| V5e | Google Cloud Run / Cloud Functions gen2 contract: Debian slim container, `wasmtime serve` on `0.0.0.0:$PORT` with `PORT=9090` | **emulator** (plain Docker) | **Works.** HTTP 200 on `/inv` and the Tokio route. |
| V5f | Azure Functions Core Tools 4.17.0, custom handler with `enableForwardingHttpRequest`, catch-all route, `wasmtime serve` on `FUNCTIONS_CUSTOMHANDLER_PORT` | **emulator** | **Works.** HTTP 200 on `/inv` and the Tokio route, 404 passed through for unknown paths. |
| V5g | EC2 | covered | EC2 is a Linux VM; the local `wasmtime serve` and Spin runs are the same thing. |

V5c–V5f prove packaging and the request path only. Account limits, IAM, real cold starts, managed databases and billing behaviour are not covered by an emulator.

**W0-8 follow-up (same date, `wasm32-wasip2`, `--cfg tokio_unstable`, `wasmtime serve` 51.0.0 and Spin 4.3.0, handler inside the per-request Tokio runtime):**

| # | Check | Result |
|---|---|---|
| V6a | TLS to Postgres: sqlx 0.9.1 `tls-rustls-ring-webpki` (ring built with wasi-sdk 25), Postgres 16 with `ssl=on`, `sslmode=require` | **Works** on both. `pg_stat_ssl` reports `ssl = true`, `TLSv1.3`; insert and count succeed. Certificate verification (`verify-full`) was not tested. |
| V6b | Outbound HTTP over a Tokio TCP socket (`tokio::net::TcpStream`, hand-written HTTP/1.0 GET) | **Works** on both, 200 in about 4 ms. |
| V6c | Outbound HTTP through wstd's `wasi:http` client inside `Runtime::block_on` | **Stalls.** The wstd future is never woken by Tokio; it completed only when a Tokio timer fired (3.00 s with a 3 s timeout, 1.00 s with a 1 s timeout). A wstd timer polled inside the Tokio runtime traps. |
| V6d | Streamed response body whose chunks wait on Tokio timers, polled by wstd after the handler returned | **Fails.** Panic `there is no reactor running`; the response is cut. |
| V6e | Same body, with the entry pulling every frame through `Runtime::block_on` | **Works** on both: four chunks, 0.81 s for 4 × 200 ms. Bodies that use no Tokio API also stream fine either way. |

Conclusion: **one executor inside the app.** Everything the framework and app code await runs on Tokio; wstd is used only at the `wasi:http` edge and never awaited from inside the Tokio runtime. This is now the B2 and D6 design.

Still not verified:
- Postgres TLS with certificate verification (`verify-full`) and a real managed database.
- A full HTTP client (hyper + rustls) over Tokio sockets on wasi; only a raw socket GET (V6b) and a rustls handshake (V6a) were run.
- SQLx MySQL on wasi. Tokio `fs` at run time on wasi.
- Tokio `net` and `getrandom` on WASIX.
- Cloudflare Queues and Cron; bindings from inside axum handlers; any non-Cloudflare cloud on a real account (emulator only, V5d–V5f).
- Per-request boot cost. V3c confirms a new instance per request on `wasmtime serve` and Spin.


## 3. Feasibility verdict

**Feasible.** One app source tree, three build modes:

| Mode | Target triple | Artifact | Runs on |
|---|---|---|---|
| `native` | host triple | executable (upstream behaviour) | EC2, containers, anywhere |
| `wasi` | `wasm32-wasip2` | one WASI 0.2 component exporting `wasi:http/incoming-handler` | laravel-wasi host, `wasmtime serve`, Spin (same file, E5/E6); containers on EC2, Cloud Run, Azure, GCP via the host binary |
| `workers` | `wasm32-unknown-unknown` | JS shim + wasm | Cloudflare Workers |

One binary for every host is not possible: Workers does not run WASI components, and E7 needed a different target triple.

Hard blockers and the fix for each:

| Blocker (evidence) | Fix |
|---|---|
| Tokio `net/fs/process/signal/rt-multi-thread` (E1) | Feature-gate per target; route all spawn/sleep/timeout through one `rt` shim (track A). |
| SQLx tokio runtime; sealed `Backend` (E3, E8) | New `sqlx-wasi` driver implementing `sqlx::Database` over a host SQL transport, added as a fourth backend (track C). |
| `reqwest` on wasip2 (E3) | Swap the HTTP client transport behind `laravel::http` client: hyper + rustls over Tokio sockets on WASI (V6a, V6b; not wstd, V6c), fetch on Workers (D6). |
| `cap-std`, closed storage enum (E3, E8) | Add WASI-filesystem and blob variants in the fork (D5). |
| `crossterm`/`cliclack`, `signal-hook` (E3) | Console UI is native-only; commands run through a console bridge (E6). |
| Listener in `src/foundation/console.rs` (E8) | New entry points that call `into_router()` per request (B2, B3). |
| No long-running process on wasm (queue worker, scheduler, Reverb) | Host triggers call reserved routes; Reverb/WebSockets are out of v1. |

## 4. Architecture

### 4.1 Repository layout and ownership

One repo, `laravel-wasi/laravel-wasi`. Every directory has exactly one owning track. A task may only edit paths it owns.

```
framework/                 git submodule: laravel-wasi/rust-framework@wasi, the fork of laravel/rust-framework (see UPSTREAM.md)
  crates/core              track A
  crates/http              track B
  crates/database          track C
  crates/cache|queue|schedule|notifications|client|events|workflow   track D (one task per crate)
  crates/console|feature|search|reverb|redis   untouched in v1 (native-only or gated off)
  src/foundation           track B (entry points), src/db track C, rest track D
  crates/rt                NEW, track A: spawn/sleep/timeout/clock shim
  crates/sqlx-wasi         NEW, track C: sqlx Database driver over a SQL transport
crates/platform            NEW, track A: capability traits + per-target adapters (spin, workers, native)
host/                      NEW, track E: Wasmtime host (crates: host-core, host-providers, host-triggers)
cli/                       NEW, track E: `laravel-wasi` binary
starter/                   NEW, track F: port of laravel/rust
conformance/               NEW, track F: cross-target test app + harness
wit/                       contract, integrator only
docs/                      track F
Cargo.toml (root), framework/Cargo.toml features, .github/   integrator only
```

Collision rules:
1. Wave 0 lands first, alone, and freezes every shared contract (section 5).
2. Root manifests, feature lists, `wit/` and CI files are changed only by the integrator. A task that needs a new dependency or feature asks in its PR description; the integrator adds it.
3. Upstream files are changed with `#[cfg(...)]` additions next to the original code, never by rewriting or reformatting it, so upstream releases keep merging. A task that must touch a crate owned by another track opens an issue for that track instead.
4. New behaviour goes in new files (`wasi.rs`, `workers.rs`) wherever possible.
5. Every task ships its own test in its own directory; `conformance/` cases are one file per feature.

### 4.2 Runtime model

- **Entry.** `src/main.rs` becomes `laravel::main!(app::configure);`. It expands to the upstream `configure().run()` on native, a `wasi:http/incoming-handler` export on `wasi` (via wstd), and `#[event(fetch)]` on `workers`. All three call `Application::into_router()` and dispatch one request through it.
- **`rt` shim (v3).** `laravel_rt::{spawn, spawn_blocking, sleep, timeout, interval, now}`. Native maps to Tokio. `wasi` **also maps to Tokio**: the entry point wraps each request in a current-thread Tokio runtime (V1b), so the framework's existing `tokio::spawn` and `tokio::time` calls run unchanged and only `spawn_blocking`, `process` and `signal` need gating. `workers` maps to `wasm-bindgen-futures` and `worker::Delay`, and every `Instant::now` must go through the shim because `std::time::Instant` panics there (V1c). Detached work must finish before the response is released (Workers: `ctx.wait_until`).
- **Capabilities.** The guest speaks **Spin's WIT interfaces** (`sqlite`, `key-value`, `variables`, outbound HTTP via `wasi:http`) on the `wasi` target. The laravel-wasi host implements the same interfaces, so one guest adapter covers both Spin and our host. Workers gets a second adapter (D1, KV, R2, Queues, Cron). Native keeps upstream drivers. *Design choice, to confirm in D-3.*
- **Database (v3).** Two paths. **`wasi`: upstream SQLx Postgres, unchanged**, with `runtime-tokio` and `--cfg tokio_unstable`, connecting over `wasi:sockets` (V3b, V3c). The sealed `Backend` trait is not touched for this. Because every request is a fresh instance, the guest pool is capped at 1–2 connections and real pooling sits outside it (PgBouncer, or a pooler in the laravel-wasi host). **`workers`, and SQLite anywhere: `sqlx-wasi`**, a `sqlx::Database` implementation over a small `SqlTransport` trait with its own connection handling, since `sqlx::Pool` cannot run without a runtime (V3a) and SQLx's SQLite driver needs threads (V3d). Transports: Cloudflare D1, Spin/host SQLite. Upstream's `database` drivers for cache, sessions and queues work on a target as soon as its DB path does.
- **Background work.** Queue and scheduler run as short ticks: the host (or a Workers Cron/Queue consumer) calls `POST /__laravel/queue/work` and `POST /__laravel/schedule/run`, signed with an app key. No daemon inside wasm.
- **Console.** `laravel-wasi <command>` (migrate, db:seed, route:list, custom commands) sends argv to `POST /__laravel/console` on a local instance of the component and prints the streamed output. Generators (`make:*`) are pure file templates in the CLI.

### 4.3 Host and CLI (the "Spin, remodelled")

- `laravel-wasi` is one native binary: CLI plus an embedded Wasmtime host.
- Manifest `laravel.toml`: app name, build profile, bindings (`[database.default]`, `[cache]`, `[storage.disks.*]`, `[queue]`, `[schedule]`, `[variables]`), limits, and `[deploy.<target>]` blocks. `build` generates `spin.toml` and `wrangler.toml` from it; users do not write those.
- Host crates: `host-core` (engine, linker, instance pool, limits, pre-init), `host-providers` (SQLite, Postgres, KV, blob on disk/S3, variables/secrets, outbound HTTP allow-list), `host-triggers` (HTTP, cron, queue).
- Commands: `new`, `serve` (watch + rebuild), `build --target wasi|workers|native`, `migrate`, `db:seed`, `route:list`, `make:model|handler|migration|job|middleware|policy|command`, `test`, `deploy --target spin|cloudflare|oci|azure|gcp`, `doctor`.

### 4.4 Deployment map

| Platform | How | Status |
|---|---|---|
| Wasmtime (`wasmtime serve`) | `wasi` component; Postgres directly with `-S inherit-network` (V3c); KV and blob still need our host or Spin | HTTP + Postgres proven locally (E5, V3c) |
| Spin / Fermyon / SpinKube | `wasi` component + generated `spin.toml` | HTTP + Postgres proven locally (E6, V3c); accepted as the proof for Fermyon Cloud |
| Cloudflare Workers | `workers` build + generated `wrangler.toml` (D1, KV, R2, Queues, Cron) | HTTP proven on real Cloudflare (V5a); D1, KV and R2 proven in local workerd (V5c) |
| EC2 | `laravel-wasi` host binary + component under systemd or OCI; or the native build | same as the local Wasmtime and Spin runs |
| Google Cloud Run, Cloud Functions gen2 | OCI image with host + component, listening on `$PORT` | container contract proven in Docker with `wasmtime serve` (V5e) |
| AWS Lambda | OCI image with host + component behind AWS Lambda Web Adapter | proven in the Lambda runtime emulator (V5d) |
| Azure Functions | custom handler: host binary listening on `FUNCTIONS_CUSTOMHANDLER_PORT` | proven in Azure Functions Core Tools with `wasmtime serve` (V5f) |
| Wasmer / WASIX | not the `wasi` artifact (V4b); separate WASIX build and port (G-W) | HTTP spike proven locally (V4e); framework does not build there yet |

## 5. Wave 0: contracts to freeze before parallel work (one owner, serial)

| ID | Goal | Done when |
|---|---|---|
| W0-1 | Import `laravel/rust-framework` 0.1.5 into `framework/` with history note, licence and an `UPSTREAM.md` sync procedure. Native build and upstream test suites pass unchanged. | `cargo test` in `framework/` matches upstream results. |
| W0-2 | Cargo feature and cfg scheme: `runtime-native` (default), `runtime-wasi`, `runtime-workers`; `database-wasi`; target-specific dependency tables; pinned toolchain and wasi-sdk in `rust-toolchain.toml` and a `just setup`. | `cargo check` for all three modes runs in CI (failures allowed, listed in a baseline file). |
| W0-3 | `laravel_rt` API signatures (no bodies beyond native). | Doc-tested signatures merged; every later task codes against them. |
| W0-4 | `laravel_platform` capability traits: `Sql`, `Kv`, `Blob`, `Variables`, `OutboundHttp`, `Clock`, `Random`, with error types, obtained by name from the `Platform` trait. `Kv` has no expiry and no atomic operations; `Sql::batch` is the atomic primitive. | Traits merged with an in-memory fake for each. |
| W0-5 | `wit/` world for the `wasi` target (Spin interfaces chosen and version-pinned) and the reserved routes `/__laravel/{console,queue/work,schedule/run,health}` with their signing scheme. | Written spec in `docs/contracts.md`. |
| W0-6 | `laravel.toml` schema (serde structs + JSON schema) in a small shared crate used by CLI and host. | Schema crate merged with round-trip tests. |
| W0-7 | CI skeleton: per-crate jobs, three-target matrix, baseline-of-known-failures file so each track can turn its own lines green. | Pipeline green on main. |
| W0-8 | **Done in v3** (section 2.1, V1–V6). | Recorded. B2 uses the per-request Tokio runtime for the handler and for every body frame; no wstd futures inside it. |

Estimate: 4–6 working days. Nothing else starts before W0-3..W0-6 are merged.

## 6. Parallel tracks (after Wave 0)

Each task lists its goal, the only paths it may edit, what it needs, and a check that proves it is done. Days are for one experienced Rust developer.

### Track A: runtime shim and core (owner of `framework/crates/{core,rt}`, `crates/platform`)

| ID | Goal | Needs | Done when | Days |
|---|---|---|---|---|
| A1 | `laravel_rt` implemented for native and wasi (both Tokio; wasi via the per-request runtime layer) and for workers (JS promises, `worker::Delay`, `Date` clock). | W0-3 | Shim test suite passes on native, under `wasmtime`, and in workerd. | 3–4 |
| A2 | `laravel-rust-core` builds and passes its unit tests on both wasm targets: on wasi keep Tokio calls and gate only `process`/`signal`/`spawn_blocking`; on workers route `spawn`, timers and `Instant` through `laravel_rt`; gate `ring`/`rustls`, logging without `tracing-appender`, env/config from `Variables`. | A1 | `cargo test -p laravel-rust-core` passes on native and under Wasmtime; clippy clean on both wasm targets. | 4–5 |
| A3 | Keep `inventory` as is (V2 passed on every target). Add a conformance case and remove any reliance on iteration order. | W0-7 | A registered command, migration and job are discovered at run time on Wasmtime, Spin and workerd. | 0.5 |
| A4 | Platform adapters: `spin/` (Spin WIT) and `workers/` (D1, KV, R2, env) implementing the W0-4 traits. | W0-4, W0-5 | Adapter contract tests pass on Spin and workerd against the same test file. | 4–5 |

### Track B: HTTP and entry points (owner of `framework/crates/http`, `framework/src/foundation`)

| ID | Goal | Needs | Done when | Days |
|---|---|---|---|---|
| B1 | `laravel-rust-http` builds on both wasm targets: axum without `tokio` feature, `tower-http` without `fs`, no `cap-std`, no `reqwest`. | A1 | Crate compiles on all three modes; native tests unchanged. | 3–4 |
| B2 | `laravel::main!` and the `wasi` entry: boot once per instance, dispatch through `into_router()` inside a current-thread Tokio runtime, pull every response body frame through the same runtime (V6e), read the request body before entering it or bridge it frame by frame, client IP and scheme from headers. No wstd future may be awaited inside the runtime (V6c). | B1 | Upstream HTTP suite (`tests/suite_http.rs`) passes through a Wasmtime runner; same wasm passes on Spin; a streamed response with Tokio timers between chunks passes. | 3–4 |
| B3 | `workers` entry, including the `Send` bound gap between axum handlers and Workers' single-threaded futures, and `wait_until` for detached work. | B1, A1 | Same suite passes in workerd. | 3–5 |
| B4 | Views and assets: MiniJinja templates and Vite manifest embedded at build time; static files served by host/Workers assets; Inertia responses (SSR off in v1). | B2 | Starter welcome page renders on all three targets. | 2–3 |
| B5 | Uploads and streaming: multipart without temp files on wasm, body size limits, SSE. | B2 | Conformance cases `upload`, `sse`, `large-body` pass on all targets. | 2–3 |
| B6 | Sessions, cookies, CSRF, encryption, hashing verified on wasm; bcrypt cost guidance and Workers CPU measurement. | B2, C1 | Auth conformance (register, login, bad CSRF, logout) passes on Wasmtime and Spin against PostgreSQL; sessions, CSRF, hashing and encryption pass on all targets; CPU numbers recorded in `docs/auth.md`. Register and login on Workers follow C3. | 2–3 |

### Track C: database (owner of `framework/crates/{database,sqlx-wasi}`, `framework/src/db`)

| ID | Goal | Needs | Done when | Days |
|---|---|---|---|---|
| C1 | **wasi Postgres, direct.** Build config for `--cfg tokio_unstable`, gate `tokio::process` in `schema_dump.rs`, pool defaults for one-request instances (max 1–2, no idle reaper), TLS check, network grants in `laravel.toml`/`spin.toml`. | W0-2 | Upstream `tests/suite_database.rs` and `model_users` pass on the `wasi` target against Postgres on Wasmtime and Spin. | 3–5 |
| C2 | `sqlx-wasi`: `sqlx::Database` over `SqlTransport`, SQLite dialect, with its own connection handling (no `sqlx::Pool`). Added as a fourth sealed backend in `crates/database`. | W0-4 | Database suite passes against an in-memory transport on native, wasi and workers. | 9–12 |
| C3 | Transports for C2: Cloudflare D1 (batch-based transactions, documented limits); Spin/host SQLite. | C2, A4 | Same database suite passes in workerd and on Spin; unsupported features fail with a clear error. | 3–4 |
| C4 | Connection pooling for wasi: pooler in the laravel-wasi host (or documented PgBouncer setup), so per-request instances do not open new server connections. | C1, E1 | 200 sequential requests reuse a bounded number of server connections; p95 recorded. | 2–3 |
| C5 | Migrations, schema builder, seeders and factories on wasm through the console bridge. Includes the guest half of the bridge (`POST /__laravel/console`, signed); the CLI that calls it is E6. | C1 (D1 after C3) | `migrate`, `migrate:fresh`, `migrate:status`, `db:seed` and `route:list` run in the guest against Postgres under `wasmtime serve` and Spin, called by a signed request; then the host (E6) and D1 (C3). | 2–3 |

### Track D: batteries (one task per crate, no shared files)

| ID | Goal | Owns | Needs | Done when | Days |
|---|---|---|---|---|---|
| D1 | **Implemented:** Cache and rate limiting on Wasm: database and `KvStore` (non-atomic plain values with expiry envelope), SQL counters/rate limits/locks, `PlatformKvBackend` bridge, verified on native, Wasmtime, Spin, host, and workerd. | `crates/cache` | A2, A4, C2 | Upstream cache tests pass on wasm; rate-limit conformance passes on all targets. | 3–4 |
| D2 | **Implemented:** Queue on Wasm: database driver on wasm, bounded tick-based worker (`work_tick`) on signed `/__laravel/queue/work`, retries/backoff, `failed_jobs`, push-delivery (`process_delivery`), and Cloudflare Workers Queues driver (`WorkersQueueDriver` + `consume_workers_queue_batch`). | `crates/queue` | C2, A1 | `tests/suite_queue_wasi.rs` passes on wasm; a dispatched job runs on host, Spin and workerd. | 4–6 |
| D3 | **Implemented:** Scheduler tick (`schedule::run_tick`) on signed `/__laravel/schedule/run` with overlap locks (`without_overlapping`) and `on_one_runner` deduplication across WASI, Spin, host, and Workers D1. | `crates/schedule` | D1 | A scheduled closure fires once per minute under the host cron trigger and a Workers Cron trigger. | 2–3 |
| D4 | **Implemented:** Mail and notifications over HTTP APIs: log, Resend, pure-Rust SESv2 HTTP (AWS SigV4 over `laravel::http::client::Client` on `wasm32`), failover, `mail::fake()`, and `notification::fake()` verified on Wasmtime (`notifications_wasi` 8/8), live `workerd` (`/mail-roundtrip`), and `mail_wasi` conformance across native, host, Spin, and workerd; SMTP stays native-only. | `crates/notifications` | D6 | Mail fake tests pass on wasm; a real send works against a mock HTTP server. | 2–3 |
| D5 | **Implemented:** Storage on Wasm: async `BlobBackend` + `MemoryBlobBackend`, `FakeDisk`, `Disk::with_public_url` / `Disk::url`, WASI `host-blob` (`laravel-wasi:blob/store` directory and S3 disks), and Cloudflare Workers R2 via `PlatformBlobBackend` (`crates/platform/src/blob_storage.rs`), verified on Wasmtime (`storage_wasi` 5/5), live `workerd` R2 (`crates/platform/tests/workerd`), and `storage_wasi` conformance across native, host, Spin, and workerd. | `crates/http/src/storage` (carved out of track B) | A4 | Storage tests pass on wasm for put/get/delete/url/stream. | 3–4 |
| D6 | **Implemented:** HTTP client transport: hyper + rustls over Tokio sockets on WASI (including streaming `WasiFileStream` uploads, 51/51 Wasmtime client tests + HTTPS), JavaScript `fetch` on Cloudflare Workers (`crates/client/src/http/client/transport.rs` with headers, JSON/form/multipart, streaming, timeouts, `redirect::Policy::none()`, verified live in `workerd`), and `http_client_wasi` conformance. | `crates/client` | A1 | Client tests, including HTTPS, pass against a local mock on all targets. | 3–4 |
| D7 | **Implemented:** Events, listeners, queued listeners, workflows (`laravel_rt` timers/Instant on Wasm, memory & `database-wasi` stores), and feature flags (`memory` & `database-wasi` stores + `RequireFeature`) verified on Wasmtime (`d7_wasi` 6/6), live `workerd` (`/d7-roundtrip`), and `events_workflow_feature_wasi` conformance across native, host, Spin, and workerd. | `crates/{events,workflow,feature}` | D2 | Their upstream tests pass on the `wasi` target. | 3–5 |

### Track E: host and CLI (owner of `host/`, `cli/`)

| ID | Goal | Needs | Done when | Days |
|---|---|---|---|---|
| E1 | `host-core`: Wasmtime engine, `wasi:http` trigger, instance reuse or pre-init, memory/time limits, graceful shutdown. | W0-5 | The E5 spike component and the conformance app serve under the host with limits enforced. | 5–7 |
| E2 | **Implemented:** `laravel.toml` loading, validation and binding resolution for the component path, limits, guest variables and direct PostgreSQL URLs. See [host usage](docs/host.md). | W0-6 | Golden diagnostics and the WASI app fixture check invalid manifests and resolved settings respectively. | 2 |
| E3 | Providers: SQLite, Postgres, KV (SQLite-backed, Redis optional), blob (disk, S3), variables/secrets, outbound allow-list. **E3a implemented:** SQLite, SQLite-backed KV and variables behind `fermyon:spin/*` in `host/providers`, from `[database.*]`, `[kv.*]` and `[variables]`; Postgres stays a direct guest connection. **E3b implemented:** `[outbound].allowed_hosts` restricts `wasi:http` requests, name lookups and sockets; `--network` lifts it. **E3c implemented:** `[storage.disks.*]` with `local`/`blob` (a directory) and `s3` drivers behind the host's own `laravel-wasi:blob/store` interface; `laravel_platform`'s Spin adapter reaches it with the `host-blob` feature, and the framework's disks on WASI (D5) use it. | E1, W0-4 | A4's adapter contract tests pass against the host (`scripts/test-platform-host.sh`). | 5–7 |
| E4 | **Implemented:** Host background triggers (`host/core/src/triggers.rs`) polling signed `/__laravel/queue/work` (`[queue] driver = "database"`) and ticking signed `/__laravel/schedule/run` (`[schedule] enabled = true`) with graceful shutdown. | E1 | D2 and D3 pass on the host with no external scheduler. | 2–3 |
| E5 | CLI core: `new`, `build --target`, `serve` with watch/rebuild, `doctor` (toolchain, wasi-sdk, targets). | E2 | `new` then `serve` shows the starter in under two commands on a clean machine. | 4–6 |
| E6 | Console bridge and generators: `migrate`, `db:seed`, `route:list`, custom commands, `make:*`. **Console bridge implemented:** `laravel-wasi-host console [--url <site>] -- <command>` signs the request and runs it in an in-process host, or in a component served elsewhere (Spin, `wasmtime serve`); see [host usage](docs/host.md#commands). The `make:*` generators are file templates of the CLI (section 4.2), so they land with E5. | E1, B2 | Output of `route:list` matches the native build for the starter. | 3–5 |
| E7 | **Implemented:** Packagers (`laravel-wasi package <target>` in `cli/src/package.rs`): `spin` (`spin.toml`), `workers` (`wrangler.toml` + D1 `migrations/`), `oci` (`Dockerfile` + `.dockerignore`), `ec2` (systemd unit + `.env.example`), `azure` (`host.json` + `http/function.json`), and `gcp` (Cloud Run `Dockerfile` + Knative `service.yaml`), verified by CLI tests and live `spin up` serving the conformance app. | E5 | Each generated package starts locally (Spin, workerd, Docker) and serves the conformance app. | 5–7 |

### Track F: starter, conformance, docs (owner of `starter/`, `conformance/`, `docs/`)

| ID | Goal | Needs | Done when | Days |
|---|---|---|---|---|
| F1 | Conformance app and harness: one app, one test list, run against native, host, Spin, workerd. Starts on day 1 against native so other tracks have a target. | W0-7 | Harness reports a pass/fail matrix per feature per target in CI. | 4–5 |
| F2 | Run upstream test suites under Wasmtime (`CARGO_TARGET_WASM32_WASIP2_RUNNER`). | A2 | Baseline file lists every upstream test as pass/fail/skip on wasm. | 2–3 |
| F3 | **Implemented:** Starter (`starter/`, `starter/workers/`): auth, posts CRUD, Inertia + React, users/cache/jobs/posts migrations (including D1 SQL migration `starter/workers/migrations/0001_initial.sql`), and queued `SendWelcomeEmail` job (`starter/src/jobs.rs`) building and passing end-to-end (`scripts/test-starter-f3.sh`) on native, host, Spin, and workerd. | B4, B6, C5 | Register, log in, CRUD and a queued mail work on host, Spin and workerd. | 3–4 |
| F4 | **Implemented:** Docs (`docs/index.md`, `docs/install.md`, `docs/structure.md`, `docs/targets.md`, updated `README.md`), generated support matrix (`docs/support-matrix.md` via `scripts/generate-support-matrix.py` from F1's JSON output), and static docs builder + link/matrix drift checker (`scripts/build-docs.py`) wired into CI. | F1 | Docs site builds; matrix is generated, not hand-written. | 3–4 |

### Track G: gates and hardening (after the tracks converge)

| ID | Goal | Done when | Days |
|---|---|---|---|
| G-W | **Evaluated — Written No (`docs/wasmer-wasix.md`):** Tested `wasix-org/rust` `v2026-09-18.1+rust-1.97` (`rustc 1.97.1-dev`) and `wasmer 7.6.0` against `laravel-rust@0.1.6`. Blocked by: (1) WASIX `rustc 1.97.1-dev` < required `rust-version = "1.99"` (`schema_dump.rs` `E0277` even with `--ignore-rust-version`), (2) `getrandom 0.4.3` & `0.3.4` rejecting `wasm32-wasmer-wasi`, and (3) upstream `tokio 1.53/1.54` + `mio 1.2` + `socket2 0.6` `TcpListener::bind` failing at runtime under `wasmer run --net` with `Os { code: 58, kind: Unsupported }`. | Conformance app serves under `wasmer run --net`, or a written no with the blocking crate list. | 6–10 |
| G1 | **Implemented:** Cold start, warm latency, and Wasm binary size budgets: added size-optimized `[profile.release]` (`opt-level = "s"`, `lto = "thin"`, WASI `strip = "symbols"`, cutting `conformance_wasi` from 24.27 MB to 14.08 MB / 4.65 MB gzip; `conformance_workers` 13.20 MB / 4.22 MB gzip), pre-linked `ProxyPre` host reuse, `scripts/bench-g1.sh`, `ci/budgets.json`, `docs/benchmarks.md`, and CI budget enforcement in `Starter & Conformance`. | p50/p95 numbers per target recorded; budget enforced in CI. | 3–4 |
| G2 | **Implemented:** Security review (`docs/security.md`) covering cookies, CSRF, `/__laravel/*` HMAC-SHA256 signing & replay nonces, outbound allow-lists, and host resource limits; fixed unbounded concurrency-permit wait in `host/core/src/lib.rs` (now bounded by `limits.request` → `504`) and mixed-case scheme normalization in `cli/src/package.rs::spin_outbound_host`. | Findings fixed or listed. | 3–4 |
| G3 | **Implemented:** Deploy smoke in CI on emulators (`scripts/smoke-g3.sh`): packages `starter/` via `laravel-wasi package <target>` and exercises `/up`, `/`, `/register` (+ migrations) on Spin CLI, workerd (D1), Cloud Run (`$PORT`), OCI/Lambda Web Adapter, and Azure Functions Custom Handler (`%FUNCTIONS_CUSTOMHANDLER_PORT%`); results are generated into `docs/support-matrix.md` and gated in CI. | Starter deployed and exercised once on each; results in the support matrix. | 4–6 |
| G4 | **Implemented:** Upstream sync rehearsal completed: merged `laravel/rust-framework` `v0.1.6` (`7e1ad76a`) into `wasi` with **only 1 conflict** (`Cargo.toml` version bump, listed in `framework/DOORS.md`), verified `v0.2.0` dry-run also conflicts only in `Cargo.toml`, updated `framework/DOORS.md` and `UPSTREAM.md`, and added `scripts/rehearse-upstream-sync.py`. | Merge completes with conflicts only in files listed in `UPSTREAM.md`. | 2–3 |

### Dependency order

```
W0 ──► A1 ─► A2 ─► (D1, D7)          F1, F2 start right after W0
   ├─► A3, A4
   ├─► B1 ─► B2 ─► B3, B4, B5 ─► B6
   ├─► C1 ─► C4, C5        C2 ─► C3   (C2 no longer blocks the wasi preview)
   ├─► E1 ─► E3, E4, E6     E2 ─► E5 ─► E7
   └─► D6 ─► D4      C2 ─► D2 ─► D3
all ──► F3 ─► G1..G4
```

Longest chain to the wasi preview: W0 → B1 → B2 → B6 → F3. Longest chain overall: W0 → C2 → C3 → F3 (Workers) → G3.

## 7. Estimate

| Scope | Sum of task days (one developer, serial) | Calendar with 6 parallel tracks |
|---|---:|---:|
| Wave 0 | 4–6 | 4–6 days |
| Preview 1: starter with auth and Postgres on the laravel-wasi host, `wasmtime serve` and Spin (A1–A3, B1, B2, B4–B6, C1, C5, E1–E3, E5–E6, F1–F3) | 52–73 | about 3–4 weeks after Wave 0 |
| Preview 2: the same starter on Cloudflare Workers with D1 (adds A4, B3, C2, C3) | +19–26 | about 2–3 weeks more, in parallel with the rest |
| v1: all tracks plus G, without the Wasmer port | 121–171 | about 8–10 weeks total |
| Optional: Wasmer/WASIX port (G-W) | +6–10 | after v1 |

- These are working days of focused effort and exclude waiting for cloud accounts or reviews.
- With parallel AI sessions on the tracks and one human integrator, the calendar figures are the realistic ones; the integrator, not coding speed, becomes the limit.
- **v3 change.** The three unknowns are resolved (section 2.1). Two went well: `inventory` works everywhere, and on wasi the framework can keep Tokio and SQLx Postgres as they are, which moves the custom SQL driver off the critical path for the first preview. One went badly: Workers has no Tokio runtime, timers or `Instant`, so the Workers port touches every spawn and timer site and needs the custom driver (C2 grew from 5–7 to 9–12 days because it must replace `sqlx::Pool`). The v1 total is about the same; the first usable preview is about a week earlier.
- These are estimates from task sizes, not measurements.
- v1 was 88–126 days for a from-scratch framework with a smaller feature set. v2 is larger in days because it covers the real framework surface (ORM, queues, workflows, storage, client) and a host, but it carries far less design risk.

## 8. Out of v1

Reverb/WebSocket broadcasting, `laravel::process`, full-text search, OpenTelemetry export, Redis drivers on wasm, MySQL on wasm, Inertia SSR on wasm, SMTP, multi-tenant hosting, a plugin system. Each stays available in the native mode.

## 9. Decisions (all accepted by the project owner, 2026-12-03)

| ID | Decision | Accepted choice |
|---|---|---|
| D-1 | Fork-and-port `laravel/rust-framework` vs. rewrite | Fork-and-port (section 2). |
| D-2 | Name and branding: "Laravel" is a trademark of Laravel LLC, and the crate and CLI names would be public | Check before publishing; the code plan does not depend on the name. |
| D-3 | Guest capability interfaces: reuse Spin's WIT vs. define our own | Reuse Spin's, so one guest adapter serves Spin and our host. |
| D-4 | Host: build on Spin's `spin-factors` crates (Apache-2.0) vs. plain Wasmtime | Plain Wasmtime plus our providers for v1; revisit if E3 grows. |
| D-5 | First database on wasm | **Changed in v3: Postgres first** on wasi (works today with unmodified SQLx, V3c). SQLite dialect (D1, Spin/host SQLite) second, through `sqlx-wasi`. |
| D-7 | **New in v3.** Accept `--cfg tokio_unstable` on the wasi target (Tokio documents its WASI support as unstable and subject to change) | Accept, pin the Tokio version, and run the conformance suite on every Tokio bump. |
| D-6 | Mandatory v1 deploy targets | laravel-wasi host (EC2/Cloud Run), Spin, Cloudflare Workers; Azure/GCP Functions as packagers. **Wasmer (v3):** the wasi artifact does not run there; it needs a separate WASIX port (G-W, 6–10 days). Accepted: left out of v1. |

## 10. Risks

| Risk | Signal | Response |
|---|---|---|
| Workers has no Tokio runtime, timers or `Instant` (V1c); the framework has about 60 spawn and 80 timer sites | A2, B3 | All of them go through `laravel_rt` on the workers target; if too invasive, Workers support narrows to the API surface that passes. |
| `tokio_unstable` WASI support changes between Tokio releases | CI on Tokio bumps | Pin Tokio; D-7. |
| wstd futures stall inside the Tokio runtime (V6c), so any dependency that uses wstd or `wasi:http` client calls directly will hang | B2, D6 | One-executor rule: Tokio only inside the app; lint for `wstd::` outside the entry crate. |
| One instance per request means one set of Postgres connections per request (V3c) | C4 | Pool outside the guest; cap the guest pool at 1–2. |
| Wasmer needs its own toolchain, which is behind the framework's Rust version, and `getrandom` 0.4 does not build there (V4e) | G-W | Wasmer is out of v1 (D-6). |
| `Send` bounds vs. Workers' single thread | B3 | Wrap JS futures with `worker::send`; if too invasive, Workers support narrows to the API surface that passes. |
| D1 semantics (no interactive transactions, size limits) | C3 | Document the supported subset; fail clearly; Workers + Hyperdrive Postgres as a later option. |
| Per-request boot cost on Spin and `wasmtime serve` | G1 | Pre-initialise the component; our host reuses instances. |
| Upstream moves fast (0.1.x) | G4 | Additive `cfg` changes only; weekly sync; propose the feature gates upstream. |
| bcrypt CPU on Workers (measured in B6, `docs/auth.md`: about 0.09 s per operation at cost 10 and 0.36 s at cost 12 locally, above the free-plan CPU limit) | B6 | Paid plan or lower-cost argon2 parameters; never below safe minimums. |
