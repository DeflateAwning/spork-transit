//! Individual vehicles by unit number, mainly to help find lost items.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::live::Run;
use crate::state::{ApiError, ApiResult, App, Ctx};

/// What kind of vehicle a unit number is, from the configured fleet list.
pub fn model(ctx: &Ctx, vehicle_id: &str) -> Option<Value> {
    let entry = ctx.feed.config.fleet_entry(vehicle_id)?;
    Some(json!({ "name": entry.model, "built": entry.built }))
}

/// Unit numbers starting with `text`, most recently seen first.
pub fn matching(ctx: &Ctx, text: &str) -> ApiResult<Vec<Value>> {
    let number = text.trim_start_matches("bus ").trim();
    if number.len() < 3 || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(vec![]);
    }
    Ok(ctx
        .conn
        .prepare_cached(
            "SELECT vehicle_id, max(last_seen) AS seen FROM runs
             WHERE feed_id = ?1 AND vehicle_id >= ?2 AND vehicle_id < ?2 || ':'
             GROUP BY vehicle_id ORDER BY seen DESC LIMIT 8",
        )?
        .query_map(params![ctx.feed.id, number], |r| {
            let id: String = r.get(0)?;
            Ok(json!({ "model": model(ctx, &id), "last_seen": r.get::<_, i64>(1)?, "vehicle": id }))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// Where a vehicle has been lately, newest trip first.
pub async fn vehicle(
    State(app): State<Arc<App>>,
    Path((feed, id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    app.feed(feed, move |ctx| {
        let runs = ctx
            .conn
            .prepare_cached(&format!(
                "SELECT {} FROM runs r WHERE r.feed_id = ?1 AND r.vehicle_id = ?2
                 ORDER BY r.last_seen DESC LIMIT 200",
                Run::COLUMNS
            ))?
            .query_map(params![ctx.feed.id, id], Run::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if runs.is_empty() {
            return Err(ApiError::NotFound);
        }
        let mut first_seen = ctx.conn.prepare_cached("SELECT min(ts) FROM positions WHERE run_id = ?1")?;
        let mut trips = Vec::new();
        for run in &runs {
            trips.push(json!({
                "run": run.id,
                "date": run.date,
                "line": run.line,
                "headsign": run.headsign,
                "scheduled": run.pattern_id.map(|_| run.start()),
                "from": first_seen.query_row([run.id], |r| r.get::<_, Option<i64>>(0))?,
                "to": run.pos_ts,
            }));
        }
        let latest = &runs[0];
        Ok(json!({
            "now": ctx.now,
            "vehicle": id,
            "model": model(ctx, &id),
            "latest": {
                "run": latest.id, "ts": latest.pos_ts, "lat": latest.lat, "lon": latest.lon,
                "stationary": latest.is_stationary(), "moved_at": latest.moved_at,
            },
            "trips": trips,
        }))
    })
    .await
}

#[derive(Deserialize)]
pub struct DepartedQuery {
    /// Look around this time rather than at the last two hours.
    around: Option<i64>,
}

/// Vehicles that served a stop, so a rider can work out which one they were on.
pub async fn departed(
    State(app): State<Arc<App>>,
    Path((feed, stop)): Path<(String, String)>,
    Query(q): Query<DepartedQuery>,
) -> ApiResult<Json<Value>> {
    app.feed(feed, move |ctx| {
        let (from, to) = match q.around {
            Some(at) => (at.saturating_sub(2700), at.saturating_add(2700)),
            None => (ctx.now - 7200, ctx.now),
        };
        // A bus can be swapped mid-trip, so take the unit reporting at the time.
        let found = ctx
            .conn
            .prepare_cached(
                "SELECT e.run_id, e.ts, e.sched_ts, r.line, r.headsign, coalesce((
                    SELECT p.vehicle_id FROM positions p WHERE p.run_id = e.run_id AND p.ts <= e.ts
                    ORDER BY p.ts DESC LIMIT 1), r.vehicle_id)
                 FROM stop_events e JOIN runs r ON r.id = e.run_id
                 WHERE e.stop_id = ?1 AND e.ts BETWEEN ?2 AND ?3 AND r.feed_id = ?4
                 ORDER BY e.ts DESC LIMIT 200",
            )?
            .query_map(params![stop, from, to, ctx.feed.id], |r| {
                let vehicle: Option<String> = r.get(5)?;
                Ok(json!({
                    "run": r.get::<_, i64>(0)?,
                    "ts": r.get::<_, i64>(1)?,
                    "scheduled": r.get::<_, i64>(2)?,
                    "line": r.get::<_, Option<String>>(3)?,
                    "headsign": r.get::<_, Option<String>>(4)?,
                    "model": vehicle.as_deref().and_then(|v| model(ctx, v)),
                    "vehicle": vehicle,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({ "now": ctx.now, "from": from, "to": to, "departed": found }))
    })
    .await
}
