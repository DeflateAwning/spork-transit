//! `spork.toml`: where data lives and which feeds to follow.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub database: PathBuf,
    /// Every distinct GTFS zip is kept here, named by its SHA-256.
    pub archive_dir: PathBuf,
    #[serde(default = "default_user_agent")]
    pub user_agent: String,
    #[serde(default = "default_poll")]
    pub realtime_poll_secs: u64,
    #[serde(default = "default_static_poll")]
    pub static_poll_secs: u64,
    pub feeds: BTreeMap<String, FeedConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedConfig {
    pub name: String,
    /// Credit required by the data licence, shown in the UI.
    #[serde(default)]
    pub attribution: String,
    /// Extra request headers, e.g. an API key.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub static_feed: String,
    pub realtime_feeds: RealtimeFeeds,
    /// Agencies such as Calgary append a schedule-period suffix to route ids
    /// (`3-20803`) but omit it in realtime data (`3`). Everything from this
    /// separator onwards is dropped to get a line key that is stable over time.
    #[serde(default)]
    pub route_id_suffix_separator: Option<String>,
    /// Colours for lines when the feed has none, by line key.
    #[serde(default)]
    pub line_colors: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RealtimeFeeds {
    pub vehicle_positions: Option<String>,
    pub trip_update: Option<String>,
    pub alerts: Option<String>,
}

fn default_user_agent() -> String {
    "gtfs-logger/1.0".into()
}
fn default_poll() -> u64 {
    15
}
fn default_static_poll() -> u64 {
    6 * 3600
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let config: Config =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        ensure!(!config.feeds.is_empty(), "config has no feeds");
        ensure!(config.realtime_poll_secs >= 5, "realtime_poll_secs must be at least 5");
        ensure!(config.static_poll_secs >= 60, "static_poll_secs must be at least 60");
        Ok(config)
    }
}

impl FeedConfig {
    pub fn line_key<'a>(&self, route_id: &'a str) -> &'a str {
        match &self.route_id_suffix_separator {
            Some(sep) => route_id.split_once(sep.as_str()).map_or(route_id, |(key, _)| key),
            None => route_id,
        }
    }
}
