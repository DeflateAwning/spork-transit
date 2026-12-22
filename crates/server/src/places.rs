//! Stops, what is near a point, and search.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use spork_core::geo::{Point, bounds};

use crate::arrivals::{Departure, departures};
use crate::live;
use crate::network::all_lines;
use crate::state::{ApiError, ApiResult, App, Ctx};
use crate::vehicles;

const HORIZON_SECS: i64 = 2 * 3600;

pub async fn stop(
    State(app): State<Arc<App>>,
    Path((feed, id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    app.feed(feed, move |ctx| {
        let info = ctx
            .conn
            .prepare_cached("SELECT name, code, lat, lon FROM stops WHERE version_id = ?1 AND stop_id = ?2")?
            .query_row(params![ctx.version, id], |r| {
                Ok(json!({
                    "stop": id,
                    "name": r.get::<_, String>(0)?,
                    "code": r.get::<_, String>(1)?,
                    "lat": r.get::<_, f64>(2)?,
                    "lon": r.get::<_, f64>(3)?,
                }))
            })
            .optional()?
            .ok_or(ApiError::NotFound)?;
        Ok(json!({
            "now": ctx.now,
            "info": info,
            "lines": lines_at(ctx, &id)?,
            "departures": departures(ctx, &[&id], HORIZON_SECS, 6)?,
        }))
    })
    .await
}

fn lines_at(ctx: &Ctx, stop: &str) -> ApiResult<Vec<String>> {
    Ok(ctx
        .conn
        .prepare_cached(
            "SELECT DISTINCT t.line FROM pattern_stops ps
             CROSS JOIN trips t ON t.version_id = ?1 AND t.pattern_id = ps.pattern_id
             WHERE ps.stop_id = ?2 ORDER BY CAST(t.line AS INTEGER), t.line",
        )?
        .query_map(params![ctx.version, stop], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

#[derive(Deserialize)]
pub struct NearbyQuery {
    lat: f64,
    lon: f64,
    radius: Option<f64>,
}

/// What is around a point: each line at its closest stop, the stops, and the
/// vehicles.
pub async fn nearby(
    State(app): State<Arc<App>>,
    Path(feed): Path<String>,
    Query(q): Query<NearbyQuery>,
) -> ApiResult<Json<Value>> {
    const MAX_STOPS: usize = 30;
    let here = Point { lat: q.lat, lon: q.lon };
    if !here.is_plausible() {
        return Err(ApiError::BadRequest("Not a valid location"));
    }
    let radius = q.radius.unwrap_or(600.0).clamp(50.0, 3000.0);
    app.feed(feed, move |ctx| {
        let (min_lat, max_lat, min_lon, max_lon) = bounds(here, radius);
        let mut stops: Vec<(f64, String, String, Point)> = ctx
            .conn
            .prepare_cached(
                "SELECT stop_id, name, lat, lon FROM stops
                 WHERE version_id = ?1 AND lat BETWEEN ?2 AND ?3 AND lon BETWEEN ?4 AND ?5",
            )?
            .query_map(params![ctx.version, min_lat, max_lat, min_lon, max_lon], |r| {
                let point = Point { lat: r.get(2)?, lon: r.get(3)? };
                Ok((here.distance(&point), r.get(0)?, r.get(1)?, point))
            })?
            .collect::<rusqlite::Result<_>>()?;
        stops.retain(|s| s.0 <= radius);
        stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        stops.truncate(MAX_STOPS);

        // The closest stop at which each line and direction can be boarded.
        let ids: Vec<&str> = stops.iter().map(|s| s.1.as_str()).collect();
        let rank: HashMap<&str, usize> = ids.iter().enumerate().map(|(i, s)| (*s, i)).collect();
        let mut groups: BTreeMap<(String, i64), (usize, Vec<Departure>)> = BTreeMap::new();
        for d in departures(ctx, &ids, HORIZON_SECS, 3)? {
            let r = rank[d.stop.as_str()];
            let group = groups.entry((d.line.clone(), d.direction)).or_insert((r, vec![]));
            if r < group.0 {
                *group = (r, vec![]);
            }
            if r == group.0 {
                group.1.push(d);
            }
        }
        let mut lines: Vec<(usize, Value)> = groups
            .into_iter()
            .map(|((line, direction), (r, departures))| {
                let (distance, stop, name, _) = &stops[r];
                let value = json!({
                    "line": line,
                    "direction": direction,
                    "headsign": departures.first().map(|d| &d.headsign),
                    "stop": stop,
                    "stop_name": name,
                    "distance": distance.round(),
                    "departures": departures,
                });
                (r, value)
            })
            .collect();
        lines.sort_by_key(|l| l.0);

        let mut vehicles: Vec<(f64, live::Vehicle)> = live::current(ctx, None)?
            .into_iter()
            .map(|v| (here.distance(&Point { lat: v.lat, lon: v.lon }), v))
            .filter(|(d, _)| *d <= radius.max(1500.0))
            .collect();
        vehicles.sort_by(|a, b| a.0.total_cmp(&b.0));
        vehicles.truncate(20);

        let mut stops_out = Vec::new();
        for (distance, id, name, p) in &stops {
            stops_out.push(json!({
                "stop": id, "name": name, "lat": p.lat, "lon": p.lon,
                "distance": distance.round(), "lines": lines_at(ctx, id)?,
            }));
        }
        Ok(json!({
            "now": ctx.now,
            "radius": radius,
            "lines": lines.into_iter().map(|l| l.1).collect::<Vec<_>>(),
            "stops": stops_out,
            "vehicles": vehicles.into_iter().map(|(d, v)| {
                let mut v = json!(v);
                v["distance"] = json!(d.round());
                v
            }).collect::<Vec<_>>(),
        }))
    })
    .await
}

#[derive(Deserialize)]
pub struct SearchQuery {
    q: String,
}

pub async fn search(
    State(app): State<Arc<App>>,
    Path(feed): Path<String>,
    Query(q): Query<SearchQuery>,
) -> ApiResult<Json<Value>> {
    let text: String = q.q.trim().trim_start_matches('#').to_lowercase().chars().take(80).collect();
    app.feed(feed, move |ctx| {
        if text.is_empty() {
            return Ok(json!({ "lines": [], "stops": [], "vehicles": [] }));
        }
        let words: Vec<&str> = text.split_whitespace().collect();
        let mut lines: Vec<(u8, Value)> = all_lines(ctx)?
            .into_iter()
            .filter_map(|l| {
                let (short, long) = (l.short.to_lowercase(), l.long.to_lowercase());
                let rank = if short == text || l.line == text {
                    0
                } else if short.starts_with(&text) {
                    1
                } else if words.iter().all(|w| long.contains(w) || short == *w) {
                    2
                } else {
                    return None;
                };
                Some((rank, json!(l)))
            })
            .collect();
        lines.sort_by_key(|l| l.0);
        lines.truncate(12);

        let mut stops: Vec<(u8, String, Value)> = ctx
            .conn
            .prepare_cached("SELECT stop_id, code, name, lat, lon FROM stops WHERE version_id = ?1")?
            .query_map([ctx.version], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, f64>(3)?,
                    r.get::<_, f64>(4)?,
                ))
            })?
            .filter_map(|row| {
                let (id, code, name, lat, lon) = match row {
                    Ok(row) => row,
                    Err(e) => return Some(Err(e)),
                };
                let lower = name.to_lowercase();
                let rank = if code == text || id == text {
                    0
                } else if words.iter().all(|w| {
                    lower.split(|c: char| !c.is_alphanumeric()).any(|n| {
                        // "7 av" means 7 Avenue, not 72 Avenue.
                        n == *w || (n.starts_with(w) && w.parse::<u32>().is_err())
                    })
                }) {
                    1
                } else if code.starts_with(&text) {
                    2
                } else if words.iter().all(|w| lower.contains(w)) {
                    3
                } else {
                    return None;
                };
                let value = json!({ "stop": id, "code": code, "name": name, "lat": lat, "lon": lon });
                Some(Ok((rank, name, value)))
            })
            .collect::<rusqlite::Result<_>>()?;
        stops.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        stops.truncate(30);
        Ok(json!({
            "lines": lines.into_iter().map(|l| l.1).collect::<Vec<_>>(),
            "stops": stops.into_iter().map(|s| s.2).collect::<Vec<_>>(),
            "vehicles": vehicles::matching(ctx, &text)?,
        }))
    })
    .await
}
