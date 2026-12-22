//! Tells browsers when there is new data, and sends only what changed.
//!
//! `/events` is a stream of Server-Sent Events, each just the id of the newest
//! snapshot. The browser then asks `/vehicles?since=<the id it has>` for the
//! difference. Keeping the data out of the stream lets it be compressed, and
//! browsers that can't hold a stream open use the same request on a timer.

use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::stream;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::live::{self, Vehicle, round5};
use crate::state::{ApiError, ApiResult, App, Ctx};

/// Enough for a phone to catch up after a few minutes without a connection.
const KEEP: usize = 12;
/// Vehicle positions and trip updates come out moments apart: wait this long
/// for the second, so that both go out together.
const SETTLE_SECS: i64 = 3;
/// Make a snapshot at least this often, so that lost vehicles disappear and
/// browsers can tell a quiet stream from a dead one.
const MAX_AGE_SECS: i64 = 60;

pub struct Updates {
    recent: Mutex<VecDeque<Arc<Snapshot>>>,
    /// The newest id, 0 before the first. Dropped at shutdown to end streams.
    newest: Mutex<Option<watch::Sender<i64>>>,
}

struct Snapshot {
    /// The time it was made, so ids stay unique if the server restarts.
    id: i64,
    /// When the realtime files that it is based on were stored.
    sources: Sources,
    /// The newest position; vehicles are described by their age relative to it.
    ts: i64,
    vehicles: HashMap<i64, Vehicle>,
}

#[derive(Clone, Copy, PartialEq, Default)]
struct Sources {
    vehicles: Option<i64>,
    trips: Option<i64>,
}

impl Default for Updates {
    fn default() -> Self {
        Updates { recent: Mutex::default(), newest: Mutex::new(Some(watch::channel(0).0)) }
    }
}

impl Updates {
    pub fn close(&self) {
        self.newest.lock().expect("updates lock").take();
    }

    fn latest(&self) -> Option<Arc<Snapshot>> {
        self.recent.lock().expect("updates lock").back().cloned()
    }

    fn push(&self, snapshot: Snapshot) {
        let id = snapshot.id;
        let mut recent = self.recent.lock().expect("updates lock");
        if recent.back().is_some_and(|s| s.id >= id) {
            return;
        }
        recent.push_back(Arc::new(snapshot));
        if recent.len() > KEEP {
            recent.pop_front();
        }
        drop(recent);
        if let Some(newest) = &*self.newest.lock().expect("updates lock") {
            newest.send_replace(id);
        }
    }

    /// Seconds until a browser without a stream should ask again.
    fn next_in(&self, now: i64) -> i64 {
        let recent = self.recent.lock().expect("updates lock");
        let mut refreshed: Vec<i64> = recent.iter().filter_map(|s| s.sources.vehicles).collect();
        refreshed.dedup();
        let mut gaps: Vec<i64> = refreshed.windows(2).map(|w| w[1] - w[0]).filter(|&g| g > 8).collect();
        gaps.sort_unstable();
        let (Some(last), Some(gap)) = (refreshed.last(), gaps.get(gaps.len() / 2)) else { return 15 };
        let due = last + gap + SETTLE_SECS + 1 - now;
        // Overdue: look again soon, but not ever faster.
        if due > 0 { due.clamp(3, MAX_AGE_SECS) } else { 10 }
    }
}

impl Sources {
    fn load(ctx: &Ctx) -> ApiResult<Sources> {
        let mut query = ctx.conn.prepare_cached(
            "SELECT ts FROM polls WHERE feed_id = ?1 AND source = ?2 AND outcome = 'new' AND ts > ?3
             ORDER BY ts DESC LIMIT 1",
        )?;
        let mut latest = |source| -> ApiResult<Option<i64>> {
            let mut rows = query.query((ctx.feed.id, source, ctx.now - 600))?;
            Ok(rows.next()?.map(|r| r.get(0)).transpose()?)
        };
        Ok(Sources { vehicles: latest("vehicle_positions")?, trips: latest("trip_update")? })
    }

    /// Whether to act on a change from `old` now, or wait for the other file.
    fn settled(self, old: Sources, now: i64) -> bool {
        let both = self.vehicles != old.vehicles && self.trips != old.trips;
        both || self.vehicles.max(self.trips).is_none_or(|t| now - t >= SETTLE_SECS)
    }
}

impl Snapshot {
    fn new(id: i64, sources: Sources, mut vehicles: Vec<Vehicle>) -> Self {
        for v in &mut vehicles {
            (v.lat, v.lon) = (round5(v.lat), round5(v.lon));
            v.bearing = v.bearing.map(f64::round);
        }
        let newest = |estimated| vehicles.iter().filter(|v| v.estimated == estimated).map(|v| v.ts).max();
        let ts = newest(false).or(newest(true)).unwrap_or(id);
        Snapshot { id, sources, ts, vehicles: vehicles.into_iter().map(|v| (v.run, v)).collect() }
    }

    /// The parts of a vehicle that change as it moves, in the order that
    /// `web/live.js` expects.
    fn moving(&self, v: &Vehicle) -> Value {
        let flags = v.estimated as u8 | (v.stationary as u8) << 1 | (v.off_route as u8) << 2;
        json!([v.run, v.lat, v.lon, v.bearing.map(|b| b as i64), v.delay, self.ts - v.ts, flags])
    }

    /// What turns `old` into `self`; without `old`, everything. Vehicles that
    /// aren't mentioned are as before, and as old relative to `ts` as before.
    fn since(&self, old: Option<&Snapshot>) -> Value {
        let (mut added, mut moved) = (Vec::new(), Vec::new());
        for v in self.vehicles.values() {
            let before = old.and_then(|old| Some((old, old.vehicles.get(&v.run)?)));
            match before {
                Some((old, b)) if b.line == v.line && b.headsign == v.headsign && b.vehicle == v.vehicle => {
                    let row = self.moving(v);
                    if row != old.moving(b) {
                        moved.push(row);
                    }
                }
                _ => added.push(v),
            }
        }
        let gone: Vec<i64> = old.map_or(vec![], |old| {
            let kept: HashSet<_> = self.vehicles.keys().collect();
            old.vehicles.keys().filter(|run| !kept.contains(run)).copied().collect()
        });
        json!({ "id": self.id, "ts": self.ts, "full": old.is_none(), "vehicles": added, "moved": moved, "gone": gone })
    }
}

/// Watch the database for new data from the daemon. Never returns.
pub async fn watch(app: Arc<App>, key: String) {
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        let key = key.clone();
        let result = app.clone().with_conn(move |app, conn| refresh(&app.context(conn, &key)?)).await;
        match result {
            // No schedule yet: nothing to show until there is.
            Ok(()) | Err(ApiError::NotReady) => {}
            Err(_) => {
                tracing::error!("couldn't look for new data; trying again");
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        }
    }
}

/// Take a snapshot if there is something new to show.
fn refresh(ctx: &Ctx) -> ApiResult<()> {
    let updates = &ctx.feed.updates;
    let sources = Sources::load(ctx)?;
    if let Some(latest) = updates.latest() {
        let changed = sources != latest.sources && sources.settled(latest.sources, ctx.now);
        if !changed && ctx.now - latest.id < MAX_AGE_SECS {
            return Ok(());
        }
    }
    updates.push(Snapshot::new(ctx.now, sources, live::current(ctx, None)?));
    Ok(())
}

#[derive(Deserialize)]
pub struct Since {
    since: Option<i64>,
}

pub async fn vehicles(
    State(app): State<Arc<App>>,
    Path(feed): Path<String>,
    Query(q): Query<Since>,
) -> ApiResult<Json<Value>> {
    app.feed(feed, move |ctx| {
        let updates = &ctx.feed.updates;
        if updates.latest().is_none() {
            refresh(ctx)?;
        }
        let latest = updates.latest().ok_or(ApiError::NotReady)?;
        let old =
            updates.recent.lock().expect("updates lock").iter().find(|s| Some(s.id) == q.since).cloned();
        let mut reply = latest.since(old.as_deref());
        reply["next_in"] = json!(updates.next_in(ctx.now));
        Ok(reply)
    })
    .await
}

/// The id of each new snapshot, starting with the current one.
pub async fn events(State(app): State<Arc<App>>, Path(feed): Path<String>) -> ApiResult<Response> {
    let updates = &app.find(&feed)?.updates;
    let newest = updates.newest.lock().expect("updates lock").as_ref().map(|n| n.subscribe());
    let mut newest = newest.ok_or(ApiError::NotReady)?;
    if *newest.borrow() > 0 {
        newest.mark_changed();
    }
    let events = stream::unfold(newest, async |mut newest| {
        newest.changed().await.ok()?;
        let id = *newest.borrow_and_update();
        Some((Ok::<_, Infallible>(Event::default().data(id.to_string())), newest))
    });
    // Tells nginx to pass events on at once, whatever its configuration.
    Ok(([("x-accel-buffering", "no")], Sse::new(events)).into_response())
}

pub fn spawn(app: &Arc<App>) {
    for key in app.feed_keys() {
        tokio::spawn(watch(app.clone(), key));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vehicle(run: i64, lat: f64, ts: i64) -> Vehicle {
        Vehicle {
            run,
            line: Some("3".into()),
            headsign: Some("HERITAGE".into()),
            vehicle: Some("8223".into()),
            lat,
            lon: -114.0,
            bearing: Some(12.4),
            delay: Some(60),
            ts,
            estimated: false,
            stationary: false,
            off_route: false,
        }
    }

    fn snapshot(id: i64, vehicles: Vec<Vehicle>) -> Snapshot {
        Snapshot::new(id, Sources { vehicles: Some(id), trips: Some(id) }, vehicles)
    }

    #[test]
    fn a_difference_mentions_only_what_changed() {
        let old = snapshot(
            1000,
            vec![vehicle(1, 51.0, 990), vehicle(2, 51.1, 990), vehicle(3, 51.2, 990), vehicle(4, 51.3, 990)],
        );
        let mut reassigned = vehicle(4, 51.3, 1020);
        reassigned.vehicle = Some("8300".into());
        // 1 is parked but still reporting; 2 moved; 3 left; 4 changed bus; 5 is new.
        let new = snapshot(
            1030,
            vec![vehicle(1, 51.0, 1020), vehicle(2, 51.123456, 1020), reassigned, vehicle(5, 51.4, 1020)],
        );
        let d = new.since(Some(&old));
        assert_eq!(d["moved"], json!([[2, 51.12346, -114.0, 12, 60, 0, 0]]));
        assert_eq!(d["gone"], json!([3]));
        let mut added: Vec<i64> =
            d["vehicles"].as_array().unwrap().iter().map(|v| v["run"].as_i64().unwrap()).collect();
        added.sort_unstable();
        assert_eq!((added, &d["full"], &d["ts"]), (vec![4, 5], &json!(false), &json!(1020)));

        // A vehicle that stops reporting is mentioned, because its age changes.
        let quiet = snapshot(1060, vec![vehicle(1, 51.0, 1050), vehicle(2, 51.123456, 1020)]);
        assert_eq!(quiet.since(Some(&new))["moved"], json!([[2, 51.12346, -114.0, 12, 60, 30, 0]]));
        assert_eq!(new.since(None)["vehicles"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn the_next_request_is_timed_to_the_next_refresh() {
        let updates = Updates::default();
        assert_eq!(updates.next_in(1000), 15);
        // The second of each pair is a half-written file being completed.
        for id in [1000, 1003, 1030, 1060, 1063, 1090] {
            updates.push(snapshot(id, vec![]));
        }
        assert_eq!(updates.next_in(1092), 1090 + 27 + SETTLE_SECS + 1 - 1092);
        assert_eq!(updates.next_in(1200), 10);
    }

    #[test]
    fn waits_briefly_for_both_files() {
        let s = |v, t| Sources { vehicles: Some(v), trips: Some(t) };
        assert!(!s(130, 100).settled(s(100, 100), 131));
        assert!(s(130, 131).settled(s(100, 100), 131));
        assert!(s(130, 100).settled(s(100, 100), 133));
    }

    #[tokio::test]
    async fn streams_end_at_shutdown() {
        let updates = Updates::default();
        let mut newest = updates.newest.lock().unwrap().as_ref().unwrap().subscribe();
        updates.push(snapshot(1000, vec![]));
        newest.changed().await.unwrap();
        assert_eq!(*newest.borrow_and_update(), 1000);
        updates.close();
        assert!(newest.changed().await.is_err());
    }
}
