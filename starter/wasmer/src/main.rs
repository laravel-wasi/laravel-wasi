//! Wasmer / Wasmer Edge WCGI (`wasm32-wasip1`) entrypoint for `starter/`.

use std::process::ExitCode;

#[cfg(all(target_arch = "wasm32", target_os = "wasi", target_env = "p1"))]
mod embedded_assets {
    include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));
}

#[cfg(all(target_arch = "wasm32", target_os = "wasi", target_env = "p1"))]
async fn serve_build_asset(
    axum::extract::Path(path): axum::extract::Path<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    use http::{HeaderMap, HeaderValue, StatusCode, header};

    let clean = path.trim_start_matches('/');
    match embedded_assets::lookup(clean) {
        Some((content_type, bytes)) => {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            );
            (StatusCode::OK, headers, bytes).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "wasi", target_env = "p1"))]
fn is_ephemeral_memory_db() -> bool {
    match std::env::var("DATABASE_URL") {
        Ok(url) => {
            let trimmed = url.trim();
            trimmed.is_empty()
                || trimmed == "wasi-sqlite::memory:"
                || trimmed == "sqlite::memory:"
                || trimmed == "d1::memory:"
        }
        Err(_) => true,
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "wasi", target_env = "p1"))]
async fn boot_wcgi_router() -> Result<axum::Router, String> {
    let application = app::app::configure()
        .try_create()
        .map_err(|error| error.to_string())?;
    application
        .boot()
        .await
        .map_err(|error| format!("the application failed to boot: {error:#}"))?;

    // For stateless/ephemeral in-memory WCGI demos, initialize the schema in the same invocation
    // so DB-backed routes (e.g. GET /posts) work instead of failing on missing tables.
    if is_ephemeral_memory_db() {
        application
            .scope(async || {
                let connection = laravel::db::default_connection()
                    .map_err(|e| format!("failed to open WCGI in-memory database: {e}"))?;
                let migrations = app::app::migrations();
                let migrator = laravel_database::db::migrations::Migrator {
                    connection,
                    migrations: &migrations,
                };
                migrator
                    .migrate(|_| {})
                    .await
                    .map_err(|e| format!("failed to run WCGI in-memory migrations: {e}"))?;
                Ok::<(), String>(())
            })
            .await?;
    }

    Ok(axum::Router::new()
        .route("/build/{*path}", axum::routing::get(serve_build_asset))
        .merge(application.into_router()))
}

#[cfg(all(target_arch = "wasm32", target_os = "wasi", target_env = "p1"))]
fn main() -> ExitCode {
    laravel_wasi_wcgi::run(boot_wcgi_router, laravel::__wasi::connect)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "wasi", target_env = "p1")))]
fn main() -> ExitCode {
    eprintln!(
        "laravel-wasi-starter-wasmer is a WCGI binary; build it with `--target wasm32-wasip1`."
    );
    ExitCode::FAILURE
}
