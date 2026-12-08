use laravel::Application;
use laravel::foundation::ApplicationBuilder;

use crate::http::middleware::handle_inertia_requests::HandleInertiaRequests;
use crate::routes;

laravel::db::migrations!(pub fn migrations = "database/migrations");

pub fn configure() -> ApplicationBuilder {
    #[cfg(all(target_arch = "wasm32", target_os = "wasi", target_env = "p2"))]
    {
        // Register the `default` Spin/host SQLite binding when available so
        // `DATABASE_URL = "wasi-sqlite://default"` works on both `laravel-wasi-host` and Spin.
        let _ = laravel_platform::sql_transport::register_spin_sqlite("default");
    }

    Application::configure()
        .with_migrations(migrations())
        .with_seeders(|seeders, _| {
            seeders.discover(env!("CARGO_CRATE_NAME"));
        })
        .with_auth(|auth, _| {
            auth.session::<laravel::model::Users<crate::models::user::User>>();
        })
        .with_config(|config, _| {
            use laravel::config::mail::MailerConfig;
            if config.mail.from.email().is_empty() {
                config.mail.from = laravel::mail::Address::new("no-reply@laravel-wasi.test");
            }
            config.mail.add_mailer("log", MailerConfig::Log);
        })
        .with_views(|views, _| {
            views
                .embed(laravel::embed!("resources/views"))
                .vite_manifest(include_bytes!("../public/build/manifest.json"));
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(laravel::inertia::middleware(HandleInertiaRequests));
            });
        })
        .with_routing(|routing, _| {
            routing
                .web(routes::web::routes)
                .api(routes::api::routes)
                .health("/up");
        })
}

pub fn create() -> Application {
    configure().create()
}
