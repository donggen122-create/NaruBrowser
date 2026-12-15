'use strict';
// Read-only preview of mail / message / calendar drafts on the final-confirmation card (docs/ASIDE_PERMISSIONS_CONTEXT.md 1.9, 3.4).
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const C = require(path.join(ext, 'session-cards.js'));

const ROWS = () => [
  { id: 10, role: 'turn-lifecycle', timestamp: 1000, event: 'start', turnId: 't1', runId: 'r' },
  { id: 20, role: 'user', timestamp: 1001, content: [{ type: 'text', text: '시작' }] },
  { id: 30, role: 'assistant', timestamp: 2000, content: [{ type: 'toolCall', id: 'k1', name: 'request_action_confirmation', arguments: { title: 'x', message: 'y' } }], stopReason: 'toolUse' },
];
const CONFIRM = { id: 's2', kind: 'action-confirmation', tool_call_id: 'k1', title: '보내기', message: '보냅니다', artifact: null };
const flush = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

async function open(artifact) {
  const rows = ROWS();
  const doc = D.makeDoc();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, revision: 1, rows, more: false } : { ok: true, revision: 1 }));
  const clock = { t: Date.now() };
  P.PAGES.conversation({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api, now: () => clock.t });
  const ai = D.sampleAi({ messages: [] });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.session = { id: 'c1', status: 'suspended', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: 30, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null, suspension: { ...CONFIRM, artifact } };
  api.push(ai);
  await flush();
  clock.t += C.GUARD_MS + 1;
  return { doc, api, one: (r) => D.one(doc.app, r), role: (r) => D.byRole(doc.app, r) };
}
const pairs = (m) => m.role('confirm-field').map((f) => [f.children[0].textContent, f.children[1].textContent]);

test('gmail draft: 수신자/제목/본문 as text fields, full raw data behind a toggle', async () => {
  const art = { type: 'gmail-draft', data: { to: ['a@b.c', 'd@e.f'], subject: '회의', body: '<script>x</script>\n둘째 줄', labels: ['extra'] } };
  const m = await open(art);
  assert.deepEqual(pairs(m), [['수신자', 'a@b.c, d@e.f'], ['제목', '회의'], ['본문', '<script>x</script>\n둘째 줄']]);
  assert.equal(m.one('confirm-draft-kind').textContent, '메일 초안 · 읽기 전용 미리보기');
  assert.equal(m.one('confirm-artifact').attributes['data-type'], 'gmail-draft');
  assert.equal(m.one('confirm-raw-toggle').textContent, '원자료 전체 보기');
  assert.deepEqual(JSON.parse(m.one('confirm-raw-json').textContent), art, 'unrecognised fields stay checkable');
});

test('slack, imessage and calendar drafts use their own Korean labels', async () => {
  let m = await open({ type: 'slack-message-draft', data: { channel: '#dev', message: '배포합니다' } });
  assert.deepEqual(pairs(m), [['채널', '#dev'], ['메시지', '배포합니다']]);
  m = await open({ type: 'imessage-draft', data: { to: '엄마', text: '곧 가요' } });
  assert.deepEqual(pairs(m), [['수신자', '엄마'], ['메시지', '곧 가요']]);
  m = await open({ type: 'calendar-event-draft', data: { title: '점심', start: '2026-11-21T12:00', end: '2026-11-21T13:00', location: '강남' } });
  assert.deepEqual(pairs(m), [['제목', '점심'], ['시작', '2026-11-21T12:00'], ['종료', '2026-11-21T13:00'], ['장소', '강남']]);
});

test('wrong shapes and unknown types fall back to JSON', async () => {
  for (const art of [
    { type: 'gmail-draft', data: { to: { x: 1 }, subject: 's' } },
    { type: 'gmail-draft', data: 'text' },
    { type: 'gmail-draft', data: { unrelated: 'x' } },
    { type: 'gmail-draft' },
    { type: 'unregistered-draft', data: { text: 'hi' } },
    { type: 'constructor', data: { subject: 'unknown type' } },
  ]) {
    const m = await open(art);
    const pre = m.one('confirm-artifact');
    assert.equal(pre.tagName, 'PRE');
    assert.deepEqual(JSON.parse(pre.textContent), art);
    assert.equal(m.role('confirm-field').length, 0);
  }
});

test('approve and cancel still work with a draft preview', async () => {
  const m = await open({ type: 'gmail-draft', data: { to: 'a@b.c', body: 'hi' } });
  m.api.commands.length = 0;
  await m.one('confirm-ok').click();
  assert.deepEqual(m.api.commands.filter((c) => c.type !== 'ai_session_rows'), [{ type: 'ai_session_resolve', conversation_id: 'c1', suspension_id: 's2', response: { verdict: 'confirm' } }]);
});
