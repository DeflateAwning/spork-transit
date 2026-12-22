# How the web app stays current

Built to use little data and battery on a phone. `crates/server/src/updates.rs`
and `crates/server/web/live.js`.

1. The server looks for new data from the daemon every second. When both vehicle
   positions and trip updates are in, it takes a snapshot of all vehicles.
2. It sends the snapshot's id to every open page over `/api/<feed>/events`
   (Server-Sent Events).
3. The page asks `/api/<feed>/vehicles?since=<its last id>` and gets only the
   vehicles that changed. The open panel reloads at the same moment, so that the
   phone's radio wakes once.

The stream carries only ids because proxies and browsers handle compression of
ordinary responses better. If the stream can't be opened or goes quiet for 90
seconds, the page uses the same request on a timer: each reply says when the
next refresh is expected (`next_in`). Nothing is sent while the page is hidden.

Snapshots are kept for a few minutes. A page that was away longer, or a server
that restarted, simply means that one reply has the full list.

Behind another proxy than the included nginx: don't buffer `/events`, and allow
at least a minute between events.
