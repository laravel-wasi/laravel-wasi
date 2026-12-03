#![cfg(all(feature = "inertia", feature = "minijinja"))]

use std::path::Path;

use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::inertia::{self, Inertia, RootPage, props};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::view::Html;

use crate::support;

use support::TempDir;

struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {}

struct MissingRootView;

const MISSING_ROOT_VIEW_LINE: u32 = line!() + 3;
impl inertia::Middleware for MissingRootView {
    fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
        page.view("missing-root").render()
    }
}

struct PlainRootView;

impl inertia::Middleware for PlainRootView {
    fn root_view(&self, page: &RootPage<'_>) -> laravel::Result<Html> {
        Ok(Html::raw(format!(
            "<html><head>{}</head><body data-component=\"{}\">{}</body></html>",
            page.head(),
            page.page().component,
            page.body()
        )))
    }
}

fn root(name: &str, root_view: &str) -> TempDir {
    TempDir::with_files(
        &format!("root-views-{name}"),
        &[("resources/views/app.html", root_view)],
    )
}

fn app(root: &Path, debug: bool, middleware: impl inertia::Middleware) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("APP_DEBUG", if debug { "true" } else { "false" }),
        ]))
        .with_config(|config, _| {
            config.app.name = "Tom & Jerry".to_owned();
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/", |inertia: Inertia| async move {
                    inertia
                        .render("Home", props! { "greeting" => "<b>Hello</b>" })
                        .with_view_data("theme", "dark")
                });
                route.get("/headed", |inertia: Inertia| async move {
                    inertia.render("Home", props! {}).with_header("x-page", "home")
                });
                route.get(
                    "/plain",
                    |inertia: Inertia| async move { inertia.render("Home", props! {}) },
                );
            });
        })
        .with_middleware(move |middleware_config, _| {
            middleware_config.web(|web| {
                web.append(inertia::middleware(middleware));
            });
        })
        .create()
}

#[tokio::test]
async fn the_root_view_is_the_app_view_by_default() {
    let root = root(
        "default",
        r#"<html data-theme="{{ theme }}"><head>{{ inertia_head }}</head><body data-component="{{ page.component }}">{{ inertia }}</body></html>"#,
    );

    let html = app(&root, false, HandleInertiaRequests)
        .get("/")
        .await
        .assert_ok()
        .text();

    assert!(
        html.starts_with(r#"<html data-theme="dark"><head><title data-inertia="title">Tom &amp; Jerry</title></head>"#),
        "{html}"
    );
    assert!(html.contains(r#"<body data-component="Home">"#), "{html}");
    assert!(html.contains(r#"<div id="app""#), "{html}");
    assert!(html.contains("Hello"), "{html}");
}

#[tokio::test]
async fn applications_render_the_root_view_however_they_like() {
    let root = root("plain", "unused");

    let html = app(&root, false, PlainRootView).get("/plain").await.assert_ok().text();

    assert!(
        html.starts_with(r#"<html><head><title data-inertia="title">Tom &amp; Jerry</title></head>"#),
        "{html}"
    );
    assert!(html.contains(r#"<body data-component="Home"><script"#), "{html}");
}

#[tokio::test]
async fn a_root_view_that_fails_is_an_error_like_any_view() {
    let root = root("failing", "<html>\n{{ missing.title }}\n</html>");

    let response = app(&root, true, HandleInertiaRequests).get("/").await;

    response
        .assert_internal_server_error()
        .assert_see_html("Template</h2>")
        .assert_see_html(r#"aria-current="true"><span class="line-number">2</span>{{ missing.title }}"#);
    assert!(
        response
            .error()
            .is_some_and(|error| error.is::<laravel::view::TemplateError>())
    );
}

#[tokio::test]
async fn missing_root_views_point_to_the_application_call() {
    let root = root("missing-root", "unused");
    let app = app(&root, true, MissingRootView);

    app.get("/")
        .await
        .assert_internal_server_error()
        .assert_see("missing-root")
        .assert_see(&format!("tests/root_views.rs:{MISSING_ROOT_VIEW_LINE}"));

    let json = app.get("/").header("accept", "application/json").await.json();
    assert_eq!(json["file"], "tests/root_views.rs");
    assert_eq!(json["line"], MISSING_ROOT_VIEW_LINE);
}

#[tokio::test]
async fn inertia_visits_dont_render_the_root_view() {
    let root = root("visits", "<html>{{ broken(</html>");

    app(&root, false, HandleInertiaRequests)
        .get("/")
        .header("x-inertia", "true")
        .await
        .assert_ok()
        .assert_inertia()
        .component("Home");
}

#[tokio::test]
async fn whole_pages_keep_the_pages_headers() {
    let root = root("headers", "");

    app(&root, false, PlainRootView)
        .get("/headed")
        .await
        .assert_ok()
        .assert_see_html(r#"data-component="Home""#)
        .assert_header("x-page", "home");
}
