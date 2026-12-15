// Naru REPL page.video() helper: bounded, silent MJPEG AVI from tab screenshots.
//
// ONE independent source expression. It evaluates to a factory:
//   const controller = factory({ capture, save, alive, now, sleep? });
//
// Dependencies (all supplied by the parent prelude, nothing else is reachable):
//   capture({ quality }) -> Promise<Uint8Array>  one baseline JPEG viewport screenshot of the
//                           already authorized tab (the parent's existing capture path)
//   save(path, bytes)    -> Promise<string|void> writes into the session; may return the final
//                           session-relative path
//   alive()              -> boolean              true only while it is the same run and owned tab
//   now()                -> number               milliseconds, monotonic enough for deltas
//   sleep(ms)            -> Promise              the parent's scheduler (optional; falls back to
//                           setTimeout when the global exists)
//
// controller.start({ fps: 1..8 = 4, quality: 30..90 = 60 }) -> status   (only on explicit call)
// controller.stop({ path }) -> Promise<saved path>  default artifacts/tab-recording-<time>.avi
// controller.dispose()      -> drops frames and ends the loop (run end / tab close)
// controller.status()       -> { recording, frames, bytes, elapsedMs, limit?, error? }
//
// Bounds: 30 s, 240 frames, 12 MiB of finished file (the file is built once at stop(), so the
// transient peak is about twice that). Hitting a bound ends capturing; stop() still saves.
// Failure (capture refused, tab gone/navigated, bad frame) discards every frame and stop() rejects.
// Frame timing: capture is one at a time and never bursts. The AVI frame rate is scaled to
// frames / real elapsed time, so playback duration matches wall time even when capture is slow.
(function createTabRecording(deps) {
  'use strict';
  const { capture, save, alive, now } = deps || {};
  if ([capture, save, alive, now].some(f => typeof f !== 'function')) {
    throw new TypeError('Tab recording needs capture, save, alive and now callbacks.');
  }
  const sleep = typeof deps.sleep === 'function' ? deps.sleep : ms => new Promise(r => setTimeout(r, ms));

  const MAX_MS = 30000;
  const MAX_FRAMES = 240;
  const MAX_BYTES = 12 * 1024 * 1024;
  const RESERVED = 1024;               // headers; per-frame chunk + index cost is counted separately
  const CAPTURE_TIMEOUT_MS = 10000;
  const MAX_SIDE = 16384;
  const DEAD = 'Tab recording stopped: the tab was closed or navigated away, or the run ended. No frames were kept.';

  let cur = null;
  let disposed = false;

  // Baseline/extended-sequential JPEG only (what MJPG decoders expect); returns [width, height].
  const jpegSize = b => {
    const n = b.length;
    if (n < 4 || b[0] !== 0xFF || b[1] !== 0xD8 || b[n - 2] !== 0xFF || b[n - 1] !== 0xD9) {
      throw new Error('Tab capture did not return a complete JPEG.');
    }
    for (let i = 2; i + 4 <= n;) {
      if (b[i] !== 0xFF || b[i + 1] === 0xFF) { i++; continue; }
      const m = b[i + 1];
      if (m === 0xC0 || m === 0xC1) {
        if (i + 9 > n) break;
        const h = (b[i + 5] << 8) | b[i + 6];
        const w = (b[i + 7] << 8) | b[i + 8];
        if (!w || !h || w > MAX_SIDE || h > MAX_SIDE) throw new Error('Tab capture JPEG has unusable dimensions.');
        return [w, h];
      }
      if (m === 0xDA || (m >= 0xC2 && m <= 0xCF && m !== 0xC4 && m !== 0xC8 && m !== 0xCC)) {
        throw new Error('Tab capture must be a baseline JPEG.');
      }
      i += 2 + ((b[i + 2] << 8) | b[i + 3]);
    }
    throw new Error('Tab capture JPEG has no frame header.');
  };

  // frames: [{ data: Uint8Array, t }] with t in ms from the first frame.
  const buildAvi = (frames, w, h, intervalMs) => {
    const n = frames.length;
    let moviLen = 4;
    let maxChunk = 0;
    for (const f of frames) {
      moviLen += 8 + f.data.length + (f.data.length & 1);
      maxChunk = Math.max(maxChunk, f.data.length);
    }
    const last = frames[n - 1].t;
    const durMs = Math.max(n, n > 1 ? Math.round(last * n / (n - 1)) : Math.round(intervalMs));
    const total = 12 + 200 + 8 + moviLen + 8 + 16 * n;
    const out = new Uint8Array(total);
    const dv = new DataView(out.buffer);
    let p = 0;
    const tag = s => { for (let i = 0; i < 4; i++) out[p++] = s.charCodeAt(i); };
    const u32 = v => { dv.setUint32(p, v >>> 0, true); p += 4; };
    const u16 = v => { dv.setUint16(p, v & 0xFFFF, true); p += 2; };
    const head = (id, size, list) => { tag(list ? 'LIST' : id); u32(size); if (list) tag(id); };

    tag('RIFF'); u32(total - 8); tag('AVI ');
    head('hdrl', 192, true);
    head('avih', 56); // dwMicroSecPerFrame, MaxBytesPerSec, Padding, Flags(HASINDEX), Total, Initial, Streams, Buf, W, H
    u32(Math.round(durMs * 1000 / n)); u32(Math.round(total * 1000 / durMs)); u32(0); u32(0x10);
    u32(n); u32(0); u32(1); u32(maxChunk); u32(w); u32(h); u32(0); u32(0); u32(0); u32(0);
    head('strl', 116, true);
    head('strh', 56);
    tag('vids'); tag('MJPG'); u32(0); u16(0); u16(0); u32(0);
    u32(durMs); u32(n * 1000); u32(0); u32(n); u32(maxChunk); u32(0xFFFFFFFF); u32(0);
    u16(0); u16(0); u16(w); u16(h);
    head('strf', 40);
    u32(40); u32(w); u32(h); u16(1); u16(24); tag('MJPG'); u32(w * h * 3); u32(0); u32(0); u32(0); u32(0);
    head('movi', moviLen, true);
    const index = [];
    const base = p - 4; // offset of the 'movi' fourcc; idx1 offsets are relative to it
    for (const f of frames) {
      index.push([p - base, f.data.length]);
      tag('00dc'); u32(f.data.length);
      out.set(f.data, p); p += f.data.length;
      if (f.data.length & 1) out[p++] = 0;
    }
    head('idx1', 16 * n);
    for (const [off, len] of index) { tag('00dc'); u32(0x10); u32(off); u32(len); }
    return out;
  };

  const resolvePath = p => {
    if (p == null) return 'artifacts/tab-recording-' + new Date(now()).toISOString().replace(/[:.]/g, '-') + '.avi';
    if (typeof p !== 'string' || !p || p.length > 240 || /[\0:\\]/.test(p) || p[0] === '/' ||
        p.split('/').some(s => s === '..' || s === '')) {
      throw new TypeError('Recording path must be a relative session path without "..", ":" or backslashes.');
    }
    return p;
  };

  const discard = s => { s.frames = []; s.bytes = 0; };

  const grab = async s => {
    const timer = sleep(CAPTURE_TIMEOUT_MS).then(() => { throw new Error('timed out'); });
    let raw;
    try {
      raw = await Promise.race([Promise.resolve(capture({ quality: s.quality })), timer]);
    } catch (e) {
      throw new Error('Tab capture failed: ' + ((e && e.message) || e));
    }
    if (!ArrayBuffer.isView(raw)) throw new Error('Tab capture did not return bytes.');
    return new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength);
  };

  const loop = async s => {
    try {
      while (!s.cancelled && !s.stopping) {
        if (!alive()) throw new Error(DEAD);
        if (s.frames.length >= MAX_FRAMES) { s.limit = 'frames'; break; }
        if (now() - s.t0 >= MAX_MS) { s.limit = 'duration'; break; }
        const wait = s.t0 + s.slot * s.interval - now();
        if (wait > 0) await Promise.race([sleep(wait), s.woke]);
        if (s.cancelled || s.stopping) break;
        if (!alive()) throw new Error(DEAD);
        const t = now() - s.t0;
        if (t >= MAX_MS) { s.limit = 'duration'; break; }
        const data = await grab(s);
        if (s.cancelled) break;
        if (!alive()) throw new Error(DEAD);
        const [w, h] = jpegSize(data);
        if (!s.w) { s.w = w; s.h = h; }
        if (w === s.w && h === s.h) {
          const cost = data.length + (data.length & 1) + 24;
          if (s.bytes + cost > MAX_BYTES - RESERVED) {
            if (!s.frames.length) throw new Error('Tab capture frame is larger than the recording memory limit.');
            s.limit = 'memory'; break;
          }
          if (!s.frames.length) s.first = t;
          s.frames.push({ data: data.slice(), t: t - s.first });
          s.bytes += cost;
        } else {
          s.dropped++; // viewport resized mid-recording: AVI needs one fixed size
        }
        // Never burst to catch up after a slow capture: jump to the next future slot.
        s.slot = Math.max(s.slot + 1, Math.ceil((now() - s.t0) / s.interval));
      }
    } catch (e) {
      s.error = e instanceof Error ? e : new Error(String(e));
      discard(s);
    }
  };

  const finish = async (s, target) => {
    s.stopping = true;
    s.wake();
    try {
      await s.done;
      if (s.cancelled) throw new Error(DEAD);
      if (s.error) throw s.error;
      if (!alive()) throw new Error(DEAD);
      if (!s.frames.length) throw new Error('Tab recording captured no frames.');
      const saved = await save(target, buildAvi(s.frames, s.w, s.h, s.interval));
      return typeof saved === 'string' && saved ? saved : target;
    } finally {
      discard(s);
      if (cur === s) cur = null;
    }
  };

  const controller = {
    start(opts) {
      const { fps = 4, quality = 60 } = opts || {};
      if (disposed) throw new Error('Tab recording was disposed.');
      if (cur) throw new Error('A tab recording is already running; call stop() first.');
      if (!Number.isFinite(fps) || fps < 1 || fps > 8) throw new RangeError('fps must be between 1 and 8.');
      if (!Number.isInteger(quality) || quality < 30 || quality > 90) throw new RangeError('quality must be an integer from 30 to 90.');
      if (!alive()) throw new Error('Tab recording needs the authorized tab of the current run.');
      let wake;
      const s = {
        quality, interval: 1000 / fps, t0: now(), slot: 0, frames: [], bytes: 0, dropped: 0,
        w: 0, h: 0, first: 0, stopping: false, cancelled: false, error: null, limit: null,
        woke: new Promise(r => { wake = r; }), wake: () => wake(), done: null, stopP: null,
      };
      cur = s;
      s.done = loop(s);
      return controller.status();
    },
    stop(opts) {
      const s = cur;
      if (!s) return Promise.reject(new Error('No tab recording is running.'));
      if (s.stopP) return s.stopP;
      let target;
      try { target = resolvePath(opts && opts.path); } catch (e) { return Promise.reject(e); }
      return (s.stopP = finish(s, target));
    },
    dispose() {
      disposed = true;
      const s = cur;
      cur = null;
      if (s) { s.cancelled = true; s.wake(); discard(s); }
    },
    status() {
      const s = cur;
      if (!s) return { recording: false, frames: 0, bytes: 0, elapsedMs: 0 };
      const r = {
        recording: !s.stopping && !s.error && !s.limit,
        frames: s.frames.length, bytes: s.bytes, elapsedMs: Math.round(now() - s.t0),
      };
      if (s.limit) r.limit = s.limit;
      if (s.error) r.error = s.error.message;
      if (s.dropped) r.dropped = s.dropped;
      return r;
    },
  };
  return controller;
})
