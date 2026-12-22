use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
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
    // Keep the original first: it matters most if we then fail to load it. If it
    // can't be saved, that must not stop the schedule from being used.
    let saved = save(archive, &bytes);
    match static_gtfs::ingest(conn, feed_id, feed, &bytes, now)? {
        Ingest::AlreadyKnown(id) => info!(version = id, "schedule version already stored"),
        Ingest::New(id) => info!(version = id, "stored new schedule version"),
    }
    saved.with_context(|| format!("saving the zip in {}", archive.display()))?;
    fetch::record_status(conn, feed_id, NAME, now, &Outcome::New { feed_ts: None, incomplete: false })?;
    conn.execute(
        "UPDATE fetch_status SET etag = ?3 WHERE feed_id = ?1 AND source = ?2",
        params![feed_id, NAME, etag],
    )?;
    Ok(())
}

/// Keep a copy, named by its hash. Anything that isn't a zip is skipped: a site
/// that is down may send a different error page every time.
fn save(archive: &Path, bytes: &[u8]) -> Result<()> {
    let path = archive.join(format!("{}.zip", sha256_hex(bytes)));
    if !bytes.starts_with(b"PK") || path.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(archive)?;
    let partial = path.with_extension("part");
    std::fs::write(&partial, bytes)?;
    std::fs::rename(&partial, &path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use spork_core::db;
    use spork_core::schedule::{version_for_date, version_or_latest};
    use zip::write::SimpleFileOptions;

    use super::*;

    /// A schedule with one trip, leaving at `departs`.
    fn schedule(departs: &str) -> Vec<(&'static str, String)> {
        vec![
            ("agency.txt", "agency_timezone\nAmerica/Edmonton\n".into()),
            ("stops.txt", "stop_id,stop_name,stop_lat,stop_lon\nA,A,51.0,-114.0\nB,B,51.1,-114.0\n".into()),
            ("routes.txt", "route_id,route_short_name,route_type\n3,3,3\n".into()),
            ("trips.txt", "trip_id,service_id,route_id\nT,S,3\n".into()),
            (
                "stop_times.txt",
                format!(
                    "trip_id,stop_sequence,stop_id,arrival_time,departure_time\nT,1,A,{departs},{departs}\nT,2,B,23:00:00,23:00:00\n"
                ),
            ),
            ("calendar_dates.txt", "service_id,date,exception_type\nS,20261222,1\n".into()),
        ]
    }

    fn zipped(files: &[(&str, String)]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, text) in files {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    struct Setup {
        conn: Connection,
        feed_id: i64,
        feed: FeedConfig,
        archive: std::path::PathBuf,
    }

    impl Setup {
        fn new(test: &str) -> Self {
            let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spork.toml");
            let conn = db::open_in_memory().unwrap();
            let feed_id = db::feed_id(&conn, "t", "T").unwrap();
            let feed = Config::load(&shipped).unwrap().feeds["calgary_transit"].clone();
            let unique = format!("spork-{test}-{}-{}", std::process::id(), fastrand::u64(..));
            Setup { conn, feed_id, feed, archive: std::env::temp_dir().join(unique) }
        }

        fn publish(&mut self, bytes: &[u8], now: i64) -> Result<()> {
            let fetched = Fetched::New { bytes: bytes.to_vec(), etag: None };
            store(&mut self.conn, self.feed_id, &self.feed, &self.archive, fetched, now)
        }

        fn unchanged(&mut self, now: i64) {
            store(&mut self.conn, self.feed_id, &self.feed, &self.archive, Fetched::Unchanged, now).unwrap();
        }

        /// When the trip leaves according to the schedule in use on `day`.
        fn departs(&self, day: i8) -> i64 {
            let version =
                version_or_latest(&self.conn, self.feed_id, jiff::civil::date(2026, 12, day)).unwrap();
            self.conn
                .query_row("SELECT start_secs / 3600 FROM trips WHERE version_id = ?1", [version], |r| {
                    r.get(0)
                })
                .unwrap()
        }

        fn archived(&self) -> Vec<Vec<u8>> {
            let Ok(files) = std::fs::read_dir(&self.archive) else { return vec![] };
            files.map(|f| std::fs::read(f.unwrap().path()).unwrap()).collect()
        }
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.archive);
        }
    }

    #[test]
    fn a_withdrawn_schedule_is_not_used() {
        let mut s = Setup::new("withdrawn");
        let (good, bad) = (zipped(&schedule("08:00:00")), zipped(&schedule("09:00:00")));
        s.publish(&good, 1000).unwrap();
        s.publish(&bad, 2000).unwrap();
        assert_eq!(s.departs(22), 9);
        s.unchanged(2500);
        assert_eq!(s.departs(22), 9);

        s.publish(&good, 3000).unwrap();
        s.unchanged(4000);
        assert_eq!(s.departs(22), 8);
        // Also on a day that neither covers.
        assert_eq!(version_for_date(&s.conn, s.feed_id, jiff::civil::date(2026, 12, 25)).unwrap(), None);
        assert_eq!(s.departs(25), 8);
        assert_eq!(s.archived().len(), 2);
    }

    #[test]
    fn a_schedule_that_fails_to_load_is_kept() {
        let mut s = Setup::new("broken");
        let good = zipped(&schedule("08:00:00"));
        s.publish(&good, 1000).unwrap();
        let mut files = schedule("09:00:00");
        files.retain(|(name, _)| *name != "trips.txt");
        let broken = zipped(&files);
        // The daemon tries again every few minutes.
        for now in [2000, 2300] {
            assert!(s.publish(&broken, now).is_err());
        }
        let archived = s.archived();
        assert!(archived.len() == 2 && archived.contains(&broken), "{} files", archived.len());
        assert_eq!(s.departs(22), 8);
    }

    #[test]
    fn error_pages_are_not_kept() {
        let mut s = Setup::new("page");
        assert!(s.publish(b"<html>Down for maintenance</html>", 1000).is_err());
        assert!(s.archived().is_empty());
    }

    #[test]
    fn a_full_disk_does_not_hold_up_a_new_schedule() {
        let mut s = Setup::new("disk");
        // A file where the directory should be makes every write fail.
        std::fs::write(&s.archive, "").unwrap();
        assert!(s.publish(&zipped(&schedule("08:00:00")), 1000).is_err());
        let used = s.departs(22);
        std::fs::remove_file(&s.archive).unwrap();
        assert_eq!(used, 8);
    }
}
