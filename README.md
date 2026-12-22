# Spork Transit

Logs everything a transit agency publishes, then uses that history to answer
"when is my bus *actually* going to show up?" Set up for Calgary Transit; other
GTFS feeds can be added in `spork.toml`.

Two programs share one SQLite database:

* **spork-daemon** polls the GTFS-Realtime feeds (vehicle positions, trip
  updates, alerts) and logs them, and keeps every version of the GTFS schedule.
  Nothing is overwritten.
* **spork-server** serves the web app and its JSON API. It can be restarted
  without interrupting logging.

## Running

Needs a recent stable Rust toolchain and a C compiler (for the bundled SQLite).

```sh
cargo build --release
./target/release/spork-daemon                          # leave running
./target/release/spork-server                          # http://127.0.0.1:8080
```

To run it permanently with Docker, see [DEPLOY.md](DEPLOY.md).

Run both from this directory, or pass `--config path/to/spork.toml` (paths in
the config are relative to the working directory). History only accumulates
while the daemon runs, so the comparisons and arrival ranges improve over the
first few weeks.

**On a phone:** `--listen 0.0.0.0:8080` makes the app reachable on your network.
Browsers only share location over HTTPS, so "near me" also needs a TLS proxy,
for example `tailscale serve 8080`, or the nginx setup in [DEPLOY.md](DEPLOY.md).
The app has no login; think before exposing it.

**Keep the system's `tzdata` current.** Alberta stopped changing its clocks in
2026. With older data every bus appears an hour off; a unit test checks for it.

## What it shows

* Every route and vehicle, coloured by delay. Outlined markers have no GPS and
  are placed by schedule and reported delay; Calgary's trains are all like this.
* A line: its vehicles, alerts, and a replay of the past hour, optionally next
  to the same hour on an earlier day.
* A trip: delay along the route against the same trip on earlier days, and where
  it was at this time on those days.
* A stop, your location, or any point on the map: upcoming departures with the
  schedule, likely time, and an 80% range.
* Lost items: which buses served a stop around a given time, by unit number and
  model, and where each has been since.
* Alerts with start, end, and past alerts.
* Feed health: last refresh, refresh rate, and uptime from the past hour to all
  time. Time when the daemon was off is shown as unmonitored, not as downtime.

## How arrival ranges work

`crates/core/src/predict.rs`. Every past trip on the same line and direction is
one example of how delay changes along the route. Examples are weighted by time
of day, kind of day, age, and how similar their delay was at the vehicle's
current stop; the range is the weighted 10th to 90th percentile. A prior centred
on the agency's own estimate keeps ranges honest while there is little history.
Unit tests check 80% coverage on simulated trips; it has not yet been measured
against real arrivals.

## How the feeds are polled

`crates/daemon/src/cadence.rs`. Nobody documents when the realtime files are
refreshed, so the daemon works it out for each one: adaptive polling with a
phase-locked loop. It polls about 10 times a minute for the first few minutes to
find the period and offset, then sleeps until just before each refresh is due
and looks every 3 seconds until it comes. Random probes and a one-minute burst
every half hour catch changes. Without a rhythm it polls every
`realtime_poll_secs`. A file that was caught half-written is fetched again.

Outside the bursts it averages at most 6 requests a minute per file.

## Quirks of Calgary's feeds

* Nearly all vehicle timestamps are garbage, so the feed's timestamp is used.
* Trip updates are often published half-written. Intact entries are kept.
* Some predictions carry the wrong date and are moved to the nearest day.
* Realtime route ids lack the schedule-period suffix (`3`, not `3-20803`).
* Buses stay listed after parking; after 15 minutes still they show as parked.
* Trains have no positions or unit numbers.

## Not done

* `frequencies.txt` (headway-based schedules).
* Holidays count as ordinary weekdays when picking similar days.
* Old data is never pruned. Expect very roughly 100 MB per weekday for Calgary.

## Credits

Transit data: Open Government Licence – City of Calgary. Map: OpenFreeMap,
OpenMapTiles, OpenStreetMap. Map renderer: MapLibre GL JS (vendored in
`crates/server/web/vendor`). Bus models: transit55.ca.
