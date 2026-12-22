use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, LazyLock};

use ammonia::Builder;
use axum::Json;
use axum::extract::{Path, Query, State};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::state::{ApiResult, App};

#[derive(Deserialize)]
pub struct AlertQuery {
    line: Option<String>,
    stop: Option<String>,
}

#[derive(Serialize)]
struct Alert {
    id: String,
    effect: String,
    title: String,
    html: String,
    url: Option<String>,
    /// When the agency says it applies from, else when we first saw it.
    started: i64,
    first_seen: i64,
    /// Announced end; often a placeholder the agency keeps extending.
    expected_end: Option<i64>,
    /// When it really ended: it expired or was withdrawn.
    ended: Option<i64>,
    /// How many times the text or details changed.
    edits: i64,
    lines: BTreeSet<String>,
    stops: BTreeSet<String>,
}

/// Alerts with a formatting-only subset of HTML.
static SANITIZER: LazyLock<Builder<'static>> = LazyLock::new(|| {
    let mut b = Builder::default();
    b.tags(HashSet::from(["p", "br", "ul", "ol", "li", "b", "strong", "i", "em", "a", "h3", "h4"]))
        .url_schemes(HashSet::from(["http", "https", "mailto", "tel"]))
        .link_rel(Some("noopener noreferrer"));
    b
});

fn plain_text(html: &str) -> String {
    // Keep words from running together where a tag separated them.
    let spaced = html.replace('<', " <");
    let text = Builder::empty().clean(&spaced).to_string();
    let text = text
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Calgary leaves headers blank, so fall back to the start of the description.
fn title(header: &str, description: &str) -> String {
    const MAX: usize = 110;
    let header = plain_text(header);
    let text = if header.is_empty() { plain_text(description) } else { header };
    // A full stop only ends the title if a new sentence follows ("7 a.m. - 7 p.m.").
    let end = text
        .match_indices(". ")
        .map(|(i, _)| i)
        .find(|&i| {
            let last_word = text[..i].rsplit(' ').next().unwrap_or("");
            i >= 25
                && !last_word.contains('.')
                && last_word.len() > 2
                && text[i + 2..].starts_with(char::is_uppercase)
        })
        .unwrap_or(text.len());
    let sentence = text[..end].trim_end_matches('.');
    if sentence.chars().count() <= MAX {
        return sentence.to_string();
    }
    let cut: String = sentence.chars().take(MAX).collect();
    format!("{}…", cut.rsplit_once(' ').map_or(cut.as_str(), |(start, _)| start))
}

/// Alerts for a line, a stop, or everything; current first, then most recently
/// ended.
pub async fn list(
    State(app): State<Arc<App>>,
    Path(feed): Path<String>,
    Query(q): Query<AlertQuery>,
) -> ApiResult<Json<Value>> {
    app.feed(feed, move |ctx| {
        // The latest revision of each alert stands for it.
        let mut query = ctx.conn.prepare_cached(
            "SELECT a.id, a.alert_id, a.effect, a.header, a.description, a.url, a.active_start, a.active_end,
                    a.removed_at, h.first_seen, h.revisions
             FROM alerts a JOIN (
                SELECT id, min(first_seen) OVER every AS first_seen, count(*) OVER every AS revisions,
                       row_number() OVER (PARTITION BY alert_id ORDER BY last_seen DESC, id DESC) AS age
                FROM alerts WHERE feed_id = ?1 WINDOW every AS (PARTITION BY alert_id)
             ) h ON h.id = a.id AND h.age = 1
             WHERE (?2 IS NULL OR EXISTS (SELECT 1 FROM alert_targets t WHERE t.alert_pk = a.id AND t.line = ?2))
               AND (?3 IS NULL OR EXISTS (SELECT 1 FROM alert_targets t WHERE t.alert_pk = a.id AND t.stop_id = ?3))
             ORDER BY a.removed_at IS NOT NULL, a.removed_at DESC LIMIT 300",
        )?;
        let mut rows = query.query(params![ctx.feed.id, q.line, q.stop])?;
        let mut targets = ctx.conn.prepare_cached("SELECT line, stop_id FROM alert_targets WHERE alert_pk = ?1")?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let (header, description, url): (String, String, String) = (r.get(3)?, r.get(4)?, r.get(5)?);
            let expected_end: Option<i64> = r.get(7)?;
            let expired = expected_end.filter(|&e| e <= ctx.now);
            let removed: Option<i64> = r.get(8)?;
            let first_seen: i64 = r.get(9)?;
            let (mut lines, mut stops) = (BTreeSet::new(), BTreeSet::new());
            for t in targets.query_map([r.get::<_, i64>(0)?], |t| Ok((t.get::<_, String>(0)?, t.get::<_, String>(1)?)))? {
                let (line, stop) = t?;
                lines.extend((!line.is_empty()).then_some(line));
                stops.extend((!stop.is_empty()).then_some(stop));
            }
            out.push(Alert {
                id: r.get(1)?,
                effect: r.get(2)?,
                title: title(&header, &description),
                html: SANITIZER.clean(&description).to_string(),
                url: Some(url).filter(|u| u.starts_with("https://") || u.starts_with("http://")),
                started: r.get::<_, Option<i64>>(6)?.unwrap_or(first_seen),
                first_seen,
                expected_end,
                ended: [expired, removed].into_iter().flatten().min(),
                edits: r.get::<_, i64>(10)? - 1,
                lines,
                stops,
            });
        }
        out.sort_by_key(|a| match a.ended {
            None => (0, -a.started),
            Some(at) => (1, -at),
        });
        // How many current alerts touch each line, for badges.
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for line in out.iter().filter(|a| a.ended.is_none()).flat_map(|a| &a.lines) {
            *counts.entry(line).or_default() += 1;
        }
        Ok(json!({ "now": ctx.now, "alerts": out, "active_by_line": counts }))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_plain_and_stop_at_the_first_sentence() {
        let html = "<div data-effect=\"DETOUR\"></div>\n<p>Daily from 7 a.m. - 7 p.m. 26 Avenue N.E. will be closed &amp; signed. Route 48 will be affected.</p>";
        assert_eq!(title("", html), "Daily from 7 a.m. - 7 p.m. 26 Avenue N.E. will be closed & signed");
        assert_eq!(title("Short", html), "Short");
        assert!(title("", &"word ".repeat(80)).ends_with("word…"));
    }

    #[test]
    fn scripts_are_removed() {
        let html = "<p onclick=\"x()\">Hi<script>alert(1)</script><a href=\"javascript:x()\">l</a></p>";
        assert_eq!(SANITIZER.clean(html).to_string(), "<p>Hi<a rel=\"noopener noreferrer\">l</a></p>");
    }
}
