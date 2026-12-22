//! Vehicles now, recently, and one vehicle in detail.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use rusqlite::{Row, named_params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use spork_core::schedule::AgencyDelays;
use spork_core::time::{days_before, local_date, service_day_start};

use crate::arrivals::{self, StopForecast};
use crate::state::{ApiError, ApiResult, App, Ctx};
use crate::vehicles;

/// Keep showing a vehicle this long after its last report, so that it fades
/// rather than vanishes.
const SHOW_LOST_SECS: i64 = 600;
/// A vehicle that hasn't moved for this long is probably parked, not late.
const STATIONARY_SECS: i64 = 900;

/// A trip on one day, with its latest known state.
#[derive(Debug, Clone)]
pub struct Run {
    pub id: i64,
    pub trip_id: String,
    pub date: String,
    pub line: Option<String>,
    pub direction: Option<i64>,
    pub headsign: Option<String>,
    pub pattern_id: Option<i64>,
    pub start_secs: i64,
    pub day_start: i64,
    pub vehicle_id: Option<String>,
    pub cancelled: bool,
    pub last_seen: i64,
    pub pos_ts: Option<i64>,
    pub moved_at: Option<i64>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub along: Option<f64>,
    pub delay: Option<i32>,
}

impl Run {
    pub const COLUMNS: &str =
        "r.id, r.trip_id, r.service_date, r.line, r.direction, r.headsign, r.pattern_id,
        r.start_secs, r.day_start, r.vehicle_id, r.cancelled, r.last_seen, r.pos_ts, r.moved_at,
        r.lat, r.lon, r.along_m, r.delay";

    pub fn from_row(r: &Row) -> rusqlite::Result<Run> {
        Ok(Run {
            id: r.get(0)?,
            trip_id: r.get(1)?,
            date: r.get(2)?,
            line: r.get(3)?,
            direction: r.get(4)?,
            headsign: r.get(5)?,
            pattern_id: r.get(6)?,
            start_secs: r.get::<_, Option<i64>>(7)?.unwrap_or(0),
            day_start: r.get(8)?,
            vehicle_id: r.get(9)?,
            cancelled: r.get(10)?,
            last_seen: r.get(11)?,
            pos_ts: r.get(12)?,
            moved_at: r.get(13)?,
            lat: r.get(14)?,
            lon: r.get(15)?,
            along: r.get(16)?,
            delay: r.get(17)?,
        })
    }

    pub fn load(ctx: &Ctx, id: i64) -> ApiResult<Run> {
        ctx.conn
            .prepare_cached(&format!("SELECT {} FROM runs r WHERE id = ?1 AND feed_id = ?2", Run::COLUMNS))?
            .query_row([id, ctx.feed.id], Run::from_row)
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => ApiError::NotFound,
                e => e.into(),
            })
    }

    pub fn start(&self) -> i64 {
        self.day_start + self.start_secs
    }

    pub fn is_stationary(&self) -> bool {
        self.pos_ts.zip(self.moved_at).is_some_and(|(at, moved)| at - moved >= STATIONARY_SECS)
    }
}

#[derive(Debug, Serialize)]
pub struct Vehicle {
    run: i64,
    pub line: Option<String>,
    headsign: Option<String>,
    vehicle: Option<String>,
    pub lat: f64,
    pub lon: f64,
    bearing: Option<f64>,
    delay: Option<i32>,
    ts: i64,
    /// No GPS: placed where its schedule and reported delay say it should be.
    estimated: bool,
    /// Too long in one place to be in service.
    stationary: bool,
    off_route: bool,
}

/// Vehicles on the road, optionally for a single line.
pub fn current(ctx: &Ctx, line: Option<&str>) -> ApiResult<Vec<Vehicle>> {
    let runs = ctx
        .conn
        .prepare_cached(&format!(
            "SELECT {} FROM runs r WHERE r.feed_id = :feed AND r.last_seen > :since AND r.cancelled = 0
             AND (:line IS NULL OR r.line = :line)",
            Run::COLUMNS
        ))?
        .query_map(
            named_params! { ":feed": ctx.feed.id, ":since": ctx.now - SHOW_LOST_SECS, ":line": line },
            Run::from_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for run in runs {
        if let Some(vehicle) = place(ctx, run)? {
            out.push(vehicle);
        }
    }
    Ok(out)
}

fn place(ctx: &Ctx, run: Run) -> ApiResult<Option<Vehicle>> {
    let pattern = run.pattern_id.map(|p| ctx.pattern(p)).transpose()?;
    let (stationary, off_route) = (run.is_stationary(), pattern.is_some() && run.along.is_none());
    let vehicle = |lat, lon, bearing, ts, estimated| Vehicle {
        run: run.id,
        line: run.line.clone(),
        headsign: run.headsign.clone(),
        vehicle: run.vehicle_id.clone(),
        lat,
        lon,
        bearing,
        delay: run.delay,
        ts,
        estimated,
        stationary,
        off_route: off_route && !estimated,
    };
    if let (Some(ts), Some(lat), Some(lon)) = (run.pos_ts, run.lat, run.lon) {
        if ts <= ctx.now - SHOW_LOST_SECS {
            return Ok(None);
        }
        let bearing = pattern.as_ref().zip(run.along).and_then(|(p, d)| p.shape.bearing_at(d));
        return Ok(Some(vehicle(lat, lon, bearing, ts, false)));
    }
    let (Some(pattern), Some(delay)) = (pattern, run.delay) else { return Ok(None) };
    let elapsed = ctx.now - run.start() - delay as i64;
    if !(0..=pattern.duration() as i64).contains(&elapsed) {
        return Ok(None);
    }
    let along = pattern.along_at(elapsed as f64);
    let bearing = pattern.shape.bearing_at(along);
    Ok(pattern.shape.point_at(along).map(|p| vehicle(p.lat, p.lon, bearing, run.last_seen, true)))
}

pub async fn all(State(app): State<Arc<App>>, Path(feed): Path<String>) -> ApiResult<Json<Value>> {
    app.feed(feed, |ctx| Ok(json!({ "now": ctx.now, "vehicles": current(ctx, None)? }))).await
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    minutes: Option<i64>,
    /// Look at the same time of day this many days ago.
    days_ago: Option<i64>,
}

/// Every position reported on a line in the last while, for replay. With
/// `days_ago`, times are shifted to line up with today's.
pub async fn history(
    State(app): State<Arc<App>>,
    Path((feed, line)): Path<(String, String)>,
    Query(q): Query<HistoryQuery>,
) -> ApiResult<Json<Value>> {
    let minutes = q.minutes.unwrap_or(60).clamp(1, 360);
    let days_ago = q.days_ago.unwrap_or(0).clamp(0, 365);
    app.feed(feed, move |ctx| {
        let past = days_before(ctx.today, days_ago)?;
        let shift = service_day_start(ctx.today, &ctx.tz)? - service_day_start(past, &ctx.tz)?;
        let (since, until) = (ctx.now - shift - minutes * 60, ctx.now - shift);
        let mut positions = ctx.conn.prepare_cached(
            "SELECT ts + ?4, lat, lon, delay FROM positions WHERE run_id = ?1 AND ts BETWEEN ?2 AND ?3 ORDER BY ts",
        )?;
        let runs = ctx
            .conn
            .prepare_cached(&format!(
                "SELECT {} FROM runs r WHERE r.feed_id = ?1 AND r.line = ?2 AND r.last_seen >= ?3
                 AND r.day_start + r.start_secs <= ?4 + 7200 AND r.pos_ts IS NOT NULL",
                Run::COLUMNS
            ))?
            .query_map((ctx.feed.id, &line, since, until), Run::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out = Vec::new();
        for run in runs {
            let track = positions
                .query_map([run.id, since, until, shift], |r| {
                    let (ts, lat, lon): (i64, f64, f64) = (r.get(0)?, r.get(1)?, r.get(2)?);
                    Ok(json!([ts, round5(lat), round5(lon), r.get::<_, Option<i32>>(3)?]))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if !track.is_empty() {
                out.push(json!({
                    "run": run.id,
                    "headsign": run.headsign,
                    "vehicle": run.vehicle_id,
                    "track": track,
                }));
            }
        }
        Ok(json!({ "since": since + shift, "date": local_date(since, &ctx.tz)?.to_string(), "now": ctx.now, "runs": out }))
    })
    .await
}

pub fn round5(v: f64) -> f64 {
    (v * 1e5).round() / 1e5
}

/// One run: where it is, and when it did or will reach every stop.
pub async fn run(
    State(app): State<Arc<App>>,
    Path((feed, id)): Path<(String, i64)>,
) -> ApiResult<Json<Value>> {
    app.feed(feed, move |ctx| {
        let run = Run::load(ctx, id)?;
        let mut stops = Vec::new();
        let mut shape = Vec::new();
        if let Some(pattern) = run.pattern_id.map(|p| ctx.pattern(p)).transpose()? {
            let forecasts = arrivals::forecast_run(ctx, &run, &pattern)?;
            let actual = arrivals::served(ctx, run.id)?;
            let mut name =
                ctx.conn.prepare_cached("SELECT name FROM stops WHERE version_id = ?1 AND stop_id = ?2")?;
            for (i, stop) in pattern.stops.iter().enumerate() {
                let name: Option<String> = name.query_row((ctx.version, &stop.stop_id), |r| r.get(0)).ok();
                let StopForecast { forecast, passed, skipped } = &forecasts[i];
                stops.push(json!({
                    "stop": stop.stop_id,
                    "name": name.unwrap_or_else(|| format!("Stop {}", stop.stop_id)),
                    "scheduled": run.start() + if i == 0 { stop.dep } else { stop.arr } as i64,
                    "forecast": forecast,
                    "actual": actual.get(&stop.seq),
                    "passed": passed,
                    "skipped": skipped,
                    "along": stop.along.round(),
                }));
            }
            shape = pattern.shape.points().iter().map(|p| [p.lon, p.lat]).collect();
        }
        let agency = latest_agency(ctx, run.id)?;
        Ok(json!({
            "now": ctx.now,
            "run": run.id,
            "trip": run.trip_id,
            "date": run.date,
            "line": run.line,
            "headsign": run.headsign,
            "vehicle_id": run.vehicle_id,
            "model": run.vehicle_id.as_deref().and_then(|v| vehicles::model(ctx, v)),
            "cancelled": run.cancelled,
            "last_seen": run.last_seen,
            "moved_at": run.moved_at,
            "agency_tracks": agency.is_some(),
            "vehicle": place(ctx, run)?,
            "stops": stops,
            "shape": shape,
        }))
    })
    .await
}

pub fn latest_agency(ctx: &Ctx, run: i64) -> ApiResult<Option<AgencyDelays>> {
    let mut query = ctx
        .conn
        .prepare_cached("SELECT delays FROM agency_predictions WHERE run_id = ?1 ORDER BY ts DESC LIMIT 1")?;
    let mut rows = query.query([run])?;
    Ok(match rows.next()? {
        Some(r) => Some(AgencyDelays::parse(&r.get::<_, String>(0)?)),
        None => None,
    })
}
