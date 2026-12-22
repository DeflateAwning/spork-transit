use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

/// Applied in order; `PRAGMA user_version` counts how many have run. Append
/// only: databases already in use have run the earlier ones.
const MIGRATIONS: &[&str] = &[
    include_str!("schema.sql"),
    // Finding which vehicle someone was on, for lost items.
    "CREATE INDEX stop_events_by_stop ON stop_events(stop_id, ts);
     CREATE INDEX runs_by_vehicle ON runs(feed_id, vehicle_id, last_seen);",
];

/// Open the database, creating it on first use. WAL mode lets the server read
/// while the daemon writes.
pub fn open(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    conn.busy_timeout(Duration::from_secs(20))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.set_prepared_statement_cache_capacity(64);
    migrate(&mut conn)?;
    Ok(conn)
}

/// Start a transaction that will write. It waits its turn now: one that starts
/// by reading fails at its first write if another feed wrote in between.
pub fn begin_write(conn: &mut Connection) -> Result<Transaction<'_>> {
    Ok(conn.transaction_with_behavior(TransactionBehavior::Immediate)?)
}

pub fn open_in_memory() -> Result<Connection> {
    let mut conn = Connection::open_in_memory()?;
    migrate(&mut conn)?;
    Ok(conn)
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let version =
        |c: &Connection| c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).map(|v| v as usize);
    if version(conn)? == MIGRATIONS.len() {
        return Ok(());
    }
    // Take the write lock first: daemon and server may start together.
    let tx = begin_write(conn)?;
    let done = version(&tx)?;
    if done > MIGRATIONS.len() {
        bail!("the database is from a newer version of this program");
    }
    for sql in &MIGRATIONS[done..] {
        tx.execute_batch(sql)?;
    }
    tx.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
    tx.commit()?;
    Ok(())
}

pub fn feed_id(conn: &Connection, key: &str, name: &str) -> Result<i64> {
    Ok(conn.query_row(
        "INSERT INTO feeds (key, name) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET name = excluded.name RETURNING id",
        params![key, name],
        |r| r.get(0),
    )?)
}

/// The feed's time zone, or None before the first schedule is loaded.
pub fn feed_timezone(conn: &Connection, feed_id: i64) -> Result<Option<TimeZone>> {
    let name: Option<String> = conn
        .query_row("SELECT timezone FROM feeds WHERE id = ?1", [feed_id], |r| r.get(0))
        .optional()?
        .flatten();
    Ok(name.map(|n| TimeZone::get(&n)).transpose()?)
}
