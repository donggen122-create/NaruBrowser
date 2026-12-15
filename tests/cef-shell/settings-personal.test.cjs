'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const test = require('node:test');
const vm = require('node:vm');
const D = require('./fake-dom.cjs');
const Catalog = require('../../cef-host/extension/settings-catalog.js');
const UI = require('../../cef-host/extension/settings-ui.js');
const Personal = require('../../cef-host/extension/settings-personal.js');

const modeKey = 'naru.newtab.defaultMode';
const settings = { screenshot_enabled: true, sidebar_bookmarks: true, sidebar_recent_chats: 5,
  tab_switch_order: 'mru', new_tab_position: 'bottom' };
const languageState = (selected) => ({
  supported: true, value: { selected, effective: selected, forced: [], choices: ['ko', 'en-US', 'ja'] },
});
const zoomSteps = [50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200];
const runningZoom = { ok: true, support: 'supported', steps: zoomSteps, percent: 100, host_percent: 100 };
const tick = () => new Promise((done) => setImmediate(done));
const click = (node) => node.fire('click', { isTrusted: true, detail: 0 });
const hasClass = (node, token) => node.className.split(' ').includes(token);

test('personal renderers load as a classic script, module and CommonJS dependency', () => {
  const file = require.resolve('../../cef-host/extension/settings-personal.js');
  const script = vm.createContext({});
  vm.runInContext(fs.readFileSync(file, 'utf8'), script);
  assert.equal(typeof script.NaruSettingsPersonal.mountPage, 'function');
  assert.equal(typeof Personal.mountPage, 'function');
  execFileSync(process.execPath, ['--input-type=module', '-e', `
    import { readFileSync } from 'node:fs';
    await import('data:text/javascript;base64,' + readFileSync(process.argv[1]).toString('base64'));
    if (typeof globalThis.NaruSettingsPersonal.mountPage !== 'function') process.exit(1);
  `, file]);
});

function fixture(pageId, overrides = {}) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  win.top = win;
  win.location = { pathname: '/settings.html', hash: `#${pageId}` };
  win.history = { pushState(state, _unused, hash) { this.state = state; win.location.hash = hash; } };
  const chrome = D.fakeChrome();
  const createElement = doc.createElement;
  doc.createElement = (tag) => {
    const node = createElement(tag);
    node.ownerDocument = doc;
    node.getBoundingClientRect = () => ({ left: 0, top: 0, width: 40 });
    return node;
  };
  let mode = 'ask';
  const modeWrites = [];
  const changes = new Set();
  function changeMode(value, scope = 'local') {
    if (scope === 'local') mode = value;
    for (const listener of changes) listener({ [modeKey]: { newValue: value } }, scope);
  }
  chrome.storage = {
    local: { async get() { return { [modeKey]: mode }; }, async set(patch) { modeWrites.push(patch); changeMode(patch[modeKey]); } },
    onChanged: { addListener: (listener) => changes.add(listener), removeListener: (listener) => changes.delete(listener) },
  };
  const calls = [];
  const controls = { ...settings };
  let subscriptions = [{ id: 'builtin', name: '<기본 구독>', enabled: true, builtin: true }];
  let adEnabled = true;
  let savedRules = ['||old.example^'];
  const api = Object.assign(async (method, endpoint, data) => {
    calls.push({ method, endpoint, data });
    if (endpoint === '/v1/default-apps') return { status: 200, json: { ok: true, action: 'open' } };
    if (endpoint === '/v1/shortcuts' && method === 'GET') return { status: 200, json: { ok: true, shortcuts: [] } };
    return { status: 404, json: { ok: false } };
  }, {
    async settingsControls(req) {
      calls.push(req);
      switch (req.op) {
        case 'get_all': return { ok: true, settings: { ...controls } };
        case 'open_page': return { ok: true };
        case 'get_default_zoom': return { ...runningZoom };
        case 'set_default_zoom': return { ...runningZoom, percent: req.percent };
        case 'get_default_font_size': return { ok: true, support: 'supported', px: 16 };
        case 'list_site_permissions': return { ok: true, rules: [] };
        case 'get_language_settings': return { ok: true, preferred_languages: languageState(['ko', 'en-US']),
          spellcheck_enabled: { supported: false, reason: 'no_dictionaries' } };
        case 'set_preferred_languages': return { ok: true, preferred_languages: languageState(req.value) };
        case 'get_cookie_policy': return { ok: true, third_party_cookies: { supported: true, value: 'allow' } };
        case 'set_third_party_cookies': return { ok: true, third_party_cookies: { supported: true, value: req.value } };
        default:
          controls[req.op.slice(4)] = req.value;
          return { ok: true, settings: { ...controls } };
      }
    },
    async browserSettings(req) {
      calls.push(req);
      return { ok: true, searchEngine: req.id || 'google', engines: [{ id: 'google', name: 'Google' }, { id: 'bing', name: 'Bing' }] };
    },
    async updateCheck(req) {
      calls.push(req);
      return { ok: true, status: req.action === 'status' ? 'configured' : 'up_to_date',
        currentVersion: '1.2.3', latestVersion: '1.2.3', updateAvailable: false };
    },
    async adblock(req) {
      calls.push(req);
      switch (req.action) {
        case 'set_enabled': adEnabled = req.enabled; break;
        case 'add_subscription':
          subscriptions = [...subscriptions, { id: 'custom', name: req.name, enabled: true, builtin: false }];
          break;
        case 'set_subscription_enabled':
          subscriptions = subscriptions.map((sub) => sub.id === req.id ? { ...sub, enabled: req.enabled } : sub);
          break;
        case 'remove_subscription': subscriptions = subscriptions.filter((sub) => sub.id !== req.id); break;
        case 'set_custom_rules': savedRules = req.rules_text.split('\n'); break;
        case 'refresh_subscriptions':
          subscriptions = subscriptions.map((sub) => ({ ...sub, last_error: '구독 서버에 연결하지 못했습니다.' }));
          break;
      }
      return { ok: true, enabled: adEnabled, subscriptions, custom_rules: savedRules, subscription_rule_count: 13 };
    },
    ...overrides.api,
  });
  const themeListeners = new Set();
  let theme = 'system';
  const appearance = {
    read: () => theme,
    set(value) { theme = value; for (const listener of themeListeners) listener(value); return true; },
    subscribe(listener) { themeListeners.add(listener); return () => themeListeners.delete(listener); },
  };
  let ready;
  const { canSetDefaultBrowser = true } = overrides;
  const env = { chrome, win, doc, api, appearance, canSetDefaultBrowser,
    openPage: (target) => api.settingsControls({ op: 'open_page', target }) };
  const ui = UI.mount(doc.app, { ...env, isAvailable: () => canSetDefaultBrowser,
    mountPage(route, context) { ready = Personal.mountPage(route, context, env); return ready; },
  });
  const find = (root, attr, value) => D.all(root, (node) => node.getAttribute(attr) === value)[0];
  const row = (id) => find(doc.app, 'data-settings-row', id);
  const byText = (root, label) => D.all(root, (node) => node.tagName === 'BUTTON' && node.textContent === label)[0];
  return { ui, env, doc, chrome, row, byText, find, calls, changeMode, modeWrites, changes, themeListeners, get ready() { return ready; } };
}

function description(row) {
  return D.all(row, (node) => hasClass(node, 'ui-settings-row-desc')).map((node) => node.textContent);
}

async function choose(row, id) {
  const trigger = D.all(row, (node) => node.getAttribute('aria-haspopup') === 'listbox')[0];
  await click(trigger);
  const item = D.all(row, (node) => node.getAttribute('data-id') === id)[0];
  await click(item);
  await tick();
  return trigger;
}

test('general mounts catalog rows, opens only fixed destinations, and uses actual browser version', async () => {
  const f = fixture('general');
  await f.ready;
  assert.deepEqual(D.all(f.doc.app, (node) => node.getAttribute('data-settings-row')).map((node) => node.getAttribute('data-settings-row')),
    Catalog.ROWS.filter((row) => row.pageId === 'general').map((row) => row.id));
  assert.deepEqual(description(f.row('browser-version')), ['1.2.3']);
  assert.deepEqual(description(f.row('check-for-updates')), ['확인 전']);
  assert.ok(f.calls.every((request) => request.op !== 'get_cookie_policy' && request.action !== 'get_all'));
  const defaultButton = f.byText(f.row('set-default-browser'), '열기');
  await defaultButton.fire('click', { isTrusted: false });
  assert.ok(!f.calls.some(({ endpoint }) => endpoint === '/v1/default-apps'));
  await click(defaultButton);
  assert.deepEqual(f.calls.at(-1), { method: 'POST', endpoint: '/v1/default-apps', data: { action: 'open' } });
  assert.deepEqual(description(f.row('set-default-browser')), []);
  for (const [id, target] of [['startup-pages', 'startup_settings'], ['import-bookmarks', 'bookmark_transfer'], ['import-browser', 'browser_import']]) {
    await click(f.find(f.row(id), 'aria-label', Catalog.ROW_BY_ID[id].label));
    assert.deepEqual(f.calls.at(-1), { op: 'open_page', target });
  }
  assert.deepEqual(f.chrome.log.created, []);
  await click(f.byText(f.row('check-for-updates'), '업데이트 확인'));
  assert.match(description(f.row('check-for-updates'))[0], /최신 버전/);
  f.ui.dispose();
  const alreadyDefault = fixture('general', { canSetDefaultBrowser: false });
  await alreadyDefault.ready;
  assert.equal(alreadyDefault.row('set-default-browser'), undefined);
  alreadyDefault.ui.dispose();
});

test('general patches one value at a time and restores rejected search and screenshot writes', async () => {
  let engineFails = true;
  let screenshotFails = true;
  const f = fixture('general', { api: {
    async browserSettings(req) {
      return engineFails && req.action === 'set_search_engine' ? { ok: false, error: '엔진 저장 실패' }
        : { ok: true, searchEngine: req.id || 'google', engines: [{ id: 'google', name: 'Google' }, { id: 'bing', name: 'Bing' }] };
    },
    async settingsControls(req) {
      if (req.op === 'get_all') return { ok: true, settings };
      if (req.op === 'set_screenshot_enabled') return screenshotFails
        ? { ok: false, error: '스크린샷 저장 실패' } : { ok: true, settings: { ...settings, screenshot_enabled: req.value } };
      return { ok: true, preferred_languages: languageState(['ko']), spellcheck_enabled: { supported: true, value: true } };
    },
  } });
  await f.ready;
  const trigger = await choose(f.row('default-search-engine'), 'bing');
  assert.match(trigger.getAttribute('aria-label'), /Google/);
  assert.match(D.text(f.row('default-search-engine')), /엔진 저장 실패/);
  engineFails = false;
  await choose(f.row('default-search-engine'), 'bing');
  assert.match(trigger.getAttribute('aria-label'), /Bing/);
  assert.doesNotMatch(D.text(f.row('default-search-engine')), /엔진 저장 실패/);
  const shot = f.find(f.row('screenshots'), 'role', 'switch');
  await click(shot);
  assert.equal(shot.getAttribute('aria-checked'), 'true');
  assert.match(D.text(f.row('screenshots')), /스크린샷 저장 실패/);
  screenshotFails = false;
  await click(shot);
  assert.equal(shot.getAttribute('aria-checked'), 'false');
  const radio = (label) => f.byText(f.row('new-tab-mode'), label);
  assert.equal(radio('질문').getAttribute('aria-checked'), 'true');
  await click(radio('검색'));
  assert.deepEqual(f.modeWrites, [{ [modeKey]: 'search' }]);
  f.changeMode('ask', 'sync');
  assert.equal(radio('검색').getAttribute('aria-checked'), 'true');
  f.changeMode('ask');
  assert.equal(radio('질문').getAttribute('aria-checked'), 'true');
  f.env.chrome.storage.local.set = async () => { throw new Error('storage error'); };
  await click(radio('검색'));
  assert.equal(radio('질문').getAttribute('aria-checked'), 'true');
  assert.match(D.text(f.row('new-tab-mode')), /새 탭 모드를 저장하지 못했습니다/);
  f.ui.dispose();
  assert.equal(f.changes.size, 0);
});

test('language modal edits ordered tags, preserves draft on failure and clears it on cancel', async () => {
  const writes = [];
  let reject = true;
  const f = fixture('general', { api: { async settingsControls(req) {
    if (req.op === 'get_all') return { ok: true, settings };
    if (req.op === 'get_language_settings') return { ok: true, preferred_languages: languageState(['ko', 'en-US']),
      spellcheck_enabled: { supported: false, reason: 'no_dictionaries' } };
    writes.push(req);
    return reject ? { ok: false, error: '거절됨' } : { ok: true, preferred_languages: languageState(req.value) };
  } } });
  await f.ready;
  assert.match(description(f.row('preferred-languages'))[0], /한국어/);
  assert.match(D.text(f.row('spellcheck')), /맞춤법 사전/);
  assert.equal(f.find(f.row('spellcheck'), 'role', 'switch').disabled, true);
  const open = f.byText(f.row('preferred-languages'), '편집');
  const dialog = f.find(f.doc.app, 'role', 'dialog');
  const selected = f.find(dialog, 'aria-label', '기본 언어');
  const available = f.find(dialog, 'aria-label', '추가할 언어');
  const list = () => selected.children.map((option) => option.getAttribute('value'));
  assert.ok(dialog.hidden);
  await click(open);
  assert.equal(f.doc.activeElement, selected);
  assert.deepEqual(available.children.map((option) => option.getAttribute('value')), ['ja']);
  await click(f.byText(dialog, '추가'));
  await click(f.byText(dialog, '위로'));
  assert.deepEqual(list(), ['ko', 'ja', 'en-US']);
  await click(f.byText(dialog, '저장'));
  assert.deepEqual(writes, [{ op: 'set_preferred_languages', value: ['ko', 'ja', 'en-US'] }]);
  assert.equal(dialog.hidden, false);
  assert.match(D.text(dialog), /기본 언어를 저장하지 못했습니다/);
  assert.deepEqual(list(), ['ko', 'ja', 'en-US']);
  await click(f.byText(dialog, '취소'));
  assert.equal(f.doc.activeElement, open);
  await click(open);
  assert.deepEqual(list(), ['ko', 'en-US']);
  await click(f.byText(dialog, '삭제'));
  assert.equal(f.byText(dialog, '삭제').disabled, true);
  reject = false;
  await click(f.byText(dialog, '저장'));
  assert.equal(dialog.hidden, true);
  assert.deepEqual(writes.at(-1), { op: 'set_preferred_languages', value: ['en-US'] });
  f.ui.dispose();
});

test('appearance binds theme and tab preferences and opens extension shortcuts in place', async () => {
  const f = fixture('appearance');
  await f.ready;
  assert.deepEqual(D.all(f.doc.app, (node) => node.getAttribute('data-settings-row')).map((node) => node.getAttribute('data-settings-row')),
    Catalog.ROWS.filter((row) => row.pageId === 'appearance').map((row) => row.id));
  const theme = await choose(f.row('theme'), 'dark');
  assert.equal(f.env.appearance.read(), 'dark');
  f.env.appearance.set('light');
  assert.match(theme.getAttribute('aria-label'), /밝게/);
  const sidebarRow = f.row('sidebar-bookmarks');
  const sidebarTrigger = f.find(sidebarRow, 'aria-haspopup', 'menu');
  assert.equal(D.text(sidebarTrigger), '채팅, 북마크');
  await click(sidebarTrigger);
  const chatsItem = f.find(sidebarRow, 'data-id', 'chats');
  const bookmarksItem = f.find(sidebarRow, 'data-id', 'bookmarks');
  assert.equal(chatsItem.getAttribute('aria-checked'), 'true');
  assert.equal(chatsItem.getAttribute('aria-disabled'), 'true');
  assert.equal(bookmarksItem.getAttribute('aria-checked'), 'true');
  await click(chatsItem);
  await click(bookmarksItem);
  await tick();
  assert.equal(D.text(sidebarTrigger), '채팅');
  assert.match(sidebarTrigger.getAttribute('aria-label'), /사이드바 맞춤설정, 채팅$/);
  await choose(f.row('sidebar-recent-chats'), '10');
  await choose(f.row('tab-switch-order'), 'tab_order');
  await choose(f.row('new-tab-position'), 'top');
  assert.deepEqual(f.calls.filter(({ op }) => op?.startsWith('set_')), [
    { op: 'set_sidebar_bookmarks', value: false }, { op: 'set_sidebar_recent_chats', value: 10 },
    { op: 'set_tab_switch_order', value: 'tab_order' }, { op: 'set_new_tab_position', value: 'top' },
  ]);
  assert.deepEqual(description(f.row('default-zoom')), []);
  assert.equal(f.row('advanced-appearance'), undefined);
  await click(f.find(f.row('extension-shortcuts'), 'aria-label', '확장 실행 단축키'));
  assert.equal(f.env.win.location.hash, '#extensions');
  assert.deepEqual(f.chrome.log.created, []);
  f.ui.dispose();
  assert.equal(f.themeListeners.size, 0);
});

test('sidebar customization disables the bookmarks item while saving and syncs on rejection', async () => {
  let resolveWrite;
  let bookmarksWrites = 0;
  const f = fixture('appearance', {
    api: {
      async settingsControls(req) {
        if (req.op === 'get_all') return { ok: true, settings: { ...settings } };
        if (req.op === 'set_sidebar_bookmarks') {
          bookmarksWrites += 1;
          return new Promise((resolve) => { resolveWrite = resolve; });
        }
        return { ok: true, settings: { ...settings } };
      },
    },
  });
  await f.ready;
  const row = f.row('sidebar-bookmarks');
  const trigger = f.find(row, 'aria-haspopup', 'menu');
  assert.equal(D.text(trigger), '채팅, 북마크');

  await click(trigger);
  await click(f.find(row, 'data-id', 'bookmarks'));
  assert.equal(bookmarksWrites, 1);
  assert.equal(trigger.disabled, true);

  const pendingBookmarks = f.find(row, 'data-id', 'bookmarks');
  assert.equal(pendingBookmarks.getAttribute('aria-disabled'), 'true');
  await click(trigger);
  await click(pendingBookmarks);
  assert.equal(bookmarksWrites, 1);

  resolveWrite({ ok: false, error: 'write failed' });
  await tick();
  assert.equal(trigger.disabled, false);
  assert.equal(D.text(trigger), '채팅, 북마크');
  assert.equal(f.find(row, 'data-id', 'bookmarks').getAttribute('aria-disabled'), null);
  assert.equal(f.find(row, 'data-id', 'bookmarks').getAttribute('aria-checked'), 'true');
});

test('sidebar customization keyboard toggle preserves open menu and item focus through commit', async () => {
  let resolveWrite;
  let bookmarksWrites = 0;
  const f = fixture('appearance', {
    api: {
      async settingsControls(req) {
        if (req.op === 'get_all') return { ok: true, settings: { ...settings } };
        if (req.op === 'set_sidebar_bookmarks') {
          bookmarksWrites += 1;
          return new Promise((resolve) => { resolveWrite = resolve; });
        }
        return { ok: true, settings: { ...settings } };
      },
    },
  });
  await f.ready;
  const row = f.row('sidebar-bookmarks');
  const trigger = f.find(row, 'aria-haspopup', 'menu');
  const menu = f.find(row, 'role', 'menu');
  const key = (target, name) => target.fire('keydown', { key: name, isTrusted: true, preventDefault() {}, stopPropagation() {} });

  await click(trigger);
  assert.equal(menu.hidden, false);
  const bookmarks = f.find(row, 'data-id', 'bookmarks');
  bookmarks.focus();
  assert.equal(f.doc.activeElement, bookmarks);

  await key(bookmarks, 'Enter');
  assert.equal(bookmarksWrites, 1);
  assert.equal(menu.hidden, false);
  assert.equal(f.doc.activeElement, bookmarks);
  assert.equal(bookmarks.getAttribute('aria-disabled'), 'true');

  await key(bookmarks, ' ');
  assert.equal(bookmarksWrites, 1);
  assert.equal(menu.hidden, false);
  assert.equal(f.doc.activeElement, bookmarks);

  resolveWrite({ ok: true, settings: { ...settings, sidebar_bookmarks: false } });
  await tick();
  assert.equal(menu.hidden, false);
  assert.equal(f.doc.activeElement, bookmarks);
  assert.equal(bookmarks.getAttribute('aria-disabled'), null);
  assert.equal(bookmarks.getAttribute('aria-checked'), 'false');
  assert.equal(D.text(trigger), '채팅');
});

test('privacy opens native history without mutation, patches cookies, and preserves unsaved filter edits', async () => {
  const f = fixture('privacy');
  await f.ready;
  const history = f.row('clear-browsing-data');
  assert.deepEqual(description(history), ['이 프로필에서 삭제할 방문 기간을 선택합니다']);
  await click(f.find(history, 'aria-label', '방문 기록 삭제'));
  await click(f.find(f.row('view-browsing-history'), 'aria-label', '방문 기록 보기'));
  assert.deepEqual(f.calls.slice(-2), [
    { op: 'open_page', target: 'history_clear' }, { op: 'open_page', target: 'history_view' },
  ]);
  assert.deepEqual(f.chrome.log.created, []);
  assert.equal(f.row('advanced-security'), undefined);
  assert.ok(!D.tags(f.doc.app).includes('DIALOG'));
  assert.deepEqual(description(f.row('view-browsing-history')), []);
  await choose(f.row('third-party-cookies'), 'block_all');
  assert.deepEqual(f.calls.at(-1), { op: 'set_third_party_cookies', value: 'block_all' });
  const manage = f.row('manage-filters');
  const button = f.find(manage, 'aria-label', '필터 관리');
  const panel = f.find(f.doc.app, 'id', 'settings-filter-editor');
  assert.equal(panel.hidden, true);
  assert.deepEqual(description(manage), ['활성 구독 규칙 13개']);
  await click(button);
  assert.equal(button.getAttribute('aria-expanded'), 'true');
  assert.equal(panel.hidden, false);
  const rules = f.find(panel, 'aria-label', '필터 규칙');
  rules.value = '||draft.example^';
  const name = f.find(panel, 'aria-label', '이름');
  const url = f.find(panel, 'aria-label', 'URL');
  name.value = '<새 구독>';
  url.value = 'https://filters.example/list.txt';
  await click(f.byText(panel, '추가'));
  assert.deepEqual(f.calls.at(-1), { action: 'add_subscription', name: '<새 구독>', url: 'https://filters.example/list.txt' });
  assert.equal(name.value, '');
  assert.equal(rules.value, '||draft.example^');
  const toggle = f.find(panel, 'data-sub-focus', 'toggle-custom');
  toggle.checked = false;
  await toggle.fire('change', { isTrusted: true });
  assert.deepEqual(f.calls.at(-1), { action: 'set_subscription_enabled', id: 'custom', enabled: false });
  await click(f.byText(panel, '업데이트'));
  assert.equal(rules.value, '||draft.example^');
  assert.match(D.text(panel), /구독 서버에 연결하지 못했습니다/);
  await click(f.byText(panel, '저장'));
  assert.deepEqual(f.calls.at(-1), { action: 'set_custom_rules', rules_text: '||draft.example^' });
  await click(f.byText(panel, '삭제'));
  assert.deepEqual(f.calls.at(-1), { action: 'remove_subscription', id: 'custom' });
  await click(f.find(f.row('ad-tracker-blocking'), 'role', 'switch'));
  assert.deepEqual(f.calls.at(-1), { action: 'set_enabled', enabled: false });
  assert.deepEqual(description(manage), ['활성 구독 규칙 0개']);
  f.ui.dispose();
});

test('managed and unsupported preferences use distinct behavior and late responses do not mount controls', async () => {
  let resolve;
  const deferred = new Promise((done) => { resolve = done; });
  const f = fixture('general', { api: { async settingsControls(req) {
    if (req.op === 'get_all') return deferred;
    if (req.op === 'get_cookie_policy') return { ok: true, third_party_cookies: { supported: false, reason: 'managed', value: 'allow' } };
    return { ok: true, preferred_languages: { supported: false, reason: 'unregistered' },
      spellcheck_enabled: { supported: false, reason: 'unregistered' } };
  } } });
  await tick();
  const pending = f.ready;
  for (const id of ['preferred-languages', 'spellcheck']) {
    assert.equal(f.row(id).hidden, true);
    assert.equal(D.tags(f.row(id)).includes('BUTTON'), false);
  }
  const shot = f.row('screenshots');
  f.ui.setRoute('privacy');
  await f.ready;
  const cookie = f.row('third-party-cookies');
  assert.match(D.text(cookie), /관리 정책/);
  assert.equal(f.find(cookie, 'aria-haspopup', 'listbox').disabled, true);
  assert.deepEqual(f.chrome.log.created, []);
  resolve({ ok: true, settings });
  await pending;
  assert.equal(f.find(shot, 'role', 'switch'), undefined);
  f.ui.dispose();
});

test('spellcheck reflects verified writes and unsupported cookies are hidden', async () => {
  const writes = [];
  const f = fixture('general', { api: { async settingsControls(req) {
    switch (req.op) {
      case 'get_all': return { ok: true, settings };
      case 'get_language_settings': return { ok: true, preferred_languages: languageState(['ko']),
        spellcheck_enabled: { supported: true, value: true } };
      case 'get_cookie_policy': return { ok: true, third_party_cookies: { supported: false, reason: 'unsupported_value' } };
      case 'set_spellcheck_enabled':
        writes.push(req);
        return { ok: true, spellcheck_enabled: { supported: true, value: req.value } };
      default: return { ok: false };
    }
  } } });
  await f.ready;
  const spell = f.find(f.row('spellcheck'), 'role', 'switch');
  await click(spell);
  assert.deepEqual(writes, [{ op: 'set_spellcheck_enabled', value: false }]);
  assert.equal(spell.getAttribute('aria-checked'), 'false');
  f.ui.setRoute('privacy');
  await f.ready;
  assert.equal(f.row('third-party-cookies').hidden, true);
  assert.equal(D.tags(f.row('third-party-cookies')).includes('BUTTON'), false);
  assert.deepEqual(f.chrome.log.created, []);
  f.ui.dispose();
});

for (const compareLevels of [true, false]) {
  test(`zoom lists the host steps and clears the restart notice when reverted (${compareLevels ? 'level' : 'percent'})`, async (t) => {
    const writes = [];
    const state = (percent) => ({ ...runningZoom, percent, ...(compareLevels ? {
      level: Math.log(percent / 100) / Math.log(1.2), host_level: 0, host_percent: 99,
    } : {}) });
    const f = fixture('appearance', { api: { async settingsControls(req) {
      if (req.op === 'get_all') return { ok: true, settings };
      if (req.op === 'get_default_font_size') return { ok: true, support: 'supported', px: 16 };
      if (req.op === 'get_default_zoom') return state(100);
      assert.equal(req.op, 'set_default_zoom');
      writes.push(req);
      return req.percent === 150 ? { ok: false, error: 'invalid_zoom' } : state(req.percent);
    } } });
    t.after(f.ui.dispose);
    await f.ready;
    const select = f.find(f.row('default-zoom'), 'aria-label', '확대 비율');
    const notice = f.find(f.row('default-zoom'), 'id', 'settings-default-zoom-notice');
    assert.equal(select.tagName, 'SELECT');
    assert.deepEqual(select.children.map((node) => node.textContent), zoomSteps.map((step) => `${step}%`));
    assert.equal(select.getAttribute('aria-describedby'), notice.getAttribute('id'));
    assert.equal(notice.getAttribute('role'), 'status');
    assert.equal(select.value, '100');
    assert.equal(notice.hidden, true);
    const change = async (value) => { select.value = value; await select.fire('change'); };
    await change('120');
    assert.deepEqual(writes, []);
    assert.equal(select.value, '100');
    await change('125');
    const saved = '125%로 저장했습니다. 나루를 완전히 종료한 뒤 다시 열면 적용됩니다.';
    assert.equal(select.value, '125');
    assert.equal(notice.hidden, false);
    assert.equal(notice.textContent, saved);
    await change('150');
    assert.equal(select.value, '125');
    assert.equal(notice.textContent, saved);
    assert.match(D.text(f.row('default-zoom')), /확대 비율을 저장하지 못했습니다/);
    await change('100');
    assert.deepEqual(writes, [125, 150, 100].map((percent) => ({ op: 'set_default_zoom', percent })));
    assert.equal(select.value, '100');
    assert.equal(notice.hidden, true);
    assert.equal(notice.textContent, '');
    assert.deepEqual(f.chrome.log.created, []);
  });
}

test('font size enforces integer bounds, renders host readback and restores a rejected write', async (t) => {
  const writes = [];
  const size = (px) => ({ ok: true, support: 'supported', px });
  const f = fixture('appearance', { api: { async settingsControls(req) {
    if (req.op === 'get_all') return { ok: true, settings };
    if (req.op === 'get_default_zoom') return runningZoom;
    if (req.op === 'get_default_font_size') return size(16);
    assert.equal(req.op, 'set_default_font_size');
    writes.push(req);
    if (req.px === 20) return size(21);
    if (req.px === 23) return size(73);
    return size(req.px);
  } } });
  t.after(f.ui.dispose);
  await f.ready;
  const row = f.row('default-font-size');
  const input = f.find(row, 'aria-label', '기본 글꼴 크기');
  assert.deepEqual(['type', 'min', 'max', 'step'].map((attr) => input.getAttribute(attr)), ['number', '9', '72', '1']);
  assert.equal(input.value, '16');
  const change = async (value, event = 'change') => { input.value = value; await input.fire(event); };
  for (const value of ['8', '73', '9.5', '', 'invalid']) {
    await change(value);
    assert.match(D.text(row), /글꼴 크기는 9~72 사이의 정수/);
  }
  assert.deepEqual(writes, []);
  for (const [inputValue, readback] of [['9', '9'], ['72', '72'], ['20', '21']]) {
    await change(inputValue, inputValue === '72' ? 'blur' : 'change');
    assert.equal(input.value, readback);
    assert.doesNotMatch(D.text(row), /저장하지 못했습니다|9~72/);
  }
  await change('23');
  assert.equal(input.value, '21');
  assert.match(D.text(row), /글꼴 크기를 저장하지 못했습니다/);
  assert.deepEqual(writes, [9, 72, 20, 23].map((px) => ({ op: 'set_default_font_size', px })));
});

test('zoom and font size reflect their own managed and unsupported states', async (t) => {
  for (const managed of [true, false]) {
    const support = managed ? 'managed' : 'unsupported';
    const requests = [];
    const f = fixture('appearance', { api: { async settingsControls(req) {
      requests.push(req.op);
      switch (req.op) {
        case 'get_all': return { ok: true, settings };
        case 'get_default_zoom': return { ...runningZoom, support };
        case 'get_default_font_size': return { ok: true, px: 16, support };
        default: assert.fail(`unexpected settings write: ${req.op}`);
      }
    } } });
    t.after(f.ui.dispose);
    await f.ready;
    for (const [id, label] of [['default-zoom', '확대 비율'], ['default-font-size', '기본 글꼴 크기']]) {
      const row = f.row(id);
      assert.equal(row.hidden, !managed);
      const control = f.find(row, 'aria-label', label);
      if (managed) {
        assert.equal(control.disabled, true);
        assert.match(D.text(row), /관리 정책/);
        control.value = id === 'default-zoom' ? '125' : '20';
        await control.fire('change');
      } else assert.equal(control, undefined);
    }
    assert.deepEqual(requests.sort(), ['get_all', 'get_default_font_size', 'get_default_zoom']);
    assert.deepEqual(f.chrome.log.created, []);
  }
});

test('language and spellcheck capability states apply independently', async (t) => {
  const managed = { supported: false, reason: 'managed' };
  const unsupported = { supported: false, reason: 'unsupported' };
  for (const [language, spell, languageHidden, spellHidden] of [
    [{ ...languageState(['ko']), ...managed }, unsupported, false, true],
    [unsupported, { ...managed, value: true }, true, false],
  ]) {
    const calls = [];
    const f = fixture('general', { api: { async settingsControls(req) {
      calls.push(req.op);
      if (req.op === 'get_all') return { ok: true, settings };
      return { ok: true, preferred_languages: language, spellcheck_enabled: spell };
    } } });
    t.after(f.ui.dispose);
    await f.ready;
    const langRow = f.row('preferred-languages');
    const spellRow = f.row('spellcheck');
    assert.equal(langRow.hidden, languageHidden);
    assert.equal(spellRow.hidden, spellHidden);
    const restricted = languageHidden ? spellRow : langRow;
    assert.match(D.text(restricted), /관리 정책/);
    assert.equal(D.all(restricted, (node) => node.tagName === 'BUTTON')[0].disabled, true);
    assert.equal(D.all(languageHidden ? langRow : spellRow, (node) => node.tagName === 'BUTTON').length, 0);
    assert.deepEqual(calls.sort(), ['get_all', 'get_language_settings']);
    assert.deepEqual(f.chrome.log.created, []);
  }
});

test('site permissions prefill a normalized origin and save or clear only the five offered permissions', async (t) => {
  const f = fixture('privacy');
  t.after(f.ui.dispose);
  await f.ready;
  await click(f.find(f.row('site-settings'), 'aria-label', '사이트 설정'));
  assert.equal(f.env.win.location.hash, '#site-permissions');
  assert.deepEqual(f.calls.at(-1), { op: 'list_site_permissions' });

  const origin = 'https://example.test:8443';
  const requests = [];
  let refuseWrite = false;
  let rules = [{ origin, permission: 'notifications', decision: 'block' }];
  const ignored = ['popups', 'autoplay'].map((permission) => ({ origin, permission, decision: 'allow' }));
  ignored.push({ origin, permission: 'clipboard', decision: 'ask' }, { origin, permission: 'camera', decision: 'invalid' });
  const reply = () => ({ ok: true, rules: [...rules, ...ignored] });
  f.env.api.settingsControls = async (req) => {
    requests.push(req);
    if (req.op === 'list_site_permissions') return reply();
    assert.equal(req.op, 'set_site_permission');
    if (refuseWrite) return { ok: false, error: 'invalid_origin' };
    const rule = { origin: new URL(req.origin).origin, permission: req.permission, decision: req.decision };
    rules = rules.filter((item) => item.origin !== rule.origin || item.permission !== rule.permission);
    if (rule.decision !== 'ask') rules.push(rule);
    return reply();
  };
  f.ui.setRoute('#site-permissions?origin=' + encodeURIComponent('HTTPS://EXAMPLE.test:8443/'));
  await f.ready;
  const input = f.find(f.doc.app, 'aria-label', '사이트 주소');
  const permission = f.find(f.doc.app, 'aria-label', '권한');
  const decision = f.find(f.doc.app, 'aria-label', '권한 설정');
  const list = f.find(f.doc.app, 'aria-label', '저장된 사이트 권한');
  const form = D.all(f.doc.app, (node) => node.tagName === 'FORM')[0];
  const ids = (select) => select.children.map((node) => node.getAttribute('value'));
  assert.equal(input.value, origin);
  assert.deepEqual(ids(permission), ['notifications', 'camera', 'microphone', 'geolocation', 'clipboard']);
  assert.deepEqual(ids(decision), ['ask', 'allow', 'block']);
  assert.equal(list.children.length, 1);
  assert.equal(list.children[0].getAttribute('data-highlighted'), 'true');
  const main = D.all(f.doc.app, (node) => node.tagName === 'MAIN')[0];
  assert.doesNotMatch(D.text(main), /popups|autoplay|팝업|자동 재생/i);
  permission.value = 'camera';
  decision.value = 'allow';
  for (const invalid of ['https://example.test/path', 'https://example.test/?q=1', 'https://example.test#fragment',
    'https://user@example.test', 'https://*.example.test', 'https://example.test\\path', 'file:///C:/local.html', 'javascript:1', 'example.test']) {
    input.value = invalid;
    await form.fire('submit');
    assert.equal(f.doc.activeElement, input);
    assert.match(D.text(f.find(f.doc.app, 'role', 'alert')), /사이트 주소를 https:\/\/example.com 형식/);
  }
  assert.deepEqual(requests, [{ op: 'list_site_permissions' }]);
  input.value = '  HTTPS://EXAMPLE.test:8443/  ';
  await form.fire('submit');
  const saved = () => f.find(list, 'aria-label', origin + ' 카메라');
  assert.equal(saved().value, 'allow');
  refuseWrite = true;
  saved().value = 'block';
  await saved().fire('change');
  assert.equal(saved().value, 'allow');
  assert.match(D.text(f.find(main, 'role', 'alert')), /사이트 주소를 https:\/\/example.com 형식/);
  refuseWrite = false;
  saved().value = 'block';
  await saved().fire('change');
  assert.equal(saved().value, 'block');
  assert.equal(f.find(main, 'role', 'alert').hidden, true);
  saved().value = 'ask';
  await saved().fire('change');
  assert.equal(saved(), undefined);
  assert.equal(list.children.length, 1);
  assert.deepEqual(requests.slice(1), [
    { op: 'set_site_permission', origin: 'HTTPS://EXAMPLE.test:8443/', permission: 'camera', decision: 'allow' },
    { op: 'set_site_permission', origin, permission: 'camera', decision: 'block' },
    { op: 'set_site_permission', origin, permission: 'camera', decision: 'block' },
    { op: 'set_site_permission', origin, permission: 'camera', decision: 'ask' },
  ]);
  f.ui.setRoute('#site-permissions?origin=' + encodeURIComponent(origin + '/private'));
  await f.ready;
  assert.equal(f.find(f.doc.app, 'aria-label', '사이트 주소').value, '');
  assert.deepEqual(f.chrome.log.created, []);
});

test('appearance applies local updates, cross-window changes and system palette settings', () => {
  const source = fs.readFileSync(path.join(__dirname, '../../cef-host/extension/appearance.js'), 'utf8');
  const win = D.fakeWin();
  const palette = {};
  const store = new Map();
  const localStorage = { getItem: (key) => store.get(key), setItem: (key, value) => store.set(key, value), removeItem: (key) => store.delete(key) };
  vm.runInNewContext(source, { window: win, document: { querySelectorAll: () => [palette] }, localStorage });
  const observed = [];
  const dispose = win.NaruAppearance.subscribe((value) => observed.push(value));
  assert.equal(palette.media, '(prefers-color-scheme: dark)');
  assert.equal(win.NaruAppearance.set('dark'), true);
  assert.equal(palette.media, 'all');
  const key = 'naru.appearance.theme';
  store.set(key, 'light');
  win.listeners.storage[0]({ key });
  assert.equal(palette.media, 'not all');
  dispose();
  assert.equal(win.NaruAppearance.set('system'), true);
  assert.equal(palette.media, '(prefers-color-scheme: dark)');
  assert.deepEqual(observed, ['dark', 'light']);
});
