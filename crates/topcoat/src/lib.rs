//! Thin bridge connecting a [`laravel-rust`](laravel) application to a
//! [`topcoat`] SSR + reactive frontend across native Tokio, `wasm32-wasip2`,
//! `wasm32-wasip1` (Wasmer WCGI), and `wasm32-unknown-unknown` (Cloudflare Workers).
//!
//! Laravel owns every HTTP request (sessions, encrypted cookies, CSRF via
//! `Sec-Fetch-Site` / `X-XSRF-TOKEN`, authentication, `/up`, `/api/*`, and signed
//! management routes). Unmatched web requests fall through to [`fallback`] or
//! [`fallback_with_auth`], which attach Laravel's [`Auth`](laravel::auth::Auth)
//! handle to request extensions and dispatch into Topcoat's [`TowerService`] via
//! [`tower::ServiceExt::oneshot`].

use std::fmt;
use std::sync::OnceLock;

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use laravel::auth::{Auth, Authenticatable};
use laravel::http::Request;
use topcoat::asset::{AssetConfig, MANIFEST_VERSION, Manifest, ManifestEntry};
use topcoat::context::Cx;
use topcoat::router::Router;
use topcoat::router::request::original_parts;
use topcoat::router::tower::TowerService;
use tower::ServiceExt as _;

pub use topcoat;

/// Default URL prefix where Topcoat's bundled browser assets are hosted.
pub const DEFAULT_ASSET_BASE_URL: &str = "/_topcoat/assets";

/// Content-hashed filename of Topcoat's browser runtime module under [`DEFAULT_ASSET_BASE_URL`].
///
/// The 8-hex-character suffix is derived from the SHA-256 digest of [`RUNTIME_SCRIPT_JS`], so
/// immutable browser caching (`max-age=31536000, immutable`) never serves stale code after updates.
pub const RUNTIME_SCRIPT_FILE: &str = "topcoat-6769e191.js";

/// Default content-hashed route path serving Topcoat's browser runtime ES module.
pub const RUNTIME_SCRIPT_PATH: &str = "/_topcoat/assets/topcoat-6769e191.js";

/// Wildcard route path for Topcoat `#[procedure]` `POST` endpoints.
pub const PROCEDURE_ROUTE_PATH: &str = "/_topcoat/runtime/procedures/{*path}";

/// Wildcard route path for Topcoat `#[shard]` `POST` endpoints.
pub const SHARD_ROUTE_PATH: &str = "/_topcoat/runtime/shards/{*path}";

/// Dedicated `POST` endpoint for Topcoat same-URL page reruns and navigations.
///
/// Laravel `v0.3.0+` restricts `route.fallback(...)` to `GET` and `HEAD`, so the
/// embedded Topcoat browser runtime forwards `X-Topcoat-Runtime: true` `POST`
/// requests here with the target page path in [`RERUN_URL_HEADER`]. This avoids
/// registering a catch-all wildcard that would shadow Laravel's `GET /`, `public/`
/// static file server, or `/api` JSON `404` fallback.
pub const RERUN_ROUTE_PATH: &str = "/_topcoat/runtime/rerun";

/// Request header carrying the original relative page URL (`path` + optional query)
/// when a Topcoat page rerun `POST` is forwarded to [`RERUN_ROUTE_PATH`].
pub const RERUN_URL_HEADER: &str = "x-topcoat-rerun-url";

/// Embedded Topcoat browser runtime ES module (from `topcoat-runtime`) prefixed with a
/// same-origin Laravel `X-XSRF-TOKEN` header forwarder for plain HTTP LAN origins.
///
/// The same bytes are shipped on disk at `crates/topcoat/assets/topcoat-6769e191.js`
/// for static hosting under `assets_dir`.
pub const RUNTIME_SCRIPT_JS: &str = include_str!("../assets/topcoat-6769e191.js");

const RUNTIME_SCRIPT_SHA256: &str =
    "6769e191bbff1b2abe36af88e90a24b2f26be2419468391a6491c65a40401c93";

static TOPCOAT: OnceLock<TopcoatBridge> = OnceLock::new();

/// Wrapper carrying Laravel's per-request [`Auth`] handle through HTTP request
/// extensions into Topcoat `#[page]`, `#[shard]`, and `#[procedure]` handlers.
struct LaravelAuth<U: Authenticatable + 'static>(Auth<U>);

impl<U: Authenticatable + 'static> Clone for LaravelAuth<U> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

/// Clonable Topcoat [`TowerService`] bridge that dispatches Laravel requests
/// into a Topcoat [`Router`].
#[derive(Clone)]
pub struct TopcoatBridge {
    service: TowerService,
}

impl fmt::Debug for TopcoatBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TopcoatBridge").finish_non_exhaustive()
    }
}

impl TopcoatBridge {
    /// Wraps a built Topcoat [`Router`] for in-process `tower::ServiceExt::oneshot` dispatch.
    #[must_use]
    pub fn new(router: Router) -> Self {
        Self {
            service: TowerService::new(router),
        }
    }

    /// Dispatches a Laravel [`Request`] into the Topcoat router.
    pub async fn dispatch(&self, request: Request) -> Response {
        self.dispatch_http(request.into_http()).await
    }

    /// Attaches Laravel's [`Auth<U>`] handle to request extensions and dispatches
    /// into the Topcoat router so handlers can retrieve it via [`auth`] / [`try_auth`].
    pub async fn dispatch_with_auth<U>(&self, auth_guard: Auth<U>, request: Request) -> Response
    where
        U: Authenticatable + Send + Sync + 'static,
    {
        let mut request = request.into_http();
        request.extensions_mut().insert(LaravelAuth(auth_guard));
        self.dispatch_http(request).await
    }

    /// Rewrites a forwarded page-rerun request's URI from [`RERUN_URL_HEADER`] and
    /// dispatches it into the Topcoat router.
    pub async fn dispatch_rerun(&self, request: Request) -> Response {
        let mut request = request.into_http();
        if let Err(response) = rewrite_rerun_uri(&mut request) {
            return response;
        }
        self.dispatch_http(request).await
    }

    /// Attaches Laravel's [`Auth<U>`] handle, rewrites a forwarded page-rerun request's
    /// URI from [`RERUN_URL_HEADER`], and dispatches it into the Topcoat router.
    pub async fn dispatch_rerun_with_auth<U>(
        &self,
        auth_guard: Auth<U>,
        request: Request,
    ) -> Response
    where
        U: Authenticatable + Send + Sync + 'static,
    {
        let mut request = request.into_http();
        if let Err(response) = rewrite_rerun_uri(&mut request) {
            return response;
        }
        request.extensions_mut().insert(LaravelAuth(auth_guard));
        self.dispatch_http(request).await
    }

    async fn dispatch_http(&self, request: axum::http::Request<axum::body::Body>) -> Response {
        match self.service.clone().oneshot(request).await {
            Ok(response) => response.map(axum::body::Body::new),
            Err(never) => match never {},
        }
    }
}

/// Installs the global Topcoat [`Router`] used by [`fallback`] and [`fallback_with_auth`].
///
/// Subsequent calls after the first are no-ops so repeated test or cold-start boots
/// never panic.
pub fn install(router: Router) {
    let _ = TOPCOAT.set(TopcoatBridge::new(router));
}

/// Lazily builds and installs the global Topcoat [`Router`] on first call.
pub fn install_once(build: impl FnOnce() -> Router) -> &'static TopcoatBridge {
    TOPCOAT.get_or_init(|| TopcoatBridge::new(build()))
}

/// Returns the installed global [`TopcoatBridge`], if [`install`] or [`install_once`] was called.
#[must_use]
pub fn global() -> Option<&'static TopcoatBridge> {
    TOPCOAT.get()
}

/// Mounts Topcoat's runtime script, runtime `POST` endpoints (procedures, shards,
/// and page reruns), and `GET`/`HEAD` page fallback onto a Laravel `.web()` router.
///
/// Leaving page `GET`/`HEAD` handling on `route.fallback(...)` preserves existing
/// Laravel `GET /` routes, Laravel's `public/` static file server, and `/api` JSON
/// `404` responses.
pub fn routes(route: &mut laravel::routing::Router) {
    route.get(RUNTIME_SCRIPT_PATH, runtime_script);
    route.post(PROCEDURE_ROUTE_PATH, fallback);
    route.post(SHARD_ROUTE_PATH, fallback);
    route.post(RERUN_ROUTE_PATH, rerun);
    route.fallback(fallback);
}

/// Mounts Topcoat's runtime script, authenticated runtime `POST` endpoints (procedures,
/// shards, and page reruns), and authenticated `GET`/`HEAD` page fallback onto a
/// Laravel `.web()` router.
pub fn routes_with_auth<U>(route: &mut laravel::routing::Router)
where
    U: Authenticatable + Send + Sync + 'static,
{
    route.get(RUNTIME_SCRIPT_PATH, runtime_script);
    route.post(PROCEDURE_ROUTE_PATH, fallback_with_auth::<U>);
    route.post(SHARD_ROUTE_PATH, fallback_with_auth::<U>);
    route.post(RERUN_ROUTE_PATH, rerun_with_auth::<U>);
    route.fallback(fallback_with_auth::<U>);
}

/// Laravel `web` handler for [`RERUN_ROUTE_PATH`] on public/unauthenticated Topcoat apps.
///
/// # Panics
///
/// Panics if [`install`] or [`install_once`] was not called before the first request.
pub async fn rerun(request: Request) -> Response {
    TOPCOAT
        .get()
        .expect("laravel_wasi_topcoat::install() must be called before handling requests")
        .dispatch_rerun(request)
        .await
}

/// Laravel `web` handler for [`RERUN_ROUTE_PATH`] that forwards Laravel's [`Auth<U>`] guard
/// into Topcoat page rerun handlers.
///
/// # Panics
///
/// Panics if [`install`] or [`install_once`] was not called before the first request.
pub async fn rerun_with_auth<U>(auth_guard: Auth<U>, request: Request) -> Response
where
    U: Authenticatable + Send + Sync + 'static,
{
    TOPCOAT
        .get()
        .expect("laravel_wasi_topcoat::install() must be called before handling requests")
        .dispatch_rerun_with_auth(auth_guard, request)
        .await
}

#[allow(clippy::result_large_err)]
fn rewrite_rerun_uri(request: &mut axum::http::Request<axum::body::Body>) -> Result<(), Response> {
    let Some(raw) = request
        .headers_mut()
        .remove(RERUN_URL_HEADER)
        .and_then(|value| value.to_str().ok().map(str::to_owned))
    else {
        return Err((
            StatusCode::BAD_REQUEST,
            "missing x-topcoat-rerun-url header",
        )
            .into_response());
    };
    if !raw.starts_with('/') || raw.starts_with("//") {
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid x-topcoat-rerun-url header",
        )
            .into_response());
    }
    let Ok(uri) = raw.parse::<axum::http::Uri>() else {
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid x-topcoat-rerun-url header",
        )
            .into_response());
    };
    if uri.scheme().is_some() || uri.authority().is_some() {
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid x-topcoat-rerun-url header",
        )
            .into_response());
    }
    *request.uri_mut() = uri;
    Ok(())
}

/// Laravel `web` fallback handler for public/unauthenticated Topcoat applications.
///
/// # Panics
///
/// Panics if [`install`] or [`install_once`] was not called before the first request.
pub async fn fallback(request: Request) -> Response {
    TOPCOAT
        .get()
        .expect("laravel_wasi_topcoat::install() must be called before handling requests")
        .dispatch(request)
        .await
}

/// Laravel `web` fallback handler that forwards Laravel's [`Auth<U>`] guard into
/// Topcoat `#[page]`, `#[shard]`, and `#[procedure]` handlers.
///
/// # Panics
///
/// Panics if [`install`] or [`install_once`] was not called before the first request.
pub async fn fallback_with_auth<U>(auth_guard: Auth<U>, request: Request) -> Response
where
    U: Authenticatable + Send + Sync + 'static,
{
    TOPCOAT
        .get()
        .expect("laravel_wasi_topcoat::install() must be called before handling requests")
        .dispatch_with_auth(auth_guard, request)
        .await
}

/// Retrieves Laravel's [`Auth<U>`] guard inside a Topcoat `#[page]`, `#[shard]`,
/// or `#[procedure]` handler.
///
/// # Panics
///
/// Panics if the request did not arrive through [`fallback_with_auth`] or
/// [`TopcoatBridge::dispatch_with_auth`] for user type `U`.
#[must_use]
pub fn auth<U>(cx: &Cx) -> &Auth<U>
where
    U: Authenticatable + Send + Sync + 'static,
{
    try_auth(cx).expect("request did not carry LaravelAuth; route through fallback_with_auth")
}

/// Retrieves Laravel's [`Auth<U>`] guard inside a Topcoat handler, returning `None`
/// if the request was dispatched without auth attached.
#[must_use]
pub fn try_auth<U>(cx: &Cx) -> Option<&Auth<U>>
where
    U: Authenticatable + Send + Sync + 'static,
{
    original_parts(cx)
        .extensions
        .get::<LaravelAuth<U>>()
        .map(|wrapped| &wrapped.0)
}

/// Converts a [`laravel::Result<T>`] into a [`topcoat::Result<T>`].
///
/// # Errors
///
/// Wraps any [`laravel::Error`] message in a [`topcoat::Error`].
pub fn tc<T>(result: laravel::Result<T>) -> topcoat::Result<T> {
    result.map_err(|error| topcoat::Error::msg(error.to_string()))
}

/// Builds a Wasm-safe [`AssetConfig`] hosted at `base_url` from an embedded Topcoat
/// `manifest.toml` string (e.g. `include_str!("../public/_topcoat/assets/manifest.toml")`).
///
/// Unlike `AssetBundle::load()`, this performs zero guest filesystem I/O and pairs
/// directly with `laravel-wasi-server --assets-dir` / `laravel.toml` `assets_dir`.
///
/// # Errors
///
/// Returns an error if `manifest_toml` is not a valid Topcoat asset manifest.
pub fn hosted_assets(
    base_url: impl Into<String>,
    manifest_toml: &str,
) -> Result<AssetConfig, String> {
    let manifest = Manifest::parse(manifest_toml)
        .map_err(|e| format!("invalid Topcoat asset manifest: {e}"))?;
    Ok(AssetConfig::hosted_at(base_url, manifest))
}

/// Returns the [`ManifestEntry`] for Topcoat's bundled browser runtime module
/// (including the Laravel `X-XSRF-TOKEN` same-origin fetch forwarder).
#[must_use]
pub fn runtime_manifest_entry() -> ManifestEntry {
    ManifestEntry {
        id: topcoat::runtime::SCRIPT.id(),
        file: RUNTIME_SCRIPT_FILE.to_owned(),
        hash: RUNTIME_SCRIPT_SHA256.to_owned(),
        content_type: "text/javascript; charset=utf-8".to_owned(),
    }
}

/// Parses an embedded Topcoat asset manifest and merges in [`runtime_manifest_entry`],
/// so user-defined static assets (CSS, JS, images) and Topcoat's CSRF-aware browser
/// runtime work together under `base_url` without guest filesystem I/O.
///
/// Any existing `topcoat::runtime::SCRIPT` entry in `manifest_toml` is replaced with
/// [`runtime_manifest_entry`] so plain HTTP LAN CSRF forwarding and content-hashed
/// immutable caching remain active.
///
/// # Errors
///
/// Returns an error if `manifest_toml` is not a valid Topcoat asset manifest.
pub fn hosted_assets_with_runtime(
    base_url: impl Into<String>,
    manifest_toml: &str,
) -> Result<AssetConfig, String> {
    let mut manifest = Manifest::parse(manifest_toml)
        .map_err(|e| format!("invalid Topcoat asset manifest: {e}"))?;
    let runtime_entry = runtime_manifest_entry();
    manifest.assets.retain(|entry| entry.id != runtime_entry.id);
    manifest.assets.push(runtime_entry);
    Ok(AssetConfig::hosted_at(base_url, manifest))
}

/// Builds a Wasm-safe [`AssetConfig`] with Topcoat's browser runtime registered
/// under `base_url` (e.g. [`DEFAULT_ASSET_BASE_URL`]), so layouts can emit
/// `<script type="module" src=(topcoat::runtime::SCRIPT)></script>` without
/// requiring guest filesystem access.
///
/// Pair this with [`runtime_script`] mounted at [`RUNTIME_SCRIPT_PATH`], or copy
/// `crates/topcoat/assets/topcoat-6769e191.js` (matching [`RUNTIME_SCRIPT_FILE`])
/// into your host's `assets_dir` under `_topcoat/assets/`.
#[must_use]
pub fn runtime_assets(base_url: impl Into<String>) -> AssetConfig {
    let manifest = Manifest {
        version: MANIFEST_VERSION,
        assets: vec![runtime_manifest_entry()],
    };
    AssetConfig::hosted_at(base_url, manifest)
}

/// Laravel route handler serving Topcoat's embedded browser runtime ES module.
///
/// Mount at [`RUNTIME_SCRIPT_PATH`] so interactive `#[shard]`, `Signal`, and
/// `#[procedure]` handlers work out of the box across native, `laravel-wasi-host`,
/// `laravel-wasi-server`, Wasmer WCGI, and Cloudflare Workers.
pub async fn runtime_script() -> Response {
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/javascript; charset=utf-8"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            ),
        ],
        RUNTIME_SCRIPT_JS,
    )
        .into_response()
}

/// Builds a Wasm-safe [`AssetConfig`] with an empty manifest at `base_url` for apps
/// that do not bundle external static assets yet.
#[must_use]
pub fn empty_hosted_assets(base_url: impl Into<String>) -> AssetConfig {
    let manifest = Manifest::parse("version = 1\nassets = []")
        .expect("static empty Topcoat manifest is valid");
    AssetConfig::hosted_at(base_url, manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt as _;
    use topcoat::asset::RouterBuilderAssetExt as _;
    use topcoat::router::{RouterBuilderDiscoverExt as _, module_router, page};
    use topcoat::runtime::{RuntimeLayer, shard};
    use topcoat::view::{View, view};

    #[shard]
    async fn counter(cx: &Cx, label: String) -> topcoat::Result<impl View> {
        let _ = cx;
        Ok(view! { <span>(label)</span> })
    }

    #[page]
    async fn home(cx: &Cx) -> topcoat::Result<impl View> {
        let _ = cx;
        Ok(view! {
            <html>
                <head>
                    <script type="module" src=(topcoat::runtime::SCRIPT)></script>
                </head>
                <body><main><h1>"Hello Topcoat"</h1>counter(label: String::from("initial"))</main></body>
            </html>
        })
    }

    #[test]
    fn empty_hosted_assets_strips_trailing_slash() {
        let cfg = empty_hosted_assets("/_topcoat/assets/");
        assert_eq!(cfg.base_url(), "/_topcoat/assets");
    }

    #[test]
    fn hosted_assets_parses_valid_manifest_and_rejects_invalid() {
        let cfg = hosted_assets(DEFAULT_ASSET_BASE_URL, "version = 1\nassets = []").unwrap();
        assert_eq!(cfg.base_url(), DEFAULT_ASSET_BASE_URL);
        assert!(hosted_assets(DEFAULT_ASSET_BASE_URL, "not valid toml = [").is_err());
    }

    #[tokio::test]
    async fn bridge_dispatches_ssr_page_with_runtime_script() {
        let router = module_router!()
            .discover()
            .assets(runtime_assets(DEFAULT_ASSET_BASE_URL))
            .layer(RuntimeLayer::new())
            .build();
        let bridge = TopcoatBridge::new(router);

        let req = axum::http::Request::builder()
            .method("GET")
            .uri("/")
            .body(axum::body::Body::empty())
            .unwrap();
        let res = bridge.dispatch_http(req).await;
        assert_eq!(res.status(), http::StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let html = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(html.contains("Hello Topcoat"), "unexpected HTML: {html}");
        assert!(
            html.contains(RUNTIME_SCRIPT_PATH),
            "expected runtime script tag {RUNTIME_SCRIPT_PATH} in HTML: {html}"
        );

        let script_res = runtime_script().await;
        assert_eq!(script_res.status(), http::StatusCode::OK);
        let script_bytes = script_res.into_body().collect().await.unwrap().to_bytes();
        assert!(script_bytes.len() > 10_000, "runtime JS unexpectedly small");
        let script_str = String::from_utf8(script_bytes.to_vec()).unwrap();
        assert!(script_str.contains("X-XSRF-TOKEN"));
        assert!(RUNTIME_SCRIPT_FILE.contains(&RUNTIME_SCRIPT_SHA256[..8]));
        assert_eq!(
            RUNTIME_SCRIPT_PATH,
            format!("{DEFAULT_ASSET_BASE_URL}/{RUNTIME_SCRIPT_FILE}")
        );
    }

    #[tokio::test]
    async fn hosted_assets_with_runtime_preserves_custom_assets_and_injects_runtime() {
        let runtime_id = topcoat::runtime::SCRIPT.id().as_u64();
        let manifest_toml = format!(
            r#"
version = 1

[[assets]]
id = 42
file = "app-a1b2c3d4.css"
hash = "0000000000000000000000000000000000000000000000000000000000000000"
content_type = "text/css; charset=utf-8"

[[assets]]
id = {runtime_id}
file = "stale-topcoat-1.js"
hash = "1111111111111111111111111111111111111111111111111111111111111111"
content_type = "text/javascript; charset=utf-8"

[[assets]]
id = {runtime_id}
file = "stale-topcoat-2.js"
hash = "2222222222222222222222222222222222222222222222222222222222222222"
content_type = "text/javascript; charset=utf-8"
"#
        );
        let cfg = hosted_assets_with_runtime(DEFAULT_ASSET_BASE_URL, &manifest_toml).unwrap();
        assert_eq!(cfg.base_url(), DEFAULT_ASSET_BASE_URL);

        // Verify the runtime script resolves to our content-hashed CSRF-shimmed URL,
        // NOT either stale runtime entry, and invalid manifests are rejected.
        let router = module_router!()
            .discover()
            .assets(cfg)
            .layer(RuntimeLayer::new())
            .build();
        let bridge = TopcoatBridge::new(router);
        let req = axum::http::Request::builder()
            .uri("/")
            .body(axum::body::Body::empty())
            .unwrap();
        let res = bridge.dispatch_http(req).await;
        assert_eq!(res.status(), http::StatusCode::OK);
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let html = String::from_utf8(body.to_vec()).unwrap();
        assert!(
            html.contains(RUNTIME_SCRIPT_PATH),
            "expected {RUNTIME_SCRIPT_PATH} in HTML: {html}"
        );
        assert!(
            !html.contains("stale-topcoat-1.js") && !html.contains("stale-topcoat-2.js"),
            "stale runtime entries should have been replaced: {html}"
        );
        assert!(hosted_assets_with_runtime(DEFAULT_ASSET_BASE_URL, "bad = [").is_err());
    }

    #[tokio::test]
    async fn routes_preserves_laravel_home_assets_and_api_while_forwarding_runtime_posts() {
        install_once(|| {
            module_router!()
                .discover()
                .assets(runtime_assets(DEFAULT_ASSET_BASE_URL))
                .layer(RuntimeLayer::new())
                .build()
        });

        let base_dir =
            std::env::temp_dir().join(format!("laravel-wasi-topcoat-test-{}", std::process::id()));
        let public_dir = base_dir.join("public");
        std::fs::create_dir_all(&public_dir).unwrap();
        std::fs::write(public_dir.join("app.css"), "body { color: red; }").unwrap();

        let app = laravel::Application::configure()
            .with_config({
                let base_dir = base_dir.clone();
                move |config, _| {
                    config.app.base_path = base_dir.clone();
                    config.app.key =
                        Some("base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into());
                }
            })
            .with_routing(|routing, _| {
                routing
                    .api(|route| {
                        route.get("/ping", || async { "pong" });
                    })
                    .web(|route| {
                        route.post("/custom", || async { "custom-ok" });
                        routes(route);
                    });
            })
            .create();
        let router = app.into_router();

        // Discover the generated shard path and identity from GET / (served via fallback).
        let get_res = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri("/")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(get_res.status(), StatusCode::OK);
        let html = String::from_utf8(
            get_res
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        let shard_start = html
            .find("::topcoat::shard::start(")
            .expect("shard marker in rendered HTML");
        let mut marker_parts = html[shard_start..].split('"');
        let shard_path = marker_parts.nth(1).expect("shard path").to_owned();
        let shard_identity = marker_parts.nth(1).expect("shard identity").to_owned();
        assert!(shard_path.starts_with("/_topcoat/runtime/shards/"));

        // Runtime script GET hits the dedicated handler.
        let script_res = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri(RUNTIME_SCRIPT_PATH)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(script_res.status(), StatusCode::OK);

        // Public static file is served by Laravel's file server (not intercepted by Topcoat).
        let asset_res = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri("/app.css")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(asset_res.status(), StatusCode::OK);
        let asset_body = asset_res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&asset_body[..], b"body { color: red; }");

        // Missing API endpoint still returns Laravel's JSON 404 (not Topcoat's plain-text 404).
        let api_missing = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri("/api/missing")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(api_missing.status(), StatusCode::NOT_FOUND);
        let content_type = api_missing
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            content_type.contains("application/json"),
            "expected JSON 404 for /api/missing, got content-type={content_type:?}"
        );

        // Shard POST reaches Topcoat and re-renders the shard with the new argument.
        let shard_res = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(&shard_path)
                    .header("content-type", "application/json")
                    .header("accept", "text/html")
                    .header("sec-fetch-site", "same-origin")
                    .header(topcoat::router::request::IDENTITY_HEADER, &shard_identity)
                    .body(axum::body::Body::from(
                        r#"{"args":["updated"],"signals":{}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let shard_status = shard_res.status();
        let shard_body = String::from_utf8(
            shard_res
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        assert_eq!(shard_status, StatusCode::OK, "body={shard_body}");
        assert!(shard_body.contains("<span>updated</span>"), "{shard_body}");

        // Page rerun POST through RERUN_ROUTE_PATH rewrites URI and re-renders the page.
        let rerun_res = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(RERUN_ROUTE_PATH)
                    .header("content-type", "application/json")
                    .header("sec-fetch-site", "same-origin")
                    .header("x-topcoat-runtime", "true")
                    .header(RERUN_URL_HEADER, "/")
                    .body(axum::body::Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rerun_res.status(), StatusCode::OK);

        // Rerun rejects missing or non-relative target URLs with 400 Bad Request.
        for bad_target in [None, Some("//evil.example/"), Some("https://evil.example/")] {
            let mut req = axum::http::Request::builder()
                .method("POST")
                .uri(RERUN_ROUTE_PATH)
                .header("content-type", "application/json")
                .header("sec-fetch-site", "same-origin")
                .header("x-topcoat-runtime", "true");
            if let Some(target) = bad_target {
                req = req.header(RERUN_URL_HEADER, target);
            }
            let bad_res = router
                .clone()
                .oneshot(req.body(axum::body::Body::from("{}")).unwrap())
                .await
                .unwrap();
            assert_eq!(bad_res.status(), StatusCode::BAD_REQUEST);
        }

        // Explicit static POST route still works.
        let custom_res = router
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/custom")
                    .header("sec-fetch-site", "same-origin")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(custom_res.status(), StatusCode::OK);
        let custom_body = custom_res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&custom_body[..], b"custom-ok");

        // Mounting Topcoat alongside an existing Laravel `GET /` starts cleanly and keeps
        // Laravel's home handler ahead of Topcoat's fallback.
        let coexisting = laravel::Application::configure()
            .with_config(|config, _| {
                config.app.key = Some("base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into());
            })
            .with_routing(|routing, _| {
                routing.web(|route| {
                    route.get("/", || async { "laravel-home" });
                });
                routing.web(routes);
            })
            .create()
            .into_router();
        let home_res = coexisting
            .oneshot(
                axum::http::Request::builder()
                    .method("GET")
                    .uri("/")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(home_res.status(), StatusCode::OK);
        let home_body = home_res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&home_body[..], b"laravel-home");

        let _ = std::fs::remove_dir_all(&base_dir);
    }
}
