# Montréal's feeds (STM)

**The realtime feeds are untested here**, for want of a key. The schedule loads.

* Needs `STM_API_KEY`, sent as the header `apikey`.
* An account allows 10,000 requests a day and 10 a second, over all its
  applications. Two feeds every 20 s use 8,640.
* The STM answers 400, not 429, to a bad key or an exceeded quota.
* The metro is in the schedule but has no realtime data.
* Alerts are published only in the STM's own format, which isn't read.
* Exo, the suburban trains and buses, is a different agency and not included.
* Licence: CC BY 4.0, credited to the Société de transport de Montréal.
