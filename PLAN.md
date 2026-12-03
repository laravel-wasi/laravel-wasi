# laravel-wasi: build plan (v2, second review)

Snapshot: 2026-12-03. Supersedes the first plan (kept at `docs/PLAN-v1-research.md` for its runtime and cloud background).
No framework code has been written. Everything under "Evidence" was run on a Linux x86-64 box on this date; everything else is design and is marked as such.

Pinned inputs: `laravel/rust-framework` 0.1.5 (`8e5cd9b`), `laravel/rust` (`53c0ea1`), rustc 1.100.1, Wasmtime 51.0.0, Spin 4.3.0, wrangler 4.170.0 / `worker` 0.9, wasi-sdk 25, `wstd`/`wstd-axum` 0.6.8, sqlx 0.9.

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
wasm:    Tokio(sync,rt,time,macros,io-util) · sqlx-core(no runtime) + host SQL driver
         axum Router (no `tokio` feature) · wstd (WASI 0.2) / worker (Cloudflare)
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

Not verified (each has a gate task in section 6):
- Wasmer: the 7.5.0 binary would not start on this box (needs glibc 2.38+). WASIX support is untested.
- `tokio::spawn` and `tokio::time` at run time on wasm. The spike used wstd's executor, so these compile but have no Tokio runtime behind them. The framework has about 60 spawn sites and about 80 `tokio::time` uses.
- `inventory` (used for command, migration and job registration, about 35 sites) at run time on both wasm targets.
- sqlx `Pool` without a runtime feature (compiles; behaviour at run time unknown).
- Any real cloud deployment. E7 is local workerd only.
- Per-request boot cost. `wasmtime serve` and Spin create a new instance per request, so `Application` boot runs every request unless pre-initialised.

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
| `reqwest` on wasip2 (E3) | Swap the HTTP client transport behind `laravel::http` client: wstd on WASI, fetch on Workers (D6). |
| `cap-std`, closed storage enum (E3, E8) | Add WASI-filesystem and blob variants in the fork (D5). |
| `crossterm`/`cliclack`, `signal-hook` (E3) | Console UI is native-only; commands run through a console bridge (E6). |
| Listener in `src/foundation/console.rs` (E8) | New entry points that call `into_router()` per request (B2, B3). |
| No long-running process on wasm (queue worker, scheduler, Reverb) | Host triggers call reserved routes; Reverb/WebSockets are out of v1. |

## 4. Architecture

### 4.1 Repository layout and ownership

One repo, `laravel-wasi/laravel-wasi`. Every directory has exactly one owning track. A task may only edit paths it owns.

```
framework/                 fork of laravel/rust-framework 0.1.5, lib name stays `laravel`
  crates/core              track A
  crates/http              track B
  crates/database          track C
  crates/cache|queue|schedule|notifications|client|events|workflow   track D (one task per crate)
  crates/console|feature|search|reverb|redis   untouched in v1 (native-only or gated off)
  src/foundation           track B (entry points), src/db track C, rest track D
  crates/rt                NEW, track A: spawn/sleep/timeout/clock shim
  crates/sqlx-wasi         NEW, track C: sqlx Database driver over a SQL transport
  crates/platform          NEW, track A: capability traits + per-target adapters (spin/, workers/, native/)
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
- **`rt` shim.** `laravel_rt::{spawn, spawn_blocking, sleep, timeout, interval, now}`. Native maps to Tokio. `wasi` maps to wstd's reactor. `workers` maps to `wasm-bindgen-futures` and `worker::Delay`. Detached work must finish before the response is released (Workers: `ctx.wait_until`).
- **Capabilities.** The guest speaks **Spin's WIT interfaces** (`sqlite`, `key-value`, `variables`, outbound HTTP via `wasi:http`) on the `wasi` target. The laravel-wasi host implements the same interfaces, so one guest adapter covers both Spin and our host. Workers gets a second adapter (D1, KV, R2, Queues, Cron). Native keeps upstream drivers. *Design choice, to confirm in D-3.*
- **Database.** `sqlx-wasi` implements `sqlx::Database` (arguments, rows, type info, transactions) over a small `SqlTransport` trait. Transports: Spin/host SQLite, host Postgres, Cloudflare D1. The framework's query builder, models, relations, migrations and schema builder stay as they are. Because upstream already ships `database` drivers for cache, sessions and queues, those work on wasm as soon as the DB does.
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
| Wasmtime (`wasmtime serve`) | `wasi` component; SQL/KV need our host or Spin, so plain Wasmtime is stateless only | E5 proven for HTTP |
| Spin / Fermyon / SpinKube | `wasi` component + generated `spin.toml` | E6 proven for HTTP |
| Cloudflare Workers | `workers` build + generated `wrangler.toml` (D1, KV, R2, Queues, Cron) | E7 proven locally for HTTP |
| EC2 | `laravel-wasi` host binary + component under systemd or OCI; or the native build | design |
| Google Cloud Run, Cloud Functions gen2 | OCI image with host + component, listening on `$PORT` | design |
| Azure Functions | custom handler: host binary listening on `FUNCTIONS_CUSTOMHANDLER_PORT` | design |
| Wasmer / WASIX | separate gate (G-W); not promised | untested |

## 5. Wave 0: contracts to freeze before parallel work (one owner, serial)

| ID | Goal | Done when |
|---|---|---|
| W0-1 | Import `laravel/rust-framework` 0.1.5 into `framework/` with history note, licence and an `UPSTREAM.md` sync procedure. Native build and upstream test suites pass unchanged. | `cargo test` in `framework/` matches upstream results. |
| W0-2 | Cargo feature and cfg scheme: `runtime-native` (default), `runtime-wasi`, `runtime-workers`; `database-wasi`; target-specific dependency tables; pinned toolchain and wasi-sdk in `rust-toolchain.toml` and a `just setup`. | `cargo check` for all three modes runs in CI (failures allowed, listed in a baseline file). |
| W0-3 | `laravel_rt` API signatures (no bodies beyond native). | Doc-tested signatures merged; every later task codes against them. |
| W0-4 | `laravel_platform` capability traits: `Sql`, `Kv`, `Blob`, `Variables`, `OutboundHttp`, `Clock`, `Random`, with error types. | Traits merged with an in-memory fake for each. |
| W0-5 | `wit/` world for the `wasi` target (Spin interfaces chosen and version-pinned) and the reserved routes `/__laravel/{console,queue/work,schedule/run,health}` with their signing scheme. | Written spec in `docs/contracts.md`. |
| W0-6 | `laravel.toml` schema (serde structs + JSON schema) in a small shared crate used by CLI and host. | Schema crate merged with round-trip tests. |
| W0-7 | CI skeleton: per-crate jobs, three-target matrix, baseline-of-known-failures file so each track can turn its own lines green. | Pipeline green on main. |
| W0-8 | Three risk spikes that can change the contracts: `tokio::spawn`/`time` on wasm, `inventory` on both wasm targets, sqlx `Pool` without a runtime. | One-page result per spike; contracts adjusted before freeze. |

Estimate: 5–7 working days. Nothing else starts before W0-3..W0-6 are merged.

## 6. Parallel tracks (after Wave 0)

Each task lists its goal, the only paths it may edit, what it needs, and a check that proves it is done. Days are for one experienced Rust developer.

### Track A: runtime shim and core (owner of `framework/crates/{core,rt,platform}`)

| ID | Goal | Needs | Done when | Days |
|---|---|---|---|---|
| A1 | `laravel_rt` implemented for native, wasi (wstd) and workers. | W0-3 | Shim test suite passes on native, under `wasmtime`, and in workerd. | 3–4 |
| A2 | `laravel-rust-core` builds and passes its unit tests on both wasm targets: replace direct `tokio::spawn`/`time`/`fs`, gate `ring`/`rustls`, logging without `tracing-appender`, env/config from `Variables`. | A1 | `cargo test -p laravel-rust-core` passes on native and under Wasmtime; clippy clean on both wasm targets. | 4–5 |
| A3 | Registration (`inventory`) works on both wasm targets, or is replaced by a generated registry behind the same macros. | W0-8 | A registered command, migration and job are discovered at run time on Wasmtime and workerd. | 1–3 |
| A4 | Platform adapters: `spin/` (Spin WIT) and `workers/` (D1, KV, R2, env) implementing the W0-4 traits. | W0-4, W0-5 | Adapter contract tests pass on Spin and workerd against the same test file. | 4–5 |

### Track B: HTTP and entry points (owner of `framework/crates/http`, `framework/src/foundation`)

| ID | Goal | Needs | Done when | Days |
|---|---|---|---|---|
| B1 | `laravel-rust-http` builds on both wasm targets: axum without `tokio` feature, `tower-http` without `fs`, no `cap-std`, no `reqwest`. | A1 | Crate compiles on all three modes; native tests unchanged. | 3–4 |
| B2 | `laravel::main!` and the `wasi` entry: boot once per instance, dispatch through `into_router()`, streaming bodies, client IP and scheme from headers. | B1 | Upstream HTTP suite (`tests/suite_http.rs`) passes through a Wasmtime runner; same wasm passes on Spin. | 3–4 |
| B3 | `workers` entry, including the `Send` bound gap between axum handlers and Workers' single-threaded futures, and `wait_until` for detached work. | B1, A1 | Same suite passes in workerd. | 3–5 |
| B4 | Views and assets: MiniJinja templates and Vite manifest embedded at build time; static files served by host/Workers assets; Inertia responses (SSR off in v1). | B2 | Starter welcome page renders on all three targets. | 2–3 |
| B5 | Uploads and streaming: multipart without temp files on wasm, body size limits, SSE. | B2 | Conformance cases `upload`, `sse`, `large-body` pass on all targets. | 2–3 |
| B6 | Sessions, cookies, CSRF, encryption, hashing verified on wasm; bcrypt cost guidance and Workers CPU measurement. | B2, C2 | Auth conformance (register, login, bad CSRF, logout) passes on all targets; CPU numbers recorded. | 2–3 |

### Track C: database (owner of `framework/crates/{database,sqlx-wasi}`, `framework/src/db`)

| ID | Goal | Needs | Done when | Days |
|---|---|---|---|---|
| C1 | `sqlx-wasi`: `sqlx::Database` implementation over `SqlTransport`, SQLite dialect first (types: integer, real, text, blob, bool, json, uuid, time, decimal). | W0-4, W0-8 | sqlx's own SQLite-style type and query tests pass against an in-memory transport on native and wasm. | 6–8 |
| C2 | Fourth sealed backend `Wasi` in `crates/database` (`backend.rs`, `neutral.rs`, `pools.rs`), connection handling without a sqlx runtime. | C1 | Upstream `tests/suite_database.rs` and `model_users` pass on the `wasi` target against host SQLite. | 5–7 |
| C3 | Transports: Spin/host SQLite; Cloudflare D1 (batch-based transactions, documented limits). | C1, A4 | Same database suite passes on Spin and workerd; unsupported features fail with a clear error. | 3–4 |
| C4 | Postgres dialect through the host (`SqlTransport` over host-side sqlx). | C2, E3 | Database suite passes on the laravel-wasi host against Postgres. | 3–5 |
| C5 | Migrations, schema builder, seeders and factories on wasm through the console bridge. | C2, E6 | `laravel-wasi migrate` and `db:seed` work on host SQLite, Spin and D1. | 2–3 |

### Track D: batteries (one task per crate, no shared files)

| ID | Goal | Owns | Needs | Done when | Days |
|---|---|---|---|---|---|
| D1 | Cache and rate limiting: database and KV stores, atomic increment and locks. | `crates/cache` | A2, A4, C2 | Upstream cache tests pass on wasm; rate-limit conformance passes on all targets. | 3–4 |
| D2 | Queue: database driver on wasm, tick-based worker on `/__laravel/queue/work`, retries, failed jobs; Workers Queues driver. | `crates/queue` | C2, A1 | `tests/suite_queue.rs` passes on wasm; a dispatched job runs on host, Spin and workerd. | 4–6 |
| D3 | Scheduler tick on `/__laravel/schedule/run` with overlap locks. | `crates/schedule` | D1 | A scheduled closure fires once per minute under the host cron trigger and a Workers Cron trigger. | 2–3 |
| D4 | Mail and notifications over HTTP APIs (log, Resend, SES HTTP); SMTP stays native-only. | `crates/notifications` | D6 | Mail fake tests pass on wasm; a real send works against a mock HTTP server. | 2–3 |
| D5 | Storage: WASI filesystem disk and blob disk (host blob, R2) added to the `Store` enum. | `crates/http/src/storage` (carved out of track B) | A4 | Storage tests pass on wasm for put/get/delete/url/stream. | 3–4 |
| D6 | HTTP client transport: wstd on wasi, fetch on workers, same `laravel::http` client API. | `crates/client` | A1 | Client tests pass against a local mock on all targets. | 3–4 |
| D7 | Events, listeners, queued listeners, workflows, feature flags compile and pass on wasm. | `crates/{events,workflow,feature}` | D2 | Their upstream tests pass on the `wasi` target. | 3–5 |

### Track E: host and CLI (owner of `host/`, `cli/`)

| ID | Goal | Needs | Done when | Days |
|---|---|---|---|---|
| E1 | `host-core`: Wasmtime engine, `wasi:http` trigger, instance reuse or pre-init, memory/time limits, graceful shutdown. | W0-5 | The E5 spike component and the conformance app serve under the host with limits enforced. | 5–7 |
| E2 | `laravel.toml` loading, validation and binding resolution. | W0-6 | Invalid manifests fail with line-accurate errors; golden tests. | 2 |
| E3 | Providers: SQLite, Postgres, KV (SQLite-backed, Redis optional), blob (disk, S3), variables/secrets, outbound allow-list. | E1, W0-4 | A4's adapter contract tests pass against the host. | 5–7 |
| E4 | Triggers: cron and queue polling that call the reserved routes. | E1 | D2 and D3 pass on the host with no external scheduler. | 2–3 |
| E5 | CLI core: `new`, `build --target`, `serve` with watch/rebuild, `doctor` (toolchain, wasi-sdk, targets). | E2 | `new` then `serve` shows the starter in under two commands on a clean machine. | 4–6 |
| E6 | Console bridge and generators: `migrate`, `db:seed`, `route:list`, custom commands, `make:*`. | E1, B2 | Output of `route:list` matches the native build for the starter. | 3–5 |
| E7 | Packagers: `spin.toml`, `wrangler.toml` (+ D1 migrations), OCI image, EC2 systemd unit, Azure custom handler, GCP. | E5 | Each generated package starts locally (Spin, workerd, Docker) and serves the conformance app. | 5–7 |

### Track F: starter, conformance, docs (owner of `starter/`, `conformance/`, `docs/`)

| ID | Goal | Needs | Done when | Days |
|---|---|---|---|---|
| F1 | Conformance app and harness: one app, one test list, run against native, host, Spin, workerd. Starts on day 1 against native so other tracks have a target. | W0-7 | Harness reports a pass/fail matrix per feature per target in CI. | 4–5 |
| F2 | Run upstream test suites under Wasmtime (`CARGO_TARGET_WASM32_WASIP2_RUNNER`). | A2 | Baseline file lists every upstream test as pass/fail/skip on wasm. | 2–3 |
| F3 | Starter: port of `laravel/rust` (auth pages, Inertia + React, users/cache/jobs migrations) building for all three modes. | B4, B6, C5 | Register, log in, CRUD and a queued mail work on host, Spin and workerd. | 3–4 |
| F4 | Docs: install, structure, per-target limits, support matrix generated from F1's results. | F1 | Docs site builds; matrix is generated, not hand-written. | 3–4 |

### Track G: gates and hardening (after the tracks converge)

| ID | Goal | Done when | Days |
|---|---|---|---|
| G-W | Wasmer gate: try the `wasi` artifact and a WASIX build on a box with glibc 2.38+. | Written yes/no with the failing import list if no. | 1–2 |
| G1 | Cold start and boot cost: pre-initialisation, instance reuse, size budget. | p50/p95 numbers per target recorded; budget enforced in CI. | 3–4 |
| G2 | Security review: cookies, CSRF, reserved-route signing, outbound allow-list, limits. | Findings fixed or listed. | 3–4 |
| G3 | Real cloud smoke: Cloudflare, Fermyon/Spin, EC2, Cloud Run, Azure Functions. | Starter deployed and exercised once on each; results in the support matrix. | 4–6 |
| G4 | Upstream sync rehearsal: merge the next `laravel/rust-framework` release. | Merge completes with conflicts only in files listed in `UPSTREAM.md`. | 2–3 |

### Dependency order

```
W0 ──► A1 ─► A2 ─► (D1, D7)          F1, F2 start right after W0
   ├─► A3, A4
   ├─► B1 ─► B2 ─► B3, B4, B5 ─► B6
   ├─► C1 ─► C2 ─► C3, C4, C5
   ├─► E1 ─► E3, E4, E6     E2 ─► E5 ─► E7
   └─► D6 ─► D4      C2 ─► D2 ─► D3
all ──► F3 ─► G1..G4
```

Longest chain: W0 → C1 → C2 → C5 → F3 → G3.

## 7. Estimate

| Scope | Sum of task days (one developer, serial) | Calendar with 6 parallel tracks |
|---|---:|---:|
| Wave 0 | 5–7 | 5–7 days |
| Preview: starter with auth and database on host, Spin and Workers (A, B, C1–C3, C5, E1–E3, E5–E6, F1–F3) | 71–100 | about 4–5 weeks after Wave 0 |
| v1: all tracks plus G | 122–174 | about 8–10 weeks total |

- These are working days of focused effort and exclude waiting for cloud accounts or reviews.
- With parallel AI sessions on the tracks and one human integrator, the calendar figures are the realistic ones; the integrator, not coding speed, becomes the limit.
- The range is driven by three unknowns, all resolved in Wave 0: spawn/timer behaviour on wasm, `inventory` on wasm, and sqlx pooling without a runtime. If all three go well, expect the low end.
- v1 was 88–126 days for a from-scratch framework with a smaller feature set. v2 is larger in days because it covers the real framework surface (ORM, queues, workflows, storage, client) and a host, but it carries far less design risk.

## 8. Out of v1

Reverb/WebSocket broadcasting, `laravel::process`, full-text search, OpenTelemetry export, Redis drivers on wasm, MySQL on wasm, Inertia SSR on wasm, SMTP, multi-tenant hosting, a plugin system. Each stays available in the native mode.

## 9. Decisions needed before Wave 0

| ID | Decision | Recommendation |
|---|---|---|
| D-1 | Fork-and-port `laravel/rust-framework` vs. rewrite | Fork-and-port (section 2). |
| D-2 | Name and branding: "Laravel" is a trademark of Laravel LLC, and the crate and CLI names would be public | Check before publishing; the code plan does not depend on the name. |
| D-3 | Guest capability interfaces: reuse Spin's WIT vs. define our own | Reuse Spin's, so one guest adapter serves Spin and our host. |
| D-4 | Host: build on Spin's `spin-factors` crates (Apache-2.0) vs. plain Wasmtime | Plain Wasmtime plus our providers for v1; revisit if E3 grows. |
| D-5 | First database on wasm | SQLite dialect (host SQLite, Spin SQLite, D1) first, Postgres second. |
| D-6 | Mandatory v1 deploy targets | laravel-wasi host (EC2/Cloud Run), Spin, Cloudflare Workers; Azure/GCP Functions as packagers; Wasmer behind its gate. |

## 10. Risks

| Risk | Signal | Response |
|---|---|---|
| Framework relies on a real Tokio runtime in more places than the scan shows | W0-8, A2 | Run a current-thread Tokio runtime inside the wasi entry as fallback; Workers keeps the shim. |
| `Send` bounds vs. Workers' single thread | B3 | Wrap JS futures with `worker::send`; if too invasive, Workers support narrows to the API surface that passes. |
| D1 semantics (no interactive transactions, size limits) | C3 | Document the supported subset; fail clearly; Workers + Hyperdrive Postgres as a later option. |
| Per-request boot cost on Spin and `wasmtime serve` | G1 | Pre-initialise the component; our host reuses instances. |
| Upstream moves fast (0.1.x) | G4 | Additive `cfg` changes only; weekly sync; propose the feature gates upstream. |
| bcrypt CPU on Workers (0.18 s for hash + verify at cost 10 locally, above the free-plan CPU limit) | B6 | Paid plan or lower-cost argon2 parameters; never below safe minimums. |
