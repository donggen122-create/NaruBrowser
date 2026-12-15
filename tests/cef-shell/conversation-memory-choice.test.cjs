'use strict';
// "기억 자동 반영 끄기/켜기" in the "…" menu of the conversation header (cef-host/extension/shell-frame.js): the choice of
// one ordinary conversation for later requests, with a badge in the header while it is off.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));

const flush = async () => { for (let i = 0; i < 8; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

function ai(active = 'c1', off = {}) {
  const next = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } });
  for (const c of next.workspace.conversations) { c.runtime = 'v1'; if (off[c.id]) c.memory_off = true; }
  next.workspace.active_id = active;
  next.session = { id: active, status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: 10, transcript_revision: 1, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null };
  return next;
}

function mount(state) {
  const doc = D.makeDoc();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, revision: 1, rows: [], more: false } : { ok: true, revision: 1 }));
  P.PAGES.conversation({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api });
  api.push(state);
  const m = { api, one: (role) => D.one(doc.app, role), all: (role) => D.byRole(doc.app, role) };
  m.sent = () => api.commands.filter((c) => c.type === 'ai_conversation_memory_off');
  m.push = async (next) => { api.push(next); await flush(); };
  m.menu = async () => { await m.one('conversation-menu-button').click(); };
  return m;
}

test('메뉴 항목은 일반 대화에만 있고, 꺼짐은 머리에 보이며, 누르면 그 대화 ID와 지금 값으로만 보낸다', async () => {
  const m = mount(ai('c1'));
  await flush();
  assert.equal(m.one('memory-off-badge').hidden, true);
  await m.menu();
  assert.match(D.text(m.one('conversation-memory-toggle')), /기억 자동 반영 끄기/);
  await m.one('conversation-memory-toggle').click();
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_conversation_memory_off', id: 'c1', previous: false, off: true }]);

  // the new state shows the choice; the choice is not stored by the screen
  await m.push(ai('c1', { c1: true }));
  assert.equal(m.one('memory-off-badge').hidden, false);
  assert.match(D.text(m.one('memory-off-badge')), /기억 자동 반영 꺼짐/);
  await m.menu();
  assert.match(D.text(m.one('conversation-memory-toggle')), /기억 자동 반영 켜기/);
  await m.one('conversation-memory-toggle').click();
  await flush();
  assert.deepEqual(m.sent().at(-1), { type: 'ai_conversation_memory_off', id: 'c1', previous: true, off: false });

  // another conversation is its own: it does not inherit the badge or the value
  await m.push(ai('c2', { c1: true }));
  assert.equal(m.one('memory-off-badge').hidden, true);
  await m.menu();
  await m.one('conversation-memory-toggle').click();
  await flush();
  assert.deepEqual(m.sent().at(-1), { type: 'ai_conversation_memory_off', id: 'c2', previous: false, off: true });
});

test('프로필에서 기억을 끈 상태를 알리고 응답 대기 중에는 대화의 선택을 잠근다', async () => {
  const state = ai('c1');
  state.memory = { enabled: false };
  state.session.status = 'suspended';
  const m = mount(state);
  await flush();
  await m.menu();
  const toggle = m.one('conversation-memory-toggle');
  assert.match(D.text(toggle), /프로필 기억이 꺼져 있음/);
  assert.equal(toggle.getAttribute('aria-disabled'), 'true');
  await toggle.click();
  assert.deepEqual(m.sent(), []);
});

test('루틴 집·실행·하위 에이전트·보관된 대화에는 항목도 배지도 없다', async () => {
  for (const mark of ['routine_run', 'routine_home', 'archived', 'subagent']) {
    const state = ai('c1');
    state.workspace.conversations[0][mark] = mark === 'subagent' ? { parent_id: 'c2', description: 'x', profile: 'general', read_only: false } : true;
    state.workspace.conversations[0].memory_off = true;
    const m = mount(state);
    await flush();
    assert.equal(m.all('memory-off-badge').every((b) => b.hidden), true, mark);
    await m.menu();
    assert.equal(m.all('conversation-memory-toggle').length, 0, mark);
  }
});
