'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const test = require('node:test');
const vm = require('node:vm');
const D = require('./fake-dom.cjs');
const catalogPath = require.resolve('../../cef-host/extension/settings-catalog.js');
const C = require(catalogPath);

test('exposes the same catalog in CommonJS, a classic script and a module', () => {
  const source = fs.readFileSync(catalogPath, 'utf8');
  const script = vm.createContext({});
  vm.runInContext(source, script);
  assert.equal(script.NaruSettingsCatalog.ROWS.length, C.ROWS.length);
  const uiPath = path.join(path.dirname(catalogPath), 'settings-ui.js');
  execFileSync(process.execPath, ['--input-type=module', '-e', `
    import { readFileSync } from 'node:fs';
    for (const file of process.argv.slice(1)) await import('data:text/javascript;base64,' + readFileSync(file).toString('base64'));
    if (globalThis.NaruSettingsCatalog.resolveRoute('#').pageId !== 'general' ||
        typeof globalThis.NaruSettingsUI.mount !== 'function') process.exit(1);
  `, catalogPath, uiPath]);
});

test('organizes settings by task and keeps memory routes, plugin tabs and the extensions action', () => {
  assert.deepEqual(C.GROUPS.map((group) => [group.label, group.pages.map((item) => item.id)]), [
    ['시작과 화면', ['general', 'appearance', 'mini-popup']],
    ['정보 보호', ['privacy', 'passwords']],
    ['AI와 대화', ['models', 'agents', 'archived-chats']],
    ['작업과 기억', ['projects', 'routines', 'memory']],
    ['도구 연결', ['plugins', 'channels', 'developers']],
  ]);
  assert.deepEqual(C.MEMORY_CHILDREN.map(({ id, label }) => [id, label]), [
    ['memory', '개요'], ['memory-history', '기록'], ['context-awareness', '상황 인식'], ['memory-configure', '설정'],
  ]);
  assert.deepEqual(C.PLUGIN_TABS.map(({ label }) => label), ['스킬', 'MCP 서버']);
  assert.deepEqual(C.EXTENSIONS_LINK, { label: '확장 프로그램', icon: 'external', href: 'settings.html#extensions' });
});

test('retains the route kind and fixed destination of each old URL', () => {
  for (const hash of ['', '#missing', '#constructor', '#__proto__', '#context']) {
    assert.equal(C.resolveRoute(hash).pageId, 'general');
    assert.equal(C.resolveRoute(hash).replace, false);
  }
  const aliases = {
    access: ['agents', undefined, 'access'], accounts: ['models', undefined, 'providers'],
    skills: ['plugins', 'skills', undefined], mcp: ['plugins', 'mcp', undefined],
    permissions: ['privacy', undefined, undefined], 'browser-data': ['privacy', undefined, 'browsing-history'],
    about: ['general', undefined, 'about-naru'],
  };
  for (const [id, expected] of Object.entries(aliases)) {
    const route = C.resolveRoute(`#${id}`);
    assert.deepEqual([route.pageId, route.tabId, route.sectionId], expected, id);
    assert.equal(route.href, 'settings.html#' + expected.filter(Boolean).join('/'), id);
    assert.equal(route.replace, true);
  }
  assert.equal(C.resolveRoute('#about').rowId, 'browser-version');
  assert.equal(C.resolveRoute('#memory').pageId, 'memory');
  assert.equal(C.resolveRoute('#memory').replace, false);
  assert.equal(C.resolveRoute('#passwords').href, 'vault.html#settings-passwords');
  assert.equal(C.resolveRoute('#context-awareness').href, 'context-activity.html#settings-context');
  assert.deepEqual(C.PROTECTED_PATHS, { passwords: 'vault.html#settings-passwords', 'context-awareness': 'context-activity.html#settings-context' });
  assert.equal(C.resolveRoute('#plugins/mcp/mcp-list').sectionId, 'mcp-list');
  assert.equal(C.resolveRoute('#appearance/privacy-options').sectionId, undefined);
  const legacy = {
    conversations: ['conversations', null], devices: ['devices', null], extensions: ['extensions', null],
    'devices-extensions': ['devices', 'extensions-panel'], downloads: ['general', 'durable-download-handoff'],
    profiles: ['profiles', null], import: ['import', null], migration: ['migration', null],
    'agent-controls': ['agents', null], 'memory-tools': ['memory', null],
  };
  for (const [id, expected] of Object.entries(legacy)) {
    const route = C.resolveRoute(`#${id}`);
    assert.deepEqual([route.kind, route.legacySection, route.legacyTarget], ['compat', ...expected], id);
    assert.equal(route.href, `settings.html#${id}`);
    assert.deepEqual(C.COMPAT_ROUTES[id], { legacySection: expected[0], legacyTarget: expected[1] });
  }
});

test('advanced compatibility routes mount only on entry and display the parent settings title', async () => {
  const api = D.fakeApi();
  const subscribe = api.subscribe;
  const withRecall = (enabled) => D.sampleAi({ recall: { enabled, ready: true } });
  api.subscribe = (onState, onConn) => {
    const unsubscribe = subscribe(onState, onConn);
    api.push(withRecall(true), 2);
    return unsubscribe;
  };
  const f = D.mountSettings({ hash: '#memory-tools', api });
  const heading = () => D.all(f.root, (node) => node.tagName === 'H1')[0];
  const checkHeading = (href, parent, title) => {
    const node = heading();
    const [link] = D.all(node, (child) => child.tagName === 'A');
    assert.equal(link.getAttribute('href'), href);
    assert.equal(link.textContent, parent);
    assert.match(D.text(node), new RegExp(title));
    return link;
  };
  checkHeading('#memory', '기억 및 컨텍스트', '고급 메모리 관리');
  await f.win.setHash('general');
  await import('../../cef-host/extension/ai/memory.js');
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(api.subscribers.size, 0);
  assert.deepEqual(api.commands, []);
  assert.equal(D.byRole(f.root, 'recall-search').length, 0);
  assert.equal(D.byRole(f.root, 'perm-table').length, 0);
  const rail = D.all(f.root, (node) => node.className === 'settings-rail')[0];
  for (const hash of ['#agent-controls', '#memory-tools']) {
    assert.equal(D.all(rail, (node) => node.getAttribute('href')?.endsWith(hash)).length, 0);
  }

  await f.win.setHash('agent-controls');
  const parent = checkHeading('#agents', '에이전트 및 권한', '고급 에이전트 설정');
  D.one(f.root, 'perm-table');
  assert.equal(api.subscribers.size, 1);
  await parent.click();
  assert.equal(f.win.location.hash, '#agents');
  assert.equal(api.subscribers.size, 0);

  await f.win.setHash('memory-tools');
  await new Promise((resolve) => setImmediate(resolve));
  const memoryHeading = checkHeading('#memory', '기억 및 컨텍스트', '고급 메모리 관리').parentNode;
  assert.equal(D.all(f.root, (node) => node.getAttribute('id') === 'memory-tools')[0].getAttribute('aria-labelledby'),
    memoryHeading.getAttribute('id'));
  assert.equal(api.subscribers.size, 1);
  const recall = D.one(f.root, 'recall-enable');
  assert.equal(recall.checked, true);
  assert.equal(recall.disabled, false);
  api.push(withRecall(false), 3);
  assert.equal(recall.checked, false);
  f.page.dispose();
  assert.equal(api.subscribers.size, 0);
});

test('browser tools and the recent card preference belong to Devices alone', () => {
  for (const hash of ['#devices', '#extensions', '#devices-extensions', '#general']) {
    const { root, page, api } = D.mountSettings({ hash });
    const expected = hash === '#devices' ? 1 : 0;
    for (const href of ['password-generator.html', 'privacy-filter.html']) {
      assert.equal(D.all(root, (node) => node.tagName === 'A' && node.getAttribute('href') === href).length, expected, hash);
    }
    assert.equal(D.byRole(root, 'newtab-recent-count').length, expected, hash);
    assert.equal(api.subscribers.size, 0);
    page.dispose();
  }
});

test('row identities, sections, descriptions and mount targets share one source', () => {
  for (const field of ['id', 'mountTarget', 'testId']) assert.equal(new Set(C.ROWS.map((row) => row[field])).size, C.ROWS.length);
  for (const row of C.ROWS) {
    assert.equal(C.ROW_BY_ID[row.id], row);
    assert.ok(C.PAGES[row.pageId]);
    const section = C.SECTIONS.find(({ pageId, id }) => id === row.sectionId && pageId === row.pageId);
    assert.ok(section);
    assert.equal(row.sectionTitle, section.title);
    assert.equal(row.tabId, section.tabId);
    assert.ok(row.controlType);
    assert.ok(row.description === null || row.description.length > 0);
    assert.ok(!(row.description && row.descriptionSlot));
    assert.ok(Array.isArray(row.searchAliases));
    assert.ok(Object.isFrozen(row));
  }
  assert.equal(C.ROW_BY_ID['follow-up-behavior'].controlType, 'segment');
  assert.equal(C.ROW_BY_ID['shortcut-open-mini-popup'].shortcutCommand, C.ROW_BY_ID['mini-popup-shortcut'].shortcutCommand);
  assert.deepEqual(Object.keys(C.FAQ_ANSWERS), ['cli-faq', 'cli-mcp-faq']);
  for (const [id, query] of [['project-folder', '연결 폴더'], ['skill-instructions', '지침'], ['routine-run-history', '실행 기록'], ['channel-senders', '허용된 발신자']]) {
    assert.equal(C.ROW_BY_ID[id].detail, true);
    assert.ok(!C.search(query).some((hit) => hit.rowId === id), 'detail rows require a selected entity');
  }
  const timezoneHit = C.search('시간대').find((hit) => hit.rowId === 'routine-timezone');
  assert.ok(timezoneHit);
  assert.equal(timezoneHit.sectionId, 'my-routines');
  assert.equal(C.ROW_BY_ID['routine-timezone'].detail, false);
});

test('zoom, font size, history and site permissions keep their settings search destinations', () => {
  assert.equal(C.ROW_BY_ID['default-font-size'].label, '기본 글꼴 크기');
  const clear = C.ROW_BY_ID['clear-browsing-data'];
  assert.equal(clear.label, '방문 기록 삭제');
  assert.equal(clear.description, '이 프로필에서 삭제할 방문 기간을 선택합니다');
  assert.equal(C.resolveRoute('#browser-data').href, 'settings.html#privacy/browsing-history');
  for (const [query, id, type, page, section] of [
    ['zoom', 'default-zoom', 'select', 'appearance', 'appearance-options'],
    ['font size', 'default-font-size', 'number', 'appearance', 'appearance-options'],
    ['인터넷 사용 기록 삭제', clear.id, 'link', 'privacy', 'browsing-history'],
    ['방문 기록 보기', 'view-browsing-history', 'link', 'privacy', 'browsing-history'],
    ['사이트 설정', 'site-settings', 'link', 'privacy', 'privacy-options'],
    ['확장 실행 단축키', 'extension-shortcuts', 'link', 'appearance', 'keyboard-shortcuts'],
  ]) {
    const row = C.ROW_BY_ID[id];
    assert.equal(row.controlType, type);
    assert.equal(row.delegatedHref, undefined);
    const [entry] = C.search(query);
    assert.deepEqual([entry.pageId, entry.sectionId, entry.rowId], [page, section, id]);
  }
  assert.equal(C.ROW_BY_ID['advanced-security'], undefined);
  for (const query of ['advanced-security', 'advanced security', '고급 보안', '고급 보안 설정']) {
    assert.deepEqual(C.search(query), [], query);
  }
  const href = 'settings.html#site-permissions?origin=https%3A%2F%2Fexample.test%3A8443';
  const route = C.resolveRoute(href.slice(href.indexOf('#')));
  assert.equal(route.pageId, 'site-permissions');
  assert.equal(route.origin, 'https://example.test:8443');
  assert.equal(route.href, href);
});

test('preference rows keep their control and copy without delegated destinations', () => {
  for (const [id, type, description, slot, condition] of [
    ['preferred-languages', 'modal', null, 'preferredLanguages', null],
    ['spellcheck', 'switch', '입력할 때 맞춤법을 검사합니다.', null, null],
    ['third-party-cookies', 'select', '사이트의 삽입 콘텐츠, 광고, 추적에 사용됩니다.', null, 'thirdPartyCookies'],
  ]) {
    const row = C.ROW_BY_ID[id];
    assert.deepEqual([row.controlType, row.delegatedHref, row.description, row.descriptionSlot], [type, undefined, description, slot], id);
    assert.equal(row.featureCondition, condition);
  }
});

test('scores all five match types and caps the distance penalties', () => {
  assert.equal(C.matchScore('foo', 'foo'), 120);
  assert.equal(C.matchScore('foo', 'one foo'), 105);
  assert.equal(C.matchScore('foo', 'foobar'), 89.25);
  assert.equal(C.matchScore('foo', 'foo' + 'x'.repeat(25)), 85);
  assert.equal(C.matchScore('foo', 'one foobar'), 80);
  assert.equal(C.matchScore('foo', 'abfoo'), 64);
  assert.equal(C.matchScore('foo', 'x'.repeat(30) + 'foo'), 55);
  assert.equal(C.matchScore('foo', 'bar'), 0);
});

test('weighted search ranks exact titles and aliases, requires every term, breaks ties in order and limits output', () => {
  assert.equal(C.search('기본 검색 엔진')[0].rowId, 'default-search-engine');
  assert.equal(C.search('privacy').length, 0);
  assert.equal(C.search('MŔU')[0].rowId, 'tab-switch-order');
  assert.equal(C.search('claude 공급자').length, 0, 'the parent field is the page, not an unrelated section');
  assert.equal(C.search('claude 모델')[0].rowId, 'subscription-providers');
  assert.deepEqual(C.search('history').filter((entry) => entry.rowId).map((entry) => entry.rowId), ['clear-browsing-data', 'view-browsing-history']);
  assert.equal(C.search('cli 존재하지않는단어').length, 0);
  assert.equal(C.search('모양').length, C.MAX_RESULTS);
  assert.equal(C.search('OCR', () => false).length, 0);
  assert.equal(C.search('OCR', (key) => key === 'windowsOcrAvailable')[0].rowId, 'context-ocr');
});

test('Korean NFC, NFD and compatibility Jamo yield identical ranked results', () => {
  const query = '방문 기록';
  assert.deepEqual(C.search(query.normalize('NFD')), C.search(query));
  assert.deepEqual(C.search('ㅂㅏㅇㅁㅜㄴ ㄱㅣㄹㅗㄱ'), C.search(query));
  assert.equal(C.normalizeSearch('ㄱㅏㄲㅏㅇㅣ'), '가까이');
  assert.equal(C.normalizeSearch('ㄱㅏㅂㅅ'), C.normalizeSearch('갑ㅅ'));
  assert.equal(C.normalizeSearch(' ÁBC  '), 'abc');
});

test('Drop and legacy management entries never produce search destinations', () => {
  for (const word of ['Account', 'Plan & Usage', 'Payment Use', 'Communications', 'Lasso', 'Experimental', 'Send feedback',
    'Docs', 'Community', 'Notification Use', 'Statistics', 'PiP', 'Tidy Tabs', '창 투명도', 'Aside', 'downloads', 'migration', 'devices-extensions',
    'agent-controls', 'memory-tools', '고급 에이전트 설정', '고급 메모리 관리']) {
    assert.deepEqual(C.search(word), [], word);
  }
  for (const entry of C.search('금고')) assert.equal(entry.pageId, 'passwords');
});

test('createAvailability tracks opaque commit tokens and ignores stale writes across instances', () => {
  const store = new Map();
  let writes = 0;
  const storage = {
    getItem: (key) => (store.has(key) ? store.get(key) : null),
    setItem: (key, value) => { writes += 1; store.set(key, String(value)); },
  };
  const availability = C.createAvailability({}, storage);
  const initialToken = availability.version('miniPopupEnabled');
  assert.equal(initialToken, '0::');
  assert.deepEqual(availability.version(), {
    canSetDefaultBrowser: 0,
    separateEpisodicConsent: 0,
    miniPopupEnabled: '0::',
    thirdPartyCookies: 0,
    vaultNeedsEnrollment: 0,
    vaultLocked: 0,
    vaultUnlocked: 0,
    windowsOcrAvailable: 0,
  });
  assert.equal(availability.isAvailable('miniPopupEnabled'), false);

  assert.equal(availability.set('miniPopupEnabled', true), true);
  const afterTrueToken = availability.version('miniPopupEnabled');
  assert.equal(afterTrueToken, '1:1:1');
  assert.equal(availability.isAvailable('miniPopupEnabled'), true);
  assert.equal(store.get('naru.settings.miniPopupEnabled'), '1');
  assert.equal(store.get('naru.settings.miniPopupEnabled.seq'), '1');
  assert.equal(writes, 2);

  assert.equal(availability.set('miniPopupEnabled', false, { ifUnchangedSince: initialToken }), false);
  assert.equal(availability.version('miniPopupEnabled'), afterTrueToken);
  assert.equal(availability.isAvailable('miniPopupEnabled'), true);
  assert.equal(store.get('naru.settings.miniPopupEnabled'), '1');
  assert.equal(writes, 2);

  const staleVersions = { miniPopupEnabled: initialToken, thirdPartyCookies: 0 };
  assert.equal(
    availability.applyControls(
      { mini_popup_enabled: false, third_party_cookies: { supported: false, reason: 'unregistered' } },
      { versions: staleVersions },
    ),
    true,
  );
  assert.equal(availability.isAvailable('miniPopupEnabled'), true);
  assert.equal(availability.version('miniPopupEnabled'), afterTrueToken);
  assert.equal(availability.isAvailable('thirdPartyCookies'), false);
  assert.equal(availability.version('thirdPartyCookies'), 1);
  assert.equal(store.get('naru.settings.miniPopupEnabled'), '1');
  assert.equal(writes, 2);

  store.set('naru.settings.miniPopupEnabled.seq', '2');
  store.set('naru.settings.miniPopupEnabled', '0');
  // Even a delayed/stale event payload reads live storage.
  assert.equal(availability.syncStorage({ key: 'naru.settings.miniPopupEnabled', newValue: '1' }), true);
  const afterSyncToken = availability.version('miniPopupEnabled');
  assert.equal(afterSyncToken, '2:2:0');
  assert.equal(availability.isAvailable('miniPopupEnabled'), false);
  assert.equal(availability.syncStorage({ key: 'naru.settings.miniPopupEnabled.seq', newValue: '2' }), false);

  assert.equal(
    availability.applyControls({ mini_popup_enabled: true }, { versions: { miniPopupEnabled: afterTrueToken } }),
    false,
  );
  assert.equal(availability.isAvailable('miniPopupEnabled'), false);
  assert.equal(availability.version('miniPopupEnabled'), afterSyncToken);
  assert.equal(store.get('naru.settings.miniPopupEnabled'), '0');
  assert.equal(writes, 2);

  // Two instances sharing one storage without storage events yet:
  // Instance A commits false; Instance B rejects stale writes and reconciles to false without touching storage.
  let bWrites = 0;
  const a = C.createAvailability({}, storage);
  const b = C.createAvailability({}, {
    getItem: storage.getItem,
    setItem: (key, value) => { bWrites += 1; storage.setItem(key, value); },
  });
  assert.equal(a.set('miniPopupEnabled', true), true);
  assert.equal(b.syncStorage({ key: 'naru.settings.miniPopupEnabled', newValue: '1' }), true);
  const bReadVersions = b.version();
  assert.equal(a.set('miniPopupEnabled', false), true);
  assert.equal(store.get('naru.settings.miniPopupEnabled'), '0');
  assert.equal(b.applyControls({ mini_popup_enabled: true }, { versions: bReadVersions }), true);
  assert.equal(b.isAvailable('miniPopupEnabled'), false);
  assert.equal(bWrites, 0);
  assert.equal(b.set('miniPopupEnabled', true, { ifUnchangedSince: bReadVersions.miniPopupEnabled }), false);
  assert.equal(b.isAvailable('miniPopupEnabled'), false);
  assert.equal(bWrites, 0);
  assert.equal(store.get('naru.settings.miniPopupEnabled'), '0');
});
