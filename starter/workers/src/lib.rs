//! The application as a Cloudflare Worker.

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
    // The D1 database that `wrangler.toml` binds as `DB`, if it does, and the one that
    // `DATABASE_URL = "d1://<binding>"` names, if that's another.
    let _ = laravel_platform::sql_transport::register_d1(&env, "DB");
    if let Ok(url) = env.var("DATABASE_URL").map(|url| url.to_string())
        && let Some(binding) = url
            .strip_prefix("d1://")
            .and_then(|binding| binding.split(['/', '?', '#']).next())
        && binding != "DB"
        && let Err(error) = laravel_platform::sql_transport::register_d1(&env, binding)
    {
        worker::console_error!("couldn't open the D1 database `{binding}`: {error}");
    }

    std::panic::AssertUnwindSafe(async move {
        Ok(laravel_workers_entry::into_js(
            laravel_workers_entry::handle(
                request,
                env,
                context,
                |variables| laravel::__workers::router(app::app::configure().with_envs(variables)),
                laravel::__workers::connect,
            )
            .await,
        ))
    })
    .await
}
