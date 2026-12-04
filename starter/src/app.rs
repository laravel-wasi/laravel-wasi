use laravel::Application;
use laravel::foundation::ApplicationBuilder;

use crate::http::middleware::handle_inertia_requests::HandleInertiaRequests;
use crate::routes;

pub fn configure() -> ApplicationBuilder {
    let builder = Application::configure();

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let builder = builder
        .with_migrations(laravel::db::migrations!("database/migrations"))
        .with_seeders(|seeders, _| {
            seeders.discover(env!("CARGO_CRATE_NAME"));
        })
        .with_auth(|auth, _| {
            auth.session::<laravel::model::Users<crate::models::user::User>>();
        });

    builder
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
