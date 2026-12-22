//! Turns raw vehicle positions and trip updates into runs, positions along the
//! route, delays, and stop arrival times.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::Result;
use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension, params};
use spork_core::config::FeedConfig;
use spork_core::db;
use spork_core::geo::Point;
use spork_core::realtime::{Feed, StopTimeUpdate, TripDescriptor};
use spork_core::schedule::{AgencyDelays, Pattern, resolve_trip};
use spork_core::time::{local_date, nearest_day, service_day_start};

use crate::fetch::plausible;

/// Farther than this from its route, a vehicle is on a detour or mis-assigned.
const MAX_OFF_ROUTE_M: f64 = 100.0;
/// Arrival times are interpolated between reports at most this far apart.
const MAX_GAP_SECS: i64 = 300;
const MAX_SPEED_MPS: f64 = 35.0;
/// Smaller displacements are GPS noise.
const MOVED_M: f64 = 40.0;
/// A parked vehicle is logged this often instead of every poll.
const PARKED_LOG_SECS: i64 = 120;
/// Agency predictions are logged when some stop moves by at least this much.
const PREDICTION_LOG_SECS: i32 = 30;
/// Predictions further than this from the schedule are treated as errors.
const MAX_DELAY_SECS: i64 = 3 * 3600;
/// Forget a run this long after its scheduled end, so that the same trip id
/// tomorrow is recognised as a new run.
const FORGET_AFTER_SECS: i64 = 6 * 3600;

const SKIPPED: i32 = 1;
const NO_DATA: i32 = 2;
const CANCELED: i32 = 3;

struct Fix {
    ts: i64,
    point: Point,
    along: Option<f64>,
}

struct Run {
    id: i64,
    pattern: Option<Arc<Pattern>>,
    /// Unix time of the scheduled start.
    start: i64,
    expires: i64,
    fix: Option<Fix>,
    logged_at: i64,
    /// Where and when the vehicle last clearly moved.
    settled: Option<(Point, i64)>,
    delay: Option<i32>,
    agency_logged: AgencyDelays,
    agency: AgencyDelays,
    agency_ts: i64,
}

pub struct Tracker {
    pub feed_id: i64,
    config: FeedConfig,
    tz: Option<TimeZone>,
    runs: HashMap<String, Run>,
    patterns: HashMap<i64, Arc<Pattern>>,
}

impl Tracker {
    pub fn new(feed_id: i64, config: FeedConfig) -> Self {
        Tracker { feed_id, config, tz: None, runs: HashMap::new(), patterns: HashMap::new() }
    }

    /// False until a schedule has been loaded; nothing can be interpreted before.
    fn ready(&mut self, conn: &Connection, now: i64) -> Result<bool> {
        if self.tz.is_none() {
            self.tz = db::feed_timezone(conn, self.feed_id)?;
        }
        self.runs.retain(|_, run| run.expires > now);
        if self.runs.is_empty() {
            self.patterns.clear();
        }
        Ok(self.tz.is_some())
    }

    fn pattern(&mut self, conn: &Connection, id: i64) -> Result<Arc<Pattern>> {
        if let Some(p) = self.patterns.get(&id) {
            return Ok(p.clone());
        }
        let pattern = Arc::new(Pattern::load(conn, id)?);
        self.patterns.insert(id, pattern.clone());
        Ok(pattern)
    }

    /// Finds or creates the run for a trip, restoring its state after a restart.
    fn run(&mut self, conn: &Connection, trip: &TripDescriptor, trip_id: &str, now: i64) -> Result<&mut Run> {
        if !self.runs.contains_key(trip_id) {
            let run = self.load_run(conn, trip, trip_id, now)?;
            self.runs.insert(trip_id.to_string(), run);
        }
        Ok(self.runs.get_mut(trip_id).expect("just inserted"))
    }

    fn load_run(&mut self, conn: &Connection, trip: &TripDescriptor, trip_id: &str, now: i64) -> Result<Run> {
        let tz = self.tz.clone().expect("checked by ready()");
        let line = trip.route_id.as_deref().map(|r| self.config.line_key(r).to_string());
        let resolved = resolve_trip(conn, self.feed_id, &tz, trip_id, now)?;
        let date = match &resolved {
            Some((_, date)) => *date,
            None => local_date(now, &tz)?,
        };
        let day_start = service_day_start(date, &tz)?;
        let sched = resolved.map(|r| r.0);
        let s = sched.as_ref();
        conn.prepare_cached(
            "INSERT INTO runs (feed_id, service_date, trip_id, version_id, line, direction, headsign,
                               pattern_id, start_secs, day_start, last_seen)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT DO NOTHING",
        )?
        .execute(params![
            self.feed_id,
            date.to_string(),
            trip_id,
            s.map(|s| s.version_id),
            s.map(|s| s.line.clone()).or(line),
            s.map(|s| s.direction),
            s.map(|s| &s.headsign),
            s.map(|s| s.pattern_id),
            s.map(|s| s.start_secs),
            day_start,
            now
        ])?;
        // Read back rather than trust `sched`: the run may predate a restart and
        // belong to an earlier schedule version.
        let (id, pattern_id, start_secs, fix, delay, moved_at) = conn
            .prepare_cached(
                "SELECT id, pattern_id, start_secs, pos_ts, lat, lon, along_m, delay, moved_at FROM runs
                 WHERE feed_id = ?1 AND service_date = ?2 AND trip_id = ?3",
            )?
            .query_row(params![self.feed_id, date.to_string(), trip_id], |r| {
                let fix = match (r.get(3)?, r.get(4)?, r.get(5)?) {
                    (Some(ts), Some(lat), Some(lon)) => {
                        Some(Fix { ts, point: Point { lat, lon }, along: r.get(6)? })
                    }
                    _ => None,
                };
                let ids: (i64, Option<i64>, Option<i64>) = (r.get(0)?, r.get(1)?, r.get(2)?);
                Ok((ids.0, ids.1, ids.2, fix, r.get(7)?, r.get::<_, Option<i64>>(8)?))
            })?;
        let agency: Option<(i64, String)> = conn
            .prepare_cached(
                "SELECT ts, delays FROM agency_predictions WHERE run_id = ?1 ORDER BY ts DESC LIMIT 1",
            )?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let (agency_ts, agency) =
            agency.map_or((0, AgencyDelays::default()), |(ts, text)| (ts, AgencyDelays::parse(&text)));
        let pattern = pattern_id.map(|p| self.pattern(conn, p)).transpose()?;
        let start = day_start + start_secs.unwrap_or(0);
        let end = match &pattern {
            Some(p) => start + p.duration() as i64,
            None => now,
        };
        Ok(Run {
            id,
            pattern,
            start,
            expires: end.max(now) + FORGET_AFTER_SECS,
            logged_at: fix.as_ref().map_or(0, |f| f.ts),
            settled: fix.as_ref().map(|f| f.point).zip(moved_at),
            fix,
            delay,
            agency_logged: agency.clone(),
            agency,
            agency_ts,
        })
    }

    pub fn vehicles(&mut self, conn: &Connection, feed: &Feed, feed_ts: i64) -> Result<()> {
        if !self.ready(conn, feed_ts)? {
            return Ok(());
        }
        for entity in &feed.entities {
            let Some(vehicle) = &entity.vehicle else { continue };
            let Some(position) = &vehicle.position else { continue };
            let point = Point { lat: position.latitude as f64, lon: position.longitude as f64 };
            if !point.is_plausible() {
                continue;
            }
            // Calgary fills in garbage for most vehicle timestamps.
            let ts = vehicle
                .timestamp
                .and_then(|t| i64::try_from(t).ok())
                .filter(|&t| plausible(t, feed_ts))
                .unwrap_or(feed_ts);
            let descriptor = vehicle.vehicle.as_ref();
            let by_label = self.config.unit_number_in_label;
            let vehicle_id = descriptor.and_then(|v| {
                let (id, label) = (v.id.as_deref(), v.label.as_deref());
                if by_label { label.or(id) } else { id.or(label) }
            });
            let trip = vehicle.trip.clone().unwrap_or_default();
            let trip_id = match (&trip.trip_id, vehicle_id) {
                (Some(id), _) if !id.is_empty() => id.clone(),
                (_, Some(v)) => format!("vehicle:{v}"), // not in service
                _ => continue,
            };
            self.run(conn, &trip, &trip_id, ts)?.moved(conn, ts, point, vehicle_id)?;
        }
        Ok(())
    }

    pub fn trip_updates(&mut self, conn: &Connection, feed: &Feed, feed_ts: i64) -> Result<()> {
        if !self.ready(conn, feed_ts)? {
            return Ok(());
        }
        let mut present = HashSet::new();
        for entity in &feed.entities {
            let Some(update) = &entity.trip_update else { continue };
            let Some(trip) = &update.trip else { continue };
            let Some(trip_id) = trip.trip_id.as_deref().filter(|t| !t.is_empty()) else { continue };
            let cancelled = trip.schedule_relationship == Some(CANCELED);
            self.run(conn, trip, trip_id, feed_ts)?.predicted(
                conn,
                feed_ts,
                cancelled,
                &update.stop_time_update,
            )?;
            present.insert(trip_id);
        }
        if feed.complete {
            for (_, run) in self.runs.iter_mut().filter(|(id, _)| !present.contains(id.as_str())) {
                run.agency_served(conn, i64::MAX, feed_ts)?;
                run.agency = AgencyDelays::default();
            }
        }
        Ok(())
    }
}

impl Run {
    fn moved(&mut self, conn: &Connection, ts: i64, point: Point, vehicle_id: Option<&str>) -> Result<()> {
        if self.fix.as_ref().is_some_and(|f| f.ts >= ts) {
            return Ok(());
        }
        let along = self.pattern.as_ref().and_then(|p| locate(p, self.start, self.fix.as_ref(), ts, point));
        if let (Some(pattern), Some(along)) = (self.pattern.clone(), along) {
            let last = pattern.stops.len() - 1;
            if along < pattern.trigger(0) {
                self.delay = Some((ts - self.start).max(0) as i32); // waiting to depart
            } else if along < pattern.trigger(last) || self.delay.is_none() {
                self.delay = Some((ts - self.start - pattern.time_at(along).round() as i64) as i32);
            } // else: arrived, so the final delay stands
            self.gps_served(conn, &pattern, ts, along)?;
        }
        if self.settled.is_none_or(|(p, _)| p.distance(&point) > MOVED_M) {
            self.settled = Some((point, ts));
        }
        let parked = self.fix.as_ref().is_some_and(|f| f.point == point);
        if !parked || ts - self.logged_at >= PARKED_LOG_SECS {
            conn.prepare_cached("INSERT OR IGNORE INTO positions VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?
                .execute(params![self.id, ts, point.lat, point.lon, along, self.delay, vehicle_id])?;
            self.logged_at = ts;
        }
        conn.prepare_cached(
            "UPDATE runs SET vehicle_id = ?2, last_seen = max(last_seen, ?3), pos_ts = ?3,
                             lat = ?4, lon = ?5, along_m = ?6, delay = ?7, moved_at = ?8
             WHERE id = ?1",
        )?
        .execute(params![
            self.id,
            vehicle_id,
            ts,
            point.lat,
            point.lon,
            along,
            self.delay,
            self.settled.map(|s| s.1)
        ])?;
        self.fix = Some(Fix { ts, point, along });
        Ok(())
    }

    /// Record the stops passed since the previous fix.
    fn gps_served(&self, conn: &Connection, pattern: &Pattern, ts: i64, along: f64) -> Result<()> {
        let Some(Fix { ts: from_ts, along: Some(from), .. }) = self.fix else { return Ok(()) };
        let (dt, moved) = (ts - from_ts, along - from);
        if moved <= 0.0 || dt > MAX_GAP_SECS || moved > dt as f64 * MAX_SPEED_MPS + 200.0 {
            return Ok(());
        }
        for (i, stop) in pattern.stops.iter().enumerate() {
            let trigger = pattern.trigger(i);
            if from < trigger && trigger <= along {
                let at = from_ts + (dt as f64 * (trigger - from) / moved).round() as i64;
                let sched = self.start + if i == 0 { stop.dep } else { stop.arr } as i64;
                self.log_stop(conn, stop.seq, &stop.stop_id, sched, at, "gps")?;
            }
        }
        Ok(())
    }

    fn log_stop(
        &self,
        conn: &Connection,
        seq: i64,
        stop: &str,
        sched: i64,
        ts: i64,
        source: &str,
    ) -> Result<()> {
        conn.prepare_cached("INSERT OR REPLACE INTO stop_events VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?
            .execute(params![self.id, seq, stop, sched, ts, source])?;
        Ok(())
    }

    fn predicted(
        &mut self,
        conn: &Connection,
        now: i64,
        cancelled: bool,
        updates: &[StopTimeUpdate],
    ) -> Result<()> {
        if let Some(pattern) = self.pattern.clone() {
            let delays = read_delays(&pattern, self.start, now, updates);
            if let Some(first) = delays.first_seq() {
                self.agency_served(conn, first, now)?;
            }
            if !delays.is_empty() && self.agency_logged.differs(&delays, &pattern.stops, PREDICTION_LOG_SECS)
            {
                conn.prepare_cached("INSERT OR REPLACE INTO agency_predictions VALUES (?1, ?2, ?3)")?
                    .execute(params![self.id, now, delays.encode()])?;
                self.agency_logged = delays.clone();
            }
            // Trains have no positions, so the agency's figure is all there is.
            if self.fix.is_none() {
                self.delay = delays.first_seq().and_then(|seq| delays.delay_at(seq));
            }
            self.agency = delays;
            self.agency_ts = now;
        }
        conn.prepare_cached(
            "UPDATE runs SET last_seen = max(last_seen, ?2), cancelled = ?3, delay = ?4 WHERE id = ?1",
        )?
        .execute(params![self.id, now, cancelled, self.delay])?;
        Ok(())
    }

    /// For runs without GPS: stops that dropped off the front of the agency's
    /// list were served at about their last predicted time.
    fn agency_served(&self, conn: &Connection, next_seq: i64, now: i64) -> Result<()> {
        let (Some(pattern), None) = (&self.pattern, &self.fix) else { return Ok(()) };
        let Some(first) = self.agency.first_seq() else { return Ok(()) };
        if now - self.agency_ts > MAX_GAP_SECS {
            return Ok(());
        }
        for (i, stop) in pattern.stops.iter().enumerate() {
            if stop.seq < first || stop.seq >= next_seq {
                continue;
            }
            let Some(delay) = self.agency.delay_at(stop.seq) else { continue };
            let sched = self.start + if i == 0 { stop.dep } else { stop.arr } as i64;
            let at = sched + delay as i64;
            if at <= now + 60 {
                self.log_stop(conn, stop.seq, &stop.stop_id, sched, at.min(now), "agency")?;
            }
        }
        Ok(())
    }
}

/// Position along the route, preferring places consistent with the previous fix
/// or, failing that, with the schedule.
fn locate(pattern: &Pattern, start: i64, last: Option<&Fix>, ts: i64, point: Point) -> Option<f64> {
    let on_route = |p: &spork_core::geo::Projection| p.off <= MAX_OFF_ROUTE_M;
    if let Some(Fix { ts: from_ts, along: Some(from), .. }) = last
        && ts - from_ts <= 3 * MAX_GAP_SECS
    {
        let reach = (ts - from_ts) as f64 * MAX_SPEED_MPS + 150.0;
        let found = pattern.shape.locate(point, |d| {
            let ahead = d - from;
            if ahead < -30.0 {
                -ahead * 0.3
            } else if ahead > reach {
                50.0 + (ahead - reach) * 0.5
            } else {
                ahead.max(0.0) * 0.005
            }
        });
        if let Some(p) = found.filter(on_route) {
            // GPS jitter while stopped shouldn't move the vehicle backwards.
            let jitter = p.along < *from && from - p.along < 50.0;
            return Some(if jitter { *from } else { p.along });
        }
    }
    let expected = pattern.along_at((ts - start) as f64);
    pattern.shape.locate(point, |d| (d - expected).abs() * 0.02).filter(on_route).map(|p| p.along)
}

fn read_delays(pattern: &Pattern, start: i64, now: i64, updates: &[StopTimeUpdate]) -> AgencyDelays {
    let mut out = Vec::new();
    for u in updates {
        let stop = pattern.stops.iter().find(|s| match u.stop_sequence {
            Some(seq) => s.seq == seq as i64,
            None => Some(&s.stop_id) == u.stop_id.as_ref(),
        });
        let Some(stop) = stop else { continue };
        if u.schedule_relationship == Some(SKIPPED) {
            out.push((stop.seq, None));
            continue;
        }
        if u.schedule_relationship == Some(NO_DATA) {
            continue;
        }
        let delay = |event: Option<&spork_core::realtime::StopTimeEvent>, sched: i32| {
            let event = event?;
            let sched = start + sched as i64;
            let delay = match event.time.filter(|&t| t > 0) {
                Some(t) => nearest_day(t, sched) - sched,
                None => event.delay? as i64,
            };
            (delay.abs() <= MAX_DELAY_SECS).then_some(delay)
        };
        let arrival = delay(u.arrival.as_ref(), stop.arr);
        let departure = delay(u.departure.as_ref(), stop.dep);
        // Once a vehicle is standing at a stop, only its departure is a prediction.
        let arrived = arrival.is_some_and(|d| start + stop.arr as i64 + d < now - 60);
        let first = pattern.stops.first().is_some_and(|s| s.seq == stop.seq);
        let chosen = if arrived || first { departure.or(arrival) } else { arrival.or(departure) };
        if let Some(delay) = chosen {
            out.push((stop.seq, Some(delay as i32)));
        }
    }
    AgencyDelays::new(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spork_core::geo::Shape;
    use spork_core::realtime::StopTimeEvent;
    use spork_core::schedule::PatternStop;

    const START: i64 = 1_000_000;

    /// A straight 3 km route north with stops each kilometre, 100 s apart.
    fn setup() -> (Connection, Run) {
        let conn = db::open_in_memory().unwrap();
        conn.execute_batch("INSERT INTO feeds (id, key, name) VALUES (1, 't', 'T');
            INSERT INTO runs (id, feed_id, service_date, trip_id, day_start, last_seen) VALUES (1, 1, 'd', 't', 0, 0);").unwrap();
        let shape = Shape::new(vec![at(0.0), at(3000.0)]);
        let stops = (0..4)
            .map(|i| PatternStop {
                seq: i + 1,
                stop_id: format!("s{i}"),
                arr: i as i32 * 100,
                dep: i as i32 * 100,
                along: i as f64 * 1000.0,
            })
            .collect();
        let run = Run {
            id: 1,
            pattern: Some(Arc::new(Pattern { id: 1, stops, shape: Arc::new(shape) })),
            start: START,
            expires: i64::MAX,
            fix: None,
            logged_at: 0,
            settled: None,
            delay: None,
            agency_logged: AgencyDelays::default(),
            agency: AgencyDelays::default(),
            agency_ts: 0,
        };
        (conn, run)
    }

    fn at(m: f64) -> Point {
        Point { lat: 51.0 + m / 111_195.0, lon: -114.0 }
    }

    fn events(conn: &Connection) -> Vec<(i64, i64)> {
        let mut q = conn.prepare("SELECT seq, ts - sched_ts FROM stop_events ORDER BY seq").unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
    }

    #[test]
    fn stop_times_come_from_interpolating_positions() {
        let (conn, mut run) = setup();
        run.moved(&conn, START + 60, at(0.0), None).unwrap();
        assert_eq!(run.delay, Some(60));
        run.moved(&conn, START + 140, at(500.0), None).unwrap();
        assert_eq!(run.delay, Some(90));
        run.moved(&conn, START + 240, at(1500.0), None).unwrap();
        run.moved(&conn, START + 390, at(2980.0), None).unwrap();
        let events = events(&conn);
        assert_eq!(events.iter().map(|e| e.0).collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert_eq!(events[1].1, 90);
    }

    #[test]
    fn a_long_gap_yields_no_invented_stop_times() {
        let (conn, mut run) = setup();
        run.moved(&conn, START, at(200.0), None).unwrap();
        run.moved(&conn, START + 1000, at(2500.0), None).unwrap();
        assert!(events(&conn).is_empty());
    }

    #[test]
    fn off_route_positions_have_no_delay_or_distance() {
        let (_, run) = setup();
        let away = Point { lat: 51.01, lon: -113.99 };
        assert_eq!(locate(run.pattern.as_ref().unwrap(), START, None, START, away), None);
    }

    fn update(seq: u32, time: i64) -> StopTimeUpdate {
        StopTimeUpdate {
            stop_sequence: Some(seq),
            arrival: Some(StopTimeEvent { time: Some(time), delay: None }),
            ..Default::default()
        }
    }

    #[test]
    fn trains_get_stop_times_from_the_agency() {
        let (conn, mut run) = setup();
        // Stamped a day late, as Calgary sometimes does.
        let day = 86_400;
        run.predicted(
            &conn,
            START + 110,
            false,
            &[update(2, START + 120 + day), update(3, START + 220 + day)],
        )
        .unwrap();
        assert_eq!(run.delay, Some(20));
        run.predicted(&conn, START + 140, false, &[update(3, START + 230 + day)]).unwrap();
        assert_eq!(events(&conn), [(2, 20)]);
        assert_eq!(run.delay, Some(30));
    }
}
