// Hand-drawn SVG charts. Each has a crosshair or per-mark tooltip that works
// with touch and mouse; the same numbers are always available as text nearby.
import { dateName, dateTime, clock, delayText, duration, h, percent, svg } from '/util.js';

const W = 360;
const tipRow = (color, value, label) => h('div', {}, color && h('i', { style: { background: color } }), h('strong', {}, value), label);

/** Attach a tooltip: `find` maps an x position (in chart units) to {x, content}. */
function hover(wrap, chart, find) {
  const tip = h('div', { class: 'tip', hidden: true });
  const rule = svg('line', { class: 'zero', y1: 0, y2: chart.viewBox.baseVal.height, visibility: 'hidden' });
  chart.append(rule);
  const move = (e) => {
    const box = chart.getBoundingClientRect();
    const found = find(((e.clientX - box.left) / box.width) * W);
    if (!found) return leave();
    tip.replaceChildren(...found.content);
    tip.hidden = false;
    rule.setAttribute('x1', found.x);
    rule.setAttribute('x2', found.x);
    rule.setAttribute('visibility', 'visible');
    const x = (found.x / W) * box.width;
    tip.style.left = `${x > box.width / 2 ? Math.max(0, x - tip.offsetWidth - 10) : x + 10}px`;
  };
  const leave = () => {
    tip.hidden = true;
    rule.setAttribute('visibility', 'hidden');
  };
  chart.addEventListener('pointermove', move);
  chart.addEventListener('pointerdown', move);
  chart.addEventListener('pointerleave', leave);
  wrap.append(tip);
}

const quantile = (sorted, q) => {
  const i = (sorted.length - 1) * q;
  const lo = Math.floor(i);
  return sorted[lo] + (sorted[Math.ceil(i)] - sorted[lo]) * (i - lo);
};

/** Median and 10–90% range of past delays at each stop. */
export function usual(days, count) {
  return Array.from({ length: count }, (_, i) => {
    const v = days.map((d) => d.delays[i]).filter((d) => d != null).sort((a, b) => a - b);
    return v.length ? { mid: quantile(v, 0.5), lo: quantile(v, 0.1), hi: quantile(v, 0.9), n: v.length } : null;
  });
}

/** Delay along the route: this trip, its forecast, and the same trip before. */
export function delayChart(stops, today, past) {
  const H = 190;
  const [left, right, top, bottom] = [34, 6, 10, 22];
  const end = stops.at(-1).along || 1;
  const x = (i) => left + (stops[i].along / end) * (W - left - right);
  const forecast = stops.map((s) => s.forecast && { mid: s.forecast.likely - s.scheduled, lo: s.forecast.early - s.scheduled, hi: s.forecast.late - s.scheduled });
  const values = [0, 180, ...today, ...past.flatMap((p) => p && [p.lo, p.hi]), ...forecast.flatMap((f) => f && [f.lo, f.hi])].filter((v) => v != null);
  const step = [120, 300, 600, 1200, 1800, 3600].find((s) => (Math.max(...values) - Math.min(...values)) / s <= 5) ?? 7200;
  const lo = Math.floor(Math.min(...values) / step) * step;
  const hi = Math.ceil(Math.max(...values) / step) * step;
  const y = (v) => top + ((hi - v) / (hi - lo)) * (H - top - bottom);

  // Break lines where data is missing rather than bridging long gaps.
  const segments = (series) => {
    const out = [[]];
    series.forEach((v, i) => (v == null ? out.at(-1).length && out.push([]) : out.at(-1).push(i)));
    return out.filter((s) => s.length);
  };
  const path = (idx, f) => idx.map((i, n) => `${n ? 'L' : 'M'}${x(i).toFixed(1)} ${y(f(i)).toFixed(1)}`).join('');
  const line = (series, get, attrs) => segments(series).map((s) =>
    s.length === 1
      ? svg('circle', { cx: x(s[0]), cy: y(get(s[0])), r: 2, style: `fill:${attrs.color}` })
      : svg('path', { d: path(s, get), fill: 'none', style: `stroke:${attrs.color}`, 'stroke-width': attrs.width, 'stroke-dasharray': attrs.dash, 'stroke-linejoin': 'round', 'stroke-linecap': 'round' }));
  const band = (series, color) => segments(series).filter((s) => s.length > 1).map((s) =>
    svg('path', { d: `${path(s, (i) => series[i].hi)}${path([...s].reverse(), (i) => series[i].lo).replace('M', 'L')}Z`, style: `fill:${color}` }));

  const chart = svg('svg', { viewBox: `0 0 ${W} ${H}`, role: 'img', 'aria-label': 'Delay along the route compared with previous days' });
  for (let v = lo; v <= hi; v += step) {
    chart.append(
      svg('line', { class: v === 0 ? 'zero' : 'grid', x1: left, x2: W - right, y1: y(v), y2: y(v) }),
      svg('text', { x: left - 6, y: y(v) + 4, 'text-anchor': 'end' }, `${v > 0 ? '+' : ''}${v / 60}`),
    );
  }
  chart.append(
    svg('text', { x: left, y: H - 4 }, 'Start of route'),
    svg('text', { x: W - right, y: H - 4, 'text-anchor': 'end' }, 'End'),
    ...band(past, 'var(--past-wash)'),
    ...band(forecast, 'var(--accent-wash)'),
    ...line(past, (i) => past[i].mid, { color: 'var(--past)', width: 2 }),
    ...line(forecast, (i) => forecast[i].mid, { color: 'var(--accent)', width: 2, dash: '2 5' }),
    ...line(today, (i) => today[i], { color: 'var(--accent)', width: 2.5 }),
  );
  const wrap = h('div', { class: 'chart' }, chart);
  hover(wrap, chart, (px) => {
    const i = stops.reduce((best, _, n) => (Math.abs(x(n) - px) < Math.abs(x(best) - px) ? n : best), 0);
    const [t, f, p] = [today[i], forecast[i], past[i]];
    return { x: x(i), content: [
      h('div', {}, stops[i].name),
      t != null && tipRow('var(--accent)', delayText(t), 'today'),
      t == null && f && tipRow('var(--accent)', delayText(f.mid), 'expected'),
      p && tipRow('var(--past)', delayText(p.mid), 'usually'),
    ].filter(Boolean) };
  });
  const key = (style, text, band) => h('span', {}, h('i', { class: band ? 'band' : null, style: { background: style } }), text);
  return h('div', {},
    h('p', { class: 'sub' }, 'Minutes behind schedule along the route'),
    wrap,
    h('div', { class: 'legend' },
      key('var(--accent)', 'Today'),
      forecast.some(Boolean) && key('var(--accent-wash)', 'Expected range', true),
      past.some(Boolean) && key('var(--past)', 'Usual'),
      past.some((p) => p?.n > 1) && key('var(--past-wash)', 'Usual range', true)));
}

const health = (s) => (s?.uptime == null ? 'var(--line)' : s.uptime >= 0.99 ? 'var(--good)' : s.uptime >= 0.9 ? 'var(--warning)' : 'var(--critical)');

/** One cell per hour or day, oldest first; grey where we weren't watching. */
export function uptimeStrip(cells, from, to) {
  const H = 34;
  const gap = cells.length > 60 ? 1 : 2;
  const w = W / cells.length;
  const chart = svg('svg', { viewBox: `0 0 ${W} ${H}`, role: 'img', 'aria-label': `Uptime from ${from} to ${to}` },
    cells.map((c, i) => svg('rect', { x: i * w, y: 0, width: w - gap, height: H, rx: 1.5, style: `fill:${health(c.stats)}` })));
  const wrap = h('div', { class: 'chart' }, chart);
  hover(wrap, chart, (px) => {
    const i = Math.min(cells.length - 1, Math.max(0, Math.floor(px / w)));
    const s = cells[i].stats;
    return { x: (i + 0.5) * w, content: [
      h('div', {}, cells[i].label),
      s?.uptime == null ? h('div', {}, 'Not monitored') : tipRow(null, percent(s.uptime), 'up'),
      s?.mean_refresh && tipRow(null, `${Math.round(s.mean_refresh)} s`, 'average refresh'),
    ].filter(Boolean) };
  });
  return h('div', {}, wrap, h('div', { class: 'legend', style: { justifyContent: 'space-between' } }, h('span', {}, from), h('span', {}, to)));
}

export function hourCells(hours, now) {
  const byHour = new Map(hours.map((x) => [x.t, x.stats]));
  const current = now - (now % 3600);
  return Array.from({ length: 48 }, (_, i) => {
    const t = current - (47 - i) * 3600;
    return { label: `${dateTime(t, now)} – ${clock(t + 3600)}`, stats: byHour.get(t) };
  });
}
export function dayCells(days, today) {
  const byDay = new Map(days.map((d) => [d.date, d.stats]));
  const start = Date.parse(`${today}T00:00:00Z`);
  return Array.from({ length: 90 }, (_, i) => {
    const date = new Date(start - (89 - i) * 864e5).toISOString().slice(0, 10);
    return { label: dateName(date), stats: byDay.get(date) };
  });
}

/** Seconds between refreshes over the last hour. */
export function refreshChart(intervals, now) {
  const H = 110;
  const [left, top, bottom] = [34, 8, 20];
  const max = Math.max(60, ...intervals.map((i) => i[1]));
  const step = max <= 60 ? 30 : max <= 180 ? 60 : max <= 600 ? 180 : Math.ceil(max / 3 / 300) * 300;
  const hi = Math.ceil(max / step) * step;
  const y = (v) => top + ((hi - v) / hi) * (H - top - bottom);
  const x = (t) => left + ((t - (now - 3600)) / 3600) * (W - left - 4);
  const chart = svg('svg', { viewBox: `0 0 ${W} ${H}`, role: 'img', 'aria-label': 'Seconds between refreshes over the last hour' });
  for (let v = 0; v <= hi; v += step) {
    chart.append(svg('line', { class: 'grid', x1: left, x2: W, y1: y(v), y2: y(v) }), svg('text', { x: left - 6, y: y(v) + 4, 'text-anchor': 'end' }, `${v} s`));
  }
  chart.append(
    svg('text', { x: left, y: H - 3 }, '1 hour ago'),
    svg('text', { x: W, y: H - 3, 'text-anchor': 'end' }, 'Now'),
    ...intervals.map(([t, v]) => svg('line', { x1: x(t), x2: x(t), y1: y(0), y2: y(v), 'stroke-width': 2, style: 'stroke:var(--accent)' })));
  const wrap = h('div', { class: 'chart' }, chart);
  hover(wrap, chart, (px) => {
    if (!intervals.length) return null;
    const near = intervals.reduce((a, b) => (Math.abs(x(b[0]) - px) < Math.abs(x(a[0]) - px) ? b : a));
    return { x: x(near[0]), content: [tipRow('var(--accent)', duration(near[1]), 'since the one before'), h('div', {}, clock(near[0]))] };
  });
  return wrap;
}
