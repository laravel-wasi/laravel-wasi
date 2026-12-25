# Project Structure

A `laravel-wasi` application keeps the standard `laravel/rust` layout and adds a single manifest (`laravel.toml`) plus a thin `workers/` crate that runs it on Cloudflare Workers. `laravel-wasi new` creates both, and `laravel-wasi build --target workers` builds the `workers/` crate.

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

### Adding the Worker to an existing application

Applications made by `laravel-wasi new` before it created a `workers/` crate can't be built for Workers until they have one:

1. Make a new project with the same name in another directory, such as `laravel-wasi new my-app --path /tmp`.
2. Copy its `workers/` directory into your application, and the `/workers/` lines of its `.gitignore` into yours.
3. In your application's `Cargo.toml`, replace every `laravel` dependency with the new project's, then add back any features you had enabled. They choose the runtime and the database driver for each target, and take the framework from the same repository as `workers/`.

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
| `framework/` | Fork of `laravel/rust-framework` (`v0.5.0`) with `runtime-native`, `runtime-wasi`, `runtime-workers`, and `host-crypto` modes |
| `crates/platform/` | Platform traits and adapters for SQL, KV, blob storage, variables, and outbound HTTP |
| `crates/manifest/` | `laravel.toml` parser and validator |
| `wit/` | Frozen WIT world (Spin 2.0 interfaces + `wasi:http`) |
| `host/core/` & `host/providers/` | `laravel-wasi-host` manifest-driven Wasmtime runtime and built-in SQLite, KV, blob, and variables providers |
| `host/server/` | `laravel-wasi-server` thread-pinned high-throughput Wasmtime server (mailbox ABI, in-RAM assets, ChaCha20 + AES-NI/SHA-NI host crypto) |
| `cli/` | `laravel-wasi` CLI (`new`, `build`, `serve`, `doctor`, `make:*`, `package`) |
| `starter/` | Reference application verified across native, host, Spin, and workerd |
| `conformance/` | F1 conformance app and multi-target test harness |
| `benchmarks/` | Cross-runtime native vs `laravel-wasi` benchmark harness |
| `docs/` | Documentation sources and generated support matrix |
