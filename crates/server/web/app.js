// Start-up, navigation, live updates, and the panel.
import * as live from '/live.js';
import * as map from '/map.js';
import * as views from '/views.js';
import { api, duration, feed, feeds, getJSON, h, lines } from '/util.js';

const $ = (id) => document.getElementById(id);
const panel = $('view');
let current = null;
let me = null;

// ---------------------------------------------------------------- navigation

function parse(hash) {
  const [name, arg] = hash.replace(/^#\/?/, '').split('/');
  let value = '';
  try { value = decodeURIComponent(arg ?? ''); } catch { /* malformed link: treat as home */ }
  if (name === 'line' && value) return views.line(value);
  if (name === 'stop' && value) return views.stop(value);
  if (name === 'run' && /^\d+$/.test(value)) return views.run(value);
  if (name === 'near') {
    const [lat, lon] = value.split(',').map(Number);
    if (Number.isFinite(lat) && Number.isFinite(lon)) return views.near(lat, lon, value === me);
  }
  if (name === 'vehicle' && value) return views.vehicle(value);
  if (name === 'lost') return views.lost();
  if (name === 'alerts') return views.alerts();
  if (name === 'status') return views.status();
  return views.home();
}

async function open(view) {
  current?.view.leave?.();
  current?.abort.abort();
  const mine = (current = { view, abort: new AbortController(), first: true, loadedAt: 0 });
  const waiting = setTimeout(() => panel.replaceChildren(h('div', { class: 'skeleton' }, 'Loading…')), 250);
  await refresh(mine);
  clearTimeout(waiting);
  if (current === mine) document.title = view.title && view.title !== 'Spork Transit' ? `${view.title} · Spork Transit` : 'Spork Transit';
}

async function refresh(mine) {
  const { view } = mine;
  if (!document.hidden && !touching && (mine.first || !view.busy?.())) {
    mine.loadedAt = Date.now();
    try {
      const data = await view.load(mine.abort.signal);
      if (current !== mine) return;
      paint(view.render(data), mine.first);
      view.show(data, mine.first);
      mine.first = false;
    } catch (e) {
      if (current !== mine || e.name === 'AbortError') return;
      if (mine.first) paint([h('h1', {}, e.status === 404 ? 'That isn’t in the current schedule' : 'Couldn’t load this'), h('p', { class: 'error' }, e.message), h('p', {}, h('a', { href: '#/' }, 'Back to all lines'))], true);
      if (!e.status && !(e instanceof Error && e.message.startsWith("Can't"))) console.error(e);
    }
  }
}

/** Replace the panel's content, keeping scroll position and opened sections. */
function paint(nodes, first) {
  const opened = new Set([...panel.querySelectorAll('details[open]')].map((d) => d.dataset.key));
  const scroll = first ? 0 : panel.scrollTop;
  const focused = !first && panel.contains(document.activeElement) ? document.activeElement.getAttribute('href') : null;
  panel.replaceChildren(...nodes.flat(3).filter(Boolean));
  if (!first) panel.querySelectorAll('details').forEach((d) => { d.open = d.dataset.key != null && opened.has(d.dataset.key); });
  panel.scrollTop = scroll;
  if (focused) [...panel.querySelectorAll('a')].find((a) => a.getAttribute('href') === focused)?.focus({ preventScroll: true });
}

// Don't rebuild the panel under someone's finger.
let touching = false;
panel.addEventListener('pointerdown', () => { touching = true; });
for (const type of ['pointerup', 'pointercancel']) addEventListener(type, () => { touching = false; });

function navigate() {
  $('q').value = '';
  $('clear').hidden = true;
  if (sheet.dataset.snap === 'peek') snap('half');
  open(parse(location.hash));
}

// ---------------------------------------------------------------- live vehicles

let refreshedAt = null;
let offline = false;

function drawVehicles() {
  if (!current?.view.busy?.()) map.setVehicles(live.current());
}

/** The map and the open panel update together, to wake a phone's radio once. */
const onLive = {
  changed() {
    offline = false;
    const real = live.current().filter((v) => !v.estimated);
    if (real.length) refreshedAt = Math.max(...real.map((v) => v.ts));
    drawVehicles();
    tick();
    if (current && Date.now() - current.loadedAt >= current.view.every * 900) refresh(current);
  },
  same() { offline = false; tick(); },
  failed() { offline = true; tick(); },
};

/** Count up the "seconds ago" figures between updates. */
function tick() {
  const chip = $('fresh');
  const now = Date.now() / 1000;
  const age = refreshedAt == null ? null : now - refreshedAt;
  chip.className = offline ? 'critical' : views.freshness(age);
  chip.textContent = offline ? 'Server unreachable' : age == null ? 'No live data' : `Positions from ${duration(age)} ago`;
  panel.querySelectorAll('[data-since]').forEach((el) => { el.textContent = duration(now - el.dataset.since); });
}

// ---------------------------------------------------------------- search, location

let typing;
$('q').addEventListener('input', () => {
  clearTimeout(typing);
  const text = $('q').value.trim();
  $('clear').hidden = !text;
  if (!text) return open(parse(location.hash));
  typing = setTimeout(() => { snap(innerHeight < 700 ? 'full' : 'half'); open(views.search(text)); }, 150);
});
$('search').addEventListener('submit', (e) => {
  e.preventDefault();
  $('q').blur();
});
$('clear').addEventListener('click', () => { navigate(); $('q').focus(); });
panel.addEventListener('click', (e) => {
  // Choosing the result for the page we're already on wouldn't change the hash.
  const href = e.target.closest('a')?.getAttribute('href');
  if (href?.startsWith('#') && href === location.hash) navigate();
});

$('locate').addEventListener('click', () => {
  const say = (title, text) => open({ title, load: async () => null, show() {}, render: () => [h('h1', {}, title), h('p', {}, text), h('p', {}, 'You can also tap any point on the map.')] });
  if (!isSecureContext || !navigator.geolocation) {
    return say('Location needs a secure connection', 'Browsers only share your location over HTTPS or on localhost. See the README for a quick way to set up HTTPS.');
  }
  $('locate').classList.add('busy');
  navigator.geolocation.getCurrentPosition(
    ({ coords }) => {
      $('locate').classList.remove('busy');
      me = `${coords.latitude.toFixed(5)},${coords.longitude.toFixed(5)}`;
      if (location.hash === `#/near/${me}`) navigate();
      else location.hash = `#/near/${me}`;
    },
    (e) => {
      $('locate').classList.remove('busy');
      if (e.code === e.PERMISSION_DENIED) say('Location is turned off', 'Allow location for this site in your browser settings, then try again.');
      else say('Couldn’t find your location', 'Your device didn’t return a position. Try again in a moment.');
    },
    { enableHighAccuracy: true, timeout: 12_000, maximumAge: 30_000 });
});

// ---------------------------------------------------------------- bottom sheet

const sheet = $('sheet');
const grip = $('grip');
const heights = () => ({ peek: 96, half: Math.round(innerHeight * 0.45), full: innerHeight - 118 });
function setHeight(px) {
  document.documentElement.style.setProperty('--sheet-height', `${px}px`);
}
function snap(to) {
  sheet.dataset.snap = to;
  setHeight(heights()[to]);
}
let drag = null;
grip.addEventListener('pointerdown', (e) => {
  drag = { y: e.clientY, height: sheet.offsetHeight, moved: false };
  grip.setPointerCapture(e.pointerId);
  sheet.classList.add('dragging');
});
grip.addEventListener('pointermove', (e) => {
  if (!drag) return;
  const dy = drag.y - e.clientY;
  drag.moved ||= Math.abs(dy) > 5;
  const { peek, full } = heights();
  setHeight(Math.min(full, Math.max(peek, drag.height + dy)));
});
const drop = () => {
  if (!drag) return;
  sheet.classList.remove('dragging');
  if (drag.moved) {
    const size = sheet.offsetHeight;
    snap(Object.entries(heights()).sort((a, b) => Math.abs(a[1] - size) - Math.abs(b[1] - size))[0][0]);
  }
};
grip.addEventListener('pointerup', drop);
grip.addEventListener('pointercancel', drop);
grip.addEventListener('click', () => {
  if (!drag?.moved) snap({ peek: 'half', half: 'full', full: 'half' }[sheet.dataset.snap]);
  drag = null;
});
addEventListener('resize', () => snap(sheet.dataset.snap));

// ---------------------------------------------------------------- start

async function start() {
  snap('half');
  try {
    feeds.push(...await getJSON('/api/feeds'));
    const named = (key) => feeds.find((f) => f.key === key);
    const chosen = named(new URLSearchParams(location.search).get('feed')) ?? named(views.lastFeed()) ?? feeds[0];
    Object.assign(feed, { key: chosen.key, name: chosen.name, attribution: chosen.attribution, offset: chosen.utc_offset_secs ?? 0, lostUrl: chosen.lost_property_url, center: chosen.center, poll: chosen.poll_secs });
    for (const l of await api('/lines')) lines.set(l.line, l);
  } catch (e) {
    paint([h('h1', {}, 'Not ready yet'), h('p', {}, e.message), views.feedPicker(), h('button', { class: 'btn primary', onclick: () => location.reload() }, 'Try again')], true);
    $('fresh').textContent = 'No live data';
    return;
  }
  try {
    map.create('map', {
      vehicle: (run) => { location.hash = `#/run/${run}`; },
      stop: (stop) => { location.hash = `#/stop/${encodeURIComponent(stop)}`; },
      point: (lat, lon) => { location.hash = `#/near/${lat.toFixed(5)},${lon.toFixed(5)}`; },
    });
    api('/network').then(map.setNetwork).catch(console.error);
    api('/stops').then(map.setStops).catch(console.error);
  } catch (e) {
    console.error(e); // e.g. no WebGL: the panel still works
    $('map').append(h('p', { class: 'error', style: { padding: '120px 24px' } }, 'The map can’t be shown because this browser has WebGL turned off.'));
  }
  addEventListener('hashchange', navigate);
  document.addEventListener('live', drawVehicles);
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden && current) refresh(current);
  });
  navigate();
  live.start(onLive);
  setInterval(tick, 1000);
}
start();
