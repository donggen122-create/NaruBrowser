'use strict';
// The private "도움 됨 / 개선 필요" mark: which answers can carry one, and how the row store keeps what the core confirmed.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');

const M = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'session-model.js'));

function turnWith(stopReason, content, ended = true) {
  const rows = [];
  let id = 0;
  const add = (role, extra) => { const row = { id: (id += 10), role, timestamp: 1000 + id, ...extra }; rows.push(row); return row; };
  add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r1' });
  add('user', { content: [{ type: 'text', text: '질문' }] });
  const answer = add('assistant', { content, stopReason, provider: 'p', model: 'm' });
  if (ended) add('turn-lifecycle', { event: 'end', turnId: 't1', runId: 'r1', status: 'idle' });
  const model = M.buildSessionModel({ rows, session: { status: 'idle' }, now: 100000 });
  return { turn: model.turns[0], answer };
}
const text = (t) => ({ type: 'text', text: t });

test('only a finished answer that ended by itself carries a feedback row id', () => {
  const ok = turnWith('stop', [text('답입니다')]);
  assert.equal(ok.turn.feedbackRowId, ok.answer.id);
  // The answer is named with its timestamp too: a row id is reused after an edit.
  assert.equal(ok.turn.feedbackAt, ok.answer.timestamp);
  for (const reason of ['error', 'aborted', 'length', 'toolUse']) {
    const { turn } = turnWith(reason, [text('끊긴 답')]);
    assert.equal(turn.feedbackRowId, undefined, reason);
    assert.equal(turn.feedbackAt, undefined, reason);
  }
  const withTool = turnWith('stop', [text('호출'), { type: 'toolCall', id: 'c1', name: 'read_file', arguments: {} }]);
  assert.equal(withTool.turn.feedbackRowId, undefined);
  assert.equal(turnWith('stop', [text('   ')]).turn.feedbackRowId, undefined);
});

test('row store: marks come with the page, setFeedback keeps the confirmed state, a new revision forgets them', async () => {
  const replies = [
    { ok: true, rows: [{ id: 10, role: 'user', timestamp: 1, content: [] }, { id: 20, role: 'assistant', timestamp: 2, content: [], stopReason: 'stop' }], more: false, feedback: { 20: 'helpful', 30: 'bogus' } },
    { ok: true, rows: [{ id: 10, role: 'user', timestamp: 1, content: [] }], more: false, feedback: {} },
  ];
  const store = M.createRowStore({ send: async () => replies.shift(), schedule: () => {}, onChange: () => {}, limit: 500 });
  store.sync('c1', 20, 0);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(store.feedback(20), 'helpful');
  assert.equal(store.feedback(30), null); // not one of the two words
  store.setFeedback(20, 'improve');
  assert.equal(store.feedback(20), 'improve');
  store.setFeedback(20, null);
  assert.equal(store.feedback(20), null);
  store.setFeedback(20, 'helpful');
  store.sync('c1', 10, 1); // the record was rewritten: nothing of the old ids is kept
  assert.equal(store.feedback(20), null);
  await new Promise((resolve) => setImmediate(resolve));
});

test('row store: a moved feedback revision reads the marks again (two views agree), keeps the rows, and retries a failed read', async () => {
  const tick = () => new Promise((resolve) => setImmediate(resolve));
  const rows = [{ id: 10, role: 'user', timestamp: 1, content: [] }, { id: 20, role: 'assistant', timestamp: 2, content: [], stopReason: 'stop' }];
  const pages = [{ ok: true, rows, more: false, feedback: { 20: 'helpful' } }];
  const sent = [];
  const store = M.createRowStore({ send: async (command) => { sent.push(command); return pages.shift(); }, schedule: () => {}, onChange: () => {}, limit: 500 });
  store.sync('c1', 20, 0, 7);
  await tick();
  assert.equal(store.feedback(20), 'helpful');
  store.sync('c1', 20, 0, 7); // nothing moved: nothing is read
  await tick();
  assert.equal(sent.length, 1);
  pages.push({ ok: true, rows, more: false, feedback: { 20: 'improve' } }); // another view changed the mark
  store.sync('c1', 20, 0, 8);
  await tick();
  assert.equal(sent.length, 2);
  assert.equal(sent[1].after, null);
  assert.equal(store.feedback(20), 'improve');
  assert.equal(store.rows().length, 2);
  pages.push({ ok: true, rows, more: false, feedback: {} }); // and took it away
  store.sync('c1', 20, 0, 9);
  await tick();
  assert.equal(store.feedback(20), null);
  pages.push({ ok: false }); // a failed read keeps what is held and is tried again at the next state
  store.sync('c1', 20, 0, 10);
  await tick();
  assert.equal(store.feedback(20), null);
  pages.push({ ok: true, rows, more: false, feedback: { 20: 'helpful' } });
  store.sync('c1', 20, 0, 10);
  await tick();
  assert.equal(store.feedback(20), 'helpful');
  // A state without the number (an old core) never reads.
  store.sync('c1', 20, 0);
  await tick();
  assert.equal(sent.length, 5);
});
