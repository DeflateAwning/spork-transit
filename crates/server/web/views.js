// What the panel shows for each address. A view has:
//   load(signal)  -> data, called at first, then when new vehicle data arrives,
//                   but no sooner than `every` seconds after the last time
//   render(data)  -> DOM nodes
//   show(data)    -> puts it on the map; `first` is true on the first load
import * as map from '/map.js';
import { dayCells, delayChart, hourCells, refreshChart, uptimeStrip, usual } from '/charts.js';
import { api, badge, calm, clock, dateName, dateTime, delayClass, delayText, duration, enc, feed, feeds, h, isTrain, lineName, lines, metres, modelName, percent, plural, range, until } from '/util.js';

const back = () => h('p', { class: 'note' }, h('a', { href: '#/' }, 'All lines'));
const list = (items, empty) => (items.length ? h('ul', { class: 'rows' }, items.map((i) => h('li', {}, i))) : h('p', { class: 'note' }, empty));
/** For beside a badge, which already shows the short name. */
const longName = (l) => (l.long === l.short ? '' : l.long || l.short);
const delaySpan = (delay) => h('span', { class: delayClass(delay) }, delayText(delay));

// ---------------------------------------------------------------- home

const LAST_FEED = 'feed';
export function lastFeed() {
  try { return localStorage.getItem(LAST_FEED); } catch { return null; } // storage may be blocked
}
/** Choose the agency. Reloads, because everything on the page belongs to one. */
export function feedPicker() {
  if (feeds.length < 2) return null;
  const change = (e) => {
    try { localStorage.setItem(LAST_FEED, e.target.value); } catch { /* the address still says which */ }
    location.href = `/?feed=${enc(e.target.value)}`;
  };
  return h('label', { class: 'field' }, 'Transit agency', h('select', { onchange: change },
    feeds.map((f) => h('option', { value: f.key, selected: f.key === feed.key }, f.name))));
}

export function home() {
  let filter = '';
  return {
    every: 60,
    title: 'Spork Transit',
    async load(signal) {
      const alerts = await api('/alerts', signal);
      return { alerts };
    },
    show() {
      map.setFocus({});
      map.setRoute([], []);
      map.setPins([]);
    },
    render({ alerts }) {
      const running = [...lines.values()].filter((l) => l.trips_today);
      const resting = [...lines.values()].filter((l) => !l.trips_today);
      const active = Object.keys(alerts.active_by_line).length;
      const row = (l) => {
        const n = alerts.active_by_line[l.line];
        return h('a', { class: 'row', href: `#/line/${enc(l.line)}` }, badge(l.line), h('strong', {}, longName(l)), n ? h('span', { class: 'tag' }, plural(n, 'alert')) : null);
      };
      const groups = (text) => {
        const match = (l) => `${l.short} ${l.long}`.toLowerCase().includes(text);
        const rail = running.filter((l) => l.kind !== 3 && match(l));
        const bus = running.filter((l) => l.kind === 3 && match(l));
        const rest = resting.filter(match);
        return [
          rail.length && [h('h2', {}, rail.some((l) => l.kind === 4) ? 'Trains and ferries' : 'Trains'), list(rail.map(row))],
          bus.length && [h('h2', {}, 'Buses running today'), list(bus.map(row))],
          rest.length && h('details', {}, h('summary', { class: 'btn', style: { marginTop: '16px' } }, `${plural(rest.length, 'line')} without service today`), list(rest.map(row))),
        ].flat(2).filter(Boolean);
      };
      return [
        feedPicker(),
        h('div', { class: 'actions' },
          h('button', { class: 'btn primary', onclick: () => document.getElementById('locate').click() }, 'Near me'),
          h('a', { class: 'btn', href: '#/alerts' }, active ? `Alerts on ${plural(active, 'line')}` : 'Alerts'),
          h('a', { class: 'btn', href: '#/lost' }, 'Lost an item?')),
        h('p', { class: 'note' }, 'Tap the map to see stops and routes around any point.'),
        h('div', {}, groups(filter)),
      ];
    },
  };
}

// ---------------------------------------------------------------- arrivals

/** Likely time, 80% range, and schedule for one departure. */
function departureRow(d, now, { showBadge = true, stopName } = {}) {
  const f = d.forecast;
  const when = f?.likely ?? d.scheduled;
  const status = d.cancelled ? h('span', { class: 'verylate' }, 'Cancelled')
    : d.run && d.delay != null ? delaySpan(when - d.scheduled)
    : 'Not tracked yet';
  const detail = h('span', { class: 'sub num' }, `Scheduled ${clock(d.scheduled)} · `, status, stopName);
  const end = h('span', { class: 'end' },
    h('strong', { class: d.cancelled ? 'struck' : null }, d.cancelled ? clock(d.scheduled) : until(when, now)),
    f && !d.cancelled && h('span', { class: 'sub' }, range(f.early, f.late)));
  const body = [showBadge && badge(d.line), h('span', {}, h('strong', {}, calm(d.headsign)), detail), end];
  return h(d.run ? 'a' : 'div', { class: `row${showBadge ? '' : ' plain'}`, href: d.run ? `#/run/${d.run}` : null }, body);
}

const rangeNote = (departures) => {
  const evidence = departures.map((d) => d.forecast?.evidence).filter((e) => e != null);
  if (!evidence.length) return null;
  const thin = evidence.filter((e) => e < 3).length > evidence.length / 2;
  return h('p', { class: 'note' }, 'The smaller times are an 80% range: the bus should arrive inside it 4 times out of 5. ',
    thin ? 'There is little history for these trips yet, so the ranges lean on the agency’s estimate and are approximate.' : 'Ranges come from how similar past trips went.');
};

export function stop(id) {
  const departed = departedBox(id);
  return {
    every: 15,
    async load(signal) {
      const [s, alerts] = await Promise.all([api(`/stops/${enc(id)}`, signal), api(`/alerts?stop=${enc(id)}`, signal)]);
      this.title = s.info.name;
      return { ...s, alerts };
    },
    show(s, first) {
      if (!first) return;
      map.setFocus({});
      map.setRoute([], []);
      map.setPins([{ ...s.info, kind: 'stop' }]);
      map.flyTo(s.info.lon, s.info.lat);
    },
    render(s) {
      return [
        h('h1', {}, s.info.name),
        h('p', { class: 'sub' }, `Stop ${s.info.code || s.info.stop}`),
        h('div', { class: 'badges' }, s.lines.map((l) => badge(l, { small: true, link: true }))),
        h('h2', {}, 'Next departures'),
        list(s.departures.map((d) => departureRow(d, s.now)), 'Nothing is due here in the next 2 hours.'),
        rangeNote(s.departures),
        departed,
        alertSection(s.alerts, 'Alerts for this stop'),
      ];
    },
  };
}

export function near(lat, lon, isMe) {
  return {
    every: 15,
    title: isMe ? 'Near me' : 'Near this point',
    load: (signal) => api(`/nearby?lat=${lat}&lon=${lon}&radius=600`, signal),
    show(d, first) {
      if (!first) return;
      map.setFocus({});
      map.setRoute([], []);
      map.setPins([{ lat, lon, kind: isMe ? 'me' : 'point' }]);
      map.flyTo(lon, lat, 14.6);
    },
    render(d) {
      const groups = d.lines.map((g) => {
        const [next, ...later] = g.departures;
        const more = later.length ? `, then ${later.map((x) => until((x.forecast?.likely ?? x.scheduled), d.now)).join(', ')}` : '';
        return departureRow(next, d.now, { stopName: h('span', { style: { display: 'block' } }, `${g.stop_name}, ${metres(g.distance)}${more}`) });
      });
      const vehicles = d.vehicles.filter((v) => !v.stationary);
      return [
        h('h1', {}, isMe ? 'Near you' : 'Near this point'),
        h('h2', {}, 'Coming up'),
        list(groups, 'No departures within 600 m in the next 2 hours.'),
        d.lines.length ? rangeNote(d.lines.flatMap((g) => g.departures)) : null,
        h('h2', {}, 'Vehicles nearby'),
        list(vehicles.map(vehicleRow), 'No vehicles within 1.5 km right now.'),
        h('h2', {}, 'Stops'),
        list(d.stops.map((s) => h('a', { class: 'row plain', href: `#/stop/${enc(s.stop)}` },
          h('span', {}, h('strong', {}, s.name), h('span', { class: 'badges' }, s.lines.map((l) => badge(l, { small: true })))),
          h('span', { class: 'end sub' }, metres(s.distance)))), 'No stops within 600 m.'),
      ];
    },
  };
}

function vehicleRow(v) {
  const id = v.vehicle ? `Bus ${v.vehicle}` : 'Position estimated';
  return h('a', { class: 'row', href: `#/run/${v.run}` },
    badge(v.line),
    h('span', {}, h('strong', {}, calm(v.headsign) || 'Not in service'), h('span', { class: 'sub' }, id, v.off_route ? ', off its usual route' : '')),
    h('span', { class: 'end sub' }, v.stationary ? 'Parked' : delaySpan(v.delay), v.distance != null && h('span', { style: { display: 'block' } }, metres(v.distance))));
}

// ---------------------------------------------------------------- line

export function line(id) {
  let direction = 0;
  let data;
  const replay = replayBox(id);
  const view = {
    every: 15,
    async load(signal) {
      const [l, alerts] = await Promise.all([api(`/lines/${enc(id)}`, signal), api(`/alerts?line=${enc(id)}`, signal)]);
      this.title = `${l.info.short} ${l.info.long}`;
      return { ...l, alerts };
    },
    show(l, first) {
      if (!first) return;
      map.setPins([]);
      map.setFocus({ line: id });
      map.setRoute(l.directions.flatMap((d) => d.shapes), l.directions.flatMap((d) => d.stops), l.info.color);
      map.fit(l.directions.flatMap((d) => d.shapes.flat()));
    },
    busy: () => replay.active,
    leave: () => replay.stop(),
    render(l) {
      data = l;
      const live = l.vehicles.filter((v) => !v.stationary).sort((a, b) => (b.delay ?? 0) - (a.delay ?? 0));
      const parked = l.vehicles.length - live.length;
      const stops = h('div', {});
      const drawStops = () => {
        const d = data.directions[direction] ?? data.directions[0];
        stops.replaceChildren(
          h('div', { class: 'actions' }, data.directions.map((x, i) => h('button', {
            class: 'btn', 'aria-pressed': String(x === d), onclick: () => { direction = i; drawStops(); },
          }, calm(x.headsign) || `Direction ${x.direction + 1}`))),
          list((d?.stops ?? []).map((s) => h('a', { class: 'row plain', href: `#/stop/${enc(s.stop)}` }, h('strong', {}, s.name))), 'No stops listed.'));
      };
      drawStops();
      return [
        h('div', { class: 'head' }, badge(id), h('div', {}, h('h1', {}, l.info.long || lineName(id)))),
        replay.el,
        h('h2', {}, live.length ? `${plural(live.length, 'vehicle')} now` : 'Vehicles now'),
        list(live.map(vehicleRow), 'No vehicles are on this line right now.'),
        parked ? h('p', { class: 'note' }, `${plural(parked, 'more vehicle is', 'more vehicles are')} assigned to this line but parked for over 15 minutes.`) : null,
        alertSection(l.alerts, 'Alerts'),
        h('h2', {}, 'Stops'),
        stops,
      ];
    },
  };
  return view;
}

/** Position along a recorded track at time t, or null if it wasn't reporting. */
function trackAt(track, t) {
  let lo = 0;
  let hi = track.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (track[mid][0] <= t) lo = mid + 1;
    else hi = mid;
  }
  const a = track[lo - 1];
  const b = track[lo];
  if (!a) return null;
  if (!b) return t - a[0] <= 90 ? { lat: a[1], lon: a[2], delay: a[3], i: lo } : null;
  if (b[0] - a[0] > 400) return null;
  const f = (t - a[0]) / (b[0] - a[0]);
  return { lat: a[1] + f * (b[1] - a[1]), lon: a[2] + f * (b[2] - a[2]), delay: a[3], i: lo };
}

/** Replays the past hour, optionally against the same hour on an earlier day. */
function replayBox(id) {
  let today;
  let other = null;
  let timer;
  const box = { active: false };
  const message = h('p', { class: 'note' });
  const slider = h('input', { type: 'range', step: '5', 'aria-label': 'Time', oninput: () => { pause(); draw(); } });
  const time = h('time', {});
  const play = h('button', { class: 'play', 'aria-label': 'Play', onclick: () => (timer ? pause() : start()) }, '▶');
  const compare = h('select', { onchange: () => loadOther() });

  const pause = () => {
    clearInterval(timer);
    timer = null;
    play.textContent = '▶';
    play.setAttribute('aria-label', 'Play');
  };
  const start = () => {
    if (+slider.value >= +slider.max) slider.value = slider.min;
    play.textContent = '❚❚';
    play.setAttribute('aria-label', 'Pause');
    timer = setInterval(() => {
      slider.value = +slider.value + 10; // an hour in about 36 seconds
      draw();
      if (+slider.value >= +slider.max) pause();
    }, 100);
  };
  const place = (runs, t) => runs.map((r) => ({ r, at: trackAt(r.track, t) })).filter((x) => x.at);
  const trail = ({ r, at }, t, ghost) => ({
    ghost, path: [...r.track.slice(0, at.i).filter((p) => p[0] > t - 420).map((p) => [p[2], p[1]]), [at.lon, at.lat]],
  });
  const draw = () => {
    const t = +slider.value;
    time.textContent = clock(t);
    const now = place(today.runs, t);
    const then = other ? place(other.runs, t) : [];
    map.setVehicles(now.map(({ r, at }) => ({ run: r.run, line: id, lat: at.lat, lon: at.lon, delay: at.delay, ts: t })), t);
    map.setGhosts(then.map(({ at }) => ({ ...at, label: dateName(other.date).slice(0, 3) })));
    map.setTrails([...then.map((x) => trail(x, t, true)), ...now.map((x) => trail(x, t, false))].filter((x) => x.path.length > 1));
    if (other) {
      const mean = (xs) => (xs.length ? xs.reduce((s, x) => s + (x.at.delay ?? 0), 0) / xs.length : null);
      const [a, b] = [mean(now), mean(then)];
      message.textContent = !other.runs.length ? `Nothing was recorded on ${dateName(other.date)} at this time.`
        : `Average at ${clock(t)}: today ${a == null ? 'no vehicles' : delayText(a).toLowerCase()}, ${dateName(other.date)} ${b == null ? 'no vehicles' : delayText(b).toLowerCase()}. Outlined markers are ${dateName(other.date)}.`;
    } else {
      message.textContent = today.runs.length ? '' : 'No positions were recorded on this line in the past hour.';
    }
  };
  const fail = (e) => { message.textContent = e.message; };
  const loadOther = async () => {
    const days = +compare.value;
    try {
      other = days ? await api(`/lines/${enc(id)}/history?minutes=60&days_ago=${days}`) : null;
      if (box.active) draw();
    } catch (e) { fail(e); }
  };
  const open = async () => {
    opener.disabled = true;
    try {
      today = await api(`/lines/${enc(id)}/history?minutes=60`);
    } catch (e) {
      return opener.after(h('p', { class: 'error' }, e.message));
    } finally {
      opener.disabled = false;
    }
    box.active = true;
    Object.assign(slider, { min: today.since, max: today.now });
    slider.value = today.since;
    const day = Date.parse(`${today.date}T00:00:00Z`);
    compare.replaceChildren(h('option', { value: '0' }, 'No other day'), ...[1, 2, 3, 4, 5, 6, 7, 14, 21, 28].map((n) =>
      h('option', { value: String(n) }, `${dateName(new Date(day - n * 864e5).toISOString().slice(0, 10))}${n === 1 ? ' (the day before)' : n % 7 ? '' : ' (same weekday)'}`)));
    other = null;
    opener.hidden = true;
    controls.hidden = false;
    draw();
    start();
  };
  box.stop = () => {
    pause();
    if (!box.active) return;
    box.active = false;
    map.setGhosts([]);
    map.setTrails([]);
    opener.hidden = false;
    controls.hidden = true;
    document.dispatchEvent(new Event('live'));
  };
  const opener = h('button', { class: 'btn', onclick: open }, 'Replay the past hour');
  const controls = h('div', { class: 'box replay', hidden: true },
    h('div', { class: 'bar' }, play, slider, time),
    h('label', { class: 'field' }, 'Compare with', compare),
    message,
    h('button', { class: 'btn', onclick: () => box.stop() }, 'Back to live'));
  box.el = h('div', { class: 'actions' }, opener, controls);
  controls.style.flex = '1';
  return box;
}

// ---------------------------------------------------------------- run

export function run(id) {
  let ghosts = true;
  const drawGhosts = (days) => map.setGhosts(ghosts ? days.filter((d) => d.ghost).map((d) => ({ ...d.ghost, label: dateName(d.date).slice(0, 3) })) : []);
  return {
    every: 15,
    async load(signal) {
      const [r, past] = await Promise.all([api(`/runs/${id}`, signal), api(`/runs/${id}/compare?days=28`, signal)]);
      this.title = `${lineName(r.line)} ${calm(r.headsign)}`;
      return { ...r, past };
    },
    leave: () => map.setGhosts([]),
    show(r, first) {
      drawGhosts(r.past.days);
      if (!first) return;
      map.setPins([]);
      map.setFocus({ line: r.line, run: r.run });
      map.setRoute(r.shape.length ? [r.shape] : [], [], lines.get(r.line)?.color);
      if (r.vehicle) map.flyTo(r.vehicle.lon, r.vehicle.lat, 13.5);
      else map.fit(r.shape);
    },
    render(r) {
      const v = r.vehicle;
      const nextIndex = r.stops.findIndex((s) => s.forecast);
      const next = r.stops[nextIndex];
      // Compare like with like when there are enough such days.
      const same = r.past.days.filter((d) => d.same_kind);
      const days = same.length >= 3 ? same : r.past.days;
      const typical = usual(days, r.stops.length);
      const lastIndex = nextIndex < 0 ? r.stops.length - 1 : nextIndex - 1;
      const typicalHere = typical[lastIndex];
      const started = r.stops.length && r.now >= r.stops[0].scheduled + (v?.delay ?? 0);

      const headline = r.cancelled ? 'Cancelled'
        : v?.stationary ? 'Parked'
        : v ? (started ? delayText(v.delay) : `Leaves ${clock(r.stops[0].scheduled + Math.max(0, v.delay ?? 0))}`)
        : nextIndex >= 0 ? 'Not on the road yet' : 'Finished';
      const facts = [
        v && (v.estimated ? 'No GPS, position estimated' : `seen ${duration(r.now - v.ts)} ago`),
        v?.off_route && 'off its usual route',
        v?.stationary && `hasn’t moved for ${duration(r.now - r.moved_at)}`,
      ].filter(Boolean).join(', ');

      const parts = [
        h('div', { class: 'head' }, badge(r.line, { link: Boolean(r.line) }), h('div', {}, h('h1', {}, calm(r.headsign) || 'Not in service'))),
        h('p', { class: `now-big ${r.cancelled ? 'verylate' : v && !v.stationary && started ? delayClass(v.delay) : ''}` }, headline),
        facts && h('p', { class: 'sub' }, facts[0].toUpperCase() + facts.slice(1)),
        r.vehicle_id ? h('a', { class: 'unit box', href: `#/vehicle/${enc(r.vehicle_id)}` }, h('strong', {}, `${isTrain(r.line) ? 'Vehicle' : 'Bus'} ${r.vehicle_id}`), h('span', { class: 'sub' }, modelName(r.model) ?? 'Model unknown'))
          : isTrain(r.line) && h('p', { class: 'note' }, 'The agency doesn’t publish unit numbers or positions for trains.'),
        v && !v.stationary && next && h('p', {}, 'Next stop ', h('a', { href: `#/stop/${enc(next.stop)}` }, next.name), ` around ${clock(next.forecast.likely)}.`),
        v && !r.agency_tracks && !v.stationary && h('p', { class: 'note' }, 'The agency isn’t publishing arrival predictions for this trip.'),
      ];
      if (r.stops.length > 1) {
        const today = r.past.today.map((d) => d);
        parts.push(h('h2', {}, 'Compared with previous days'));
        if (typicalHere && v?.delay != null && !v.stationary) {
          const diff = v.delay - typicalHere.mid;
          const words = Math.abs(diff) < 60 ? 'about the same as usual' : `${Math.round(Math.abs(diff) / 60)} min ${diff > 0 ? 'later' : 'earlier'} than usual`;
          parts.push(h('p', {}, h('strong', {}, `${words[0].toUpperCase()}${words.slice(1)}`), ` at this point. Usually ${delayText(typicalHere.mid).toLowerCase()} here, over ${plural(typicalHere.n, 'day')}.`));
        } else if (!r.past.days.length) {
          parts.push(h('p', { class: 'note' }, 'This trip hasn’t been recorded on an earlier day yet. The comparison fills in as the logger runs.'));
        }
        parts.push(delayChart(r.stops, today, typical));
        if (r.past.days.some((d) => d.ghost)) {
          parts.push(h('label', { class: 'field' }, h('input', { type: 'checkbox', checked: ghosts, onchange: (e) => { ghosts = e.target.checked; drawGhosts(r.past.days); } }), 'Show where it was at this time on earlier days'));
        }
        if (r.past.days.length) {
          const median = (d) => { const s = d.delays.filter((x) => x != null).sort((a, b) => a - b); return s[Math.floor(s.length / 2)]; };
          parts.push(h('details', { 'data-key': 'days' }, h('summary', { class: 'btn' }, `Each of the ${plural(r.past.days.length, 'earlier day')}`),
            h('table', {}, h('thead', {}, h('tr', {}, h('th', {}, 'Day'), h('th', {}, 'Vehicle'), h('th', {}, 'Typical delay'))),
              h('tbody', {}, r.past.days.map((d) => h('tr', {}, h('td', {}, h('a', { href: `#/run/${d.run}` }, dateName(d.date))), h('td', {}, d.vehicle ?? '–'), h('td', {}, delaySpan(median(d)))))))));
        }
        parts.push(h('h2', {}, 'Stops'), h('ol', { class: 'trip' }, r.stops.map((s) => {
          const f = s.forecast;
          const at = s.actual ?? f?.likely;
          return h('li', { class: s.passed ? 'passed' : null }, h('a', { class: 'row plain', href: `#/stop/${enc(s.stop)}` },
            h('span', {}, h('strong', {}, s.name), h('span', { class: 'sub num' }, `Scheduled ${clock(s.scheduled)}`, s.skipped ? ' · not served' : '')),
            h('span', { class: 'end' }, h('strong', {}, at ? clock(at) : '–'),
              h('span', { class: 'sub' }, f ? range(f.early, f.late) : s.actual ? delaySpan(s.actual - s.scheduled) : s.passed ? 'Not recorded' : ''))));
        })));
        const evidence = next?.forecast?.evidence;
        if (evidence != null) {
          parts.push(h('p', { class: 'note' }, 'Ranges are 80% likely to contain the arrival. ', evidence >= 1
            ? `They draw on about ${Math.round(evidence)} similar past ${Math.round(evidence) === 1 ? 'trip' : 'trips'} plus the agency’s estimate.`
            : 'There are no similar past trips yet, so they are based on the agency’s estimate.'));
        }
      }
      return parts;
    },
  };
}

// ---------------------------------------------------------------- vehicles and lost items

const lostSteps = () => h('div', { class: 'box' },
  h('h2', {}, 'Left something behind?'),
  h('p', {}, 'Note the bus number, line, and time, then report it to the agency. They can check that bus.'),
  feed.lostUrl ? h('p', {}, h('a', { href: feed.lostUrl, target: '_blank', rel: 'noopener noreferrer' }, `Report lost property to ${feed.name}`)) : null);

export function lost() {
  return {
    title: 'Find a lost item',
    load: async () => null,
    show() {},
    render: () => [
      h('h1', {}, 'Which bus were you on?'),
      h('p', {}, 'Every bus has a unit number. Find the stop where you got on or off, then open “Buses that already left” to see which bus it was.'),
      h('div', { class: 'actions' },
        h('button', { class: 'btn primary', onclick: () => document.getElementById('q').focus() }, 'Search for the stop'),
        h('button', { class: 'btn', onclick: () => document.getElementById('locate').click() }, 'Stops near me')),
      h('p', { class: 'note' }, 'If you know the bus number, search for it to see where it is now. Many trains don’t publish unit numbers, so for those give the agency the line, direction, and time.'),
      lostSteps(),
      back(),
    ],
  };
}

/** On a stop's page: which vehicles were here, recently or around a chosen time. */
function departedBox(id) {
  const results = h('div', {});
  const when = h('input', { type: 'datetime-local', 'aria-label': 'Around what time', onchange: () => load() });
  const load = async () => {
    const at = when.value ? Date.parse(`${when.value}Z`) / 1000 - feed.offset : null;
    results.replaceChildren(h('p', { class: 'note' }, 'Loading…'));
    try {
      const d = await api(`/stops/${enc(id)}/departed${at ? `?around=${at}` : ''}`);
      results.replaceChildren(
        h('p', { class: 'sub' }, at ? `Between ${dateTime(d.from, d.now)} and ${clock(d.to)}` : 'In the last 2 hours'),
        list(d.departed.map((x) => h('a', { class: 'row', href: x.vehicle ? `#/vehicle/${enc(x.vehicle)}` : `#/run/${x.run}` }, badge(x.line),
          h('span', {}, h('strong', {}, x.vehicle ? `${isTrain(x.line) ? 'Vehicle' : 'Bus'} ${x.vehicle}` : 'Train, number not published'), h('span', { class: 'sub' }, [calm(x.headsign), x.model?.name].filter(Boolean).join(' · '))),
          h('span', { class: 'end' }, h('strong', {}, clock(x.ts)), h('span', { class: 'sub' }, `due ${clock(x.scheduled)}`)))), 'No departures were recorded then. The logger may have been off, or the bus lost its signal.'),
        lostSteps());
    } catch (e) {
      results.replaceChildren(h('p', { class: 'error' }, e.message));
    }
  };
  return h('details', { 'data-key': 'departed', style: { marginTop: '16px' }, ontoggle: (e) => { if (e.target.open && !results.childNodes.length) load(); } },
    h('summary', { class: 'btn' }, 'Buses that already left'),
    h('label', { class: 'field' }, 'Around', when), results);
}

export function vehicle(id) {
  return {
    every: 30,
    title: `Bus ${id}`,
    load: (signal) => api(`/vehicles/${enc(id)}`, signal),
    show(d, first) {
      if (!first) return;
      map.setRoute([], []);
      map.setPins([]);
      map.setFocus({ run: d.latest.run });
      if (d.latest.lat != null) map.flyTo(d.latest.lon, d.latest.lat, 14);
    },
    render(d) {
      const at = d.latest;
      const fresh = at.ts && d.now - at.ts < 600;
      const days = Map.groupBy(d.trips, (t) => t.date);
      return [
        h('h1', {}, `Bus ${d.vehicle}`),
        h('p', { class: 'sub' }, modelName(d.model) ?? 'Model unknown'),
        h('p', {}, !at.ts ? 'No position recorded.' : at.stationary ? `Parked${fresh ? '' : ' when last seen'}, last moved ${dateTime(at.moved_at, d.now)}.`
          : fresh ? h('a', { href: `#/run/${at.run}` }, 'On the road now') : `Last seen ${dateTime(at.ts, d.now)}.`),
        lostSteps(),
        h('h2', {}, 'Recent trips'),
        [...days].map(([date, trips]) => h('details', { 'data-key': `day-${date}`, open: date === d.trips[0].date },
          h('summary', { class: 'btn', style: { margin: '6px 0' } }, `${dateName(date)}: ${plural(trips.length, 'trip')}`),
          list(trips.map((t) => h('a', { class: 'row', href: `#/run/${t.run}` }, badge(t.line),
            h('span', {}, h('strong', {}, calm(t.headsign) || 'Not in service'), h('span', { class: 'sub num' }, t.scheduled ? `Scheduled ${clock(t.scheduled)}` : '')),
            h('span', { class: 'end sub' }, t.from && t.to ? range(t.from, t.to) : '')))))),
      ];
    },
  };
}

// ---------------------------------------------------------------- alerts

const EFFECTS = {
  NO_SERVICE: 'No service', REDUCED_SERVICE: 'Reduced service', SIGNIFICANT_DELAYS: 'Delays', DETOUR: 'Detour',
  ADDITIONAL_SERVICE: 'Extra service', MODIFIED_SERVICE: 'Changed service', STOP_MOVED: 'Stop moved',
  ACCESSIBILITY_ISSUE: 'Accessibility', NO_EFFECT: 'Notice', OTHER_EFFECT: 'Notice', UNKNOWN_EFFECT: 'Notice',
};

function alertItem(a) {
  // Cleaned to basic formatting by the server; the only HTML we insert.
  const body = h('div', {});
  body.innerHTML = a.html;
  body.querySelectorAll('a').forEach((x) => { x.target = '_blank'; });
  const upcoming = !a.ended && a.started > Date.now() / 1000;
  const when = a.ended ? `Ended ${dateTime(a.ended)}` : `${upcoming ? 'Starts' : 'Since'} ${dateTime(a.started)}`;
  const shown = [...a.lines].slice(0, 12);
  return h('details', { class: 'alert', 'data-key': `alert-${a.id}` },
    h('summary', {},
      h('span', { class: 'meta' }, h('span', { class: 'tag' }, EFFECTS[a.effect] ?? 'Notice'), when),
      h('strong', {}, a.title || 'Service alert'),
      h('span', { class: 'badges' }, shown.map((l) => badge(l, { small: true })), a.lines.length > shown.length ? h('span', { class: 'sub' }, `+${a.lines.length - shown.length} more`) : null)),
    h('div', { class: 'body' },
      h('dl', {},
        h('dt', {}, 'Started'), h('dd', {}, dateTime(a.started)),
        h('dt', {}, 'Ended'), h('dd', {}, a.ended ? dateTime(a.ended) : 'Still active'),
        !a.ended && a.expected_end ? [h('dt', {}, 'Planned end'), h('dd', {}, dateTime(a.expected_end))] : null,
        h('dt', {}, 'First seen'), h('dd', {}, dateTime(a.first_seen)),
        a.edits ? [h('dt', {}, 'Edited'), h('dd', {}, plural(a.edits, 'time'))] : null),
      body,
      a.url ? h('p', {}, h('a', { href: a.url, target: '_blank', rel: 'noopener noreferrer' }, 'More from the agency')) : null));
}
function alertSection({ alerts }, title) {
  const active = alerts.filter((a) => !a.ended);
  const ended = alerts.filter((a) => a.ended);
  return h('div', {},
    h('h2', {}, title),
    active.length ? active.map(alertItem) : h('p', { class: 'note' }, 'No alerts right now.'),
    ended.length ? h('details', { 'data-key': 'ended' }, h('summary', { class: 'btn' }, `${plural(ended.length, 'past alert')}`), ended.map(alertItem)) : null);
}
export function alerts() {
  return {
    every: 60,
    title: 'Alerts',
    load: (signal) => api('/alerts', signal),
    show() {},
    render: (d) => [h('h1', {}, 'Alerts'), alertSection(d, 'Active'), back()],
  };
}

// ---------------------------------------------------------------- feed status

export function freshness(age) {
  // Between our own polls, data ages without the agency being at fault.
  const slack = Math.max(0, feed.poll - 15);
  return age == null ? 'critical' : age <= 90 + slack ? 'good' : age <= 180 + slack ? 'warning' : 'critical';
}
export function status() {
  return {
    every: 10,
    title: 'Data feeds',
    load: (signal) => api('/status', signal),
    show() {},
    render(d) {
      const today = new Date((d.now + feed.offset) * 1000).toISOString().slice(0, 10);
      const stalled = d.sources.length && d.sources.every((s) => d.now - s.current.checked_at > 120 + feed.poll);
      const source = (s) => {
        const age = s.current.refreshed_at == null ? null : d.now - s.current.refreshed_at;
        const w = s.windows;
        const cell = (x, f) => (x == null ? '–' : f(x));
        const secs = (x) => cell(x, (v) => (v < 100 ? `${Math.round(v)} s` : duration(v)));
        const row = (name, x) => h('tr', {}, h('td', {}, name), h('td', {}, percent(x.uptime)), h('td', {}, secs(x.median_refresh ?? x.mean_refresh)), h('td', {}, secs(x.max_refresh)));
        return h('section', { class: 'box' },
          h('h2', {}, s.name),
          h('p', { class: 'now-big' }, h('span', { class: `dot ${freshness(age)}`, style: { display: 'inline-block', marginRight: '9px', verticalAlign: '3px' } }),
            age == null ? 'No data yet' : [h('span', { 'data-since': String(s.current.refreshed_at) }, duration(age)), ' ago']),
          h('p', { class: 'sub num' }, age == null ? '' : `Last refreshed by the agency ${dateTime(s.current.refreshed_at, d.now)}. `, `We last checked ${duration(d.now - s.current.checked_at)} ago.`),
          s.current.error ? h('p', { class: 'error' }, `Last check failed: ${s.current.error}`) : null,
          h('table', {},
            h('thead', {}, h('tr', {}, h('th', {}, 'Period'), h('th', {}, 'Uptime'), h('th', {}, 'Refreshes every'), h('th', {}, 'Longest gap'))),
            h('tbody', {}, row('Past hour', w.hour), row('24 hours', w.day), row('7 days', w.week), row('30 days', w.month), row('All time', w.all))),
          h('p', { class: 'sub', style: { marginTop: '16px' } }, 'Refresh intervals, past hour'),
          refreshChart(s.intervals, d.now),
          h('p', { class: 'sub' }, 'Uptime by hour'),
          uptimeStrip(hourCells(s.hours, d.now), '48 hours ago', 'Now'),
          h('p', { class: 'sub', style: { marginTop: '12px' } }, 'Uptime by day'),
          uptimeStrip(dayCells(s.days, today), '90 days ago', 'Today'),
          w.all.incomplete ? h('p', { class: 'note' }, `${percent(w.all.incomplete / w.all.polls)} of checks (${w.all.incomplete}) got a file that was cut short. The readable part is still used.`) : null);
      };
      return [
        h('h1', {}, 'Data feeds'),
        h('p', { class: 'sub' }, `How fresh and reliable the ${feed.name} feeds are.`),
        stalled ? h('p', { class: 'error' }, 'The logger (spork-daemon) isn’t running, so nothing new is being recorded.') : null,
        d.sources.map(source),
        h('p', { class: 'note' }, 'A feed counts as up while its data is under 3 minutes old. Grey periods weren’t monitored because the logger was off, and don’t count either way.'),
        h('h2', {}, 'Schedule versions'),
        list(d.schedules.map((v) => h('div', { class: 'row plain' },
          h('span', {}, h('strong', {}, v.from ? `${dateName(v.from)} to ${dateName(v.to)}` : 'No service dates'), h('span', { class: 'sub' }, `Added ${dateTime(v.fetched_at, d.now)}`)),
          v.in_use ? h('span', { class: 'tag' }, 'In use') : null)), 'No schedule loaded yet.'),
        h('p', { class: 'note' }, `Database size: ${(d.database_bytes / 1e6).toFixed(0)} MB`),
        back(),
      ];
    },
  };
}

// ---------------------------------------------------------------- search

export function search(text) {
  return {
    title: 'Search',
    load: (signal) => api(`/search?q=${enc(text)}`, signal),
    show() {},
    render(d) {
      if (!d.lines.length && !d.stops.length && !d.vehicles.length) return [h('p', { class: 'note' }, `Nothing matches “${text}”. Try a line number, a street, a bus number, or the stop number on the sign.`)];
      return [
        d.lines.length ? [h('h2', {}, 'Lines'), list(d.lines.map((l) => h('a', { class: 'row', href: `#/line/${enc(l.line)}` }, badge(l.line), h('strong', {}, longName(l)))))] : null,
        d.vehicles.length ? [h('h2', {}, 'Buses by unit number'), list(d.vehicles.map((v) => h('a', { class: 'row plain', href: `#/vehicle/${enc(v.vehicle)}` },
          h('span', {}, h('strong', {}, `Bus ${v.vehicle}`), h('span', { class: 'sub' }, modelName(v.model) ?? '')), h('span', { class: 'end sub' }, `Seen ${dateTime(v.last_seen)}`))))] : null,
        d.stops.length ? [h('h2', {}, 'Stops'), list(d.stops.map((s) => h('a', { class: 'row plain', href: `#/stop/${enc(s.stop)}` }, h('strong', {}, s.name), h('span', { class: 'end sub' }, `#${s.code || s.stop}`))))] : null,
      ].flat().filter(Boolean);
    },
  };
}
