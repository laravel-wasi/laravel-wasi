use laravel::Application;
use laravel::config::Env;
use laravel::cookie::{Cookie, SameSite};
use laravel::http::{IntoResponse, Json, Redirect, Request, Response, header};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::time::ToSpan;
use serde_json::json;

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.url = "https://example.com".into();
            config.session.path = "/api".into();
            config.session.domain = Some("example.com".into());
            config.session.same_site = SameSite::Strict;
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/defaults", || async {
                    Response::new("saved").with_cookie(("theme", "dark"))
                });
                route.get("/attributes", || async {
                    Response::new("saved")
                        .with_cookie(
                            Cookie::new("theme", "dark")
                                .path("/")
                                .domain("other.com")
                                .secure(false)
                                .http_only(false)
                                .same_site(SameSite::None),
                        )
                        .with_cookie(Cookie::new("remember", "1").max_age(30.days()))
                        .with_cookie(Cookie::new("forever", "1").forever())
                        .with_cookie(
                            Cookie::new("promo", "1")
                                .expires("2030-01-01T00:00:00Z".parse::<laravel::time::Timestamp>().unwrap()),
                        )
                });
                route.get("/replace", || async {
                    Response::new(([(header::SET_COOKIE, "other=kept; Path=/")], "saved"))
                        .with_cookie(("theme", "light"))
                        .with_cookie(Cookie::new("theme", "admin").path("/admin"))
                        .with_cookie(Cookie::new("theme", "other-domain").domain("other.com"))
                        .with_cookie(("theme", "dark"))
                });
                route.get("/delete", || async {
                    let name = String::from("theme");

                    Response::new("deleted")
                        .with_cookie(("theme", "dark"))
                        .without_cookie(&name)
                        .without_cookie(Cookie::new("tour", "ignored").path("/admin").domain("other.com"))
                });
                route.get("/read", |request: Request| async move {
                    let response = Response::new("saved")
                        .with_cookie(("theme", "dark"))
                        .without_cookie("tour");
                    assert_eq!(request.cookie("theme").as_deref(), Some("light"));
                    assert_eq!(request.cookie("tour").as_deref(), Some("seen"));
                    response
                });
                route.get("/redirect", || async {
                    Redirect::to("/").with_cookie(("theme", "dark")).without_cookie("tour")
                });
                route.get("/json", || async {
                    Json(json!({"saved": true}))
                        .with_cookie(("theme", "dark"))
                        .without_cookie("tour")
                });
                route.get("/error", || async {
                    Response::new("invalid").with_status(422).with_cookie(("theme", "dark"))
                });
                route.get("/invalid", || async {
                    Redirect::to("/").with_cookie(Cookie::new("theme", "dark").path("/\n"))
                });
            });
        })
        .create()
}

#[tokio::test]
async fn cookies_use_application_defaults_and_explicit_attributes() {
    let app = app();
    let defaults = app.get("/api/defaults").await;
    defaults.assert_ok();
    let value = defaults.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap();
    assert_eq!(
        value,
        "theme=dark; HttpOnly; SameSite=Strict; Secure; Path=/api; Domain=example.com"
    );

    let response = app.get("/api/attributes").await;
    response.assert_ok();
    let headers: Vec<_> = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap())
        .collect();
    assert_eq!(headers[0], "theme=dark; SameSite=None; Path=/; Domain=other.com");
    assert!(headers[1].contains("Max-Age=2592000"));
    assert!(headers[2].contains("Max-Age=34560000"));
    assert!(headers[3].contains("Expires=Tue, 01 Jan 2030 00:00:00 GMT"));
}

#[tokio::test]
async fn replacing_a_cookie_preserves_other_names_paths_and_domains() {
    let response = app().get("/api/replace").await;
    response.assert_ok();
    let values: Vec<_> = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap())
        .collect();
    assert_eq!(values.len(), 4);
    assert_eq!(values[0], "other=kept; Path=/");
    assert!(values[1].starts_with("theme=admin;"));
    assert!(values[1].contains("Path=/admin"));
    assert!(values[2].starts_with("theme=other-domain;"));
    assert!(values[2].contains("Domain=other.com"));
    assert!(values[3].starts_with("theme=dark;"));
}

#[tokio::test]
async fn deletion_replaces_a_set_cookie_and_matches_its_scope() {
    let response = app().get("/api/delete").await;
    let values: Vec<_> = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap())
        .collect();
    assert_eq!(values.len(), 2);
    assert!(values[0].starts_with("theme=;"));
    assert!(values[0].contains("Path=/api; Domain=example.com; Max-Age=0; Expires="));
    assert!(values[1].starts_with("tour=;"));
    assert!(values[1].contains("Path=/admin; Domain=other.com; Max-Age=0; Expires="));
}

#[tokio::test]
async fn response_cookies_do_not_change_incoming_request_values() {
    app()
        .get("/api/read")
        .cookie("theme", "light")
        .cookie("tour", "seen")
        .await
        .assert_ok();
}

#[tokio::test]
async fn redirects_json_and_error_responses_carry_their_cookies() {
    let app = app();
    for path in ["/api/redirect", "/api/json", "/api/error"] {
        let response = app.get(path).await;
        assert_eq!(response.cookie("theme").as_deref(), Some("dark"));
    }
    app.get("/api/redirect").await.assert_redirect_to("/");
    app.get("/api/json").await.assert_json(json!({"saved": true}));
    app.get("/api/error").await.assert_unprocessable();
}

#[tokio::test]
async fn invalid_cookie_attributes_fail_the_response() {
    app().get("/api/invalid").await.assert_internal_server_error();
}

#[test]
fn cookies_can_be_attached_without_an_application_context() {
    let response = Response::new("saved").with_cookie(("theme", "dark"));
    assert_eq!(
        response.headers()[header::SET_COOKIE],
        "theme=dark; HttpOnly; SameSite=Lax; Path=/"
    );

    let response = Response::new("saved").with_cookie(Cookie::new("remember", "1").max_age(1.hour()));

    let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(cookie.contains("Max-Age=3600"), "{cookie}");
}
