//! Freshness, refresh rate and uptime of the realtime feeds.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use rusqlite::params;
use serde_json::{Value, json};
use spork_core::time::local_date;

use crate::state::{ApiResult, App, Ctx};

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

#[derive(Default, Clone)]
struct Totals {
    polls: i64,
    errors: i64,
    incomplete: i64,
    refreshes: i64,
    refresh_secs: i64,
    max_refresh: i64,
    monitored: i64,
    up: i64,
}

impl Totals {
    fn add(&mut self, o: &Totals) {
        self.polls += o.polls;
        self.errors += o.errors;
        self.incomplete += o.incomplete;
        self.refreshes += o.refreshes;
        self.refresh_secs += o.refresh_secs;
        self.max_refresh = self.max_refresh.max(o.max_refresh);
        self.monitored += o.monitored;
        self.up += o.up;
    }
    fn json(&self, median: Option<i64>, p95: Option<i64>) -> Value {
        json!({
            "polls": self.polls,
            "errors": self.errors,
            "incomplete": self.incomplete,
            "refreshes": self.refreshes,
            "mean_refresh": (self.refreshes > 0).then(|| self.refresh_secs as f64 / self.refreshes as f64),
            "median_refresh": median,
            "p95_refresh": p95,
            "max_refresh": (self.refreshes > 0).then_some(self.max_refresh),
            "monitored_secs": self.monitored,
            "uptime": (self.monitored > 0).then(|| self.up as f64 / self.monitored as f64),
        })
    }
}

/// Up to a week, from individual polls, which allows percentiles.
fn recent(ctx: &Ctx, source: &str, secs: i64) -> ApiResult<Value> {
    let mut totals = Totals::default();
    let mut intervals = Vec::new();
    let mut query = ctx.conn.prepare_cached(
        "SELECT outcome = 'error', incomplete, refresh_secs, monitored_secs, up_secs FROM polls
         WHERE feed_id = ?1 AND source = ?2 AND ts > ?3",
    )?;
    let mut rows = query.query(params![ctx.feed.id, source, ctx.now - secs])?;
    while let Some(r) = rows.next()? {
        let refresh: Option<i64> = r.get(2)?;
        totals.add(&Totals {
            polls: 1,
            errors: r.get(0)?,
            incomplete: r.get(1)?,
            refreshes: refresh.is_some() as i64,
            refresh_secs: refresh.unwrap_or(0),
            max_refresh: refresh.unwrap_or(0),
            monitored: r.get(3)?,
            up: r.get(4)?,
        });
        intervals.extend(refresh);
    }
    intervals.sort_unstable();
    let at = |q: f64| intervals.get(((intervals.len() as f64 - 1.0) * q).round() as usize).copied();
    Ok(totals.json(at(0.5), at(0.95)))
}

fn hourly(ctx: &Ctx, source: &str) -> ApiResult<Vec<(i64, Totals)>> {
    Ok(ctx
        .conn
        .prepare_cached(
            "SELECT hour, polls, errors, incomplete, refreshes, refresh_secs, max_refresh_secs,
                    monitored_secs, up_secs
             FROM health_hourly WHERE feed_id = ?1 AND source = ?2 ORDER BY hour",
        )?
        .query_map(params![ctx.feed.id, source], |r| {
            let totals = Totals {
                polls: r.get(1)?,
                errors: r.get(2)?,
                incomplete: r.get(3)?,
                refreshes: r.get(4)?,
                refresh_secs: r.get(5)?,
                max_refresh: r.get(6)?,
                monitored: r.get(7)?,
                up: r.get(8)?,
            };
            Ok((r.get(0)?, totals))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub async fn status(State(app): State<Arc<App>>, Path(feed): Path<String>) -> ApiResult<Json<Value>> {
    app.feed(feed, |ctx| {
        let mut sources = Vec::new();
        for (source, name) in
            [("vehicle_positions", "Vehicle positions"), ("trip_update", "Trip updates"), ("alerts", "Alerts")]
        {
            let current = ctx
                .conn
                .prepare_cached(
                    "SELECT checked_at, ok_at, feed_ts, error FROM fetch_status WHERE feed_id = ?1 AND source = ?2",
                )?
                .query_map(params![ctx.feed.id, source], |r| {
                    Ok(json!({
                        "checked_at": r.get::<_, i64>(0)?,
                        "ok_at": r.get::<_, Option<i64>>(1)?,
                        "refreshed_at": r.get::<_, Option<i64>>(2)?,
                        "error": r.get::<_, Option<String>>(3)?,
                    }))
                })?
                .next()
                .transpose()?;
            let Some(current) = current else { continue };

            let hours = hourly(ctx, source)?;
            let since = |secs: i64| {
                let mut t = Totals::default();
                hours.iter().filter(|(h, _)| *h > ctx.now - secs).for_each(|(_, o)| t.add(o));
                t.json(None, None)
            };
            let mut days: BTreeMap<String, Totals> = BTreeMap::new();
            for (hour, totals) in hours.iter().filter(|(h, _)| *h > ctx.now - 90 * DAY) {
                days.entry(local_date(*hour, &ctx.tz)?.to_string()).or_default().add(totals);
            }
            // The latest refresh intervals, for a close-up of the last while.
            let mut intervals = ctx
                .conn
                .prepare_cached(
                    "SELECT ts, refresh_secs FROM polls WHERE feed_id = ?1 AND source = ?2
                     AND ts > ?3 AND refresh_secs IS NOT NULL ORDER BY ts DESC LIMIT 120",
                )?
                .query_map(params![ctx.feed.id, source, ctx.now - HOUR], |r| {
                    Ok([r.get::<_, i64>(0)?, r.get::<_, i64>(1)?])
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            intervals.reverse();
            sources.push(json!({
                "source": source,
                "name": name,
                "current": current,
                "windows": {
                    "hour": recent(ctx, source, HOUR)?,
                    "day": recent(ctx, source, DAY)?,
                    "week": recent(ctx, source, 7 * DAY)?,
                    "month": since(30 * DAY),
                    "all": since(i64::MAX / 2),
                },
                "monitored_since": hours.first().map(|h| h.0),
                "intervals": intervals,
                "hours": hours.iter().filter(|(h, _)| *h > ctx.now - 48 * HOUR)
                    .map(|(h, t)| json!({ "t": h, "stats": t.json(None, None) })).collect::<Vec<_>>(),
                "days": days.iter()
                    .map(|(d, t)| json!({ "date": d, "stats": t.json(None, None) })).collect::<Vec<_>>(),
            }));
        }
        let versions = ctx
            .conn
            .prepare_cached(
                "SELECT v.fetched_at, v.last_seen_at, v.size, min(d.date), max(d.date), v.id
                 FROM feed_versions v LEFT JOIN service_dates d ON d.version_id = v.id
                 WHERE v.feed_id = ?1 GROUP BY v.id ORDER BY v.id DESC LIMIT 50",
            )?
            .query_map([ctx.feed.id], |r| {
                Ok(json!({
                    "fetched_at": r.get::<_, i64>(0)?,
                    "last_seen_at": r.get::<_, i64>(1)?,
                    "bytes": r.get::<_, i64>(2)?,
                    "from": r.get::<_, Option<String>>(3)?,
                    "to": r.get::<_, Option<String>>(4)?,
                    "in_use": r.get::<_, i64>(5)? == ctx.version,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let db_bytes: i64 = ctx.conn.query_row(
            "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()",
            [],
            |r| r.get(0),
        )?;
        Ok(json!({ "now": ctx.now, "sources": sources, "schedules": versions, "database_bytes": db_bytes }))
    })
    .await
}
