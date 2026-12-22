// Small helpers shared by every module.

/** Build a DOM element. Strings become text nodes, never HTML. */
export function h(tag, props, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props ?? {})) {
    if (v == null || v === false) continue;
    if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'style') Object.assign(el.style, v);
    else if (k in el && typeof v !== 'string') el[k] = v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  el.append(...children.flat(3).filter((c) => c != null && c !== false));
  return el;
}

export function svg(tag, props, ...children) {
  const el = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [k, v] of Object.entries(props ?? {})) if (v != null) el.setAttribute(k, v);
  el.append(...children.flat().filter((c) => c != null));
  return el;
}

export const feed = { key: null, name: '', attribution: '', offset: 0, lostUrl: null, center: [0, 0], poll: 15 };
export const feeds = [];
export const lines = new Map();

export async function getJSON(url, signal) {
  let res;
  try {
    res = await fetch(url, { signal });
  } catch (e) {
    if (e.name === 'AbortError') throw e;
    throw new Error("Can't reach the Spork Transit server. Check your connection.");
  }
  const body = await res.json().catch(() => ({}));
  if (!res.ok) throw Object.assign(new Error(body.error ?? `The server returned an error (${res.status})`), { status: res.status });
  return body;
}
export const api = (path, signal) => getJSON(`/api/${feed.key}${path}`, signal);
export const enc = encodeURIComponent;

// Times are shown in the transit agency's zone using the offset the server
// sent, because browsers can be years behind on zone rules.
const local = (ts) => new Date((ts + feed.offset) * 1000);
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];

export function clock(ts, suffix = true) {
  const d = local(ts);
  const hour = d.getUTCHours();
  return `${hour % 12 || 12}:${String(d.getUTCMinutes()).padStart(2, '0')}${suffix ? (hour < 12 ? ' am' : ' pm') : ''}`;
}
export function range(a, b) {
  if (clock(a) === clock(b)) return clock(a);
  return `${clock(a, clock(a).slice(-2) !== clock(b).slice(-2))}–${clock(b)}`;
}
const dayNumber = (ts) => Math.floor((ts + feed.offset) / 86400);
export function dateTime(ts, now = Date.now() / 1000) {
  const d = local(ts);
  const days = dayNumber(ts) - dayNumber(now);
  if (days === 0) return `today, ${clock(ts)}`;
  if (days === -1) return `yesterday, ${clock(ts)}`;
  if (days === 1) return `tomorrow, ${clock(ts)}`;
  const year = d.getUTCFullYear() === local(now).getUTCFullYear() ? '' : ` ${d.getUTCFullYear()}`;
  return `${MONTHS[d.getUTCMonth()]} ${d.getUTCDate()}${year}, ${clock(ts)}`;
}
/** "2026-12-21" -> "Mon, Dec 21" */
export function dateName(iso) {
  const d = new Date(`${iso}T00:00:00Z`);
  return `${DAYS[d.getUTCDay()]}, ${MONTHS[d.getUTCMonth()]} ${d.getUTCDate()}`;
}

export function duration(secs) {
  secs = Math.max(0, Math.round(secs));
  if (secs < 100) return `${secs} s`;
  if (secs < 5400) return `${Math.round(secs / 60)} min`;
  if (secs < 36 * 3600) return `${(secs / 3600).toFixed(1).replace('.0', '')} h`;
  return `${Math.round(secs / 86400)} days`;
}
export function until(ts, now) {
  const mins = Math.floor((ts - now) / 60);
  return mins < 1 ? 'Now' : mins < 60 ? `${mins} min` : clock(ts);
}
export const metres = (m) => (m < 950 ? `${Math.round(m / 10) * 10} m` : `${(m / 1000).toFixed(1)} km`);
export const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** Bucket for colouring; always paired with words from `delayText`. */
export function delayClass(delay) {
  if (delay == null) return 'unknown';
  if (delay <= -60) return 'early';
  if (delay < 180) return 'ontime';
  return delay < 600 ? 'late' : 'verylate';
}
export function delayText(delay) {
  if (delay == null) return 'Delay unknown';
  const mins = Math.round(Math.abs(delay) / 60);
  if (delay <= -60) return `${mins} min early`;
  if (delay < 60) return 'On time';
  return `${mins} min late`;
}

export const lineName = (line) => lines.get(line)?.short ?? line ?? '?';
export function badge(line, { small = false, link = false } = {}) {
  const color = lines.get(line)?.color;
  return h(link ? 'a' : 'span', {
    class: `badge${small ? ' small' : ''}${color ? ' own' : ''}`,
    href: link ? `#/line/${enc(line)}` : null,
    style: color ? { background: color } : null,
  }, lineName(line));
}
export const isTrain = (line) => { const kind = lines.get(line)?.kind; return kind != null && kind !== 3; };
export const modelName = (m) => (m ? `${m.name}, built ${m.built}` : null);
/** Calgary shouts its headsigns. */
export const calm = (s) => (s && s === s.toUpperCase() ? s.toLowerCase().replace(/(^|[\s/(.-])\p{L}/gu, (c) => c.toUpperCase()) : s ?? '');

export function percent(x) {
  if (x == null) return '–';
  const p = x * 100;
  // Never round an imperfect record up to 100%.
  return p === 100 ? '100%' : `${(Math.floor(p * 100) / 100).toFixed(p >= 99 ? 2 : 1)}%`;
}
