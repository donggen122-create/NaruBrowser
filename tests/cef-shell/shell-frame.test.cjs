'use strict';
// The frame of the conversation page (cef-host/extension/shell-frame.js, docs/CEF_UI_OVERHAUL.md 6.2, 6.3):
// the header of a started conversation with its "…" menu and the rename in place, the empty screen, the
// sidebar (rows, filter menu, search, folding, the marks of a row) and the narrow window. The page is built
// through pages.js, as the app builds it.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const F = require(path.join(ext, 'shell-frame.js'));

const flush = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

function storage(initial = {}, broken = false) {
  const data = new Map(Object.entries(initial));
  const guard = () => { if (broken) throw new Error('storage is blocked'); };
  return {
    data,
    getItem(key) { guard(); return data.has(key) ? data.get(key) : null; },
    setItem(key, value) { guard(); data.set(key, String(value)); },
    removeItem(key) { guard(); data.delete(key); },
  };
}

// A window whose width the test decides: `media.matches` is "the window is narrow".
function media(matches) {
  const found = { matches, listeners: [], addEventListener(name, fn) { if (name === 'change') found.listeners.push(fn); } };
  return found;
}

function v1Ai(over = {}, extra = {}) {
  const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' }, ...extra });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.session = { id: 'c1', status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: 10, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null, ...over };
  return ai;
}
const draftAi = () => { const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } }); ai.workspace.active_id = null; ai.workspace.project_id = null; return ai; };
const withTasks = (items, attention = {}, over = {}) => D.sampleAi({ tasks: { items, attention }, ...over });

// opts: { ai (null: no state yet), reply, store (localStorage), narrow (true/false: a matchMedia), chrome }
function mount(opts = {}) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  if (opts.store) win.localStorage = opts.store;
  const found = opts.narrow === undefined ? null : media(opts.narrow);
  if (found) win.matchMedia = () => found;
  const chrome = opts.chrome || D.fakeChrome();
  const reply = opts.reply || (() => ({ ok: true, revision: 1 }));
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, revision: 1, rows: [], more: false } : reply(cmd)));
  const page = P.PAGES.conversation({ doc, win, chrome, api });
  api.commands.length = 0;
  const m = { doc, win, chrome, api, page, root: doc.app, media: found };
  m.push = async (ai) => { api.push(ai); await flush(); };
  m.role = (role) => D.byRole(m.root, role);
  m.one = (role) => D.one(m.root, role);
  m.sent = () => api.commands.filter((c) => !['ai_session_rows', 'ai_context_tabs', 'ai_context_selection'].includes(c.type));
  m.clear = () => { api.commands.length = 0; };
  // The "…" menu of the header, opened: its entries in order.
  m.menu = async () => { await m.one('conversation-menu-button').click(); return entries(m.one('conversation-menu')); };
  m.pick = async (role) => { if (m.one('conversation-menu').hidden) await m.one('conversation-menu-button').click(); await m.one(role).click(); await flush(); };
  if (opts.ai !== null) api.push(opts.ai || D.sampleAi());
  return m;
}

const labelOf = (item) => { const found = D.all(item, (e) => e.className === 'ui-menu-label')[0]; return found ? found.textContent : null; };
const metaOf = (item) => { const found = D.all(item, (e) => e.className === 'ui-menu-meta')[0]; return found ? found.textContent : null; };
const iconsOf = (el) => D.all(el, (e) => e.attributes['data-icon'] !== undefined).map((e) => e.attributes['data-icon']);
const off = (item) => item.attributes['aria-disabled'] === 'true';
// The entries of a menu panel itself (not of its submenus): role, label, whether it rests.
const entries = (panel) => panel.children
  .map((cell) => (cell.className === 'ui-menu-separator' ? { role: 'separator' } : cell.children[0]))
  .map((item) => (item.role === 'separator' ? item : { role: item.attributes['data-role'], label: labelOf(item), off: off(item), el: item }));
const rowsOf = (m) => m.one('conversation-list').children;
const rowIds = (m) => rowsOf(m).map((li) => li.attributes['data-id']);
const rowOf = (m, id) => rowsOf(m).find((li) => li.attributes['data-id'] === id);

// ---- header ---------------------------------------------------------------------------------------------

test('header of a started conversation: the title, the "…" menu and the side panel button; the old row of controls is gone', () => {
  const m = mount();
  const head = m.one('chat-head');
  assert.equal(m.root.children[0].attributes['data-state'], 'started');
  const title = m.one('title');
  assert.equal(title.tagName, 'BUTTON');
  assert.equal(title.textContent, '첫 대화');
  assert.equal(title.parent.hidden, false);
  assert.equal(title.parent.tagName, 'H1');
  assert.equal(title.attributes['aria-disabled'], 'false');
  assert.equal(title.attributes.title, '이름 바꾸기');
  assert.equal(m.one('rename-form').hidden, true);
  assert.equal(m.one('archived-badge').hidden, true);
  assert.equal(m.one('conversation-menu-button').parent.hidden, false);
  assert.equal(m.one('conversation-menu-button').attributes['aria-label'], '대화 메뉴');
  assert.equal(m.one('conversation-menu-button').attributes['aria-haspopup'], 'menu');
  assert.equal(m.one('send-to-panel').hidden, false);
  assert.equal(m.one('send-to-panel').attributes['aria-label'], '옆 패널로 보내기');
  assert.equal(m.one('confirm').hidden, true);
  assert.equal(m.one('wordmark').hidden, true);
  // nothing of the old header: no button row, no select of projects, no "이름 바꾸기" button next to a field
  assert.deepEqual(D.all(head, (e) => e.tagName === 'SELECT').map((e) => e.attributes['data-role']), ['provider', 'model']);
  assert.equal(D.all(m.root, (e) => e.className === 'topbar' || e.className === 'conversation-head').length, 0);
  assert.equal(m.one('conversation-menu').attributes.role, 'menu');
  assert.equal(m.one('conversation-menu').hidden, true);
});

test('"…" menu: the entries of a conversation of the old runtime, in order, with their icons', async () => {
  const m = mount();
  const list = await m.menu();
  assert.equal(m.one('conversation-menu').hidden, false);
  assert.deepEqual(list.map((e) => e.role), [
    'rename', 'assign', 'archive', 'copy-id', 'conversation-memory-toggle', 'clear', 'separator', 'delete',
  ]);
  assert.deepEqual(list.filter((e) => e.label).map((e) => e.label), [
    '이름 바꾸기', '프로젝트로 옮기기', '보관', '대화 ID 복사', '기억 자동 반영 끄기 (이후 요청부터)', '비우기', '삭제',
  ]);
  assert.deepEqual(list.filter((e) => e.label).map((e) => e.off), [false, false, false, false, false, false, false]);
  assert.deepEqual(list.filter((e) => e.el).map((e) => iconsOf(e.el)[0]), ['pencil', 'project', 'archive', 'copy', 'sparkle', 'clear', 'trash']);
  assert.match(m.one('delete').className, /is-danger/);
  assert.equal(m.one('assign').attributes['aria-haspopup'], 'menu');
  assert.equal(m.one('assign-menu').attributes.role, 'menu');
  for (const e of list.filter((x) => x.el)) assert.equal(e.el.attributes.role, 'menuitem');
});

test('"…" menu: 보관 / 보관 해제 send ai_archive_conversation with the other value', async () => {
  const m = mount();
  await m.pick('archive');
  assert.deepEqual(m.sent(), [{ type: 'ai_archive_conversation', id: 'c1', archived: true }]);
  assert.equal(m.one('conversation-menu').hidden, true, 'the menu closes');
  const ai = D.sampleAi();
  ai.workspace.conversations[0].archived = true;
  await m.push(ai);
  m.clear();
  assert.equal(m.one('archived-badge').hidden, false);
  assert.equal(m.one('archived-badge').textContent, '보관됨');
  assert.equal(labelOf(m.one('archive')), '보관 해제');
  await m.pick('archive');
  assert.deepEqual(m.sent(), [{ type: 'ai_archive_conversation', id: 'c1', archived: false }]);
});

test('"…" menu: 프로젝트로 옮기기 lists "프로젝트 없음" and the projects, marks the one of the conversation and sends ai_assign_project', async () => {
  const ai = D.sampleAi();
  ai.workspace.projects.push({ id: 'p2', name: '여행', instructions: '' }, { id: 'p3', name: '', instructions: '' });
  const m = mount({ ai });
  await m.menu();
  const options = () => m.role('assign-option');
  assert.deepEqual(options().map(labelOf), ['프로젝트 없음', '연구', '여행', '이름 없는 프로젝트']);
  assert.deepEqual(options().map((o) => o.attributes['aria-checked']), ['false', 'true', 'false', 'false']);
  assert.deepEqual(options().map((o) => o.attributes.role), ['menuitemradio', 'menuitemradio', 'menuitemradio', 'menuitemradio']);
  await m.one('assign').click();
  assert.equal(m.one('assign-menu').hidden, false, 'the submenu opens inside the menu');
  await options()[2].click();
  assert.deepEqual(m.sent(), [{ type: 'ai_assign_project', id: 'c1', project_id: 'p2' }]);
  m.clear();
  await m.menu();
  await options()[0].click();
  assert.deepEqual(m.sent(), [{ type: 'ai_assign_project', id: 'c1', project_id: null }]);
  m.clear();
  // the project it already has: nothing to send
  await m.menu();
  await options()[1].click();
  assert.deepEqual(m.sent(), []);
  // a project of the state that is not in the list counts as none
  const gone = D.sampleAi(); gone.workspace.project_id = 'p9';
  await m.push(gone);
  assert.deepEqual(options().map((o) => o.attributes['aria-checked']), ['true', 'false']);
});

// A state with the project "옛 일" put away (ai_archive_project) and the conversation c2 in it.
function withArchivedProject(active) {
  const ai = D.sampleAi();
  ai.workspace.projects.push({ id: 'p2', name: '옛 일', instructions: '표로', archived: true, archived_at: 5 });
  ai.workspace.conversations[1].project_id = 'p2';
  if (active === 'c2') { ai.workspace.active_id = 'c2'; ai.workspace.project_id = 'p2'; }
  return ai;
}

test('a put-away project: not offered by 프로젝트로 옮기기 or the list filter; its conversations still show, open and keep it', async () => {
  const m = mount({ ai: withArchivedProject('c1') });
  // "…" of c1 (in 연구): the put-away project is not offered
  await m.menu();
  assert.deepEqual(m.role('assign-option').map(labelOf), ['프로젝트 없음', '연구']);
  await m.one('conversation-menu-button').click();
  // the list filter, whose project is also the one of "새 대화": not offered either
  await m.one('list-filter').click();
  assert.deepEqual(m.role('list-project-option').map(labelOf), ['모든 프로젝트', '연구']);
  await m.one('list-filter').click();
  // c2 of the put-away project is in the list and opens
  assert.deepEqual(rowIds(m), ['c1', 'c2']);
  m.clear();
  await D.byRole(rowOf(m, 'c2'), 'select')[0].click();
  assert.deepEqual(m.sent(), [{ type: 'ai_select_conversation', id: 'c2' }]);
  // shown, c2 keeps its project: the "…" menu lists it, marked and checked, and sends nothing for it
  await m.push(withArchivedProject('c2'));
  m.clear();
  await m.menu();
  assert.deepEqual(m.role('assign-option').map(labelOf), ['프로젝트 없음', '연구', '옛 일 (보관됨)']);
  assert.deepEqual(m.role('assign-option').map((o) => o.attributes['aria-checked']), ['false', 'false', 'true']);
  await m.role('assign-option')[2].click();
  assert.deepEqual(m.sent(), []);
});

test('a project chosen in the list filter and then put away: the filter and "새 대화" go back to no project', async () => {
  const m = mount();
  await m.one('list-filter').click();
  await m.role('list-project-option')[1].click();
  assert.equal(m.one('list-title').textContent, '대화 · 연구');
  const ai = D.sampleAi();
  ai.workspace.projects[0].archived = true;
  await m.push(ai);
  assert.equal(m.one('list-title').textContent, '대화');
  assert.equal(m.one('new-conversation').attributes.title, '프로젝트 없이 새 대화 만들기');
  m.clear();
  await m.one('new-conversation').click();
  assert.deepEqual(m.sent().map((c) => [c.type, c.project_id]), [['ai_new_conversation', null]]);
});

test('"…" menu: a long project list gets a search field in the submenu', async () => {
  const ai = D.sampleAi();
  ai.workspace.projects = Array.from({ length: 9 }, (_, i) => ({ id: `p${i + 1}`, name: `프로젝트 ${i + 1}`, instructions: '' }));
  const m = mount({ ai });
  const search = D.one(m.one('assign-menu'), 'menu-search');
  assert.equal(search.attributes.placeholder, '프로젝트 검색');
  assert.equal(m.role('assign-option').length, 10);
});

test('"…" menu: 비우기 and 삭제 ask first; "취소" sends nothing; the answer sends the command', async () => {
  const m = mount();
  await m.pick('clear');
  assert.deepEqual(m.sent(), [], 'nothing before the answer');
  assert.equal(m.one('confirm').hidden, false);
  assert.equal(m.one('confirm').attributes.role, 'alertdialog');
  assert.equal(m.one('confirm-text').textContent, '이 대화의 모든 메시지를 지울까요?');
  assert.equal(m.one('confirm').attributes['aria-label'], '이 대화의 모든 메시지를 지울까요?');
  assert.equal(m.one('confirm-yes').textContent, '대화 비우기');
  assert.equal(m.doc.activeElement, m.one('confirm-no'), 'the focus is on the harmless answer');
  await m.one('confirm-no').click();
  assert.equal(m.one('confirm').hidden, true);
  assert.equal(m.doc.activeElement, m.one('conversation-menu-button'));
  assert.deepEqual(m.sent(), []);
  await m.pick('clear');
  await m.one('confirm-yes').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_clear_conversation' }]);
  assert.equal(m.one('confirm').hidden, true);
  m.clear();

  await m.pick('delete');
  assert.deepEqual(m.sent(), [], 'delete waits for the answer');
  assert.equal(m.one('confirm-text').textContent, '이 대화와 모든 메시지를 삭제할까요?');
  assert.equal(m.one('confirm-yes').textContent, '대화 삭제');
  assert.match(m.one('confirm-yes').className, /ui-button--danger/);
  await m.one('confirm').fire('keydown', { key: 'Escape' });
  assert.equal(m.one('confirm').hidden, true, 'Escape is "취소"');
  assert.deepEqual(m.sent(), []);
  await m.pick('delete');
  await m.one('confirm-yes').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_delete_conversation', id: 'c1' }]);
});

test('"…" menu: the question belongs to its conversation; it is dropped when another one is shown or a run starts', async () => {
  const m = mount();
  await m.pick('delete');
  assert.equal(m.one('confirm').hidden, false);
  const other = D.sampleAi(); other.workspace.active_id = 'c2';
  await m.push(other);
  assert.equal(m.one('confirm').hidden, true);
  await m.one('confirm-yes').click();
  assert.deepEqual(m.sent(), [], 'a question that is gone deletes nothing');
  // while a run goes on the answer rests (as the old button did)
  await m.push(D.sampleAi());
  await m.pick('delete');
  await m.push(D.sampleAi({ running: true }));
  assert.equal(m.one('confirm').hidden, false);
  assert.equal(m.one('confirm-yes').disabled, true);
  await m.one('confirm-yes').click();
  assert.deepEqual(m.sent(), []);
});

test('"…" menu: every entry rests while a run goes on or the workspace is not ready (canEdit), and a resting entry sends nothing', async () => {
  for (const ai of [D.sampleAi({ running: true }), D.sampleAi({ agent: { available: true, enabled: true, running: true, run_id: 'run-12345678' } }), (() => { const a = D.sampleAi(); a.workspace.ready = false; return a; })()]) {
    const m = mount({ ai });
    const list = await m.menu();
    assert.deepEqual(list.filter((e) => e.label).map((e) => [e.role, e.off]), [
      ['rename', true], ['assign', true], ['archive', true], ['copy-id', false],
      ['conversation-memory-toggle', true], ['clear', true], ['delete', true],
    ]);
    for (const role of ['rename', 'archive', 'conversation-memory-toggle', 'clear', 'delete']) await m.one(role).click();
    for (const option of m.role('assign-option')) { assert.equal(off(option), true); await option.click(); }
    assert.deepEqual(m.sent(), []);
    assert.equal(m.one('confirm').hidden, true);
    assert.equal(m.one('rename-form').hidden, true);
    assert.equal(m.one('title').attributes['aria-disabled'], 'true');
    assert.equal(m.one('title').attributes.title, '첫 대화', 'the tooltip does not offer what cannot be done');
    await m.one('title').click();
    assert.equal(m.one('rename-form').hidden, true, 'the title does not open its editor either');
  }
});

test('"…" menu: a conversation that is not in the list (a search hides it) has no 이름 바꾸기 and 보관; the others stay', async () => {
  const ai = D.sampleAi();
  ai.workspace.query = '다른 말';
  ai.workspace.conversations = ai.workspace.conversations.filter((c) => c.id !== 'c1');
  const m = mount({ ai });
  assert.equal(m.one('title').textContent, '새 대화');
  assert.equal(m.one('title').attributes['aria-disabled'], 'true');
  const list = await m.menu();
  assert.deepEqual(list.map((e) => e.role), ['assign', 'clear', 'separator', 'delete']);
  // no active conversation at all: no menu
  const none = D.sampleAi(); none.workspace.active_id = null;
  await m.push(none);
  assert.equal(m.one('conversation-menu-button').parent.hidden, true);
  assert.equal(m.one('conversation-menu').hidden, true, 'an open menu closes with its button');
});

test('"…" menu: a conversation of the new runtime has no 비우기 (its old button never woke up)', async () => {
  const m = mount({ ai: v1Ai() });
  const list = await m.menu();
  assert.deepEqual(list.map((e) => e.role), [
    'rename', 'assign', 'archive', 'copy-id', 'conversation-files-open', 'conversation-snapshot-open',
    'conversation-search-open', 'conversation-summary-open', 'conversation-memory-toggle', 'separator', 'delete',
  ]);
  assert.equal(m.role('clear').length, 0);
  // the provider and model selects are for the old runtime only
  assert.equal(m.one('provider').parent.hidden, true);
});

// ---- rename in place --------------------------------------------------------------------------------------

test('rename in place: a click on the title opens the field with the name; Enter saves and the new name shows at once', async () => {
  const m = mount();
  await m.one('title').click();
  const input = m.one('title-input');
  assert.equal(m.one('rename-form').hidden, false);
  assert.equal(m.one('title').parent.hidden, true, 'the field stands where the title stood');
  assert.equal(input.value, '첫 대화');
  assert.equal(input.attributes.maxlength, '120');
  assert.equal(input.attributes['aria-label'], '대화 이름');
  assert.equal(m.doc.activeElement, input);
  input.value = '  새 이름  ';
  await m.one('rename-form').fire('submit');
  assert.deepEqual(m.sent(), [{ type: 'ai_rename_conversation', id: 'c1', title: '새 이름' }]);
  assert.equal(m.one('rename-form').hidden, true);
  assert.equal(m.one('title').textContent, '새 이름', 'shown before the state comes back');
  assert.equal(m.doc.activeElement, m.one('title'));
  const renamed = D.sampleAi(); renamed.workspace.conversations[0].title = '호스트가 다듬은 이름';
  await m.push(renamed);
  assert.equal(m.one('title').textContent, '호스트가 다듬은 이름', 'then the state decides');
});

test('rename in place: Escape drops the change; an empty name saves nothing; the same name sends nothing; a refused rename shows the old name', async () => {
  const m = mount();
  await m.one('title').click();
  m.one('title-input').value = '버릴 이름';
  await m.one('title-input').fire('keydown', { key: 'Escape' });
  assert.equal(m.one('rename-form').hidden, true);
  assert.equal(m.one('title').textContent, '첫 대화');
  assert.deepEqual(m.sent(), []);
  // an IME that is composing owns its Escape
  await m.one('title').click();
  await m.one('title-input').fire('keydown', { key: 'Escape', isComposing: true });
  assert.equal(m.one('rename-form').hidden, false);
  // empty: nothing is sent and the field stays
  m.one('title-input').value = '   ';
  await m.one('rename-form').fire('submit');
  assert.equal(m.one('rename-form').hidden, false);
  assert.deepEqual(m.sent(), []);
  // unchanged: closes without a command
  m.one('title-input').value = '첫 대화';
  await m.one('rename-form').fire('submit');
  assert.equal(m.one('rename-form').hidden, true);
  assert.deepEqual(m.sent(), []);

  const refused = mount({ reply: () => ({ ok: false, error: '이름을 바꾸지 못했습니다.', revision: 1 }) });
  await refused.one('title').click();
  refused.one('title-input').value = '안 되는 이름';
  await refused.one('rename-form').fire('submit');
  await flush();
  assert.equal(refused.one('title').textContent, '첫 대화');
  assert.match(refused.one('error').textContent, /이름을 바꾸지 못했습니다/);
});

test('rename in place: leaving the field saves a changed name and drops an empty one; the menu entry opens the same field', async () => {
  const m = mount();
  await m.pick('rename');
  assert.equal(m.one('rename-form').hidden, false);
  assert.equal(m.doc.activeElement, m.one('title-input'));
  m.one('title-input').value = '나가며 저장';
  await m.one('title-input').fire('blur');
  assert.deepEqual(m.sent(), [{ type: 'ai_rename_conversation', id: 'c1', title: '나가며 저장' }]);
  assert.equal(m.one('rename-form').hidden, true);
  m.clear();
  await m.push(D.sampleAi());
  await m.one('title').click();
  m.one('title-input').value = '';
  await m.one('title-input').fire('blur');
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('rename-form').hidden, true);
  assert.equal(m.one('title').textContent, '첫 대화');
  // a blur that comes after the field closed does nothing
  await m.one('title-input').fire('blur');
  assert.deepEqual(m.sent(), []);
});

test('rename in place: the field closes when another conversation is shown or a run starts, and saves nothing', async () => {
  const m = mount();
  await m.one('title').click();
  m.one('title-input').value = '쓰다 만 이름';
  const other = D.sampleAi(); other.workspace.active_id = 'c2';
  await m.push(other);
  assert.equal(m.one('rename-form').hidden, true);
  assert.equal(m.one('title').textContent, '둘째');
  await m.one('title-input').fire('blur');
  assert.deepEqual(m.sent(), []);
  await m.one('title').click();
  assert.equal(m.one('title-input').value, '둘째');
  await m.push(D.sampleAi({ running: true, workspace: other.workspace }));
  assert.equal(m.one('rename-form').hidden, true);
  assert.deepEqual(m.sent(), []);
});

// ---- empty screen -----------------------------------------------------------------------------------------

test('a conversation that has not begun has no header: the wordmark and nothing else above the composer', async () => {
  const cases = [
    ['a new conversation of an agent core', draftAi()],
    ['a conversation of the new runtime without a row', v1Ai({ last_row_id: null })],
  ];
  for (const [name, ai] of cases) {
    const m = mount({ ai });
    assert.equal(m.root.children[0].attributes['data-state'], 'empty', name);
    assert.equal(m.one('wordmark').hidden, false, name);
    assert.equal(m.one('wordmark').textContent, '나루');
    assert.equal(m.one('wordmark').attributes['aria-hidden'], 'true');
    assert.equal(m.one('title').parent.hidden, true, name);
    assert.equal(m.one('rename-form').hidden, true, name);
    assert.equal(m.one('archived-badge').hidden, true, name);
    assert.equal(m.one('conversation-menu-button').parent.hidden, true, name);
    assert.equal(m.one('send-to-panel').hidden, true, name);
    assert.equal(m.one('provider').parent.hidden, true, name);
    assert.ok(!D.text(m.root).includes('대화를 시작해 보세요'), name + ': the old hint is gone');
    assert.equal(m.one('empty').textContent, '');
    for (const el of m.role('session-empty')) assert.equal(el.textContent, '');
  }
});

test('the header appears with the first row or the first run of a conversation of the new runtime', async () => {
  const m = mount({ ai: v1Ai({ last_row_id: null }) });
  assert.equal(m.one('wordmark').hidden, false);
  await m.push(v1Ai({ last_row_id: null, status: 'running' }));
  assert.equal(m.one('wordmark').hidden, true);
  assert.equal(m.one('title').parent.hidden, false);
  assert.equal(m.one('title').textContent, '첫 대화');
  await m.push(v1Ai({ last_row_id: 30 }));
  assert.equal(m.root.children[0].attributes['data-state'], 'started');
  await m.push(v1Ai({ last_row_id: null }));
  assert.equal(m.root.children[0].attributes['data-state'], 'empty');
});

test('a conversation of the old runtime: empty without messages, and its provider and model selects stay in the header either way', async () => {
  const m = mount({ ai: D.sampleAi({ messages: [] }) });
  assert.equal(m.one('wordmark').hidden, false);
  assert.equal(m.one('title').parent.hidden, true);
  const head = m.one('chat-head');
  assert.equal(D.one(head, 'provider').parent.hidden, false, 'the selects are reachable on the empty screen');
  assert.equal(D.one(head, 'model').value, 'gpt-x');
  await m.push(D.sampleAi({ messages: [], running: true }));
  assert.equal(m.one('wordmark').hidden, true, 'a run has begun');
  await m.push(D.sampleAi());
  assert.equal(m.one('wordmark').hidden, true);
  assert.equal(D.one(m.one('chat-head'), 'provider').parent.hidden, false);
  const provider = m.one('provider'); provider.value = 'claude-code'; await provider.fire('change');
  assert.deepEqual(m.sent(), [{ type: 'ai_select', provider: 'claude-code', model: '' }]);
});

test('before the first state nothing of the header and no wordmark shows', () => {
  const m = mount({ ai: null });
  assert.equal(m.root.children[0].attributes['data-state'], 'loading');
  assert.equal(m.one('wordmark').hidden, true);
  assert.equal(m.one('title').parent.hidden, true);
  assert.equal(m.one('conversation-menu-button').parent.hidden, true);
  assert.equal(m.one('send-to-panel').hidden, true);
  assert.equal(m.one('new-conversation').disabled, true);
  assert.equal(m.one('list-filter').disabled, true);
  assert.equal(m.one('search-toggle').disabled, false, 'browser tabs are searchable before the workspace loads');
});

test('옆 패널로 보내기 opens the side panel of this window; a failure is said in the page', async () => {
  const m = mount();
  await m.one('send-to-panel').click();
  assert.deepEqual(m.chrome.log.panels, [{ windowId: 1 }]);
  assert.equal(m.one('frame-message').hidden, true);
  assert.deepEqual(m.sent(), []);
  const chrome = D.fakeChrome();
  chrome.sidePanel.open = async () => { throw new Error('no user gesture'); };
  const failed = mount({ chrome });
  await failed.one('send-to-panel').click();
  assert.equal(failed.one('frame-message').hidden, false);
  assert.equal(failed.one('frame-message').textContent, '옆 패널을 열지 못했습니다: no user gesture');
  assert.equal(failed.one('frame-message').attributes.role, 'alert');
});

// ---- sidebar ----------------------------------------------------------------------------------------------

test('sidebar: 새 대화 with the search and fold buttons, browser tabs, conversations, then 작업 · 루틴 · 설정', async () => {
  const m = mount();
  const side = m.one('sidebar');
  assert.equal(side.tagName, 'NAV');
  assert.deepEqual(side.children.map((c) => c.attributes['data-role'] || c.className), [
    'shell-side-top', 'search-box', 'browser-tabs', 'shell-section', 'list-status', 'restore-message',
    'conversation-list', 'ui-sidebar-foot shell-side-foot',
  ]);
  assert.deepEqual(side.children[0].children.map((c) => c.attributes['data-role']), ['new-conversation', 'search-toggle', 'sidebar-collapse']);
  const foot = side.children.at(-1);
  assert.deepEqual(foot.children.map((c) => c.attributes['data-role']), ['open-tasks', 'open-routines', 'open-settings-top']);
  assert.deepEqual(foot.children.map((c) => [iconsOf(c)[0], D.all(c, (e) => e.className === 'ui-row-label')[0].textContent]), [['list', '작업'], ['clock', '루틴'], ['gear', '설정']]);
  assert.equal(iconsOf(m.one('new-conversation'))[0], 'new-chat');
  assert.match(D.text(m.one('new-conversation')), /새 대화/);
  assert.equal(m.one('list-title').textContent, '대화');
  assert.equal(m.one('list-status').hidden, true);
  assert.equal(m.one('restore-message').hidden, true);
  assert.equal(m.one('restore-message').attributes.role, 'status');
  // rows: the title alone (no provider, no project), the one on the screen is the selected pill
  assert.deepEqual(rowIds(m), ['c1', 'c2']);
  const first = D.one(rowOf(m, 'c1'), 'select');
  assert.equal(D.text(rowOf(m, 'c1')), '첫 대화');
  assert.equal(D.text(rowOf(m, 'c2')), '둘째');
  assert.equal(first.tagName, 'BUTTON');
  assert.equal(first.attributes.title, '첫 대화');
  assert.equal(first.attributes['aria-current'], 'true');
  assert.match(first.className, /\bis-selected\b/);
  assert.equal(D.one(rowOf(m, 'c2'), 'select').attributes['aria-current'], 'false');
  assert.equal(D.one(rowOf(m, 'c2'), 'select').className, 'ui-row');
  // every button that shows only a picture says what it is
  for (const button of D.all(m.root, (e) => e.tagName === 'BUTTON' && /\bui-button--icon\b/.test(e.className))) {
    assert.ok(button.attributes['aria-label'], 'an icon button without a name: ' + button.attributes['data-role']);
  }
});

test('sidebar: a row selects its conversation; 새 대화 makes one in the project of the filter; both rest while a run goes on', async () => {
  const m = mount();
  await D.one(rowOf(m, 'c2'), 'select').click();
  await m.one('new-conversation').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_select_conversation', id: 'c2' }, { type: 'ai_new_conversation', project_id: null }]);
  assert.equal(m.one('new-conversation').attributes.title, '프로젝트 없이 새 대화 만들기');
  await m.push(D.sampleAi({ running: true }));
  assert.equal(m.one('new-conversation').disabled, true);
  assert.deepEqual(m.role('select').map((b) => b.disabled), [true, true]);
  await m.push(D.sampleAi());
  assert.deepEqual(m.role('select').map((b) => b.disabled), [false, false]);
  // rows keep their element while the list changes around them
  const kept = rowOf(m, 'c2');
  const more = D.sampleAi();
  more.workspace.conversations.unshift({ id: 'c0', title: '가장 새 대화', project_id: null, provider: 'openai-codex', model: 'm', archived: false, updated_at: 9 });
  await m.push(more);
  assert.deepEqual(rowIds(m), ['c0', 'c1', 'c2']);
  assert.equal(rowOf(m, 'c2'), kept);
});

test('sidebar: 작업, 루틴 and 설정 open their pages in a tab; 작업 carries the mark of a waiting approval', async () => {
  const m = mount({ ai: withTasks([]) });
  const tasks = m.one('open-tasks');
  const mark = D.one(tasks, 'tasks-attention');
  assert.equal(mark.hidden, true);
  assert.equal(mark.textContent, '승인 대기');
  await m.push(withTasks([], { approval: true }));
  assert.equal(mark.hidden, false);
  assert.equal(mark.parent.hidden, false, 'the end of the row that holds the mark shows');
  await tasks.click();
  await m.one('open-routines').click();
  await m.one('open-settings-top').click();
  assert.deepEqual(m.chrome.log.created.map((c) => c.url), ['chrome-extension://naru/tasks.html', 'chrome-extension://naru/routines.html', 'chrome-extension://naru/settings.html']);
  await m.push(withTasks([]));
  assert.equal(mark.hidden, true);
});

test('sidebar rows: a running session shows a spinner, a waiting one a dot; the conversation on the screen follows the page', async () => {
  const session = (id, status) => ({ conversation_id: id, title: 't', status, updated_at_ms: 5, provider: 'openai-codex', model: 'm' });
  const m = mount({ ai: withTasks([session('c1', 'idle'), session('c2', 'running')]) });
  const marks = (id) => [D.byRole(rowOf(m, id), 'row-running').length, D.byRole(rowOf(m, id), 'row-waiting').length];
  assert.deepEqual(marks('c1'), [0, 0]);
  assert.deepEqual(marks('c2'), [1, 0]);
  const spinner = D.one(rowOf(m, 'c2'), 'row-running');
  assert.equal(spinner.className, 'ui-spinner');
  assert.equal(spinner.attributes.role, 'status');
  assert.equal(spinner.attributes['aria-label'], '실행 중');
  await m.push(withTasks([session('c2', 'suspended')]));
  assert.deepEqual(marks('c2'), [0, 1]);
  const dot = D.one(rowOf(m, 'c2'), 'row-waiting');
  assert.equal(dot.className, 'ui-dot');
  assert.equal(dot.attributes['aria-label'], '확인 필요');
  await m.push(withTasks([session('c2', 'errored')]));
  assert.deepEqual(marks('c2'), [0, 0]);
  // runs of the old runtime: the newest state of a conversation wins, waiting before running
  const run = (id, status, n) => ({ run_id: 'run-' + n, conversation_id: id, title: 't', status, started_at_ms: n, tools: 0, writes: 0 });
  await m.push(withTasks([run('c2', 'completed', 1), run('c2', 'running', 2), run('c2', 'waiting_approval', 3)]));
  assert.deepEqual(marks('c2'), [0, 1]);
  assert.equal(D.one(rowOf(m, 'c2'), 'row-waiting').attributes['aria-label'], '승인 대기');

  // the conversation on the screen: what the page knows, whatever the task list says
  const live = (over) => { const ai = v1Ai(over); ai.tasks = { items: [session('c1', 'idle')], attention: {} }; return ai; };
  await m.push(live({ status: 'running' }));
  assert.deepEqual(marks('c1'), [1, 0]);
  await m.push(live({ status: 'suspended' }));
  assert.deepEqual(marks('c1'), [0, 1]);
  const stale = v1Ai({ status: 'idle' }); stale.tasks = { items: [session('c1', 'running')], attention: {} };
  await m.push(stale);
  assert.deepEqual(marks('c1'), [0, 0]);
  await m.push(D.sampleAi({ running: true }));
  assert.deepEqual(marks('c1'), [1, 0]);
  await m.push(D.sampleAi());
  assert.deepEqual(marks('c1'), [0, 0]);
});

// ---- filter menu ------------------------------------------------------------------------------------------

test('filter menu: 대화 / 보관함 and the project submenu; the title of the section says what is listed', async () => {
  const m = mount();
  const button = m.one('list-filter');
  assert.equal(button.attributes['aria-label'], '대화 거르기');
  assert.equal(button.attributes['data-active'], 'false');
  await button.click();
  const menu = m.one('list-filter-menu');
  assert.equal(menu.hidden, false);
  assert.deepEqual(entries(menu).map((e) => e.role), ['list-view-option', 'list-view-option', 'separator', 'list-project']);
  const views = () => m.role('list-view-option');
  assert.deepEqual(views().map((v) => [labelOf(v), v.attributes['data-value'], v.attributes['aria-checked'], v.attributes.role]),
    [['대화', 'normal', 'true', 'menuitemradio'], ['보관함', 'archived', 'false', 'menuitemradio']]);
  assert.equal(labelOf(m.one('list-project')), '프로젝트');
  assert.equal(metaOf(m.one('list-project')), '모두');
  assert.deepEqual(m.role('list-project-option').map((o) => [labelOf(o), o.attributes['aria-checked']]), [['모든 프로젝트', 'true'], ['연구', 'false']]);
  assert.equal(m.one('list-project-menu').attributes.role, 'menu');

  // 보관함
  await views()[1].click();
  assert.equal(m.one('list-filter-menu').hidden, true);
  assert.deepEqual(rowIds(m), ['c3']);
  assert.equal(m.one('list-title').textContent, '보관함');
  assert.equal(m.one('list-filter').attributes['data-active'], 'true');
  assert.deepEqual(views().map((v) => v.attributes['aria-checked']), ['false', 'true']);
  assert.deepEqual(m.sent(), [], 'a filter of the page: no command');
  // back, and one project
  await views()[0].click();
  await m.role('list-project-option')[1].click();
  assert.deepEqual(rowIds(m), ['c1']);
  assert.equal(m.one('list-title').textContent, '대화 · 연구');
  assert.equal(metaOf(m.one('list-project')), '연구');
  assert.deepEqual(m.role('list-project-option').map((o) => o.attributes['aria-checked']), ['false', 'true']);
  assert.equal(m.one('new-conversation').attributes.title, '선택한 프로젝트에 새 대화 만들기');
  await m.one('new-conversation').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_new_conversation', project_id: 'p1' }]);
  // both filters at once: nothing matches
  await views()[1].click();
  assert.deepEqual(rowIds(m), []);
  assert.equal(m.one('list-title').textContent, '보관함 · 연구');
  assert.equal(m.one('list-status').textContent, '보관된 대화가 없습니다.');
  assert.equal(m.one('list-status').hidden, false);
  // a project that is gone is no filter any more
  const gone = D.sampleAi(); gone.workspace.projects = [];
  await m.push(gone);
  assert.equal(m.one('list-title').textContent, '보관함');
  assert.deepEqual(rowIds(m), ['c3']);
});

test('filter menu: rests until the workspace is ready; a long project list gets a search field; an empty list says so', async () => {
  const ai = D.sampleAi();
  ai.workspace.ready = false;
  const m = mount({ ai });
  assert.equal(m.one('list-filter').disabled, true);
  await m.one('list-filter').click();
  assert.equal(m.one('list-filter-menu').hidden, true);
  assert.deepEqual(rowIds(m), []);
  assert.equal(m.one('list-status').hidden, true);
  const many = D.sampleAi();
  many.workspace.projects = Array.from({ length: 9 }, (_, i) => ({ id: `p${i + 1}`, name: `프로젝트 ${i + 1}`, instructions: '' }));
  many.workspace.conversations = [];
  await m.push(many);
  assert.equal(m.one('list-filter').disabled, false);
  assert.equal(D.one(m.one('list-project-menu'), 'menu-search').attributes.placeholder, '프로젝트 검색');
  assert.equal(m.one('list-status').textContent, '저장된 대화가 없습니다.');
  // an open menu closes when its button comes to rest
  await m.one('list-filter').click();
  assert.equal(m.one('list-filter-menu').hidden, false);
  await m.push(ai);
  assert.equal(m.one('list-filter-menu').hidden, true);
});

// ---- search -----------------------------------------------------------------------------------------------

test('search: the field is folded away; its button unfolds it; typing searches after a pause, as before', async () => {
  const m = mount();
  const toggle = m.one('search-toggle');
  const box = m.one('search-box');
  const search = m.one('search');
  assert.equal(box.hidden, true);
  assert.equal(toggle.attributes['aria-expanded'], 'false');
  assert.equal(toggle.attributes['aria-label'], '탭 및 대화 검색');
  await toggle.click();
  assert.equal(box.hidden, false);
  assert.equal(toggle.attributes['aria-expanded'], 'true');
  assert.equal(toggle.attributes['aria-label'], '탭 및 대화 검색 닫기');
  assert.equal(m.doc.activeElement, search);
  assert.equal(search.attributes.type, 'search');
  assert.equal(search.attributes.maxlength, '200');
  search.value = '회의'; await search.fire('input');
  search.value = '회의록'; await search.fire('input');
  assert.deepEqual(m.sent(), []);
  assert.equal(m.win.timers.length, 1, 'debounced to one timer');
  m.win.runTimers(); await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_search_conversations', query: '회의록' }]);
  assert.equal(m.one('list-status').textContent, '대화를 검색하는 중입니다.');
  assert.deepEqual(rowIds(m), [], 'the rows of the search before are not shown as its answer');
  const answered = D.sampleAi(); answered.workspace.query = '회의록'; answered.workspace.conversations = [];
  await m.push(answered);
  assert.equal(m.one('list-status').textContent, '검색에 일치하는 대화가 없습니다.');
  assert.equal(search.value, '회의록');
  // an IME that is composing does not search until it is done
  m.clear();
  await search.fire('compositionstart');
  search.value = '회의록ㅎ'; await search.fire('input');
  assert.equal(m.win.timers.length, 0);
  search.value = '회의록 한'; await search.fire('compositionend');
  m.win.runTimers(); await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_search_conversations', query: '회의록 한' }]);
});

test('search: folding the field away ends the search at once; Escape in the field does the same', async () => {
  const m = mount();
  await m.one('search-toggle').click();
  const search = m.one('search');
  search.value = '감귤'; await search.fire('input');
  m.win.runTimers(); await flush();
  const found = D.sampleAi(); found.workspace.query = '감귤'; found.workspace.conversations = found.workspace.conversations.slice(0, 1);
  await m.push(found);
  m.clear();
  await m.one('search-toggle').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_search_conversations', query: '' }]);
  assert.equal(m.one('search-box').hidden, true, 'hidden before the state comes back');
  assert.equal(search.value, '');
  assert.equal(m.one('search-toggle').attributes['aria-expanded'], 'false');
  assert.equal(m.doc.activeElement, m.one('search-toggle'));
  await m.push(D.sampleAi());
  assert.equal(m.one('search-box').hidden, true);
  assert.deepEqual(rowIds(m), ['c1', 'c2']);
  // Escape; with nothing searched no command is needed
  m.clear();
  await m.one('search-toggle').click();
  await search.fire('keydown', { key: 'Escape', isComposing: true });
  assert.equal(m.one('search-box').hidden, false);
  await search.fire('keydown', { key: 'Escape' });
  assert.equal(m.one('search-box').hidden, true);
  assert.deepEqual(m.sent(), []);
  // a pause that has not run out yet is dropped with the field
  await m.one('search-toggle').click();
  search.value = '쓰다 만'; await search.fire('input');
  await m.one('search-toggle').click();
  assert.equal(m.win.timers.length, 0);
  assert.deepEqual(m.sent(), []);
});

test('search: a search that is going on shows its field without a click, and a refused end brings it back', async () => {
  const ai = D.sampleAi(); ai.workspace.query = '감귤';
  const m = mount({ ai, reply: (cmd) => (cmd.type === 'ai_search_conversations' ? { ok: false, error: '검색을 끝내지 못했습니다.', revision: 1 } : { ok: true, revision: 1 }) });
  assert.equal(m.one('search-box').hidden, false);
  assert.equal(m.one('search').value, '감귤');
  assert.equal(m.one('search-toggle').attributes['aria-expanded'], 'true');
  await m.one('search-toggle').click();
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_search_conversations', query: '' }]);
  assert.equal(m.one('search-box').hidden, false, 'the search still goes on: its field is shown');
  assert.equal(m.one('search').value, '감귤');
});

// ---- folding the sidebar away -----------------------------------------------------------------------------

test('folding: the button of the sidebar folds it away and remembers; the button of the header brings it back', async () => {
  const store = storage();
  const m = mount({ store });
  const shell = m.root.children[0];
  assert.equal(shell.attributes['data-role'], 'shell');
  assert.equal(shell.attributes['data-sidebar'], 'open');
  assert.equal(shell.attributes['data-overlay'], 'closed');
  assert.equal(m.one('sidebar-open').attributes['aria-expanded'], 'true');
  assert.equal(m.one('sidebar-collapse').attributes['aria-label'], '사이드바 접기');
  assert.equal(m.one('sidebar-open').attributes['aria-label'], '사이드바 열기');
  await m.one('sidebar-collapse').click();
  assert.equal(shell.attributes['data-sidebar'], 'collapsed');
  assert.equal(store.data.get(F.SIDEBAR_KEY), 'collapsed');
  assert.equal(m.one('sidebar-open').attributes['aria-expanded'], 'false');
  assert.equal(m.doc.activeElement, m.one('sidebar-open'));
  await m.one('sidebar-open').click();
  assert.equal(shell.attributes['data-sidebar'], 'open');
  assert.equal(store.data.get(F.SIDEBAR_KEY), 'open');
  assert.equal(m.doc.activeElement, m.one('new-conversation'));
  assert.equal(shell.attributes['data-overlay'], 'closed', 'a wide window never lays the sidebar over the content');
  assert.equal(F.SIDEBAR_KEY, 'naru.sidebar');
});

test('folding: the page starts with what was remembered, and works when the storage throws or is missing', async () => {
  const folded = mount({ store: storage({ 'naru.sidebar': 'collapsed' }) });
  assert.equal(folded.root.children[0].attributes['data-sidebar'], 'collapsed');
  assert.equal(folded.one('sidebar-open').attributes['aria-expanded'], 'false');
  assert.equal(mount({ store: storage({ 'naru.sidebar': 'open' }) }).root.children[0].attributes['data-sidebar'], 'open');
  assert.equal(mount({ store: storage({ 'naru.sidebar': 'something else' }) }).root.children[0].attributes['data-sidebar'], 'open');
  for (const store of [storage({ 'naru.sidebar': 'collapsed' }, true), undefined]) {
    const m = mount({ store });
    const shell = m.root.children[0];
    assert.equal(shell.attributes['data-sidebar'], 'open');
    await m.one('sidebar-collapse').click();
    assert.equal(shell.attributes['data-sidebar'], 'collapsed', 'the choice lasts for this page');
    await m.one('sidebar-open').click();
    assert.equal(shell.attributes['data-sidebar'], 'open');
    assert.equal(m.one('title').textContent, '첫 대화');
  }
});

// ---- narrow window ------------------------------------------------------------------------------------------

test('narrow window: the button of the header lays the sidebar over the content; nothing is remembered', async () => {
  const store = storage();
  const m = mount({ store, narrow: true });
  const shell = m.root.children[0];
  assert.equal(shell.attributes['data-overlay'], 'closed');
  assert.equal(m.one('sidebar-open').attributes['aria-expanded'], 'false', 'the sidebar is not on the screen of a narrow window');
  assert.equal(m.one('chat').inert, false);
  await m.one('sidebar-open').click();
  assert.equal(shell.attributes['data-overlay'], 'open');
  assert.equal(shell.attributes['data-sidebar'], 'open');
  assert.equal(m.one('sidebar-open').attributes['aria-expanded'], 'true');
  assert.equal(m.doc.activeElement, m.one('new-conversation'));
  assert.equal(store.data.has(F.SIDEBAR_KEY), false);
  assert.equal(m.one('chat').inert, true, 'the content under the sidebar rests');
  // its own button closes it, and does not fold the sidebar of a wide window away
  await m.one('sidebar-collapse').click();
  assert.equal(shell.attributes['data-overlay'], 'closed');
  assert.equal(m.one('chat').inert, false);
  assert.equal(shell.attributes['data-sidebar'], 'open');
  assert.equal(store.data.has(F.SIDEBAR_KEY), false);
  assert.equal(m.doc.activeElement, m.one('sidebar-open'));
  // the veil behind it
  await m.one('sidebar-open').click();
  await m.one('sidebar-scrim').click();
  assert.equal(shell.attributes['data-overlay'], 'closed');
  // Escape, unless a menu took the key or is open
  await m.one('sidebar-open').click();
  await m.one('sidebar').fire('keydown', { key: 'Escape', defaultPrevented: true });
  assert.equal(shell.attributes['data-overlay'], 'open');
  await m.one('list-filter').click();
  await m.one('sidebar').fire('keydown', { key: 'Escape' });
  assert.equal(shell.attributes['data-overlay'], 'open', 'the key belongs to the open menu');
  await m.one('list-filter').click();
  await m.one('sidebar').fire('keydown', { key: 'Enter' });
  assert.equal(shell.attributes['data-overlay'], 'open');
  await m.one('sidebar').fire('keydown', { key: 'Escape' });
  assert.equal(shell.attributes['data-overlay'], 'closed');
});

test('narrow window: choosing a conversation or 새 대화 closes the sidebar; a refused command leaves it; a window that grows gets its sidebar back', async () => {
  const m = mount({ narrow: true });
  const shell = m.root.children[0];
  await m.one('sidebar-open').click();
  await D.one(rowOf(m, 'c2'), 'select').click();
  assert.equal(shell.attributes['data-overlay'], 'closed');
  await m.one('sidebar-open').click();
  await m.one('new-conversation').click();
  assert.equal(shell.attributes['data-overlay'], 'closed');
  assert.deepEqual(m.sent(), [{ type: 'ai_select_conversation', id: 'c2' }, { type: 'ai_new_conversation', project_id: null }]);

  const refused = mount({ narrow: true, reply: () => ({ ok: false, error: '안 됩니다', revision: 1 }) });
  await refused.one('sidebar-open').click();
  await D.one(rowOf(refused, 'c2'), 'select').click();
  assert.equal(refused.root.children[0].attributes['data-overlay'], 'open');

  await m.one('sidebar-open').click();
  assert.equal(shell.attributes['data-overlay'], 'open');
  m.media.matches = false;
  for (const fn of m.media.listeners) fn({ matches: false });
  assert.equal(shell.attributes['data-overlay'], 'closed');
  assert.equal(m.one('sidebar-open').attributes['aria-expanded'], 'true');
  assert.equal(F.NARROW_QUERY, '(max-width: 720px)');
});

// ---- the helpers and the page -----------------------------------------------------------------------------

test('started(): the rule of the composer for the new runtime, a message or a run for the old one', () => {
  const V = require(path.join(ext, 'ai-view.js'));
  const n = (raw) => V.normalizeAi(raw);
  assert.equal(F.started(n(D.sampleAi())), true);
  assert.equal(F.started(n(D.sampleAi({ messages: [] }))), false);
  assert.equal(F.started(n(D.sampleAi({ messages: [], running: true }))), true);
  assert.equal(F.started(n(D.sampleAi({ messages: [], agent: { available: true, enabled: true, running: true, run_id: 'run-12345678' } }))), true);
  assert.equal(F.started(n(v1Ai({ last_row_id: null }))), false);
  assert.equal(F.started(n(v1Ai({ last_row_id: null, status: 'suspended' }))), true);
  assert.equal(F.started(n(v1Ai({ last_row_id: 5 }))), true);
  assert.equal(F.started(n(draftAi())), false);
});

test('conversation.html loads the frame styles last and the frame script between the AI module and pages.js', () => {
  const html = fs.readFileSync(path.join(ext, 'conversation.html'), 'utf8');
  const styles = [...html.matchAll(/<link\b[^>]*href="([^"]+)"/g)].map((found) => found[1]);
  const scripts = [...html.matchAll(/<script\b[^>]*src="([^"]+)"/g)].map((found) => found[1]);
  assert.equal(styles[styles.length - 1], 'shell-frame.css');
  assert.ok(styles.indexOf('ui.css') < styles.indexOf('shell-frame.css'));
  const aiModule = scripts.indexOf('ai/index.js');
  assert.ok(aiModule >= 0 && aiModule < scripts.indexOf('shell-frame.js') && scripts.indexOf('shell-frame.js') < scripts.indexOf('pages.js'));
  assert.ok(aiModule < scripts.indexOf('sidebar-tabs.js') && scripts.indexOf('sidebar-tabs.js') < scripts.indexOf('shell-frame.js'));
  for (const needed of ['ui-icons.js', 'ui-menu.js', 'composer-tools.js']) assert.ok(scripts.indexOf(needed) < scripts.indexOf('shell-frame.js'), needed);
  for (const page of ['settings.html', 'newtab.html', 'tasks.html', 'routines.html']) {
    assert.ok(!fs.readFileSync(path.join(ext, page), 'utf8').includes('shell-frame'), page);
  }
  // the side panel gets started() from ai/index.js without loading the frame script or styles
  const panel = fs.readFileSync(path.join(ext, 'sidepanel.html'), 'utf8');
  assert.ok(!panel.includes('shell-frame.js') && !panel.includes('shell-frame.css'));
  // the old frame is gone from the old stylesheet, and the frame's own rules are not in it
  const old = fs.readFileSync(path.join(ext, 'ai-view.css'), 'utf8');
  for (const gone of ['.layout', '.topbar', '.side {', '.conversation-head', '.conversation-title']) assert.ok(!old.includes(gone), 'ai-view.css still has ' + gone);
  const frame = fs.readFileSync(path.join(ext, 'shell-frame.css'), 'utf8');
  assert.match(frame, /@media \(max-width: 720px\)/);
  assert.ok(!/innerHTML|outerHTML|insertAdjacentHTML/.test(fs.readFileSync(path.join(ext, 'shell-frame.js'), 'utf8')));
});

test('sidebar: 새 대화 makes no second empty conversation; it does where the one shown has begun or belongs to another project', async () => {
  const m = mount();
  // The filter is "all projects": a new conversation is made without a project.
  const loose = (ai) => { ai.workspace.conversations[0].project_id = null; return ai; };
  // the conversation shown is empty (new runtime: no row yet, nothing running)
  await m.push(loose(v1Ai({ last_row_id: null })));
  m.api.commands.length = 0;
  await m.one('new-conversation').click();
  assert.deepEqual(m.sent(), [], 'the empty conversation is the new one');
  // the old runtime: no message, nothing running
  await m.push(loose(D.sampleAi({ messages: [] })));
  await m.one('new-conversation').click();
  assert.deepEqual(m.sent(), []);
  // an empty one of a project is not the one a press without a project asks for
  await m.push(v1Ai({ last_row_id: null }));
  await m.one('new-conversation').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_new_conversation', project_id: null }]);
  m.api.commands.length = 0;
  // one that has begun: a new one is made
  await m.push(loose(v1Ai({ last_row_id: 10 })));
  await m.one('new-conversation').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_new_conversation', project_id: null }]);
  // an empty one that is put away is not where the user writes next
  m.api.commands.length = 0;
  const away = loose(v1Ai({ last_row_id: null }));
  away.workspace.conversations[0].archived = true;
  await m.push(away);
  await m.one('new-conversation').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_new_conversation', project_id: null }]);
});

// ---- the conversations of routine runs stay out of the list (docs/CEF_R10_ROUTINES.md 6.1) -------------------

test('sidebar: the conversation of a routine run is listed only while it is shown or when a search found it', () => {
  const withRuns = (over = {}) => {
    const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } });
    ai.workspace.conversations = [
      { id: 'c1', title: '첫 대화', project_id: null, provider: 'openai-codex', model: 'gpt-x', archived: false, updated_at: 3 },
      { id: 'h1', title: '아침 뉴스', project_id: null, provider: 'openai-codex', model: 'gpt-x', archived: false, updated_at: 2, routine_home: 'r1' },
      { id: 'x1', title: '아침 뉴스', project_id: null, provider: 'openai-codex', model: 'gpt-x', archived: false, updated_at: 1, routine_run: 'r1' },
    ];
    ai.workspace.project_id = null;
    Object.assign(ai.workspace, over);
    return ai;
  };
  const titles = (m) => D.byRole(m.root, 'conversation-list')[0].children.length;
  assert.equal(titles(mount({ ai: withRuns({ active_id: 'c1' }) })), 2, 'the run is not listed');
  assert.equal(titles(mount({ ai: withRuns({ active_id: 'x1' }) })), 3, 'the run that is shown is listed');
  assert.equal(titles(mount({ ai: withRuns({ active_id: 'c1', query: '뉴스' }) })), 3, 'a search lists what it found');
});

test('framed conversation hides duplicate browser-tabs and collapses sidebar even when storage exists', async () => {
  for (const [storeInit, expectedSidebar] of [[{}, 'collapsed'], [{ 'naru.sidebar': 'open' }, 'open']]) {
    const doc = D.makeDoc();
    const win = { ...D.fakeWin(), fetch() {}, location: { protocol: 'chrome-extension:' }, localStorage: storage(storeInit) };
    const api = D.fakeApi();
    const wrappedApi = Object.assign(
      (method, urlPath) => (urlPath === '/v1/frame' ? Promise.resolve({ ok: true, json: { framed: true } }) : api(method, urlPath)),
      api
    );
    P.PAGES.conversation({ doc, win, chrome: D.fakeChrome(), api: wrappedApi });
    await flush();
    assert.equal(D.one(doc.app, 'browser-tabs').hidden, true);
    assert.equal(doc.app.children[0].getAttribute('data-sidebar'), expectedSidebar);
  }
});
