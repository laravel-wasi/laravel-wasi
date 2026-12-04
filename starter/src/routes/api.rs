use laravel::routing::Router;

pub fn routes(route: &mut Router) {
    route.get("/health", || async { "ok" });
}
