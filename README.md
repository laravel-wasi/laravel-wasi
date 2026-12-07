# laravel-wasi

**Laravel for Rust, compiled to WebAssembly.** Write one Laravel-style Rust app and ship it to Wasmtime, Spin, Cloudflare Workers, or a plain native server.

> **Status: active development toward v1.** The starter app, CLI (`new`, `build`, `serve`, `doctor`, `make:*`, `package`), host runtime, and conformance matrix run across native, `laravel-wasi-host` (Wasmtime), Spin, and Cloudflare Workers (`workerd`). Follow [PLAN.md](PLAN.md) for remaining hardening gates and [docs/index.md](docs/index.md) for documentation.

## Why

[Laravel for Rust](https://github.com/laravel/rust-framework) gives Rust a batteries-included framework: routing, ORM, migrations, validation, auth, sessions, queues, cache, mail, storage. It compiles to a native server.

[Spin](https://github.com/fermyon/spin) and Cloudflare Workers give you WebAssembly deployment: small artifacts, fast cold starts, sandboxing, scale to zero. But you bring your own framework.

laravel-wasi is the two together: Spin's deployment model with Laravel's batteries.

## How it works

laravel-wasi is a fork of `laravel/rust-framework` with new runtime modes next to the native one. Your app code keeps the `laravel/rust` layout; the target is chosen at build time.

```
Routes · Models · Controllers · Migrations · Frontend      your app, the same on every target
------------------------------------------------------------
laravel-wasi framework (fork of laravel/rust-framework)    same `laravel::` API
ORM · Router · Validation · Queues · Auth · Sessions
------------------------------------------------------------
native    Tokio · SQLx · Hyper                             upstream path, untouched
wasi      Tokio current-thread runtime per request · SQLx Postgres over WASI sockets
workers   JavaScript promises and timers · D1 / KV / R2
------------------------------------------------------------
Hosts     laravel-wasi host (Wasmtime) · wasmtime serve · Spin · Cloudflare Workers · native binary
```

Each target gets its own build artifact. It is one codebase, not one universal `.wasm`.

## Targets

| Target | How | v1 |
|---|---|---|
| Wasmtime / laravel-wasi host | WASI 0.2 component | Yes |
| Spin / Fermyon | The same component in a `spin.toml` | Yes |
| Cloudflare Workers | Separate build on `workers-rs` | Yes |
| Native server (EC2, any Linux box) | Upstream native build, or the host binary | Yes |
| AWS Lambda, Google Cloud Run, Azure Functions | Packaging around the host | Yes |
| Wasmer / WASIX | Separate port | Not in v1 |

## What has been proven so far

These ran as throwaway spikes before any framework code was written. Details and commands are in [PLAN.md](PLAN.md), section 2.

- An Axum router with middleware, task-locals and bcrypt answers HTTP on Wasmtime 51 and, with the same `.wasm` file, on Spin 4.3.
- Unmodified SQLx Postgres works from inside a WASI guest, including pooling, transactions and TLS.
- A Workers build runs on Cloudflare's local runtime with D1, KV and R2, and was deployed once to real Cloudflare.
- The same component served requests under the local emulators for AWS Lambda, Cloud Run and Azure Functions.

## What is in the repository today

- `framework/`: the imported Laravel for Rust framework (0.1.5), which still builds and passes its tests natively.
- `framework/crates/rt`: `laravel_rt`, one API for tasks, timers and clocks. The same test suite passes natively, under Wasmtime and inside workerd on every CI run.
- `crates/platform`: `laravel_platform`, the traits for SQL, key-value, blob storage, variables and outbound HTTP that each host implements.
- `wit/`: the frozen WIT world (Spin 2.0 interfaces plus `wasi:http`).
- `crates/manifest`: the `laravel.toml` schema and source-located validation.
- `host/core`: the Wasmtime HTTP host, with limits and manifest-driven guest settings.
- `host/providers`: the host's SQLite, key-value and variables providers behind Spin's interfaces.
- `docs/contracts.md`: reserved routes and request signing.

## Roadmap

1. **Now:** build out the host providers and CLI, and port the remaining framework features to WASI and Workers.
2. **Preview 1:** the starter app with auth and Postgres on the laravel-wasi host, Wasmtime and Spin.
3. **Preview 2:** the same app on Cloudflare Workers with D1.
4. **v1:** queues, scheduler, cache, storage, mail, the `laravel-wasi` CLI and the cloud packagers.

## Documentation

- [Documentation Home](docs/index.md)
- [Installation & Quick Start](docs/install.md)
- [Project Structure](docs/structure.md)
- [Targets & Per-Target Limits](docs/targets.md)
- [Support Matrix (generated from F1 conformance)](docs/support-matrix.md)
- [Host Runtime (`laravel-wasi-host`)](docs/host.md)
- [Contracts & Request Signing](docs/contracts.md)
- [Database on WASI & Workers](docs/database-wasi.md)
- [Authentication & Sessions](docs/auth.md)
- [Security Review (G2)](docs/security.md)
- [Benchmarks & Budgets](docs/benchmarks.md)

## Development

Requires Rust 1.100.1 (pinned in `rust-toolchain.toml`), Node.js with `npx`, and [`just`](https://github.com/casey/just).

```sh
just setup       # portable wasm targets, WASI SDK, and starter frontend dependencies
just setup-devin # full Linux x86-64 toolchain: Wasmtime, Spin, Workers tools, sqlite3
just test-rt     # runtime suite on native, Wasmtime and workerd
```

On Linux x86-64 machines without `just` (including Devin), `./scripts/setup-devin.sh` is the idempotent full-toolchain entrypoint.

## Contributing

It is early, so the most useful things are feedback on [PLAN.md](PLAN.md) and issues describing what you would deploy with this. Star or watch the repository to follow progress.

## License and credits

MIT. See [LICENSE.md](LICENSE.md).

laravel-wasi is an independent community project built on the MIT-licensed [laravel/rust-framework](https://github.com/laravel/rust-framework); see [UPSTREAM.md](UPSTREAM.md). It is not affiliated with or endorsed by Laravel. "Laravel" is a trademark of Laravel Holdings Inc.
