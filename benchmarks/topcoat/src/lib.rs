//! Laravel + Topcoat SSR benchmark app mirroring `benchmarks/compare`:
//!
//! - `GET /` — Topcoat SSR HTML page (`Counter` + reactive `#[shard]`)
//! - `GET /about` — Topcoat SSR HTML page (`About`)
//! - `POST /_topcoat/runtime/procedures/...` — Topcoat `#[procedure]` (`current -> current + 1`)
//! - `GET /api/hello` — Laravel JSON endpoint returning `{"message":"Hello, World!"}`

use laravel::Application;
use laravel::axum::Form;
use laravel::foundation::ApplicationBuilder;
use laravel::http::{IntoResponse, Json, Response, StatusCode};
use laravel::routing::Router as LaravelRouter;
use serde::{Deserialize, Serialize};

#[cfg(all(not(target_feature = "atomics"), target_family = "wasm"))]
#[global_allocator]
static ALLOCATOR: talc::wasm::WasmDynamicTalc = talc::wasm::new_wasm_dynamic_allocator();

#[derive(Debug, Deserialize)]
struct IncrementInput {
    current: u32,
    #[serde(default)]
    operation_id: String,
}

#[derive(Debug, Serialize)]
struct HelloMessage {
    message: &'static str,
}

async fn increment_count(Form(input): Form<IncrementInput>) -> Response {
    let _ = &input.operation_id;
    match input.current.checked_add(1) {
        Some(next) => Json(next).into_response(),
        None => (StatusCode::BAD_REQUEST, "counter reached its maximum value").into_response(),
    }
}

async fn hello() -> Json<HelloMessage> {
    Json(HelloMessage {
        message: "Hello, World!",
    })
}

fn api_routes(router: &mut LaravelRouter) {
    router.post("/increment_count", increment_count);
    router.get("/hello", hello);
}

pub mod web {
    use laravel_wasi_topcoat::{DEFAULT_ASSET_BASE_URL, runtime_assets};
    use topcoat::{
        Result,
        asset::RouterBuilderAssetExt as _,
        context::Cx,
        router::{Router, RouterBuilderDiscoverExt as _, Slot, layout, module_router, page},
        runtime::{Event, RuntimeLayer, Signal, procedure, shard, signal},
        view::{View, view},
    };

    pub fn router() -> Router {
        module_router!()
            .discover()
            .assets(runtime_assets(DEFAULT_ASSET_BASE_URL))
            .layer(RuntimeLayer::new())
            .build()
    }

    #[layout]
    async fn root(cx: &Cx, slot: Slot<'_>) -> Result<impl View> {
        let _ = cx;
        Ok(view! {
            <!DOCTYPE html>
            <html lang="en">
                <head>
                    <meta charset="utf-8">
                    <meta name="viewport" content="width=device-width, initial-scale=1">
                    <title>"Welcome to Laravel X WASI!"</title>
                    <script type="module" src=(topcoat::runtime::SCRIPT)></script>
                </head>
                <body>(slot)</body>
            </html>
        })
    }

    #[page]
    async fn counter(cx: &Cx) -> Result<impl View> {
        let count = signal(cx, || 0_u32);
        Ok(view! {
            <main>
                <h1>"Counter"</h1>
                <p>"Server-rendered by Laravel Rust + Topcoat."</p>
                counter_widget(count: count)
                <ul>
                    <li>"App, routing, layout, and Topcoat HTML render on the server."</li>
                    <li>"Counter interactivity runs through Topcoat #[shard] and #[procedure]."</li>
                    <li>"Every runtime in the comparison serves the same app."</li>
                </ul>
            </main>
        })
    }

    #[shard]
    async fn counter_widget(cx: &Cx, count: Signal<u32>) -> Result<impl View> {
        let _ = cx;
        let current = count.get();
        Ok(view! {
            <section>
                <span data-count=(current)>"Count: " (current)</span>
                <button @click=$(async |_e: Event| {
                    let next = increment_count(count.get()).await;
                    count.set(next);
                })>"Increment"</button>
            </section>
        })
    }

    #[procedure]
    async fn increment_count(cx: &Cx, current: u32) -> Result<u32> {
        let _ = cx;
        Ok(current.saturating_add(1))
    }

    pub mod about {
        use topcoat::{
            Result,
            context::Cx,
            router::page,
            view::{View, view},
        };

        #[page]
        async fn about(cx: &Cx) -> Result<impl View> {
            let _ = cx;
            Ok(view! {
                <main>
                    <h1>"About"</h1>
                    <p>"No counter state on this page; rendered via Topcoat SSR."</p>
                </main>
            })
        }
    }
}

pub fn configure() -> ApplicationBuilder {
    laravel_wasi_topcoat::install_once(web::router);

    Application::configure().with_routing(|routing, _| {
        routing
            .health("/up")
            .api(api_routes)
            .web(|route| {
                route.get(
                    laravel_wasi_topcoat::RUNTIME_SCRIPT_PATH,
                    laravel_wasi_topcoat::runtime_script,
                );
                route.fallback(laravel_wasi_topcoat::fallback);
            });
    })
}
