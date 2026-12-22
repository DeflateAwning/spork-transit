-- Everything here is additive: rows describe what was published or observed,
-- and a new GTFS version never replaces an old one. All times are Unix seconds
-- unless named *_secs, which count from the start of the service day.

CREATE TABLE feeds (
    id       INTEGER PRIMARY KEY,
    key      TEXT NOT NULL UNIQUE,
    name     TEXT NOT NULL,
    timezone TEXT                      -- from agency.txt; null until first ingest
);

CREATE TABLE feed_versions (
    id            INTEGER PRIMARY KEY,
    feed_id       INTEGER NOT NULL REFERENCES feeds(id),
    sha256        TEXT NOT NULL,
    fetched_at    INTEGER NOT NULL,
    last_seen_at  INTEGER NOT NULL,
    size          INTEGER NOT NULL,
    UNIQUE (feed_id, sha256)
);

CREATE TABLE lines (
    version_id INTEGER NOT NULL REFERENCES feed_versions(id),
    line       TEXT NOT NULL,          -- route_id without its schedule-period suffix
    short_name TEXT NOT NULL,
    long_name  TEXT NOT NULL,
    route_type INTEGER NOT NULL,
    color      TEXT,
    PRIMARY KEY (version_id, line)
) WITHOUT ROWID;

CREATE TABLE stops (
    version_id INTEGER NOT NULL REFERENCES feed_versions(id),
    stop_id    TEXT NOT NULL,
    code       TEXT NOT NULL,
    name       TEXT NOT NULL,
    lat        REAL NOT NULL,
    lon        REAL NOT NULL,
    PRIMARY KEY (version_id, stop_id)
) WITHOUT ROWID;

CREATE TABLE service_dates (           -- calendar + calendar_dates, expanded
    version_id INTEGER NOT NULL REFERENCES feed_versions(id),
    date       TEXT NOT NULL,
    service_id TEXT NOT NULL,
    PRIMARY KEY (version_id, date, service_id)
) WITHOUT ROWID;

-- Shapes and patterns are content-addressed and shared between versions, which
-- shrinks Calgary's 2.5M stop_times to about 150k rows, stored once.
CREATE TABLE shapes (
    id     INTEGER PRIMARY KEY,
    hash   TEXT NOT NULL UNIQUE,
    points BLOB NOT NULL
);

CREATE TABLE patterns (                -- a stop sequence with relative times
    id            INTEGER PRIMARY KEY,
    hash          TEXT NOT NULL UNIQUE,
    shape_id      INTEGER NOT NULL REFERENCES shapes(id),
    duration_secs INTEGER NOT NULL
);

CREATE TABLE pattern_stops (
    pattern_id INTEGER NOT NULL REFERENCES patterns(id),
    seq        INTEGER NOT NULL,
    stop_id    TEXT NOT NULL,
    arr_secs   INTEGER NOT NULL,       -- relative to the trip's start
    dep_secs   INTEGER NOT NULL,
    along_m    REAL NOT NULL,          -- metres along the shape
    PRIMARY KEY (pattern_id, seq)
) WITHOUT ROWID;
CREATE INDEX pattern_stops_by_stop ON pattern_stops(stop_id, pattern_id);

CREATE TABLE trips (
    version_id INTEGER NOT NULL REFERENCES feed_versions(id),
    trip_id    TEXT NOT NULL,
    service_id TEXT NOT NULL,
    line       TEXT NOT NULL,
    direction  INTEGER NOT NULL,
    headsign   TEXT NOT NULL,
    pattern_id INTEGER NOT NULL REFERENCES patterns(id),
    start_secs INTEGER NOT NULL,
    PRIMARY KEY (version_id, trip_id)
) WITHOUT ROWID;
CREATE INDEX trips_by_pattern ON trips(version_id, pattern_id, start_secs);
CREATE INDEX trips_by_line ON trips(version_id, line, direction);

-- One trip on one day, as seen in real-time data.
CREATE TABLE runs (
    id           INTEGER PRIMARY KEY,
    feed_id      INTEGER NOT NULL REFERENCES feeds(id),
    service_date TEXT NOT NULL,
    trip_id      TEXT NOT NULL,
    version_id   INTEGER REFERENCES feed_versions(id), -- null: not in any schedule
    line         TEXT,
    direction    INTEGER,
    headsign     TEXT,
    pattern_id   INTEGER REFERENCES patterns(id),
    start_secs   INTEGER,
    day_start    INTEGER NOT NULL,     -- Unix time of the start of the service day
    vehicle_id   TEXT,
    cancelled    INTEGER NOT NULL DEFAULT 0,
    last_seen    INTEGER NOT NULL,
    -- latest vehicle state
    pos_ts       INTEGER,
    moved_at     INTEGER,              -- vehicles stay in the feed long after parking
    lat          REAL,
    lon          REAL,
    along_m      REAL,                 -- null when off the published route
    delay        INTEGER,
    UNIQUE (feed_id, service_date, trip_id)
);
CREATE INDEX runs_by_line ON runs(feed_id, line, direction, service_date);
CREATE INDEX runs_by_seen ON runs(feed_id, last_seen);

CREATE TABLE positions (
    run_id  INTEGER NOT NULL REFERENCES runs(id),
    ts      INTEGER NOT NULL,
    lat     REAL NOT NULL,
    lon     REAL NOT NULL,
    along_m REAL,
    delay   INTEGER,
    vehicle_id TEXT,
    PRIMARY KEY (run_id, ts)
) WITHOUT ROWID;

-- The agency's own predictions, logged when they change. `delays` lists
-- "seq:seconds" where the delay changes from one stop to the next, "seq:x"
-- for skipped stops, starting at the next stop to be served.
CREATE TABLE agency_predictions (
    run_id INTEGER NOT NULL REFERENCES runs(id),
    ts     INTEGER NOT NULL,
    delays TEXT NOT NULL,
    PRIMARY KEY (run_id, ts)
) WITHOUT ROWID;

-- When a vehicle actually reached a stop: the ground truth for all statistics.
CREATE TABLE stop_events (
    run_id   INTEGER NOT NULL REFERENCES runs(id),
    seq      INTEGER NOT NULL,
    stop_id  TEXT NOT NULL,
    sched_ts INTEGER NOT NULL,
    ts       INTEGER NOT NULL,
    source   TEXT NOT NULL CHECK (source IN ('gps', 'agency')),
    PRIMARY KEY (run_id, seq)
) WITHOUT ROWID;

-- Edited alerts get a new row, so the history of wording is kept.
CREATE TABLE alerts (
    id           INTEGER PRIMARY KEY,
    feed_id      INTEGER NOT NULL REFERENCES feeds(id),
    alert_id     TEXT NOT NULL,
    hash         TEXT NOT NULL,
    effect       TEXT NOT NULL,
    header       TEXT NOT NULL,
    description  TEXT NOT NULL,        -- untrusted HTML
    url          TEXT NOT NULL,
    active_start INTEGER,
    active_end   INTEGER,
    first_seen   INTEGER NOT NULL,
    last_seen    INTEGER NOT NULL,
    removed_at   INTEGER,              -- when it left the feed
    UNIQUE (feed_id, alert_id, hash)
);

CREATE TABLE alert_targets (
    alert_pk INTEGER NOT NULL REFERENCES alerts(id),
    line     TEXT NOT NULL,            -- '' when not specific to a line
    stop_id  TEXT NOT NULL,            -- '' when not specific to a stop
    PRIMARY KEY (alert_pk, line, stop_id)
) WITHOUT ROWID;
CREATE INDEX alert_targets_by_line ON alert_targets(line);
CREATE INDEX alert_targets_by_stop ON alert_targets(stop_id);

-- Current state of each source, for conditional requests and "last refreshed".
CREATE TABLE fetch_status (
    feed_id    INTEGER NOT NULL REFERENCES feeds(id),
    source     TEXT NOT NULL,
    checked_at INTEGER NOT NULL,       -- last attempt
    ok_at      INTEGER,                -- last successful attempt
    feed_ts    INTEGER,                -- when the agency last refreshed the data
    etag       TEXT,
    error      TEXT,                   -- null if the last attempt succeeded
    PRIMARY KEY (feed_id, source)
) WITHOUT ROWID;

-- Every poll of a realtime source.
CREATE TABLE polls (
    feed_id    INTEGER NOT NULL REFERENCES feeds(id),
    source     TEXT NOT NULL,
    ts         INTEGER NOT NULL,
    outcome    TEXT NOT NULL CHECK (outcome IN ('new', 'unchanged', 'error')),
    incomplete INTEGER NOT NULL,       -- the file was cut short
    refresh_secs INTEGER,              -- if refreshed: time since the previous refresh
    monitored_secs INTEGER NOT NULL,   -- as in health_hourly
    up_secs    INTEGER NOT NULL,
    PRIMARY KEY (feed_id, source, ts)
) WITHOUT ROWID;

-- Hourly totals of the same, so that years of history stay quick to chart.
-- monitored_secs is time the daemon was polling; up_secs is the part of it
-- during which the agency's data was fresh. The rest of the hour is unknown.
CREATE TABLE health_hourly (
    feed_id        INTEGER NOT NULL REFERENCES feeds(id),
    source         TEXT NOT NULL,
    hour           INTEGER NOT NULL,   -- Unix time of the start of the hour
    polls          INTEGER NOT NULL,
    errors         INTEGER NOT NULL,
    incomplete     INTEGER NOT NULL,
    refreshes      INTEGER NOT NULL,
    refresh_secs   INTEGER NOT NULL,   -- sum; divide by refreshes for the mean
    max_refresh_secs INTEGER NOT NULL,
    monitored_secs INTEGER NOT NULL,
    up_secs        INTEGER NOT NULL,
    PRIMARY KEY (feed_id, source, hour)
) WITHOUT ROWID;
