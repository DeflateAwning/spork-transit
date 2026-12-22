// The map: basemap, routes, stops, vehicles, and what is highlighted.
import * as maplibregl from '/vendor/maplibre-gl.mjs';
import { delayClass, feed, lineName } from '/util.js';

const dark = matchMedia('(prefers-color-scheme: dark)');
const wide = matchMedia('(min-width: 820px)');
const FONT = ['Noto Sans Bold'];
const empty = { type: 'FeatureCollection', features: [] };
const styleUrl = () => `https://tiles.openfreemap.org/styles/${dark.matches ? 'dark' : 'positron'}`;

// Data survives style changes (light/dark), which wipe the map's sources.
const data = { network: empty, stops: empty, route: empty, routeStops: empty, trails: empty, ghosts: empty, vehicles: empty, pins: empty };
let map;
let ready = false;
let focus = { line: null, run: null };
let handlers = {};

const COLORS = {
  light: { early: '#257de0', ontime: '#4b5257', late: '#d9601f', verylate: '#c22b2c', unknown: '#8d9196', ink: '#191919', paper: '#ffffff', net: '#7b8794' },
  dark: { early: '#338ced', ontime: '#646b70', late: '#cf5a1c', verylate: '#d2393a', unknown: '#555a5f', ink: '#efefef', paper: '#191a1b', net: '#7f8a94' },
};
const colors = () => COLORS[dark.matches ? 'dark' : 'light'];

export function create(container, on) {
  handlers = on;
  map = new maplibregl.Map({
    container,
    style: styleUrl(),
    center: feed.center,
    zoom: wide.matches ? 11.3 : 10.6,
    minZoom: 8,
    attributionControl: false,
    dragRotate: false,
    pitchWithRotate: false,
  });
  map.touchZoomRotate.disableRotation();
  map.addControl(new maplibregl.AttributionControl({ compact: true, customAttribution: feed.attribution }), wide.matches ? 'bottom-left' : 'bottom-right');
  map.on('style.load', setup);
  // The credit stays one tap away on phones instead of covering the map.
  if (!wide.matches) map.once('load', () => map.getContainer().querySelector('.maplibregl-ctrl-attrib')?.classList.remove('maplibregl-compact-show'));
  map.on('click', click);
  map.on('mousemove', (e) => {
    if (ready) map.getCanvas().style.cursor = hit(e.point, 4) ? 'pointer' : '';
  });
  dark.addEventListener('change', () => {
    ready = false;
    map.setStyle(styleUrl());
  });
  return map;
}

/** A round marker with a nose pointing in the direction of travel. */
function vehicleIcon(fill, stroke, nose) {
  const size = 72;
  const ctx = Object.assign(document.createElement('canvas'), { width: size, height: size }).getContext('2d');
  ctx.translate(size / 2, size / 2);
  ctx.lineJoin = 'round';
  ctx.fillStyle = fill;
  ctx.strokeStyle = stroke;
  ctx.lineWidth = 4;
  ctx.beginPath();
  if (nose) {
    ctx.arc(0, 0, 21, -Math.PI / 2 + 0.62, -Math.PI / 2 - 0.62);
    ctx.lineTo(0, -33);
  } else {
    ctx.arc(0, 0, 21, 0, 2 * Math.PI);
  }
  ctx.closePath();
  ctx.fill();
  ctx.stroke();
  return ctx.getImageData(0, 0, size, size);
}

function setup() {
  const c = colors();
  for (const state of ['early', 'ontime', 'late', 'verylate', 'unknown']) {
    for (const nose of [true, false]) {
      const suffix = nose ? '-nose' : '';
      map.addImage(`v-${state}${suffix}`, vehicleIcon(c[state], c.paper, nose), { pixelRatio: 2 });
      map.addImage(`e-${state}${suffix}`, vehicleIcon(c.paper, c[state], nose), { pixelRatio: 2 });
    }
  }
  map.addImage('ghost', vehicleIcon(c.paper, c.net, false), { pixelRatio: 2 });
  for (const [id, d] of Object.entries(data)) map.addSource(id, { type: 'geojson', data: d });
  const round = { 'line-join': 'round', 'line-cap': 'round' };
  const add = (layer) => map.addLayer(layer);

  add({ id: 'network', type: 'line', source: 'network', layout: round, paint: {
    'line-color': ['coalesce', ['get', 'color'], c.net],
    'line-width': ['interpolate', ['linear'], ['zoom'], 9, ['case', ['has', 'color'], 1.5, 0.5], 14, ['case', ['to-boolean', ['get', 'color']], 5, 2.5]],
    'line-opacity': ['case', ['to-boolean', ['get', 'color']], 0.9, 0.45],
  } });
  add({ id: 'route-casing', type: 'line', source: 'route', layout: round, paint: { 'line-color': c.paper, 'line-width': 8 } });
  add({ id: 'route', type: 'line', source: 'route', layout: round, paint: { 'line-color': ['coalesce', ['get', 'color'], c.ink], 'line-width': 4 } });
  add({ id: 'trails', type: 'line', source: 'trails', layout: round, paint: {
    'line-color': ['case', ['get', 'ghost'], c.net, c.early], 'line-width': 5, 'line-opacity': 0.55 } });
  add({ id: 'stops', type: 'circle', source: 'stops', minzoom: 13.5, paint: {
    'circle-radius': ['interpolate', ['linear'], ['zoom'], 13.5, 2.5, 17, 7], 'circle-color': c.paper, 'circle-stroke-color': c.net, 'circle-stroke-width': 1.5 } });
  add({ id: 'routeStops', type: 'circle', source: 'routeStops', minzoom: 11, paint: {
    'circle-radius': ['interpolate', ['linear'], ['zoom'], 11, 2, 16, 7], 'circle-color': c.paper, 'circle-stroke-color': c.ink, 'circle-stroke-width': 1.5 } });
  add({ id: 'pins', type: 'circle', source: 'pins', paint: {
    'circle-radius': ['match', ['get', 'kind'], 'stop', 9, 8], 'circle-color': ['match', ['get', 'kind'], 'stop', c.ink, c.early],
    'circle-stroke-color': c.paper, 'circle-stroke-width': 3 } });
  const label = {
    'icon-allow-overlap': true, 'icon-rotation-alignment': 'map', 'text-font': FONT, 'text-optional': true,
    'text-allow-overlap': true, 'icon-size': ['interpolate', ['linear'], ['zoom'], 9.5, 0.36, 13, 0.9], 'icon-rotate': ['get', 'bearing'],
  };
  add({ id: 'ghosts', type: 'symbol', source: 'ghosts', layout: { ...label, 'icon-image': 'ghost', 'icon-size': 0.8, 'text-field': ['get', 'label'], 'text-size': 10 }, paint: { 'text-color': c.ink } });
  add({ id: 'vehicles', type: 'symbol', source: 'vehicles', layout: {
    ...label, 'icon-image': ['get', 'icon'], 'symbol-sort-key': ['get', 'order'],
    'text-field': ['step', ['zoom'], '', 11.8, ['get', 'label']], 'text-size': ['interpolate', ['linear'], ['zoom'], 11.8, 8, 14, 11],
  }, paint: { 'text-color': ['get', 'ink'], 'icon-opacity': ['get', 'opacity'], 'text-opacity': ['get', 'opacity'] } });
  add({ id: 'selected', type: 'circle', source: 'vehicles', filter: ['==', ['get', 'run'], -1], paint: {
    'circle-radius': 19, 'circle-color': 'transparent', 'circle-stroke-color': c.ink, 'circle-stroke-width': 3 } });
  ready = true;
  if (lastVehicles) setVehicles(lastVehicles);
  applyFocus();
}

function set(id, d) {
  data[id] = d;
  if (ready) map.getSource(id).setData(d);
}
const collection = (features) => ({ type: 'FeatureCollection', features });
const point = (lon, lat, properties) => ({ type: 'Feature', properties, geometry: { type: 'Point', coordinates: [lon, lat] } });

export const setNetwork = (d) => set('network', d);
export const setStops = (d) => set('stops', d);
export const setPins = (pins) => set('pins', collection(pins.map((p) => point(p.lon, p.lat, { kind: p.kind }))));
export const setRoute = (shapes, stops, color) => {
  set('route', collection(shapes.map((coordinates) => ({ type: 'Feature', properties: { color }, geometry: { type: 'LineString', coordinates } }))));
  set('routeStops', collection(stops.map((s) => point(s.lon, s.lat, { stop: s.stop }))));
};
export const setTrails = (trails) => set('trails', collection(trails.map((t) => ({ type: 'Feature', properties: { ghost: t.ghost }, geometry: { type: 'LineString', coordinates: t.path } }))));
export const setGhosts = (ghosts) => set('ghosts', collection(ghosts.map((g) => point(g.lon, g.lat, { label: g.label, bearing: 0 }))));

let lastVehicles;
/** Vehicles as the API describes them. `ts` ages fade out. */
export function setVehicles(vehicles, now = Date.now() / 1000) {
  lastVehicles = vehicles;
  const c = colors();
  set('vehicles', collection(vehicles.map((v) => {
    const state = v.stationary ? 'unknown' : delayClass(v.delay);
    const nose = v.bearing != null && !v.stationary;
    const old = !v.estimated && now - v.ts > 180 + feed.poll;
    return point(v.lon, v.lat, {
      run: v.run,
      line: v.line ?? '',
      label: v.line ? lineName(v.line) : '',
      bearing: v.bearing ?? 0,
      icon: `${v.estimated ? 'e' : 'v'}-${state}${nose ? '-nose' : ''}`,
      ink: v.estimated ? c.ink : '#ffffff',
      opacity: v.stationary ? 0.35 : old ? 0.5 : 1,
      order: v.stationary ? 0 : 1 + Math.max(0, v.delay ?? 0),
    });
  })));
}

/** Show only one line's vehicles and ring one vehicle. */
export function setFocus(next) {
  focus = { line: null, run: null, ...next };
  applyFocus();
}
function applyFocus() {
  if (!ready) return;
  map.setFilter('vehicles', focus.line ? ['==', ['get', 'line'], focus.line] : null);
  map.setFilter('selected', ['==', ['get', 'run'], focus.run ?? -1]);
  map.setPaintProperty('network', 'line-opacity', focus.line ? 0.12 : ['case', ['to-boolean', ['get', 'color']], 0.9, 0.45]);
}

/** Space covered by the search bar and panel. */
function padding(extra = 40) {
  const sheet = document.getElementById('sheet').getBoundingClientRect();
  return wide.matches
    ? { left: sheet.width + extra, right: extra, top: extra, bottom: extra }
    : { left: extra, right: extra, top: 100 + extra / 2, bottom: Math.min(sheet.height, innerHeight * 0.55) + extra / 2 };
}
export function fit(coordinates) {
  if (!map || !coordinates.length) return;
  const b = new maplibregl.LngLatBounds();
  coordinates.forEach((c) => b.extend(c));
  map.fitBounds(b, { padding: padding(), maxZoom: 15, duration: 600 });
}
export function flyTo(lon, lat, zoom = 15) {
  if (!map) return;
  const p = padding(0);
  map.easeTo({ center: [lon, lat], zoom: Math.max(map.getZoom(), zoom), offset: [(p.left - p.right) / 2, (p.top - p.bottom) / 2], duration: 600 });
}

function hit(p, slop) {
  const box = [[p.x - slop, p.y - slop], [p.x + slop, p.y + slop]];
  const found = map.queryRenderedFeatures(box, { layers: ['vehicles', 'routeStops', 'stops'] });
  const distance = (f) => {
    const q = map.project(f.geometry.coordinates);
    return Math.hypot(q.x - p.x, q.y - p.y);
  };
  const rank = { vehicles: 0, routeStops: 1, stops: 2 };
  return found.sort((a, b) => rank[a.layer.id] - rank[b.layer.id] || distance(a) - distance(b))[0];
}
function click(e) {
  if (!ready) return;
  const f = hit(e.point, matchMedia('(pointer: coarse)').matches ? 16 : 7);
  if (f?.layer.id === 'vehicles') handlers.vehicle(f.properties.run);
  else if (f) handlers.stop(f.properties.stop);
  else handlers.point(e.lngLat.lat, e.lngLat.lng);
}
