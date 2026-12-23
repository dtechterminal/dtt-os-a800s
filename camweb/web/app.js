'use strict';
// camweb UI on the v1 API (docs/API.md). Plain JS, no dependencies, no requests outside the camera.
// Sign-in: a code shown on the camera display gives this browser a cookie session (§4.6).
// Status: one events WebSocket with resume (§5), no polling.

const $ = (s, el = document) => el.querySelector(s);
const $$ = (s, el = document) => Array.from(el.querySelectorAll(s));
const API = 'api/v1/';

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

class ApiError extends Error {
  constructor(status, code, message, details) {
    super(message || code || ('HTTP ' + status));
    this.status = status;
    this.code = code || '';
    this.details = details || null;
  }
}

const AUTH_CODES = ['auth_required', 'session_expired', 'unknown_key'];

// JSON request to /api/v1. Non-GET requests carry X-Camweb (CSRF, §2.5).
async function api(path, opts = {}) {
  const init = { method: opts.method || 'GET', headers: {}, cache: 'no-store', credentials: 'same-origin' };
  if (init.method !== 'GET') init.headers['X-Camweb'] = '1';
  if (opts.raw !== undefined) {
    init.headers['Content-Type'] = 'application/octet-stream';
    init.body = opts.raw;
  } else if (opts.body !== undefined) {
    init.headers['Content-Type'] = 'application/json';
    init.body = JSON.stringify(opts.body);
  }
  let r;
  try { r = await fetch(API + path, init); } catch (e) { throw new ApiError(0, 'offline', 'Cannot reach the camera.'); }
  const text = await r.text();
  let data = null;
  try { data = text ? JSON.parse(text) : null; } catch (e) { data = null; }
  if (!r.ok) {
    const err = (data && data.error) || {};
    const e = new ApiError(r.status, err.code, err.message || text.trim(), err.details);
    if (r.status === 401 && AUTH_CODES.includes(e.code) && !opts.noAuthRedirect) authLost(e.code);
    throw e;
  }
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
  return d.slice(5) + ' ' + (t || '').slice(0, 5);
}
function fmtWhen(iso) {
  if (!iso) return '—';
  const d = new Date(iso);
  return isNaN(d) ? iso : d.toLocaleString();
}
function confirmTwice(msg, msg2) {
  return window.confirm(msg) && window.confirm(msg2 || 'Are you sure? This cannot be undone.');
}

// -------------------------------------------------------------- features --
let features = [];
const has = f => features.includes(f);

// ---------------------------------------------------------------- router --
const views = ['live', 'album', 'settings', 'device'];
let current = null;
let signedIn = false;
const onEnter = {}, onLeave = {};

function route() {
  if (!signedIn) return;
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

// --------------------------------------------------------------- sign-in --
function showSignin(msg) {
  signedIn = false;
  clockChecked = false;
  events.stop();
  if (player.running) player.stop();
  if (current && onLeave[current]) onLeave[current]();
  current = null;
  for (const name of views) $('#view-' + name).classList.add('hide');
  $('#view-signin').classList.remove('hide');
  $('.tabs').classList.add('hide');
  $('#status').classList.add('hide');
  $('#signin-msg').textContent = msg || '';
  $('#signin-code').value = '';
  $('#signin-code').focus();
}

function authLost(code) {
  if (!signedIn) return;
  showSignin(code === 'session_expired' ? 'Your session expired. Sign in again.' : 'This browser is signed out.');
}

function signedInNow() {
  signedIn = true;
  $('#view-signin').classList.add('hide');
  $('.tabs').classList.remove('hide');
  $('#status').classList.remove('hide');
  applyFeatures();
  events.start();
  route();
}

async function signIn() {
  const code = $('#signin-code').value.trim();
  const name = $('#signin-name').value.trim() || defaultName();
  if (!/^[0-9]{6}$/.test(code)) { $('#signin-msg').textContent = 'Enter the 6 digits shown on the camera.'; return; }
  $('#signin-go').disabled = true;
  try {
    await api('web/login', { method: 'POST', body: { code, name }, noAuthRedirect: true });
    try { localStorage.setItem('camweb-name', name); } catch (e) { /* ignore */ }
    signedInNow();
  } catch (e) {
    const why = {
      bad_signature: 'Wrong code. Check the camera display.',
      too_many_attempts: 'Too many wrong codes. Start sign-in again on the camera.',
      pairing_closed: 'Sign-in is not open. On the camera, open Sign in a browser.',
      rate_limited: 'Wait a second and try again.',
      not_on_hotspot: 'Connect to the camera\'s Wi-Fi to sign in.',
      busy: 'Too many browsers are signed in. Remove one on a signed-in device first.',
    }[e.code];
    $('#signin-msg').textContent = why || e.message;
  }
  $('#signin-go').disabled = false;
}

function defaultName() {
  try { const n = localStorage.getItem('camweb-name'); if (n) return n; } catch (e) { /* ignore */ }
  const ua = navigator.userAgent;
  const os = /iPhone|iPad/.test(ua) ? 'iOS' : /Android/.test(ua) ? 'Android' : /Mac/.test(ua) ? 'Mac' : /Windows/.test(ua) ? 'Windows' : /Linux/.test(ua) ? 'Linux' : '';
  return ('Browser ' + os).trim();
}

$('#signin-go').addEventListener('click', signIn);
$('#signin-form').addEventListener('submit', e => { e.preventDefault(); signIn(); });
$('#signin-code').addEventListener('keydown', e => { if (e.key === 'Enter') { e.preventDefault(); signIn(); } });

// ---------------------------------------------------------------- events --
// One WebSocket with resume, liveness and backoff (§5.1).
let status = {};
let camOffset = null;
const events = {
  ws: null, stream: null, seq: null, last: 0, backoff: 0, timer: null, live: null, wanted: false,

  start() {
    this.wanted = true;
    if (!this.live) this.live = setInterval(() => this.check(), 5000);
    this.connect();
  },
  stop() {
    this.wanted = false;
    clearTimeout(this.timer);
    clearInterval(this.live);
    this.live = null;
    if (this.ws) { const ws = this.ws; this.ws = null; ws.close(1000); }
  },
  connect() {
    clearTimeout(this.timer);
    if (!this.wanted || this.ws || document.hidden) return;
    let url = (location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/' + API + 'events';
    if (this.stream && this.seq !== null) url += '?stream=' + this.stream + '&since=' + this.seq;
    let ws;
    try { ws = new WebSocket(url, 'dtt-events.v1'); } catch (e) { this.retry(); return; }
    this.ws = ws;
    this.last = Date.now();
    ws.onmessage = ev => {
      if (this.ws !== ws) return;
      this.last = Date.now();
      this.backoff = 0;
      let m;
      try { m = JSON.parse(ev.data); } catch (e) { return; }
      this.message(m);
    };
    ws.onclose = ev => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.closed(ev.code);
    };
  },
  message(m) {
    if (m.stream) {
      if (this.stream && m.stream !== this.stream) status = {};
      this.stream = m.stream;
    }
    if (typeof m.seq === 'number') this.seq = m.seq;
    // Every message carries the camera's clock: keep its offset from this device's.
    const t = Date.parse(m.time);
    if (!isNaN(t)) camOffset = t - Date.now();
    switch (m.type) {
      case 'snapshot':
        status = m.data || {};
        $('#st-offline').classList.add('hide');
        renderStatus();
        setClock();
        if (m.lost) onEventsLost();
        break;
      case 'resumed':
        $('#st-offline').classList.add('hide');
        break;
      case 'state':
        Object.assign(status, m.data || {});
        renderStatus();
        break;
      case 'event':
        onEvent(m.data || {});
        break;
    }
  },
  closed(code) {
    if (code === 4002) { authLost('unknown_key'); return; }
    if (code === 4001) {
      // Another tab of this browser took over the session's socket.
      this.wanted = false;
      const off = $('#st-offline');
      off.textContent = 'Open in another tab';
      off.classList.remove('hide');
      return;
    }
    $('#st-offline').textContent = 'Offline';
    $('#st-offline').classList.remove('hide');
    this.retry();
  },
  retry() {
    if (!this.wanted) return;
    const delays = [1, 2, 4, 8, 15];
    const d = delays[Math.min(this.backoff++, delays.length - 1)];
    this.timer = setTimeout(async () => {
      // A refused upgrade gives no reason; ask the API whether the session still holds.
      try { await api('hello', { noAuthRedirect: true }); await api('clients'); } catch (e) { if (!signedIn) return; }
      this.connect();
    }, d * 1000);
  },
  check() {
    if (this.ws && Date.now() - this.last > 40000) {
      const ws = this.ws;
      this.ws = null;
      ws.close();
      this.closed(1006);
    }
  },
};

document.addEventListener('visibilitychange', () => {
  if (!signedIn) return;
  if (document.hidden) {
    if (events.ws) { const ws = events.ws; events.ws = null; ws.close(1000); }
    clearTimeout(events.timer);
  } else if (events.wanted) {
    events.backoff = 0;
    events.connect();
  }
});

// The camera's clock and zone, as the app does it (§10.3): without a phone the stock recorder has
// no other source, and clips are named by it. Once for each sign-in or page load.
let clockChecked = false;
async function setClock() {
  const d = status.device || {};
  if (clockChecked || !has('time') || camOffset === null) return;
  clockChecked = true;
  const now = new Date(), zone = -now.getTimezoneOffset() * 60;
  const off = d.time_valid === false || (d.time_source !== 'gps' && Math.abs(camOffset) > 5000);
  if (!off && (d.utc_offset_s === undefined || d.utc_offset_s === zone)) return;
  try {
    await api('time', { method: 'PUT', body: { utc: now.toISOString().replace(/\.\d{3}Z$/, 'Z'), utc_offset_s: zone, source: 'phone' } });
    camOffset = 0;
    toast('The camera\'s clock is set to this device\'s time');
  } catch (e) { toast('The camera\'s clock is not set: ' + e.message, true); }
}

function onEventsLost() {
  if (current === 'album') loadAlbum(true);
}

function onEvent(e) {
  switch (e.kind) {
    case 'gsensor':
      // recorderd names the clips it saved; none: the space for event clips is full (§10.1).
      if (e.clip_ids && !e.clip_ids.length) { toast('Impact not saved: no space left for event clips', true); break; }
      toast(e.parking ? 'Parking event recorded' : 'Event recorded (' + e.g_peak + ' g)'); break;
    case 'moment_marked': toast('Moment saved'); break;
    case 'storage': toast('Storage: ' + String(e.reason || '').replace(/_/g, ' '), e.level === 'critical'); break;
    case 'heat': toast('Camera temperature step ' + e.step, e.step >= 2); break;
    case 'recording_error': toast('Recording error: ' + (e.message || ''), true); break;
    case 'update': renderUpdateState(e); break;
    case 'client': if (current === 'device') loadClients(); break;
  }
  if ((e.kind === 'clip_saved' || e.kind === 'moment_marked' || e.kind === 'not_event' || e.kind === 'gsensor') && current === 'album') {
    album.stale = true;
    $('#album-refresh').classList.add('primary');
  }
}

// ---------------------------------------------------------------- status --
function renderStatus() {
  const r = status.recording || {};
  const rec = $('#st-rec');
  const recording = r.state === 'recording';
  rec.classList.toggle('rec', recording);
  $('.txt', rec).textContent = { recording: 'REC', stopped: 'Stopped', starting: 'Starting', error: 'Error' }[r.state] || '—';
  const sdv = status.sd || {};
  const sd = $('#st-sd');
  sd.textContent = sdv.state === 'missing' ? 'No SD' : (sdv.free_bytes !== undefined ? 'SD ' + fmtBytes(sdv.free_bytes) + ' free' : 'SD …');
  sd.classList.toggle('warn', !!sdv.state && sdv.state !== 'ok');
  const rearState = status.cameras && status.cameras.rear && status.cameras.rear.state;
  const rear = $('#st-rear');
  rear.classList.toggle('hide', !rearState);
  rear.textContent = rearState === 'ok' ? 'Rear ✓' : 'Rear —';
  $('#live-rec').textContent = recording ? 'Stop recording' : 'Start recording';
  if (current === 'device') renderDeviceInfo();
}

function applyFeatures() {
  $('#live-mark').classList.toggle('hide', !has('moments'));
  $('#net-card').classList.toggle('hide', !has('network'));
  $('#upd-card').classList.toggle('hide', !has('update'));
}

// ------------------------------------------------------------------ live --
const player = new LivePlayer($('#live-video'),
  (msg, err) => {
    const m = $('#live-msg');
    m.textContent = msg;
    m.classList.toggle('hide', !msg);
    if (err && !player.running) setLiveButton(false);
  },
  stats => { $('#live-stats').textContent = stats; },
  code => authLost(code));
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

async function action(name, body) {
  return api('actions/' + name, { method: 'POST', body: body || {} });
}
$('#live-photo').addEventListener('click', async () => {
  try { await action('photo'); toast('Photo taken'); } catch (e) { toast(e.message, true); }
});
$('#live-rec').addEventListener('click', async () => {
  const recording = (status.recording || {}).state === 'recording';
  try { await action(recording ? 'record_stop' : 'record_start'); } catch (e) { toast(e.message, true); }
});
$('#live-mark').addEventListener('click', async () => {
  try { await api('moments', { method: 'POST', body: {} }); toast('Marking this moment…'); }
  catch (e) { toast(e.code === 'event_space_full' ? 'Not kept: no space left for event clips' : e.message, true); }
});
onLeave.live = () => { if (player.running) stopLive(); };
document.addEventListener('visibilitychange', () => { if (document.hidden && player.running) stopLive(); });

// ----------------------------------------------------------------- album --
const CATS = [
  ['Normal', 'Normal'], ['Event', 'Events'], ['Parking', 'Parking'], ['Lapse', 'Time-lapse'], ['Photo', 'Photos'],
];
const album = { cat: 'Normal', cam: 'front', items: [], cursor: null, selecting: false, sel: new Set(), stale: false };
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

// One tile per clip, showing the chosen camera's file.
function flatten(clip) {
  const f = clip.files.find(x => x.camera === album.cam) || clip.files[0];
  if (!f) return null;
  return {
    id: clip.id, type: clip.type, protected: clip.protected, hashed: clip.hashed, reason: clip.reason,
    name: f.name, path: f.path, size: f.size_bytes, kind: f.kind, sub: f.low_res_path, thumb: f.thumb,
    growing: f.growing, time: clip.local_time, duration: clip.duration_s,
  };
}

async function loadAlbum(reset) {
  if (reset) {
    album.items = [];
    album.cursor = null;
    album.stale = false;
    $('#album-refresh').classList.remove('primary');
    $('#album-grid').replaceChildren();
    if (album.selecting) setSelecting(false);
    api('files/summary').then(renderCats).catch(() => renderCats(null));
  }
  try {
    const q = new URLSearchParams({ category: album.cat, camera: album.cam, limit: 48 });
    if (album.cursor) q.set('cursor', album.cursor);
    const res = await api('files?' + q);
    album.cursor = res.next_cursor || null;
    const start = album.items.length;
    const items = res.items.map(flatten).filter(Boolean);
    album.items.push(...items);
    const grid = $('#album-grid');
    items.forEach((it, i) => grid.append(tile(it, start + i)));
  } catch (e) {
    toast(e.message, true);
  }
  $('#album-more').classList.toggle('hide', !album.cursor);
  $('#album-empty').classList.toggle('hide', album.items.length > 0);
}

function tile(it, idx) {
  const thumb = h('div', { class: 'thumb', text: it.kind === 'photo' ? '' : '▶' });
  thumb.dataset.idx = idx;
  const el = h('div', { class: 'tile', onclick: () => tileClick(el, idx) },
    thumb,
    h('div', { class: 'meta' },
      h('div', { class: 't', text: fmtFileTime(it.time) || it.name }),
      h('div', { class: 's', text: fmtBytes(it.size) + (it.protected ? ' · protected' : '') })),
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
    thumb.replaceChildren(h('img', { src: API + 'media/' + it.path, loading: 'lazy', alt: '' }));
  } else if (it.thumb) {
    thumb.replaceChildren(h('img', { src: API + 'thumb/' + it.path, loading: 'lazy', alt: '' }));
  } else if (it.sub) {
    // Only use the camera's low-resolution preview stream for thumbnails.
    const v = h('video', { muted: true, playsinline: true, preload: 'metadata', src: API + 'media/' + it.sub + '#t=0.5' });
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
    const a = h('a', { href: API + 'media/' + p + '?download=1', download: p.split('/').pop() });
    document.body.append(a);
    a.click();
    a.remove();
  }, i * 1200));
}

// Deletes files; protected clips (Event, marked, hashed) need a second confirmation.
async function deletePaths(paths) {
  let res = await api('files/delete', { method: 'POST', body: { paths } });
  let deleted = (res.deleted || []).length;
  let failed = Object.entries(res.failed || {});
  const prot = failed.filter(([, f]) => f.code === 'protected').map(([p]) => p);
  if (prot.length && confirm(`${prot.length} protected file${prot.length === 1 ? ' is' : 's are'} an event recording. Delete anyway?`)) {
    const again = await api('files/delete', { method: 'POST', body: { paths: prot, include_protected: true } });
    deleted += (again.deleted || []).length;
    failed = failed.filter(([p]) => !prot.includes(p)).concat(Object.entries(again.failed || {}));
  }
  if (failed.length) toast(`Deleted ${deleted}. ${failed.length} failed: ${failed[0][1].message || failed[0][1].code}`, true);
  else toast(`Deleted ${deleted} file${deleted === 1 ? '' : 's'}`);
  return deleted;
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
  $('#v-meta').textContent = [fmtFileTime(it.time), fmtBytes(it.size), fmtDur(it.duration), it.reason].filter(Boolean).join(' · ');
  $('#v-dl').href = API + 'media/' + it.path + '?download=1';
  $('#v-dl').setAttribute('download', it.name);
  $('#v-notev').classList.toggle('hide', !(has('not_event') && (it.type === 'EV' || it.type === 'MK')));
  msg.classList.add('hide');
  $('#v-quality').classList.toggle('hide', !(it.kind === 'video' && it.sub));
  $$('#v-quality button').forEach(b => b.classList.toggle('on', b.dataset.q === viewer.q));
  if (it.kind === 'photo') {
    v.pause(); v.classList.add('hide');
    img.src = API + 'media/' + it.path;
    img.classList.remove('hide');
  } else {
    img.classList.add('hide');
    v.classList.remove('hide');
    const src = (viewer.q === 'sub' && it.sub) ? it.sub : it.path;
    v.src = API + 'media/' + src;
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
    if (await deletePaths([it.path])) {
      closeViewer();
      loadAlbum(true);
    }
  } catch (e) { toast(e.message, true); }
});
$('#v-notev').addEventListener('click', async () => {
  const it = album.items[viewer.idx];
  if (!it || !confirm('Not an event? The clip becomes a normal one and can be overwritten.')) return;
  try {
    const r = await api('files/not-event', { method: 'POST', body: { ids: [it.id] } });
    const f = Object.values(r.failed || {})[0];
    if (f) { toast(f.message || f.code, true); return; }
    toast('It is a normal clip again');
    closeViewer();
    loadAlbum(true);
  } catch (e) { toast(e.message, true); }
});
document.addEventListener('keydown', e => {
  if ($('#viewer').classList.contains('hide')) return;
  if (e.key === 'Escape') closeViewer();
  if (e.key === 'ArrowLeft' && viewer.idx > 0) { viewer.idx--; showViewerItem(); }
  if (e.key === 'ArrowRight' && viewer.idx < album.items.length - 1) { viewer.idx++; showViewerItem(); }
});

onEnter.album = () => { if (!album.items.length || album.stale) loadAlbum(true); };

// -------------------------------------------------------------- settings --
async function loadSettings() {
  const box = $('#settings-groups');
  let data;
  try { data = await api('settings'); } catch (e) { box.replaceChildren(h('p', { class: 'empty', text: e.message })); return; }
  const groups = new Map();
  for (const s of data.schema) {
    if (!groups.has(s.group)) groups.set(s.group, []);
    groups.get(s.group).push(s);
  }
  box.replaceChildren(...[...groups].map(([name, items]) =>
    h('div', { class: 'set-group' },
      h('h3', { text: name }),
      h('div', { class: 'card' }, items.map(s => settingRow(s, data.values[s.id]))))));
}

function settingRow(s, value) {
  // The DOM only knows strings; the camera takes a value back as it gave it: true, 60, "mid".
  // So a list goes by the option's index, and a number is converted.
  const options = s.type === 'bool' ? [{ value: true, label: 'On' }, { value: false, label: 'Off' }] : (s.options || []);
  let sel, read;
  if (s.type === 'int') {
    sel = h('input', { type: 'number', min: s.min, max: s.max, step: 1, required: true, 'aria-label': s.label });
    sel.value = value === undefined ? '' : value;
    read = () => Number(sel.value);
  } else {
    sel = h('select', { 'aria-label': s.label });
    const at = options.findIndex(o => o.value === value);
    if (at < 0) sel.append(h('option', { value: '', text: value === undefined ? '—' : 'Current: ' + value, disabled: true }));
    options.forEach((o, i) => sel.append(h('option', { value: String(i), text: o.label })));
    sel.value = at < 0 ? '' : String(at);
    read = () => options[sel.value].value;
  }
  let prev = sel.value;
  sel.addEventListener('change', async () => {
    if (!sel.checkValidity()) {
      sel.value = prev;
      toast(`${s.label}: ${s.min} to ${s.max}`, true);
      return;
    }
    const row = sel.closest('.set-row');
    row.classList.add('saving');
    sel.disabled = true;
    try {
      const r = await api('settings', { method: 'PATCH', body: { values: { [s.id]: read() } } });
      prev = sel.value;
      const when = r && r.applied && r.applied[s.id];
      toast(s.label + (when === 'restart' ? ' saved. It applies after a restart.' : ' saved'));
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

onEnter.settings = loadSettings;

// ---------------------------------------------------------------- device --
function renderDeviceInfo() {
  const d = status.device || {};
  const r = status.recording || {};
  const rear = status.cameras && status.cameras.rear;
  const th = status.thermal || {};
  const wifi = status.wifi || {};
  const camTime = camOffset !== null ? new Date(Date.now() + camOffset) : (d.time ? new Date(d.time) : null);
  const drift = camOffset !== null ? Math.round(camOffset / 1000) : null;
  const rows = [
    ['Software', d.os_version || '?'],
    ['Camera ID', d.camera_id || '?'],
    ['Recording', { recording: 'Yes', stopped: 'No' }[r.state] || 'Unknown'],
    ['Camera time', (camTime ? camTime.toLocaleString() : '?') +
      (d.time_valid === false ? ' (not set)' : '') +
      (drift !== null && Math.abs(drift) > 5 ? ` (${drift > 0 ? '+' : ''}${drift}s vs this device)` : '')],
    ['Time source', d.time_source || '?'],
    ['Rear camera', rear ? (rear.state === 'ok' ? 'Connected' : 'Not connected') : '?'],
    ['Wi-Fi', wifi.mode || '?'],
    ['Temperature', th.soc_c !== undefined ? Math.round(th.soc_c) + ' °C' + (th.step ? ' (step ' + th.step + ')' : '') : '?'],
  ];
  $('#dev-info').replaceChildren(...rows.flatMap(([k, v]) => [h('dt', { text: k }), h('dd', { text: v })]));
  const sd = status.sd || {};
  if (sd.state && sd.state !== 'missing' && sd.total_bytes) {
    const used = sd.total_bytes - sd.free_bytes;
    $('#sd-bar').style.width = (100 * used / sd.total_bytes).toFixed(1) + '%';
    $('#sd-text').textContent = `${fmtBytes(used)} used of ${fmtBytes(sd.total_bytes)} · ${fmtBytes(sd.free_bytes)} free` +
      (sd.protected_bytes ? ` · ${fmtBytes(sd.protected_bytes)} protected` : '') + (sd.state !== 'ok' ? ` · ${sd.state}` : '');
  } else {
    $('#sd-text').textContent = 'No SD card';
  }
}

async function loadSDTable() {
  try {
    const s = await api('files/summary');
    const names = Object.fromEntries(CATS);
    $('#sd-table').replaceChildren(...s.filter(x => x.count).map(x =>
      h('tr', {}, h('td', { text: `${names[x.category] || x.category} · ${x.camera}` }), h('td', { text: `${x.count} files · ${fmtBytes(x.bytes + (x.low_bytes || 0))}` }))));
  } catch (e) { /* ignore */ }
}

$('#dev-synctime').addEventListener('click', async () => {
  const d = new Date();
  try {
    await api('time', { method: 'PUT', body: { utc: d.toISOString().replace(/\.\d{3}Z$/, 'Z'), utc_offset_s: -d.getTimezoneOffset() * 60, source: 'phone' } });
    camOffset = 0;
    renderDeviceInfo();
    toast('Camera time set to ' + d.toLocaleString());
  } catch (e) { toast(e.message, true); }
});
$('#dev-format').addEventListener('click', async () => {
  if (!confirmTwice('Format the SD card? All recordings will be erased.', 'Really erase the SD card? Copy anything you want to keep first.')) return;
  try { await action('format_sd', { confirm: 'format_sd' }); toast('Format requested. Check the camera screen.'); }
  catch (e) { toast(e.message, true); }
});
$('#dev-reboot').addEventListener('click', async () => {
  if (!confirm('Restart the camera?')) return;
  try { await action('reboot'); toast('Restarting… reconnect to the camera Wi-Fi in about a minute.'); }
  catch (e) { toast(e.message, true); }
});
$('#dev-reset').addEventListener('click', async () => {
  if (!confirmTwice('Reset the camera to factory defaults? The Wi-Fi password changes, so every phone and browser must pair or sign in again.')) return;
  try {
    const r = await action('factory_reset', { confirm: 'factory_reset' });
    window.alert(r.rotated
      ? 'The camera was reset and its Wi-Fi password changed. Pair again on the camera: Phone, then Pair.'
      : 'The camera was reset, but its Wi-Fi password did not change. To change it, choose Forget all on the camera: Phone, More, Phones, All.');
  }
  catch (e) { toast(e.message, true); }
});

// GPS
let gpsPoints = [], gpsName = '';
async function loadGPSList() {
  const sel = $('#gps-files');
  try {
    const files = await api('gps');
    sel.replaceChildren(h('option', { value: '', text: files.length ? `Choose a log (${files.length})` : 'No GPS logs on the card' }),
      ...files.map(f => h('option', { value: f.name, text: `${f.name} · ${fmtBytes(f.size_bytes)} · ${fmtWhen(f.modified_at)}` })));
  } catch (e) { sel.replaceChildren(h('option', { text: e.message })); }
}
$('#gps-files').addEventListener('change', async e => {
  gpsName = e.target.value;
  $('#gps-gpx').disabled = true;
  $('#gps-raw').href = gpsName ? API + 'media/' + gpsName + '?download=1' : '#';
  if (!gpsName) return;
  try {
    gpsPoints = await api('gps/' + encodeURIComponent(gpsName) + '/points?max=5000');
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

// Network (§10.4)
async function loadNetwork() {
  if (!has('network')) return;
  try {
    const n = await api('network');
    const hs = n.hotspot || {}, home = n.home || {};
    const rows = [
      ['Hotspot', hs.ssid || '?'],
      ['Band', [hs.band, hs.channel ? 'channel ' + hs.channel : ''].filter(Boolean).join(', ') || '?'],
      ['Security', hs.security || '?'],
      ['Home Wi-Fi', home.configured ? (home.ssid || 'set') + (home.connected ? ' (connected' + (home.ip ? ', ' + home.ip : '') + ')' : '') : 'Not set'],
    ];
    $('#net-info').replaceChildren(...rows.flatMap(([k, v]) => [h('dt', { text: k }), h('dd', { text: v })]));
    $('#net-ssid').value = home.ssid || '';
    $('#net-forget').disabled = !home.configured;
  } catch (e) { toast(e.message, true); }
}
$('#net-save').addEventListener('click', async e => {
  e.preventDefault();
  const ssid = $('#net-ssid').value.trim(), passphrase = $('#net-pass').value;
  if (!ssid || passphrase.length < 8) { toast('Enter the network name and a password of at least 8 characters', true); return; }
  try { await api('network/home', { method: 'PUT', body: { ssid, passphrase } }); $('#net-pass').value = ''; toast('Home Wi-Fi saved'); loadNetwork(); }
  catch (err) { toast(err.message, true); }
});
$('#net-forget').addEventListener('click', async () => {
  if (!confirm('Forget the home Wi-Fi?')) return;
  try { await api('network/home', { method: 'DELETE' }); toast('Home Wi-Fi removed'); loadNetwork(); }
  catch (e) { toast(e.message, true); }
});
$('#net-rotate').addEventListener('click', async () => {
  if (!confirm('Give the hotspot a new password? Phones that are not connected now must pair again.')) return;
  try {
    const r = await api('network/hotspot/rotate', { method: 'POST' });
    window.alert(`New hotspot password:\n\n${r.passphrase}\n\nIt applies in ${r.apply_in_s} s. Reconnect this device with it.`);
  } catch (e) { toast(e.message, true); }
});

// Clients (§10.5)
async function loadClients() {
  try {
    const list = await api('clients');
    $('#clients-table').replaceChildren(...list.map(c =>
      h('tr', {},
        h('td', { text: `${c.name} · ${c.kind}${c.current ? ' (this browser)' : ''}` }),
        h('td', { text: 'Last seen ' + fmtWhen(c.last_seen_at) }),
        h('td', { class: 'act' }, c.current ? null : h('button', { class: 'btn small danger', text: 'Remove', onclick: () => revoke(c) })))));
  } catch (e) { if (signedIn) toast(e.message, true); }
}
async function revoke(c) {
  if (!confirm(`Remove ${c.name}? It is signed out at once.`)) return;
  try { await api('clients/' + c.kid, { method: 'DELETE' }); toast(c.name + ' removed'); loadClients(); }
  catch (e) { toast(e.message, true); }
}
$('#signout').addEventListener('click', async () => {
  try { await api('web/logout', { method: 'POST', noAuthRedirect: true }); } catch (e) { /* signed out either way */ }
  showSignin('Signed out.');
});

// Update (§11). The package hash is computed here: plain-HTTP pages have no WebCrypto.
const upd = { sha: null, file: null, busy: false };
const CHUNK = 4 << 20;

function renderUpdateState(u) {
  if (!has('update') || !u) return;
  const st = u.state;
  const text = {
    idle: '', receiving: 'Uploading…', verifying: 'Checking the package…',
    verified: 'Package checked' + (u.version || (u.staged && u.staged.version) ? ': ' + (u.version || u.staged.version) : '') + '. Ready to install.',
    installing: 'Installing' + (u.progress_pct !== undefined ? ' ' + Math.round(u.progress_pct) + '%' : '') + '… keep the camera powered.',
    restarting: 'Restarting…', failed: 'Update failed: ' + (u.code || 'error'),
  }[st];
  if (text !== undefined && !(st === 'receiving' && upd.busy)) $('#upd-text').textContent = text;
  if (st === 'installing' && u.progress_pct !== undefined) {
    $('#upd-progress').classList.remove('hide');
    $('#upd-bar').style.width = u.progress_pct + '%';
  }
  $('#upd-install').classList.toggle('hide', st !== 'verified');
  $('#upd-cancel').classList.toggle('hide', !(st === 'receiving' || st === 'verified' || st === 'failed'));
  if (st === 'verified' && u.staged && u.staged.sha256) upd.sha = u.staged.sha256;
}
async function loadUpdate() {
  if (!has('update')) return;
  try {
    const u = await api('update');
    renderUpdateState(u);
    if (u.current) $('#upd-text').textContent = $('#upd-text').textContent || ('Installed: ' + u.current.version);
  } catch (e) { toast(e.message, true); }
}
$('#upd-file').addEventListener('change', e => {
  upd.file = e.target.files[0] || null;
  $('#upd-upload').disabled = !upd.file;
  $('#upd-text').textContent = upd.file ? `${upd.file.name} · ${fmtBytes(upd.file.size)}` : '';
});
$('#upd-upload').addEventListener('click', async () => {
  const f = upd.file;
  if (!f || upd.busy) return;
  upd.busy = true;
  $('#upd-upload').disabled = true;
  $('#upd-progress').classList.remove('hide');
  const bar = $('#upd-bar'), text = $('#upd-text');
  try {
    const hasher = new Sha256();
    for (let off = 0; off < f.size; off += CHUNK) {
      hasher.update(new Uint8Array(await f.slice(off, off + CHUNK).arrayBuffer()));
      bar.style.width = (50 * Math.min(off + CHUNK, f.size) / f.size).toFixed(0) + '%';
      text.textContent = 'Reading the package…';
    }
    const sha = hasher.hex();
    upd.sha = sha;
    let off = 0;
    try { off = (await api('update/package/' + sha)).received_bytes || 0; } catch (e) { if (e.status !== 404) throw e; }
    while (off < f.size) {
      const q = off === 0 ? `?offset=0&size=${f.size}` : `?offset=${off}`;
      const r = await api('update/package/' + sha + q, { method: 'PUT', raw: f.slice(off, Math.min(off + CHUNK, f.size)) });
      off = r.received_bytes;
      bar.style.width = (50 + 50 * off / f.size).toFixed(0) + '%';
      text.textContent = `Uploading… ${fmtBytes(off)} / ${fmtBytes(f.size)}`;
    }
    text.textContent = 'Checking the package…';
  } catch (e) {
    text.textContent = 'Upload failed: ' + e.message;
    $('#upd-upload').disabled = false;
  }
  upd.busy = false;
});
$('#upd-install').addEventListener('click', async () => {
  if (!upd.sha || !confirm('Install the update now? The camera restarts.')) return;
  try { await api('update/install', { method: 'POST', body: { sha256: upd.sha } }); } catch (e) { toast(e.message, true); }
});
$('#upd-cancel').addEventListener('click', async () => {
  if (!upd.sha) return;
  try { await api('update/package/' + upd.sha, { method: 'DELETE' }); $('#upd-progress').classList.add('hide'); loadUpdate(); }
  catch (e) { toast(e.message, true); }
});

onEnter.device = () => { renderDeviceInfo(); loadSDTable(); loadGPSList(); loadNetwork(); loadUpdate(); loadClients(); };

// Incremental SHA-256 (FIPS 180-4) for the update package hash.
class Sha256 {
  constructor() {
    this.h = Uint32Array.of(0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19);
    this.buf = new Uint8Array(64);
    this.n = 0;
    this.len = 0;
    this.w = new Uint32Array(64);
  }
  update(data) {
    let i = 0;
    this.len += data.length;
    if (this.n) {
      const take = Math.min(64 - this.n, data.length);
      this.buf.set(data.subarray(0, take), this.n);
      this.n += take;
      i = take;
      if (this.n < 64) return;
      this.block(this.buf, 0);
      this.n = 0;
    }
    for (; i + 64 <= data.length; i += 64) this.block(data, i);
    if (i < data.length) { this.buf.set(data.subarray(i), 0); this.n = data.length - i; }
  }
  block(b, o) {
    const w = this.w, K = Sha256.K;
    for (let t = 0; t < 16; t++) w[t] = (b[o + 4 * t] << 24) | (b[o + 4 * t + 1] << 16) | (b[o + 4 * t + 2] << 8) | b[o + 4 * t + 3];
    for (let t = 16; t < 64; t++) {
      const x = w[t - 15], y = w[t - 2];
      const s0 = ((x >>> 7) | (x << 25)) ^ ((x >>> 18) | (x << 14)) ^ (x >>> 3);
      const s1 = ((y >>> 17) | (y << 15)) ^ ((y >>> 19) | (y << 13)) ^ (y >>> 10);
      w[t] = (w[t - 16] + s0 + w[t - 7] + s1) | 0;
    }
    let [a, bb, c, d, e, f, g, hh] = this.h;
    for (let t = 0; t < 64; t++) {
      const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
      const t1 = (hh + S1 + ((e & f) ^ (~e & g)) + K[t] + w[t]) | 0;
      const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
      const t2 = (S0 + ((a & bb) ^ (a & c) ^ (bb & c))) | 0;
      hh = g; g = f; f = e; e = (d + t1) | 0; d = c; c = bb; bb = a; a = (t1 + t2) | 0;
    }
    const H = this.h;
    H[0] += a; H[1] += bb; H[2] += c; H[3] += d; H[4] += e; H[5] += f; H[6] += g; H[7] += hh;
  }
  hex() {
    const bits = this.len * 8;
    const pad = new Uint8Array(((this.n + 9 + 63) >> 6) * 64 - this.n);
    pad[0] = 0x80;
    const hi = Math.floor(bits / 2 ** 32), lo = bits >>> 0;
    const p = pad.length;
    pad[p - 8] = hi >>> 24; pad[p - 7] = hi >>> 16; pad[p - 6] = hi >>> 8; pad[p - 5] = hi;
    pad[p - 4] = lo >>> 24; pad[p - 3] = lo >>> 16; pad[p - 2] = lo >>> 8; pad[p - 1] = lo;
    const len = this.len;
    this.update(pad);
    this.len = len;
    return Array.from(this.h, x => x.toString(16).padStart(8, '0')).join('');
  }
}
Sha256.K = Uint32Array.of(
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2);

// ------------------------------------------------------------------ boot --
thumbObserver = new IntersectionObserver(entries => {
  for (const e of entries) if (e.isIntersecting) { loadThumb(e.target); thumbObserver.unobserve(e.target); }
}, { rootMargin: '200px' });
$('#signin-name').value = defaultName();

(async function boot() {
  try {
    const hello = await api('hello', { noAuthRedirect: true });
    features = hello.features || [];
  } catch (e) {
    $('#st-offline').classList.remove('hide');
    setTimeout(boot, 3000);
    return;
  }
  try {
    status = await api('status', { noAuthRedirect: true });
    renderStatus();
    signedInNow();
  } catch (e) {
    if (e.status === 401 || e.status === 403) showSignin(e.code === 'not_on_hotspot' ? 'Connect to the camera\'s Wi-Fi to use this page.' : '');
    else { $('#st-offline').classList.remove('hide'); setTimeout(boot, 3000); }
  }
})();
