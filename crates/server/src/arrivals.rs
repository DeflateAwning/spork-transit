//! Applies the prediction model to real runs and stops.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jiff::civil::Date;
use rusqlite::params;
use serde::Serialize;
use spork_core::predict::{Anchor, DayKind, PastTrip, Query, estimate};
use spork_core::schedule::{Pattern, version_for_date};
use spork_core::time::{days_before, service_day_start};

use crate::live::{Run, latest_agency};
use crate::state::{ApiResult, Ctx};

const HISTORY_DAYS: i64 = 45;
const CACHE_FOR: Duration = Duration::from_secs(300);
/// Observations this far out are bad matches, not delays.
const MAX_DELAY_SECS: i64 = 2 * 3600;

type HistoryKey = (String, i64, i64);
type Cached = (Instant, Arc<Vec<(i64, PastTrip)>>);

#[derive(Default)]
pub struct HistoryCache(Mutex<HashMap<HistoryKey, Cached>>);

/// Past trips on a line around an hour of the day, with their run ids.
fn history(ctx: &Ctx, line: &str, direction: i64, start_secs: i64) -> ApiResult<Arc<Vec<(i64, PastTrip)>>> {
    let hour = start_secs / 3600;
    let key = (line.to_string(), direction, hour);
    let cache = &ctx.feed.history.0;
    if let Some((at, trips)) = cache.lock().expect("history lock").get(&key)
        && at.elapsed() < CACHE_FOR
    {
        return Ok(trips.clone());
    }
    let since = days_before(ctx.today, HISTORY_DAYS)?.to_string();
    let mut query = ctx.conn.prepare_cached(
        "SELECT r.id, r.service_date, r.start_secs, e.stop_id, e.ts - e.sched_ts
         FROM runs r JOIN stop_events e ON e.run_id = r.id
         WHERE r.feed_id = ?1 AND r.line = ?2 AND r.direction = ?3 AND r.service_date >= ?4
           AND r.start_secs BETWEEN ?5 AND ?6
         ORDER BY r.id",
    )?;
    let mut rows =
        query.query(params![ctx.feed.id, line, direction, since, hour * 3600 - 5400, hour * 3600 + 9000])?;
    let mut trips: Vec<(i64, PastTrip)> = Vec::new();
    while let Some(r) = rows.next()? {
        let (id, delay): (i64, i64) = (r.get(0)?, r.get(4)?);
        if delay.abs() > MAX_DELAY_SECS {
            continue;
        }
        if trips.last().is_none_or(|(last, _)| *last != id) {
            let date: Date = r.get::<_, String>(1)?.parse()?;
            trips.push((
                id,
                PastTrip {
                    days_ago: ctx.today.duration_since(date).as_hours() as f64 / 24.0,
                    day_kind: DayKind::of(date),
                    start_secs: r.get(2)?,
                    delays: HashMap::new(),
                },
            ));
        }
        let trip = &mut trips.last_mut().expect("just pushed").1;
        trip.delays.insert(r.get(3)?, delay as i32);
    }
    let trips = Arc::new(trips);
    let mut cache = cache.lock().expect("history lock");
    if cache.len() > 500 {
        cache.retain(|_, (at, _)| at.elapsed() < CACHE_FOR);
    }
    cache.insert(key, (Instant::now(), trips.clone()));
    Ok(trips)
}

/// Absolute arrival times: the likeliest, and an 80% range.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Forecast {
    pub early: i64,
    pub likely: i64,
    pub late: i64,
    pub agency: Option<i64>,
    pub evidence: f64,
}

#[derive(Debug, Clone, Default)]
pub struct StopForecast {
    pub forecast: Option<Forecast>,
    pub passed: bool,
    pub skipped: bool,
}

/// Stop sequence -> when it was served.
pub fn served(ctx: &Ctx, run: i64) -> ApiResult<HashMap<i64, i64>> {
    Ok(ctx
        .conn
        .prepare_cached("SELECT seq, ts FROM stop_events WHERE run_id = ?1")?
        .query_map([run], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

/// One entry per stop of the pattern.
pub fn forecast_run(ctx: &Ctx, run: &Run, pattern: &Pattern) -> ApiResult<Vec<StopForecast>> {
    let agency = latest_agency(ctx, run.id)?.unwrap_or_default();
    let has_gps = run.pos_ts.is_some();
    // How many stops are behind the vehicle.
    let passed = if has_gps {
        match run.along {
            Some(along) => (0..pattern.stops.len()).take_while(|&i| pattern.trigger(i) <= along).count(),
            // Off route: go by the last stop known to have been served.
            None => {
                let done = served(ctx, run.id)?;
                pattern.stops.iter().rposition(|s| done.contains_key(&s.seq)).map_or(0, |i| i + 1)
            }
        }
    } else {
        let next = agency.first_seq().unwrap_or(i64::MIN);
        pattern.stops.iter().take_while(|s| s.seq < next).count()
    };
    let finished = run.start() + pattern.duration() as i64 + run.delay.unwrap_or(0) as i64;
    let gone = ctx.now - run.last_seen > 1800 && ctx.now > finished;
    let anchor = passed.checked_sub(1).zip(run.delay).map(|(i, delay)| Anchor {
        stop_id: &pattern.stops[i].stop_id,
        delay,
        age_secs: (ctx.now - run.pos_ts.unwrap_or(run.last_seen)).max(0) as f64,
    });
    let line = run.line.as_deref().unwrap_or("");
    let direction = run.direction.unwrap_or(0);
    let date: Date = run.date.parse()?;
    let history = history(ctx, line, direction, run.start_secs)?;
    let past: Vec<PastTrip> =
        history.iter().filter(|(id, _)| *id != run.id).map(|(_, t)| t.clone()).collect();

    let mut out = Vec::with_capacity(pattern.stops.len());
    let mut floor = [ctx.now; 3];
    for (i, stop) in pattern.stops.iter().enumerate() {
        let skipped = run.cancelled || agency.is_skipped(stop.seq);
        if i < passed || gone || skipped {
            out.push(StopForecast { forecast: None, passed: i < passed || gone, skipped });
            continue;
        }
        let sched = run.start() + if i == 0 { stop.dep } else { stop.arr } as i64;
        let agency_delay = agency.delay_at(stop.seq);
        let e = estimate(
            &Query {
                stop_id: &stop.stop_id,
                day_kind: DayKind::of(date),
                start_secs: run.start_secs as i32,
                anchor,
                agency_delay,
                horizon_secs: (sched + run.delay.unwrap_or(0) as i64 - ctx.now) as f64,
            },
            &past,
        );
        // Not in the past, and never before the previous stop.
        for (f, p) in floor.iter_mut().zip([e.p10, e.p50, e.p90]) {
            *f = (*f).max(sched + p as i64);
        }
        out.push(StopForecast {
            forecast: Some(Forecast {
                early: floor[0],
                likely: floor[1],
                late: floor[2],
                agency: agency_delay.map(|d| sched + d as i64),
                evidence: (e.evidence * 10.0).round() / 10.0,
            }),
            passed: false,
            skipped: false,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize)]
pub struct Departure {
    pub stop: String,
    pub line: String,
    pub headsign: String,
    pub direction: i64,
    /// Present once the trip shows up in real-time data.
    pub run: Option<i64>,
    pub scheduled: i64,
    pub forecast: Option<Forecast>,
    pub delay: Option<i32>,
    pub cancelled: bool,
    /// Whether the vehicle itself is reporting its position.
    pub tracked: bool,
}

/// Upcoming departures from the given stops, soonest first. `limit_per_line`
/// bounds the work: only that many are forecast per stop, line and direction.
pub fn departures(
    ctx: &Ctx,
    stop_ids: &[&str],
    horizon_secs: i64,
    limit_per_line: usize,
) -> ApiResult<Vec<Departure>> {
    const MAX_LATE_SECS: i64 = 3600;
    struct Row {
        dep: Departure,
        pattern_id: i64,
        seq: i64,
        start_secs: i64,
        date: Date,
        day_start: i64,
    }
    let mut rows = Vec::new();
    for days in [1, 0] {
        let date = days_before(ctx.today, days)?;
        let Some(version) = version_for_date(ctx.conn, ctx.feed.id, date)? else { continue };
        let day_start = service_day_start(date, &ctx.tz)?;
        let mut query = ctx.conn.prepare_cached(
            "SELECT t.line, t.headsign, t.direction, t.start_secs, t.pattern_id, ps.seq, ps.dep_secs, r.id
             FROM pattern_stops ps
             CROSS JOIN trips t ON t.version_id = ?1 AND t.pattern_id = ps.pattern_id
                 AND t.start_secs BETWEEN ?4 - ps.dep_secs AND ?5 - ps.dep_secs
             CROSS JOIN service_dates d
                 ON d.version_id = ?1 AND d.date = ?2 AND d.service_id = t.service_id
             LEFT JOIN runs r ON r.feed_id = ?6 AND r.service_date = ?2 AND r.trip_id = t.trip_id
             WHERE ps.stop_id = ?3",
        )?;
        for &stop in stop_ids {
            let from = ctx.now - day_start - MAX_LATE_SECS;
            let to = ctx.now - day_start + horizon_secs;
            let found =
                query.query_map(params![version, date.to_string(), stop, from, to, ctx.feed.id], |r| {
                    let start_secs: i64 = r.get(3)?;
                    Ok(Row {
                        dep: Departure {
                            stop: stop.to_string(),
                            line: r.get(0)?,
                            headsign: r.get(1)?,
                            direction: r.get(2)?,
                            run: r.get(7)?,
                            scheduled: day_start + start_secs + r.get::<_, i64>(6)?,
                            forecast: None,
                            delay: None,
                            cancelled: false,
                            tracked: false,
                        },
                        start_secs,
                        pattern_id: r.get(4)?,
                        seq: r.get(5)?,
                        date,
                        day_start,
                    })
                })?;
            for row in found {
                rows.push(row?);
            }
        }
    }
    rows.sort_by_key(|r| r.dep.scheduled);

    let mut counts: HashMap<(String, String, i64), usize> = HashMap::new();
    let mut runs: HashMap<i64, (Run, Vec<StopForecast>)> = HashMap::new();
    let mut out = Vec::new();
    for Row { mut dep, pattern_id, seq, start_secs, date, day_start } in rows {
        let key = (dep.stop.clone(), dep.line.clone(), dep.direction);
        if counts.get(&key).is_some_and(|&n| n >= limit_per_line) {
            continue;
        }
        let pattern = ctx.pattern(pattern_id)?;
        let Some(i) = pattern.stops.iter().position(|s| s.seq == seq) else { continue };
        if i + 1 == pattern.stops.len() {
            continue; // trips end here; nothing to board
        }
        match dep.run {
            Some(id) => {
                if let std::collections::hash_map::Entry::Vacant(e) = runs.entry(id) {
                    let run = Run::load(ctx, id)?;
                    let forecasts = forecast_run(ctx, &run, &pattern)?;
                    e.insert((run, forecasts));
                }
                let (run, forecasts) = &runs[&id];
                let Some(at_stop) = forecasts.get(i) else { continue };
                let seen_lately = ctx.now - run.last_seen < 600;
                let overdue = dep.scheduled < ctx.now - 120;
                if at_stop.passed || (overdue && (!seen_lately || run.cancelled || run.is_stationary())) {
                    continue;
                }
                dep.cancelled = at_stop.skipped;
                dep.forecast = at_stop.forecast;
                dep.delay = run.delay;
                dep.tracked = run.pos_ts.is_some() && seen_lately;
            }
            None => {
                if dep.scheduled < ctx.now - 120 {
                    continue;
                }
                let past = history(ctx, &dep.line, dep.direction, start_secs)?;
                let past: Vec<PastTrip> = past.iter().map(|(_, t)| t.clone()).collect();
                let stop = &pattern.stops[i];
                let e = estimate(
                    &Query {
                        stop_id: &stop.stop_id,
                        day_kind: DayKind::of(date),
                        start_secs: start_secs as i32,
                        anchor: None,
                        agency_delay: None,
                        horizon_secs: (dep.scheduled - ctx.now) as f64,
                    },
                    &past,
                );
                let sched = day_start + start_secs + if i == 0 { stop.dep } else { stop.arr } as i64;
                let at = |d: i32| (sched + d as i64).max(ctx.now);
                dep.forecast = Some(Forecast {
                    early: at(e.p10),
                    likely: at(e.p50),
                    late: at(e.p90),
                    agency: None,
                    evidence: (e.evidence * 10.0).round() / 10.0,
                });
            }
        }
        *counts.entry(key).or_default() += 1;
        out.push(dep);
    }
    out.sort_by_key(|d| d.forecast.map_or(d.scheduled, |f| f.likely));
    Ok(out)
}
