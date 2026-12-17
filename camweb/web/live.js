'use strict';
// Live view player: reads the camweb live stream (GET /api/v1/live/{camera},
// length-prefixed messages carrying fragmented MP4, API.md §7) and feeds it to
// Media Source Extensions. MSE works on plain-HTTP pages, unlike WebCodecs.

const LIVE_META = 1, LIVE_INIT = 2, LIVE_FRAG = 3, LIVE_ERROR = 4, LIVE_KEYFRAG = 5;

class LivePlayer {
  constructor(video, onStatus, onStats, onAuth) {
    this.video = video;
    this.onStatus = onStatus;
    this.onStats = onStats || (() => {});
    this.onAuth = onAuth || (() => {});
    this.abort = null;
    this.running = false;
    this.retries = 0;
  }

  static mediaSourceClass() {
    return window.ManagedMediaSource || window.MediaSource || null;
  }

  start(cam) {
    this.stop();
    this.cam = cam;
    this.running = true;
    this.retries = 0;
    this._connect();
  }

  stop() {
    this.running = false;
    if (this.abort) this.abort.abort();
    this.abort = null;
    clearTimeout(this.retryTimer);
    this._teardown();
  }

  _teardown() {
    this.queue = [];
    this.sb = null;
    if (this.ms) {
      try { if (this.ms.readyState === 'open') this.ms.endOfStream(); } catch (e) { /* ignore */ }
    }
    this.ms = null;
    if (this.objectURL) URL.revokeObjectURL(this.objectURL);
    this.objectURL = null;
    this.video.removeAttribute('src');
    try { this.video.load(); } catch (e) { /* ignore */ }
  }

  async _connect() {
    const MS = LivePlayer.mediaSourceClass();
    if (!MS) {
      this.onStatus('This browser does not support Media Source Extensions, so live view is unavailable.', true);
      this.running = false;
      return;
    }
    this.onStatus('Connecting…');
    const ctl = new AbortController();
    this.abort = ctl;
    let resp;
    const stale = () => !this.running || this.abort !== ctl;
    try {
      resp = await fetch('api/v1/live/' + encodeURIComponent(this.cam), { signal: ctl.signal, cache: 'no-store', credentials: 'same-origin' });
    } catch (e) {
      if (stale()) return;
      return this._retry('Cannot reach the camera.');
    }
    if (stale()) return;
    if (!resp.ok) {
      const t = (await resp.text().catch(() => '')).trim();
      if (stale()) return;
      let err = {};
      try { err = JSON.parse(t).error || {}; } catch (e) { /* not JSON */ }
      return this._failed(err.code || '', err.message || t || ('Live view failed (' + resp.status + ')'), resp.status);
    }
    this.endCode = null;
    const reader = resp.body.getReader();
    let buf = new Uint8Array(0);
    this.stats = { frames: 0, bytes: 0, t0: performance.now() };
    this.dropping = false;
    try {
      for (;;) {
        const { value, done } = await reader.read();
        if (stale()) { reader.cancel().catch(() => {}); return; }
        if (done) break;
        buf = concat(buf, value);
        while (buf.length >= 5) {
          const kind = buf[0];
          const len = (buf[1] << 24 | buf[2] << 16 | buf[3] << 8 | buf[4]) >>> 0;
          if (buf.length < 5 + len) break;
          const payload = buf.slice(5, 5 + len);
          buf = buf.slice(5 + len);
          this._message(kind, payload);
        }
      }
    } catch (e) {
      if (stale()) return;
    }
    if (stale()) return;
    if (this.endCode) {
      const code = this.endCode, msg = this.endMsg;
      this.endCode = null;
      return this._failed(code, msg, 200);
    }
    this._retry('Stream ended.');
  }

  // v1 error codes (§7): some end the view, the rest are retried.
  _failed(code, msg, status) {
    if (status === 401) { this.stop(); this.onAuth(code); return; }
    const final = {
      heat: 'Live view is paused: the camera is too hot.',
      camera_unavailable: 'This camera is not available.',
      not_supported: 'Live view is not available on this camera.',
      unknown_key: '',
    };
    if (code in final) {
      this.running = false;
      if (this.abort) this.abort.abort();
      this._teardown();
      if (code === 'unknown_key') { this.onAuth(code); return; }
      this.onStatus(final[code], true);
      return;
    }
    if (code === 'session_limit' && document.hidden) { this.stop(); return; }
    this._retry(code === 'too_many_viewers' ? 'Two people are already watching.' : msg);
  }

  _retry(msg) {
    if (!this.running) return;
    this._teardown();
    if (this.retries++ >= 5) {
      this.onStatus(msg + ' Gave up after several attempts.', true);
      this.running = false;
      return;
    }
    this.onStatus(msg + ' Retrying…', true);
    this.retryTimer = setTimeout(() => this.running && this._connect(), 2000);
  }

  _message(kind, payload) {
    switch (kind) {
      case LIVE_META: {
        const meta = JSON.parse(new TextDecoder().decode(payload));
        this._setup(meta);
        break;
      }
      case LIVE_INIT:
        this._enqueue(payload);
        break;
      case LIVE_KEYFRAG:
        this.dropping = false;
        this._countFrame(payload);
        this._enqueue(payload);
        break;
      case LIVE_FRAG:
        this._countFrame(payload);
        if (this.queue.length > 45) this.dropping = true; // too far behind: skip to next keyframe
        if (!this.dropping) this._enqueue(payload);
        break;
      case LIVE_ERROR: {
        let e = {};
        try { e = JSON.parse(new TextDecoder().decode(payload)).error || {}; } catch (err) { /* ignore */ }
        const code = typeof e === 'string' ? '' : (e.code || '');
        const msg = typeof e === 'string' ? e : (e.message || 'Live view error');
        // The server ends the stream after this frame.
        this.endCode = code;
        this.endMsg = msg;
        break;
      }
    }
  }

  _countFrame(p) {
    const s = this.stats;
    s.frames++; s.bytes += p.length;
    const dt = (performance.now() - s.t0) / 1000;
    if (dt >= 2) {
      this.onStats(`${this.meta ? this.meta.width + '×' + this.meta.height + ' ' : ''}${(s.frames / dt).toFixed(0)} fps · ${(s.bytes * 8 / dt / 1e6).toFixed(1)} Mbit/s`);
      s.frames = 0; s.bytes = 0; s.t0 = performance.now();
    }
  }

  _setup(meta) {
    const MS = LivePlayer.mediaSourceClass();
    const mime = `video/mp4; codecs="${meta.codec}"`;
    if (!MS.isTypeSupported(mime)) {
      const what = meta.format === 'h265' ? 'H.265 (HEVC)' : 'H.264';
      this.onStatus(`This browser cannot play ${what} live video (${meta.codec}). Try Safari, or Chrome/Edge with hardware decoding.`, true);
      this.running = false;
      if (this.abort) this.abort.abort();
      return;
    }
    this._teardown();
    this.meta = meta;
    this.queue = [];
    const ms = new MS();
    this.ms = ms;
    if (window.ManagedMediaSource && ms instanceof window.ManagedMediaSource) {
      this.video.disableRemotePlayback = true;
    }
    this.objectURL = URL.createObjectURL(ms);
    this.video.src = this.objectURL;
    ms.addEventListener('sourceopen', () => {
      if (this.ms !== ms) return;
      try {
        this.sb = ms.addSourceBuffer(mime);
        this.sb.mode = 'segments';
        this.sb.addEventListener('updateend', () => { this._chaseLiveEdge(); this._pump(); });
        this._pump();
      } catch (e) {
        this.onStatus('Cannot start the video decoder: ' + e.message, true);
      }
    }, { once: true });
    this.onStatus('');
    this.retries = 0;
  }

  _enqueue(data) {
    if (!this.ms) return;
    this.queue.push(data);
    this._pump();
  }

  _pump() {
    const sb = this.sb;
    if (!sb || sb.updating || !this.queue.length) return;
    try {
      // Trim old media so the buffer doesn't grow without bound.
      const v = this.video;
      if (sb.buffered.length && v.currentTime - sb.buffered.start(0) > 30) {
        sb.remove(sb.buffered.start(0), v.currentTime - 10);
        return;
      }
      sb.appendBuffer(this.queue.shift());
    } catch (e) {
      if (e.name === 'QuotaExceededError') { this.queue = []; return; }
      this.onStatus('Video error: ' + e.message, true);
    }
  }

  _chaseLiveEdge() {
    const v = this.video, b = v.buffered;
    if (!b.length) return;
    const end = b.end(b.length - 1), start = b.start(b.length - 1);
    if (v.currentTime < start || end - v.currentTime > 1.0) {
      v.currentTime = Math.max(start, end - 0.15);
    }
    if (v.paused) v.play().catch(() => {});
  }
}

function concat(a, b) {
  if (!a.length) return b;
  const out = new Uint8Array(a.length + b.length);
  out.set(a, 0);
  out.set(b, a.length);
  return out;
}

window.LivePlayer = LivePlayer;
