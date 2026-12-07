# Project Structure

A `laravel-wasi` application keeps the standard `laravel/rust` layout and adds a single manifest (`laravel.toml`) plus an optional thin `workers/` wrapper crate for Cloudflare Workers.

## Starter application layout (`starter/`)

```text
starter/
├── Cargo.toml                 # Shared app crate (native, wasm32-wasip2, wasm32-unknown-unknown)
├── laravel.toml               # Target-neutral manifest: DB, KV, storage, queue, schedule, variables
├── spin.toml                  # Spin manifest for `spin up`
├── database/
│   └── migrations/            # Rust migrations (native SQLite/Postgres and WASI SQLite/Postgres)
├── public/
│   └── build/                 # Vite asset manifest and built frontend bundle
├── resources/
│   ├── js/                    # Inertia + React pages
│   └── views/                 # Embedded MiniJinja root template
├── src/
│   ├── lib.rs                 # Shared crate root (exports `app`, `http`, `jobs`, `models`, `routes`, ...)
│   ├── main.rs                # Native binary entry point
│   ├── app.rs                 # `Application::configure()` (migrations, auth, mail, views, Inertia, routes)
│   ├── jobs.rs                # Queued jobs (e.g. `SendWelcomeEmail`)
│   ├── models/                # ORM models (`User`, `Post`)
│   ├── http/handlers/         # Controllers (`auth`, `posts`, `welcome`)
│   └── routes/                # `web.rs` and `api.rs`
└── workers/
    ├── Cargo.toml             # Thin `cdylib` wrapper for `worker-build`
    ├── wrangler.toml          # Cloudflare Workers config (D1, KV, R2 bindings and vars)
    ├── migrations/            # SQL migrations applied by `wrangler d1 migrations apply`
    └── src/lib.rs             # Registers D1/KV/R2 platform bindings and delegates to `app::app::configure()`
```

## Configuration (`laravel.toml`)

`laravel.toml` is the single source of truth read by both `laravel-wasi-host` and `laravel-wasi package <target>`:

- `[app]` — application name, component path, and build defaults.
- `[database.<name>]` — database driver (`sqlite`, `postgres`, `d1`) and connection settings.
- `[kv.<name>]` — key-value stores backing cache and rate limiters.
- `[storage.disks.<name>]` — blob/object storage disks (host blob store, R2, S3).
- `[queue]` / `[schedule]` — background worker polling and cron triggers for `laravel-wasi-host` and cloud packagers.
- `[variables]` — plain values, environment passthroughs, and secret declarations (never written in plaintext into generated manifests).
- `[limits]` — per-request memory, fuel/CPU, body size, and timeout limits enforced by the host.

See [Host Runtime](host.md) for the full `laravel.toml` schema.

## Repository layout

| Path | Role |
|---|---|
| `framework/` | Fork of `laravel/rust-framework` (`v0.2.0`) with `runtime-native`, `runtime-wasi`, `runtime-workers`, and `host-crypto` modes |
| `crates/platform/` | Platform traits and adapters for SQL, KV, blob storage, variables, and outbound HTTP |
| `crates/manifest/` | `laravel.toml` parser and validator |
| `wit/` | Frozen WIT world (Spin 2.0 interfaces + `wasi:http`) |
| `host/core/` & `host/providers/` | `laravel-wasi-host` manifest-driven Wasmtime runtime and built-in SQLite, KV, blob, and variables providers |
| `host/ultra/` | `laravel-wasi-ultra` thread-pinned high-throughput Wasmtime host (mailbox ABI, in-RAM assets, ChaCha20 + AES-NI/SHA-NI host crypto) |
| `cli/` | `laravel-wasi` CLI (`new`, `build`, `serve`, `doctor`, `make:*`, `package`) |
| `starter/` | Reference application verified across native, host, Spin, and workerd |
| `conformance/` | F1 conformance app and multi-target test harness |
| `benchmarks/` | Cross-runtime native vs WASI vs `laravel-wasi-ultra` benchmark harness |
| `docs/` | Documentation sources and generated support matrix |
