'use strict';
// The composer box of the conversation page and the side panel (docs/CEF_UI_OVERHAUL.md 6.1): its parts and
// their order, the tool row of the new runtime (model and project menus, the send button), the old runtime in
// the same box, and the helpers of composer-tools.js. The permission choices and the waiting cards are in
// session-cards.test.cjs, the chips and the "+" entries in session-attach.test.cjs.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const V = require(path.join(ext, 'ai-view.js'));
const T = require(path.join(ext, 'composer-tools.js'));
const M = require(path.join(ext, 'ui-menu.js'));

const flush = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

const ASK = { id: 's1', kind: 'ask-user-question', tool_call_id: 'k1', created_at_ms: 5000, questions: [{ question: '어느 쪽?', header: '쪽', multiple: false, options: [{ label: '가', description: '' }, { label: '나', description: '' }] }] };
const CONFIRM = { id: 's2', kind: 'action-confirmation', tool_call_id: 'k1', title: '메일 보내기', message: '보냅니다', artifact: null };
const APPROVAL = { id: 's3', kind: 'approval', tool_call_id: 'k1', can_remember: true, request: { type: 'file', op: 'write', path: 'D:\\a.txt' }, created_at_ms: 5000 };

function v1Ai(over = {}, extra = {}) {
  const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' }, ...extra });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.session = { id: 'c1', status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: null, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null, ...over };
  return ai;
}
const draftAi = (over = {}) => D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' }, ...over });

function mount(name = 'conversation', reply = () => ({ ok: true, revision: 1 })) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const chrome = D.fakeChrome();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, revision: 1, rows: [], more: false } : reply(cmd)));
  P.PAGES[name]({ doc, win, chrome, api });
  api.commands.length = 0;
  const m = { api, doc, win, chrome, root: doc.app };
  m.push = async (ai) => { api.push(ai); await flush(); };
  m.session = async (over, extra) => m.push(v1Ai(over, extra));
  m.role = (role) => D.byRole(m.root, role);
  m.one = (role) => D.one(m.root, role);
  m.sent = () => api.commands.filter((c) => !['ai_session_rows', 'ai_context_tabs', 'ai_context_selection'].includes(c.type));
  m.type = async (value) => { const prompt = m.one('prompt'); prompt.value = value; await prompt.fire('input'); };
  m.enter = () => m.one('prompt').fire('keydown', { key: 'Enter' });
  return m;
}

function selectedAi(id, session = {}) {
  const ai = v1Ai({ ...session, id });
  ai.workspace.active_id = id;
  ai.workspace.conversations[1].runtime = 'v1';
  if (id === null) delete ai.session;
  return ai;
}
const part = (el, cls) => { const found = D.all(el, (e) => e.className === cls)[0]; return found ? found.textContent : null; };
const labelOf = (item) => part(item, 'ui-menu-label');
const toolLabel = (button) => part(button, 'ui-tool-label');
const iconsOf = (el) => D.all(el, (e) => e.attributes['data-icon'] !== undefined).map((e) => e.attributes['data-icon']);
const rolesOf = (el) => el.children.map((c) => c.attributes['data-role'] || c.className);
// What the send button shows: its picture (or null), whether its words are for screen readers only, and its name.
const sendLook = (m) => {
  const send = m.one('send');
  const label = D.all(send, (e) => e.className.split(' ')[0] === 'composer-send-label')[0];
  return { icon: iconsOf(send)[0] || null, words: !label.className.includes('ui-sr-only'), text: label.textContent, name: send.attributes['aria-label'], mode: send.getAttribute('data-mode'), round: send.className.includes('is-round') };
};

// ---- the box ------------------------------------------------------------------------------------------------

for (const name of ['conversation', 'sidepanel']) {
  test(`${name}: the composer is one box (card, chips, input, notes, tool row); the form holds the notice, the box and the dialog`, async () => {
    const m = mount(name);
    await m.session({});
    const form = m.one('composer');
    assert.equal(form.tagName, 'FORM');
    assert.deepEqual(rolesOf(form), ['connect-hint', 'composer-box', 'perm-dialog-backdrop', 'queue-dialog-backdrop']);
    const box = m.one('composer-box');
    assert.match(box.className, /\bui-composer\b/);
    assert.deepEqual(rolesOf(box), ['suspension-cards', 'attach-area', 'composer-field', 'skill-menu', 'composer-notes', 'composer-tools']);
    assert.match(m.one('prompt').className, /\bui-composer-input\b/);
    assert.equal(m.one('prompt').tagName, 'TEXTAREA');
    assert.equal(form.attributes['data-runtime'], 'v1');
    assert.deepEqual(rolesOf(m.one('composer-tools')), ['attach-add-control', 'perm-control', 'project-control', 'ui-spacer', 'model-control', 'cancel', 'send']);
    // A bound panel uses the project of its parent conversation.
    assert.deepEqual(m.one('composer-tools').children.map((c) => c.hidden === true), [false, false, name === 'sidepanel', false, false, true, false]);
    assert.equal(m.one('composer-notes').children.every((c) => c.hidden === true), true, 'no note at rest');
    assert.equal(m.one('connect-hint').hidden, true);
  });
}

test('every button of the tool row that shows only an icon in a narrow box has a name', async () => {
  const m = mount('sidepanel');
  await m.session({});
  assert.equal(m.one('attach-add').attributes['aria-label'], '추가');
  assert.equal(m.one('perm-final-button').attributes['aria-label'], '최종 확인: 확인 건너뛰기');
  assert.equal(m.one('project-button').attributes['aria-label'], '프로젝트: 연구');
  assert.equal(m.one('model-button').attributes['aria-label'], '모델: GPT X');
  assert.equal(m.one('send').attributes['aria-label'], '보내기');
  for (const role of ['perm-final-button', 'project-button', 'model-button']) {
    const button = m.one(role);
    assert.equal(button.attributes.type, 'button', role);
    assert.equal(button.attributes['aria-haspopup'], 'menu', role);
    assert.match(button.className, /\bui-tool\b/, role);
    assert.equal(iconsOf(button).length, 2, role + ': its own icon and the chevron');
  }
});

test('placeholder: a new conversation, one that has started, the old runtime', async () => {
  const m = mount();
  await m.push(draftAi());
  assert.equal(m.one('prompt').getAttribute('placeholder'), '나루에게 일을 맡기거나 무엇이든 물어보세요');
  await m.session({});
  assert.equal(m.one('prompt').getAttribute('placeholder'), '나루에게 일을 맡기거나 무엇이든 물어보세요');
  await m.session({ last_row_id: 12 });
  assert.equal(m.one('prompt').getAttribute('placeholder'), '이어서 지시하기');
  await m.session({ status: 'running' });
  assert.equal(m.one('prompt').getAttribute('placeholder'), '이어서 지시하기');
  await m.push(D.sampleAi());
  assert.equal(m.one('prompt').getAttribute('placeholder'), '메시지를 입력하세요');
});

test('a refused send is told in the notes line of the box, and the line goes away with the next send', async () => {
  const m = mount();
  await m.session({});
  const note = m.one('composer-note');
  assert.equal(note.parent, m.one('composer-notes'));
  assert.equal(note.hidden, true);
  await m.type('가'.repeat(256001));
  await m.one('prompt').fire('keydown', { key: 'Enter', shiftKey: false });
  await flush();
  assert.equal(note.hidden, false);
  assert.equal(note.textContent, '메시지는 256,000자까지 보낼 수 있습니다.');
  assert.deepEqual(m.sent(), []);
  await m.type('짧은 글');
  await m.one('prompt').fire('keydown', { key: 'Enter', shiftKey: false });
  await flush();
  assert.equal(note.hidden, true);
  assert.equal(m.sent().length, 1);
});

test('full composer keeps exact text per conversation through switching, search, and archive or delete', async () => {
  const m = mount();
  const first = '  한 줄\n\n둘째 줄\t ';
  await m.push(selectedAi('c1'));
  await m.type(first);
  await m.push(selectedAi('c2'));
  assert.equal(m.one('prompt').value, '');
  await m.type('두 번째 대화');
  const filtered = selectedAi('c2');
  filtered.workspace.query = '둘째';
  filtered.workspace.conversations = filtered.workspace.conversations.filter(({ id }) => id === 'c2');
  await m.push(filtered);
  await m.push(selectedAi('c1'));
  assert.equal(m.one('prompt').value, first);

  const archived = selectedAi(null);
  archived.workspace.conversations.find(({ id }) => id === 'c1').archived = true;
  await m.push(archived);
  assert.equal(m.one('prompt').value, '');
  await m.push(selectedAi('c1'));
  assert.equal(m.one('prompt').value, first);

  await m.type('');
  await m.push(selectedAi('c2'));
  assert.equal(m.one('prompt').value, '두 번째 대화');
  await m.push(selectedAi('c1'));
  assert.equal(m.one('prompt').value, '');
  const deleted = selectedAi('c1');
  deleted.workspace.conversations = deleted.workspace.conversations.filter(({ id }) => id !== 'c2');
  await m.push(deleted);
  await m.push(selectedAi('c2'));
  assert.equal(m.one('prompt').value, '');
});

test('pending replies clear only accepted text at its origin and leave newer typing intact', async () => {
  const replies = new Map();
  const m = mount('conversation', (command) => command.type === 'ai_send'
    ? new Promise((resolve) => replies.set(command.prompt, resolve))
    : { ok: true, revision: 1 });
  await m.push(selectedAi('c1'));
  await m.type('첫 메시지');
  await m.enter();
  await m.push(selectedAi('c2'));
  await m.type('실패할 메시지');
  await m.enter();
  await m.type('둘째의 새 글');
  replies.get('첫 메시지')({ ok: true, revision: 2 });
  replies.get('실패할 메시지')({ ok: false, error: '실패' });
  await flush();
  assert.equal(m.one('prompt').value, '둘째의 새 글');

  await m.push(selectedAi('c1'));
  assert.equal(m.one('prompt').value, '');
  await m.type('다시 보낸 글');
  await m.enter();
  await m.type('  첫째의 새 글\n  ');
  replies.get('다시 보낸 글')({ ok: true, revision: 3 });
  await m.push(selectedAi('c2'));
  assert.equal(m.one('prompt').value, '둘째의 새 글');
  await m.push(selectedAi('c1'));
  assert.equal(m.one('prompt').value, '  첫째의 새 글\n  ');
  assert.deepEqual(m.sent().filter(({ type }) => type === 'ai_send').map(({ expected_active_id }) => expected_active_id), ['c1', 'c2', 'c1']);
});

test('a pending queue confirmation is cancelled if the rendered conversation changes', async () => {
  const m = mount();
  const paused = selectedAi('c1', { queue_paused: true, queued: [{ timestamp: 1, text: '대기 중', attachments: [] }] });
  await m.push(paused);
  await m.type('대기열 확인 전');
  await m.enter();
  assert.equal(m.one('queue-dialog-backdrop').hidden, false);
  await m.push(selectedAi('c2'));
  assert.equal(m.one('queue-dialog-backdrop').hidden, true);
  await m.type('다른 대화에서 쓰는 중');
  await m.one('queue-dialog-clear').click();
  assert.equal(m.one('prompt').value, '다른 대화에서 쓰는 중');
  assert.deepEqual(m.sent(), []);
  await m.push(paused);
  assert.equal(m.one('prompt').value, '대기열 확인 전');
});

test('a first send clears the unassigned draft and moves only newer text to the confirmed new conversation', async () => {
  for (const earlyState of [true, false]) {
    let reply;
    const m = mount('conversation', (command) => command.type === 'ai_send'
      ? new Promise((resolve) => { reply = resolve; })
      : { ok: true, revision: 1 });
    const unassigned = selectedAi(null);
    const created = selectedAi('created');
    created.workspace.conversations.push({ ...created.workspace.conversations[0], id: 'created' });
    await m.push(unassigned);
    await m.type('첫 질문');
    await m.enter();
    assert.equal(m.sent().find(({ type }) => type === 'ai_send').expected_active_id, '');
    await m.type('새 세션에 이어 쓸 글\n둘째 줄');
    if (earlyState) {
      await m.push(created);
      assert.equal(m.one('prompt').value, '');
      await m.push(selectedAi('c2'));
      await m.type('기존 대화에서 쓰던 글');
    }
    reply({ ok: true, revision: 2, conversation_id: 'created' });
    await flush();
    assert.equal(m.one('prompt').value, earlyState ? '기존 대화에서 쓰던 글' : '');
    await m.push(created);
    assert.equal(m.one('prompt').value, '새 세션에 이어 쓸 글\n둘째 줄');
    await m.push(unassigned);
    assert.equal(m.one('prompt').value, '');
  }
});

test('approval and question fields keep the ordinary draft separate, including a late card reply', async () => {
  let resolveCard;
  const m = mount('conversation', (command) => command.type === 'ai_session_resolve'
    ? new Promise((resolve) => { resolveCard = resolve; })
    : { ok: true, revision: 1 });
  await m.push(selectedAi('c1'));
  await m.type('카드 아래의 초안\n둘째 줄');
  await m.push(selectedAi('c1', { status: 'suspended', suspension: APPROVAL }));
  assert.equal(m.one('prompt').hidden, true);
  await m.push(selectedAi('c1', { status: 'suspended', suspension: ASK }));
  assert.equal(m.one('prompt').value, '');
  await m.type('임시 응답');
  await m.enter();
  assert.equal(m.sent().find(({ type }) => type === 'ai_session_resolve').conversation_id, 'c1');
  await m.push(selectedAi('c2'));
  assert.equal(m.one('prompt').value, '');
  await m.type('다른 대화의 초안');
  resolveCard({ ok: true, revision: 2 });
  await flush();
  assert.equal(m.one('prompt').value, '다른 대화의 초안');
  await m.push(selectedAi('c1'));
  assert.equal(m.one('prompt').value, '카드 아래의 초안\n둘째 줄');
});

test('no account: a notice above the box with "연결" and the way to the accounts; the input rests', async () => {
  const m = mount();
  const ai = v1Ai();
  ai.providers[0].connected = false;
  await m.push(ai);
  const hint = m.one('connect-hint');
  assert.equal(hint.hidden, false);
  assert.match(hint.className, /\bui-notice\b/);
  assert.equal(m.one('hint-text').textContent, 'ChatGPT 계정이 연결되어 있지 않습니다. 계정을 연결하면 바로 대화할 수 있습니다.');
  assert.equal(m.one('prompt').disabled, true);
  assert.equal(m.one('attach-add').disabled, true);
  await m.one('composer-connect').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_connect', provider: 'openai-codex' }]);
  await m.one('open-settings').click();
  await flush();
  assert.deepEqual(m.chrome.log.created, [{ url: 'chrome-extension://naru/settings.html#accounts' }]);
});

// ---- the send button ----------------------------------------------------------------------------------------

test('send button of the new runtime: an arrow, the stop square while a run goes on with nothing typed, an arrow that queues with a draft', async () => {
  const m = mount();
  await m.session({});
  assert.deepEqual(sendLook(m), { icon: 'arrow-up', words: false, text: '보내기', name: '보내기', mode: 'send', round: true });
  assert.equal(m.one('send').disabled, true);
  assert.equal(m.one('send').attributes.type, 'submit');
  await m.type('안녕');
  assert.equal(m.one('send').disabled, false);
  assert.equal(sendLook(m).icon, 'arrow-up');
  await m.type('');
  await m.session({ status: 'running' });
  assert.deepEqual(sendLook(m), { icon: 'stop', words: false, text: '중지', name: '중지', mode: 'stop', round: true });
  assert.equal(m.one('send').disabled, false);
  await m.type('이어서');
  assert.deepEqual(sendLook(m), { icon: 'arrow-up', words: false, text: '대기열에 추가', name: '대기열에 추가', mode: 'queue', round: true });
  assert.equal(m.one('send').attributes.title, 'Enter: 대기열에 추가, Ctrl+Enter: 바로 끼워 넣기');
  // a draft of an agent core is a new-runtime composer too
  const draft = mount();
  await draft.push(draftAi());
  assert.equal(sendLook(draft).icon, 'arrow-up');
  assert.equal(sendLook(draft).words, false);
});

test('send button shows words when what is typed answers a waiting card', async () => {
  const m = mount();
  await m.session({ status: 'suspended', suspension: ASK });
  assert.equal(sendLook(m).icon, 'arrow-up');
  assert.equal(m.one('send').disabled, true);
  await m.type('직접 쓴 답');
  assert.deepEqual(sendLook(m), { icon: null, words: true, text: '제출', name: '제출', mode: 'send', round: false });
  assert.equal(m.one('send').disabled, false);
  await m.session({ status: 'suspended', suspension: CONFIRM });
  await m.type('대신 이렇게');
  assert.equal(sendLook(m).text, '지시 보내기');
  assert.equal(sendLook(m).words, true);
});

// ---- the model -----------------------------------------------------------------------------------------------

test('a fresh R2 composer switches to a connected Claude and shows the text-only controls before sending', async () => {
  const m = mount();
  const providers = D.sampleAi().providers.map((provider) => ({ ...provider, connected: true }));
  const fresh = draftAi({ providers });
  fresh.workspace.active_id = null;
  await m.push(fresh);
  await m.one('model-button').click();
  const chooseClaude = m.one('composer-provider-option');
  assert.equal(labelOf(chooseClaude), 'Claude');
  await chooseClaude.click();
  assert.deepEqual(m.sent(), [{ type: 'ai_select', provider: 'claude-code', model: '' }]);

  const claude = {
    provider: 'claude-code', model: 'sonnet', providers,
    models: [{ id: 'sonnet', name: 'Claude Sonnet', thinking_levels: ['high'], supports_fast_mode: true }],
    agent_settings: { default_thinking_level: 'high', default_fast_mode: true },
  };
  await m.push({ ...fresh, ...claude });
  assert.equal(m.one('claude-text-note').textContent, '첨부한 탭의 내용을 Claude가 읽을 때마다 승인이 필요합니다.');
  assert.equal(m.one('claude-text-note').hidden, false);
  assert.equal(m.one('perm-control').hidden, true);
  assert.equal(m.one('attach-add-control').hidden, false);
  assert.equal(m.one('project-control').hidden, false);
  assert.equal(m.one('prompt').disabled, false);
  assert.equal(toolLabel(m.one('model-button')), 'Claude Sonnet');
  await m.one('model-button').click();
  assert.equal(m.role('effort-option').length, 0);
  assert.equal(m.role('fast-mode').length, 0);
  const chooseGpt = m.one('composer-provider-option');
  assert.equal(labelOf(chooseGpt), 'ChatGPT');
  await chooseGpt.click();
  assert.deepEqual(m.sent().at(-1), { type: 'ai_select', provider: 'openai-codex', model: '' });

  await m.session({}, claude);
  await m.one('model-button').click();
  const staleSwitch = m.one('composer-provider-option');
  await m.session({ status: 'running' }, claude);
  assert.equal(m.one('claude-text-note').hidden, false);
  assert.equal(m.role('composer-provider-option').length, 0);
  await staleSwitch.click();
  assert.equal(m.sent().filter((command) => command.type === 'ai_select').length, 2);
  await m.push(D.sampleAi(claude));
  assert.equal(m.one('claude-text-note').hidden, true);
  assert.equal(m.one('provider').parent.hidden, false);
  await m.push(D.sampleAi({ ...claude, messages: [] }));
  assert.equal(m.one('claude-text-note').hidden, true);
  await m.session({});
  assert.equal(m.one('claude-text-note').hidden, true);
  assert.equal(m.one('perm-control').hidden, false);
  assert.equal(m.one('attach-add-control').hidden, false);
});

test('model menu: the models of the state with the one in use marked; a choice sends ai_select; the same one sends nothing', async () => {
  const m = mount();
  await m.session({});
  const button = m.one('model-button');
  assert.equal(toolLabel(button), 'GPT X');
  assert.equal(m.one('model-menu').hidden, true);
  assert.equal(m.one('model-menu').parent, m.one('model-control'));
  await button.click();
  assert.equal(m.one('model-menu').hidden, false);
  assert.equal(m.one('model-menu').attributes.role, 'menu');
  assert.equal(m.one('model-menu').attributes['data-placement'], 'top-end');
  const options = m.role('model-option');
  assert.deepEqual(options.map(labelOf), ['GPT X', 'GPT Y']);
  assert.deepEqual(options.map((e) => e.attributes['data-id']), ['gpt-x', 'gpt-y']);
  assert.deepEqual(options.map((e) => e.attributes.role), ['menuitemradio', 'menuitemradio']);
  assert.deepEqual(options.map((e) => e.attributes['aria-checked']), ['true', 'false']);
  assert.equal(m.doc.activeElement, options[0], 'the focus starts on the model in use');
  assert.equal(m.role('menu-search').length, 0, 'no search field for a short list');
  await options[0].click();
  await flush();
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('model-menu').hidden, true);
  await m.one('model-button').click();
  await m.role('model-option')[1].click();
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_select', provider: 'openai-codex', model: 'gpt-y' }]);
  // the button follows the state
  await m.session({}, { model: 'gpt-y' });
  assert.equal(toolLabel(m.one('model-button')), 'GPT Y');
  assert.deepEqual(m.role('model-option').map((e) => e.attributes['aria-checked']), ['false', 'true']);
});

test('model menu: "설정" is the last entry and opens the accounts of the settings; more than eight models get a search field', async () => {
  const m = mount();
  await m.session({});
  await m.one('model-button').click();
  const panel = m.one('model-menu');
  const last = panel.children[panel.children.length - 1];
  assert.equal(last.children[0], m.one('model-settings'));
  assert.equal(labelOf(m.one('model-settings')), '설정');
  assert.equal(panel.children[panel.children.length - 2].attributes.role, 'separator');
  await m.one('model-settings').click();
  await flush();
  assert.deepEqual(m.chrome.log.created, [{ url: 'chrome-extension://naru/settings.html#accounts' }]);
  assert.deepEqual(m.sent(), []);
  // nine models: a search field, a list that scrolls, and the settings entry outside the list
  const many = Array.from({ length: 9 }, (_, i) => ({ id: `m${i + 1}`, name: `모델 ${i + 1}` }));
  await m.session({}, { models: many, model: 'm3' });
  await m.one('model-button').click();
  const search = m.one('menu-search');
  assert.equal(search.attributes.placeholder, '모델 검색');
  assert.equal(m.doc.activeElement, search);
  assert.equal(m.role('model-option').length, 9);
  search.value = '모델 7';
  await search.fire('input');
  assert.deepEqual(m.role('model-option').filter((e) => !e.parent.hidden).map(labelOf), ['모델 7']);
  assert.equal(m.one('model-settings').parent.hidden, false, 'the settings entry is not filtered away');
  assert.equal(m.one('model-settings').parent.parent, m.one('model-menu'), 'and stays below the list');
  await search.fire('keydown', { key: 'Enter' });
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_select', provider: 'openai-codex', model: 'm7' }]);
  // eight models: still no search field
  await m.session({}, { models: many.slice(0, 8), model: 'm3' });
  assert.equal(m.role('menu-search').length, 0);
});

test('model menu: a model the list does not have is shown as unavailable; no model at all says so; the button rests while signing in, not during a run', async () => {
  const m = mount();
  await m.session({}, { model: 'gone-1' });
  assert.equal(toolLabel(m.one('model-button')), 'gone-1');
  const options = m.role('model-option');
  assert.deepEqual(options.map(labelOf), ['gone-1 · 사용 불가', 'GPT X', 'GPT Y']);
  assert.equal(options[0].attributes['aria-disabled'], 'true');
  assert.equal(options[0].attributes['aria-checked'], 'true');
  await m.session({}, { model: '', models: [] });
  assert.equal(toolLabel(m.one('model-button')), '모델');
  assert.equal(m.role('model-option').length, 0);
  assert.equal(labelOf(m.one('model-empty')), '사용 가능한 모델 없음');
  assert.equal(m.one('model-empty').attributes['aria-disabled'], 'true');
  assert.equal(m.one('model-button').disabled, false, 'the way to the settings stays open');
  // During a run the menu stays reachable (the effort and the fast mode can be changed; the models rest in it).
  await m.session({}, { running: true });
  assert.equal(m.one('model-button').disabled, false);
  assert.equal(m.role('model-option').every((e) => e.attributes['aria-disabled'] === 'true'), true);
  await m.session({}, { login_busy: true });
  assert.equal(m.one('model-button').disabled, true);
});

// ---- the project ---------------------------------------------------------------------------------------------

test('project button and menu: the project of the conversation; a choice sends ai_assign_project; the same one sends nothing', async () => {
  const m = mount();
  const projects = [{ id: 'p1', name: '연구', instructions: '' }, { id: 'p2', name: '여행', instructions: '' }];
  const withProjects = (projectId) => { const ai = v1Ai(); ai.workspace.projects = projects; ai.workspace.project_id = projectId; return ai; };
  await m.push(withProjects('p1'));
  assert.equal(toolLabel(m.one('project-button')), '연구');
  await m.one('project-button').click();
  assert.equal(m.one('project-menu').hidden, false);
  assert.equal(m.one('project-menu').parent, m.one('project-control'));
  let options = m.role('project-option');
  assert.deepEqual(options.map(labelOf), ['프로젝트 없음', '연구', '여행']);
  assert.deepEqual(options.map((e) => e.attributes['data-id']), ['', 'p1', 'p2']);
  assert.deepEqual(options.map((e) => e.attributes['aria-checked']), ['false', 'true', 'false']);
  await options[1].click();
  await flush();
  assert.deepEqual(m.sent(), []);
  await m.one('project-button').click();
  await m.role('project-option')[2].click();
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_assign_project', id: 'c1', project_id: 'p2' }]);
  m.api.commands.length = 0;
  await m.one('project-button').click();
  await m.role('project-option')[0].click();
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_assign_project', id: 'c1', project_id: null }]);
  // no project: the button says what it is for
  await m.push(withProjects(null));
  assert.equal(toolLabel(m.one('project-button')), '프로젝트');
  assert.equal(m.one('project-button').attributes['aria-label'], '프로젝트: 프로젝트 없음');
  assert.deepEqual(m.role('project-option').map((e) => e.attributes['aria-checked']), ['true', 'false', 'false']);
  // the header sends the same command from its "…" menu ("프로젝트로 옮기기", shell-frame.js): it shows once the conversation has begun
  assert.equal(m.role('assign').length, 0);
  await m.session({ last_row_id: 10 }, { workspace: withProjects('p2').workspace });
  assert.equal(m.role('assign').length, 1);
  assert.deepEqual(m.role('assign-option').map((e) => e.attributes['aria-checked']), ['false', 'false', 'true']);
});

test('a long project list gets a search field, in the menu of the button and in the "+" submenu (the list scrolls inside the menu)', async () => {
  const m = mount();
  const ai = v1Ai();
  ai.workspace.projects = Array.from({ length: 9 }, (_, i) => ({ id: `p${i + 1}`, name: `프로젝트 ${i + 1}`, instructions: '' }));
  ai.workspace.project_id = 'p4';
  await m.push(ai);
  assert.equal(D.byRole(m.one('composer'), 'menu-search').length, 2);
  await m.one('project-button').click();
  const search = D.one(m.one('project-menu'), 'menu-search');
  assert.equal(search.attributes.placeholder, '프로젝트 검색');
  assert.equal(m.doc.activeElement, search);
  search.value = '프로젝트 7';
  await search.fire('input');
  assert.deepEqual(m.role('project-option').filter((e) => !e.parent.hidden).map(labelOf), ['프로젝트 7']);
  await search.fire('keydown', { key: 'Enter' });
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_assign_project', id: 'c1', project_id: 'p7' }]);
  ai.workspace.projects = ai.workspace.projects.slice(0, 8);
  await m.push(ai);
  assert.equal(m.role('menu-search').length, 0, 'eight projects: no search field');
});

test('the "프로젝트" entry of the "+" menu holds the same list and sends the same command', async () => {
  const m = mount();
  await m.session({});
  await m.one('attach-add').click();
  assert.equal(labelOf(m.one('plus-project')), '프로젝트');
  assert.equal(m.one('plus-project-menu').hidden, true);
  await m.one('plus-project').click();
  assert.equal(m.one('plus-project-menu').hidden, false);
  const options = m.role('plus-project-option');
  assert.deepEqual(options.map(labelOf), ['프로젝트 없음', '연구']);
  assert.deepEqual(options.map((e) => e.attributes['aria-checked']), ['false', 'true']);
  assert.equal(m.doc.activeElement, options[1]);
  await options[0].click();
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_assign_project', id: 'c1', project_id: null }]);
  assert.equal(m.one('attach-add-menu').hidden, true);
});

test('project: without a conversation, or while the old run flag is up, the button rests and no entry can be chosen', async () => {
  const m = mount();
  const ai = draftAi();
  ai.workspace.active_id = null;
  ai.workspace.project_id = null;
  await m.push(ai);
  assert.equal(m.one('project-button').disabled, true);
  assert.deepEqual(m.role('plus-project-option').map((e) => e.attributes['aria-disabled']), ['true', 'true']);
  await m.session({}, { running: true });
  assert.equal(m.one('project-button').disabled, true);
  await m.session({});
  assert.equal(m.one('project-button').disabled, false);
  assert.deepEqual(m.role('plus-project-option').map((e) => e.attributes['aria-disabled']), [undefined, undefined]);
});

// ---- the header picker ----------------------------------------------------------------------------------------

for (const name of ['conversation', 'sidepanel']) {
  test(`${name}: the provider and model selects of the header show only in the old runtime`, async () => {
    const m = mount(name);
    const picker = () => m.one('provider').parent;
    assert.equal(picker().hidden, true, 'not before the first state says which runtime it is');
    await m.session({});
    assert.equal(picker().hidden, true);
    await m.push(draftAi());
    assert.equal(picker().hidden, true, 'a new conversation of an agent core has the model in its composer');
    await m.push(D.sampleAi());
    assert.equal(picker().hidden, false);
    assert.equal(m.one('model').value, 'gpt-x');
    // an agent core showing a conversation of the old runtime: its composer has no model menu, so the selects stay
    await m.push(D.sampleAi({ agent_settings: { default_permission_mode: 'guard' } }));
    assert.equal(picker().hidden, false);
    assert.equal(m.one('model-control').hidden, true);
  });
}

test('usesNewRuntime: a v1 conversation or a new conversation of an agent core', () => {
  assert.equal(V.usesNewRuntime(V.normalizeAi(v1Ai())), true);
  assert.equal(V.usesNewRuntime(V.normalizeAi(draftAi())), true);
  assert.equal(V.usesNewRuntime(V.normalizeAi(D.sampleAi())), false);
  assert.equal(V.usesNewRuntime(V.normalizeAi(D.sampleAi({ agent_settings: { default_permission_mode: 'guard' } }))), false);
  assert.equal(V.usesNewRuntime(V.normalizeAi(null)), false);
});

// ---- while a card waits ---------------------------------------------------------------------------------------

test('the tool row keeps every control in its place while a card waits: the controls rest, nothing is removed', async () => {
  const m = mount();
  await m.session({});
  const row = m.one('composer-tools');
  const shape = () => [rolesOf(row), row.children.map((c) => c.hidden === true)];
  const atRest = shape();
  for (const suspension of [APPROVAL, ASK, CONFIRM]) {
    await m.session({ status: 'suspended', suspension });
    assert.equal(row.hidden, false, suspension.kind);
    assert.deepEqual(shape(), atRest, suspension.kind + ': same controls, same order, none hidden');
    assert.equal(row.parent, m.one('composer-box'), suspension.kind);
    assert.equal(m.one('attach-add').disabled, true, suspension.kind);
    assert.equal(m.one('perm-final-button').disabled, true, suspension.kind);
    assert.equal(m.one('project-button').disabled, true, suspension.kind);
    assert.equal(m.one('model-button').disabled, true, suspension.kind);
    assert.equal(m.one('send').disabled, true, suspension.kind);
    assert.equal(m.one('send').hidden, false, suspension.kind);
    assert.equal(m.one('suspension-cards').hidden, false, suspension.kind);
    assert.equal(m.one('prompt').hidden, suspension.kind === 'approval', suspension.kind + ': only the approval card takes the place of the input');
  }
  await m.session({ status: 'running' });
  assert.deepEqual(shape(), atRest);
  assert.equal(m.one('attach-add').disabled, false);
  assert.equal(m.one('project-button').disabled, false);
  assert.equal(m.one('model-button').disabled, false);
});

test('a tool menu that is open closes when its button comes to rest', async () => {
  const m = mount();
  await m.session({});
  await m.one('model-button').click();
  assert.equal(m.one('model-menu').hidden, false);
  assert.equal(M.anyOpen(m.doc), true);
  await m.session({ status: 'suspended', suspension: ASK });
  assert.equal(m.one('model-menu').hidden, true);
  assert.equal(M.anyOpen(m.doc), false);
  // a disabled button does not open its menu
  await m.one('model-button').click();
  await m.one('model-button').fire('keydown', { key: 'ArrowDown' });
  assert.equal(m.one('model-menu').hidden, true);
});

// ---- the old runtime ------------------------------------------------------------------------------------------

for (const name of ['conversation', 'sidepanel']) {
  test(`${name}, old runtime: the same box with the worded send button and "취소"; nothing of the new tool row shows`, async () => {
    const m = mount(name);
    await m.push(D.sampleAi());
    assert.equal(m.one('composer').attributes['data-runtime'], 'legacy');
    assert.deepEqual(rolesOf(m.one('composer-box')), ['suspension-cards', 'attach-area', 'composer-field', 'skill-menu', 'composer-notes', 'composer-tools']);
    for (const role of ['attach-add-control', 'perm-control', 'project-control', 'model-control', 'suspension-cards', 'attach-area']) assert.equal(m.one(role).hidden, true, role);
    assert.equal(m.role('perm-button').length, 0);
    assert.deepEqual(sendLook(m), { icon: null, words: true, text: '보내기', name: '보내기', mode: null, round: false });
    assert.equal(m.one('cancel').hidden, true);
    assert.equal(m.one('prompt').attributes.maxlength, '8000');
    // typed text is sent as it always was
    await m.type('  옛 질문  ');
    await m.one('prompt').fire('keydown', { key: 'Enter', shiftKey: false });
    await flush();
    assert.deepEqual(m.sent(), [{ type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '옛 질문', ...(name === 'conversation' ? { expected_active_id: 'c1' } : {}) }]);
    // a running answer: "대기열에 추가" in words and "취소"
    m.api.commands.length = 0;
    await m.push(D.sampleAi({ running: true }));
    assert.equal(sendLook(m).text, '대기열에 추가');
    assert.equal(sendLook(m).words, true);
    assert.equal(m.one('cancel').hidden, false);
    assert.equal(m.one('cancel').textContent, '취소');
    await m.one('cancel').click();
    assert.deepEqual(m.sent(), [{ type: 'ai_cancel' }]);
    // tool use on: the wording of the old agent
    await m.push(D.sampleAi({ agent: { available: true, enabled: true, mode: 'navigate' } }));
    assert.equal(sendLook(m).text, '탭 작업 시작');
    assert.equal(sendLook(m).icon, null);
  });
}

test('the queue section of a v1 conversation is the dock alone (no frame of its own); the old queue keeps its frame', async () => {
  const m = mount();
  await m.session({ status: 'running', queued: [{ timestamp: 11, text: '다음에 할 일', attachments: [] }] });
  const queue = m.one('queue');
  assert.equal(queue.className, 'queue is-session');
  assert.equal(queue.hidden, false);
  assert.equal(m.one('session-dock').parent, queue);
  const item = m.one('queued-item');
  assert.match(item.className, /\bui-row\b/);
  assert.equal(m.one('queued-text').textContent, '다음에 할 일');
  assert.equal(m.one('queued-number').textContent, '1.');
  assert.deepEqual([m.one('queued-edit').textContent, m.one('queued-remove').textContent], ['고치기', '빼기']);
  // the section stands right above the composer in both pages
  const siblings = queue.parent.children;
  assert.equal(siblings[siblings.indexOf(queue) + 1], m.one('composer'));
  await m.push(D.sampleAi({ queue: { items: [{ id: 'q1', conversation_id: 'c1', title: '첫 대화', prompt: '옛 대기', provider: 'openai-codex', model: 'gpt-x', mode: 'off', attachments: 0, queued_at_ms: 1 }], paused: false, reason: null } }));
  assert.equal(m.one('queue').className, 'queue');
  assert.equal(m.one('queue').hidden, false);
});

// ---- composer-tools.js ----------------------------------------------------------------------------------------

test('shortenPath: the root and the last two parts stay, the middle becomes "…"; short paths are left alone', () => {
  assert.equal(T.shortenPath('D:\\자료\\outside.txt'), 'D:\\자료\\outside.txt');
  assert.equal(T.shortenPath('D:\\workspace\\NaruBrowser\\문서\\자료\\outside.txt'), 'D:\\…\\자료\\outside.txt');
  assert.equal(T.shortenPath('/home/user/projects/naru/notes/회의 메모 2026.md'), '/…/notes/회의 메모 2026.md');
  assert.equal(T.shortenPath('\\\\server\\share\\팀 폴더\\분기 보고\\자료\\긴 이름의 문서.docx'), '\\\\server\\…\\자료\\긴 이름의 문서.docx');
  // the last part alone when two parts are still too long
  assert.equal(T.shortenPath('D:\\a\\b\\' + '가'.repeat(30) + '\\' + '나'.repeat(20) + '.txt'), 'D:\\…\\' + '나'.repeat(20) + '.txt');
  // nothing in the middle to leave out
  const flat = 'D:\\' + '다'.repeat(60) + '.txt';
  assert.equal(T.shortenPath(flat), flat);
  assert.equal(T.shortenPath(''), '');
  assert.equal(T.shortenPath('D:\\a\\b\\c\\d\\e.txt', 8), 'D:\\…\\e.txt');
});

test('shortenUrl: the origin and the last part of the path; a short address is left alone', () => {
  assert.equal(T.shortenUrl('https://a.example/f.zip'), 'https://a.example/f.zip');
  assert.equal(T.shortenUrl('https://files.example.com/team/2026/reports/quarter-3/summary-final.pdf'), 'https://files.example.com/…/summary-final.pdf');
  assert.equal(T.shortenUrl('https://search.example.com/results?q=' + 'x'.repeat(80)), 'https://search.example.com/results…');
  assert.equal(T.shortenUrl('not a url ' + 'y'.repeat(80)), 'not a url ' + 'y'.repeat(80));
});

test('toolButton: icon, label and chevron; the icon and the label change in place; the name is said and shown as a tooltip', () => {
  const doc = D.makeDoc();
  const tool = T.toolButton(doc, { icon: 'project', label: '프로젝트', role: 'x-button', cls: 'ui-tool--model' });
  assert.equal(tool.el.tagName, 'BUTTON');
  assert.equal(tool.el.attributes.type, 'button');
  assert.equal(tool.el.attributes['data-role'], 'x-button');
  assert.equal(tool.el.className, 'ui-tool ui-tool--model');
  assert.deepEqual(iconsOf(tool.el), ['project', 'chevron-down']);
  assert.equal(toolLabel(tool.el), '프로젝트');
  const slot = tool.el.children[0];
  const first = slot.children[0];
  tool.setIcon('project');
  assert.equal(slot.children[0], first, 'the same icon is not drawn again');
  tool.setIcon('ask');
  assert.deepEqual(iconsOf(tool.el), ['ask', 'chevron-down']);
  tool.setLabel('연구');
  assert.equal(toolLabel(tool.el), '연구');
  tool.setName('프로젝트', '연구');
  assert.equal(tool.el.attributes['aria-label'], '프로젝트: 연구');
  assert.equal(tool.el.attributes.title, '프로젝트: 연구');
  tool.setName('최종 확인', '먼저 묻기', '행동 전에 묻습니다');
  assert.equal(tool.el.attributes['aria-label'], '최종 확인: 먼저 묻기');
  assert.equal(tool.el.attributes.title, '행동 전에 묻습니다');
  const bare = T.toolButton(doc, { icon: 'plus', label: 'x', chevron: false });
  assert.deepEqual(iconsOf(bare.el), ['plus']);
});

test('menuButton: the entries follow the key; a menu that closes is rebuilt; the arrow keys open it; a button at rest does not', async () => {
  const doc = D.makeDoc();
  const button = doc.createElement('button');
  const holder = doc.createElement('div');
  holder.appendChild(button);
  doc.app.appendChild(holder);
  let key = 'a';
  let built = 0;
  const picked = [];
  const control = T.menuButton(doc, {
    button, parent: holder, placement: 'top-end', label: '고르기', dataRole: 'x-menu', key: () => key,
    items: () => { built += 1; return ['하나', '둘'].map((label, index) => ({ id: label, label, role: 'radio', checked: index === 0, dataRole: 'x-option', onSelect: () => picked.push(label) })); },
  });
  const panel = () => D.one(doc.app, 'x-menu');
  const options = () => D.byRole(doc.app, 'x-option');
  assert.equal(panel().parent, holder);
  assert.equal(panel().attributes['aria-label'], '고르기');
  assert.equal(button.attributes['aria-haspopup'], 'menu');
  assert.equal(built, 1);
  control.refresh(false);
  assert.equal(built, 1, 'the same key: nothing is rebuilt');
  key = 'b';
  control.refresh(false);
  assert.equal(built, 2);
  await button.click();
  assert.equal(control.isOpen(), true);
  assert.equal(panel().hidden, false);
  await options()[1].click();
  assert.deepEqual(picked, ['둘']);
  assert.equal(control.isOpen(), false);
  assert.equal(built, 3, 'rebuilt when it closed');
  assert.deepEqual(options().map((e) => e.attributes['aria-checked']), ['true', 'false'], 'the mark is what the items say, not what was pressed');
  assert.equal(D.byRole(doc.app, 'x-menu').length, 1, 'the old panel is gone');
  await button.fire('keydown', { key: 'ArrowUp' });
  assert.equal(control.isOpen(), true);
  await button.click();
  assert.equal(control.isOpen(), false, 'a second press closes');
  button.disabled = true;
  await button.click();
  await button.fire('keydown', { key: 'ArrowDown' });
  assert.equal(control.isOpen(), false);
});

// ---- the pages ------------------------------------------------------------------------------------------------

test('conversation.html and sidepanel.html read ui.css after shell.css and the composer files before the AI module', () => {
  for (const page of ['conversation.html', 'sidepanel.html']) {
    const html = fs.readFileSync(path.join(ext, page), 'utf8');
    const styles = [...html.matchAll(/<link\b[^>]*href="([^"]+)"/g)].map((found) => found[1]);
    // the conversation page reads the styles of its frame last (shell-frame.css)
    assert.deepEqual(styles, ['shell.css', 'shell-dark.css', 'ui.css', 'ui-dark.css', 'ai-view.css', 'markdown.css', 'session-view.css', 'session-cards.css', 'session-attach.css', 'composer.css', ...(page === 'conversation.html' ? ['shell-frame.css'] : ['panel.css'])], page);
    const scripts = [...html.matchAll(/<script\b[^>]*src="([^"]+)"/g)].map((found) => found[1]);
    for (const needed of ['ui-icons.js', 'ui-menu.js', 'composer-tools.js', 'session-cards.js', 'session-attach.js']) {
      assert.ok(scripts.includes(needed), page + ' ' + needed);
      assert.ok(scripts.indexOf(needed) < scripts.indexOf('ai/index.js'), page + ': ' + needed + ' before the AI module');
    }
    assert.ok(scripts.indexOf('ui-icons.js') < scripts.indexOf('ui-menu.js') && scripts.indexOf('ui-menu.js') < scripts.indexOf('composer-tools.js'), page);
  }
  // the settings, tasks and routines pages read the kit (ui.css) and their own styles, not the composer's
  const pageStyles = (page) => [...fs.readFileSync(path.join(ext, page), 'utf8').matchAll(/<link\b[^>]*href="([^"]+)"/g)].map((found) => found[1]);
  assert.deepEqual(pageStyles('settings.html'), ['shell.css', 'shell-dark.css', 'ui.css', 'ui-dark.css', 'ai-view.css', 'markdown.css', 'session-cards.css', 'page-controls.css', 'settings.css', 'beta-welcome.css']);
  const taskStyles = ['shell.css', 'shell-dark.css', 'ui.css', 'ui-dark.css', 'ai-view.css', 'page-controls.css', 'tasks.css'];
  assert.deepEqual(pageStyles('tasks.html'), taskStyles);
  assert.deepEqual(pageStyles('routines.html'), [...taskStyles, 'settings.css']);
  const old = fs.readFileSync(path.join(ext, 'ai-view.css'), 'utf8');
  // what the settings pages draw moved out of the old stylesheet
  for (const gone of ['.page-settings', '.access-row', '.settings-nav', '.task-row', '.routine-form']) assert.ok(!old.includes(gone), 'ai-view.css still has ' + gone);
  for (const gone of ['.composer {', '.composer-actions', '.skill-menu', '.connect-hint']) assert.ok(!old.includes(gone), 'ai-view.css still has ' + gone);
});

// Run the actual HTML script order in an extension-like window with no CommonJS globals.
test('settings and standalone routines boot with classic scripts and browser ESM together', () => {
  const { execFileSync } = require('node:child_process');
  const smoke = async () => {
    const assert = require('node:assert/strict');
    const fs = require('node:fs');
    const path = require('node:path');
    const vm = require('node:vm');
    const D = require(process.argv[1]);
    const extension = process.argv[2];

    for (const name of ['settings', 'routines']) {
      const doc = D.makeDoc();
      doc.querySelectorAll = () => [];
      doc.getElementById = (id) => id === 'app' ? doc.app : null;
      const win = D.fakeWin();
      const createElement = doc.createElement;
      doc.createElement = (tag) => {
        const node = createElement(tag);
        node.clientWidth = 550;
        node.classList = { toggle() {} };
        return node;
      };
      const fakeApi = D.fakeApi();
      const context = vm.createContext({ ...win, document: doc, chrome: D.fakeChrome(),
        AbortController, URL, URLSearchParams, setTimeout, clearTimeout,
        location: { pathname: '/' + name + '.html', hash: '', origin: 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok' },
      });
      vm.runInContext('globalThis.window = globalThis; globalThis.top = globalThis;', context);

      const modules = new Map();
      function getModule(file) {
        if (!modules.has(file)) {
          const script = new vm.SourceTextModule(fs.readFileSync(file, 'utf8'), {
            context, identifier: file,
            importModuleDynamically: (specifier) => loadDynamic(specifier, file),
          });
          modules.set(file, script);
        }
        return modules.get(file);
      }
      function link(specifier, parent) { return getModule(path.resolve(path.dirname(parent.identifier), specifier)); }
      async function loadDynamic(specifier, from) {
        const mod = link(specifier, { identifier: from });
        if (mod.status === 'unlinked') await mod.link(link);
        await mod.evaluate();
        return mod;
      }

      const html = fs.readFileSync(path.join(extension, name + '.html'), 'utf8');
      for (const [, src, attrs] of html.matchAll(/<script src="([^"]+)"([^>]*)><\/script>/g)) {
        const file = path.join(extension, src);
        if (attrs.includes('type="module"')) {
          const script = getModule(file);
          if (script.status === 'unlinked') await script.link(link);
          await script.evaluate();
        } else {
          vm.runInContext(fs.readFileSync(file, 'utf8'), context, { filename: file,
            importModuleDynamically: (specifier) => loadDynamic(specifier, file) });
          if (src === 'naru-api.js') context.naruApi = fakeApi;
        }
      }
      await new Promise((resolve) => setImmediate(resolve));
      const titles = D.all(doc.app, (node) => node.tagName === 'H1').map((node) => node.textContent);
      assert.deepEqual(titles, [name === 'settings' ? '기본 및 시작' : '루틴']);
      if (name === 'settings') {
        assert.ok(D.all(doc.app, (node) => node.getAttribute('data-settings-row') === 'default-search-engine').length);
        assert.deepEqual(fakeApi.commands, []);
      } else {
        assert.ok(D.one(doc.app, 'routines-list'));
        assert.deepEqual(fakeApi.commands.map((command) => command.type), ['ai_status']);
      }
      for (const listener of win.listeners.pagehide) listener({});
      assert.equal(doc.app.children.length, 0);
    }
  };
  const script = '(' + smoke + ')().catch((error) => { console.error(error); process.exitCode = 1; });';
  execFileSync(process.execPath, ['--experimental-vm-modules', '--no-warnings', '-e', script,
    path.join(__dirname, 'fake-dom.cjs'), ext], { stdio: 'pipe' });
});

test('archived conversation locks composer and readFinalConfirm helper stays in ai state module', async () => {
  const m = mount();
  const archived = v1Ai({ last_row_id: 'r1' });
  archived.workspace.conversations[0].archived = true;
  await m.push(archived);
  assert.equal(V.archivedActive(archived), true);
  assert.equal(V.archivedActive({ workspace: { active_id: 'c1', conversations: [], archived_conversations: [{ id: 'c1' }] } }), true);
  assert.equal(m.one('prompt').disabled, true);
  assert.match(m.one('prompt').getAttribute('placeholder'), /보관된 대화입니다/);

  assert.equal(V.readFinalConfirm({ localStorage: { getItem: (k) => (k === 'naru.final-confirm' ? '0' : null) } }), false);
  assert.deepEqual(
    V.newConversationCommand(draftAi(), { localStorage: { getItem: (k) => (k === 'naru.final-confirm' ? '1' : null) } }, null),
    { type: 'ai_new_conversation', project_id: null, final_confirm: true }
  );
  assert.equal(V.started(v1Ai({ last_row_id: 'row-1' })), true);
  assert.equal(V.started(draftAi()), false);
});
