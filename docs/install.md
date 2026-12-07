# Installation & Quick Start

## Prerequisites

- **Rust** pinned in `rust-toolchain.toml` (`1.100.1`), with `wasm32-wasip2` and `wasm32-unknown-unknown` targets.
- **`wasi-sdk` 25** (used to compile C dependencies such as `ring` when targeting `wasm32-wasip2`).
- **`just`** (optional task runner for repository workflows).
- **Runtime tools** (installed on demand by the scripts in `scripts/`):
  - `wasmtime` (for WASI 0.2 tests and `wasmtime serve`)
  - `spin` (for local Spin execution)
  - `node` + `wrangler` + `worker-build` (for Cloudflare Workers / `workerd`)

## 1. Set up the toolchain

From the repository root:

```sh
just setup
```

`just setup` adds `wasm32-wasip2` and `wasm32-unknown-unknown` to `rustup`, installs `wasi-sdk` into `${WASI_SDK_PATH:-.wasi-sdk/}`, and installs the starter frontend dependencies. It is portable to the platforms supported by `wasi-sdk` 25.

On Linux x86-64, `just setup-devin` additionally installs the pinned Wasmtime and Spin runtimes into `.wasmtime/` and `.spin/`, exposes them through `~/.local/bin` only when those destinations are free or already point to the same binaries, installs `worker-build` 0.9.0, and installs `sqlite3` on apt-based systems. On Linux machines without `just`, run `./scripts/setup-devin.sh` directly; it is idempotent and preserves unrelated preinstalled binaries.

Verify your environment with the CLI doctor:

```sh
cargo run -p laravel-wasi-cli -- doctor
```

## 2. Create and serve an application

Scaffold a new project:

```sh
cargo run -p laravel-wasi-cli -- new my-app
cd my-app
```

Start the development server with automatic watch/rebuild:

```sh
laravel-wasi serve
```

Or build for a specific target explicitly:

```sh
laravel-wasi build --target wasi --release
laravel-wasi build --target workers --release
laravel-wasi build --target native --release
```

## 3. Run console commands and migrations

Against a local manifest or a remote component URL (Spin / `wasmtime serve`):

```sh
laravel-wasi-host console --manifest laravel.toml -- migrate --force
laravel-wasi-host console --manifest laravel.toml -- route:list
```

For Cloudflare Workers (D1), apply SQL migrations with Wrangler:

```sh
cd workers
npx wrangler d1 migrations apply DB --local
```

## 4. Package for deployment

Generate ready-to-deploy artifacts from `laravel.toml`:

```sh
laravel-wasi package spin      # dist/spin/spin.toml
laravel-wasi package workers   # dist/workers/wrangler.toml + migrations/
laravel-wasi package oci       # dist/oci/Dockerfile + .dockerignore
laravel-wasi package ec2       # dist/ec2/<app>.service + <app>.env.example
laravel-wasi package azure     # dist/azure/host.json + http/function.json
laravel-wasi package gcp       # dist/gcp/Dockerfile + service.yaml
```

For maximum throughput on EC2, bare-metal Linux, or Kubernetes, you can also serve a compiled Mailbox v2 guest with `laravel-wasi-ultra`:

```sh
cargo build --release -p laravel-wasi-ultra
./target/release/laravel-wasi-ultra --wasm path/to/app.wasm --listen 0.0.0.0:8080 --assets /pkg=public/pkg
```

See [Targets & Per-Target Limits](targets.md) and [Benchmarks & Budgets](benchmarks.md) for runtime constraints and throughput numbers on each target.
