#![cfg(feature = "minijinja")]

use std::panic::AssertUnwindSafe;

use laravel::Application;
use laravel::config::Env;
use laravel::container::Registrar;
use laravel::foundation::{ApplicationBuilder, ServiceProvider};
use laravel::head::schema::Thing;
use laravel::head::{self, Head, OgImage, OgType, OgVideo, Robots, TwitterCard};
use laravel::http::{Json, Middleware, Next, Request, Response, header};
use laravel::routing::{Resource, Router};
use laravel::testing::{MakesHttpRequests, TestResponse};
use laravel::view::{Html, View, view};
use serde_json::json;

use crate::support::TempDir;

const PAGE: (&str, &str) = ("resources/views/page.html", "{{ head() }}");
const NOT_FOUND: (&str, &str) = ("resources/views/errors/404.html", "{{ head() }}");

fn configure(name: &str, debug: bool) -> (TempDir, ApplicationBuilder) {
    let root = TempDir::with_files(&format!("head-{name}"), &[PAGE, NOT_FOUND]);
    let builder = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("APP_NAME", "Laravel"),
            ("APP_DEBUG", if debug { "true" } else { "false" }),
        ]))
        .with_head(|head, config| {
            let name = &config.app.name;
            head.defaults(
                Head::new()
                    .title(name)
                    .title_template(format!("%s · {name}"))
                    .canonical(),
            );
        });

    (root, builder)
}

trait AssertText {
    fn assert_text(&self, expected: &str) -> &Self;
}

impl AssertText for TestResponse {
    #[track_caller]
    fn assert_text(&self, expected: &str) -> &Self {
        assert_eq!(self.text(), expected);
        self
    }
}

fn page() -> View {
    view("page", ())
}

async fn post() -> View {
    head::merge(Head::new().title("Hello World").description("The first post."));

    page()
}

#[tokio::test]
async fn layouts_render_the_defaults_and_a_handlers_metadata() {
    let (_root, builder) = configure("handler", false);
    let app = builder
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/", || async { page() });
                route.get("/posts/{post}", post);
            });
        })
        .create();

    app.get("/").await.assert_ok().assert_text(concat!(
        "<title>Laravel</title>\n",
        r#"<link rel="canonical" href="http://localhost">"#,
    ));
    app.get("/posts/1?page=2").await.assert_ok().assert_text(concat!(
        "<title>Hello World · Laravel</title>\n",
        r#"<meta name="description" content="The first post.">"#,
        "\n",
        r#"<link rel="canonical" href="http://localhost/posts/1">"#,
    ));
    app.get("/posts/1/")
        .await
        .assert_ok()
        .assert_see_html(r#"<link rel="canonical" href="http://localhost/posts/1">"#);
}

struct Post {
    title: &'static str,
    excerpt: &'static str,
}

impl From<&Post> for Head {
    fn from(post: &Post) -> Self {
        Self::new().title(post.title).description(post.excerpt)
    }
}

#[tokio::test]
async fn merge_takes_anything_that_converts_into_a_head() {
    let (_root, builder) = configure("into", false);
    let app = builder
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/posts/{post}", || async {
                    let post = Post {
                        title: "Hello World",
                        excerpt: "The first post.",
                    };
                    head::merge(&post);

                    page()
                });
            });
        })
        .create();

    app.get("/posts/1")
        .await
        .assert_head()
        .title("Hello World · Laravel")
        .meta("description", "The first post.");
}

#[tokio::test]
async fn head_builders_copy_borrowed_values() {
    #[derive(serde::Serialize)]
    struct Product {
        name: String,
    }

    impl laravel::head::schema::Schema for Product {
        fn schema_type(&self) -> &str {
            "Product"
        }
    }

    let (_root, builder) = configure("borrowed", false);
    let app = builder
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/", || async {
                    let product = Product {
                        name: "Running shoes".into(),
                    };
                    let image = String::from("/shoe.jpg");
                    let video = String::from("/shoe.mp4");
                    let audio = String::from("/review.mp3");
                    let card = String::from("/card.png");
                    let icon = String::from("/favicon.svg");
                    let media = String::from("(min-width: 800px)");

                    head::merge(
                        Head::new()
                            .schema(&product)
                            .og_image(&image)
                            .og_video(&video)
                            .og_audio(&audio)
                            .twitter_image(&card)
                            .icon(&icon)
                            .theme_color_for(&media, "#112233"),
                    );

                    page()
                });
            });
        })
        .create();

    let response = app.get("/").await;

    response
        .assert_ok()
        .assert_head()
        .schema("Product")
        .meta("og:image", "http://localhost/shoe.jpg")
        .meta("og:video", "http://localhost/shoe.mp4")
        .meta("og:audio", "http://localhost/review.mp3")
        .meta("twitter:image", "http://localhost/card.png")
        .link("icon", "/favicon.svg");
    response.assert_see_html(r#""name":"Running shoes""#);
    response.assert_see_html(r##"<meta name="theme-color" content="#112233" media="(min-width: 800px)">"##);
}

#[tokio::test]
async fn canonical_links_keep_only_the_listed_query_parameters_in_the_listed_order() {
    let (_root, builder) = configure("canonical-query", false);
    let app = builder
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/blog", || async {
                    head::merge(Head::new().canonical_with_query(["page", "sort"]));

                    page()
                });
                route.get("/missing", || async {
                    head::merge(Head::new().canonical_with_query(["page"]));

                    Err::<(), _>(laravel::abort(404))
                });
            });
        })
        .create();

    app.get("/blog?utm_source=news&sort=a%26b+c&page=2")
        .await
        .assert_head()
        .link("canonical", "http://localhost/blog?page=2&sort=a%26b+c");
    app.get("/blog?page=3")
        .await
        .assert_head()
        .link("canonical", "http://localhost/blog?page=3");
    app.get("/blog?utm_source=news")
        .await
        .assert_head()
        .link("canonical", "http://localhost/blog");
    app.get("/missing?page=2")
        .await
        .assert_not_found()
        .assert_head()
        .missing("canonical");
}

#[tokio::test]
async fn outside_a_request_the_head_renders_the_defaults_without_a_canonical_link() {
    let (_root, builder) = configure("outside", false);
    let app = builder.create();

    let rendered = app.scope(async || page().render().unwrap().into_string()).await;

    assert_eq!(rendered, "<title>Laravel</title>");
}

#[tokio::test]
async fn merging_outside_a_request_panics_with_the_helpers_name() {
    let (_root, builder) = configure("merge-outside", false);
    let app = builder.create();

    let panic = app
        .scope(async || std::panic::catch_unwind(AssertUnwindSafe(|| head::merge(Head::new()))))
        .await
        .unwrap_err();

    assert_eq!(
        panic.downcast_ref::<&str>().copied(),
        Some("`laravel::head::merge()` can only be used while the application handles a request")
    );
}

struct PackageHead;

impl ServiceProvider for PackageHead {
    fn register(&self, app: &mut Registrar) {
        app.head().defaults(
            Head::new()
                .title("Package")
                .description("From the package.")
                .theme_color("#ffffff"),
        );
    }
}

#[tokio::test]
async fn the_applications_defaults_merge_over_a_packages() {
    let (_root, builder) = configure("package", false);
    let app = builder
        .with_providers(|providers| {
            providers.add(PackageHead);
        })
        .with_head(|head, _| {
            head.defaults(Head::new().description("From the application."));
        })
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/", || async { page() });
            });
        })
        .create();

    app.get("/").await.assert_ok().assert_text(concat!(
        "<title>Laravel</title>\n",
        r#"<meta name="description" content="From the application.">"#,
        "\n",
        r#"<link rel="canonical" href="http://localhost">"#,
        "\n",
        r##"<meta name="theme-color" content="#ffffff">"##,
    ));
}

struct Describe;

impl Middleware for Describe {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        head::merge(Head::new().title("From middleware").description("Admin area."));

        Ok(next.run(request).await)
    }
}

#[tokio::test]
async fn route_metadata_merges_groups_outer_to_inner_and_the_runtime_layer_wins() {
    let (_root, builder) = configure("routes", false);
    let app = builder
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route
                    .view("/contact", "page")
                    .with_head(Head::new().title("Contact Us"));

                route
                    .with_head(Head::new().robots(Robots::None).title_template("%s · Admin"))
                    .prefix("/admin")
                    .group(|route| {
                        route
                            .with_head(
                                Head::new()
                                    .robots([Robots::NoIndex, Robots::Follow])
                                    .description("Reports."),
                            )
                            .group(|route| {
                                route
                                    .get("/reports", || async { page() })
                                    .with_head(Head::new().title("Reports"));
                            });
                        route.middleware(Describe).group(|route| {
                            route
                                .get("/users", || async { page() })
                                .with_head(Head::new().title("Users"));
                        });
                    });

                route
                    .resource("photos", Resource::new().index(|| async { page() }))
                    .with_head(Head::new().og_type(OgType::Website));
            });
        })
        .create();

    app.get("/contact")
        .await
        .assert_ok()
        .assert_see_html("<title>Contact Us · Laravel</title>");
    app.get("/admin/reports").await.assert_ok().assert_text(concat!(
        "<title>Reports · Admin</title>\n",
        r#"<meta name="description" content="Reports.">"#,
        "\n",
        r#"<link rel="canonical" href="http://localhost/admin/reports">"#,
        "\n",
        r#"<meta name="robots" content="noindex, follow">"#,
    ));
    app.get("/admin/users").await.assert_ok().assert_text(concat!(
        "<title>From middleware · Admin</title>\n",
        r#"<meta name="description" content="Admin area.">"#,
        "\n",
        r#"<link rel="canonical" href="http://localhost/admin/users">"#,
        "\n",
        r#"<meta name="robots" content="none">"#,
    ));
    app.get("/photos").await.assert_ok().assert_text(concat!(
        "<title>Laravel</title>\n",
        r#"<link rel="canonical" href="http://localhost/photos">"#,
        "\n",
        r#"<meta property="og:type" content="website">"#,
        "\n",
        r#"<meta property="og:title" content="Laravel">"#,
    ));
}

#[tokio::test]
async fn open_graph_and_twitter_media_urls_resolve_against_the_root() {
    let (_root, builder) = configure("media", false);
    let app = builder
        .with_env("APP_URL", "https://example.com")
        .with_head(|head, _| {
            head.defaults(
                Head::new()
                    .og_image("/images/default.jpg")
                    .twitter_card(TwitterCard::Summary),
            );
        })
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/", || async { page() });
                route.get("/posts/{post}", || async {
                    head::merge(
                        Head::new()
                            .og_image(OgImage::new("/images/hero.jpg").secure_url("/images/hero.jpg"))
                            .og_video(OgVideo::new("https://cdn.example.com/a.mp4").secure_url("/a.mp4"))
                            .og_audio("a.mp3")
                            .twitter_image("/images/card.png"),
                    );

                    page()
                });
            });
        })
        .create();

    app.get("/").await.assert_ok().assert_text(concat!(
        "<title>Laravel</title>\n",
        r#"<link rel="canonical" href="https://example.com">"#,
        "\n",
        r#"<meta property="og:title" content="Laravel">"#,
        "\n",
        r#"<meta property="og:image" content="https://example.com/images/default.jpg">"#,
        "\n",
        r#"<meta name="twitter:card" content="summary">"#,
        "\n",
        r#"<meta name="twitter:title" content="Laravel">"#,
        "\n",
        r#"<meta name="twitter:image" content="https://example.com/images/default.jpg">"#,
    ));
    app.get("/posts/1")
        .await
        .assert_ok()
        .assert_head()
        .meta("og:image", "https://example.com/images/hero.jpg")
        .meta("og:image:secure_url", "https://example.com/images/hero.jpg")
        .meta("og:video", "https://cdn.example.com/a.mp4")
        .meta("og:video:secure_url", "https://example.com/a.mp4")
        .meta("og:audio", "https://example.com/a.mp3")
        .meta("twitter:image", "https://example.com/images/card.png");

    let outside = app.scope(async || page().render().unwrap().into_string()).await;

    assert!(
        outside.contains(r#"<meta name="twitter:image" content="https://example.com/images/default.jpg">"#),
        "{outside}"
    );
}

fn with_error_metadata(builder: ApplicationBuilder) -> ApplicationBuilder {
    builder.with_head(|head, _| {
        head.errors(Head::new().robots([Robots::NoIndex, Robots::Follow]));
        head.error(
            404,
            Head::new().description("The page you are looking for could not be found."),
        );
    })
}

#[tokio::test]
async fn error_views_get_the_error_metadata_over_the_route_and_runtime_layers() {
    let (_root, builder) = configure("errors", false);
    let app = with_error_metadata(builder)
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route
                    .get("/posts/{post}", || async {
                        head::merge(
                            Head::new()
                                .title("Hello World")
                                .description("The first post.")
                                .canonical_url("/posts/1"),
                        );
                        Err::<(), _>(laravel::abort(404))
                    })
                    .with_head(Head::new().title("Post").canonical_url("/posts"));
            });
        })
        .create();

    let expected = concat!(
        "<title>Not Found · Laravel</title>\n",
        r#"<meta name="description" content="The page you are looking for could not be found.">"#,
        "\n",
        r#"<meta name="robots" content="noindex, follow">"#,
    );

    app.get("/posts/1").await.assert_not_found().assert_text(expected);
    app.get("/missing").await.assert_not_found().assert_text(expected);
}

#[tokio::test]
async fn error_renderers_of_the_application_see_the_error_metadata() {
    #[derive(Debug, thiserror::Error)]
    #[error("the payment failed")]
    struct PaymentFailed;

    #[derive(Debug, thiserror::Error)]
    #[error("the receipt is too large")]
    struct ReceiptTooLarge;

    let (_root, builder) = configure("renderers", false);
    let app = with_error_metadata(builder)
        .with_head(|head, _| {
            head.error(402, Head::new().canonical_url("/pricing"));
        })
        .with_errors(|errors, _| {
            errors
                .status::<PaymentFailed>(402)
                .render(|_: &PaymentFailed, _request, status| Some((status, page())))
                .status::<ReceiptTooLarge>(413)
                .render(|_: &ReceiptTooLarge, _request, status| Some((status, page())));
        })
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/checkout", || async {
                    Err::<(), _>(laravel::Error::from(PaymentFailed))
                });
                route.post("/receipts", || async {
                    Err::<(), _>(laravel::Error::from(ReceiptTooLarge))
                });
            });
        })
        .create();

    app.get("/checkout").await.assert_status(402).assert_text(concat!(
        "<title>Payment Required · Laravel</title>\n",
        r#"<link rel="canonical" href="http://localhost/pricing">"#,
        "\n",
        r#"<meta name="robots" content="noindex, follow">"#,
    ));
    app.post("/receipts").await.assert_status(413).assert_text(concat!(
        "<title>Content Too Large · Laravel</title>\n",
        r#"<meta name="robots" content="noindex, follow">"#,
    ));
}

async fn invalid_schema() -> View {
    head::merge(Head::new().title("Event").schema(Thing::new("Event").set("name", "")));

    page()
}

#[tokio::test]
async fn invalid_schemas_fail_the_render_in_debug_mode() {
    let (_root, builder) = configure("schema-debug", true);
    let app = builder
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/event", invalid_schema);
            });
        })
        .create();

    app.get("/event")
        .await
        .assert_internal_server_error()
        .assert_see("the `Event` schema has an empty string at `name`");
}

#[tokio::test]
async fn invalid_schemas_are_left_out_outside_debug_mode() {
    let (lines, _guard) = crate::support::Lines::capture();
    let (_root, builder) = configure("schema", false);
    let app = builder
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/event", invalid_schema);
            });
        })
        .create();

    app.get("/event").await.assert_ok().assert_text(concat!(
        "<title>Event · Laravel</title>\n",
        r#"<link rel="canonical" href="http://localhost/event">"#,
    ));

    let warnings: Vec<_> = lines
        .json()
        .into_iter()
        .filter(|line| line["fields"]["message"] == "a JSON-LD schema was left out of the head")
        .collect();
    assert_eq!(warnings.len(), 1);
    assert_eq!(
        warnings[0]["fields"]["problem"],
        "the `Event` schema has an empty string at `name`"
    );
}

#[tokio::test]
async fn head_assertions_read_the_tags_of_a_view() {
    let (_root, builder) = configure("assertions", false);
    let app = builder
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/posts/{post}", || async {
                    head::merge(
                        Head::new()
                            .title("Tom & Jerry")
                            .og_type(OgType::Article)
                            .robots(Robots::None)
                            .schema(Thing::new("Recipe").set("name", "Pancakes")),
                    );

                    page()
                });
            });
        })
        .create();

    let response = app.get("/posts/1").await;

    response
        .assert_head()
        .title("Tom & Jerry · Laravel")
        .meta("og:title", "Tom & Jerry · Laravel")
        .meta("robots", "none")
        .link("canonical", "http://localhost/posts/1")
        .has("og:type")
        .missing("description")
        .schema("Recipe");
    let panic = std::panic::catch_unwind(AssertUnwindSafe(|| response.assert_head().title("Hello"))).unwrap_err();
    assert!(
        panic.downcast_ref::<String>().is_some_and(|message| message
            .starts_with("expected the title `Hello`, but the head has `Tom & Jerry · Laravel`\n\n<title>")),
        "{panic:?}"
    );
    let panic = std::panic::catch_unwind(AssertUnwindSafe(|| response.assert_head().schema("Product"))).unwrap_err();
    assert!(
        panic
            .downcast_ref::<String>()
            .is_some_and(|message| message.starts_with("expected a `Product` schema\n\n<title>")),
        "{panic:?}"
    );
}

#[tokio::test]
async fn head_assertions_read_only_the_head_of_an_html_document() {
    let (_root, builder) = configure("assertions-documents", false);
    let app = builder
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/", || async {
                    let head = head::render()?.into_string();

                    Ok::<_, laravel::Error>(Html::raw(format!("{head}<body><svg><title>Logo</title></svg></body>")))
                });
                route.get("/api/users", || async { Json(json!([{ "name": "Taylor" }])) });
                route.get("/feed.rss", || async {
                    (
                        [(header::CONTENT_TYPE, "application/rss+xml")],
                        "<rss><channel><title>Blog</title><item><title>Hello</title></item></channel></rss>",
                    )
                });
            });
        })
        .create();

    app.get("/").await.assert_head().title("Laravel");
    for (path, content_type) in [("/api/users", "application/json"), ("/feed.rss", "application/rss+xml")] {
        let response = app.get(path).await;

        let panic = std::panic::catch_unwind(AssertUnwindSafe(|| response.assert_head())).unwrap_err();
        let expected =
            format!("expected an HTML document or an Inertia page, but the content type is `{content_type}`\n\n");
        assert!(
            panic
                .downcast_ref::<String>()
                .is_some_and(|message| message.starts_with(&expected)),
            "{panic:?}"
        );
    }
}

#[tokio::test]
async fn paginated_head_sets_canonical_and_neighbor_links() {
    let (_root, builder) = configure("paginated", false);
    let app = builder
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/products", || async {
                    let current = laravel::pagination::current_page();
                    let products = laravel::pagination::Paginator::new(vec!["a", "b"], 6, 2, current);
                    head::merge(Head::new().paginated(&products));

                    page()
                });
            });
        })
        .create();

    app.get("/products?page=1&utm_source=news")
        .await
        .assert_ok()
        .assert_head()
        .link("canonical", "http://localhost/products?page=1")
        .missing("prev")
        .link("next", "http://localhost/products?page=2");

    app.get("/products?page=2&utm_source=news")
        .await
        .assert_ok()
        .assert_head()
        .link("canonical", "http://localhost/products?page=2")
        .link("prev", "http://localhost/products?page=1")
        .link("next", "http://localhost/products?page=3");

    app.get("/products?page=3")
        .await
        .assert_ok()
        .assert_head()
        .link("canonical", "http://localhost/products?page=3")
        .link("prev", "http://localhost/products?page=2")
        .missing("next");
}

#[cfg(feature = "database")]
#[tokio::test]
async fn paginated_head_supports_simple_cursor_and_custom_page_names() {
    use laravel::config::database::ConnectionConfig;
    use laravel::db;

    #[derive(db::FromRow)]
    struct Item {
        #[expect(dead_code, reason = "selected to provide cursor ordering")]
        id: i64,
    }

    let (_root, builder) = configure("paginated-db", false);
    let app = builder
        .with_config(|config, _| {
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/simple", || async {
                    let items = db::table("items")
                        .select(["id"])
                        .order_by("id")
                        .simple_paginate::<Item>(2)
                        .page_name("p")
                        .await?;
                    head::merge(Head::new().paginated(&items));

                    Ok::<_, laravel::Error>(page())
                });
                route.get("/cursor", || async {
                    let items = db::table("items")
                        .select(["id"])
                        .order_by("id")
                        .cursor_paginate::<Item>(2)
                        .cursor_name("c")
                        .await?;
                    let next = items.next_cursor().unwrap_or_default();
                    head::merge(Head::new().paginated(&items).meta("x-next-cursor", next));

                    Ok::<_, laravel::Error>(page())
                });
            });
        })
        .create();

    app.scope(async || {
        let connection = db::default_connection()?;
        connection
            .schema()
            .create("items", |table| {
                table.id();
            })
            .await?;
        let rows: Vec<_> = (1..=6_i64).map(|id| db::values! { id: id }).collect();
        db::table("items").insert(rows).await?;

        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    app.get("/simple?p=2&utm_source=news")
        .await
        .assert_ok()
        .assert_head()
        .link("canonical", "http://localhost/simple?p=2")
        .link("prev", "http://localhost/simple?p=1")
        .link("next", "http://localhost/simple?p=3");

    let first = app.get("/cursor").await;
    first.assert_ok();
    let html = first.text();
    let marker = r#"<meta name="x-next-cursor" content=""#;
    let start = html.find(marker).unwrap() + marker.len();
    let cursor = &html[start..start + html[start..].find('"').unwrap()];
    assert!(!cursor.is_empty());

    let second = app.get(format!("/cursor?c={cursor}&utm_source=news")).await;
    second
        .assert_ok()
        .assert_head()
        .link("canonical", &format!("http://localhost/cursor?c={cursor}"))
        .has("prev")
        .has("next");
}
