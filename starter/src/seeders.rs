use laravel::config::app::Environment;
use laravel::db::seeder;
use laravel::model::create;

use crate::models::{Post, User};

/// Seeds a demo user (`test@example.com` / `password`) and a starter post, only when `APP_ENV` is
/// `local` or `testing`: anywhere else, that login would be one anyone can guess.
#[seeder(default, without_events)]
pub async fn database() -> laravel::Result<()> {
    let env = laravel::config().app.env.clone();
    if !matches!(env, Environment::Local | Environment::Testing) {
        eprintln!(
            "Skipped the demo user `test@example.com`, whose password is published: APP_ENV is `{}`, not `local` or `testing`.",
            env.as_str()
        );
        return Ok(());
    }

    let user = create!(User::factory() {
        name: "Test User",
        email: "test@example.com",
    })
    .await?;

    create!(Post {
        user_id: user.id,
        title: "Hello from Laravel WASI",
        body: "This post was created by the database seeder.",
    })
    .await?;

    Ok(())
}
