use std::collections::BTreeSet;

use anyhow::Result;
use rusqlite::{Connection, params};
use spork_core::config::FeedConfig;
use spork_core::realtime::{Alert, Feed, TranslatedString};
use spork_core::static_gtfs::sha256_hex;

const EFFECTS: [&str; 11] = [
    "NO_SERVICE",
    "REDUCED_SERVICE",
    "SIGNIFICANT_DELAYS",
    "DETOUR",
    "ADDITIONAL_SERVICE",
    "MODIFIED_SERVICE",
    "OTHER_EFFECT",
    "UNKNOWN_EFFECT",
    "STOP_MOVED",
    "NO_EFFECT",
    "ACCESSIBILITY_ISSUE",
];

/// Calgary leaves the effect field empty and hides it in the description as
/// `<div data-effect="DETOUR">`.
fn effect(alert: &Alert, description: &str) -> &'static str {
    let index = alert.effect.and_then(|e| usize::try_from(e - 1).ok());
    let embedded = description
        .split_once("data-effect=\"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(name, _)| name);
    index
        .and_then(|i| EFFECTS.get(i).copied())
        .filter(|e| *e != "UNKNOWN_EFFECT")
        .or_else(|| EFFECTS.into_iter().find(|e| Some(*e) == embedded))
        .unwrap_or("UNKNOWN_EFFECT")
}

pub fn store(conn: &Connection, feed_id: i64, config: &FeedConfig, feed: &Feed, now: i64) -> Result<()> {
    let text = |t: &Option<TranslatedString>| t.as_ref().map_or("", |t| t.best()).to_string();
    let mut upsert = conn.prepare_cached(
        "INSERT INTO alerts (feed_id, alert_id, hash, effect, header, description, url,
                             active_start, active_end, first_seen, last_seen)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)
         ON CONFLICT (feed_id, alert_id, hash) DO UPDATE
            SET last_seen = excluded.last_seen, removed_at = NULL
         RETURNING id",
    )?;
    let mut target = conn.prepare_cached("INSERT OR IGNORE INTO alert_targets VALUES (?1, ?2, ?3)")?;
    for entity in &feed.entities {
        let Some(alert) = &entity.alert else { continue };
        let (header, description, url) =
            (text(&alert.header_text), text(&alert.description_text), text(&alert.url));
        let as_i64 = |t: Option<u64>| t.and_then(|t| i64::try_from(t).ok()).filter(|&t| t > 0);
        let start = alert.active_period.iter().filter_map(|p| as_i64(p.start)).min();
        // An open-ended period means the alert has no known end.
        let ends: Option<Vec<i64>> = alert.active_period.iter().map(|p| as_i64(p.end)).collect();
        let end = ends.and_then(|e| e.into_iter().max());
        let targets: BTreeSet<(&str, &str)> = alert
            .informed_entity
            .iter()
            .map(|e| {
                let route = e.route_id.as_deref().or(e.trip.as_ref().and_then(|t| t.route_id.as_deref()));
                (route.map_or("", |r| config.line_key(r)), e.stop_id.as_deref().unwrap_or(""))
            })
            .collect();
        let effect = effect(alert, &description);
        let hash = sha256_hex(
            format!("{effect}\0{header}\0{description}\0{url}\0{start:?}\0{end:?}\0{targets:?}").as_bytes(),
        );
        let id: i64 = upsert.query_row(
            params![feed_id, entity.id, hash, effect, header, description, url, start, end, now],
            |r| r.get(0),
        )?;
        for (line, stop) in targets {
            target.execute(params![id, line, stop])?;
        }
    }
    if feed.complete {
        conn.prepare_cached(
            "UPDATE alerts SET removed_at = ?2
             WHERE feed_id = ?1 AND removed_at IS NULL AND last_seen < ?2",
        )?
        .execute(params![feed_id, now])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spork_core::db;
    use spork_core::realtime::{Entity, EntitySelector, Translation};

    fn feed(ids: &[&str], complete: bool) -> Feed {
        let entity = |id: &&str| Entity {
            id: id.to_string(),
            alert: Some(Alert {
                informed_entity: vec![EntitySelector { route_id: Some("3-1".into()), ..Default::default() }],
                description_text: Some(TranslatedString {
                    translation: vec![Translation {
                        text: "<div data-effect=\"DETOUR\"></div>x".into(),
                        language: None,
                    }],
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        Feed { timestamp: None, entities: ids.iter().map(entity).collect(), complete }
    }

    #[test]
    fn alerts_end_only_when_missing_from_a_complete_feed() {
        let conn = db::open_in_memory().unwrap();
        let id = db::feed_id(&conn, "t", "T").unwrap();
        let config: FeedConfig = FeedConfig {
            name: "T".into(),
            attribution: String::new(),
            center: [0.0, 0.0],
            realtime_poll_secs: None,
            unit_number_in_label: false,
            headers: Default::default(),
            static_feed: String::new(),
            realtime_feeds: spork_core::config::RealtimeFeeds {
                vehicle_positions: None,
                trip_update: None,
                alerts: None,
            },
            route_id_suffix_separator: Some("-".into()),
            line_colors: Default::default(),
            lost_property_url: None,
            fleet: vec![],
        };
        let removed = |alert: &str| -> Option<i64> {
            conn.query_row("SELECT removed_at FROM alerts WHERE alert_id = ?1", [alert], |r| r.get(0))
                .unwrap()
        };
        store(&conn, id, &config, &feed(&["a", "b"], true), 100).unwrap();
        store(&conn, id, &config, &feed(&["a"], false), 200).unwrap();
        assert_eq!(removed("b"), None);
        store(&conn, id, &config, &feed(&["a"], true), 300).unwrap();
        assert_eq!((removed("a"), removed("b")), (None, Some(300)));
        store(&conn, id, &config, &feed(&["a", "b"], true), 400).unwrap();
        assert_eq!(removed("b"), None);
        let (line, effect): (String, String) = conn
            .query_row(
                "SELECT line, effect FROM alert_targets JOIN alerts ON id = alert_pk LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((line.as_str(), effect.as_str()), ("3", "DETOUR"));
    }
}
