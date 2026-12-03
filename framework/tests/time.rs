use laravel::Application;
use laravel::config::Env;
use laravel::time::{ToSpan, ZonedDateTime, civil};

fn app() -> Application {
    Application::configure()
        .replace_env(Env::from_iter([("APP_TIMEZONE", "America/Chicago")]))
        .create()
}

async fn now(app: &Application) -> ZonedDateTime {
    app.scope(async || laravel::now()).await
}

#[tokio::test]
async fn now_is_utc_even_with_a_legacy_timezone_setting_and_zoned_time_travel() {
    let app = app();
    let midnight = civil::date(2026, 10, 5)
        .at(0, 0, 0, 0)
        .in_tz("America/Chicago")
        .unwrap();
    app.travel_to(&midnight);
    let current = now(&app).await;
    assert_eq!(current.time_zone(), &laravel::time::tz::TimeZone::UTC);
    assert_eq!(current.hour(), 5);
    assert_eq!(current.timestamp(), midnight.timestamp());
}

#[tokio::test]
async fn time_travels_by_calendar_units_in_utc() {
    let app = app();
    let end_of_january = civil::date(2026, 1, 31).at(23, 0, 0, 0).in_tz("UTC").unwrap();

    app.travel_to(&end_of_january);
    assert_eq!(now(&app).await, end_of_january);

    app.travel(1.month());
    assert_eq!(now(&app).await.date(), civil::date(2026, 2, 28));

    app.travel(std::time::Duration::from_secs(60 * 60));
    assert_eq!(now(&app).await.date(), civil::date(2026, 3, 1));
}

#[tokio::test]
async fn frozen_time_stands_still_until_it_travels_back() {
    let app = app();

    app.freeze_time();
    let frozen = now(&app).await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert_eq!(now(&app).await, frozen);

    app.travel_back();
    assert!(now(&app).await > frozen);
}

#[tokio::test]
async fn time_freezes_at_the_start_of_the_current_second() {
    let app = app();
    app.travel_to("2026-10-12T12:00:00.9Z".parse::<laravel::time::Timestamp>().unwrap());

    app.freeze_second();

    assert_eq!(now(&app).await.timestamp().to_string(), "2026-10-12T12:00:00Z");
}

#[tokio::test]
async fn time_can_travel_to_the_unix_epoch() {
    let app = app();

    app.travel_to(laravel::time::Timestamp::UNIX_EPOCH);

    assert_eq!(now(&app).await.timestamp(), laravel::time::Timestamp::UNIX_EPOCH);
}

#[test]
#[should_panic(expected = "tests can only travel to times between 1970 and 2554, not 1969-12-31T23:59:59Z")]
fn traveling_before_1970_names_the_time() {
    app().travel_to(laravel::time::Timestamp::from_second(-1).unwrap());
}

mod dates {
    use laravel::time::{Dates, Timestamp, ToSpan, ZonedDateTime, civil};

    use super::app;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn chicago(text: &str) -> ZonedDateTime {
        at(text).in_tz("America/Chicago").unwrap()
    }

    #[tokio::test]
    async fn calendar_checks_use_a_zoned_dates_timezone_and_utc_for_timestamps() {
        let app = app();
        app.travel_to(at("2026-10-05T03:00:00Z"));

        app.scope(async || {
            let evening = at("2026-10-04T23:00:00Z");
            assert!(evening.is_yesterday() && !evening.is_today());
            assert!(chicago("2026-10-04T23:00:00Z").is_today());

            assert!(at("2026-10-06T00:00:00Z").is_tomorrow());
            assert!(chicago("2026-10-06T04:59:59Z").is_tomorrow());
            assert!(!chicago("2026-10-06T05:00:00Z").is_tomorrow());

            assert!(at("2026-10-05T02:59:59Z").is_past() && !at("2026-10-05T02:59:59Z").is_future());
            assert!(at("2026-10-05T03:00:01Z").is_future());
            assert!(!at("2026-10-05T03:00:00Z").is_past() && !at("2026-10-05T03:00:00Z").is_future());

            assert!(chicago("2026-10-05T03:00:00Z").is_weekend());
            assert!(at("2026-10-05T03:00:00Z").is_weekday());

            let today = laravel::time::today();
            assert_eq!(today, civil::date(2026, 10, 5));
            assert!(today.is_today() && !today.is_past() && !today.is_future());
            assert!(civil::date(2026, 10, 4).is_past() && civil::date(2026, 10, 4).is_yesterday());
            assert!(civil::date(2026, 10, 6).is_future() && civil::date(2026, 10, 6).is_tomorrow());
        })
        .await;
    }

    #[test]
    fn same_days_and_ranges_compare_the_moment() {
        let late = chicago("2026-10-05T04:00:00Z");
        assert!(late.is_same_day(&chicago("2026-10-04T06:00:00Z")));
        assert!(!at("2026-10-05T04:00:00Z").is_same_day(&at("2026-10-04T06:00:00Z")));

        let (start, end) = (at("2026-10-01T00:00:00Z"), at("2026-10-31T00:00:00Z"));
        assert!(start.is_between(&start, &end) && end.is_between(&start, &end));
        assert!(!at("2026-10-31T00:00:01Z").is_between(&start, &end));
        assert!(civil::date(2026, 10, 31).is_between(&civil::date(2026, 10, 1), &civil::date(2026, 10, 31)));
    }

    #[test]
    fn plus_and_minus_follow_the_calendar() {
        assert_eq!(at("2026-01-31T09:00:00Z").plus(1.month()), at("2026-02-28T09:00:00Z"));
        assert_eq!(
            at("2026-03-01T09:00:00Z").minus(1.day().hours(2)),
            at("2026-02-28T07:00:00Z")
        );
        assert_eq!(civil::date(2026, 1, 31).plus(1.month()), civil::date(2026, 2, 28));

        // Daylight saving time ends on November 1, so that day is 25 hours long in Chicago...
        let noon = civil::date(2026, 10, 31)
            .at(12, 0, 0, 0)
            .in_tz("America/Chicago")
            .unwrap();
        let next_noon = noon.plus(1.day());
        assert_eq!((next_noon.date(), next_noon.hour()), (civil::date(2026, 11, 1), 12));
        assert_eq!(noon.diff_in_days(&next_noon), 1);
        assert_eq!(noon.diff_in_hours(&next_noon), 25);
        assert_eq!(next_noon.minus(1.day()), noon);
    }

    #[test]
    fn differences_are_whole_units_and_negative_backwards() {
        let start = at("2026-10-05T12:00:00Z");
        let later = at("2026-10-07T11:59:30Z");

        assert_eq!(start.diff_in_days(&later), 1);
        assert_eq!(start.diff_in_hours(&later), 47);
        assert_eq!(start.diff_in_minutes(&later), 47 * 60 + 59);
        assert_eq!(later.diff_in_seconds(&start), -(48 * 3600 - 30));
        assert_eq!(later.diff_in_days(&start), -1);

        let zoned = chicago("2026-10-05T12:00:00Z");
        assert_eq!(zoned.diff_in_minutes(&later.in_tz("Asia/Tokyo").unwrap()), 47 * 60 + 59);
        assert_eq!(civil::date(2026, 10, 7).diff_in_hours(&civil::date(2026, 10, 5)), -48);
    }

    #[tokio::test]
    async fn for_humans_describes_the_time_from_now() {
        let app = app();
        app.travel_to(at("2026-10-05T12:00:00Z"));

        app.scope(async || {
            let now = laravel::now();
            assert_eq!(now.minus(3.minutes()).for_humans(), "3 minutes ago");
            assert_eq!(now.timestamp().plus(7.days()).for_humans(), "in 1 week");
            assert_eq!(now.timestamp().for_humans(), "just now");
            assert_eq!(now.minus(4.minutes().seconds(30)).compact_for_humans(), "4m ago");
            assert_eq!(
                now.timestamp().plus(2.hours().minutes(45)).compact_for_humans(),
                "in 2h"
            );
            assert_eq!(now.plus(500.milliseconds()).compact_for_humans(), "just now");

            let today = laravel::time::today();
            assert_eq!(today.for_humans(), "today");
            assert_eq!(today.minus(1.day()).for_humans(), "1 day ago");
            assert_eq!(today.plus(15.days()).for_humans(), "in 2 weeks");
            assert_eq!(today.compact_for_humans(), "today");
            assert_eq!(today.minus(1.month()).compact_for_humans(), "1mo ago");
        })
        .await;
    }

    #[test]
    fn format_uses_strftime_and_utc_for_timestamps() {
        let moment = at("2026-10-05T19:30:00Z");

        assert_eq!(moment.format("%B %-d, %Y %H:%M %Z"), "October 5, 2026 19:30 UTC");
        assert_eq!(moment.in_tz("America/Chicago").unwrap().format("%-I:%M %p"), "2:30 PM");
        assert_eq!(civil::date(2026, 10, 5).format("%A"), "Monday");
    }

    #[test]
    #[should_panic(expected = "can't be moved that far")]
    fn moving_past_the_supported_years_panics() {
        let _ = Timestamp::MAX.plus(1.day());
    }

    #[test]
    #[should_panic(expected = "the date can't be formatted with `%H`")]
    fn formatting_a_time_of_day_from_a_date_panics() {
        let _ = civil::date(2026, 10, 5).format("%H");
    }
}
