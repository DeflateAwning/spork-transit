use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension, params};

const SCHEMA_VERSION: i64 = 1;

/// Open the database, creating it on first use. WAL mode lets the server read
/// while the daemon writes.
pub fn open(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut conn =
        Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    conn.busy_timeout(Duration::from_secs(20))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.set_prepared_statement_cache_capacity(64);
    migrate(&mut conn)?;
    Ok(conn)
}

pub fn open_in_memory() -> Result<Connection> {
    let mut conn = Connection::open_in_memory()?;
    migrate(&mut conn)?;
    Ok(conn)
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let version = |c: &Connection| c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0));
    if version(conn)? == SCHEMA_VERSION {
        return Ok(());
    }
    // Take the write lock first: daemon and server may start together.
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    match version(&tx)? {
        0 => {
            tx.execute_batch(include_str!("schema.sql"))?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        SCHEMA_VERSION => {}
        other => bail!("database schema {other} is newer than this program ({SCHEMA_VERSION})"),
    }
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
