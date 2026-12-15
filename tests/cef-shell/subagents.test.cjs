'use strict';
// R13-1: the subagents of a conversation on the page (docs/CEF_R13_SUBAGENTS.md 2.6): the block of a turn, the
// conversation of a subagent (in no list, read only, with the way back) and the lines of `resume` and `list_models`.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const M = require(path.join(ext, 'session-model.js'));
const V = require(path.join(ext, 'ai-view.js'));

// ---- fixtures -----------------------------------------------------------------------------------

function log() {
  let id = 0;
  let ts = 1000;
  return {
    rows: [],
    add(role, extra = {}) { ts += 100; const r = { id: (id += 10), role, timestamp: ts, ...extra }; this.rows.push(r); return r; },
    start(turnId = 't1') { return this.add('turn-lifecycle', { event: 'start', turnId, runId: 'r1' }); },
    end(turnId = 't1') { return this.add('turn-lifecycle', { event: 'end', turnId, runId: 'r1' }); },
    user(text) { return this.add('user', { content: [{ type: 'text', text }] }); },
    asst(content, stopReason = 'stop') { return this.add('assistant', { content, stopReason }); },
    result(toolCallId, text, details = {}, isError = false) { return this.add('toolResult', { toolCallId, toolName: 'subagent', content: [{ type: 'text', text }], details, isError }); },
  };
}
const call = (id, args) => ({ type: 'toolCall', id, name: 'subagent', arguments: args });
const answer = (text) => ({ type: 'text', text, phase: 'final_answer' });
const spawn = (description, extra = {}) => ({ action: 'spawn', description, prompt: `${description}를 해 줘`, ...extra });
const item = (n, over = {}) => ({ task_id: `k${n}`, tool_call_id: `s${n}`, description: n === 1 ? '첫째 조사' : '둘째 조사', profile: n === 1 ? 'default' : 'code_explorer', model: 'openai-codex/gpt-x', status: 'running', started_at_ms: 2000, finished_at_ms: null, activity: '', ...over });
const done = (n, text) => item(n, { status: 'completed', finished_at_ms: 9000, activity: text });
const resultText = (n, body) => `<subagent_result task_id="k${n}" status="completed" model="openai-codex/gpt-x">\n${body}\n</subagent_result>`;
const details = (n) => ({ action: 'spawn', task_id: `k${n}`, description: n === 1 ? '첫째 조사' : '둘째 조사', profile: 'default', model: 'openai-codex/gpt-x', status: 'completed' });

// A turn that started two subagents and is still waiting for them.
function waiting() {
  const l = log();
  l.start();
  l.user('두 가지를 조사해 줘');
  l.asst([call('s1', spawn('첫째 조사')), call('s2', spawn('둘째 조사', { subagent_profile: 'code_explorer' }))], 'toolUse');
  return l;
}
// The same turn with both results and the answer of the parent.
function finished() {
  const l = waiting();
  l.result('s1', resultText(1, '첫째 결과'), details(1));
  l.result('s2', resultText(2, '둘째 결과'), details(2));
  l.asst([answer('둘 다 끝났습니다.')]);
  l.end();
  return l;
}
const build = (rows, session) => M.buildSessionModel({ rows, session, now: 100000 });
const blocks = (turn) => turn.body.filter((e) => e.type === 'steps').flatMap((e) => e.lines).filter((line) => line.type === 'agents');
const plain = (turn) => turn.body.filter((e) => e.type === 'steps').flatMap((e) => e.lines).filter((line) => line.type !== 'agents');

// ---- the model ----------------------------------------------------------------------------------

test('two spawn calls of one message are one block; a line shows what the core says about its subagent', () => {
  const model = build(waiting().rows, { status: 'running', subagents: [item(1, { activity: '시각 확인' }), item(2)] });
  const turn = model.turns[0];
  const [block] = blocks(turn);
  assert.equal(blocks(turn).length, 1);
  assert.equal(block.title, '하위 에이전트 2개 실행 중');
  assert.equal(block.phase, 'present');
  assert.deepEqual(block.calls.map((line) => [line.agent.taskId, line.agent.description, line.agent.status, line.agent.activity, line.agent.model]), [
    ['k1', '첫째 조사', 'running', '시각 확인', 'openai-codex/gpt-x'],
    ['k2', '둘째 조사', 'running', '', 'openai-codex/gpt-x'],
  ]);
  // The block stays among the rows while the turn runs, and the fold stays open.
  assert.equal(turn.tailGroup, null);
  assert.equal(turn.fold.defaultOpen, true);
  assert.equal(model.indicator.title, '하위 에이전트 기다리는 중');
});

test('when every subagent has ended the block says so, with the start of each answer', () => {
  const model = build(finished().rows, { status: 'idle', subagents: [done(1, '첫째 결과'), done(2, '둘째 결과')] });
  const [block] = blocks(model.turns[0]);
  assert.equal(block.title, '하위 에이전트 2개 실행함');
  assert.equal(block.phase, 'past');
  assert.deepEqual(block.calls.map((line) => [line.agent.status, line.agent.activity, line.agent.finishedAt]), [['completed', '첫째 결과', 9000], ['completed', '둘째 결과', 9000]]);
  assert.equal(model.turns[0].answer.text, '둘 다 끝났습니다.');
});

test('one subagent that still runs keeps the block "실행 중"; a status the page does not know is taken as ended', () => {
  const model = build(waiting().rows, { status: 'running', subagents: [done(1, '끝'), item(2)] });
  assert.equal(blocks(model.turns[0])[0].title, '하위 에이전트 2개 실행 중');
  const odd = build(finished().rows, { status: 'idle', subagents: [item(1, { status: 'weird' }), done(2, '끝')] });
  assert.equal(blocks(odd.turns[0])[0].calls[0].agent.status, 'completed');
});

test('without the list of the core a line is drawn from the call and its result', () => {
  const model = build(finished().rows, { status: 'idle' });
  const [first] = blocks(model.turns[0])[0].calls;
  assert.deepEqual([first.agent.taskId, first.agent.description, first.agent.status, first.agent.model], ['k1', '첫째 조사', 'completed', 'openai-codex/gpt-x']);
  // A call that was stopped before any result, in a turn that no longer runs.
  const stopped = build(waiting().rows, { status: 'interrupted' });
  assert.deepEqual(blocks(stopped.turns[0])[0].calls.map((line) => [line.agent.status, line.agent.activity]), [['stopped', '중단됨'], ['stopped', '중단됨']]);
});

test('a spawn that was refused is a failed line that says why, and no error of the turn', () => {
  const l = log();
  l.start();
  l.user('하나 더');
  l.asst([call('s1', spawn('아홉째'))], 'toolUse');
  l.result('s1', 'Too many active subagents for this conversation (limit: 8). Wait for one to finish.', {}, true);
  l.asst([answer('더는 만들 수 없습니다.')]);
  l.end();
  const turn = build(l.rows, { status: 'idle', subagents: [] }).turns[0];
  const [line] = blocks(turn)[0].calls;
  assert.equal(line.agent.status, 'failed');
  assert.match(line.agent.activity, /^Too many active subagents/);
  assert.equal(turn.fold.hasErrorResult, false);
});

test('a long activity is one line of at most 100 characters', () => {
  const model = build(waiting().rows, { status: 'running', subagents: [item(1, { activity: `줄 하나\n${'가'.repeat(300)}` }), item(2)] });
  const { activity } = blocks(model.turns[0])[0].calls[0].agent;
  assert.equal(activity.includes('\n'), false);
  assert.equal(activity.length, 101); // 100 characters and the mark that it was cut
});

test('while a tool call of a subagent goes on, the line says in the words of the page what that tool is doing', () => {
  const says = (activity_tool, activity = '') => {
    const model = build(waiting().rows, { status: 'running', subagents: [item(1, { activity, activity_tool }), item(2)] });
    return blocks(model.turns[0])[0].calls[0].agent.activity;
  };
  assert.equal(says('read_file', 'C:\\work\\notes.md'), 'notes.md 읽는 중');
  assert.equal(says('edit_file', 'docs/plan.md'), 'plan.md 고치는 중');
  assert.equal(says('repl', '검색 결과 열기'), '검색 결과 열기');
  assert.equal(says('repl'), '코드 실행 중');
  assert.equal(says('webfetch', 'https://example.com/a?b=1'), 'example.com 가져오는 중');
  assert.equal(says('webfetch'), '웹 페이지 가져오는 중');
  assert.equal(says('history_search'), '방문 기록 검색 중');
  assert.equal(says('mcp__files__list', '목록'), 'mcp__files__list');
  // A tool whose line is never drawn is not named here either.
  assert.equal(says('get_time'), '생각 중');
  assert.equal(says('write_todos', '할 일'), '생각 중');
  // Without a tool the line of the core is shown as it is.
  assert.equal(says(null, '생각 중'), '생각 중');
});

test('spawn calls with another tool between them are two blocks, and a block is never folded into a group', () => {
  const l = log();
  l.start();
  l.user('차례로');
  l.asst([call('s1', spawn('첫째 조사')), { type: 'toolCall', id: 'r1', name: 'read_file', arguments: { path: 'a.txt' } }, { type: 'toolCall', id: 'r2', name: 'read_file', arguments: { path: 'b.txt' } }, call('s2', spawn('둘째 조사'))], 'toolUse');
  l.result('s1', resultText(1, '첫째 결과'), details(1));
  l.add('toolResult', { toolCallId: 'r1', toolName: 'read_file', content: [{ type: 'text', text: 'a' }], details: {}, isError: false });
  l.add('toolResult', { toolCallId: 'r2', toolName: 'read_file', content: [{ type: 'text', text: 'b' }], details: {}, isError: false });
  l.result('s2', resultText(2, '둘째 결과'), details(2));
  l.asst([answer('끝')]);
  l.end();
  const turn = build(l.rows, { status: 'idle', subagents: [done(1, '첫째 결과'), done(2, '둘째 결과')] }).turns[0];
  assert.deepEqual(turn.body.filter((e) => e.type === 'steps').flatMap((e) => e.lines).map((line) => line.type), ['agents', 'group', 'agents']);
  assert.deepEqual(blocks(turn).map((block) => block.title), ['하위 에이전트 1개 실행함', '하위 에이전트 1개 실행함']);
});

test('a resume call is an ordinary line that names the subagent; a list_models call is not drawn', () => {
  const l = finished();
  l.start('t2');
  l.user('이어서');
  l.asst([call('m1', { action: 'list_models' }), call('u1', { action: 'resume', task_id: 'k1', prompt: '한 줄 더' })], 'toolUse');
  l.result('m1', 'openai-codex/gpt-x — GPT X', { action: 'list_models' });
  l.result('u1', resultText(1, '한 줄 더 결과'), { ...details(1), action: 'resume' });
  l.asst([answer('이어 갔습니다.')]);
  l.end('t2');
  const turn = build(l.rows, { status: 'idle', subagents: [done(1, '한 줄 더 결과'), done(2, '둘째 결과')] }).turns[1];
  assert.equal(blocks(turn).length, 0);
  const lines = plain(turn);
  assert.deepEqual(lines.map((line) => [line.name, line.title]), [['subagent', '하위 에이전트 이어 감 · 첫째 조사']]);
  // While it runs, and when it fails.
  const going = log();
  going.start();
  going.user('이어서');
  going.asst([call('u1', { action: 'resume', task_id: 'k1', prompt: '한 줄 더' })], 'toolUse');
  const live = build(going.rows, { status: 'running', subagents: [item(1)] });
  assert.equal(live.indicator.title, '하위 에이전트 이어 가는 중 · 첫째 조사');
  going.result('u1', 'This subagent is still running.', {}, true);
  going.asst([answer('아직 도는 중입니다.')]);
  going.end();
  assert.equal(plain(build(going.rows, { status: 'idle', subagents: [item(1)] }).turns[0])[0].title, '하위 에이전트를 이어 가지 못함 · 첫째 조사');
});

test('while the arguments of a call are still arriving, what has arrived decides the line', () => {
  const live = (text) => build(log().rows, { status: 'running', live: { timestamp: 5000, parts: [{ type: 'toolCall', id: 's1', name: 'subagent', arguments: text }] }, subagents: [] });
  const spawning = live('{"action":"spawn","description":"첫째 조');
  assert.equal(blocks(spawning.turns[0])[0].calls[0].agent.description, '첫째 조');
  // list_models is hidden as soon as its action is known.
  const listing = live('{"action":"list_models","qu');
  assert.equal(listing.turns[0].body.flatMap((e) => (e.type === 'steps' ? e.lines : [])).length, 0);
});

test('normalizeSubagents keeps the entries that name a task and finds them by call and by task', () => {
  const found = M.normalizeSubagents({ subagents: [item(1), { tool_call_id: 'x' }, null, item(2, { tool_call_id: '' })] });
  assert.deepEqual([...found.byCall.keys()], ['s1']);
  assert.deepEqual([...found.byTask.keys()], ['k1', 'k2']);
  assert.deepEqual([...M.normalizeSubagents(null).byTask.keys()], []);
});

// ---- the page -----------------------------------------------------------------------------------

const flush = async () => { for (let i = 0; i < 6; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
const lastId = (rows) => (rows.length ? rows[rows.length - 1].id : 0);
const child = (n, over = {}) => ({ id: `k${n}`, title: n === 1 ? '첫째 조사' : '둘째 조사', project_id: 'p1', provider: 'openai-codex', model: 'gpt-x', archived: false, updated_at: 3, runtime: 'v1', subagent: { parent_id: 'c1', description: n === 1 ? '첫째 조사' : '둘째 조사', profile: n === 1 ? 'default' : 'code_explorer', read_only: n !== 1 }, ...over });
// The state of the core: `shown` is the conversation on the screen (the parent `c1` or a child).
function ai(rows, sessionOver = {}, shown = 'c1', children = [child(1), child(2)]) {
  const state = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } });
  state.workspace.conversations[0].runtime = 'v1';
  state.workspace.conversations.push(...children);
  state.workspace.active_id = shown;
  state.session = { id: shown, status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: lastId(rows), transcript_revision: 0, live: null, todos: [], queued: [], steering: [], retry: null, error: null, subagents: [], ...sessionOver };
  return state;
}
function mount(name = 'conversation') {
  const state = { rows: [] };
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const api = D.fakeApi((cmd) => {
    if (cmd.type === 'ai_session_rows') {
      const after = cmd.after === null || cmd.after === undefined ? -1 : cmd.after;
      return { ok: true, revision: 1, rows: state.rows.filter((r) => r.id > after), more: false };
    }
    return { ok: true, revision: 1 };
  });
  const view = P.PAGES[name]({ doc, win, chrome: D.fakeChrome(), api });
  api.commands.length = 0;
  const m = { api, doc, root: doc.app, ctrl: view.ctrl };
  m.push = async (rows, state_) => { state.rows = rows; api.push(state_); await flush(); };
  m.role = (role) => D.byRole(m.root, role);
  m.one = (role) => D.one(m.root, role);
  m.selects = () => api.commands.filter((c) => c.type === 'ai_select_conversation');
  return m;
}

test('the normalized state keeps the conversations of subagents apart from the list of conversations', () => {
  const state = V.normalizeAi(ai([]));
  assert.deepEqual(state.workspace.conversations.map((c) => c.id), ['c1', 'c2', 'c3']);
  assert.deepEqual(state.workspace.subagents.map((c) => c.id), ['k1', 'k2']);
  assert.equal(V.activeSubagent(state), null);
  assert.equal(V.activeSubagent(V.normalizeAi(ai([], {}, 'k2'))).id, 'k2');
  // A mark that names no parent marks nothing.
  assert.equal(V.isSubagent({ id: 'x', subagent: {} }), false);
  assert.equal(V.isSubagent({ id: 'x' }), false);
});

test('the block of a turn lists its subagents; a line opens the conversation of that subagent', async () => {
  const m = mount();
  const rows = finished().rows;
  await m.push(rows, ai(rows, { subagents: [done(1, '첫째 결과'), done(2, '둘째 결과')] }));
  // (A turn this short has no fold header: its rows are simply there.)
  assert.equal(m.role('fold-toggle').length, 0);
  assert.equal(m.one('agents-title').textContent, '하위 에이전트 2개 실행함');
  const lines = m.role('agent-line');
  assert.deepEqual(lines.map((line) => [line.attributes['data-task'], line.attributes['data-status']]), [['k1', 'completed'], ['k2', 'completed']]);
  assert.deepEqual(m.role('agent-name').map((el) => el.textContent), ['첫째 조사', '둘째 조사']);
  assert.deepEqual(m.role('agent-activity').map((el) => el.textContent), ['첫째 결과', '둘째 결과']);
  // The model without its provider, and how long the run took.
  assert.deepEqual(m.role('agent-meta').map((el) => el.textContent), ['gpt-x · 7초', 'gpt-x · 7초']);
  const buttons = m.role('agent-open');
  assert.equal(buttons.length, 2);
  assert.equal(buttons[0].tagName, 'BUTTON');
  await buttons[1].click();
  assert.deepEqual(m.selects(), [{ type: 'ai_select_conversation', id: 'k2' }]);
});

test('a subagent whose conversation is gone is a line that cannot be pressed; one that runs says "생각 중" until it does something', async () => {
  const m = mount();
  const rows = waiting().rows;
  await m.push(rows, ai(rows, { status: 'running', subagents: [item(1), item(2, { activity: '파일 읽는 중' })] }, 'c1', [child(2)]));
  assert.equal(m.one('agents-title').textContent, '하위 에이전트 2개 실행 중');
  assert.deepEqual(m.role('agent-activity').map((el) => el.textContent), ['생각 중', '파일 읽는 중']);
  assert.equal(m.role('agent-open').length, 1);
  assert.equal(m.role('agent-static').length, 1);
  assert.equal(m.role('agent-open')[0].attributes['aria-label'], '둘째 조사 · 실행 중');
});

test('the conversations of subagents are not in the sidebar; while one is shown the row of its parent is the current one', async () => {
  const m = mount();
  const rows = finished().rows;
  await m.push(rows, ai(rows, {}, 'c1'));
  const titles = () => m.role('conversation-row').map((row) => D.text(row));
  const listed = titles();
  assert.equal(listed.some((text) => text.includes('첫째 조사') || text.includes('둘째 조사')), false);
  await m.push([], ai([], { last_row_id: 10 }, 'k1'));
  assert.deepEqual(titles(), listed);
  const current = D.all(m.root, (el) => el.attributes['aria-current'] === 'true');
  assert.equal(current.length, 1);
  assert.match(D.text(current[0]), /첫 대화/);
});

test('the conversation of a subagent has a band with the way back, its own name in the header, and no composer or menu', async () => {
  const m = mount();
  const rows = finished().rows;
  await m.push(rows, ai(rows, {}, 'c1'));
  assert.equal(m.one('subagent-notice').hidden, true);
  assert.equal(m.one('composer').hidden, false);
  await m.push([{ id: 10, role: 'user', timestamp: 1, content: [{ type: 'text', text: '둘째 주제를 조사해 줘' }] }], ai([], { last_row_id: 10 }, 'k2'));
  const band = m.one('subagent-notice');
  assert.equal(band.hidden, false);
  assert.equal(m.one('subagent-text').textContent, '하위 에이전트 · 둘째 조사 · 읽기 전용');
  assert.equal(m.one('composer').hidden, true);
  assert.equal(m.one('title').textContent, '둘째 조사');
  assert.equal(m.one('title').attributes['aria-disabled'], 'true');
  assert.equal(m.one('conversation-menu-button').parent.hidden, true);
  await m.one('subagent-back').click();
  assert.deepEqual(m.selects(), [{ type: 'ai_select_conversation', id: 'c1' }]);
  // Back in the parent the band is gone and the composer is there again.
  await m.push(rows, ai(rows, {}, 'c1'));
  assert.equal(m.one('subagent-notice').hidden, true);
  assert.equal(m.one('composer').hidden, false);
});

test('the way back rests when the parent is not in the list any more', async () => {
  const m = mount();
  const state = ai([], { last_row_id: 10 }, 'k1');
  state.workspace.conversations = state.workspace.conversations.filter((c) => c.id !== 'c1');
  await m.push([], state);
  assert.equal(m.one('subagent-back').disabled, true);
});

test('the side panel shows the same band, names the subagent in its switcher and does not list it there', async () => {
  const m = mount('sidepanel');
  await m.push([], ai([], { last_row_id: 10 }, 'k1'));
  assert.equal(m.one('subagent-notice').hidden, false);
  assert.equal(m.one('subagent-text').textContent, '하위 에이전트 · 첫째 조사');
  assert.equal(m.one('composer').hidden, true);
  assert.match(D.text(m.one('switcher')), /첫째 조사/);
  await m.one('switcher').click();
  const options = m.role('switcher-option').map((el) => D.text(el));
  assert.equal(options.some((text) => text.includes('조사')), false);
});

const approval = (request) => ({ id: 'approval-1', kind: 'approval', tool_call_id: 's1', can_remember: false, request });

test('a forwarded approval names the child, keeps the original request, and does not remember a decision', async () => {
  const m = mount();
  const rows = waiting().rows;
  const request = { type: 'tool', name: 'write', args: '{"path":"memo.txt"}', subagent: { task_id: 'k1', description: '첫째 조사' } };
  await m.push(rows, ai(rows, { status: 'suspended', suspension: approval(request) }));
  assert.equal(m.one('approval-card-title').textContent, "하위 에이전트 '첫째 조사'의 요청");
  assert.equal(m.one('approval-card').getAttribute('aria-label'), m.one('approval-card-title').textContent);
  assert.equal(m.one('approval-request-action').textContent, 'write');
  assert.equal(m.one('approval-args').textContent, request.args);
  assert.equal(m.one('approval-remember-line').hidden, true);
  assert.deepEqual(m.role('approval-option').map((el) => el.getAttribute('data-verdict')), ['allow', 'deny']);
  await m.role('approval-option')[1].click();
  assert.deepEqual(m.api.commands.filter((c) => c.type === 'ai_session_resolve'), [
    { type: 'ai_session_resolve', conversation_id: 'c1', suspension_id: 'approval-1', response: { verdict: 'deny', always: false } },
  ]);
});

for (const page of ['conversation', 'sidepanel']) {
  test(`a child waiting for approval only shows its waiting notice in the ${page}`, async () => {
    const m = mount(page);
    const suspension = { ...approval({ type: 'file', op: 'write', path: 'memo.txt' }), can_remember: true };
    // Switch directly from the parent card to the child's waiting state.
    await m.push([], ai([], { status: 'suspended', suspension: approval({ ...suspension.request, subagent: { task_id: 'k1', description: '첫째 조사' } }) }));
    assert.equal(m.role('approval-card').length, 1);
    if (page === 'sidepanel') await m.ctrl.send({ type: 'ai_select_conversation', id: 'k1' });
    await m.push([], ai([], { status: 'suspended', suspension }, 'k1'));
    assert.equal(m.role('approval-card').length, 0);
    assert.equal(m.one('subagent-approval-wait').hidden, false);
    assert.equal(m.one('subagent-approval-wait').textContent, '상위 대화에서 승인을 기다립니다.');
    assert.equal(m.one('composer').hidden, true);
    await m.push([], ai([], { status: 'running' }, 'k1'));
    assert.equal(m.one('subagent-approval-wait').hidden, true);
  });
}

test('a child awaiting approval keeps its block active and shows its waiting activity', async () => {
  const l = waiting();
  l.result('s1', '<pending_approval request_id="approval-1">write memo.txt</pending_approval>', { ...details(1), status: 'waiting_approval' });
  l.result('s2', resultText(2, '둘째 결과'), details(2));
  l.asst([answer('승인 대기 중입니다.')]);
  l.end();
  // Verify both sources for the status, including an older transcript without a live subagent list.
  const m = mount();
  for (const subagents of [[], [item(1, { status: 'waiting_approval', activity: '파일 쓰는 중' }), done(2, '둘째 결과')]]) {
    const [block] = blocks(build(l.rows, { status: 'idle', subagents }).turns[0]);
    assert.equal(block.title, '하위 에이전트 2개 실행 중');
    assert.equal(block.phase, 'present');
    assert.equal(block.calls[0].agent.status, 'waiting_approval');
    assert.equal(block.calls[0].agent.activity, '승인 대기 중');
    await m.push(l.rows, ai(l.rows, { subagents }));
    const line = m.role('agent-line')[0];
    assert.equal(line.getAttribute('data-status'), 'waiting_approval');
    assert.equal(D.one(line, 'agent-activity').textContent, '승인 대기 중');
    assert.equal(D.one(line, 'agent-open').getAttribute('aria-label'), '첫째 조사 · 승인 대기 중');
  }
});

const background = (extra = {}) => ({ run_in_background: true, subagent_profile: 'fork_self', ...extra });
const doneNotice = (l, status = 'completed') => l.add('system-message', {
  kind: 'subagent_done',
  subagent_done: { task_id: 'k1', description: '첫째 조사', status },
  content: [{ type: 'text', text: '<subagent_done>서버 결과 본문</subagent_done>' }],
});
const started = () => {
  const l = log();
  l.start();
  l.user('다른 일을 하는 동안 조사해 줘');
  l.asst([call('s1', spawn('첫째 조사', background()))], 'toolUse');
  l.result('s1', '<subagent_started task_id="k1"/>', { ...details(1), profile: 'fork_self', background: true, status: 'running' });
  return l;
};

test('background and fork_self share the usual spawn block, and wait leaves no visible tool line', () => {
  const l = started();
  l.asst([{ type: 'toolCall', id: 'w1', name: 'subagent_wait', arguments: { task_ids: ['k1'] } }], 'toolUse');
  let model = build(l.rows, { status: 'running' });
  const [block] = blocks(model.turns[0]);
  assert.equal(block.calls[0].agent.profile, 'fork_self');
  assert.equal(block.calls[0].agent.background, true);
  assert.equal(block.calls[0].agent.status, 'running');
  assert.deepEqual(plain(model.turns[0]), []);
  assert.equal(model.turns[0].tailGroup, null);
  model = build(l.rows, { status: 'running', subagents: [done(1, '완료')] });
  assert.equal(blocks(model.turns[0])[0].calls[0].agent.status, 'completed');
  const state = M.normalizeSubagents({ subagents: [item(1, { profile: 'fork_self', background: true })] }).byTask.get('k1');
  assert.equal(state.profile, 'fork_self');
  assert.equal(state.background, true);
});

test('completion notices stay visible in a parent turn or open a new turn on an idle parent', async () => {
  const l = started();
  doneNotice(l);
  l.asst([answer('진행 중에 받았습니다.')]);
  l.end();
  l.start('t2');
  doneNotice(l, 'waiting_approval');
  l.asst([answer('두 번째 확인입니다.')]);
  l.end('t2');
  const view = build(l.rows, { status: 'idle' });
  assert.deepEqual(view.turns.map((turn) => turn.body.filter((entry) => entry.type === 'subagent-done').map((entry) => entry.status)), [['completed'], ['waiting_approval']]);
  assert.equal(view.turns[1].answer.text, '두 번째 확인입니다.');
  const m = mount();
  await m.push(l.rows, ai(l.rows));
  const lines = m.role('subagent-done');
  assert.equal(lines.length, 2);
  assert.equal(lines[0].hidden, false);
  assert.match(D.text(lines[0]), /첫째 조사.*끝났습니다/);
  assert.match(D.text(lines[1]), /첫째 조사.*승인을 기다립니다/);
  assert.doesNotMatch(D.text(m.root), /서버 결과 본문/);
  const open = D.one(lines[0], 'subagent-done-open');
  assert.equal(open.textContent, '대화 보기');
  await open.click();
  assert.deepEqual(m.selects(), [{ type: 'ai_select_conversation', id: 'k1' }]);
  await m.push(l.rows, ai(l.rows, {}, 'c1', []));
  assert.equal(m.role('subagent-done-open').length, 0);
});

for (const page of ['conversation', 'sidepanel']) {
  test(`subagent pill groups approval and finished children, stays after the parent stops, and opens a child in the ${page}`, async () => {
    const m = mount(page);
    const pending = item(1, { status: 'waiting_approval', background: true });
    const completed = done(2, '둘째 결과');
    const todos = [{ content: '할 일', status: 'in_progress' }];
    await m.push([], ai([], { status: 'running', todos, subagents: [pending, completed] }));
    const pill = m.one('subagent-pill');
    assert.equal(pill.textContent, '하위 에이전트 1/2개');
    assert.equal(m.one('todo-pill').parent.parent, pill.parent.parent);
    await pill.click();
    const popover = m.one('subagent-popover');
    assert.equal(popover.hidden, false);
    assert.equal(pill.getAttribute('aria-expanded'), 'true');
    const pendingButton = D.one(m.one('subagent-popover-running'), 'subagent-popover-open');
    assert.equal(pendingButton.getAttribute('data-task'), 'k1');
    assert.match(D.text(pendingButton), /승인 대기 중/);
    assert.equal(D.one(m.one('subagent-popover-completed'), 'subagent-popover-open').getAttribute('data-task'), 'k2');

    await m.push([], ai([], { status: 'idle', subagents: [pending, completed] }));
    assert.equal(pill.parent.hidden, false);
    assert.equal(popover.hidden, false);
    let stopped = false;
    await pill.parent.fire('keydown', { key: 'Escape', stopPropagation() { stopped = true; } });
    assert.equal(stopped, true);
    assert.equal(popover.hidden, true);
    assert.equal(m.doc.activeElement, pill);
    await pill.click();
    await pendingButton.click();
    assert.equal(popover.hidden, true);
    assert.deepEqual(m.selects(), [{ type: 'ai_select_conversation', id: 'k1' }]);

    await m.push([], ai([], { status: 'running', subagents: [done(1, '첫째 결과'), completed] }));
    assert.equal(pill.parent.hidden, false);
    assert.equal(pill.textContent, '하위 에이전트 0/2개');
    await m.push([], ai([], { status: 'idle', subagents: [done(1, '첫째 결과'), completed] }));
    assert.equal(pill.parent.hidden, true);
    assert.equal(m.one('session-dock').hidden, true);
  });
}

test('an idle parent can stop unfinished background children from the composer while a draft still sends normally', async () => {
  const m = mount();
  for (const status of ['running', 'waiting_approval']) {
    const pending = item(1, { status, background: true });
    await m.push([], ai([], { subagents: [pending] }));
    const send = m.one('send');
    const input = m.one('prompt');
    const composer = m.one('composer');
    assert.equal(send.getAttribute('aria-label'), '중지');
    assert.equal(send.getAttribute('data-mode'), 'stop');
    assert.equal(send.disabled, false);
    m.api.commands.length = 0;
    await composer.fire('submit');
    assert.deepEqual(m.api.commands, [{ type: 'ai_cancel' }]);

    input.value = '새 질문';
    await input.fire('input');
    assert.equal(send.getAttribute('aria-label'), '보내기');
    assert.equal(send.getAttribute('data-mode'), 'send');
    assert.equal(send.disabled, false);
    m.api.commands.length = 0;
    await input.fire('keydown', { key: 'Enter', ctrlKey: true });
    await flush();
    const sent = m.api.commands.filter((command) => command.type === 'ai_send');
    assert.equal(sent.length, 1);
    assert.equal(sent[0].prompt, '새 질문');
    assert.equal(sent[0].steer, undefined);
    assert.equal(m.api.commands.some((command) => command.type === 'ai_cancel'), false);
  }
  await m.push([], ai([], { subagents: [done(1, '완료'), item(2)] }));
  assert.equal(m.one('send').getAttribute('data-mode'), 'send');
  assert.equal(m.one('send').disabled, true);
});
