//! GTFS times count seconds from "noon minus 12 hours" on the service date, so
//! they can exceed 24h and stay correct across DST changes.
//!
//! Zones come from the `jiff-tzdb` crate, not the operating system. Keep it
//! updated: Alberta stopped changing its clocks in 2026, and an outdated table
//! puts every bus an hour off.

use anyhow::Result;
use jiff::{Timestamp, ToSpan, civil::Date, tz::TimeZone};

pub fn service_day_start(date: Date, tz: &TimeZone) -> Result<i64> {
    let noon = date.at(12, 0, 0, 0).to_zoned_datetime(tz.clone())?;
    Ok(noon.timestamp().as_second() - 12 * 3600)
}

pub fn local_date(ts: i64, tz: &TimeZone) -> Result<Date> {
    Ok(Timestamp::from_second(ts)?.to_zoned_datetime(tz.clone()).date())
}

pub fn days_before(date: Date, days: i64) -> Result<Date> {
    Ok(date.checked_sub(days.days())?)
}

/// `H:MM:SS`, where hours may exceed 23.
pub fn parse_gtfs_time(text: &str) -> Option<i32> {
    let mut parts = text.trim().splitn(3, ':').map(|p| p.parse::<i32>().ok());
    let (h, m, s) = (parts.next()??, parts.next()??, parts.next()??);
    Some(h * 3600 + m * 60 + s)
}

/// `YYYYMMDD`
pub fn parse_gtfs_date(text: &str) -> Option<Date> {
    let t = text.trim();
    if t.len() != 8 || !t.is_ascii() {
        return None;
    }
    Date::new(t[..4].parse().ok()?, t[4..6].parse().ok()?, t[6..].parse().ok()?).ok()
}

/// Shift `predicted` by whole days to land nearest `scheduled`. Calgary stamps
/// some predictions with the wrong date but the right time of day.
pub fn nearest_day(predicted: i64, scheduled: i64) -> i64 {
    const DAY: i64 = 86_400;
    scheduled + (predicted - scheduled + DAY / 2).rem_euclid(DAY) - DAY / 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_past_midnight() {
        assert_eq!(parse_gtfs_time("25:01:02"), Some(90_062));
        assert_eq!(parse_gtfs_time(" 5:00:00"), Some(18_000));
        assert_eq!(parse_gtfs_time(""), None);
    }

    #[test]
    fn wrong_day_predictions_are_moved() {
        assert_eq!(nearest_day(1_000_000 + 86_400 + 30, 1_000_000), 1_000_030);
        assert_eq!(nearest_day(1_000_000 - 90, 1_000_000), 999_910);
    }

    /// Ottawa's and Montreal's schedules use these.
    #[test]
    fn older_zone_names_are_known() {
        for name in ["Canada/Eastern", "America/Montreal"] {
            TimeZone::get(name).unwrap();
        }
    }

    /// Fails if `jiff-tzdb` predates Alberta's 2026 change.
    #[test]
    fn calgary_is_utc_minus_6_in_december_2026() {
        let tz = TimeZone::get("America/Edmonton").unwrap();
        let start = service_day_start(Date::constant(2026, 12, 21), &tz).unwrap();
        assert_eq!(start, 1_797_832_800); // 2026-12-21T06:00:00Z
    }
}
