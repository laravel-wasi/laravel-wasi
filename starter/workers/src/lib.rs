//! Cloudflare Workers entrypoint for `starter/`.

use worker::wasm_bindgen::prelude::wasm_bindgen;

#[wasm_bindgen(
    wasm_bindgen = worker::wasm_bindgen,
    wasm_bindgen_futures = worker::wasm_bindgen_futures,
    js_sys = worker::js_sys
)]
pub async fn fetch(
    request: worker::web_sys::Request,
    env: worker::Env,
    context: worker::worker_sys::Context,
) -> Result<worker::wasm_bindgen::JsValue, worker::wasm_bindgen::JsValue> {
    // Register the D1 binding `"DB"` so `DATABASE_URL = "d1://DB"` resolves through `sqlx-wasi`.
    let _ = laravel_platform::sql_transport::register_d1(&env, "DB");

    std::panic::AssertUnwindSafe(async move {
        Ok(laravel_workers_entry::into_js(
            laravel_workers_entry::handle(
                request,
                env,
                context,
                |variables| {
                    laravel::__workers::router(app::app::configure().with_envs(variables))
                },
                laravel::__workers::connect,
            )
            .await,
        ))
    })
    .await
}
