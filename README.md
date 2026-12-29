# laravel-wasi

**Keep your `laravel-rust` app as-is. Run faster than native `laravel-rust`, and deploy anywhere.**

`laravel-wasi` is a WebAssembly-first fork of [Laravel for Rust](https://github.com/laravel/rust-framework) (`v0.7.0`) paired with a high-throughput Wasmtime server (`host/server` with direct TLS 1.2/1.3 + HTTP/2 + HTTP/3 and AOT `.cwasm`), a `containerd` Wasm shim (`containerd-shim-laravel-v1`), a manifest-driven WASI 0.2/0.3 host (`host/core`), and a single CLI (`laravel-wasi`). Write your routes, models, Inertia views, sessions, auth, validation, queues, and migrations once using the standard `laravel::` API — then ship the same codebase to **EC2, Kubernetes, AWS Lambda, Cloudflare Workers, Fermyon Spin / SpinKube, Wasmtime, Cloud Run, Azure Functions, or native Linux** without rewriting your application.

---

## Why `laravel-wasi`?

- **Drop-in `laravel-rust` compatibility** — Same `laravel::` API, directory layout, `StartSession`, `EncryptCookies`, Inertia SSR, ORM, and migrations. Zero framework rewrite.
- **Faster than native `laravel-rust`** — `laravel-wasi-server` (Mailbox v2) reaches **49k–248k req/s** on Inertia (**up to 66k–292k req/s** with Topcoat Rust SSR), outperforming native `laravel-rust` across every benchmarked endpoint with lower p99 latency.
- **Deploy anywhere from one codebase** — Target **EC2 / bare-metal Linux**, **Kubernetes** (distroless AOT `.cwasm` or `FROM scratch` Wasm OCI via `containerd-shim-laravel-v1`), **AWS Lambda** (Lambda Web Adapter), **Cloudflare Workers** (D1 / KV / R2), **Fermyon Spin / SpinKube**, **Wasmtime**, **Google Cloud Run**, **Azure Functions**, or a plain native binary from a single repo.
- **Sandboxed by default** — WebAssembly linear-memory isolation, manifest-enforced memory/timeout limits, and explicit outbound-host allow-lists.

---

## Benchmarks: Faster Than Native `laravel-rust`

Latest 3-way rotated median benchmark comparing identical Laravel + Inertia applications (full `StartSession`, AES-256-CBC `EncryptCookies`, Inertia SSR, and JSON/form APIs) on 4 server CPUs (`0-3`), 4 client CPUs (`4-7`), 64 connections, 0 errors / 100% HTTP 200:

| Endpoint | `laravel-wasi-server` (Mailbox v2) | `laravel-wasi-host` WASI 0.2 (`conc=1`) | `laravel-wasi-host` WASI 0.3 (`conc=16`) |
|---|---:|---:|---:|
| `GET /` (SSR + session) | **49,052 (2.18 ms)** | 17,216 (7.15 ms) | 21,223 (6.16 ms) |
| `GET /about` (SSR + session) | **56,116 (1.92 ms)** | 18,424 (6.30 ms) | 18,964 (7.33 ms) |
| `Inertia nav` (`X-Inertia: true`) | **71,635 (1.26 ms)** | 28,939 (4.64 ms) | 24,248 (5.70 ms) |
| `POST /api/increment_count` | **209,394 (0.54 ms)** | 62,215 (2.10 ms) | 40,791 (3.20 ms) |
| `GET /api/hello` | **247,998 (0.48 ms)** | 74,841 (1.71 ms) | 62,864 (2.08 ms) |
| Median Peak RSS | **92.3 MiB** | 170.8 MiB | 123.6 MiB |

*(For reference on the same 4-CPU host, native `laravel-rust` runs **39,847–224,346 req/s** on Inertia; `laravel-wasi-server` + Topcoat Rust SSR reaches **65,749 req/s** on `GET /`, **75,555 req/s** on `GET /about`, and **292,421 req/s** on `GET /api/hello` with **76.2 MiB** peak RSS.)*

**How it beats native:**
- **Share-nothing per-core Wasmtime pool (`host/server`)** — Thread-pinned `SO_REUSEPORT` workers with a direct linear-memory Mailbox v2 ABI (`!Send` local pools, zero cross-thread lock contention).
- **Synchronous middleware & crypto fast paths** — Sync-first `SpoofMethods`, `EncryptCookies`, and read-only `PreventRequestForgery`, pre-expanded AES/HMAC key schedules, zero-`serde_json` cookie payload assembly, 4 KiB Wasm CSPRNG entropy pool, and opt-in native AES-NI / SHA-NI `host-crypto` imports (with automatic pure-Rust fallback on Spin and Cloudflare Workers).
- **In-RAM static asset serving** — Pre-loaded compressed static assets served directly from the host HTTP loop without touching a Wasm guest (**10×** native).

See [docs/benchmarks.md](docs/benchmarks.md) and [`benchmarks/compare/`](benchmarks/compare/) for full cross-runtime tables, Topcoat vs Inertia numbers, methodology, and reproduction scripts.

---

## Deploy Anywhere

Write one `laravel-rust` codebase and pick the deployment target at build/package time:

| Target | Artifact / Runtime | Command / Manifest | Status |
|---|---|---|---|
| **EC2 / Bare-Metal Linux** | `laravel-wasi-server` (direct TLS 1.2/1.3 + HTTP/2, AOT `.cwasm`) or `laravel-wasi-host` (`systemd` unit) | `laravel-wasi package ec2` | Supported |
| **Kubernetes (Distroless AOT)** | Distroless container running `laravel-wasi-server` + precompiled `.cwasm`, `/readyz` + `/metrics`, graceful drain | `laravel-wasi package oci` / [`deploy/k8s/`](deploy/k8s/) | Supported |
| **Kubernetes (`FROM scratch` Wasm OCI)** | `containerd-shim-laravel-v1` (`io.containerd.laravel.v1`) + node-side AOT content-store cache, zero Linux rootfs | [`deploy/k8s/shim/`](deploy/k8s/shim/) | Supported |
| **AWS Lambda** | Container image with **AWS Lambda Web Adapter** wrapping `laravel-wasi-host` or AOT `laravel-wasi-server` (CI smoke-tested) | `laravel-wasi package lambda` / [`deploy/lambda/`](deploy/lambda/) | Supported |
| **Wasmtime** | Standard `wasm32-wasip2` component (`wasmtime serve`, `laravel-wasi-host`, `laravel-wasi-server`) | `laravel-wasi build --target wasi --release` | Supported |
| **Fermyon Spin / SpinKube** | Same `wasm32-wasip2` component + `spin.toml` (WASIp2 & Spin 4 / WASIp3) | `laravel-wasi package spin` | Supported |
| **Cloudflare Workers** | `wasm32-unknown-unknown` bundle (`workerd`, D1, KV, R2, Cron/Queues, incremental streaming) | `laravel-wasi package workers` | Supported |
| **Google Cloud Run** | Container + Knative `service.yaml` wrapping `laravel-wasi-host` (CI smoke-tested) | `laravel-wasi package gcp` | Supported |
| **Azure Functions** | Custom Handler (`host.json` + `http/function.json`) wrapping `laravel-wasi-host` (CI smoke-tested) | `laravel-wasi package azure` | Supported |
| **Wasmer / Wasmer Edge (WCGI)** | Stock `rustc` `wasm32-wasip1` WCGI binary (`laravel-wasi-wcgi`) + `wasmer.toml` + `app.yaml` (CI smoke-tested on Wasmer 7.6.0; native WASIX sockets still [blocked upstream](docs/wasmer-wasix.md)) | `laravel-wasi package wasmer` | Supported |
| **WASI Preview 3 (`wasi:http/handler@0.3`)** | Native async WASI 0.3 component (`laravel-wasi-p3`) auto-detected by `laravel-wasi-host` (Wasmtime 51+) and Spin 4.3+ (CI smoke-tested) | `laravel-wasi package wasip3` | Supported |

See [docs/targets.md](docs/targets.md) for per-target capabilities (SQLite/D1, Postgres over WASI sockets, KV, R2/S3, queues, and scheduler).

---

## Getting Started

### Prerequisites

- **Rust** pinned in `rust-toolchain.toml` (`1.100.1`), with `wasm32-wasip1`, `wasm32-wasip2`, and `wasm32-unknown-unknown`
- **`wasi-sdk` 25** (installed automatically by `just setup`)
- **Node.js** (for Inertia/Vite frontend assets and `wrangler` on Workers)
- Optional: [`just`](https://github.com/casey/just) task runner

### 1. Install the toolchain

```sh
git clone --recurse-submodules https://github.com/laravel-wasi/laravel-wasi.git
cd laravel-wasi

just setup        # portable: wasm targets, WASI SDK 25, starter frontend deps
# or on Linux x86-64 for the full runtime suite (Wasmtime, Spin, worker-build, sqlite3):
just setup-devin  # or ./scripts/setup-devin.sh
```

Verify your environment:

```sh
cargo run -p laravel-wasi-cli -- doctor
```

### 2. Create and run a Laravel app

```sh
cargo run -p laravel-wasi-cli -- new my-app                               # Inertia + React (default)
cargo run -p laravel-wasi-cli -- new my-vue-app --frontend=inertia-vue    # Inertia + Vue
cargo run -p laravel-wasi-cli -- new my-svelte-app --frontend=inertia-svelte # Inertia + Svelte
cargo run -p laravel-wasi-cli -- new my-topcoat-app --frontend=topcoat    # Topcoat Rust SSR (zero Node SSR)
cd my-app
laravel-wasi build && laravel-wasi migrate   # creates the tables, in a SQLite file
laravel-wasi serve
```

### 3. Build for any target

```sh
laravel-wasi build --target wasi --release     # Wasmtime, Spin, EC2, Kubernetes
laravel-wasi build --target workers --release  # Cloudflare Workers (D1 / KV / R2)
laravel-wasi build --target native --release   # Upstream native Linux/macOS binary
```

### 4. Deploy to your platform

Generate ready-to-deploy configs and artifacts directly from `laravel.toml`:

```sh
# Fermyon Spin
laravel-wasi package spin      # -> dist/spin/spin.toml (deploy with `spin up` / `spin deploy`)

# Cloudflare Workers
laravel-wasi package workers   # -> dist/workers/wrangler.toml + migrations/ (deploy with `npx wrangler deploy`)

# Kubernetes / Docker / OCI
laravel-wasi package oci       # -> dist/oci/Dockerfile + .dockerignore (or deploy/k8s/ & deploy/k8s/shim/)

# AWS Lambda (Lambda Web Adapter + SAM template)
laravel-wasi package lambda    # -> dist/lambda/Dockerfile + .dockerignore + template.yaml (or deploy/lambda/)

# AWS EC2 / Linux server (systemd)
laravel-wasi package ec2       # -> dist/ec2/<app>.service + <app>.env.example

# Google Cloud Run & Azure Functions
laravel-wasi package gcp       # -> dist/gcp/Dockerfile + service.yaml
laravel-wasi package azure     # -> dist/azure/host.json + http/function.json

# Wasmer / Wasmer Edge (WCGI) & WASI Preview 3
laravel-wasi package wasmer    # -> dist/wasmer/wasmer.toml + app.yaml
laravel-wasi package wasip3    # -> dist/wasip3/laravel.toml + spin.toml
```

For maximum throughput on **EC2, bare metal, or Kubernetes**, serve your compiled guest module with `laravel-wasi-server`:

```sh
cargo build --release -p laravel-wasi-server
./target/release/laravel-wasi-server \
  --listen 0.0.0.0:8080 \
  --assets-dir public \
  path/to/app.wasm
```

### 5. Run Artisan console commands & migrations

```sh
# WASI host / Spin / Wasmtime
laravel-wasi-host console --manifest laravel.toml -- migrate --force
laravel-wasi-host console --manifest laravel.toml -- route:list

# Cloudflare Workers (D1)
cd workers && npx wrangler d1 migrations apply DB --local
```

---

## How It Works

`laravel-wasi` extends `laravel/rust-framework` with WASI and Cloudflare Workers runtime modes alongside the untouched native path. Your application code stays identical across targets:

```text
Routes · Models · Controllers · Migrations · Inertia     Your app — identical on every target
-----------------------------------------------------------------------------------------------
laravel-wasi framework (fork of laravel/rust-framework)  Standard `laravel::` API
ORM · Router · Validation · Auth · Sessions · Queues
-----------------------------------------------------------------------------------------------
native   Tokio · SQLx · Hyper                            Upstream native path, untouched
wasi     Current-thread Tokio · SQLx Postgres / WASI     Optional native `host-crypto` accel
workers  JS event loop · D1 / KV / R2                    `wasm32-unknown-unknown` (`workerd`)
-----------------------------------------------------------------------------------------------
Hosts    laravel-wasi-server · laravel-wasi-host · Wasmtime · Spin · Cloudflare Workers · Native
```

---

## Repository Layout

- `framework/` — Fork of `laravel/rust-framework` (`v0.7.0`, `wasi` branch) with WASI/Workers runtime modes and opt-in `host-crypto` acceleration.
- `host/server/` — `laravel-wasi-server`, the high-throughput thread-pinned Wasmtime server (mailbox ABI, in-RAM static assets, ChaCha20 CSPRNG, AES-NI/SHA-NI host crypto).
- `host/core/` & `host/providers/` — `laravel-wasi-host`, the manifest-driven WASI 0.2/0.3 HTTP host with SQLite, KV, blob, variables, queue, and scheduler providers.
- `cli/` — `laravel-wasi` CLI (`new`, `build`, `serve`, `doctor`, `make:*`, `package`).
- `crates/platform/` & `crates/manifest/` — Platform traits (`laravel_platform`) and `laravel.toml` manifest validation.
- `wit/` — Frozen WIT world (Spin 2.0 interfaces + `wasi:http`).
- `benchmarks/` — Reproducible native vs WASI vs `laravel-wasi` server benchmark harness.

---

## Documentation

- [Documentation Home](docs/index.md)
- [Installation & Quick Start](docs/install.md)
- [Benchmarks & Budgets](docs/benchmarks.md)
- [Targets & Per-Target Limits](docs/targets.md)
- [Support Matrix (F1 Conformance)](docs/support-matrix.md)
- [Host Runtimes (`laravel-wasi-host` & `laravel-wasi-server`)](docs/host.md)
- [Project Structure](docs/structure.md)
- [Contracts & Request Signing](docs/contracts.md)
- [Database on WASI & Workers](docs/database-wasi.md)
- [Authentication & Sessions](docs/auth.md)
- [Topcoat Rust SSR Guide](docs/topcoat.md)
- [WASI Preview 3 Guide](docs/wasip3.md)
- [Releasing](docs/releasing.md)
- [Security Review (G2)](docs/security.md)

---

## License and Credits

MIT. See [LICENSE.md](LICENSE.md).

`laravel-wasi` is an independent community project built on the MIT-licensed [laravel/rust-framework](https://github.com/laravel/rust-framework); see [UPSTREAM.md](UPSTREAM.md). It is not affiliated with or endorsed by Laravel. "Laravel" is a trademark of Laravel Holdings Inc.
