//! Registration, login and logout against a `users` table in PostgreSQL, which the guest connects
//! to itself. A Worker has no database until tasks C2 and C3.

use laravel::auth::{Auth, Authenticatable, Authenticated, RememberToken};
use laravel::db::seeder;
use laravel::hash::{Password, PasswordHash};
use laravel::model::{Faker, IntoCreate, create, factory, model};
use laravel::prelude::*;
use laravel::time::Timestamp;

#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub email_verified_at: Option<Timestamp>,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[factory(User)]
pub struct UserFactory;

impl UserFactory {
    fn definition(fake: &mut Faker) -> impl IntoCreate<User> {
        create!(User {
            name: fake.name(),
            email: fake.unique().email(),
            email_verified_at: laravel::now(),
            password: "password",
        })
    }
}

/// What `db:seed` runs: a user to log in as.
#[seeder(default, without_events)]
pub async fn database() -> laravel::Result<()> {
    create!(User::factory() {
        name: "Seeded User",
        email: "seeded@example.com",
    })
    .await?;

    Ok(())
}

#[laravel::input]
#[validate(anyone)]
pub struct Register {
    #[validate(required, max_length(255))]
    name: String,
    #[transform(lowercase)]
    #[validate(required, email)]
    email: String,
    #[validate(required)]
    password: Password,
}

#[laravel::input]
#[validate(anyone)]
pub struct Login {
    #[transform(lowercase)]
    #[validate(required, email)]
    email: String,
    #[validate(required)]
    password: Password,
    #[serde(default)]
    remember: bool,
}

pub fn routes(route: &mut Router) {
    route.post("/register", register);
    route.post("/login", login);
    route.get("/me", me);
    route.post("/logout", logout);
}

async fn register(auth: Auth<User>, Valid(form): Valid<Register>) -> laravel::Result<String> {
    let user = create!(User {
        name: &form.name,
        email: &form.email,
        password: &form.password,
    })
    .await?;
    auth.login(&user).await?;

    Ok(format!("registered {}", user.email))
}

async fn login(auth: Auth<User>, form: Valid<Login>) -> laravel::Result<String> {
    let user = auth
        .attempt(&form.email, &form.password)
        .remember(form.remember)
        .await?;

    Ok(format!("logged in {}", user.email))
}

async fn me(user: Authenticated<User>) -> String {
    format!("{} <{}>", user.name, user.email)
}

async fn logout(auth: Auth<User>) -> laravel::Result<&'static str> {
    auth.logout().await?;

    Ok("logged out")
}
