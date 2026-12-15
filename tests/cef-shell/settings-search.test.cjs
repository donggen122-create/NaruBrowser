'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const C = require(path.join(ext, 'settings-catalog.js'));
const UI = require(path.join(ext, 'settings-ui.js'));
const S = require(path.join(ext, 'settings-search.js'));

function fixture() {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const chrome = D.fakeChrome();
  const timers = new Map();
  const chosen = [];
  const navigations = [];
  let serial = 0;
  win.top = win;
  win.setTimeout = (handler, delay) => {
    timers.set(++serial, { handler, delay });
    return serial;
  };
  win.clearTimeout = (id) => timers.delete(id);
  win.location = { pathname: '/settings.html', hash: '#general', assign: (url) => navigations.push(url) };
  win.history = { pushState(state, _title, hash) { this.state = state; win.location.hash = hash; } };
  const node = doc.createElement;
  doc.createElement = (tag) => {
    const el = node(tag);
    el.clientWidth = 500;
    const add = el.addEventListener.bind(el);
    el.addEventListener = (type, listener, capture) => {
      if (capture) (el.listeners[type] ||= []).unshift(listener);
      else add(type, listener);
    };
    el.removeEventListener = (type, listener) => {
      el.listeners[type] = el.listeners[type]?.filter((entry) => entry !== listener) || [];
    };
    el.fire = async (type, fields = {}) => {
      const event = { ...fields, preventDefault() { this.prevented = true; },
        stopImmediatePropagation() { this.stopped = true; } };
      for (const handler of [...(el.listeners[type] || [])]) {
        await handler(event);
        if (event.stopped) break;
      }
      return event;
    };
    return el;
  };
  const view = UI.mount(doc.app, { doc, win, chrome, isAvailable: () => false,
    mountPage(route, context) {
      chosen.push(route.pageId);
      if (route.pageId !== 'privacy') return;
      context.section('browsing-history').appendChild(UI.createRow(doc, C.ROW_BY_ID['clear-browsing-data'], { chrome }).el);
    },
  });
  const { input, list } = view.search;
  const unbind = S.bindComposition(input);
  input.focus();
  const type = (value, event) => { input.value = value; return input.fire('input', event); };
  return { doc, win, chrome, timers, chosen, navigations, input, list, type, view,
    dispose() { unbind(); view.dispose(); } };
}

test('catalog search ranks fixed page and row names, supports normalization and excludes legacy tools', () => {
  assert.equal(C.search('방문 기록 삭제')[0].rowId, 'clear-browsing-data');
  assert.equal(C.search('MCP 서버')[0].pageId, 'plugins');
  assert.deepEqual(C.search('방문 기록 삭제').map((r) => r.id),
    C.search('방문 기록 삭제'.normalize('NFD')).map((r) => r.id));
  assert.equal(C.search('SEARCH ENGINE')[0].rowId, 'default-search-engine');
  assert.deepEqual(C.search('방문 기록 없는단어'), []);
  for (const term of ['BITS', '기기 폐기', 'Lasso', '요금제', '내 프로필 이름', 'private.example']) {
    assert.deepEqual(C.search(term), []);
  }
  assert.ok(C.search('금고 설정', () => true).some((r) => r.rowId === 'enroll-vault'));
  assert.ok(!C.search('금고 설정', () => false).some((r) => r.rowId === 'enroll-vault'));
});

test('the popover keeps input focus for wrapping arrow navigation and ignores IME input and keys', async () => {
  const f = fixture();
  await f.type('검색');
  const options = f.list.children;
  assert.ok(options.length >= 2);
  assert.equal(f.input.getAttribute('role'), 'combobox');
  assert.equal(f.list.getAttribute('role'), 'listbox');
  assert.equal(f.input.getAttribute('aria-expanded'), 'true');
  assert.equal(options[0].getAttribute('aria-selected'), 'true');
  await f.input.fire('keydown', { key: 'ArrowUp' });
  assert.equal(f.input.getAttribute('aria-activedescendant'), options.at(-1).getAttribute('id'));
  await f.input.fire('keydown', { key: 'ArrowDown' });
  assert.equal(f.input.getAttribute('aria-activedescendant'), options[0].getAttribute('id'));
  assert.equal(f.doc.activeElement, f.input);

  await f.input.fire('compositionstart');
  await f.type('방문 기록 삭제', { isComposing: true });
  for (const key of ['Enter', 'Escape', 'ArrowUp', 'ArrowDown']) {
    const event = await f.input.fire('keydown', { key });
    assert.equal(event.prevented, undefined);
  }
  assert.equal(f.input.getAttribute('aria-activedescendant'), options[0].getAttribute('id'));
  assert.deepEqual(f.chosen, ['general']);
  await f.input.fire('compositionend');
  assert.equal(D.text(options[0]).split('\n')[0], '방문 기록 삭제');
  await f.input.fire('keydown', { key: 'Escape' });
  assert.equal(f.input.value, '');
  assert.equal(f.input.getAttribute('aria-expanded'), 'false');
  f.dispose();
});

test('search selection focuses and highlights one row for 2250 ms without opening its native action', async () => {
  const f = fixture();
  await f.type('방문 기록 삭제');
  await f.input.fire('keydown', { key: 'Enter' });
  const row = f.doc.activeElement;
  assert.equal(row.getAttribute('data-settings-row'), 'clear-browsing-data');
  assert.deepEqual(row.scrollOptions, { block: 'center', behavior: 'smooth' });
  assert.equal(row.getAttribute('data-highlighted'), 'true');
  assert.deepEqual(f.chrome.log.created, []);
  assert.deepEqual(f.chrome.log.updated, []);
  const [timer] = f.timers.values();
  assert.equal(timer.delay, 2250);
  timer.handler();
  assert.equal(row.getAttribute('data-highlighted'), null);
  f.dispose();
});

test('protected search destinations navigate the current document with only a static row hint', async () => {
  const f = fixture();
  const hints = new Map();
  f.win.sessionStorage = { setItem: (key, value) => hints.set(key, JSON.parse(value)) };
  await f.type('상황 인식 사용');
  await f.input.fire('keydown', { key: 'Enter' });
  assert.deepEqual(f.navigations, ['context-activity.html#settings-context']);
  assert.deepEqual(hints.get('naru.settings.destination'), { pageId: 'context-awareness', sectionId: 'context-collection', rowId: 'context-enabled' });
  assert.deepEqual(f.chrome.log.created, []);
  f.dispose();
});

test('an empty result stays inside the popover and focus leaving the search closes it', async () => {
  const f = fixture();
  await f.type('private.example');
  assert.equal(f.list.children.length, 0);
  assert.match(D.text(f.view.search.el), /설정을 찾을 수 없습니다/);
  assert.equal(f.input.getAttribute('aria-expanded'), 'true');
  await f.view.search.el.fire('focusout', { relatedTarget: f.doc.createElement('button') });
  assert.equal(f.input.getAttribute('aria-expanded'), 'false');
  f.dispose();
});

test('shared state-backed availability keeps mini-popup shortcuts and cookie policy synchronized across search and pages', async () => {
  const P = require(path.join(ext, 'pages.js'));
  let miniEnabled = false;
  let cookieState = { supported: false, reason: 'unsupported' };
  const api = Object.assign(async (_method, endpoint) => {
    if (endpoint === '/v1/shortcuts') return { status: 200, json: { ok: true, shortcuts: [{ command: 'open_mini_popup', chord: null, default_chord: null }] } };
    return { status: 404, json: { ok: false } };
  }, D.fakeApi(), {
    async settingsControls(req) {
      if (req.op === 'get_all') {
        return {
          ok: true,
          settings: { screenshot_enabled: true, sidebar_bookmarks: true, sidebar_recent_chats: 5, tab_switch_order: 'mru', new_tab_position: 'bottom' },
          mini_popup_enabled: miniEnabled,
          third_party_cookies: cookieState,
          preferred_languages: { supported: false, reason: 'unregistered' },
          spellcheck_enabled: { supported: false, reason: 'unregistered' },
        };
      }
      if (req.op === 'get_mini_popup') return { ok: true, mini_popup_enabled: miniEnabled, chord: null, global_hotkey_registered: false };
      if (req.op === 'set_mini_popup_enabled') {
        miniEnabled = req.value;
        return { ok: true, mini_popup_enabled: miniEnabled, chord: null, global_hotkey_registered: false };
      }
      if (req.op === 'get_cookie_policy') return { ok: true, third_party_cookies: cookieState };
      return { ok: false };
    },
    async browserSettings() { return { ok: true, searchEngine: 'google', engines: [{ id: 'google', name: 'Google' }] }; },
    async updateCheck() { return { ok: true, status: 'unconfigured', currentVersion: '1.0.0' }; },
    async adblock() { return { ok: true, enabled: true, subscriptions: [], custom_rules: [], subscription_rule_count: 0 }; },
  });

  // Initial load on #general reads state without mounting #mini-popup or #privacy.
  miniEnabled = true;
  const f = D.mountSettings({ hash: '#general', api });
  await new Promise((resolve) => setImmediate(resolve));
  const searchInput = D.all(f.root, (node) => node.getAttribute('role') === 'combobox')[0];
  const searchList = D.all(f.root, (node) => node.getAttribute('role') === 'listbox')[0];
  const options = () => D.all(searchList, (node) => node.getAttribute('role') === 'option');
  searchInput.focus();
  searchInput.value = '서드 파티 쿠키';
  await searchInput.fire('input');
  assert.equal(options().length, 0);

  searchInput.value = '기본값으로 복원';
  await searchInput.fire('input');
  assert.ok(options().some((opt) => D.text(opt).includes('미니 팝업')));

  // Navigating to #mini-popup and toggling OFF immediately removes mini-popup shortcut items from search.
  await f.win.setHash('mini-popup');
  await new Promise((resolve) => setImmediate(resolve));
  const miniToggle = D.all(f.root, (node) => node.getAttribute('role') === 'switch')[0];
  await miniToggle.fire('click', { isTrusted: true, detail: 0 });
  await new Promise((resolve) => setImmediate(resolve));
  await f.win.setHash('general');
  searchInput.value = '기본값으로 복원';
  await searchInput.fire('input');
  assert.ok(!options().some((opt) => D.text(opt).includes('미니 팝업')));
  f.page.dispose();

  // Protected/incognito settings document does not expose canSetDefaultBrowser or fetch host state.
  const privChrome = Object.assign(D.fakeChrome(), { extension: { inIncognitoContext: true } });
  const priv = D.mountSettings({ hash: '#general', api, chrome: privChrome });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(D.all(priv.root, (node) => node.getAttribute('data-settings-row') === 'set-default-browser').length, 0);
  priv.page.dispose();
  assert.ok(typeof P.PAGES.settings === 'function');
});
