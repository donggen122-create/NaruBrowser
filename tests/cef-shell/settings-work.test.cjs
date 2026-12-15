'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const D = require('./fake-dom.cjs');
const Work = require('../../cef-host/extension/settings-work.js');
const Catalog = require('../../cef-host/extension/settings-catalog.js');
const { createNaruApi } = require('../../cef-host/extension/naru-api.js');

function fixture(route, reply, extras = {}) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const api = D.fakeApi(reply);
  const events = [];
  const opened = [];
  win.dispatchEvent = (event) => events.push(event);
  const env = { doc, win, api, chrome: D.fakeChrome(), openConversation: (id) => opened.push(id), ...extras };
  const view = Work.mount(doc.app, env, route);
  const one = (role) => D.one(doc.app, role);
  const nodes = (role) => D.byRole(doc.app, role);
  const anchor = (id) => D.all(doc.app, (node) => node.getAttribute('id') === Catalog.ROW_BY_ID[id].mountTarget)[0];
  const modal = () => D.all(doc.app, (node) => node.tagName === 'DIALOG' && !node.hidden)[0];
  const command = () => api.commands.at(-1);
  return { doc, win, api, events, opened, view, one, nodes, anchor, modal, command };
}

function deferred() {
  let finish;
  const result = new Promise((resolve) => { finish = resolve; });
  return { result, finish };
}

const rowIds = (list) => list.children.map((node) => node.getAttribute('data-id'));
const projectState = () => {
  const ai = D.sampleAi();
  ai.workspace.projects = [
    { id: 'p1', name: '하나', instructions: '원래 지침', files: [{ id: 'same', name: 'notes.txt', bytes: 3 }],
      working_folder: { name: '옛 폴더', revision: 'folder-1' } },
    { id: 'p2', name: '둘', instructions: '', files: [{ id: 'same', name: 'notes.txt', bytes: 3 }] },
    { id: 'p3', name: '보관 프로젝트', instructions: '', archived: true },
  ];
  ai.routines = { items: [{ id: 'routine', name: '정리 루틴', project_id: 'p1' }] };
  return ai;
};

test('projects render active and collapsed archived lists, with detail scoped by project ID', async () => {
  const f = fixture('projects');
  f.api.push(projectState());
  assert.deepEqual(f.nodes('settings-project-open').map((item) => item.textContent), ['하나', '둘', '보관 프로젝트']);
  assert.equal(f.anchor('archived-projects').tagName, 'DETAILS');
  assert.equal(f.anchor('archived-projects').getAttribute('open'), null);
  await f.nodes('settings-project-open')[0].click();
  assert.equal(f.one('project-name').value, '하나');
  assert.equal(f.one('project-instructions').value, '원래 지침');
  assert.match(D.text(f.anchor('project-routines')), /정리 루틴/);
  assert.ok(f.nodes('project-chat-open').length > 0);
  await f.nodes('project-chat-open')[0].click();
  assert.deepEqual(f.command(), { type: 'ai_select_conversation', id: 'c1' });
  assert.deepEqual(f.opened, ['c1']);
  await f.nodes('settings-project-open')[2].click();
  assert.equal(f.one('project-archive').textContent, '복원');
  assert.equal(f.one('project-file-pick').disabled, true);
  assert.equal(f.nodes('project-chat-open').length, 0);
  assert.doesNotMatch(D.text(f.anchor('project-routines')), /정리 루틴/);
  await f.one('project-archive').click();
  assert.deepEqual(f.command(), { type: 'ai_archive_project', id: 'p3', archived: false });
});

test('project conversations open natively only after the correct selection succeeds', async (t) => {
  const requests = [];
  const pending = deferred();
  let selection = pending.result;
  let launchOk = false;
  const api = D.fakeApi((command) => command.type === 'ai_select_conversation' ? selection : { ok: true });
  const { settingsControls } = createNaruApi({ fetch: async (url, init) => {
    const body = JSON.parse(init.body);
    if (body.op === 'get_all') return Response.json({ ok: true, third_party_cookies: { supported: true, value: 'allow' } });
    requests.push([url, init.method, body]);
    return Response.json({ ok: launchOk }, { status: launchOk ? 200 : 403 });
  } });
  api.settingsControls = settingsControls;
  const f = D.mountSettings({ hash: '#projects', api });
  t.after(f.page.dispose);
  api.push(projectState());
  await D.byRole(f.root, 'settings-project-open')[0].click();
  const open = () => D.byRole(f.root, 'project-chat-open')[0].click();
  const selecting = open();
  await open();
  const select = { type: 'ai_select_conversation', id: 'c1' };
  assert.deepEqual(api.commands.filter(({ type }) => type === select.type), [select]);
  assert.deepEqual(requests, []);
  pending.finish({ ok: false, error: '대화를 선택할 수 없습니다.' });
  await selecting;
  assert.match(D.text(f.root), /대화를 선택할 수 없습니다/);
  assert.deepEqual(requests, []);

  selection = { ok: true, active_id: 'wrong-conversation' };
  await open();
  assert.match(D.text(f.root), /대화를 선택하지 못했습니다/);
  assert.deepEqual(requests, []);

  selection = { ok: true, active_id: 'c1' };
  await open();
  assert.match(D.text(f.root), /대화를 열지 못했습니다/);
  launchOk = true;
  await open();
  const request = ['https://naru-api.localhost/v1/settings-controls', 'POST', { op: 'open_page', target: 'conversation' }];
  assert.deepEqual(requests, [request, request]);
  assert.deepEqual(api.commands.filter(({ type }) => type === select.type), [select, select, select, select]);
  assert.deepEqual(f.chrome.log.created, []);
  assert.deepEqual(f.chrome.log.updated, []);
});

test('project folder, appearance, optimistic update and project deletion use the current ID', async () => {
  const f = fixture('projects', (command) => command.type === 'ai_pick_folder'
    ? { ok: true, folder: { id: 'picked' } } : { ok: true });
  f.api.push(projectState());
  await f.nodes('settings-project-open')[0].click();
  const color = f.one('project-color');
  color.value = 'red';
  await color.fire('change');
  assert.deepEqual(f.command(), { type: 'ai_set_project_appearance', id: 'p1', color: 'red' });
  await f.one('project-folder-open').click();
  assert.deepEqual(f.command(), { type: 'ai_open_project_folder', project_id: 'p1', expected: 'folder-1' });
  await f.one('project-folder-pick').click();
  assert.deepEqual(f.command(), { type: 'ai_set_project_folder', project_id: 'p1', expected: 'folder-1', folder_id: 'picked' });
  f.one('project-name').value = '바꾼 이름';
  await f.one('project-name').fire('input');
  await f.one('project-form').fire('submit');
  assert.deepEqual(f.command(), { type: 'ai_update_project', id: 'p1', name: '바꾼 이름', instructions: '원래 지침',
    expected_name: '하나', expected_instructions: '원래 지침' });
  await f.one('project-delete').click();
  const dialog = f.modal();
  assert.equal(f.doc.activeElement.textContent, '취소');
  assert.match(D.text(dialog), /하나/);
  await dialog.children.at(-1).children[1].click();
  assert.deepEqual(f.command(), { type: 'ai_delete_project', id: 'p1' });
  await f.one('create-project').click();
  f.one('project-name').value = '새 프로젝트';
  await f.one('project-form').fire('submit');
  assert.deepEqual(f.command(), { type: 'ai_create_project', name: '새 프로젝트', instructions: '' });
});

test('file picker and pending replacement cannot follow a project switch, even with an identical file ID', async () => {
  const read = deferred();
  const preview = deferred();
  const file = { name: 'notes.txt', size: 4, arrayBuffer: () => read.result };
  const f = fixture('projects', (command) => command.type === 'ai_project_file_view' ? preview.result : { ok: true });
  f.api.push(projectState());
  const [first, second] = f.nodes('settings-project-open');
  await first.click();
  const input = f.one('project-file-input');

  await f.one('project-file-replace').click();
  await second.click();
  let touched = false;
  input.files = [{ ...file, arrayBuffer: async () => { touched = true; return new ArrayBuffer(0); } }];
  await input.fire('change');
  assert.equal(touched, false, 'late native picker result is cancelled before reading');

  await first.click();
  await f.one('project-file-replace').click();
  input.files = [file];
  const reading = input.fire('change');
  await second.click();
  read.finish(Uint8Array.from(Buffer.from('text')).buffer);
  await reading;
  await f.one('project-file-confirm').click();
  assert.equal(f.api.commands.some((command) => /ai_project_file_(add|replace)/.test(command.type)), false);
  assert.equal(f.one('project-file-preview-text').textContent, '');

  const viewing = f.one('project-file-view-open').click();
  f.view.dispose();
  preview.finish({ ok: true, project_file: { project_id: 'p2', file_id: 'same', name: 'notes.txt', text: '<b>private</b>' } });
  await viewing;
  assert.equal(f.api.unsubscribed, true);
  assert.equal(f.doc.app.children.length, 0);
});

test('project document replacement uses the protected preview and submits the reviewed text with expected file IDs', async () => {
  const doc = D.makeDoc();
  const api = D.fakeApi((command) => command.type === 'ai_project_file_view'
    ? { ok: true, project_file: { project_id: 'p1', file_id: 'same', name: 'notes.txt', text: '<b>stored</b>' } }
    : { ok: true });
  const uploads = [];
  api.previewProjectDocument = async (file, name) => {
    uploads.push([file, name]);
    return { ok: true, text: '<b>extracted</b>' };
  };
  Work.mountPage({ pageId: 'projects' }, { doc, main: doc.app }, { api });
  api.push(projectState());
  await D.byRole(doc.app, 'settings-project-open')[0].click();
  const one = (role) => D.one(doc.app, role);
  await one('project-file-view-open').click();
  assert.deepEqual(api.commands.at(-1), { type: 'ai_project_file_view', project_id: 'p1', file_id: 'same' });
  assert.equal(one('project-file-view-text').textContent, '<b>stored</b>');
  await one('project-file-view-close').click();
  await one('project-file-replace').click();
  const file = { name: 'work.docx', size: 50 };
  const input = one('project-file-input');
  input.files = [file];
  await input.fire('change');
  assert.deepEqual(uploads, [[file, 'work.docx']]);
  assert.equal(one('project-file-preview-text').textContent, '<b>extracted</b>');
  assert.equal(api.commands.some((command) => command.type === 'ai_project_file_replace'), false);
  await one('project-file-confirm').click();
  assert.deepEqual(api.commands.at(-1), {
    type: 'ai_project_file_replace', project_id: 'p1', file_id: 'same', known: ['same'],
    name: 'work.docx.txt', text: '<b>extracted</b>',
  });
});

function archiveState(size) {
  const archived_conversations = Array.from({ length: size }, (_, index) => {
    const i = size - 1 - index;
    return { id: `a${i}`, title: `보관 ${i}`, project_id: 'p1', routine_home: i === 0 ? 'routine-1' : null };
  });
  const conversations = [{ id: 'visible', title: '회의', archived: false }];
  return D.sampleAi({ workspace: { ready: true, query: '회의', projects: [], conversations, archived_conversations } });
}

test('archive pages through 21 host-ordered rows without changing the sidebar search or sending a search command', async () => {
  const f = fixture('#archived-chats');
  const ai = archiveState(21);
  const { query, conversations, archived_conversations: archive } = ai.workspace;
  const firstPage = archive.slice(0, 20).map((item) => item.id);
  function checkPage(ids) {
    assert.deepEqual(rowIds(f.one('archived-chat-list')), ids);
    const workspace = f.view.ctrl.snapshot().ai.workspace;
    assert.equal(workspace.query, query);
    assert.deepEqual(workspace.conversations, conversations);
    assert.equal(f.api.commands.filter((cmd) => cmd.type === 'ai_search_conversations').length, 0);
  }
  f.api.push(ai);
  assert.match(D.text(f.anchor('archived-chat-list')), /보관한 대화는 삭제할 때까지 여기에 남습니다\./);
  checkPage(firstPage);
  assert.equal(f.one('archive-previous').disabled, true);
  await f.nodes('archive-open')[0].click();
  assert.deepEqual(f.command(), { type: 'ai_select_conversation', id: 'a20' });
  assert.deepEqual(f.opened, ['a20']);
  await f.one('archive-next').click();
  checkPage(['a0']);
  assert.equal(f.one('archive-open').textContent, '보관 0');
  assert.equal(f.one('archive-next').disabled, true);
  await f.one('archive-previous').click();
  checkPage(firstPage);
  await f.one('archive-next').click();
  await f.one('archive-restore').click();
  assert.deepEqual(f.api.commands.filter((cmd) => cmd.type === 'ai_archive_conversation'), [
    { type: 'ai_archive_conversation', id: 'a0', archived: false },
  ]);
  checkPage(firstPage);
});

test('archive deletion confirms the clicked routine home even after its row moves to the first page', async () => {
  const f = fixture('archived-chats');
  const ai = archiveState(21);
  f.api.push(ai);
  await f.one('archive-next').click();
  assert.deepEqual(rowIds(f.one('archived-chat-list')), ['a0']);
  await f.one('archive-delete').click();
  const dialog = f.modal();
  assert.equal(f.doc.activeElement.textContent, '취소');
  assert.match(D.text(dialog), /‘보관 0’ 삭제/);
  assert.match(D.text(dialog), /메시지와 루틴도 함께 삭제됩니다\./);
  const archive = ai.workspace.archived_conversations;
  ai.workspace.archived_conversations = [archive.at(-1), ...archive.slice(0, -1)];
  f.api.push(ai, 2);
  assert.deepEqual(rowIds(f.one('archived-chat-list')), ['a1']);
  await dialog.children.at(-1).children[1].click();
  assert.deepEqual(f.api.commands.filter((cmd) => cmd.type === 'ai_delete_conversation'), [
    { type: 'ai_delete_conversation', id: 'a0' },
  ]);
  assert.deepEqual(rowIds(f.one('archived-chat-list')), archive.slice(0, 20).map((item) => item.id));
});

test('archive distinguishes offline, missing and unready snapshots from a ready empty archive', async () => {
  const f = fixture('archived-chats');
  const status = () => D.text(f.anchor('archived-chat-list'));
  const empty = /보관된 대화가 없습니다\./;
  const failed = /보관된 대화를 불러오지 못했습니다\./;
  const checkFailure = () => {
    assert.match(status(), failed);
    assert.doesNotMatch(status(), empty);
    assert.equal(f.one('archive-retry').hidden, false);
    assert.equal(f.one('archive-retry').textContent, '다시 시도');
  };
  f.api.push(archiveState(0));
  assert.match(status(), empty);
  assert.doesNotMatch(status(), failed);
  assert.equal(f.one('archive-retry').hidden, true);
  f.api.onConn(false);
  checkFailure();
  await f.one('archive-retry').click();
  assert.equal(f.api.unsubscribed, true);
  const missing = archiveState(0);
  delete missing.workspace.archived_conversations;
  f.api.push(missing, 2);
  checkFailure();
  const unready = archiveState(0);
  unready.workspace.ready = false;
  f.api.push(unready, 3);
  checkFailure();
  f.api.push(archiveState(0), 4);
  assert.match(status(), empty);
  assert.doesNotMatch(status(), failed);
  assert.equal(f.one('archive-retry').hidden, true);
});

test('disposing a settings page stops its subscription and blocks stale confirmation callbacks', async () => {
  const abort = new AbortController();
  const f = fixture('archived-chats', undefined, { signal: abort.signal });
  f.api.push(archiveState(1));
  await f.one('archive-delete').click();
  const confirm = f.modal().children.at(-1).children[1];
  abort.abort();
  await confirm.click();
  assert.equal(f.api.commands.some((cmd) => cmd.type === 'ai_delete_conversation'), false);
  assert.equal(f.doc.app.children.length, 0);
});
