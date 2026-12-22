//! Shared state, and the plumbing that runs a query for one feed.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, body::Bytes};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::json;
use spork_core::config::{Config, FeedConfig};
use spork_core::schedule::{Pattern, version_or_latest};
use spork_core::{db, time::local_date};

use crate::arrivals::HistoryCache;
use crate::updates::Updates;

pub struct Feed {
    pub id: i64,
    pub config: FeedConfig,
    pub history: HistoryCache,
    pub updates: Updates,
    /// Responses that only change with the schedule version or the date.
    pub prepared: Mutex<HashMap<&'static str, (i64, Date, Bytes)>>,
}

pub struct App {
    database: PathBuf,
    idle: Mutex<Vec<Connection>>,
    feeds: BTreeMap<String, Feed>,
    default_poll_secs: u64,
    patterns: Mutex<HashMap<i64, Arc<Pattern>>>,
}

/// Everything a handler needs to answer a question about one feed.
pub struct Ctx<'a> {
    pub app: &'a App,
    pub conn: &'a Connection,
    pub feed: &'a Feed,
    pub tz: TimeZone,
    pub now: i64,
    pub today: Date,
    pub version: i64,
}

pub enum ApiError {
    NotFound,
    BadRequest(&'static str),
    NotReady,
    Internal(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        ApiError::Internal(e.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            ApiError::NotFound => (StatusCode::NOT_FOUND, "Not found"),
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            ApiError::NotReady => {
                (StatusCode::SERVICE_UNAVAILABLE, "No schedule yet. Is spork-daemon running?")
            }
            ApiError::Internal(e) => {
                tracing::error!("{e:#}");
                (StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong on the server")
            }
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

impl App {
    pub fn new(config: Config) -> Result<Arc<App>> {
        let conn = db::open(&config.database)?;
        let mut feeds = BTreeMap::new();
        for (key, feed) in config.feeds {
            let feed = Feed {
                id: db::feed_id(&conn, &key, &feed.name)?,
                config: feed,
                history: HistoryCache::default(),
                updates: Updates::default(),
                prepared: Mutex::default(),
            };
            feeds.insert(key, feed);
        }
        Ok(Arc::new(App {
            database: config.database,
            idle: Mutex::new(vec![conn]),
            feeds,
            default_poll_secs: config.realtime_poll_secs,
            patterns: Mutex::default(),
        }))
    }

    /// Run `f` on a blocking thread with a database connection.
    pub async fn with_conn<T: Send + 'static>(
        self: Arc<Self>,
        f: impl FnOnce(&App, &Connection) -> ApiResult<T> + Send + 'static,
    ) -> ApiResult<T> {
        tokio::task::spawn_blocking(move || {
            let idle = self.idle.lock().expect("pool lock").pop();
            let conn = match idle {
                Some(conn) => conn,
                None => db::open(&self.database)?,
            };
            let result = f(&self, &conn);
            self.idle.lock().expect("pool lock").push(conn);
            result
        })
        .await?
    }

    pub async fn feed<T: Serialize + Send + 'static>(
        self: Arc<Self>,
        key: String,
        f: impl FnOnce(&Ctx) -> ApiResult<T> + Send + 'static,
    ) -> ApiResult<Json<T>> {
        self.with_conn(move |app, conn| f(&app.context(conn, &key)?)).await.map(Json)
    }

    pub fn find(&self, key: &str) -> ApiResult<&Feed> {
        self.feeds.get(key).ok_or(ApiError::NotFound)
    }

    pub fn feed_keys(&self) -> Vec<String> {
        self.feeds.keys().cloned().collect()
    }

    pub fn close_streams(&self) {
        self.feeds.values().for_each(|feed| feed.updates.close());
    }

    pub fn context<'a>(&'a self, conn: &'a Connection, key: &str) -> ApiResult<Ctx<'a>> {
        let feed = self.find(key)?;
        let tz = db::feed_timezone(conn, feed.id)?.ok_or(ApiError::NotReady)?;
        let now = Timestamp::now().as_second();
        let today = local_date(now, &tz)?;
        let version = version_or_latest(conn, feed.id, today)?.ok_or(ApiError::NotReady)?;
        Ok(Ctx { app: self, conn, feed, tz, now, today, version })
    }
}

impl Ctx<'_> {
    pub fn pattern(&self, id: i64) -> Result<Arc<Pattern>> {
        if let Some(p) = self.app.patterns.lock().expect("pattern lock").get(&id) {
            return Ok(p.clone());
        }
        let pattern = Arc::new(Pattern::load(self.conn, id)?);
        let mut cache = self.app.patterns.lock().expect("pattern lock");
        if cache.len() > 4000 {
            cache.clear();
        }
        cache.insert(id, pattern.clone());
        Ok(pattern)
    }

    /// The colour to draw a line in, if it has one of its own.
    pub fn color(&self, line: &str, from_feed: Option<String>) -> Option<String> {
        self.feed.config.line_colors.get(line).cloned().or(from_feed)
    }
}

pub async fn feeds(State(app): State<Arc<App>>) -> ApiResult<Json<serde_json::Value>> {
    app.with_conn(|app, conn| {
        let mut out = Vec::new();
        for (key, feed) in &app.feeds {
            // Send the offset itself: browsers often have outdated zone tables.
            let offset = db::feed_timezone(conn, feed.id)?.map(|tz| tz.to_offset(Timestamp::now()).seconds());
            out.push(json!({
                "key": key,
                "name": feed.config.name,
                "attribution": feed.config.attribution,
                "center": feed.config.center,
                "poll_secs": feed.config.realtime_poll_secs.unwrap_or(app.default_poll_secs),
                "utc_offset_secs": offset,
                "lost_property_url": feed.config.lost_property_url,
            }));
        }
        Ok(Json(json!(out)))
    })
    .await
}
