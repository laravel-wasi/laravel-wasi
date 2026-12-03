use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;
use laravel::config::{Env, Section};
use laravel::container::{Container, Inject, Registrar, bind, singleton};
use laravel::foundation::ServiceProvider;
use laravel::testing::MakesHttpRequests;

struct StripeConfig {
    key: String,
}

#[derive(Default)]
struct Builds(AtomicUsize);

#[derive(Default)]
struct HttpClient;

struct Stripe {
    key: String,
    http: Arc<HttpClient>,
    sandbox: bool,
}

trait Billing: Send + Sync {
    fn key(&self) -> &str;
}

impl Billing for Stripe {
    fn key(&self) -> &str {
        &self.key
    }
}

trait Payments: Send + Sync {}
impl Payments for Stripe {}

#[singleton(as = dyn Billing, as = dyn Payments)]
async fn stripe(
    config: Section<StripeConfig>,
    http: Arc<HttpClient>,
    builds: Inject<Builds>,
    container: Container,
) -> laravel::Result<Stripe> {
    builds.0.fetch_add(1, Ordering::SeqCst);

    Ok(Stripe {
        key: config.key.clone(),
        http,
        sandbox: container.config().app.env.is_local(),
    })
}

struct Mailer;

#[singleton]
async fn mailer() -> laravel::Result<Mailer> {
    Ok(Mailer)
}

trait Checkouts: Send + Sync {
    fn checkout(&self) -> String;
}

#[singleton(as = dyn Checkouts)]
struct Checkout {
    #[inject]
    stripe: Arc<Stripe>,
    #[inject]
    billing: Inject<dyn Billing>,
    #[inject]
    _mailer: Arc<Mailer>,
    orders: AtomicUsize,
}

impl Checkouts for Checkout {
    fn checkout(&self) -> String {
        let order = self.orders.fetch_add(1, Ordering::SeqCst) + 1;
        format!("order {order} charged with {}", self.billing.key())
    }
}

#[singleton]
struct Unit;

trait Reports: Send + Sync {
    fn next(&self) -> String;
}

#[bind(as = dyn Reports)]
struct Report {
    #[inject]
    config: Section<StripeConfig>,
    #[inject]
    http: Inject<HttpClient>,
    count: AtomicUsize,
}

#[derive(Default)]
struct Tickets(AtomicUsize);

struct Ticket {
    number: usize,
    tenant: Option<String>,
}

#[bind]
async fn ticket(tickets: Inject<Tickets>) -> laravel::Result<Ticket> {
    Ok(Ticket {
        number: tickets.0.fetch_add(1, Ordering::SeqCst) + 1,
        tenant: laravel::context::get("tenant"),
    })
}

#[tokio::test]
async fn transient_functions_build_a_new_service_in_the_context_that_resolves_it() {
    let app = configure()
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get(
                    "/ticket",
                    |ticket: Inject<Ticket>| async move { ticket.number.to_string() },
                );
                route.get("/tenant", || async {
                    laravel::context::add("tenant", "acme");

                    let ticket = laravel::resolve::<Ticket>().await.unwrap();

                    ticket.tenant.clone().unwrap_or_default()
                });
            });
        })
        .create();

    app.get("/ticket").await.assert_see("1");
    app.get("/ticket").await.assert_see("2");
    app.get("/tenant").await.assert_see("acme");

    let first: Arc<Ticket> = app.resolve::<Ticket>().await.into();
    let second: Arc<Ticket> = app.resolve::<Ticket>().await.into();
    assert!(!Arc::ptr_eq(&first, &second));
}

impl Reports for Report {
    fn next(&self) -> String {
        format!("{}:{}", self.config.key, self.count.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

#[tokio::test]
async fn transient_structs_and_their_contracts_are_built_on_each_resolution() {
    let app = configure()
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/report", |report: Inject<dyn Reports>| async move { report.next() });
            });
        })
        .create();

    app.get("/report").await.assert_see("sk_test:1");
    app.get("/report").await.assert_see("sk_test:1");
    let first: Arc<Report> = app.resolve::<Report>().await.into();
    let second: Arc<Report> = app.resolve::<Report>().await.into();
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(first.next(), "sk_test:1");
    assert_eq!(first.next(), "sk_test:2");
    assert_eq!(second.next(), "sk_test:1");
    let http: Arc<HttpClient> = first.http.clone().into();
    assert!(Arc::ptr_eq(&http, &second.http.clone().into()));
}

struct DiscoveringProvider;

impl ServiceProvider for DiscoveringProvider {
    fn register(&self, app: &mut Registrar) {
        app.discover(env!("CARGO_CRATE_NAME"))
            .discover(env!("CARGO_CRATE_NAME"));
    }
}

fn configure() -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "local")]))
        .with_config(|config, _| {
            config.set(StripeConfig {
                key: "sk_test".to_owned(),
            });
        })
        .with_providers(|providers| {
            providers.add(DiscoveringProvider);
        })
        .with_services(|app| {
            app.instance(Builds::default());
            app.instance(HttpClient);
            app.instance(Tickets::default());
        })
}

#[tokio::test]
async fn discovered_functions_receive_services_config_and_the_resolver_once_on_first_resolution() {
    let app = configure()
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/key", |stripe: Inject<Stripe>| async move { stripe.key.clone() });
            });
        })
        .create();
    app.boot().await.unwrap();
    assert_eq!(app.resolve::<Builds>().await.0.load(Ordering::SeqCst), 0);

    app.get("/key").await.assert_ok().assert_see("sk_test");
    app.get("/key").await.assert_ok();

    let stripe = app.resolve::<Stripe>().await;
    assert!(stripe.sandbox);
    assert!(Arc::ptr_eq(&stripe.http, &app.resolve::<HttpClient>().await.into()));
    assert_eq!(app.resolve::<Builds>().await.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn contracts_resolve_the_same_instance_as_the_service() {
    let app = configure().create();

    let stripe: Arc<Stripe> = app.resolve::<Stripe>().await.into();
    let billing: Arc<dyn Billing> = app.resolve::<dyn Billing>().await.into();
    let payments: Arc<dyn Payments> = app.resolve::<dyn Payments>().await.into();

    assert!(std::ptr::addr_eq(Arc::as_ptr(&stripe), Arc::as_ptr(&billing)));
    assert!(std::ptr::addr_eq(Arc::as_ptr(&stripe), Arc::as_ptr(&payments)));
    assert_eq!(app.resolve::<Builds>().await.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn structs_are_built_from_their_injected_fields_and_shared_through_their_contracts() {
    let app = configure()
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/checkout", |checkout: Inject<dyn Checkouts>| async move {
                    checkout.checkout()
                });
            });
        })
        .create();

    app.get("/checkout").await.assert_see("order 1 charged with sk_test");
    app.get("/checkout").await.assert_see("order 2 charged with sk_test");

    let checkout = app.resolve::<Checkout>().await;
    assert_eq!(checkout.orders.load(Ordering::SeqCst), 2);
    assert!(Arc::ptr_eq(&checkout.stripe, &app.resolve::<Stripe>().await.into()));
    app.resolve::<Unit>().await;
}

#[tokio::test]
async fn the_application_replaces_discovered_services_and_their_contracts_follow() {
    let app = configure()
        .with_services(|app| {
            app.instance(Stripe {
                key: "sk_replaced".to_owned(),
                http: Arc::new(HttpClient),
                sandbox: false,
            });
        })
        .create();

    assert_eq!(app.resolve::<dyn Billing>().await.key(), "sk_replaced");
    assert_eq!(app.resolve::<Builds>().await.0.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn failures_name_the_function_that_registered_the_service() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_providers(|providers| {
            providers.add(DiscoveringProvider);
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get(
                    "/checkout",
                    |checkout: Inject<Checkout>| async move { checkout.checkout() },
                );
            });
        })
        .create();

    let response = app.get("/checkout").await;
    response.assert_internal_server_error();
    let error = response.error().unwrap().to_string();
    assert!(
        error.contains(
            "building `core::container_discovery::Stripe`, registered by \
             `core::container_discovery::stripe`, failed: the config section \
             `core::container_discovery::StripeConfig` isn't set"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn services_are_only_discovered_for_crates_that_opt_in() {
    let app = Application::configure().replace_env(Env::default()).create();

    app.scope(async || {
        let Err(error) = laravel::resolve::<Mailer>().await else {
            panic!("services shouldn't be discovered without opting in");
        };
        assert!(
            error
                .to_string()
                .contains("there's no `core::container_discovery::Mailer` service"),
            "{error}"
        );
    })
    .await;
}
