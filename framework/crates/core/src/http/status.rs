use http::StatusCode;

/// A status code given as a number or a [`StatusCode`], so `abort(404)` and
/// `abort(StatusCode::NOT_FOUND)` both work.
pub trait IntoStatusCode {
    /// Returns the status code.
    ///
    /// # Panics
    ///
    /// Panics when a number isn't a status code from 100 to 999. Such a number is a mistake in
    /// the code, like an unknown `StatusCode` constant.
    fn into_status_code(self) -> StatusCode;
}

impl IntoStatusCode for StatusCode {
    fn into_status_code(self) -> StatusCode {
        self
    }
}

impl IntoStatusCode for u16 {
    #[track_caller]
    fn into_status_code(self) -> StatusCode {
        let Ok(status) = StatusCode::from_u16(self) else {
            panic!("`{self}` isn't an HTTP status code")
        };
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "`42` isn't an HTTP status code")]
    fn other_numbers_are_mistakes() {
        42.into_status_code();
    }
}
