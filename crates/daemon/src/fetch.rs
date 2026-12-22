use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use reqwest::StatusCode;
use reqwest::header::{ETAG, IF_NONE_MATCH, RETRY_AFTER};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use spork_core::config::{Config, FeedConfig};

/// One URL, remembering its ETag so unchanged files aren't downloaded again.
pub struct Source {
    pub name: &'static str,
    url: String,
    headers: Vec<(String, String)>,
    timeout: Duration,
    pub etag: Option<String>,
    /// Seconds the server asked us to wait, if the last fetch was refused.
    pub retry_after: Option<f64>,
}

pub enum Fetched {
    Unchanged,
    New { bytes: Vec<u8>, etag: Option<String> },
}

impl Source {
    pub fn new(name: &'static str, url: &str, feed: &FeedConfig, timeout: Duration) -> Self {
        let headers = feed.headers.clone().into_iter().collect();
        Source { name, url: url.into(), headers, timeout, etag: None, retry_after: None }
    }

    pub async fn fetch(&mut self, client: &reqwest::Client) -> Result<Fetched> {
        self.retry_after = None;
        let mut request = client.get(&self.url).timeout(self.timeout);
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        if let Some(etag) = &self.etag {
            request = request.header(IF_NONE_MATCH, etag);
        }
        // Download links redirect to signed URLs, which don't belong in logs.
        let response = request.send().await.map_err(|e| e.without_url())?;
        match response.status() {
            StatusCode::NOT_MODIFIED => return Ok(Fetched::Unchanged),
            StatusCode::OK => {}
            other => {
                let wait = response.headers().get(RETRY_AFTER).and_then(|v| v.to_str().ok());
                self.retry_after = wait.and_then(|v| v.parse::<u32>().ok()).map(f64::from);
                bail!("{} returned {other}", self.name)
            }
        }
        let etag = response.headers().get(ETAG).and_then(|v| v.to_str().ok()).map(String::from);
        let bytes = response.bytes().await.map_err(|e| e.without_url())?.to_vec();
        self.etag = etag.clone();
        Ok(Fetched::New { bytes, etag })
    }
}

/// Some feeds contain uninitialised timestamps. Accept only recent ones.
pub fn plausible(ts: i64, now: i64) -> bool {
    (now - 6 * 3600..=now + 120).contains(&ts)
}

/// Data older than this counts as an outage. Calgary normally refreshes every
/// 30 seconds.
pub const FRESH_SECS: i64 = 180;
/// If polls are further apart than this, or than two polling periods, the
/// daemon wasn't watching in between.
const MAX_POLL_GAP_SECS: i64 = 120;

pub enum Outcome<'a> {
    New { feed_ts: Option<i64>, incomplete: bool },
    Unchanged,
    Error { error: &'a anyhow::Error, incomplete: bool },
}

struct Status {
    checked_at: i64,
    feed_ts: Option<i64>,
}

/// Update the current state of a source.
pub fn record_status(
    conn: &Connection,
    feed_id: i64,
    source: &str,
    now: i64,
    outcome: &Outcome,
) -> Result<()> {
    let (ok_at, feed_ts, error) = match outcome {
        Outcome::New { feed_ts, .. } => (Some(now), *feed_ts, None),
        Outcome::Unchanged => (Some(now), None, None),
        Outcome::Error { error, .. } => (None, None, Some(format!("{error:#}"))),
    };
    conn.prepare_cached(
        "INSERT INTO fetch_status (feed_id, source, checked_at, ok_at, feed_ts, error)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (feed_id, source) DO UPDATE SET
            checked_at = excluded.checked_at,
            ok_at = coalesce(excluded.ok_at, ok_at),
            feed_ts = max(coalesce(excluded.feed_ts, feed_ts), coalesce(feed_ts, 0)),
            error = excluded.error",
    )?
    .execute(params![feed_id, source, now, ok_at, feed_ts, error])?;
    Ok(())
}

/// Log a poll of a realtime source for the refresh-rate and uptime statistics.
pub fn record_poll(
    conn: &Connection,
    feed_id: i64,
    source: &str,
    now: i64,
    period: i64,
    outcome: Outcome,
) -> Result<()> {
    let before = conn
        .prepare_cached("SELECT checked_at, feed_ts FROM fetch_status WHERE feed_id = ?1 AND source = ?2")?
        .query_row(params![feed_id, source], |r| Ok(Status { checked_at: r.get(0)?, feed_ts: r.get(1)? }))
        .optional()?;
    record_status(conn, feed_id, source, now, &outcome)?;

    let (kind, incomplete, new_ts) = match outcome {
        Outcome::New { feed_ts, incomplete } => ("new", incomplete, feed_ts),
        Outcome::Unchanged => ("unchanged", false, None),
        Outcome::Error { incomplete, .. } => ("error", incomplete, None),
    };
    let max_gap = MAX_POLL_GAP_SECS.max(2 * period);
    let gap = before.as_ref().map(|b| now - b.checked_at).filter(|g| (0..=max_gap).contains(g));
    let old_ts = before.as_ref().and_then(|b| b.feed_ts);
    // An interval that spans time we weren't watching says nothing about the agency.
    let refresh = match (gap, old_ts, new_ts) {
        (Some(_), Some(old), Some(new)) if new > old => Some(new - old),
        _ => None,
    };
    let monitored = gap.unwrap_or(0);
    let current = new_ts.max(old_ts);
    let up = if current.is_some_and(|ts| now - ts <= FRESH_SECS) { monitored } else { 0 };
    conn.prepare_cached("INSERT OR REPLACE INTO polls VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?
        .execute(params![feed_id, source, now, kind, incomplete, refresh, monitored, up])?;
    conn.prepare_cached(
        "INSERT INTO health_hourly VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?7, ?8, ?9)
         ON CONFLICT (feed_id, source, hour) DO UPDATE SET
            polls = polls + 1,
            errors = errors + excluded.errors,
            incomplete = incomplete + excluded.incomplete,
            refreshes = refreshes + excluded.refreshes,
            refresh_secs = refresh_secs + excluded.refresh_secs,
            max_refresh_secs = max(max_refresh_secs, excluded.max_refresh_secs),
            monitored_secs = monitored_secs + excluded.monitored_secs,
            up_secs = up_secs + excluded.up_secs",
    )?
    .execute(params![
        feed_id,
        source,
        now - now.rem_euclid(3600),
        kind == "error",
        incomplete,
        refresh.is_some(),
        refresh.unwrap_or(0),
        monitored,
        up
    ])?;
    Ok(())
}

/// For container health checks. Judges only whether we are polling: an agency
/// outage is not fixed by restarting the daemon.
pub fn check(config: &Config, now: i64) -> Result<()> {
    let conn = Connection::open_with_flags(&config.database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(Duration::from_secs(3))?;
    for (key, feed) in &config.feeds {
        let polled: Option<i64> = conn.query_row(
            "SELECT max(checked_at) FROM fetch_status s JOIN feeds f ON f.id = s.feed_id
             WHERE f.key = ?1 AND s.source != 'static'",
            [key],
            |r| r.get(0),
        )?;
        let age = now - polled.with_context(|| format!("{key} has never been polled"))?;
        ensure!(age <= 180 + config.poll_secs(feed) as i64, "{key} was last polled {age} s ago");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spork_core::db;

    #[test]
    fn slowly_polled_feeds_are_still_monitored() {
        let conn = db::open_in_memory().unwrap();
        let id = db::feed_id(&conn, "t", "T").unwrap();
        for t in [7200, 7470, 7740] {
            let outcome = Outcome::New { feed_ts: Some(t - 20), incomplete: false };
            record_poll(&conn, id, "v", t, 270, outcome).unwrap();
        }
        let row: (i64, i64) = conn
            .query_row("SELECT monitored_secs, up_secs FROM health_hourly", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(row, (540, 540));
    }

    #[test]
    fn health_separates_agency_outages_from_our_own() {
        let conn = db::open_in_memory().unwrap();
        let id = db::feed_id(&conn, "t", "T").unwrap();
        let new = |ts| Outcome::New { feed_ts: Some(ts), incomplete: false };
        let t = 7200;
        record_poll(&conn, id, "v", t, 15, new(t - 5)).unwrap();
        record_poll(&conn, id, "v", t + 30, 15, new(t + 25)).unwrap();
        record_poll(&conn, id, "v", t + 60, 15, Outcome::Unchanged).unwrap();
        // We stop polling for half an hour, then find a fresh feed: no outage.
        record_poll(&conn, id, "v", t + 1860, 15, new(t + 1855)).unwrap();
        // The agency stalls.
        for s in (1960..=2260).step_by(100) {
            record_poll(&conn, id, "v", t + s, 15, Outcome::Unchanged).unwrap();
        }
        let row: [i64; 5] = conn
            .query_row(
                "SELECT polls, refreshes, refresh_secs, monitored_secs, up_secs FROM health_hourly",
                [],
                |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?]),
            )
            .unwrap();
        // Up: 60 s at first, then 100 s before the data passes 180 s of age.
        assert_eq!(row, [8, 1, 30, 460, 160]);
    }
}
