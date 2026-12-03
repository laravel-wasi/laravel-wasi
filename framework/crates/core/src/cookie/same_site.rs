use std::str::FromStr;

use crate::config::UnknownValue;

/// The `SameSite` attribute of a cookie.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SameSite {
    /// The browser sends the cookie with top-level navigations from other sites.
    #[default]
    Lax,
    /// The browser sends the cookie only with requests from the same site.
    Strict,
    /// The browser sends the cookie with every request, including requests from other sites.
    /// Browsers reject a cookie with this value unless it's [`secure`](super::Cookie::secure).
    None,
}

impl From<SameSite> for cookie::SameSite {
    fn from(same_site: SameSite) -> Self {
        match same_site {
            SameSite::Lax => Self::Lax,
            SameSite::Strict => Self::Strict,
            SameSite::None => Self::None,
        }
    }
}

impl FromStr for SameSite {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "lax" => Ok(Self::Lax),
            "strict" => Ok(Self::Strict),
            "none" => Ok(Self::None),
            _ => Err(UnknownValue::new(value, "lax, strict, none")),
        }
    }
}
