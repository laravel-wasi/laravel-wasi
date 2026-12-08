//! WASI Preview 3 (`wasi:http/handler@0.3`) entrypoint for `starter/`.
//!
//! Runs natively on `laravel-wasi-host` (Wasmtime 51+ WASI 0.3) and Spin 4.3+ (`spin-p3`).
//! Embeds Vite's `public/build` assets at `/build/{*path}` so runtimes without a host-side
//! static-file intercept (such as Spin 4.3+ or `wasmtime serve`) still serve the React bundle.

mod embedded_assets {
    include!(concat!(env!("OUT_DIR"), "/embedded_build_assets.rs"));
}

async fn serve_build_asset(
    axum::extract::Path(path): axum::extract::Path<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse;

    let clean = path.trim_start_matches('/');
    match embedded_assets::lookup(clean) {
        Some((mime, bytes)) => (
            http::StatusCode::OK,
            [
                (http::header::CONTENT_TYPE, mime),
                (
                    http::header::CACHE_CONTROL,
                    "public, max-age=31536000, immutable",
                ),
            ],
            bytes,
        )
            .into_response(),
        None => http::StatusCode::NOT_FOUND.into_response(),
    }
}

async fn build_router() -> Result<axum::Router, Box<dyn std::error::Error + Send + Sync>> {
    let router = laravel::__wasi::router(app::app::configure()).await?;
    Ok(router.route("/build/{*path}", axum::routing::get(serve_build_asset)))
}

laravel_wasi_p3::export!(build_router());
