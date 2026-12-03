use std::sync::Arc;

use super::Filter;
use crate::Result;
use crate::container::Callback;

/// What a [`Task::when`](super::Task::when) or [`Task::skip`](super::Task::skip) predicate may
/// return: `bool` or `laravel::Result<bool>`.
pub trait FilterResult: sealed::Filter {
    /// Convert the predicate's return value into a `Result<bool>`.
    #[doc(hidden)]
    fn into_result(self) -> Result<bool>;
}

impl FilterResult for bool {
    fn into_result(self) -> Result<bool> {
        Ok(self)
    }
}

impl FilterResult for Result<bool> {
    fn into_result(self) -> Result<bool> {
        self
    }
}

pub(super) fn boxed_filter<H, Args>(filter: H) -> Filter
where
    H: Callback<Args>,
    H::Output: FilterResult,
{
    let filter = Arc::new(filter);
    Box::new(move || {
        let filter = Arc::clone(&filter);
        Box::pin(async move { filter.call().await?.into_result() })
    })
}

mod sealed {
    pub trait Filter {}
    impl Filter for bool {}
    impl Filter for crate::Result<bool> {}
}
