# Targets & Per-Target Limits

`laravel-wasi` compiles one application codebase into target-specific artifacts. Each target enforces different runtime, I/O, and resource constraints.

## Runtime comparison

| Capability | Native | `laravel-wasi-host` (Wasmtime) | Spin | Cloudflare Workers (`workerd`) |
|---|---|---|---|---|
| Artifact | Native ELF/Mach-O binary | `wasm32-wasip2` component | Same `wasm32-wasip2` component | `wasm32-unknown-unknown` (`worker-build`) |
| Async runtime | Multi-threaded Tokio | Current-thread Tokio per request | Current-thread Tokio per request | JS event loop (`wasm-bindgen-futures`) |
| SQLite / D1 | Native `sqlx` SQLite | `wasi-sqlite://default` | `wasi-sqlite://default` | `d1://DB` (Cloudflare D1) |
| Postgres | Native `sqlx` Postgres | `sqlx` Postgres over WASI sockets + TLS | `sqlx` Postgres over WASI sockets (must allow outbound TCP host) | Not supported directly over raw TCP; use D1 or an HTTP SQL proxy |
| Cache / KV | Memory, DB, Redis | DB, host KV (`spin:key-value`) | DB, Spin KV | DB, Workers KV |
| Storage / Blobs | Local filesystem, S3 | Host blob store, S3 HTTP | S3 HTTP | Cloudflare R2 (`PlatformBlobBackend`), S3 HTTP |
| Mail | SMTP, log, Resend, SES HTTP | Log, Resend, SES HTTP (SigV4) | Log, Resend, SES HTTP (SigV4) | Log, Resend, SES HTTP (SigV4) |
| Queues | In-process worker / DB / Redis | DB queue + host `[queue]` poller or signed `/__laravel/queue/work` | DB queue + signed `/__laravel/queue/work` | DB queue + Workers Queue consumer / Cron / signed `/__laravel/queue/work` |
| Scheduler | In-process cron loop | Host `[schedule]` trigger or signed `/__laravel/schedule/run` | External cron → signed `/__laravel/schedule/run` | Workers `scheduled` Cron Trigger → `/__laravel/schedule/run` |
| Outbound HTTP | Unrestricted | Manifest `outbound_hosts` allow-list | `allowed_outbound_hosts` in `spin.toml` | `fetch()` API |

## Per-target limits and caveats

### `laravel-wasi-server` (High-throughput Wasmtime server)

- **Mailbox v2 ABI + `host-crypto`:** Runs a core Wasm guest module (`-C link-arg=--skip-wit-component` with the framework's `host-crypto` feature) inside share-nothing per-CPU `SO_REUSEPORT` Wasmtime worker pools.
- **Native-beating throughput:** Beats native `laravel-rust` v0.2.0 on all 7/7 benchmarked endpoints (up to 1.27× API, 1.14× session/cookie HTML, 10.08× in-RAM static assets) via per-guest OS-seeded ChaCha20 CSPRNG and native AES-NI / SHA-NI host crypto imports (see [Benchmarks & Budgets](benchmarks.md)).
- **Limits & asset serving:** Supports `--assets-dir <dir>` / `--assets /prefix=dir` in-RAM serving (with `must-revalidate` default on symlinked paths/mounts), per-route `--epoch-path` deadlines, `--read-timeout-ms`, `--max-memory-mib`, and `--max-instance-reuse-count`.

### `laravel-wasi-host` (Wasmtime)

- **Request isolation:** Each incoming HTTP request runs in a fresh Wasmtime store created from a pre-linked `ProxyPre` instance. In-memory state does not persist across requests; use `SESSION_DRIVER=database`, `CACHE_STORE=database` (or KV), and `QUEUE_CONNECTION=database`.
- **Resource limits:** Enforced from `[limits]` in `laravel.toml` (memory ceiling, wall-clock timeout, request body cap, and concurrency).
- **Outbound access:** Denied by default unless explicitly listed in `outbound_hosts` (scheme + host + port).
- **Reserved routes:** `/__laravel/console`, `/__laravel/queue/work`, and `/__laravel/schedule/run` require an HMAC-SHA256 signature derived from `APP_KEY` with replay protection (see [Contracts](contracts.md)).

### Fermyon Spin

- **Same `.wasm` artifact** as `laravel-wasi-host`; packaged via `laravel-wasi package spin`.
- **No background threads:** Queues and scheduled tasks are driven externally via signed HTTP calls to `/__laravel/queue/work` and `/__laravel/schedule/run`.
- **Outbound rules:** Every Postgres host, HTTP API, or UDP endpoint must be explicitly declared in `allowed_outbound_hosts`.
- **SMTP:** Raw SMTP sockets are native-only; use `log`, `resend`, or `ses` (HTTP SigV4) mailers on Wasm.

### Cloudflare Workers (`workerd`)

- **D1 batch semantics:** Cloudflare D1 executes statements over a batch-only transport without persistent per-connection `PRAGMA` state. Apply schema migrations via `wrangler d1 migrations apply` (SQL files in `workers/migrations/`).
- **R2 conditional deletes:** Workers' `R2Bucket.delete(key)` API does not offer atomic `If-Match` deletion; `PlatformBlobBackend::delete_if` performs a `head` ETag verification before deleting and caches bucket handles per binding to guard against self-moves.
- **CPU & bundle limits:** Release builds are size-optimized (`opt-level = "s"`, `lto = "thin"`) and gated against `ci/budgets.json` (see [Benchmarks & Budgets](benchmarks.md)).
- **Background work:** No persistent background threads; use Workers Cron Triggers or Queues invoking the signed internal bridges.

### Cloud packagers (OCI, EC2, Azure Functions, GCP Cloud Run)

- **OCI / GCP Cloud Run:** Packages `laravel-wasi-host` with the compiled `.wasm` component and `laravel.toml`, binding `$PORT` on Cloud Run.
- **EC2:** Emits a `systemd` unit running `laravel-wasi-host` against the deployed `laravel.toml` (component upgrades require only updating `app.component` and restarting the unit unless `--component` was pinned).
- **Azure Functions:** Emits a custom handler (`host.json` + `http/function.json`) launching `laravel-wasi-host` directly with `127.0.0.1:%FUNCTIONS_CUSTOMHANDLER_PORT%`.

### Out of scope for v1

- **Wasmer / WASIX:** Explicitly deferred outside v1 (`G-W` in `PLAN.md`).
