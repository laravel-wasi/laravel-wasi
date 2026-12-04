use laravel::db::seeder;
use laravel::model::create;

use crate::models::{Post, User};

/// Seeds a default user (`test@example.com` / `password`) and a starter post.
#[seeder(default, without_events)]
pub async fn database() -> laravel::Result<()> {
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
