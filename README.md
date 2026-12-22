# Spork Transit

Log everything a transit agency publishes, then use that history to answer
"when is my bus *actually* going to show up?"

The project is being rebuilt from scratch in Rust. The previous Flask prototype
is in the git history before this commit.

## Scope

Two processes sharing one database:

* **daemon**: continually polls GTFS-Realtime (vehicle positions, trip updates,
  alerts) and logs it, and archives every new version of the static GTFS feed.
  Nothing is overwritten; new versions are added alongside old ones.
* **server**: serves a mobile-first web UI and the JSON API behind it.

The first feed is Calgary Transit. Feeds are configuration, so more can be added.

### UI goals

* See all routes and all vehicles on a map
* Filter to a route and replay its vehicles over the past hour
* Compare today's vehicles with the same scheduled trips on previous days
* Nearby vehicles and stops from the current location, or any point on the map
* Scheduled and predicted arrivals, with confidence intervals from past trips
* Alerts per line, including when they started and ended
* Search for lines and stops
