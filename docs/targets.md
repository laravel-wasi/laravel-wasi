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
| Translations | `lang/` directory | Compiled in with `embed!` | Compiled in with `embed!` | Compiled in with `embed!` |

## Per-target limits and caveats

### All WebAssembly targets

- **Translations are compiled in:** an application is packaged without its `lang/` directory, and nothing reports that it is missing: text just stays untranslated. Register the files where the application is configured:

  ```rust
  .with_services(|app| {
      app.translations(laravel::embed!("lang"));
  })
  ```

  Laravel treats compiled-in languages as a package's, so `request.preferred_locale()` never picks one from `Accept-Language`. Choose the language yourself with `lang::set_locale`.

### `laravel-wasi-server` (High-throughput Wasmtime server)

- **Mailbox v2 ABI + `host-crypto`:** Runs a core Wasm guest module (`-C link-arg=--skip-wit-component` with the framework's `host-crypto` feature) inside share-nothing per-CPU `SO_REUSEPORT` Wasmtime worker pools.
- **Native-beating throughput:** Beats native `laravel-rust` v0.2.0 on all 7/7 benchmarked endpoints (up to 1.27× API, 1.14× session/cookie HTML, 10.08× in-RAM static assets) via per-guest OS-seeded ChaCha20 CSPRNG and native AES-NI / SHA-NI host crypto imports (see [Benchmarks & Budgets](benchmarks.md)).
- **Direct TLS 1.2/1.3, HTTP/2, HTTP/3 (QUIC) & K8s readiness:** Supports `--tls-cert` / `--tls-key` (`rustls` + `ring`, ALPN `h2`/`http/1.1`), per-tenant SNI certs (`cert=...,key=...`) with atomic hot-reload via `SIGHUP` or `--tls-reload-secs` (`LARAVEL_WASI_TLS_RELOAD_SECS`), opt-in `--http3` (`LARAVEL_WASI_HTTP3=true`, `--http3-alt-svc-port`), dynamic `--compress` (`LARAVEL_WASI_COMPRESS=true`, Brotli/Gzip), AOT `--precompile` `.cwasm`, `--admin-addr` (`/healthz`, `/readyz`, `/metrics`), `--log-format json`, `--tenant` / `LARAVEL_WASI_TENANTS` multi-tenant `Host` routing (bypassing kubelet's 110-pod-per-node limit), and graceful `SIGTERM` drain (see [`deploy/k8s/README.md`](../deploy/k8s/README.md)).
- **Limits & asset serving:** Supports `--assets-dir <dir>` / `--assets /prefix=dir` in-RAM serving (with precompressed `.br`/`.gz` negotiation and `must-revalidate` default on symlinked paths/mounts), per-route `--epoch-path` deadlines, `--read-timeout-ms`, `--max-memory-mib`, and `--max-instance-reuse-count`.

### Kubernetes `containerd-shim-laravel-v1` (`FROM scratch` Wasm OCI)

- **Zero Linux rootfs:** `containerd-shim-laravel-v1` (`io.containerd.laravel.v1`) runs `FROM scratch` OCI images containing only `/core.wasm` (and optional static assets) directly on containerd / Kubernetes via `RuntimeClass: laravel` (see [`deploy/k8s/shim/`](../deploy/k8s/shim/README.md)).
- **Node-side AOT cache:** Implements `containerd-shim-wasm`'s `Compiler` trait so nodes AOT-compile raw `application/wasm` layers once into containerd's content store while rejecting untrusted rootfs `.cwasm` files.

### `laravel-wasi-host` (Wasmtime — WASI 0.2 & WASI 0.3)

- **Dual WASI 0.2 + WASI 0.3 auto-detection:** Automatically detects whether a component exports `wasi:http/incoming-handler@0.2` (Preview 2) or `wasi:http/handler@0.3` (Preview 3, via `laravel-wasi-p3` and Wasmtime 51's component-model async). See [WASI Preview 3](wasip3.md).
- **Request isolation & instance reuse:** Runs each request in a Wasmtime store created from a pre-linked `ProxyPre` (P2 or P3) with configurable `--requests-per-instance`. For multi-instance deployments, use `SESSION_DRIVER=database` (or `cookie`), `CACHE_STORE=database`, and `QUEUE_CONNECTION=database`.
- **Resource limits:** Enforced from `[limits]` in `laravel.toml` (memory ceiling, wall-clock timeout, request body cap, and concurrency).
- **Outbound access:** Denied by default unless explicitly listed in `outbound_hosts` (scheme + host + port).
- **Reserved routes:** `/__laravel/console`, `/__laravel/queue/work`, and `/__laravel/schedule/run` require an HMAC-SHA256 signature derived from `APP_KEY` with replay protection (see [Contracts](contracts.md)).

### `wasmtime serve`

- **No SQLite:** The starter and applications from `laravel-wasi new` use the SQLite database of `laravel-wasi-host` and Spin, which `wasmtime serve` doesn't have, so it refuses their component: "component imports instance `fermyon:spin/sqlite`". To serve one there, remove the `register_spin_sqlite` call from `src/app.rs`, and use [PostgreSQL](#moving-a-new-application-to-postgresql) or `CACHE_STORE=memory`.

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

### Cloud packagers (OCI, EC2, AWS Lambda, Azure Functions, GCP Cloud Run)

- **SQLite:** Applications from `laravel-wasi new` keep a SQLite file in `.laravel/`, beside `laravel.toml`. A container, Cloud Run instance or Azure Functions instance has its own, which is empty when it starts and gone when it stops, so logins fail there. Where the files are read-only, as in an Azure Functions package, the host doesn't start. Use a database that they all reach, [such as PostgreSQL](#moving-a-new-application-to-postgresql), or a writable volume for a single container. On EC2, create the directories that the `systemd` unit lists in `ReadWritePaths`. An application that stores nothing needs no database: remove `[database.default]`, `DATABASE_URL` and `CACHE_STORE` from `laravel.toml`.
- **OCI / GCP Cloud Run:** Packages `laravel-wasi-host` with the compiled `.wasm` component and `laravel.toml`, binding `$PORT` on Cloud Run.
- **AWS Lambda:** `laravel-wasi package lambda` emits a Lambda Web Adapter `Dockerfile` (`public.ecr.aws/awsguru/aws-lambda-adapter:0.9.1`, `AWS_LWA_READINESS_CHECK_PATH=/up`) and AWS SAM `template.yaml` (smoke-tested in CI via `scripts/smoke-g3.sh`). Production deployments must configure a durable external database (e.g. Postgres via RDS/Aurora/Neon); packaging manifests that select SQLite is refused unless `--allow-ephemeral-sqlite` is passed explicitly for dev/testing (since Lambda `/tmp` is ephemeral per instance). For sub-millisecond cold start with AOT `.cwasm`, use [`deploy/lambda/`](../deploy/lambda/Dockerfile) with `laravel-wasi-server`.
- **EC2:** Emits a `systemd` unit running `laravel-wasi-host` against the deployed `laravel.toml` (component upgrades require only updating `app.component` and restarting the unit unless `--component` was pinned).
- **Azure Functions:** Emits a custom handler (`host.json` + `http/function.json`) launching `laravel-wasi-host` directly with `127.0.0.1:%FUNCTIONS_CUSTOMHANDLER_PORT%`.

### Moving a new application to PostgreSQL

1. In `Cargo.toml`, add `database-postgres` to the features of `laravel` for native and for WASI.
2. In `laravel.toml`, set `driver = "postgres"` and `url_env = "DATABASE_URL"` in `[database.default]`, and take the default out: `DATABASE_URL = { env = "DATABASE_URL", secret = true }`.
3. Add the server to [`[outbound].allowed_hosts`](host.md#outbound-hosts), such as `postgres://db.example.com:5432`.
4. Set `DATABASE_URL` where the application runs, and run `laravel-wasi migrate --force` with it.

This is for the native and WASI builds. A Worker can only use D1, so `laravel-wasi package workers` still needs a `sqlite` or `d1` database in `laravel.toml`.

### Wasmer / Wasmer Edge (WCGI)

- **Stock `rustc` (`wasm32-wasip1`):** Uses `crates/wcgi` (`laravel-wasi-wcgi`) to parse CGI/1.1 env vars and `stdin`, dispatch into the application's existing `axum::Router` via `tower::ServiceExt::oneshot`, and write CGI headers + body to `stdout` — no `wasix-org/rust` fork and no `tokio::net`.
- **Packaging:** `laravel-wasi package wasmer` generates `wasmer.toml` (`runner = "https://webc.org/runner/wcgi"`) and `app.yaml` (`kind: wasmer.io/App.v0`) for `wasmer package build .` and `wasmer deploy`. Local testing on Wasmer `v7.6.0` uses direct CGI invocation (`wasmer run --env REQUEST_METHOD=GET ... <wasm>`) because `wasmer run .` on 7.6.0 only dispatches `WasiRunner`.
- **Limits:** Runs per-request over CGI/1.1 without outbound TCP/HTTP sockets (`laravel-rust-client` returns a clear runtime error on `wasm32-wasip1`). Use `SESSION_DRIVER=cookie` and embed Vite browser assets in the WCGI entrypoint (as in `starter/wasmer`); `DATABASE_URL=wasi-sqlite::memory:` initializes schema per invocation for stateless demos (writes do not persist across CGI requests).

### Blocked upstream

- **Native Wasmer / WASIX sockets (`wasm32-wasmer-wasi`):** Empirically audited and still blocked upstream on `wasix-org/rust` MSRV (< 1.99), `getrandom`, and `tokio::net`; see [Wasmer / WASIX Assessment](wasmer-wasix.md) for the exact blockers and revisit criteria. Use the supported Wasmer WCGI target above in the meantime.
