use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::http::middleware::CacheHeaders;
use laravel::http::{Streamed, header};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::time::ToSpan;

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                let cached = || CacheHeaders::new().public().max_age(Duration::from_secs(300)).etag();
                route.get("/pricing", || async { "Pro: $19" }).middleware(cached());
                route.post("/pricing", || async { "posted" }).middleware(cached());
                route
                    .get("/missing", || async { Err::<(), _>(laravel::abort(404)) })
                    .middleware(cached());
                route
                    .get("/own", || async { ([(header::CACHE_CONTROL, "no-store")], "mine") })
                    .middleware(cached());
                route.get("/revised", || async { "revised" }).middleware(
                    CacheHeaders::new()
                        .public()
                        .max_age(1.minute())
                        .private()
                        .max_age(5.minutes())
                        .s_maxage(1.hour()),
                );
                route
                    .get("/stream", || async { Streamed::new(laravel::stream::iter(["a", "b"])) })
                    .middleware(cached());
                route
                    .get("/partial", || async {
                        (
                            laravel::http::StatusCode::PARTIAL_CONTENT,
                            [(header::CONTENT_RANGE, "bytes 0-2/6")],
                            "abc",
                        )
                    })
                    .middleware(cached());
            });
        })
        .create()
}

#[tokio::test]
async fn responses_get_cache_control_and_an_etag() {
    let response = app().get("/api/pricing").await;

    response
        .assert_ok()
        .assert_header("cache-control", "public, max-age=300")
        .assert_see("Pro: $19");
    let etag = response.header("etag").expect("an ETag");
    assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");
}

#[tokio::test]
async fn the_last_visibility_and_age_win() {
    app()
        .get("/api/revised")
        .await
        .assert_header("cache-control", "private, max-age=300, s-maxage=3600");
}

#[tokio::test]
async fn a_client_with_the_contents_gets_not_modified() {
    let app = app();
    let etag = app.get("/api/pricing").await.header("etag").unwrap().to_owned();

    let again = app.get("/api/pricing").header("if-none-match", &etag).await;
    again.assert_status(304).assert_header("etag", &etag);
    assert!(again.text().is_empty());

    let weak = app
        .get("/api/pricing")
        .header("if-none-match", format!("W/{etag}, \"other\""))
        .await;
    weak.assert_status(304);

    app.get("/api/pricing")
        .header("if-none-match", "\"stale\"")
        .await
        .assert_ok()
        .assert_see("Pro: $19");
}

#[tokio::test]
async fn head_requests_use_the_same_etag_as_get() {
    let app = app();
    let etag = app.get("/api/pricing").await.header("etag").unwrap().to_owned();

    app.request(laravel::http::Method::HEAD, "/api/pricing")
        .await
        .assert_ok()
        .assert_header("etag", &etag);
}

#[tokio::test]
async fn only_successful_reads_are_cached() {
    let app = app();

    app.post("/api/pricing")
        .await
        .assert_ok()
        .assert_header_missing("cache-control");
    app.get("/api/missing")
        .await
        .assert_not_found()
        .assert_header_missing("cache-control")
        .assert_header_missing("etag");
}

#[tokio::test]
async fn the_handlers_own_cache_control_wins() {
    app().get("/api/own").await.assert_header("cache-control", "no-store");
}

#[tokio::test]
async fn streams_get_no_etag() {
    app()
        .get("/api/stream")
        .await
        .assert_ok()
        .assert_header("cache-control", "public, max-age=300")
        .assert_header_missing("etag")
        .assert_see("ab");
}

#[tokio::test]
async fn ranges_arent_hashed_as_if_they_were_the_whole_response() {
    app()
        .get("/api/partial")
        .header("if-none-match", "*")
        .await
        .assert_status(206)
        .assert_header_missing("etag")
        .assert_see("abc");
}

#[cfg(feature = "inertia")]
mod inertia_pages {
    use laravel::Application;
    use laravel::crypt::{Cipher, Encrypter};
    use laravel::http::Request;
    use laravel::inertia::{self, Inertia, props};

    use super::*;

    struct HandleInertiaRequests;

    impl inertia::Middleware for HandleInertiaRequests {}

    fn app() -> Application {
        Application::configure()
            .replace_env(Env::default())
            .with_config(|config, _| {
                config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            })
            .with_routing(|routing, _| {
                routing.web(|route: &mut Router| {
                    route
                        .get("/plans", |inertia: Inertia, request: Request| async move {
                            #[laravel::query]
                            struct Plan {
                                plan: Option<String>,
                            }
                            let plan = request.query::<Plan>().await.ok().and_then(|query| query.plan);
                            inertia.render("Plans", props! { "plan" => plan })
                        })
                        .middleware(CacheHeaders::new().private().etag());
                });
            })
            .with_middleware(|middleware, _| {
                middleware.web(|web| {
                    web.append(inertia::middleware(HandleInertiaRequests));
                });
            })
            .create()
    }

    #[tokio::test]
    async fn pages_are_tagged_once_theyre_rendered() {
        let app = app();
        let etag = app
            .get("/plans?plan=pro")
            .header("x-inertia", "true")
            .await
            .assert_header("cache-control", "private")
            .header("etag")
            .expect("an ETag")
            .to_owned();

        app.get("/plans?plan=pro")
            .header("x-inertia", "true")
            .header("if-none-match", &etag)
            .await
            .assert_status(304);
        app.get("/plans?plan=team")
            .header("x-inertia", "true")
            .header("if-none-match", &etag)
            .await
            .assert_ok()
            .assert_inertia()
            .equals("plan", "team");
    }
}
