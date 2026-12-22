use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use spork_core::config::{Config, FeedConfig};
use spork_core::static_gtfs::{self, Ingest, sha256_hex};
use tokio::task::block_in_place;
use tracing::{error, info};

use crate::fetch::{self, Fetched, Outcome, Source};

const NAME: &str = "static";
/// Unpacking a large city's schedule can take 2 GB of memory, so feeds take
/// turns.
static LOADING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const RETRY: Duration = Duration::from_secs(300);

pub async fn run(
    mut conn: Connection,
    feed_id: i64,
    key: String,
    config: Config,
    feed: FeedConfig,
    client: reqwest::Client,
) -> Result<()> {
    let mut source = Source::new(NAME, &feed.static_feed, &feed, Duration::from_secs(300));
    source.etag = conn
        .query_row(
            "SELECT etag FROM fetch_status WHERE feed_id = ?1 AND source = ?2",
            params![feed_id, NAME],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let archive = config.archive_dir.join(&key);
    loop {
        let result = source.fetch(&client).await;
        let turn = LOADING.lock().await;
        let now = jiff::Timestamp::now().as_second();
        let result = result
            .and_then(|fetched| block_in_place(|| store(&mut conn, feed_id, &feed, &archive, fetched, now)));
        drop(turn);
        let wait = match &result {
            Ok(()) => Duration::from_secs(config.static_poll_secs),
            Err(e) => {
                error!(feed = key, "schedule: {e:#}");
                source.etag = None; // don't let a 304 hide a file we failed to load
                RETRY
            }
        };
        if let Err(error) = &result {
            fetch::record_status(&conn, feed_id, NAME, now, &Outcome::Error { error, incomplete: false })?;
        }
        tokio::time::sleep(wait).await;
    }
}

fn store(
    conn: &mut Connection,
    feed_id: i64,
    feed: &FeedConfig,
    archive: &Path,
    fetched: Fetched,
    now: i64,
) -> Result<()> {
    let Fetched::New { bytes, etag } = fetched else {
        conn.execute(
            "UPDATE feed_versions SET last_seen_at = ?2
             WHERE id = (SELECT id FROM feed_versions WHERE feed_id = ?1
                         ORDER BY last_seen_at DESC, id DESC LIMIT 1)",
            params![feed_id, now],
        )?;
        return fetch::record_status(conn, feed_id, NAME, now, &Outcome::Unchanged);
    };
    info!(bytes = bytes.len(), "schedule downloaded");
    match static_gtfs::ingest(conn, feed_id, feed, &bytes, now)? {
        Ingest::AlreadyKnown(id) => info!(version = id, "schedule version already stored"),
        Ingest::New(id) => info!(version = id, "stored new schedule version"),
    }
    std::fs::create_dir_all(archive)?;
    let path = archive.join(format!("{}.zip", sha256_hex(&bytes)));
    if !path.exists() {
        let partial = path.with_extension("part");
        std::fs::write(&partial, &bytes)?;
        std::fs::rename(&partial, &path)?;
    }
    fetch::record_status(conn, feed_id, NAME, now, &Outcome::New { feed_ts: None, incomplete: false })?;
    conn.execute(
        "UPDATE fetch_status SET etag = ?3 WHERE feed_id = ?1 AND source = ?2",
        params![feed_id, NAME, etag],
    )?;
    Ok(())
}
