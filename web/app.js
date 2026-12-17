'use strict';
// camweb UI. Plain JS, no dependencies, no requests outside the camera.

const $ = (s, el = document) => el.querySelector(s);
const $$ = (s, el = document) => Array.from(el.querySelectorAll(s));

function h(tag, attrs, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'text') el.textContent = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children.flat()) {
    if (c === null || c === undefined || c === false) continue;
    el.append(c.nodeType ? c : document.createTextNode(String(c)));
  }
  return el;
}

async function api(path, opts = {}) {
  const init = { method: opts.method || 'GET', headers: {}, cache: 'no-store' };
  if (init.method !== 'GET') init.headers['X-Camweb'] = '1';
  if (opts.body !== undefined) {
    init.headers['Content-Type'] = 'application/json';
    init.body = JSON.stringify(opts.body);
  }
  const r = await fetch(path, init);
  let data = null;
  const text = await r.text();
  try { data = text ? JSON.parse(text) : null; } catch (e) { data = { error: text.trim() }; }
  if (!r.ok) throw new Error((data && data.error) || ('HTTP ' + r.status));
  return data;
}

let toastTimer;
function toast(msg, err = false) {
  const t = $('#toast');
  t.textContent = msg;
  t.className = 'toast' + (err ? ' err' : '');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.classList.add('hide'), err ? 6000 : 2800);
}

function fmtBytes(n) {
  if (!n && n !== 0) return '?';
  const u = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return n.toFixed(i >= 3 ? 1 : 0) + ' ' + u[i];
}
function fmtDur(s) {
  if (!s) return '';
  s = Math.round(s);
  return Math.floor(s / 60) + ':' + String(s % 60).padStart(2, '0');
}
function fmtFileTime(iso) {
  if (!iso) return '';
  const [d, t] = iso.split('T');
  return d.slice(5) + ' ' + t.slice(0, 5);
}
function confirmTwice(msg, msg2) {
  return window.confirm(msg) && window.confirm(msg2 || 'Are you sure? This cannot be undone.');
}

// ---------------------------------------------------------------- router --
const views = ['live', 'album', 'settings', 'device'];
let current = null;
const onEnter = {}, onLeave = {};

function route() {
  let v = location.hash.slice(1);
  if (!views.includes(v)) v = 'live';
  if (v === current) return;
  if (current && onLeave[current]) onLeave[current]();
  current = v;
  for (const name of views) $('#view-' + name).classList.toggle('hide', name !== v);
  $$('.tabs a').forEach(a => a.classList.toggle('on', a.dataset.view === v));
  if (onEnter[v]) onEnter[v]();
}
window.addEventListener('hashchange', route);

function segment(el, onChange) {
  el.addEventListener('click', e => {
    const b = e.target.closest('button');
    if (!b || !el.contains(b)) return;
    $$('button', el).forEach(x => x.classList.toggle('on', x === b));
    onChange(b.dataset);
  });
}

// ---------------------------------------------------------------- status --
let status = {};
async function refreshStatus() {
  try {
    status = await api('api/status');
    $('#st-offline').classList.add('hide');
  } catch (e) {
    $('#st-offline').classList.remove('hide');
    return;
  }
  const rec = $('#st-rec');
  rec.classList.toggle('rec', !!status.recording);
  $('.txt', rec).textContent = status.recordingKnown ? (status.recording ? 'REC' : 'Stopped') : '—';
  const sd = $('#st-sd');
  sd.textContent = status.sdMounted ? ('SD ' + fmtBytes(status.sdFree) + ' free') : 'No SD';
  sd.classList.toggle('warn', !status.sdMounted || (status.sdTotal && status.sdFree / status.sdTotal < 0.05));
  const rear = $('#st-rear');
  rear.classList.toggle('hide', !status.rearCamera);
  rear.textContent = status.rearCamera === 'CONNECT' ? 'Rear ✓' : 'Rear —';
  $('#live-rec').textContent = status.recording ? 'Stop recording' : 'Start recording';
  if (current === 'device') renderDeviceInfo();
}

// ------------------------------------------------------------------ live --
const player = new LivePlayer($('#live-video'),
  (msg, err) => {
    const m = $('#live-msg');
    m.textContent = msg;
    m.classList.toggle('hide', !msg);
    if (err && !player.running) setLiveButton(false);
  },
  stats => { $('#live-stats').textContent = stats; });
let liveCam = 'front';

function setLiveButton(on) {
  const b = $('#live-toggle');
  b.textContent = on ? 'Stop' : 'Start';
  b.classList.toggle('primary', !on);
}
function startLive() { player.start(liveCam); setLiveButton(true); $('#live-stats').textContent = ''; }
function stopLive() { player.stop(); setLiveButton(false); $('#live-msg').textContent = 'Live view stopped'; $('#live-msg').classList.remove('hide'); }

$('#live-toggle').addEventListener('click', () => (player.running ? stopLive() : startLive()));
segment($('#live-cam'), d => { liveCam = d.cam; if (player.running) startLive(); });
$('#live-photo').addEventListener('click', async () => {
  try { await api('api/action', { method: 'POST', body: { action: 'photo' } }); toast('Photo taken'); }
  catch (e) { toast(e.message, true); }
});
$('#live-rec').addEventListener('click', async () => {
  const action = status.recording ? 'record_stop' : 'record_start';
  try { await api('api/action', { method: 'POST', body: { action } }); setTimeout(refreshStatus, 800); }
  catch (e) { toast(e.message, true); }
});
onLeave.live = () => { if (player.running) stopLive(); };
document.addEventListener('visibilitychange', () => { if (document.hidden && player.running) stopLive(); });

// ----------------------------------------------------------------- album --
const CATS = [
  ['Normal', 'Loop'], ['Event', 'Emergency'], ['Parking', 'Parking'], ['Lapse', 'Time-lapse'], ['Photo', 'Photos'],
];
const album = { cat: 'Normal', cam: 'front', items: [], total: 0, selecting: false, sel: new Set() };
let thumbObserver;

function renderCats(summary) {
  const counts = {};
  for (const s of summary || []) counts[s.category + '/' + s.camera] = s.count;
  const el = $('#album-cats');
  el.replaceChildren(...CATS.map(([id, label]) => {
    const n = counts[id + '/' + album.cam];
    return h('button', { class: id === album.cat ? 'on' : '', 'data-cat': id },
      label, n !== undefined ? h('span', { class: 'n', text: n }) : null);
  }));
}
$('#album-cats').addEventListener('click', e => {
  const b = e.target.closest('button');
  if (!b) return;
  album.cat = b.dataset.cat;
  $$('#album-cats button').forEach(x => x.classList.toggle('on', x === b));
  loadAlbum(true);
});
segment($('#album-cam'), d => { album.cam = d.cam; loadAlbum(true); });
$('#album-refresh').addEventListener('click', () => loadAlbum(true));
$('#album-more').addEventListener('click', () => loadAlbum(false));
$('#album-select').addEventListener('click', () => setSelecting(!album.selecting));

function setSelecting(on) {
  album.selecting = on;
  album.sel.clear();
  $('#album-grid').classList.toggle('selecting', on);
  $$('#album-grid .tile').forEach(t => t.classList.remove('sel'));
  $('#album-select').textContent = on ? 'Cancel' : 'Select';
  $('#album-selbar').classList.toggle('hide', !on);
  updateSelCount();
}
function updateSelCount() { $('#album-selcount').textContent = album.sel.size + ' selected'; }

async function loadAlbum(reset) {
  if (reset) {
    album.items = [];
    album.total = 0;
    $('#album-grid').replaceChildren();
    if (album.selecting) setSelecting(false);
    api('api/files/summary').then(renderCats).catch(() => renderCats(null));
  }
  try {
    const q = new URLSearchParams({ category: album.cat, camera: album.cam, offset: album.items.length, limit: 48 });
    const res = await api('api/files?' + q);
    album.total = res.total;
    const start = album.items.length;
    album.items.push(...res.items);
    const grid = $('#album-grid');
    res.items.forEach((it, i) => grid.append(tile(it, start + i)));
  } catch (e) {
    toast(e.message, true);
  }
  $('#album-more').classList.toggle('hide', album.items.length >= album.total);
  $('#album-empty').classList.toggle('hide', album.items.length > 0);
}

function tile(it, idx) {
  const thumb = h('div', { class: 'thumb', text: it.kind === 'photo' ? '' : '▶' });
  thumb.dataset.idx = idx;
  const el = h('div', { class: 'tile', onclick: () => tileClick(el, idx) },
    thumb,
    h('div', { class: 'meta' },
      h('div', { class: 't', text: fmtFileTime(it.time) || it.name }),
      h('div', { class: 's', text: fmtBytes(it.size) })),
    it.duration ? h('span', { class: 'badge', text: fmtDur(it.duration) }) : null,
    h('span', { class: 'check' }));
  thumbObserver.observe(thumb);
  return el;
}

function loadThumb(thumb) {
  const it = album.items[+thumb.dataset.idx];
  if (!it || thumb.dataset.loaded) return;
  thumb.dataset.loaded = '1';
  if (it.kind === 'photo') {
    thumb.replaceChildren(h('img', { src: 'media/' + it.path, loading: 'lazy', alt: '' }));
  } else if (it.sub) {
    // Only use the camera's low-resolution preview stream for thumbnails.
    const v = h('video', { muted: true, playsinline: true, preload: 'metadata', src: 'media/' + it.sub + '#t=0.5' });
    v.muted = true;
    v.addEventListener('loadeddata', () => thumb.replaceChildren(v), { once: true });
  }
}

function tileClick(el, idx) {
  if (!album.selecting) return openViewer(idx);
  const p = album.items[idx].path;
  if (album.sel.has(p)) album.sel.delete(p); else album.sel.add(p);
  el.classList.toggle('sel', album.sel.has(p));
  updateSelCount();
}

function downloadPaths(paths) {
  paths.forEach((p, i) => setTimeout(() => {
    const a = h('a', { href: 'media/' + p + '?download=1', download: p.split('/').pop() });
    document.body.append(a);
    a.click();
    a.remove();
  }, i * 1200));
}

async function deletePaths(paths) {
  const res = await api('api/files/delete', { method: 'POST', body: { paths } });
  const failed = Object.entries(res.failed || {});
  if (failed.length) toast(`Deleted ${res.deleted}. ${failed.length} failed: ${failed[0][1]}`, true);
  else toast(`Deleted ${res.deleted} file${res.deleted === 1 ? '' : 's'}`);
  return res;
}

$('#album-seldl').addEventListener('click', () => {
  if (!album.sel.size) return;
  downloadPaths([...album.sel]);
  toast('Downloading ' + album.sel.size + ' file(s)…');
});
$('#album-seldel').addEventListener('click', async () => {
  if (!album.sel.size || !confirm(`Delete ${album.sel.size} file(s) from the SD card?`)) return;
  try { await deletePaths([...album.sel]); } catch (e) { toast(e.message, true); }
  loadAlbum(true);
});

// viewer
const viewer = { idx: -1, q: 'sub' };
function openViewer(idx) {
  viewer.idx = idx;
  $('#viewer').classList.remove('hide');
  showViewerItem();
}
function closeViewer() {
  const v = $('#v-video');
  v.pause();
  v.removeAttribute('src');
  v.load();
  $('#viewer').classList.add('hide');
}
function showViewerItem() {
  const it = album.items[viewer.idx];
  if (!it) return closeViewer();
  const v = $('#v-video'), img = $('#v-img'), msg = $('#v-msg');
  $('#v-title').textContent = it.name;
  $('#v-meta').textContent = [fmtFileTime(it.time), fmtBytes(it.size), fmtDur(it.duration)].filter(Boolean).join(' · ');
  $('#v-dl').href = 'media/' + it.path + '?download=1';
  $('#v-dl').setAttribute('download', it.name);
  msg.classList.add('hide');
  $('#v-quality').classList.toggle('hide', !(it.kind === 'video' && it.sub));
  $$('#v-quality button').forEach(b => b.classList.toggle('on', b.dataset.q === viewer.q));
  if (it.kind === 'photo') {
    v.pause(); v.classList.add('hide');
    img.src = 'media/' + it.path;
    img.classList.remove('hide');
  } else {
    img.classList.add('hide');
    v.classList.remove('hide');
    const src = (viewer.q === 'sub' && it.sub) ? it.sub : it.path;
    v.src = 'media/' + src;
    v.play().catch(() => {});
  }
  $('#v-prev').disabled = viewer.idx <= 0;
  $('#v-next').disabled = viewer.idx >= album.items.length - 1;
}
$('#v-video').addEventListener('error', () => {
  const msg = $('#v-msg');
  msg.textContent = 'This browser cannot play this file (4K H.265 needs Safari or hardware HEVC support). Use Preview or Download.';
  msg.classList.remove('hide');
});
$('#v-close').addEventListener('click', closeViewer);
$('#v-prev').addEventListener('click', () => { viewer.idx--; showViewerItem(); });
$('#v-next').addEventListener('click', () => { viewer.idx++; showViewerItem(); });
segment($('#v-quality'), d => { viewer.q = d.q; showViewerItem(); });
$('#v-del').addEventListener('click', async () => {
  const it = album.items[viewer.idx];
  if (!it || !confirm('Delete ' + it.name + '?')) return;
  try {
    const res = await deletePaths([it.path]);
    if (res.deleted) {
      closeViewer();
      loadAlbum(true);
    }
  } catch (e) { toast(e.message, true); }
});
document.addEventListener('keydown', e => {
  if ($('#viewer').classList.contains('hide')) return;
  if (e.key === 'Escape') closeViewer();
  if (e.key === 'ArrowLeft' && viewer.idx > 0) { viewer.idx--; showViewerItem(); }
  if (e.key === 'ArrowRight' && viewer.idx < album.items.length - 1) { viewer.idx++; showViewerItem(); }
});

onEnter.album = () => { if (!album.items.length) loadAlbum(true); };

// -------------------------------------------------------------- settings --
async function loadSettings() {
  const box = $('#settings-groups');
  let data;
  try { data = await api('api/settings'); } catch (e) { box.replaceChildren(h('p', { class: 'empty', text: e.message })); return; }
  const groups = new Map();
  for (const s of data.schema) {
    if (!groups.has(s.group)) groups.set(s.group, []);
    groups.get(s.group).push(s);
  }
  box.replaceChildren(...[...groups].map(([name, items]) =>
    h('div', { class: 'set-group' },
      h('h3', { text: name }),
      h('div', { class: 'card' }, items.map(s => settingRow(s, data.values[s.prop]))))));
}

function settingRow(s, value) {
  const sel = h('select', { 'aria-label': s.label });
  const known = s.options.some(o => o.value === value);
  if (!known) sel.append(h('option', { value: value === undefined ? '' : value, text: value === undefined ? '—' : 'Current: ' + value, disabled: true }));
  for (const o of s.options) sel.append(h('option', { value: o.value, text: o.label }));
  sel.value = value === undefined ? '' : value;
  let prev = sel.value;
  sel.addEventListener('change', async () => {
    const row = sel.closest('.set-row');
    row.classList.add('saving');
    sel.disabled = true;
    try {
      const r = await api('api/settings', { method: 'POST', body: { prop: s.prop, value: sel.value } });
      prev = sel.value;
      toast(r.warning || (s.label + ' saved'), !!r.warning);
    } catch (e) {
      sel.value = prev;
      toast(e.message, true);
    }
    row.classList.remove('saving');
    sel.disabled = false;
  });
  return h('div', { class: 'set-row' },
    h('div', { class: 'lbl' }, s.label, s.help ? h('small', { text: s.help }) : null),
    sel);
}

let rawType = '0', rawData = {};
async function loadRaw() {
  try { rawData = await api('api/nvconf?type=' + rawType); } catch (e) { toast(e.message, true); rawData = {}; }
  renderRaw();
}
function renderRaw() {
  const f = $('#raw-filter').value.trim().toLowerCase();
  const rows = Object.keys(rawData).sort().filter(k => !f || k.toLowerCase().includes(f) || String(rawData[k]).toLowerCase().includes(f));
  $('#raw-table').replaceChildren(...rows.slice(0, 400).map(k =>
    h('tr', {},
      h('td', { text: k }),
      h('td', { text: rawData[k] }),
      h('td', { class: 'act' }, h('button', { class: 'btn small', text: 'Edit', onclick: () => editRaw(k) })))));
}
async function editRaw(k) {
  const v = prompt(`New value for ${k}\n(saved to the settings store; may need a restart)`, rawData[k]);
  if (v === null) return;
  try {
    await api('api/nvconf', { method: 'POST', body: { type: +rawType, key: k, value: v } });
    toast(k + ' saved');
    loadRaw();
  } catch (e) { toast(e.message, true); }
}
$('#raw-card').addEventListener('toggle', e => { if (e.target.open) loadRaw(); });
$('#raw-filter').addEventListener('input', renderRaw);
segment($('#raw-type'), d => { rawType = d.type; loadRaw(); });

onEnter.settings = loadSettings;

// ---------------------------------------------------------------- device --
function renderDeviceInfo() {
  const now = new Date();
  const cam = status.cameraTime ? new Date(status.cameraTime) : null; // camera clock holds local time
  const drift = cam ? Math.round((cam - now) / 1000) : null;
  const rows = [
    ['Firmware', status.firmware || '?'],
    ['Recording', status.recordingKnown ? (status.recording ? 'Yes' : 'No') : 'Unknown'],
    ['Camera time', (status.cameraTime || '?').replace('T', ' ') + (drift !== null && Math.abs(drift) > 5 ? ` (${drift > 0 ? '+' : ''}${drift}s vs phone)` : '')],
    ['Rear camera', status.rearCamera === 'CONNECT' ? 'Connected' : (status.rearCamera ? 'Not connected' : '?')],
    ['ADAS calibrated', status.adasCalibrated === 'ON' ? 'Yes' : 'No'],
    ['Wi-Fi mode', status.wifiMode || '?'],
  ];
  $('#dev-info').replaceChildren(...rows.flatMap(([k, v]) => [h('dt', { text: k }), h('dd', { text: v })]));
  if (status.sdMounted && status.sdTotal) {
    const used = status.sdTotal - status.sdFree;
    $('#sd-bar').style.width = (100 * used / status.sdTotal).toFixed(1) + '%';
    $('#sd-text').textContent = `${fmtBytes(used)} used of ${fmtBytes(status.sdTotal)} · ${fmtBytes(status.sdFree)} free`;
  } else {
    $('#sd-text').textContent = 'No SD card';
  }
  $('#dev-mock').textContent = status.mock ? 'Running in simulation mode (no camera attached).' : '';
}

async function loadSDTable() {
  try {
    const s = await api('api/files/summary');
    const names = Object.fromEntries(CATS);
    $('#sd-table').replaceChildren(...s.filter(x => x.count).map(x =>
      h('tr', {}, h('td', { text: `${names[x.category] || x.category} · ${x.camera}` }), h('td', { text: `${x.count} files · ${fmtBytes(x.bytes)}` }))));
  } catch (e) { /* ignore */ }
}

$('#dev-synctime').addEventListener('click', async () => {
  const d = new Date();
  try {
    await api('api/time', { method: 'POST', body: { year: d.getFullYear(), month: d.getMonth() + 1, day: d.getDate(), hour: d.getHours(), minute: d.getMinutes(), second: d.getSeconds() } });
    toast('Camera time set to ' + d.toLocaleString());
    refreshStatus();
  } catch (e) { toast(e.message, true); }
});
$('#dev-format').addEventListener('click', async () => {
  if (!confirmTwice('Format the SD card? All recordings will be erased.', 'Really erase the SD card? Copy anything you want to keep first.')) return;
  try { await api('api/action', { method: 'POST', body: { action: 'format_sd' } }); toast('Format requested. Check the camera screen.'); }
  catch (e) { toast(e.message, true); }
});
async function reboot() {
  try { await api('api/action', { method: 'POST', body: { action: 'reboot' } }); toast('Restarting… reconnect to the camera Wi-Fi in about a minute.'); }
  catch (e) { toast(e.message, true); }
}
$('#dev-reboot').addEventListener('click', () => { if (confirm('Restart the camera?')) reboot(); });
$('#dev-reset').addEventListener('click', async () => {
  if (!confirmTwice('Reset all camera settings to factory defaults?')) return;
  try { await api('api/action', { method: 'POST', body: { action: 'factory_reset' } }); toast('Factory reset requested'); }
  catch (e) { toast(e.message, true); }
});

// GPS
let gpsPoints = [], gpsName = '';
async function loadGPSList() {
  const sel = $('#gps-files');
  try {
    const files = await api('api/gps');
    sel.replaceChildren(h('option', { value: '', text: files.length ? `Choose a log (${files.length})` : 'No GPS logs on the card' }),
      ...files.map(f => h('option', { value: f.name, text: `${f.name} · ${fmtBytes(f.size)} · ${new Date(f.modified * 1000).toLocaleString()}` })));
  } catch (e) { sel.replaceChildren(h('option', { text: e.message })); }
}
$('#gps-files').addEventListener('change', async e => {
  gpsName = e.target.value;
  $('#gps-gpx').disabled = true;
  $('#gps-raw').href = gpsName ? 'media/' + gpsName + '?download=1' : '#';
  if (!gpsName) return;
  try {
    gpsPoints = await api('api/gps/' + encodeURIComponent(gpsName));
    drawTrack(gpsPoints);
    $('#gps-gpx').disabled = !gpsPoints.length;
  } catch (err) { toast(err.message, true); }
});

function haversine(a, b) {
  const R = 6371e3, r = Math.PI / 180;
  const dLat = (b.lat - a.lat) * r, dLon = (b.lon - a.lon) * r;
  const x = Math.sin(dLat / 2) ** 2 + Math.cos(a.lat * r) * Math.cos(b.lat * r) * Math.sin(dLon / 2) ** 2;
  return 2 * R * Math.asin(Math.sqrt(x));
}

function drawTrack(pts) {
  const svg = $('#gps-svg');
  const NS = 'http://www.w3.org/2000/svg';
  svg.replaceChildren();
  if (!pts.length) { $('#gps-text').textContent = 'No GPS fixes in this log.'; return; }
  let minLat = Infinity, maxLat = -Infinity, minLon = Infinity, maxLon = -Infinity;
  for (const p of pts) { minLat = Math.min(minLat, p.lat); maxLat = Math.max(maxLat, p.lat); minLon = Math.min(minLon, p.lon); maxLon = Math.max(maxLon, p.lon); }
  const k = Math.cos(((minLat + maxLat) / 2) * Math.PI / 180);
  const w = Math.max((maxLon - minLon) * k, 1e-6), hgt = Math.max(maxLat - minLat, 1e-6);
  const s = Math.min(380 / w, 280 / hgt);
  const ox = (400 - w * s) / 2, oy = (300 - hgt * s) / 2;
  const xy = p => [(ox + (p.lon - minLon) * k * s).toFixed(1), (oy + (maxLat - p.lat) * s).toFixed(1)];
  const line = document.createElementNS(NS, 'polyline');
  line.setAttribute('points', pts.map(p => xy(p).join(',')).join(' '));
  line.setAttribute('fill', 'none');
  line.setAttribute('stroke', '#3b82f6');
  line.setAttribute('stroke-width', '3');
  line.setAttribute('stroke-linejoin', 'round');
  svg.append(line);
  for (const [p, c] of [[pts[0], '#22c55e'], [pts[pts.length - 1], '#ef4444']]) {
    const [x, y] = xy(p);
    const dot = document.createElementNS(NS, 'circle');
    dot.setAttribute('cx', x); dot.setAttribute('cy', y); dot.setAttribute('r', '6'); dot.setAttribute('fill', c);
    svg.append(dot);
  }
  let dist = 0;
  for (let i = 1; i < pts.length; i++) dist += haversine(pts[i - 1], pts[i]);
  const dur = pts[pts.length - 1].t - pts[0].t;
  $('#gps-text').textContent = `${pts.length} points · ${(dist / 1000).toFixed(2)} km${dur > 0 ? ' · ' + fmtDur(dur) : ''}. Green = start, red = end. No map tiles are loaded.`;
}

$('#gps-gpx').addEventListener('click', () => {
  const esc = s => String(s).replace(/[<>&"]/g, c => ({ '<': '&lt;', '>': '&gt;', '&': '&amp;', '"': '&quot;' }[c]));
  const pts = gpsPoints.map(p => `<trkpt lat="${p.lat}" lon="${p.lon}">${p.t > 1e9 ? `<time>${new Date(p.t * 1000).toISOString()}</time>` : ''}</trkpt>`).join('\n');
  const gpx = `<?xml version="1.0" encoding="UTF-8"?>\n<gpx version="1.1" creator="camweb" xmlns="http://www.topografix.com/GPX/1/1">\n<trk><name>${esc(gpsName)}</name><trkseg>\n${pts}\n</trkseg></trk>\n</gpx>\n`;
  const url = URL.createObjectURL(new Blob([gpx], { type: 'application/gpx+xml' }));
  const a = h('a', { href: url, download: gpsName.replace(/\.txt$/, '') + '.gpx' });
  document.body.append(a); a.click(); a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 5000);
});

// config.txt
const CFG_FIELDS = [
  ['sep', 'Camera hotspot'],
  ['wifi_mode', 'Wi-Fi mode', 'select', [['AP', 'Hotspot (AP)'], ['STA', 'Join my Wi-Fi (STA)'], ['OFF', 'Off']]],
  ['wifi_ap_ssid', 'Hotspot name', 'text'],
  ['wifi_ap_pass', 'Hotspot password (exactly 8 characters)', 'password'],
  ['wifi_ap_band', 'Hotspot band', 'select', [['', '—'], ['2.4G', '2.4 GHz'], ['5G', '5 GHz']]],
  ['sep', 'Join my Wi-Fi (STA mode)'],
  ['wifi_sta_ssid', 'Network name', 'text'],
  ['wifi_sta_pass', 'Network password', 'password'],
  ['wifi_sta_band', 'Band', 'select', [['', '—'], ['2.4G', '2.4 GHz'], ['5G', '5 GHz']]],
  ['wifi_sta_ip', 'Static IP (optional)', 'text'],
  ['wifi_sta_gateway', 'Gateway (optional)', 'text'],
  ['sep', 'Time & services'],
  ['gps_time_sync', 'Set clock from GPS', 'select', [['', '—'], ['1', 'Yes'], ['0', 'No']]],
  ['wifi_sta_time_sync', 'Set clock from network (STA)', 'select', [['', '—'], ['1', 'Yes'], ['0', 'No']]],
  ['timezone', 'Time zone offset (hours)', 'number'],
  ['telnet', 'Telnet', 'select', [['', '—'], ['1', 'On'], ['0', 'Off']]],
  ['ftpd', 'FTP server', 'select', [['', '—'], ['1', 'On'], ['0', 'Off']]],
  ['camweb_password', 'Password for this web app (optional)', 'password'],
];
let cfg = null;
async function loadConfig() {
  try { cfg = await api('api/config'); } catch (e) { toast(e.message, true); return; }
  const form = $('#cfg-form');
  form.replaceChildren(...CFG_FIELDS.map(([key, label, type, options]) => {
    if (key === 'sep') return h('div', { class: 'sep', text: label });
    const val = cfg.values[key] || '';
    let input;
    if (type === 'select') {
      input = h('select', { name: key }, options.map(([v, l]) => h('option', { value: v, text: l })));
      if (val && !options.some(o => o[0] === val)) input.append(h('option', { value: val, text: val }));
      input.value = val;
    } else {
      input = h('input', { name: key, type, value: val, autocomplete: 'off', spellcheck: 'false' });
    }
    return h('label', {}, label, input);
  }));
  $('#cfg-raw').value = cfg.raw;
  if (!cfg.exists) toast('No config.txt on the SD card yet. Saving creates one.');
}
$('#cfg-save').addEventListener('click', async e => {
  e.preventDefault();
  try {
    let body;
    if (!$('#cfg-raw').classList.contains('hide')) {
      body = { raw: $('#cfg-raw').value };
    } else {
      const values = {};
      for (const el of $$('#cfg-form [name]')) {
        const old = (cfg.values[el.name] || '');
        if (el.value !== old) values[el.name] = el.value.trim();
      }
      if (!Object.keys(values).length) return toast('Nothing changed');
      if (values.wifi_ap_pass && values.wifi_ap_pass.length !== 8) return toast('Hotspot password must be exactly 8 characters', true);
      body = { values };
    }
    await api('api/config', { method: 'PUT', body });
    toast('Saved. Restart the camera to apply.');
    loadConfig();
  } catch (err) { toast(err.message, true); }
});
$('#cfg-rawtoggle').addEventListener('click', e => {
  e.preventDefault();
  const raw = $('#cfg-raw');
  const showRaw = raw.classList.contains('hide');
  raw.classList.toggle('hide', !showRaw);
  $('#cfg-form').classList.toggle('hide', showRaw);
  e.target.textContent = showRaw ? 'Edit as form' : 'Edit as text';
  if (!showRaw) loadConfig();
});

// firmware
$('#fw-file').addEventListener('change', async e => {
  const f = e.target.files[0];
  $('#fw-upload').disabled = true;
  $('#fw-text').textContent = '';
  if (!f) return;
  const head = new TextDecoder().decode(await f.slice(0, 64).arrayBuffer());
  if (!head.startsWith('#PackTime ')) {
    $('#fw-text').textContent = 'This is not an A800S firmware image (FW_DR2800.bin). If you have a .zip, extract it first.';
    return;
  }
  $('#fw-text').textContent = `${f.name} · ${fmtBytes(f.size)} · ${head.split('\n')[0]}`;
  $('#fw-upload').disabled = false;
});
$('#fw-upload').addEventListener('click', () => {
  const f = $('#fw-file').files[0];
  if (!f || !confirm('Copy this firmware to the SD card? Recording pauses during the upload.')) return;
  const xhr = new XMLHttpRequest();
  const q = new URLSearchParams({ force: $('#fw-force').checked ? '1' : '0' });
  xhr.open('PUT', 'api/firmware?' + q);
  xhr.setRequestHeader('X-Camweb', '1');
  xhr.setRequestHeader('Content-Type', 'application/octet-stream');
  $('#fw-progress').classList.remove('hide');
  $('#fw-upload').disabled = true;
  xhr.upload.onprogress = ev => {
    if (ev.lengthComputable) {
      $('#fw-bar').style.width = (100 * ev.loaded / ev.total).toFixed(0) + '%';
      $('#fw-text').textContent = `Uploading… ${fmtBytes(ev.loaded)} / ${fmtBytes(ev.total)}`;
    }
  };
  xhr.onload = () => {
    let r = {};
    try { r = JSON.parse(xhr.responseText); } catch (e) { /* ignore */ }
    if (xhr.status === 200) {
      $('#fw-text').textContent = 'Firmware copied to the SD card (' + (r.header || '') + '). Restart to install. Keep the camera powered during the update.';
      $('#fw-reboot').classList.remove('hide');
    } else {
      $('#fw-text').textContent = 'Upload failed: ' + (r.error || xhr.status);
      $('#fw-upload').disabled = false;
    }
  };
  xhr.onerror = () => { $('#fw-text').textContent = 'Upload failed: connection lost.'; $('#fw-upload').disabled = false; };
  xhr.send(f);
});
$('#fw-reboot').addEventListener('click', () => { if (confirm('Restart now to install the firmware?')) reboot(); });

onEnter.device = () => { renderDeviceInfo(); loadSDTable(); loadGPSList(); loadConfig(); };

// ------------------------------------------------------------------ boot --
thumbObserver = new IntersectionObserver(entries => {
  for (const e of entries) if (e.isIntersecting) { loadThumb(e.target); thumbObserver.unobserve(e.target); }
}, { rootMargin: '200px' });
refreshStatus();
setInterval(refreshStatus, 5000);
route();
