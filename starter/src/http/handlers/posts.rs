use laravel::auth::Authenticated;
use laravel::http::{Json, StatusCode};
use laravel::model::{create, update};
use laravel::routing::Params;
use laravel::validation::Valid;

use crate::models::{Post, User};

#[laravel::input]
#[validate(anyone)]
pub struct SavePost {
    #[validate(required, max_length(255))]
    pub title: String,
    #[validate(required)]
    pub body: String,
}

pub async fn index() -> laravel::Result<Json<Vec<Post>>> {
    let posts = Post::query().latest(Post::id).get().await?;
    Ok(Json(posts))
}

pub async fn show(Params(id): Params<i64>) -> laravel::Result<Json<Post>> {
    let post = Post::find_or_fail(id).await?;
    Ok(Json(post))
}

pub async fn store(
    user: Authenticated<User>,
    Valid(form): Valid<SavePost>,
) -> laravel::Result<(StatusCode, Json<Post>)> {
    let post = create!(Post {
        user_id: user.id,
        title: &form.title,
        body: &form.body,
    })
    .await?;
    Ok((StatusCode::CREATED, Json(post)))
}

pub async fn update(
    user: Authenticated<User>,
    Params(id): Params<i64>,
    Valid(form): Valid<SavePost>,
) -> laravel::Result<Json<Post>> {
    let mut post = Post::find_or_fail(id).await?;
    if post.user_id != user.id {
        return Err(laravel::abort(StatusCode::FORBIDDEN).into());
    }
    update!(post {
        title: &form.title,
        body: &form.body,
    })
    .await?;
    Ok(Json(post))
}

pub async fn destroy(
    user: Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<StatusCode> {
    let post = Post::find_or_fail(id).await?;
    if post.user_id != user.id {
        return Err(laravel::abort(StatusCode::FORBIDDEN).into());
    }
    post.delete().await?;
    Ok(StatusCode::NO_CONTENT)
}
