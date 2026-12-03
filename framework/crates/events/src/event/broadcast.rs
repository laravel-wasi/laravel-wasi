//! Dispatching a broadcast event with options.

use std::future::IntoFuture;

use futures_util::future::BoxFuture;

use super::dispatch_with;
use crate::Result;
use crate::broadcast::{Broadcast, PendingBroadcast};

impl<E: Broadcast> IntoFuture for PendingBroadcast<E> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let (event, options) = self.into_dispatch()?;
            dispatch_with(event, options).await
        })
    }
}
