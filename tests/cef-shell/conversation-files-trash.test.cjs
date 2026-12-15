'use strict';
// "휴지통으로" / "휴지통" of the "대화 파일" panel (cef-host/extension/shell-frame.js): a file of artifacts/ of the open
// conversation can go into its private trash, be restored, or be permanently deleted with confirmation.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));

const flush = async () => { for (let i = 0; i < 6; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

function v1Ai(active = 'c1') {
  const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } });
  for (const c of ai.workspace.conversations) c.runtime = 'v1';
  ai.workspace.active_id = active;
  ai.session = { id: active, status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: 10, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null };
  return ai;
}

const NAME = '보고서 #1 초안.txt';
const FILE = `artifacts/${NAME}`;
const ID = 'a'.repeat(32);
const listing = (entries) => ({ ok: true, revision: 1, listing: { path: 'artifacts', entries, more: false } });

// state.files: what artifacts lists. state.items: what the trash lists.
function mount(state) {
  const doc = D.makeDoc();
  const hooks = {};
  const api = D.fakeApi((cmd) => {
    if (cmd.type === 'ai_session_rows') return { ok: true, revision: 1, rows: [], more: false };
    if (cmd.type === 'ai_session_artifacts') return listing(state.files);
    if (cmd.type === 'ai_session_artifact_trash_list') return hooks.list ? hooks.list(cmd) : { ok: true, revision: 1, trash: { items: state.items, more: false } };
    if (cmd.type === 'ai_session_artifact_trash') return hooks.trash(cmd);
    if (cmd.type === 'ai_session_artifact_restore') return hooks.restore(cmd);
    if (cmd.type === 'ai_session_artifact_purge') return hooks.purge(cmd);
    return { ok: true, revision: 1 };
  });
  P.PAGES.conversation({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api });
  api.push(v1Ai());
  const m = { doc, api, hooks, one: (role) => D.one(doc.app, role), all: (role) => D.byRole(doc.app, role) };
  m.sent = (type) => api.commands.filter((c) => c.type === type);
  m.open = async () => { await m.one('conversation-menu-button').click(); await m.one('conversation-files-open').click(); await flush(); };
  m.openTrash = async () => { await m.open(); await m.one('conversation-files-trash-open').click(); await flush(); };
  return m;
}

test('휴지통으로: 확인 전에는 보내지 않고, 확인하면 한 번만 보내며 폴더를 다시 읽는다', async () => {
  const state = { files: [{ name: NAME, kind: 'file', size: 5 }, { name: 'keep.txt', kind: 'file', size: 1 }], items: [] };
  const m = mount(state);
  m.hooks.trash = (cmd) => {
    state.files = state.files.filter((f) => `artifacts/${f.name}` !== cmd.path);
    return { ok: true, revision: 1, trashed: { id: ID, path: cmd.path, name: NAME, size: 5 } };
  };
  await flush();
  await m.open();
  const button = m.all('conversation-file-trash')[0];
  assert.equal(button.tagName, 'BUTTON');
  assert.equal(button.attributes['aria-label'], `${NAME} 휴지통으로 옮기기`);
  // The question names the file and its folder; the safe choice has the focus; nothing is sent yet.
  await button.click();
  assert.match(m.one('conversation-file-trash-question').textContent, new RegExp(`'${FILE}' 파일을 이 대화의 휴지통으로`));
  assert.match(m.one('conversation-file-trash-question').textContent, /복원할 수 있습니다/);
  assert.equal(m.doc.activeElement, m.one('conversation-file-trash-cancel'));
  assert.equal(m.sent('ai_session_artifact_trash').length, 0);
  // 취소 sends nothing and gives the focus back to the button of the row.
  await m.one('conversation-file-trash-cancel').click();
  assert.equal(m.all('conversation-file-trash-form').length, 0);
  assert.equal(m.doc.activeElement, m.all('conversation-file-trash')[0]);
  assert.equal(m.sent('ai_session_artifact_trash').length, 0);
  // Escape also cancels.
  await m.all('conversation-file-trash')[0].click();
  await m.one('conversation-file-trash-form').fire('keydown', { key: 'Escape' });
  assert.equal(m.all('conversation-file-trash-form').length, 0);
  assert.equal(m.one('conversation-files').hidden, false);
  // Confirmed (twice, quickly): one command, then the folder is read again and the result is told inline.
  await m.all('conversation-file-trash')[0].click();
  const asked = m.sent('ai_session_artifacts').length;
  const first = m.one('conversation-file-trash-confirm').click();
  await m.one('conversation-file-trash-confirm').click();
  await first;
  await flush();
  assert.deepEqual(m.sent('ai_session_artifact_trash'), [{ type: 'ai_session_artifact_trash', conversation_id: 'c1', path: FILE }]);
  assert.equal(m.sent('ai_session_artifacts').length, asked + 1);
  assert.deepEqual(m.all('conversation-file-download').map((a) => a.attributes.download), ['keep.txt']);
  assert.match(m.one('conversation-files-notice').textContent, new RegExp(`'${FILE}' 파일을 휴지통으로 옮겼습니다`));
  assert.equal(m.one('conversation-files-notice').hidden, false);
});

test('휴지통 영구 삭제는 시각으로 구분한 한 항목에만 확인 후 한 번 보낸다', async () => {
  const other = 'b'.repeat(32);
  const state = {
    files: [{ name: NAME, kind: 'file', size: 9 }],
    items: [
      { id: other, path: FILE, name: NAME, size: 5, trashed_at: 1780000000789 },
      { id: ID, path: FILE, name: NAME, size: 5, trashed_at: 1780000000123 },
    ],
  };
  const m = mount(state);
  await m.openTrash();
  const pick = () => {
    const row = m.all('conversation-trash-item').find((item) => item.attributes['data-id'] === ID);
    return D.one(row, 'conversation-trash-purge');
  };
  const rows = m.all('conversation-trash-item');
  const time = D.text(rows[1]).split('\n').find((line) => line.startsWith('휴지통으로 옮긴 시각'));
  assert.ok(time);
  assert.ok(!D.text(rows[0]).includes(time));
  assert.equal(pick().attributes['aria-label'], `${FILE} 영구 삭제`);
  await pick().click();
  assert.ok(D.text(m.one('conversation-trash-purge-form')).includes(time));
  const question = m.one('conversation-trash-purge-question').textContent;
  assert.ok(question.includes(FILE));
  assert.match(question, /복원할 수 없습니다/);
  assert.equal(m.doc.activeElement, m.one('conversation-trash-purge-cancel'));
  assert.equal(m.sent('ai_session_artifact_purge').length, 0);

  const canceled = m.one('conversation-trash-purge-confirm');
  await m.one('conversation-trash-purge-cancel').click();
  assert.equal(m.all('conversation-trash-purge-form').length, 0);
  assert.equal(m.doc.activeElement, pick());
  await canceled.click();
  await pick().click();
  await m.one('conversation-trash-purge-form').fire('keydown', { key: 'Escape' });
  assert.equal(m.sent('ai_session_artifact_purge').length, 0);
  assert.equal(m.doc.activeElement, pick());

  let finish;
  m.hooks.purge = () => new Promise((resolve) => { finish = resolve; });
  await pick().click();
  const before = m.sent('ai_session_artifacts').length;
  const button = m.one('conversation-trash-purge-confirm');
  const waiting = button.click();
  await flush();
  assert.equal(button.disabled, true);
  await button.click();
  await m.one('conversation-trash-restore').click();
  await m.one('conversation-trash-restore-as').click();
  assert.equal(m.sent('ai_session_artifact_restore').length, 0);
  assert.equal(m.all('conversation-trash-name-input').length, 0);
  assert.deepEqual(m.sent('ai_session_artifact_purge'), [
    { type: 'ai_session_artifact_purge', conversation_id: 'c1', id: ID },
  ]);
  finish({ ok: true, purged: { id: ID, path: FILE, name: NAME } });
  await waiting;
  assert.deepEqual(m.all('conversation-trash-item').map((row) => row.attributes['data-id']), [other]);
  assert.equal(m.one('conversation-file-download').attributes.download, NAME);
  assert.equal(m.sent('ai_session_artifacts').length, before);
  assert.ok(m.one('conversation-files-notice').textContent.includes(`'${FILE}' 파일을 영구 삭제했습니다`));
});

test('휴지통 영구 삭제 실패 시 파일과 이유를 보여 주고 폴더를 다시 열면 이전 확인을 버린다', async () => {
  const state = { files: [], items: [{ id: ID, path: FILE, name: NAME, size: 5 }] };
  const m = mount(state);
  await m.openTrash();
  m.hooks.purge = () => ({ ok: false, error: '파일을 영구 삭제하지 못했습니다. 다시 시도해 주세요.' });
  await m.one('conversation-trash-purge').click();
  const old = m.one('conversation-trash-purge-confirm');
  await old.click();
  assert.equal(m.one('conversation-trash-purge-error').hidden, false);
  assert.match(m.one('conversation-trash-purge-error').textContent, /다시 시도해 주세요/);
  assert.equal(old.disabled, false);
  assert.equal(m.doc.activeElement, m.one('conversation-trash-purge-cancel'));
  assert.equal(m.all('conversation-trash-item').length, 1);
  await m.one('conversation-files-refresh').click();
  await old.click();
  assert.equal(m.sent('ai_session_artifact_purge').length, 1);
  assert.equal(m.all('conversation-trash-purge-form').length, 0);
  assert.equal(m.all('conversation-trash-purge').length, 1);

  let finish;
  m.hooks.purge = () => new Promise((resolve) => { finish = resolve; });
  await m.one('conversation-trash-purge').click();
  const pending = m.one('conversation-trash-purge-confirm').click();
  await flush();
  m.api.push(v1Ai('c2'), 2);
  await m.openTrash();
  finish({ ok: true, purged: { id: ID, path: FILE, name: NAME } });
  await pending;
  assert.equal(m.all('conversation-trash-item').length, 1);
  assert.equal(m.one('conversation-files-notice').hidden, true);
  assert.equal(m.sent('ai_session_artifact_purge').length, 2);
});

test('휴지통의 이전 읽기와 복원 응답이 늦게 와도 현재 영구 삭제 확인은 유지된다', async () => {
  const other = 'b'.repeat(32);
  const current = { id: ID, path: FILE, name: NAME, size: 5, trashed_at: 1 };
  const old = { id: other, path: 'artifacts/old.txt', name: 'old.txt', size: 5, trashed_at: 2 };
  const m = mount({ files: [], items: [old] });
  await m.openTrash();
  let finishRestore;
  m.hooks.restore = () => new Promise((resolve) => { finishRestore = resolve; });
  const blocked = m.one('conversation-trash-purge');
  const restore = m.one('conversation-trash-restore').click();
  await flush();
  await blocked.click();
  assert.equal(m.all('conversation-trash-purge-form').length, 0);
  await m.one('conversation-files-close').click();
  await m.open();

  let finishRead;
  m.hooks.list = () => new Promise((resolve) => { finishRead = resolve; });
  const read = m.one('conversation-files-trash-open').click();
  await flush();
  await m.one('conversation-files-trash-open').click();
  m.hooks.list = () => ({ ok: true, trash: { items: [current, current], more: false } });
  await m.one('conversation-files-trash-open').click();
  await m.one('conversation-trash-purge').click();
  finishRead({ ok: true, trash: { items: [old], more: false } });
  finishRestore({ ok: true, restored: { path: old.path, name: old.name } });
  await Promise.all([read, restore]);
  assert.ok(D.text(m.one('conversation-trash-purge-form')).includes(FILE));
  m.hooks.purge = () => ({ ok: true, purged: { id: ID, path: FILE, name: NAME } });
  await m.one('conversation-trash-purge-confirm').click();
  assert.deepEqual(m.sent('ai_session_artifact_purge'), [
    { type: 'ai_session_artifact_purge', conversation_id: 'c1', id: ID },
  ]);
  assert.match(m.one('conversation-trash-status').textContent, /휴지통이 비어 있습니다/);
});

test('휴지통: 다른 이름으로 복원은 행에서 바로 열리고, 실패해도 입력과 이유를 남기며, 성공하면 새 경로로 한 번만 보낸다', async () => {
  const COLLISION = '원래 자리에 같은 이름의 파일이나 폴더가 이미 있어 복원하지 않았습니다.';
  const NEW = '보고서 #1 (복원본).txt';
  const state = { files: [{ name: NAME, kind: 'file', size: 9 }], items: [{ id: ID, path: FILE, name: NAME, size: 5, trashed_at: 1 }] };
  const m = mount(state);
  m.hooks.restore = () => ({ ok: false, revision: 1, error: COLLISION });
  await flush();
  await m.open();
  await m.one('conversation-files-trash-open').click();
  await flush();
  // Directly on the row, no failed attempt needed; the plain restore is still there.
  assert.equal(m.one('conversation-trash-restore-as').attributes['aria-label'], `${FILE} 다른 이름으로 복원`);
  assert.equal(m.all('conversation-trash-restore').length, 1);
  await m.one('conversation-trash-restore-as').click();
  const input = m.one('conversation-trash-name-input');
  assert.equal(input.value, NAME);
  assert.equal(m.doc.activeElement, input);
  assert.equal(m.sent('ai_session_artifact_restore').length, 0);
  // Escape cancels without sending and gives the focus back to the row button.
  await input.fire('keydown', { key: 'Escape' });
  assert.equal(m.all('conversation-trash-name-input').length, 0);
  assert.equal(m.doc.activeElement, m.one('conversation-trash-restore-as'));
  assert.equal(m.sent('ai_session_artifact_restore').length, 0);
  // A taken name: the typed text and the reason stay, nothing is replaced, the item stays.
  await m.one('conversation-trash-restore-as').click();
  m.one('conversation-trash-name-input').value = NEW;
  await m.one('conversation-trash-name-confirm').click();
  await flush();
  assert.deepEqual(m.sent('ai_session_artifact_restore'), [{ type: 'ai_session_artifact_restore', conversation_id: 'c1', id: ID, new_name: NEW }]);
  assert.equal(m.one('conversation-trash-name-input').value, NEW);
  assert.equal(m.doc.activeElement, m.one('conversation-trash-name-input'));
  assert.match(m.one('conversation-trash-name-error').textContent, new RegExp(COLLISION));
  assert.equal(m.one('conversation-trash-name-error').hidden, false);
  assert.equal(m.all('conversation-trash-item').length, 1);
  // The retry goes through: the new path is told and both lists are read again.
  m.hooks.restore = () => {
    state.items = [];
    return { ok: true, revision: 1, restored: { path: `artifacts/${NEW}`, name: NEW } };
  };
  await m.one('conversation-trash-name-input').fire('keydown', { key: 'Enter' });
  await flush();
  assert.equal(m.sent('ai_session_artifact_restore').length, 2);
  assert.equal(m.all('conversation-trash-item').length, 0);
  assert.match(m.one('conversation-files-notice').textContent, new RegExp(`'artifacts/${NEW.replace(/[()#]/g, '\\$&')}' 파일을 새 이름으로 복원했습니다`));
});

test('휴지통: 같은 이름이 있으면 한국어로 이유를 보이고 항목을 남기며, 복원하면 목록과 폴더를 다시 읽는다', async () => {
  const COLLISION = '원래 자리에 같은 이름의 파일이나 폴더가 이미 있어 복원하지 않았습니다.';
  const state = { files: [{ name: NAME, kind: 'file', size: 9 }], items: [{ id: ID, path: FILE, name: NAME, size: 5, trashed_at: 1 }] };
  const m = mount(state);
  m.hooks.restore = () => ({ ok: false, revision: 1, error: COLLISION });
  await flush();
  await m.open();
  assert.equal(m.one('conversation-trash').hidden, true);
  assert.equal(m.sent('ai_session_artifact_trash_list').length, 0, 'the trash is read only on a click');
  await m.one('conversation-files-trash-open').click();
  await flush();
  assert.equal(m.one('conversation-trash').hidden, false);
  assert.equal(m.one('conversation-files-trash-open').attributes['aria-pressed'], 'true');
  assert.deepEqual(m.sent('ai_session_artifact_trash_list'), [{ type: 'ai_session_artifact_trash_list', conversation_id: 'c1' }]);
  assert.match(D.text(m.one('conversation-trash-item')), new RegExp(FILE));
  assert.equal(m.one('conversation-trash-restore').attributes['aria-label'], `${FILE} 복원`);
  // A collision: the reason in Korean, inline, naming the file; the item stays; no folder is read again.
  const asked = m.sent('ai_session_artifacts').length;
  await m.one('conversation-trash-restore').click();
  await flush();
  assert.deepEqual(m.sent('ai_session_artifact_restore'), [{ type: 'ai_session_artifact_restore', conversation_id: 'c1', id: ID }]);
  assert.equal(m.one('conversation-trash-error').hidden, false);
  assert.match(m.one('conversation-trash-error').textContent, new RegExp(`'${FILE}': ${COLLISION}`));
  assert.equal(m.all('conversation-trash-item').length, 1);
  assert.equal(m.sent('ai_session_artifacts').length, asked);
  // The other file moved away: the restore goes through, and both lists are read again.
  m.hooks.restore = () => {
    state.items = [];
    return { ok: true, revision: 1, restored: { path: FILE, name: NAME } };
  };
  await m.one('conversation-trash-restore').click();
  await flush();
  assert.equal(m.sent('ai_session_artifact_restore').length, 2);
  assert.equal(m.sent('ai_session_artifacts').length, asked + 1);
  assert.equal(m.sent('ai_session_artifact_trash_list').length, 2);
  assert.equal(m.all('conversation-trash-item').length, 0);
  assert.match(m.one('conversation-trash-status').textContent, /휴지통이 비어 있습니다/);
  assert.equal(m.one('conversation-trash-error').hidden, true);
  assert.match(m.one('conversation-files-notice').textContent, new RegExp(`'${FILE}' 파일을 원래 자리로 복원했습니다`));
  // Another conversation on the screen: the panel and its trash view go.
  m.api.push(v1Ai('c2'));
  await flush();
  assert.equal(m.one('conversation-files').hidden, true);
});
