'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const EXT = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const NewTabFast = require(path.join(EXT, 'newtab-fast.js'));
const { createAttention } = require(path.join(EXT, 'attention.js'));
const F = require(path.join(EXT, 'frame-shell.js'));

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

test('newtab.html and CSS drop PretendardVariable preload and heavy AI bundle on newtab', () => {
  const newtabHtml = fs.readFileSync(path.join(EXT, 'newtab.html'), 'utf8');
  assert.ok(!newtabHtml.includes('ai/index.js'), 'newtab.html must not load ai/index.js eagerly');
  assert.ok(!newtabHtml.includes('ai-view.css'), 'newtab.html must not load ai-view.css');
  assert.ok(!newtabHtml.includes('local-search.js'), 'newtab.html must lazy-load local-search.js');
  assert.ok(newtabHtml.includes('newtab-fast.js'), 'newtab.html must load newtab-fast.js');

  for (const cssFile of ['ui.css', 'shell.css']) {
    const css = fs.readFileSync(path.join(EXT, cssFile), 'utf8');
    assert.ok(!css.includes('PretendardVariable.woff2'), `${cssFile} must not reference PretendardVariable.woff2`);
  }
});

test('newtab-fast renders zero-AI shell, switches modes, calls newtabSearch vs one-shot /v1/state, and lazy-loads local search', async () => {
  const doc = D.makeDoc();
  doc.app = doc.createElement('div');
  doc.head = doc.createElement('head');
  doc.body = doc.createElement('body');
  doc.querySelector = () => null;

  const win = {
    location: { assign(u) { calls.navigated.push(u); }, hash: '' },
    open(u) { calls.opened.push(u); },
    crypto: { getRandomValues(arr) { for (let i = 0; i < arr.length; i++) arr[i] = i + 1; return arr; } },
    btoa: (s) => Buffer.from(s, 'binary').toString('base64'),
    addEventListener() {},
    removeEventListener() {},
  };

  const calls = { api: [], commands: [], navigated: [], opened: [], updatedUrls: [] };
  const chrome = {
    runtime: {
      getURL: (p) => `chrome-extension://naru/${p}`,
      sendMessage: (_msg, cb) => cb && cb({ ok: true }),
      onMessage: { addListener() {} },
    },
    tabs: {
      async update({ url }) { calls.updatedUrls.push(url); },
      async create({ url }) { calls.opened.push(url); },
    },
  };

  let rejectNextNavigate = false;
  async function api(method, urlPath) {
    calls.api.push({ method, path: urlPath });
    if (urlPath === '/v1/state?since=0') {
      return {
        status: 200,
        json: {
          ok: true,
          ai: {
            provider: 'openai-codex',
            model: 'gpt-6.2-astra',
            providers: [{ provider: 'openai-codex', available: true, connected: true }],
            agent: { available: true, enabled: false },
            workspace: {
              conversations: [{ id: 'c-chat-1', title: 'Rust 최적화 대화', archived: false, updated_at: 1000 }],
            },
          },
        },
      };
    }
    return { status: 200, json: { ok: true } };
  }
  api.newtabSearch = async ({ text }) => {
    calls.api.push({ method: 'POST', path: '/v1/newtab-search', text });
    return { ok: true, url: `https://search.example/?q=${encodeURIComponent(text)}` };
  };
  api.newtabNavigate = async ({ input, disposition }) => {
    calls.api.push({ method: 'POST', path: '/v1/newtab-navigate', input, disposition });
    if (rejectNextNavigate) {
      rejectNextNavigate = false;
      return { ok: false, error: 'forbidden_surface' };
    }
    return { ok: true };
  };
  api.command = async (cmd) => {
    calls.commands.push(cmd);
    return { ok: true, conversation_id: 'c-fast-1' };
  };

  const ctrl = NewTabFast.mountNewTab(doc, win, chrome, api);
  assert.ok(ctrl, 'mountNewTab returns controller');
  // Never subscribes or hits /v1/state during initial Search mode mount.
  assert.equal(calls.api.length, 0);
  assert.equal(doc.head.children.length, 0);
  assert.equal(doc.body.children.length, 0);

  // Search mode submit: honors host { ok: true, url } without kind field and disposition='current'
  ctrl.input.value = 'rust optimization';
  const form = D.one(doc.app, 'start-form');
  await form.fire('submit');
  assert.equal(calls.api[0].path, '/v1/newtab-search');
  assert.equal(calls.api[1].path, '/v1/newtab-navigate');
  assert.equal(calls.api[1].disposition, 'current');
  assert.match(calls.api[1].input, /rust%20optimization/);

  // Forbidden navigation error from host must NEVER fall back to chrome.tabs.update
  const updatesBefore = calls.updatedUrls.length;
  rejectNextNavigate = true;
  ctrl.input.value = 'file:///blocked';
  await form.fire('submit');
  assert.equal(calls.updatedUrls.length, updatesBefore);

  // Ask mode submit inspects ai.providers[] properly, creates conversation, sends prompt, opens conversation.html
  ctrl.setMode('ask');
  ctrl.input.value = 'Explain CEF Views';
  await form.fire('submit');
  assert.ok(calls.api.some((c) => c.path === '/v1/state?since=0'));
  assert.equal(calls.commands[0].type, 'ai_new_conversation');
  assert.equal(calls.commands[1].type, 'ai_send');
  assert.equal(calls.commands[1].prompt, 'Explain CEF Views');
  assert.equal(calls.updatedUrls.at(-1), 'chrome-extension://naru/conversation.html');

  // Local search assets only injected on demand and populated with workspace conversations
  const lsBtn = D.one(doc.app, 'open-local-search');
  const openPromise = lsBtn.click();
  await flush();
  assert.equal(doc.head.children.length, 1);
  assert.equal(doc.head.children[0].href, 'local-search.css');
  assert.equal(doc.body.children.length, 1);
  assert.equal(doc.body.children[0].src, 'local-search.js');
  let openedLocal = false;
  let capturedChats = [];
  globalThis.NaruLocalSearch = {
    mount: ({ listChats }) => ({
      el: null,
      open: () => {
        capturedChats = listChats();
        openedLocal = true;
      },
      destroy() {},
    }),
  };
  try {
    doc.body.children[0].onload();
    await openPromise;
    assert.equal(openedLocal, true);
    assert.equal(capturedChats.length, 1);
    assert.equal(capturedChats[0].id, 'c-chat-1');
  } finally {
    delete globalThis.NaruLocalSearch;
    ctrl.destroy();
  }
});

test('attention keeps live /v1/state stream closed while idle, wakes on history_request, and unsubscribes when idle', async () => {
  let subscribeCalls = 0;
  let unsubscribeCalls = 0;
  const idleState = {
    ok: true,
    revision: 1,
    ai: { workspace: { active_id: 'c1' }, tasks: { items: [], attention: { approval: false } }, agent: { running: false } },
  };
  const listeners = { alarm: null, message: null };
  const chrome = {
    alarms: { create: async () => {}, onAlarm: { addListener: (fn) => { listeners.alarm = fn; } } },
    notifications: { create: async () => {}, clear: async () => {}, onClicked: { addListener() {} } },
    action: { setBadgeText: async () => {}, setBadgeBackgroundColor: async () => {} },
    runtime: { getURL: (p) => p, onMessage: { addListener: (fn) => { listeners.message = fn; } } },
    windows: { getLastFocused: async () => ({ focused: false, type: 'normal' }) },
    storage: { session: { async get() { return {}; }, async set() {} } },
  };
  async function api() {
    return { status: 200, json: idleState };
  }
  api.command = async () => ({ ok: true });
  api.subscribe = () => {
    subscribeCalls += 1;
    return () => { unsubscribeCalls += 1; };
  };

  const att = createAttention({ chrome, api, log: () => {} });
  att.install();
  await att.start();
  assert.equal(subscribeCalls, 0, 'idle boot must not hold open /v1/state stream');

  await att.onState({
    ok: true,
    revision: 2,
    ai: { workspace: { active_id: 'c1' }, tasks: { items: [], attention: { approval: false } }, agent: { running: false }, history_request: { id: 'hr1' } },
  });
  assert.equal(subscribeCalls, 1, 'history_request must open live stream');
  assert.equal(unsubscribeCalls, 0);

  await att.onState(idleState);
  assert.equal(unsubscribeCalls, 1, 'returning idle must close live stream so SW can suspend');
});

test('frame-shell sidebar exposes 1-click sleep button and lazy /v1/memory-stats preset popover', async () => {
  const apiCalls = [];
  let swept = false;
  let fail = false;
  let reportRam = true;
  globalThis.naruApi = async (method, urlPath, body) => {
    apiCalls.push({ method, path: urlPath, body });
    if (urlPath === '/v1/frame' && body.action === 'sleep_inactive_tabs') {
      if (fail) return { ok: false, status: 503 };
      swept = true;
    }
    if (urlPath === '/v1/memory-stats') {
      return {
        ok: true,
        status: 200,
        json: {
          ok: true,
          process_count: 5,
          private_mb: 118.4,
          private_working_set_mb: reportRam ? (swept ? 62.1 : 103.7) : null,
          working_set_mb: 190.2,
          total_tabs: 6,
          awake_tabs: swept ? 1 : 2,
          sleeping_tabs: swept ? 5 : 4,
          config: { enabled: true, sleep_after_secs: 180, max_awake_tabs: 3, ultra_eco_mode: false },
        },
      };
    }
    return { ok: true, status: 200, json: { ok: true } };
  };
  try {
    const doc = D.makeDoc();
    const sidebar = F.createSidebar(doc, {
      addEventListener() {}, clearTimeout() {},
      setTimeout(fn, ms) { if (ms === 1200) fn(); return 1; },
    }, 9);
    // Constructing sidebar must never poll /v1/memory-stats
    assert.equal(apiCalls.filter((c) => c.path === '/v1/memory-stats').length, 0);

    sidebar.renderFrame({
      revision: 3,
      sleeping_tabs: 4,
      window: {
        window_id: 9,
        is_private: false,
        is_app_window: false,
        tabs: [{ id: 1, title: 'A', url: 'https://a.test', active: true }],
      },
    });
    const sleepBadge = D.one(sidebar.el, 'frame-memory-sleep-count');
    assert.equal(sleepBadge.textContent, '4');

    const sweepBtn = D.one(sidebar.el, 'frame-memory-sweep');
    const result = D.one(sidebar.el, 'frame-memory-result');
    await sweepBtn.click();
    assert.ok(apiCalls.some((c) => c.path === '/v1/frame' && c.body.action === 'sleep_inactive_tabs'));
    assert.match(result.textContent, /1개 탭 절전 · RAM 42 MB 감소/);
    assert.equal(sweepBtn.disabled, false);

    const presetBtn = D.one(sidebar.el, 'frame-memory-preset-btn');
    await presetBtn.click();
    await flush();
    assert.equal(apiCalls.filter((c) => c.method === 'GET' && c.path === '/v1/memory-stats').length, 3);
    const summary = D.one(sidebar.el, 'frame-memory-summary');
    assert.match(summary.textContent, /전용 RAM 62\.1 MB\n커밋 118\.4 MB/);
    await sweepBtn.click();
    assert.match(result.textContent, /없습니다/);
    reportRam = false;
    swept = false;
    await sweepBtn.click();
    assert.equal(result.textContent, '1개 탭 절전');
    assert.doesNotMatch(summary.textContent, /RAM/);
    fail = true;
    await sweepBtn.click();
    assert.match(result.textContent, /못했습니다/);
    assert.equal(sweepBtn.disabled, false);
  } finally {
    delete globalThis.naruApi;
  }
});
