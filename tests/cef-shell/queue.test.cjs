'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const V = require(path.join(ext, 'ai-view.js'));

function mount(name, ai, reply) {
  const doc = D.makeDoc();
  const api = D.fakeApi(reply);
  P.PAGES[name]({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api });
  api.commands.length = 0;
  api.push(ai);
  return { api, root: doc.app };
}
const item = (id, over = {}) => ({ id, conversation_id: 'c1', title: '첫 대화', prompt: `질문 ${id}`, provider: 'openai-codex', model: 'gpt-x', mode: 'off', attachments: 0, queued_at_ms: 1, ...over });
const q = (items, over = {}) => ({ items, paused: false, reason: null, ...over });
const items = (n) => Array.from({ length: n }, (_, i) => item(`q${i + 1}`));
const routine = { items: [], timezone: '', error: '', last_finished: null, running: { routine_id: 'r1', name: '아침', started_at_ms: 1, conversation_id: 'c9' } };
const agentRunning = { available: true, enabled: true, mode: 'read', running: true, run_id: 'a1' };
const send = (root) => D.one(root, 'send');
const type = async (root, text) => { const p = D.one(root, 'prompt'); p.value = text; await p.fire('input'); return p; };

test('normalizeQueue: safe defaults and filtering', () => {
  assert.deepEqual(V.normalizeQueue(undefined), { items: [], paused: false, reason: '', notice: '' });
  assert.equal(V.normalizeQueue({ notice: '대기 항목 1개를 지웠습니다.' }).notice, '대기 항목 1개를 지웠습니다.');
  assert.deepEqual(V.normalizeAi({}).queue, { items: [], paused: false, reason: '', notice: '' });
  const n = V.normalizeQueue({ items: [null, { prompt: 'x' }, { id: 'a', prompt: 5, attachments: -1, mode: 'zzz', provider: 'nope', conversation_id: 3 }, item('b', { mode: 'act', attachments: 2 })], paused: 'yes', reason: '한도' });
  assert.equal(n.items.length, 2);
  assert.deepEqual(n.items[0], { id: 'a', conversation_id: null, title: '', prompt: '', provider: null, model: '', mode: 'off', attachments: 0, queued_at_ms: n.items[0].queued_at_ms });
  assert.equal(n.items[1].mode, 'act');
  assert.equal(n.paused, false);
  assert.equal(V.normalizeQueue({ paused: true, reason: '한도' }).reason, '한도');
});

for (const name of ['conversation', 'sidepanel']) {
  test(`${name}: composer label and enable rules in every busy case`, async () => {
    const idle = mount(name, D.sampleAi());
    assert.equal(D.text(send(idle.root)), '보내기');
    assert.equal(D.one(idle.root, 'queue').hidden, true);
    assert.equal(D.one(idle.root, 'queue-full').hidden, true);

    for (const [label, over] of [['running', { running: true }], ['agent', { agent: agentRunning }], ['routine', { routines: routine }]]) {
      const { root, api } = mount(name, D.sampleAi(over));
      assert.equal(D.text(send(root)), '대기열에 추가', label);
      assert.equal(send(root).hidden, false, label);
      assert.equal(D.one(root, 'prompt').disabled, false, label);
      assert.equal(send(root).disabled, true, `${label}: empty text`);
      assert.equal(D.one(root, 'cancel').hidden, label === 'routine', `${label}: cancel only for a running answer`);
      const prompt = await type(root, '  다음 질문  ');
      assert.equal(send(root).disabled, false, label);
      await prompt.fire('keydown', { key: 'Enter', shiftKey: false });
      await new Promise(setImmediate);
      assert.deepEqual(api.commands, [{ type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '다음 질문', ...(name === 'conversation' ? { expected_active_id: 'c1' } : {}) }], label);
      assert.equal(prompt.value, '', label);
    }
    const r = mount(name, D.sampleAi({ routines: routine }));
    assert.equal(D.one(r.root, 'routine-busy').hidden, false);
    assert.equal(D.one(r.root, 'routine-busy').textContent, '루틴이 끝나면 차례로 보냅니다.');
    const running = mount(name, D.sampleAi({ running: true, routines: routine }));
    assert.equal(D.one(running.root, 'routine-busy').hidden, true);
  });

  test(`${name}: input stays locked without a connection or model`, () => {
    const { root } = mount(name, D.sampleAi({ running: true, provider: 'claude-code' }));
    assert.equal(D.one(root, 'prompt').disabled, true);
    assert.equal(send(root).disabled, true);
  });

  test(`${name}: a full queue disables adding with a note, also while idle`, async () => {
    for (const over of [{ running: true }, {}]) {
      const { root, api } = mount(name, D.sampleAi({ ...over, queue: q(items(5)) }));
      const prompt = await type(root, '여섯째');
      assert.equal(send(root).disabled, true);
      assert.equal(D.one(root, 'queue-full').hidden, false);
      assert.equal(D.one(root, 'queue-full').textContent, '대기열이 가득 찼습니다(5개).');
      await prompt.fire('keydown', { key: 'Enter', shiftKey: false });
      await D.one(root, 'composer').fire('submit');
      assert.deepEqual(api.commands, []);
    }
    const four = mount(name, D.sampleAi({ running: true, queue: q(items(4)) }));
    await type(four.root, 'x');
    assert.equal(send(four.root).disabled, false);
    assert.equal(D.one(four.root, 'queue-full').hidden, true);
  });

  test(`${name}: queue list rows, labels and commands`, async () => {
    const list = [
      item('q1', { prompt: '첫째 <b>질문</b>', mode: 'read', attachments: 2 }),
      item('q2', { conversation_id: 'c2', title: '둘째', mode: 'navigate' }),
      item('q3', { conversation_id: 'c9', title: '', prompt: 'ㄱ'.repeat(100), mode: 'act' }),
    ];
    const { root, api } = mount(name, D.sampleAi({ running: true, queue: q(list) }));
    assert.equal(D.one(root, 'queue').hidden, false);
    assert.equal(D.one(root, 'queue-title').textContent, '대기열 3/5');
    const rows = D.byRole(root, 'queue-item');
    assert.deepEqual(rows.map((r) => r.attributes['data-id']), ['q1', 'q2', 'q3']);
    assert.deepEqual(rows.map((r) => D.byRole(r, 'queue-number')[0].textContent), ['1', '2', '3']);
    assert.equal(D.byRole(rows[0], 'queue-prompt')[0].textContent, '첫째 <b>질문</b>');
    assert.equal(D.byRole(rows[0], 'queue-meta')[0].textContent, '읽기 · 첨부 2개');
    assert.equal(D.byRole(rows[0], 'queue-meta')[0].hidden, false);
    assert.equal(D.byRole(rows[1], 'queue-meta')[0].textContent, '대화: 둘째 · 탭 작업');
    assert.equal(D.byRole(rows[2], 'queue-meta')[0].textContent, '대화: 제목 없음 · 페이지 조작');
    assert.equal(D.byRole(rows[2], 'queue-prompt')[0].textContent, 'ㄱ'.repeat(80) + '…');
    assert.equal(D.byRole(rows[2], 'queue-prompt')[0].attributes.title, 'ㄱ'.repeat(100));
    const plain = mount(name, D.sampleAi({ queue: q([item('p1')]) }));
    assert.equal(D.byRole(plain.root, 'queue-meta')[0].hidden, true);
    assert.equal(D.byRole(rows[0], 'queue-up')[0].disabled, true);
    assert.equal(D.byRole(rows[2], 'queue-down')[0].disabled, true);
    await D.byRole(rows[1], 'queue-up')[0].click();
    await D.byRole(rows[1], 'queue-down')[0].click();
    await D.byRole(rows[2], 'queue-remove')[0].click();
    assert.deepEqual(api.commands, [
      { type: 'ai_queue_move', id: 'q2', delta: -1 },
      { type: 'ai_queue_move', id: 'q2', delta: 1 },
      { type: 'ai_queue_remove', id: 'q3' },
    ]);
  });

  test(`${name}: inline edit saves with ai_queue_update, validates and shows errors in place`, async () => {
    let fail = true;
    const { root, api } = mount(name, D.sampleAi({ running: true, queue: q([item('q1'), item('q2')]) }), (c) => (c.type === 'ai_queue_update' && fail ? { ok: false, error: '이미 보냈습니다' } : { ok: true }));
    const row = () => D.byRole(root, 'queue-item')[0];
    const editor = () => D.byRole(row(), 'queue-edit-text')[0].parent;
    assert.equal(editor().hidden, true);
    await D.byRole(row(), 'queue-edit')[0].click();
    assert.equal(editor().hidden, false);
    const input = D.byRole(row(), 'queue-edit-text')[0];
    assert.equal(input.value, '질문 q1');
    input.value = '   ';
    await D.byRole(row(), 'queue-edit-save')[0].click();
    assert.equal(D.byRole(row(), 'queue-edit-error')[0].textContent, '메시지를 입력하세요.');
    input.value = 'x'.repeat(8001);
    await D.byRole(row(), 'queue-edit-save')[0].click();
    assert.match(D.byRole(row(), 'queue-edit-error')[0].textContent, /8,000자/);
    assert.deepEqual(api.commands, []);
    input.value = ' 고친 질문 ';
    await D.byRole(row(), 'queue-edit-save')[0].click();
    assert.deepEqual(api.commands, [{ type: 'ai_queue_update', id: 'q1', prompt: '고친 질문' }]);
    assert.equal(D.byRole(row(), 'queue-edit-error')[0].textContent, '이미 보냈습니다');
    assert.equal(D.byRole(row(), 'queue-edit-error')[0].hidden, false);
    assert.equal(editor().hidden, false, 'editor stays open on failure');
    api.push(D.sampleAi({ running: true, queue: q([item('q1'), item('q2'), item('q3')]) }), 2);
    assert.equal(editor().hidden, false, 'open editor survives a state push');
    assert.equal(D.byRole(row(), 'queue-edit-text')[0].value, ' 고친 질문 ');
    fail = false;
    await D.byRole(row(), 'queue-edit-save')[0].click();
    assert.equal(editor().hidden, true);
    await D.byRole(row(), 'queue-edit')[0].click();
    await D.byRole(row(), 'queue-edit-cancel')[0].click();
    assert.equal(editor().hidden, true);
  });

  test(`${name}: a failed move or remove shows the error in place`, async () => {
    const { root } = mount(name, D.sampleAi({ running: true, queue: q([item('q1'), item('q2')]) }), () => ({ ok: false, error: '대기열 오류' }));
    assert.equal(D.one(root, 'queue-error').hidden, true);
    await D.byRole(D.byRole(root, 'queue-item')[1], 'queue-up')[0].click();
    assert.equal(D.one(root, 'queue-error').hidden, false);
    assert.equal(D.one(root, 'queue-error').textContent, '대기열 오류');
  });

  test(`${name}: clear all asks first, then sends ai_queue_clear`, async () => {
    const { root, api } = mount(name, D.sampleAi({ running: true, queue: q(items(2)) }));
    assert.equal(D.one(root, 'queue-clear-box').hidden, true);
    await D.one(root, 'queue-clear').click();
    assert.equal(D.one(root, 'queue-clear-box').hidden, false);
    assert.equal(D.one(root, 'queue-clear-text').textContent, '대기 중인 메시지 2개를 모두 지울까요?');
    await D.one(root, 'queue-clear-cancel').click();
    assert.equal(D.one(root, 'queue-clear-box').hidden, true);
    assert.deepEqual(api.commands, []);
    await D.one(root, 'queue-clear').click();
    await D.one(root, 'queue-clear-confirm').click();
    assert.deepEqual(api.commands, [{ type: 'ai_queue_clear' }]);
    assert.equal(D.one(root, 'queue-clear-box').hidden, true);
  });

  test(`${name}: paused banner shows the reason and resumes`, async () => {
    const { root, api } = mount(name, D.sampleAi({ queue: q(items(1), { paused: true, reason: '한도에 도달했습니다' }) }));
    assert.equal(D.one(root, 'queue-paused').hidden, false);
    assert.equal(D.one(root, 'queue-paused-text').textContent, '대기열이 멈췄습니다: 한도에 도달했습니다');
    await D.one(root, 'queue-resume').click();
    assert.deepEqual(api.commands, [{ type: 'ai_queue_resume' }]);
    const none = mount(name, D.sampleAi({ queue: q(items(1)) }));
    assert.equal(D.one(none.root, 'queue-paused').hidden, true);
    const empty = mount(name, D.sampleAi({ queue: q([], { paused: true }) }));
    assert.equal(D.one(empty.root, 'queue').hidden, false);
    assert.equal(D.one(empty.root, 'queue-paused-text').textContent, '대기열이 멈췄습니다.');
  });

  test(`${name}: messages sent from the queue carry a small mark`, () => {
    const base = D.sampleAi();
    const messages = [...base.messages, { id: 'm3', role: 'user', text: '대기', status: 'complete', author: null, queued: true }, { id: 'm4', role: 'assistant', text: '답', status: 'complete', author: null, queued: true }];
    const { root } = mount(name, { ...base, messages });
    const marks = D.byRole(root, 'message-queued');
    assert.deepEqual(marks.map((m) => m.hidden), [true, true, false, true]);
    assert.equal(marks[2].textContent, '대기열에서 보냄');
  });
}
