'use strict';
// Permission mode and final confirmation of the composer, approval / confirmation / question cards
// (docs/CEF_R4_PERMISSIONS.md, docs/ASIDE_CHAT_VIEW.md 10, docs/CEF_UI_OVERHAUL.md 6.1 and 6.5).
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const V = require(path.join(ext, 'ai-view.js'));
const C = require(path.join(ext, 'session-cards.js'));

// ---- fixtures -------------------------------------------------------------------------------------------------

const QUESTIONS = [
  { question: '어느 색이 좋아요?', header: '색', multiple: false, options: [{ label: '빨강', description: '따뜻한 색' }, { label: '파랑', description: '' }] },
  { question: '무엇을 더할까요?', header: '추가', multiple: true, options: [{ label: 'A', description: '' }, { label: 'B', description: '' }, { label: 'C', description: '' }] },
];

function rowsFor(toolName, args) {
  return [
    { id: 10, role: 'turn-lifecycle', timestamp: 1000, event: 'start', turnId: 't1', runId: 'r' },
    { id: 20, role: 'user', timestamp: 1001, content: [{ type: 'text', text: '시작' }] },
    { id: 30, role: 'assistant', timestamp: 2000, content: [{ type: 'thinking', thinking: '**생각**' }, { type: 'toolCall', id: 'k1', name: toolName, arguments: args }], stopReason: 'toolUse' },
  ];
}
const ASK_ROWS = () => rowsFor('ask_user_question', { questions: QUESTIONS });
const WRITE_ROWS = () => rowsFor('write_file', { path: 'C:\\x\\a.txt', content: 'hi' });
const CONFIRM_ROWS = () => rowsFor('request_action_confirmation', { title: '메일 보내기', message: '김 과장에게 보냅니다' });

const ASK = { id: 's1', kind: 'ask-user-question', tool_call_id: 'k1', created_at_ms: 5000, questions: QUESTIONS };
const CONFIRM = { id: 's2', kind: 'action-confirmation', tool_call_id: 'k1', title: '메일 보내기', message: '김 과장에게 보냅니다', artifact: null };
const APPROVAL = (request, can = true) => ({ id: 's3', kind: 'approval', tool_call_id: 'k1', can_remember: can, request, created_at_ms: 5000 });

function v1Ai(rows, over = {}, extra = {}) {
  const ai = D.sampleAi({ messages: [], ...extra });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.session = { id: 'c1', status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: rows.length ? rows[rows.length - 1].id : 0, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null, ...over };
  return ai;
}
function draftAi(over = {}) {
  return D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' }, ...over });
}
const flush = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

function storage(initial = null, broken = false) {
  const data = { v: initial };
  return {
    data,
    getItem(key) { if (broken) throw new Error('blocked'); return key === C.FINAL_CONFIRM_KEY ? data.v : null; },
    setItem(key, value) { if (broken) throw new Error('blocked'); if (key === C.FINAL_CONFIRM_KEY) data.v = value; },
  };
}

function mount(name = 'conversation', { rows = [], store = null } = {}) {
  const state = { rows };
  const doc = D.makeDoc();
  const win = D.fakeWin();
  if (store) win.localStorage = store;
  const api = D.fakeApi((cmd) => {
    if (cmd.type === 'ai_session_rows') {
      const after = cmd.after === null ? -1 : cmd.after;
      return { ok: true, revision: 1, rows: state.rows.filter((r) => r.id > after), more: false };
    }
    return { ok: true, revision: 1 };
  });
  const chrome = D.fakeChrome();
  const clock = { t: Date.now() };
  P.PAGES[name]({ doc, win, chrome, api, now: () => clock.t });
  api.commands.length = 0;
  const m = { api, doc, win, chrome, root: doc.app, state, clock };
  // A card that has just appeared takes no "allow" and no "confirm" yet (C.GUARD_MS). `push` lets that time pass,
  // the way a person answers a card; `pushNow` stops at the moment the state arrives.
  m.pushNow = async (ai) => { api.push(ai); await flush(); };
  m.push = async (ai) => { await m.pushNow(ai); clock.t += C.GUARD_MS + 1; };
  m.sessionNow = async (rows2, over, extra) => { state.rows = rows2; await m.pushNow(v1Ai(rows2, over, extra)); };
  m.session = async (rows2, over, extra) => { state.rows = rows2; await m.push(v1Ai(rows2, over, extra)); };
  m.role = (role) => D.byRole(m.root, role);
  m.one = (role) => D.one(m.root, role);
  m.sent = () => api.commands.filter((c) => c.type !== 'ai_session_rows');
  m.type = async (value) => { const prompt = m.one('prompt'); prompt.value = value; await prompt.fire('input'); };
  m.enter = async (extra = {}) => m.one('prompt').fire('keydown', { key: 'Enter', shiftKey: false, ...extra });
  return m;
}
const optionLabels = (m) => m.role('question-option').map((e) => e.children[1].textContent);

// ---- permission mode ("+" menu) and final confirmation (tool row) -----------------------------------------------

const part = (item, cls) => { const found = D.all(item, (e) => e.className === cls)[0]; return found ? found.textContent : null; };
const labelOf = (item) => part(item, 'ui-menu-label');
const metaOf = (item) => part(item, 'ui-menu-meta');
const toolLabel = (button) => part(button, 'ui-tool-label');
// The "+" menu and its "권한" submenu, opened the way a press opens them.
const openPlus = async (m) => { if (m.one('attach-add-menu').hidden) await m.one('attach-add').click(); };
const openPerm = async (m) => { await openPlus(m); await m.one('perm-button').click(); };
const pickMode = async (m, index) => { await openPerm(m); await m.role('perm-mode')[index].click(); await flush(); };
const pickFinal = async (m, index) => { await m.one('perm-final-button').click(); await m.role('perm-final')[index].click(); await flush(); };

test('permission: the "권한" entry of the "+" menu shows the mode; its submenu lists the three modes and the way to the settings', async () => {
  const m = mount('conversation', { store: storage(null) });
  await m.session([], { permission_mode: 'guard' });
  assert.equal(m.one('perm-control').hidden, false);
  // the tool row: "+", the final-confirmation button, the project, the model, (the old cancel,) send
  const row = m.one('composer-tools');
  assert.deepEqual(row.children.map((c) => c.attributes['data-role'] || c.className),
    ['attach-add-control', 'perm-control', 'project-control', 'ui-spacer', 'model-control', 'cancel', 'send']);
  assert.equal(m.role('perm-button').length, 1, 'the old button is now an entry of the "+" menu');
  const entry = m.one('perm-button');
  assert.equal(entry.parent.parent, m.one('attach-add-menu'));
  assert.equal(labelOf(entry), '권한');
  assert.equal(metaOf(entry), '가드');
  assert.equal(entry.attributes['data-mode'], 'guard');
  assert.equal(entry.attributes['aria-haspopup'], 'menu');
  assert.equal(entry.attributes['aria-expanded'], 'false');
  assert.equal(m.one('perm-menu').hidden, true);
  await openPerm(m);
  assert.equal(m.one('attach-add-menu').hidden, false);
  assert.equal(m.one('perm-menu').hidden, false);
  assert.equal(m.one('perm-menu').attributes.role, 'menu');
  assert.equal(m.one('perm-button').attributes['aria-expanded'], 'true');
  const modes = m.role('perm-mode');
  assert.deepEqual(modes.map(labelOf), ['읽기 전용', '가드', '전체 접근']);
  assert.deepEqual(modes.map((e) => e.attributes['data-mode']), ['read-only', 'guard', 'full-access']);
  assert.deepEqual(modes.map((e) => e.attributes.title), [
    '이 작업의 폴더 안에서만 일하고 다른 폴더에는 접근하지 않습니다',
    '문서, 다운로드, 이 작업의 폴더에서 일하고 다른 폴더에 접근하기 전에 묻습니다',
    '이 컴퓨터 어디든 읽고 쓸 수 있습니다',
  ]);
  assert.deepEqual(modes.map((e) => e.attributes.role), ['menuitemradio', 'menuitemradio', 'menuitemradio']);
  assert.deepEqual(modes.map((e) => e.attributes['aria-checked']), ['false', 'true', 'false']);
  assert.equal(m.doc.activeElement, modes[1], 'the focus starts on the mode of now');
  // "전역 설정" opens the settings page at the access section
  assert.equal(labelOf(m.one('perm-global')), '전역 설정');
  await m.one('perm-global').click();
  await flush();
  assert.deepEqual(m.chrome.log.created, [{ url: 'chrome-extension://naru/settings.html#access' }]);
  assert.equal(m.one('attach-add-menu').hidden, true);
  assert.deepEqual(m.sent(), []);
});

test('final confirmation: a button of the tool row shows the choice; its menu has "먼저 묻기" and "확인 건너뛰기"', async () => {
  const m = mount('conversation', { store: storage(null) });
  await m.session([], { final_confirm: false });
  const button = m.one('perm-final-button');
  assert.equal(button.parent, m.one('perm-control'));
  assert.equal(toolLabel(button), '확인 건너뛰기');
  assert.equal(button.attributes['aria-label'], '최종 확인: 확인 건너뛰기');
  assert.equal(button.attributes.title, '확인을 묻지 않고 진행합니다');
  assert.equal(button.attributes['aria-haspopup'], 'menu');
  assert.equal(m.one('perm-final-menu').hidden, true);
  await button.click();
  assert.equal(m.one('perm-final-menu').hidden, false);
  const finals = m.role('perm-final');
  assert.deepEqual(finals.map(labelOf), ['먼저 묻기', '확인 건너뛰기']);
  assert.deepEqual(finals.map((e) => e.attributes['data-value']), ['ask', 'skip']);
  assert.deepEqual(finals.map((e) => e.attributes.title), ['보내기, 결제, 삭제, 제출 같은 행동 전에 묻습니다', '확인을 묻지 않고 진행합니다']);
  assert.deepEqual(finals.map((e) => e.attributes.role), ['menuitemradio', 'menuitemradio']);
  assert.deepEqual(finals.map((e) => e.attributes['aria-checked']), ['false', 'true']);
  await m.session([], { final_confirm: true });
  assert.equal(toolLabel(m.one('perm-final-button')), '먼저 묻기');
  assert.equal(m.one('perm-final-button').attributes['aria-label'], '최종 확인: 먼저 묻기');
  assert.deepEqual(m.role('perm-final').map((e) => e.attributes['aria-checked']), ['true', 'false']);
});

test('permission menu: keyboard (arrows into the submenu and back, Escape to the "+" button) and an outside press', async () => {
  const m = mount();
  await m.session([], {});
  const plus = m.one('attach-add');
  await plus.fire('keydown', { key: 'ArrowDown' });
  assert.equal(m.one('attach-add-menu').hidden, false);
  assert.equal(m.doc.activeElement, m.one('perm-button'), 'the first entry has the focus');
  await m.doc.activeElement.fire('keydown', { key: 'ArrowRight' });
  assert.equal(m.one('perm-menu').hidden, false);
  assert.equal(m.doc.activeElement.attributes['data-mode'], 'guard', 'focus starts on the current mode');
  await m.doc.activeElement.fire('keydown', { key: 'ArrowDown' });
  assert.equal(m.doc.activeElement.attributes['data-mode'], 'full-access');
  await m.doc.activeElement.fire('keydown', { key: 'End' });
  assert.equal(m.doc.activeElement, m.one('perm-global'));
  await m.doc.activeElement.fire('keydown', { key: 'ArrowDown' });
  assert.equal(m.doc.activeElement.attributes['data-mode'], 'read-only', 'wraps around');
  await m.doc.activeElement.fire('keydown', { key: 'Escape' });
  assert.equal(m.one('perm-menu').hidden, true);
  assert.equal(m.doc.activeElement, m.one('perm-button'), 'Escape closes the submenu only');
  assert.equal(m.one('attach-add-menu').hidden, false);
  await m.doc.activeElement.fire('keydown', { key: 'Escape' });
  assert.equal(m.one('attach-add-menu').hidden, true);
  assert.equal(m.doc.activeElement, plus);
  await plus.click();
  assert.equal(m.one('attach-add-menu').hidden, false);
  await m.doc.fire('pointerdown', { target: m.one('prompt') });
  assert.equal(m.one('attach-add-menu').hidden, true);
  await plus.click();
  await m.doc.fire('pointerdown', { target: m.role('perm-mode')[0] });
  assert.equal(m.one('attach-add-menu').hidden, false, 'a press inside keeps it open');
});

test('permission menu: picking a mode sends ai_session_set; the same mode sends nothing', async () => {
  const m = mount();
  await m.session([], { permission_mode: 'guard' });
  await pickMode(m, 1);
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('attach-add-menu').hidden, true);
  await pickMode(m, 0);
  assert.deepEqual(m.sent(), [{ type: 'ai_session_set', conversation_id: 'c1', permission_mode: 'read-only' }]);
  // the entry follows the state the core sends back
  await m.session([], { permission_mode: 'read-only' });
  assert.equal(metaOf(m.one('perm-button')), '읽기 전용');
  assert.deepEqual(m.role('perm-mode').map((e) => e.attributes['aria-checked']), ['true', 'false', 'false']);
});

test('full access: a confirmation dialog first (title, text, destructive "켜기", "취소"); only "켜기" sends', async () => {
  const m = mount();
  await m.session([], { permission_mode: 'guard' });
  assert.equal(m.one('perm-dialog-backdrop').hidden, true);
  assert.equal(m.one('perm-dialog-backdrop').parent, m.one('composer'), 'a fixed layer stands outside the composer box');
  await pickMode(m, 2);
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('attach-add-menu').hidden, true, 'the menu is closed before the dialog opens');
  assert.equal(m.one('perm-dialog-backdrop').hidden, false);
  const dialog = m.one('perm-dialog');
  assert.equal(dialog.attributes.role, 'dialog');
  assert.equal(dialog.attributes['aria-modal'], 'true');
  assert.equal(D.text(dialog).includes('전체 접근을 켤까요?'), true);
  assert.equal(D.text(dialog).includes('나루가 이 컴퓨터 어디서든 파일을 만들고 고치는 것을 묻지 않고 허용합니다.'), true);
  assert.equal(m.one('perm-dialog-confirm').textContent, '켜기');
  assert.match(m.one('perm-dialog-confirm').className, /is-danger/);
  assert.equal(m.one('perm-dialog-cancel').textContent, '취소');
  assert.equal(m.doc.activeElement, m.one('perm-dialog-cancel'), 'focus starts on the safe choice');
  assert.deepEqual(m.role('perm-mode').map((e) => e.attributes['aria-checked']), ['false', 'true', 'false'], 'the mark stays on the mode of now until the dialog is answered');
  // Tab stays inside, Escape cancels
  await dialog.fire('keydown', { key: 'Tab' });
  assert.equal(m.doc.activeElement, m.one('perm-dialog-confirm'));
  await dialog.fire('keydown', { key: 'Tab' });
  assert.equal(m.doc.activeElement, m.one('perm-dialog-cancel'));
  await dialog.fire('keydown', { key: 'Escape' });
  assert.equal(m.one('perm-dialog-backdrop').hidden, true);
  assert.equal(m.doc.activeElement, m.one('attach-add'), 'the focus goes back to the "+" button');
  assert.deepEqual(m.sent(), []);
  // cancel button
  await pickMode(m, 2);
  await m.one('perm-dialog-cancel').click();
  assert.deepEqual(m.sent(), []);
  // confirm
  await pickMode(m, 2);
  await m.one('perm-dialog-confirm').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_session_set', conversation_id: 'c1', permission_mode: 'full-access' }]);
  assert.equal(m.one('perm-dialog-backdrop').hidden, true);
});

test('final confirm: "먼저 묻기" / "확인 건너뛰기" send final_confirm and are remembered in localStorage', async () => {
  const store = storage(null);
  const m = mount('conversation', { store });
  await m.session([], { final_confirm: false });
  await pickFinal(m, 0);
  assert.deepEqual(m.sent(), [{ type: 'ai_session_set', conversation_id: 'c1', final_confirm: true }]);
  assert.equal(store.data.v, '1');
  assert.equal(m.one('perm-final-menu').hidden, true);
  m.api.commands.length = 0;
  await m.session([], { final_confirm: true });
  assert.equal(m.role('perm-final')[0].attributes['aria-checked'], 'true');
  await pickFinal(m, 1);
  assert.deepEqual(m.sent(), [{ type: 'ai_session_set', conversation_id: 'c1', final_confirm: false }]);
  assert.equal(store.data.v, '0');
});

test('a new conversation of an agent core starts with the final-confirm choice made last', async () => {
  // Nothing remembered, or no agent core: the command is what it always was.
  assert.deepEqual(V.newConversationCommand(draftAi(), D.fakeWin(), null), { type: 'ai_new_conversation', project_id: null });
  const asked = D.fakeWin(); asked.localStorage = storage('1');
  assert.deepEqual(V.newConversationCommand(D.sampleAi(), asked, 'p1'), { type: 'ai_new_conversation', project_id: 'p1' });
  assert.deepEqual(V.newConversationCommand(draftAi(), asked, 'p1'), { type: 'ai_new_conversation', project_id: 'p1', final_confirm: true });
  const skipped = D.fakeWin(); skipped.localStorage = storage('0');
  assert.deepEqual(V.newConversationCommand(draftAi(), skipped, undefined), { type: 'ai_new_conversation', project_id: null, final_confirm: false });
  const blocked = D.fakeWin(); blocked.localStorage = storage('1', true);
  assert.deepEqual(V.newConversationCommand(draftAi(), blocked, null), { type: 'ai_new_conversation', project_id: null });

  // The "새 대화" buttons send it.
  const store = storage('1');
  const m = mount('conversation', { store });
  await m.push(draftAi());
  await m.one('new-conversation').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_new_conversation', project_id: null, final_confirm: true }]);
  const side = mount('sidepanel', { store });
  await side.push(draftAi());
  await side.one('new-conversation').click();
  assert.deepEqual(side.sent(), [{ type: 'ai_new_conversation', project_id: null, final_confirm: true }]);
});

test('the permission choices rest while the run is running or waiting; an error from the core is shown in the notes', async () => {
  const m = mount();
  await m.session([], { status: 'running' });
  assert.equal(m.one('perm-button').attributes['aria-disabled'], 'true');
  assert.equal(m.one('perm-final-button').disabled, true);
  // a disabled entry does not open its submenu
  await openPerm(m);
  assert.equal(m.one('perm-menu').hidden, true);
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: ASK });
  assert.equal(m.one('perm-button').attributes['aria-disabled'], 'true');
  assert.equal(m.one('perm-final-button').disabled, true);
  await m.session([], { status: 'idle' });
  assert.equal(m.one('perm-button').attributes['aria-disabled'], undefined);
  assert.equal(m.one('perm-final-button').disabled, false);
  m.api.command = async (cmd) => { m.api.commands.push(cmd); return { ok: false, error: '실행 중에는 바꿀 수 없습니다.' }; };
  assert.equal(m.one('perm-control-error').hidden, true);
  await pickMode(m, 0);
  assert.equal(m.one('perm-control-error').hidden, false);
  assert.equal(m.one('perm-control-error').textContent, '실행 중에는 바꿀 수 없습니다.');
  assert.equal(m.one('perm-control-error').parent, m.one('composer-notes'));
});

test('new conversation: shows the account default; choices ride on the first ai_send only', async () => {
  const store = storage(null);
  const m = mount('conversation', { store });
  await m.push(draftAi({ agent_settings: { default_permission_mode: 'read-only' } }));
  assert.equal(m.one('perm-control').hidden, false);
  assert.equal(metaOf(m.one('perm-button')), '읽기 전용');
  // the legacy tool controls make way for it
  assert.equal(D.all(m.root, (e) => e.className === 'agent-controls')[0].hidden, true);
  // choose full access (with the dialog) and "먼저 묻기"; nothing is sent to the core yet
  await pickMode(m, 2);
  await m.one('perm-dialog-confirm').click();
  await pickFinal(m, 0);
  assert.deepEqual(m.sent(), []);
  assert.equal(metaOf(m.one('perm-button')), '전체 접근');
  assert.equal(m.one('perm-button').attributes['data-mode'], 'full-access');
  assert.equal(toolLabel(m.one('perm-final-button')), '먼저 묻기');
  assert.equal(store.data.v, '1');
  await m.type('안녕');
  await m.enter();
  assert.deepEqual(m.sent(), [{ type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '안녕', permission_mode: 'full-access', final_confirm: true, expected_active_id: 'c1' }]);
  // after the send the pending choice is gone; a later new conversation starts from the default again
  m.api.commands.length = 0;
  await m.push(draftAi({ agent_settings: { default_permission_mode: 'guard' } }));
  assert.equal(metaOf(m.one('perm-button')), '가드');
  await m.type('둘째');
  await m.enter();
  assert.deepEqual(m.sent(), [{ type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '둘째', final_confirm: true, expected_active_id: 'c1' }]);
});

test('new conversation: nothing chosen -> no permission_mode; final_confirm only when remembered; a broken storage means off', async () => {
  let m = mount('conversation', { store: storage(null) });
  await m.push(draftAi());
  await m.type('하나');
  await m.enter();
  assert.deepEqual(m.sent(), [{ type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '하나', expected_active_id: 'c1' }]);

  m = mount('conversation', { store: storage('1') });
  await m.push(draftAi());
  assert.equal(m.role('perm-final')[0].attributes['aria-checked'], 'true', 'the remembered choice is the default');
  assert.equal(toolLabel(m.one('perm-final-button')), '먼저 묻기');
  await m.type('둘');
  await m.enter();
  assert.deepEqual(m.sent(), [{ type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '둘', final_confirm: true, expected_active_id: 'c1' }]);

  m = mount('conversation', { store: storage('1', true) });
  await m.push(draftAi());
  assert.equal(m.role('perm-final')[1].attributes['aria-checked'], 'true');
  await pickFinal(m, 0); // writing throws: still works for this screen
  await m.type('셋');
  await m.enter();
  assert.deepEqual(m.sent(), [{ type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '셋', final_confirm: true, expected_active_id: 'c1' }]);

  m = mount('conversation'); // no localStorage at all
  await m.push(draftAi());
  assert.equal(m.role('perm-final')[1].attributes['aria-checked'], 'true');
});

test('old runtime: no permission choices, tool mode stays; a legacy conversation with messages never shows them', async () => {
  const m = mount('conversation');
  await m.push(D.sampleAi());
  assert.equal(m.one('perm-control').hidden, true);
  assert.equal(m.role('perm-button').length, 0, 'no "권한" entry');
  assert.equal(D.all(m.root, (e) => e.className === 'agent-controls')[0].hidden, false);
  await m.type('질문');
  await m.enter();
  assert.deepEqual(m.sent(), [{ type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '질문', expected_active_id: 'c1' }]);
  // agent core, but the conversation already has legacy messages
  await m.push(D.sampleAi({ agent_settings: { default_permission_mode: 'guard' } }));
  assert.equal(m.one('perm-control').hidden, true);
  assert.equal(m.role('perm-button').length, 0);
  assert.equal(V.normalizeAi({ agent_settings: { default_permission_mode: 'bogus' } }).agent_settings.default_permission_mode, 'guard');
  assert.equal('agent_settings' in V.normalizeAi({}), false);
  assert.equal(m.one('perm-final-menu').hidden, true);
});

for (const name of ['conversation', 'sidepanel']) {
  test(`${name}: the permission choices and the question card are part of the page`, async () => {
    const m = mount(name);
    await m.session(ASK_ROWS(), { status: 'suspended', suspension: ASK });
    assert.equal(m.one('perm-control').hidden, false);
    assert.equal(m.role('perm-button').length, 1);
    assert.equal(m.one('question-card').attributes.role, 'group');
  });
}

// ---- approval card -----------------------------------------------------------------------------------------

// The request line of the approval card as the parts it shows: [icon, action, target as shown, whole target].
const requestLine = (m) => {
  const line = m.one('approval-request');
  const target = m.role('approval-request-target')[0] || null;
  return [line.children[0].attributes['data-icon'], m.one('approval-request-action').textContent, target ? target.textContent : null, target ? target.attributes.title : null];
};

test('approval card of a tool: the arguments sit under the request line as text; a cut says so', async () => {
  const m = mount();
  const args = '{\n  "text": "<b>naru mcp echo</b>"\n}';
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension: { ...APPROVAL({ type: 'tool', name: 'mcp__s__echo', title: 's: echo', args }), id: 'a1' } });
  const block = m.one('approval-args');
  assert.equal(block.tagName, 'PRE');
  assert.equal(block.textContent, args, 'line breaks and markup stay as text');
  const card = m.one('approval-card');
  const order = card.children.map((c) => c.attributes['data-role']);
  assert.ok(order.indexOf('approval-args') === order.indexOf('approval-request') + 1);
  assert.equal(m.role('approval-args-truncated').length, 0);
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension: { ...APPROVAL({ type: 'tool', name: 'mcp__s__echo', title: 's: echo', args, args_truncated: true }), id: 'a2' } });
  assert.equal(m.one('approval-args-truncated').textContent, '인수가 길어 앞부분만 보입니다.');
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension: { ...APPROVAL({ type: 'tool', name: 'mcp__s__echo', title: 's: echo' }), id: 'a3' } });
  assert.equal(m.role('approval-args').length, 0);
});

test('approval card: replaces the input; title, request line per kind, options, remember checkbox, no timer', async () => {
  const m = mount();
  const timersBefore = m.win.timers.length;
  const cases = [
    [{ type: 'tool', name: 'mcp__x__y', title: '메모 쓰기', args: '{"a":1}' }, ['gear', '메모 쓰기', null, null]],
    [{ type: 'file', op: 'read', path: 'D:\\자료\\a.txt' }, ['eye', '읽기', 'D:\\자료\\a.txt', 'D:\\자료\\a.txt']],
    [{ type: 'file', op: 'write', path: 'D:\\자료\\b.txt' }, ['file', '쓰기', 'D:\\자료\\b.txt', 'D:\\자료\\b.txt']],
    [{ type: 'browser', action: 'read', url: 'https://a.example/' }, ['globe', '브라우저 읽기', 'https://a.example/', 'https://a.example/']],
    [{ type: 'browser', action: 'modify', url: 'https://a.example/' }, ['globe', '브라우저 조작', 'https://a.example/', 'https://a.example/']],
    [{ type: 'browser', action: 'download', url: 'https://a.example/f.zip' }, ['globe', '브라우저에서 내려받기', 'https://a.example/f.zip', 'https://a.example/f.zip']],
    [{ type: 'network', url: 'https://api.example/v1' }, ['globe', '네트워크 접근', 'https://api.example/v1', 'https://api.example/v1']],
    [{ type: 'mystery' }, ['warning', '알 수 없는 요청', null, null]],
  ];
  let n = 0;
  for (const [request, line] of cases) {
    await m.session(WRITE_ROWS(), { status: 'suspended', suspension: { ...APPROVAL(request), id: `s3-${(n += 1)}` } });
    assert.equal(m.one('approval-card-title').textContent, '나루가 이 동작을 하도록 허용할까요?');
    assert.deepEqual(requestLine(m), line);
  }
  assert.equal(m.role('approval-args').length, 0, 'only tool requests with arguments show the arguments block');
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension: { ...APPROVAL(cases[0][0]), id: 'again' } });
  assert.equal(m.one('approval-args').textContent, '{"a":1}');
  // numbered rows with the keys that answer them
  const options = m.role('approval-option');
  assert.deepEqual(options.map((e) => e.children.map((c) => D.text(c))), [['1.', '허용', 'Ctrl+↵'], ['2.', '거절', 'Esc']]);
  assert.deepEqual(options.map((e) => e.attributes['aria-keyshortcuts']), ['Control+Enter', 'Escape']);
  assert.deepEqual(options.map((e) => D.all(e, (c) => c.className === 'ui-kbd').length), [1, 1]);
  assert.equal(m.one('approval-remember-line').hidden, false);
  assert.equal(D.text(m.one('approval-remember-line')), '이 동작은 다시 묻지 않기');
  assert.equal(m.one('prompt').hidden, true, 'the input is replaced by the card');
  assert.equal(m.one('composer-field').hidden, true);
  // the card is inside the composer box, and the tool row stays below it
  assert.equal(m.one('suspension-cards').parent, m.one('composer-box'));
  assert.equal(m.one('composer-tools').hidden, false);
  assert.equal(m.one('composer-tools').parent, m.one('composer-box'));
  assert.equal(m.one('send').disabled, true, 'nothing can be sent from under an approval card');
  assert.equal(m.one('approval-card').attributes.role, 'dialog');
  assert.equal(m.doc.activeElement, m.one('approval-card'));
  // no timers, no countdown text
  assert.equal(m.win.timers.length, timersBefore);
  m.win.runTimers();
  assert.equal(/초|남음|만료/.test(D.text(m.one('suspension-cards'))), false);
  // gone: the input is back
  await m.session(WRITE_ROWS(), { status: 'running' });
  assert.equal(m.one('prompt').hidden, false);
  assert.equal(m.one('suspension-cards').hidden, true);
});

test('approval card: keyboard picks and runs; Ctrl+Enter allows, Esc denies; the response shape', async () => {
  const m = mount();
  const request = { type: 'file', op: 'write', path: 'C:\\x' };
  let n = 0;
  let sid = 's3';
  const open = async () => { sid = `s3-${(n += 1)}`; await m.session(WRITE_ROWS(), { status: 'suspended', suspension: { ...APPROVAL(request), id: sid } }); m.api.commands.length = 0; };
  const card = () => m.one('approval-card');
  await open();
  assert.deepEqual(m.role('approval-option').map((e) => e.attributes['aria-checked']), ['true', 'false']);
  await card().fire('keydown', { key: 'Enter' });
  assert.deepEqual(m.sent(), [{ type: 'ai_session_resolve', conversation_id: 'c1', suspension_id: sid, response: { verdict: 'allow', always: false } }]);
  await open();
  await card().fire('keydown', { key: 'ArrowDown' });
  assert.deepEqual(m.role('approval-option').map((e) => e.attributes['aria-checked']), ['false', 'true']);
  await card().fire('keydown', { key: 'ArrowUp' });
  assert.deepEqual(m.role('approval-option').map((e) => e.attributes['aria-checked']), ['true', 'false']);
  await card().fire('keydown', { key: 'ArrowDown' });
  await card().fire('keydown', { key: 'Enter' });
  assert.deepEqual(m.sent(), [{ type: 'ai_session_resolve', conversation_id: 'c1', suspension_id: sid, response: { verdict: 'deny', always: false } }]);
  await open();
  await card().fire('keydown', { key: 'ArrowDown' });
  await card().fire('keydown', { key: 'Enter', ctrlKey: true });
  assert.equal(m.sent()[0].response.verdict, 'allow', 'Ctrl+Enter is always "allow"');
  await open();
  await card().fire('keydown', { key: 'Escape' });
  assert.equal(m.sent()[0].response.verdict, 'deny');
  await open();
  await m.role('approval-option')[0].click();
  assert.equal(m.sent()[0].response.verdict, 'allow');
});

test('approval card: "이 동작은 다시 묻지 않기" sets always (allow and deny); hidden when it cannot be remembered', async () => {
  const m = mount();
  const request = { type: 'tool', name: 'write_file', title: 'write_file' };
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension: APPROVAL(request) });
  m.api.commands.length = 0;
  const box = m.one('approval-remember');
  box.checked = true;
  await box.fire('change');
  await m.one('approval-card').fire('keydown', { key: 'Enter', ctrlKey: true });
  assert.deepEqual(m.sent()[0].response, { verdict: 'allow', always: true });
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension: { ...APPROVAL(request), id: 's9' } });
  m.api.commands.length = 0;
  const box2 = m.one('approval-remember');
  box2.checked = true;
  await box2.fire('change');
  await m.one('approval-card').fire('keydown', { key: 'Escape' });
  assert.deepEqual(m.sent()[0].response, { verdict: 'deny', always: true });
  // can_remember false: the checkbox is hidden and always stays false
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension: { ...APPROVAL(request, false), id: 's10' } });
  assert.equal(m.one('approval-remember-line').hidden, true);
  m.api.commands.length = 0;
  await m.one('approval-card').fire('keydown', { key: 'Enter', ctrlKey: true });
  assert.deepEqual(m.sent()[0].response, { verdict: 'allow', always: false });
});

test('restored approval for an unavailable tool only offers refusal, including keyboard shortcuts', async () => {
  const m = mount();
  const suspension = { ...APPROVAL({ type: 'tool', name: 'write_file' }), can_allow: false };
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension });
  m.api.commands.length = 0;
  assert.deepEqual(m.role('approval-option').map((item) => item.attributes['data-verdict']), ['deny']);
  assert.equal(m.one('approval-remember-line').hidden, true);
  await m.one('approval-card').fire('keydown', { key: 'Enter', ctrlKey: true });
  assert.deepEqual(m.sent(), []);
  await m.one('approval-card').fire('keydown', { key: 'Escape' });
  assert.deepEqual(m.sent()[0].response, { verdict: 'deny', always: false });
});

test('approval card: a failed answer shows the core error and can be tried again; a double press sends once', async () => {
  const m = mount();
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension: APPROVAL({ type: 'network', url: 'https://x.example/' }) });
  m.api.commands.length = 0;
  let fail = true;
  m.api.command = async (cmd) => { m.api.commands.push(cmd); return fail ? { ok: false, error: '이미 처리되었습니다.' } : { ok: true, revision: 1 }; };
  await m.one('approval-card').fire('keydown', { key: 'Enter' });
  assert.equal(m.one('suspension-error').hidden, false);
  assert.equal(m.one('suspension-error').textContent, '이미 처리되었습니다.');
  fail = false;
  m.api.commands.length = 0;
  await Promise.all([m.one('approval-card').fire('keydown', { key: 'Enter' }), m.one('approval-card').fire('keydown', { key: 'Enter' })]);
  assert.equal(m.sent().filter((c) => c.type === 'ai_session_resolve').length, 1);
});

// ---- action confirmation card ------------------------------------------------------------------------------

test('confirmation card: above the input, header, title, message, hint, buttons; the input stays usable', async () => {
  const m = mount();
  await m.session(CONFIRM_ROWS(), { status: 'suspended', suspension: CONFIRM });
  assert.equal(m.one('confirm-eyebrow').textContent, '확인이 필요합니다');
  assert.equal(m.one('confirm-title').textContent, '메일 보내기');
  assert.equal(m.one('confirm-message').textContent, '김 과장에게 보냅니다');
  assert.equal(m.one('confirm-hint').textContent, '계획을 바꾸려면 아래에 답하세요. 지시를 보내는 것은 이 행동을 확인하는 것이 아닙니다.');
  assert.equal(m.one('confirm-cancel').textContent, '취소');
  assert.equal(m.one('confirm-ok').textContent, '확인');
  assert.equal(m.role('confirm-artifact').length, 0);
  // inside the composer box, right above the input (what is typed there is an instruction, not a confirmation)
  const box = m.one('composer-box');
  assert.equal(m.one('suspension-cards').parent, box);
  assert.ok(box.children.indexOf(m.one('suspension-cards')) < box.children.indexOf(m.one('composer-field')));
  assert.ok(box.children.indexOf(m.one('composer-field')) < box.children.indexOf(m.one('composer-tools')));
  assert.ok(m.one('composer-field').children.includes(m.one('prompt')));
  assert.equal(m.one('prompt').hidden, false);
  assert.equal(m.one('composer-tools').hidden, false);
  assert.equal(m.one('prompt').getAttribute('placeholder'), '이어서 지시하기');
  assert.equal(m.one('confirm-ok').attributes['aria-keyshortcuts'], 'Control+Enter');
});

test('confirmation card: a screenshot artifact is the session image; unknown types are shown as JSON', async () => {
  const m = mount();
  const shot = { type: 'screenshot', path: 'tmp/shot 1.png', alt: '보낼 메일', caption: '마지막 화면' };
  await m.session(CONFIRM_ROWS(), { status: 'suspended', suspension: { ...CONFIRM, artifact: shot } });
  const img = m.one('confirm-image');
  assert.equal(img.attributes.src, 'https://naru-api.localhost/v1/session-file?conversation=c1&path=tmp/shot%201.png');
  assert.equal(img.attributes.alt, '보낼 메일');
  assert.equal(m.one('confirm-caption').textContent, '마지막 화면');
  const draft = { type: 'mystery-draft', data: { to: 'a@b.c', subject: '안녕' } };
  await m.session(CONFIRM_ROWS(), { status: 'suspended', suspension: { ...CONFIRM, id: 's5', artifact: draft } });
  assert.equal(m.role('confirm-image').length, 0);
  const json = m.one('confirm-artifact');
  assert.equal(json.tagName, 'PRE');
  assert.deepEqual(JSON.parse(json.textContent), draft);
});

test('confirmation card: Confirm / Cancel / Ctrl+Enter; text in the input turns it into "지시 보내기" (cancel + instruction)', async () => {
  const m = mount();
  const open = async (id) => { await m.session(CONFIRM_ROWS(), { status: 'suspended', suspension: { ...CONFIRM, id } }); m.api.commands.length = 0; };
  await open('a1');
  await m.one('confirm-ok').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_session_resolve', conversation_id: 'c1', suspension_id: 'a1', response: { verdict: 'confirm' } }]);
  await open('a2');
  await m.one('confirm-cancel').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_session_resolve', conversation_id: 'c1', suspension_id: 'a2', response: { verdict: 'cancel' } }]);
  // Ctrl+Enter with an empty box confirms; Enter alone does nothing
  await open('a3');
  await m.enter();
  assert.deepEqual(m.sent(), []);
  await m.enter({ ctrlKey: true });
  assert.deepEqual(m.sent(), [{ type: 'ai_session_resolve', conversation_id: 'c1', suspension_id: 'a3', response: { verdict: 'confirm' } }]);
  // with text: the buttons change and nothing goes through ai_send
  await open('a4');
  await m.type('  대신 내일 보내세요  ');
  assert.equal(m.one('confirm-ok').textContent, '지시 보내기');
  assert.equal(D.text(m.one('send')), '지시 보내기');
  assert.equal(m.one('send').disabled, false);
  await m.enter();
  assert.deepEqual(m.sent(), [{ type: 'ai_session_resolve', conversation_id: 'c1', suspension_id: 'a4', response: { verdict: 'cancel', instruction: '대신 내일 보내세요' } }]);
  assert.equal(m.one('prompt').value, '');
  assert.equal(m.one('confirm-ok').textContent, '확인');
  // the card button does the same
  await open('a5');
  await m.type('멈춰');
  await m.one('confirm-ok').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_session_resolve', conversation_id: 'c1', suspension_id: 'a5', response: { verdict: 'cancel', instruction: '멈춰' } }]);
  // typed text then Cancel: plain cancel
  await open('a6');
  await m.type('메모');
  await m.one('confirm-cancel').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_session_resolve', conversation_id: 'c1', suspension_id: 'a6', response: { verdict: 'cancel' } }]);
});

// ---- question card -----------------------------------------------------------------------------------------

test('question card: one question at a time, "Q." head, counter, first option preselected, numbers, info balloon', async () => {
  const m = mount();
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: ASK });
  assert.equal(m.one('question-title').textContent, 'Q. 어느 색이 좋아요?');
  assert.equal(m.one('question-counter').textContent, '1/2');
  assert.deepEqual(m.role('question-option').map((e) => e.children[0].textContent), ['1.', '2.']);
  assert.deepEqual(optionLabels(m), ['빨강', '파랑']);
  assert.deepEqual(m.role('question-option').map((e) => e.attributes['aria-checked']), ['true', 'false']);
  assert.deepEqual(m.role('question-option').map((e) => e.attributes.role), ['radio', 'radio']);
  assert.equal(m.one('question-options').attributes.role, 'radiogroup');
  const info = m.role('question-info');
  assert.equal(info.length, 1, 'only options with a description get the info icon');
  assert.equal(info[0].attributes.title, '따뜻한 색');
  assert.equal(m.role('question-back').length, 0, 'no Back on the first question');
  assert.equal(m.one('question-cancel').textContent, '취소');
  assert.equal(m.one('question-primary').textContent, '다음');
  assert.equal(m.one('question-primary').disabled, false);
  assert.equal(m.one('prompt').getAttribute('placeholder'), '또는 이 질문의 답을 직접 쓰세요');
  assert.equal(m.doc.activeElement, m.role('question-option')[0]);
  assert.equal(m.one('prompt').hidden, false);
});

test('question card: Next, Back, Submit; multiple uses checkboxes; the response is {answers:[{header, answer}]}', async () => {
  const m = mount();
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: ASK });
  await m.role('question-option')[1].click(); // 파랑
  assert.deepEqual(m.role('question-option').map((e) => e.attributes['aria-checked']), ['false', 'true']);
  await m.one('question-primary').click();
  assert.equal(m.one('question-title').textContent, 'Q. 무엇을 더할까요?');
  assert.equal(m.one('question-counter').textContent, '2/2');
  assert.equal(m.one('question-primary').textContent, '제출');
  assert.equal(m.one('question-back').textContent, '뒤로');
  assert.deepEqual(m.role('question-option').map((e) => e.attributes.role), ['checkbox', 'checkbox', 'checkbox']);
  assert.deepEqual(m.role('question-option').map((e) => e.children[0].className), ['ui-choice-box is-on', 'ui-choice-box', 'ui-choice-box'], 'the first one is preselected, boxes replace the numbers');
  assert.deepEqual(m.role('question-option').map((e) => e.children[0].children.map((c) => c.attributes['data-icon'])), [['check'], [], []]);
  await m.role('question-option')[2].click(); // + C
  await m.role('question-option')[0].click(); // - A
  await m.role('question-option')[1].click(); // + B
  assert.deepEqual(m.role('question-option').map((e) => e.attributes['aria-checked']), ['false', 'true', 'true']);
  // back keeps the first answer's choice
  await m.one('question-back').click();
  assert.equal(m.one('question-title').textContent, 'Q. 어느 색이 좋아요?');
  assert.deepEqual(m.role('question-option').map((e) => e.attributes['aria-checked']), ['false', 'true']);
  await m.one('question-primary').click();
  assert.deepEqual(m.role('question-option').map((e) => e.attributes['aria-checked']), ['false', 'true', 'true'], 'multiple picks survive going back and forth');
  m.api.commands.length = 0;
  await m.one('question-primary').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_session_resolve', conversation_id: 'c1', suspension_id: 's1', response: { answers: [{ header: '색', answer: '파랑' }, { header: '추가', answer: 'B, C' }] } }]);
});

test('question card: typed text wins over the choice, a choice clears the text; custom answers carry "custom: "', async () => {
  const m = mount();
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: ASK });
  await m.type('초록색');
  assert.equal(D.text(m.one('send')), '다음');
  assert.equal(m.one('send').disabled, false);
  await m.role('question-option')[1].click();
  assert.equal(m.one('prompt').value, '', 'choosing clears the box');
  assert.equal(D.text(m.one('send')), '보내기');
  await m.type('초록색');
  m.api.commands.length = 0;
  await m.one('question-primary').click(); // text wins over the preselected choice
  assert.equal(m.one('question-title').textContent, 'Q. 무엇을 더할까요?');
  assert.equal(m.one('prompt').value, '', 'the box is emptied for the next question');
  await m.one('question-back').click();
  assert.equal(m.one('prompt').value, '초록색', 'going back brings the custom answer back');
  await m.one('question-primary').click();
  await m.type('땅콩, 잼');
  assert.equal(D.text(m.one('send')), '제출');
  await m.enter();
  assert.deepEqual(m.sent().filter((c) => c.type === 'ai_session_resolve').map((c) => c.response), [{ answers: [{ header: '색', answer: 'custom: 초록색' }, { header: '추가', answer: 'custom: 땅콩, 잼' }] }]);
  assert.equal(m.sent().some((c) => c.type === 'ai_send'), false, 'never a new message');
});

test('question card: Enter needs text (next / submit); empty Enter does nothing; a failed submit keeps the typed text', async () => {
  const m = mount();
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: ASK });
  m.api.commands.length = 0;
  await m.enter();
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('question-title').textContent, 'Q. 어느 색이 좋아요?');
  await m.type('보라');
  await m.enter();
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('question-title').textContent, 'Q. 무엇을 더할까요?');
  m.api.command = async (cmd) => { m.api.commands.push(cmd); return { ok: false, error: '실패했습니다.' }; };
  await m.type('치즈');
  await m.enter({ ctrlKey: true });
  assert.equal(m.sent().length, 1);
  assert.equal(m.one('prompt').value, '치즈', 'the text is not lost when the core refuses');
  assert.equal(m.one('suspension-error').textContent, '실패했습니다.');
});

test('question card: arrow keys move focus between the options', async () => {
  const m = mount();
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: ASK });
  const options = m.role('question-option');
  const list = m.one('question-options');
  await list.fire('keydown', { key: 'ArrowDown' });
  assert.equal(m.doc.activeElement, options[1]);
  await list.fire('keydown', { key: 'ArrowDown' });
  assert.equal(m.doc.activeElement, options[0], 'wraps around');
  await list.fire('keydown', { key: 'ArrowUp' });
  assert.equal(m.doc.activeElement, options[1]);
});

test('question card: placeholder "답을 쓰세요" for a single question without options; the primary needs text', async () => {
  const m = mount();
  const free = { ...ASK, id: 's7', questions: [{ question: '이름이 뭐예요?', header: '이름', options: [] }] };
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: free });
  assert.equal(m.one('prompt').getAttribute('placeholder'), '답을 쓰세요');
  assert.equal(m.role('question-options').length, 0);
  assert.equal(m.one('question-primary').textContent, '제출');
  assert.equal(m.one('question-primary').disabled, true);
  assert.equal(m.role('question-counter').length, 0);
  await m.type('나루');
  assert.equal(m.one('question-primary').disabled, false);
  m.api.commands.length = 0;
  await m.enter();
  assert.deepEqual(m.sent(), [{ type: 'ai_session_resolve', conversation_id: 'c1', suspension_id: 's7', response: { answers: [{ header: '이름', answer: 'custom: 나루' }] } }]);
  // several questions: the default wording again, even without options
  const two = { ...free, id: 's8', questions: [free.questions[0], QUESTIONS[0]] };
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: two });
  assert.equal(m.one('prompt').getAttribute('placeholder'), '또는 이 질문의 답을 직접 쓰세요');
});

test('question card: "취소" stops the whole run (ai_cancel), it does not resolve the question', async () => {
  const m = mount();
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: ASK });
  m.api.commands.length = 0;
  await m.one('question-cancel').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_cancel' }]);
});

// ---- draft, Stop and plain sends while a card waits ------------------------------------------------------------

test('a card keeps the draft aside, shows the note, and gives the draft back when it closes', async () => {
  const m = mount();
  await m.session([], { status: 'idle' });
  await m.type('쓰던 글');
  assert.equal(m.role('draft-note').length, 1);
  assert.equal(m.one('draft-note').hidden, true);
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: ASK });
  assert.equal(m.one('prompt').value, '');
  assert.equal(m.one('draft-note').hidden, false);
  assert.equal(m.one('draft-note').textContent, '쓰던 글은 보관했다가 이 카드가 닫히면 돌려놓습니다.');
  await m.type('답 쓰는 중');
  // a second card in a row does not overwrite the kept draft
  await m.session(CONFIRM_ROWS(), { status: 'suspended', suspension: CONFIRM });
  assert.equal(m.one('prompt').value, '');
  assert.equal(m.one('draft-note').hidden, false);
  await m.session(CONFIRM_ROWS(), { status: 'running' });
  assert.equal(m.one('prompt').value, '쓰던 글');
  assert.equal(m.one('draft-note').hidden, true);
  assert.equal(m.one('send').disabled, false, 'the send button follows the restored text');
  // no draft: no note
  await m.session([], { status: 'idle' });
  await m.one('prompt').fire('input');
  m.one('prompt').value = '';
  await m.one('prompt').fire('input');
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: { ...ASK, id: 'z' } });
  assert.equal(m.one('draft-note').hidden, true);
});

test('an approval card keeps the draft too, with the note inside the card area', async () => {
  const m = mount();
  await m.session([], {});
  await m.type('초안');
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension: APPROVAL({ type: 'network', url: 'https://x.example/' }) });
  assert.equal(m.one('draft-note').hidden, false);
  assert.equal(m.one('prompt').value, '');
  await m.session(WRITE_ROWS(), { status: 'running' });
  assert.equal(m.one('prompt').value, '초안');
});

test('while a question or confirmation waits there is no Stop button; a plain send never goes out as ai_send', async () => {
  const m = mount();
  for (const [rows, suspension] of [[ASK_ROWS(), ASK], [CONFIRM_ROWS(), CONFIRM]]) {
    // even if the core still says "running" the open card means no Stop
    await m.session(rows, { status: 'running', suspension });
    const send = m.one('send');
    assert.notEqual(D.text(send), '중지');
    assert.notEqual(send.getAttribute('data-mode'), 'stop');
    assert.equal(send.disabled, true, 'empty box: nothing to send');
    assert.equal(m.one('cancel').hidden, true);
    m.api.commands.length = 0;
    await m.one('composer').fire('submit');
    assert.deepEqual(m.sent(), []);
    await m.type('끼어들기');
    await m.one('composer').fire('submit');
    await m.enter();
    assert.equal(m.sent().some((c) => c.type === 'ai_send' || c.type === 'ai_cancel'), false);
  }
  // an approval waiting: nothing can be typed (hidden) and the Enter key sends nothing
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension: APPROVAL({ type: 'network', url: 'https://x.example/' }) });
  m.api.commands.length = 0;
  m.one('prompt').value = '몰래';
  await m.one('composer').fire('submit');
  assert.equal(m.sent().some((c) => c.type === 'ai_send'), false);
});

test('conversation view while waiting: process open and frozen, no running line, the tool line is the shimmering wait', async () => {
  const m = mount();
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: ASK });
  assert.equal(m.one('session-running').hidden, true);
  const fold = m.one('fold-toggle');
  assert.equal(fold.attributes['aria-expanded'], 'true');
  assert.equal(m.one('fold-label').textContent, '4초 동안 작업함', 'frozen at the wait start: 5000 - 1000');
  assert.equal(m.one('fold-label').className.includes('is-shimmer'), false);
  const line = m.one('tool-line');
  assert.equal(line.attributes['data-state'], 'suspended');
  assert.equal(m.one('line-title').textContent, '질문 준비 중');
  assert.equal(m.one('line-title').className.includes('is-shimmer'), true);
});

// ---- unit: shapes -------------------------------------------------------------------------------------------

test('normalizeSuspension: only an unresolved, known suspension becomes a card', () => {
  assert.equal(C.normalizeSuspension(null), null);
  assert.equal(C.normalizeSuspension({ suspension: { id: 'x', kind: 'nope' } }), null);
  assert.equal(C.normalizeSuspension({ suspension: { id: 'x', kind: 'approval', resolved_at_ms: 5, request: {} } }), null);
  assert.equal(C.normalizeSuspension({ suspension: { id: 'x', kind: 'ask-user-question', questions: [] } }), null);
  const ask = C.normalizeSuspension({ suspension: { id: 'x', kind: 'ask-user-question', questions: [{ question: '긴 질문입니다 아주 아주 아주 아주 아주 아주 길어요', options: [{ label: 'a' }] }] } });
  assert.equal(ask.questions[0].header.length, 29, 'a missing header falls back to the question start');
  assert.equal(ask.questions[0].options[0].description, '');
  assert.equal(C.normalizeSuspension({ suspension: { id: 'y', kind: 'approval', can_remember: 'yes', request: { type: 'tool' } } }).canRemember, false);
});

// ---- keys of the view while a card waits (docs/CEF_UI_OVERHAUL.md 6.5) -----------------------------------------

const resolved = (m) => m.sent().filter((c) => c.type === 'ai_session_resolve').map((c) => c.response);

test('approval card: Ctrl+Enter allows and Esc denies even when the card has lost the focus', async () => {
  const m = mount();
  let n = 0;
  const open = async () => { await m.session(WRITE_ROWS(), { status: 'suspended', suspension: { ...APPROVAL({ type: 'file', op: 'write', path: 'C:\\x' }), id: `v${(n += 1)}` } }); m.api.commands.length = 0; };
  await open();
  await m.doc.fire('keydown', { key: 'Enter', ctrlKey: true });
  assert.deepEqual(resolved(m), [{ verdict: 'allow', always: false }]);
  await open();
  await m.doc.fire('keydown', { key: 'Escape' });
  assert.deepEqual(resolved(m), [{ verdict: 'deny', always: false }]);
  // a key that comes from a control of the composer counts as well (the model button, say)
  await open();
  await m.doc.fire('keydown', { key: 'Escape', target: m.one('model-button') });
  assert.deepEqual(resolved(m), [{ verdict: 'deny', always: false }]);
  // the checkbox of the card is kept
  await open();
  const box = m.one('approval-remember');
  box.checked = true;
  await box.fire('change');
  await m.doc.fire('keydown', { key: 'Enter', metaKey: true });
  assert.deepEqual(resolved(m), [{ verdict: 'allow', always: true }]);
});

test('approval card: the keys of the view are left alone while a text is composed, a menu is open, or the key is not the view\'s', async () => {
  const m = mount();
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension: APPROVAL({ type: 'file', op: 'write', path: 'C:\\x' }) });
  m.api.commands.length = 0;
  const quiet = async (event, why) => { await m.doc.fire('keydown', event); assert.deepEqual(resolved(m), [], why); };
  await quiet({ key: 'Enter', ctrlKey: true, isComposing: true }, 'IME composition');
  await quiet({ key: 'Escape', keyCode: 229 }, 'IME key');
  await quiet({ key: 'Escape', defaultPrevented: true }, 'already handled');
  await quiet({ key: 'Escape', target: m.one('search') }, 'a text field of the page');
  await quiet({ key: 'Enter', ctrlKey: true, target: m.one('title-input') }, 'a text field of the page');
  await quiet({ key: 'Escape', target: m.one('new-conversation') }, 'a button outside the composer');
  await quiet({ key: 'Escape', target: m.one('approval-remember') }, 'inside the card: the card has its own handler');
  await quiet({ key: 'Enter' }, 'Enter alone belongs to the card with the focus');
  await quiet({ key: 'Enter', ctrlKey: true, shiftKey: true }, 'another chord');
  await quiet({ key: 'Escape', ctrlKey: true }, 'another chord');
  await quiet({ key: '1' }, 'number keys choose nothing');
  await quiet({ key: '2' }, 'number keys choose nothing');
  // a menu open anywhere in the page keeps Escape for itself
  const trigger = m.doc.createElement('button');
  m.doc.app.appendChild(trigger);
  const menu = require(path.join(ext, 'ui-menu.js')).create(m.doc, { trigger, items: [{ id: 'a', label: '가' }] });
  menu.mount(m.doc.app);
  menu.open();
  await quiet({ key: 'Escape' }, 'a menu is open');
  await quiet({ key: 'Enter', ctrlKey: true }, 'a menu is open');
  menu.close();
  await m.doc.fire('keydown', { key: 'Escape' });
  assert.deepEqual(resolved(m), [{ verdict: 'deny', always: false }]);
  // answered once: the same key again sends nothing more
  await m.doc.fire('keydown', { key: 'Escape' });
  assert.equal(resolved(m).length, 1);
});

test('confirmation card: Ctrl+Enter from the page confirms (or sends what is typed as instructions); Esc does nothing', async () => {
  const m = mount();
  const open = async (id) => { await m.session(CONFIRM_ROWS(), { status: 'suspended', suspension: { ...CONFIRM, id } }); m.api.commands.length = 0; };
  await open('k1');
  await m.doc.fire('keydown', { key: 'Escape' });
  await m.doc.fire('keydown', { key: 'Enter' });
  await m.doc.fire('keydown', { key: '1' });
  assert.deepEqual(resolved(m), []);
  await m.doc.fire('keydown', { key: 'Enter', ctrlKey: true });
  assert.deepEqual(resolved(m), [{ verdict: 'confirm' }]);
  await open('k2');
  await m.type('내일 보내세요');
  await m.doc.fire('keydown', { key: 'Enter', ctrlKey: true });
  assert.deepEqual(resolved(m), [{ verdict: 'cancel', instruction: '내일 보내세요' }], 'the same as a press on the button, which then reads "지시 보내기"');
  // the input has its own Enter handling: a key from it is not taken twice
  await open('k3');
  await m.doc.fire('keydown', { key: 'Enter', ctrlKey: true, target: m.one('prompt') });
  assert.deepEqual(resolved(m), []);
  await m.enter({ ctrlKey: true });
  assert.deepEqual(resolved(m), [{ verdict: 'confirm' }]);
});

test('question card: no key of the view answers it', async () => {
  const m = mount();
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: ASK });
  m.api.commands.length = 0;
  for (const event of [{ key: 'Enter', ctrlKey: true }, { key: 'Escape' }, { key: '1' }, { key: '2' }]) await m.doc.fire('keydown', event);
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('question-title').textContent, 'Q. 어느 색이 좋아요?');
  assert.deepEqual(m.role('question-option').map((e) => e.attributes['aria-checked']), ['true', 'false']);
});

test('no card: the keys of the view do nothing', async () => {
  const m = mount();
  await m.session([], { status: 'idle' });
  m.api.commands.length = 0;
  await m.doc.fire('keydown', { key: 'Enter', ctrlKey: true });
  await m.doc.fire('keydown', { key: 'Escape' });
  assert.deepEqual(m.sent(), []);
});

test('cards are drawn with the parts of the kit: title, request line, choice rows, quiet buttons', async () => {
  const m = mount();
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension: APPROVAL({ type: 'file', op: 'write', path: 'D:\\workspace\\NaruBrowser\\문서\\자료\\outside.txt' }) });
  assert.match(m.one('approval-card').className, /\bui-composer-card\b/);
  assert.match(m.one('approval-request').className, /\bui-request\b/);
  assert.equal(m.one('approval-request-target').textContent, 'D:\\…\\자료\\outside.txt', 'a long path is shortened in the middle');
  assert.equal(m.one('approval-request-target').attributes.title, 'D:\\workspace\\NaruBrowser\\문서\\자료\\outside.txt', 'and whole in its tooltip');
  assert.deepEqual(m.role('approval-option').map((e) => e.className), ['ui-choice', 'ui-choice']);
  await m.session(ASK_ROWS(), { status: 'suspended', suspension: ASK });
  assert.match(m.one('question-card').className, /\bui-composer-card\b/);
  assert.deepEqual(m.role('question-option').map((e) => e.className), ['ui-choice', 'ui-choice']);
  assert.deepEqual(m.role('question-option').map((e) => e.children[0].className), ['ui-choice-num', 'ui-choice-num']);
  // the description of a choice waits behind the mark at the end of its row
  const info = m.one('question-info');
  assert.equal(info.parent, m.role('question-option')[0]);
  assert.equal(info.attributes.role, 'img');
  assert.equal(info.attributes['aria-label'], '따뜻한 색');
  assert.equal(info.children[0].attributes['data-icon'], 'info');
  assert.match(m.one('question-primary').className, /ui-button--solid/);
  await m.session(CONFIRM_ROWS(), { status: 'suspended', suspension: { ...CONFIRM, artifact: { type: 'screenshot', path: 'tmp/a.png' } } });
  assert.match(m.one('confirm-card').className, /\bui-composer-card\b/);
  assert.match(m.one('confirm-ok').className, /ui-button--solid/);
  assert.match(m.one('confirm-cancel').className, /ui-button--outline/);
  assert.equal(m.one('confirm-image').className, 'confirm-shot');
});

// ---- a card that has just appeared (docs/CEF_UI_OVERHAUL.md 6.5) -------------------------------------------------
// The card takes the focus the moment it appears, in the place of the text that was being written. For
// C.GUARD_MS it takes no "allow" and no "confirm", so a key or a click that was on its way to that text
// allows nothing.

test('approval card: for a moment after it appears it takes no "allow" (Enter, Ctrl+Enter, a press, a key of the view); "deny" is taken at once', async () => {
  const m = mount();
  let n = 0;
  const open = async () => { await m.sessionNow(WRITE_ROWS(), { status: 'suspended', suspension: { ...APPROVAL({ type: 'file', op: 'write', path: 'C:\\x' }), id: `g${(n += 1)}` } }); m.api.commands.length = 0; };
  const card = () => m.one('approval-card');
  await open();
  assert.equal(m.doc.activeElement, card(), 'the card has the focus: the next key goes to it');
  assert.equal(m.role('approval-option')[0].attributes['aria-checked'], 'true', '"allow" is the row that Enter runs');
  await card().fire('keydown', { key: 'Enter' }); // the Enter that was meant for the text
  await card().fire('keydown', { key: 'Enter', ctrlKey: true });
  await m.role('approval-option')[0].click(); // the press that was meant for the text field
  await m.doc.fire('keydown', { key: 'Enter', ctrlKey: true });
  assert.deepEqual(resolved(m), [], 'nothing was allowed');
  // right before the time is over: still nothing
  m.clock.t += C.GUARD_MS - 1;
  await card().fire('keydown', { key: 'Enter' });
  assert.deepEqual(resolved(m), []);
  // after it
  m.clock.t += 1;
  await card().fire('keydown', { key: 'Enter' });
  assert.deepEqual(resolved(m), [{ verdict: 'allow', always: false }]);
  // "deny" needs no wait: by key, by the row, by the key of the view
  await open();
  await card().fire('keydown', { key: 'Escape' });
  assert.deepEqual(resolved(m), [{ verdict: 'deny', always: false }]);
  await open();
  await m.role('approval-option')[1].click();
  assert.deepEqual(resolved(m), [{ verdict: 'deny', always: false }]);
  await open();
  await m.doc.fire('keydown', { key: 'Escape' });
  assert.deepEqual(resolved(m), [{ verdict: 'deny', always: false }]);
  // the time starts again with every card
  await open();
  await card().fire('keydown', { key: 'Enter' });
  assert.deepEqual(resolved(m), []);
});

test('approval card: a held key answers nothing', async () => {
  const m = mount();
  await m.session(WRITE_ROWS(), { status: 'suspended', suspension: APPROVAL({ type: 'file', op: 'write', path: 'C:\\x' }) });
  m.api.commands.length = 0;
  const card = m.one('approval-card');
  assert.equal((await card.fire('keydown', { key: 'Enter', repeat: true })).prevented, true);
  await card.fire('keydown', { key: 'Enter', ctrlKey: true, repeat: true });
  await m.doc.fire('keydown', { key: 'Enter', ctrlKey: true, repeat: true });
  assert.deepEqual(resolved(m), []);
  await card.fire('keydown', { key: 'Enter' });
  assert.deepEqual(resolved(m), [{ verdict: 'allow', always: false }]);
});

test('confirmation card: for a moment after it appears "확인" is not taken (the button, Ctrl+Enter); "취소" and a typed instruction are', async () => {
  const m = mount();
  let n = 0;
  const open = async () => { await m.sessionNow(CONFIRM_ROWS(), { status: 'suspended', suspension: { ...CONFIRM, id: `f${(n += 1)}` } }); m.api.commands.length = 0; };
  await open();
  assert.equal(m.doc.activeElement, m.one('confirm-ok'), 'the button has the focus: Enter would press it');
  await m.one('confirm-ok').click();
  await m.one('confirm-card').fire('keydown', { key: 'Enter', ctrlKey: true });
  await m.doc.fire('keydown', { key: 'Enter', ctrlKey: true });
  await m.enter({ ctrlKey: true });
  assert.deepEqual(resolved(m), [], 'nothing was confirmed');
  m.clock.t += C.GUARD_MS;
  await m.one('confirm-ok').click();
  assert.deepEqual(resolved(m), [{ verdict: 'confirm' }]);
  // "취소" at once
  await open();
  await m.one('confirm-cancel').click();
  assert.deepEqual(resolved(m), [{ verdict: 'cancel' }]);
  // an instruction cancels the action: at once
  await open();
  await m.type('받는 사람을 바꿔 주세요');
  await m.one('confirm-ok').click();
  assert.deepEqual(resolved(m), [{ verdict: 'cancel', instruction: '받는 사람을 바꿔 주세요' }]);
  // a held Enter presses nothing, also after the time: the card stops it before the button gets its press
  await open();
  m.clock.t += C.GUARD_MS;
  const held = await m.one('confirm-card').fire('keydown', { key: 'Enter', repeat: true });
  assert.equal(held.prevented, true);
  await m.one('confirm-card').fire('keydown', { key: 'Enter', ctrlKey: true, repeat: true });
  await m.doc.fire('keydown', { key: 'Enter', ctrlKey: true, repeat: true });
  assert.deepEqual(resolved(m), []);
});

test('a card that waited while another conversation was shown takes its answer after the same moment', async () => {
  const m = mount();
  // the state arrives with a card that is not new to the core, but it is new on this screen
  await m.sessionNow(WRITE_ROWS(), { status: 'suspended', suspension: { ...APPROVAL({ type: 'file', op: 'write', path: 'C:\\x' }), created_at_ms: 1 } });
  m.api.commands.length = 0;
  await m.one('approval-card').fire('keydown', { key: 'Enter' });
  assert.deepEqual(resolved(m), []);
  m.clock.t += C.GUARD_MS;
  await m.one('approval-card').fire('keydown', { key: 'Enter' });
  assert.deepEqual(resolved(m), [{ verdict: 'allow', always: false }]);
});

// ---- S2 scoped browser tools & security regressions (Wave-3) ------------------------------------

test('maskUrl masks query parameters and URL fragments into ?*** and #***', () => {
  assert.equal(C.maskUrl('https://example.com/api?token=secret123'), 'https://example.com/api?***');
  assert.equal(C.maskUrl('https://example.com/docs#sensitive-anchor'), 'https://example.com/docs#***');
  assert.equal(C.maskUrl('https://example.com/login?token=abc#view'), 'https://example.com/login?***#***');
  assert.equal(C.maskUrl('https://example.com/plain/path'), 'https://example.com/plain/path');
  assert.equal(C.maskUrl(''), '');
  assert.equal(C.maskUrl(null), '');
});

test('approval card renders S2 naru_scoped_browser 8 tools with reading vs mutating distinctions', async () => {
  const m = mount();
  const cases = [
    { tool: 'list_tabs', action: '탭 목록 확인 (읽기)', mutating: 'false' },
    { tool: 'inspect_tab', action: '탭 내용 검사 (읽기)', mutating: 'false' },
    { tool: 'open_tab', action: '새 탭 열기 (변이)', mutating: 'true' },
    { tool: 'navigate', action: '탭 주소 이동 (변이)', mutating: 'true' },
    { tool: 'click', action: '페이지 요소 클릭 (변이)', mutating: 'true' },
    { tool: 'fill', action: '입력창 텍스트 입력 (변이)', mutating: 'true' },
    { tool: 'scroll', action: '페이지 스크롤 (변이)', mutating: 'true' },
    { tool: 'repl', action: '페이지 스크립트 실행 (변이)', mutating: 'true' },
  ];

  for (let i = 0; i < cases.length; i += 1) {
    const c = cases[i];
    await m.session(WRITE_ROWS(), {
      status: 'suspended',
      suspension: {
        ...APPROVAL({ type: 'tool', name: c.tool, url: 'https://test.local/page?key=secret#target' }),
        id: `s2-tool-${i}`,
      },
    });

    const card = m.one('approval-card');
    assert.equal(card.attributes['data-tool'], c.tool);
    assert.equal(card.attributes['data-mutating'], c.mutating);
    assert.equal(m.one('approval-request-action').textContent, c.action);
    const target = m.one('approval-request-target');
    assert.equal(target.textContent, 'https://test.local/page?***#***');
    assert.equal(target.attributes.title, 'https://test.local/page?***#***');
  }
});

test('approval card strictly neutralizes XSS payloads using pure textContent rendering', async () => {
  const m = mount();
  const xssUrl = 'https://malicious.org/<script>alert("xss")</script>?param=<img src=x onerror=alert(1)>#<svg/onload=alert(2)>';
  const xssTitle = '<b onmouseover=alert(1)>악성 제목</b>';
  const xssArgs = '{"payload": "<script>alert(document.cookie)</script>"}';

  await m.session(WRITE_ROWS(), {
    status: 'suspended',
    suspension: {
      ...APPROVAL({
        type: 'tool',
        name: 'navigate',
        title: xssTitle,
        url: xssUrl,
        args: xssArgs,
      }),
      id: 's2-xss',
    },
  });

  const card = m.one('approval-card');
  assert.equal(D.all(card, (e) => e.tagName.toLowerCase() === 'script').length, 0, 'no dynamic script elements rendered');
  assert.equal(D.all(card, (e) => e.tagName.toLowerCase() === 'img').length, 0, 'no unescaped img elements rendered');
  assert.equal(D.all(card, (e) => e.tagName.toLowerCase() === 'svg').length, 1, 'only standard icon SVG rendered in card');

  const target = m.one('approval-request-target');
  assert.equal(target.attributes.title, 'https://malicious.org/<script>alert("xss")</script>?***#***');
  assert.equal(m.one('approval-args').textContent, xssArgs);
});

test('approval card with expires_at_ms displays countdown and locks down allow on expiration', async () => {
  const m = mount();
  const now = m.clock.t;
  const futureExpires = now + 15000; // 15 seconds in future

  // 1. Active unexpired suspension
  await m.session(WRITE_ROWS(), {
    status: 'suspended',
    suspension: {
      ...APPROVAL({ type: 'tool', name: 'navigate', url: 'https://test.local/' }),
      id: 'exp-1',
      expires_at_ms: futureExpires,
    },
  });

  assert.equal(m.one('approval-card').attributes['data-expired'], undefined);
  assert.match(m.one('session-approval-expiry').textContent, /남은 승인 시간: 1[45]초/);
  assert.equal(m.role('approval-option').length, 2, 'both allow and deny options available when unexpired');

  // 2. Expired suspension
  const pastExpires = m.clock.t - 1000; // 1 second in past
  await m.session(WRITE_ROWS(), {
    status: 'suspended',
    suspension: {
      ...APPROVAL({ type: 'tool', name: 'navigate', url: 'https://test.local/' }),
      id: 'exp-2',
      expires_at_ms: pastExpires,
    },
  });

  const expiredCard = m.one('approval-card');
  assert.equal(expiredCard.attributes['data-expired'], 'true');
  assert.equal(m.one('approval-card-title').textContent, '승인 시간이 만료되었습니다.');
  assert.equal(m.one('session-approval-expiry').textContent, '승인 시간이 만료되었습니다.');
  const options = m.role('approval-option');
  assert.equal(options.length, 1, 'only deny option available when expired');
  assert.equal(options[0].attributes['data-verdict'], 'deny');

  // Attempting to allow via Ctrl+Enter does nothing
  m.api.commands.length = 0;
  await expiredCard.fire('keydown', { key: 'Enter', ctrlKey: true });
  assert.deepEqual(resolved(m), [], 'Ctrl+Enter cannot allow an expired card');

  // Esc denies
  await expiredCard.fire('keydown', { key: 'Escape' });
  assert.deepEqual(resolved(m), [{ verdict: 'deny', always: false }]);
});
