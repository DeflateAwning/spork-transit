# Toronto's feeds (TTC)

* There are two sets, and their stop ids differ. Don't mix them:

  | Realtime | Schedule | Subway |
  |---|---|---|
  | `gtfsrt.ttc.ca` (used here) | `completegtfs.zip`, "merged" | yes |
  | `bustime.ttc.ca/gtfsrt` | `surfacegtfs.zip` | no |

  Trip ids match either way, so a mix looks right until no stop matches.
* Subway predictions are in a separate file,
  `https://gtfsrt.ttc.ca/trips/subway?format=binary`, which isn't read yet. The
  subway therefore shows its schedule only.
* Vehicles that are not on a trip stay in the feed: three quarters of them at 3 am.
* The schedule is large. Loading it takes about 2.5 GB of memory.
* No API key needed.
