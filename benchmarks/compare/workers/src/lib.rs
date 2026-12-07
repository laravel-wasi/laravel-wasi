//! Cloudflare Workers entrypoint for `benchmarks/compare/`.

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
    std::panic::AssertUnwindSafe(async move {
        Ok(laravel_workers_entry::into_js(
            laravel_workers_entry::handle(
                request,
                env,
                context,
                |variables| {
                    laravel::__workers::router(compare_app::configure().with_envs(variables))
                },
                laravel::__workers::connect,
            )
            .await,
        ))
    })
    .await
}
