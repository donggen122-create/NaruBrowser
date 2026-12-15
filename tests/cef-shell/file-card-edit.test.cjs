'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');
const { PAGES } = require('../../cef-host/extension/pages.js');
const { createPanelController } = require('../../cef-host/extension/side-chat.js');
const { fileUrl } = require('../../cef-host/extension/session-view.js');

const RENAME = 'ai_session_artifact_rename';
const TRASH = 'ai_session_artifact_trash';
const FILE = 'artifacts/보고서/a.txt';
const RENAMED = 'artifacts/보고서/최종 #1.txt';
const TRASH_FILE = 'artifacts/보고서/delete.txt';
const flush = async () => { for (let i = 0; i < 6; i++) await new Promise(setImmediate); };
const summary = (id, revision = 0) => ({ id, status: 'idle', last_row_id: 60, transcript_revision: revision, queued: [], todos: [] });
const rows = [
  { id: 10, timestamp: 1000, role: 'turn-lifecycle', event: 'start', turnId: 't1', runId: 'r1' },
  { id: 20, timestamp: 2000, role: 'user', content: [{ type: 'text', text: '보고서를 저장해 줘' }] },
  { id: 30, timestamp: 3000, role: 'assistant', stopReason: 'toolUse', content: [{ type: 'toolCall', id: 'write', name: 'write_file', arguments: { file_path: FILE } }] },
  { id: 40, timestamp: 4000, role: 'toolResult', toolCallId: 'write', toolName: 'write_file', content: [{ type: 'text', text: '저장 완료' }], details: { filesChanged: [FILE, TRASH_FILE, 'tmp/pre.png'] } },
  { id: 50, timestamp: 5000, role: 'assistant', stopReason: 'stop', content: [{ type: 'text', text: '[보고서](' + FILE + ')' }] },
  { id: 60, timestamp: 6000, role: 'turn-lifecycle', event: 'end', turnId: 't1', runId: 'r1' },
];

function state(id, revision = 0) {
  const ai = D.sampleAi({ messages: [] });
  ai.workspace.active_id = id;
  ai.workspace.conversations = [
    { id: 'c1', title: '부모 대화', runtime: 'v1' },
    { id: 'c2', title: '다른 대화', runtime: 'v1' },
    { id: 's1', title: '곁대화', runtime: 'v1', side_chat_parent_id: 'c1' },
  ];
  ai.session = summary(id, revision);
  return ai;
}

async function mount(page, editReply = () => ({ ok: true }), listReply = () => ({ ok: true })) {
  const doc = D.makeDoc();
  const api = D.fakeApi((cmd) => {
    if (cmd.type === 'ai_session_rows') return { ok: true, rows: cmd.after ? [] : rows, more: false };
    if (cmd.type === 'ai_side_chat_state') return {
      ok: true,
      session: cmd.conversation_id ? summary(cmd.conversation_id) : null,
      side_chats: [{ id: 's1', title: '곁대화' }],
    };
    if (cmd.type === RENAME || cmd.type === TRASH) return editReply(cmd);
    return listReply(cmd);
  });
  PAGES[page]({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api });
  const push = async (id, revision) => { api.push(state(id, revision)); await flush(); };
  await push('c1');
  const one = (role) => D.one(doc.app, role);
  const all = (role) => D.byRole(doc.app, role);
  const rowFor = (path = FILE) => all('file-row').find((row) => row.getAttribute('data-path') === path);
  const status = () => D.one(one('file-card'), 'file-status');
  const select = async (action, path) => {
    const row = rowFor(path);
    await D.one(row, 'file-menu-button').click();
    await D.one(row, 'file-menu-' + action).click();
    return row;
  };
  const edits = () => api.commands.filter((cmd) => cmd.type === RENAME || cmd.type === TRASH);
  return { doc, push, one, all, rowFor, status, select, edits };
}

test('file card rename handles IME, no-ops, conflicts and double submission while retaining the written path', async () => {
  let response;
  const m = await mount('conversation', () => response);
  const row = m.rowFor();
  const opener = D.one(row, 'file-menu-button');
  const temporary = m.rowFor('tmp/pre.png');
  assert.equal(D.byRole(temporary, 'file-menu-rename').length, 0);
  assert.equal(D.byRole(temporary, 'file-menu-trash').length, 0);
  await m.select('rename');
  const input = () => m.one('conversation-file-name-input');
  const save = () => m.one('conversation-file-name-save');
  assert.equal(input().value, 'a.txt');
  assert.equal(m.doc.activeElement, input());
  await save().click();
  assert.equal(m.doc.activeElement, opener);
  assert.equal(m.all('conversation-file-rename-form').length, 0);
  assert.deepEqual(m.edits(), []);

  await m.select('rename');
  input().value = '  ';
  await save().click();
  assert.match(m.one('conversation-file-rename-error').textContent, /새 이름/);
  assert.deepEqual(m.edits(), []);
  input().value = ' 최종 #1.txt ';
  await input().fire('compositionstart');
  await input().fire('keydown', { key: 'Enter' });
  await input().fire('keydown', { key: 'Escape', isComposing: true });
  await save().click();
  await input().fire('compositionend');
  await input().fire('keydown', { key: 'Enter', keyCode: 229 });
  assert.deepEqual(m.edits(), []);
  response = { ok: false, error: '같은 폴더에 같은 이름의 파일이나 폴더가 이미 있습니다.' };
  await input().fire('keydown', { key: 'Enter' });
  assert.match(m.one('conversation-file-rename-error').textContent, /이미 있습니다/);
  assert.equal(input().value, ' 최종 #1.txt ');
  assert.equal(m.doc.activeElement, input());
  let settle;
  response = new Promise((resolve) => { settle = resolve; });
  const saving = save().click();
  assert.equal(input().disabled, true);
  await save().click();
  await m.one('conversation-file-name-cancel').click();
  assert.equal(m.edits().length, 2);
  settle({ ok: true, renamed: { path: RENAMED, name: '최종 #1.txt' } });
  await saving;
  assert.deepEqual(m.edits(), Array(2).fill({ type: RENAME, conversation_id: 'c1', path: FILE, name: '최종 #1.txt' }));
  assert.equal(D.one(row, 'file-open').getAttribute('href'), fileUrl('c1', FILE));
  assert.equal(m.one('md-file-link').getAttribute('href'), fileUrl('c1', FILE));
  assert.ok(m.status().textContent.includes(RENAMED));
  assert.equal(m.doc.activeElement, opener);
});

test('file card trash confirms the exact path, supports Escape and Cancel, and gives the restore location', async () => {
  let settle;
  const m = await mount('conversation', () => new Promise((resolve) => { settle = resolve; }));
  const row = await m.select('trash');
  const opener = D.one(row, 'file-menu-button');
  assert.match(m.one('conversation-file-trash-question').textContent, /artifacts\/보고서\/a\.txt/);
  assert.equal(m.doc.activeElement, m.one('conversation-file-trash-cancel'));
  await m.one('conversation-file-trash-cancel').click();
  assert.equal(m.doc.activeElement, opener);
  await m.select('trash');
  await m.one('conversation-file-trash-form').fire('keydown', { key: 'Escape' });
  assert.equal(m.all('conversation-file-trash-form').length, 0);
  assert.deepEqual(m.edits(), []);
  await m.select('trash');
  const confirm = m.one('conversation-file-trash-confirm');
  const saving = confirm.click();
  await confirm.click();
  assert.deepEqual(m.edits(), [{ type: TRASH, conversation_id: 'c1', path: FILE }]);
  settle({ ok: false, error: '휴지통으로 옮길 파일을 찾을 수 없습니다.' });
  await saving;
  assert.match(m.one('conversation-file-trash-error').textContent, /찾을 수 없습니다/);
  assert.equal(m.doc.activeElement, m.one('conversation-file-trash-cancel'));
  const retry = confirm.click();
  settle({ ok: true, trashed: { path: FILE } });
  await retry;
  assert.equal(m.all('conversation-file-trash-form').length, 0);
  assert.match(m.status().textContent, /대화 파일 → 휴지통/);
  assert.equal(m.rowFor(), row);
});

test('file card edits are discarded on a rewritten record or conversation switch', async () => {
  let settle;
  const m = await mount('conversation', () => new Promise((resolve) => { settle = resolve; }));
  const row = await m.select('rename');
  const staleItem = D.one(row, 'file-menu-trash');
  const staleInput = m.one('conversation-file-name-input');
  const staleSave = m.one('conversation-file-name-save');
  await m.push('c1', 1);
  assert.equal(m.all('conversation-file-rename-form').length, 0);
  staleInput.value = '다른.txt';
  await staleSave.click();
  await staleItem.click();
  assert.equal(m.all('conversation-file-trash-form').length, 0);
  assert.deepEqual(m.edits(), []);

  await m.select('trash');
  const oldStatus = m.status();
  const saving = m.one('conversation-file-trash-confirm').click();
  await m.push('c2');
  assert.equal(m.all('conversation-file-trash-form').length, 0);
  settle({ ok: true, trashed: { path: FILE } });
  await saving;
  assert.equal(oldStatus.hidden, true);
  assert.equal(m.status().hidden, true);
  assert.deepEqual(m.edits(), [{ type: TRASH, conversation_id: 'c1', path: FILE }]);
});

for (const page of ['sidepanel', 'minichat']) {
  test(page + ': file card edit actions are available for its active parent only', async () => {
    const m = await mount(page, () => ({ ok: true, renamed: { path: RENAMED } }));
    await m.select('rename');
    const input = m.one('conversation-file-name-input');
    input.value = '최종 #1.txt';
    await m.one('conversation-file-name-save').click();
    await flush();
    assert.deepEqual(m.edits(), [{ type: RENAME, conversation_id: 'c1', path: FILE, name: '최종 #1.txt' }]);
    assert.ok(m.status().textContent.includes(RENAMED));
    await m.select('trash');
    const staleConfirm = m.one('conversation-file-trash-confirm');
    await m.push('c2');
    assert.equal(m.all('conversation-file-trash-form').length, 0);
    await staleConfirm.click();
    assert.equal(m.edits().length, 1);
    assert.equal(D.byRole(m.rowFor(), 'file-menu-trash').length, 0);

    await m.push('c1');
    await m.one('side-chat-menu-button').click();
    await m.one('side-chat-reopen').click();
    await flush();
    assert.equal(D.byRole(m.rowFor(), 'file-menu-rename').length, 0);
    assert.equal(D.byRole(m.rowFor(), 'file-menu-trash').length, 0);
  });
}

test('panel mutation routing refuses mismatched, inactive, side-chat and draft commands', async () => {
  let active = 'c1';
  let onChange;
  const sent = [];
  const base = {
    snapshot: () => ({ ai: state(active) }),
    onChange: (listener) => { onChange = listener; },
    query: async (cmd) => {
      if (cmd.type === 'ai_side_chat_state') return { ok: true, side_chats: [{ id: 's1' }], session: summary(cmd.conversation_id) };
      sent.push(cmd);
      return { ok: true };
    },
  };
  const ctrl = createPanelController(base);
  const trash = (id) => ctrl.query({ type: TRASH, conversation_id: id, path: FILE });
  assert.equal((await trash('c1')).ok, false);
  onChange(base.snapshot());
  await flush();
  assert.equal((await trash('c2')).ok, false);
  assert.equal((await trash('c1')).ok, true);
  active = 'c2';
  assert.equal((await trash('c1')).ok, false);
  active = 'c1';
  ctrl.open('s1');
  assert.equal((await trash('s1')).ok, false);
  assert.equal((await trash('c1')).ok, false);
  ctrl.open(null);
  assert.equal((await trash('c1')).ok, false);
  assert.deepEqual(sent, [{ type: TRASH, conversation_id: 'c1', path: FILE }]);
});

test('card changes refresh the visible folder and trash, keeping unrelated drafts and dropping older list replies', async () => {
  const folder = 'artifacts/보고서';
  const draftFile = { name: 'keep.txt', kind: 'file' };
  let filename = 'a.txt';
  let willTrash = true;
  const oldItem = { id: 'b'.repeat(32), path: 'artifacts/old.txt', name: 'old.txt', size: 1, trashed_at: 1 };
  const newItem = { id: 'a'.repeat(32), path: TRASH_FILE, name: 'delete.txt', size: 1, trashed_at: 2 };
  let trash = [oldItem];
  let listRequests = 0;
  let trashRequests = 0;
  let stalePaging;
  const listing = (path, entries, more = false) => ({ ok: true, listing: { path, entries, more } });
  const m = await mount('conversation', (cmd) => {
    if (cmd.type === RENAME) {
      assert.deepEqual(cmd, { type: RENAME, conversation_id: 'c1', path: FILE, name: '최종 #1.txt' });
      filename = cmd.name;
      return { ok: true, renamed: { path: RENAMED } };
    }
    assert.deepEqual(cmd, { type: TRASH, conversation_id: 'c1', path: TRASH_FILE });
    willTrash = false;
    trash = [newItem, oldItem];
    return { ok: true, trashed: { path: TRASH_FILE } };
  }, (cmd) => {
    if (cmd.type === 'ai_session_artifacts') {
      if (cmd.path === 'artifacts') return listing(cmd.path, [{ name: '보고서', kind: 'folder' }]);
      listRequests++;
      if (cmd.after_name) return new Promise((resolve) => { stalePaging = resolve; });
      return listing(folder, [draftFile, { name: filename, kind: 'file' }, ...(willTrash ? [{ name: 'delete.txt', kind: 'file' }] : [])], filename === 'a.txt');
    }
    if (cmd.type === 'ai_session_artifact_trash_list') {
      trashRequests++;
      return { ok: true, trash: { items: trash, more: false } };
    }
    return { ok: true };
  });
  await m.one('conversation-menu-button').click();
  await m.one('conversation-files-open').click();
  await flush();
  await m.one('conversation-folder-open').click();
  await flush();
  await m.one('conversation-files-trash-open').click();
  await flush();
  await m.one('conversation-trash-restore-as').click();
  const restoreDraft = m.one('conversation-trash-name-input');
  restoreDraft.value = '다른 이름으로 복원.txt';
  const paging = m.one('conversation-files-more').click();
  await m.one('conversation-files-new-folder').click();
  const folderDraft = m.one('conversation-folder-new-name');
  folderDraft.value = '작성 중인 이름';
  await m.select('rename');
  m.one('conversation-file-name-input').value = '최종 #1.txt';
  await m.one('conversation-file-name-save').click();
  await flush();
  assert.equal(listRequests, 3);
  assert.equal(trashRequests, 1);
  const names = () => m.all('conversation-file-download').map((link) => link.getAttribute('download'));
  assert.deepEqual(names(), ['keep.txt', '최종 #1.txt', 'delete.txt']);
  assert.equal(m.one('conversation-folder-new-name'), folderDraft);
  assert.equal(folderDraft.value, '작성 중인 이름');
  stalePaging(listing(folder, [{ name: 'stale.txt', kind: 'file' }]));
  await paging;
  assert.deepEqual(names(), ['keep.txt', '최종 #1.txt', 'delete.txt']);

  await m.select('trash', TRASH_FILE);
  await m.one('conversation-file-trash-confirm').click();
  await flush();
  assert.equal(listRequests, 4);
  assert.equal(trashRequests, 2);
  assert.deepEqual(names(), ['keep.txt', '최종 #1.txt']);
  assert.equal(m.all('conversation-trash-item')[0].getAttribute('data-id'), newItem.id);
  assert.equal(m.one('conversation-trash-name-input'), restoreDraft);
  assert.equal(restoreDraft.value, '다른 이름으로 복원.txt');
  assert.equal(m.one('conversation-folder-new-name'), folderDraft);
});
