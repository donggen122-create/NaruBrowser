'use strict';
// The search of the browsing history a run waits for (docs/CEF_R12_TOOLS.md 3): history-bridge.js
// and where it is hooked in (the service worker through attention.js, the conversation page and
// the side panel through their controller).
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const B = require(path.join(ext, 'history-bridge.js'));
const P = require(path.join(ext, 'pages.js'));
const V = require(path.join(ext, 'ai-view.js'));
const { createAttention } = require(path.join(ext, 'attention.js'));

const flush = () => new Promise((resolve) => setImmediate(resolve));

const request = (over = {}) => ({ id: 'h1', queries: ['나루'], from_ms: null, to_ms: null, domain: null, limit: 20, ...over });
const stateOf = (req) => ({ ok: true, revision: 1, ai: req === undefined ? {} : { history_request: req } });
const visit = (url, title, last, count = 1) => ({ id: 'x', url, title, lastVisitTime: last, visitCount: count, typedCount: 0 });

// A chrome whose history answers from a table by search text; every call is written down.
function fakeHistory(table = {}) {
  const calls = [];
  const chrome = {
    history: {
      search: async (query) => {
        calls.push(query);
        const answer = table[query.text];
        if (answer instanceof Error) throw answer;
        return answer || [];
      },
    },
  };
  return { chrome, calls };
}

function fakeApi() {
  const commands = [];
  const api = async () => ({ status: 200, json: null });
  api.command = async (cmd) => { commands.push(cmd); return { ok: true, error: '', revision: 1 }; };
  return { api, commands };
}

function bridge(table) {
  const h = fakeHistory(table);
  const a = fakeApi();
  const b = B.createHistoryBridge({ chrome: h.chrome, api: a.api, log: () => {} });
  return { ...h, ...a, b };
}

// ---- answering ---------------------------------------------------------------------------

test('a request is answered once per id: the state is published again with the same request', async () => {
  const t = bridge({ 나루: [visit('https://example.com/a', '나루 문서', 5000, 3)] });
  await t.b.onState(stateOf(request()));
  await t.b.onState(stateOf(request()));
  await t.b.onState(stateOf(request()));
  assert.equal(t.calls.length, 1);
  assert.deepEqual(t.commands, [{
    type: 'ai_history_result', id: 'h1',
    results: [{ url: 'https://example.com/a', title: '나루 문서', last_visit_ms: 5000, visit_count: 3 }],
  }]);
  // Another id is another request; a state without a request does nothing.
  await t.b.onState(stateOf(request({ id: 'h2' })));
  await t.b.onState(stateOf());
  await t.b.onState(null);
  await t.b.onState({ ok: true });
  assert.equal(t.commands.length, 2);
  assert.equal(t.commands[1].id, 'h2');
  // The first one is not answered again once the second was.
  await t.b.onState(stateOf(request()));
  assert.equal(t.commands.length, 2);
});

test('the search has no start time of 24 hours: from 0 and to the end given, with the text of every query', async () => {
  const t = bridge();
  await t.b.onState(stateOf(request({ queries: ['a', 'b'], limit: 7 })));
  assert.deepEqual(t.calls, [
    { startTime: 0, maxResults: 14, text: 'a' },
    { startTime: 0, maxResults: 14, text: 'b' },
  ]);
  const u = bridge();
  await u.b.onState(stateOf(request({ queries: ['a'], from_ms: 1000, to_ms: 9000, limit: 50 })));
  assert.deepEqual(u.calls, [{ startTime: 1000, endTime: 9000, maxResults: 100, text: 'a' }]);
  // With a domain most of what is found is thrown away again, so it looks further.
  const v = bridge();
  await v.b.onState(stateOf(request({ domain: 'example.com', limit: 5 })));
  assert.equal(v.calls[0].maxResults, 1000);
});

test('the results of the queries are merged by address: newest visit, most visits, the title that is there', async () => {
  const t = bridge({
    a: [visit('https://example.com/1', '', 100, 2), visit('https://example.com/2', 'Two', 300, 1)],
    b: [visit('https://example.com/1', 'One', 200, 5), visit('https://example.com/3', 'Three', 300, 1), visit('https://example.com/2', 'Two!', 50, 9)],
  });
  await t.b.onState(stateOf(request({ queries: ['a', 'b'] })));
  assert.deepEqual(t.commands[0].results, [
    // Equal times: by address.
    { url: 'https://example.com/2', title: 'Two', last_visit_ms: 300, visit_count: 9 },
    { url: 'https://example.com/3', title: 'Three', last_visit_ms: 300, visit_count: 1 },
    { url: 'https://example.com/1', title: 'One', last_visit_ms: 200, visit_count: 5 },
  ]);
});

test('the domain keeps the host and its subdomains; only http and https stay; at most twice the limit, newest first', async () => {
  const items = [
    visit('https://example.com/a', 'a', 10), visit('https://news.Example.com/b', 'b', 20), visit('https://badexample.com/c', 'c', 30),
    visit('https://example.com.evil.net/d', 'd', 40), visit('https://other.org/?x=example.com', 'e', 50),
    visit('chrome://history', 'h', 60), visit('javascript:alert(1)', 'j', 70), visit('file:///C:/a.txt', 'f', 80), visit('not an address', 'n', 90),
    { url: 'https://example.com/no-time', title: 'x' }, { title: 'no url', lastVisitTime: 5 }, null, 'text',
  ];
  const t = bridge({ 나루: items });
  await t.b.onState(stateOf(request({ domain: 'example.com' })));
  assert.deepEqual(t.commands[0].results.map((r) => r.url), ['https://news.Example.com/b', 'https://example.com/a']);
  // Without a domain every web address stays, up to 2 x limit.
  const many = Array.from({ length: 30 }, (_, n) => visit(`https://e.example/${n}`, 't', 1000 + n));
  const u = bridge({ 나루: many });
  await u.b.onState(stateOf(request({ limit: 5 })));
  assert.equal(u.commands[0].results.length, 10);
  assert.equal(u.commands[0].results[0].url, 'https://e.example/29');
  assert.equal(u.commands[0].results[9].url, 'https://e.example/20');
});

test('a failing search is answered with an error, never thrown', async () => {
  const t = bridge({ 나루: new Error('history is off\nfor now') });
  await t.b.onState(stateOf(request()));
  assert.deepEqual(t.commands, [{ type: 'ai_history_result', id: 'h1', error: 'history is off for now' }]);
  // One query of several fails: the whole answer is the error.
  const u = bridge({ a: [visit('https://example.com/', 'x', 1)], b: new Error('boom') });
  await u.b.onState(stateOf(request({ queries: ['a', 'b'] })));
  assert.deepEqual(u.commands, [{ type: 'ai_history_result', id: 'h1', error: 'boom' }]);
  // A long reason is cut.
  const v = bridge({ 나루: new Error('x'.repeat(500)) });
  await v.b.onState(stateOf(request()));
  assert.equal(v.commands[0].error.length, 200);
  // No `chrome.history` at all.
  const a = fakeApi();
  const w = B.createHistoryBridge({ chrome: {}, api: a.api, log: () => {} });
  await w.onState(stateOf(request()));
  assert.equal(a.commands.length, 1);
  assert.equal(a.commands[0].id, 'h1');
  assert.equal(typeof a.commands[0].error, 'string');
  assert.ok(a.commands[0].error.length > 0);
});

test('a request that is not well formed is answered with an error so that it does not hold the queue', async () => {
  for (const bad of [
    request({ queries: [] }), request({ queries: 'a' }), request({ queries: ['a', 'b', 'c', 'd', 'e', 'f'] }), request({ queries: [' '] }),
    request({ limit: 0 }), request({ limit: 51 }), request({ limit: '5' }), request({ limit: 1.5 }),
  ]) {
    const t = bridge();
    await t.b.onState(stateOf(bad));
    assert.equal(t.calls.length, 0, JSON.stringify(bad));
    assert.deepEqual(t.commands, [{ type: 'ai_history_result', id: 'h1', error: 'bad request' }], JSON.stringify(bad));
  }
  // Without an id there is nothing to answer.
  const t = bridge();
  await t.b.onState(stateOf({ queries: ['a'], limit: 5 }));
  await t.b.onState(stateOf({ id: '', queries: ['a'], limit: 5 }));
  assert.equal(t.commands.length, 0);
});

test('a command that fails to go out does not throw; the answer is not repeated for the same id', async () => {
  const h = fakeHistory();
  let calls = 0;
  const api = async () => ({ status: 200, json: null });
  api.command = async () => { calls += 1; throw new Error('offline'); };
  const b = B.createHistoryBridge({ chrome: h.chrome, api, log: () => {} });
  assert.equal(await b.onState(stateOf(request())), null);
  await b.onState(stateOf(request()));
  assert.equal(calls, 1);
});

// ---- the service worker: attention.js hands every state to the bridge -------------------------------

function attentionWith(tap) {
  const chrome = {
    runtime: { getURL: (p) => `chrome-extension://naru/${p}`, onMessage: { addListener() {} } },
    action: { setBadgeText: async () => {}, setBadgeBackgroundColor: async () => {} },
    notifications: { create: async () => {}, clear: async () => {}, onClicked: { addListener() {} } },
    alarms: { create: async () => {}, onAlarm: { addListener() {} } },
    windows: { getLastFocused: async () => ({ id: 1, focused: true, tabs: [] }), update: async () => {} },
    tabs: { query: async () => [], update: async () => {}, create: async () => ({}) },
    storage: { session: { get: async () => ({}), set: async () => {} } },
  };
  const api = async () => ({ status: 200, json: null });
  api.command = async () => ({ ok: true, error: '', revision: 1 });
  const a = createAttention({ chrome, api, log: () => {}, tap });
  a.install();
  return a;
}

test('attention.js gives every state to the tap and a failing tap does not disturb its own decisions', async () => {
  const seen = [];
  const a = attentionWith((json) => { seen.push(json); });
  const json = stateOf(request());
  await a.onState(json);
  assert.deepEqual(seen, [json]);
  for (const tap of [() => { throw new Error('sync'); }, async () => { throw new Error('async'); }]) {
    const b = attentionWith(tap);
    await b.onState(stateOf(request()));
    await flush();
    // The decisions still run: a second state is evaluated without a failure.
    await b.onState(stateOf());
  }
  // Without a tap nothing changes.
  await attentionWith(null).onState(stateOf());
});

test('the service worker answers from the state its attention gets: the bridge is the tap', async () => {
  const t = bridge({ 나루: [visit('https://example.com/a', 'A', 5)] });
  const a = attentionWith(t.b.onState);
  await a.onState(stateOf(request({ id: 'sw1' })));
  await flush();
  assert.equal(t.commands.length, 1);
  assert.equal(t.commands[0].id, 'sw1');
  // background.js loads the bridge before attention and wires it as the tap.
  const bg = fs.readFileSync(path.join(ext, 'background.js'), 'utf8');
  const imports = [...bg.matchAll(/^\s*importScripts\(([^)]*)\);/gm)]
    .flatMap(([, args]) => [...args.matchAll(/["']([^"']+)["']/g)].map(([, script]) => script));
  assert.deepEqual(imports.filter((script) => script === 'history-bridge.js' || script === 'attention.js'),
    ['history-bridge.js', 'attention.js']);
  const bridgeCreation = bg.match(/const historyBridge = NaruHistoryBridge\.createHistoryBridge\(\{ chrome, api: naruApi \}\);/);
  const attention = bg.match(/NaruAttention\.createAttention\(\{ chrome, api: naruApi, tap: historyBridge\.onState \}\)/);
  assert.ok(bridgeCreation && attention && bridgeCreation.index < attention.index,
    'attention is created with the initialized bridge as its tap');
});

// ---- the pages: the controller hands every state to the bridge ---------------------------------

function mountPage(name, hash = '') {
  const doc = D.makeDoc();
  const api = D.fakeApi();
  const h = fakeHistory({ 나루: [visit('https://example.com/p', 'P', 7)] });
  const chrome = { ...D.fakeChrome(), ...h.chrome };
  const win = D.fakeWin();
  win.location.hash = hash;
  P.PAGES[name]({ doc, win, chrome, api });
  api.commands.length = 0;
  return { api, calls: h.calls, root: doc.app };
}

test('conversation, the side panel and mini chat answer a request once', async () => {
  for (const name of ['conversation', 'sidepanel', 'minichat']) {
    const t = mountPage(name);
    t.api.push(D.sampleAi({ history_request: request({ id: `p-${name}` }) }), 2);
    await flush();
    const answers = t.api.commands.filter((c) => c.type === 'ai_history_result');
    assert.equal(answers.length, 1, name);
    assert.equal(answers[0].id, `p-${name}`);
    assert.deepEqual(answers[0].results, [{ url: 'https://example.com/p', title: 'P', last_visit_ms: 7, visit_count: 1 }]);
    // The same request in the next state is not answered again.
    t.api.push(D.sampleAi({ history_request: request({ id: `p-${name}` }), running: true }), 3);
    await flush();
    assert.equal(t.api.commands.filter((c) => c.type === 'ai_history_result').length, 1, name);
    assert.equal(t.calls.length, 1, name);
  }
});

test('new tab, tasks, routines and a developer session receive state without answering history requests', async () => {
  for (const [name, hash] of [['newtab', ''], ['tasks', ''], ['routines', ''], ['conversation', '#naru-session=c2']]) {
    const t = mountPage(name, hash);
    assert.ok(t.api.subscribers.size > 0, name);
    t.api.push(D.sampleAi({ history_request: request() }), 2);
    await flush();
    if (hash) D.one(t.root, 'cli-session-status');
    assert.deepEqual(t.calls, [], name);
    assert.equal(t.api.commands.filter((c) => c.type === 'ai_history_result').length, 0, name);
  }
});

test('General opens without a subscription and Models never answers the history request it receives', async () => {
  const api = D.fakeApi();
  const h = fakeHistory({ 나루: [visit('https://example.com/p', 'P', 7)] });
  const f = D.mountSettings({ hash: '#general', api, chrome: { ...D.fakeChrome(), ...h.chrome } });
  assert.ok(D.all(f.root, (node) => node.getAttribute('data-settings-row') === 'default-search-engine').length);
  assert.equal(api.subscribers.size, 0);
  assert.deepEqual(h.calls, []);
  assert.equal(api.commands.filter((c) => c.type === 'ai_history_result').length, 0);

  await f.win.setHash('models');
  assert.equal(api.subscribers.size, 1);
  const connect = D.one(f.root, 'connect-openai-codex');
  assert.equal(connect.hidden, false);
  api.push(D.sampleAi({ history_request: request() }), 2);
  await flush();
  assert.equal(connect.hidden, true, 'the provider consumed the state with the history request');
  assert.deepEqual(h.calls, []);
  assert.equal(api.commands.filter((c) => c.type === 'ai_history_result').length, 0);
  f.page.dispose();
  assert.equal(api.subscribers.size, 0);
});

test('the controller hands the raw state to its tap and a failing tap does not stop the view', () => {
  const api = D.fakeApi();
  const raw = [];
  const ctrl = V.createController({ api, onState: (json) => { raw.push(json); throw new Error('tap'); } });
  ctrl.start();
  let renders = 0;
  ctrl.onChange(() => { renders += 1; });
  api.push(D.sampleAi({ history_request: request() }), 2);
  assert.equal(raw.length, 1);
  assert.equal(raw[0].ai.history_request.id, 'h1');
  assert.equal(raw[0].revision, 2);
  assert.ok(renders >= 1);
  assert.equal(ctrl.snapshot().loaded, true);
});

test('the pages that answer load the bridge before pages.js', () => {
  for (const file of ['conversation.html', 'sidepanel.html']) {
    const html = fs.readFileSync(path.join(ext, file), 'utf8');
    const bridgeAt = html.indexOf('<script src="history-bridge.js"></script>');
    assert.ok(bridgeAt > 0, file);
    assert.ok(bridgeAt < html.indexOf('<script src="pages.js" defer></script>'), file);
  }
  assert.deepEqual(JSON.parse(fs.readFileSync(path.join(ext, 'manifest.json'), 'utf8')).permissions.includes('history'), true);
});
