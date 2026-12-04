use laravel::auth::{Auth, Authenticated};
use laravel::hash::Password;
use laravel::model::create;
use laravel::prelude::*;

use crate::models::User;

#[laravel::input]
#[validate(anyone)]
pub struct Register {
    #[validate(required, max_length(255))]
    pub name: String,
    #[transform(lowercase)]
    #[validate(required, email)]
    pub email: String,
    #[validate(required, min_length(8))]
    pub password: Password,
}

#[laravel::input]
#[validate(anyone)]
pub struct Login {
    #[transform(lowercase)]
    #[validate(required, email)]
    pub email: String,
    #[validate(required)]
    pub password: Password,
    #[serde(default)]
    pub remember: bool,
}

pub async fn show_register() -> impl IntoResponse {
    laravel::inertia::render("auth/Register", laravel::inertia::props! {})
}

pub async fn register(
    auth: Auth<User>,
    Valid(form): Valid<Register>,
) -> laravel::Result<impl IntoResponse> {
    let user = create!(User {
        name: &form.name,
        email: &form.email,
        password: &form.password,
    })
    .await?;
    auth.login(&user).await?;

    Ok(laravel::http::Json(serde_json::json!({
        "id": user.id,
        "name": user.name,
        "email": user.email,
    })))
}

pub async fn show_login() -> impl IntoResponse {
    laravel::inertia::render("auth/Login", laravel::inertia::props! {})
}

pub async fn login(
    auth: Auth<User>,
    Valid(form): Valid<Login>,
) -> laravel::Result<impl IntoResponse> {
    let user = auth
        .attempt(&form.email, &form.password)
        .remember(form.remember)
        .await?;

    Ok(laravel::http::Json(serde_json::json!({
        "id": user.id,
        "name": user.name,
        "email": user.email,
    })))
}

pub async fn dashboard(user: Authenticated<User>) -> impl IntoResponse {
    laravel::inertia::render(
        "Dashboard",
        laravel::inertia::props! {
            user => serde_json::json!({
                "id": user.id,
                "name": user.name,
                "email": user.email,
            }),
        },
    )
}

pub async fn logout(auth: Auth<User>) -> laravel::Result<impl IntoResponse> {
    auth.logout().await?;
    Ok(laravel::http::StatusCode::NO_CONTENT)
}
