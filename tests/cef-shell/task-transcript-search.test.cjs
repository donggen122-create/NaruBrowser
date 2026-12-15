'use strict';
// "대화 본문 찾기" of the tasks page (cef-host/extension/task-transcript-search.js, pages.js tasks): an optional search in the
// saved text of the user's ordinary conversations, a small page at a time, on explicit input only.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const T = require(path.join(ext, 'task-transcript-search.js'));

const flush = async () => { for (let i = 0; i < 12; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

const rowsFor = (assistantText, extra = []) => [
  { id: 1, role: 'turn-lifecycle', event: 'start', turnId: 't1', timestamp: 1000 },
  { id: 2, role: 'user', content: [{ type: 'text', text: '질문입니다' }], timestamp: 1001 },
  { id: 3, role: 'assistant', stopReason: 'toolUse', timestamp: 1002, content: [{ type: 'thinking', thinking: 'THINK_SECRET 제주' }, { type: 'toolCall', id: 'tc', name: 'read_file', arguments: {} }] },
  { id: 4, role: 'toolResult', toolCallId: 'tc', content: [{ type: 'text', text: 'TOOL_ONLY 제주' }], details: {}, timestamp: 1003 },
  { id: 5, role: 'assistant', stopReason: 'stop', timestamp: 1004, content: [{ type: 'text', text: assistantText }] },
  ...extra,
];

const raw = (id, over = {}) => ({ conversation_id: id, title: `제목 ${id}`, status: 'idle', updated_at_ms: 1794470000000 + Number(id.slice(1)) * 1000, provider: 'openai-codex', model: 'm', project_id: '', routine: false, ...over });
const conv = (id, over = {}) => ({ id, title: `제목 ${id}`, project_id: null, provider: 'openai-codex', model: 'm', archived: false, updated_at: 1, ...over });

function ai(items, convs, over = {}) {
  return D.sampleAi({
    tasks: { items, attention: { approval: false }, last_finished: null },
    agent_settings: { default_permission_mode: 'guard' },
    workspace: { ready: true, error: '', active_id: 'x', project_id: null, query: '', projects: [{ id: 'p1', name: '연구' }, { id: 'p2', name: '다른' }], conversations: convs },
    ...over,
  });
}

// rows(cmd) -> reply | Promise<reply>; reads are counted and their overlap is measured.
function mount(state, rows = () => ({ ok: true, revision: 1, rows: rowsFor('아무 말'), more: false })) {
  const doc = D.makeDoc(); const win = D.fakeWin(); const chrome = D.fakeChrome();
  const stats = { reads: [], inflight: 0, max: 0, storage: 0 };
  win.localStorage = { getItem: () => null, setItem: () => { stats.storage += 1; } };
  const api = D.fakeApi(async (cmd) => {
    if (cmd.type !== 'ai_session_rows') return { ok: true, revision: 1 };
    stats.reads.push(cmd.conversation_id);
    stats.inflight += 1; stats.max = Math.max(stats.max, stats.inflight);
    try { return await rows(cmd); } finally { stats.inflight -= 1; }
  });
  P.PAGES.tasks({ doc, win, chrome, api });
  api.push(state);
  const m = { doc, win, chrome, api, stats, root: doc.app };
  m.one = (role) => D.one(doc.app, role);
  m.all = (role) => D.byRole(doc.app, role);
  m.openSection = async () => { await m.one('task-transcript-toggle').click(); };
  m.find = async (text) => { m.one('task-transcript-input').value = text; await m.one('task-transcript-go').click(); await flush(); };
  m.hits = () => m.all('task-transcript-result').map((li) => li.attributes['data-conversation-id']);
  m.sent = () => api.commands.map((c) => c.type);
  return m;
}

const six = () => ai(
  [raw('c1'), raw('c2', { routine: true }), raw('c3'), raw('c4', { status: 'running' }), raw('c5'), raw('c6'), raw('c7'), raw('c8', { project_id: 'p2' })],
  [conv('c1'), conv('c2'), conv('c3', { archived: true }), conv('c4'), conv('c5', { subagent: true }), conv('c7'), conv('c8', { project_id: 'p2' })],
);
const textsOf = {
  c1: '제주도 여행 계획입니다', c7: '아무 관계 없는 말', c8: '또 다른 제주 이야기',
};
const byId = (cmd) => ({ ok: true, revision: 1, rows: rowsFor(textsOf[cmd.conversation_id] || '없음'), more: false });

test('닫혀 있으면 목록은 그대로이고, 열고 입력해도 기록을 읽지 않는다', async () => {
  const m = mount(six(), byId);
  const before = D.text(m.one('tasks-list'));
  assert.equal(m.one('task-transcript-search').hidden, true);
  assert.equal(m.one('task-transcript-toggle').attributes['aria-expanded'], 'false');
  await m.openSection();
  assert.equal(m.one('task-transcript-search').hidden, false);
  assert.equal(m.one('task-transcript-toggle').attributes['aria-expanded'], 'true');
  m.one('task-transcript-input').value = '제주';
  await m.one('task-transcript-input').fire('input', {});
  await m.one('task-transcript-input').fire('keydown', { key: 'a' });
  await flush();
  assert.deepEqual(m.stats.reads, []);
  assert.equal(D.text(m.one('tasks-list')), before);
  await m.one('task-transcript-search').fire('keydown', { key: 'Escape' });
  assert.equal(m.one('task-transcript-search').hidden, true);
  assert.equal(m.doc.activeElement, m.one('task-transcript-toggle'));
  assert.equal(D.text(m.one('tasks-list')), before);
});

test('일반 대화만 순서대로 읽고, 도구·내부 생각은 찾지 않고, 결과에서 맞는 대화를 연다', async () => {
  const m = mount(six(), byId);
  await m.openSection();
  await m.find('제주');
  // newest first; routine, archived, running, subagent and unknown conversations are never read
  assert.deepEqual(m.stats.reads, ['c8', 'c7', 'c1']);
  assert.equal(m.stats.max, 1);
  assert.deepEqual(m.hits(), ['c8', 'c1']); // c7 only has the word in a tool result
  const first = m.all('task-transcript-result')[1];
  assert.equal(D.one(first, 'task-transcript-open').textContent, '제목 c1');
  assert.match(D.one(first, 'task-transcript-excerpt').children.map((n) => n.textContent).join(''), /제주도 여행/);
  assert.ok(D.one(first, 'task-transcript-excerpt').children.some((n) => n.tagName === 'MARK' && n.textContent === '제주'));
  assert.match(m.one('task-transcript-warning').textContent, /진행 중[^.]*1개/);
  m.api.commands.length = 0;
  await D.one(first, 'task-transcript-open').click();
  assert.deepEqual(m.api.commands, [{ type: 'ai_select_conversation', id: 'c1' }]);
  assert.deepEqual(m.chrome.log.updated, [[7, { url: 'chrome-extension://naru/conversation.html#naru-search-match=5.1004.assistant.c1' }]]);
  assert.equal(m.stats.storage, 0);
  assert.ok(m.api.commands.every((c) => c.type === 'ai_select_conversation'));
});

test('이미 열린 대화 탭을 다시 불러오지 않고 첫 번째 발췌의 사용자 행을 전달한다', async () => {
  const rows = rowsFor('두 번째 검색 비밀표시');
  rows[1].content[0].text = '첫 번째 검색 비밀표시';
  const m = mount(ai([raw('c1')], [conv('c1')]), () => ({ ok: true, rows, more: false }));
  m.chrome.openTabs.push({ id: 9, windowId: 2, url: 'chrome-extension://naru/conversation.html' });
  await m.openSection();
  await m.find('검색 비밀표시');
  assert.match(D.text(m.one('task-transcript-excerpt')), /첫 번째/);
  await m.one('task-transcript-open').click();
  assert.deepEqual(m.chrome.log.updated, [[9, { active: true }]]);
  assert.deepEqual(m.chrome.log.windows, [[2, { focused: true }]]);
  assert.deepEqual(m.chrome.log.messages, [{ type: 'naru:search-match-open', tab_id: 9, conversation_id: 'c1', row_id: 2, row_at: 1001, row_role: 'user' }]);
});

test('정확한 위치가 없는 기록은 대화만 열고, 비공개로 바뀐 대화는 열지 않는다', async () => {
  const rows = rowsFor('예전 기록 제주');
  delete rows[4].timestamp;
  const m = mount(ai([raw('c1')], [conv('c1')]), () => ({ ok: true, rows, more: false }));
  await m.openSection();
  await m.find('제주');
  assert.match(D.text(m.one('task-transcript-no-jump')), /대화만 엽니다/);
  await m.one('task-transcript-open').click();
  assert.deepEqual(m.chrome.log.updated, [[7, { url: 'chrome-extension://naru/conversation.html' }]]);
  m.api.push(ai([raw('c1')], [conv('c1', { private: true })]));
  m.api.commands.length = 0;
  await m.one('task-transcript-open').click();
  assert.deepEqual(m.api.commands, []);
  assert.match(D.text(m.one('task-transcript-status')), /대화 상태가 바뀌었습니다/);
});

test('고른 프로젝트 범위를 따르고, 범위가 바뀌면 이전 결과를 지운다', async () => {
  const m = mount(six(), byId);
  await m.openSection();
  const chip = m.all('tasks-project').find((b) => b.attributes['data-project'] === 'p2');
  await chip.click();
  assert.match(D.text(m.one('task-transcript-scope')), /연구|다른/);
  await m.find('제주');
  assert.deepEqual(m.stats.reads, ['c8']);
  assert.deepEqual(m.hits(), ['c8']);
  await m.all('tasks-project').find((b) => b.attributes['data-project'] === 'p2').click();
  assert.deepEqual(m.hits(), []);
  assert.match(m.one('task-transcript-status').textContent, /범위가 바뀌어/);
});

test('한 번에 8개 대화만 읽고, 더 찾기로 이어 가며, 읽기는 겹치지 않는다', async () => {
  const ids = Array.from({ length: 20 }, (_, i) => `c${i + 1}`);
  const m = mount(ai(ids.map((id) => raw(id)), ids.map((id) => conv(id))), (cmd) => ({ ok: true, revision: 1, rows: rowsFor(`제주 ${cmd.conversation_id}`), more: false }));
  await m.openSection();
  await m.find('제주');
  assert.equal(m.stats.reads.length, 8);
  assert.equal(m.hits().length, 8);
  assert.equal(m.one('task-transcript-more').hidden, false);
  assert.match(m.one('task-transcript-more').textContent, /남은 후보 12개/);
  assert.match(m.one('task-transcript-status').textContent, /12개는 아직 읽지 않았습니다/);
  await m.one('task-transcript-more').click(); await flush();
  assert.equal(m.stats.reads.length, 16);
  await m.one('task-transcript-more').click(); await flush();
  assert.equal(m.stats.reads.length, 20);
  assert.equal(new Set(m.stats.reads).size, 20);
  assert.equal(m.one('task-transcript-more').hidden, true);
  assert.equal(m.hits().length, 20);
  assert.equal(m.stats.max, 1);
});

test('IME 조합 중 Enter는 검색하지 않고, 조합이 끝난 Enter와 빈 검색어를 구분한다', async () => {
  const m = mount(six(), byId);
  await m.openSection();
  const input = m.one('task-transcript-input');
  input.value = '제주';
  await input.fire('keydown', { key: 'Enter', isComposing: true });
  await input.fire('keydown', { key: 'Enter', keyCode: 229 });
  await input.fire('compositionstart', {});
  await input.fire('keydown', { key: 'Enter' });
  await flush();
  assert.deepEqual(m.stats.reads, []);
  await input.fire('compositionend', {});
  await input.fire('keydown', { key: 'Enter' });
  await flush();
  assert.deepEqual(m.stats.reads, ['c8', 'c7', 'c1']);
  m.stats.reads.length = 0;
  input.value = '   ';
  await m.one('task-transcript-go').click(); await flush();
  assert.deepEqual(m.stats.reads, []);
  assert.match(m.one('task-transcript-status').textContent, /찾을 말을 입력/);
});

test('읽지 못했거나 일부만 읽은 대화를 숨기지 않고 알린다', async () => {
  const m = mount(six(), (cmd) => {
    if (cmd.conversation_id === 'c8') return { ok: false, error: 'x' };
    if (cmd.conversation_id === 'c7') return cmd.after === null ? { ok: true, revision: 1, rows: rowsFor('제주 일부'), more: true } : { ok: false, error: 'x' };
    return byId(cmd);
  });
  await m.openSection();
  await m.find('제주');
  const warning = m.one('task-transcript-warning');
  assert.equal(warning.hidden, false);
  assert.match(warning.textContent, /1개 대화는 기록 일부만/);
  assert.match(warning.textContent, /1개 대화는 읽지 못했습니다: 제목 c8/);
  assert.deepEqual(m.hits(), ['c7', 'c1']);
  assert.match(m.one('task-transcript-status').textContent, /3개 대화를 읽었고 2개에서 찾았습니다/);
});

test('닫기와 새 검색은 읽던 것을 멈추고, 가려진 페이지는 이어서 찾을 수 있다', async () => {
  const gates = [];
  const m = mount(six(), (cmd) => new Promise((resolve) => gates.push(() => resolve(byId(cmd)))));
  await m.openSection();
  m.one('task-transcript-input').value = '제주';
  const pending = m.one('task-transcript-go').click();
  await flush();
  assert.equal(m.stats.reads.length, 1);
  // closing cancels: the answer that comes late adds nothing and nothing more is read
  await m.one('task-transcript-close').click();
  gates.shift()(); await pending; await flush();
  assert.equal(m.stats.reads.length, 1);
  assert.deepEqual(m.hits(), []);
  // a new search replaces the one that is going on
  await m.openSection();
  m.one('task-transcript-input').value = '제주';
  m.one('task-transcript-go').click(); await flush();
  m.one('task-transcript-go').click(); await flush();
  assert.equal(m.stats.reads.length, 3);
  gates.shift()(); await flush(); // the stale first read of the pair
  assert.equal(m.stats.reads.length, 3);
  // a hidden page pauses it, and it goes on from the same conversation when asked
  m.doc.hidden = true;
  await m.doc.fire('visibilitychange');
  assert.match(m.one('task-transcript-status').textContent, /멈췄습니다/);
  gates.shift()(); await flush();
  assert.deepEqual(m.hits(), []);
  m.doc.hidden = false;
  const readsBefore = m.stats.reads.length;
  m.one('task-transcript-more').click(); await flush();
  assert.equal(m.stats.reads[readsBefore], 'c8');
});

test('작업 목록이 없어지면 열려 있던 검색은 닫히고, 읽을 대화가 없으면 그렇게 말한다', async () => {
  const none = mount(ai([raw('c1', { routine: true })], [conv('c1')]), byId);
  await none.openSection();
  await none.find('제주');
  assert.deepEqual(none.stats.reads, []);
  assert.match(none.one('task-transcript-status').textContent, /찾을 수 있는 일반 대화가 없습니다/);
  const m = mount(six(), byId);
  await m.openSection();
  m.api.push(D.sampleAi({ tasks: { items: [], attention: { approval: false } } }));
  assert.equal(m.one('task-transcript-search').hidden, true);
});

test('reasonOf: 루틴·보관·비공개·내부·진행 중·범위 밖·모르는 대화를 가린다', () => {
  const snap = { ai: { workspace: { conversations: [conv('a'), conv('b', { archived: true }), conv('c', { private: true }), conv('d', { side_chat_parent_id: 'a' }), conv('e', { routine_run: true }), conv('f', { trigger: { type: 'sidechat' } })] }, session: { id: 'a', status: 'running' } } };
  const item = (id, over = {}) => ({ session: true, conversation_id: id, status: 'idle', project_id: '', routine: false, ...over });
  assert.equal(T.reasonOf(snap, item('a'), []), 'running');
  assert.equal(T.reasonOf(snap, item('b'), []), 'archived');
  assert.equal(T.reasonOf(snap, item('c'), []), 'private');
  assert.equal(T.reasonOf(snap, item('d'), []), 'internal');
  assert.equal(T.reasonOf(snap, item('e'), []), 'internal');
  assert.equal(T.reasonOf(snap, item('f'), []), 'internal');
  assert.equal(T.reasonOf(snap, item('zz'), []), 'unknown');
  assert.equal(T.reasonOf(snap, item('b', { routine: true }), []), 'routine');
  assert.equal(T.reasonOf({ ai: { ...snap.ai, session: null } }, item('a', { project_id: 'p' }), ['q']), 'scope');
  assert.equal(T.reasonOf({ ai: { ...snap.ai, session: null } }, item('a', { project_id: 'p' }), ['p']), null);
});

test('tasks.html이 필요한 스크립트를 순서대로 싣고, 모듈은 네트워크·저장 API를 쓰지 않는다', () => {
  const html = fs.readFileSync(path.join(ext, 'tasks.html'), 'utf8');
  const scripts = [...html.matchAll(/<script src="([^"]+)"/g)].map((x) => x[1]);
  for (const needed of ['session-model.js', 'conversation-snapshot.js', 'conversation-search.js', 'task-transcript-search.js']) assert.ok(scripts.indexOf(needed) !== -1 && scripts.indexOf(needed) < scripts.indexOf('pages.js'), needed);
  assert.ok(scripts.indexOf('conversation-snapshot.js') < scripts.indexOf('conversation-search.js'));
  const source = fs.readFileSync(path.join(ext, 'task-transcript-search.js'), 'utf8');
  assert.ok(!/fetch\(|XMLHttpRequest|WebSocket|sendBeacon|localStorage|sessionStorage|indexedDB|innerHTML/.test(source));
});
