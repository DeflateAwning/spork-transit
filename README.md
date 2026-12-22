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

## More

* [Deploying with Docker](DEPLOY.md)
* [How arrival ranges work](docs/arrival-ranges.md)
* [How the web app stays current](docs/live-updates.md)
* [How the feeds are polled](docs/polling.md)
* [Quirks of Calgary's feeds](docs/calgary-feeds.md)

## Not done

* `frequencies.txt` (headway-based schedules).
* Holidays count as ordinary weekdays when picking similar days.
* Old data is never pruned. Expect very roughly 100 MB per weekday for Calgary.

## Credits

Transit data: Open Government Licence – City of Calgary. Map: OpenFreeMap,
OpenMapTiles, OpenStreetMap. Map renderer: MapLibre GL JS (vendored in
`crates/server/web/vendor`). Bus models: transit55.ca.
