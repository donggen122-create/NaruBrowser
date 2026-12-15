'use strict';
// R9-1b: editing a user message in place, the retry, and rows that go stale when the record is rewritten
// (docs/CEF_R9_SESSIONS.md 1.1, 1.2). Fake DOM; the core is a function that answers the commands.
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
    meta(attachments) { return this.add('user-message-metadata', { attachments }); },
    user(text, extra = {}) { return this.add('user', { content: [{ type: 'text', text }], ...extra }); },
    asst(text, stopReason = 'stop', extra = {}) { return this.add('assistant', { content: [{ type: 'text', text, phase: 'final_answer' }], stopReason, ...extra }); },
  };
}
// start, user, answer, end: one finished turn
function turn(l, id, question, answer = `${question}의 답`) { l.start(id); l.user(question); l.asst(answer); l.end(id); }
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

// A page whose core answers ai_session_rows from `state.rows` and `ai_session_edit_message` with `state.edit(cmd)`.
function mount(name, rows, over = {}, convOver = {}) {
  const state = { rows, over, edit: () => ({ ok: true, row_id: 1, transcript_revision: 1, removed_turns: 1 }) };
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const api = D.fakeApi((cmd) => {
    if (cmd.type === 'ai_session_rows') {
      const after = cmd.after === null ? -1 : cmd.after;
      return { ok: true, revision: 1, rows: state.rows.filter((r) => r.id > after), more: false };
    }
    if (cmd.type === 'ai_session_edit_message') return state.edit(cmd);
    return { ok: true, revision: 1 };
  });
  P.PAGES[name]({ doc, win, chrome: D.fakeChrome(), api });
  api.commands.length = 0;
  const push = async (r = state.rows, o = state.over, c = convOver) => { state.rows = r; state.over = o; api.push(v1Ai(r, o, c)); await flush(); };
  return { api, doc, root: doc.app, state, push, edits: () => api.commands.filter((c) => c.type === 'ai_session_edit_message'), rowReads: () => api.commands.filter((c) => c.type === 'ai_session_rows') };
}
const buttons = (m) => D.byRole(m.root, 'session-edit');
const area = (m) => D.one(m.root, 'session-edit-text');
const turns = (m) => D.byRole(m.root, 'session-turn');
const userTexts = (m) => D.byRole(m.root, 'session-user-text').map((e) => e.textContent);
async function openEditor(m, index = 0) { await buttons(m)[index].click(); await flush(); return area(m); }
const key = (a, name, extra = {}) => a.fire('keydown', { key: name, shiftKey: false, ...extra });
const deferred = () => { let resolve; const promise = new Promise((r) => { resolve = r; }); return { promise, resolve }; };

// ---- where the icon is ---------------------------------------------------------------------------

test('every user bubble has a "고치기" icon button; none for steering rows, archived conversations or a conversation of the old structure', async () => {
  const l = twoTurns();
  const m = mount('conversation', l.rows);
  await m.push();
  assert.equal(buttons(m).length, 2);
  const btn = buttons(m)[0];
  assert.equal(btn.tagName, 'BUTTON');
  assert.equal(btn.attributes.type, 'button');
  assert.equal(btn.attributes['aria-label'], '고치기');
  assert.equal(btn.attributes.title, '고치기');
  assert.match(btn.className, /session-edit/);
  // next to the copy button, inside the bubble's action group, so hover and focus show both
  assert.equal(btn.parent.attributes['data-role'], 'session-user-actions');
  assert.equal(D.byRole(btn.parent, 'session-copy').length, 1);

  // a steering message is not a user bubble of a turn
  const s = log();
  s.start('t1'); s.user('질문');
  const first = s.add('assistant', { content: [{ type: 'toolCall', id: 'a', name: 'read_file', arguments: { path: 'a' } }, { type: 'toolCall', id: 'b', name: 'read_file', arguments: { path: 'b' } }], stopReason: 'toolUse' });
  for (const id of ['a', 'b']) s.add('toolResult', { toolCallId: id, toolName: 'read_file', content: [{ type: 'text', text: 'x' }], details: {}, isError: false });
  s.add('steering', { steeringId: 'st1', content: '끼워 넣은 말', after: { timestamp: first.timestamp, contentIndex: 0 } });
  s.asst('답'); s.end('t1');
  const ms = mount('conversation', s.rows);
  await ms.push();
  assert.equal(buttons(ms).length, 1);
  assert.equal(D.byRole(ms.root, 'session-steering').length, 1);
  assert.equal(D.byRole(D.one(ms.root, 'session-steering'), 'session-edit').length, 0);

  // a message still waiting in the queue lives in the dock, which has its own editor
  const q = mount('conversation', l.rows, { queued: [{ timestamp: 5, text: '대기 중', attachments: [] }] });
  await q.push();
  assert.equal(buttons(q).length, 2);
  assert.equal(D.byRole(q.root, 'session-user-text').some((e) => e.textContent === '대기 중'), false);

  // archived: no icon, and it comes back when the conversation is restored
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
  await flush();
  assert.equal(D.byRole(o.app, 'session-edit').length, 0);
});

test('a message with only chips has the icon too', async () => {
  const l = log();
  l.start('t1'); l.meta([{ id: '6', type: 'directory', name: '자료', path: 'D:\\자료' }]); l.user(''); l.asst('답'); l.end('t1');
  const m = mount('conversation', l.rows);
  await m.push();
  assert.equal(buttons(m).length, 1);
  assert.equal(D.byRole(m.root, 'session-user-text').length, 0);
});

// ---- the editor ------------------------------------------------------------------------------------

test('the icon opens an editor in place of the bubble: textarea with the text, chips stay, one editor at a time', async () => {
  const l = log();
  l.start('t1'); l.meta([{ id: '2', type: 'file', name: '메모.txt', mimeType: 'text/plain', path: './attachments/메모.txt' }]); l.user('<b>첫</b> 질문'); l.asst('답'); l.end('t1');
  turn(l, 't2', '둘째 질문');
  const m = mount('conversation', l.rows);
  await m.push();
  const a = await openEditor(m, 0);
  assert.equal(a.tagName, 'TEXTAREA');
  assert.equal(a.value, '<b>첫</b> 질문'); // as typed: a value, never markup
  assert.equal(a.attributes.placeholder, '메시지 고치기');
  assert.equal(a.attributes['aria-label'], '메시지 고치기');
  assert.equal(m.doc.activeElement, a);
  assert.equal(D.byRole(m.root, 'session-chips').length, 1); // the chip stays, and has no controls of an editor
  assert.equal(D.byRole(D.one(m.root, 'session-chips'), 'session-edit-text').length, 0);
  assert.deepEqual(D.byRole(m.root, 'session-user-text').map((e) => e.textContent), ['둘째 질문']); // the first bubble gave its place
  assert.equal(D.one(m.root, 'session-edit-cancel').textContent, '취소');
  assert.equal(D.one(m.root, 'session-edit-send').textContent, '보내기');
  assert.equal(D.one(m.root, 'session-edit-confirm').hidden, true);
  assert.equal(D.one(m.root, 'session-edit-busy').hidden, true);

  // one editor at a time: opening the other closes this one
  assert.equal(buttons(m).length, 1);
  await buttons(m)[0].click();
  await flush();
  assert.equal(D.byRole(m.root, 'session-editor').length, 1);
  assert.equal(area(m).value, '둘째 질문');
  assert.deepEqual(D.byRole(m.root, 'session-user-text').map((e) => e.textContent), ['<b>첫</b> 질문']);
});

test('switching the conversation closes the editor', async () => {
  const m = mount('conversation', twoTurns().rows);
  await m.push();
  await openEditor(m, 0);
  const ai = v1Ai(m.state.rows);
  ai.workspace.conversations[1].runtime = 'v1';
  ai.workspace.active_id = 'c2';
  ai.session = { ...ai.session, id: 'c2' };
  m.api.push(ai);
  await flush();
  assert.equal(D.byRole(m.root, 'session-editor').length, 0);
});

test('keys: Enter sends, Shift+Enter and an IME composition do not, a held Enter does not, Escape cancels and returns the focus to the icon', async () => {
  const l = twoTurns();
  const m = mount('conversation', l.rows);
  await m.push();
  let a = await openEditor(m, 1);
  a.value = '고친 질문';
  await a.fire('input');

  const shift = await key(a, 'Enter', { shiftKey: true });
  assert.equal(shift.prevented, undefined); // a line break stays the browser's
  await key(a, 'Enter', { isComposing: true });
  await key(a, 'Enter', { keyCode: 229 });
  await key(a, 'Enter', { repeat: true });
  await flush();
  assert.equal(m.edits().length, 0);

  // Escape: closed, the text is not sent, the focus is on the icon of that message
  const esc = await key(a, 'Escape');
  assert.equal(esc.prevented, true);
  assert.equal(D.byRole(m.root, 'session-editor').length, 0);
  assert.equal(m.edits().length, 0);
  assert.equal(m.doc.activeElement, buttons(m)[1]);
  assert.deepEqual(userTexts(m), ['첫 질문', '둘째 질문']);

  // Enter sends (last turn: no question)
  a = await openEditor(m, 1);
  a.value = '고친 질문';
  await a.fire('input');
  const enter = await key(a, 'Enter');
  assert.equal(enter.prevented, true);
  await flush();
  assert.equal(m.edits().length, 1);
});

test('the command: conversation, the id of the message row, the text', async () => {
  const l = twoTurns();
  const m = mount('sidepanel', l.rows);
  await m.push();
  const target = l.rows.filter((r) => r.role === 'user')[1];
  const a = await openEditor(m, 1);
  a.value = '새 질문';
  await a.fire('input');
  await D.one(m.root, 'session-edit-send').click();
  await flush();
  assert.deepEqual(m.edits(), [{ type: 'ai_session_edit_message', conversation_id: 'c1', row_id: target.id, text: '새 질문' }]);
});

test('empty text: "보내기" is off, unless the message has a file, a folder or a selection; a tab alone is not enough', async () => {
  const plain = log();
  turn(plain, 't1', '질문');
  const m = mount('conversation', plain.rows);
  await m.push();
  let a = await openEditor(m);
  const send = D.one(m.root, 'session-edit-send');
  assert.equal(send.disabled, false);
  a.value = '   \n ';
  await a.fire('input');
  assert.equal(send.disabled, true);
  await key(a, 'Enter'); // Enter does not send either
  await send.click();
  await flush();
  assert.equal(m.edits().length, 0);
  a.value = '글';
  await a.fire('input');
  assert.equal(send.disabled, false);

  for (const [type, extra] of [['file', { name: 'a.txt', mimeType: 'text/plain', path: './attachments/a.txt' }], ['directory', { name: '자료', path: 'D:\\자료' }], ['selection', { selectionKind: 'text', sourceKind: 'document', text: '가나다' }]]) {
    const l = log();
    l.start('t1'); l.meta([{ id: '1', type, ...extra }]); l.user('질문'); l.asst('답'); l.end('t1');
    const mc = mount('conversation', l.rows);
    await mc.push();
    a = await openEditor(mc);
    a.value = '';
    await a.fire('input');
    const s = D.one(mc.root, 'session-edit-send');
    assert.equal(s.disabled, false, `${type} chip keeps the message`);
    await s.click();
    await flush();
    assert.equal(mc.edits()[0].text, '');
  }

  const tab = log();
  tab.start('t1'); tab.meta([{ id: '3', type: 'tab', name: '페이지', url: 'https://example.com/', targetId: 'T' }]); tab.user('질문'); tab.asst('답'); tab.end('t1');
  const mt = mount('conversation', tab.rows);
  await mt.push();
  a = await openEditor(mt);
  a.value = '';
  await a.fire('input');
  assert.equal(D.one(mt.root, 'session-edit-send').disabled, true);
});

// ---- the question before turns are deleted -------------------------------------------------------------

test('turns after the message: "보내기" asks first, "취소" returns to the editor, "고쳐서 보내기" sends', async () => {
  const l = log();
  turn(l, 't1', '첫'); turn(l, 't2', '둘째'); turn(l, 't3', '셋째');
  const m = mount('conversation', l.rows);
  await m.push();
  const a = await openEditor(m, 0);
  a.value = '고친 첫';
  await a.fire('input');
  await D.one(m.root, 'session-edit-send').click();
  await flush();
  assert.equal(m.edits().length, 0);
  const ask = D.one(m.root, 'session-edit-confirm');
  assert.equal(ask.hidden, false);
  assert.equal(D.one(m.root, 'session-edit-confirm-text').textContent, '이 메시지 뒤의 대화 2개가 지워집니다.');
  assert.equal(D.one(m.root, 'session-edit-confirm-send').textContent, '고쳐서 보내기');
  assert.equal(D.one(m.root, 'session-edit-confirm-cancel').textContent, '취소');
  assert.equal(D.one(m.root, 'session-edit-actions').hidden, true);
  assert.equal(m.doc.activeElement, D.one(m.root, 'session-edit-confirm-send'));

  await D.one(m.root, 'session-edit-confirm-cancel').click();
  assert.equal(D.one(m.root, 'session-edit-confirm').hidden, true);
  assert.equal(area(m).value, '고친 첫'); // the text is still there
  assert.equal(m.edits().length, 0);

  // Escape on the question goes back to the editor, a second one closes it
  await D.one(m.root, 'session-edit-send').click();
  await D.one(m.root, 'session-editor').fire('keydown', { key: 'Escape' }); // a key of a button reaches the box by bubbling
  assert.equal(D.one(m.root, 'session-edit-confirm').hidden, true);
  assert.equal(D.byRole(m.root, 'session-editor').length, 1);
  await D.one(m.root, 'session-edit-cancel').click();
  assert.equal(D.byRole(m.root, 'session-editor').length, 0);

  const b = await openEditor(m, 0);
  b.value = '고친 첫';
  await b.fire('input');
  await key(b, 'Enter');
  await flush();
  // the key held down while the question appeared must not confirm it
  const held = await D.one(m.root, 'session-edit-confirm-send').fire('keydown', { key: 'Enter', repeat: true });
  assert.equal(held.prevented, true);
  assert.equal(m.edits().length, 0);
  await D.one(m.root, 'session-edit-confirm-send').click();
  await flush();
  assert.equal(m.edits().length, 1);
  assert.equal(m.edits()[0].text, '고친 첫');
});

test('the last turn has no question; the middle one asks for one turn', async () => {
  const l = log();
  turn(l, 't1', '첫'); turn(l, 't2', '둘째');
  const m = mount('conversation', l.rows);
  await m.push();
  let a = await openEditor(m, 1);
  a.value = '고침';
  await a.fire('input');
  await D.one(m.root, 'session-edit-send').click();
  await flush();
  assert.equal(m.edits().length, 1);
  assert.equal(D.byRole(m.root, 'session-edit-confirm').every((e) => e.hidden), true);

  const m2 = mount('conversation', l.rows);
  await m2.push();
  a = await openEditor(m2, 0);
  await D.one(m2.root, 'session-edit-send').click();
  assert.equal(D.one(m2.root, 'session-edit-confirm-text').textContent, '이 메시지 뒤의 대화 1개가 지워집니다.');
});

test('countLaterTurns: a message written by an earlier edit stands before the start row of its own turn', () => {
  const l = log();
  turn(l, 't1', '첫');
  const second = l.user('고친 둘째'); // written by an edit: the start row comes after it
  l.start('t2'); l.asst('답'); l.end('t2');
  turn(l, 't3', '셋째');
  const first = l.rows.find((r) => r.role === 'user');
  const third = l.rows.filter((r) => r.role === 'user')[2];
  assert.equal(M.countLaterTurns(l.rows, first.id), 2);
  assert.equal(M.countLaterTurns(l.rows, second.id), 1, 'the own turn of the edited message is not counted');
  assert.equal(M.countLaterTurns(l.rows, third.id), 0);
  // the edited message is the last: its turn has just started
  const e = log();
  turn(e, 't1', '첫');
  const last = e.user('고친');
  assert.equal(M.countLaterTurns(e.rows, last.id), 0);
  e.start('t2');
  assert.equal(M.countLaterTurns(e.rows, last.id), 0);
  assert.equal(M.countLaterTurns(e.rows, e.rows.find((r) => r.role === 'user').id), 1);
  assert.equal(M.countLaterTurns([], 5), 0);
});

test('a message written by an earlier edit: the page asks for the turns after it, not counting its own', async () => {
  const l = log();
  turn(l, 't1', '첫');
  l.user('고친 둘째');
  l.start('t2'); l.asst('둘째 답'); l.end('t2');
  turn(l, 't3', '셋째');
  const m = mount('conversation', l.rows);
  await m.push();
  assert.equal(turns(m).length, 3, 'the message before its start row is one turn with its answer');
  assert.deepEqual(userTexts(m), ['첫', '고친 둘째', '셋째']);
  await openEditor(m, 1);
  await D.one(m.root, 'session-edit-send').click();
  assert.equal(D.one(m.root, 'session-edit-confirm-text').textContent, '이 메시지 뒤의 대화 1개가 지워집니다.');
  await D.one(m.root, 'session-edit-cancel').click();
});

// ---- sending -----------------------------------------------------------------------------------------

test('while the command runs the editor is disabled and says it is working; success closes it and the new rows are read from the start', async () => {
  const l = twoTurns();
  const m = mount('conversation', l.rows);
  await m.push();
  const wait = deferred();
  m.state.edit = () => wait.promise;
  const a = await openEditor(m, 1);
  a.value = '고친 질문';
  await a.fire('input');
  await D.one(m.root, 'session-edit-send').click();
  await flush();
  assert.equal(a.disabled, true);
  assert.equal(D.one(m.root, 'session-edit-send').disabled, true);
  assert.equal(D.one(m.root, 'session-edit-cancel').disabled, true);
  assert.equal(D.one(m.root, 'session-edit-busy').hidden, false);
  assert.equal(a.attributes['aria-busy'], 'true');
  await key(a, 'Enter');
  await key(a, 'Escape'); // neither a second send nor a cancel while it runs
  await flush();
  assert.equal(m.edits().length, 1);
  assert.equal(D.byRole(m.root, 'session-editor').length, 1);

  // the core answers; the rewritten record: turn 2 is replaced, ids after the cut are reused
  const n = log();
  turn(n, 't1', '첫 질문');
  const edited = n.user('고친 질문');
  n.start('t3'); n.asst('새 답');
  wait.resolve({ ok: true, row_id: edited.id, transcript_revision: 1, removed_turns: 1 });
  await flush();
  assert.equal(D.byRole(m.root, 'session-editor').length, 0);
  m.api.commands.length = 0;
  await m.push(n.rows, { status: 'running', transcript_revision: 1 });
  assert.deepEqual(m.rowReads()[0], { type: 'ai_session_rows', conversation_id: 'c1', after: null, limit: 500 });
  assert.deepEqual(userTexts(m), ['첫 질문', '고친 질문'], 'old and new rows are never merged');
  assert.equal(D.byRole(m.root, 'session-answer-text').some((e) => D.text(e).includes('둘째 질문의 답')), false);
  // scrolled to the edited message
  const li = turns(m)[1];
  assert.equal(li.scrolledIntoView, 1);
});

test('a refusal: the editor stays with its text and shows the sentence as it is', async () => {
  const m = mount('conversation', twoTurns().rows);
  await m.push();
  m.state.edit = () => ({ ok: false, error: '<i>보관된</i> 작업은 고칠 수 없습니다.' });
  const a = await openEditor(m, 1);
  a.value = '고친 질문';
  await a.fire('input');
  await key(a, 'Enter');
  await flush();
  assert.equal(D.byRole(m.root, 'session-editor').length, 1);
  assert.equal(area(m).value, '고친 질문');
  assert.equal(area(m).disabled, false);
  const err = D.one(m.root, 'session-edit-error');
  assert.equal(err.hidden, false);
  assert.equal(err.textContent, '<i>보관된</i> 작업은 고칠 수 없습니다.'); // a text node only
  assert.equal(err.attributes.role, 'alert');
  assert.equal(D.one(m.root, 'session-edit-busy').hidden, true);
  assert.equal(D.one(m.root, 'session-edit-send').disabled, false);
  // typing again clears the sentence; a reply without a sentence gets a generic one
  await area(m).fire('input');
  assert.equal(D.one(m.root, 'session-edit-error').hidden, true);
  m.state.edit = () => null;
  await key(area(m), 'Enter');
  await flush();
  assert.equal(D.one(m.root, 'session-edit-error').textContent, '고치지 못했습니다.');
});

test('the reply fails although the record was rewritten: the rows are read again, the message shows with "다시 시도" and the sentence stays', async () => {
  const l = twoTurns();
  const m = mount('conversation', l.rows);
  await m.push();
  const wait = deferred();
  m.state.edit = () => wait.promise;
  const a = await openEditor(m, 1);
  a.value = '고친 질문';
  await a.fire('input');
  await key(a, 'Enter');
  await flush();
  // the core wrote the message, the run did not start: the state says so before the reply comes
  const n = log();
  turn(n, 't1', '첫 질문');
  n.user('고친 질문');
  m.api.commands.length = 0;
  await m.push(n.rows, { status: 'errored', error: '모델을 부르지 못했습니다.', transcript_revision: 1 });
  assert.equal(m.rowReads().length > 0, true);
  assert.deepEqual(userTexts(m), ['첫 질문', '고친 질문']);
  wait.resolve({ ok: false, error: '실행을 시작하지 못했습니다.' });
  await flush();
  assert.equal(D.byRole(m.root, 'session-editor').length, 0);
  assert.equal(D.byRole(m.root, 'session-retry').filter((e) => !e.hidden).length, 1);
  const notice = D.one(m.root, 'session-edit-notice');
  assert.equal(notice.hidden, false);
  assert.equal(D.text(notice).includes('실행을 시작하지 못했습니다.'), true);
  await D.byRole(m.root, 'session-retry').filter((e) => !e.hidden)[0].click();
  assert.deepEqual(m.api.commands.filter((c) => c.type === 'ai_session_continue'), [{ type: 'ai_session_continue', conversation_id: 'c1' }]);
});

test('the refusal arrives first and the new revision after it: the sentence moves to the notice', async () => {
  const m = mount('conversation', twoTurns().rows);
  await m.push();
  m.state.edit = () => ({ ok: false, error: '기록을 고치지 못했습니다.' });
  const a = await openEditor(m, 1);
  a.value = '고침';
  await a.fire('input');
  await key(a, 'Enter');
  await flush();
  const n = log();
  turn(n, 't1', '첫 질문');
  n.user('고침');
  await m.push(n.rows, { status: 'errored', error: 'x', transcript_revision: 1 });
  assert.equal(D.byRole(m.root, 'session-editor').length, 0);
  assert.equal(D.text(D.one(m.root, 'session-edit-notice')).includes('기록을 고치지 못했습니다.'), true);
});

// ---- rows that went stale ----------------------------------------------------------------------------

test('a second view picks up the rewritten record from a state change alone', async () => {
  const l = twoTurns();
  const a = mount('conversation', l.rows);
  const b = mount('sidepanel', l.rows);
  await a.push();
  await b.push();
  assert.deepEqual(userTexts(b), ['첫 질문', '둘째 질문']);

  // another page edited the second message: new rows reuse the ids, the last id is even lower than before
  const n = log();
  turn(n, 't1', '첫 질문');
  n.user('고친 질문');
  n.start('t3'); n.asst('새 답'); n.end('t3');
  assert.ok(lastId(n.rows) === lastId(l.rows), 'same number of rows: only the revision tells the rows apart');
  b.api.commands.length = 0;
  await b.push(n.rows, { transcript_revision: 1 });
  assert.deepEqual(b.rowReads().map((c) => c.after), [null]); // from the start, not after the last row held
  assert.deepEqual(userTexts(b), ['첫 질문', '고친 질문']);
  assert.equal(D.byRole(b.root, 'session-answer-text').some((e) => D.text(e).includes('새 답')), true);
  assert.equal(D.byRole(b.root, 'session-answer-text').some((e) => D.text(e).includes('둘째 질문의 답')), false);
  // the first view still shows the old rows until its own state arrives (nothing else tells it)
  assert.deepEqual(userTexts(a), ['첫 질문', '둘째 질문']);
  await a.push(n.rows, { transcript_revision: 1 });
  assert.deepEqual(userTexts(a), ['첫 질문', '고친 질문']);
});

test('a view with an editor open on a message that another page has rewritten closes the editor', async () => {
  const l = twoTurns();
  const m = mount('conversation', l.rows);
  await m.push();
  await openEditor(m, 1);
  const n = log();
  turn(n, 't1', '첫 질문');
  n.user('고친 질문'); n.start('t3'); n.asst('새 답'); n.end('t3');
  await m.push(n.rows, { transcript_revision: 1 });
  assert.equal(D.byRole(m.root, 'session-editor').length, 0);
  assert.deepEqual(userTexts(m), ['첫 질문', '고친 질문']);
});

test('row store: a new revision resets the rows, a pull in flight is dropped, the same revision does not', async () => {
  const served = [];
  let rows = [{ id: 10, role: 'user' }, { id: 20, role: 'assistant' }];
  const gate = { hold: null };
  const store = M.createRowStore({
    send: async (cmd) => { served.push(cmd.after); if (gate.hold) await gate.hold; return { ok: true, rows: rows.filter((r) => cmd.after === null || r.id > cmd.after), more: false }; },
    schedule: (fn) => fn,
    onChange: () => {},
  });
  store.sync('c1', 20, 0);
  await flush();
  assert.deepEqual(store.rows().map((r) => r.id), [10, 20]);
  store.sync('c1', 20, 0);
  await flush();
  assert.deepEqual(served, [null]);
  // revision 1, the same last id: read again from the start
  rows = [{ id: 10, role: 'user' }, { id: 20, role: 'user' }];
  store.sync('c1', 20, 1);
  await flush();
  assert.deepEqual(served, [null, null]);
  assert.deepEqual(store.rows().map((r) => r.role), ['user', 'user']);
  assert.equal(store.revision(), 1);
  // a pull still running for the old revision does not add its rows to the new ones
  let release;
  gate.hold = new Promise((resolve) => { release = resolve; });
  rows = [{ id: 10, role: 'user' }, { id: 20, role: 'assistant' }, { id: 30, role: 'assistant' }];
  store.sync('c1', 30, 1);
  rows = [{ id: 10, role: 'x' }, { id: 20, role: 'x' }, { id: 30, role: 'x' }, { id: 40, role: 'x' }];
  store.sync('c1', 40, 2);
  gate.hold = null;
  release();
  await flush();
  assert.deepEqual(store.rows().map((r) => r.role), ['x', 'x', 'x', 'x']);
  assert.deepEqual(store.rows().map((r) => r.id), [10, 20, 30, 40]);
  // a missing revision is 0
  store.sync('c1', 40, undefined);
  await flush();
  assert.equal(store.revision(), 0);
  assert.deepEqual(store.rows().map((r) => r.id), [10, 20, 30, 40]);
});

// ---- the model: a user row before the start row ---------------------------------------------------------

test('model: a user row that stands before the start row of its turn is one turn with its answer', () => {
  const l = log();
  turn(l, 't1', '첫');
  l.meta([{ id: '1', type: 'file', name: 'a.txt', mimeType: 'text/plain', path: './attachments/a.txt' }]);
  l.user('고친');
  l.start('t2');
  l.asst('새 답');
  const model = M.buildSessionModel({ rows: l.rows, session: session(l.rows, { status: 'idle' }) });
  assert.equal(model.turns.length, 2);
  const t = model.turns[1];
  assert.equal(t.user.text, '고친');
  assert.equal(t.user.attachments.length, 1);
  assert.equal(t.turnId, 't2');
  assert.equal(t.answer.text, '새 답');
  // the run has not started yet: the message stands alone, still one turn
  const solo = log();
  turn(solo, 't1', '첫');
  solo.user('고친');
  const alone = M.buildSessionModel({ rows: solo.rows, session: session(solo.rows, { status: 'errored', error: 'x' }) });
  assert.equal(alone.turns.length, 2);
  assert.equal(alone.turns[1].user.text, '고친');
});

// ---- retry (1.2) -------------------------------------------------------------------------------------------

test('retry: only after a stop or a failure of the last answer, only on the last turn, also after a stop by the user', async () => {
  const retries = (m) => D.byRole(m.root, 'session-retry').filter((e) => !e.hidden).length;

  // failed answer, session errored: one retry
  const e = log();
  e.start('t1'); e.user('질문'); e.asst('부분', 'error', { errorMessage: '503 과부하' });
  const me = mount('conversation', e.rows);
  await me.push(e.rows, { status: 'errored', error: '503 과부하' });
  assert.equal(retries(me), 1);

  // stopped answer, stopped by the user (interrupted): the line "중단됨" offers it
  const s = log();
  s.start('t1'); s.user('질문'); s.asst('...', 'aborted', { errorMessage: 'aborted' });
  const ms = mount('conversation', s.rows);
  await ms.push(s.rows, { status: 'interrupted' });
  assert.equal(retries(ms), 1);
  assert.equal(D.one(ms.root, 'session-interrupted').hidden, false);
  await D.one(ms.root, 'session-retry').click();
  assert.equal(ms.api.commands.filter((c) => c.type === 'ai_session_continue').length, 1);

  // an answer that finished well has none, whatever the session says
  const f = log();
  turn(f, 't1', '질문');
  for (const status of ['idle', 'errored', 'interrupted']) {
    const mf = mount('conversation', f.rows);
    await mf.push(f.rows, { status, error: status === 'errored' ? 'x' : null });
    assert.equal(retries(mf), 0, `finished answer, status ${status}`);
  }

  // an earlier turn that failed has none, the last turn that finished well neither
  const o = log();
  o.start('t1'); o.user('첫'); o.asst('실패', 'error', { errorMessage: 'boom' }); o.end('t1');
  turn(o, 't2', '둘째');
  const mo = mount('conversation', o.rows);
  await mo.push(o.rows, { status: 'errored', error: 'boom' });
  assert.equal(retries(mo), 0);

  // an idle session never offers it, even with a failed last answer
  const mi = mount('conversation', e.rows);
  await mi.push(e.rows, { status: 'idle' });
  assert.equal(retries(mi), 0);

  // a message without any answer (the run never started): errored and interrupted offer it
  const n = log();
  turn(n, 't1', '첫');
  n.user('고친');
  const mn = mount('conversation', n.rows);
  await mn.push(n.rows, { status: 'errored', error: '시작하지 못했습니다.' });
  assert.equal(retries(mn), 1);
  const mj = mount('conversation', n.rows);
  await mj.push(n.rows, { status: 'interrupted' });
  assert.equal(retries(mj), 1);

  // a run that is going has none
  const r = log();
  r.start('t1'); r.user('질문'); r.asst('부분', 'aborted', { errorMessage: 'aborted' });
  const mr = mount('conversation', r.rows);
  await mr.push(r.rows, { status: 'running' });
  assert.equal(retries(mr), 0);
});
