// Keeps the list of vehicles current with as little traffic as possible. The
// server says when there is something new; we then fetch only the difference.
// Nothing is sent while the page is hidden.
import { api, feed } from '/util.js';

const vehicles = new Map();
/** Id of the server's snapshot that `vehicles` matches. */
let id = null;
let handlers;

export const current = () => [...vehicles.values()];

/** `changed` runs after new data arrives, `failed` when the server can't be reached. */
export function start(callbacks) {
  handlers = callbacks;
  document.addEventListener('visibilitychange', () => (document.hidden ? stop() : resume()));
  addEventListener('online', () => { if (!document.hidden) { stop(); resume(); } });
  if (!document.hidden) resume();
}

function resume() {
  sync();
  listen();
}

function stop() {
  clearTimeout(timer);
  clearTimeout(retry);
  clearTimeout(watchdog);
  stream?.close();
  stream = null;
  streaming = false;
}

// ---------------------------------------------------------------- the difference

let busy = false;
/** The newest snapshot we have been told of. */
let latest = 0;
let timer;

async function sync() {
  if (busy) return;
  busy = true;
  clearTimeout(timer);
  let wait = 15;
  let ok = false;
  try {
    const d = await api(`/vehicles${id == null ? '' : `?since=${id}`}`);
    wait = d.next_in;
    const fresh = d.id !== id;
    apply(d);
    ok = true;
    if (fresh) handlers.changed(); else handlers.same();
  } catch (e) {
    if (e.status == null && !e.message.startsWith("Can't")) {
      console.error(e);
      id = null; // start over with the full list
    }
    handlers.failed();
  }
  busy = false;
  if (document.hidden) return;
  if (ok && latest > id) { sync(); return; }
  // Only needed when the stream isn't telling us. Spread out over a second, so
  // that everyone's phone doesn't ask at once.
  if (!streaming) timer = setTimeout(sync, (wait + Math.random()) * 1000);
}

/** Mirrors `Snapshot::since` in updates.rs. */
function apply(d) {
  if (d.full) vehicles.clear();
  const shift = d.ts - newest;
  newest = d.ts;
  for (const run of d.gone) vehicles.delete(run);
  // Unless told otherwise, a vehicle has reported again since last time.
  for (const v of vehicles.values()) v.ts += shift;
  for (const [run, lat, lon, bearing, delay, age, flags] of d.moved) {
    Object.assign(vehicles.get(run), {
      lat, lon, bearing, delay, ts: d.ts - age,
      estimated: !!(flags & 1), stationary: !!(flags & 2), off_route: !!(flags & 4),
    });
  }
  for (const v of d.vehicles) vehicles.set(v.run, v);
  id = d.id;
}
let newest = 0;

// ---------------------------------------------------------------- the stream

/** The server sends something at least every minute. */
const SILENCE = 90_000;
let stream = null;
let streaming = false;
let watchdog;
let retry;
let failures = 0;

function listen() {
  stream?.close();
  const mine = (stream = new EventSource(`/api/${feed.key}/events`));
  const alive = () => {
    clearTimeout(watchdog);
    // Phones that change networks can be left with a connection that is dead
    // but not closed.
    watchdog = setTimeout(() => lost(mine), SILENCE);
  };
  alive();
  mine.onmessage = (e) => {
    alive();
    failures = 0;
    streaming = true;
    clearTimeout(timer);
    latest = Number(e.data);
    if (latest !== id) sync();
  };
  mine.onerror = () => lost(mine);
}

/** Ask on a timer until the stream is back. */
function lost(mine) {
  mine.close();
  if (mine !== stream) return;
  stream = null;
  clearTimeout(watchdog);
  const was = streaming;
  streaming = false;
  retry = setTimeout(listen, Math.min(60, 2 ** failures++ * (2 + Math.random())) * 1000);
  if (was) sync();
}
