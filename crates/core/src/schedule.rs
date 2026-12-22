//! Reading the schedule back: patterns, trips, and which version applies when.

use std::sync::Arc;

use anyhow::Result;
use jiff::{civil::Date, tz::TimeZone};
use rusqlite::{Connection, OptionalExtension, params};

use crate::geo::Shape;
use crate::time::{days_before, local_date, service_day_start};

#[derive(Debug, Clone)]
pub struct PatternStop {
    pub seq: i64,
    pub stop_id: String,
    pub arr: i32,
    pub dep: i32,
    pub along: f64,
}

#[derive(Debug, Clone)]
pub struct Pattern {
    pub id: i64,
    pub stops: Vec<PatternStop>,
    pub shape: Arc<Shape>,
}

impl Pattern {
    pub fn load(conn: &Connection, id: i64) -> Result<Pattern> {
        let blob: Vec<u8> = conn
            .prepare_cached(
                "SELECT s.points FROM patterns p JOIN shapes s ON s.id = p.shape_id WHERE p.id = ?1",
            )?
            .query_row([id], |r| r.get(0))?;
        let stops = conn
            .prepare_cached(
                "SELECT seq, stop_id, arr_secs, dep_secs, along_m FROM pattern_stops
                 WHERE pattern_id = ?1 ORDER BY seq",
            )?
            .query_map([id], |r| {
                Ok(PatternStop {
                    seq: r.get(0)?,
                    stop_id: r.get(1)?,
                    arr: r.get(2)?,
                    dep: r.get(3)?,
                    along: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Pattern { id, stops, shape: Arc::new(Shape::from_blob(&blob)) })
    }

    pub fn duration(&self) -> i32 {
        self.stops.last().map_or(0, |s| s.dep)
    }

    /// Scheduled seconds since the trip's start at a distance along the route.
    pub fn time_at(&self, along: f64) -> f64 {
        let i = self.stops.partition_point(|s| s.along <= along);
        match (i.checked_sub(1).map(|i| &self.stops[i]), self.stops.get(i)) {
            (None, _) => 0.0,
            (Some(a), None) => a.arr as f64,
            (Some(a), Some(b)) => {
                let t = (along - a.along) / (b.along - a.along);
                a.dep as f64 + t * (b.arr - a.dep) as f64
            }
        }
    }

    /// Where the schedule says a vehicle is, `secs` after the trip's start.
    pub fn along_at(&self, secs: f64) -> f64 {
        let i = self.stops.partition_point(|s| (s.arr as f64) <= secs);
        match (i.checked_sub(1).map(|i| &self.stops[i]), self.stops.get(i)) {
            (None, _) => 0.0,
            (Some(a), None) => a.along,
            (Some(a), Some(b)) => {
                let span = (b.arr - a.dep) as f64;
                let t = if span > 0.0 { ((secs - a.dep as f64) / span).clamp(0.0, 1.0) } else { 0.0 };
                a.along + t * (b.along - a.along)
            }
        }
    }

    /// Distance that counts as having served a stop. Vehicles lay over near the
    /// ends of a route, so the first stop means "has left" and the last "is close".
    pub fn trigger(&self, index: usize) -> f64 {
        const END_MARGIN_M: f64 = 60.0;
        let along = self.stops[index].along;
        if index == 0 {
            along + END_MARGIN_M
        } else if index + 1 == self.stops.len() {
            (along - END_MARGIN_M).max(self.stops[index - 1].along + 1.0)
        } else {
            along
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScheduledTrip {
    pub version_id: i64,
    pub trip_id: String,
    pub line: String,
    pub direction: i64,
    pub headsign: String,
    pub pattern_id: i64,
    pub start_secs: i32,
    pub duration: i32,
}

/// The version published most recently that has any service on `date`. Agencies
/// publish the next period's schedule early, so the latest overall may not cover
/// today. They also withdraw schedules by publishing an older one again, so what
/// counts is when a version was last seen, not when it was first stored.
pub fn version_for_date(conn: &Connection, feed_id: i64, date: Date) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached(
            "SELECT id FROM feed_versions v WHERE feed_id = ?1
             AND EXISTS (SELECT 1 FROM service_dates d WHERE d.version_id = v.id AND d.date = ?2)
             ORDER BY last_seen_at DESC, id DESC LIMIT 1",
        )?
        .query_row(params![feed_id, date.to_string()], |r| r.get(0))
        .optional()?)
}

/// The version for `date`, or simply the latest if none covers it.
pub fn version_or_latest(conn: &Connection, feed_id: i64, date: Date) -> Result<Option<i64>> {
    if let Some(v) = version_for_date(conn, feed_id, date)? {
        return Ok(Some(v));
    }
    Ok(conn
        .prepare_cached(
            "SELECT id FROM feed_versions WHERE feed_id = ?1 ORDER BY last_seen_at DESC, id DESC LIMIT 1",
        )?
        .query_row([feed_id], |r| r.get(0))
        .optional()?)
}

/// Work out which day's instance of a trip is running at `now`. A trip that
/// starts at 25:10 belongs to yesterday's service.
pub fn resolve_trip(
    conn: &Connection,
    feed_id: i64,
    tz: &TimeZone,
    trip_id: &str,
    now: i64,
) -> Result<Option<(ScheduledTrip, Date)>> {
    let today = local_date(now, tz)?;
    let mut best: Option<(i64, ScheduledTrip, Date)> = None;
    for offset in [0, 1, -1] {
        let date = days_before(today, offset)?;
        let Some(version) = version_for_date(conn, feed_id, date)? else { continue };
        let trip = conn
            .prepare_cached(
                "SELECT t.line, t.direction, t.headsign, t.pattern_id, t.start_secs, p.duration_secs
                 FROM trips t
                 JOIN patterns p ON p.id = t.pattern_id
                 JOIN service_dates d
                   ON d.version_id = t.version_id AND d.service_id = t.service_id AND d.date = ?3
                 WHERE t.version_id = ?1 AND t.trip_id = ?2",
            )?
            .query_row(params![version, trip_id, date.to_string()], |r| {
                Ok(ScheduledTrip {
                    version_id: version,
                    trip_id: trip_id.into(),
                    line: r.get(0)?,
                    direction: r.get(1)?,
                    headsign: r.get(2)?,
                    pattern_id: r.get(3)?,
                    start_secs: r.get(4)?,
                    duration: r.get(5)?,
                })
            })
            .optional()?;
        let Some(trip) = trip else { continue };
        let start = service_day_start(date, tz)? + trip.start_secs as i64;
        let end = start + trip.duration as i64;
        let distance = (start - now).max(now - end).max(0);
        if best.as_ref().is_none_or(|(d, ..)| distance < *d) {
            best = Some((distance, trip, date));
        }
    }
    Ok(best.map(|(_, trip, date)| (trip, date)))
}

/// Delay per stop as published by the agency; see `agency_predictions.delays`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgencyDelays(Vec<(i64, Option<i32>)>);

impl AgencyDelays {
    /// From (seq, delay) pairs in order; None marks a skipped stop.
    pub fn new(stops: impl IntoIterator<Item = (i64, Option<i32>)>) -> Self {
        let mut out: Vec<(i64, Option<i32>)> = Vec::new();
        for (seq, delay) in stops {
            if out.last().is_none_or(|(_, prev)| *prev != delay) {
                out.push((seq, delay));
            }
        }
        AgencyDelays(out)
    }
    pub fn parse(text: &str) -> Self {
        AgencyDelays(
            text.split(',')
                .filter_map(|part| part.split_once(':'))
                .filter_map(|(seq, d)| Some((seq.parse().ok()?, d.parse().ok())))
                .collect(),
        )
    }
    pub fn encode(&self) -> String {
        self.0
            .iter()
            .map(|(seq, d)| match d {
                Some(d) => format!("{seq}:{d}"),
                None => format!("{seq}:x"),
            })
            .collect::<Vec<_>>()
            .join(",")
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// The next stop the agency expects the vehicle to serve.
    pub fn first_seq(&self) -> Option<i64> {
        self.0.first().map(|s| s.0)
    }
    fn entry(&self, seq: i64) -> Option<Option<i32>> {
        let i = self.0.partition_point(|s| s.0 <= seq);
        i.checked_sub(1).map(|i| self.0[i].1)
    }
    pub fn delay_at(&self, seq: i64) -> Option<i32> {
        self.entry(seq).flatten()
    }
    pub fn is_skipped(&self, seq: i64) -> bool {
        self.entry(seq) == Some(None)
    }
    /// Whether `newer` differs enough to be worth another log row.
    pub fn differs(&self, newer: &AgencyDelays, stops: &[PatternStop], threshold: i32) -> bool {
        self.first_seq() != newer.first_seq()
            || stops.iter().any(|s| match (self.entry(s.seq), newer.entry(s.seq)) {
                (Some(Some(a)), Some(Some(b))) => (a - b).abs() >= threshold,
                (a, b) => a != b,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::Point;

    fn pattern() -> Pattern {
        let shape = Shape::new(vec![Point { lat: 51.0, lon: -114.0 }, Point { lat: 51.02, lon: -114.0 }]);
        let stop = |seq, arr, dep, along| PatternStop { seq, stop_id: seq.to_string(), arr, dep, along };
        Pattern {
            id: 1,
            stops: vec![stop(1, 0, 0, 0.0), stop(2, 100, 160, 1000.0), stop(3, 260, 260, 2000.0)],
            shape: Arc::new(shape),
        }
    }

    #[test]
    fn schedule_interpolation_includes_dwell() {
        let p = pattern();
        assert_eq!(p.time_at(500.0), 50.0);
        assert_eq!(p.time_at(1500.0), 210.0);
        assert_eq!(p.along_at(130.0), 1000.0);
        assert_eq!(p.along_at(210.0), 1500.0);
        assert_eq!(p.along_at(-5.0), 0.0);
        assert_eq!(p.along_at(9999.0), 2000.0);
    }

    #[test]
    fn agency_delays_round_trip() {
        let d = AgencyDelays::new([(4, Some(60)), (5, Some(60)), (6, None), (7, Some(30))]);
        assert_eq!(d.encode(), "4:60,6:x,7:30");
        assert_eq!(AgencyDelays::parse(&d.encode()), d);
        assert_eq!(
            (d.delay_at(3), d.delay_at(5), d.delay_at(6), d.delay_at(9)),
            (None, Some(60), None, Some(30))
        );
        assert!(d.is_skipped(6) && !d.is_skipped(3));
    }
}
