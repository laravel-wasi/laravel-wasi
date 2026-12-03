use std::sync::Mutex;

use laravel::Application;
use laravel::config::{Env, Section};
use laravel::container::Inject;
use laravel::foundation::ApplicationBuilder;
use laravel::http::{HeaderValue, Next, Request, Response, middleware};
use laravel::routing::{Params, Router};
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};

#[derive(Default)]
struct Visits(Mutex<Vec<String>>);

struct Admin {
    token: String,
}

#[middleware]
async fn record_visits(visits: Inject<Visits>, request: Request, next: Next) -> Response {
    visits.0.lock().unwrap().push(format!("before {}", request.path()));
    let response = next.run(request).await;
    visits
        .0
        .lock()
        .unwrap()
        .push(format!("after {}", response.status().as_u16()));

    response
}

#[middleware]
pub(crate) async fn ensure_admin(admin: Section<Admin>, request: Request, next: Next) -> laravel::Result<Response> {
    laravel::abort_unless(request.header("x-admin-token") == Some(admin.token.as_str()), 403)?;

    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert("x-admin", HeaderValue::from_static("yes"));

    Ok(response)
}

#[middleware]
async fn only_even_posts(Params(post): Params<u64>, request: Request, next: Next) -> laravel::Result<Response> {
    laravel::abort_if(post % 2 == 1, 404)?;

    Ok(next.run(request).await)
}

struct Missing;

#[middleware]
async fn needs_missing(_missing: Inject<Missing>, request: Request, next: Next) -> laravel::Result<Response> {
    Ok(next.run(request).await)
}

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Editor,
    Admin,
}

#[middleware]
async fn ensure_role(
    admin: Section<Admin>,
    request: Request,
    next: Next,
    role: Role,
    label: String,
) -> laravel::Result<Response> {
    let given = match request.header("x-role") {
        Some("editor") => Some(Role::Editor),
        Some(token) if token == admin.token => Some(Role::Admin),
        _ => None,
    };
    laravel::abort_unless(given == Some(role), 403)?;

    let mut response = next.run(request).await;
    response.headers_mut().insert("x-label", HeaderValue::try_from(label)?);

    Ok(response)
}

fn configure(routes: impl FnOnce(&mut Router) + 'static) -> ApplicationBuilder {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.set(Admin {
                token: "secret".to_owned(),
            });
        })
        .with_services(|app| {
            app.instance(Visits::default());
        })
        .with_routing(|routing, _| {
            routing.routes(routes);
        })
}

#[tokio::test]
async fn function_middleware_runs_around_the_handler_with_injected_services() {
    let app = configure(|route| {
        route.get("/", || async { "Hello" }).middleware(record_visits);
    })
    .create();

    app.get("/").await.assert_ok().assert_see("Hello");

    let visits = app.resolve::<Visits>().await;
    assert_eq!(*visits.0.lock().unwrap(), ["before /", "after 200"]);
}

#[tokio::test]
async fn function_middleware_can_reject_requests_and_change_responses() {
    let app = configure(|route| {
        route.get("/admin", || async { "Dashboard" }).middleware(ensure_admin);
    })
    .create();

    app.get("/admin").await.assert_forbidden();
    app.get("/admin")
        .header("x-admin-token", "secret")
        .await
        .assert_ok()
        .assert_header("x-admin", "yes")
        .assert_see("Dashboard");
}

#[tokio::test]
async fn route_parameters_are_extracted_for_route_middleware() {
    let app = configure(|route| {
        route
            .get("/posts/{post}", |Params(post): Params<u64>| async move {
                format!("Post {post}")
            })
            .middleware(only_even_posts);
    })
    .create();

    app.get("/posts/2").await.assert_ok().assert_see("Post 2");
    app.get("/posts/3").await.assert_not_found();
}

#[tokio::test]
async fn an_argument_that_cant_be_extracted_responds_with_its_rejection() {
    let app = configure(|route| {
        route.get("/", || async { "Unreachable" }).middleware(needs_missing);
    })
    .create();

    let response = app.get("/").await;
    response.assert_internal_server_error().assert_dont_see("Unreachable");
    assert!(
        response.error().unwrap().to_string().contains("there's no"),
        "{:?}",
        response.error()
    );
}

#[tokio::test]
async fn function_middleware_is_global_grouped_removed_and_listed_by_name() {
    let app = configure(|route| {
        route.middleware((ensure_admin, record_visits)).group(|route| {
            route.get("/guarded", || async { "Guarded" });
            route
                .get("/open", || async { "Open" })
                .without_middleware::<ensure_admin>();
        });
    })
    .with_middleware(|middleware, _| {
        middleware.append(record_visits);
        middleware.remove::<record_visits>();
    })
    .create();

    app.get("/guarded").await.assert_forbidden();
    app.get("/open").await.assert_ok().assert_see("Open");

    let visits = app.resolve::<Visits>().await;
    assert_eq!(*visits.0.lock().unwrap(), ["before /open", "after 200"]);

    let short = app.command("route:list -v").await;
    short
        .assert_successful()
        .assert_output_contains("⇂ ensure_admin")
        .assert_output_contains("⇂ record_visits");
    assert!(!short.output().contains("middleware_functions::"), "{}", short.output());
    app.command("route:list -vv")
        .await
        .assert_successful()
        .assert_output_contains("middleware_functions::ensure_admin")
        .assert_output_contains("middleware_functions::record_visits");
}

#[tokio::test]
async fn arguments_after_next_are_parameters_given_by_the_route() {
    let app = configure(|route| {
        route
            .middleware(ensure_role(Role::Admin, "admin".to_owned()))
            .group(|route| {
                route
                    .get("/drafts", || async { "Drafts" })
                    .without_middleware::<ensure_role>()
                    .middleware(ensure_role(Role::Editor, "editor".to_owned()));
                route.get("/settings", || async { "Settings" });
                route.get("/up", || async { "Up" }).without_middleware::<ensure_role>();
            });
    })
    .create();

    app.get("/drafts").header("x-role", "secret").await.assert_forbidden();
    app.get("/drafts")
        .header("x-role", "editor")
        .await
        .assert_ok()
        .assert_header("x-label", "editor");
    app.get("/settings").header("x-role", "editor").await.assert_forbidden();
    app.get("/settings")
        .header("x-role", "secret")
        .await
        .assert_ok()
        .assert_header("x-label", "admin");
    app.get("/up").await.assert_ok().assert_see("Up");
}
