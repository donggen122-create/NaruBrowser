'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const { createNaruApi } = require(path.join(ext, 'naru-api.js'));
const V = require(path.join(ext, 'ai-view.js'));
const P = require(path.join(ext, 'pages.js'));

const flush = () => new Promise((resolve) => setImmediate(resolve));

function mount(name, { reply, ai = D.sampleAi() } = {}) {
  const doc = D.makeDoc();
  const api = D.fakeApi(reply);
  const chrome = D.fakeChrome();
  const win = D.fakeWin();
  const page = P.PAGES[name]({ doc, win, chrome, api });
  if (ai) api.push(ai);
  return { doc, api, chrome, win, page, root: doc.app };
}

// ---- naru-api -------------------------------------------------------------------------

function jsonResponse(status, body) {
  return { status, text: async () => (typeof body === 'string' ? body : JSON.stringify(body)) };
}

test('command posts JSON to /v1/command and normalizes replies', async () => {
  const calls = [];
  const replies = [jsonResponse(200, { ok: true, revision: 4 }), jsonResponse(200, { ok: false, error: '계정이 연결되어 있지 않습니다.', revision: 5 }), jsonResponse(400, { ok: false, error: 'bad_command' }), jsonResponse(403, 'no')];
  const api = createNaruApi({ fetch: async (url, init) => { calls.push([url, init]); return replies.shift(); } });
  assert.deepEqual(await api.command({ type: 'ai_status' }), { ok: true, error: '', revision: 4 });
  assert.equal(calls[0][0], 'https://naru-api.localhost/v1/command');
  assert.equal(calls[0][1].method, 'POST');
  assert.deepEqual(JSON.parse(calls[0][1].body), { type: 'ai_status' });
  const failed = await api.command({ type: 'ai_cancel' });
  assert.equal(failed.ok, false); assert.equal(failed.error, '계정이 연결되어 있지 않습니다.'); assert.equal(failed.revision, 5);
  const bad = await api.command({ type: 'x' });
  assert.equal(bad.ok, false); assert.match(bad.error, /형식/);
  assert.equal((await api.command({ type: 'x' })).ok, false);
  const down = createNaruApi({ fetch: async () => { throw new Error('offline'); } });
  const lost = await down.command({ type: 'ai_status' });
  assert.equal(lost.ok, false); assert.match(lost.error, /offline/);
});

test('subscribe long-polls with the last revision and backs off 1s to 10s on failure', async () => {
  const urls = []; const sleeps = []; const states = []; const conns = [];
  let unsubscribe;
  const script = [
    () => jsonResponse(200, { ok: true, revision: 3, ai: { a: 1 } }),
    () => jsonResponse(200, { ok: true, revision: 3, ai: { a: 1 } }), // timeout: same revision, not re-reported
    () => { throw new Error('down'); },
    () => jsonResponse(500, 'err'),
    () => { throw new Error('down'); },
    () => { throw new Error('down'); },
    () => { throw new Error('down'); },
    () => { throw new Error('down'); },
    () => jsonResponse(200, { ok: true, revision: 9, ai: { a: 2 } }),
    () => { unsubscribe(); return jsonResponse(200, { ok: true, revision: 9, ai: {} }); },
  ];
  const api = createNaruApi({
    fetch: async (url) => { urls.push(url); return script.shift()(); },
    sleep: async (ms) => { sleeps.push(ms); },
  });
  unsubscribe = api.subscribe((json) => states.push(json.revision), (ok) => conns.push(ok));
  for (let i = 0; i < 40; i += 1) await flush();
  assert.deepEqual(sleeps, [1000, 2000, 4000, 8000, 10000, 10000]);
  assert.deepEqual(states, [3, 9]);
  assert.deepEqual(conns, [true, false, true]);
  assert.deepEqual(urls.slice(0, 3).map((u) => u.split('?')[1]), ['since=0', 'since=3', 'since=3']);
  assert.equal(urls[8].split('?')[1], 'since=3');
  assert.equal(urls[9].split('?')[1], 'since=9');
  assert.equal(urls.length, 10);
});

test('unsubscribe aborts only the pending state read, not commands', async () => {
  const signals = [];
  const api = createNaruApi({
    fetch: (url, init) => new Promise((resolve, reject) => {
      signals.push({ url, signal: init.signal });
      if (init.signal) init.signal.addEventListener('abort', () => reject(new Error('aborted')));
      if (url.endsWith('/v1/command')) resolve(jsonResponse(200, { ok: true, revision: 1 }));
    }),
    sleep: async () => {},
  });
  const conns = [];
  const unsubscribe = api.subscribe(() => {}, (ok) => conns.push(ok));
  await flush();
  const reply = await api.command({ type: 'ai_status' });
  assert.equal(reply.ok, true);
  assert.equal(signals[1].signal, undefined, 'command carries no signal');
  assert.equal(signals[0].signal.aborted, false);
  unsubscribe();
  assert.equal(signals[0].signal.aborted, true);
  for (let i = 0; i < 5; i += 1) await flush();
  assert.deepEqual(conns, [], 'abort is not reported as an outage');
  assert.equal(signals.length, 2, 'no further polling');
});
