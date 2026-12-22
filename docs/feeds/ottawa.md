# Ottawa's feeds (OC Transpo)

**The realtime feeds are untested here**, for want of a key. The schedule loads.

* Needs `OCTRANSPO_API_KEY`, sent as the header `Ocp-Apim-Subscription-Key`.
* **Check the terms before relying on it.** The
  [developer page](https://www.octranspo.com/en/plan-your-trip/travel-tools/developers)
  reportedly forbids using a key for "data harvesting", and logging everything
  may count. Questions: octranspo-dev@ottawa.ca.
* We found no published quota, so it is polled every 30 s, about as often as
  positions are said to refresh.
* Schedule route ids have a suffix that changes with the schedule (`1-373`). It
  is dropped, as for Calgary.
* The time zone is given by an old name, `Canada/Eastern`, which some systems
  lack. The bundled zone rules have it.
* No alerts feed is configured; we found none in GTFS format.
* The realtime addresses contain "beta" and may change.
