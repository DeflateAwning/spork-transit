# How the feeds are polled

`crates/daemon/src/cadence.rs`. Nobody documents when the realtime files are
refreshed, so the daemon works it out for each one: adaptive polling with a
phase-locked loop. It polls about 10 times a minute for the first few minutes to
find the period and offset, then sleeps until just before each refresh is due
and looks every 3 seconds until it comes. Random probes and a one-minute burst
every half hour catch changes. Without a rhythm it polls every
`realtime_poll_secs`. A file that was caught half-written is fetched again.

Outside the bursts it averages at most 6 requests a minute per file.

A feed with its own `realtime_poll_secs` is polled exactly that often instead,
without learning, bursts or quick retries. That is for agencies with a daily
quota, which learning alone could use up.
