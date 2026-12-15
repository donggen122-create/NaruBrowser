'use strict';
// Page side of the move of the conversations into the new structure (docs/CEF_CUTOVER.md 3.4, 3.5, step T6).
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));

const flush = () => new Promise((resolve) => setImmediate(resolve));
const LOCK = '대화를 새 구조로 옮기는 중입니다. 잠시만 기다려 주세요.';

function mount(name, ai, reply) {
  const doc = D.makeDoc();
  const api = D.fakeApi(reply);
  const chrome = D.fakeChrome();
  const win = D.fakeWin();
  const page = P.PAGES[name]({ doc, win, chrome, api });
  api.commands.length = 0;
  if (ai) api.push(ai);
  return { doc, api, chrome, win, page, root: doc.app, sent: () => api.commands.filter((c) => c.type === 'ai_migration_retry') };
}

function mountRecovery(ai, reply) {
  const api = D.fakeApi(reply);
  const settings = D.mountSettings({ hash: '#migration', api });
  api.push(ai);
  return { ...settings, sent: () => api.commands.filter((c) => c.type === 'ai_migration_retry') };
}

const migration = (over = {}) => ({ status: 'done', done: 3, total: 3, migrated: 3, failed: [], queue_items: [], backup: null, ...over });
const FAILED = { id: 'c2', title: '둘째', reason: '세션 폴더가 이미 있습니다.' };

// An agent core whose second conversation could not be moved.
function unmovedAi(over = {}) {
  const ai = D.sampleAi({ agent_settings: { default_permission_mode: 'guard' }, migration: migration({ migrated: 1, failed: [FAILED] }), ...over });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.workspace.conversations[1].migrated = false;
  return ai;
}

// ---- 1. while it runs -----------------------------------------------------------------------------

test('running: a quiet progress line with the count replaces the error line; nothing else says the lock', () => {
  const ai = D.sampleAi({ migration: migration({ status: 'running', done: 1, total: 3, migrated: 0 }) });
  ai.workspace.ready = false;
  ai.workspace.error = LOCK;
  const { root } = mount('conversation', ai);
  const progress = D.one(root, 'migration-progress');
  assert.equal(progress.hidden, false);
  assert.equal(progress.textContent, '대화를 새 구조로 옮기는 중입니다 (1/3)');
  assert.equal(progress.className, 'notice', 'not the error look');
  assert.equal(D.one(root, 'error').hidden, true);
  assert.equal(D.one(root, 'send').disabled, true);
  assert.equal(D.one(root, 'prompt').disabled, true);
});

test('not running: no progress line, and a real workspace error still shows as an error', () => {
  const ai = D.sampleAi({ migration: migration() });
  ai.workspace.error = '작업 공간을 읽지 못했습니다.';
  const { root } = mount('conversation', ai);
  assert.equal(D.one(root, 'migration-progress').hidden, true);
  assert.equal(D.one(root, 'error').hidden, false);
  assert.match(D.one(root, 'error').textContent, /작업 공간을 읽지 못했습니다/);
});

// ---- 2. new tab -----------------------------------------------------------------------------------

test('new tab: one line after a run, with the failures when there are any; a link to the settings section', async () => {
  const { root, api, chrome } = mount('newtab', D.sampleAi({ migration: migration({ migrated: 2, total: 2 }) }));
  const notice = D.one(root, 'migration-notice');
  assert.equal(notice.hidden, false);
  assert.equal(D.one(root, 'migration-notice-text').textContent, '대화 2개를 새 구조로 옮겼습니다.');
  await D.one(root, 'migration-notice-more').click();
  assert.deepEqual(chrome.log.created, [{ url: 'chrome-extension://naru/settings.html#migration' }]);
  api.push(D.sampleAi({ migration: migration({ status: 'done_with_errors', migrated: 2, total: 3, failed: [FAILED] }) }), 2);
  assert.equal(D.one(root, 'migration-notice-text').textContent, '대화 2개를 옮겼고 1개는 옮기지 못했습니다.');
});

test('new tab: nothing when the core never moved anything, while it runs, or when status is none', () => {
  for (const state of [undefined, migration({ status: 'none', migrated: 0, total: 0 }), migration({ status: 'running', migrated: 0 })]) {
    const { root } = mount('newtab', D.sampleAi(state === undefined ? {} : { migration: state }));
    assert.equal(D.one(root, 'migration-notice').hidden, true);
  }
});

test('new tab: the notice closes and stays closed for the same result', async () => {
  const store = {}; // the page storage
  const doc = D.makeDoc(); const api = D.fakeApi(); const win = D.fakeWin();
  win.localStorage = { getItem: (k) => (k in store ? store[k] : null), setItem: (k, v) => { store[k] = v; } };
  P.PAGES.newtab({ doc, win, chrome: D.fakeChrome(), api });
  api.push(D.sampleAi({ migration: migration() }));
  await D.one(doc.app, 'migration-notice-close').click();
  assert.equal(D.one(doc.app, 'migration-notice').hidden, true);
  api.push(D.sampleAi({ migration: migration() }), 2);
  assert.equal(D.one(doc.app, 'migration-notice').hidden, true);
  api.push(D.sampleAi({ migration: migration({ migrated: 5 }) }), 3);
  assert.equal(D.one(doc.app, 'migration-notice').hidden, false);
});

// ---- 3. settings ----------------------------------------------------------------------------------

test('settings: Devices always links to migration recovery and the link only navigates', async () => {
  const migrationLinks = (root) => D.all(root, (e) => e.tagName === 'A' && e.getAttribute('href') === '#migration');
  const f = D.mountSettings({ hash: '#devices' });
  const entries = migrationLinks(f.root);
  assert.equal(entries.length, 1);
  assert.equal(entries[0].textContent, '대화 옮기기');
  assert.equal(entries[0].hidden, false);
  assert.equal(D.byRole(f.root, 'migration-section').length, 0);
  assert.equal(f.api.subscribers.size, 0);
  assert.deepEqual(f.api.commands, []);
  await entries[0].click();
  assert.equal(f.win.location.hash, '#migration');
  assert.equal(D.one(f.root, 'migration-section').hidden, false);
  assert.equal(f.api.subscribers.size, 1);
  assert.deepEqual(f.api.commands.map((command) => command.type), ['ai_status']);
  for (const route of ['general', 'extensions', 'devices-extensions']) {
    await f.win.setHash(route);
    assert.deepEqual(migrationLinks(f.root), [], route);
    assert.equal(D.byRole(f.root, 'migration-section').length, 0, route);
    assert.equal(f.api.subscribers.size, 0, route);
  }
  f.page.dispose();
});

test('settings: counts, the failure list with a retry per row, the run button, the backup and the queue texts', async () => {
  const ai = unmovedAi({ migration: migration({ status: 'done_with_errors', migrated: 1, failed: [FAILED], backup: 'D:\\profile\\ai\\migration\\workspace.pre-cutover.json', queue_items: [{ conversation_id: 'c1', title: '첫 대화', prompt: '나중에 보낼\n두 줄 글' }] }) });
  const { root, api, page, sent } = mountRecovery(ai);
  assert.deepEqual(sent(), []);
  const section = D.one(root, 'migration-section');
  assert.equal(section.hidden, false);
  assert.equal(D.one(root, 'migration-counts').textContent, '옮긴 대화 1개, 옮기지 못한 대화 1개');
  const failed = D.one(root, 'migration-failed');
  assert.match(D.text(failed), /둘째/);
  assert.match(D.text(failed), /세션 폴더가 이미 있습니다\./);
  const retry = D.byRole(root, 'migration-retry');
  assert.equal(retry.length, 1);
  await retry[0].click();
  assert.deepEqual(sent(), [{ type: 'ai_migration_retry', id: 'c2' }]);
  const run = D.one(root, 'migration-run');
  assert.equal(run.textContent, '남은 대화 모두 옮기기');
  assert.equal(run.disabled, false, 'one conversation is left');
  api.commands.length = 0;
  await run.click();
  assert.deepEqual(sent(), [{ type: 'ai_migration_retry' }]);
  assert.equal(D.one(root, 'migration-backup').textContent, '백업 파일: D:\\profile\\ai\\migration\\workspace.pre-cutover.json');
  const queue = D.one(root, 'migration-queue');
  assert.match(D.text(queue), /첫 대화/);
  assert.equal(D.one(queue, 'migration-queue-prompt').textContent, '나중에 보낼\n두 줄 글');
  page.dispose();
});

test('settings: no retries are sent when all conversations moved or migration is running', async () => {
  const ai = D.sampleAi({ agent_settings: { default_permission_mode: 'guard' }, migration: migration({ migrated: 3 }) });
  for (const c of ai.workspace.conversations) c.runtime = 'v1';
  const { root, api, page, sent } = mountRecovery(ai);
  assert.equal(D.one(root, 'migration-counts').textContent, '옮긴 대화 3개, 옮기지 못한 대화 0개');
  assert.equal(D.byRole(root, 'migration-retry').length, 0);
  assert.equal(D.one(root, 'migration-run').disabled, true);
  await D.one(root, 'migration-run').click();
  assert.deepEqual(sent(), []);
  assert.equal(D.one(root, 'migration-backup').hidden, true);
  const running = unmovedAi({ migration: migration({ status: 'running', done: 1, total: 2, migrated: 0, failed: [FAILED] }) });
  api.push(running, 2);
  assert.equal(D.one(root, 'migration-run').disabled, true);
  const retry = D.one(root, 'migration-retry');
  assert.equal(retry.disabled, true);
  assert.equal(D.one(root, 'migration-counts').textContent, '옮기는 중입니다 (1/2)');
  await retry.click();
  await D.one(root, 'migration-run').click();
  assert.deepEqual(sent(), []);
  page.dispose();
});

test('settings: a refusal of the core is shown as it came', async () => {
  const refusal = '이 대화는 새 구조로 옮기지 못해 읽기만 할 수 있습니다.';
  const { root, page } = mountRecovery(unmovedAi(), (cmd) => (cmd.type === 'ai_migration_retry' ? { ok: false, error: refusal, revision: null } : { ok: true, revision: 1 }));
  await D.one(root, 'migration-run').click();
  await flush();
  const message = D.one(root, 'migration-message');
  assert.equal(message.hidden, false);
  assert.equal(message.textContent, refusal);
  page.dispose();
});

// ---- 4. a conversation that could not be moved ------------------------------------------------------

test('conversation page: a badge on the row of the unmoved conversation only', () => {
  const { root } = mount('conversation', unmovedAi());
  const rows = D.one(root, 'conversation-list').children;
  const badge = (li) => D.byRole(li, 'row-unmoved')[0];
  const byId = (id) => rows.find((li) => li.attributes['data-id'] === id);
  assert.equal(badge(byId('c2')).hidden, false);
  assert.equal(badge(byId('c2')).textContent, '옮기지 못함');
  assert.equal(badge(byId('c1')), undefined);
});

test('conversation page: shown, the unmoved conversation has the notice with the reason, a retry, and a locked composer', async () => {
  const ai = unmovedAi();
  ai.workspace.active_id = 'c2';
  const { root, api, sent } = mount('conversation', ai);
  const notice = D.one(root, 'unmoved-notice');
  assert.equal(notice.hidden, false);
  assert.equal(D.text(notice).split('\n')[0], '이 대화는 새 구조로 옮기지 못했습니다. 세션 폴더가 이미 있습니다.');
  assert.equal(D.one(root, 'prompt').disabled, true);
  assert.equal(D.one(root, 'send').disabled, true);
  await D.one(root, 'unmoved-retry').click();
  assert.deepEqual(sent(), [{ type: 'ai_migration_retry', id: 'c2' }]);
  // the old transcript is read through ai.messages
  assert.match(D.text(D.one(root, 'messages')), /반가워요/);
  // a conversation that was moved: no notice, the composer works
  const moved = unmovedAi();
  moved.workspace.active_id = 'c1';
  api.push(moved, 2);
  assert.equal(D.one(root, 'unmoved-notice').hidden, true);
  assert.equal(D.one(root, 'prompt').disabled, false);
});

test('conversation page: the retry rests while a move runs; a conversation with no recorded reason still gets the notice', () => {
  const ai = unmovedAi({ migration: migration({ status: 'running', done: 0, total: 1, migrated: 0, failed: [] }) });
  ai.workspace.ready = true;
  ai.workspace.active_id = 'c2';
  const { root } = mount('conversation', ai);
  assert.equal(D.one(root, 'unmoved-retry').disabled, true);
  assert.equal(D.text(D.one(root, 'unmoved-notice')).split('\n')[0], '이 대화는 새 구조로 옮기지 못했습니다.');
});

test('normalizeMigration: tolerant of a missing or odd state', () => {
  const V = require(path.join(ext, 'ai-view.js'));
  assert.equal(V.normalizeMigration(undefined), null);
  assert.equal(V.normalizeMigration([]), null);
  const n = V.normalizeMigration({ status: 'weird', done: -1, failed: [{ id: 'x' }, null, { title: 'no id' }], queue_items: [{ prompt: 'p' }], backup: '' });
  assert.deepEqual(n, { status: 'none', done: 0, total: 0, migrated: 0, failed: [{ id: 'x', title: '', reason: '' }], queue_items: [{ conversation_id: '', title: '', prompt: 'p' }], backup: null });
});
