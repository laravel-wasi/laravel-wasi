//! Runtime shim for `laravel-wasi`.
//!
//! Freezes the async runtime surface (`spawn`, `spawn_blocking`, `sleep`, `timeout`, `interval`,
//! and monotonic `Instant`/`now`) across the three target modes:
//!
//! - **`runtime-native`** (default): delegates directly to Tokio's multi-threaded runtime.
//! - **`runtime-wasi`**: delegates to the per-request current-thread Tokio runtime installed by
//!   the WASI entry point (implemented in Track A1).
//! - **`runtime-workers`**: delegates to `wasm-bindgen-futures`, `worker::Delay`, and JS `Date`
//!   (implemented in Track A1), because Tokio's runtime/timers and `std::time::Instant` panic on
//!   Cloudflare Workers.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

/// A measurement of a monotonically non-decreasing clock.
///
/// Use [`now`] instead of `std::time::Instant::now()` so code compiles and runs on Cloudflare
/// Workers where `std::time::Instant::now()` panics.
///
/// ```
/// use std::time::Duration;
///
/// let start = laravel_rt::now();
/// assert!(start.elapsed() >= Duration::ZERO);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant {
    #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
    inner: std::time::Instant,
    #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
    millis: u64,
}

impl Instant {
    /// Returns an instant corresponding to "now".
    #[must_use]
    pub fn now() -> Self {
        #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
        {
            Self {
                inner: std::time::Instant::now(),
            }
        }
        #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
        {
            unimplemented!("laravel_rt::Instant::now for runtime-workers is implemented in A1")
        }
    }

    /// Returns the amount of time elapsed since this instant was created.
    #[must_use]
    pub fn elapsed(&self) -> Duration {
        Self::now().duration_since(*self)
    }

    /// Returns the amount of time elapsed from an earlier instant to this one,
    /// or `Duration::ZERO` if `earlier` is later than `self`.
    #[must_use]
    pub fn duration_since(&self, earlier: Self) -> Duration {
        self.checked_duration_since(earlier).unwrap_or(Duration::ZERO)
    }

    /// Returns the amount of time elapsed from an earlier instant to this one,
    /// or `None` if `earlier` is later than `self`.
    #[must_use]
    pub fn checked_duration_since(&self, earlier: Self) -> Option<Duration> {
        #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
        {
            self.inner.checked_duration_since(earlier.inner)
        }
        #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
        {
            self.millis.checked_sub(earlier.millis).map(Duration::from_millis)
        }
    }

    /// Returns `Some(t)` where `t` is the time `self + duration` if it can be represented.
    #[must_use]
    pub fn checked_add(&self, duration: Duration) -> Option<Self> {
        #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
        {
            self.inner.checked_add(duration).map(|inner| Self { inner })
        }
        #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
        {
            let add_ms = u64::try_from(duration.as_millis()).ok()?;
            self.millis.checked_add(add_ms).map(|millis| Self { millis })
        }
    }

    /// Returns `Some(t)` where `t` is the time `self - duration` if it can be represented.
    #[must_use]
    pub fn checked_sub(&self, duration: Duration) -> Option<Self> {
        #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
        {
            self.inner.checked_sub(duration).map(|inner| Self { inner })
        }
        #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
        {
            let sub_ms = u64::try_from(duration.as_millis()).ok()?;
            self.millis.checked_sub(sub_ms).map(|millis| Self { millis })
        }
    }
}

/// Returns the current monotonic [`Instant`].
///
/// ```
/// let t0 = laravel_rt::now();
/// let t1 = laravel_rt::now();
/// assert!(t1 >= t0);
/// ```
#[must_use]
pub fn now() -> Instant {
    Instant::now()
}

/// Error returned when awaiting a [`JoinHandle`] fails.
#[derive(Debug)]
pub struct JoinError {
    cancelled: bool,
    panicked: bool,
    message: String,
}

impl JoinError {
    /// Returns `true` if the task was cancelled before completing.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    /// Returns `true` if the task terminated due to a panic.
    #[must_use]
    pub fn is_panic(&self) -> bool {
        self.panicked
    }
}

impl fmt::Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for JoinError {}

#[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
impl From<tokio::task::JoinError> for JoinError {
    fn from(error: tokio::task::JoinError) -> Self {
        Self {
            cancelled: error.is_cancelled(),
            panicked: error.is_panic(),
            message: error.to_string(),
        }
    }
}

/// An owned permission to join on a spawned task.
pub struct JoinHandle<T> {
    #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
    inner: tokio::task::JoinHandle<T>,
    #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
    _marker: std::marker::PhantomData<T>,
}

impl<T> fmt::Debug for JoinHandle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoinHandle").finish_non_exhaustive()
    }
}

impl<T> JoinHandle<T> {
    /// Aborts the task associated with this handle.
    pub fn abort(&self) {
        #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
        {
            self.inner.abort();
        }
        #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
        {
            unimplemented!("laravel_rt::JoinHandle::abort for runtime-workers is implemented in A1")
        }
    }

    /// Checks whether the task associated with this handle has finished.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
        {
            self.inner.is_finished()
        }
        #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
        {
            unimplemented!("laravel_rt::JoinHandle::is_finished for runtime-workers is implemented in A1")
        }
    }
}

impl<T> Future for JoinHandle<T> {
    type Output = Result<T, JoinError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
        {
            // SAFETY: `JoinHandle` is `Unpin` because `tokio::task::JoinHandle<T>` is `Unpin`.
            let inner = &mut self.get_mut().inner;
            Pin::new(inner).poll(cx).map_err(JoinError::from)
        }
        #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
        {
            let _ = cx;
            unimplemented!("laravel_rt::JoinHandle::poll for runtime-workers is implemented in A1")
        }
    }
}

/// Error returned by [`timeout`] when the deadline elapses before the future completes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Elapsed;

impl fmt::Display for Elapsed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("deadline has elapsed")
    }
}

impl std::error::Error for Elapsed {}

/// Spawns a new asynchronous task, returning a [`JoinHandle`] for it.
///
/// ```
/// # tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
/// let handle = laravel_rt::spawn(async { 21 * 2 });
/// assert_eq!(handle.await.unwrap(), 42);
/// # });
/// ```
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
    {
        JoinHandle {
            inner: tokio::spawn(future),
        }
    }
    #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
    {
        let _ = future;
        unimplemented!("laravel_rt::spawn for runtime-workers is implemented in A1")
    }
}

/// Runs the provided closure on a thread where blocking is acceptable.
///
/// On native targets this delegates to `tokio::task::spawn_blocking`. On single-threaded
/// WebAssembly targets without OS threads, Track A1 defines inline execution semantics.
///
/// ```
/// # tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
/// let handle = laravel_rt::spawn_blocking(|| 10 + 5);
/// assert_eq!(handle.await.unwrap(), 15);
/// # });
/// ```
pub fn spawn_blocking<F, R>(f: F) -> JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    #[cfg(not(target_arch = "wasm32"))]
    {
        JoinHandle {
            inner: tokio::task::spawn_blocking(f),
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = f;
        unimplemented!("laravel_rt::spawn_blocking for wasm targets is implemented in A1")
    }
}

/// Waits until `duration` has elapsed.
///
/// ```
/// # use std::time::Duration;
/// # tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
/// let start = laravel_rt::now();
/// laravel_rt::sleep(Duration::from_millis(10)).await;
/// assert!(start.elapsed() >= Duration::from_millis(5));
/// # });
/// ```
pub async fn sleep(duration: Duration) {
    #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
    {
        tokio::time::sleep(duration).await;
    }
    #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
    {
        let _ = duration;
        unimplemented!("laravel_rt::sleep for runtime-workers is implemented in A1")
    }
}

/// Requires a `Future` to complete before the specified `duration` has elapsed.
///
/// # Errors
///
/// Returns [`Elapsed`] if `duration` elapses before `future` resolves.
///
/// ```
/// # use std::time::Duration;
/// # tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
/// let ok = laravel_rt::timeout(Duration::from_millis(50), async { 7 }).await;
/// assert_eq!(ok, Ok(7));
///
/// let err = laravel_rt::timeout(
///     Duration::from_millis(10),
///     laravel_rt::sleep(Duration::from_secs(5)),
/// )
/// .await;
/// assert!(err.is_err());
/// # });
/// ```
pub async fn timeout<F>(duration: Duration, future: F) -> Result<F::Output, Elapsed>
where
    F: Future,
{
    #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
    {
        tokio::time::timeout(duration, future).await.map_err(|_| Elapsed)
    }
    #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
    {
        let _ = (duration, future);
        unimplemented!("laravel_rt::timeout for runtime-workers is implemented in A1")
    }
}

/// A periodic timer returned by [`interval`].
#[derive(Debug)]
pub struct Interval {
    period: Duration,
    #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
    inner: tokio::time::Interval,
}

impl Interval {
    /// Completes when the next instant in the interval has been reached.
    pub async fn tick(&mut self) -> Instant {
        #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
        {
            let _ = self.inner.tick().await;
            Instant::now()
        }
        #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
        {
            unimplemented!("laravel_rt::Interval::tick for runtime-workers is implemented in A1")
        }
    }

    /// Returns the period of this interval.
    #[must_use]
    pub fn period(&self) -> Duration {
        self.period
    }

    /// Resets the interval to complete one period after the current time.
    pub fn reset(&mut self) {
        #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
        {
            self.inner.reset();
        }
        #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
        {
            unimplemented!("laravel_rt::Interval::reset for runtime-workers is implemented in A1")
        }
    }
}

/// Creates a new [`Interval`] that yields with interval of `period`.
///
/// # Panics
///
/// Panics if `period` is zero.
///
/// ```
/// # use std::time::Duration;
/// # tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
/// let mut iv = laravel_rt::interval(Duration::from_millis(5));
/// assert_eq!(iv.period(), Duration::from_millis(5));
/// let first = iv.tick().await;
/// let second = iv.tick().await;
/// assert!(second >= first);
/// # });
/// ```
#[must_use]
pub fn interval(period: Duration) -> Interval {
    assert!(!period.is_zero(), "interval period must be non-zero");
    #[cfg(not(all(target_arch = "wasm32", not(target_os = "wasi"))))]
    {
        Interval {
            period,
            inner: tokio::time::interval(period),
        }
    }
    #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
    {
        Interval { period }
    }
}
