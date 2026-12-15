'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const { createNaruApi } = require(path.join(ext, 'naru-api.js'));

const flush = () => new Promise((resolve) => setImmediate(resolve));

function mount(name, { reply, ai = D.sampleAi() } = {}) {
  const doc = D.makeDoc();
  const api = D.fakeApi(reply);
  const chrome = D.fakeChrome();
  const win = D.fakeWin();
  const page = P.PAGES[name]({ doc, win, chrome, api });
  // Every page asks the host for provider status once on start; the tests below
  // look only at what the user's actions send.
  assert.deepEqual(api.commands, [{ type: 'ai_status' }], `${name} sends ai_status on start`);
  api.commands.length = 0;
  if (ai) api.push(ai);
  return { doc, api, chrome, win, page, root: doc.app };
}

const heading = (root) => D.all(root, (node) => node.tagName === 'H1')[0]?.textContent;
const byAttr = (root, name, value) => D.all(root, (node) => node.getAttribute(name) === value);
const settingRow = (root, id) => byAttr(root, 'data-settings-row', id)[0];
const pressSetting = (root, id, extra = {}) =>
  D.all(settingRow(root, id), (node) => node.tagName === 'BUTTON')[0].fire('click', { isTrusted: true, ...extra });

test('settings opens General immediately for empty, explicit, and unknown hashes without subscribing to AI', async () => {
  for (const hash of ['', '#general', '#unknown']) {
    const api = D.fakeApi((command) => {
      if (command.type === 'ai_status') throw new Error('agent offline');
      return { ok: false };
    });
    const f = D.mountSettings({ hash, api });
    assert.equal(heading(f.root), '기본 및 시작');
    assert.ok(settingRow(f.root, 'default-search-engine'));
    assert.deepEqual(api.commands, []);
    assert.equal(api.onState, null);
    assert.equal(api.subscribers.size, 0);
    await flush();
    assert.equal(heading(f.root), '기본 및 시작');
    assert.equal(api.subscribers.size, 0);
    assert.equal(f.replaced.length, 0);
    assert.equal(D.all(f.root, (node) => node.tagName === 'MAIN').length, 1);
    assert.deepEqual(D.all(f.root, (node) => node.className === 'settings-rail-heading').map(D.text),
      ['시작과 화면', '정보 보호', 'AI와 대화', '작업과 기억', '도구 연결']);
    assert.equal(D.byRole(f.root, 'open-tasks').length, 0);
    f.page.dispose();
  }
});

test('Agents mounts its chat controls without an AI state subscription', async () => {
  const f = D.mountSettings({ hash: '#agents' });
  await flush();
  assert.ok(settingRow(f.root, 'tab-change-chat'));
  assert.equal(f.api.subscribers.size, 0);
  f.page.dispose();
});

test('fakeApi delivers to each subscriber and releases only the subscription that stops', () => {
  const api = D.fakeApi();
  const first = [], second = [], connections = [];
  const receiveState = (state) => second.push(state);
  const receiveConnection = (connected) => connections.push(connected);
  const stopFirst = api.subscribe((state) => first.push(state), receiveConnection);
  const stopSecond = api.subscribe(receiveState);
  const ai = D.sampleAi();

  assert.equal(api.subscribers.size, 2);
  assert.equal(api.unsubscribed, false);
  assert.equal(api.onState, receiveState);
  assert.equal(api.onConn, receiveConnection);
  api.push(ai, 3);
  const state = { ok: true, revision: 3, ai };
  assert.deepEqual(first, [state]);
  assert.deepEqual(second, [state]);
  assert.deepEqual(connections, [true]);
  api.onConn(false);
  assert.deepEqual(connections, [true, false]);

  stopFirst();
  stopFirst();
  assert.equal(api.unsubscribed, true);
  assert.equal(api.subscribers.size, 1);
  api.push(ai);
  assert.deepEqual(first, [state]);
  assert.deepEqual(second, [state, { ok: true, revision: 1, ai }]);
  assert.deepEqual(connections, [true, false]);

  stopSecond();
  assert.equal(api.subscribers.size, 0);
  assert.equal(api.onState, null);
  assert.equal(api.onConn, null);
});

test('the default-browser control invokes only the fixed Windows launcher and shows a failure', async () => {
  const calls = [];
  let success = true;
  const api = Object.assign(async (method, route, body) => {
    if (route !== '/v1/default-apps') return { json: { ok: true } };
    calls.push([method, route, body]);
    return { status: 200, json: success ? { ok: true, action: 'open' } : { ok: false, error: '설정을 열지 못했습니다.' } };
  }, D.fakeApi());
  const { root, page } = D.mountSettings({ api });
  assert.deepEqual(calls, []);
  await pressSetting(root, 'set-default-browser');
  assert.deepEqual(calls, [['POST', '/v1/default-apps', { action: 'open' }]]);
  success = false;
  await pressSetting(root, 'set-default-browser');
  assert.match(D.text(settingRow(root, 'set-default-browser')), /열지 못했습니다/);
  page.dispose();
});

test('the Projects route attaches the W2 editor and keeps a refused update in the draft', async () => {
  const api = D.fakeApi((command) => command.type === 'ai_update_project'
    ? { ok: false, error: '다른 창에서 프로젝트를 바꿨습니다.' } : { ok: true });
  const f = D.mountSettings({ hash: '#projects', api });
  api.push(D.sampleAi());
  await D.one(f.root, 'settings-project-open').click();
  const title = D.one(f.root, 'project-name');
  title.value = '수정 예정';
  await title.fire('input');
  await D.one(f.root, 'project-form').fire('submit');
  assert.equal(title.value, '수정 예정');
  assert.match(D.one(f.root, 'project-conflict').textContent, /다른 창/);
  assert.deepEqual(api.commands.at(-1), { type: 'ai_update_project', id: 'p1', name: '수정 예정',
    instructions: '간결하게', expected_name: '연구', expected_instructions: '간결하게' });
  f.page.dispose();
});

test('General is available after a model discovery rejects and its subscription is released', async () => {
  const api = D.fakeApi((command) => {
    if (command.type === 'ai_status') throw new Error('모델 상태 조회 실패');
    return { ok: false, error: '호스트 연결 실패' };
  });
  const f = D.mountSettings({ api });
  await byAttr(f.root, 'data-page', 'models')[0].click();
  assert.equal(heading(f.root), 'AI 모델');
  assert.ok(api.commands.some((command) => command.type === 'ai_status'));
  await flush();
  await f.win.history.move(-1);
  assert.equal(heading(f.root), '기본 및 시작');
  assert.ok(api.unsubscribed);
  f.page.dispose();
});

test('legacy privacy opens one native deletion row and passes both history page targets to the host', async () => {
  const opened = [];
  const api = D.fakeApi();
  api.settingsControls = Object.assign(async () => ({ ok: false }), {
    async openPage(target) { opened.push(target); return { ok: true }; },
  });
  const { root, chrome, win, replaced, page } = D.mountSettings({ hash: '#browser-data', api });
  assert.deepEqual(replaced, ['#privacy/browsing-history']);
  assert.equal(win.location.hash, '#privacy/browsing-history');
  assert.equal(heading(root), '방패 및 개인정보');
  assert.equal(byAttr(root, 'data-settings-row', 'clear-browsing-data').length, 1);
  assert.equal(D.byRole(root, 'open-native-clear').length, 1);
  await pressSetting(root, 'clear-browsing-data', { isTrusted: false });
  assert.deepEqual(opened, []);
  assert.deepEqual(chrome.log.created, []);
  await pressSetting(root, 'clear-browsing-data');
  await pressSetting(root, 'view-browsing-history');
  assert.deepEqual(opened, ['history_clear', 'history_view']);
  assert.deepEqual(chrome.log.created, []);
  assert.deepEqual(chrome.log.updated, []);
  page.dispose();
});

test('host permission refusals surface on the native history row without opening a tab', async (t) => {
  for (const options of [{ privateTab: true }, { origin: 'chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' }, {}]) {
    const requests = [];
    const { settingsControls } = createNaruApi({ fetch: async (url, init) => {
      const body = JSON.parse(init.body);
      if (body.op === 'open_page') requests.push([url, init.method, body]);
      return Response.json({ ok: false, error: 'forbidden_surface' }, { status: 403 });
    } });
    const api = Object.assign(D.fakeApi(), { settingsControls });
    const f = D.mountSettings({ hash: '#privacy', api, ...options });
    t.after(f.page.dispose);
    if (!Object.keys(options).length) f.chrome.tabs.getCurrent = async () => ({ incognito: false });
    await pressSetting(f.root, 'clear-browsing-data');
    assert.deepEqual(requests, [
      ['https://naru-api.localhost/v1/settings-controls', 'POST', { op: 'open_page', target: 'history_clear' }],
    ]);
    assert.deepEqual(f.chrome.log.created, []);
    assert.deepEqual(f.chrome.log.updated, []);
    assert.match(D.text(settingRow(f.root, 'clear-browsing-data')), /열지 못했습니다/);
    assert.equal(f.win.location.hash, '#privacy');
  }
});

test('settings page launchers dispatch fixed targets and render errors until a successful retry', async (t) => {
  const requests = [];
  let outcome = 'refused';
  const { settingsControls } = createNaruApi({ fetch: async (url, init) => {
    const body = JSON.parse(init.body);
    if (body.op === 'get_developer_settings') return Response.json({ ok: true, cli_path: 'C:\\Naru\\naru-cli.exe' });
    if (body.op !== 'open_page') return Response.json({ ok: false }, { status: 501 });
    requests.push([url, init.method, body]);
    if (outcome === 'offline') throw new Error('fixture transport unavailable');
    if (outcome === 'refused') return Response.json({ ok: false, error: 'fixture refusal' }, { status: 403 });
    return Response.json({ ok: true });
  } });
  const api = Object.assign(D.fakeApi(), { settingsControls });
  for (const [hash, id, target, label] of [
    ['#general', 'import-bookmarks', 'bookmark_transfer', '북마크 가져오기'],
    ['#general', 'import-browser', 'browser_import', '다른 브라우저에서 가져오기'],
    ['#developers', 'naru-cli', 'profile_cli', '사용법 열기'],
    ['#privacy', 'view-browsing-history', 'history_view', '방문 기록 보기'],
    ['#privacy', 'clear-browsing-data', 'history_clear', '방문 기록 삭제'],
  ]) {
    const f = D.mountSettings({ hash, api });
    t.after(f.page.dispose);
    const row = settingRow(f.root, id);
    const [button] = D.all(row, (node) => node.tagName === 'BUTTON' &&
      (node.getAttribute('aria-label') === label || node.textContent === label));
    const start = requests.length;
    if (target !== 'profile_cli') {
      await button.fire('click', { isTrusted: false });
      assert.equal(requests.length, start);
    }
    for (const reply of ['refused', 'offline', 'ok']) {
      outcome = reply;
      await button.fire('click', { isTrusted: true });
      const errors = byAttr(row, 'role', 'alert').map(D.text);
      if (reply === 'ok') assert.deepEqual(errors, []);
      else assert.match(errors.join(' '), /열지 못했습니다/);
      assert.equal(button.disabled, false);
    }
    assert.deepEqual(requests.slice(start), Array.from({ length: 3 }, () => [
      'https://naru-api.localhost/v1/settings-controls', 'POST', { op: 'open_page', target },
    ]));
    assert.deepEqual(f.chrome.log.created, []);
    assert.deepEqual(f.chrome.log.updated, []);
    assert.equal(f.win.location.hash, hash);
  }
});

test('navigation mounts one page, uses Back/Forward and cancels late replies on route exit', async () => {
  let complete;
  let subscriptions = 0, stops = 0;
  const api = Object.assign(D.fakeApi(), {
    subscribe() { subscriptions++; return () => { stops++; }; },
    browserSettings: () => new Promise((resolve) => { complete = resolve; }),
  });
  const f = D.mountSettings({ api });
  const generalRow = settingRow(f.root, 'default-search-engine');
  await byAttr(f.root, 'data-page', 'memory')[0].click();
  assert.equal(heading(f.root), '개요');
  assert.equal(subscriptions, 1);
  complete({ ok: true, searchEngine: 'late', engines: [{ id: 'late', name: 'Late response' }] });
  await flush();
  assert.doesNotMatch(D.text(generalRow), /Late response/);
  assert.equal(settingRow(f.root, 'default-search-engine'), undefined);
  await f.win.history.move(-1);
  assert.equal(heading(f.root), '기본 및 시작');
  assert.equal(stops, 1);
  await f.win.history.move(1);
  assert.equal(heading(f.root), '개요');
  assert.equal(subscriptions, 2);
  assert.equal(f.replaced.length, 0);
  await f.fire('pagehide', { persisted: true });
  assert.equal(f.root.children.length, 0);
  assert.equal(stops, 2);
  await f.fire('pageshow', { persisted: true });
  assert.equal(heading(f.root), '개요');
  f.page.dispose();
  assert.equal(stops, 3);
  for (const type of ['popstate', 'hashchange', 'pagehide', 'pageshow']) {
    assert.equal(f.win.listeners[type].length, 0, type);
  }
});

test('settings normalizes catalog aliases and moves protected documents in the same tab', async () => {
  for (const [alias, canonical] of [['access', 'agents/access'], ['accounts', 'models/providers'],
    ['skills', 'plugins/skills'], ['mcp', 'plugins/mcp'], ['permissions', 'privacy'], ['about', 'general/about-naru']]) {
    const f = D.mountSettings({ hash: '#' + alias });
    assert.deepEqual(f.replaced, ['#' + canonical]);
    assert.equal(f.win.location.hash, '#' + canonical);
    assert.deepEqual(f.chrome.log.created, []);
    f.page.dispose();
  }
  for (const [alias, target] of [['passwords', 'vault.html#settings-passwords'],
    ['settings-passwords', 'vault.html#settings-passwords'], ['context-awareness', 'context-activity.html#settings-context']]) {
    const f = D.mountSettings({ hash: '#' + alias });
    assert.deepEqual(f.assigned, [['replace', target]]);
    assert.equal(f.root.children.length, 0);
    assert.deepEqual(f.api.commands, []);
    assert.deepEqual(f.chrome.log.created, []);
    f.page.dispose();
  }
  const f = D.mountSettings();
  await f.win.setHash('settings-passwords');
  assert.deepEqual(f.assigned, [['replace', 'vault.html#settings-passwords']]);
  assert.equal(f.root.children.length, 0);
  f.page.dispose();
});

test('the beta welcome account deep link updates both the model providers and the connection guide', async () => {
  const storage = new Map([['naru.beta-welcome', 'connecting']]);
  const f = D.mountSettings({ search: '?beta-welcome=1', hash: '#accounts', storage });
  assert.equal(f.win.location.search, '');
  assert.equal(f.win.location.hash, '#models/providers');
  assert.equal(f.win.history.state.betaWelcome, true);
  assert.match(D.text(D.one(f.root, 'beta-account-note')), /AI 답변/);
  assert.ok(byAttr(f.root, 'id', 'settings-section-providers').length);
  await flush();
  const providerStatus = D.one(f.root, 'status-openai-codex');
  const guideStatus = D.one(f.root, 'beta-account-status');
  const chatLink = D.one(f.root, 'beta-account-chat');
  assert.equal(f.api.subscribers.size, 2);
  assert.equal(chatLink.hidden, true);
  f.api.push(D.sampleAi());
  assert.match(providerStatus.textContent, /연결됨/);
  assert.match(guideStatus.textContent, /모델 계정이 연결되었습니다/);
  assert.equal(chatLink.hidden, false);
  f.page.dispose();
  assert.equal(f.api.subscribers.size, 0);
});

test('standalone #extensions shows extension management without Devices links, while #devices-extensions keeps Devices', () => {
  const extMount = D.mountSettings({ hash: '#extensions' });
  const extPanel = D.one(extMount.root, 'extensions-panel');
  assert.notEqual(extMount.doc.activeElement, extPanel);
  assert.equal(byAttr(extMount.root, 'data-page', 'devices').length, 0);
  assert.equal(D.all(extMount.root, (node) => node.tagName === 'H2' && node.textContent === '확장 프로그램').length, 1);
  assert.equal(D.all(extPanel, (node) => node.tagName === 'H3').length, 0);
  assert.equal(D.all(D.all(extMount.root, (node) => node.tagName === 'MAIN')[0], (node) => node.tagName === 'A').length, 0);
  extMount.page.dispose();

  const devExt = D.mountSettings({ hash: '#devices-extensions' });
  assert.equal(devExt.doc.activeElement, D.one(devExt.root, 'extensions-panel'));
  assert.equal(D.all(D.one(devExt.root, 'extensions-panel'), (node) => node.tagName === 'H3' && node.textContent === '확장 프로그램').length, 1);
  assert.ok(D.all(devExt.root, (node) => node.tagName === 'A' && node.getAttribute('href') === 'device-management.html').length === 1);
  devExt.page.dispose();
});

test('mini-popup surface guides empty shortcut and reports global hotkey registration failure', async () => {
  let state = { ok: true, mini_popup_enabled: true, chord: null, global_hotkey_registered: false };
  const api = Object.assign(async (method, endpoint, body) => {
    assert.equal(endpoint, '/v1/shortcuts');
    if (body?.action === 'set') {
      state = { ...state, chord: body.chord, global_hotkey_registered: true };
    } else if (body?.action === 'reset_one') {
      state = { ...state, chord: null, global_hotkey_registered: false };
    }
    return { status: 200, json: { ok: true, shortcuts: [{ command: 'open_mini_popup', chord: state.chord, default_chord: null }] } };
  }, D.fakeApi(), {
    async settingsControls(req) {
      if (req.op === 'get_mini_popup') return { ...state };
      if (req.op === 'set_mini_popup_enabled') return { ...state, mini_popup_enabled: req.value };
      return { ok: false };
    },
  });
  const emptyMount = D.mountSettings({ hash: '#mini-popup', api });
  await flush();
  const emptyStatus = D.one(emptyMount.root, 'mini-popup-shortcut-status');
  assert.equal(emptyStatus.hidden, false);
  assert.match(emptyStatus.textContent, /단축키를 지정/);
  emptyMount.page.dispose();

  state = { ok: true, mini_popup_enabled: true, chord: { ctrl: true, alt: false, shift: false, code: 'KeyK' }, global_hotkey_registered: false };
  const failedMount = D.mountSettings({ hash: '#mini-popup', api });
  await flush();
  const failedStatus = D.one(failedMount.root, 'mini-popup-shortcut-status');
  assert.equal(failedStatus.hidden, false);
  assert.match(failedStatus.textContent, /전역 단축키 등록에 실패/);
  failedMount.page.dispose();
});

const legacyHandoffKey = 'naru_pending_durable_url';
const handoffToken = 'd7fa150e-e0cf-4183-802e-221a41bb4ad2';
const handoffHash = '#general&download-handoff=' + handoffToken;
const handoffKey = legacyHandoffKey + ':' + handoffToken;
const otherHandoffToken = 'b1234567-1234-4abc-b123-abcd12345678';
const otherHandoffHash = '#general&download-handoff=' + otherHandoffToken;
const otherHandoffKey = legacyHandoffKey + ':' + otherHandoffToken;
const handoffDraft = { url: 'https://name:password@cdn.example.com/pkg.zip', targetTabId: 51, windowId: 2 };
const cleanHandoffUrl = 'https://cdn.example.com/pkg.zip';

function deferredHandoff() {
  let resolve, reject;
  const promise = new Promise((done, fail) => { resolve = done; reject = fail; });
  return { promise, resolve, reject };
}

function handoffSession(t) {
  const values = new Map();
  const listeners = new Set();
  const displays = new WeakMap();
  const onChanged = { addListener: (fn) => listeners.add(fn), removeListener: (fn) => listeners.delete(fn) };
  const setAttribute = D.Element.prototype.setAttribute;
  t.mock.method(D.Element.prototype, 'setAttribute', function (name, value) {
    setAttribute.call(this, name, value);
    if (name !== 'data-role' || value !== 'durable-download-url') return;
    let current = this.value;
    Object.defineProperty(this, 'value', { get: () => current, set: (value) => {
      current = value;
      if (value) displays.get(this.doc).push(value);
    } });
  });

  function notify(key, newValue, area = 'session') {
    // The observer is mounted first, so it receives the notification before the recipient.
    for (const listener of listeners) listener({ [key]: { newValue } }, area);
  }
  function publish(key, value) {
    values.set(key, value);
    notify(key, value);
  }

  let chromiumTabId = 60;
  function mount(hash, { windowId = 2, readGate, removeGate } = {}) {
    const trace = { reads: [], removals: [], displayed: [], downloads: [], posts: [], subscriptions: 0 };
    const chrome = D.fakeChrome();
    const chromiumTab = { id: ++chromiumTabId, windowId: windowId + 100, incognito: false };
    // Model separate Chromium tab IDs for the documents sharing this storage area.
    Object.defineProperty(chrome.tabs, 'getCurrent', { enumerable: true, set() {},
      get: () => async () => ({ ...chromiumTab, url: trace.win?.location.href }) });
    chrome.downloads = { download: async (...args) => trace.downloads.push(args) };
    chrome.storage = { onChanged, session: {
      async get(key) {
        trace.reads.push(key);
        const value = values.get(key);
        if (key === handoffKey && readGate) {
          const gate = readGate;
          readGate = null;
          await gate.promise;
        }
        return value === undefined ? {} : { [key]: value };
      },
      async remove(key) {
        trace.removals.push(key);
        if (removeGate) {
          const gate = removeGate;
          removeGate = null;
          await gate.promise;
        }
        values.delete(key);
        notify(key, undefined);
      },
    } };
    const api = Object.assign(async (method, route, body) => {
      if (method === 'POST') trace.posts.push([route, body]);
      return { json: { ok: true } };
    }, D.fakeApi());
    const subscribe = api.subscribe;
    api.subscribe = (...args) => { trace.subscriptions++; return subscribe(...args); };
    const tab = D.mountSettings({ hash, chrome, api });
    displays.set(tab.doc, trace.displayed);
    t.after(() => tab.page.dispose());
    return Object.assign(trace, tab);
  }
  return { values, listeners, notify, publish, mount };
}

function assertHandoffIdle(tab) {
  assert.deepEqual(tab.downloads, []);
  assert.deepEqual(tab.posts, []);
  assert.deepEqual(tab.api.commands, []);
  assert.equal(tab.subscriptions, 0);
  assert.deepEqual(tab.chrome.log.created, []);
  assert.deepEqual(tab.chrome.log.updated, []);
}

for (const [scenario, previousHash, lateRead] of [
  ['new tab with the draft in the initial read', null, false],
  ['new tab notified before the initial empty read resolves', null, true],
  ['reused Appearance tab', '#appearance', false],
  ['reused General tab without a page remount', '#general', false],
]) {
  test('AB-2 isolates a download draft to its marked recipient: ' + scenario, async (t) => {
    const session = handoffSession(t);
    const observer = session.mount('#general');
    const otherWindow = session.mount('#general', { windowId: 3 });
    const otherMarker = session.mount(otherHandoffHash, { windowId: 3 });
    const observerListeners = new Set(session.listeners);
    const readGate = lateRead ? deferredHandoff() : null;
    const removeGate = deferredHandoff();
    if (previousHash === null && !lateRead) session.values.set(handoffKey, handoffDraft);
    const target = session.mount(previousHash ?? handoffHash, { readGate, removeGate });
    if (previousHash !== null) {
      await flush();
      const oldGeneralRow = settingRow(target.root, 'default-search-engine');
      target.win.history.pushState({ reuse: true }, '', handoffHash);
      await target.fire('hashchange');
      if (previousHash === '#general') assert.equal(settingRow(target.root, 'default-search-engine'), oldGeneralRow);
    }
    const targetHistoryState = target.win.history.state;
    assert.equal(heading(target.root), '기본 및 시작');
    await flush();
    assert.equal(target.win.location.hash, handoffHash);
    assert.deepEqual(target.replaced, []);

    // A marked tab ignores the legacy notification even if the event has a valid URL.
    session.notify(legacyHandoffKey, cleanHandoffUrl);
    session.notify(otherHandoffKey, handoffDraft);
    await flush();
    assert.equal(target.reads.filter((key) => key === legacyHandoffKey).length, previousHash === '#general' ? 1 : 0);
    assert.equal(target.reads.includes(otherHandoffKey), false);
    session.publish(handoffKey, handoffDraft);
    if (lateRead) {
      assert.deepEqual(target.reads, [handoffKey]);
      assert.deepEqual(target.removals, []);
      readGate.resolve();
    }
    await flush();
    assert.deepEqual(target.removals, [handoffKey]);
    assert.deepEqual(target.displayed, []);
    assert.equal(target.win.location.hash, handoffHash, 'keep the sender marker until remove succeeds');
    assert.deepEqual(target.replaced, []);
    removeGate.resolve();
    await flush();
    assert.equal(D.one(target.root, 'durable-download-url').value, cleanHandoffUrl);
    assert.deepEqual(target.displayed, [cleanHandoffUrl]);
    assert.deepEqual(target.removals, [handoffKey]);
    assert.equal(target.reads.filter((key) => key === handoffKey).length, lateRead || previousHash ? 2 : 1);
    assert.equal(session.values.has(handoffKey), false);
    assert.deepEqual(target.replaced, ['#general']);
    assert.equal(target.win.location.hash, '#general');
    assert.equal(target.win.history.state, targetHistoryState);

    target.page.dispose();
    assert.deepEqual(session.listeners, observerListeners);
    const reload = session.mount(target.win.location.hash);
    session.notify(handoffKey, handoffDraft);
    await flush();
    for (const tab of [observer, otherWindow, otherMarker, reload]) {
      assert.equal(tab.reads.includes(handoffKey), false);
      assert.deepEqual(tab.removals, []);
      assert.deepEqual(tab.displayed, []);
      assert.equal(D.byRole(tab.root, 'durable-download-url').length, 0);
      assert.deepEqual(tab.replaced, []);
    }
    assert.deepEqual(otherMarker.reads, [otherHandoffKey, otherHandoffKey]);
    for (const tab of [observer, target, otherWindow, otherMarker, reload]) assertHandoffIdle(tab);
  });
}

test('AB-2 rejects malformed markers, draft objects and storage areas', async (t) => {
  const session = handoffSession(t);
  const target = session.mount(handoffHash);
  for (const hash of ['', '#general/about-naru', handoffHash.replace('-4183', '-3183'),
    handoffHash.replace('-802e', '-702e'), handoffHash + '&extra=1', '#downloads' + handoffHash.slice(8)]) {
    const tab = session.mount(hash);
    assert.deepEqual(tab.reads, [], hash);
  }
  for (const draft of [handoffDraft.url, [], { ...handoffDraft, url: 5 }, { ...handoffDraft, url: 'file:///secret' },
    { ...handoffDraft, url: 'https://cdn.example.com/\u200Bpkg.zip' },
    { ...handoffDraft, targetTabId: 0 }, { ...handoffDraft, targetTabId: 1.5 },
    { ...handoffDraft, windowId: '2' }, { ...handoffDraft, windowId: Number.MAX_SAFE_INTEGER + 1 }]) {
    session.publish(handoffKey, draft);
    await flush();
    assert.deepEqual(target.removals, []);
    assert.deepEqual(target.displayed, []);
    assert.deepEqual(target.replaced, []);
  }
  const reads = target.reads.length;
  session.notify(handoffKey, handoffDraft, 'local');
  await flush();
  assert.equal(target.reads.length, reads);
  assert.equal(target.win.location.hash, handoffHash);
  assertHandoffIdle(target);
});

test('AB-2 waits for successful removal before displaying or clearing a marker', async (t) => {
  const session = handoffSession(t);
  const removeGate = deferredHandoff();
  session.values.set(handoffKey, handoffDraft);
  const target = session.mount(handoffHash, { removeGate });
  await flush();
  removeGate.reject(new Error('session removal failed'));
  await flush();
  assert.deepEqual(target.removals, [handoffKey]);
  assert.deepEqual(target.displayed, []);
  assert.deepEqual(target.replaced, []);
  assert.equal(target.win.location.hash, handoffHash);
  assert.equal(session.values.get(handoffKey), handoffDraft);
  session.notify(handoffKey, handoffDraft);
  await flush();
  assert.deepEqual(target.removals, [handoffKey, handoffKey]);
  assert.deepEqual(target.displayed, [cleanHandoffUrl]);
  assert.deepEqual(target.replaced, ['#general']);
  assertHandoffIdle(target);
});

test('AB-2 rechecks the marker after a read and the route after removal', async (t) => {
  const session = handoffSession(t);
  const readGate = deferredHandoff();
  const removeGate = deferredHandoff();
  session.values.set(handoffKey, handoffDraft);
  const target = session.mount(handoffHash, { readGate, removeGate });
  await target.win.setHash(otherHandoffHash.slice(1));
  readGate.resolve();
  await flush();
  assert.deepEqual(target.reads, [handoffKey, otherHandoffKey]);
  assert.deepEqual(target.removals, []);
  assert.equal(session.values.get(handoffKey), handoffDraft);
  await target.win.setHash(handoffHash.slice(1));
  await flush();
  assert.deepEqual(target.removals, [handoffKey]);
  await target.win.setHash('appearance');
  assert.equal(session.listeners.size, 0);
  removeGate.resolve();
  await flush();
  assert.equal(target.win.location.hash, '#appearance');
  assert.deepEqual(target.replaced, []);
  assert.deepEqual(target.displayed, []);
  assertHandoffIdle(target);
});

test('downloads and the old General handoff sanitize and consume the pending URL, without opening a tab', async () => {
  for (const hash of ['#downloads', '#general']) {
    const chrome = D.fakeChrome();
    const key = 'naru_pending_durable_url';
    let stored = 'https://name:password@cdn.example.com/pkg.zip';
    chrome.storage = { session: { get: async () => ({ [key]: stored }), remove: async (id) => {
      assert.equal(id, key); stored = undefined;
    } } };
    const nonce = 'd12cb666-5093-4ed2-943c-143363cc3fec';
    const listeners = new Set();
    chrome.runtime.id = 'naru';
    chrome.runtime.onMessage = { addListener: (listener) => listeners.add(listener), removeListener: (listener) => listeners.delete(listener) };
    chrome.tabs.create = async (details) => { chrome.log.created.push(details); return { id: 14 }; };
    const f = D.mountSettings({ hash, chrome, crypto: { randomUUID: () => nonce } });
    await flush();
    assert.equal(D.one(f.root, 'durable-download-url').value, 'https://cdn.example.com/pkg.zip');
    if (hash === '#downloads') assert.equal(f.doc.activeElement, D.one(f.root, 'durable-download-url'));
    assert.equal(stored, undefined);
    assert.deepEqual(chrome.log.created, []);
    await D.one(f.root, 'open-durable-downloads').fire('click', { isTrusted: true });
    const destination = 'chrome-extension://naru/durable-downloads.html#prepare-' + nonce;
    assert.equal(chrome.log.created[0].url, destination);
    const [claim] = listeners;
    const message = { type: 'naru:prepare-background-download', nonce };
    const sender = { id: 'naru', frameId: 0, url: destination, tab: { id: 14 } };
    const received = [];
    claim(message, { ...sender, tab: { id: 99 } }, (reply) => received.push(reply));
    claim(message, sender, (reply) => received.push(reply));
    claim(message, sender, (reply) => received.push(reply));
    assert.deepEqual(received, [{ url: 'https://cdn.example.com/pkg.zip' }]);
    f.page.dispose();
    assert.equal(listeners.size, 0);
  }
});

test('legacy handoff ignores objects and keeps the direct Downloads field focused', async (t) => {
  const session = handoffSession(t);
  session.values.set(legacyHandoffKey, handoffDraft);
  const target = session.mount('#downloads');
  const input = D.one(target.root, 'durable-download-url');
  assert.equal(target.doc.activeElement, input);
  await flush();
  assert.equal(input.value, '');
  assert.deepEqual(target.removals, []);
  const reads = target.reads.length;
  session.notify(legacyHandoffKey, cleanHandoffUrl, 'sync');
  await flush();
  assert.equal(target.reads.length, reads);
  session.publish(legacyHandoffKey, handoffDraft.url);
  await flush();
  assert.deepEqual(target.displayed, [cleanHandoffUrl]);
  assert.deepEqual(target.removals, [legacyHandoffKey]);
  assert.equal(target.doc.activeElement, input);
  assert.deepEqual(target.replaced, []);
  assertHandoffIdle(target);
});

test('migration compatibility preserves per-conversation retry and backup information', async () => {
  const f = D.mountSettings({ hash: '#migration' });
  f.api.push(D.sampleAi({ migration: { status: 'done_with_errors', total: 2, done: 2, migrated: 1,
    failed: [{ id: 'c2', title: '둘째', reason: '기존 폴더' }], backup: 'workspace.pre-cutover.json' } }));
  assert.match(D.text(D.one(f.root, 'migration-backup')), /workspace\.pre-cutover\.json/);
  await D.one(f.root, 'migration-retry').click();
  assert.deepEqual(f.api.commands.at(-1), { type: 'ai_migration_retry', id: 'c2' });
  f.page.dispose();
});

test('agent-powered shared pages ask for provider status exactly once on start', () => {
  for (const name of Object.keys(P.PAGES).filter((name) => name !== 'settings')) mount(name);
});

// ---- rendering -------------------------------------------------------------------------

test('conversation page renders model, messages, conversation list and active title', () => {
  const { root } = mount('conversation');
  const provider = D.one(root, 'provider'); const model = D.one(root, 'model');
  assert.equal(provider.value, 'openai-codex');
  assert.deepEqual(provider.children.map((o) => o.textContent), [
    'ChatGPT',
    'Claude',
    'OpenAI API',
    'Anthropic API',
    'Gemini API',
    '로컬 모델 (Ollama · LM Studio)',
  ]);
  assert.deepEqual(model.children.map((o) => o.textContent), ['GPT X', 'GPT Y']);
  assert.equal(model.value, 'gpt-x');
  const messages = D.one(root, 'messages');
  assert.equal(messages.children.length, 2);
  assert.match(D.text(messages.children[0]), /나\n안녕/);
  assert.match(D.text(messages.children[1]), /ChatGPT\n반가워요/);
  assert.equal(D.one(root, 'empty').hidden, true);
  assert.equal(D.one(root, 'title').textContent, '첫 대화');
  const list = D.one(root, 'conversation-list');
  assert.deepEqual(list.children.map((li) => li.attributes['data-id']), ['c1', 'c2']); // archived hidden
  assert.equal(D.byRole(list.children[0], 'select')[0].attributes['aria-current'], 'true');
  assert.equal(D.text(list.children[0]), '첫 대화'); // the title alone: the provider and the project are not in the row
  assert.equal(D.byRole(root, 'list-project-option').length, 2); // the project filter: an entry of the filter menu ("모든 프로젝트" + 1)
  assert.equal(D.one(root, 'connection').hidden, true);
  assert.equal(D.one(root, 'error').hidden, true);
});

test('streaming updates replace message text in place', () => {
  const { root, api } = mount('conversation');
  const author = { provider: 'openai-codex', model: 'gpt-x' };
  const base = D.sampleAi({ running: true });
  const streaming = (text, status) => [...base.messages, { id: 'm3', role: 'assistant', text, status, author }];
  api.push({ ...base, messages: streaming('생각', 'streaming') }, 2);
  const messages = D.one(root, 'messages');
  const row = messages.children[2];
  assert.match(D.text(row), /생각/);
  assert.match(D.text(row), /작성하는 중/);
  api.push({ ...base, messages: streaming('생각을 이어서', 'streaming') }, 3);
  assert.equal(messages.children[2], row, 'row is reused');
  assert.match(D.text(messages.children[2]), /생각을 이어서/);
  api.push({ ...base, running: false, messages: streaming('생각을 이어서 끝', 'complete') }, 4);
  assert.equal(messages.children[2].attributes['data-status'], 'complete');
  assert.equal(messages.children[2].children[2].hidden, true, 'streaming note is hidden once complete');
});

test('running locks the composer, shows cancel and sends ai_cancel', async () => {
  const { root, api } = mount('conversation');
  assert.equal(D.one(root, 'cancel').hidden, true);
  assert.equal(D.one(root, 'prompt').disabled, false);
  api.push(D.sampleAi({ running: true }), 2);
  assert.equal(D.one(root, 'prompt').disabled, false);
  assert.equal(D.one(root, 'send').hidden, false);
  assert.equal(D.text(D.one(root, 'send')), '대기열에 추가');
  assert.equal(D.one(root, 'cancel').hidden, false);
  assert.equal(D.one(root, 'provider').disabled, true);
  await D.one(root, 'cancel').click();
  assert.deepEqual(api.commands, [{ type: 'ai_cancel' }]);
});

test('errors from state, command replies and connection loss are shown', async () => {
  const { root, api } = mount('conversation', { reply: () => ({ ok: false, error: '명령 실패', revision: 2 }) });
  api.push(D.sampleAi({ error: '공급자 오류' }), 2);
  assert.equal(D.one(root, 'error').hidden, false);
  assert.match(D.one(root, 'error').textContent, /공급자 오류/);
  await D.one(root, 'new-conversation').click();
  assert.match(D.one(root, 'error').textContent, /명령 실패/);
  api.onConn(false);
  assert.match(D.one(root, 'connection').textContent, /끊겼습니다/);
  assert.equal(D.one(root, 'connection').hidden, false);
});

test('composer sends ai_send with provider, model and trimmed prompt, then clears', async () => {
  const { root, api } = mount('conversation');
  const prompt = D.one(root, 'prompt');
  assert.equal(D.one(root, 'send').disabled, true);
  prompt.value = '  질문입니다  ';
  await prompt.fire('input');
  assert.equal(D.one(root, 'send').disabled, false);
  await D.one(root, 'composer').fire('submit');
  assert.deepEqual(api.commands, [{ type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '질문입니다', expected_active_id: 'c1' }]);
  assert.equal(prompt.value, '');
  prompt.value = 'shift';
  await prompt.fire('keydown', { key: 'Enter', shiftKey: true });
  assert.equal(api.commands.length, 1);
  await prompt.fire('keydown', { key: 'Enter', shiftKey: false });
  assert.equal(api.commands.length, 2);
  prompt.value = '조합중';
  await prompt.fire('keydown', { key: 'Enter', isComposing: true });
  assert.equal(api.commands.length, 2);
});

test('disconnected account shows connect hint and blocks input', async () => {
  const ai = D.sampleAi({ provider: 'claude-code' });
  const { root, api, chrome } = mount('conversation', { ai });
  assert.equal(D.one(root, 'connect-hint').hidden, false);
  assert.match(D.one(root, 'hint-text').textContent, /Claude 계정이 연결되어 있지 않습니다/);
  assert.equal(D.one(root, 'prompt').disabled, true);
  await D.one(root, 'composer-connect').click();
  assert.deepEqual(api.commands, [{ type: 'ai_connect', provider: 'claude-code' }]);
  await D.one(root, 'open-settings').click();
  assert.deepEqual(chrome.log.created, [{ url: 'chrome-extension://naru/settings.html#accounts' }]);
});

// ---- command shapes --------------------------------------------------------------------

test('settings page: managed conversation list commands', async () => {
  const { root, api, win, page } = D.mountSettings({ hash: '#conversations' });
  api.push(D.sampleAi());
  api.commands.length = 0;
  const list = D.one(root, 'conversation-list');
  assert.deepEqual(list.children.map((li) => li.attributes['data-id']), ['c1', 'c2']);
  const row = list.children[0];
  await D.one(row, 'rename').click();
  assert.equal(D.one(row, 'rename-box').hidden, false);
  D.one(row, 'title-input').value = '  새 이름 ';
  await D.one(row, 'rename-save').click();
  await D.one(row, 'archive').click();
  const assign = D.one(row, 'assign');
  assign.value = ''; await assign.fire('change');
  assign.value = 'p1'; await assign.fire('change');
  await D.one(row, 'delete').click();
  assert.equal(api.commands.length, 4, 'delete waits for confirmation');
  await D.one(row, 'delete-confirm').click();
  assert.deepEqual(api.commands, [
    { type: 'ai_rename_conversation', id: 'c1', title: '새 이름' },
    { type: 'ai_archive_conversation', id: 'c1', archived: true },
    { type: 'ai_assign_project', id: 'c1', project_id: null },
    { type: 'ai_assign_project', id: 'c1', project_id: 'p1' },
    { type: 'ai_delete_conversation', id: 'c1' },
  ]);
  api.commands.length = 0;
  const search = D.one(root, 'search');
  search.value = '회의'; await search.fire('input'); search.value = '회의록'; await search.fire('input');
  assert.equal(api.commands.length, 0);
  assert.equal(win.timers.length, 1, 'debounced to one timer');
  win.runTimers(); await flush();
  assert.deepEqual(api.commands, [{ type: 'ai_search_conversations', query: '회의록' }]);
  const answered = D.sampleAi(); answered.workspace.query = '회의록'; api.push(answered, 5);
  const filter = D.one(root, 'list-filter'); filter.value = 'archived'; await filter.fire('change');
  const archived = D.one(root, 'conversation-list').children;
  assert.deepEqual(archived.map((li) => li.attributes['data-id']), ['c3']);
  await D.one(archived[0], 'archive').click();
  assert.deepEqual(api.commands.pop(), { type: 'ai_archive_conversation', id: 'c3', archived: false });
  page.dispose();
});

test('conversation page: new, select, rename, assign, archive, clear, delete', async () => {
  // The same commands as the old row of controls sent, from where they are now (shell-frame.js): the filter
  // menu of the sidebar, the title of the header and its "…" menu.
  const { root, api } = mount('conversation');
  const fromMenu = async (role) => { await D.one(root, 'conversation-menu-button').click(); await D.one(root, role).click(); };
  await D.one(root, 'list-filter').click();
  await D.byRole(root, 'list-project-option')[1].click(); // the project "연구"
  await D.one(root, 'new-conversation').click();
  await D.byRole(D.one(root, 'conversation-list').children[0], 'select')[0].click();
  await D.one(root, 'title').click();
  D.one(root, 'title-input').value = '제목';
  await D.one(root, 'rename-form').fire('submit');
  await D.one(root, 'conversation-menu-button').click();
  await D.byRole(root, 'assign-option')[0].click(); // "프로젝트 없음"
  await fromMenu('archive');
  await fromMenu('clear');
  assert.match(D.one(root, 'confirm-text').textContent, /모든 메시지를 지울까요/);
  await D.one(root, 'confirm-yes').click();
  await fromMenu('delete');
  assert.match(D.one(root, 'confirm-text').textContent, /삭제할까요/);
  await D.one(root, 'confirm-yes').click();
  assert.deepEqual(api.commands, [
    { type: 'ai_new_conversation', project_id: 'p1' },
    { type: 'ai_select_conversation', id: 'c1' },
    { type: 'ai_rename_conversation', id: 'c1', title: '제목' },
    { type: 'ai_assign_project', id: 'c1', project_id: null },
    { type: 'ai_archive_conversation', id: 'c1', archived: true },
    { type: 'ai_clear_conversation' },
    { type: 'ai_delete_conversation', id: 'c1' },
  ]);
});

test('side panel shows the same active conversation compactly and continues it', async () => {
  const { root, api, chrome } = mount('sidepanel');
  assert.equal(D.text(D.one(root, 'switcher')), '첫 대화');
  assert.equal(D.one(root, 'messages').children.length, 2);
  const prompt = D.one(root, 'prompt'); prompt.value = '이어서'; await prompt.fire('input');
  await D.one(root, 'composer').fire('submit');
  await D.one(root, 'switcher').click();
  await D.byRole(root, 'switcher-option')[1].click();
  await D.one(root, 'new-conversation').click();
  await D.one(root, 'open-full').click();
  assert.deepEqual(api.commands, [
    { type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '이어서' },
    { type: 'ai_select_conversation', id: 'c2' },
    { type: 'ai_new_conversation', project_id: null },
  ]);
  assert.deepEqual(chrome.log.created, [{ url: 'chrome-extension://naru/conversation.html' }]);
});

test('side panel header: the switcher lists the open conversations and ends with settings, three icon buttons carry names', async () => {
  const { root, api, chrome, win } = mount('sidepanel');
  const head = D.one(root, 'panel-head');
  assert.deepEqual(head.children.filter((el) => !el.hidden).map((el) => el.getAttribute('data-role') || (el.children[0] && el.children[0].getAttribute('data-role'))), ['switcher', 'new-conversation', 'open-full', 'close-panel']);
  for (const role of ['new-conversation', 'open-full', 'close-panel']) {
    const button = D.one(root, role);
    assert.ok(button.getAttribute('aria-label') && button.getAttribute('title') === button.getAttribute('aria-label'), role);
  }
  await D.one(root, 'switcher').click();
  const options = D.byRole(root, 'switcher-option');
  assert.deepEqual(options.map((el) => D.text(el)), ['첫 대화', '둘째']); // the archived one is not listed
  assert.equal(options[0].getAttribute('aria-checked'), 'true');
  await D.one(root, 'open-settings-top').click();
  assert.deepEqual(chrome.log.created, [{ url: 'chrome-extension://naru/settings.html' }]);
  assert.deepEqual(api.commands, []);
  let closed = 0; win.close = () => { closed += 1; };
  await D.one(root, 'close-panel').click();
  assert.equal(closed, 1);
});

test('side panel: the faint wordmark shows only while the conversation is empty, and the switcher rests during a run', async () => {
  const empty = mount('sidepanel', { ai: D.sampleAi({ messages: [] }) });
  assert.equal(D.one(empty.root, 'wordmark').hidden, false);
  assert.equal(D.one(mount('sidepanel').root, 'wordmark').hidden, true);
  const { root } = mount('sidepanel', { ai: D.sampleAi({ running: true }) });
  await D.one(root, 'switcher').click();
  assert.ok(D.byRole(root, 'switcher-option').every((el) => el.getAttribute('aria-disabled') === 'true' || el.disabled === true));
  assert.equal(D.one(root, 'open-settings-top').getAttribute('aria-disabled'), null); // settings stay reachable
});

test('new tab: the search / ask switch is a two-state group and the send button names the mode', async () => {
  const { root } = mount('newtab');
  const search = D.one(root, 'mode-search'); const ask = D.one(root, 'mode-ask');
  assert.deepEqual([search.getAttribute('aria-pressed'), ask.getAttribute('aria-pressed')], ['true', 'false']);
  assert.equal(D.text(D.one(root, 'start-submit')), '검색');
  await ask.click();
  assert.deepEqual([search.getAttribute('aria-pressed'), ask.getAttribute('aria-pressed')], ['false', 'true']);
  assert.equal(D.text(D.one(root, 'start-submit')), '묻기');
  assert.equal(D.one(root, 'start-submit').getAttribute('title'), '묻기');
  for (const role of ['open-tasks', 'open-routines', 'open-panel', 'open-conversations']) assert.ok(D.one(root, role), role);
});

// ---- new tab ---------------------------------------------------------------------------

function mockNewtabSearch(api, resolve = (text) => ({ ok: true, url: searchUrl(text) })) {
  const { createNaruApi } = require(path.join(ext, 'naru-api.js'));
  const requests = [];
  const bridge = createNaruApi({ fetch: async (url, init) => {
    const body = JSON.parse(init.body);
    requests.push([url, init.method, body]);
    const reply = resolve(body.text);
    return { status: reply.ok ? 200 : 400, text: async () => JSON.stringify(reply) };
  } });
  api.newtabSearch = bridge.newtabSearch;
  return requests;
}
const searchUrl = (text) => 'https://search.example/?q=' + encodeURIComponent(text);
const searchRequests = (queries) => queries.map((text) =>
  ['https://naru-api.localhost/v1/newtab-search', 'POST', { text }]);

test('new tab Search: addresses navigate the current tab, other text uses the host search resolver', async () => {
  const { root, chrome, api } = mount('newtab');
  const requests = mockNewtabSearch(api);
  const input = D.one(root, 'start-input'); const form = D.one(root, 'start-form');
  for (const text of ['example.com/a', 'https://naru.test/x', '날씨 서울', 'javascript:alert(1)']) {
    input.value = text; await form.fire('submit');
  }
  const queries = ['날씨 서울', 'javascript:alert(1)'];
  assert.deepEqual(chrome.log.updated, ['https://example.com/a', 'https://naru.test/x', ...queries.map(searchUrl)].map(url => [7, { url }]));
  assert.deepEqual(requests, searchRequests(queries));
  assert.deepEqual(chrome.log.searched, []);
});

test('new tab Search: Alt+Enter and the adjacent-tab button preserve the source input and window', async () => {
  const { root, chrome, api } = mount('newtab');
  const requests = mockNewtabSearch(api);
  chrome.tabs.getCurrent = async () => ({ id: 7, windowId: 5, index: 2 });
  chrome.tabs.create = async props => { chrome.log.created.push(props); return { id: 13 }; };
  const input = D.one(root, 'start-input'), beside = D.one(root, 'start-open-beside');
  input.value = '새 검색';
  await input.fire('compositionstart');
  await input.fire('keydown', { key: 'Enter', altKey: true });
  assert.equal(chrome.log.created.length, 0);
  await input.fire('compositionend');
  await input.fire('keydown', { key: 'Enter', altKey: true });
  assert.equal(input.value, '새 검색');
  assert.deepEqual(requests, searchRequests(['새 검색']));
  input.value = 'https://example.test/path';
  await beside.click();
  assert.deepEqual(chrome.log.created, ['about:blank', input.value].map(url => ({
    url, windowId: 5, openerTabId: 7, index: 3, active: true,
  })));
  assert.deepEqual(chrome.log.updated, [[13, { url: searchUrl('새 검색') }]]);
  await D.one(root, 'mode-ask').click();
  assert.equal(beside.hidden, true);
});

test('new tab Search: failed search cleans up only its own still-blank result tab', async () => {
  const { root, chrome, api } = mount('newtab');
  mockNewtabSearch(api, () => ({ ok: false, error: 'search failed' }));
  chrome.tabs.getCurrent = async () => ({ id: 7, windowId: 2 });
  chrome.tabs.create = async () => ({ id: 17 });
  let pendingUrl = 'about:blank';
  chrome.tabs.get = async () => ({ url: 'about:blank', pendingUrl });
  const removed = [];
  chrome.tabs.remove = async id => removed.push(id);
  D.one(root, 'start-input').value = '검색어';
  const beside = D.one(root, 'start-open-beside');
  await beside.click();
  pendingUrl = 'https://example.test/';
  await beside.click();
  assert.deepEqual(removed, [17]);
  assert.match(D.one(root, 'start-message').textContent, /search failed/);
});

test('new tab Search keeps Windows document paths local, including quoted names and unsupported paths', async () => {
  const { root, chrome } = mount('newtab');
  const input = D.one(root, 'start-input'), form = D.one(root, 'start-form');
  const submit = async text => { input.value = text; await form.fire('submit'); };
  const path = '"D:\\내 자료\\회의 #2 100%.html"';
  await submit(path);
  await submit('file:///C:/papers/a.pdf#page=2');
  assert.deepEqual(chrome.log.updated.map(([, data]) => data.url), [
    'file:///D:/%EB%82%B4%20%EC%9E%90%EB%A3%8C/%ED%9A%8C%EC%9D%98%20%232%20100%25.html',
    'file:///C:/papers/a.pdf#page=2',
  ]);
  for (const value of ['file:///C:/x', '"D:\\미완성\\초안.html', 'D:문서.pdf', 'D:\\프로필\\설정.json', '\\\\server\\docs\\sample.pdf', 'file://server/share/doc.htm', 'file:///C:/%2fshare/doc.pdf']) {
    await submit(value);
    assert.match(D.one(root, 'start-message').textContent, /Ctrl\+O/);
  }
  chrome.tabs.update = async () => { throw new Error('file navigation denied'); };
  await submit(path);
  assert.match(D.one(root, 'start-message').textContent, /Ctrl\+O/);
  assert.equal(chrome.log.updated.length, 2);
  assert.deepEqual(chrome.log.searched, []);
});

test('new tab Search: Korean/IDN/IPv6 addresses navigate, bad hosts or ports show the error, words and mail stay searches', async () => {
  const { root, chrome, api } = mount('newtab');
  const requests = mockNewtabSearch(api);
  const input = D.one(root, 'start-input'); const form = D.one(root, 'start-form');
  const ok = ['한국.한국', '네이버.com/경로?q=1#a', 'xn--3e0b707e.kr', '한국。com', '[::1]:8080/x', 'localhost:3000', '127.0.0.1:99', 'https://[::1]:9/'];
  for (const text of ok) { input.value = text; await form.fire('submit'); }
  assert.deepEqual(chrome.log.updated.map((entry) => entry[1].url), [
    'https://xn--3e0b707e.xn--3e0b707e/', 'https://xn--950bt9s8xi.com/%EA%B2%BD%EB%A1%9C?q=1#a', 'https://xn--3e0b707e.kr/', 'https://xn--3e0b707e.com/',
    'http://[::1]:8080/x', 'http://localhost:3000/', 'http://127.0.0.1:99/', 'https://[::1]:9/',
  ]);
  assert.equal(chrome.log.searched.length, 0);
  for (const text of ['https://example.com:99999', 'http://', '999.1.1.1', '127.0.0.1:70000', '[::1', '[zz]:80']) {
    input.value = text; await form.fire('submit');
    assert.match(D.one(root, 'start-message').textContent, /주소가 올바르지 않습니다/, text);
  }
  assert.equal(chrome.log.updated.length, ok.length);
  assert.equal(chrome.log.searched.length, 0);
  assert.deepEqual(requests, []);
  const queries = ['고래', 'me@example.com', 'a@한국.com'];
  for (const text of queries) { input.value = text; await form.fire('submit'); }
  assert.deepEqual(requests, searchRequests(queries));
  assert.deepEqual(chrome.log.updated.slice(ok.length), queries.map(text => [7, { url: searchUrl(text) }]));
  assert.deepEqual(chrome.log.searched, []);
});

test('new tab Ask: new conversation, send, then the tab becomes conversation.html', async () => {
  const { root, api, chrome } = mount('newtab', { reply: (cmd) => cmd.type === 'ai_new_conversation'
    ? { ok: true, conversation_id: 'created-id' } : { ok: true } });
  await D.one(root, 'mode-ask').click();
  assert.equal(D.text(D.one(root, 'start-submit')), '묻기');
  D.one(root, 'start-input').value = '  오늘 뭐 하지  ';
  await D.one(root, 'start-form').fire('submit');
  assert.deepEqual(api.commands, [
    { type: 'ai_new_conversation', project_id: null, return_conversation_id: true },
    { type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '오늘 뭐 하지', expected_active_id: 'created-id' },
  ]);
  assert.deepEqual(chrome.log.updated, [[7, { url: 'chrome-extension://naru/conversation.html' }]]);
  assert.equal(chrome.log.searched.length, 0);
});

test('new tab Ask: a missing or empty conversation ID keeps the original question and stops the send', async () => {
  for (const reply of [{ ok: true }, { ok: true, conversation_id: '' }]) {
    const { root, api, chrome } = mount('newtab', { reply: () => reply });
    await D.one(root, 'mode-ask').click();
    const input = D.one(root, 'start-input');
    input.value = '  그대로 남길 질문  ';
    await D.one(root, 'start-form').fire('submit');
    assert.equal(input.value, '  그대로 남길 질문  ');
    assert.match(D.one(root, 'start-message').textContent, /새 대화 ID를 확인하지 못했습니다/);
    assert.deepEqual(api.commands, [{ type: 'ai_new_conversation', project_id: null, return_conversation_id: true }]);
    assert.deepEqual(chrome.log.updated, []);
  }
});

test('the obsolete shared Ask slot is discarded without inserting its text', () => {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const api = D.fakeApi();
  const draft = '새 탭에서 작성한 글\n둘째 줄';
  const storage = new Map([[P.DRAFT_KEY, draft]]);
  win.localStorage = { getItem: (key) => storage.get(key), removeItem: (key) => storage.delete(key) };
  P.PAGES.conversation({ doc, win, chrome: D.fakeChrome(), api });
  const prompt = D.one(doc.app, 'prompt');
  const ai = D.sampleAi();
  api.push(ai);
  assert.equal(prompt.value, '');
  api.push(D.sampleAi({ workspace: { ...ai.workspace, active_id: 'c2' } }));
  assert.equal(prompt.value, '');
  api.push(ai);
  assert.equal(prompt.value, '');
  assert.equal(storage.size, 0);
});

test('new tab Ask without an account guides to settings and sends nothing', async () => {
  const ai = D.sampleAi(); ai.providers[0].connected = false;
  const { root, api, chrome } = mount('newtab', { ai });
  await D.one(root, 'mode-ask').click();
  assert.equal(D.one(root, 'ask-hint').hidden, false);
  assert.equal(D.one(root, 'open-settings').hidden, false);
  D.one(root, 'start-input').value = '질문';
  await D.one(root, 'start-form').fire('submit');
  assert.deepEqual(api.commands, []);
  assert.match(D.one(root, 'start-message').textContent, /설정에서 계정을 연결/);
  await D.one(root, 'open-settings').click();
  assert.deepEqual(chrome.log.created, [{ url: 'chrome-extension://naru/settings.html#accounts' }]);
  assert.deepEqual(chrome.log.updated, []);
});

test('new tab Ask failure keeps the tab and shows the error', async () => {
  const { root, chrome } = mount('newtab', { reply: (cmd) => (cmd.type === 'ai_send' ? { ok: false, error: '이미 실행 중입니다.' } : { ok: true, revision: 1, conversation_id: 'created-id' }) });
  await D.one(root, 'mode-ask').click();
  D.one(root, 'start-input').value = '질문';
  await D.one(root, 'start-form').fire('submit');
  assert.match(D.one(root, 'start-message').textContent, /이미 실행 중/);
  assert.deepEqual(chrome.log.updated, []);
});

// ---- safety ----------------------------------------------------------------------------

test('hostile strings are rendered as text, never as markup', () => {
  const evil = '<img src=x onerror=alert(1)>';
  const ai = D.sampleAi({ error: evil, login_url: evil, login_busy: true });
  ai.messages = [{ id: 'm', role: 'assistant', text: evil, status: 'complete', author: { provider: 'claude-code', model: evil } }];
  ai.models = [{ id: evil, name: evil }]; ai.model = evil;
  ai.workspace.projects = [{ id: 'p1', name: evil, instructions: evil }];
  ai.workspace.conversations = [{ id: 'c1', title: evil, project_id: 'p1', provider: 'openai-codex', model: evil, archived: false, updated_at: 1 }];
  ai.providers[0].account = evil; ai.providers[0].detail = evil;
  for (const name of ['conversation', 'sidepanel', 'newtab']) {
    const { root } = mount(name, { ai }); // innerHTML would throw in the fake DOM
    assert.ok(!D.tags(root).includes('IMG'), `${name} created an element from text`);
    assert.ok(!D.tags(root).includes('SCRIPT'));
  }
  const { root } = mount('conversation', { ai });
  assert.ok(D.text(D.one(root, 'messages')).includes(evil));
  assert.equal(D.one(root, 'title').textContent, evil);
});

test('extension sources have no innerHTML, eval, inline scripts or remote resources', () => {
  const files = fs.readdirSync(ext).filter((f) => /\.(js|html|css)$/.test(f));
  assert.ok(files.includes('conversation.html') && files.includes('settings.html'));
  for (const file of files) {
    const src = fs.readFileSync(path.join(ext, file), 'utf8');
    assert.ok(!/innerHTML|outerHTML|insertAdjacentHTML|document\.write|\beval\(|new Function/.test(src), `${file} uses an unsafe sink`);
    if (file.endsWith('.html')) {
      assert.ok(!/<script(?![^>]*\ssrc=)/i.test(src), `${file} has an inline script`);
      assert.ok(!/(src|href)="https?:/i.test(src), `${file} loads a remote resource`);
      assert.ok(!/\son\w+=/i.test(src), `${file} has an inline handler`);
    }
    if (file.endsWith('.css')) assert.ok(!/url\(\s*['"]?https?:|@import/i.test(src), `${file} loads remotely`);
  }
});

test('manifest keeps the pinned key and startup worker for the built-in new tab and search', () => {
  const manifest = JSON.parse(fs.readFileSync(path.join(ext, 'manifest.json'), 'utf8'));
  assert.ok(manifest.key && manifest.key.length > 100);
  assert.equal(manifest.chrome_url_overrides, undefined);
  assert.ok(manifest.permissions.includes('search'));
  assert.ok(fs.existsSync(path.join(ext, 'newtab.html')));
  const worker = fs.readFileSync(path.join(ext,'background.js'),'utf8');
  const imports = worker.match(/^importScripts\(([^)]*)\);/);
  assert.ok(imports);
  for (const name of ['naru-api.js','import.js','popup-tabs.js','history-bridge.js','attention.js']) {
    assert.ok(imports[1].includes(JSON.stringify(name)), 'Startup worker module '+name);
  }
  assert.match(worker,/naruApi\("POST", "\/v1\/ready"/);
});

// ---- new tab: the latest conversations and the routines (docs/CEF_R11_TASKS.md 4) -------------------------

const recentItem = (over = {}) => ({ conversation_id: 'c1', title: '고래 이야기', status: 'idle', updated_at_ms: 1794470000000, provider: 'openai-codex', model: 'gpt-x', ...over });
const withRecent = (items, routines = []) => D.sampleAi({ tasks: { items, attention: { approval: false }, last_finished: null }, routines: { items: routines }, agent_settings: { default_permission_mode: 'guard' } });
const cards = (root) => D.byRole(root, 'recent-card').map((card) => [card.attributes['data-id'], D.text(card).split('\n')[0]]);

test('new tab: the four latest conversations as cards, newest first, with their status', () => {
  const items = [1, 2, 3, 4, 5, 6].map((n) => recentItem({ conversation_id: `c${n}`, title: `대화 ${n}`, updated_at_ms: 1000 * n, status: n === 6 ? 'running' : n === 5 ? 'suspended' : 'idle' }));
  const { root } = mount('newtab', { ai: withRecent(items) });
  assert.equal(D.one(root, 'recent').hidden, false);
  assert.deepEqual(cards(root), [['c6', '대화 6'], ['c5', '대화 5'], ['c4', '대화 4'], ['c3', '대화 3']]);
  assert.deepEqual(D.byRole(root, 'recent-status').map((el) => el.textContent), ['진행 중', '확인 필요', '완료', '완료']);
  assert.deepEqual(D.byRole(root, 'recent-tab').map((tab) => [tab.textContent, tab.attributes['aria-selected']]), [['대화', 'true'], ['루틴', 'false']]);
});

test('new tab: a card opens its conversation here; a refusal stays on the page and says why', async () => {
  const { root, api, chrome } = mount('newtab', { ai: withRecent([recentItem({ conversation_id: 'c9' })]) });
  await D.one(root, 'recent-card').click();
  await flush();
  assert.deepEqual(api.commands, [{ type: 'ai_select_conversation', id: 'c9' }]);
  assert.deepEqual(chrome.log.updated, [[7, { url: 'chrome-extension://naru/conversation.html' }]]);
  const refused = mount('newtab', { ai: withRecent([recentItem()]), reply: (cmd) => (cmd.type === 'ai_select_conversation' ? { ok: false, error: '없는 대화입니다.' } : undefined) });
  await D.one(refused.root, 'recent-card').click();
  await flush();
  assert.equal(refused.chrome.log.updated.length, 0);
  assert.equal(D.one(refused.root, 'start-message').textContent, '없는 대화입니다.');
});

test('new tab: the routines tab lists the routines and leads to the routines page', async () => {
  const routines = [{ id: 'r1', name: '아침 뉴스', paused: false, next_run_at_ms: 1794470000000 }, { id: 'r2', name: '주간 정리', paused: true, next_run_at_ms: null }];
  const { root, chrome } = mount('newtab', { ai: withRecent([recentItem()], routines) });
  await D.byRole(root, 'recent-tab')[1].click();
  assert.deepEqual(cards(root), [['r1', '아침 뉴스'], ['r2', '주간 정리']]);
  assert.deepEqual(D.byRole(root, 'recent-status').map((el) => el.textContent), ['켜짐', '일시 정지']);
  assert.match(D.byRole(root, 'recent-time')[0].textContent, /^다음 실행 /);
  assert.equal(D.byRole(root, 'recent-time')[1].textContent, '예정된 실행 없음');
  await D.byRole(root, 'recent-card')[0].click();
  assert.deepEqual(chrome.log.updated, [[7, { url: 'chrome-extension://naru/routines.html' }]]);
  // a tab with nothing says so
  const none = mount('newtab', { ai: withRecent([recentItem()], []) });
  await D.byRole(none.root, 'recent-tab')[1].click();
  assert.equal(D.byRole(none.root, 'recent-card').length, 0);
  assert.equal(D.one(none.root, 'recent-empty').textContent, '루틴이 아직 없습니다.');
});

test('new tab: nothing recent is shown without the new runtime or when there is nothing', () => {
  const old = mount('newtab', { ai: D.sampleAi({ tasks: { items: [recentItem()], attention: { approval: false } } }) });
  assert.equal(D.one(old.root, 'recent').hidden, true);
  const empty = mount('newtab', { ai: withRecent([], []) });
  assert.equal(D.one(empty.root, 'recent').hidden, true);
});

test('new tab: the cards of the conversations leave out the runs of routines; a finished routine says so', async () => {
  const items = [
    recentItem({ conversation_id: 'c1', title: '내 대화', updated_at_ms: 1000 }),
    recentItem({ conversation_id: 'c2', title: '아침 뉴스', routine: true, updated_at_ms: 3000 }),
    recentItem({ conversation_id: 'c3', title: '아침 뉴스', routine: true, updated_at_ms: 2000 }),
  ];
  const routines = [{ id: 'r1', name: '한 번', paused: false, completed: true, next_run_at_ms: null }];
  const { root } = mount('newtab', { ai: withRecent(items, routines) });
  assert.deepEqual(cards(root), [['c1', '내 대화']]);
  await D.byRole(root, 'recent-tab')[1].click();
  assert.deepEqual(D.byRole(root, 'recent-status').map((el) => el.textContent), ['완료됨']);
  assert.equal(D.byRole(root, 'recent-time')[0].textContent, '');
  // only runs of routines: the tab of the conversations says there is none yet
  const only = mount('newtab', { ai: withRecent(items.slice(1), routines) });
  assert.equal(D.byRole(only.root, 'recent-card').length, 0);
  assert.equal(D.one(only.root, 'recent-empty').textContent, '대화가 아직 없습니다.');
});

// ---- new tab: the card of the conversation that waits (docs/CEF_R11_TASKS.md 4) ------------------------------

const waitingAi = (kind, text = '메일을 보낼까요?') => {
  const ai = withRecent([recentItem({ conversation_id: 'c7', title: '메일 보내기', status: 'suspended', updated_at_ms: 2000 }), recentItem({ conversation_id: 'c1', updated_at_ms: 1000 })]);
  ai.tasks.attention = { approval: true, run_id: null, conversation_id: 'c7', kind, text, session: { conversation_id: 'c7', suspension_id: 'w1', kind } };
  return ai;
};

test('new tab: a confirmation is answered on its card, and "확인" waits a moment after the card appeared', async () => {
  let time = 1000;
  const doc = D.makeDoc(); const api = D.fakeApi(); const chrome = D.fakeChrome(); const win = D.fakeWin();
  P.PAGES.newtab({ doc, win, chrome, api, now: () => time });
  api.commands.length = 0;
  api.push(waitingAi('action-confirmation'));
  const root = doc.app;
  const card = D.byRole(root, 'recent-card')[0];
  assert.equal(card.tagName, 'DIV');
  assert.equal(card.attributes['data-waiting'], 'action-confirmation');
  assert.equal(D.one(root, 'recent-open').textContent, '메일 보내기');
  assert.equal(D.one(root, 'recent-ask').textContent, '메일을 보낼까요?');
  assert.equal(D.one(root, 'recent-confirm').textContent, '확인');
  await D.one(root, 'recent-confirm').click();
  await flush();
  assert.deepEqual(api.commands, [], 'not taken right after the card appeared');
  time += 600;
  await D.one(root, 'recent-confirm').click();
  await flush();
  assert.deepEqual(api.commands, [{ type: 'ai_session_resolve', conversation_id: 'c7', suspension_id: 'w1', response: { verdict: 'confirm' } }]);
  // the other card is a card as before
  assert.equal(D.byRole(root, 'recent-card')[1].tagName, 'BUTTON');
});

test('new tab: 취소 and an instruction are taken at once; what was typed survives a repaint', async () => {
  const { root, api } = mount('newtab', { ai: waitingAi('action-confirmation') });
  await D.one(root, 'recent-cancel').click();
  await flush();
  assert.deepEqual(api.commands.at(-1), { type: 'ai_session_resolve', conversation_id: 'c7', suspension_id: 'w1', response: { verdict: 'cancel' } });
  const input = D.one(root, 'recent-instruction');
  input.value = '참조에 팀장님을 넣어 줘';
  await input.fire('input');
  assert.equal(D.one(root, 'recent-confirm').textContent, '지시 보내기');
  // another conversation changes: the list is painted again and the words stay
  const next = waitingAi('action-confirmation');
  next.tasks.items[1].updated_at_ms = 1500;
  api.push(next);
  assert.equal(D.one(root, 'recent-instruction').value, '참조에 팀장님을 넣어 줘');
  await D.one(root, 'recent-confirm').click();
  await flush();
  assert.deepEqual(api.commands.at(-1), { type: 'ai_session_resolve', conversation_id: 'c7', suspension_id: 'w1', response: { verdict: 'cancel', instruction: '참조에 팀장님을 넣어 줘' } });
});

test('new tab: an approval or a question leads to its conversation; a refused answer says why', async () => {
  for (const [kind, text] of [['approval', '파일 쓰기 · report.md'], ['ask-user-question', '어느 쪽으로 할까요?']]) {
    const { root, api, chrome } = mount('newtab', { ai: waitingAi(kind, text) });
    assert.equal(D.one(root, 'recent-ask').textContent, text);
    assert.equal(D.byRole(root, 'recent-confirm').length, 0);
    await D.one(root, 'recent-answer').click();
    await flush();
    assert.deepEqual(api.commands, [{ type: 'ai_select_conversation', id: 'c7' }]);
    assert.deepEqual(chrome.log.updated, [[7, { url: 'chrome-extension://naru/conversation.html' }]]);
  }
  const empty = mount('newtab', { ai: waitingAi('approval', '') });
  assert.equal(D.one(empty.root, 'recent-ask').textContent, '승인을 기다립니다.');
  const refused = mount('newtab', { ai: waitingAi('action-confirmation'), reply: (cmd) => (cmd.type === 'ai_session_resolve' ? { ok: false, error: '이미 답했습니다.' } : undefined) });
  await D.one(refused.root, 'recent-cancel').click();
  await flush();
  assert.equal(D.one(refused.root, 'start-message').textContent, '이미 답했습니다.');
  // a waiting conversation the core does not name stays a plain card
  const plain = withRecent([recentItem({ conversation_id: 'c7', status: 'suspended' })]);
  assert.equal(D.byRole(mount('newtab', { ai: plain }).root, 'recent-card')[0].tagName, 'BUTTON');
  assert.deepEqual(require(path.join(ext, 'ai-view.js')).normalizeTasks({ items: [], attention: { approval: true } }).attention, { approval: true });
});

test('newtab visibility lifecycle: listens only while shown, resumes on show/pageshow, one ai_status', async () => {
  const doc = D.makeDoc();
  const api = D.fakeApi();
  let subscribes = 0; let unsubscribes = 0;
  const base = api.subscribe;
  api.subscribe = (a, b) => { subscribes += 1; const off = base(a, b); return () => { unsubscribes += 1; off(); }; };
  const win = D.fakeWin();
  doc.visibilityState = 'hidden';
  P.PAGES.newtab({ doc, win, chrome: D.fakeChrome(), api });
  assert.equal(subscribes, 0, 'hidden newtab does not subscribe');
  assert.deepEqual(api.commands, []);
  doc.visibilityState = 'visible'; await doc.fire('visibilitychange');
  assert.equal(subscribes, 1);
  assert.deepEqual(api.commands, [{ type: 'ai_status' }]);
  api.push(D.sampleAi());
  const input = D.one(doc.app, 'start-input'); input.value = '초안';
  doc.visibilityState = 'hidden'; await doc.fire('visibilitychange');
  assert.equal(unsubscribes, 1);
  doc.visibilityState = 'visible'; await doc.fire('visibilitychange');
  assert.equal(subscribes, 2);
  for (const fn of win.listeners.pagehide || []) await fn({});
  assert.equal(unsubscribes, 2, 'pagehide stops');
  for (const fn of win.listeners.pageshow || []) await fn({ persisted: true });
  assert.equal(subscribes, 3, 'pageshow from bfcache resumes');
  assert.equal(input.value, '초안', 'draft kept');
  assert.deepEqual(api.commands, [{ type: 'ai_status' }], 'ai_status asked exactly once');
});


test('v1.4.0 sidepanel mounts NaruPageTranslate host controller for non-mini panel only', async () => {
  const doc = D.makeDoc();
  const translateCalls = [];
  const api = Object.assign(D.fakeApi(), {
    pageTranslate: async (payload) => {
      translateCalls.push(payload);
      if (payload.action === 'status') {
        return { ok: true, state: 'idle', targetLang: null, translatedCount: 0, limitReached: false };
      }
      return { ok: true, state: 'translated', targetLang: payload.target_lang || 'ko', translatedCount: 3, limitReached: false };
    },
  });
  const win = Object.assign(D.fakeWin(), { navigator: { userActivation: { isActive: true } } });
  const sidepanel = P.PAGES.sidepanel({ doc, win, chrome: D.fakeChrome(), api });
  await flush();
  assert.ok(sidepanel.pageTranslate, 'sidepanel mounts pageTranslate controller');
  assert.equal(D.byRole(doc.app, 'panel-page-translate').length, 1);
  const translateBar = D.one(doc.app, 'panel-page-translate');
  assert.equal(translateBar.getAttribute('id'), 'panel-page-translate');
  assert.equal(translateBar.hidden, true);
  const toggleBtn = D.one(doc.app, 'panel-translate-toggle');
  assert.equal(toggleBtn.getAttribute('aria-expanded'), 'false');
  assert.equal(toggleBtn.getAttribute('aria-controls'), 'panel-page-translate');
  await toggleBtn.click();
  assert.equal(translateBar.hidden, false);
  assert.equal(toggleBtn.getAttribute('aria-expanded'), 'true');
  await toggleBtn.click();
  assert.equal(translateBar.hidden, true);
  assert.equal(toggleBtn.getAttribute('aria-expanded'), 'false');
  assert.deepEqual(translateCalls[0], { action: 'status' });
  const res = await sidepanel.pageTranslate.translate({ isTrusted: true }, 'ko');
  assert.equal(res.ok, true);
  assert.equal(res.state, 'translated');

  const translatedDoc = D.makeDoc();
  const translatedApi = Object.assign(D.fakeApi(), {
    pageTranslate: async (payload) => {
      if (payload.action === 'status') {
        return { ok: true, state: 'translated', targetLang: 'ko', translatedCount: 2, limitReached: false };
      }
      return { ok: true, state: 'idle', targetLang: null, translatedCount: 0, limitReached: false };
    },
  });
  P.PAGES.sidepanel({ doc: translatedDoc, win: Object.assign(D.fakeWin(), { navigator: { userActivation: { isActive: true } } }), chrome: D.fakeChrome(), api: translatedApi });
  await flush();
  assert.equal(D.one(translatedDoc.app, 'panel-page-translate').hidden, false);
  assert.equal(D.one(translatedDoc.app, 'panel-translate-toggle').getAttribute('aria-expanded'), 'true');

  const miniDoc = D.makeDoc();
  const minichat = P.PAGES.minichat({ doc: miniDoc, win: D.fakeWin(), chrome: D.fakeChrome(), api });
  assert.equal(minichat.pageTranslate, undefined);
  assert.equal(D.byRole(miniDoc.app, 'panel-page-translate').length, 0);
  assert.equal(D.byRole(miniDoc.app, 'panel-translate-toggle').length, 0);
});

test('P3 newtab & sidepanel: submit IME guard, draft-mode button label, recent tablist arrows + tabpanel, and sidepanel chat tabpanel', async () => {
  const aiAgent = D.sampleAi({
    tasks: { items: [{ conversation_id: 'c1', title: '대화', status: 'idle', updated_at_ms: 1000, provider: 'openai-codex', model: 'gpt-x' }], attention: { approval: false } },
    routines: { items: [{ id: 'r1', name: '아침 루틴', paused: false }] },
    agent_settings: { default_permission_mode: 'guard' },
    agent: { available: true, enabled: true, mode: 'navigate' },
  });
  const { root, doc, chrome } = mount('newtab', { ai: aiAgent });
  const input = D.one(root, 'start-input');
  const form = D.one(root, 'start-form');

  // IME composing blocks ordinary form submit
  input.value = '한글';
  await input.fire('compositionstart');
  await form.fire('submit');
  assert.deepEqual(chrome.log.searched, []);
  await input.fire('compositionend');

  // Agent Ask mode distinguishes 초안 열기 from direct ask
  await D.one(root, 'mode-ask').click();
  assert.equal(D.text(D.one(root, 'start-submit')), '초안 열기');
  assert.equal(D.one(root, 'start-submit').getAttribute('title'), '대화 화면에 초안 열기');

  // Recent tablist ArrowRight switches to routines tabpanel & moves focus
  const [chatsTab, routinesTab] = D.byRole(root, 'recent-tab');
  const panel = D.one(root, 'recent-panel');
  assert.equal(panel.getAttribute('role'), 'tabpanel');
  assert.equal(panel.getAttribute('aria-labelledby'), chatsTab.getAttribute('id'));
  await chatsTab.fire('keydown', { key: 'ArrowRight' });
  assert.equal(routinesTab.getAttribute('aria-selected'), 'true');
  assert.equal(panel.getAttribute('aria-labelledby'), routinesTab.getAttribute('id'));
  assert.equal(doc.activeElement, routinesTab);

  // Sidepanel mounts dedicated chat panel directly without duplicate Tabs/Compare switchers
  const spDoc = D.makeDoc();
  P.PAGES.sidepanel({ doc: spDoc, win: D.fakeWin(), chrome: D.fakeChrome(), api: D.fakeApi() });
  assert.equal(D.one(spDoc.app, 'panel-chat').hidden, false);
  assert.equal(D.byRole(spDoc.app, 'panel-switch').length, 0);
});

test('delayed get_all after mid-save route exit or dispose cannot clobber open protected tabs search', async () => {
  const Catalog = require(path.join(ext, 'settings-catalog.js'));
  const UI = require(path.join(ext, 'settings-ui.js'));
  const Vault = require(path.join(ext, 'vault.js'));
  const Portability = require(path.join(ext, 'vault_portability.js'));
  const ContextActivity = require(path.join(ext, 'context-activity.js'));
  const vaultHtml = fs.readFileSync(path.join(ext, 'vault.html'), 'utf8');
  const ctxHtml = fs.readFileSync(path.join(ext, 'context-activity.html'), 'utf8');

  const store = new Map([['naru.settings.miniPopupEnabled', '1']]);
  const windows = new Set();
  const broadcastStorage = (ownerWin, key, newValue) => {
    for (const targetWin of windows) {
      if (targetWin === ownerWin) continue;
      for (const fn of [...(targetWin.listeners.storage || [])]) {
        fn({ key, newValue });
      }
    }
  };
  const makeStorage = (ownerWin) => ({
    getItem: (key) => (store.has(key) ? store.get(key) : null),
    setItem: (key, value) => {
      const next = String(value);
      store.set(key, next);
      broadcastStorage(ownerWin, key, next);
    },
    removeItem: (key) => {
      store.delete(key);
      broadcastStorage(ownerWin, key, null);
    },
  });
  const makeSettingsStorageMap = () => {
    let ownerWin = null;
    const map = {
      setOwner(win) { ownerWin = win; },
      get: (key) => store.get(key),
      set: (key, value) => {
        const next = String(value);
        store.set(key, next);
        broadcastStorage(ownerWin, key, next);
        return map;
      },
      delete: (key) => {
        const existed = store.delete(key);
        broadcastStorage(ownerWin, key, null);
        return existed;
      },
    };
    return map;
  };

  const makeRichDoc = () => {
    const doc = D.makeDoc();
    const removeListener = (target) => (type, fn) => {
      target.listeners[type] = target.listeners[type]?.filter((listener) => listener !== fn) || [];
    };
    doc.removeEventListener = removeListener(doc);
    doc.body.classList = { add() {} };
    const createElement = doc.createElement;
    doc.createElement = (tag) => {
      const node = Object.assign(createElement(tag), {
        removeEventListener: null,
        classList: {
          add(name) { node.className = `${node.className ? `${node.className} ` : ''}${name}`; },
          toggle() {},
        },
        append(...children) { children.forEach((child) => node.appendChild(child)); },
        replaceChildren(...children) {
          for (const child of [...node.children]) node.removeChild(child);
          node.append(...children);
        },
        querySelectorAll(selector) {
          const tags = selector.split(',').map((item) => item.trim().toUpperCase());
          return D.all(node, (el) => el !== node && tags.includes(el.tagName));
        },
        showModal() { node.open = true; },
        close() { node.open = false; },
        getBoundingClientRect() { return { top: 0, left: 0, width: 40 }; },
      });
      node.removeEventListener = removeListener(node);
      Object.defineProperty(node, 'firstChild', { get: () => node.children[0] || null });
      return node;
    };
    return doc;
  };

  let vaultReloads = 0;
  const vaultDoc = makeRichDoc();
  const vaultNodes = new Map(Array.from(vaultHtml.matchAll(/<(\w+)\b[^>]*\bid="([\w-]+)"/g),
    ([, tag, id]) => [id, Object.assign(vaultDoc.createElement(tag), { id })]));
  vaultDoc.getElementById = (id) => vaultNodes.get(id);
  vaultNodes.get('vault-settings').hidden = vaultNodes.get('vault-management').hidden = true;
  vaultNodes.get('vault-management').remove = () => vaultNodes.delete('vault-management');
  vaultNodes.get('vault-add').append(vaultNodes.get('vault-name'), vaultNodes.get('vault-generate'), vaultNodes.get('vault-add-totp'));
  const vaultWin = Object.assign(D.fakeWin(), {
    document: vaultDoc,
    chrome: D.fakeChrome(),
    NaruSettingsCatalog: Catalog,
    NaruSettingsUI: UI,
    NaruVaultPortability: Portability,
    location: { pathname: '/vault.html', hash: '#settings-passwords', assign() {}, reload: () => { vaultReloads += 1; } },
    history: { state: null, pushState(state) { this.state = state; } },
    navigator: { userActivation: { isActive: true } },
    naruApi: async (_m, _u, body) => ({
      json: body?.action === 'lock_status'
        ? { ok: true, lock: { state: 'uninitialized', hasMasterPassword: false, hasWindowsHello: false, hasRecoveryKey: false, remainingIdleSecs: null, backoffRemainingSecs: 0, failedAttempts: 0 } }
        : { ok: true, names: [] },
    }),
  });
  vaultWin.removeEventListener = (type, fn) => {
    vaultWin.listeners[type] = vaultWin.listeners[type]?.filter((listener) => listener !== fn) || [];
  };
  vaultWin.top = vaultWin;
  vaultWin.localStorage = makeStorage(vaultWin);
  windows.add(vaultWin);
  const stopVault = Vault.start(vaultWin);

  let ctxReloads = 0;
  const ctxDoc = makeRichDoc();
  const ctxNodes = new Map(Array.from(ctxHtml.matchAll(/<(\w+)[^>]* id="(activity-[^"]+)"/g),
    ([, tag, id]) => [id, Object.assign(ctxDoc.createElement(tag), { id })]));
  ctxDoc.getElementById = (id) => ctxNodes.get(id);
  const ctxTarget = ctxNodes.get('activity-settings-root');
  const ctxMgmt = ctxNodes.get('activity-management');
  ctxTarget.hidden = ctxMgmt.hidden = true;
  ctxMgmt.remove = () => ctxMgmt.parentNode?.removeChild(ctxMgmt);
  for (const node of [ctxTarget, ctxMgmt, ctxNodes.get('activity-confirm')]) ctxDoc.body.appendChild(node);
  const ctxWin = Object.assign(D.fakeWin(), {
    document: ctxDoc,
    chrome: D.fakeChrome(),
    NaruSettingsCatalog: Catalog,
    NaruSettingsUI: UI,
    location: { pathname: '/context-activity.html', hash: '#settings-context', assign() {}, reload: () => { ctxReloads += 1; } },
    navigator: { userActivation: { isActive: true } },
    naruApi: {
      contextActivity: async () => ({ ok: true, enabled: false, collecting: false, ocr_available: false, busy: false, revision: '1', domains: [], apps: [], retention_days: 7, days: [], error: null }),
    },
  });
  ctxWin.removeEventListener = (type, fn) => {
    ctxWin.listeners[type] = ctxWin.listeners[type]?.filter((listener) => listener !== fn) || [];
  };
  ctxWin.top = ctxWin;
  ctxWin.localStorage = makeStorage(ctxWin);
  windows.add(ctxWin);
  const ctxReady = ContextActivity.start(ctxWin);
  await flush();
  await ctxReady;

  const searchOptions = async (root, query) => {
    const input = D.all(root, (node) => node.getAttribute('role') === 'combobox')[0];
    const list = D.all(root, (node) => node.getAttribute('role') === 'listbox')[0];
    input.focus();
    input.value = query;
    await input.fire('input');
    return D.all(list, (node) => node.getAttribute('role') === 'option').map(D.text);
  };
  const assertMiniPopupShortcutVisible = async (root, visible) => {
    const miniHits = await searchOptions(root, '미니 팝업');
    assert.equal(miniHits.some((text) => text.includes('키보드 단축키') || text.includes('기본값으로 복원')), visible);
    const kbdHits = await searchOptions(root, '키보드 단축키');
    assert.equal(kbdHits.some((text) => text.includes('미니 팝업')), visible);
  };

  const vaultRoot = vaultNodes.get('vault-settings');
  await assertMiniPopupShortcutVisible(vaultRoot, true);
  await assertMiniPopupShortcutVisible(ctxTarget, true);

  let miniEnabled = true;
  let resolveGetAll;
  let resolveSetMini;
  const settingsApi = Object.assign(
    async (_method, endpoint, body) => {
      if (endpoint === '/v1/shortcuts' && body?.action === 'recording') return { status: 200, json: { ok: true, recording: body.active } };
      if (endpoint === '/v1/shortcuts') return { status: 200, json: { ok: true, shortcuts: [{ command: 'open_mini_popup', chord: null, default_chord: null }] } };
      return { status: 404, json: { ok: false } };
    },
    {
      async settingsControls(req) {
        if (req.op === 'get_all') return new Promise((resolve) => { resolveGetAll = resolve; });
        if (req.op === 'get_mini_popup') return { ok: true, mini_popup_enabled: miniEnabled, chord: null, global_hotkey_registered: false };
        if (req.op === 'set_mini_popup_enabled') {
          return new Promise((resolve) => {
            resolveSetMini = (next) => {
              miniEnabled = next;
              resolve({ ok: true, mini_popup_enabled: miniEnabled, chord: null, global_hotkey_registered: false });
            };
          });
        }
        return { ok: true };
      },
    },
  );
  const settingsStorage = makeSettingsStorageMap();
  const settingsMount = D.mountSettings({ hash: '#mini-popup', api: settingsApi, storage: settingsStorage });
  settingsStorage.setOwner(settingsMount.win);
  windows.add(settingsMount.win);
  await flush();
  assert.ok(resolveGetAll, 'get_all should still be pending');

  const miniToggle = D.all(settingsMount.root, (node) => node.getAttribute('role') === 'switch')[0];
  const togglePending = miniToggle.fire('click', { isTrusted: true, detail: 0 });
  await flush();
  assert.ok(resolveSetMini, 'set_mini_popup_enabled should be in flight');

  await settingsMount.win.setHash('general');
  resolveSetMini(false);
  await togglePending;

  resolveGetAll({ ok: true, mini_popup_enabled: true, settings: { mini_popup_enabled: true } });
  await flush();

  assert.equal(miniEnabled, false);
  assert.equal(store.get('naru.settings.miniPopupEnabled'), '0');
  assert.equal(vaultReloads, 0);
  assert.equal(ctxReloads, 0);
  await assertMiniPopupShortcutVisible(settingsMount.root, false);
  await assertMiniPopupShortcutVisible(vaultRoot, false);
  await assertMiniPopupShortcutVisible(ctxTarget, false);

  // Also verify dispose() mid-save still updates storage and resists a subsequent stale get_all.
  miniEnabled = true;
  store.set('naru.settings.miniPopupEnabled', '1');
  broadcastStorage(null, 'naru.settings.miniPopupEnabled', '1');
  settingsMount.page.dispose();
  windows.delete(settingsMount.win);

  let resolveDisposeGetAll;
  let resolveDisposeSetMini;
  const disposeApi = Object.assign(
    settingsApi,
    {
      async settingsControls(req) {
        if (req.op === 'get_all') return new Promise((resolve) => { resolveDisposeGetAll = resolve; });
        if (req.op === 'get_mini_popup') return { ok: true, mini_popup_enabled: miniEnabled, chord: null, global_hotkey_registered: false };
        if (req.op === 'set_mini_popup_enabled') {
          return new Promise((resolve) => {
            resolveDisposeSetMini = (next) => {
              miniEnabled = next;
              resolve({ ok: true, mini_popup_enabled: miniEnabled, chord: null, global_hotkey_registered: false });
            };
          });
        }
        return { ok: true };
      },
    },
  );
  const disposeStorage = makeSettingsStorageMap();
  const disposeMount = D.mountSettings({ hash: '#mini-popup', api: disposeApi, storage: disposeStorage });
  disposeStorage.setOwner(disposeMount.win);
  windows.add(disposeMount.win);
  await flush();
  const disposeToggle = D.all(disposeMount.root, (node) => node.getAttribute('role') === 'switch')[0];
  const disposeTogglePending = disposeToggle.fire('click', { isTrusted: true, detail: 0 });
  await flush();
  disposeMount.page.dispose();
  windows.delete(disposeMount.win);
  resolveDisposeSetMini(false);
  await disposeTogglePending;
  resolveDisposeGetAll({ ok: true, mini_popup_enabled: true, settings: { mini_popup_enabled: true } });
  await flush();

  assert.equal(miniEnabled, false);
  assert.equal(store.get('naru.settings.miniPopupEnabled'), '0');
  assert.equal(vaultReloads, 0);
  assert.equal(ctxReloads, 0);
  await assertMiniPopupShortcutVisible(vaultRoot, false);
  await assertMiniPopupShortcutVisible(ctxTarget, false);
  stopVault?.();
});

test('two Settings tabs + open protected tabs resist all 4 queued storage and stale read races', async () => {
  const Catalog = require(path.join(ext, 'settings-catalog.js'));
  const UI = require(path.join(ext, 'settings-ui.js'));
  const Vault = require(path.join(ext, 'vault.js'));
  const Portability = require(path.join(ext, 'vault_portability.js'));
  const ContextActivity = require(path.join(ext, 'context-activity.js'));
  const vaultHtml = fs.readFileSync(path.join(ext, 'vault.html'), 'utf8');
  const ctxHtml = fs.readFileSync(path.join(ext, 'context-activity.html'), 'utf8');

  const searchOptions = async (root, query) => {
    const input = D.all(root, (node) => node.getAttribute('role') === 'combobox')[0];
    const list = D.all(root, (node) => node.getAttribute('role') === 'listbox')[0];
    input.focus();
    input.value = query;
    await input.fire('input');
    return D.all(list, (node) => node.getAttribute('role') === 'option').map(D.text);
  };
  const assertMiniPopupShortcutVisible = async (root, visible, label) => {
    const miniHits = await searchOptions(root, '미니 팝업');
    assert.equal(miniHits.some((text) => text.includes('키보드 단축키') || text.includes('기본값으로 복원')), visible, `${label} mini`);
    const kbdHits = await searchOptions(root, '키보드 단축키');
    assert.equal(kbdHits.some((text) => text.includes('미니 팝업')), visible, `${label} kbd`);
  };
  const makeRichDoc = () => {
    const doc = D.makeDoc();
    const removeListener = (target) => (type, fn) => {
      target.listeners[type] = target.listeners[type]?.filter((listener) => listener !== fn) || [];
    };
    doc.removeEventListener = removeListener(doc);
    doc.body.classList = { add() {} };
    const createElement = doc.createElement;
    doc.createElement = (tag) => {
      const node = Object.assign(createElement(tag), {
        removeEventListener: null,
        classList: {
          add(name) { node.className = `${node.className ? `${node.className} ` : ''}${name}`; },
          toggle() {},
        },
        append(...children) { children.forEach((child) => node.appendChild(child)); },
        replaceChildren(...children) {
          for (const child of [...node.children]) node.removeChild(child);
          node.append(...children);
        },
        querySelectorAll(selector) {
          const tags = selector.split(',').map((item) => item.trim().toUpperCase());
          return D.all(node, (el) => el !== node && tags.includes(el.tagName));
        },
        showModal() { node.open = true; },
        close() { node.open = false; },
        getBoundingClientRect() { return { top: 0, left: 0, width: 40 }; },
      });
      node.removeEventListener = removeListener(node);
      Object.defineProperty(node, 'firstChild', { get: () => node.children[0] || null });
      return node;
    };
    return doc;
  };

  for (const mode of ['get_all:storage_first', 'get_all:reply_first', 'get_mini_popup:storage_first', 'get_mini_popup:reply_first']) {
    const store = new Map([
      ['naru.settings.miniPopupEnabled', '1'],
      ['naru.settings.miniPopupEnabled.seq', '1'],
    ]);
    const windows = new Set();
    const queuedEvents = [];
    const queueStorageEvent = (ownerWin, key, newValue) => {
      queuedEvents.push(() => {
        for (const targetWin of windows) {
          if (targetWin === ownerWin) continue;
          for (const fn of [...(targetWin.listeners.storage || [])]) {
            fn({ key, newValue });
          }
        }
      });
    };
    const flushStorageEvents = () => {
      while (queuedEvents.length > 0) {
        const dispatch = queuedEvents.shift();
        dispatch();
      }
    };
    const makeStorage = (ownerWin) => ({
      getItem: (key) => (store.has(key) ? store.get(key) : null),
      setItem: (key, value) => {
        const next = String(value);
        store.set(key, next);
        queueStorageEvent(ownerWin, key, next);
      },
      removeItem: (key) => {
        store.delete(key);
        queueStorageEvent(ownerWin, key, null);
      },
    });
    const makeSettingsStorageMap = () => {
      let ownerWin = null;
      const map = {
        setOwner(win) { ownerWin = win; },
        get: (key) => store.get(key),
        set: (key, value) => {
          const next = String(value);
          store.set(key, next);
          queueStorageEvent(ownerWin, key, next);
          return map;
        },
        delete: (key) => {
          const existed = store.delete(key);
          queueStorageEvent(ownerWin, key, null);
          return existed;
        },
      };
      return map;
    };

    let vaultReloads = 0;
    const vaultDoc = makeRichDoc();
    const vaultNodes = new Map(Array.from(vaultHtml.matchAll(/<(\w+)\b[^>]*\bid="([\w-]+)"/g),
      ([, tag, id]) => [id, Object.assign(vaultDoc.createElement(tag), { id })]));
    vaultDoc.getElementById = (id) => vaultNodes.get(id);
    vaultNodes.get('vault-settings').hidden = vaultNodes.get('vault-management').hidden = true;
    vaultNodes.get('vault-management').remove = () => vaultNodes.delete('vault-management');
    vaultNodes.get('vault-add').append(vaultNodes.get('vault-name'), vaultNodes.get('vault-generate'), vaultNodes.get('vault-add-totp'));
    const vaultWin = Object.assign(D.fakeWin(), {
      document: vaultDoc,
      chrome: D.fakeChrome(),
      NaruSettingsCatalog: Catalog,
      NaruSettingsUI: UI,
      NaruVaultPortability: Portability,
      location: { pathname: '/vault.html', hash: '#settings-passwords', assign() {}, reload: () => { vaultReloads += 1; } },
      history: { state: null, pushState(state) { this.state = state; } },
      navigator: { userActivation: { isActive: true } },
      naruApi: async (_m, _u, body) => ({
        json: body?.action === 'lock_status'
          ? { ok: true, lock: { state: 'uninitialized', hasMasterPassword: false, hasWindowsHello: false, hasRecoveryKey: false, remainingIdleSecs: null, backoffRemainingSecs: 0, failedAttempts: 0 } }
          : { ok: true, names: [] },
      }),
    });
    vaultWin.removeEventListener = (type, fn) => {
      vaultWin.listeners[type] = vaultWin.listeners[type]?.filter((listener) => listener !== fn) || [];
    };
    vaultWin.localStorage = makeStorage(vaultWin);
    vaultWin.top = vaultWin;
    windows.add(vaultWin);
    const stopVault = Vault.start(vaultWin);

    let ctxReloads = 0;
    const ctxDoc = makeRichDoc();
    const ctxNodes = new Map(Array.from(ctxHtml.matchAll(/<(\w+)[^>]* id="(activity-[^"]+)"/g),
      ([, tag, id]) => [id, Object.assign(ctxDoc.createElement(tag), { id })]));
    ctxDoc.getElementById = (id) => ctxNodes.get(id);
    const ctxTarget = ctxNodes.get('activity-settings-root');
    const ctxMgmt = ctxNodes.get('activity-management');
    ctxTarget.hidden = ctxMgmt.hidden = true;
    ctxMgmt.remove = () => ctxMgmt.parentNode?.removeChild(ctxMgmt);
    for (const node of [ctxTarget, ctxMgmt, ctxNodes.get('activity-confirm')]) ctxDoc.body.appendChild(node);
    const ctxWin = Object.assign(D.fakeWin(), {
      document: ctxDoc,
      chrome: D.fakeChrome(),
      NaruSettingsCatalog: Catalog,
      NaruSettingsUI: UI,
      location: { pathname: '/context-activity.html', hash: '#settings-context', assign() {}, reload: () => { ctxReloads += 1; } },
      navigator: { userActivation: { isActive: true } },
      naruApi: {
        contextActivity: async () => ({ ok: true, enabled: false, collecting: false, ocr_available: false, busy: false, revision: '1', domains: [], apps: [], retention_days: 7, days: [], error: null }),
      },
    });
    ctxWin.removeEventListener = (type, fn) => {
      ctxWin.listeners[type] = ctxWin.listeners[type]?.filter((listener) => listener !== fn) || [];
    };
    ctxWin.localStorage = makeStorage(ctxWin);
    ctxWin.top = ctxWin;
    windows.add(ctxWin);
    const ctxReady = ContextActivity.start(ctxWin);
    await flush();
    await ctxReady;

    const vaultRoot = vaultNodes.get('vault-settings');
    await assertMiniPopupShortcutVisible(vaultRoot, true, `${mode}:init-vault`);
    await assertMiniPopupShortcutVisible(ctxTarget, true, `${mode}:init-ctx`);

    let miniEnabled = true;
    let resolveTabASetMini;
    const makeShortcutsApi = () => async (_method, endpoint, body) => {
      if (endpoint === '/v1/shortcuts' && body?.action === 'recording') return { status: 200, json: { ok: true, recording: body.active } };
      if (endpoint === '/v1/shortcuts') return { status: 200, json: { ok: true, shortcuts: [{ command: 'open_mini_popup', chord: null, default_chord: null }] } };
      return { status: 404, json: { ok: false } };
    };
    const tabAApi = Object.assign(makeShortcutsApi(), {
      async settingsControls(req) {
        if (req.op === 'get_all') return { ok: true, mini_popup_enabled: miniEnabled, settings: { mini_popup_enabled: miniEnabled } };
        if (req.op === 'get_mini_popup') return { ok: true, mini_popup_enabled: miniEnabled, chord: null, global_hotkey_registered: false };
        if (req.op === 'set_mini_popup_enabled') {
          return new Promise((resolve) => {
            resolveTabASetMini = (next) => {
              miniEnabled = next;
              resolve({ ok: true, mini_popup_enabled: miniEnabled, chord: null, global_hotkey_registered: false });
            };
          });
        }
        return { ok: true };
      },
    });
    const [pendingOp, order] = mode.split(':');
    let resolveTabBStale;
    const tabBApi = Object.assign(makeShortcutsApi(), {
      async settingsControls(req) {
        if (req.op === 'get_all') {
          if (pendingOp === 'get_all') return new Promise((resolve) => { resolveTabBStale = resolve; });
          return { ok: true, mini_popup_enabled: true, settings: { mini_popup_enabled: true } };
        }
        if (req.op === 'get_mini_popup') {
          if (pendingOp === 'get_mini_popup') return new Promise((resolve) => { resolveTabBStale = resolve; });
          return { ok: true, mini_popup_enabled: true, chord: null, global_hotkey_registered: false };
        }
        return { ok: true };
      },
    });

    const storageA = makeSettingsStorageMap();
    const tabA = D.mountSettings({ hash: '#mini-popup', api: tabAApi, storage: storageA });
    storageA.setOwner(tabA.win);
    windows.add(tabA.win);

    const storageB = makeSettingsStorageMap();
    const tabB = D.mountSettings({ hash: pendingOp === 'get_mini_popup' ? '#mini-popup' : '#general', api: tabBApi, storage: storageB });
    storageB.setOwner(tabB.win);
    windows.add(tabB.win);

    await flush();
    assert.ok(resolveTabBStale, `${mode}: Tab B ${pendingOp} should be pending`);

    const tabAToggle = D.all(tabA.root, (node) => node.getAttribute('role') === 'switch')[0];
    const tabATogglePending = tabAToggle.fire('click', { isTrusted: true, detail: 0 });
    await flush();
    assert.ok(resolveTabASetMini, `${mode}: Tab A set_mini_popup_enabled should be in flight`);

    await tabA.win.setHash('general');
    resolveTabASetMini(false);
    await tabATogglePending;
    await flush();

    const staleReply = pendingOp === 'get_all'
      ? { ok: true, mini_popup_enabled: true, settings: { mini_popup_enabled: true } }
      : { ok: true, mini_popup_enabled: true, chord: null, global_hotkey_registered: false };
    if (order === 'storage_first') {
      flushStorageEvents();
      await flush();
      resolveTabBStale(staleReply);
      await flush();
    } else {
      resolveTabBStale(staleReply);
      await flush();
      flushStorageEvents();
      await flush();
    }

    assert.equal(miniEnabled, false, `${mode}: host miniEnabled`);
    assert.equal(store.get('naru.settings.miniPopupEnabled'), '0', `${mode}: localStorage mirror`);
    assert.equal(vaultReloads, 0, `${mode}: vaultReloads`);
    assert.equal(ctxReloads, 0, `${mode}: ctxReloads`);
    await assertMiniPopupShortcutVisible(tabA.root, false, `${mode}:tabA`);
    await assertMiniPopupShortcutVisible(tabB.root, false, `${mode}:tabB`);
    await assertMiniPopupShortcutVisible(vaultRoot, false, `${mode}:vault`);
    await assertMiniPopupShortcutVisible(ctxTarget, false, `${mode}:ctx`);

    tabA.page.dispose();
    tabB.page.dispose();
    stopVault?.();
  }
});

test('sidepanel selection prompt wakes without polling timer, requires consumed:true, and preserves existing draft', async () => {
  const spDoc = D.makeDoc();
  const win = D.fakeWin();
  win.setInterval = () => { throw new Error('should not register selection interval'); };
  let pending = null;
  let consumeOk = false;
  const api = {
    ...D.fakeApi(),
    async selectionPrompt(req) {
      if (req.action === 'peek') return { ok: true, pending };
      if (req.action === 'consume') return consumeOk ? { ok: true, consumed: true } : { ok: true, consumed: false };
      return { ok: false };
    },
  };
  P.PAGES.sidepanel({ doc: spDoc, win, chrome: D.fakeChrome(), api });
  const prompt = D.one(spDoc.app, 'prompt');
  prompt.value = '기존 초안';

  pending = { seq: 11, prompt: '선택한 문장' };
  for (const fn of win.listeners['naru:selection-prompt'] || []) await fn();
  await flush();
  assert.equal(prompt.value, '기존 초안');

  consumeOk = true;
  for (const fn of win.listeners['naru:selection-prompt'] || []) await fn();
  await flush();
  assert.equal(prompt.value, '기존 초안\n\n선택한 문장');

  // Re-entrant wakeup during an in-flight peek re-peeks once after it settles.
  let releasePeek;
  let peeks = 0;
  const origSel = api.selectionPrompt;
  api.selectionPrompt = async (req) => {
    if (req.action === 'peek' && peeks === 0) {
      peeks += 1;
      return new Promise((resolve) => { releasePeek = () => resolve({ ok: true, pending: null }); });
    }
    return origSel(req);
  };
  const inFlight = Promise.all((win.listeners['naru:selection-prompt'] || []).map((fn) => fn()));
  pending = { seq: 12, prompt: '두번째 문장' };
  await Promise.all((win.listeners['naru:selection-prompt'] || []).map((fn) => fn()));
  releasePeek();
  await inFlight;
  await flush();
  assert.equal(prompt.value, '기존 초안\n\n선택한 문장\n\n두번째 문장');
});
