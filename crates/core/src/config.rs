//! `spork.toml`: where data lives and which feeds to follow.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub database: PathBuf,
    /// Every distinct GTFS zip is kept here, named by its SHA-256.
    pub archive_dir: PathBuf,
    #[serde(default = "default_user_agent")]
    pub user_agent: String,
    /// How often to poll realtime feeds that refresh at no regular rate.
    #[serde(default = "default_poll")]
    pub realtime_poll_secs: u64,
    /// The closest together that polls of one realtime feed may be.
    #[serde(default = "default_min_poll")]
    pub realtime_min_poll_secs: u64,
    #[serde(default = "default_static_poll")]
    pub static_poll_secs: u64,
    pub feeds: BTreeMap<String, FeedConfig>,
    /// Feeds left out because an environment variable they need isn't set, and
    /// the name of that variable.
    #[serde(skip)]
    pub skipped: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedConfig {
    pub name: String,
    /// Credit required by the data licence, shown in the UI.
    #[serde(default)]
    pub attribution: String,
    /// Where the map opens: `[longitude, latitude]`.
    pub center: [f64; 2],
    /// Poll exactly this often instead of learning when the feed refreshes, for
    /// agencies with a quota.
    #[serde(default)]
    pub realtime_poll_secs: Option<u64>,
    /// The number painted on the vehicle is in the realtime `label`; `id` is
    /// internal to the agency.
    #[serde(default)]
    pub unit_number_in_label: bool,
    /// Extra request headers, e.g. an API key. Header values and realtime URLs
    /// may contain `${NAME}`, which is read from the environment.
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
    /// Where riders report lost items.
    #[serde(default)]
    pub lost_property_url: Option<String>,
    /// Vehicle models by unit number.
    #[serde(default)]
    pub fleet: Vec<FleetRange>,
}

/// Units `from..=to` are all the same model.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetRange {
    pub from: u32,
    pub to: u32,
    pub model: String,
    pub built: String,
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
fn default_min_poll() -> u64 {
    3
}
fn default_static_poll() -> u64 {
    6 * 3600
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading config {}", path.display()))?;
        Config::parse(&text, |name| std::env::var(name).ok())
            .with_context(|| format!("parsing {}", path.display()))
    }

    fn parse(text: &str, env: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let mut config: Config = toml::from_str(text)?;
        ensure!(!config.feeds.is_empty(), "config has no feeds");
        ensure!(
            (1..=config.realtime_poll_secs).contains(&config.realtime_min_poll_secs),
            "realtime_min_poll_secs must be from 1 to realtime_poll_secs"
        );
        ensure!(config.static_poll_secs >= 60, "static_poll_secs must be at least 60");
        for (key, mut feed) in std::mem::take(&mut config.feeds) {
            ensure!(config.poll_secs(&feed) >= 5, "realtime_poll_secs must be at least 5");
            match feed.fill_in(&env).with_context(|| format!("feed {key}"))? {
                None => drop(config.feeds.insert(key, feed)),
                Some(missing) => drop(config.skipped.insert(key, missing)),
            }
        }
        ensure!(!config.feeds.is_empty(), "every feed needs an API key that isn't set: {:?}", config.skipped);
        Ok(config)
    }

    /// How often to poll a feed's realtime sources, unless we learn better.
    pub fn poll_secs(&self, feed: &FeedConfig) -> u64 {
        feed.realtime_poll_secs.unwrap_or(self.realtime_poll_secs)
    }
}

/// Replace each `${NAME}` in `text`. `Err` holds the name of an unset variable;
/// Compose passes unset ones as empty, so that counts too.
fn expand(text: &str, env: &impl Fn(&str) -> Option<String>) -> Result<Result<String, String>> {
    let (mut out, mut rest) = (String::new(), text);
    while let Some((before, after)) = rest.split_once("${") {
        let Some((name, after)) = after.split_once('}') else { bail!("\"${{\" without \"}}\"") };
        let Some(value) = env(name).filter(|v| !v.is_empty()) else { return Ok(Err(name.into())) };
        out += before;
        out += &value;
        rest = after;
    }
    Ok(Ok(out + rest))
}

impl FeedConfig {
    /// Fill in `${NAME}`s. Returns the name of a variable that isn't set, if any.
    fn fill_in(&mut self, env: &impl Fn(&str) -> Option<String>) -> Result<Option<String>> {
        let urls = &mut self.realtime_feeds;
        let urls = [&mut urls.vehicle_positions, &mut urls.trip_update, &mut urls.alerts];
        for text in urls.into_iter().flatten().chain(self.headers.values_mut()) {
            match expand(text, env)? {
                Ok(filled) => *text = filled,
                Err(missing) => return Ok(Some(missing)),
            }
        }
        Ok(None)
    }

    pub fn fleet_entry(&self, vehicle_id: &str) -> Option<&FleetRange> {
        let unit: u32 = vehicle_id.parse().ok()?;
        self.fleet.iter().find(|f| (f.from..=f.to).contains(&unit))
    }

    pub fn line_key<'a>(&self, route_id: &'a str) -> &'a str {
        match &self.route_id_suffix_separator {
            Some(sep) => route_id.split_once(sep.as_str()).map_or(route_id, |(key, _)| key),
            None => route_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_config_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spork.toml");
        let text = std::fs::read_to_string(path).unwrap();
        let config = Config::parse(&text, |_| Some("secret".into())).unwrap();
        let calgary = &config.feeds["calgary_transit"];
        assert_eq!(calgary.line_key("3-20803"), "3");
        assert_eq!(calgary.line_colors["201"], "#d4202c");
        assert_eq!(calgary.fleet_entry("8223").unwrap().model, "New Flyer XD40");
        assert!(calgary.fleet_entry("9999").is_none() && calgary.fleet_entry("x").is_none());
        for pair in calgary.fleet.windows(2) {
            assert!(pair[0].from <= pair[0].to && pair[0].to < pair[1].from, "{pair:?}");
        }
        assert_eq!(config.feeds.len(), 6);
        assert_eq!(config.feeds["ottawa_octranspo"].line_key("1-373"), "1");
        assert_eq!(config.feeds["montreal_stm"].headers["apikey"], "secret");
        let requests_per_day = |key: &str| {
            let feed = &config.feeds[key];
            let urls = &feed.realtime_feeds;
            let sources = [&urls.vehicle_positions, &urls.trip_update, &urls.alerts];
            sources.into_iter().flatten().count() as u64 * 86_400 / config.poll_secs(feed)
        };
        assert!(requests_per_day("vancouver_translink") <= 1000);
        assert!(requests_per_day("montreal_stm") <= 10_000);
    }

    #[test]
    fn feeds_without_their_key_are_left_out() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spork.toml");
        let text = std::fs::read_to_string(path).unwrap();
        let config = Config::parse(&text, |_| Some(String::new())).unwrap();
        let keys: Vec<_> = config.feeds.keys().collect();
        assert_eq!(keys, ["calgary_transit", "edmonton_ets", "toronto_ttc"]);
        assert_eq!(config.skipped["vancouver_translink"], "TRANSLINK_API_KEY");
    }

    #[test]
    fn variables_are_filled_in() {
        let env = |name: &str| (name == "A").then(|| "1".to_string());
        assert_eq!(expand("x?k=${A}&${A}", &env).unwrap(), Ok("x?k=1&1".into()));
        assert_eq!(expand("${B}", &env).unwrap(), Err("B".into()));
        assert!(expand("${A", &env).is_err());
    }
}
