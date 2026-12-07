//! Cloudflare Workers entrypoint for `benchmarks/compare/`.

use worker::wasm_bindgen::prelude::wasm_bindgen;

#[wasm_bindgen(
    wasm_bindgen = worker::wasm_bindgen,
    wasm_bindgen_futures = worker::wasm_bindgen_futures,
    js_sys = worker::js_sys
)]
pub fn fetch(
    request: worker::web_sys::Request,
    env: worker::Env,
    context: worker::worker_sys::Context,
) -> worker::wasm_bindgen::JsValue {
    laravel_workers_entry::handle_js(
        request,
        env,
        context,
        |variables| laravel::__workers::router(compare_app::configure().with_envs(variables)),
        laravel::__workers::connect,
    )
}
