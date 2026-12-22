//! Lines, their routes on the map, and stops.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::IntoResponse;
use rusqlite::params;
use serde::Serialize;
use serde_json::{Value, json};
use spork_core::geo::Shape;

use crate::live;
use crate::state::{ApiError, ApiResult, App, Ctx};

#[derive(Debug, Clone, Serialize)]
pub struct Line {
    pub line: String,
    pub short: String,
    pub long: String,
    pub kind: i64,
    pub color: Option<String>,
}

pub fn all_lines(ctx: &Ctx) -> ApiResult<Vec<Line>> {
    let mut lines = ctx
        .conn
        .prepare_cached(
            "SELECT line, short_name, long_name, route_type, color FROM lines WHERE version_id = ?1",
        )?
        .query_map([ctx.version], |r| {
            Ok(Line { line: r.get(0)?, short: r.get(1)?, long: r.get(2)?, kind: r.get(3)?, color: r.get(4)? })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for line in &mut lines {
        line.color = ctx.color(&line.line, line.color.take());
    }
    lines.sort_by_key(|l| (l.short.parse::<u32>().unwrap_or(u32::MAX), l.short.clone()));
    Ok(lines)
}

pub async fn lines(State(app): State<Arc<App>>, Path(feed): Path<String>) -> ApiResult<Json<Value>> {
    app.feed(feed, |ctx| {
        let mut running: HashMap<String, i64> = ctx
            .conn
            .prepare_cached(
                "SELECT t.line, count(*) FROM trips t JOIN service_dates d
                    ON d.version_id = t.version_id AND d.service_id = t.service_id AND d.date = ?2
                 WHERE t.version_id = ?1 GROUP BY t.line",
            )?
            .query_map(params![ctx.version, ctx.today.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let lines: Vec<Value> = all_lines(ctx)?
            .into_iter()
            .map(|l| {
                let trips = running.remove(&l.line).unwrap_or(0);
                let mut value = json!(l);
                value["trips_today"] = json!(trips);
                value
            })
            .collect();
        Ok(json!(lines))
    })
    .await
}

/// Serve a large response that changes only with the schedule or the date.
async fn prepared(
    app: Arc<App>,
    feed: String,
    name: &'static str,
    build: impl FnOnce(&Ctx) -> ApiResult<Value> + Send + 'static,
) -> ApiResult<impl IntoResponse> {
    let body = app
        .with_conn(move |app, conn| {
            let ctx = app.context(conn, &feed)?;
            if let Some((version, date, body)) = ctx.feed.prepared.lock().expect("prepared lock").get(name)
                && (*version, *date) == (ctx.version, ctx.today)
            {
                return Ok(body.clone());
            }
            let body = axum::body::Bytes::from(serde_json::to_vec(&build(&ctx)?)?);
            let entry = (ctx.version, ctx.today, body.clone());
            ctx.feed.prepared.lock().expect("prepared lock").insert(name, entry);
            Ok(body)
        })
        .await?;
    Ok(([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "max-age=600")], body))
}

/// The usual route of every line, one feature per direction.
pub async fn shapes(State(app): State<Arc<App>>, Path(feed): Path<String>) -> ApiResult<impl IntoResponse> {
    prepared(app, feed, "network", |ctx| {
        let lines: HashMap<String, Line> = all_lines(ctx)?.into_iter().map(|l| (l.line.clone(), l)).collect();
        let mut query = ctx.conn.prepare(
            "SELECT line, direction, points, max(n) FROM (
                SELECT t.line, t.direction, p.shape_id, count(*) AS n
                FROM trips t JOIN patterns p ON p.id = t.pattern_id
                WHERE t.version_id = ?1 GROUP BY 1, 2, 3
             ) JOIN shapes s ON s.id = shape_id GROUP BY line, direction",
        )?;
        let mut rows = query.query([ctx.version])?;
        let mut features = Vec::new();
        while let Some(r) = rows.next()? {
            let line: String = r.get(0)?;
            let Some(info) = lines.get(&line) else { continue };
            let shape = Shape::from_blob(&r.get::<_, Vec<u8>>(2)?);
            let points: Vec<_> =
                shape.simplified(6.0).iter().map(|p| [live::round5(p.lon), live::round5(p.lat)]).collect();
            features.push(json!({
                "type": "Feature",
                "properties": { "line": line, "name": info.short, "color": info.color, "kind": info.kind },
                "geometry": { "type": "LineString", "coordinates": points },
            }));
        }
        Ok(json!({ "type": "FeatureCollection", "features": features }))
    })
    .await
}

pub async fn stops(State(app): State<Arc<App>>, Path(feed): Path<String>) -> ApiResult<impl IntoResponse> {
    prepared(app, feed, "stops", |ctx| {
        let features = ctx
            .conn
            .prepare(
                "SELECT stop_id, name, lat, lon FROM stops s WHERE version_id = ?1
                 AND EXISTS (SELECT 1 FROM pattern_stops p WHERE p.stop_id = s.stop_id)",
            )?
            .query_map([ctx.version], |r| {
                let (id, name): (String, String) = (r.get(0)?, r.get(1)?);
                Ok(json!({
                    "type": "Feature",
                    "properties": { "stop": id, "name": name },
                    "geometry": {
                        "type": "Point",
                        "coordinates": [live::round5(r.get(3)?), live::round5(r.get(2)?)],
                    },
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({ "type": "FeatureCollection", "features": features }))
    })
    .await
}

/// A line's route variants, stops and vehicles.
pub async fn line(
    State(app): State<Arc<App>>,
    Path((feed, key)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    app.feed(feed, move |ctx| {
        let info = all_lines(ctx)?.into_iter().find(|l| l.line == key).ok_or(ApiError::NotFound)?;
        // Variants in use today; on days without service, any variant.
        let mut variants: Vec<(i64, i64, String, i64)> = Vec::new();
        for today_only in [true, false] {
            variants = ctx
                .conn
                .prepare_cached(
                    "SELECT t.direction, t.pattern_id, t.headsign, count(*) AS n FROM trips t
                     WHERE t.version_id = ?1 AND t.line = ?2 AND (NOT ?4 OR EXISTS (
                        SELECT 1 FROM service_dates d WHERE d.version_id = ?1 AND d.date = ?3
                        AND d.service_id = t.service_id))
                     GROUP BY 1, 2, 3 ORDER BY n DESC",
                )?
                .query_map(params![ctx.version, key, ctx.today.to_string(), today_only], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            if !variants.is_empty() {
                break;
            }
        }
        let mut stop_info = ctx.conn.prepare_cached(
            "SELECT name, lat, lon FROM stops WHERE version_id = ?1 AND stop_id = ?2",
        )?;
        struct Direction {
            headsign: String,
            stops: Vec<Value>,
            shapes: Vec<Vec<[f64; 2]>>,
            lengths: Vec<i64>,
        }
        let mut directions: BTreeMap<i64, Direction> = BTreeMap::new();
        for (direction, pattern_id, headsign, _) in variants {
            let pattern = ctx.pattern(pattern_id)?;
            // Variants are ordered by frequency, so the first defines the stops.
            if let std::collections::btree_map::Entry::Vacant(e) = directions.entry(direction) {
                let mut stops = Vec::new();
                for s in &pattern.stops {
                    let found = stop_info.query_row(params![ctx.version, s.stop_id], |r| {
                        let name: String = r.get(0)?;
                        Ok(json!({ "stop": s.stop_id, "name": name, "lat": r.get::<_, f64>(1)?, "lon": r.get::<_, f64>(2)? }))
                    });
                    stops.extend(found.ok());
                }
                e.insert(Direction { headsign, stops, shapes: vec![], lengths: vec![] });
            }
            let d = directions.get_mut(&direction).expect("just inserted");
            let key = (pattern.shape.length() * 100.0) as i64;
            if !d.lengths.contains(&key) {
                d.lengths.push(key);
                d.shapes.push(
                    pattern.shape.simplified(2.0).iter().map(|p| [live::round5(p.lon), live::round5(p.lat)]).collect(),
                );
            }
        }
        let directions: Vec<Value> = directions
            .into_iter()
            .map(|(id, d)| json!({ "direction": id, "headsign": d.headsign, "stops": d.stops, "shapes": d.shapes }))
            .collect();
        Ok(json!({
            "now": ctx.now,
            "info": info,
            "directions": directions,
            "vehicles": live::current(ctx, Some(&key))?,
        }))
    })
    .await
}
