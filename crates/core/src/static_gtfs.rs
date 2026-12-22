//! Loads a GTFS zip as a new version alongside existing ones.
//!
//! Not supported: `frequencies.txt` (headway-based trips).

use std::collections::{BTreeSet, HashMap};
use std::io::{Cursor, Read};

use anyhow::{Context, Result, ensure};
use jiff::{ToSpan, civil::Date, tz::TimeZone};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::config::FeedConfig;
use crate::db::begin_write;
use crate::geo::{Point, Shape};
use crate::time::{parse_gtfs_date, parse_gtfs_time};

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

type Archive<'a> = zip::ZipArchive<Cursor<&'a [u8]>>;

struct Table {
    reader: csv::Reader<Cursor<Vec<u8>>>,
    columns: HashMap<String, usize>,
}

impl Table {
    fn open(zip: &mut Archive, name: &str) -> Result<Option<Table>> {
        let mut bytes = Vec::new();
        match zip.by_name(name) {
            Ok(mut file) => file.read_to_end(&mut bytes).with_context(|| format!("reading {name}"))?,
            Err(zip::result::ZipError::FileNotFound) => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("opening {name}")),
        };
        if bytes.starts_with(b"\xef\xbb\xbf") {
            bytes.drain(..3);
        }
        let mut reader = csv::ReaderBuilder::new().flexible(true).from_reader(Cursor::new(bytes));
        let columns = reader.headers()?.iter().enumerate().map(|(i, h)| (h.trim().to_string(), i)).collect();
        Ok(Some(Table { reader, columns }))
    }

    fn required(zip: &mut Archive, name: &str) -> Result<Table> {
        Table::open(zip, name)?.with_context(|| format!("GTFS zip has no {name}"))
    }

    /// Calls `f` with a lookup by column position for every row. Missing
    /// columns and short rows read as empty strings.
    fn each<const N: usize>(
        mut self,
        names: [&str; N],
        mut f: impl FnMut([&str; N]) -> Result<()>,
    ) -> Result<()> {
        let idx = names.map(|n| self.columns.get(n).copied());
        let mut row = csv::StringRecord::new();
        while self.reader.read_record(&mut row)? {
            f(idx.map(|i| i.and_then(|i| row.get(i)).unwrap_or("").trim()))?;
        }
        Ok(())
    }
}

struct StopTime {
    seq: i64,
    stop: u32,
    arr: Option<i32>,
    dep: Option<i32>,
    dist: Option<f64>,
}

struct Trip {
    trip_id: String,
    service_id: String,
    line: String,
    direction: i64,
    headsign: String,
    shape_id: String,
    stop_times: Vec<StopTime>,
}

/// A shape plus the feed's own distance values, used to place stops on it.
#[derive(Default)]
struct RawShape {
    points: Vec<(i64, Point, Option<f64>)>,
}

#[derive(Debug, PartialEq)]
pub enum Ingest {
    New(i64),
    AlreadyKnown(i64),
}

pub fn ingest(
    conn: &mut Connection,
    feed_id: i64,
    config: &FeedConfig,
    bytes: &[u8],
    now: i64,
) -> Result<Ingest> {
    let sha = sha256_hex(bytes);
    let known: Option<i64> = conn
        .query_row(
            "UPDATE feed_versions SET last_seen_at = ?3 WHERE feed_id = ?1 AND sha256 = ?2 RETURNING id",
            params![feed_id, sha, now],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = known {
        return Ok(Ingest::AlreadyKnown(id));
    }

    // Parse everything before touching the database, to keep the lock short.
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).context("not a readable zip")?;

    let mut timezone = String::new();
    Table::required(&mut zip, "agency.txt")?.each(["agency_timezone"], |[tz]| {
        if timezone.is_empty() {
            timezone = tz.into();
        }
        Ok(())
    })?;
    TimeZone::get(&timezone).with_context(|| format!("unknown agency timezone {timezone:?}"))?;

    let mut stops: Vec<(String, String, String, Option<Point>)> = Vec::new();
    let mut stop_index: HashMap<String, u32> = HashMap::new();
    Table::required(&mut zip, "stops.txt")?.each(
        ["stop_id", "stop_code", "stop_name", "stop_lat", "stop_lon"],
        |[id, code, name, lat, lon]| {
            let point = lat.parse().ok().zip(lon.parse().ok()).map(|(lat, lon)| Point { lat, lon });
            stop_index.insert(id.into(), stops.len() as u32);
            stops.push((id.into(), code.into(), name.into(), point));
            Ok(())
        },
    )?;

    let mut line_of_route = HashMap::new();
    let mut lines: HashMap<String, [String; 4]> = HashMap::new();
    Table::required(&mut zip, "routes.txt")?.each(
        ["route_id", "route_short_name", "route_long_name", "route_type", "route_color"],
        |[id, short, long, kind, color]| {
            let key = config.line_key(id).to_string();
            // Vancouver's SkyTrain lines have only a long name.
            let short = [short, long, &key].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
            lines.insert(key.clone(), [short, long, kind, color].map(String::from));
            line_of_route.insert(id.to_string(), key);
            Ok(())
        },
    )?;

    let mut trips: Vec<Trip> = Vec::new();
    let mut trip_index = HashMap::new();
    Table::required(&mut zip, "trips.txt")?.each(
        ["trip_id", "service_id", "route_id", "direction_id", "trip_headsign", "shape_id"],
        |[id, service, route, direction, headsign, shape]| {
            let line =
                line_of_route.get(route).with_context(|| format!("trip {id} has unknown route {route}"))?;
            trip_index.insert(id.to_string(), trips.len());
            trips.push(Trip {
                trip_id: id.into(),
                service_id: service.into(),
                line: line.clone(),
                direction: direction.parse().unwrap_or(0),
                headsign: headsign.into(),
                shape_id: shape.into(),
                stop_times: Vec::new(),
            });
            Ok(())
        },
    )?;

    Table::required(&mut zip, "stop_times.txt")?.each(
        ["trip_id", "stop_sequence", "stop_id", "arrival_time", "departure_time", "shape_dist_traveled"],
        |[trip, seq, stop, arr, dep, dist]| {
            // Rows for unknown trips or stops can't be shown anywhere.
            if let (Some(&t), Some(&stop)) = (trip_index.get(trip), stop_index.get(stop)) {
                let (arr, dep) = (parse_gtfs_time(arr), parse_gtfs_time(dep));
                trips[t].stop_times.push(StopTime {
                    seq: seq.parse().with_context(|| format!("bad stop_sequence in trip {trip}"))?,
                    stop,
                    arr: arr.or(dep),
                    dep: dep.or(arr),
                    dist: dist.parse().ok(),
                });
            }
            Ok(())
        },
    )?;

    let mut raw_shapes: HashMap<String, RawShape> = HashMap::new();
    if let Some(table) = Table::open(&mut zip, "shapes.txt")? {
        table.each(
            ["shape_id", "shape_pt_sequence", "shape_pt_lat", "shape_pt_lon", "shape_dist_traveled"],
            |[id, seq, lat, lon, dist]| {
                if let (Ok(seq), Ok(lat), Ok(lon)) = (seq.parse(), lat.parse(), lon.parse()) {
                    let point = Point { lat, lon };
                    match raw_shapes.get_mut(id) {
                        Some(s) => s.points.push((seq, point, dist.parse().ok())),
                        None => {
                            let points = vec![(seq, point, dist.parse().ok())];
                            raw_shapes.insert(id.into(), RawShape { points });
                        }
                    }
                }
                Ok(())
            },
        )?;
    }
    for shape in raw_shapes.values_mut() {
        shape.points.sort_by_key(|p| p.0);
    }

    let service_dates = read_service_dates(&mut zip)?;
    ensure!(!service_dates.is_empty(), "feed has no service dates");
    ensure!(!trips.is_empty(), "feed has no trips");

    let tx = begin_write(conn)?;
    tx.execute("UPDATE feeds SET timezone = ?2 WHERE id = ?1", params![feed_id, timezone])?;
    let version: i64 = tx.query_row(
        "INSERT INTO feed_versions (feed_id, sha256, fetched_at, last_seen_at, size)
         VALUES (?1, ?2, ?3, ?3, ?4) RETURNING id",
        params![feed_id, sha, now, bytes.len() as i64],
        |r| r.get(0),
    )?;
    {
        let mut insert = tx.prepare("INSERT INTO lines VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
        for (key, [short, long, kind, color]) in &lines {
            let color = (color.len() == 6 && color.chars().all(|c| c.is_ascii_hexdigit()))
                .then(|| format!("#{color}"));
            // Extended types 700 to 799 are all kinds of bus.
            let kind = kind.parse().ok().filter(|k| !(700..800).contains(k)).unwrap_or(3i64);
            insert.execute(params![version, key, short, long, kind, color])?;
        }
        let mut insert = tx.prepare("INSERT OR IGNORE INTO stops VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
        for (id, code, name, point) in &stops {
            if let Some(p) = point {
                insert.execute(params![version, id, code, name, p.lat, p.lon])?;
            }
        }
        let mut insert = tx.prepare("INSERT INTO service_dates VALUES (?1, ?2, ?3)")?;
        for (date, service) in &service_dates {
            insert.execute(params![version, date.to_string(), service])?;
        }

        let mut patterns = PatternWriter::new(&tx, &stops, &raw_shapes)?;
        let mut insert = tx.prepare("INSERT OR IGNORE INTO trips VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
        for trip in &mut trips {
            trip.stop_times.sort_by_key(|s| s.seq);
            let Some((pattern, start)) = patterns.save(&trip.shape_id, &trip.stop_times)? else {
                continue;
            };
            insert.execute(params![
                version,
                trip.trip_id,
                trip.service_id,
                trip.line,
                trip.direction,
                trip.headsign,
                pattern,
                start
            ])?;
        }
    }
    tx.commit()?;
    conn.execute_batch("PRAGMA optimize")?;
    Ok(Ingest::New(version))
}

fn read_service_dates(zip: &mut Archive) -> Result<BTreeSet<(Date, String)>> {
    let mut dates = BTreeSet::new();
    if let Some(table) = Table::open(zip, "calendar.txt")? {
        table.each(
            [
                "service_id",
                "start_date",
                "end_date",
                "monday",
                "tuesday",
                "wednesday",
                "thursday",
                "friday",
                "saturday",
                "sunday",
            ],
            |[id, start, end, days @ ..]| {
                let (Some(start), Some(end)) = (parse_gtfs_date(start), parse_gtfs_date(end)) else {
                    return Ok(());
                };
                for date in start.series(1.day()).take_while(|d| *d <= end) {
                    if days[date.weekday().to_monday_zero_offset() as usize] == "1" {
                        dates.insert((date, id.to_string()));
                    }
                }
                Ok(())
            },
        )?;
    }
    if let Some(table) = Table::open(zip, "calendar_dates.txt")? {
        table.each(["service_id", "date", "exception_type"], |[id, date, kind]| {
            if let Some(date) = parse_gtfs_date(date) {
                match kind {
                    "1" => dates.insert((date, id.to_string())),
                    "2" => dates.remove(&(date, id.to_string())),
                    _ => false,
                };
            }
            Ok(())
        })?;
    }
    Ok(dates)
}

/// Shape id, then (sequence, stop index, arrival, departure) for every stop.
type PatternKey = (String, Vec<(i64, u32, i32, i32)>);

/// Deduplicates shapes and patterns by content hash.
struct PatternWriter<'a> {
    conn: &'a Connection,
    stops: &'a [(String, String, String, Option<Point>)],
    raw_shapes: &'a HashMap<String, RawShape>,
    /// Keyed by the feed's identifiers, to skip rehashing repeats within a file.
    seen: HashMap<PatternKey, i64>,
}

impl<'a> PatternWriter<'a> {
    fn new(
        conn: &'a Connection,
        stops: &'a [(String, String, String, Option<Point>)],
        raw_shapes: &'a HashMap<String, RawShape>,
    ) -> Result<Self> {
        Ok(Self { conn, stops, raw_shapes, seen: HashMap::new() })
    }

    /// Returns the pattern id and the trip's start time.
    fn save(&mut self, shape_id: &str, stop_times: &[StopTime]) -> Result<Option<(i64, i32)>> {
        let Some(times) = fill_times(stop_times) else { return Ok(None) };
        let start = times[0].1;
        let rel: Vec<_> = stop_times
            .iter()
            .zip(&times)
            .map(|(s, (arr, dep))| (s.seq, s.stop, arr - start, dep - start))
            .collect();
        let key = (shape_id.to_string(), rel);
        if let Some(&id) = self.seen.get(&key) {
            return Ok(Some((id, start)));
        }

        let stop_points: Vec<Point> =
            stop_times.iter().filter_map(|s| self.stops[s.stop as usize].3).collect();
        if stop_points.len() != stop_times.len() || stop_times.len() < 2 {
            return Ok(None);
        }
        let raw = self.raw_shapes.get(shape_id).filter(|r| r.points.len() > 1);
        let shape = match raw {
            Some(raw) => Shape::new(raw.points.iter().map(|p| p.1).collect()),
            None => Shape::new(stop_points.clone()),
        };
        let along = place_stops(&shape, raw, stop_times, &stop_points);

        let blob = shape.to_blob();
        let shape_pk = self
            .upsert(
                "INSERT INTO shapes (hash, points) VALUES (?1, ?2) ON CONFLICT DO NOTHING RETURNING id",
                "SELECT id FROM shapes WHERE hash = ?1",
                &sha256_hex(&blob),
                &[&blob],
            )?
            .0;

        let mut text = format!("{shape_pk}");
        for ((seq, stop, arr, dep), along) in key.1.iter().zip(&along) {
            text += &format!("|{seq},{},{arr},{dep},{along:.0}", self.stops[*stop as usize].0);
        }
        let duration = key.1.last().map_or(0, |s| s.3);
        let (id, is_new) = self.upsert(
            "INSERT INTO patterns (hash, shape_id, duration_secs) VALUES (?1, ?2, ?3)
             ON CONFLICT DO NOTHING RETURNING id",
            "SELECT id FROM patterns WHERE hash = ?1",
            &sha256_hex(text.as_bytes()),
            &[&shape_pk, &duration],
        )?;
        if is_new {
            let mut insert = self
                .conn
                .prepare_cached("INSERT OR IGNORE INTO pattern_stops VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
            for ((seq, stop, arr, dep), along) in key.1.iter().zip(&along) {
                insert.execute(params![id, seq, self.stops[*stop as usize].0, arr, dep, along])?;
            }
        }
        self.seen.insert(key, id);
        Ok(Some((id, start)))
    }

    fn upsert(
        &self,
        insert: &str,
        select: &str,
        hash: &str,
        rest: &[&dyn rusqlite::ToSql],
    ) -> Result<(i64, bool)> {
        let mut values: Vec<&dyn rusqlite::ToSql> = vec![&hash];
        values.extend(rest);
        let new = self.conn.prepare_cached(insert)?.query_row(&values[..], |r| r.get(0)).optional()?;
        match new {
            Some(id) => Ok((id, true)),
            None => Ok((self.conn.prepare_cached(select)?.query_row([hash], |r| r.get(0))?, false)),
        }
    }
}

/// Times may be blank between timepoints; spread those stops evenly.
fn fill_times(stop_times: &[StopTime]) -> Option<Vec<(i32, i32)>> {
    let mut out: Vec<Option<(i32, i32)>> = stop_times.iter().map(|s| s.arr.zip(s.dep)).collect();
    (*out.first()?)?;
    (*out.last()?)?;
    let mut prev = 0;
    for i in 1..out.len() {
        if let Some((arr, _)) = out[i] {
            let from = out[prev]?.1;
            let gap = (i - prev) as i32;
            for (n, slot) in out[prev + 1..i].iter_mut().enumerate() {
                let t = from + (arr - from) * (n as i32 + 1) / gap;
                *slot = Some((t, t));
            }
            prev = i;
        }
    }
    out.into_iter().collect()
}

/// Metres along the shape for each stop, never decreasing.
fn place_stops(shape: &Shape, raw: Option<&RawShape>, stop_times: &[StopTime], points: &[Point]) -> Vec<f64> {
    // Prefer the feed's own distances (any unit), mapped through the shape.
    let feed_dist: Option<Vec<f64>> = raw.and_then(|r| r.points.iter().map(|p| p.2).collect());
    if let (Some(shape_dist), Some(stop_dist)) =
        (feed_dist, stop_times.iter().map(|s| s.dist).collect::<Option<Vec<f64>>>())
        && shape_dist.last() > Some(&0.0)
        && stop_dist.last() > Some(&0.0)
    {
        let mut floor = 0.0f64;
        return stop_dist
            .iter()
            .map(|&d| {
                let i = shape_dist.partition_point(|&s| s <= d).clamp(1, shape_dist.len() - 1);
                let span = shape_dist[i] - shape_dist[i - 1];
                let t = if span > 0.0 { ((d - shape_dist[i - 1]) / span).clamp(0.0, 1.0) } else { 0.0 };
                let a = shape.along();
                floor = floor.max(a[i - 1] + t * (a[i] - a[i - 1]));
                floor
            })
            .collect();
    }
    let mut last = 0.0f64;
    points
        .iter()
        .map(|&p| {
            let found = shape.locate(p, |d| if d < last { 1e6 } else { (d - last) * 0.05 });
            last = found.map_or(last, |f| f.along.max(last));
            last
        })
        .collect()
}
