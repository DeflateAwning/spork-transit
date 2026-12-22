# Vancouver's feeds (TransLink)

**The realtime feeds are untested here**, for want of a key. The schedule loads.

* Needs `TRANSLINK_API_KEY`. TransLink issues keys on request, not instantly.
* A key allows 1,000 requests a day. With three feeds that is one round every
  4.5 minutes (`realtime_poll_secs = 270`, 960 a day). Positions lag, and stop
  times are coarser than elsewhere. Leaving out `alerts` would allow 180.
* The [terms](https://developer.translink.ca/TermsOfUse/WebApi) require the
  notice in the map's credits to be displayed prominently.
* SkyTrain lines have no short name, so their long name is used.
* If vehicles show numbers that aren't on the bus, set `unit_number_in_label`.
