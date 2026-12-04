use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::http::{Json, Query, Redirect, Request, Response, StatusCode};
use laravel::prelude::*;
use laravel::routing::{Params, Router};
use serde::Serialize;

#[laravel::query]
#[derive(Serialize)]
struct QueryInput {
    a: String,
    b: i64,
}

#[laravel::input]
#[validate(anyone)]
struct EchoInput {
    #[validate(required)]
    message: String,
}

#[laravel::input]
#[validate(anyone)]
struct ValidateInput {
    #[validate(required, min_length(2))]
    name: String,
    #[validate(required, email)]
    email: String,
}

#[laravel::query]
struct SessionValue {
    value: String,
}

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_views(|views, _| {
            views.embed(laravel::embed!("resources/views"));
        })
        .with_routing(|routing, _| {
            routing.web(web_routes).api(api_routes).health("/up");
        })
}

fn web_routes(route: &mut Router) {
    route.get("/", || async { "laravel-wasi conformance" });

    route.get("/json", || async {
        Json(serde_json::json!({
            "status": "ok",
            "framework": laravel::VERSION,
        }))
    });

    route.get(
        "/params/{name}",
        |Params(name): Params<String>| async move {
            Json(serde_json::json!({
                "greeting": format!("hello, {name}"),
            }))
        },
    );

    route.get(
        "/query",
        |Query(q): Query<QueryInput>| async move { Json(q) },
    );

    route.get("/headers", |request: Request| async move {
        let value = request
            .header("x-conformance-id")
            .unwrap_or("missing")
            .to_string();
        Response::new(Json(serde_json::json!({ "echo": value })))
            .with_header("x-conformance-echo", &value)
    });

    route.get("/status/418", || async {
        Response::new("short and stout").with_status(StatusCode::IM_A_TEAPOT)
    });

    route.get(
        "/session/set",
        |Query(q): Query<SessionValue>, session: Session| async move {
            session.put("conformance", &q.value);
            Json(serde_json::json!({ "stored": q.value }))
        },
    );

    route.get("/session/get", |session: Session| async move {
        let value: Option<String> = session.get("conformance");
        Json(serde_json::json!({ "value": value }))
    });

    route.get("/view", || async {
        view("conformance", data! { "title" => "Laravel WASI" })
    });

    route.get("/cache/roundtrip", || async {
        let _ = laravel::cache::put("conformance:key", "cached", 60.seconds()).await;
        let got: Option<String> = laravel::cache::get("conformance:key").await.ok().flatten();
        Json(serde_json::json!({
            "hit": got.as_deref() == Some("cached"),
            "value": got,
        }))
    });
}

fn api_routes(route: &mut Router) {
    route.post("/echo", |Valid(input): Valid<EchoInput>| async move {
        (
            StatusCode::CREATED,
            Json(serde_json::json!({ "echo": input.message })),
        )
    });

    route.post(
        "/validate",
        |Valid(input): Valid<ValidateInput>| async move {
            Json(serde_json::json!({
                "valid": true,
                "name": input.name,
                "email": input.email,
            }))
        },
    );

    route.post("/redirect", || async { Redirect::to("/json") });
}
