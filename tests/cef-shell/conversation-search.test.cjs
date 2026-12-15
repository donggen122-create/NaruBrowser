'use strict';
// "이 대화에서 찾기…" in the "…" menu of the conversation header (cef-host/extension/conversation-search.js, shell-frame.js):
// a search in the saved record (plain user/assistant text only) of one ordinary conversation, on the input of the user.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const Search = require(path.join(ext, 'conversation-search.js'));
const Snap = require(path.join(ext, 'conversation-snapshot.js'));

const flush = async () => { for (let i = 0; i < 8; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

function fixtureRows() {
  return [
    { id: 1, role: 'turn-lifecycle', event: 'start', turnId: 't1', timestamp: 1000 },
    { id: 2, role: 'user-message-metadata', attachments: [{ type: 'file', id: 'f', name: 'secret.txt', path: 'C:\\Users\\비밀\\secret.txt', mimeType: 'text/plain' }], timestamp: 1000 },
    { id: 3, role: 'user', content: [{ type: 'text', text: '여행 계획을 세워 주세요\n제주도 3박 4일' }], timestamp: 1001 },
    { id: 4, role: 'developer', content: [{ type: 'text', text: 'DEV_HIDDEN 제주' }], timestamp: 1002 },
    { id: 5, role: 'assistant', stopReason: 'toolUse', timestamp: 1003, content: [{ type: 'thinking', thinking: 'SECRET_THINK 제주' }, { type: 'text', text: '파일을 볼게요' }, { type: 'toolCall', id: 'tc1', name: 'read_file', arguments: { path: 'x' } }] },
    { id: 6, role: 'toolResult', toolCallId: 'tc1', content: [{ type: 'text', text: 'TOOL_OUT_SECRET 제주' }], details: {}, timestamp: 1004 },
    { id: 7, role: 'assistant', stopReason: 'stop', timestamp: 1005, content: [{ type: 'text', text: '제주도 일정은 Hello WORLD 와 함께 ' + '가'.repeat(300) + ' 끝' }] },
    { id: 8, role: 'turn-lifecycle', event: 'end', timestamp: 1006 },
    { id: 9, role: 'user', content: [{ type: 'text', text: '두 번째 질문 제주' }], timestamp: 2000 },
    { id: 10, role: 'assistant', stopReason: 'stop', timestamp: 2001, content: [{ type: 'text', text: '두 번째 답' }] },
  ];
}

function v1Ai(active = 'c1', over = {}) {
  const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } });
  for (const c of ai.workspace.conversations) c.runtime = 'v1';
  ai.workspace.active_id = active;
  ai.session = { id: active, status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: 10, transcript_revision: 1, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null, ...over };
  return ai;
}

function mount(ai, rowsReply = () => ({ ok: true, revision: 1, rows: fixtureRows(), more: false }), options = {}) {
  const doc = D.makeDoc();
  const win = options.win || D.fakeWin();
  const chrome = options.chrome || D.fakeChrome();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? rowsReply(cmd) : { ok: true, revision: 1 }));
  P.PAGES.conversation({ doc, win, chrome, api });
  api.push(ai);
  const m = { api, one: (role) => D.one(doc.app, role), all: (role) => D.byRole(doc.app, role), doc };
  m.push = async (next) => { api.push(next); await flush(); };
  m.baseline = 0;
  m.rowReads = () => api.commands.filter((c) => c.type === 'ai_session_rows').length - m.baseline;
  m.open = async () => { m.baseline = api.commands.filter((c) => c.type === 'ai_session_rows').length; await m.one('conversation-menu-button').click(); await m.one('conversation-search-open').click(); await flush(); };
  m.find = async (text) => { m.one('conversation-search-input').value = text; await m.one('conversation-search-go').click(); await flush(); };
  m.excerpts = () => m.all('conversation-search-excerpt').map((e) => e.children.map(node => node.textContent).join(''));
  return m;
}

test('찾기 로직: 한글·대소문자·여러 단어, 발췌와 강조, 서러게이트를 자르지 않는다', () => {
  const messages = [
    { role: 'user', text: '안녕 Hello WORLD' },
    { role: 'assistant', text: '😀'.repeat(60) + ' 제주 ' + '😀'.repeat(100) },
    { role: 'assistant', text: 'hello 만' },
  ];
  const turns = [[0, 1], [2]];
  const q = (s) => Search.parseQuery(s);
  const both = Search.search({ messages }, turns, q('world HELLO'));
  assert.deepEqual(both.results.map((r) => r.index), [0]);
  assert.equal(both.results[0].turn, 1);
  assert.equal(both.results[0].position, 1);
  assert.equal(both.results[0].total, 3);
  assert.deepEqual(both.results[0].excerpt.ranges.map(([a, b]) => both.results[0].excerpt.text.slice(a, b)), ['Hello', 'WORLD']);
  const jeju = Search.search({ messages }, turns, q('제주'));
  const { excerpt } = jeju.results[0];
  assert.equal(excerpt.before, true);
  assert.equal(excerpt.after, true);
  assert.equal(excerpt.text.includes('\ud83d') && /[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/.test(excerpt.text), false);
  assert.equal(excerpt.text.slice(...excerpt.ranges[0]), '제주');
  assert.equal(q('   ').ok, false);
  assert.equal(q('가'.repeat(Search.LIMITS.query + 1)).ok, false);
  assert.equal(q('a b c d e f g h i').ok, false);
  const many = Search.search({ messages: Array.from({ length: Search.LIMITS.results + 5 }, () => ({ role: 'user', text: '같은 말' })) }, [], q('같은'));
  assert.equal(many.results.length, Search.LIMITS.results);
  assert.equal(many.capped, true);
});

test('메뉴: 일반 대화에만 있고, 열어도 찾기 전에는 기록을 읽지 않는다', async () => {
  const m = mount(v1Ai());
  await flush();
  m.api.commands.length = 0;
  await m.one('conversation-menu-button').click();
  assert.match(D.text(m.one('conversation-search-open')), /이 대화에서 찾기…/);
  assert.equal(m.one('conversation-search').hidden, true);
  await m.one('conversation-search-open').click();
  await flush();
  assert.equal(m.one('conversation-search').hidden, false);
  assert.equal(m.doc.activeElement, m.one('conversation-search-input'));
  assert.equal(m.rowReads(), 0);
  assert.match(D.text(m.one('conversation-search-note')), /저장된 대화 기록/);
  const run = v1Ai();
  run.workspace.conversations[0].routine_run = true;
  const other = mount(run);
  await flush();
  await other.one('conversation-menu-button').click();
  assert.equal(other.all('conversation-search-open').length, 0);
});

test('찾기: 사용자·나루의 일반 글만 찾고, 역할·위치·발췌·전체 글을 보여 준다', async () => {
  const m = mount(v1Ai());
  await flush();
  await m.open();
  await m.find('제주');
  assert.equal(m.rowReads(), 1);
  const shown = D.text(m.one('conversation-search'));
  for (const secret of ['DEV_HIDDEN', 'SECRET_THINK', 'TOOL_OUT_SECRET', 'secret.txt', '비밀', 'read_file']) assert.equal(shown.includes(secret), false, secret);
  assert.deepEqual(m.all('conversation-search-result').map((e) => e.attributes['data-search-role']), ['user', 'assistant', 'user']);
  assert.match(D.text(m.one('conversation-search-status')), /3개 글에서 찾았습니다/);
  assert.equal(m.one('conversation-search-position').textContent, '1 / 3');
  assert.equal(m.all('conversation-search-result')[0].attributes['aria-current'], 'true');
  assert.match(m.one('conversation-search-full-meta').textContent, /사용자 · 1번째 글 \/ 전체 5개 · 주고받음 1/);
  assert.equal(m.one('conversation-search-full').textContent, '여행 계획을 세워 주세요\n제주도 3박 4일');
  assert.match(m.excerpts()[0], /제주도 3박 4일/);
  // next / previous wrap around, and the full message follows
  await m.one('conversation-search-next').click();
  assert.equal(m.one('conversation-search-position').textContent, '2 / 3');
  assert.ok(m.one('conversation-search-full').textContent.endsWith(' 끝'));
  assert.equal(m.one('conversation-search-full').textContent.length > 300, true);
  assert.match(m.one('conversation-search-full-meta').textContent, /나루 · 3번째 글/);
  await m.one('conversation-search-next').click();
  await m.one('conversation-search-next').click();
  assert.equal(m.one('conversation-search-position').textContent, '1 / 3');
  await m.one('conversation-search-prev').click();
  assert.equal(m.one('conversation-search-position').textContent, '3 / 3');
  await m.all('conversation-search-result')[1].click();
  assert.equal(m.one('conversation-search-position').textContent, '2 / 3');
  // the same search again reads nothing more; no match says so
  await m.find('hello world');
  assert.equal(m.rowReads(), 1);
  assert.equal(m.all('conversation-search-result').length, 1);
  await m.find('없는말');
  assert.match(D.text(m.one('conversation-search-status')), /찾지 못했습니다/);
  assert.equal(m.one('conversation-search-detail').hidden, true);
  await m.find('');
  assert.match(D.text(m.one('conversation-search-status')), /입력해 주세요/);
});

test('입력: 한글 조합 중 Enter는 찾지 않고, 같은 말의 Enter는 다음 결과로 간다', async () => {
  const m = mount(v1Ai());
  await flush();
  await m.open();
  const input = m.one('conversation-search-input');
  input.value = '제주';
  await input.fire('input');
  await flush();
  assert.equal(m.rowReads(), 0, 'typing alone never searches');
  await input.fire('compositionstart');
  await input.fire('keydown', { key: 'Enter', isComposing: true });
  await input.fire('keydown', { key: 'Enter', keyCode: 229 });
  await input.fire('keydown', { key: 'Enter' });
  await flush();
  assert.equal(m.rowReads(), 0, 'composition in progress');
  await input.fire('compositionend');
  await input.fire('keydown', { key: 'Enter' });
  await flush();
  assert.equal(m.rowReads(), 1);
  assert.equal(m.one('conversation-search-position').textContent, '1 / 3');
  await input.fire('keydown', { key: 'Enter' });
  assert.equal(m.one('conversation-search-position').textContent, '2 / 3');
  await input.fire('keydown', { key: 'Enter', shiftKey: true });
  assert.equal(m.one('conversation-search-position').textContent, '1 / 3');
  // Escape of an IME is the IME's; a real Escape closes and gives the focus back to the menu button
  const box = m.one('conversation-search');
  await box.fire('keydown', { key: 'Escape', isComposing: true });
  assert.equal(box.hidden, false);
  const esc = await box.fire('keydown', { key: 'Escape' });
  assert.equal(esc.prevented, true);
  assert.equal(box.hidden, true);
  assert.equal(m.doc.activeElement, m.one('conversation-menu-button'));
  assert.equal(m.all('conversation-search-result').length, 0);
});

test('본문에서 보기로 선택한 최종 답변을 강조하고, 펼쳐진 검색을 닫아도 작성한 글을 지키다', async () => {
  const m = mount(v1Ai());
  await flush();
  m.one('prompt').value = '보내지 않은 초안';
  await m.one('prompt').fire('input');
  await m.open();
  await m.find('제주');
  await m.one('conversation-search-next').click();
  assert.equal(m.one('conversation-search-jump').hidden, false);
  await m.one('conversation-search-jump').click();
  const [first, second] = m.all('session-answer');
  assert.equal(first.attributes['data-search-match'], 'true');
  assert.equal(first.attributes['aria-current'], 'true');
  assert.equal(first.scrolledIntoView, 1);
  assert.equal(second.scrolledIntoView, undefined);
  assert.equal(m.doc.activeElement, first);
  assert.equal(m.one('conversation-search').hidden, true);
  assert.equal(m.one('prompt').value, '보내지 않은 초안');
  assert.equal(m.rowReads(), 1, 'the existing transcript is reused for the jump');
});

test('중간 안내 글과 여러 행을 합친 답변은 검색에서만 보여 주고 다른 답변으로 이동하지 않는다', async () => {
  const m = mount(v1Ai());
  await flush();
  await m.open();
  await m.find('파일을 볼게요');
  assert.equal(m.one('conversation-search-jump').hidden, true);
  assert.equal(m.one('conversation-search-no-jump').hidden, false);
  assert.equal(m.one('conversation-search-full').textContent, '파일을 볼게요');
  const rows = fixtureRows();
  rows[8].content[0].text = '질문';
  rows.splice(9, 0, { id: 9.5, role: 'assistant', stopReason: 'length', timestamp: 2000, content: [{ type: 'text', text: '여러 줄을 합친 답변의 시작' }] });
  const built = Snap.buildSnapshot({ rows });
  const found = Search.search(built.snapshot, built.turns, Search.parseQuery('합친 답변'), built.sources);
  assert.equal(found.results.length, 1);
  assert.match(found.results[0].text, /시작\n\n두 번째 답/);
  assert.equal(found.results[0].source, null);
});

test('작업 검색 주소는 한 번만 읽고 바뀐 행을 같은 번호의 다른 글로 대신하지 않는다', async () => {
  const win = D.fakeWin();
  const removed = [];
  win.history = { replaceState: (...args) => removed.push(args[2]) };
  win.location.hash = '#naru-search-match=7.999.assistant.c1';
  win.location.href = 'chrome-extension://naru/conversation.html' + win.location.hash;
  const m = mount(v1Ai(), undefined, { win });
  await flush();
  assert.deepEqual(removed, ['chrome-extension://naru/conversation.html']);
  assert.ok(m.all('session-answer').every((node) => node.scrolledIntoView === undefined));
  assert.match(D.text(m.doc.app), /찾은 글의 위치를 확인할 수 없습니다/);
});

test('열려 있는 대화 탭은 작업 페이지가 보낸 동일 탭의 주소만 받고 첫 번째 사용자 글에 초점을 맞춘다', async () => {
  const chrome = D.fakeChrome({ tabId: 42 });
  const listeners = [];
  chrome.runtime.id = 'naru';
  chrome.runtime.onMessage = { addListener: (fn) => listeners.push(fn) };
  const m = mount(v1Ai(), undefined, { chrome });
  await flush();
  m.one('prompt').value = '작업에서 돌아와도 남은 초안';
  const message = { type: 'naru:search-match-open', tab_id: 42, conversation_id: 'c1', row_id: 3, row_at: 1001, row_role: 'user' };
  const [first, second] = m.all('session-user');
  const deliver = (body, sender) => listeners.forEach((fn) => fn(body, sender));
  const tasks = { id: 'naru', url: 'chrome-extension://naru/tasks.html' };
  deliver(message, { id: 'other', url: tasks.url });
  deliver(message, { ...tasks, url: 'chrome-extension://naru/settings.html' });
  deliver({ ...message, tab_id: 43 }, tasks);
  await flush();
  assert.equal(first.scrolledIntoView, undefined);
  deliver(message, tasks);
  await flush();
  assert.equal(first.attributes['data-search-match'], 'true');
  assert.equal(first.scrolledIntoView, 1);
  assert.equal(second.scrolledIntoView, undefined);
  assert.equal(m.doc.activeElement, first);
  assert.equal(m.one('prompt').value, '작업에서 돌아와도 남은 초안');
});

test('한계: 일부만 읽었다면 실제 읽기 한계와 함께 알린다', async () => {
  // the state is ahead of what the core returned (last_row_id 99 > 10): only a window of the record is here
  const m = mount(v1Ai('c1', { last_row_id: 99 }));
  await flush();
  await m.open();
  await m.find('제주');
  const note = m.one('conversation-search-partial');
  assert.equal(note.hidden, false);
  assert.ok(D.text(note).includes(`${Snap.LIMITS.pageRows}행씩 최대 ${Snap.LIMITS.pages}쪽`));
  const whole = mount(v1Ai());
  await flush();
  await whole.open();
  await whole.find('제주');
  assert.equal(whole.one('conversation-search-partial').hidden, true);
});

test('오래된 결과: 대화를 바꾸면 닫히고, 읽는 중 바뀌면 늦은 응답을 버린다', async () => {
  let release = null;
  const gate = new Promise((resolve) => { release = resolve; });
  let first = true;
  const m = mount(v1Ai(), async () => { if (first) { first = false; await gate; } return { ok: true, revision: 1, rows: fixtureRows(), more: false }; });
  await flush();
  await m.open();
  const pending = m.find('제주');
  await flush();
  const switched = v1Ai('c2');
  await m.push(switched);
  assert.equal(m.one('conversation-search').hidden, true);
  release();
  await pending;
  await flush();
  assert.equal(m.all('conversation-search-result').length, 0);
  assert.equal(m.one('conversation-search').hidden, true);
  // results of an older record are dropped when the revision moves
  const k = mount(v1Ai());
  await flush();
  await k.open();
  await k.find('제주');
  assert.equal(k.all('conversation-search-result').length, 3);
  await k.push(v1Ai('c1', { transcript_revision: 2 }));
  assert.equal(k.all('conversation-search-result').length, 0);
  assert.equal(k.one('conversation-search').hidden, false);
  assert.match(D.text(k.one('conversation-search-status')), /다시 찾아 주세요/);
  const before = k.rowReads();
  await k.find('제주');
  assert.ok(k.rowReads() > before, 'the changed record is read again');
  assert.equal(k.all('conversation-search-result').length, 3);
});

test('진행 중인 대화에서는 항목이 쉬고, 기존 사본 저장 항목은 그대로다', async () => {
  const m = mount(v1Ai('c1', { status: 'running' }));
  await flush();
  await m.one('conversation-menu-button').click();
  assert.equal(m.one('conversation-search-open').attributes['aria-disabled'], 'true');
  assert.equal(m.one('conversation-snapshot-open').attributes['aria-disabled'], 'true');
  await m.one('conversation-search-open').click();
  await flush();
  assert.equal(m.one('conversation-search').hidden, true, 'a resting entry opens nothing');
  const idle = mount(v1Ai());
  await flush();
  await idle.one('conversation-menu-button').click();
  assert.notEqual(idle.one('conversation-snapshot-open').attributes['aria-disabled'], 'true');
  assert.notEqual(idle.one('conversation-search-open').attributes['aria-disabled'], 'true');
});
