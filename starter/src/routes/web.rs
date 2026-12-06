use laravel::routing::Router;

use crate::http::handlers::{auth, posts, welcome};

pub fn routes(route: &mut Router) {
    route.get("/", welcome::show);

    route.get("/register", auth::show_register);
    route.post("/register", auth::register);
    route.get("/login", auth::show_login);
    route.post("/login", auth::login);
    route.post("/logout", auth::logout);
    route.get("/dashboard", auth::dashboard);

    route.get("/posts", posts::index);
    route.post("/posts", posts::store);
    route.get("/posts/{id}", posts::show);
    route.put("/posts/{id}", posts::update);
    route.delete("/posts/{id}", posts::destroy);
}
