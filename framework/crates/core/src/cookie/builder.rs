use cookie::time::{Duration, OffsetDateTime};
use jiff::{Timestamp, ZonedDateTimeArithmetic};

use super::SameSite;

/// A cookie with attributes, which you send with
/// [`Response::with_cookie`](crate::http::Response::with_cookie):
///
/// ```no_run
/// use laravel::cookie::Cookie;
/// use laravel::http::Response;
/// use laravel::time::ToSpan;
///
/// # fn example() {
/// let response = Response::new("Saved")
///     .with_cookie(Cookie::new("remember", "1").max_age(30.days()))
///     .with_cookie(Cookie::new("theme", "dark").forever().http_only(false));
/// # }
/// ```
///
/// A cookie without a lifetime lasts until the browser closes, and a `("name", "value")` pair
/// converts to such a cookie. The `Path`, `Domain`, `Secure`, and `SameSite` attributes that you
/// don't set come from the session cookie's config. Cookies are `HttpOnly` unless you say
/// otherwise. Outside an application, the defaults are `Path=/`, `SameSite=Lax`, and `HttpOnly`.
#[derive(Debug, Clone)]
#[must_use = "a cookie does nothing unless it's attached to a response"]
pub struct Cookie(cookie::Cookie<'static>);

impl Cookie {
    /// Creates a cookie with a name and value, which lasts until the browser closes.
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self(cookie::Cookie::new(name.into(), value.into()))
    }

    /// Keeps the cookie for `lifetime`, such as `30.days()`, by setting its `Max-Age`.
    ///
    /// Calendar units count from [`laravel::now()`](crate::now) in UTC, or from the system's time
    /// outside an application.
    pub fn max_age(mut self, lifetime: impl Into<ZonedDateTimeArithmetic>) -> Self {
        let lifetime = crate::clock::exact_duration(lifetime);
        self.0
            .set_max_age(Duration::try_from(lifetime).unwrap_or(Duration::MAX));
        self
    }

    /// Keeps the cookie until a time, such as a [`ZonedDateTime`](crate::time::ZonedDateTime) from
    /// [`laravel::now()`](crate::now), by setting its `Expires` attribute to the second.
    pub fn expires(mut self, at: impl Into<Timestamp>) -> Self {
        let at = OffsetDateTime::from_unix_timestamp(at.into().as_second()).unwrap_or(OffsetDateTime::UNIX_EPOCH);
        self.0.set_expires(at);
        self
    }

    /// Keeps the cookie for 400 days, the longest that browsers allow, by setting its `Max-Age`.
    pub fn forever(mut self) -> Self {
        self.0.set_max_age(Duration::days(400));
        self
    }

    /// Sends the cookie only with requests for `path` and the paths under it.
    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.0.set_path(path.into());
        self
    }

    /// Sends the cookie to `domain` and its subdomains.
    pub fn domain(mut self, domain: impl Into<String>) -> Self {
        self.0.set_domain(domain.into());
        self
    }

    /// Sends the cookie only over HTTPS when `secure` is `true`, or over any connection when it's
    /// `false`.
    ///
    /// If you don't call `secure`, the cookie follows the session's `secure` setting. Without that
    /// setting, the cookie is secure when `APP_URL` uses `https`.
    pub fn secure(mut self, secure: bool) -> Self {
        self.0.set_secure(secure);
        self
    }

    /// Hides the cookie from JavaScript when `http_only` is `true`, or lets scripts read it when
    /// it's `false`. Cookies are `HttpOnly` by default.
    pub fn http_only(mut self, http_only: bool) -> Self {
        self.0.set_http_only(http_only);
        self
    }

    /// Sets when the browser sends the cookie with requests from other sites.
    ///
    /// If you don't call `same_site`, the cookie follows the session's `same_site` setting.
    pub fn same_site(mut self, same_site: SameSite) -> Self {
        self.0.set_same_site(cookie::SameSite::from(same_site));
        self
    }
}

impl<N: Into<String>, V: Into<String>> From<(N, V)> for Cookie {
    fn from((name, value): (N, V)) -> Self {
        Self::new(name, value)
    }
}

impl From<Cookie> for cookie::Cookie<'static> {
    fn from(cookie: Cookie) -> Self {
        cookie.0
    }
}

/// The cookie that [`without_cookie`](crate::http::Response::without_cookie) removes.
///
/// A removal is either a name, which uses the default path and domain, or a [`Cookie`] with the
/// path and domain that it was set with. [`with_cookie`](crate::http::Response::with_cookie)
/// needs a value, so a bare name doesn't compile there:
///
/// ```compile_fail
/// laravel::http::Response::new("Saved").with_cookie("theme");
/// ```
#[derive(Debug, Clone)]
#[must_use = "a removal does nothing unless it's attached to a response"]
pub struct Removal(Cookie);

impl From<&str> for Removal {
    fn from(name: &str) -> Self {
        Self::from(Cookie::new(name, ""))
    }
}

impl From<String> for Removal {
    fn from(name: String) -> Self {
        Self::from(Cookie::new(name, ""))
    }
}

impl From<&String> for Removal {
    fn from(name: &String) -> Self {
        Self::from(name.as_str())
    }
}

impl From<Cookie> for Removal {
    fn from(mut cookie: Cookie) -> Self {
        cookie.0.make_removal();
        Self(cookie)
    }
}

/// Converts the removal into an expired cookie, which makes the browser delete its copy.
impl From<Removal> for Cookie {
    fn from(removal: Removal) -> Self {
        removal.0
    }
}
