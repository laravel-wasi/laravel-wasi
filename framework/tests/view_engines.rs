use std::path::{Path, PathBuf};

use laravel::Application;
use laravel::config::Env;
use laravel::container::Registrar;
use laravel::crypt::{Cipher, Encrypter};
use laravel::foundation::ServiceProvider;
use laravel::http::{Middleware, Next, Request, Response};
use laravel::routing::Router;
use laravel::session::Session;
use laravel::testing::MakesHttpRequests;
use laravel::view::{Engine, Html, Template, TemplateError, data, view};

use crate::support;

use support::TempDir;

struct Placeholders;

impl Engine for Placeholders {
    fn render(&self, template: &Template<'_>) -> laravel::Result<Html> {
        if template.block().is_some() {
            return Err(laravel::abort_with(500, "placeholder views have no blocks"));
        }

        let mut text = template.source()?.into_owned();
        let mut fill = |key: &str, value: &serde_json::Value| {
            let value = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
            text = text.replace(&format!("{{{key}}}"), &value);
        };

        for (key, value) in template.data() {
            fill(&key, &value);
        }
        for (key, value) in template.session().map(Session::all).unwrap_or_default() {
            fill(&format!("session.{key}"), &value);
        }
        Ok(Html::raw(text))
    }
}

struct Broken;

impl Engine for Broken {
    fn render(&self, template: &Template<'_>) -> laravel::Result<Html> {
        let error = TemplateError::new("`nmae` is undefined", "/embedded/views/report.broken")
            .line(2)
            .contents(template.source()?);

        Err(error.into())
    }
}

struct BillingServiceProvider {
    views: PathBuf,
}

impl ServiceProvider for BillingServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.views().namespace("billing", &self.views).share("currency", "USD");
    }
}

struct ShareUser;

impl Middleware for ShareUser {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        laravel::view::share("user", "Taylor");
        Ok(next.run(request).await)
    }
}

fn root(name: &str, files: &[(&str, &str)]) -> TempDir {
    TempDir::with_files(&format!("view-engines-{name}"), files)
}

fn app(root: &Path) -> Application {
    let package = root.join("vendor/billing/views");

    Application::configure()
        .replace_env(Env::from_iter([("APP_BASE_PATH", root.to_str().unwrap())]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
        })
        .with_providers(|providers| {
            providers.add(BillingServiceProvider { views: package });
        })
        .with_views(|views, _config| {
            views
                .engine("txt", Placeholders)
                .engine("md", Placeholders)
                .share("app", "Laravel")
                .share("user", "nobody");
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route
                    .get("/greeting", || async { view("greeting", ()) })
                    .middleware(ShareUser);
                route.get("/overridden", || async {
                    view("greeting", data! { user => "Abigail" })
                });
                route.get("/status", |request: Request| async move {
                    request.session()?.flash("status", "Saved");
                    Ok::<_, laravel::Error>(view("status", ()))
                });
            });
            routing.routes(|route: &mut Router| {
                route.get("/sessionless-status", || async { view("status", ()) });
            });
        })
        .create()
}

async fn render(root: &Path, view: laravel::view::View) -> laravel::Result<String> {
    app(root)
        .scope(async move || view.render().map(Html::into_string))
        .await
}

#[tokio::test]
async fn engines_render_the_views_with_their_extension() {
    let root = root("engines", &[("resources/views/notes/today.txt", "Notes for {day}")]);

    let text = render(&root, view("notes.today", data! { day => "Monday" }))
        .await
        .unwrap();

    assert_eq!(text, "Notes for Monday");
}

#[tokio::test]
async fn the_latest_engines_extension_is_tried_first() {
    let root = root(
        "order",
        &[
            ("resources/views/readme.txt", "text"),
            ("resources/views/readme.md", "markdown"),
        ],
    );

    assert_eq!(render(&root, view("readme", ())).await.unwrap(), "markdown");
    assert_eq!(render(&root, view("readme.txt", ())).await.unwrap(), "text");
}

#[tokio::test]
async fn packages_have_views_of_their_own() {
    let root = root(
        "packages",
        &[("vendor/billing/views/invoice.txt", "Total: 10 {currency}")],
    );

    let text = render(&root, view("billing::invoice", ())).await.unwrap();

    assert_eq!(text, "Total: 10 USD");
}

#[tokio::test]
async fn shared_data_is_replaced_by_the_requests_and_then_the_views() {
    let root = root("shared", &[("resources/views/greeting.txt", "{app}: hello, {user}")]);
    let app = app(&root);

    assert_eq!(
        render(&root, view("greeting", ())).await.unwrap(),
        "Laravel: hello, nobody"
    );
    app.get("/greeting")
        .await
        .assert_ok()
        .assert_see("Laravel: hello, Taylor");
    app.get("/overridden")
        .await
        .assert_ok()
        .assert_see("Laravel: hello, Abigail");
}

#[tokio::test]
async fn engines_read_the_requests_session() {
    let root = root("session", &[("resources/views/status.txt", "Status: {session.status}")]);
    let app = app(&root);

    app.get("/status").await.assert_ok().assert_see("Status: Saved");
    app.get("/sessionless-status")
        .await
        .assert_ok()
        .assert_see("Status: {session.status}");
}

#[tokio::test]
async fn engines_without_blocks_refuse_fragments() {
    let root = root("fragments", &[("resources/views/notes.txt", "Notes")]);

    let error = render(&root, view("notes", ()).fragment("list")).await.unwrap_err();

    assert_eq!(error.to_string(), "placeholder views have no blocks");
}

#[tokio::test]
async fn a_views_data_must_be_a_map() {
    let root = root("data", &[("resources/views/notes.txt", "Notes")]);

    let error = render(&root, view("notes", vec![1, 2])).await.unwrap_err();

    assert_eq!(
        error.to_string(),
        "a view's data must be a struct or a map, not `[1,2]`"
    );
}

#[tokio::test]
async fn views_can_be_checked_for() {
    let root = root("exists", &[("resources/views/notes.txt", "Notes")]);

    let (notes, missing) = app(&root)
        .scope(async || (laravel::view::exists("notes"), laravel::view::exists("missing")))
        .await;

    assert!(notes);
    assert!(!missing);
}

#[tokio::test]
async fn data_that_cant_be_serialized_fails_the_render_not_the_request() {
    let root = root("unserializable", &[("resources/views/notes.txt", "{a}")]);
    let tuple_keys = std::collections::HashMap::from([((1, 2), 3)]);

    let own = render(&root, view("notes", data! { a => tuple_keys.clone() }))
        .await
        .unwrap_err();
    let shared = app(&root)
        .scope(async move || {
            laravel::view::share("b", tuple_keys);
            view("notes", ()).render().unwrap_err()
        })
        .await;

    assert!(
        own.to_string().starts_with("the view data `a` can't be serialized"),
        "{own}"
    );
    assert!(
        shared.to_string().starts_with("the view data `b` can't be serialized"),
        "{shared}"
    );
}

#[test]
fn context_takes_raw_identifiers_and_string_names() {
    let r#type = "admin";
    let data = data! { r#type, "data-id" => 7 };

    assert_eq!(data.get("type").unwrap(), "admin");
    assert_eq!(data.get("data-id").unwrap(), 7);
}

#[cfg(not(feature = "minijinja"))]
#[tokio::test]
async fn without_an_engine_views_say_how_to_get_one() {
    let error = Application::configure()
        .replace_env(Env::default())
        .create()
        .scope(async || view("app", ()).render().unwrap_err())
        .await;

    assert!(
        matches!(
            error.downcast_ref::<laravel::view::ViewError>(),
            Some(laravel::view::ViewError::NoEngines { .. })
        ),
        "{error:?}"
    );
    assert!(error.to_string().contains("no view engine is registered"), "{error}");
}

#[tokio::test]
async fn the_debug_page_shows_the_source_an_engine_gives_with_its_error() {
    let root = root(
        "broken-source",
        &[("resources/views/report.broken", "<h1>Report</h1>\n{{ nmae }}\n")],
    );
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("APP_DEBUG", "true"),
        ]))
        .with_views(|views, _| {
            views.engine("broken", Broken);
        })
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/report", || async { view("report", ()) });
            });
        })
        .create();

    app.get("/report")
        .await
        .assert_internal_server_error()
        .assert_see("/embedded/views/report.broken:2")
        .assert_see_html(r#"aria-current="true"><span class="line-number">2</span>{{ nmae }}"#);
}
