use cronexpr::Crontab;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

pub(super) struct Expression(Vec<Crontab>);

impl Expression {
    pub(super) fn parse(fields: &[String; 5]) -> Result<Self, String> {
        let parse = |fields: &[String; 5]| {
            cronexpr::parse_crontab(&format!("{} UTC", fields.join(" "))).map_err(|error| error.to_string())
        };

        // Separate restricted day fields so wildcard steps retain union semantics...
        if fields[2] != "*" && fields[4] != "*" {
            let mut month_days = fields.clone();
            "*".clone_into(&mut month_days[4]);
            let mut week_days = fields.clone();
            "*".clone_into(&mut week_days[2]);
            Ok(Self(vec![parse(&month_days)?, parse(&week_days)?]))
        } else {
            Ok(Self(vec![parse(fields)?]))
        }
    }

    pub(super) fn matches(&self, timestamp: Timestamp) -> bool {
        let timestamp = cron_timestamp(timestamp);

        self.0
            .iter()
            .any(|expression| expression.matches(timestamp).unwrap_or(false))
    }

    pub(super) fn next(&self, timestamp: Timestamp) -> Option<ZonedDateTime> {
        let timestamp = cron_timestamp(timestamp);
        let next = self
            .0
            .iter()
            .filter_map(|expression| expression.find_next(timestamp).ok())
            .map(|next| next.timestamp().as_nanosecond())
            .min()?;

        Some(Timestamp::from_nanosecond(next).ok()?.to_zoned_datetime(TimeZone::UTC))
    }
}

/// `cronexpr` still takes Jiff 0.2 timestamps, which cover the same range as Jiff 1.0's.
fn cron_timestamp(timestamp: Timestamp) -> cronexpr::jiff::Timestamp {
    cronexpr::jiff::Timestamp::from_nanosecond(timestamp.as_nanosecond()).expect("Jiff 0.2 and 1.0 share a range")
}
