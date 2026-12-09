# Topcoat Rust SSR with `laravel-wasi`

`laravel-wasi-topcoat` (`crates/topcoat`) lets you build Rust SSR + reactive `#[shard]` / `#[procedure]` frontends with [Topcoat](https://github.com/nick-friedrich/laravel-topcoat) while Laravel owns HTTP routing, cookies, sessions, CSRF, `Auth<U>`, and `/api/*`.

Topcoat compiles `view!` templates directly to Rust (zero Node SSR, no `minijinja` or Inertia payload serialization) and runs on native Linux, `laravel-wasi-server`, `laravel-wasi-host` (`wasm32-wasip2`), Wasmer WCGI (`wasm32-wasip1`), and Cloudflare Workers (`wasm32-unknown-unknown`).

## Quick Start

Scaffold a new Topcoat project:

```sh
laravel-wasi new my-topcoat-app --frontend=topcoat
```

Or add the dependencies to an existing `laravel-wasi` app:

```toml
[dependencies]
laravel-wasi-topcoat = { path = "../crates/topcoat" }
# IMPORTANT: disable default features and omit "serve" so Wasm targets compile cleanly
topcoat = { version = "0.12.1", default-features = false, features = [
    "asset",
    "discover",
    "router",
    "runtime",
    "tower",
    "view",
] }
```

Mount Topcoat as Laravel's `.web()` fallback:

```rust
use laravel::Application;
use laravel::foundation::ApplicationBuilder;

pub fn configure() -> ApplicationBuilder {
    laravel_wasi_topcoat::install_once(web::router);

    Application::configure().with_routing(|routing, _| {
        routing
            .health("/up")
            .api(api_routes) // stateless JSON/API endpoints (no session/cookie/CSRF overhead)
            .web(|route| {
                // Serve Topcoat's browser runtime ES module for #[shard] / #[procedure] interactivity
                route.get(
                    laravel_wasi_topcoat::RUNTIME_SCRIPT_PATH,
                    laravel_wasi_topcoat::runtime_script,
                );
                // Pages, shards, and #[procedure] calls inherit Laravel's web middleware
                route.fallback(laravel_wasi_topcoat::fallback);
            });
    })
}
```

## Architecture & Avoiding Unnecessary Middleware Overhead

The most common performance mistake when combining Laravel and Topcoat is putting **stateless, high-throughput mutations** in the wrong route group (or comparing a `.web()` Topcoat `#[procedure]` against a `.api()` endpoint).

| Route Group | Examples | Laravel Middleware Executed | Typical `laravel-wasi-server` Throughput (4 CPUs) |
|---|---|---|---|
| `.web()` | Topcoat `GET /`, `GET /about`, `POST /_topcoat/runtime/procedures/<id>` | `EncryptCookies` (AES-256-CBC + HMAC for session + `XSRF-TOKEN`), `StartSession`, `VerifyCsrfToken`, `Auth<U>` | `66k–78k req/s` (pages & procedures) |
| `.api()` | `GET /api/hello`, `POST /api/increment_count`, webhooks, token-auth JSON APIs | Stateless API middleware only (no cookie encryption, session, or CSRF) | `181k–284k req/s` |

### Rules of Thumb

1. **Use Topcoat `#[procedure]` for stateful UI actions** that need Laravel's session, `Auth<U>`, or CSRF protection (form submits, dashboard mutations, user-scoped state). Because `#[procedure]` runs inside `.web()`, Laravel automatically protects it with `VerifyCsrfToken` and cookie-encrypted sessions — there is zero clash between Laravel and Topcoat middleware (`71.1k req/s` on Topcoat `#[procedure]` vs `71.4k req/s` on a `.web()` Laravel `POST` route).
2. **Use Laravel `.api()` routes for stateless or high-QPS endpoints** (public telemetry, webhooks, bearer-token APIs, polling/compute endpoints that do not need browser sessions or CSRF). Routing those through `#[procedure]` pays cookie encryption and session startup on every request (`~71k` vs `~181k req/s` — a `2.5×` tax you do not need).
3. **Do not register Inertia middleware on `.web()`** in a Topcoat-only app (`middleware.web(|w| w.append(inertia::middleware(...)))`). It allocates shared props and inspects headers on every Topcoat page and procedure for no benefit.
4. **Build the Topcoat router once.** Always use `laravel_wasi_topcoat::install_once(web::router)` (or `TopcoatBridge::new` stored in a `OnceLock`). Never rebuild `module_router!().discover().build()` per request.

## Bridging Laravel `Auth<U>` into Topcoat

Use `fallback_with_auth::<User>` when Topcoat pages, shards, or procedures need the authenticated Laravel user:

```rust
routing.web(|route| {
    route.fallback(laravel_wasi_topcoat::fallback_with_auth::<User>);
});
```

Inside any Topcoat `#[page]`, `#[layout]`, `#[shard]`, or `#[procedure]`:

```rust
use laravel_wasi_topcoat::{auth, try_auth, tc};
use topcoat::context::Cx;

#[topcoat::runtime::procedure]
pub async fn save_profile(cx: &Cx, name: String) -> topcoat::Result<()> {
    let current = auth::<User>(cx);
    let user = current.user().await.map_err(|e| topcoat::Error::internal(e.to_string()))?;
    // Or convert laravel::Result<T> -> topcoat::Result<T> with tc(...)
    let _ = tc(Ok(user))?;
    Ok(())
}
```

Use `try_auth::<User>(cx)` if a handler may be invoked in unit tests or without `fallback_with_auth`.

## Static Assets on Wasm (`hosted_assets` vs `AssetBundle::load`)

Do **not** call `topcoat::asset::AssetBundle::load()` on Wasm targets — it looks up files next to `std::env::current_exe()`, which does not exist in WASI or Cloudflare Workers guests.

Instead, embed the generated Topcoat manifest at compile time with `hosted_assets_with_runtime(...)` (which merges in Topcoat's CSRF-aware, content-hashed runtime module) and let the host serve static files from `assets_dir`:

- **`laravel-wasi-host` / `laravel-wasi serve` / OCI / Cloud Run / Lambda / EC2 / Azure:** set `assets_dir = "public/_topcoat/assets"` in `laravel.toml` — `laravel-wasi-host` automatically serves `/_topcoat/assets/...` with ETag revalidation, immutable caching on fingerprinted filenames, and `.br`/`.gz` negotiation.
- **`laravel-wasi-server`:** pass `--assets /_topcoat/assets=public/_topcoat/assets` to serve files directly from host RAM.

```rust
use laravel_wasi_topcoat::{DEFAULT_ASSET_BASE_URL, hosted_assets_with_runtime};

pub fn router() -> topcoat::router::Router {
    let assets = hosted_assets_with_runtime(
        DEFAULT_ASSET_BASE_URL, // "/_topcoat/assets"
        include_str!("../../public/_topcoat/assets/manifest.toml"),
    )
    .expect("valid Topcoat asset manifest");

    topcoat::router::module_router!()
        .discover()
        .assets(assets)
        .layer(topcoat::runtime::RuntimeLayer::new())
        .build()
}
```

When you only need Topcoat's browser runtime (without custom compiled CSS/JS bundles), use `runtime_assets(DEFAULT_ASSET_BASE_URL)` and load `<script type="module" src=(topcoat::runtime::SCRIPT)></script>` in your root `#[layout]` `<head>`, paired with `laravel_wasi_topcoat::runtime_script` mounted at `RUNTIME_SCRIPT_PATH`. Use `empty_hosted_assets(DEFAULT_ASSET_BASE_URL)` only for purely static SSR pages with no client interactivity.

## Common Pitfalls Checklist

| Pitfall | Symptom | Fix |
|---|---|---|
| Enabling Topcoat `"serve"` feature on Wasm | Compile failure on `wasm32-*` (native socket/server deps) | Set `default-features = false` and list only `["asset", "discover", "router", "runtime", "tower", "view"]`. |
| Using `AssetBundle::load()` in Wasm | Runtime panic / missing asset manifest | Use `laravel_wasi_topcoat::hosted_assets(...)` + host `assets_dir`. |
| Calling `#[procedure]` in scripts/`curl` without `Sec-Fetch-Site` | `403` CSRF mismatch | Browser same-origin requests send `Sec-Fetch-Site: same-origin` automatically; include `-H "Sec-Fetch-Site: same-origin"` (or an `X-XSRF-TOKEN` cookie/header pair) in non-browser tests. |
| Sending JSON object to `#[procedure]` | `400` invalid JSON (`expected a tuple`) | Topcoat procedures expect a typed JSON argument array (e.g. `[{"t":"u32","bits":32,"v":"41"}]`). |
| Custom Wasm host skipping `_initialize` | `404` on all `#[discover]` routes | Reactor/mailbox hosts must call WASI's optional `_initialize` export before dispatching so `inventory::submit!` constructors run (`laravel-wasi-server` does this automatically). |
| Using `#[procedure]` for stateless high-QPS endpoints | `~2.5×` lower throughput due to `.web()` session/cookie/CSRF | Move stateless endpoints to Laravel's `.api()` group. |

## Benchmarks

See [Benchmarks & Budgets](benchmarks.md#frontend-comparison-inertia-vs-topcoat-rust-ssr) and [`benchmarks/topcoat/README.md`](../benchmarks/topcoat/README.md) for the full 4-way comparison (Native Inertia, Native Topcoat, `laravel-wasi-server` + Inertia, `laravel-wasi-server` + Topcoat).
