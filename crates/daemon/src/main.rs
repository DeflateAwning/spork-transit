//! Follows every configured feed and logs what it publishes.

mod alerts;
mod cadence;
mod fetch;
mod static_feed;
mod tracker;

use std::hash::{DefaultHasher, Hasher};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::Parser;
use spork_core::config::{Config, FeedConfig};
use spork_core::db;
use spork_core::realtime::decode_feed;
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::block_in_place;
use tracing::{debug, error, info, warn};

use cadence::{Cadence, Poll};
use fetch::{Fetched, Outcome, Source};
use tracker::Tracker;

#[derive(Parser)]
#[command(version, about = "Logs GTFS and GTFS-Realtime feeds to the database")]
struct Args {
    #[arg(long, default_value = "spork.toml")]
    config: PathBuf,
    /// Exit with an error unless a running daemon has polled recently.
    #[arg(long)]
    check: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let args = Args::parse();
    let config = Config::load(&args.config)?;
    if args.check {
        return fetch::check(&config, jiff::Timestamp::now().as_second());
    }
    for (feed, variable) in &config.skipped {
        warn!(feed, "not following: it needs an API key in {variable}");
    }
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
        tasks.spawn(follow_realtime(
            conn,
            feed_id,
            key,
            feed,
            client.clone(),
            config.realtime_poll_secs as f64,
            config.realtime_min_poll_secs as f64,
        ));
    }
    tokio::select! {
        Some(ended) = tasks.join_next() => ended?,
        _ = stop_requested() => {
            info!("stopping");
            Ok(())
        }
    }
}

/// Ctrl+C in a terminal, or SIGTERM from Docker or systemd.
async fn stop_requested() {
    let mut term = signal(SignalKind::terminate()).expect("can install a signal handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

/// Poll each realtime file on its own schedule; they don't refresh together.
async fn follow_realtime(
    conn: rusqlite::Connection,
    feed_id: i64,
    key: String,
    feed: FeedConfig,
    client: reqwest::Client,
    fallback: f64,
    fastest: f64,
) -> Result<()> {
    let store = Mutex::new((conn, Tracker::new(feed_id, feed.clone())));
    let follow = async |kind, name, url: &Option<String>| {
        let Some(url) = url else { return };
        let mut source = Source::new(name, url, &feed, Duration::from_secs(25));
        let started = Instant::now();
        let mut cadence = Cadence::new(0.0, fallback, fastest, fastrand::u64(..));
        let mut last_body = None;
        let mut period: Option<f64> = None;
        // Times in a row that the file was cut short.
        let mut cut_short = 0;
        loop {
            let asked = started.elapsed().as_secs_f64();
            let mut result = source.fetch(&client).await;
            // For servers without ETags.
            if let Ok(Fetched::New { bytes, .. }) = &result {
                let body = Some(hash(bytes));
                if body == last_body {
                    result = Ok(Fetched::Unchanged);
                }
                last_body = body;
            }
            let poll = match &result {
                // The rest of a file we already know is new.
                Ok(Fetched::New { .. }) if cut_short > 0 => Poll::Unchanged,
                Ok(Fetched::New { .. }) => Poll::New,
                Ok(Fetched::Unchanged) => Poll::Unchanged,
                Err(_) => Poll::Failed { retry_after: source.retry_after },
            };
            let new = matches!(poll, Poll::New);
            let still_cut_short = cut_short > 0 && matches!(result, Ok(Fetched::Unchanged));
            let mut next = cadence.after_poll(asked, poll);
            if new && let Some(window) = cadence.last_window() {
                debug!(feed = key, source = name, "refreshed at most {window:.1} s before we looked");
            }
            let learned = cadence.rhythm().map(|r| r.period);
            let same = match (learned, period) {
                (Some(a), Some(b)) => (a - b).abs() < 2.0,
                (a, b) => a.is_none() && b.is_none(),
            };
            if !same {
                match learned {
                    Some(secs) => info!(feed = key, source = name, "refreshes about every {secs:.0} s"),
                    None => info!(feed = key, source = name, "no regular refreshes at the moment"),
                }
                period = learned;
            }

            let now = jiff::Timestamp::now().as_second();
            block_in_place(|| {
                let (conn, tracker) = &mut *store.lock().unwrap();
                match handle(conn, tracker, &feed, kind, name, result, now) {
                    // We probably caught it being written. Look again soon, but
                    // not forever: some files are left that way.
                    Ok(incomplete) if (incomplete || still_cut_short) && cut_short < 3 => {
                        cut_short += 1;
                        source.etag = None;
                        next = next.min(asked + fastest);
                    }
                    Ok(_) => cut_short = 0,
                    Err(e) => {
                        cut_short = 0;
                        error!(feed = key, source = name, "{e:#}");
                    }
                }
            });
            // A quota leaves no room for learning, second looks or quick retries.
            if let Some(secs) = feed.realtime_poll_secs {
                next = asked + (secs as f64).max(source.retry_after.unwrap_or(0.0));
            }
            tokio::time::sleep_until((started + Duration::from_secs_f64(next)).into()).await;
        }
    };
    let urls = &feed.realtime_feeds;
    tokio::join!(
        follow(Kind::Vehicles, "vehicle_positions", &urls.vehicle_positions),
        follow(Kind::Trips, "trip_update", &urls.trip_update),
        follow(Kind::Alerts, "alerts", &urls.alerts),
    );
    // Only a feed without any realtime files gets here.
    std::future::pending().await
}

fn hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

#[derive(Clone, Copy)]
enum Kind {
    Vehicles,
    Trips,
    Alerts,
}

/// Store what a poll returned. Returns whether the file was cut short.
fn handle(
    conn: &mut rusqlite::Connection,
    tracker: &mut Tracker,
    config: &FeedConfig,
    kind: Kind,
    name: &str,
    result: Result<Fetched>,
    now: i64,
) -> Result<bool> {
    let feed_id = tracker.feed_id;
    let period = config.realtime_poll_secs.unwrap_or(0) as i64;
    let bytes = match result {
        Ok(Fetched::New { bytes, .. }) => bytes,
        Ok(Fetched::Unchanged) => {
            fetch::record_poll(conn, feed_id, name, now, period, Outcome::Unchanged)?;
            return Ok(false);
        }
        Err(error) => {
            let outcome = Outcome::Error { error: &error, incomplete: false };
            fetch::record_poll(conn, feed_id, name, now, period, outcome)?;
            return Err(error);
        }
    };
    let feed = decode_feed(&bytes);
    let incomplete = !feed.complete;
    if incomplete {
        warn!(source = name, bytes = bytes.len(), kept = feed.entities.len(), "feed file was cut short");
        if feed.entities.is_empty() {
            let error = &anyhow::anyhow!("the feed file was unreadable");
            fetch::record_poll(conn, feed_id, name, now, period, Outcome::Error { error, incomplete })?;
            return Ok(true);
        }
    }
    let feed_ts = feed.timestamp.filter(|&t| fetch::plausible(t, now)).unwrap_or(now);
    let tx = db::begin_write(conn)?;
    match kind {
        Kind::Vehicles => tracker.vehicles(&tx, &feed, feed_ts)?,
        Kind::Trips => tracker.trip_updates(&tx, &feed, feed_ts)?,
        Kind::Alerts => alerts::store(&tx, feed_id, config, &feed, feed_ts)?,
    }
    fetch::record_poll(&tx, feed_id, name, now, period, Outcome::New { feed_ts: Some(feed_ts), incomplete })?;
    tx.commit()?;
    Ok(incomplete)
}
