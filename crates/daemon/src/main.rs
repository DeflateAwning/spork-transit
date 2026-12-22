//! Follows every configured feed and logs what it publishes.

mod alerts;
mod fetch;
mod static_feed;
mod tracker;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use spork_core::config::{Config, FeedConfig};
use spork_core::db;
use spork_core::realtime::decode_feed;
use tokio::task::block_in_place;
use tokio::time::MissedTickBehavior;
use tracing::{error, info, warn};

use fetch::{Fetched, Outcome, Source};
use tracker::Tracker;

#[derive(Parser)]
#[command(version, about = "Logs GTFS and GTFS-Realtime feeds to the database")]
struct Args {
    #[arg(long, default_value = "spork.toml")]
    config: PathBuf,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let config = Config::load(&Args::parse().config)?;
    let client = reqwest::Client::builder()
        .user_agent(&config.user_agent)
        .connect_timeout(Duration::from_secs(10))
        .build()?;

    let mut tasks = tokio::task::JoinSet::new();
    for (key, feed) in config.feeds.clone() {
        let conn = db::open(&config.database)?;
        let feed_id = db::feed_id(&conn, &key, &feed.name)?;
        info!(feed = key, "following");
        tasks.spawn(static_feed::run(
            conn,
            feed_id,
            key.clone(),
            config.clone(),
            feed.clone(),
            client.clone(),
        ));
        let conn = db::open(&config.database)?;
        let period = Duration::from_secs(config.realtime_poll_secs);
        tasks.spawn(follow_realtime(conn, feed_id, key, feed, client.clone(), period));
    }
    tokio::select! {
        Some(ended) = tasks.join_next() => ended?,
        _ = tokio::signal::ctrl_c() => {
            info!("stopping");
            Ok(())
        }
    }
}

async fn follow_realtime(
    mut conn: rusqlite::Connection,
    feed_id: i64,
    key: String,
    feed: FeedConfig,
    client: reqwest::Client,
    period: Duration,
) -> Result<()> {
    let source = |name, url: &Option<String>| {
        url.as_ref().map(|url| Source::new(name, url, &feed, Duration::from_secs(25)))
    };
    let mut vehicles = source("vehicle_positions", &feed.realtime_feeds.vehicle_positions);
    let mut trips = source("trip_update", &feed.realtime_feeds.trip_update);
    let mut alerts = source("alerts", &feed.realtime_feeds.alerts);
    let mut tracker = Tracker::new(feed_id, feed.clone());

    let mut ticker = tokio::time::interval(period);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        let (v, t, a) =
            tokio::join!(get(&mut vehicles, &client), get(&mut trips, &client), get(&mut alerts, &client));
        let now = jiff::Timestamp::now().as_second();
        // A failure in one source must not hold back the others.
        block_in_place(|| {
            for (kind, result) in [(Kind::Vehicles, v), (Kind::Trips, t), (Kind::Alerts, a)] {
                let Some((name, result)) = result else { continue };
                if let Err(e) = handle(&mut conn, &mut tracker, &feed, kind, name, result, now) {
                    error!(feed = key, source = name, "{e:#}");
                }
            }
        });
    }
}

async fn get(
    source: &mut Option<Source>,
    client: &reqwest::Client,
) -> Option<(&'static str, Result<Fetched>)> {
    let source = source.as_mut()?;
    Some((source.name, source.fetch(client).await))
}

#[derive(Clone, Copy)]
enum Kind {
    Vehicles,
    Trips,
    Alerts,
}

fn handle(
    conn: &mut rusqlite::Connection,
    tracker: &mut Tracker,
    config: &FeedConfig,
    kind: Kind,
    name: &str,
    result: Result<Fetched>,
    now: i64,
) -> Result<()> {
    let feed_id = tracker.feed_id;
    let bytes = match result {
        Ok(Fetched::New { bytes, .. }) => bytes,
        Ok(Fetched::Unchanged) => {
            return fetch::record_poll(conn, feed_id, name, now, Outcome::Unchanged);
        }
        Err(error) => {
            let outcome = Outcome::Error { error: &error, incomplete: false };
            fetch::record_poll(conn, feed_id, name, now, outcome)?;
            return Err(error);
        }
    };
    let feed = decode_feed(&bytes);
    let incomplete = !feed.complete;
    if incomplete {
        warn!(source = name, bytes = bytes.len(), kept = feed.entities.len(), "feed file was cut short");
        if feed.entities.is_empty() {
            let error = &anyhow::anyhow!("the feed file was unreadable");
            return fetch::record_poll(conn, feed_id, name, now, Outcome::Error { error, incomplete });
        }
    }
    let feed_ts = feed.timestamp.filter(|&t| fetch::plausible(t, now)).unwrap_or(now);
    let tx = conn.transaction()?;
    match kind {
        Kind::Vehicles => tracker.vehicles(&tx, &feed, feed_ts)?,
        Kind::Trips => tracker.trip_updates(&tx, &feed, feed_ts)?,
        Kind::Alerts => alerts::store(&tx, feed_id, config, &feed, feed_ts)?,
    }
    fetch::record_poll(&tx, feed_id, name, now, Outcome::New { feed_ts: Some(feed_ts), incomplete })?;
    tx.commit()?;
    Ok(())
}
