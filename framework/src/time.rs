//! Dates and times.
//!
//! Whether you're showing when a post was published or checking whether an invitation has
//! expired, you work with dates. This module re-exports [Jiff](https://docs.rs/jiff)'s types,
//! traits, and modules, so applications use Laravel's version without adding the dependency.
//! [`laravel::now()`](crate::now) returns the current time, [`Dates`] adds everyday checks,
//! arithmetic, and formatting, and [`ExactDuration`] and [`Moment`] are the lengths and points in
//! time that framework APIs take and report.
//!
//! ```no_run
//! use laravel::time::{Dates, ToSpan};
//!
//! # fn example() {
//! let expires_at = laravel::now().plus(7.days());
//!
//! let shown = expires_at.format("%B %-d, %Y");
//!
//! assert!(expires_at.is_future());
//! # }
//! ```
//!
//! See [Dates and time](https://github.com/laravel/rust-framework/blob/0.x/docs/time.md).

#[doc(inline)]
pub use laravel_core::time::{
    Dates, Error, ExactDuration, Moment, RoundMode, SignedDuration, SignedDurationRound, Span, SpanArithmetic,
    SpanCompare, SpanFieldwise, SpanRelativeTo, SpanRound, SpanTotal, Timestamp, TimestampArithmetic,
    TimestampDifference, TimestampDisplayWithOffset, TimestampRound, TimestampSeries, ToSpan, Unit, Weekday,
    ZonedDateTime, ZonedDateTimeArithmetic, ZonedDateTimeDifference, ZonedDateTimeRound, ZonedDateTimeSeries,
    ZonedDateTimeWith, civil, fmt, today, tz,
};
