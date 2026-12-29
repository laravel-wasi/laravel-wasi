# Installation & Quick Start

## Prebuilt Binaries (GitHub Releases)

Tagged releases publish prebuilt archives for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, and `aarch64-apple-darwin` containing `laravel-wasi`, `laravel-wasi-host`, and `laravel-wasi-server` (plus a separate `containerd-shim-laravel-v1` archive on Linux), along with `SHA256SUMS.txt`:

```sh
# Example for Linux x86_64 (replace v0.1.0 with the desired release tag):
curl -fsSLO https://github.com/laravel-wasi/laravel-wasi/releases/download/v0.1.0/laravel-wasi-v0.1.0-x86_64-unknown-linux-gnu.tar.gz
curl -fsSLO https://github.com/laravel-wasi/laravel-wasi/releases/download/v0.1.0/SHA256SUMS.txt
sha256sum --ignore-missing -c SHA256SUMS.txt
tar -xzf laravel-wasi-v0.1.0-x86_64-unknown-linux-gnu.tar.gz
```

## Prerequisites

- **Rust** pinned in `rust-toolchain.toml` (`1.100.1`), with `wasm32-wasip1`, `wasm32-wasip2`, and `wasm32-unknown-unknown` targets.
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

`just setup` adds `wasm32-wasip1`, `wasm32-wasip2`, and `wasm32-unknown-unknown` to `rustup`, installs `wasi-sdk` into `${WASI_SDK_PATH:-.wasi-sdk/}`, and installs the starter frontend dependencies. It is portable to the platforms supported by `wasi-sdk` 25.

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

The project takes the framework and `laravel-wasi`'s other crates from this repository's default branch. Its `Cargo.lock` files keep the commit of the first build until you run `cargo update`, in the project and in its `workers/` directory. To build on a local checkout instead, pass its `framework/` directory as `--framework-path`.

Build it and create the tables of its database, a SQLite file in `.laravel/`:

```sh
laravel-wasi build && laravel-wasi migrate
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

When Cargo builds in another directory, such as with `CARGO_TARGET_DIR` set, `build` and `serve` copy the component to where `laravel.toml` has it. Give each checkout of an application a target directory of its own. Cargo takes two checkouts in one directory for the same project, so either can get the other's code, and a plain `cargo run` mixes them up as well.

The Workers build is made from the application's `workers/` crate. To run it on your machine with the settings of your `.env`, and build it again when you change the application:

```sh
(cd workers && npx wrangler dev --env-file ../.env)
```

## 3. Run console commands and migrations

Against a local manifest or a remote component URL (Spin / `wasmtime serve`):

```sh
laravel-wasi-host console --manifest laravel.toml -- migrate --force
laravel-wasi-host console --manifest laravel.toml -- route:list
```

For Cloudflare Workers (D1), apply SQL migrations with Wrangler. They are the SQL files in `workers/migrations/`, where a new application has the cache's tables: `make:migration` writes Rust migrations only, so add the SQL for your own. `--local` is the database of `wrangler dev`. For the deployed one, pass `--remote` after the first `wrangler deploy`, which creates the database. A Worker from `laravel-wasi package workers` needs the ID of its database first: set `d1_database_id` in `laravel.toml`, under `[deploy.cloudflare]`.

```sh
(cd workers && npx wrangler d1 migrations apply DB --local)
```

## 4. Package for deployment

Generate ready-to-deploy artifacts from `laravel.toml`:

```sh
laravel-wasi package spin      # dist/spin/spin.toml
laravel-wasi package workers   # dist/workers/wrangler.toml + migrations/
laravel-wasi package oci       # dist/oci/Dockerfile + .dockerignore
laravel-wasi package ec2       # dist/ec2/<app>.service + <app>.env.example
laravel-wasi package lambda    # dist/lambda/Dockerfile + .dockerignore + template.yaml
laravel-wasi package azure     # dist/azure/host.json + http/function.json
laravel-wasi package gcp       # dist/gcp/Dockerfile + service.yaml
laravel-wasi package wasmer    # dist/wasmer/wasmer.toml + app.yaml
laravel-wasi package wasip3    # dist/wasip3/laravel.toml + spin.toml
```

For maximum throughput on EC2, bare-metal Linux, or Kubernetes, you can also serve a compiled Mailbox v2 guest with `laravel-wasi-server`:

```sh
cargo build --release -p laravel-wasi-server
./target/release/laravel-wasi-server --listen 0.0.0.0:8080 --assets-dir public path/to/app.wasm
```

See [Targets & Per-Target Limits](targets.md) and [Benchmarks & Budgets](benchmarks.md) for runtime constraints and throughput numbers on each target.
