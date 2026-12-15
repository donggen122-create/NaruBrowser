'use strict';
// Address suggestions of the main new-tab input (cef-host/extension/newtab-suggestions.js): local bookmarks and history
// only, Search mode only, keyboard and pointer, IME-safe, no stale results, remembered opt-out.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const EXT = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const S = require(path.join(EXT, 'newtab-suggestions.js'));
globalThis.NaruNewtabSuggestions = S;
const P = require(path.join(EXT, 'pages.js'));
const { createNaruApi } = require(path.join(EXT, 'naru-api.js'));
const flush = async () => { for (let i = 0; i < 6; i++) await new Promise((resolve) => setImmediate(resolve)); };
const KEY = S.PREF_KEY;

function nativeNavigation(respond = () => Response.json({ ok: true })) {
  const requests = [];
  const { newtabNavigate, newtabSearch } = createNaruApi({ fetch: async (url, init) => {
    requests.push([url, init.method, JSON.parse(init.body)]);
    return respond();
  } });
  return { requests, api: Object.assign(D.fakeApi(), { newtabNavigate, newtabSearch }) };
}

const navigationRequest = (input, disposition) =>
  ['https://naru-api.localhost/v1/newtab-navigate', 'POST', { input, disposition }];

const bm = (id, title, url) => ({ id, title, url });
const hi = (url, title) => ({ id: url, url, title });
const BOOKMARKS = [bm('b1', '고래 도감', 'https://whales.example/guide?utm=1#top'), bm('b2', '폴더', undefined), bm('b3', '자격', 'https://user:pw@whales.example/secret'), bm('b4', '파일', 'file:///C:/a.html')];
const HISTORY = [hi('https://whales.example/guide?utm=1','고래 도감 (기록)'), hi('https://news.example/whale', '고래 뉴스'), hi('javascript:alert(1)', 'x'), hi('chrome://settings', 'y')];

function fakeStorage(initial = {}, { fail = false } = {}) {
  const data = { ...initial }; const listeners = [];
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
    onChanged: { addListener: (fn) => listeners.push(fn) },
  };
  return store;
}

async function mount({ storage = fakeStorage(), bookmarks = BOOKMARKS, history = HISTORY, tab = { id: 7 }, noApis = false, mode, api = D.fakeApi() } = {}) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const chrome = D.fakeChrome();
  chrome.storage = storage;
  chrome.tabs.getCurrent = async () => tab;
  chrome.calls = { bookmarks: [], history: [] };
  const historyListeners = new Set();
  const visitListeners = new Set();
  const tabUpdateListeners = new Set();
  chrome.tabs.onUpdated = { addListener: (fn) => tabUpdateListeners.add(fn), removeListener: (fn) => tabUpdateListeners.delete(fn) };
  const bookmarkListeners = {};
  if (!noApis) {
    chrome.bookmarks = { search: async (q) => { chrome.calls.bookmarks.push(q); return typeof bookmarks === 'function' ? bookmarks(q) : bookmarks; } };
    for (const name of ['onCreated', 'onChanged', 'onRemoved']) {
      const listeners = bookmarkListeners[name] = new Set();
      chrome.bookmarks[name] = { addListener: (fn) => listeners.add(fn), removeListener: (fn) => listeners.delete(fn) };
    }
    chrome.history = {
      search: async (q) => { chrome.calls.history.push(q); return typeof history === 'function' ? history(q) : history; },
      onVisitRemoved: { addListener: (fn) => historyListeners.add(fn), removeListener: (fn) => historyListeners.delete(fn) },
      onVisited: { addListener: (fn) => visitListeners.add(fn), removeListener: (fn) => visitListeners.delete(fn) },
    };
  }
  const page = P.PAGES.newtab({ doc, win, chrome, api });
  await flush();
  const root = doc.app;
  if (mode === 'ask') await D.one(root, 'mode-ask').click();
  const input = D.one(root, 'start-input');
  input.focus();
  const type = async (text) => { input.value = text; await input.fire('input', {}); win.runTimers(); await flush(); };
  const options = () => D.byRole(root, 'start-suggest-option');
  const titles = () => options().map((o) => o.children[0].textContent);
  const list = () => D.one(root, 'start-suggest-list');
  const key = (k, extra = {}) => input.fire('keydown', {
    key: k, defaultPrevented: false,
    preventDefault() { this.prevented = true; this.defaultPrevented = true; },
    ...extra,
  });
  const removeHistory = (event) => { for (const fn of historyListeners) fn(event); };
  const visit = (item) => { for (const fn of visitListeners) fn(item); };
  const updateTab = (change, tab) => { for (const fn of tabUpdateListeners) fn(tab.id, change, tab); };
  const changeBookmarks = (name, ...args) => { for (const fn of bookmarkListeners[name]) fn(...args); };
  return { doc, win, chrome, page, root, input, type, options, titles, list, key, storage, historyListeners, removeHistory, visitListeners, visit, tabUpdateListeners, updateTab, bookmarkListeners, changeBookmarks };
}

test('helpers: only plain words and bare hosts are looked up; only credential-free http(s) results are offered', () => {
  for (const ok of ['고래', 'whale shark', 'github.com', 'c++', '  나루  ']) assert.ok(S.eligibleQuery(ok), ok);
  for (const bad of ['', '   ', '\t\n', 'C:\\Users\\me\\a.html', 'c:/x/y.pdf', '\\\\server\\share', 'file:///C:/a.html', 'https://a.example/x', 'a.example/path', 'a.example?q=1',
    'a.example#frag', 'me@mail.example', 'token=abc', 'a&b', '100%25', 'sk-ABCDEFGHIJKLMNOPQRSTUVWXYZ', 'x'.repeat(81), 'bad\u0007char']) assert.equal(S.eligibleQuery(bad), '', JSON.stringify(bad));
  assert.equal(S.eligibleUrl('https://a.example/p?q=1'), 'https://a.example/p?q=1');
  for (const bad of ['http://u:p@a.example/', 'https://u@a.example/', 'ftp://a.example/', 'file:///C:/a.html', 'javascript:alert(1)', 'chrome://settings', 'about:blank', 'nope', '', null]) assert.equal(S.eligibleUrl(bad), '', String(bad));
  assert.equal(S.displayUrl('https://a.example/p/q?token=1#frag'), 'a.example/p/q');
  assert.equal(S.displayUrl('https://a.example/'), 'a.example');
  const many = Array.from({ length: 10 }, (_, i) => ({ source: 'history', id: i, url: `https://h${i}.example/`, title: 't' }));
  assert.equal(S.merge([], many).length, S.MAX_RESULTS);
  assert.equal(S.merge(Array.from({ length: 9 }, (_, i) => ({ ...many[i], source: 'bookmarks', url: `https://b${i}.example/` })), many).filter((x) => x.source === 'bookmarks').length, 4);
});

test('distinct bookmark destinations keep case, trailing slashes and saved anchors', async () => {
  const base = 'https://routes.example';
  const addresses = ['/Map#start', '/Map#end', '/Map/', '/map', '/Map?room=A', '/Map?room=a'];
  const bookmarks = addresses.slice(0, 4).map((path, i) => bm(String(i), 'route ' + i, base + path));
  const history = ['/Map', '/Map#end', ...addresses.slice(4)].map(path => hi(base + path, 'route history'));
  const t = await mount({bookmarks, history});
  await t.type('route');
  assert.equal(t.options().length, 6);
  for (let i = 0; i < addresses.length; i++) {
    const option = t.options()[i];
    assert.equal(option.children[2].textContent, i < 4 ? '북마크' : '방문 기록');
    await option.click();
    await flush();
    assert.equal(t.chrome.log.updated.at(-1)[1].url, base + addresses[i]);
    if (i + 1 < addresses.length) await t.type('route');
  }
});

test('typing offers bookmarks then history after a pause; unsafe, duplicate and non-web entries are dropped', async () => {
  const t = await mount();
  await t.input.fire('input', {}); // empty: nothing
  assert.deepEqual(t.chrome.calls, { bookmarks: [], history: [] });
  t.input.value = '고래';
  await t.input.fire('input', {});
  assert.deepEqual(t.chrome.calls, { bookmarks: [], history: [] }, 'nothing is read before the pause ends');
  t.win.runTimers(); await flush();
  assert.deepEqual(t.chrome.calls.bookmarks, ['고래']);
  assert.deepEqual(t.chrome.calls.history, [{ text: '고래', maxResults: 24, startTime: 0 }]);
  assert.deepEqual(t.titles(), ['고래 도감', '고래 뉴스'], 'the history copy of a bookmarked address is not repeated');
  assert.equal(t.list().hidden, false);
  assert.equal(t.list().attributes.role, 'listbox');
  assert.ok(t.list().attributes['aria-label'].includes('주소 제안'));
  assert.deepEqual(t.options().map((o) => o.attributes.role), ['option', 'option']);
  assert.equal(t.options()[0].children[1].textContent, 'whales.example/guide', 'query and fragment are not drawn');
  assert.equal(t.options()[0].children[2].textContent, '북마크');
  assert.equal(t.input.attributes.role, 'combobox');
  assert.equal(t.input.attributes['aria-expanded'], 'true');
  assert.equal(t.input.attributes['aria-controls'], t.list().attributes.id);
  assert.equal(t.input.attributes['aria-activedescendant'], undefined, 'nothing is selected at first');
  assert.ok(D.one(t.root, 'start-suggest-status').textContent.includes('2개'));
  assert.deepEqual(t.chrome.log.searched, []); assert.deepEqual(t.chrome.log.updated, []);
});

test('ineligible input makes no lookup and shows nothing', async () => {
  const t = await mount();
  for (const text of ['   ', 'C:\\docs\\a.html', 'file:///C:/a.html', 'https://a.example/x', 'a.example/p', 'a.example?token=1', 'me@mail.example']) {
    await t.type(text);
    assert.equal(t.list().hidden, true, text);
  }
  assert.deepEqual(t.chrome.calls, { bookmarks: [], history: [] });
});

test('ArrowDown/ArrowUp select, wrap through "none", and Enter opens the selected row in this tab', async () => {
  const { requests, api } = nativeNavigation();
  const t = await mount({ api });
  await t.type('고래');
  const down = await t.key('ArrowDown');
  assert.equal(down.prevented, true);
  assert.equal(t.options()[0].attributes['aria-selected'], 'true');
  assert.equal(t.input.attributes['aria-activedescendant'], t.options()[0].attributes.id);
  await t.key('ArrowDown');
  assert.equal(t.options()[1].attributes['aria-selected'], 'true');
  await t.key('ArrowDown'); // past the end: back to none
  assert.equal(t.input.attributes['aria-activedescendant'], undefined);
  await t.key('ArrowUp'); // from none: the last row
  assert.equal(t.options()[1].attributes['aria-selected'], 'true');
  await t.key('ArrowUp');
  const enter = await t.key('Enter');
  assert.equal(enter.prevented, true, 'the form is not submitted');
  await flush();
  assert.deepEqual(requests, [navigationRequest('https://whales.example/guide?utm=1#top', 'current')]);
  assert.deepEqual(t.chrome.log.updated, []);
  assert.deepEqual(t.chrome.log.created, []);
  assert.deepEqual(t.chrome.log.searched, []);
  assert.equal(t.list().hidden, true);
});

test('Alt+Enter opens the selected URL beside its source tab and preserves the typed text', async () => {
  const { requests, api } = nativeNavigation();
  const t = await mount({ tab: { id: 7, windowId: 12, index: 2 }, api });
  await t.type('고래');
  await t.key('ArrowDown');
  assert.equal((await t.key('Enter', { altKey: true, isComposing: true })).defaultPrevented, false);
  assert.equal((await t.key('Enter', { altKey: true, keyCode: 229 })).defaultPrevented, false);
  assert.deepEqual(requests, []);
  const enter = await t.key('Enter', { altKey: true });
  assert.equal(enter.defaultPrevented, true);
  await flush();
  assert.deepEqual(requests, [navigationRequest('https://whales.example/guide?utm=1#top', 'beside')]);
  assert.deepEqual(t.chrome.log.created, []);
  assert.deepEqual(t.chrome.log.updated, []);
  assert.deepEqual(t.chrome.log.searched, []);
  assert.equal(t.input.value, '고래');
});

test('Alt+Enter cancels a selected suggestion if the source is private or its window is unknown', async () => {
  const t = await mount();
  await t.type('고래');
  await t.key('ArrowDown');
  for (const tab of [{ id: 7, windowId: 12, incognito: true }, { id: 7 }, undefined]) {
    t.chrome.tabs.getCurrent = async () => tab;
    assert.equal((await t.key('Enter', { altKey: true })).defaultPrevented, true);
  }
  assert.deepEqual(t.chrome.log.created, []);
  assert.deepEqual(t.chrome.log.updated, []);
  assert.deepEqual(t.chrome.log.searched, []);
});

test('Enter with nothing selected is left alone and the raw text is searched by the normal submit', async () => {
  const { requests, api } = nativeNavigation();
  const lateHistory = hi('https://news.example/late', '고래 속보');
  let resolveHistory;
  const pendingHistory = new Promise((resolve) => { resolveHistory = resolve; });
  let refreshHistory = false;
  const t = await mount({
    api,
    history: () => refreshHistory ? pendingHistory : HISTORY,
  });
  await t.type('고래');
  refreshHistory = true;
  t.visit(lateHistory);
  t.win.runTimers(); await flush();
  assert.equal(t.chrome.calls.history.length, 2, 'the history refresh is in flight');
  assert.equal(t.list().hidden, false);
  assert.equal(t.input.attributes['aria-activedescendant'], undefined);
  const enter = await t.key('Enter');
  assert.equal(enter.defaultPrevented, false);
  assert.deepEqual(requests, [], 'Enter leaves the search to the form submit');
  await D.one(t.root, 'start-form').fire('submit');
  await flush();
  assert.equal(t.list().hidden, true, 'submitting closes the list');
  resolveHistory([...HISTORY, lateHistory]);
  t.win.runTimers(); await flush();
  assert.equal(t.list().hidden, true, 'a late history result cannot reopen the list');
  assert.deepEqual(requests, [navigationRequest('고래', 'current')]);
  assert.deepEqual(t.chrome.log.updated, []);
  assert.deepEqual(t.chrome.log.searched, []);
});

test('Korean IME: no key is taken during composition, nothing is looked up until it ends', async () => {
  const { requests, api } = nativeNavigation();
  const t = await mount({ api });
  await t.type('고');
  await t.input.fire('compositionstart', {});
  assert.equal(t.list().hidden, true);
  for (const extra of [{}, { isComposing: true }, { keyCode: 229 }]) {
    for (const k of ['Enter', 'ArrowDown', 'ArrowUp', 'Escape']) assert.equal((await t.key(k, extra)).prevented, undefined, `${k} ${JSON.stringify(extra)}`);
  }
  t.chrome.calls.bookmarks.length = 0;
  t.input.value = '고래'; await t.input.fire('input', { isComposing: true });
  t.win.runTimers(); await flush();
  assert.deepEqual(t.chrome.calls.bookmarks, []);
  await t.input.fire('compositionend', {});
  t.win.runTimers(); await flush();
  assert.deepEqual(t.chrome.calls.bookmarks, ['고래']);
  assert.equal(t.options().length, 2);
  // Enter that arrives while composing again does not open the selected row.
  await t.key('ArrowDown');
  await t.input.fire('compositionstart', {});
  assert.equal((await t.key('Enter', { isComposing: true })).prevented, undefined);
  assert.deepEqual(requests, []);
  assert.deepEqual(t.chrome.log.created, []);
  assert.deepEqual(t.chrome.log.updated, []);
});

test('Escape dismisses without navigating, keeps the text, and the list returns only after an edit', async () => {
  const t = await mount();
  await t.type('고래');
  await t.key('ArrowDown');
  const esc = await t.key('Escape');
  assert.equal(esc.prevented, true);
  assert.equal(t.list().hidden, true);
  assert.equal(t.input.value, '고래');
  assert.equal(t.input.attributes['aria-expanded'], 'false');
  assert.deepEqual(t.chrome.log.updated, []); assert.deepEqual(t.chrome.log.searched, []);
  assert.equal((await t.key('ArrowDown')).prevented, undefined, 'a closed list takes no arrow');
  assert.equal((await t.key('Escape')).prevented, undefined, 'Escape with no list is not ours');
  await t.type('고래 도감');
  assert.equal(t.list().hidden, false);
});

test('a click picks a row in this tab and keeps the focus in the input', async () => {
  const t = await mount();
  await t.type('고래');
  const down = await t.options()[1].fire('mousedown');
  assert.equal(down.prevented, true);
  await t.options()[1].click();
  await flush();
  assert.deepEqual(t.chrome.log.updated, [[7, { url: 'https://news.example/whale' }]]);
  assert.equal(t.doc.activeElement, t.input);
});

test('a refused navigation says so and leaves the list and the text', async () => {
  let refused = true;
  const { requests, api } = nativeNavigation(() => refused
    ? Response.json({ ok: false, error: 'forbidden_surface' }, { status: 403 })
    : Response.json({ ok: true }));
  const t = await mount({ api });
  const sourceUrl = 'chrome-extension://naru/newtab.html';
  t.win.location.href = sourceUrl;
  await t.type('고래');
  await t.options()[0].click(); await flush();
  assert.equal(D.one(t.root, 'start-message').hidden, false);
  assert.equal(D.one(t.root, 'start-message').textContent, '제안한 주소를 열지 못했습니다. 다시 시도해 주세요.');
  assert.equal(t.list().hidden, false);
  assert.equal(t.input.value, '고래');
  assert.equal(t.win.location.href, sourceUrl);
  refused = false;
  await t.options()[0].click(); await flush();
  assert.equal(t.list().hidden, true);
  const request = navigationRequest('https://whales.example/guide?utm=1#top', 'current');
  assert.deepEqual(requests, [request, request]);
  assert.deepEqual(t.chrome.log.created, []);
  assert.deepEqual(t.chrome.log.updated, []);
  assert.deepEqual(t.chrome.log.searched, []);
});

test('Ask mode: no lookups, no list; switching to Ask hides it and drops answers on their way', async () => {
  const ask = await mount({ mode: 'ask' });
  await ask.type('고래');
  assert.deepEqual(ask.chrome.calls, { bookmarks: [], history: [] });
  assert.equal(ask.list().hidden, true);
  assert.equal(D.one(ask.root, 'start-suggest-toggle').hidden, true);

  let release; const gate = new Promise((r) => { release = r; });
  const t = await mount({ bookmarks: async () => { await gate; return BOOKMARKS; } });
  await t.type('고래');
  await D.one(t.root, 'mode-ask').click();
  release(); await flush();
  assert.equal(t.list().hidden, true);
  t.chrome.calls.bookmarks.length = 0;
  await D.one(t.root, 'mode-search').click();
  t.win.runTimers(); await flush();
  assert.equal(t.chrome.calls.bookmarks.length, 1, 'back in Search the typed text is looked up again');
});

test('stale answers never replace newer text; clearing, blur and pagehide drop answers on their way', async () => {
  const gates = {};
  const t = await mount({ bookmarks: (q) => new Promise((resolve) => { gates[q] = () => resolve([bm(q, `결과 ${q}`, `https://${q}.example/`)]); }), history: [] });
  await t.type('aaa');
  await t.type('bbb');
  gates.bbb(); await flush();
  assert.deepEqual(t.titles(), ['결과 bbb']);
  gates.aaa(); await flush();
  assert.deepEqual(t.titles(), ['결과 bbb'], 'the older answer is ignored');

  await t.type('ccc');
  t.input.value = ''; await t.input.fire('input', {});
  gates.ccc(); await flush();
  assert.equal(t.list().hidden, true, 'cleared text: nothing is drawn');

  await t.type('ddd');
  await t.input.fire('blur', {});
  gates.ddd(); await flush();
  assert.equal(t.list().hidden, true, 'blur: nothing is drawn');

  await t.type('eee');
  for (const fn of t.win.listeners.pagehide) fn({});
  gates.eee(); await flush();
  assert.equal(t.list().hidden, true, 'pagehide: nothing is drawn');
  for (const fn of t.win.listeners.pageshow) fn({ persisted: true });
  await t.type('fff');
  assert.equal(t.list().hidden, true);
  gates.fff(); await flush();
  assert.deepEqual(t.titles(), ['결과 fff']);
  await t.doc.fire('visibilitychange'); // visible: unchanged
  assert.equal(t.list().hidden, false);
  t.doc.visibilityState = 'hidden'; await t.doc.fire('visibilitychange');
  assert.equal(t.list().hidden, true);
});

test('history removal removes the matching rows while keeping bookmarks and the surviving selection', async () => {
  const bookmark = 'https://whales.example/guide?utm=1#top';
  const deleted = 'https://news.example/article?token=private';
  const remaining = 'https://news.example/whale?token=private';
  const t = await mount({ history: [hi(bookmark, '북마크 기록'), hi(deleted, '삭제할 뉴스'), hi(remaining, '남은 뉴스')] });
  await t.type('고래');
  const staleNode = t.options()[1];
  await t.key('ArrowUp');
  assert.equal(t.options()[2].attributes['aria-selected'], 'true');
  t.removeHistory({ allHistory: false, urls: [
    bookmark, deleted.replace('news.example', 'NEWS.EXAMPLE'), 'https://news.example/Whale?token=private',
  ] });
  assert.deepEqual(t.titles(), ['고래 도감', '남은 뉴스']);
  assert.equal(t.options()[1].attributes['aria-selected'], 'true');
  assert.equal(t.input.attributes['aria-activedescendant'], t.options()[1].attributes.id);
  assert.equal(t.input.attributes['aria-expanded'], 'true');
  const status = D.one(t.root, 'start-suggest-status');
  assert.match(status.textContent, /2개/);
  assert.doesNotMatch(D.text(t.list()) + status.textContent, /token=private/);
  await staleNode.click();
  assert.deepEqual(t.chrome.log.updated, []);
  t.removeHistory({ allHistory: false, urls: [remaining] });
  assert.deepEqual(t.titles(), ['고래 도감']);
  assert.equal(t.input.attributes['aria-activedescendant'], undefined);
  assert.equal((await t.key('Enter')).prevented, undefined);
  assert.equal(t.input.value, '고래');
  t.win.runTimers(); await flush();
  assert.equal(t.chrome.calls.bookmarks.length, 1);
  assert.equal(t.chrome.calls.history.length, 1);
});

test('history removal cancels a selected history address before its tab can navigate', async () => {
  const t = await mount({ bookmarks: [] });
  await t.type('고래');
  let resolveTab;
  t.chrome.tabs.getCurrent = () => new Promise((resolve) => { resolveTab = resolve; });
  const click = t.options()[1].click();
  t.removeHistory({ allHistory: true, urls: [] });
  assert.equal(t.list().hidden, true);
  assert.equal(t.input.attributes['aria-expanded'], 'false');
  assert.equal(t.input.attributes['aria-activedescendant'], undefined);
  assert.equal(D.one(t.root, 'start-suggest-status').textContent, '');
  resolveTab({ id: 7 });
  await click;
  assert.deepEqual(t.chrome.log.updated, []);
  assert.deepEqual(t.chrome.log.created, []);
});

test('history removal cancels Alt+Enter while the source tab lookup is pending', async () => {
  const t = await mount({ bookmarks: [] });
  await t.type('고래');
  await t.key('ArrowDown');
  let resolveTab;
  t.chrome.tabs.getCurrent = () => new Promise((resolve) => { resolveTab = resolve; });
  const enter = t.key('Enter', { altKey: true });
  t.removeHistory({ allHistory: true, urls: [] });
  resolveTab({ id: 7, windowId: 12, index: 2 });
  assert.equal((await enter).defaultPrevented, true);
  assert.deepEqual(t.chrome.log.created, []);
  assert.deepEqual(t.chrome.log.updated, []);
});

test('history removal filters a pending lookup and leaves later lookups fresh', async () => {
  const deleted = 'https://news.example/whale';
  const other = 'https://old.example/whale';
  const history = [...HISTORY, hi(other, '오래된 뉴스'), hi('https://fresh.example/whale', '새 뉴스')];
  let releaseHistory, releaseBookmarks;
  const historyGate = new Promise((resolve) => { releaseHistory = () => resolve(history); });
  const bookmarkGate = new Promise((resolve) => { releaseBookmarks = () => resolve(BOOKMARKS); });
  const t = await mount({ bookmarks: () => bookmarkGate, history: () => historyGate });
  await t.type('고래');
  t.removeHistory({ allHistory: false, urls: [deleted] });
  releaseHistory(); await flush();
  t.removeHistory({ allHistory: false, urls: [other] });
  releaseBookmarks(); await flush();
  assert.deepEqual(t.titles(), ['고래 도감', '새 뉴스']);
  t.win.runTimers(); await flush();
  assert.equal(t.chrome.calls.history.length, 1);

  await t.type('고래 뉴스');
  assert.deepEqual(t.titles(), ['고래 도감', '고래 뉴스', '오래된 뉴스', '새 뉴스']);
  assert.equal(t.chrome.calls.history.length, 2);
});

test('history removal clears all pending history and keeps the independent bookmark result', async () => {
  let releaseHistory;
  const historyGate = new Promise((resolve) => { releaseHistory = () => resolve(HISTORY); });
  const t = await mount({ history: () => historyGate });
  await t.type('고래');
  t.removeHistory({ allHistory: true, urls: [] });
  releaseHistory(); await flush();
  assert.deepEqual(t.titles(), ['고래 도감']);
  assert.equal(t.options()[0].attributes['data-source'], 'bookmarks');
  t.win.runTimers(); await flush();
  assert.equal(t.chrome.calls.history.length, 1);
});

test('history removal leaves dismissed, hidden and private lists closed and unsubscribes on pagehide', async () => {
  const all = { allHistory: true, urls: [] };
  let releaseHistory;
  const historyGate = new Promise((resolve) => { releaseHistory = () => resolve(HISTORY); });
  const t = await mount({ history: () => historyGate });
  await t.type('고래');
  await t.key('Escape');
  t.removeHistory(all);
  releaseHistory(); t.win.runTimers(); await flush();
  assert.equal(t.list().hidden, true);
  assert.equal(t.chrome.calls.history.length, 1);

  await t.type('고래 뉴스');
  assert.equal(t.list().hidden, false);
  t.doc.visibilityState = 'hidden'; await t.doc.fire('visibilitychange');
  t.removeHistory(all); t.win.runTimers(); await flush();
  assert.equal(t.list().hidden, true);
  assert.equal(t.chrome.calls.history.length, 2);
  assert.equal(t.historyListeners.size, 1);

  for (const fn of t.win.listeners.pagehide) fn({ persisted: true });
  assert.equal(t.historyListeners.size, 0);
  for (const fn of t.win.listeners.pageshow) fn({ persisted: true });
  assert.equal(t.historyListeners.size, 1);
  assert.equal(t.list().hidden, true);

  const privateTab = await mount({ tab: { id: 7, incognito: true } });
  assert.equal(privateTab.historyListeners.size, 0);
  await privateTab.type('고래');
  privateTab.removeHistory(all); privateTab.win.runTimers(); await flush();
  assert.equal(privateTab.list().hidden, true);
  assert.deepEqual(privateTab.chrome.calls, { bookmarks: [], history: [] });
});

test('bookmark changes invalidate old titles and URLs before a pending navigation can use them', async () => {
  let bookmarks = BOOKMARKS;
  const t = await mount({ bookmarks: () => bookmarks });
  await t.type('고래');
  const stale = t.options()[0];
  let resolveTab;
  t.chrome.tabs.getCurrent = () => new Promise((resolve) => { resolveTab = resolve; });
  const click = stale.click();
  const updated = bm('b1', '고래 지도', 'https://new.example/whale?q=private');
  bookmarks = [updated];
  t.changeBookmarks('onChanged', updated.id, { title: updated.title, url: updated.url });
  assert.deepEqual(t.titles(), ['고래 도감 (기록)', '고래 뉴스'], 'the old address is still independently in history');
  assert.equal(t.input.attributes['aria-activedescendant'], undefined);
  resolveTab({ id: 7 }); await click; await flush();
  assert.deepEqual(t.chrome.log.updated, []);
  assert.deepEqual(t.titles(), ['고래 지도', '고래 도감 (기록)', '고래 뉴스']);
  assert.doesNotMatch(D.text(t.list()), /q=private/);
  await stale.click();
  assert.deepEqual(t.chrome.log.updated, []);

  bookmarks = [bm('b1', '다른 제목', updated.url)];
  t.changeBookmarks('onChanged', updated.id, { title: '다른 제목' });
  assert.deepEqual(t.titles(), ['고래 도감 (기록)', '고래 뉴스']);
  await flush();
  assert.equal(t.titles()[0], '다른 제목');
  assert.equal(t.chrome.calls.bookmarks.length, 3);
  assert.equal(t.chrome.calls.history.length, 1);
});

test('bookmark changes remove a whole folder immediately and preserve the surviving selected bookmark', async () => {
  const nested = bm('nested', '폴더 안 북마크', 'https://nested.example/whale');
  const sibling = bm('sibling', '다른 폴더 북마크', 'https://sibling.example/whale');
  let bookmarks = [BOOKMARKS[0], nested, sibling];
  const t = await mount({ bookmarks: () => bookmarks });
  await t.type('고래');
  await t.key('ArrowDown'); await t.key('ArrowDown'); await t.key('ArrowDown');
  assert.equal(t.options()[2].attributes['aria-selected'], 'true');
  bookmarks = [{ ...sibling }];
  t.changeBookmarks('onRemoved', 'outer', {
    node: { id: 'outer', children: [BOOKMARKS[0], { id: 'inner', children: [nested] }] },
  });
  assert.deepEqual(t.titles(), ['다른 폴더 북마크', '고래 도감 (기록)', '고래 뉴스']);
  assert.equal(t.options()[0].attributes['aria-selected'], 'true');
  await flush();
  assert.equal(t.options()[0].attributes['aria-selected'], 'true', 'the new result object represents the same bookmark');
  assert.equal(t.input.attributes['aria-activedescendant'], t.options()[0].attributes.id);
  assert.equal(t.chrome.calls.bookmarks.length, 2);
  assert.equal(t.chrome.calls.history.length, 1);
  t.changeBookmarks('onRemoved', 'unrelated', {});
  await flush();
  assert.equal(t.chrome.calls.bookmarks.length, 2);
});

test('bookmark changes discard superseded results and respect history removal during the lookup', async () => {
  const bookmarkReplies = [];
  let releaseHistory;
  const historyGate = new Promise((resolve) => { releaseHistory = () => resolve(HISTORY); });
  const t = await mount({ bookmarks: () => new Promise((resolve) => bookmarkReplies.push(resolve)), history: () => historyGate });
  await t.type('고래');
  t.changeBookmarks('onRemoved', 'b1', { node: BOOKMARKS[0] });
  await flush();
  const created = bm('new', '새 고래 북마크', 'https://fresh.example/whale');
  t.changeBookmarks('onCreated', created.id, created);
  await flush();
  t.removeHistory({ allHistory: false, urls: ['https://news.example/whale'] });
  bookmarkReplies[0](BOOKMARKS); releaseHistory(); await flush();
  assert.equal(t.list().hidden, true, 'the original query was superseded');
  bookmarkReplies[2]([created]); await flush();
  assert.deepEqual(t.titles(), ['새 고래 북마크', '고래 도감 (기록)']);
  bookmarkReplies[1]([]); await flush();
  assert.deepEqual(t.titles(), ['새 고래 북마크', '고래 도감 (기록)'], 'an older bookmark refresh cannot overwrite newer results');
  assert.equal(t.chrome.calls.bookmarks.length, 3);
  assert.equal(t.chrome.calls.history.length, 1);
});

test('bookmark changes only refresh an active query and unsubscribe on pagehide', async () => {
  let bookmarks = [];
  const t = await mount({ bookmarks: () => bookmarks });
  const created = bm('new', '새 고래 북마크', 'https://fresh.example/whale');
  bookmarks = [created];
  t.changeBookmarks('onCreated', created.id, created);
  await flush();
  assert.deepEqual(t.chrome.calls, { bookmarks: [], history: [] });

  await t.type('고래');
  const next = bm('other', '고래 북마크 추가', 'https://other.example/whale');
  bookmarks.push(next);
  t.changeBookmarks('onCreated', next.id, next);
  await flush();
  assert.deepEqual(t.titles().slice(0, 2), [created.title, next.title]);
  assert.equal(t.chrome.calls.history.length, 1);

  await t.key('Escape');
  t.changeBookmarks('onChanged', created.id, { title: '새 제목' });
  await flush();
  assert.equal(t.list().hidden, true);
  assert.equal(t.chrome.calls.bookmarks.length, 2);

  await t.type('고래');
  await t.input.fire('compositionstart');
  t.changeBookmarks('onRemoved', created.id, { node: created });
  await flush();
  assert.equal(t.list().hidden, true);
  assert.equal(t.chrome.calls.bookmarks.length, 3);
  t.doc.visibilityState = 'hidden';
  await t.doc.fire('visibilitychange');
  await t.input.fire('compositionend');
  t.changeBookmarks('onCreated', next.id, next);
  t.win.runTimers(); await flush();
  assert.equal(t.list().hidden, true);
  assert.equal(t.chrome.calls.bookmarks.length, 3);

  for (const fn of t.win.listeners.pagehide) fn({ persisted: true });
  assert.ok(Object.values(t.bookmarkListeners).every((listeners) => listeners.size === 0));
  for (const fn of t.win.listeners.pageshow) fn({ persisted: true });
  assert.ok(Object.values(t.bookmarkListeners).every((listeners) => listeners.size === 1));
  const privateTab = await mount({ tab: { incognito: true } });
  assert.ok(Object.values(privateTab.bookmarkListeners).every((listeners) => listeners.size === 0));
});

test('an empty active query can show a new bookmark, visit, and revisit without retyping', async () => {
  let bookmarks = [];
  let history = [];
  const t = await mount({ bookmarks: () => bookmarks, history: () => history });
  const bookmark = bm('new', '고래 북마크', 'https://fresh.example/whale');
  const visited = hi('https://news.example/story', '고래 뉴스');
  await t.type('고래');
  assert.equal(t.list().hidden, true);
  assert.equal(t.input.attributes['aria-expanded'], 'false');
  assert.equal(D.one(t.root, 'start-suggest-status').textContent, '');

  bookmarks = [bookmark];
  t.changeBookmarks('onCreated', bookmark.id, bookmark);
  await flush();
  assert.deepEqual(t.titles(), [bookmark.title]);
  assert.equal(t.chrome.calls.history.length, 1);

  bookmarks = [];
  t.changeBookmarks('onRemoved', bookmark.id, { node: bookmark });
  await flush();
  assert.equal(t.list().hidden, true);
  // Chromium can report the visit before the title used by search is available.
  t.visit({ url: visited.url });
  history = [visited];
  t.win.runTimers(); await flush();
  assert.deepEqual(t.titles(), [visited.title]);
  assert.equal(t.options()[0].attributes['data-source'], 'history');
  assert.equal(t.input.attributes['aria-activedescendant'], undefined);

  history = [];
  t.removeHistory({ urls: [visited.url] });
  assert.equal(t.list().hidden, true);
  history = [visited];
  t.visit(visited);
  t.win.runTimers(); await flush();
  assert.deepEqual(t.titles(), [visited.title]);
  assert.equal(t.input.value, '고래');
  assert.equal(t.chrome.calls.bookmarks.length, 3);
});

test('visit bursts coalesce into bounded history searches and preserve the selected address', async () => {
  const existing = hi('https://existing.example/whale', '기존 고래 뉴스');
  const visited = hi('https://news.example/news?q=private#fragment', '새 고래 뉴스');
  const replies = [];
  const t = await mount({ bookmarks: [], history: () => new Promise((resolve) => replies.push(resolve)) });
  await t.type('고래');
  replies[0]([existing]); await flush();
  await t.key('ArrowDown');

  for (const url of ['file:///C:/a.html', 'https://user:pw@news.example/story', 'chrome://settings']) t.visit({ url });
  t.win.runTimers(); await flush();
  assert.equal(replies.length, 1);

  for (let i = 0; i < 20; i++) t.visit(visited);
  assert.equal(replies.length, 1, 'a burst waits for its timer');
  t.win.runTimers(); await flush();
  assert.equal(replies.length, 2);
  for (let i = 0; i < 20; i++) t.visit(visited);
  t.win.runTimers(); await flush();
  assert.equal(replies.length, 2, 'a refresh in flight queues only one follow-up');

  const many = Array.from({ length: 10 }, (_, i) => hi(`https://h${i}.example/`, `고래 기록 ${i}`));
  const ranked = [visited, existing, ...many];
  replies[1](ranked); await flush();
  assert.equal(t.options().length, S.MAX_RESULTS);
  assert.deepEqual(t.titles().slice(0, 2), [visited.title, existing.title]);
  const selected = t.options()[1];
  assert.equal(selected.attributes['aria-selected'], 'true');
  assert.equal(t.input.attributes['aria-activedescendant'], selected.attributes.id);
  assert.doesNotMatch(D.text(t.list()), /private|fragment/);
  t.win.runTimers(); await flush();
  assert.equal(replies.length, 3);
  replies[2](ranked); await flush();
  assert.equal(t.options()[1], selected, 'unchanged results keep their DOM and selection');
  assert.deepEqual(t.chrome.calls.history, Array(3).fill({ text: '고래', maxResults: 24, startTime: 0 }));
  assert.deepEqual(t.chrome.calls.bookmarks, ['고래']);
  assert.deepEqual(t.chrome.log.searched, []);
});

test('a late page title can newly match or remove a history result without retyping', async () => {
  const page = { id: 8, url: 'https://news.example/story', incognito: false };
  const entry = hi(page.url, '고래 뉴스');
  let history = [];
  const t = await mount({ bookmarks: [], history: () => history });
  await t.type('고래');
  t.visit({ url: page.url });
  t.win.runTimers(); await flush();
  assert.equal(t.chrome.calls.history.length, 2);
  assert.equal(t.list().hidden, true, 'the initial visit search can finish before a title is indexed');

  t.updateTab({ status: 'complete' }, page);
  t.updateTab({ title: '다른 뉴스' }, { ...page, url: 'https://other.example/' });
  t.updateTab({ title: entry.title }, { ...page, incognito: true });
  t.updateTab({ title: entry.title }, { ...page, url: 'file:///C:/a.html' });
  t.win.runTimers(); await flush();
  assert.equal(t.chrome.calls.history.length, 2);

  history = [entry];
  t.updateTab({ title: entry.title }, page);
  t.visit({ url: 'https://unrelated.example/' });
  t.win.runTimers(); await flush();
  assert.equal(t.chrome.calls.history.length, 3, 'title and visit events share a single lookup');
  assert.deepEqual(t.titles(), [entry.title]);
  await t.key('ArrowDown');

  history = [];
  t.updateTab({ title: '다른 뉴스' }, page);
  t.win.runTimers(); await flush();
  assert.equal(t.chrome.calls.history.length, 4);
  assert.equal(t.list().hidden, true);
  assert.equal(t.input.attributes['aria-activedescendant'], undefined);
  assert.deepEqual(t.chrome.calls.bookmarks, ['고래']);
});

test('deletion wins over stale visit refreshes and a new visit can appear after clearing history', async () => {
  const old = hi('https://old.example/whale', '이전 고래 뉴스');
  const first = hi('https://first.example/whale', '첫 고래 뉴스');
  const fresh = hi('https://fresh.example/whale', '새 고래 뉴스');
  const replies = [];
  const t = await mount({ bookmarks: [], history: () => new Promise((resolve) => replies.push(resolve)) });
  await t.type('고래');
  replies[0]([old]); await flush();

  t.visit(first);
  t.win.runTimers(); await flush();
  t.removeHistory({ urls: [old.url] });
  assert.equal(t.list().hidden, true);
  replies[1]([old, first]); await flush();
  assert.deepEqual(t.titles(), [first.title]);

  t.visit(fresh);
  t.win.runTimers(); await flush();
  t.visit(fresh);
  t.removeHistory({ allHistory: true });
  assert.equal(t.list().hidden, true);
  replies[2]([old, first, fresh]); await flush();
  t.win.runTimers(); await flush();
  assert.equal(t.list().hidden, true);
  assert.equal(replies.length, 3, 'clearing history drops previously queued visits');

  t.visit(fresh);
  t.win.runTimers(); await flush();
  replies[3]([fresh]); await flush();
  assert.deepEqual(t.titles(), [fresh.title]);
});

test('visit and title events cannot revive escaped, composing, blurred, hidden, disabled, or private searches', async () => {
  const item = hi('https://fresh.example/whale', '새 고래 뉴스');
  const t = await mount({ bookmarks: [], history: [] });
  const eventsAndFlush = async () => {
    t.visit(item);
    t.updateTab({ title: item.title }, { id: 8, url: item.url, incognito: false });
    t.win.runTimers(); await flush();
  };
  const actions = [
    () => t.key('Escape'),
    () => t.input.fire('compositionstart'),
    () => t.input.fire('blur'),
    () => D.one(t.root, 'mode-ask').click(),
    () => { t.doc.visibilityState = 'hidden'; return t.doc.fire('visibilitychange'); },
    () => D.one(t.root, 'start-suggest-toggle').click(),
  ];
  for (const action of actions) {
    await t.type('고래');
    t.visit(item);
    const calls = t.chrome.calls.history.length;
    await action();
    await eventsAndFlush();
    assert.equal(t.chrome.calls.history.length, calls);
    assert.equal(t.list().hidden, true);
    if (t.doc.visibilityState === 'hidden') t.doc.visibilityState = 'visible';
    if (D.one(t.root, 'mode-ask').attributes['aria-pressed'] === 'true') await D.one(t.root, 'mode-search').click();
    await t.input.fire('compositionend');
  }
  assert.equal(t.visitListeners.size, 1);
  assert.equal(t.tabUpdateListeners.size, 1);
  for (const fn of t.win.listeners.pagehide) fn({ persisted: true });
  assert.equal(t.visitListeners.size, 0);
  assert.equal(t.tabUpdateListeners.size, 0);
  for (const fn of t.win.listeners.pageshow) fn({ persisted: true });
  assert.equal(t.visitListeners.size, 1);
  assert.equal(t.tabUpdateListeners.size, 1);
  assert.equal(t.list().hidden, true);

  const privateTab = await mount({ tab: { id: 7, incognito: true } });
  await privateTab.type('고래');
  privateTab.visit(item);
  privateTab.win.runTimers(); await flush();
  assert.equal(privateTab.visitListeners.size, 0);
  assert.equal(privateTab.tabUpdateListeners.size, 0);
  assert.deepEqual(privateTab.chrome.calls, { bookmarks: [], history: [] });
});

test('an in-flight visit refresh cannot replace results for newer text', async () => {
  const old = hi('https://old.example/whale', '이전 고래 뉴스');
  const fresh = hi('https://fresh.example/naru', '새 나루 뉴스');
  const replies = [];
  const t = await mount({ bookmarks: [], history: () => new Promise((resolve) => replies.push(resolve)) });
  await t.type('고래');
  replies[0]([]); await flush();
  t.visit(old);
  t.win.runTimers(); await flush();
  await t.type('나루');
  replies[2]([fresh]); await flush();
  replies[1]([old]); await flush();
  assert.deepEqual(t.titles(), [fresh.title]);
  assert.deepEqual(t.chrome.calls.history.map((q) => q.text), ['고래', '고래', '나루']);
});

test('a private tab, or one that cannot be told, gets no lookups', async () => {
  for (const tab of [{ id: 7, incognito: true }, null]) {
    const t = await mount({ tab });
    await t.type('고래');
    assert.deepEqual(t.chrome.calls, { bookmarks: [], history: [] });
    assert.equal(t.list().hidden, true);
    assert.equal(D.one(t.root, 'start-suggest-toggle').hidden, true);
  }
});

test('unavailable or rejecting stores degrade quietly', async () => {
  const one = await mount({ bookmarks: async () => { throw new Error('denied'); } });
  await one.type('고래');
  assert.deepEqual(one.titles(), ['고래 도감 (기록)', '고래 뉴스']);
  const both = await mount({ bookmarks: async () => { throw new Error('a'); }, history: async () => { throw new Error('b'); } });
  await both.type('고래');
  assert.equal(both.list().hidden, true);
  assert.equal(D.one(both.root, 'start-message').hidden, true);
  const none = await mount({ noApis: true });
  await none.type('고래');
  assert.equal(none.list().hidden, true);
  assert.equal(D.one(none.root, 'start-suggest-toggle').hidden, true);
  assert.equal(none.input.attributes.role, undefined, 'no combobox semantics without a source');
  await none.input.fire('keydown', { key: 'Enter' });
});

test('results are bounded', async () => {
  const many = Array.from({ length: 40 }, (_, i) => hi(`https://h${i}.example/`, `기록 ${i}`));
  const t = await mount({ bookmarks: Array.from({ length: 40 }, (_, i) => bm(`b${i}`, `북마크 ${i}`, `https://b${i}.example/`)), history: many });
  await t.type('기');
  assert.equal(t.options().length, S.MAX_RESULTS);
  assert.equal(t.options().filter((o) => o.attributes['data-source'] === 'bookmarks').length, 4);
});

test('opt-out: the button turns suggestions off for this and later new tabs, and on again', async () => {
  const storage = fakeStorage();
  const a = await mount({ storage });
  const toggle = D.one(a.root, 'start-suggest-toggle');
  assert.equal(toggle.hidden, false);
  assert.equal(toggle.textContent, '주소 제안 끄기');
  await a.type('고래');
  assert.equal(a.options().length, 2);
  await toggle.click(); await flush();
  assert.deepEqual(storage.sets, [{ [KEY]: false }]);
  assert.equal(a.list().hidden, true);
  assert.equal(toggle.textContent, '주소 제안 켜기');
  assert.equal(a.doc.activeElement, a.input);
  a.chrome.calls.bookmarks.length = 0;
  await a.type('고래 지도');
  assert.deepEqual(a.chrome.calls.bookmarks, []);

  const b = await mount({ storage }); // another new tab, same profile
  await b.type('고래');
  assert.deepEqual(b.chrome.calls, { bookmarks: [], history: [] });
  assert.equal(D.one(b.root, 'start-suggest-toggle').textContent, '주소 제안 켜기');
  await D.one(b.root, 'start-suggest-toggle').click(); await flush();
  assert.equal(storage.data[KEY], true);
  await b.type('고래');
  assert.equal(b.options().length, 2);
  assert.equal(a.chrome.calls.bookmarks.length, 0);
  // The other open tab follows the change made elsewhere.
  assert.equal(toggle.textContent, '주소 제안 끄기');
  await a.type('고래');
  assert.equal(a.options().length, 2);
});

test('opt-out: an unreadable or unwritable store keeps working and says the choice was not saved', async () => {
  const t = await mount({ storage: fakeStorage({ [KEY]: false }, { fail: true }) });
  await t.type('고래');
  assert.equal(t.options().length, 2, 'an unreadable preference means the default (on)');
  await D.one(t.root, 'start-suggest-toggle').click(); await flush();
  assert.ok(D.one(t.root, 'start-suggest-status').textContent.includes('저장되지 않았습니다'));
  assert.equal(t.list().hidden, true, 'it is off for this tab all the same');
  const off = await mount({ storage: fakeStorage({ [KEY]: false }) });
  await off.type('고래');
  assert.deepEqual(off.chrome.calls, { bookmarks: [], history: [] });
  assert.equal(D.one(off.root, 'start-suggest-toggle').textContent, '주소 제안 켜기');
});

test('native address validation still runs on submit: an unopenable Windows path gets its message, no search', async () => {
  const t = await mount();
  await t.type('C:\\docs\\a.txt');
  await D.one(t.root, 'start-form').fire('submit'); await flush();
  assert.equal(D.one(t.root, 'start-message').hidden, false, 'the native validation message is shown');
  assert.deepEqual(t.chrome.log.searched, []);
});
