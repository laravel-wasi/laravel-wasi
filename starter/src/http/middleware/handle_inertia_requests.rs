use laravel::http::Request;

pub struct HandleInertiaRequests;

impl laravel::inertia::Middleware for HandleInertiaRequests {
    async fn share(&self, _: &Request) -> laravel::Result<laravel::inertia::Props> {
        Ok(laravel::inertia::props! {
            name => laravel::config().app.name.clone(),
        })
    }
}
