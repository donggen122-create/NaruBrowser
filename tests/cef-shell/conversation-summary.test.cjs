'use strict';
// "대화 요약 고정…" in the "…" menu of the conversation header (cef-host/extension/shell-frame.js): one short personal
// summary of an ordinary conversation, pinned above the transcript, written only by 저장 / 고정 해제.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));

const flush = async () => { for (let i = 0; i < 8; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

function v1Ai(active = 'c1', pinned = {}, over = {}) {
  const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } });
  for (const c of ai.workspace.conversations) { c.runtime = 'v1'; if (pinned[c.id]) c.pinned_summary = pinned[c.id]; }
  ai.workspace.active_id = active;
  ai.session = { id: active, status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: 10, transcript_revision: 1, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null, ...over };
  return ai;
}

function mount(ai, reply = () => ({ ok: true, revision: 1 })) {
  const doc = D.makeDoc();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, revision: 1, rows: [], more: false } : reply(cmd)));
  P.PAGES.conversation({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api });
  api.push(ai);
  const m = { api, doc, one: (role) => D.one(doc.app, role), all: (role) => D.byRole(doc.app, role) };
  m.push = async (next) => { api.push(next); await flush(); };
  m.sent = () => api.commands.filter((c) => c.type === 'ai_pin_conversation_summary');
  m.open = async () => { await m.one('conversation-menu-button').click(); await m.one('conversation-summary-open').click(); await flush(); };
  return m;
}

test('메뉴: 일반 대화에만 있고, 고정한 요약이 있으면 "수정…"이 되며, 열기 전에는 편집기가 없다', async () => {
  const m = mount(v1Ai());
  await flush();
  await m.one('conversation-menu-button').click();
  assert.match(D.text(m.one('conversation-summary-open')), /대화 요약 고정…/);
  assert.equal(m.one('pinned-summary').hidden, true);
  await m.one('conversation-summary-open').click();
  assert.equal(m.one('pinned-summary').hidden, false);
  assert.equal(m.one('pinned-summary-form').hidden, false);
  assert.equal(m.doc.activeElement, m.one('pinned-summary-input'));
  assert.equal(m.one('pinned-summary-input').attributes['aria-label'], '대화 요약');
  assert.equal(m.one('pinned-summary-unpin').hidden, true, 'nothing to unpin yet');
  assert.deepEqual(m.sent(), []);

  const pinned = mount(v1Ai('c1', { c1: '메모' }));
  await flush();
  await pinned.one('conversation-menu-button').click();
  assert.match(D.text(pinned.one('conversation-summary-open')), /대화 요약 수정…/);

  const run = v1Ai();
  run.workspace.conversations[0].routine_run = true;
  const other = mount(run);
  await flush();
  await other.one('conversation-menu-button').click();
  assert.equal(other.all('conversation-summary-open').length, 0);
  const old = mount(D.sampleAi());
  await flush();
  await old.one('conversation-menu-button').click();
  assert.equal(old.all('conversation-summary-open').length, 0, 'old runtime: no entry');
});

test('저장·취소·고정 해제: 명시적으로만 보내고, 빈 글과 긴 글은 보내지 않는다', async () => {
  const m = mount(v1Ai('c1', { c1: '예전 요약' }));
  await flush();
  assert.equal(m.one('pinned-summary-text').textContent, '예전 요약');
  assert.equal(m.one('pinned-summary-view').hidden, false);
  await m.open();
  assert.equal(m.one('pinned-summary-input').value, '예전 요약');
  assert.equal(m.one('pinned-summary-view').hidden, true, 'the editor stands where the summary stood');

  const input = m.one('pinned-summary-input');
  input.value = '  \n ';
  await m.one('pinned-summary-form').fire('submit');
  assert.match(m.one('pinned-summary-status').textContent, /요약을 입력해 주세요/);
  input.value = '가'.repeat(1001);
  await m.one('pinned-summary-form').fire('submit');
  assert.match(m.one('pinned-summary-status').textContent, /1000자/);
  assert.deepEqual(m.sent(), []);

  // 취소 and Escape (but not an IME's Escape) drop the draft without a command
  input.value = '버릴 글';
  await input.fire('keydown', { key: 'Escape', isComposing: true });
  assert.equal(m.one('pinned-summary-form').hidden, false);
  await m.one('pinned-summary-cancel').click();
  assert.equal(m.one('pinned-summary-form').hidden, true);
  assert.equal(m.one('pinned-summary-text').textContent, '예전 요약');
  assert.equal(m.doc.activeElement, m.one('conversation-menu-button'));
  await m.open();
  assert.equal(m.one('pinned-summary-input').value, '예전 요약');
  m.one('pinned-summary-input').value = '버릴 글';
  await m.one('pinned-summary-input').fire('keydown', { key: 'Escape' });
  assert.equal(m.one('pinned-summary-form').hidden, true);
  assert.deepEqual(m.sent(), []);

  // 저장: the lines stay, the ends are trimmed, and the editor closes on the answer
  await m.open();
  m.one('pinned-summary-input').value = '  첫 줄\r\n둘째 줄  ';
  await m.one('pinned-summary-form').fire('submit');
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_pin_conversation_summary', id: 'c1', previous: '예전 요약', summary: '첫 줄\n둘째 줄' }]);
  assert.equal(m.one('pinned-summary-form').hidden, true);

  // 고정 해제
  await m.open();
  await m.one('pinned-summary-unpin').click();
  await flush();
  assert.deepEqual(m.sent().at(-1), { type: 'ai_pin_conversation_summary', id: 'c1', previous: '예전 요약', summary: null });
  assert.equal(m.sent().length, 2);
});

test('고정한 요약은 대화 위에 보이고, 관계없는 상태가 와도 편집 중인 글을 잃지 않으며, 다른 대화로 가면 닫힌다', async () => {
  let release = null;
  const m = mount(v1Ai('c1', { c1: '첫 대화 요약', c2: '둘째 요약' }), (cmd) => (cmd.type === 'ai_pin_conversation_summary' ? new Promise((resolve) => { release = () => resolve({ ok: true, revision: 1 }); }) : { ok: true, revision: 1 }));
  await flush();
  const order = m.one('pinned-summary').parent.children.map((e) => e.attributes['data-role']);
  assert.ok(order.indexOf('pinned-summary') > order.indexOf('chat-head'), 'above the transcript, under the header');
  assert.equal(m.one('pinned-summary-text').textContent, '첫 대화 요약');

  await m.open();
  m.one('pinned-summary-input').value = '쓰는 중인 글';
  await m.push(v1Ai('c1', { c1: '첫 대화 요약', c2: '둘째 요약' }, { last_row_id: 11 }));
  assert.equal(m.one('pinned-summary-form').hidden, false, 'a state that changes nothing about it does not close the editor');
  assert.equal(m.one('pinned-summary-input').value, '쓰는 중인 글');

  // a save in flight for c1, then the user opens c2 and starts its own editor
  const saving = m.one('pinned-summary-form').fire('submit'); // waits for the answer, which the test holds back
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_pin_conversation_summary', id: 'c1', previous: '첫 대화 요약', summary: '쓰는 중인 글' }]);
  await m.push(v1Ai('c2', { c1: '첫 대화 요약', c2: '둘째 요약' }));
  assert.equal(m.one('pinned-summary-form').hidden, true, 'the editor belongs to c1');
  assert.equal(m.one('pinned-summary-text').textContent, '둘째 요약');
  await m.open();
  m.one('pinned-summary-input').value = '둘째의 새 글';
  release();
  await saving;
  await flush();
  assert.equal(m.one('pinned-summary-form').hidden, false, 'the answer for c1 does not close or fill the editor of c2');
  assert.equal(m.one('pinned-summary-input').value, '둘째의 새 글');
  assert.equal(m.sent().length, 1);
});

test('저장이 거절되면 쓰던 글과 편집기를 그대로 두고 이유를 보여 준다', async () => {
  const m = mount(v1Ai(), (cmd) => (cmd.type === 'ai_pin_conversation_summary' ? { ok: false, error: '요약을 저장하지 못했습니다: 가득 찼습니다.', revision: 1 } : { ok: true, revision: 1 }));
  await flush();
  await m.open();
  m.one('pinned-summary-input').value = '남겨 둘 글';
  await m.one('pinned-summary-form').fire('submit');
  await flush();
  assert.equal(m.one('pinned-summary-form').hidden, false);
  assert.equal(m.one('pinned-summary-input').value, '남겨 둘 글');
  assert.match(m.one('pinned-summary-status').textContent, /가득 찼습니다/);
  assert.equal(m.one('pinned-summary-save').disabled, false);
});
