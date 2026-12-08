//! WASI Preview 3 (`wasi:http/handler@0.3`) entrypoint for `starter/`.
//!
//! Runs natively on `laravel-wasi-host` (Wasmtime 51+ WASI 0.3) and Spin 4.3+ (`spin-p3`).
//! Embeds Vite's `public/build` assets at `/build/{*path}` so runtimes without a host-side
//! static-file intercept (such as Spin 4.3+ or `wasmtime serve`) still serve the React bundle.

#[cfg(all(not(target_feature = "atomics"), target_family = "wasm"))]
#[global_allocator]
static ALLOCATOR: talc::wasm::WasmDynamicTalc = talc::wasm::new_wasm_dynamic_allocator();

mod embedded_assets {
    include!(concat!(env!("OUT_DIR"), "/embedded_build_assets.rs"));
}

/// Returns `true` when the filename carries a Vite 8-character content hash right before its
/// extension (e.g. `assets/app-DOHyyXOH.js`). Unversioned files like `manifest.json` return
/// `false` so browsers revalidate them after deployments.
fn is_fingerprinted(path: &str) -> bool {
    let filename = path.rsplit('/').next().unwrap_or(path);
    let Some((stem, _ext)) = filename.rsplit_once('.') else {
        return false;
    };
    let Some((_, hash)) = stem.rsplit_once('-') else {
        return false;
    };
    hash.len() == 8
        && hash
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

async fn serve_build_asset(
    axum::extract::Path(path): axum::extract::Path<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse;

    let clean = path.trim_start_matches('/');
    match embedded_assets::lookup(clean) {
        Some((mime, bytes)) => {
            let cache_control = if is_fingerprinted(clean) {
                "public, max-age=31536000, immutable"
            } else {
                "public, no-cache"
            };
            (
                http::StatusCode::OK,
                [
                    (http::header::CONTENT_TYPE, mime),
                    (http::header::CACHE_CONTROL, cache_control),
                ],
                bytes,
            )
                .into_response()
        }
        None => http::StatusCode::NOT_FOUND.into_response(),
    }
}

async fn build_router() -> Result<axum::Router, Box<dyn std::error::Error + Send + Sync>> {
    let router = laravel::__wasi::router(app::app::configure()).await?;
    Ok(router.route("/build/{*path}", axum::routing::get(serve_build_asset)))
}

laravel_wasi_p3::export!(build_router());
