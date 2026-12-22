use std::time::Duration;

use anyhow::{Result, bail};
use reqwest::StatusCode;
use reqwest::header::{ETAG, IF_NONE_MATCH};
use rusqlite::{Connection, params};
use spork_core::config::FeedConfig;

/// One URL, remembering its ETag so unchanged files aren't downloaded again.
pub struct Source {
    pub name: &'static str,
    url: String,
    headers: Vec<(String, String)>,
    timeout: Duration,
    pub etag: Option<String>,
}

pub enum Fetched {
    Unchanged,
    New { bytes: Vec<u8>, etag: Option<String> },
}

impl Source {
    pub fn new(name: &'static str, url: &str, feed: &FeedConfig, timeout: Duration) -> Self {
        let headers = feed.headers.clone().into_iter().collect();
        Source { name, url: url.into(), headers, timeout, etag: None }
    }

    pub async fn fetch(&mut self, client: &reqwest::Client) -> Result<Fetched> {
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
            other => bail!("{} returned {other}", self.name),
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

/// Note the outcome of a poll. `Ok(None)` means the file hadn't changed.
pub fn record(
    conn: &Connection,
    feed_id: i64,
    source: &str,
    now: i64,
    outcome: Result<Option<i64>, &anyhow::Error>,
) -> Result<()> {
    let (ok_at, feed_ts, error) = match outcome {
        Ok(ts) => (Some(now), ts, None),
        Err(e) => (None, None, Some(format!("{e:#}"))),
    };
    conn.prepare_cached(
        "INSERT INTO fetch_status (feed_id, source, checked_at, ok_at, feed_ts, error)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (feed_id, source) DO UPDATE SET
            checked_at = excluded.checked_at,
            ok_at = coalesce(excluded.ok_at, ok_at),
            feed_ts = coalesce(excluded.feed_ts, feed_ts),
            error = excluded.error",
    )?
    .execute(params![feed_id, source, now, ok_at, feed_ts, error])?;
    Ok(())
}

pub fn record_incomplete(conn: &Connection, feed_id: i64, source: &str) -> Result<()> {
    conn.execute(
        "UPDATE fetch_status SET incomplete = incomplete + 1 WHERE feed_id = ?1 AND source = ?2",
        params![feed_id, source],
    )?;
    Ok(())
}
