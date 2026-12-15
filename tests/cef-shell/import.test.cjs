'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const I = require(path.join(ext, 'import.js'));
const P = require(path.join(ext, 'pages.js'));

const flush = () => new Promise((resolve) => setImmediate(resolve));

const JOB = {
  tabs: [
    { url: 'https://a.example/', title: 'A', pinned: true, group_id: null },
    { url: 'https://b.example/', title: 'B', pinned: false, group_id: 1 },
    { url: 'https://c.example/', title: 'C', pinned: false, group_id: 1 },
    { url: 'https://d.example/', title: 'D', pinned: false, group_id: null },
  ],
  active_index: 2,
  groups: [{ id: 1, title: '연구', color: 'blue', collapsed: true }],
  bookmarks: [{ title: '하나', url: 'https://one.example/' }, { title: '둘', url: 'https://two.example/' }],
  history: [{ url: 'https://old.example/', title: 'old', last_visited: 1, visit_count: 1 }, { url: 'https://new.example/', title: 'new', last_visited: 2, visit_count: 3 }],
};

function fakeEnv({ replies, failOn = () => false, windows = 'ok' } = {}) {
  const log = [];
  let tabId = 100;
  const queue = replies || [{ status: 'staged', job: JOB, token: 'tok' }];
  const env = {
    log,
    calls: [],
    chrome: {
      bookmarks: {
        getTree: async () => { log.push('bm.getTree'); return [{ id: '0', children: [{ id: '1', title: '북마크바' }, { id: '2', title: '기타' }] }]; },
        create: async (props) => { log.push(['bm.create', props]); if (failOn('bm', props)) throw new Error('bm fail'); return { id: `bm${log.length}` }; },
      },
      windows: {
        getLastFocused: async (opts) => { log.push(['win.last', opts]); if (windows === 'none') throw new Error('no window'); return { id: 9 }; },
        create: async () => { log.push('win.create'); return { id: 77 }; },
      },
      tabs: {
        create: async (props) => { log.push(['tab.create', props]); if (failOn('tab', props)) throw new Error('tab fail'); tabId += 1; return { id: tabId }; },
        group: async (props) => { log.push(['tab.group', props]); return 500; },
        update: async (id, props) => { log.push(['tab.update', id, props]); },
      },
      tabGroups: { update: async (id, props) => { log.push(['group.update', id, props]); } },
      history: { addUrl: async (props) => { log.push(['history.add', props]); if (failOn('history', props)) throw new Error('h fail'); } },
    },
    sleep: async () => {},
  };
  env.api = async (method, p, body) => {
    env.calls.push([method, p, body]);
    if (method === 'GET') return { status: 200, json: queue.shift() || { status: 'claimed' } };
    return { status: 200, json: { ok: true } };
  };
  return env;
}

test('staged job: bookmarks, tabs, groups, pin, active, history in order; result shape', async () => {
  const env = fakeEnv();
  assert.equal(await I.createImporter(env).run(), 'done');
  const names = env.log.map((x) => (Array.isArray(x) ? x[0] : x));
  // bookmarks folder under the bar found from the tree (id "1"), then bookmarks inside it
  const folder = env.log.find((x) => x[0] === 'bm.create');
  assert.deepEqual(folder[1], { parentId: '1', title: '나루 0.8에서 가져옴' });
  const items = env.log.filter((x) => x[0] === 'bm.create').slice(1).map((x) => x[1]);
  assert.deepEqual(items.map((b) => b.url), ['https://one.example/', 'https://two.example/']);
  assert.ok(items.every((b) => b.parentId.startsWith('bm')));
  // tabs created inactive, in order, in the last focused normal window; pinned flag on the first
  const tabs = env.log.filter((x) => x[0] === 'tab.create').map((x) => x[1]);
  assert.deepEqual(tabs.map((t) => t.url), JOB.tabs.map((t) => t.url));
  assert.ok(tabs.every((t) => t.active === false && t.windowId === 9));
  assert.deepEqual(tabs.map((t) => t.pinned), [true, false, false, false]);
  assert.deepEqual(env.log.find((x) => x[0] === 'win.last')[1], { windowTypes: ['normal'] });
  // group: tabs 2 and 3 (ids 102, 103), title/color/collapsed applied
  assert.deepEqual(env.log.find((x) => x[0] === 'tab.group')[1], { tabIds: [102, 103], createProperties: { windowId: 9 } });
  assert.deepEqual(env.log.find((x) => x[0] === 'group.update').slice(1), [500, { title: '연구', color: 'blue', collapsed: true }]);
  // active tab = index 2 (id 103)
  assert.deepEqual(env.log.find((x) => x[0] === 'tab.update').slice(1), [103, { active: true }]);
  // order of phases
  const first = (n) => names.indexOf(n);
  assert.ok(first('bm.create') < first('tab.create'));
  assert.ok(first('tab.create') < first('tab.group'));
  assert.ok(first('tab.group') < first('tab.update'));
  assert.ok(first('tab.update') < first('history.add'));
  assert.deepEqual(env.log.filter((x) => x[0] === 'history.add').map((x) => x[1].url), ['https://old.example/', 'https://new.example/']);
  // result
  const post = env.calls.find((c) => c[0] === 'POST');
  assert.equal(post[1], '/v1/import/result');
  assert.deepEqual(post[2], { token: 'tok', created: { tabs: 4, groups: 1, bookmarks: 2, history: 2 }, errors: [] });
  assert.deepEqual(env.calls[0], ['GET', '/v1/import', undefined], 'service worker never uses peek');
});

test('errors are collected (max 20), counts only successes, and the import continues', async () => {
  const job = { ...JOB, bookmarks: Array.from({ length: 30 }, (_, i) => ({ title: `b${i}`, url: `https://x/${i}` })), history: [{ url: 'https://h/1' }] };
  const env = fakeEnv({
    replies: [{ status: 'staged', job, token: 't2' }],
    failOn: (kind, props) => kind === 'bm' && props.url !== undefined || (kind === 'tab' && props.url === 'https://d.example/') || kind === 'history',
  });
  await I.createImporter(env).run();
  const post = env.calls.find((c) => c[0] === 'POST')[2];
  assert.equal(post.errors.length, 20);
  assert.deepEqual(post.created, { tabs: 3, groups: 1, bookmarks: 0, history: 0 });
  assert.equal(post.token, 't2');
  assert.ok(env.log.some((x) => x[0] === 'history.add'), 'history still attempted');
});

test('no window: retries then creates one', async () => {
  const env = fakeEnv({ windows: 'none' });
  await I.createImporter(env).run();
  assert.ok(env.log.includes('win.create'));
  assert.ok(env.log.filter((x) => x[0] === 'tab.create').every((x) => x[1].windowId === 77));
});

test('anything but staged does nothing; a run only happens once', async () => {
  for (const status of ['none', 'claimed', 'done', 'done_with_errors', 'failed']) {
    const env = fakeEnv({ replies: [{ status, summary: {} }] });
    assert.equal(await I.createImporter(env).run(), 'skipped');
    assert.deepEqual(env.log, []);
    assert.equal(env.calls.length, 1);
  }
  const env = fakeEnv();
  const importer = I.createImporter(env);
  const [a, b] = await Promise.all([importer.run(), importer.run()]);
  assert.deepEqual([a, b].sort(), ['done', 'skipped']);
  assert.equal(await importer.run(), 'skipped');
  assert.equal(env.calls.filter((c) => c[0] === 'GET').length, 1);
  assert.equal(env.calls.filter((c) => c[0] === 'POST').length, 1);
});

test('parseJob maps colors and clamps a bad active_index', () => {
  const parsed = I.parseJob({ tabs: [{ url: 'u' }], groups: [{ id: 2, title: 't', color: 'ORANGE' }, { id: 3, color: 'mauve' }], active_index: 5 });
  assert.deepEqual(parsed.groups.map((g) => g.color), ['orange', 'grey']);
  assert.equal(parsed.activeIndex, -1);
  assert.deepEqual(I.parseJob(null).tabs, []);
});

test('background.js loads the importer and runs it after /v1/ready', () => {
  const bg = fs.readFileSync(path.join(ext, 'background.js'), 'utf8');
  const importerScript = bg.match(/^\s*importScripts\([^)]*["']import\.js["'][^)]*\);/m);
  const ready = bg.match(/const readyDone = naruApi\("POST", "\/v1\/ready", \{\}\)/);
  const run = bg.match(/readyDone\s*\.then\(\(\) => NaruImport\.createImporter\(\{ chrome, api: naruApi \}\)\.run\(\)\)/);
  assert.ok(importerScript && ready && run && importerScript.index < ready.index && ready.index < run.index,
    'the importer script loads before startup, and the importer runs from the readiness promise');
});

test('the extension manifest grants only the expected permissions and local API host access', () => {
  const manifest = JSON.parse(fs.readFileSync(path.join(ext, 'manifest.json'), 'utf8'));
  assert.deepEqual([...manifest.permissions].sort(), [
    'alarms', 'bookmarks', 'declarativeNetRequest', 'history', 'notifications', 'search',
    'sessions', 'sidePanel', 'storage', 'tabGroups', 'tabs', 'webNavigation',
  ]);
  assert.deepEqual([...manifest.optional_permissions].sort(), ['downloads', 'management']);
  assert.deepEqual(manifest.host_permissions, ['https://naru-api.localhost/*']);
  assert.deepEqual(manifest.optional_host_permissions ?? [], []);
  assert.ok(manifest.key);
  assert.equal(manifest.chrome_url_overrides, undefined);
});

// ---- pages ---------------------------------------------------------------------------

const memoryStorage = () => ({ data: {}, getItem(k) { return k in this.data ? this.data[k] : null; }, setItem(k, v) { this.data[k] = String(v); }, removeItem(k) { delete this.data[k]; } });

function mountPage(name, status, storage = memoryStorage()) {
  const doc = D.makeDoc();
  const base = D.fakeApi();
  const urls = [];
  // `status` may be a list of replies; the last one repeats.
  const replies = Array.isArray(status) ? [...status] : [status];
  const api = async (method, p) => { urls.push([method, p]); return { status: 200, json: replies.length > 1 ? replies.shift() : replies[0] }; };
  Object.assign(api, base);
  const chrome = D.fakeChrome();
  const win = D.fakeWin();
  win.localStorage = storage;
  if (name === 'settings') {
    const createElement = doc.createElement;
    doc.createElement = (tag) => Object.assign(createElement(tag), { getBoundingClientRect: () => ({ top: 0 }) });
    win.top = win;
    win.location = { pathname: '/settings.html', hash: '#import', origin: 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok' };
    win.history = { pushState(state, _unused, hash) { this.state = state; win.location.hash = hash; } };
    chrome.tabs.getCurrent = async () => ({ id: 7, windowId: 9, incognito: false, url: win.location.origin + '/settings.html#import' });
  }
  const page = P.PAGES[name]({ doc, win, chrome, api });
  return { doc, root: doc.app, api: base, urls, chrome, storage, page, win };
}

const DONE = { status: 'done', summary: { created: { tabs: 4, groups: 1, bookmarks: 2, history: 2, conversations: 5 }, skipped: { history: 3 }, unpacked_extensions: [{ name: '내 확장', path: 'C:\\ext' }], search_engine: 'duckduckgo' } };

test('settings import section peeks and shows counts and what was not moved', async () => {
  const { doc, root, urls, chrome, page, win } = mountPage('settings', DONE);
  await flush();
  assert.deepEqual(urls, [['GET', '/v1/import?peek=1']]);
  const section = D.byRole(root, 'import-body')[0];
  assert.match(D.text(section), /마쳤습니다/);
  assert.match(D.text(D.one(root, 'import-counts')), /탭 4개/);
  assert.match(D.text(D.one(root, 'import-counts')), /대화 5개/);
  assert.match(D.text(D.one(root, 'import-skipped')), /방문 기록 3개/);
  const unmoved = D.text(D.one(root, 'import-unmoved'));
  assert.match(unmoved, /내 확장 \(C:\\ext\)/);
  assert.match(unmoved, /duckduckgo/);
  await D.one(root, 'import-choose-search').fire('click', { isTrusted: true });
  assert.equal(win.location.hash, '#general/preferences');
  const [searchEngine] = D.all(root, (node) => node.getAttribute('data-settings-row') === 'default-search-engine');
  assert.equal(doc.activeElement, searchEngine);
  assert.deepEqual(chrome.log.created, []);
  assert.match(unmoved, /쿠키/);
  assert.match(unmoved, /방문 시각/);
  assert.equal(D.all(root, (el) => el.attributes.id === 'import').length, 0);
  page.dispose();
});

test('settings import section tolerates a missing summary and shows failures', async () => {
  const a = mountPage('settings', { status: 'none' });
  await flush();
  assert.match(D.text(D.one(a.root, 'import-status')), /기록이 없습니다/);
  assert.equal(D.byRole(a.root, 'import-counts').length, 0);
  const b = mountPage('settings', { status: 'failed', summary: { reason: '경로가 올바르지 않습니다' } });
  await flush();
  assert.match(D.text(D.one(b.root, 'import-reason')), /경로가 올바르지 않습니다/);
  const c = mountPage('settings', null);
  await flush();
  assert.match(D.text(D.one(c.root, 'import-status')), /확인하지 못했습니다/);
  for (const fixture of [a, b, c]) fixture.page.dispose();
});

test('leaving compatibility import aborts its peek and ignores any late reply', async () => {
  let pendingResolve, pendingSignal;
  const doc = D.makeDoc();
  const win = D.fakeWin();
  win.top = win;
  win.location = { pathname: '/settings.html', hash: '#import' };
  const createElement = doc.createElement;
  doc.createElement = (tag) => { const element = createElement(tag); element.clientWidth = 550; return element; };
  const api = Object.assign(async (_method, _route, _body, signal) => {
    pendingSignal = signal;
    return new Promise((resolve) => { pendingResolve = resolve; });
  }, D.fakeApi());
  const page = P.PAGES.settings({ doc, win, chrome: D.fakeChrome(), api });
  const oldBody = D.one(doc.app, 'import-body');
  assert.equal(pendingSignal.aborted, false);
  await win.setHash('general');
  assert.equal(pendingSignal.aborted, true);
  pendingResolve({ status: 200, json: DONE });
  await flush();
  assert.equal(oldBody.children.length, 0);
  assert.equal(D.byRole(doc.app, 'import-body').length, 0);
  page.dispose();
});

test('new tab notice shows after a finished import, links to settings and stays closed after dismissal', async () => {
  const m = mountPage('newtab', DONE);
  await m.page.notice.ready;
  const notice = D.one(m.root, 'import-notice');
  assert.equal(notice.hidden, false);
  assert.equal(D.one(m.root, 'import-notice-text').textContent, '0.8에서 탭 4개, 북마크 2개, 방문 기록 2개, 대화 5개를 가져왔습니다.');
  assert.deepEqual(m.urls, [['GET', '/v1/import?peek=1']]);
  await D.one(m.root, 'import-notice-more').click();
  assert.equal(m.chrome.log.created[0].url, 'chrome-extension://naru/settings.html#import');
  await D.one(m.root, 'import-notice-close').click();
  assert.equal(notice.hidden, true);
  assert.equal(m.storage.data[P.IMPORT_DISMISS_KEY], '1');
  const again = mountPage('newtab', DONE, m.storage);
  await again.page.notice.ready;
  assert.equal(D.one(again.root, 'import-notice').hidden, true);
  assert.deepEqual(again.urls, [], 'dismissed: no request at all');
});

test('new tab notice stays hidden unless the import is done', async () => {
  for (const status of ['none', 'failed']) {
    const m = mountPage('newtab', { status });
    await m.page.notice.ready;
    assert.equal(D.one(m.root, 'import-notice').hidden, true, status);
  }
  // Still running: hidden, and the page looks again a limited number of times.
  const running = mountPage('newtab', { status: 'claimed' });
  for (let i = 0; i < 40; i += 1) { await new Promise(setImmediate); running.win.runTimers(); }
  await running.page.notice.ready;
  assert.equal(D.one(running.root, 'import-notice').hidden, true);
  assert.equal(running.urls.length, 31, 'first look plus 30 re-checks');
  // The import finishes while the first new tab is open: the notice appears.
  const later = mountPage('newtab', [{ status: 'staged' }, { status: 'claimed' }, { status: 'done', summary: { created: { tabs: 3 } } }]);
  for (let i = 0; i < 5; i += 1) { await new Promise(setImmediate); later.win.runTimers(); }
  await later.page.notice.ready;
  assert.equal(D.one(later.root, 'import-notice').hidden, false);
  assert.match(D.one(later.root, 'import-notice-text').textContent, /탭 3개/);
  const partial = mountPage('newtab', { status: 'done_with_errors', summary: {} });
  await partial.page.notice.ready;
  assert.equal(D.one(partial.root, 'import-notice').hidden, false);
  assert.match(D.one(partial.root, 'import-notice-text').textContent, /탭 0개/);
});

test('import summary reads the host state.json shape (src/import_v08.rs)', () => {
  const P = require(require('node:path').join(__dirname, '..', '..', 'cef-host', 'extension', 'pages.js'));
  const info = P.readImportSummary({
    version: 1, status: 'done', reason: null,
    staged: { tabs: 7, groups: 2, bookmarks: 11, history: 40 },
    skipped: { tabs: 1, bookmarks: 1, history: 0 },
    ai: { workspace: 'copied', conversations: 2, projects: 1 },
    not_migrated: { extensions: [{ id: 'x', name: '데모 확장', path: 'D:\\ext' }], search_engine: { id: 'naver', name: '네이버' } },
    created: { tabs: 7, groups: 2, bookmarks: 11, history: 40 }, errors: [],
  });
  assert.deepEqual(info.counts, { tabs: 7, groups: 2, bookmarks: 11, history: 40, conversations: 2, projects: 1 });
  assert.deepEqual(info.skipped, [['tabs', 1], ['bookmarks', 1]]);
  assert.deepEqual(info.extensions, [{ name: '데모 확장', path: 'D:\\ext' }]);
  assert.equal(info.searchEngine, '네이버');
  assert.equal(P.importNoticeText(info.counts), '0.8에서 탭 7개, 북마크 11개, 방문 기록 40개, 대화 2개를 가져왔습니다.');
});
