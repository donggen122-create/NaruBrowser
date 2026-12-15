'use strict';
// Reasoning effort and fast mode in the model menu of the composer (docs/CEF_R9_SESSIONS.md 4, R9-4b).
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));

const flush = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
const MODELS = [
  { id: 'gpt-x', name: 'GPT X', thinking_levels: ['max', 'low', 'medium', 'high'], default_thinking_level: 'medium', supports_fast_mode: true },
  { id: 'gpt-y', name: 'GPT Y', thinking_levels: ['low'], default_thinking_level: 'low', supports_fast_mode: false },
];
const settings = (over = {}) => ({ default_permission_mode: 'guard', default_thinking_level: null, default_fast_mode: null, ...over });
function v1Ai(session = {}, extra = {}) {
  const ai = D.sampleAi({ messages: [], models: MODELS, agent_settings: settings(), ...extra });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.session = { id: 'c1', status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: null, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null, thinking_level: null, fast_mode: null, effective_thinking_level: null, ...session };
  return ai;
}
const draftAi = (extra = {}) => D.sampleAi({ messages: [], models: MODELS, agent_settings: settings(), ...extra });

function mount(reply) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const chrome = D.fakeChrome();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, revision: 1, rows: [], more: false } : (reply ? reply(cmd) : { ok: true, revision: 1 })));
  P.PAGES.conversation({ doc, win, chrome, api });
  api.commands.length = 0;
  const m = { api, doc, root: doc.app };
  m.push = async (ai) => { api.push(ai); await flush(); };
  m.role = (role) => D.byRole(m.root, role);
  m.one = (role) => D.one(m.root, role);
  m.sent = () => api.commands.filter((c) => !['ai_session_rows', 'ai_context_tabs', 'ai_context_selection'].includes(c.type));
  m.open = async () => { await m.one('model-button').click(); };
  return m;
}
const part = (el, cls) => { const found = D.all(el, (e) => e.className === cls)[0]; return found ? found.textContent : null; };
const labelOf = (item) => part(item, 'ui-menu-label');
const efforts = (m) => m.role('effort-option').map((e) => [e.attributes['data-level'], labelOf(e), e.attributes['aria-checked']]);
const checked = (m) => efforts(m).filter((e) => e[2] === 'true').map((e) => e[0]);
const label = (m) => part(m.one('model-button'), 'ui-tool-label');

test('effort items: auto first, then the listed levels in the fixed order with their names, between the models and "설정"', async () => {
  const m = mount();
  await m.push(v1Ai());
  await m.open();
  assert.deepEqual(efforts(m), [['auto', '자동 (보통)', 'true'], ['low', '낮음', 'false'], ['medium', '보통', 'false'], ['high', '높음', 'false'], ['max', '최대', 'false']]);
  assert.deepEqual(m.role('effort-option').map((e) => e.attributes.role), Array(5).fill('menuitemradio'));
  const panel = m.one('model-menu');
  const roles = D.all(panel, (e) => ['model-option', 'effort-option', 'fast-mode', 'model-settings'].includes(e.attributes['data-role'])).map((e) => e.attributes['data-role']);
  assert.deepEqual(roles, ['model-option', 'model-option', 'effort-option', 'effort-option', 'effort-option', 'effort-option', 'effort-option', 'fast-mode', 'model-settings']);
  assert.deepEqual(D.all(panel, (e) => e.className === 'ui-menu-heading').map((e) => e.textContent), ['추론 강도', '옵션']);
});

test('names of every level; a level that does not exist is ignored', async () => {
  const m = mount();
  await m.push(v1Ai({}, { models: [{ id: 'gpt-x', name: 'GPT X', thinking_levels: ['max', 'xhigh', 'high', 'medium', 'low', 'minimal', 'off', 'bogus'] }] }));
  await m.open();
  assert.deepEqual(efforts(m).map((e) => e[1]), ['자동', '끔', '최소', '낮음', '보통', '높음', '매우 높음', '최대']);
});

test('the checked item: the choice of the session; nothing chosen is auto, with the default of the model named; the default for a draft', async () => {
  const m = mount();
  await m.push(v1Ai({ thinking_level: 'high', effective_thinking_level: 'high' }));
  await m.open();
  assert.deepEqual(checked(m), ['high']);
  // nothing chosen: "자동", even when the model then works at a level of its own
  await m.push(v1Ai({ thinking_level: null, effective_thinking_level: 'medium' }));
  assert.deepEqual(checked(m), ['auto']);
  assert.equal(label(m), 'GPT X');
  // the model list says what the model does by itself (보통 for GPT X): it is named next to "자동"
  assert.equal(efforts(m)[0][1], '자동 (보통)');
  await m.push(v1Ai({ thinking_level: null, effective_thinking_level: null }, { models: MODELS.map((item) => ({ ...item, default_thinking_level: null })) }));
  assert.equal(efforts(m)[0][1], '자동');
  const own = MODELS.map((item) => (item.id === 'gpt-x' ? { ...item, default_thinking_level: 'low' } : item));
  await m.push(v1Ai({ thinking_level: null, effective_thinking_level: 'low' }, { models: own }));
  assert.deepEqual(checked(m), ['auto']);
  assert.equal(efforts(m)[0][1], '자동 (낮음)');
  assert.equal(label(m), 'GPT X');
  await m.push(v1Ai({ thinking_level: 'xhigh', effective_thinking_level: 'high' }));
  assert.deepEqual(checked(m), ['high'], 'a level the model does not list is not shown as chosen');
  await m.push(v1Ai({ thinking_level: null, effective_thinking_level: null }));
  assert.deepEqual(checked(m), ['auto']);
  await m.push(draftAi({ agent_settings: settings({ default_thinking_level: 'low' }) }));
  assert.deepEqual(checked(m), ['low']);
  await m.push(draftAi({ agent_settings: settings({ default_thinking_level: 'max' }), model: 'gpt-y' }));
  assert.deepEqual(checked(m), ['auto'], 'the default is not listed by gpt-y');
  assert.deepEqual(efforts(m).map((e) => e[0]), ['auto', 'low']);
});

test('a choice with an open session sets the session and then the account default; the checked one sends nothing; auto sends null', async () => {
  const m = mount();
  await m.push(v1Ai());
  await m.open();
  await m.role('effort-option')[3].click();
  await flush();
  // the session first, then the default the next new conversation starts from
  assert.deepEqual(m.sent(), [{ type: 'ai_session_set', conversation_id: 'c1', thinking_level: 'high' },
    { type: 'ai_permission_settings_set', default_thinking_level: 'high' }]);
  m.api.commands.length = 0;
  await m.push(v1Ai({ thinking_level: 'high' }));
  await m.open();
  await m.role('effort-option')[3].click();
  await flush();
  assert.deepEqual(m.sent(), []);
  await m.open();
  await m.role('effort-option')[0].click();
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_session_set', conversation_id: 'c1', thinking_level: null },
    { type: 'ai_permission_settings_set', default_thinking_level: null }]);
});

test('a choice without a session sets the account default', async () => {
  const m = mount();
  await m.push(draftAi());
  await m.open();
  await m.role('effort-option')[2].click();
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_permission_settings_set', default_thinking_level: 'medium' }]);
  m.api.commands.length = 0;
  await m.open();
  await m.role('fast-mode')[0].click();
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_permission_settings_set', default_fast_mode: true }]);
});

test('fast mode: a switch only for a model that supports it; it follows the state and sends the new value', async () => {
  const m = mount();
  await m.push(v1Ai({ fast_mode: false }));
  await m.open();
  const item = m.one('fast-mode');
  assert.equal(labelOf(item), '빠른 모드');
  assert.equal(item.attributes.role, 'menuitemcheckbox');
  assert.equal(item.attributes['aria-checked'], 'false');
  assert.equal(item.attributes.title, '훨씬 빠르지만 사용량을 더 씁니다');
  await item.click();
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_session_set', conversation_id: 'c1', fast_mode: true },
    { type: 'ai_permission_settings_set', default_fast_mode: true }]);
  m.api.commands.length = 0;
  await m.push(v1Ai({ fast_mode: true }));
  assert.equal(m.one('fast-mode').attributes['aria-checked'], 'true');
  await m.one('fast-mode').click();
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_session_set', conversation_id: 'c1', fast_mode: false },
    { type: 'ai_permission_settings_set', default_fast_mode: false }]);
  await m.push(v1Ai({ fast_mode: true }, { model: 'gpt-y' }));
  assert.equal(m.role('fast-mode').length, 0, 'gpt-y does not support it');
});

test('the button label shows the effort and the fast mark; it follows the state', async () => {
  const m = mount();
  await m.push(v1Ai());
  assert.equal(label(m), 'GPT X');
  await m.push(v1Ai({ thinking_level: 'high', effective_thinking_level: 'high' }));
  assert.equal(label(m), 'GPT X · 높음');
  assert.equal(m.one('model-button').attributes['aria-label'], '모델: GPT X · 높음');
  await m.push(v1Ai({ thinking_level: 'high', effective_thinking_level: 'high', fast_mode: true }));
  assert.equal(label(m), 'GPT X · 높음 · 빠름');
  await m.push(v1Ai({ fast_mode: true }));
  assert.equal(label(m), 'GPT X · 빠름');
  await m.push(draftAi({ agent_settings: settings({ default_thinking_level: 'low' }) }));
  assert.equal(label(m), 'GPT X · 낮음');
});

test('while a run goes on the effort and fast items stay enabled and the models rest', async () => {
  const m = mount();
  await m.push(v1Ai({ status: 'running' }, { running: true }));
  // the button stays usable during a run, so the menu can be opened then
  assert.equal(m.one('model-button').disabled, false);
  await m.open();
  await m.push(v1Ai({ status: 'running', thinking_level: 'low' }, { running: true }));
  assert.equal(m.role('effort-option').some((e) => e.attributes['aria-disabled'] === 'true'), false);
  assert.equal(m.one('fast-mode').attributes['aria-disabled'], undefined);
  assert.equal(m.role('model-option').every((e) => e.attributes['aria-disabled'] === 'true'), true);
});

test('a failed reply shows the notice of the command and the menu shows the real state again', async () => {
  const m = mount((cmd) => (cmd.type === 'ai_session_set' ? { ok: false, error: '저장하지 못했습니다', revision: 1 } : { ok: true, revision: 1 }));
  await m.push(v1Ai({ thinking_level: 'low' }));
  await m.open();
  await m.role('effort-option')[3].click();
  await flush();
  assert.match(m.one('error').textContent, /저장하지 못했습니다/);
  // the session refused: the account default is left alone
  assert.equal(m.sent().some((cmd) => cmd.type === 'ai_permission_settings_set'), false);
  await m.open();
  assert.deepEqual(checked(m), ['low']);
  await m.one('fast-mode').click();
  await flush();
  assert.equal(m.one('fast-mode').attributes['aria-checked'], 'false', 'the switch shows the state again');
});

test('no effort or fast items outside the new runtime', async () => {
  const m = mount();
  await m.push(D.sampleAi({ models: MODELS }));
  assert.equal(m.role('effort-option').length, 0);
  assert.equal(m.role('fast-mode').length, 0);
});
