use std::time::Duration;

use super::super::{Middleware, Next, Request, Response};
use crate::time::{Timestamp, ZonedDateTimeArithmetic};

const LAST_WRITE: &str = "_database_modified_at";

/// Send reads on the default database connection to its writer after a write in the same session.
///
/// The default window is two seconds. A request that only reads does not extend the window.
/// Append this middleware to the `web` group so it runs after `StartSession` and before the
/// routes that read or write the database.
///
/// ```no_run
/// use laravel::Application;
/// use laravel::http::middleware::PreventStaleDatabaseReads;
///
/// let app = Application::configure().with_middleware(|middleware, _| {
///     middleware.web(|web| {
///         web.append(PreventStaleDatabaseReads::default());
///     });
/// });
/// ```
#[derive(Debug, Clone, Copy)]
pub struct PreventStaleDatabaseReads(Duration);

impl PreventStaleDatabaseReads {
    /// Set the window during which reads use the writer, such as `5.seconds()`.
    /// A zero window disables the middleware.
    ///
    /// ```
    /// use laravel::http::middleware::PreventStaleDatabaseReads;
    /// use laravel::time::ToSpan;
    ///
    /// let middleware = PreventStaleDatabaseReads::new(5.seconds());
    /// ```
    #[must_use]
    pub fn new(window: impl Into<ZonedDateTimeArithmetic>) -> Self {
        Self(crate::clock::exact_duration(window))
    }
}

impl Default for PreventStaleDatabaseReads {
    fn default() -> Self {
        Self(Duration::from_secs(2))
    }
}

impl Middleware for PreventStaleDatabaseReads {
    async fn handle(&self, request: Request, next: Next) -> crate::Result<Response> {
        if self.0.is_zero() {
            return Ok(next.run(request).await);
        }

        let session = request.session()?.clone();
        let connection = crate::db::default_connection()?;
        if let Some(last_write) = session.get::<Timestamp>(LAST_WRITE)
            && last_write > crate::now().timestamp().checked_sub(self.0).unwrap_or(Timestamp::MIN)
        {
            connection.use_write_connection_when_reading(true);
        }

        let response = next.run(request).await;
        if connection.has_modified_records() {
            session.put(LAST_WRITE, crate::now().timestamp());
        }

        Ok(response)
    }
}
