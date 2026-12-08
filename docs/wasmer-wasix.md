# Wasmer / Wasmer Edge & WASIX Target Assessment

- **Wasmer / Wasmer Edge via WCGI (`wasm32-wasip1`): Supported.** Uses stock `rustc` (`wasm32-wasip1`), `crates/wcgi` (`laravel-wasi-wcgi`), and `laravel-wasi package wasmer` (`wasmer.toml` with `runner = "https://webc.org/runner/wcgi"` + `app.yaml`), verified in CI on Wasmer `v7.6.0`.
- **Native WASIX sockets (`wasm32-wasmer-wasi`): Not supported (blocked upstream).** `wasm32-wasmer-wasi` remains outside v1 (decision D-6 in `PLAN.md`).

## Supported Path: Wasmer / Wasmer Edge WCGI (`wasm32-wasip1`)

`laravel-wasi-wcgi` runs any `laravel-rust` `axum::Router` on Wasmer and Wasmer Edge without `wasix-org/rust` or `tokio::net`:

```sh
# 1. Build the WCGI module with stock rustc
rustup target add wasm32-wasip1
(cd starter/wasmer && RUSTFLAGS="--cfg tokio_unstable" cargo build --target wasm32-wasip1 --release)

# 2. Generate wasmer.toml (runner = "https://webc.org/runner/wcgi") and app.yaml
laravel-wasi package wasmer --manifest starter/laravel.toml --out starter/dist/wasmer --force

# 3. Validate/build locally or deploy to Wasmer Edge
(cd starter/dist/wasmer && wasmer package build . && wasmer deploy)
```

For local CGI smoke testing against Wasmer `v7.6.0` (whose `wasmer run .` CLI only dispatches `WasiRunner`, not `WcgiRunner`), run `./scripts/smoke-g3.sh --targets wasmer` or invoke the `.wasm` binary directly with CGI env vars (`wasmer run --env REQUEST_METHOD=GET --env PATH_INFO=/up ...`).

**WCGI caveats:**
- Each request runs as a CGI/1.1 invocation (`stdin` -> `axum::Router::oneshot` -> `stdout`), so in-memory state does not persist across invocations (`SESSION_DRIVER=cookie` is emitted by default in `wasmer.toml`, and `starter/wasmer` initializes `wasi-sqlite::memory:` migrations per invocation for stateless demos).
- Browser assets (`public/build/*`) are embedded and served at `/build/*` by `starter/wasmer` because `ServeDir` is a no-op on Wasm.
- Outbound TCP/HTTP sockets are not available in WASI Preview 1 WCGI (`laravel-rust-client` returns a clear runtime error if outbound HTTP is called).

---

## Native WASIX Sockets Assessment (G-W)

This section records the empirical evaluation of building `laravel-wasi/rust-framework` (`laravel-rust` v0.1.6) and serving an `axum` + `tokio::net` HTTP app under `wasmer run --net` on the latest published WASIX toolchain.

## Tested Toolchain & Runtime

| Component | Version Tested |
|---|---|
| WASIX Rust toolchain (`wasix-org/rust`) | `v2026-09-18.1+rust-1.97` (`rustc 1.97.1-dev`) |
| `cargo-wasix` (`wasix-org/cargo-wasix`) | `v0.1.28` |
| Wasmer runtime (`wasmerio/wasmer`) | `v7.6.0` |
| Framework (`laravel-wasi/rust-framework`) | `v0.1.6` (`wasi` branch) |

## Blocking Crates & Toolchain Issues

| # | Blocker | Crate / Component | Observed Error |
|---|---|---|---|
| 1 | **Toolchain MSRV mismatch** | `wasix-org/rust` (`rustc 1.97.1-dev`) vs all 24 `laravel-rust@0.1.6` workspace crates (`rust-version = "1.99"`) | `error: rustc 1.97.1-dev is not supported by the following packages: laravel-rust@0.1.6 requires rustc 1.99` (all 24 workspace crates). Even with `--ignore-rust-version`, `crates/database/src/db/migrations/schema_dump.rs:217` fails on `rustc 1.97.1-dev` with `error[E0277]: the trait bound !: AsRef<[u8]> is not satisfied`. |
| 2 | **`getrandom` rejects `wasm32-wasmer-wasi`** | `getrandom 0.4.3` and `getrandom 0.3.4` | `getrandom 0.4.3` (`src/backends/wasi_p2_3.rs:7`): `error: Unknown version of WASI (only previews 1, 2 and 3 are supported)`. `getrandom 0.3.4`: `error: Unknown version of WASI (only previews 1 and 2 are supported) or Rust version older than 1.80 was used`. Requires patching both versions or maintaining a custom `getrandom_backend="custom"` WASIX shim. |
| 3 | **Upstream `tokio` / `mio` / `socket2` `net` unsupported under `wasmer run --net`** | `tokio 1.53` / `1.54`, `mio 1.2`, `socket2 0.6` | A minimal `axum 0.8.9` + `tokio 1.54.1` (`features = ["rt", "net", "macros"]`) binary compiles to `wasm32-wasmer-wasi`, but `tokio::net::TcpListener::bind("127.0.0.1:19876")` panics immediately at runtime under `wasmer 7.6.0 run --net` with `Os { code: 58, kind: Unsupported, message: "Not supported" }`. Serving HTTP sockets on WASIX requires replacing upstream `tokio`, `mio`, and `socket2` with Wasmer's forked `wasix-org/{tokio,mio,socket2}` crates, which diverge from `laravel/rust-framework`'s dependency graph and `DOORS.md`. |

## Revisit Criteria

Re-evaluate `wasm32-wasmer-wasi` when all three conditions hold:

1. `wasix-org/rust` ships a release based on `rustc >= 1.99`.
2. `getrandom` (0.3/0.4) supports `wasm32-wasmer-wasi` natively without crate forks.
3. Upstream `tokio` + `mio` + `socket2` support `wasmer run --net` `TcpListener::bind` without maintaining forked runtime crates.

Until then, use the supported WASI Preview 2 (`wasm32-wasip2` on `laravel-wasi-host` or Fermyon Spin) or Cloudflare Workers (`wasm32-unknown-unknown` on `workerd`) targets documented in [Targets & Per-Target Limits](targets.md).
