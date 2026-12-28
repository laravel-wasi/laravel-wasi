# WASI Preview 3 (`wasi:http/handler@0.3`)

`laravel-wasi` supports WASI Preview 3 (`wasi:http/service@0.3`) on both the **host** (`laravel-wasi-host`, powered by Wasmtime 51's native component-model async) and the **guest** (`laravel-wasi-p3`).

## Architecture

- **Host (`laravel-wasi-host`):** `host/core` enables `config.wasm_component_model_async(true)` and links both WASI 0.2 and WASI 0.3 interfaces. When loading a `.wasm` component, it automatically detects whether the component exports `wasi:http/incoming-handler@0.2` (Preview 2) or `wasi:http/handler@0.3` (Preview 3). For Preview 3 components, `--concurrent-per-instance <n>` (default `16`) multiplexes up to `n` concurrent in-flight requests onto each reused Wasmtime `Store` while Preview 2 instances remain single-request. All existing host features — `laravel.toml`, `assets_dir`, SQLite/KV/Variables providers, outbound allow-lists, memory/request limits, instance reuse (`--requests-per-instance`), and the signed `console` bridge — work identically for both.
- **Guest (`laravel-wasi-p3`):** `crates/wasip3` provides a reusable adapter that bridges `wasip3::http::types::Request` / `Response` to an in-process `axum::Router` on a persistent current-thread Tokio runtime (`OnceLock`), with zero-copy first-chunk body reads, capacity-sized streaming chunks, a `10 s` default request-body timeout (`DEFAULT_BODY_TIMEOUT`, returning `408 Request Timeout`), and a single-frame response fast path. `starter/wasip3` pairs this with the `talc` v5 Wasm allocator and `-C target-feature=+simd128`.

## Exporting a WASI Preview 3 Component

Add `laravel-wasi-p3` to a `cdylib` entrypoint crate (see `starter/wasip3/`):

```rust
laravel_wasi_p3::export!(laravel::__wasi::router(my_app::configure()));
```

The adapter takes the client's address from the header that `LARAVEL_CLIENT_ADDR_HEADER` names. `laravel-wasi-host` sets it. On Spin it has to be `spin-client-addr`, which `laravel-wasi package wasip3` writes. An own `spin.toml` needs it too, or [login limits](auth.md#login-limits) are shared by all clients.

Build the component (requires `WASI_SDK_PATH` for `ring` and `--cfg tokio_unstable` for Tokio on WASI):

```bash
RUSTFLAGS="--cfg tokio_unstable -C target-feature=+simd128" cargo build \
  --manifest-path starter/wasip3/Cargo.toml \
  --target wasm32-wasip2 \
  --release
```

## Running & Packaging

Generate `laravel.toml` (for `laravel-wasi-host`) and `spin.toml` (for Fermyon Spin 4.3+):

```bash
laravel-wasi package wasip3
```

Run locally on `laravel-wasi-host` with instance reuse and concurrent multiplexing:

```bash
laravel-wasi-host console --manifest dist/wasip3/laravel.toml -- migrate --force
laravel-wasi-host --manifest dist/wasip3/laravel.toml \
  --requests-per-instance 100 \
  --concurrent-per-instance 16
```

Or run on Spin 4.3+:

```bash
spin up --from dist/wasip3/spin.toml
```

## Security Note on Outbound Sockets

When `--network` is not enabled on `laravel-wasi-host`, `wasi:sockets@0.3` is intentionally omitted from the linker so a Preview 3 guest cannot bypass `[outbound].allowed_hosts` via unintercepted P3 DNS lookups; outbound HTTP over `wasi:http/client@0.3` still enforces `[outbound].allowed_hosts` through `WasiHttpHooks`.

## Verification

Run the end-to-end WASI Preview 3 smoke suite (migrations via signed `console`, SSR, SQLite, static assets, CSRF `403`, and 24 concurrent async requests):

```bash
./scripts/smoke-wasip3.sh
```
