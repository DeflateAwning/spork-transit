//! How today's trip compares with the same trip on previous days.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use jiff::civil::Date;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use spork_core::predict::DayKind;
use spork_core::time::days_before;

use crate::live::{Run, round5};
use crate::state::{ApiResult, App, Ctx};

/// Schedules shift slightly between periods; this still counts as the same trip.
const SAME_TRIP_SECS: i64 = 600;

#[derive(Deserialize)]
pub struct CompareQuery {
    days: Option<i64>,
}

pub async fn compare(
    State(app): State<Arc<App>>,
    Path((feed, id)): Path<(String, i64)>,
    Query(q): Query<CompareQuery>,
) -> ApiResult<Json<Value>> {
    let days = q.days.unwrap_or(28).clamp(1, 120);
    app.feed(feed, move |ctx| {
        let run = Run::load(ctx, id)?;
        let Some(pattern) = run.pattern_id.map(|p| ctx.pattern(p)).transpose()? else {
            return Ok(json!({ "stops": [], "today": [], "days": [] }));
        };
        let date: Date = run.date.parse()?;
        let kind = DayKind::of(date);

        // The closest match per day.
        let candidates = ctx
            .conn
            .prepare_cached(&format!(
                "SELECT {} FROM runs r WHERE r.feed_id = ?1 AND r.line = ?2 AND r.direction = ?3
                 AND r.service_date >= ?4 AND r.service_date < ?5
                 AND r.start_secs BETWEEN ?6 - ?7 AND ?6 + ?7 AND r.cancelled = 0
                 AND EXISTS (SELECT 1 FROM stop_events e WHERE e.run_id = r.id)",
                Run::COLUMNS
            ))?
            .query_map(
                params![
                    ctx.feed.id,
                    run.line,
                    run.direction,
                    days_before(date, days)?.to_string(),
                    run.date,
                    run.start_secs,
                    SAME_TRIP_SECS
                ],
                Run::from_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut best: BTreeMap<String, Run> = BTreeMap::new();
        for c in candidates {
            let gap = |r: &Run| ((r.start_secs - run.start_secs).abs(), r.pattern_id != run.pattern_id);
            match best.get(&c.date) {
                Some(b) if gap(b) <= gap(&c) => {}
                _ => {
                    best.insert(c.date.clone(), c);
                }
            }
        }

        let delays = |id: i64| -> ApiResult<Vec<Option<i64>>> {
            let by_stop: HashMap<String, i64> = ctx
                .conn
                .prepare_cached("SELECT stop_id, ts - sched_ts FROM stop_events WHERE run_id = ?1")?
                .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(pattern.stops.iter().map(|s| by_stop.get(&s.stop_id).copied()).collect())
        };
        let clock = ctx.now - run.day_start;
        let mut out = Vec::new();
        for past in best.values().rev() {
            let past_kind = DayKind::of(past.date.parse()?);
            out.push(json!({
                "run": past.id,
                "date": past.date,
                "same_kind": past_kind == kind,
                "vehicle": past.vehicle_id,
                "start_offset": past.start_secs - run.start_secs,
                "delays": delays(past.id)?,
                "ghost": position_at(ctx, past, past.day_start + clock)?,
            }));
        }
        Ok(json!({
            "now": ctx.now,
            "stops": pattern.stops.iter().map(|s| &s.stop_id).collect::<Vec<_>>(),
            "today": delays(run.id)?,
            "days": out,
        }))
    })
    .await
}

/// Where a past run was at a given moment, between its two nearest reports.
fn position_at(ctx: &Ctx, run: &Run, ts: i64) -> ApiResult<Option<Value>> {
    type Fix = (i64, f64, f64, Option<i64>);
    let fix = |sql: &str| -> ApiResult<Option<Fix>> {
        let mut query = ctx.conn.prepare_cached(sql)?;
        let mut rows = query.query([run.id, ts])?;
        Ok(match rows.next()? {
            Some(r) => Some((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            None => None,
        })
    };
    let before = fix(
        "SELECT ts, lat, lon, delay FROM positions WHERE run_id = ?1 AND ts <= ?2 ORDER BY ts DESC LIMIT 1",
    )?;
    let after =
        fix("SELECT ts, lat, lon, delay FROM positions WHERE run_id = ?1 AND ts > ?2 ORDER BY ts LIMIT 1")?;
    let (Some(a), Some(b)) = (before, after) else { return Ok(None) };
    if b.0 - a.0 > 600 {
        return Ok(None);
    }
    let t = (ts - a.0) as f64 / (b.0 - a.0) as f64;
    Ok(Some(json!({
        "lat": round5(a.1 + t * (b.1 - a.1)),
        "lon": round5(a.2 + t * (b.2 - a.2)),
        "delay": a.3,
    })))
}
