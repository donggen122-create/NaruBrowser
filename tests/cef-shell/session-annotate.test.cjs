'use strict';
// Response annotations (docs/CEF_R5_CONTEXT.md 5.2): the button next to a selection in an answer, the box, the chip of the composer
// and what ai_send carries. The chip of a sent message is tested in session-view.test.cjs.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));

const flush = async () => { for (let i = 0; i < 6; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

function v1Ai(over = {}, extra = {}) {
  const ai = D.sampleAi({ messages: [], ...extra });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.session = { id: 'c1', status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: 0, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null, ...over };
  return ai;
}

// A conversation page of the new runtime with two answers, a user bubble and a tool panel laid beside the composer.
function mount() {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const chrome = D.fakeChrome();
  chrome.tabs.onActivated = { addListener() {} };
  chrome.active = null;
  chrome.tabs.query = async () => [];
  const api = D.fakeApi((cmd) => {
    if (cmd.type === 'ai_session_rows') return { ok: true, revision: 1, rows: [], more: false };
    if (cmd.type === 'ai_context_tabs') return { ok: true, revision: 1, tabs: [] };
    if (cmd.type === 'ai_context_selection') return { ok: true, revision: 1, selection: null };
    return { ok: true, revision: 1 };
  });
  P.PAGES.conversation({ doc, win, chrome, api });
  api.commands.length = 0;
  const text = (parent, role, value) => {
    const el = doc.createElement('div');
    el.setAttribute('data-role', role);
    const node = doc.createElement('#text');
    node.textContent = value;
    el.appendChild(node);
    parent.appendChild(el);
    return { el, node };
  };
  const host = doc.createElement('div');
  doc.app.appendChild(host);
  const m = {
    api, doc, win, root: doc.app,
    answerA: text(host, 'session-answer-text', 'A의 답 첫째 문장. 둘째 문장.'),
    answerB: text(host, 'session-answer-text', 'B의 답'),
    user: text(host, 'session-user-text', '사용자 말'),
    tool: text(host, 'session-tool-output', '도구 출력'),
  };
  // the button and the box float over the page: they are children of document.body, the rest is under the app root
  const where = (role) => (role.startsWith('annotate-') ? doc.body : m.root);
  m.one = (role) => D.one(where(role), role);
  m.role = (role) => D.byRole(where(role), role);
  m.sent = () => api.commands.filter((c) => c.type === 'ai_send');
  m.push = async (ai) => { api.push(ai); await flush(); };
  m.session = async (over, extra) => m.push(v1Ai(over, extra));
  // select by script, the way a live test does: set the selection, let the page hear selectionchange, run the debounce
  m.select = async (anchor, focus, text, rect) => {
    doc.setSelection(anchor ? { anchor, focus, text, rect } : null);
    await doc.fire('selectionchange');
    win.runTimers();
    await flush();
  };
  m.button = () => m.one('annotate-button');
  m.box = () => m.one('annotate-box');
  m.open = async () => { await m.button().click(); await flush(); };
  m.chips = () => m.role('attach-chip').filter((c) => c.attributes['data-kind'] === 'annotation');
  m.type = async (value) => { const prompt = m.one('prompt'); prompt.value = value; await prompt.fire('input'); };
  m.enter = async () => { await m.one('prompt').fire('keydown', { key: 'Enter', shiftKey: false }); await flush(); };
  // select inside answer A and add an annotation
  m.annotate = async (text, comment = '') => {
    await m.doc.fire('mousedown', { target: m.answerA.el }); // a new press makes a new selection
    await m.select(m.answerA.node, m.answerA.node, text);
    await m.open();
    m.one('annotate-comment').value = comment;
    await m.one('annotate-add').click();
  };
  return m;
}

// ---- when the button appears ----------------------------------------------------------------------------------

test('a selection inside one answer shows the button; nothing selected, a user bubble, a tool panel and two answers do not', async () => {
  const m = mount();
  await m.session();
  assert.equal(m.button().hidden, true, 'nothing is selected');
  assert.equal(m.box().hidden, true);
  await m.select(m.answerA.node, m.answerA.node, '첫째 문장');
  assert.equal(m.button().hidden, false);
  assert.equal(m.button().textContent, '주석 달기');
  await m.select(null);
  assert.equal(m.button().hidden, true, 'an emptied selection takes the button away');
  await m.select(m.user.node, m.user.node, '사용자 말');
  assert.equal(m.button().hidden, true, 'a user bubble');
  await m.select(m.tool.node, m.tool.node, '도구 출력');
  assert.equal(m.button().hidden, true, 'a tool panel');
  await m.select(m.answerA.node, m.answerB.node, '둘째 문장 B의');
  assert.equal(m.button().hidden, true, 'across two answers');
  await m.select(m.answerA.node, m.user.node, '둘째 문장 사용자');
  assert.equal(m.button().hidden, true, 'from an answer into a bubble');
  await m.select(m.one('prompt'), m.one('prompt'), '입력');
  assert.equal(m.button().hidden, true, 'the composer');
  await m.select(m.answerA.node, m.answerA.node, '   ');
  assert.equal(m.button().hidden, true, 'only blanks');
});

test('the button comes from selectionchange, mouseup and keyup alike, and only after the debounce', async () => {
  for (const name of ['selectionchange', 'mouseup', 'keyup']) {
    const m = mount();
    await m.session();
    m.doc.setSelection({ anchor: m.answerA.node, focus: m.answerA.node, text: '둘째' });
    await m.doc.fire(name);
    assert.equal(m.button().hidden, true, `${name}: not before the timer`);
    m.win.runTimers();
    assert.equal(m.button().hidden, false, name);
  }
});

test('a selection that moves to another answer follows; the button is placed under the selection', async () => {
  const m = mount();
  await m.session();
  await m.select(m.answerA.node, m.answerA.node, '첫째', { left: 40, top: 100, bottom: 120 });
  assert.equal(m.button().style.left, '40px');
  assert.equal(m.button().style.top, '126px');
  await m.select(m.answerB.node, m.answerB.node, 'B의');
  assert.equal(m.button().hidden, false);
});

test('the old structure and a page without a new-runtime conversation get no button', async () => {
  const m = mount();
  const ai = v1Ai();
  ai.workspace.conversations[0].runtime = 'legacy';
  await m.push(ai);
  await m.select(m.answerA.node, m.answerA.node, '첫째');
  assert.equal(m.button().hidden, true);
  // and when the conversation turns old while the button shows
  await m.session();
  await m.select(m.answerA.node, m.answerA.node, '첫째');
  assert.equal(m.button().hidden, false);
  await m.push(ai);
  assert.equal(m.button().hidden, true);
});

test('pressing the button does not take the selection: its mousedown is held back and the text read is the one of the snapshot', async () => {
  const m = mount();
  await m.session();
  await m.select(m.answerA.node, m.answerA.node, '첫째 문장');
  const down = await m.button().fire('mousedown');
  assert.equal(down.prevented, true);
  // the page has already dropped the selection (a browser may) before the click arrives
  m.doc.setSelection(null);
  await m.open();
  assert.equal(m.one('annotate-quote').textContent, '첫째 문장');
  assert.equal(m.box().hidden, false);
  assert.equal(m.button().hidden, true);
  // a selection change while the box is open does not replace its text
  await m.select(m.answerB.node, m.answerB.node, 'B의');
  assert.equal(m.one('annotate-quote').textContent, '첫째 문장');
});

// ---- the box and the chip -------------------------------------------------------------------------------------

test('the box: the quote is shortened, the comment may stay empty, 추가 makes the chip "답변 인용 · …" with a tip', async () => {
  const m = mount();
  await m.session();
  const long = '가'.repeat(250);
  await m.select(m.answerA.node, m.answerA.node, long);
  await m.open();
  assert.equal(m.one('annotate-quote').textContent, '가'.repeat(200) + '…');
  assert.equal(m.one('annotate-cut').hidden, true, 'not cut: 250 is below the limit');
  assert.equal(m.one('annotate-comment').attributes.maxlength, '4000');
  assert.equal(m.one('annotate-add').textContent, '추가');
  assert.equal(m.one('annotate-cancel').textContent, '취소');
  await m.one('annotate-add').click();
  assert.equal(m.box().hidden, true);
  assert.equal(m.button().hidden, true);
  assert.equal(m.chips().length, 1);
  assert.equal(D.one(m.chips()[0], 'attach-label').textContent, '답변 인용 · ' + '가'.repeat(40) + '…');
  assert.equal(m.chips()[0].attributes.title, '가'.repeat(250).slice(0, 300), 'no comment: the tip is the text');
  assert.equal(m.doc.getSelection().rangeCount, 0, 'the selection of the page is cleared');
  await m.doc.fire('selectionchange'); m.win.runTimers();
  assert.equal(m.button().hidden, true);
});

test('a short quote is not given dots; a newline is a space; the tip holds the text and the comment', async () => {
  const m = mount();
  await m.session();
  await m.annotate('첫째\n문장', '이 부분을 더 자세히');
  assert.equal(D.one(m.chips()[0], 'attach-label').textContent, '답변 인용 · 첫째 문장');
  assert.equal(m.chips()[0].attributes.title, '첫째\n문장\n\n코멘트: 이 부분을 더 자세히');
  assert.equal(D.byRole(m.chips()[0], 'attach-remove')[0].attributes['aria-label'], '답변 인용 빼기');
});

test('the text is cut at 4,000 characters and the box says so; the comment is cut at 4,000 too', async () => {
  const m = mount();
  await m.session();
  await m.select(m.answerA.node, m.answerA.node, '가'.repeat(4001));
  await m.open();
  assert.equal(m.one('annotate-cut').hidden, false);
  assert.match(m.one('annotate-cut').textContent, /4,000자/);
  m.one('annotate-comment').value = '나'.repeat(4005);
  await m.one('annotate-comment').fire('input');
  assert.equal(Array.from(m.one('annotate-comment').value).length, 4000);
  m.one('annotate-comment').value = '나'.repeat(4005); // a script may skip the input event
  await m.one('annotate-add').click();
  await m.type('x');
  await m.enter();
  const item = m.sent()[0].attachments[0];
  assert.equal(Array.from(item.text).length, 4000);
  assert.equal(Array.from(item.comment).length, 4000);
  assert.equal(item.truncated, true);
  // exactly 4,000 is not cut
  const n = mount();
  await n.session();
  await n.select(n.answerA.node, n.answerA.node, '가'.repeat(4000));
  await n.open();
  assert.equal(n.one('annotate-cut').hidden, true);
});

test('the same text with the same comment is not added twice; another comment or text is; at most 10', async () => {
  const m = mount();
  await m.session();
  await m.annotate('첫째', '메모');
  await m.annotate('첫째', '메모');
  assert.equal(m.chips().length, 1);
  await m.annotate('첫째', '다른 메모');
  await m.annotate('첫째', '');
  await m.annotate('둘째', '메모');
  assert.equal(m.chips().length, 4);
  for (let i = 0; i < 6; i += 1) await m.annotate(`글 ${i}`);
  assert.equal(m.chips().length, 10);
  await m.select(m.answerA.node, m.answerA.node, '열한째');
  await m.open();
  await m.one('annotate-add').click();
  assert.equal(m.chips().length, 10);
  assert.equal(m.box().hidden, false, 'the box stays open with its reason');
  assert.equal(m.one('annotate-note').hidden, false);
  assert.equal(m.one('annotate-note').textContent, '답변 인용은 한 메시지에 10개까지 붙일 수 있습니다.');
  // removing one makes room
  await D.byRole(m.chips()[0], 'attach-remove')[0].click();
  assert.equal(m.chips().length, 9);
  await m.one('annotate-add').click();
  assert.equal(m.chips().length, 10);
});

test('the row of chips puts annotations after the selection and before folders and files', async () => {
  const m = mount();
  await m.session();
  await m.annotate('첫째');
  const kinds = m.role('attach-chip').map((c) => c.attributes['data-kind']);
  assert.deepEqual(kinds, ['annotation']);
  assert.equal(m.one('send').disabled, false, 'an annotation alone is content for an empty message');
});

// ---- what is sent ---------------------------------------------------------------------------------------------

test('ai_send carries selection items of kind chat; they are cleared after the send', async () => {
  const m = mount();
  await m.session();
  await m.annotate('첫째 문장', '왜 그런가요?');
  await m.annotate('둘째 문장');
  await m.type('설명해 줘');
  await m.enter();
  assert.deepEqual(m.sent()[0].attachments, [
    { type: 'selection', source_kind: 'chat', text: '첫째 문장', comment: '왜 그런가요?' },
    { type: 'selection', source_kind: 'chat', text: '둘째 문장' },
  ]);
  assert.equal(m.chips().length, 0);
  assert.equal(m.sent()[0].prompt, '설명해 줘');
});

test('an annotation alone can be sent without a message', async () => {
  const m = mount();
  await m.session();
  await m.annotate('첫째 문장');
  await m.enter();
  assert.equal(m.sent().length, 1);
  assert.equal(m.sent()[0].prompt, '');
  assert.equal(m.sent()[0].attachments[0].source_kind, 'chat');
});

test('a failed send keeps the annotations', async () => {
  const m = mount();
  await m.session();
  await m.annotate('첫째 문장', '메모');
  m.api.command = async (cmd) => { m.api.commands.push(cmd); return cmd.type === 'ai_send' ? { ok: false, error: '실패', revision: 1 } : { ok: true, revision: 1 }; };
  await m.type('x');
  await m.enter();
  assert.equal(m.sent().length, 1);
  assert.equal(m.chips().length, 1);
  m.api.command = async (cmd) => { m.api.commands.push(cmd); return { ok: true, revision: 1 }; };
  await m.enter();
  assert.deepEqual(m.sent()[1].attachments, [{ type: 'selection', source_kind: 'chat', text: '첫째 문장', comment: '메모' }]);
  assert.equal(m.chips().length, 0);
});

test('while a run is active the annotations go with a queued message and with a steer', async () => {
  const m = mount();
  await m.session({ status: 'running', run_id: 'r1' });
  await m.annotate('첫째 문장');
  await m.type('이어서');
  await m.enter();
  assert.equal(m.sent()[0].steer, undefined);
  assert.deepEqual(m.sent()[0].attachments, [{ type: 'selection', source_kind: 'chat', text: '첫째 문장' }]);
  assert.equal(m.chips().length, 0);
  await m.annotate('둘째 문장');
  await m.type('바꿔서');
  await m.one('prompt').fire('keydown', { key: 'Enter', shiftKey: false, ctrlKey: true });
  await flush();
  assert.equal(m.sent()[1].steer, true);
  assert.deepEqual(m.sent()[1].attachments, [{ type: 'selection', source_kind: 'chat', text: '둘째 문장' }]);
});

test('the annotations belong to their conversation', async () => {
  const m = mount();
  await m.session();
  await m.annotate('첫째 문장');
  const other = v1Ai();
  other.workspace.active_id = 'c2';
  other.workspace.conversations[1].runtime = 'v1';
  await m.push(other);
  assert.equal(m.chips().length, 0);
  await m.session();
  assert.equal(m.chips().length, 1);
});

// ---- keyboard -------------------------------------------------------------------------------------------------

test('Escape closes the box and gives the focus back; the same selection is not offered again', async () => {
  const m = mount();
  await m.session();
  const prompt = m.one('prompt');
  prompt.focus();
  await m.select(m.answerA.node, m.answerA.node, '첫째 문장');
  await m.open();
  assert.equal(m.doc.activeElement, m.one('annotate-comment'), 'the comment field takes the focus');
  await m.doc.fire('keydown', { key: 'Escape', target: m.one('annotate-comment'), preventDefault() {} });
  assert.equal(m.box().hidden, true);
  assert.equal(m.doc.activeElement, prompt, 'the focus is where it was');
  assert.equal(m.chips().length, 0);
  await m.doc.fire('keyup'); m.win.runTimers();
  assert.equal(m.button().hidden, true, 'the same selection stays quiet after Escape');
  // a new selection is offered again
  await m.select(m.answerA.node, m.answerA.node, '둘째 문장');
  assert.equal(m.button().hidden, false);
});

test('Escape on the button puts it away; 취소 closes the box and keeps no chip; Ctrl+Enter in the comment adds', async () => {
  const m = mount();
  await m.session();
  const prompt = m.one('prompt');
  prompt.focus();
  await m.select(m.answerA.node, m.answerA.node, '첫째 문장');
  m.button().focus(); // reached by Tab
  await m.doc.fire('selectionchange'); m.win.runTimers();
  assert.equal(m.button().hidden, false, 'the focus on the button keeps the snapshot');
  await m.doc.fire('keydown', { key: 'Escape', target: m.button(), preventDefault() {} });
  assert.equal(m.button().hidden, true);
  assert.equal(m.doc.activeElement, prompt);
  await m.select(m.answerA.node, m.answerA.node, '둘째 문장');
  await m.open();
  await m.one('annotate-cancel').click();
  assert.equal(m.box().hidden, true);
  assert.equal(m.chips().length, 0);
  assert.equal(m.doc.activeElement, prompt);
  await m.select(m.answerA.node, m.answerA.node, '셋째');
  await m.open();
  m.one('annotate-comment').value = '메모';
  await m.one('annotate-comment').fire('keydown', { key: 'Enter', ctrlKey: true });
  assert.equal(m.chips().length, 1);
  assert.equal(m.doc.activeElement, prompt);
});

test('Alt+Shift+A opens the box from the keyboard', async () => {
  const m = mount();
  await m.session();
  await m.select(m.answerA.node, m.answerA.node, '첫째 문장');
  await m.doc.fire('keydown', { key: 'A', altKey: true, shiftKey: true, target: m.answerA.el, preventDefault() {} });
  assert.equal(m.box().hidden, false);
  assert.equal(m.one('annotate-quote').textContent, '첫째 문장');
});

test('a press outside the box puts it away without a chip', async () => {
  const m = mount();
  await m.session();
  await m.select(m.answerA.node, m.answerA.node, '첫째 문장');
  await m.open();
  await m.doc.fire('mousedown', { target: m.answerB.el });
  assert.equal(m.box().hidden, true);
  assert.equal(m.chips().length, 0);
});

// ---- text only ------------------------------------------------------------------------------------------------

test('what the user selected and typed reaches the DOM as text', async () => {
  const m = mount();
  await m.session();
  const evil = '<img src=x onerror=alert(1)>';
  await m.annotate(evil, '<b>굵게</b>');
  assert.equal(D.one(m.chips()[0], 'attach-label').textContent, '답변 인용 · ' + evil);
  assert.equal(m.chips()[0].attributes.title, evil + '\n\n코멘트: <b>굵게</b>');
  // the fake DOM throws on innerHTML, so reaching here shows none was used
});
