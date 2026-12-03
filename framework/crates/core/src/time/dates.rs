use jiff::civil::{Date, Weekday};
use jiff::fmt::strtime;
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, Unit, ZonedDateTime};

/// Everyday date checks, arithmetic, differences, and formatting, as methods on
/// [`ZonedDateTime`], [`Timestamp`], and [`civil::Date`](Date).
///
/// Comparisons with the present use [`laravel::now()`](crate::now), so tests can move the clock.
///
/// ```
/// use laravel::time::{Dates, ToSpan};
///
/// # laravel::testing::__run(async {
/// # let app = laravel::Application::configure().replace_env(laravel::config::Env::default()).create();
/// # app.scope(async || {
/// let now = laravel::now().timestamp();
/// let expires_at = now.plus(7.days());
///
/// assert!(expires_at.is_future());
/// assert_eq!(now.diff_in_days(&expires_at), 7);
/// assert_eq!(now.minus(3.minutes()).for_humans(), "3 minutes ago");
/// assert_eq!(now.minus(4.minutes()).compact_for_humans(), "4m ago");
/// # }).await;
/// # });
/// ```
///
/// Calendar checks, such as [`is_today`](Self::is_today), use a [`ZonedDateTime`]'s own timezone,
/// and UTC for a [`Timestamp`]. To check the day in a user's timezone, convert the value first, as
/// in `timestamp.in_tz("America/Chicago")?.is_today()`.
///
/// # Panics
///
/// The methods that compare with now, such as [`is_past`](Self::is_past),
/// [`is_today`](Self::is_today), and [`for_humans`](Self::for_humans), panic
/// outside the application, as [`now`](crate::now) does.
pub trait Dates: Sized {
    /// Returns whether the value is before now. A [`civil::Date`](Date) is past once its day ends.
    #[must_use]
    fn is_past(&self) -> bool;

    /// Returns whether the value is after now. A [`civil::Date`](Date) is in the future until its
    /// day starts.
    #[must_use]
    fn is_future(&self) -> bool;

    /// Returns whether the value falls on today's date.
    #[must_use]
    fn is_today(&self) -> bool;

    /// Returns whether the value falls on tomorrow's date.
    #[must_use]
    fn is_tomorrow(&self) -> bool;

    /// Returns whether the value falls on yesterday's date.
    #[must_use]
    fn is_yesterday(&self) -> bool;

    /// Returns whether the value falls on a Saturday or a Sunday.
    #[must_use]
    fn is_weekend(&self) -> bool;

    /// Returns whether the value falls on a day from Monday to Friday.
    #[must_use]
    fn is_weekday(&self) -> bool {
        !self.is_weekend()
    }

    /// Returns whether the value falls on the same date as `other`, in this value's timezone.
    #[must_use]
    fn is_same_day(&self, other: &Self) -> bool;

    /// Returns whether the value is between `start` and `end`, including both.
    #[must_use]
    fn is_between(&self, start: &Self, end: &Self) -> bool;

    /// Returns the value a span later, such as `plus(7.days())` or `plus(1.month().hours(2))`.
    ///
    /// Calendar units follow the calendar, so a month after January 31 is the end of February, and
    /// adding a day keeps the time of day across a daylight saving change. A [`Timestamp`] counts
    /// calendar units in UTC.
    ///
    /// # Panics
    ///
    /// Panics when the result is outside the years -9999 to 9999. For dates from user input, use
    /// `checked_add`, which returns an error instead.
    #[must_use]
    fn plus(&self, span: Span) -> Self;

    /// Returns the value a span earlier, counting units as [`plus`](Self::plus) does.
    ///
    /// # Panics
    ///
    /// Panics when the result is outside the years -9999 to 9999.
    #[must_use]
    fn minus(&self, span: Span) -> Self;

    /// Returns the whole days from this value to `other`, negative when `other` is earlier.
    ///
    /// Days follow the calendar, so a 23-hour day still counts as one.
    #[must_use]
    fn diff_in_days(&self, other: &Self) -> i64;

    /// Returns the whole hours from this value to `other`, negative when `other` is earlier.
    #[must_use]
    fn diff_in_hours(&self, other: &Self) -> i64;

    /// Returns the whole minutes from this value to `other`, negative when `other` is earlier.
    #[must_use]
    fn diff_in_minutes(&self, other: &Self) -> i64;

    /// Returns the whole seconds from this value to `other`, negative when `other` is earlier.
    #[must_use]
    fn diff_in_seconds(&self, other: &Self) -> i64;

    /// Returns how long ago the value was, or how long until it comes, in words, such as
    /// "3 minutes ago", "in 2 hours", or "just now".
    ///
    /// A [`civil::Date`](Date) returns text such as "today", "2 days ago", or "in 1 week". The
    /// `for_humans` template filter returns the same text.
    #[must_use]
    fn for_humans(&self) -> String;

    /// Returns [`for_humans`](Self::for_humans) with an abbreviated unit, such as
    /// "4m ago" or "in 2h". Keeps "just now" and "today" unchanged.
    #[must_use]
    fn compact_for_humans(&self) -> String;

    /// Formats the value with strftime directives, so `format("%B %-d, %Y")` returns
    /// `October 5, 2026`.
    ///
    /// [Jiff's documentation](jiff::fmt::strtime) lists the directives. A [`Timestamp`] formats in
    /// UTC.
    ///
    /// # Panics
    ///
    /// Panics when the format is invalid, or when it asks for something the value doesn't have,
    /// such as a time of day from a date.
    #[must_use]
    fn format(&self, format: &str) -> String;
}

/// Returns today's date in UTC, on the application's clock.
///
/// ```
/// # laravel::testing::__run(async {
/// # let app = laravel::Application::configure().replace_env(laravel::config::Env::default()).create();
/// # app.scope(async || {
/// let today = laravel::time::today();
///
/// assert_eq!(today, laravel::now().date());
/// # }).await;
/// # });
/// ```
///
/// # Panics
///
/// Panics outside the application, as [`now`](crate::now) does.
#[track_caller]
#[must_use]
pub fn today() -> Date {
    crate::now().date()
}

impl Dates for ZonedDateTime {
    #[track_caller]
    fn is_past(&self) -> bool {
        self.timestamp() < crate::now().timestamp()
    }

    #[track_caller]
    fn is_future(&self) -> bool {
        self.timestamp() > crate::now().timestamp()
    }

    #[track_caller]
    fn is_today(&self) -> bool {
        self.date() == local_now(self).date()
    }

    #[track_caller]
    fn is_tomorrow(&self) -> bool {
        self.date().yesterday().is_ok_and(|date| date == local_now(self).date())
    }

    #[track_caller]
    fn is_yesterday(&self) -> bool {
        self.date().tomorrow().is_ok_and(|date| date == local_now(self).date())
    }

    fn is_weekend(&self) -> bool {
        is_weekend(self.weekday())
    }

    fn is_same_day(&self, other: &Self) -> bool {
        self.date() == other.with_time_zone(self.time_zone().clone()).date()
    }

    fn is_between(&self, start: &Self, end: &Self) -> bool {
        (start.timestamp()..=end.timestamp()).contains(&self.timestamp())
    }

    #[track_caller]
    fn plus(&self, span: Span) -> Self {
        self.checked_add(span)
            .unwrap_or_else(|error| out_of_range(self, &error))
    }

    #[track_caller]
    fn minus(&self, span: Span) -> Self {
        self.checked_sub(span)
            .unwrap_or_else(|error| out_of_range(self, &error))
    }

    fn diff_in_days(&self, other: &Self) -> i64 {
        i64::from(between(self, other, Unit::Day).get_days())
    }

    fn diff_in_hours(&self, other: &Self) -> i64 {
        i64::from(between(self, other, Unit::Hour).get_hours())
    }

    fn diff_in_minutes(&self, other: &Self) -> i64 {
        between(self, other, Unit::Minute).get_minutes()
    }

    fn diff_in_seconds(&self, other: &Self) -> i64 {
        between(self, other, Unit::Second).get_seconds()
    }

    #[track_caller]
    fn for_humans(&self) -> String {
        relative(self, &local_now(self), false)
    }

    #[track_caller]
    fn compact_for_humans(&self) -> String {
        relative(self, &local_now(self), true)
    }

    #[track_caller]
    fn format(&self, format: &str) -> String {
        strtime::format(format, self).unwrap_or_else(|error| invalid_format(format, &error))
    }
}

impl Dates for Timestamp {
    #[track_caller]
    fn is_past(&self) -> bool {
        *self < crate::now().timestamp()
    }

    #[track_caller]
    fn is_future(&self) -> bool {
        *self > crate::now().timestamp()
    }

    #[track_caller]
    fn is_today(&self) -> bool {
        utc(self).is_today()
    }

    #[track_caller]
    fn is_tomorrow(&self) -> bool {
        utc(self).is_tomorrow()
    }

    #[track_caller]
    fn is_yesterday(&self) -> bool {
        utc(self).is_yesterday()
    }

    fn is_weekend(&self) -> bool {
        utc(self).is_weekend()
    }

    fn is_same_day(&self, other: &Self) -> bool {
        utc(self).is_same_day(&utc(other))
    }

    fn is_between(&self, start: &Self, end: &Self) -> bool {
        (start..=end).contains(&self)
    }

    #[track_caller]
    fn plus(&self, span: Span) -> Self {
        utc(self).plus(span).timestamp()
    }

    #[track_caller]
    fn minus(&self, span: Span) -> Self {
        utc(self).minus(span).timestamp()
    }

    fn diff_in_days(&self, other: &Self) -> i64 {
        utc(self).diff_in_days(&utc(other))
    }

    fn diff_in_hours(&self, other: &Self) -> i64 {
        utc(self).diff_in_hours(&utc(other))
    }

    fn diff_in_minutes(&self, other: &Self) -> i64 {
        utc(self).diff_in_minutes(&utc(other))
    }

    fn diff_in_seconds(&self, other: &Self) -> i64 {
        utc(self).diff_in_seconds(&utc(other))
    }

    #[track_caller]
    fn for_humans(&self) -> String {
        utc(self).for_humans()
    }

    #[track_caller]
    fn compact_for_humans(&self) -> String {
        utc(self).compact_for_humans()
    }

    #[track_caller]
    fn format(&self, format: &str) -> String {
        utc(self).format(format)
    }
}

impl Dates for Date {
    #[track_caller]
    fn is_past(&self) -> bool {
        *self < today()
    }

    #[track_caller]
    fn is_future(&self) -> bool {
        *self > today()
    }

    #[track_caller]
    fn is_today(&self) -> bool {
        *self == today()
    }

    #[track_caller]
    fn is_tomorrow(&self) -> bool {
        self.yesterday().is_ok_and(|date| date == today())
    }

    #[track_caller]
    fn is_yesterday(&self) -> bool {
        self.tomorrow().is_ok_and(|date| date == today())
    }

    fn is_weekend(&self) -> bool {
        is_weekend(self.weekday())
    }

    fn is_same_day(&self, other: &Self) -> bool {
        self == other
    }

    fn is_between(&self, start: &Self, end: &Self) -> bool {
        (start..=end).contains(&self)
    }

    #[track_caller]
    fn plus(&self, span: Span) -> Self {
        self.checked_add(span)
            .unwrap_or_else(|error| out_of_range(self, &error))
    }

    #[track_caller]
    fn minus(&self, span: Span) -> Self {
        self.checked_sub(span)
            .unwrap_or_else(|error| out_of_range(self, &error))
    }

    fn diff_in_days(&self, other: &Self) -> i64 {
        let span = self
            .until((Unit::Day, *other))
            .expect("the days between two dates fit in a span");

        i64::from(span.get_days())
    }

    fn diff_in_hours(&self, other: &Self) -> i64 {
        self.diff_in_days(other) * 24
    }

    fn diff_in_minutes(&self, other: &Self) -> i64 {
        self.diff_in_hours(other) * 60
    }

    fn diff_in_seconds(&self, other: &Self) -> i64 {
        self.diff_in_minutes(other) * 60
    }

    #[track_caller]
    fn for_humans(&self) -> String {
        relative_date(*self, today(), false)
    }

    #[track_caller]
    fn compact_for_humans(&self) -> String {
        relative_date(*self, today(), true)
    }

    #[track_caller]
    fn format(&self, format: &str) -> String {
        strtime::format(format, *self).unwrap_or_else(|error| invalid_format(format, &error))
    }
}

fn relative_date(date: Date, today: Date, compact: bool) -> String {
    if date == today {
        return "today".to_owned();
    }

    let midnight = |date: Date| {
        date.to_zoned_datetime(TimeZone::UTC)
            .expect("a date has a midnight in UTC")
    };
    relative(&midnight(date), &midnight(today), compact)
}

fn relative(then: &ZonedDateTime, now: &ZonedDateTime, compact: bool) -> String {
    let (earlier, later, future) = if then <= now {
        (then, now, false)
    } else {
        (now, then, true)
    };
    let Ok(span) = earlier.until((Unit::Year, later)) else {
        return String::new();
    };

    let Some((count, unit, short)) = [
        (i64::from(span.get_years()), "year", "y"),
        (i64::from(span.get_months()), "month", "mo"),
        (i64::from(span.get_days() / 7), "week", "w"),
        (i64::from(span.get_days()), "day", "d"),
        (i64::from(span.get_hours()), "hour", "h"),
        (span.get_minutes(), "minute", "m"),
        (span.get_seconds(), "second", "s"),
    ]
    .into_iter()
    .find(|(count, _, _)| *count > 0) else {
        return "just now".to_owned();
    };

    let (space, unit, plural) = if compact {
        ("", short, "")
    } else {
        (" ", unit, if count == 1 { "" } else { "s" })
    };
    if future {
        format!("in {count}{space}{unit}{plural}")
    } else {
        format!("{count}{space}{unit}{plural} ago")
    }
}

#[track_caller]
fn local_now(zoned: &ZonedDateTime) -> ZonedDateTime {
    crate::now().with_time_zone(zoned.time_zone().clone())
}

fn utc(timestamp: &Timestamp) -> ZonedDateTime {
    timestamp.to_zoned_datetime(TimeZone::UTC)
}

const fn is_weekend(weekday: Weekday) -> bool {
    matches!(weekday, Weekday::Saturday | Weekday::Sunday)
}

fn between(from: &ZonedDateTime, to: &ZonedDateTime, largest: Unit) -> Span {
    from.until((largest, &to.with_time_zone(from.time_zone().clone())))
        .expect("the time between two dates fits in a span")
}

#[track_caller]
fn out_of_range(date: &impl std::fmt::Display, error: &jiff::Error) -> ! {
    panic!("the date {date} can't be moved that far: {error}; use `checked_add` for dates near the limits")
}

#[track_caller]
fn invalid_format(format: &str, error: &jiff::Error) -> ! {
    panic!("the date can't be formatted with `{format}`: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> ZonedDateTime {
        text.parse::<Timestamp>().unwrap().to_zoned_datetime(TimeZone::UTC)
    }

    #[test]
    fn relative_times_use_the_largest_whole_unit() {
        let now = at("2026-10-05T12:00:00Z");
        let relative = |then: &ZonedDateTime, now: &ZonedDateTime| relative(then, now, false);

        assert_eq!(relative(&now, &now), "just now");
        assert_eq!(relative(&at("2026-10-05T11:59:59Z"), &now), "1 second ago");
        assert_eq!(relative(&at("2026-10-05T11:57:00Z"), &now), "3 minutes ago");
        assert_eq!(relative(&at("2026-10-05T10:00:00Z"), &now), "2 hours ago");
        assert_eq!(relative(&at("2026-10-04T12:00:00Z"), &now), "1 day ago");
        assert_eq!(relative(&at("2026-09-21T12:00:00Z"), &now), "2 weeks ago");
        assert_eq!(relative(&at("2026-08-05T12:00:00Z"), &now), "2 months ago");
        assert_eq!(relative(&at("2024-10-05T12:00:00Z"), &now), "2 years ago");
        assert_eq!(relative(&at("2026-10-05T14:00:00Z"), &now), "in 2 hours");
    }
}
