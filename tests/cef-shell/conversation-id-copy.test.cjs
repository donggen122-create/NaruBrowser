'use strict';
// "대화 ID 복사" in the "…" menu of the conversation header (cef-host/extension/shell-frame.js).
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));

const flush = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

function mount(ai, clipboard) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  if (clipboard !== undefined) win.navigator = { clipboard };
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, revision: 1, rows: [], more: false } : { ok: true, revision: 1 }));
  P.PAGES.conversation({ doc, win, chrome: D.fakeChrome(), api });
  api.push(ai);
  const m = { api, win, one: (role) => D.one(doc.app, role), all: (role) => D.byRole(doc.app, role) };
  m.push = async (next) => { api.push(next); await flush(); };
  m.open = async () => { await m.one('conversation-menu-button').click(); await flush(); };
  return m;
}

test('대화 ID 복사: 저장된 대화의 ID를 클릭 시 복사하고 성공을 보여 준다', async () => {
  const written = [];
  const ai = D.sampleAi();
  const m = mount(ai, { writeText: async (text) => { written.push(text); } });
  await flush();
  await m.open();
  const item = m.one('copy-id');
  assert.match(D.text(item), /대화 ID 복사/);
  assert.deepEqual(written, [], 'nothing is copied before the click');
  await item.click();
  await flush();
  assert.deepEqual(written, [ai.workspace.active_id]);
  assert.equal(m.one('copy-id-message').hidden, false);
  assert.equal(m.one('copy-id-message').textContent, '대화 ID를 복사했습니다.');
});

test('대화 ID 복사: 클립보드가 없거나 거절하면 실패를 보여 준다', async () => {
  for (const clipboard of [undefined, { writeText: async () => { throw new Error('denied'); } }]) {
    const m = mount(D.sampleAi(), clipboard);
    await flush();
    await m.open();
    await m.one('copy-id').click();
    await flush();
    assert.equal(m.one('copy-id-message').hidden, false);
    assert.equal(m.one('copy-id-message').textContent, '대화 ID를 복사하지 못했습니다.');
    assert.match(m.one('copy-id-message').className, /is-error/);
  }
});

test('대화 ID 복사: 빈 초안에는 메뉴도 동작도 없다', async () => {
  const written = [];
  const ai = D.sampleAi({ messages: [] });
  ai.workspace.active_id = null;
  const m = mount(ai, { writeText: async (text) => { written.push(text); } });
  await flush();
  assert.equal(m.all('copy-id').length, 0);
  assert.deepEqual(written, []);
});

test('대화 ID 복사: 오래된 메뉴는 다른 대화의 ID를 복사하지 않는다', async () => {
  const written = [];
  const ai = D.sampleAi();
  const m = mount(ai, { writeText: async (text) => { written.push(text); } });
  await flush();
  await m.open();
  const item = m.one('copy-id');
  // Another conversation becomes the active one while the old entry is still in the hand.
  const next = D.sampleAi();
  const other = next.workspace.conversations.find((c) => c.id !== next.workspace.active_id);
  if (other) next.workspace.active_id = other.id; else next.workspace.active_id = 'other-conversation';
  await m.push(next);
  await item.click();
  await flush();
  assert.deepEqual(written, []);
});
