use super::Session;
use super::SessionInternals as _;
use crate::context::{Context, Internals};
use crate::http::Redirect;

impl Redirect {
    /// Redirect back to the previous page. That's the request's `Referer`, or else the last page
    /// the session saw, or else the application's URL.
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[track_caller]
    pub fn back() -> Self {
        let context = Context::expect("Redirect::back()");

        let previous = context
            .request()
            .and_then(|request| request.referer())
            .map(str::to_owned)
            .or_else(|| Session::of(&context)?.previous_url());

        Self::to(previous.unwrap_or_else(|| format!("{}/", context.origin())))
    }
}
