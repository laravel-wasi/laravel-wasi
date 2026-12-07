//! Unmodified upstream `laravel/rust-framework` v0.2.0 native baseline running the
//! exact same routes, Inertia pages, JSON/form endpoints, and static asset as `../src/lib.rs`.

use laravel::Application;
use laravel::axum::Form;
use laravel::foundation::ApplicationBuilder;
use laravel::http::{IntoResponse, Json, Request, Response, StatusCode};
use laravel::inertia;
use laravel::routing::Router;
use serde::{Deserialize, Serialize};

const INERTIA_VERSION: &str = "bench-v1";
const COUNTER_JS: &str = include_str!("../../public/pkg/counter.js");
const APP_JS: &str = include_str!("../../public/build/assets/app.js");

struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {
    fn version(&self) -> Option<String> {
        Some(INERTIA_VERSION.to_owned())
    }

    async fn share(&self, _: &Request) -> laravel::Result<inertia::Props> {
        Ok(inertia::props! {
            name => "Welcome to Laravel X WASI!",
        })
    }
}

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

async fn counter_page() -> Response {
    inertia::render(
        "Counter",
        inertia::props! {
            title => "Counter",
            subtitle => "Server-rendered by Laravel Rust + Inertia.",
            initial_count => 0_u32,
            notes => [
                "App, routing, layout, and Inertia page payload render on the server.",
                "Counter interactivity runs through /api/get_count and /api/increment_count.",
                "Every runtime in the comparison serves the same app and assets.",
            ],
        },
    )
    .into_response()
}

async fn about_page() -> Response {
    inertia::render(
        "About",
        inertia::props! {
            title => "About",
            description => "No counter state on this page; navigated via Inertia XHR or full SSR.",
        },
    )
    .into_response()
}

async fn get_count() -> Json<u32> {
    Json(0)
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

async fn static_counter_js() -> Response {
    Response::new((
        StatusCode::OK,
        [
            ("content-type", "text/javascript; charset=utf-8"),
            ("cache-control", "public, max-age=31536000, immutable"),
        ],
        COUNTER_JS,
    ))
}

async fn static_app_js() -> Response {
    Response::new((
        StatusCode::OK,
        [
            ("content-type", "text/javascript; charset=utf-8"),
            ("cache-control", "public, max-age=31536000, immutable"),
        ],
        APP_JS,
    ))
}

fn web_routes(router: &mut Router) {
    router.get("/", counter_page);
    router.get("/about", about_page);
    router.get("/pkg/counter.js", static_counter_js);
    router.get("/build/assets/app.js", static_app_js);
}

fn api_routes(router: &mut Router) {
    router.post("/get_count", get_count);
    router.post("/increment_count", increment_count);
    router.get("/hello", hello);
}

fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(HandleInertiaRequests));
            });
        })
        .with_routing(|routing, _| {
            routing.web(web_routes).api(api_routes).health("/up");
        })
}

fn main() -> std::process::ExitCode {
    configure().run()
}
