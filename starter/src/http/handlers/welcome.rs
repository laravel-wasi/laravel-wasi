use laravel::prelude::*;

pub async fn show() -> impl IntoResponse {
    laravel::inertia::render(
        "Welcome",
        laravel::inertia::props! {
            laravelVersion => laravel::VERSION,
        },
    )
}
