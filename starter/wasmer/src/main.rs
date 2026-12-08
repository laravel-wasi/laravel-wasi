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
    let Some(raw) = laravel::config::Env::from_process().get::<String>("DATABASE_URL") else {
        return false;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if matches!(
        trimmed,
        ":memory:" | "wasi-sqlite::memory:" | "sqlite::memory:" | "d1::memory:"
    ) {
        return true;
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return false;
    };
    if !matches!(scheme, "wasi-sqlite" | "sqlite" | "d1") {
        return false;
    }
    let authority_and_path = rest.split(['?', '#']).next().unwrap_or("");
    let normalized = authority_and_path.trim_matches('/');
    matches!(normalized, "memory" | ":memory:")
}

#[cfg(all(target_arch = "wasm32", target_os = "wasi", target_env = "p1"))]
struct WcgiMemoryMigrateProvider;

#[cfg(all(target_arch = "wasm32", target_os = "wasi", target_env = "p1"))]
impl laravel::foundation::ServiceProvider for WcgiMemoryMigrateProvider {
    async fn boot(&self, _app: &laravel::container::Container) -> laravel::Result<()> {
        if !is_ephemeral_memory_db() {
            return Ok(());
        }
        let Ok(connection) = laravel::db::default_connection() else {
            return Ok(());
        };
        let migrations = app::app::migrations();
        let migrator = laravel_database::db::migrations::Migrator {
            connection,
            migrations: &migrations,
        };
        migrator.migrate(|_| {}).await?;
        Ok(())
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "wasi", target_env = "p1"))]
fn sanitize_wcgi_log_channel(raw: &str) -> String {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mapped = if trimmed.eq_ignore_ascii_case("stdout") {
            "stderr"
        } else {
            trimmed
        };
        if !out
            .iter()
            .any(|existing: &&str| existing.eq_ignore_ascii_case(mapped))
        {
            out.push(mapped);
        }
    }
    if out.is_empty() {
        "stderr".to_owned()
    } else {
        out.join(",")
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "wasi", target_env = "p1"))]
async fn boot_wcgi_router() -> Result<axum::Router, String> {
    let mut overrides: Vec<(&'static str, String)> = Vec::new();

    // WCGI reserves stdout strictly for CGI response headers + body; redirect any configured
    // `stdout` log channel to `stderr` (deduplicating if `stderr` is already listed), reading
    // through `Env::from_process()` so surrounding quotes are normalized identically to Laravel.
    if let Some(raw) = laravel::config::Env::from_process().get::<String>("LOG_CHANNEL")
        && raw
            .split(',')
            .any(|part| part.trim().eq_ignore_ascii_case("stdout"))
    {
        overrides.push(("LOG_CHANNEL", sanitize_wcgi_log_channel(&raw)));
    }

    // Ephemeral in-memory WCGI invocations cannot persist replay-protection nonces across
    // requests (CWE-294), so disable the signed management bridge whenever the database is
    // in-memory. Deployments backed by a durable database keep the bridge enabled.
    if is_ephemeral_memory_db() {
        overrides.push(("LARAVEL_WASI_CONSOLE", "false".to_owned()));
        overrides.push(("LARAVEL_WASI_QUEUE_WORK", "false".to_owned()));
        overrides.push(("LARAVEL_WASI_SCHEDULE_RUN", "false".to_owned()));
    }

    let builder = app::app::configure()
        .with_envs(overrides)
        .with_providers(|providers| {
            providers.add(WcgiMemoryMigrateProvider);
        });
    let router = laravel::__wasi::router(builder).await?;

    Ok(axum::Router::new()
        .route("/build/{*path}", axum::routing::get(serve_build_asset))
        .merge(router))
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
