# Quirks of Calgary's feeds

* Nearly all vehicle timestamps are garbage, so the feed's timestamp is used.
* Trip updates are often published half-written. Intact entries are kept.
* Some predictions carry the wrong date and are moved to the nearest day.
* Realtime route ids lack the schedule-period suffix (`3`, not `3-20803`).
* Buses stay listed after parking; after 15 minutes still they show as parked.
* Trains have no positions or unit numbers.
* The feed has no line colours or bus models; both are set in `spork.toml`.
* No API key needed.
