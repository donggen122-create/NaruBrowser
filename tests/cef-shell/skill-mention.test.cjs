'use strict';
// "+" -> "스킬 언급" of the v1 composer (docs/CEF_R7_SKILLS.md, mention): metadata fetched when pressed, one editable
// [$name](<SKILL.md path>) put at the selection of the draft, nothing sent or changed.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const A = require(path.join(ext, 'session-attach.js'));

const flush = async () => { for (let i = 0; i < 6; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
const skill = (name, over = {}) => ({ name, description: `${name} 설명`, enabled: true, source: 'user', internal: false, site_specific: false, path: `C:\\naru\\skills\\user\\${name}\\SKILL.md`, ...over });

function v1Ai(over = {}) {
  const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.session = { id: 'c1', status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: 0, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null, ...over };
  return ai;
}

// opts.account / opts.project: replies of ai_skills_list (a value or a function of the command); opts.gate: promise the
// account reply waits for.
function mount(opts = {}) {
  const state = { account: opts.account || { ok: true, skills: [] }, project: opts.project || { ok: true, skills: [] }, gate: opts.gate || null };
  const doc = D.makeDoc();
  const win = D.fakeWin();
  win.Event = class { constructor(type) { this.type = type; } };
  const chrome = D.fakeChrome();
  chrome.tabs.query = async () => [];
  const api = D.fakeApi(async (cmd) => {
    if (cmd.type === 'ai_side_chat_state') return { ok: true, side_chats: [], session: null };
    if (cmd.type === 'ai_session_rows') return { ok: true, revision: 1, rows: [], more: false };
    if (cmd.type === 'ai_context_tabs') return { ok: true, revision: 1, tabs: [] };
    if (cmd.type === 'ai_context_selection') return { ok: true, revision: 1, selection: null };
    if (cmd.type === 'ai_skills_list') {
      if (state.gate && !cmd.project_id) await state.gate;
      const reply = cmd.project_id ? state.project : state.account;
      return typeof reply === 'function' ? reply(cmd) : reply;
    }
    return { ok: true, revision: 1 };
  });
  P.PAGES.conversation({ doc, win, chrome, api });
  api.commands.length = 0;
  const m = { api, doc, state, root: doc.app };
  m.one = (role) => D.one(m.root, role);
  m.role = (role) => D.byRole(m.root, role);
  m.cmds = (type) => api.commands.filter((c) => c.type === type);
  m.push = async (ai) => { api.push(ai); await flush(); };
  m.prompt = () => m.one('prompt');
  m.input = [];
  m.prompt().dispatchEvent = (event) => { m.input.push(event.type); return m.prompt().fire(event.type); };
  m.type = (value, start = value.length, end = start) => { const p = m.prompt(); p.value = value; p.selectionStart = start; p.selectionEnd = end; };
  m.open = async () => { await m.one('attach-add').click(); await m.one('attach-add-skill').click(); await flush(); };
  m.names = () => m.role('mention-option').map((row) => row.attributes['data-skill']);
  m.key = async (key, target = m.one('mention-menu')) => { const e = await target.fire('keydown', { key }); await flush(); return e; };
  m.sent = () => api.commands.filter((c) => c.type === 'ai_send' || c.type === 'ai_side_chat_send');
  return m;
}

test('the entry is in the "+" menu, and nothing about skills is read until it is pressed', async () => {
  const m = mount({ account: { ok: true, skills: [skill('보고')] } });
  await m.push(v1Ai());
  await m.one('attach-add').click();
  assert.equal(D.text(m.one('attach-add-skill')).includes('스킬 언급'), true);
  assert.equal(m.cmds('ai_skills_list').length, 0, 'opening "+" asks nothing');
  assert.equal(m.one('mention-menu').hidden, true);
  await m.one('attach-add-skill').click();
  await flush();
  assert.equal(m.cmds('ai_skills_list').length, 2);
  assert.equal(m.one('mention-menu').hidden, false);
  assert.equal(m.cmds('ai_skills_read').length, 0, 'bodies are never read');
});

test('lists the account without a scope and the registered bound project; user > built-in > project; only usable skills', async () => {
  const m = mount({
    account: { ok: true, skills: [
      skill('dup', { source: 'builtin', path: 'C:\\naru\\skills\\builtin\\dup\\SKILL.md' }),
      skill('dup', { path: 'C:\\naru\\skills\\user\\dup\\SKILL.md' }),
      skill('Both', { source: 'builtin', path: 'C:\\naru\\skills\\builtin\\both\\SKILL.md' }),
      skill('off', { enabled: false }), skill('inner', { internal: true }), skill('site', { site_specific: true }),
      skill('shadowed', { enabled: false }),
      skill('relative', { path: 'skills\\relative\\SKILL.md' }),
      skill('from-project', { source: 'project' }),
    ] },
    project: { ok: true, skills: [
      skill('both', { source: 'project', path: 'C:\\naru\\projects\\p1\\.agents\\skills\\both\\SKILL.md' }),
      skill('shadowed', { source: 'project', path: 'C:\\naru\\projects\\p1\\.agents\\skills\\shadowed\\SKILL.md' }),
      skill('only-project', { source: 'project', path: 'C:\\naru\\projects\\p1\\.agents\\skills\\only\\SKILL.md' }),
      skill('wrong-source', { source: 'user' }),
    ] },
  });
  await m.push(v1Ai());
  await m.open();
  assert.deepEqual(m.cmds('ai_skills_list'), [{ type: 'ai_skills_list' }, { type: 'ai_skills_list', project_id: 'p1' }]);
  assert.deepEqual(m.names(), ['Both', 'dup', 'only-project']);
  const dup = m.role('mention-option').find((row) => row.attributes['data-skill'] === 'dup');
  assert.equal(dup.attributes['data-source'], 'user');
});

test('a conversation without a registered project asks the account only', async () => {
  const m = mount({ account: { ok: true, skills: [skill('a')] } });
  const ai = v1Ai();
  ai.workspace.project_id = 'gone';
  await m.push(ai);
  await m.open();
  assert.deepEqual(m.cmds('ai_skills_list'), [{ type: 'ai_skills_list' }]);
  assert.deepEqual(m.names(), ['a']);
});

test('a choice inserts the link at the selection, keeps the rest, the focus and the caret; nothing is sent', async () => {
  const m = mount({ account: { ok: true, skills: [skill('보고'), skill('zeta')] } });
  await m.push(v1Ai());
  m.type('앞 선택 뒤', 2, 4);
  await m.open();
  assert.equal(m.doc.activeElement, m.one('mention-search'));
  await m.role('mention-option')[0].click();
  const link = '[$보고](<C:\\naru\\skills\\user\\보고\\SKILL.md>)';
  assert.equal(m.prompt().value, `앞 ${link} 뒤`);
  assert.deepEqual(m.prompt().selection, [2 + link.length, 2 + link.length]);
  assert.equal(m.doc.activeElement, m.prompt());
  assert.equal(m.one('mention-menu').hidden, true);
  assert.ok(m.input.includes('input'), 'the normal input event runs');
  assert.deepEqual(m.sent(), []);
  assert.deepEqual(m.api.commands.map((c) => c.type).filter((t) => t.startsWith('ai_skills_') && t !== 'ai_skills_list'), []);
  // a caret without a selection inserts, a second pick adds a second link
  m.type(`x${'y'}`, 1, 1);
  await m.open();
  await m.role('mention-option')[1].click();
  assert.equal(m.prompt().value.startsWith('x[$zeta]('), true);
  assert.equal(m.prompt().value.endsWith('>)y'), true);
});

test('keyboard: type to search, arrows and Enter choose, Escape cancels and leaves the draft', async () => {
  const m = mount({ account: { ok: true, skills: [skill('alpha'), skill('beta'), skill('gamma', { description: '찾는 말' })] } });
  await m.push(v1Ai());
  m.type('초안', 1);
  await m.open();
  await m.key('Escape');
  assert.equal(m.one('mention-menu').hidden, true);
  assert.equal(m.prompt().value, '초안');
  assert.equal(m.doc.activeElement, m.prompt());
  await m.open();
  assert.deepEqual(m.names(), ['alpha', 'beta', 'gamma']);
  m.one('mention-search').value = '찾는';
  await m.one('mention-search').fire('input');
  assert.deepEqual(m.names(), ['gamma']);
  m.one('mention-search').value = '없음';
  await m.one('mention-search').fire('input');
  assert.equal(m.one('mention-empty').textContent, '맞는 스킬이 없습니다.');
  m.one('mention-search').value = '';
  await m.one('mention-search').fire('input');
  await m.key('ArrowDown');
  await m.key('ArrowDown');
  assert.equal(m.role('mention-option')[2].attributes['aria-selected'], 'true');
  await m.key('ArrowDown');
  assert.equal(m.role('mention-option')[0].attributes['aria-selected'], 'true', 'wraps');
  await m.key('ArrowUp');
  const enter = await m.key('Enter');
  assert.equal(enter.prevented, true);
  assert.equal(m.prompt().value.startsWith('초[$gamma]('), true);
  assert.deepEqual(m.sent(), []);
  await m.open();
  await m.one('mention-cancel').click();
  assert.equal(m.one('mention-menu').hidden, true);
});

test('empty and error states', async () => {
  const empty = mount();
  await empty.push(v1Ai());
  await empty.open();
  assert.equal(empty.one('mention-empty').textContent, '사용할 수 있는 스킬이 없습니다.');
  const failed = mount({ account: { ok: false, error: '읽지 못했습니다.' } });
  await failed.push(v1Ai());
  await failed.open();
  assert.equal(failed.one('mention-error').textContent, '읽지 못했습니다.');
  const bare = mount({ account: { ok: false } });
  await bare.push(v1Ai());
  await bare.open();
  assert.equal(bare.one('mention-error').textContent, '스킬 목록을 불러오지 못했습니다.');
  // a failing project list keeps the account's skills
  const part = mount({ account: { ok: true, skills: [skill('a')] }, project: { ok: false, error: 'x' } });
  await part.push(v1Ai());
  await part.open();
  assert.deepEqual(part.names(), ['a']);
});

test('a stale reply is ignored: another conversation, another project, a closed menu, an older open', async () => {
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const m = mount({ gate, account: { ok: true, skills: [skill('late')] } });
  await m.push(v1Ai());
  m.type('draft');
  await m.open();
  assert.equal(m.one('mention-empty').textContent, '스킬 목록을 불러오는 중입니다.');
  const other = v1Ai();
  other.workspace.project_id = null; // bound elsewhere now
  await m.push(other);
  assert.equal(m.one('mention-menu').hidden, true);
  release();
  await flush();
  assert.equal(m.one('mention-menu').hidden, true, 'the late reply does not open it again');
  assert.deepEqual(m.names(), []);

  // cancelled before the reply, then opened again: the first reply must not fill the second
  let first;
  const gate1 = new Promise((resolve) => { first = resolve; });
  const n = mount({ gate: gate1, account: { ok: true, skills: [skill('x')] } });
  await n.push(v1Ai());
  await n.open();
  await n.key('Escape');
  n.state.gate = null;
  n.state.account = { ok: true, skills: [skill('y')] };
  await n.open();
  assert.deepEqual(n.names(), ['y']);
  first();
  await flush();
  assert.deepEqual(n.names(), ['y']);
});

test('it never offers a project of another conversation: the project id is the bound one, and a new snapshot closes the menu', async () => {
  const m = mount({ account: { ok: true, skills: [skill('a')] }, project: { ok: true, skills: [skill('p', { source: 'project', path: 'C:\\p\\SKILL.md' })] } });
  const ai = v1Ai();
  ai.workspace.projects.push({ id: 'p2', name: '다른', instructions: '' });
  ai.workspace.project_id = 'p2';
  await m.push(ai);
  await m.open();
  assert.deepEqual(m.cmds('ai_skills_list').map((c) => c.project_id), [undefined, 'p2']);
});

test('the prompt limit: a link that does not fit is refused and the draft stays', async () => {
  const m = mount({ account: { ok: true, skills: [skill('a')] } });
  await m.push(v1Ai());
  const full = 'x'.repeat(A.MAX_MESSAGE_CHARS - 5);
  m.type(full);
  await m.open();
  await m.role('mention-option')[0].click();
  assert.equal(m.prompt().value, full);
  assert.equal(m.one('attach-note').textContent, '메시지는 256,000자까지 보낼 수 있습니다.');
  // replacing a long selection makes room
  m.type(full, 0, full.length);
  await m.open();
  await m.role('mention-option')[0].click();
  assert.equal(m.prompt().value, A.skillLink(skill('a')));
});

test('links: Windows separators, escaped label, safe destination, unusable paths left out', () => {
  assert.equal(A.skillLink(skill('a', { path: 'C:/naru/skills/user/a/SKILL.md' })), '[$a](<C:\\naru\\skills\\user\\a\\SKILL.md>)');
  assert.equal(A.skillLink(skill('x]y[z\\`<b>\n두줄', { path: 'C:\\s\\a\\SKILL.md' })), '[$x\\]y\\[z\\\\\\`\\<b\\> 두줄](<C:\\s\\a\\SKILL.md>)');
  assert.equal(A.skillLink(skill('a', { path: 'C:\\a\\b>c\\SKILL.md' })), '[$a](<C:\\a\\b%3Ec\\SKILL.md>)');
  assert.equal(A.skillLink(skill('a', { path: '\\\\srv\\share\\a\\SKILL.md' })), '[$a](<\\\\srv\\share\\a\\SKILL.md>)');
  for (const bad of ['', 'rel\\SKILL.md', 'C:\\a\\notes.txt', 'C:\\a\n\\SKILL.md', 'C:\\a\\SKILL.md\u0000']) assert.equal(A.skillLink(skill('a', { path: bad })), null, JSON.stringify(bad));
  assert.equal(A.skillLink({ name: '   ', path: 'C:\\a\\SKILL.md' }), null);
  assert.deepEqual(A.skillChoices([skill('B'), skill('a')], []).map((s) => s.name), ['a', 'B']);
});
