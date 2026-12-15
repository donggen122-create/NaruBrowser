'use strict';
// New tab preferences: default Search/Ask mode and the number of recent cards (profile-local chrome.storage.local).
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const P = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'pages.js'));
const { createNaruApi } = require('../../cef-host/extension/naru-api.js');
const flush = async () => { for (let i = 0; i < 5; i++) await new Promise((resolve) => setImmediate(resolve)); };
const MODE = 'naru.newtab.defaultMode';
const COUNT = 'naru.newtab.recentCount';

// A storage area of one profile shared by every page of the test; `fail` makes it throw like an unavailable store.
function fakeStorage(initial = {}, { fail = false } = {}) {
  const data = { ...initial };
  const listeners = new Set();
  const store = {
    data, sets: [], fail,
    local: {
      get: async (keys) => { if (store.fail) throw new Error('unavailable'); const out = {}; for (const k of [].concat(keys)) if (k in data) out[k] = data[k]; return out; },
      set: async (items) => {
        if (store.fail) throw new Error('unavailable');
        const changes = {};
        for (const [k, v] of Object.entries(items)) { changes[k] = { oldValue: data[k], newValue: v }; data[k] = v; }
        store.sets.push(items);
        for (const fn of listeners) fn(changes, 'local');
      },
    },
    onChanged: { addListener: (fn) => listeners.add(fn), removeListener: (fn) => listeners.delete(fn) },
  };
  return store;
}

const item = (n) => ({ conversation_id: `c${n}`, title: `대화 ${n}`, status: 'idle', updated_at_ms: 1000 * n, provider: 'openai-codex', model: 'gpt-x' });
const ai = () => D.sampleAi({ tasks: { items: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10].map(item), attention: { approval: false }, last_finished: null }, routines: { items: [] }, agent_settings: { default_permission_mode: 'guard' } });

async function mount(name, storage, api = D.fakeApi()) {
  const doc = D.makeDoc();
  const chrome = D.fakeChrome();
  if (storage) chrome.storage = storage;
  const win = D.fakeWin();
  const page = P.PAGES[name]({ doc, win, chrome, api });
  api.push(ai());
  await flush();
  return { doc, api, chrome, win, page, root: doc.app };
}
const pressed = (root) => [D.one(root, 'mode-search').attributes['aria-pressed'], D.one(root, 'mode-ask').attributes['aria-pressed']];
const cardIds = (root) => D.byRole(root, 'recent-card').map((c) => c.attributes['data-id']);
async function chooseCount(select, value) {
  select.value = value;
  await select.fire('change', { isTrusted: true });
  await flush();
}

function modeControls(root) {
  const rows = D.all(root, (node) => node.getAttribute('data-settings-row') === 'new-tab-mode');
  assert.equal(rows.length, 1, 'expected a single new-tab-mode row');
  const [row] = rows;
  const groups = D.all(row, (node) => node.getAttribute('role') === 'radiogroup');
  assert.equal(groups.length, 1);
  assert.equal(groups[0].getAttribute('aria-label'), '새 탭 모드');
  const radios = D.all(groups[0], (node) => node.getAttribute('role') === 'radio');
  assert.deepEqual(radios.map((radio) => radio.textContent), ['검색', '질문']);
  return { row, radios, checked: () => radios.map((radio) => radio.getAttribute('aria-checked')) };
}

function navigationApi(fetch) {
  const { newtabNavigate, newtabSearch } = createNaruApi({ fetch });
  return Object.assign(D.fakeApi(), { newtabNavigate, newtabSearch });
}

test('default mode: unset, unknown, corrupt or unavailable storage fall back to Search', async () => {
  for (const storage of [undefined, fakeStorage(), fakeStorage({ [MODE]: 'bogus' }), fakeStorage({ [MODE]: { x: 1 } }), fakeStorage({ [MODE]: 'ask' }, { fail: true })]) {
    const { root } = await mount('newtab', storage);
    assert.deepEqual(pressed(root), ['true', 'false']);
  }
});

test('default mode: Ask opens a new tab in Ask without submitting anything', async () => {
  const storage = fakeStorage({ [MODE]: 'ask' });
  const { root, api, chrome } = await mount('newtab', storage);
  assert.deepEqual(pressed(root), ['false', 'true']);
  assert.equal(D.one(root, 'start-submit').attributes.title, '묻기');
  assert.deepEqual(api.commands.filter((c) => c.type === 'ai_send'), []);
  assert.deepEqual(chrome.log.searched, []);
  assert.deepEqual(storage.sets, []);
});

test('default mode: switching in one tab never changes the stored default or other tabs', async () => {
  const storage = fakeStorage({ [MODE]: 'ask' });
  const a = await mount('newtab', storage);
  await D.one(a.root, 'mode-search').click();
  assert.deepEqual(pressed(a.root), ['true', 'false']);
  assert.deepEqual(storage.sets, []);
  assert.equal(storage.data[MODE], 'ask');
  const b = await mount('newtab', storage);
  assert.deepEqual(pressed(b.root), ['false', 'true']);
  // A change of the default later does not move a tab that is already open.
  await storage.local.set({ [MODE]: 'search' });
  assert.deepEqual(pressed(b.root), ['false', 'true']);
});

test('default mode: a visitor who switched before the preference loaded keeps their choice', async () => {
  const storage = fakeStorage({ [MODE]: 'ask' });
  const doc = D.makeDoc();
  const chrome = D.fakeChrome(); chrome.storage = storage;
  const get = storage.local.get; let release; const gate = new Promise((r) => { release = r; });
  storage.local.get = async (k) => { await gate; return get(k); };
  P.PAGES.newtab({ doc, win: D.fakeWin(), chrome, api: D.fakeApi() });
  await D.one(doc.app, 'mode-search').click();
  release(); await flush();
  assert.deepEqual(pressed(doc.app), ['true', 'false']);
});

test('recent count: default 4, honours 0/2/8, falls back for unknown values and unavailable storage', async () => {
  assert.deepEqual(cardIds((await mount('newtab')).root), ['c10', 'c9', 'c8', 'c7']);
  for (const [stored, expected] of [[2, 2], [8, 8], [4, 4], [3, 4], ['8', 4], [-1, 4], [null, 4], [{ a: 1 }, 4]]) {
    const { root } = await mount('newtab', fakeStorage({ [COUNT]: stored }));
    assert.equal(cardIds(root).length, expected, `stored ${JSON.stringify(stored)}`);
  }
  assert.equal(cardIds((await mount('newtab', fakeStorage({ [COUNT]: 8 }, { fail: true }))).root).length, 4);
});

test('recent count: 0 hides the whole recent section', async () => {
  const { root } = await mount('newtab', fakeStorage({ [COUNT]: 0 }));
  assert.equal(D.one(root, 'recent').hidden, true);
  assert.deepEqual(cardIds(root), []);
});

test('recent count: a change reaches open new tabs and keeps typed text, mode and focus', async () => {
  const storage = fakeStorage({ [COUNT]: 4 });
  const { root } = await mount('newtab', storage);
  await D.one(root, 'mode-ask').click();
  const input = D.one(root, 'start-input');
  input.value = '고래 이야기'; input.focus(); input.setSelectionRange(1, 3);
  await storage.local.set({ [COUNT]: 2 });
  assert.equal(cardIds(root).length, 2);
  await storage.local.set({ [COUNT]: 0 });
  assert.equal(D.one(root, 'recent').hidden, true);
  await storage.local.set({ [COUNT]: 8 });
  assert.equal(cardIds(root).length, 8);
  assert.equal(D.one(root, 'start-input').value, '고래 이야기');
  assert.deepEqual(input.selection, [1, 3]);
  assert.equal(input.doc.activeElement, input);
  assert.deepEqual(pressed(root), ['false', 'true']);
  // A corrupt value arriving by event also falls back to the default.
  await storage.local.set({ [COUNT]: 'many' });
  assert.equal(cardIds(root).length, 4);
});

test('settings: General shows the stored Search/Ask mode and writes both choices without an AI subscription', async (t) => {
  const storage = fakeStorage({ [MODE]: 'ask', [COUNT]: 8 });
  const { root, api, page } = D.mountSettings({ hash: '#general', chrome: { ...D.fakeChrome(), storage } });
  t.after(() => page.dispose());
  await flush();
  const { radios: [search, ask], checked } = modeControls(root);
  assert.deepEqual(checked(), ['false', 'true']);
  assert.equal(api.subscribers.size, 0);
  assert.equal(D.byRole(root, 'newtab-recent-count').length, 0);
  assert.deepEqual(storage.sets, []);

  await search.fire('click', { isTrusted: true });
  await flush();
  assert.deepEqual(checked(), ['true', 'false']);
  await ask.fire('click', { isTrusted: true });
  await flush();
  assert.deepEqual(checked(), ['false', 'true']);
  assert.deepEqual(storage.sets, [{ [MODE]: 'search' }, { [MODE]: 'ask' }]);
  assert.equal(storage.data[COUNT], 8);
  assert.equal(api.subscribers.size, 0);
});

test('settings: General and Devices show defaults and keep the previous values with row errors on rejected saves', async (t) => {
  const none = D.mountSettings({ hash: '#devices' });
  t.after(() => none.page.dispose());
  await flush();
  assert.equal(D.one(none.root, 'newtab-recent-count').value, '4');

  const storage = fakeStorage({ [COUNT]: 8 });
  const general = D.mountSettings({ hash: '#general', chrome: { ...D.fakeChrome(), storage } });
  const devices = D.mountSettings({ hash: '#devices', chrome: { ...D.fakeChrome(), storage } });
  t.after(() => general.page.dispose());
  t.after(() => devices.page.dispose());
  await flush();

  const { row, radios: [, ask], checked } = modeControls(general.root);
  const count = D.one(devices.root, 'newtab-recent-count');
  const status = D.one(devices.root, 'newtab-pref-status');
  assert.deepEqual(checked(), ['true', 'false']);
  assert.equal(count.value, '8');
  assert.equal(status.textContent, '');
  assert.ok(status.parent.parent.contains(count));

  storage.fail = true;
  await ask.fire('click', { isTrusted: true });
  await chooseCount(count, '2');
  assert.deepEqual(checked(), ['true', 'false']);
  assert.deepEqual(D.all(row, (node) => node.getAttribute('role') === 'alert').map((node) => node.textContent),
    ['새 탭 모드를 저장하지 못했습니다.']);
  assert.equal(count.value, '8');
  assert.equal(status.textContent, '새 탭 설정을 저장하지 못했습니다.');
  assert.deepEqual(storage.sets, []);
  assert.deepEqual(storage.data, { [COUNT]: 8 });
});

test('settings: Devices writes numeric recent counts and updates an open new tab without disturbing its draft', async (t) => {
  const storage = fakeStorage();
  const tab = await mount('newtab', storage);
  const { root, page } = D.mountSettings({ hash: '#devices', chrome: { ...D.fakeChrome(), storage } });
  t.after(() => page.dispose());
  await flush();
  const count = D.one(root, 'newtab-recent-count');
  const labels = D.all(root, (node) => node.tagName === 'LABEL' && node.textContent === '새 탭 최근 카드 수');
  assert.equal(labels.length, 1);
  assert.ok(count.getAttribute('id'));
  assert.equal(labels[0].getAttribute('for'), count.getAttribute('id'));
  assert.deepEqual(count.children.map((option) => option.getAttribute('value')), ['0', '2', '4', '8']);
  assert.equal(count.value, '4');
  assert.equal(cardIds(tab.root).length, 4);
  assert.deepEqual(storage.sets, []);

  await D.one(tab.root, 'mode-ask').click();
  const input = D.one(tab.root, 'start-input');
  input.value = '고래 이야기';
  input.focus();
  input.setSelectionRange(1, 3);
  const counts = [2, 0, 8, 4];
  for (const next of counts) {
    await chooseCount(count, String(next));
    assert.equal(count.value, String(next));
    assert.equal(cardIds(tab.root).length, next);
    assert.equal(D.one(tab.root, 'recent').hidden, next === 0);
    assert.equal(D.one(tab.root, 'start-input'), input);
    assert.equal(input.value, '고래 이야기');
    assert.deepEqual(input.selection, [1, 3]);
    assert.equal(tab.doc.activeElement, input);
    assert.deepEqual(pressed(tab.root), ['false', 'true']);
  }
  assert.deepEqual(storage.sets, counts.map((next) => ({ [COUNT]: next })));

  for (const hash of ['#extensions', '#devices-extensions']) {
    const extensions = D.mountSettings({ hash });
    t.after(() => extensions.page.dispose());
    D.one(extensions.root, 'extensions-panel');
    assert.equal(D.byRole(extensions.root, 'newtab-recent-count').length, 0, hash);
  }
});

test('new tab Search sends trimmed addresses and queries to native navigation and keeps local files on-device', async (t) => {
  const requests = [];
  const api = navigationApi(async (url, init) => {
    requests.push([url, init.method, JSON.parse(init.body)]);
    return Response.json({ ok: true });
  });
  const { root, chrome, page } = await mount('newtab', undefined, api);
  t.after(page.dispose);
  const input = D.one(root, 'start-input');
  const form = D.one(root, 'start-form');
  const inputs = ['  서울 날씨  ', '!yt Rust CEF', 'me@example.org', 'about:blank 뜻', 'chrome://settings 사용법',
    'http://127.0.0.1/reports/Q4 plan#review', 'example.org/path', 'https://example.org/'];
  const submit = async (value) => { input.value = value; await form.fire('submit'); };
  for (const text of inputs) await submit(text);
  const expected = inputs.map((text) => [
    'https://naru-api.localhost/v1/newtab-navigate', 'POST', { input: text.trim(), disposition: 'current' },
  ]);
  assert.deepEqual(requests, expected);
  assert.deepEqual(chrome.log.updated, []);
  await submit('https://example.org:99999');
  assert.match(D.one(root, 'start-message').textContent, /주소가 올바르지 않습니다/);
  await submit('C:\\Books\\메모.pdf');
  assert.deepEqual(chrome.log.updated, [[7, { url: 'file:///C:/Books/%EB%A9%94%EB%AA%A8.pdf' }]]);
  for (const local of ['C:\\Private\\secret.json', '\\\\server\\share\\memo.pdf', 'file:///C:/%2fprivate/notes.pdf']) {
    await submit(local);
    assert.match(D.one(root, 'start-message').textContent, /Ctrl\+O/);
    assert.equal(input.value, local);
  }
  const updates = chrome.log.updated.slice();
  let failedLocal;
  chrome.tabs.update = async (tabId, props) => {
    failedLocal = [tabId, props];
    throw new Error('local file blocked');
  };
  await submit('C:\\Private\\missing.pdf');
  assert.deepEqual(failedLocal, [7, { url: 'file:///C:/Private/missing.pdf' }]);
  assert.match(D.one(root, 'start-message').textContent, /Ctrl\+O/);
  assert.equal(input.value, 'C:\\Private\\missing.pdf');
  assert.deepEqual(requests, expected);
  assert.deepEqual(chrome.log.updated, updates);
  assert.deepEqual(chrome.log.created, []);
  assert.deepEqual(chrome.log.searched, []);
});

test('native beside navigation preserves the source and never creates or cleans up a blank tab on error', async (t) => {
  const requests = [];
  let reply = { ok: true };
  const api = navigationApi(async (url, init) => {
    requests.push([url, init.method, JSON.parse(init.body)]);
    return Response.json(reply, { status: reply.ok ? 200 : 409 });
  });
  const { root, chrome, win, page } = await mount('newtab', undefined, api);
  t.after(page.dispose);
  const sourceUrl = 'chrome-extension://naru/newtab.html';
  win.location.href = sourceUrl;
  const removed = [];
  chrome.tabs.remove = async (id) => removed.push(id);
  const input = D.one(root, 'start-input');
  const beside = D.one(root, 'start-open-beside');
  input.value = 'rust';
  await input.fire('compositionstart');
  const composingEnter = await input.fire('keydown', { key: 'Enter', altKey: true });
  assert.equal(composingEnter.prevented, undefined);
  assert.deepEqual(requests, []);
  await input.fire('compositionend');
  const enter = await input.fire('keydown', { key: 'Enter', altKey: true });
  assert.equal(enter.prevented, true);

  const refusals = [
    ['tab_creation_failed', '옆에 열 탭을 만들지 못했습니다.'],
    ['forbidden_surface', '현재 탭에서 주소를 열지 못했습니다.'],
    ['invalid_navigation_input', '주소 또는 검색어를 확인해 주세요.'],
    ['unsupported_navigation_scheme', '이 주소를 열 수 없습니다.'],
  ];
  for (const [error, message] of refusals) {
    reply = { ok: false, error };
    await beside.click();
    assert.equal(D.one(root, 'start-message').textContent, `처리하지 못했습니다: ${message}`);
    assert.equal(input.value, 'rust');
    assert.equal(win.location.href, sourceUrl);
  }
  assert.deepEqual(requests, Array.from({ length: 1 + refusals.length }, () => [
    'https://naru-api.localhost/v1/newtab-navigate', 'POST', { input: 'rust', disposition: 'beside' },
  ]));
  assert.deepEqual(removed, []);
  assert.deepEqual(chrome.log.created, []);
  assert.deepEqual(chrome.log.updated, []);
  assert.deepEqual(chrome.log.searched, []);
});

test('the main new-tab shortcut list uses native current-tab navigation and keeps the input on failure', async (t) => {
  const { KEY } = require('../../cef-host/extension/newtab-shortcuts.js');
  const url = 'https://docs.example/guide?lang=ko#start';
  const storage = fakeStorage({ [KEY]: [
    { id: 'docs', title: '문서', url },
    { id: 'local', title: '로컬', url: 'file:///C:/private.html' },
    { id: 'credentials', title: '로그인', url: 'https://user:pw@docs.example/' },
  ] });
  const doc = D.makeDoc();
  const chrome = D.fakeChrome();
  const createElement = doc.createElement;
  doc.createElement = (tag) => Object.assign(createElement(tag), {
    append(...nodes) { for (const node of nodes) this.appendChild(node); },
    replaceChildren() { for (const node of [...this.children]) this.removeChild(node); },
  });
  chrome.storage = storage;
  const win = D.fakeWin();
  win.navigator = { locks: { request: (_name, action) => action() } };
  const requests = [];
  let ok = true;
  const api = navigationApi(async (requestUrl, init) => {
    requests.push([requestUrl, init.method, JSON.parse(init.body)]);
    return ok ? Response.json({ ok }) : Response.json({ ok, error: 'forbidden_surface' }, { status: 403 });
  });
  const page = P.PAGES.newtab({ doc, win, chrome, api });
  t.after(page.dispose);
  await flush();
  const links = D.byRole(doc.app, 'shortcut-open');
  assert.deepEqual(links.map((link) => link.textContent), ['문서']);
  const input = D.one(doc.app, 'start-input');
  input.value = '작성 중인 검색어';
  await links[0].click();
  assert.equal(D.one(doc.app, 'shortcut-status').textContent, '');
  ok = false;
  await links[0].click();
  assert.equal(D.one(doc.app, 'shortcut-status').textContent, '바로가기를 열지 못했습니다.');
  assert.equal(links[0].disabled, false);
  assert.equal(input.value, '작성 중인 검색어');
  assert.deepEqual(requests, [1, 2].map(() => [
    'https://naru-api.localhost/v1/newtab-navigate', 'POST', { input: url, disposition: 'current' },
  ]));
  assert.deepEqual(chrome.log.created, []);
  assert.deepEqual(chrome.log.updated, []);
  assert.deepEqual(chrome.log.searched, []);
});
