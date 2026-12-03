use std::any::{TypeId, type_name};
use std::panic::Location;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::__Injectable;
use crate::Result;

/// An async function or closure whose arguments the container resolves when it's called.
///
/// `Callback` is implemented for functions and reusable closures that take up to sixteen
/// arguments, each an `Inject<T>` service or a `Section<T>` config section. Scheduled tasks,
/// their hooks, and [ticks](crate::task::Ticks) take callbacks.
///
/// ```
/// use laravel::container::Inject;
/// # pub struct Digests;
///
/// async fn send_digest(digests: Inject<Digests>) -> laravel::Result<()> {
///     Ok(())
/// }
///
/// laravel::Application::configure().with_schedule(|schedule, _| {
///     schedule.call(send_digest).daily();
/// });
/// ```
pub trait Callback<Args>: Send + Sync + 'static {
    /// The callback's return value.
    type Output;

    /// Resolves the callback's arguments in the current context, then calls it.
    ///
    /// # Errors
    ///
    /// Fails when one of the callback's services can't be resolved, as [`resolve`](crate::resolve)
    /// fails, or when one of its config sections isn't set.
    ///
    /// # Panics
    ///
    /// Panics outside the application when the callback takes arguments.
    fn call(&self) -> impl Future<Output = Result<Self::Output>> + Send;

    /// The services the callback injects, to check that they're registered before it runs.
    #[doc(hidden)]
    fn dependencies() -> Vec<Requirement>
    where
        Self: Sized;
}

/// The return type of a callback that runs for its effect: `()` or `laravel::Result<()>`.
pub trait CallbackResult: sealed::Result {
    /// Normalize a callback's result.
    #[doc(hidden)]
    fn into_result(self) -> Result<()>;
}

impl CallbackResult for () {
    fn into_result(self) -> Result<()> {
        Ok(())
    }
}

impl CallbackResult for Result<()> {
    fn into_result(self) -> Result<()> {
        self
    }
}

pub type BoxedCall = Box<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>;

pub fn boxed<H, Args>(callback: H) -> BoxedCall
where
    H: Callback<Args>,
    H::Output: CallbackResult,
{
    let callback = Arc::new(callback);
    Box::new(move || {
        let callback = Arc::clone(&callback);
        Box::pin(async move { callback.call().await?.into_result() })
    })
}

pub fn describe<H>(location: &Location<'_>) -> String {
    match type_name::<H>() {
        name if name.ends_with("{{closure}}") => format!("Closure at: {}:{}", location.file(), location.line()),
        name => name.to_owned(),
    }
}

/// A service a callback injects: its type, and its name for error messages.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct Requirement {
    pub(crate) type_id: TypeId,
    pub(crate) name: &'static str,
}

mod sealed {
    pub trait Result {}
    impl Result for () {}
    impl Result for crate::Result<()> {}
}

macro_rules! callback {
    ($($arg:ident),*) => {
        impl<H, F, R, $($arg,)*> Callback<($($arg,)*)> for H
        where
            H: Fn($($arg),*) -> F + Send + Sync + 'static,
            F: Future<Output = R> + Send,
            R: Send,
            $($arg: __Injectable,)*
        {
            type Output = R;

            async fn call(&self) -> Result<R> {
                Ok(self($($arg::resolve(type_name::<H>()).await?),*).await)
            }

            fn dependencies() -> Vec<Requirement> {
                std::iter::empty()$(.chain($arg::requirement()))*.collect()
            }
        }
    };
}

callback!();
callback!(A1);
callback!(A1, A2);
callback!(A1, A2, A3);
callback!(A1, A2, A3, A4);
callback!(A1, A2, A3, A4, A5);
callback!(A1, A2, A3, A4, A5, A6);
callback!(A1, A2, A3, A4, A5, A6, A7);
callback!(A1, A2, A3, A4, A5, A6, A7, A8);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15);
callback!(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16);
