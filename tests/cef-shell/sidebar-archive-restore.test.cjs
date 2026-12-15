'use strict';
// The 보관함 of the sidebar (cef-host/extension/shell-frame.js): a put-away conversation is read, not opened;
// the visible "보관 해제" button is the one way out and sends ai_archive_conversation(id, false) once.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const Work = require(path.join(ext, 'settings-work.js'));
const { WORKSPACE_CONVERSATIONS_CHANGED } = require(path.join(ext, 'ai', 'conversations.js'));

const flush = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
const user = { isTrusted: true };

async function mount(reply, ai = D.sampleAi()) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, revision: 1, rows: [], more: false } : (reply ? reply(cmd) : { ok: true, revision: 1 })));
  P.PAGES.conversation({ doc, win, chrome: D.fakeChrome(), api });
  api.push(ai);
  await flush();
  const m = { doc, api, one: (role) => D.one(doc.app, role), all: (role) => D.byRole(doc.app, role) };
  m.sent = () => api.commands.filter((c) => c.type === 'ai_archive_conversation' || c.type === 'ai_select_conversation');
  // 보관함 view.
  await m.all('list-filter')[0].click();
  await m.all('list-view-option')[1].click();
  await flush();
  return m;
}

test('a row of the 보관함 shows a readable title and a visible 보관 해제 button; the title sends nothing', async () => {
  const m = await mount();
  const row = m.one('archived-row');
  assert.equal(m.one('archived-title').textContent, '보관된 것');
  assert.equal(m.all('select').length, 0, 'no row button that would send ai_select_conversation');
  const button = m.one('restore-archived-chat');
  assert.equal(button.textContent, '보관 해제');
  assert.equal(button.hidden, false);
  assert.equal(button.attributes['aria-label'], '보관 해제: 보관된 것');
  assert.ok(row.contains(button));
  await m.one('archived-title').click();
  assert.deepEqual(m.sent(), []);
});

test('pressing the restore button sends ai_archive_conversation(id, false), once; the list, project and open conversation stay', async () => {
  const m = await mount();
  assert.deepEqual(m.sent(), []);
  await m.one('restore-archived-chat').click();
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_archive_conversation', id: 'c3', archived: false }]);
  assert.equal(m.one('list-title').textContent, '보관함', 'still the 보관함 view');
  assert.match(m.one('restore-message').textContent, /보관을 해제했습니다: 보관된 것/);
  assert.equal(m.one('restore-message').attributes.role, 'status');
  assert.equal(m.api.commands.filter((c) => c.type === 'ai_select_conversation').length, 0, 'the open conversation is not switched');
});

test('a repeated press while the command is under way sends no second command', async () => {
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const m = await mount((cmd) => (cmd.type === 'ai_archive_conversation' ? gate.then(() => ({ ok: true, revision: 1 })) : { ok: true, revision: 1 }));
  const first = m.one('restore-archived-chat').fire('click', user);
  await flush();
  assert.equal(m.one('restore-archived-chat').disabled, true);
  await m.one('restore-archived-chat').fire('click', user);
  release();
  await first;
  await flush();
  assert.equal(m.sent().length, 1);
  assert.equal(m.one('restore-archived-chat').disabled, false);
});

test('a failed command is reported as an alert; a stale row (no longer archived) sends nothing', async () => {
  const m = await mount((cmd) => (cmd.type === 'ai_archive_conversation' ? { ok: false, error: '프로젝트가 보관되어 있습니다.', revision: 1 } : { ok: true, revision: 1 }));
  await m.one('restore-archived-chat').fire('click', user);
  await flush();
  assert.equal(m.one('restore-message').attributes.role, 'alert');
  assert.match(m.one('restore-message').textContent, /보관을 해제하지 못했습니다: 프로젝트가 보관되어 있습니다\./);
  assert.match(m.one('restore-message').className, /is-error/);

  // The row on the screen is stale: the state now has the conversation restored elsewhere.
  const stale = m.one('restore-archived-chat');
  const ai = D.sampleAi();
  ai.workspace.conversations[2].archived = false;
  const before = m.sent().length;
  m.api.push(ai);
  await stale.fire('click', user);
  await flush();
  assert.equal(m.sent().length, before);
  assert.match(m.one('restore-message').textContent, /이미 보관 해제되었거나/);
});

test('restoring the only row on page two returns to page one and updates the sidebar under the same search', async () => {
  const ai = D.sampleAi();
  const [first, , last] = ai.workspace.conversations;
  first.title = '회의 기록';
  last.title = '보관된 회의';
  last.project_id = 'p1';
  const archive = Array.from({ length: 20 }, (_, i) => ({ id: `a${i}`, title: `보관 ${i}`, project_id: null, routine_home: null }));
  ai.workspace.query = '회의';
  ai.workspace.conversations = [first, last];
  ai.workspace.archived_conversations = [...archive, { id: last.id, title: last.title, project_id: last.project_id, routine_home: null }];
  const sidebar = await mount(undefined, ai);
  assert.equal(sidebar.one('search').value, '회의');
  assert.equal(sidebar.one('archived-title').textContent, last.title);
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const events = [];
  win.dispatchEvent = (event) => events.push(event);
  const api = D.fakeApi(() => ({ ok: true, revision: 2 }));
  const view = Work.mount(doc.app, { doc, win, api, chrome: D.fakeChrome() }, 'archived-chats');
  api.push(ai);
  const one = (role) => D.one(doc.app, role);
  const archiveIds = () => one('archived-chat-list').children.map((row) => row.getAttribute('data-id'));
  await one('archive-next').click();
  assert.deepEqual(archiveIds(), ['c3']);
  await one('archive-restore').click();
  assert.deepEqual(api.commands.filter((cmd) => cmd.type === 'ai_archive_conversation'), [
    { type: 'ai_archive_conversation', id: 'c3', archived: false },
  ]);
  assert.deepEqual(events.map((event) => [event.type, event.detail]), [[WORKSPACE_CONVERSATIONS_CHANGED,
    { id: 'c3', projectId: 'p1', action: 'restore', revision: 2 }]]);

  const committed = { ...ai, workspace: { ...ai.workspace,
    conversations: [first, { ...last, archived: false }], archived_conversations: archive } };
  api.push(committed, 2);
  sidebar.api.push(committed, 2);
  assert.deepEqual(archiveIds(), archive.map((item) => item.id));
  assert.equal(one('archive-previous').disabled, true);
  assert.equal(one('archive-next').disabled, true);
  assert.equal(sidebar.all('archived-row').length, 0);
  await sidebar.one('list-filter').click();
  await sidebar.all('list-view-option')[0].click();
  assert.equal(sidebar.one('search').value, '회의');
  assert.deepEqual(sidebar.one('conversation-list').children.map((row) => row.getAttribute('data-id')), ['c1', 'c3']);
  assert.equal([...api.commands, ...sidebar.api.commands].filter((cmd) => cmd.type === 'ai_search_conversations').length, 0);
  view.dispose();
});
