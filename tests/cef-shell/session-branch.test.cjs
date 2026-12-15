'use strict';
// R9-2: branching a conversation from an answer and the line a branch starts with
// (docs/CEF_R9_SESSIONS.md 2). Fake DOM; the core is a function that answers the commands.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const M = require(path.join(ext, 'session-model.js'));

// ---- fixtures -----------------------------------------------------------------------------------

function log() {
  let id = 0;
  let ts = 1000;
  return {
    rows: [],
    add(role, extra = {}) { ts += 100; const r = { id: (id += 10), role, timestamp: ts, ...extra }; this.rows.push(r); return r; },
    start(turnId) { return this.add('turn-lifecycle', { event: 'start', turnId, runId: 'r1' }); },
    end(turnId) { return this.add('turn-lifecycle', { event: 'end', turnId, runId: 'r1' }); },
    user(text) { return this.add('user', { content: [{ type: 'text', text }] }); },
    asst(text, stopReason = 'stop') { return this.add('assistant', { content: [{ type: 'text', text, phase: 'final_answer' }], stopReason }); },
    branch(parentId, title) { return this.add('session-branch', { parentSession: { id: parentId, title } }); },
  };
}
function turn(l, id, question, answer = `${question}의 답`) { l.start(id); l.user(question); return l.asst(answer), l.end(id); }
const twoTurns = () => { const l = log(); turn(l, 't1', '첫 질문'); turn(l, 't2', '둘째 질문'); return l; };
const lastId = (rows) => (rows.length ? rows[rows.length - 1].id : 0);
const session = (rows, over = {}) => ({ id: 'c1', status: 'idle', permission_mode: 'guard', run_id: null, last_row_id: lastId(rows), transcript_revision: 0, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null, ...over });
function v1Ai(rows, over = {}, convOver = {}) {
  const ai = D.sampleAi({ messages: [] });
  ai.workspace.conversations[0].runtime = 'v1';
  Object.assign(ai.workspace.conversations[0], convOver);
  ai.session = session(rows, over);
  return ai;
}
const flush = async () => { for (let i = 0; i < 6; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
const deferred = () => { let resolve; const promise = new Promise((r) => { resolve = r; }); return { promise, resolve }; };

function mount(name, rows, over = {}, convOver = {}) {
  const state = { rows, over, branch: () => ({ ok: true, conversation_id: 'c9' }) };
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const api = D.fakeApi((cmd) => {
    if (cmd.type === 'ai_session_rows') {
      const after = cmd.after === null ? -1 : cmd.after;
      return { ok: true, revision: 1, rows: state.rows.filter((r) => r.id > after), more: false };
    }
    if (cmd.type === 'ai_session_branch') return state.branch(cmd);
    return { ok: true, revision: 1 };
  });
  P.PAGES[name]({ doc, win, chrome: D.fakeChrome(), api });
  api.commands.length = 0;
  const push = async (r = state.rows, o = state.over, c = convOver) => { state.rows = r; state.over = o; api.push(v1Ai(r, o, c)); await flush(); };
  return { api, doc, root: doc.app, state, push, branches: () => api.commands.filter((c) => c.type === 'ai_session_branch') };
}
const buttons = (m) => D.byRole(m.root, 'session-branch');
const lines = (m) => D.byRole(m.root, 'session-branch-line');
const names = (m) => D.byRole(m.root, 'session-branched-from');

// ---- the button -------------------------------------------------------------------------------------

test('every finished answer has a "분기" icon button next to the copy button; none while it streams, in an archived conversation or in the old structure', async () => {
  const l = twoTurns();
  const m = mount('conversation', l.rows);
  await m.push();
  assert.equal(buttons(m).length, 2);
  const btn = buttons(m)[0];
  assert.equal(btn.tagName, 'BUTTON');
  assert.equal(btn.attributes.type, 'button');
  assert.equal(btn.attributes['aria-label'], '여기서 분기');
  assert.equal(btn.attributes.title, '여기서 분기');
  assert.match(btn.className, /ui-button--icon/);
  assert.equal(btn.disabled, false);
  assert.equal(btn.children[0].attributes['data-icon'], 'branch');
  // beside the copy button, in the line that carries the time
  assert.equal(btn.parent.attributes['data-role'], 'session-answer-meta');
  assert.equal(D.byRole(btn.parent, 'session-copy').length, 1);

  // the turn that streams has no button; the finished one has
  const r = log();
  turn(r, 't1', '첫 질문');
  r.start('t2'); r.user('둘째 질문');
  const running = mount('conversation', r.rows, { status: 'running', run_id: 'r1', live: { timestamp: 9999, parts: [{ type: 'text', text: '쓰는 중', phase: 'final_answer' }] } });
  await running.push();
  assert.equal(buttons(running).length, 1);

  // archived: none; it comes back when the conversation is restored
  const a = mount('sidepanel', l.rows);
  await a.push(l.rows, {}, { archived: true });
  assert.equal(buttons(a).length, 0);
  await a.push(l.rows, {}, { archived: false });
  assert.equal(buttons(a).length, 2);

  // old structure: the old message list is drawn, no session view
  const o = D.makeDoc();
  const api = D.fakeApi();
  P.PAGES.conversation({ doc: o, win: D.fakeWin(), chrome: D.fakeChrome(), api });
  api.push(D.sampleAi());
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(D.byRole(o.app, 'session-branch').length, 0);
});

test('the command names the last assistant row of the answer, with the conversation shown', async () => {
  const l = log();
  l.start('t1'); l.user('질문');
  const first = l.add('assistant', { content: [{ type: 'toolCall', id: 'a', name: 'read_file', arguments: { path: 'a' } }], stopReason: 'toolUse' });
  l.add('toolResult', { toolCallId: 'a', toolName: 'read_file', content: [{ type: 'text', text: 'x' }], details: {}, isError: false });
  const final = l.asst('최종 답');
  l.end('t1');
  const m = mount('conversation', l.rows);
  await m.push();
  assert.equal(buttons(m).length, 1);
  await buttons(m)[0].click();
  await flush();
  assert.deepEqual(m.branches(), [{ type: 'ai_session_branch', conversation_id: 'c1', row_id: final.id }]);
  assert.notEqual(final.id, first.id);
});

test('the button is disabled while the command runs and a second press sends nothing; success leaves no notice', async () => {
  const l = twoTurns();
  const m = mount('conversation', l.rows);
  await m.push();
  const wait = deferred();
  m.state.branch = () => wait.promise;
  await buttons(m)[1].click();
  await flush();
  assert.equal(buttons(m)[1].disabled, true);
  assert.equal(buttons(m)[0].disabled, false);
  await buttons(m)[1].click();
  await flush();
  assert.equal(m.branches().length, 1);
  wait.resolve({ ok: true, conversation_id: 'c9' });
  await flush();
  assert.equal(buttons(m)[1].disabled, false);
  assert.equal(D.byRole(m.root, 'session-branch-error').length, 0);
  // the core made the new conversation the one shown: the page follows the state it is pushed
  const next = log();
  turn(next, 't1', '첫 질문');
  next.branch('c1', '첫 대화');
  const ai = v1Ai(next.rows);
  ai.workspace.active_id = 'c9';
  ai.workspace.conversations.unshift({ id: 'c9', title: '첫 대화', project_id: 'p1', provider: 'openai-codex', model: 'gpt-x', archived: false, updated_at: 3, runtime: 'v1', branched_from: { id: 'c1', title: '첫 대화' } });
  ai.session = session(next.rows, { id: 'c9' });
  m.state.rows = next.rows;
  m.api.push(ai);
  await flush();
  assert.equal(lines(m).length, 1);
  assert.equal(D.byRole(m.root, 'session-turn').length, 1);
});

test('a refusal puts the sentence of the core after "분기하지 못했습니다." next to the button, and the next try clears it', async () => {
  const l = twoTurns();
  const m = mount('conversation', l.rows);
  await m.push();
  m.state.branch = () => ({ ok: false, error: '답변에서만 분기할 수 있습니다.' });
  await buttons(m)[0].click();
  await flush();
  const notice = D.byRole(m.root, 'session-branch-error');
  assert.equal(notice.length, 1);
  assert.equal(notice[0].textContent, '분기하지 못했습니다. 답변에서만 분기할 수 있습니다.');
  assert.equal(notice[0].attributes.role, 'alert');
  // it stands in the answer whose button was pressed
  assert.equal(D.byRole(buttons(m)[0].parent.parent, 'session-branch-error').length, 1);
  assert.equal(buttons(m)[0].disabled, false);

  // no reply at all: only the first sentence
  m.state.branch = () => null;
  await buttons(m)[1].click();
  await flush();
  const both = D.byRole(m.root, 'session-branch-error');
  assert.equal(both.length, 1, 'one notice at a time');
  assert.equal(both[0].textContent, '분기하지 못했습니다.');
  assert.equal(D.byRole(buttons(m)[1].parent.parent, 'session-branch-error').length, 1);

  // a try that works clears it
  m.state.branch = () => ({ ok: true, conversation_id: 'c9' });
  await buttons(m)[1].click();
  await flush();
  assert.equal(D.byRole(m.root, 'session-branch-error').length, 0);
});

// ---- the line --------------------------------------------------------------------------------------

test('a branch row is a thin line "<제목>에서 분기" that is no turn and no error; with a living source the title is a button that opens it', async () => {
  const l = log();
  turn(l, 't1', '첫 질문');
  l.branch('c2', '원본 제목');
  const m = mount('conversation', l.rows);
  await m.push();
  // right after a branch: only the line stands after the turns
  assert.equal(D.byRole(m.root, 'session-turn').length, 1);
  assert.equal(lines(m).length, 1);
  assert.equal(D.byRole(m.root, 'session-error').length, 0);
  assert.equal(D.byRole(m.root, 'session-error-bottom')[0].hidden, true);
  const line = lines(m)[0];
  assert.equal(line.children.length, 2);
  assert.equal(line.children[0].textContent, '원본 제목');
  assert.equal(line.children[1].textContent, '에서 분기');
  const name = names(m)[0];
  assert.equal(name.tagName, 'BUTTON');
  assert.equal(name.attributes.type, 'button');
  await name.click();
  await flush();
  assert.deepEqual(m.api.commands.filter((c) => c.type === 'ai_select_conversation'), [{ type: 'ai_select_conversation', id: 'c2' }]);

  // a conversation of its own goes on after the line: the line stands before the first turn after it
  const n = log();
  turn(n, 't1', '첫 질문');
  n.branch('c2', '원본 제목');
  turn(n, 't2', '분기 뒤 질문');
  await m.push(n.rows);
  assert.equal(D.byRole(m.root, 'session-turn').length, 2);
  assert.equal(lines(m).length, 1);
  const second = D.byRole(m.root, 'session-turn')[1];
  assert.equal(D.byRole(second, 'session-branch-line').length, 1);
  assert.equal(D.byRole(D.byRole(m.root, 'session-turn')[0], 'session-branch-line').length, 0);
  assert.equal(D.byRole(m.root, 'session-branch').length, 2); // the answers still have their buttons
});

test('without a living source the title is plain text: gone from the list, or put away', async () => {
  const l = log();
  turn(l, 't1', '첫 질문');
  l.branch('gone', '지워진 원본');
  const m = mount('conversation', l.rows);
  await m.push();
  let name = names(m)[0];
  assert.equal(name.tagName, 'SPAN');
  assert.equal(name.textContent, '지워진 원본');
  assert.equal(D.byRole(lines(m)[0], 'session-branch-link').length, 0);
  assert.equal(lines(m)[0].children.some((child) => child.tagName === 'BUTTON'), false);
  // c3 is in the list but put away: it cannot be opened
  const n = log();
  turn(n, 't1', '첫 질문');
  n.branch('c3', '보관된 것');
  await m.push(n.rows, { transcript_revision: 1 });
  name = names(m)[0];
  assert.equal(name.tagName, 'SPAN');
  // the source comes back: the same line is a button
  const o = log();
  turn(o, 't1', '첫 질문');
  o.branch('c2', '둘째');
  await m.push(o.rows, { transcript_revision: 2 });
  assert.equal(names(m)[0].tagName, 'BUTTON');
  // and goes away again while the rows stay as they are
  const ai = v1Ai(o.rows, { transcript_revision: 2 });
  ai.workspace.conversations = ai.workspace.conversations.filter((item) => item.id !== 'c2');
  m.api.push(ai);
  await flush();
  assert.equal(names(m)[0].tagName, 'SPAN');
});

test('what comes from the data reaches the page as text: a title with markup stays text and the buttons need no id from it', async () => {
  const l = log();
  turn(l, 't1', '첫 질문');
  const title = '<img src=x onerror=alert(1)> & "따옴표"';
  l.branch('gone', title);
  const m = mount('conversation', l.rows);
  await m.push();
  assert.equal(names(m)[0].textContent, title);
  assert.equal(D.all(lines(m)[0], (el) => el.tagName === 'IMG').length, 0);
  assert.equal(lines(m)[0].children.every((child) => child.children.length === 0), true);
  // an empty title still reads as a line
  const n = log();
  turn(n, 't1', '첫 질문');
  n.branch('gone', '');
  await m.push(n.rows, { transcript_revision: 1 });
  assert.equal(names(m)[0].textContent, '원본 대화');
  // a refusal sentence is text as well
  m.state.branch = () => ({ ok: false, error: '<b>x</b>' });
  await buttons(m)[0].click();
  await flush();
  assert.equal(D.byRole(m.root, 'session-branch-error')[0].textContent, '분기하지 못했습니다. <b>x</b>');
  assert.equal(D.all(m.root, (el) => el.tagName === 'B').length, 0);
});

// ---- the model -------------------------------------------------------------------------------------

test('the model does not count a branch row as a turn, an error or a part of the turn before it', () => {
  const plain = log();
  turn(plain, 't1', '첫 질문');
  const before = M.buildSessionModel({ rows: plain.rows, session: session(plain.rows), now: 5000 });
  const l = log();
  turn(l, 't1', '첫 질문');
  const branch = l.branch('c2', '원본');
  const after = M.buildSessionModel({ rows: l.rows, session: session(l.rows), now: 5000 });
  assert.equal(after.turns.length, 1);
  assert.deepEqual(after.tailBranches, [{ id: branch.id, parentId: 'c2', title: '원본' }]);
  assert.equal(after.sessionError, null);
  assert.equal(after.turns[0].error, null);
  // the row does not move the clock of the turn before it
  assert.equal(after.turns[0].fold.endTs, before.turns[0].fold.endTs);
  assert.equal(after.turns[0].branches, undefined);
  assert.equal(before.tailBranches, undefined);
  assert.equal(after.empty, false);

  turn(l, 't2', '다음 질문');
  const next = M.buildSessionModel({ rows: l.rows, session: session(l.rows), now: 5000 });
  assert.equal(next.turns.length, 2);
  assert.equal(next.tailBranches, undefined);
  assert.deepEqual(next.turns[1].branches, [{ id: branch.id, parentId: 'c2', title: '원본' }]);
  assert.equal(next.turns[0].branches, undefined);
  // the row a branch is taken from: the last assistant row of the turn
  assert.equal(typeof next.turns[0].answerRowId, 'number');
  assert.equal(l.rows.find((row) => row.id === next.turns[0].answerRowId).role, 'assistant');
  // a damaged row says nothing and breaks nothing
  const bad = M.buildSessionModel({ rows: [{ id: 1, role: 'session-branch', timestamp: 5, parentSession: 'x' }], session: session([]), now: 5 });
  assert.deepEqual(bad.tailBranches, [{ id: 1, parentId: '', title: '' }]);
});
