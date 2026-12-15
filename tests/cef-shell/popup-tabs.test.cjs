'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const { readFileSync } = require('node:fs');
const vm = require('node:vm');

const { createPopupTabs } = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'popup-tabs.js'));

// Two windows: 1 holds the opener (tab 10 at index 2), 2 is the one CEF made for the popup (tab 20).
function fakeChrome({ popupWindowTabs = [20], popupType = 'normal', popupIncognito = false, frontTab = 10 } = {}) {
  const calls = [];
  const tabs = {
    10: { id: 10, windowId: 1, index: 2, incognito: false },
    20: { id: 20, windowId: 2, index: 0, incognito: popupIncognito },
    30: { id: 30, windowId: 1, index: 3, incognito: false },
  };
  const windows = {
    1: { id: 1, type: 'normal', tabs: [{ id: 11 }, { id: 12, active: frontTab === 12 }, { ...tabs[10], active: frontTab === 10 }, tabs[30]] },
    2: { id: 2, type: popupType, tabs: popupWindowTabs.map(id => ({ id })) },
  };
  let listener = null;
  return {
    calls,
    fire: details => listener(details),
    chrome: {
      tabs: {
        get: async id => tabs[id],
        move: async (id, where) => { calls.push(['move', id, where]); },
        update: async (id, props) => { calls.push(['tab', id, props]); },
      },
      windows: {
        get: async id => windows[id],
        update: async (id, props) => { calls.push(['window', id, props]); },
      },
      webNavigation: { onCreatedNavigationTarget: { addListener: fn => { listener = fn; } } },
    },
  };
}

const apiAnswering = (disposition, seen = []) => async (method, route, body) => {
  seen.push([method, route, body]);
  return { status: 200, json: { disposition } };
};

const DETAILS = { sourceTabId: 10, tabId: 20, url: 'https://b.example/' };

test('a foreground tab request moves next to its opener and is shown', async () => {
  const fake = fakeChrome();
  const seen = [];
  const result = await createPopupTabs({ chrome: fake.chrome, api: apiAnswering('foreground_tab', seen) }).onTarget(DETAILS);
  assert.deepEqual(result, { moved: true, intent: 'foreground_tab' });
  assert.deepEqual(seen, [['POST', '/v1/popup-intent', { url: 'https://b.example/' }]]);
  assert.deepEqual(fake.calls, [
    ['move', 20, { windowId: 1, index: 3 }],
    ['tab', 20, { active: true }],
    ['window', 1, { focused: true }],
  ]);
});

test('a background tab request moves but the opener stays in front', async () => {
  const fake = fakeChrome();
  const result = await createPopupTabs({ chrome: fake.chrome, api: apiAnswering('background_tab') }).onTarget(DETAILS);
  assert.equal(result.moved, true);
  assert.deepEqual(fake.calls, [['move', 20, { windowId: 1, index: 3 }], ['tab', 10, { active: true }]]);
});

test('a tab the agent opened moves next to its opener and what the user had in front stays in front', async () => {
  // The agent works in tab 10 in the background; the user is on tab 12.
  const fake = fakeChrome({ frontTab: 12 });
  const result = await createPopupTabs({ chrome: fake.chrome, api: apiAnswering('agent_tab') }).onTarget(DETAILS);
  assert.deepEqual(result, { moved: true, intent: 'agent_tab' });
  // Neither the new tab nor the opener is shown, and no window is brought forward.
  assert.deepEqual(fake.calls, [['move', 20, { windowId: 1, index: 3 }], ['tab', 12, { active: true }]]);

  // The user is watching the tab the agent works in: it stays in front.
  const watched = fakeChrome({ frontTab: 10 });
  await createPopupTabs({ chrome: watched.chrome, api: apiAnswering('agent_tab') }).onTarget(DETAILS);
  assert.deepEqual(watched.calls, [['move', 20, { windowId: 1, index: 3 }], ['tab', 10, { active: true }]]);

  // A real popup of an agent tab is a window of its own and is left alone.
  const popup = fakeChrome({ popupType: 'popup' });
  const kept = await createPopupTabs({ chrome: popup.chrome, api: apiAnswering('agent_tab') }).onTarget(DETAILS);
  assert.deepEqual(kept, { moved: false, reason: 'window', intent: 'agent_tab' });
  assert.deepEqual(popup.calls, []);
});

test('real popups, new windows and unknown requests stay windows', async () => {
  for (const intent of ['popup', 'window', 'other', 'unknown']) {
    const fake = fakeChrome();
    const result = await createPopupTabs({ chrome: fake.chrome, api: apiAnswering(intent) }).onTarget(DETAILS);
    assert.deepEqual(result, { moved: false, reason: 'intent', intent }, intent);
    assert.deepEqual(fake.calls, []);
  }
});

test('a host failure leaves the window alone', async () => {
  const fake = fakeChrome();
  const api = async () => { throw new Error('host gone'); };
  const result = await createPopupTabs({ chrome: fake.chrome, api }).onTarget(DETAILS);
  assert.equal(result.moved, false);
  assert.deepEqual(fake.calls, []);
});

test('never takes a tab out of a window with other tabs, a non-normal window or another profile', async () => {
  for (const [options, reason] of [
    [{ popupWindowTabs: [20, 21] }, 'window'],
    [{ popupType: 'popup' }, 'window'],
    [{ popupIncognito: true }, 'profile'],
  ]) {
    const fake = fakeChrome(options);
    const result = await createPopupTabs({ chrome: fake.chrome, api: apiAnswering('foreground_tab') }).onTarget(DETAILS);
    assert.deepEqual(result, { moved: false, reason, intent: 'foreground_tab' });
    assert.deepEqual(fake.calls, []);
  }
});

test('malformed details and same-window targets do nothing', async () => {
  const fake = fakeChrome();
  const tabs = createPopupTabs({ chrome: fake.chrome, api: apiAnswering('foreground_tab') });
  assert.equal((await tabs.onTarget({ sourceTabId: 10 })).reason, 'details');
  assert.equal((await tabs.onTarget({ sourceTabId: 10, tabId: 30, url: 'https://c.example/' })).reason, 'same-window');
  assert.deepEqual(fake.calls, []);
});

test('install listens to webNavigation and reports failures without throwing', async () => {
  const fake = fakeChrome();
  const logged = [];
  fake.chrome.tabs.move = async () => { throw new Error('move refused'); };
  createPopupTabs({ chrome: fake.chrome, api: apiAnswering('foreground_tab'), log: (...args) => logged.push(args) }).install();
  fake.fire(DETAILS);
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(logged.length, 1);
  assert.equal(logged[0][0], 'naru popup tab failed');
});

const extension = path.join(__dirname, '../../cef-host/extension');
const extensionUrl = 'chrome-extension://naru/';
const openMessage = { type: 'naru:mini-chat-open' };
const ordinarySender = { id: 'naru', url: extensionUrl + 'sidepanel.html', tab: { windowId: 1 } };
const settled = () => new Promise((resolve) => setImmediate(resolve));

function startWorker(open, { lastFocused = 1 } = {}) {
  let onCommand;
  let onMessage;
  const warnings = [];
  const windowCalls = [];
  const noop = () => ({ install() {}, start() {}, run() {} });
  const event = { addListener() {} };
  const windows = new Map([
    [1, { id: 1, type: 'normal' }], [2, { id: 2, type: 'normal', incognito: true }], [3, { id: 3, type: 'popup' }],
  ]);
  const context = vm.createContext({
    location: { pathname: '/background.js' },
    console: { warn: (...args) => warnings.push(args) },
    navigator: {},
    chrome: {
      runtime: {
        id: 'naru', getURL: (name) => extensionUrl + name, onInstalled: event, onStartup: event,
        onMessage: { addListener(fn) { onMessage = fn; } },
      },
      commands: { onCommand: { addListener(fn) { onCommand = fn; } } },
      windows: {
        async get(id) { return windows.get(id); },
        async getLastFocused() { return windows.get(lastFocused); },
        async getAll() { windowCalls.push('getAll'); return []; },
        async create() { windowCalls.push('create'); },
        async update() { windowCalls.push('update'); },
      },
      tabs: { onCreated: event, onUpdated: event },
      webNavigation: { onCreatedNavigationTarget: event },
      sidePanel: { async setPanelBehavior() {} },
    },
    async fetch(url, init) {
      if (url === 'https://naru-api.localhost/v1/ready') return { status: 200, text: async () => '{"ok":true}' };
      assert.equal(url, 'https://naru-api.localhost/v1/mini-popup-open');
      assert.equal(init.method, 'POST');
      assert.equal(init.body, '{}');
      assert.equal(init.headers['content-type'], 'application/json');
      const reply = await open();
      return { status: reply.status ?? 200, text: async () => JSON.stringify({ ok: reply.ok }) };
    },
    importScripts(...names) {
      if (names.includes('naru-api.js')) {
        vm.runInContext(readFileSync(path.join(extension, 'naru-api.js'), 'utf8'), context);
      }
    },
    NaruPopupTabs: { createPopupTabs: noop }, NaruHistoryBridge: { createHistoryBridge: noop },
    NaruAttention: { createAttention: noop }, NaruImport: { createImporter: noop },
    NaruPrivacyFilter: { create: noop }, NaruContextActivity: { install() {} },
    NaruAutoSync: { install() {} }, NaruActivityDraft: { install() {} },
  });
  vm.runInContext(readFileSync(path.join(extension, 'background.js'), 'utf8'), context);
  return {
    fire(tab) { onCommand('open-mini-chat', tab); },
    open(sender = ordinarySender) {
      return new Promise((resolve) => {
        if (!onMessage(openMessage, sender, (reply) => resolve(reply.ok))) resolve('refused');
      });
    },
    warnings,
    windowCalls,
  };
}

test('the worker posts one concurrent native open request and native ownership survives a worker restart', async () => {
  const nativeCalls = [];
  let nativePopup = null;
  let complete;
  const nativeOpen = async () => {
    nativeCalls.push(nativePopup ? 'focus' : 'create');
    if (!nativePopup) {
      await new Promise((resolve) => { complete = resolve; });
      nativePopup = { draft: '보내지 않은 초안' };
    }
    return { ok: true };
  };
  const first = startWorker(nativeOpen);
  first.fire(ordinarySender.tab);
  first.fire();
  const message = first.open();
  await settled();
  assert.deepEqual(nativeCalls, ['create']);
  complete();
  assert.equal(await message, true);

  const restarted = startWorker(nativeOpen);
  assert.equal(await restarted.open(), true);
  assert.deepEqual(nativeCalls, ['create', 'focus']);
  assert.equal(nativePopup.draft, '보내지 않은 초안');
  assert.deepEqual([...first.windowCalls, ...restarted.windowCalls], []);
  assert.deepEqual([...first.warnings, ...restarted.warnings], []);
});

test('the worker blocks private and closed requesters before delegation and respects native refusal', async () => {
  let requests = 0;
  const refused = async () => { requests++; return { ok: false }; };
  const worker = startWorker(refused);
  for (const tab of [{ windowId: 1, incognito: true }, { windowId: 2 }, { windowId: 3 }, { windowId: 99 }]) {
    worker.fire(tab);
  }
  startWorker(refused, { lastFocused: 2 }).fire();
  assert.equal(await worker.open({ ...ordinarySender, id: 'other' }), 'refused');
  assert.equal(await worker.open({ ...ordinarySender, url: 'https://example.test/' }), 'refused');
  assert.equal(await worker.open({ ...ordinarySender, tab: { windowId: 2 } }), false);
  assert.equal(await worker.open({ ...ordinarySender, tab: { windowId: 99 } }), false);
  assert.equal(requests, 0);
  assert.equal(await worker.open(), false);
  assert.equal(requests, 1);
  assert.deepEqual(worker.windowCalls, []);

  const denied = startWorker(async () => ({ status: 403, ok: true }));
  assert.equal(await denied.open(), false);
  assert.deepEqual(denied.windowCalls, []);
});
