'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { runInNewContext } = require('node:vm');

const factory = runInNewContext(readFileSync(join(__dirname, '../../cef-host/repl/tab-recording.js'), 'utf8'));

// Structurally valid baseline JPEG (SOI, SOF0, SOS, EOI); not decodable, which the helper never needs.
function jpeg(w, h, extra = 0, marker = 0xC0) {
  const head = [0xFF, 0xD8, 0xFF, marker, 0, 17, 8, h >> 8, h & 255, w >> 8, w & 255, 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1,
    0xFF, 0xDA, 0, 4, 0, 0];
  const out = new Uint8Array(head.length + extra + 2).fill(7);
  out.set(head);
  out.set([0xFF, 0xD9], head.length + extra);
  return out;
}

// Deterministic clock: sleep() resolves only when advance() reaches its deadline.
function harness(over = {}) {
  const clock = { t: 1000, timers: [] };
  const flush = async () => { for (let i = 0; i < 8; i++) await new Promise(r => setImmediate(r)); };
  const h = {
    clock, saved: [], captures: 0, live: true, delay: 0, frame: () => jpeg(64, 48, 5),
    advance: async ms => {
      const end = clock.t + ms;
      for (;;) {
        await flush();
        const due = clock.timers.filter(x => x.at <= end).sort((a, b) => a.at - b.at)[0];
        if (!due) break;
        clock.timers.splice(clock.timers.indexOf(due), 1);
        clock.t = Math.max(clock.t, due.at);
        due.resolve();
      }
      clock.t = end;
      await flush();
    },
  };
  const sleep = ms => new Promise(resolve => clock.timers.push({ at: clock.t + ms, resolve }));
  h.rec = factory({
    now: () => clock.t,
    sleep,
    alive: () => h.live,
    capture: async () => {
      h.captures++;
      if (h.delay) await sleep(h.delay);
      if (h.fail) throw new Error(h.fail);
      return h.frame();
    },
    save: async (path, bytes) => { h.saved.push({ path, bytes: Buffer.from(bytes) }); return path; },
    ...over,
  });
  return h;
}

// Minimal RIFF/AVI reader that checks sizes, padding and the index.
function parseAvi(buf) {
  assert.equal(buf.toString('latin1', 0, 4), 'RIFF');
  assert.equal(buf.readUInt32LE(4), buf.length - 8);
  assert.equal(buf.toString('latin1', 8, 12), 'AVI ');
  assert.equal(buf.toString('latin1', 12, 16), 'LIST');
  assert.equal(buf.readUInt32LE(16), 192);
  assert.equal(buf.toString('latin1', 24, 28), 'avih');
  const avih = 32;
  const frames = buf.readUInt32LE(avih + 16);
  const width = buf.readUInt32LE(avih + 32);
  const height = buf.readUInt32LE(avih + 36);
  const strh = 12 + 12 + 8 + 56 + 12 + 8; // RIFF head + hdrl head + avih + strl head + 'strh' header
  assert.equal(buf.toString('latin1', strh - 8, strh - 4), 'strh');
  assert.equal(buf.toString('latin1', strh + 4, strh + 8), 'MJPG');
  const scale = buf.readUInt32LE(strh + 20);
  const rate = buf.readUInt32LE(strh + 24);
  assert.equal(buf.readUInt32LE(strh + 32), frames);
  const moviAt = 12 + 200; // 'LIST' <size> 'movi'
  assert.equal(buf.toString('latin1', moviAt, moviAt + 4), 'LIST');
  assert.equal(buf.toString('latin1', moviAt + 8, moviAt + 12), 'movi');
  const moviEnd = moviAt + 8 + buf.readUInt32LE(moviAt + 4);
  const chunks = [];
  for (let p = moviAt + 12; p < moviEnd;) {
    const size = buf.readUInt32LE(p + 4);
    assert.equal(buf.toString('latin1', p, p + 4), '00dc');
    chunks.push({ off: p - (moviAt + 8), size, data: buf.subarray(p + 8, p + 8 + size) });
    p += 8 + size + (size & 1);
  }
  assert.equal(chunks.length, frames);
  assert.equal(buf.toString('latin1', moviEnd, moviEnd + 4), 'idx1');
  assert.equal(buf.readUInt32LE(moviEnd + 4), 16 * frames);
  assert.equal(moviEnd + 8 + 16 * frames, buf.length);
  chunks.forEach((c, i) => {
    const e = moviEnd + 8 + 16 * i;
    assert.equal(buf.toString('latin1', e, e + 4), '00dc');
    assert.equal(buf.readUInt32LE(e + 8), c.off);
    assert.equal(buf.readUInt32LE(e + 12), c.size);
  });
  return { frames, width, height, fps: rate / scale, durationMs: (scale * 1000) / rate * frames, chunks };
}

test('records timestamped frames into a valid, padded MJPEG AVI and saves to the default artifacts path', async () => {
  const h = harness();
  assert.equal(h.rec.start({ fps: 2 }).recording, true);
  let n = 0;
  h.frame = () => jpeg(64, 48, n++ % 2); // alternating odd/even sizes exercise chunk padding
  await h.advance(2100); // slots at 0, 500, 1000, 1500, 2000 ms
  assert.equal(h.captures, 5);
  const saved = await h.rec.stop();
  assert.match(saved, /^artifacts\/tab-recording-.*\.avi$/);
  assert.equal(h.saved[0].path, saved);
  const avi = parseAvi(h.saved[0].bytes);
  assert.equal(avi.frames, 5);
  assert.deepEqual([avi.width, avi.height], [64, 48]);
  assert.ok(Math.abs(avi.fps - 2) < 0.01, 'fps ' + avi.fps);
  assert.deepEqual({ ...h.rec.status() }, { recording: false, frames: 0, bytes: 0, elapsedMs: 0 });
});

test('slow capture neither bursts nor stretches time: rate is scaled to real elapsed time', async () => {
  const h = harness();
  h.delay = 900; // each capture takes 900 ms while 4 fps asks for one per 250 ms
  h.rec.start({ fps: 4 });
  await h.advance(5000);
  const captured = h.captures;
  assert.ok(captured >= 5 && captured <= 6, 'captures ' + captured);
  const saved = h.rec.stop({ path: 'artifacts/slow.avi' });
  await h.advance(900); // Let the in-flight capture finish.
  await saved;
  const avi = parseAvi(h.saved[0].bytes);
  assert.equal(avi.frames, captured);
  assert.ok(avi.fps < 1.5 && avi.fps > 0.8, 'fps ' + avi.fps);
  assert.ok(Math.abs(avi.durationMs - 5000) < 1200, 'duration ' + avi.durationMs);
});

test('bounds end capturing by themselves and stop() later still saves what was kept', async () => {
  const dur = harness();
  dur.rec.start({ fps: 1 });
  await dur.advance(40000);
  assert.equal(dur.rec.status().limit, 'duration');
  assert.ok(dur.captures <= 31);
  await dur.rec.stop();
  assert.equal(parseAvi(dur.saved[0].bytes).frames, dur.captures);

  const mem = harness();
  mem.frame = () => jpeg(64, 48, 5 * 1024 * 1024); // 5 MiB each: only two fit the 12 MiB budget
  mem.rec.start({ fps: 8 });
  await mem.advance(3000);
  assert.equal(mem.rec.status().limit, 'memory');
  assert.equal(mem.rec.status().frames, 2);
  await mem.rec.stop();
  assert.ok(mem.saved[0].bytes.length <= 12 * 1024 * 1024);
  assert.equal(parseAvi(mem.saved[0].bytes).frames, 2);

  const cnt = harness();
  cnt.rec.start({ fps: 8 });
  await cnt.advance(29000); // 8 fps for 29 s would be 232 frames; stays under the 240 cap
  assert.ok(cnt.rec.status().frames <= 240);
});

test('capture refusal, tab loss and navigation reject stop() and leak no frames into the next run', async () => {
  const denied = harness();
  denied.rec.start({});
  await denied.advance(600);
  denied.fail = 'permission denied';
  await denied.advance(600);
  assert.equal(denied.rec.status().frames, 0);
  assert.match(denied.rec.status().error, /Tab capture failed: permission denied/);
  await assert.rejects(denied.rec.stop(), /permission denied/);
  assert.equal(denied.saved.length, 0);
  denied.fail = null;
  denied.rec.start({});
  await denied.advance(10);
  assert.equal(denied.rec.status().frames, 1, 'a fresh recording starts empty');
  await denied.rec.stop();
  assert.equal(parseAvi(denied.saved[0].bytes).frames, 1);

  const gone = harness();
  gone.rec.start({});
  await gone.advance(600);
  gone.live = false; // tab navigated or run ended between start and stop
  await assert.rejects(gone.rec.stop(), /closed or navigated/);
  assert.equal(gone.saved.length, 0);

  const bad = harness();
  bad.frame = () => jpeg(64, 48, 0, 0xC2); // progressive JPEG is not valid MJPG content
  bad.rec.start({});
  await bad.advance(10);
  await assert.rejects(bad.rec.stop(), /baseline JPEG/);
});

test('dispose drops frames and blocks reuse; bad arguments and paths are rejected without ending a recording', async () => {
  const h = harness();
  assert.throws(() => h.rec.start({ fps: 9 }), { name: 'RangeError' });
  assert.throws(() => h.rec.start({ quality: 5 }), { name: 'RangeError' });
  h.rec.start({});
  assert.throws(() => h.rec.start({}), /already running/);
  await h.advance(10);
  for (const bad of ['/etc/x.avi', '../x.avi', 'a/../b.avi', 'C:\\x.avi', 'a\\b.avi', '']) {
    await assert.rejects(h.rec.stop({ path: bad }), { name: 'TypeError' });
  }
  assert.equal(h.rec.status().frames, 1, 'a rejected path leaves the recording running');
  const pending = h.rec.stop({ path: 'artifacts/ok.avi' });
  assert.equal(await pending, 'artifacts/ok.avi');

  const d = harness();
  d.rec.start({});
  await d.advance(10);
  d.rec.dispose();
  assert.equal(d.rec.status().frames, 0);
  await assert.rejects(d.rec.stop(), /No tab recording/);
  assert.throws(() => d.rec.start({}), /disposed/);
  await d.advance(5000);
  assert.equal(d.captures, 1, 'no capture after dispose');
});
