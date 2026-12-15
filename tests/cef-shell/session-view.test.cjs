'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const V = require(path.join(ext, 'ai-view.js'));
const SV = require(path.join(ext, 'session-view.js'));

// ---- fixtures -----------------------------------------------------------------------------------

function log() {
  let id = 0;
  let ts = 1000;
  return {
    rows: [],
    add(role, extra = {}, stamp) { const at = stamp !== undefined ? stamp : (ts += 100); ts = Math.max(ts, at); const r = { id: (id += 10), role, timestamp: at, ...extra }; this.rows.push(r); return r; },
    start(turnId = 't1') { return this.add('turn-lifecycle', { event: 'start', turnId, runId: 'r1' }); },
    ev(event, turnId = 't1') { return this.add('turn-lifecycle', { event, turnId, runId: 'r1' }); },
    user(text) { return this.add('user', { content: [{ type: 'text', text }] }); },
    asst(content, stopReason = 'stop', extra = {}) { return this.add('assistant', { content, stopReason, ...extra }); },
    result(toolCallId, toolName, text, extra = {}) { return this.add('toolResult', { toolCallId, toolName, content: [{ type: 'text', text }], details: {}, isError: false, ...extra }); },
    steer(id, text, after) { return this.add('steering', { id, content: text, after }); },
  };
}
const call = (id, name, args) => ({ type: 'toolCall', id, name, arguments: args });
const text = (t, phase) => ({ type: 'text', text: t, ...(phase ? { phase } : {}) });
const lastId = (rows) => (rows.length ? rows[rows.length - 1].id : 0);

function session(rows, over = {}) {
  return { id: 'c1', status: 'idle', permission_mode: 'guard', run_id: null, last_row_id: lastId(rows), live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null, ...over };
}
function v1Ai(rows, over = {}) {
  const ai = D.sampleAi({ messages: [] });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.session = session(rows, over);
  return ai;
}
const flush = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

// A page mounted with a core that answers ai_session_rows from `state.rows`.
function mount(name, rows, over = {}, extraReply = () => undefined) {
  const state = { rows };
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const api = D.fakeApi((cmd) => {
    const custom = extraReply(cmd, state);
    if (custom !== undefined) return custom;
    if (cmd.type === 'ai_session_rows') {
      const after = cmd.after === null ? -1 : cmd.after;
      return { ok: true, revision: 1, rows: state.rows.filter((r) => r.id > after), more: false };
    }
    return { ok: true, revision: 1 };
  });
  const chrome = D.fakeChrome();
  P.PAGES[name]({ doc, win, chrome, api });
  api.commands.length = 0;
  const push = async (r = state.rows, o = over) => { state.rows = r; api.push(v1Ai(r, o)); await flush(); };
  return { api, doc, win, chrome, root: doc.app, state, push };
}

const finishedLog = () => {
  const l = log();
  l.add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r' }, 1000);
  l.add('user', { content: [{ type: 'text', text: '파일을 만들어 줘' }] }, 1001);
  l.add('assistant', { content: [{ type: 'thinking', thinking: '**계획**' }, text('먼저 읽을게요'), call('a', 'read_file', { path: 'D:\\w\\a.txt' })], stopReason: 'toolUse' }, 2000);
  l.add('toolResult', { toolCallId: 'a', toolName: 'read_file', content: [{ type: 'text', text: '내용' }], details: {}, isError: false }, 2100);
  l.add('assistant', { content: [call('w', 'write_file', { file_path: 'note.txt', content: 'hi' })], stopReason: 'toolUse' }, 3000);
  l.add('toolResult', { toolCallId: 'w', toolName: 'write_file', content: [{ type: 'text', text: 'ok' }], details: { diff: { path: 'D:\\w\\note.txt', added: 2, removed: 1, patch: '@@ -1 +1,2 @@\n-old\n+new\n+more\n ctx' } }, isError: false }, 3100);
  l.add('turn-lifecycle', { event: 'final-started', turnId: 't1', runId: 'r' }, 3200);
  l.add('assistant', { content: [text('다 만들었어요', 'final_answer')], stopReason: 'stop' }, 3300);
  l.add('turn-lifecycle', { event: 'end', turnId: 't1', runId: 'r' }, 13000);
  return l;
};

for (const name of ['conversation', 'sidepanel']) {
  test(`${name}: a conversation without runtime v1 keeps the old message list and never asks for rows`, async () => {
    const doc = D.makeDoc();
    const api = D.fakeApi();
    P.PAGES[name]({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api });
    api.commands.length = 0;
    api.push(D.sampleAi());
    await flush();
    assert.equal(D.byRole(doc.app, 'session-view').length, 0);
    assert.equal(D.byRole(doc.app, 'messages')[0].hidden, false);
    assert.equal(D.byRole(doc.app, 'messages')[0].children.length, 2);
    assert.equal(api.commands.some((c) => c.type === 'ai_session_rows'), false);
    // a session in the state without runtime v1 is not used either
    const ai = D.sampleAi();
    ai.session = session([]);
    api.push(ai);
    await flush();
    assert.equal(D.byRole(doc.app, 'session-view').length, 0);
    assert.equal(api.commands.length, 0);
  });

  test(`${name}: a v1 conversation fetches rows once and draws the finished turn`, async () => {
    const l = finishedLog();
    const m = mount(name, l.rows);
    await m.push();
    assert.deepEqual(m.api.commands.filter((c) => c.type === 'ai_session_rows'), [{ type: 'ai_session_rows', conversation_id: 'c1', after: null, limit: 500 }]);
    assert.equal(D.one(m.root, 'messages').hidden, true);
    assert.equal(D.one(m.root, 'session-view').hidden, false);
    assert.equal(D.one(m.root, 'session-empty').hidden, true);
    assert.equal(D.one(m.root, 'session-user-text').textContent, '파일을 만들어 줘');
    assert.equal(D.text(D.one(m.root, 'session-answer-text')), '다 만들었어요');
    assert.equal(D.one(m.root, 'fold-label').textContent, '2초 동안 작업함');
    assert.equal(D.one(m.root, 'session-running').hidden, true);
    // a second identical push does not fetch again
    await m.push();
    assert.equal(m.api.commands.filter((c) => c.type === 'ai_session_rows').length, 1);
  });
}

test('process fold: collapsed after the turn, toggle sets aria-expanded, and the choice survives re-renders', async () => {
  const l = finishedLog();
  const m = mount('conversation', l.rows);
  await m.push();
  const head = D.one(m.root, 'fold-toggle');
  assert.equal(head.tagName, 'BUTTON');
  assert.equal(head.attributes['aria-expanded'], 'false');
  const body = D.one(m.root, 'fold-body');
  assert.equal(body.children.every((child) => child.hidden), true);
  await head.click();
  assert.equal(head.attributes['aria-expanded'], 'true');
  assert.equal(body.children.every((child) => !child.hidden), true);
  // new state push with unchanged rows rebuilds nothing visible: still open
  await m.push();
  assert.equal(D.one(m.root, 'fold-toggle').attributes['aria-expanded'], 'true');
  assert.equal(D.one(m.root, 'fold-body').children.every((child) => !child.hidden), true);
  await D.one(m.root, 'fold-toggle').click();
  assert.equal(D.one(m.root, 'fold-toggle').attributes['aria-expanded'], 'false');
});

test('completed turn token details disclose recorded counts locally and preserve answer feedback', async () => {
  const l = log();
  l.start();
  l.user('도구를 사용해 줘');
  l.asst([call('r', 'read_file', {})], 'toolUse', {
    usage: { input: 1230, output: 20, cacheRead: 500, cacheWrite: 0, totalTokens: 1751 },
  });
  l.result('r', 'read_file', '결과');
  l.asst([text('완료')]);
  const m = mount('conversation', l.rows);
  await m.push();
  assert.equal(D.byRole(m.root, 'session-usage-toggle').length, 0);
  l.ev('end');
  await m.push();
  const toggle = D.one(m.root, 'session-usage-toggle');
  const panel = D.one(m.root, 'session-usage-panel');
  assert.equal(toggle.tagName, 'BUTTON');
  assert.equal(toggle.getAttribute('aria-controls'), panel.getAttribute('id'));
  assert.equal(toggle.getAttribute('aria-expanded'), 'false');
  assert.equal(panel.hidden, true);
  assert.equal(D.byRole(m.root, 'session-feedback').length, 1);
  m.api.commands.length = 0;
  await toggle.click();
  assert.equal(toggle.getAttribute('aria-expanded'), 'true');
  assert.equal(panel.hidden, false);
  assert.match(D.text(panel), /모델 요청 2건.*사용량 미보고 1건/);
  assert.match(D.text(panel), /입력\(캐시 제외\) 1,230토큰 \(1건 보고\)/);
  assert.match(D.text(panel), /출력 20토큰/);
  assert.match(D.text(panel), /공급자 보고 합계 1,751토큰/);
  assert.deepEqual(m.api.commands, []);
  await m.push();
  assert.equal(D.one(m.root, 'session-usage-panel').hidden, false);
  await toggle.click();
  assert.equal(panel.hidden, true);
});

test('completed turns without reported tokens show the missing request count', async () => {
  const l = log();
  l.start();
  l.user('질문');
  l.asst([text('응답')]);
  l.ev('end');
  const m = mount('conversation', l.rows);
  await m.push();
  await D.one(m.root, 'session-usage-toggle').click();
  const panel = D.one(m.root, 'session-usage-panel');
  assert.match(D.text(panel), /모델 요청 1건.*사용량 미보고 1건/);
  assert.match(D.text(panel), /공급자 보고 합계 미보고/);
  assert.doesNotMatch(D.text(panel), /0토큰/);
});

test('the turn token budget notice stays visible beside the question without becoming a model request', async () => {
  const l = log();
  l.start();
  l.user('도구를 사용해 줘');
  l.asst([call('r', 'read_file', {})], 'toolUse', { usage: { totalTokens: 100 } });
  l.result('r', 'read_file', '결과');
  const notice = '이 질문의 토큰 예산에 도달해 추가 모델 요청을 중단했습니다.';
  l.add('system-message', { kind: 'turn_token_budget', content: notice });
  l.user('후속 질문');
  l.asst([text('후속 질문의 답')]);
  l.ev('end');
  const m = mount('conversation', l.rows);
  await m.push();
  assert.match(D.text(D.one(m.root, 'session-turn-budget-notice')), /토큰 예산에 도달/);
  assert.equal(D.byRole(m.root, 'session-answer-text').length, 1);
  assert.equal(D.byRole(m.root, 'session-feedback').length, 1);
  await D.byRole(m.root, 'session-usage-toggle')[0].click();
  const panel = D.byRole(m.root, 'session-usage-panel')[0];
  assert.match(D.text(panel), /모델 요청 1건/);
  assert.match(D.text(panel), /공급자 보고 합계 100토큰/);
});

test('consecutive calls collapse into one summary line that expands to the single lines', async () => {
  const l = finishedLog();
  const m = mount('conversation', l.rows);
  await m.push();
  const group = D.one(m.root, 'tool-group');
  assert.equal(D.one(group, 'group-title').textContent, '파일 1개 고침 +2 -0, 파일 1개 읽음');
  const toggle = D.one(group, 'group-toggle');
  assert.equal(toggle.attributes['aria-expanded'], 'false');
  assert.equal(D.one(group, 'group-lines').hidden, true);
  await toggle.click();
  assert.equal(toggle.attributes['aria-expanded'], 'true');
  assert.equal(D.one(group, 'group-lines').hidden, false);
  const titles = D.byRole(group, 'line-title').map((x) => x.textContent);
  assert.deepEqual(titles, ['a.txt 읽음', 'note.txt 씀']);
  // the read line has no expansion; the write line is a toggle button with a diff panel
  const [read, write] = D.byRole(group, 'tool-line');
  assert.equal(D.byRole(read, 'line-toggle').length, 0);
  assert.equal(D.one(read, 'line-static').tagName, 'DIV');
  assert.equal(D.one(write, 'line-toggle').tagName, 'BUTTON');
  assert.equal(D.one(write, 'line-toggle').attributes['aria-expanded'], 'false');
  assert.equal(D.one(write, 'line-panel').hidden, true);
  assert.equal(D.text(D.one(write, 'line-stats')), '+2'); // a write is all added lines
});

function singleWriteLog(extra = {}) {
  const l = log();
  l.start(); l.user('쓰기');
  l.asst([call('w', 'write_file', { file_path: 'note.txt' })], 'toolUse');
  l.result('w', 'write_file', 'ok', { details: { diff: { path: 'D:\\w\\note.txt', added: 2, removed: 1, patch: '@@ -1 +1,2 @@\n-old\n+new\n+more\n ctx', ...extra } } });
  l.asst([text('끝')]);
  l.ev('end');
  return l;
}

test('diff panel: file name, +/-, copy button, colored lines, hunk header', async () => {
  const l = singleWriteLog({ truncated: true });
  const clip = [];
  const doc = D.makeDoc();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, rows: l.rows, more: false } : { ok: true }));
  const ctrl = V.createController({ api });
  const view = SV.createSessionView(doc, ctrl, { win: D.fakeWin(), clipboard: { writeText: async (t) => { clip.push(t); } } });
  doc.app.appendChild(view.el);
  const ai = V.normalizeAi(v1Ai(l.rows));
  api.onState = null;
  view.render({ ai });
  await flush();
  const toggle = D.one(doc.app, 'line-toggle');
  await toggle.click();
  const panel = D.one(doc.app, 'line-panel');
  assert.equal(panel.hidden, false);
  assert.equal(D.one(panel, 'diff-body').attributes.tabindex, '0');
  assert.deepEqual(D.byRole(panel, 'diff-body')[0].children.map((x) => x.attributes['data-diff']), ['hunk', 'del', 'add', 'add', 'ctx']);
  assert.deepEqual(D.byRole(panel, 'diff-body')[0].children.map((x) => x.children[0].textContent), ['', '1', '1', '2', '3'], 'line numbers follow the hunk header');
  assert.equal(D.text(panel).includes('note.txt'), true);
  assert.equal(D.text(panel).includes('+2'), true);
  assert.equal(D.text(panel).includes('diff가 길어서 일부만'), true);
  const copy = D.all(panel, (e) => e.attributes['data-role'] === 'session-copy')[0];
  assert.equal(copy.attributes['aria-label'], 'diff 복사');
  assert.equal(D.all(copy, (e) => e.attributes['data-icon'] === 'copy').length, 1);
  await copy.click();
  assert.deepEqual(clip, ['@@ -1 +1,2 @@\n-old\n+new\n+more\n ctx']);
  assert.equal(copy.attributes['aria-label'], '복사됨');
  assert.equal(D.all(copy, (e) => e.attributes['data-icon'] === 'check').length, 1);
});

test('a streaming write opens its diff by default; finished ones stay closed', async () => {
  const l = log();
  l.start(); l.user('쓰기');
  l.asst([call('w', 'write_file', { file_path: 'note.txt' })], 'toolUse');
  l.result('w', 'write_file', 'ok', { details: { diff: { path: 'note.txt', added: 1, removed: 0, patch: '@@\n+a' } } });
  const m = mount('conversation', l.rows);
  await m.push(l.rows, { status: 'running', live: { timestamp: 9000, parts: [{ type: 'toolCall', id: 'n', name: 'edit_file', arguments: '{"path":"x' }] }, last_row_id: lastId(l.rows) });
  const panels = D.byRole(m.root, 'line-panel');
  assert.equal(panels.length, 1);
  assert.equal(D.one(m.root, 'line-toggle').attributes['aria-expanded'], 'true'); // its steps item is streaming
  assert.equal(panels[0].hidden, false);
  // once the run is over the same line is closed
  l.ev('end');
  await m.push(l.rows, { status: 'idle' });
  assert.equal(D.one(m.root, 'line-toggle').attributes['aria-expanded'], 'false');
});

test('failed write: "오류" badge, failure title, error text in the panel', async () => {
  const l = log();
  l.start(); l.user('쓰기');
  l.asst([call('w', 'write_file', { file_path: 'note.txt' })], 'toolUse');
  l.result('w', 'write_file', 'file already exists: note.txt', { isError: true });
  l.asst([text('실패했어요')]); l.ev('end');
  const m = mount('conversation', l.rows);
  await m.push();
  const line = D.one(m.root, 'tool-line');
  assert.equal(D.one(line, 'line-title').textContent, '쓰기 실패');
  assert.equal(D.one(line, 'line-badge').textContent, '오류');
  assert.equal(line.attributes['data-state'], 'error');
  assert.equal(D.one(line, 'output-body').textContent, 'file already exists: note.txt');
});

test('failed MCP result with open_settings: a button opens settings.html#mcp in a tab; a plain failure has none', async () => {
  const l = log();
  l.start(); l.user('에코');
  l.asst([call('a', 'mcp__s__echo', { text: 'x' }), call('b', 'mcp__s__add', { a: 1 })], 'toolUse');
  l.result('a', 'mcp__s__echo', 'server s is not reachable', { isError: true, details: { open_settings: true, server: 's', reason: 'unreachable' } });
  l.result('b', 'mcp__s__add', 'bad input', { isError: true, details: {} });
  l.asst([text('끝')]); l.ev('end');
  const m = mount('conversation', l.rows);
  await m.push();
  for (const t of D.byRole(m.root, 'group-toggle')) await t.click();
  const buttons = D.byRole(m.root, 'tool-open-settings');
  assert.equal(buttons.length, 1);
  assert.equal(buttons[0].textContent, '설정에서 다시 연결');
  assert.equal(buttons[0].attributes['data-reason'], 'unreachable');
  await buttons[0].click();
  await flush();
  assert.deepEqual(m.chrome.log.created, [{ url: 'chrome-extension://naru/settings.html#mcp' }]);
});

test('unregistered tool: output panel with state; truncated output fetches the full row on demand', async () => {
  const l = log();
  l.start(); l.user('가져와');
  l.asst([call('a', 'lookup_tool', { url: 'x' })], 'toolUse');
  const res = l.result('a', 'lookup_tool', 'y'.repeat(8000), { truncated: true });
  l.asst([text('끝')]); l.ev('end');
  const m = mount('conversation', l.rows, {}, (cmd) => (cmd.type === 'ai_session_row'
    ? { ok: true, revision: 1, row: { ...res, content: [{ type: 'text', text: 'z'.repeat(12000) }], truncated: undefined } }
    : undefined));
  await m.push();
  assert.equal(D.one(m.root, 'line-title').textContent, 'lookup_tool');
  assert.equal(D.one(m.root, 'output-state').textContent, '완료');
  await D.one(m.root, 'line-toggle').click();
  assert.equal(D.one(m.root, 'output-body').textContent.length, 8000);
  const button = D.one(m.root, 'full-output');
  assert.equal(button.textContent, '전체 출력 보기');
  await button.click();
  await flush();
  assert.deepEqual(m.api.commands.filter((c) => c.type === 'ai_session_row'), [{ type: 'ai_session_row', conversation_id: 'c1', id: res.id }]);
  assert.equal(D.one(m.root, 'output-body').textContent.length, 12000);
  assert.equal(D.byRole(m.root, 'full-output').length, 0);
});

test('failed full-output fetch keeps the button and says so', async () => {
  const l = log();
  l.start(); l.user('가져와'); l.asst([call('a', 'lookup_tool', {})], 'toolUse');
  l.result('a', 'lookup_tool', 'y'.repeat(8000), { truncated: true });
  l.asst([text('끝')]); l.ev('end');
  const m = mount('conversation', l.rows, {}, (cmd) => (cmd.type === 'ai_session_row' ? { ok: false, error: '없음' } : undefined));
  await m.push();
  await D.one(m.root, 'line-toggle').click();
  await D.one(m.root, 'full-output').click();
  await flush();
  assert.equal(D.one(m.root, 'full-output').textContent, '불러오지 못했습니다. 다시 시도');
  assert.equal(D.one(m.root, 'full-output').disabled, false);
});

test('result images: 160px preview through the session file address, no grouping', async () => {
  const l = log();
  l.start(); l.user('그림');
  l.asst([call('a', 'read_file', { path: 'p.png' }), call('b', 'read_file', { path: 'b.txt' })], 'toolUse');
  l.add('toolResult', { toolCallId: 'a', toolName: 'read_file', content: [{ type: 'image', path: 'tmp/read-file-1.png', mimeType: 'image/png' }], details: {}, isError: false });
  l.result('b', 'read_file', 'x');
  l.asst([text('봤어요')]); l.ev('end');
  const m = mount('conversation', l.rows);
  await m.push();
  assert.equal(D.byRole(m.root, 'tool-group').length, 0);
  const image = D.one(m.root, 'session-image');
  assert.equal(image.attributes.src, 'https://naru-api.localhost/v1/session-file?conversation=c1&path=tmp/read-file-1.png');
  assert.equal(image.className, 'session-thumb');
  assert.equal(SV.fileUrl('a b', 'artifacts/한글 파일.png'), 'https://naru-api.localhost/v1/session-file?conversation=a%20b&path=artifacts/%ED%95%9C%EA%B8%80%20%ED%8C%8C%EC%9D%BC.png');
});

// ---- running state -------------------------------------------------------------------------------

test('running: open fold with ticking header, shimmering running line as a status, 1 second hold', async () => {
  const l = log();
  l.add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r' }, 1000);
  l.add('user', { content: [{ type: 'text', text: '해 줘' }] }, 1001);
  const clock = { t: 4000 };
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, rows: l.rows, more: false } : { ok: true }));
  const ctrl = V.createController({ api });
  const view = SV.createSessionView(doc, ctrl, { win, now: () => clock.t });
  doc.app.appendChild(view.el);
  const think = (title) => V.normalizeAi(v1Ai(l.rows, { status: 'running', live: { timestamp: 9000, parts: [{ type: 'thinking', text: `**${title}**` }] } }));
  view.render({ ai: think('첫 생각') });
  await flush();
  const running = D.one(doc.app, 'session-running');
  assert.equal(running.attributes.role, 'status');
  assert.equal(running.hidden, false);
  assert.equal(D.one(running, 'running-title').textContent, '첫 생각');
  assert.equal(D.one(running, 'running-title').className.includes('is-shimmer'), true);
  assert.equal(D.one(doc.app, 'fold-label').textContent, '3초째 작업 중');
  assert.equal(D.one(doc.app, 'fold-toggle').attributes['aria-expanded'], 'true');
  // the title changes after 300 ms: the old one stays until a second passed
  clock.t = 4300;
  view.render({ ai: think('둘째 생각') });
  assert.equal(D.one(doc.app, 'running-title').textContent, '첫 생각');
  assert.equal(win.timers.length > 0, true);
  clock.t = 5100;
  win.runTimers();
  assert.equal(D.one(doc.app, 'running-title').textContent, '둘째 생각');
  assert.equal(D.one(doc.app, 'fold-label').textContent, '4초째 작업 중');
  // the header ticks every second while running
  clock.t = 7100;
  win.runTimers();
  assert.equal(D.one(doc.app, 'fold-label').textContent, '6초째 작업 중');
});

test('just sent: header and "생각 중" appear before any answer', async () => {
  const l = log();
  l.start(); l.user('방금');
  const m = mount('conversation', l.rows);
  await m.push(l.rows, { status: 'running', live: null });
  assert.equal(D.one(m.root, 'running-title').textContent, '생각 중');
  assert.equal(D.byRole(m.root, 'fold-toggle').length, 1);
  assert.equal(D.one(m.root, 'fold-label').textContent.endsWith('째 작업 중'), true);
});

test('a running tail group lives in the running line and expands to its calls', async () => {
  const l = log();
  l.start(); l.user('읽어');
  l.asst([call('a', 'read_file', { path: 'a.txt' }), call('b', 'read_file', { path: 'b.txt' })], 'toolUse');
  l.result('a', 'read_file', 'x');
  const m = mount('conversation', l.rows);
  await m.push(l.rows, { status: 'running', live: null });
  assert.equal(D.one(m.root, 'running-title').textContent, 'b.txt 읽는 중');
  assert.equal(D.byRole(m.root, 'tool-group').length, 0);
  const toggle = D.one(m.root, 'running-toggle');
  assert.equal(D.one(m.root, 'running-lines').hidden, true);
  await toggle.click();
  assert.equal(toggle.attributes['aria-expanded'], 'true');
  assert.equal(D.one(m.root, 'running-lines').hidden, false);
  assert.equal(D.byRole(D.one(m.root, 'running-lines'), 'line-title').length, 2);
});

test('retry line, interruption note, and error boxes with a working "다시 시도"', async () => {
  const l = log();
  l.start(); l.user('x'); l.asst([text('부분')], 'error', { errorMessage: '503 과부하' });
  const m = mount('conversation', l.rows);
  await m.push(l.rows, { status: 'errored', error: '503 과부하' });
  const box = D.one(m.root, 'session-error');
  assert.equal(box.attributes.role, 'alert');
  assert.equal(D.text(box).includes('503 과부하'), true);
  assert.equal(D.byRole(m.root, 'session-error-bottom')[0].hidden, true);
  await D.one(box, 'session-retry').click();
  assert.deepEqual(m.api.commands.filter((c) => c.type === 'ai_session_continue'), [{ type: 'ai_session_continue', conversation_id: 'c1' }]);

  // interrupted (a stop by the user): the aborted box is replaced by the note, which offers the retry
  const l2 = log();
  l2.start(); l2.user('x'); l2.asst([text('...')], 'aborted', { errorMessage: 'aborted' });
  const m2 = mount('conversation', l2.rows);
  await m2.push(l2.rows, { status: 'interrupted' });
  assert.equal(D.one(m2.root, 'session-interrupted').hidden, false);
  assert.equal(D.one(m2.root, 'session-interrupted').textContent, '중단됨 - 대신 무엇을 할까요?');
  assert.equal(D.byRole(m2.root, 'session-error').length, 0);
  assert.equal(D.byRole(m2.root, 'session-retry').length, 1);
  assert.equal(D.byRole(m2.root, 'session-retry')[0].hidden, false);

  // retry in progress
  const l3 = log();
  l3.start(); l3.user('x');
  const m3 = mount('conversation', l3.rows);
  await m3.push(l3.rows, { status: 'running', retry: { attempt: 2, max_attempts: 3, delay_ms: 4000 } });
  assert.equal(D.one(m3.root, 'session-retrying').hidden, false);
  assert.equal(D.one(m3.root, 'session-retrying').textContent, '다시 시도 중... 2/3');
  assert.equal(D.one(m3.root, 'session-retrying').attributes.role, 'status');
  assert.equal(D.one(m3.root, 'session-running').hidden, true);

  // errored without any error row: bottom box with retry
  const l4 = log();
  l4.start(); l4.user('x');
  const m4 = mount('conversation', l4.rows);
  await m4.push(l4.rows, { status: 'errored', error: '인증이 필요합니다' });
  const bottom = D.one(m4.root, 'session-error-bottom');
  assert.equal(bottom.hidden, false);
  assert.equal(D.text(bottom).includes('인증이 필요합니다'), true);
  assert.equal(D.byRole(bottom, 'session-retry').length, 1);
});

// ---- bubbles --------------------------------------------------------------------------------------

test('user bubble, steering bubble with its state, and copy buttons', async () => {
  const l = log();
  l.start(); l.user('원래 질문');
  const first = l.asst([call('a', 'read_file', { path: 'a' }), call('b', 'read_file', { path: 'b' })], 'toolUse');
  l.result('a', 'read_file', 'x'); l.result('b', 'read_file', 'x');
  l.steer('s1', '방향을 바꿔', { timestamp: first.timestamp, contentIndex: 0 });
  l.asst([text('바꿨어요')]);
  const clip = [];
  const doc = D.makeDoc();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, rows: l.rows, more: false } : { ok: true }));
  const ctrl = V.createController({ api });
  const view = SV.createSessionView(doc, ctrl, { win: D.fakeWin(), clipboard: { writeText: async (t) => { clip.push(t); } } });
  doc.app.appendChild(view.el);
  view.render({ ai: V.normalizeAi(v1Ai(l.rows, { steering: [{ timestamp: 8000, id: 'p2', text: '아직 대기', after: { timestamp: first.timestamp, contentIndex: 1 }, state: 'pending' }] })) });
  await flush();
  const bubbles = D.byRole(doc.app, 'session-steering');
  assert.deepEqual(bubbles.map((b) => b.attributes['data-steering-state']), ['consumed', 'pending']);
  assert.deepEqual(bubbles.map((b) => D.one(b, 'session-user-text').textContent), ['방향을 바꿔', '아직 대기']);
  // steering bubbles have no copy button and stay visible while the fold is collapsed
  assert.equal(D.byRole(bubbles[0], 'session-copy').length, 0);
  assert.equal(bubbles.every((b) => !b.hidden), true);
  // copy: the user message, and the answer (only the final text)
  const copies = D.byRole(doc.app, 'session-copy');
  assert.equal(copies.length, 2);
  await copies[0].click();
  await copies[1].click();
  assert.deepEqual(clip, ['원래 질문', '바꿨어요']);
});

// ---- dock ---------------------------------------------------------------------------------------------

test('todo pill and queued list live above the composer; the pill opens on focus, click and hover', async () => {
  const todos = [{ id: '1', content: '읽기', status: 'completed' }, { id: '2', content: '쓰기', status: 'in_progress' }, { id: '3', content: '정리', status: 'pending' }, { id: '4', content: '건너뜀', status: 'cancelled' }];
  const l = log();
  l.start(); l.user('x');
  const m = mount('conversation', l.rows);
  await m.push(l.rows, { status: 'running', todos, queued: [{ timestamp: 1, text: '다음에 보낼 말' }] });
  const dock = D.one(m.root, 'session-dock');
  assert.equal(dock.hidden, false);
  assert.equal(D.one(dock, 'todo-label').textContent, '할 일 1/4');
  assert.equal(D.one(dock, 'todo-ring').attributes['data-percent'], '25');
  const pill = D.one(dock, 'todo-pill');
  const pop = D.one(dock, 'todo-popover');
  assert.equal(pop.hidden, true);
  assert.equal(pill.attributes['aria-expanded'], 'false');
  await pill.fire('focus');
  assert.equal(pop.hidden, false);
  assert.equal(pill.attributes['aria-expanded'], 'true');
  assert.equal(D.text(pop).startsWith('할 일'), true);
  assert.deepEqual(D.byRole(pop, 'todo-item').map((i) => i.attributes['data-status']), ['completed', 'in_progress', 'pending', 'cancelled']);
  await pill.fire('blur');
  assert.equal(pop.hidden, true);
  await pill.click(); // keyboard / click pins it
  assert.equal(pop.hidden, false);
  await pill.fire('blur');
  assert.equal(pop.hidden, false);
  await pill.fire('keydown', { key: 'Escape' });
  assert.equal(pop.hidden, true);
  await pill.fire('mouseenter');
  assert.equal(pop.hidden, false);
  await pill.fire('mouseleave');
  assert.equal(pop.hidden, true);
  // queued follow-ups are listed, each with its number and its text
  assert.deepEqual(D.byRole(dock, 'queued-text').map((i) => i.textContent), ['다음에 보낼 말']);
  assert.deepEqual(D.byRole(dock, 'queued-number').map((i) => i.textContent), ['1.']);
  assert.equal(D.byRole(dock, 'queued-item')[0].tagName, 'LI');
  // the old queue panel stays hidden in a v1 conversation
  assert.equal(D.one(m.root, 'queue').hidden, false); // the dock lives inside it
  assert.equal(D.one(m.root, 'queue-title').parent.hidden, true);
  assert.equal(D.one(m.root, 'queue-list').hidden, true);
  // the pill goes away when the run ends
  await m.push(l.rows, { status: 'idle', todos, queued: [] });
  assert.equal(D.one(m.root, 'session-dock').hidden, true);
  assert.equal(D.one(m.root, 'queue').hidden, true);
});

// ---- composer and legacy controls in a v1 conversation ----------------------------------------------------

test('v1: tool mode and attachments are hidden; the old queue returns for non-v1 conversations', async () => {
  const l = log();
  l.start(); l.user('x');
  const m = mount('conversation', l.rows);
  await m.push(l.rows, { status: 'idle' });
  const controls = D.all(m.root, (e) => e.className === 'agent-controls')[0];
  assert.equal(controls.hidden, true);
  // back to a legacy conversation
  m.api.push(D.sampleAi({ queue: { items: [{ id: 'q1', conversation_id: 'c1', title: 't', prompt: '질문', provider: 'openai-codex', model: 'gpt-x', mode: 'off', attachments: 0, queued_at_ms: 1 }], paused: false, reason: null } }));
  await flush();
  assert.equal(controls.hidden, false);
  assert.equal(D.one(m.root, 'queue').hidden, false);
  assert.equal(D.one(m.root, 'queue-title').parent.hidden, false);
  assert.equal(D.one(m.root, 'queue-list').hidden, false);
  assert.equal(D.one(m.root, 'session-view').hidden, true);
  assert.equal(D.one(m.root, 'messages').hidden, false);
});

test('v1 composer: Stop when empty and running, queue on Enter, steer on Ctrl+Enter, plain send when idle', async () => {
  const l = log();
  l.start(); l.user('x');
  const m = mount('conversation', l.rows);
  await m.push(l.rows, { status: 'running' });
  const send = D.one(m.root, 'send');
  const prompt = D.one(m.root, 'prompt');
  assert.equal(D.text(send), '중지');
  assert.equal(send.attributes['data-mode'], 'stop');
  assert.equal(send.disabled, false);
  assert.equal(D.one(m.root, 'cancel').hidden, true);
  // Stop: ai_cancel
  m.api.commands.length = 0;
  await D.one(m.root, 'composer').fire('submit');
  assert.deepEqual(m.api.commands, [{ type: 'ai_cancel' }]);
  // typing turns it into a queue button
  prompt.value = '  다음 할 일  ';
  await prompt.fire('input');
  assert.equal(D.text(send), '대기열에 추가');
  assert.equal(send.attributes['data-mode'], 'queue');
  m.api.commands.length = 0;
  await prompt.fire('keydown', { key: 'Enter', shiftKey: false });
  assert.deepEqual(m.api.commands, [{ type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '다음 할 일', expected_active_id: 'c1' }]);
  assert.equal(prompt.value, '');
  // Ctrl+Enter steers
  prompt.value = '방향 바꿔';
  await prompt.fire('input');
  m.api.commands.length = 0;
  await prompt.fire('keydown', { key: 'Enter', shiftKey: false, ctrlKey: true });
  assert.deepEqual(m.api.commands, [{ type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '방향 바꿔', steer: true, expected_active_id: 'c1' }]);
  // Enter on an empty box never stops the run
  m.api.commands.length = 0;
  await prompt.fire('keydown', { key: 'Enter', shiftKey: false });
  assert.deepEqual(m.api.commands, []);
  // the slash menu is off in a v1 conversation
  prompt.value = '/';
  await prompt.fire('input');
  assert.equal(D.one(m.root, 'skill-menu').hidden, true);
  // idle: a normal send with no steer flag, even with Ctrl
  await m.push(l.rows, { status: 'idle' });
  assert.equal(D.text(send), '보내기');
  assert.equal(send.attributes['data-mode'], 'send');
  prompt.value = '새 일';
  await prompt.fire('input');
  m.api.commands.length = 0;
  await prompt.fire('keydown', { key: 'Enter', shiftKey: false, ctrlKey: true });
  assert.deepEqual(m.api.commands, [{ type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '새 일', expected_active_id: 'c1' }]);
});

test('non-v1 composer is unchanged: Ctrl+Enter is a plain send, no data-mode, cancel button as before', async () => {
  const doc = D.makeDoc();
  const api = D.fakeApi();
  P.PAGES.conversation({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api });
  api.push(D.sampleAi({ running: true }));
  await flush();
  api.commands.length = 0;
  const prompt = D.one(doc.app, 'prompt');
  prompt.value = '질문';
  await prompt.fire('input');
  await prompt.fire('keydown', { key: 'Enter', shiftKey: false, ctrlKey: true });
  assert.deepEqual(api.commands, [{ type: 'ai_send', provider: 'openai-codex', model: 'gpt-x', prompt: '질문', expected_active_id: 'c1' }]);
  assert.equal(D.one(doc.app, 'send').getAttribute('data-mode'), null);
  assert.equal(D.one(doc.app, 'cancel').hidden, false);
});

test('empty v1 conversation shows the empty hint; switching conversations refetches', async () => {
  const m = mount('conversation', []);
  await m.push([], { last_row_id: 0 });
  assert.equal(D.one(m.root, 'session-empty').hidden, false);
  // another v1 conversation with its own rows
  const l = log();
  l.start(); l.user('둘째 대화'); l.asst([text('답')]); l.ev('end');
  m.state.rows = l.rows;
  const ai = v1Ai(l.rows);
  ai.workspace.active_id = 'c2';
  ai.workspace.conversations[1].runtime = 'v1';
  ai.session.id = 'c2';
  m.api.commands.length = 0;
  m.api.push(ai);
  await flush();
  assert.deepEqual(m.api.commands.filter((c) => c.type === 'ai_session_rows').map((c) => [c.conversation_id, c.after]), [['c2', null]]);
  assert.equal(D.one(m.root, 'session-user-text').textContent, '둘째 대화');
});

test('hostile text never becomes markup', async () => {
  const evil = '<img src=x onerror=alert(1)> **굵게**';
  const l = log();
  l.start(); l.user(evil); l.asst([text(evil)]); l.ev('end');
  const m = mount('conversation', l.rows);
  await m.push();
  assert.equal(D.one(m.root, 'session-user-text').textContent, evil);
  // the answer goes through the Markdown renderer: the tag stays literal text, the emphasis becomes <strong>
  assert.ok(D.text(D.one(m.root, 'session-answer-text')).includes('<img src=x onerror=alert(1)>'));
  assert.equal(D.all(D.one(m.root, 'session-answer-text'), (e) => e.tagName === 'STRONG').length, 1);
  assert.equal(D.tags(m.root).includes('IMG'), false);
});

// ---- R4: ask_user_question / request_action_confirmation lines -----------------------------------------------

test('ask_user_question line: open by default with each question and its answer; not grouped with other tools', async () => {
  const args = { questions: [
    { question: '어느 색?', header: '색', options: [{ label: '빨강', description: '' }] },
    { question: '이유는?', header: '이유', options: [] },
  ] };
  const l = log();
  l.start(); l.user('질문해 줘');
  l.asst([call('r1', 'read_file', { path: 'a.txt' }), call('q1', 'ask_user_question', args), call('r2', 'read_file', { path: 'b.txt' })], 'toolUse');
  l.result('r1', 'read_file', 'x');
  l.result('q1', 'ask_user_question', 'Asked user 2 question(s). Received response.\nUser responses to asked questions:\n- 색: 빨강\n- 이유: custom: 그냥');
  l.result('r2', 'read_file', 'y');
  l.ev('end');
  const m = mount('conversation', l.rows);
  await m.push(l.rows, { status: 'idle' });
  await m.push(l.rows, { status: 'idle' });
  const lines = D.byRole(m.root, 'tool-line');
  const ask = lines.find((e) => e.attributes['data-tool'] === 'ask_user_question');
  assert.ok(ask);
  assert.equal(D.byRole(ask, 'line-title')[0].textContent, '질문 2개 함');
  assert.equal(D.byRole(m.root, 'tool-group').length, 0, 'the two reads around it are not merged through it');
  const panel = D.byRole(ask, 'line-panel')[0];
  assert.equal(panel.attributes['data-panel'], 'questions');
  assert.equal(panel.hidden, false, 'default open');
  assert.deepEqual(D.byRole(panel, 'question-text').map((e) => e.textContent), ['어느 색?', '이유는?']);
  assert.deepEqual(D.byRole(panel, 'question-answer').map((e) => e.textContent), ['→ 빨강', '→ 그냥']);
  assert.equal(D.byRole(ask, 'line-toggle')[0].attributes['aria-expanded'], 'true');
  await D.byRole(ask, 'line-toggle')[0].click();
  assert.equal(D.byRole(ask, 'line-panel')[0].hidden, true, 'the user can still fold it');
});

test('request_action_confirmation line: closed by default; opening shows the message; the title follows the result', async () => {
  const l = log();
  l.start(); l.user('보내 줘');
  l.asst([call('c1', 'request_action_confirmation', { title: '메일 보내기', message: '김 과장에게 보냅니다' })], 'toolUse');
  l.result('c1', 'request_action_confirmation', 'User confirmed the action: 메일 보내기');
  l.ev('end');
  const m = mount('conversation', l.rows);
  await m.push(l.rows, { status: 'idle' });
  await m.push(l.rows, { status: 'idle' });
  const line = D.byRole(m.root, 'tool-line').find((e) => e.attributes['data-tool'] === 'request_action_confirmation');
  assert.equal(D.byRole(line, 'line-title')[0].textContent, '행동 확인됨');
  const panel = D.byRole(line, 'line-panel')[0];
  assert.equal(panel.attributes['data-panel'], 'confirm');
  assert.equal(panel.hidden, true);
  await D.byRole(line, 'line-toggle')[0].click();
  assert.equal(D.byRole(line, 'line-panel')[0].hidden, false);
  assert.equal(D.byRole(line, 'line-confirm-message')[0].textContent, '김 과장에게 보냅니다');
  assert.equal(D.byRole(line, 'line-confirm-title')[0].textContent, '메일 보내기');
});

// ---- repl line ------------------------------------------------------------------------------------

test('repl line: manual expansion; the panel shows "> code" and the output; typed strings are redacted everywhere in the DOM', async () => {
  const l = log();
  l.start(); l.user('로그인');
  const code = "await page.fill('#pw', 'hunter2-secret');\nawait page.click('#ok');";
  l.asst([call('r', 'repl', { title: '로그인하기', code })], 'toolUse');
  l.result('r', 'repl', '로그인됨', { details: { elapsedMs: 42 } });
  l.asst([text('끝')]); l.ev('end');
  const m = mount('conversation', l.rows);
  await m.push();
  const line = D.one(m.root, 'tool-line');
  assert.equal(D.one(line, 'line-title').textContent, '로그인하기');
  const toggle = D.one(line, 'line-toggle');
  assert.equal(toggle.attributes['aria-expanded'], 'false'); // manual: closed by default
  assert.equal(D.one(line, 'line-panel').hidden, true);
  await toggle.click();
  assert.equal(toggle.attributes['aria-expanded'], 'true');
  const panel = D.one(line, 'line-panel');
  assert.equal(panel.hidden, false);
  assert.equal(panel.attributes['data-panel'], 'repl');
  const codeEl = D.one(panel, 'repl-code');
  assert.equal(codeEl.textContent, "> await page.fill('#pw', [redacted]);\nawait page.click('#ok');");
  assert.equal(codeEl.attributes.title, `42ms ⋅ ${Math.ceil(code.length / 4)} tokens`);
  assert.equal(D.one(panel, 'output-body').textContent, '로그인됨');
  assert.equal(D.one(panel, 'output-state').textContent, '완료');
  // the original string appears nowhere: not in text, not in any attribute
  const everything = [];
  (function walk(el) { everything.push(el.textContent || '', ...Object.values(el.attributes || {})); el.children.forEach(walk); })(m.root);
  assert.equal(everything.some((s) => String(s).includes('hunter2-secret')), false);
  // the user's choice survives a re-render
  await m.push();
  assert.equal(D.one(m.root, 'line-toggle').attributes['aria-expanded'], 'true');
  await D.one(m.root, 'line-toggle').click();
  assert.equal(D.one(m.root, 'line-toggle').attributes['aria-expanded'], 'false');
});

test('repl line: default title, error badge, icon kind is exposed, stays closed', async () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([call('r', 'repl', { code: 'await page.screenshot()' })], 'toolUse');
  l.result('r', 'repl', 'bad', { isError: true });
  l.asst([text('끝')]); l.ev('end');
  const m = mount('conversation', l.rows);
  await m.push();
  const line = D.one(m.root, 'tool-line');
  assert.equal(D.one(line, 'line-title').textContent, '코드 실행');
  assert.equal(D.one(line, 'line-badge').textContent, '오류');
  assert.equal(D.all(line, (e) => e.attributes['data-icon'] === 'screenshot').length, 1);
  assert.equal(D.one(line, 'line-toggle').attributes['aria-expanded'], 'false');
});

// ---- R5: attachment chips, "더 보기", queued attachments (docs/CEF_R5_CONTEXT.md 6.2, 6.3) ---------

function attachLog(text, attachments) {
  const l = log();
  l.add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r' }, 1000);
  if (attachments) l.add('user-message-metadata', { attachments }, 1000);
  l.add('user', { content: [{ type: 'text', text }] }, 1001);
  l.add('assistant', { content: [{ type: 'text', text: '답', phase: 'final_answer' }], stopReason: 'stop' }, 2000);
  return l;
}
const FILES = [
  { id: '1', type: 'file', name: '그림.png', mimeType: 'image/png', path: './attachments/그림.png', size: 10 },
  { id: '2', type: 'file', name: '메모.txt', mimeType: 'text/plain', path: './attachments/메모.txt' },
  { id: '3', type: 'tab', name: '예시 페이지', url: 'https://example.com/a', targetId: 'T' },
  { id: '4', type: 'selection', selectionKind: 'text', sourceKind: 'document', text: '가'.repeat(100) },
  { id: '5', type: 'file', name: '붙여넣은-글.txt', mimeType: 'text/plain', path: './attachments/p.txt', pastedText: { characterCount: 5120, preview: '미리보기' } },
  { id: '6', type: 'directory', name: '자료', path: 'D:\\자료' },
];

test('user bubble: chips sit above the bubble; images use the session-file route; tabs link out; selections are cut at 60 characters', async () => {
  const m = mount('conversation', attachLog('읽어 줘', FILES).rows);
  await m.push();
  const wrap = D.one(m.root, 'session-user');
  assert.match(wrap.className, /has-chips/);
  assert.equal(wrap.children[0].attributes['data-role'], 'session-chips');
  assert.equal(wrap.children[1].className, 'session-bubble');
  const chips = D.byRole(m.root, 'session-chip');
  assert.deepEqual(chips.map((c) => c.attributes['data-kind']), ['file', 'file', 'tab', 'selection', 'pasted', 'directory']);
  const img = D.one(m.root, 'session-chip-image');
  assert.equal(img.attributes.src, SV.fileUrl('c1', 'attachments/그림.png'));
  const links = D.byRole(m.root, 'session-chip-link');
  assert.equal(links.length, 2, 'the image and the tab are links');
  assert.equal(links[1].attributes.href, 'https://example.com/a');
  assert.equal(links[1].attributes.target, '_blank');
  const labels = D.byRole(m.root, 'session-chip-label').map((e) => e.textContent);
  assert.equal(labels[3], '가'.repeat(60) + '…');
  assert.equal(labels[4], '붙여 넣은 글 · 5,120자');
  assert.equal(chips[5].attributes.title, 'D:\\자료');
  assert.equal(Array.from(chips[3].attributes.title).length, 100);
});

test('a sent message shows a response annotation as "답변 인용 · …" with the text and the comment in its tip', async () => {
  const quote = [
    { id: '1', type: 'selection', selectionKind: 'text', sourceKind: 'chat', text: '나'.repeat(100), comment: '이 부분을 더' },
    { id: '2', type: 'selection', selectionKind: 'text', sourceKind: 'chat', text: '짧은 구절' },
    { id: '3', type: 'selection', selectionKind: 'text', sourceKind: 'document', text: '문서 글' },
  ];
  const m = mount('conversation', attachLog('설명해 줘', quote).rows);
  await m.push();
  const chips = D.byRole(m.root, 'session-chip');
  assert.deepEqual(chips.map((c) => c.attributes['data-kind']), ['selection', 'selection', 'selection']);
  assert.deepEqual(chips.map((c) => c.attributes['data-source']), ['chat', 'chat', undefined]);
  const labels = D.byRole(m.root, 'session-chip-label').map((e) => e.textContent);
  assert.deepEqual(labels, ['답변 인용 · ' + '나'.repeat(40) + '…', '답변 인용 · 짧은 구절', '문서 글']);
  assert.equal(chips[0].attributes.title, '나'.repeat(100) + '\n\n코멘트: 이 부분을 더');
  assert.equal(chips[1].attributes.title, '짧은 구절');
});

test('a message with only attachments shows the chips and no empty bubble', async () => {
  const m = mount('sidepanel', attachLog('', [FILES[1]]).rows);
  await m.push();
  const wrap = D.one(m.root, 'session-user');
  assert.deepEqual(wrap.children.map((c) => c.attributes['data-role']), ['session-chips', 'session-user-actions']); // the chips and the edit icon, no bubble
  assert.equal(D.byRole(m.root, 'session-copy').filter((e) => e.parent.className === 'session-bubble').length, 0);
});

test('user bubble: a folder is its name with the path as tip and no link; a PDF has an icon of its own', async () => {
  const sent = [
    { id: '1', type: 'directory', name: '자료', path: 'D:\\문서\\자료' },
    { id: '2', type: 'file', name: '보고서.pdf', mimeType: 'application/pdf', path: './attachments/보고서.pdf', size: 2048 },
    { id: '3', type: 'file', name: 'REPORT.PDF', mimeType: '', path: './attachments/REPORT.PDF' },
    { id: '4', type: 'file', name: '메모.txt', mimeType: 'text/plain', path: './attachments/메모.txt' },
  ];
  const m = mount('conversation', attachLog('', sent).rows);
  await m.push();
  const chips = D.byRole(m.root, 'session-chip');
  assert.deepEqual(chips.map((c) => c.attributes['data-kind']), ['directory', 'file', 'file', 'file']);
  const icon = (chip) => D.all(chip, (e) => e.className === 'attach-icon')[0].children[0].attributes['data-icon'];
  assert.deepEqual(chips.map(icon), ['folder', 'pdf', 'pdf', 'file'], 'a PDF is one by its type or by its name');
  assert.equal(D.byRole(chips[0], 'session-chip-label')[0].textContent, '자료');
  assert.equal(chips[0].attributes.title, 'D:\\문서\\자료');
  assert.equal(D.byRole(m.root, 'session-chip-link').length, 0, 'neither a folder nor a PDF is a link');
  assert.equal(D.byRole(m.root, 'session-chip-image').length, 0, 'a PDF has no preview');
  // a folder alone is a message: chips and no empty bubble
  assert.deepEqual(D.one(m.root, 'session-user').children.map((c) => c.attributes['data-role']), ['session-chips', 'session-user-actions']);
});

test('steering bubble draws the same chip row', async () => {
  const l = log();
  l.add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r' }, 1000);
  l.add('user', { content: [{ type: 'text', text: '시작' }] }, 1001);
  l.add('steering', { steeringId: 's1', content: '이것도', after: null, attachments: [FILES[1]] }, 1500);
  const m = mount('conversation', l.rows);
  await m.push(l.rows, { status: 'running' });
  const steering = D.one(m.root, 'session-steering');
  assert.equal(D.byRole(steering, 'session-chip').length, 1);
  assert.equal(D.one(steering, 'session-chip-label').textContent, '메모.txt');
});

test('a user message longer than 20 lines is cut with 더 보기 / 접기; 20 lines are not', async () => {
  assert.equal(SV.isLongText(Array(20).fill('줄').join('\n')), false);
  assert.equal(SV.isLongText(Array(21).fill('줄').join('\n')), true);
  assert.equal(SV.isLongText('가'.repeat(80 * 21)), true, 'long wrapped lines count too');
  const long = Array(30).fill('줄').join('\n');
  const m = mount('conversation', attachLog(long).rows);
  await m.push();
  const more = D.one(m.root, 'session-user-more');
  assert.equal(more.textContent, '더 보기');
  assert.match(D.one(m.root, 'session-user-text').className, /is-clamped/);
  await more.click();
  assert.equal(more.textContent, '접기');
  assert.doesNotMatch(D.one(m.root, 'session-user-text').className, /is-clamped/);
  assert.equal(more.attributes['aria-expanded'], 'true');
  await more.click();
  assert.equal(more.textContent, '더 보기');
  const short = mount('conversation', attachLog('짧은 글').rows);
  await short.push();
  assert.equal(D.byRole(short.root, 'session-user-more').length, 0);
});

test('queued list: text then "첨부 N개"; attachments only reads "첨부가 있는 메시지"; plain text stays as it was', async () => {
  const m = mount('conversation', []);
  await m.push([], { status: 'running', queued: [
    { timestamp: 1, text: '글만' },
    { timestamp: 2, text: '글과 파일', attachments: [{ type: 'file', name: 'a' }, { type: 'tab', name: 'b' }] },
    { timestamp: 3, text: '', attachments: [{ type: 'file', name: 'c' }] },
  ] });
  const items = D.byRole(m.root, 'queued-item');
  assert.equal(items.length, 3);
  const shown = (item) => [D.one(item, 'queued-text').textContent, D.one(item, 'queued-attachments').hidden ? null : D.one(item, 'queued-attachments').textContent];
  assert.deepEqual(shown(items[0]), ['글만', null]);
  assert.deepEqual(shown(items[1]), ['글과 파일', ' · 첨부 2개']);
  assert.deepEqual(shown(items[2]), ['첨부가 있는 메시지', null]);
  assert.deepEqual(items.map((item) => D.one(item, 'queued-number').textContent), ['1.', '2.', '3.']);
});

// ---- queued follow-ups: change and take out (docs/CEF_CUTOVER.md 2.2 and 7) ---------------------------------

const queuedOf = (...items) => ({ status: 'running', queued: items });

test('queued item: 고치기 and 빼기 are buttons with a label that names the message, reachable in order', async () => {
  const m = mount('conversation', []);
  await m.push([], queuedOf({ timestamp: 11, text: '첫째' }, { timestamp: 12, text: '', attachments: [{ type: 'file', name: 'a' }] }));
  const [first, second] = D.byRole(m.root, 'queued-item');
  assert.equal(first.attributes['data-timestamp'], '11');
  for (const [item, name] of [[first, '첫째'], [second, '첨부가 있는 메시지']]) {
    const edit = D.one(item, 'queued-edit');
    const remove = D.one(item, 'queued-remove');
    assert.equal(edit.tagName, 'BUTTON'); assert.equal(remove.tagName, 'BUTTON');
    assert.equal(edit.attributes.type, 'button'); assert.equal(remove.attributes.type, 'button');
    assert.equal(edit.textContent, '고치기'); assert.equal(remove.textContent, '빼기');
    assert.equal(edit.attributes['aria-label'], `대기 중인 메시지 고치기: ${name}`);
    assert.equal(remove.attributes['aria-label'], `대기 중인 메시지 빼기: ${name}`);
    assert.equal(edit.disabled, false); assert.equal(remove.disabled, false);
    // The line shows; its editor is closed.
    assert.equal(D.one(item, 'queued-view').hidden, false);
    assert.equal(D.one(item, 'queued-editor').hidden, true);
  }
  // Document order = tab order: text, 고치기, 빼기 of the first item, then the second item.
  const order = D.all(D.one(m.root, 'queued-list'), (el) => ['queued-edit', 'queued-remove'].includes(el.attributes['data-role'])).map((el) => el.attributes['aria-label']);
  assert.deepEqual(order, ['대기 중인 메시지 고치기: 첫째', '대기 중인 메시지 빼기: 첫째', '대기 중인 메시지 고치기: 첨부가 있는 메시지', '대기 중인 메시지 빼기: 첨부가 있는 메시지']);
  assert.equal(D.one(m.root, 'queued-error').hidden, true);
});

test('queued item: 빼기 sends ai_session_queue_remove for the conversation shown; a refusal is shown as the core words it', async () => {
  let refuse = false;
  const m = mount('conversation', [], {}, (cmd) => (cmd.type === 'ai_session_queue_remove' && refuse ? { ok: false, error: '이 대기 메시지는 이미 보냈거나 지워졌거나 바뀌었습니다.', revision: 1 } : undefined));
  await m.push([], queuedOf({ timestamp: 21, text: '첫째' }, { timestamp: 22, text: '둘째' }));
  await D.byRole(m.root, 'queued-remove')[1].click();
  await flush();
  assert.deepEqual(m.api.commands.filter((c) => c.type.startsWith('ai_session_queue')), [{ type: 'ai_session_queue_remove', timestamp: 22, conversation_id: 'c1' }]);
  assert.equal(D.one(m.root, 'queued-error').hidden, true);
  // The core's state takes the item out; the other keeps its number one.
  await m.push([], queuedOf({ timestamp: 21, text: '첫째' }));
  assert.deepEqual(D.byRole(m.root, 'queued-text').map((el) => el.textContent), ['첫째']);
  // Sent meanwhile: the conflict text of the core appears as an alert.
  refuse = true;
  await D.one(m.root, 'queued-remove').click();
  await flush();
  const error = D.one(m.root, 'queued-error');
  assert.equal(error.hidden, false);
  assert.equal(error.attributes.role, 'alert');
  assert.equal(error.textContent, '이 대기 메시지는 이미 보냈거나 지워졌거나 바뀌었습니다.');
  // The buttons work again, and the error goes with the last item.
  assert.equal(D.one(m.root, 'queued-remove').disabled, false);
  await m.push([], { status: 'running', queued: [] });
  assert.equal(D.one(m.root, 'queued-error').hidden, true);
});

test('queued item: 고치기 opens a text field with the text; Enter or 저장 sends ai_session_queue_update, Escape or 취소 closes it', async () => {
  const m = mount('conversation', []);
  await m.push([], queuedOf({ timestamp: 31, text: '고칠 글', attachments: [{ type: 'file', name: 'a' }] }, { timestamp: 32, text: '다른 글' }));
  const item = () => D.byRole(m.root, 'queued-item')[0];
  await D.one(item(), 'queued-edit').click();
  const input = D.one(item(), 'queued-edit-text');
  assert.equal(input.tagName, 'INPUT');
  assert.equal(input.attributes['aria-label'], '대기 중인 메시지 고치기');
  assert.equal(input.value, '고칠 글');
  assert.equal(D.one(item(), 'queued-view').hidden, true);
  assert.equal(D.one(item(), 'queued-editor').hidden, false);
  assert.equal(D.one(item(), 'queued-edit-save').textContent, '저장');
  assert.equal(D.one(item(), 'queued-edit-cancel').textContent, '취소');
  // The other item is untouched, and the editor survives a state push (a streaming answer pushes many).
  input.value = '  고친 글  ';
  await m.push([], queuedOf({ timestamp: 31, text: '고칠 글', attachments: [{ type: 'file', name: 'a' }] }, { timestamp: 32, text: '다른 글' }));
  assert.equal(D.one(item(), 'queued-edit-text'), input);
  assert.equal(input.value, '  고친 글  ');
  assert.equal(D.one(D.byRole(m.root, 'queued-item')[1], 'queued-editor').hidden, true);

  // An IME keystroke is not a save; Enter is.
  await input.fire('keydown', { key: 'Enter', isComposing: true });
  assert.equal(m.api.commands.filter((c) => c.type === 'ai_session_queue_update').length, 0);
  await input.fire('keydown', { key: 'Enter' });
  await flush();
  assert.deepEqual(m.api.commands.filter((c) => c.type === 'ai_session_queue_update'), [{ type: 'ai_session_queue_update', timestamp: 31, text: '고친 글', conversation_id: 'c1' }]);
  assert.equal(D.one(item(), 'queued-editor').hidden, true);
  assert.equal(D.one(item(), 'queued-view').hidden, false);

  // Escape and 취소 close without a command.
  await D.one(item(), 'queued-edit').click();
  await D.one(item(), 'queued-edit-text').fire('keydown', { key: 'Escape' });
  assert.equal(D.one(item(), 'queued-editor').hidden, true);
  await D.one(item(), 'queued-edit').click();
  await D.one(item(), 'queued-edit-cancel').click();
  assert.equal(D.one(item(), 'queued-editor').hidden, true);
  assert.equal(m.api.commands.filter((c) => c.type === 'ai_session_queue_update').length, 1);
  // 저장 does what Enter does.
  await D.one(item(), 'queued-edit').click();
  D.one(item(), 'queued-edit-text').value = '또 고친 글';
  await D.one(item(), 'queued-edit-save').click();
  await flush();
  assert.equal(m.api.commands.filter((c) => c.type === 'ai_session_queue_update')[1].text, '또 고친 글');
});

test('queued item: an empty text is refused before it is sent; a refused save keeps the editor open with the reason', async () => {
  const m = mount('conversation', [], {}, (cmd) => (cmd.type === 'ai_session_queue_update' ? { ok: false, error: '「/없는스킬」 스킬이 없습니다.', revision: 1 } : undefined));
  await m.push([], queuedOf({ timestamp: 41, text: '', attachments: [{ type: 'file', name: 'a' }] }));
  await D.one(m.root, 'queued-edit').click();
  const input = D.one(m.root, 'queued-edit-text');
  assert.equal(input.value, '', 'a message with attachments only starts with an empty field');
  await D.one(m.root, 'queued-edit-save').click();
  await flush();
  assert.equal(m.api.commands.filter((c) => c.type === 'ai_session_queue_update').length, 0);
  assert.equal(D.one(m.root, 'queued-error').textContent, '메시지를 입력하세요.');
  input.value = '/없는스킬';
  await D.one(m.root, 'queued-edit-save').click();
  await flush();
  assert.equal(D.one(m.root, 'queued-error').textContent, '「/없는스킬」 스킬이 없습니다.');
  assert.equal(D.one(m.root, 'queued-editor').hidden, false);
  assert.equal(input.value, '/없는스킬');
  // 취소 clears the reason with the editor.
  await D.one(m.root, 'queued-edit-cancel').click();
  assert.equal(D.one(m.root, 'queued-error').hidden, true);
});

test('queued item: while a change is on its way the other buttons wait', async () => {
  let release;
  const m = mount('conversation', [], {}, (cmd) => (cmd.type === 'ai_session_queue_remove' ? new Promise((resolve) => { release = () => resolve({ ok: true, revision: 1 }); }) : undefined));
  await m.push([], queuedOf({ timestamp: 51, text: '첫째' }, { timestamp: 52, text: '둘째' }));
  const removes = D.byRole(m.root, 'queued-remove');
  const pending = removes[0].click();
  await flush();
  assert.deepEqual([...D.byRole(m.root, 'queued-remove'), ...D.byRole(m.root, 'queued-edit')].map((b) => b.disabled), [true, true, true, true]);
  await removes[1].click();
  await flush();
  assert.equal(m.api.commands.filter((c) => c.type === 'ai_session_queue_remove').length, 1, 'the second click waits');
  release();
  await pending; await flush();
  assert.deepEqual(D.byRole(m.root, 'queued-remove').map((b) => b.disabled), [false, false]);
});

test('v1 composer: "/" opens no skill menu (the new runtime reads skills itself); the text goes out as typed', async () => {
  const skills = { items: [
    { name: '요약', title: '요약', description: '', instructions: 'x', argument_hint: '[글]', enabled: true, origin: 'builtin' },
    { name: '번역', title: '번역', description: '', instructions: 'x', argument_hint: '', enabled: true, origin: 'builtin' },
  ] };
  const m = mount('conversation', []);
  const push = async (over = {}) => { const ai = v1Ai([], over); ai.skills = skills; ai.agent_settings = { default_permission_mode: 'guard' }; m.api.push(ai); await flush(); };
  await push();
  const input = D.one(m.root, 'prompt');
  const menu = D.one(m.root, 'skill-menu');
  input.value = '/'; input.selectionStart = 1;
  await input.fire('focus');
  await input.fire('input');
  assert.equal(menu.hidden, true);
  assert.deepEqual(D.byRole(menu, 'skill-option'), []);
  input.value = '/번'; input.selectionStart = 2;
  await input.fire('input');
  assert.equal(menu.hidden, true);
  // Enter sends what was typed: nothing is picked from a menu.
  await input.fire('keydown', { key: 'Enter' });
  await flush();
  assert.equal(m.api.commands.find((c) => c.type === 'ai_send').prompt, '/번');
  // The same text in a conversation of the old structure still opens the menu.
  const old = mount('conversation', []);
  const oldAi = D.sampleAi({ skills });
  old.api.push(oldAi); await flush();
  const oldInput = D.one(old.root, 'prompt');
  oldInput.value = '/'; oldInput.selectionStart = 1;
  await oldInput.fire('focus');
  await oldInput.fire('input');
  assert.equal(D.one(old.root, 'skill-menu').hidden, false);
});

// ---- R5B: files of the session, the card of what a turn made, citations (docs/CEF_R5B_OUTPUTS.md) -----

const SFILE = 'https://naru-api.localhost/v1/session-file?conversation=c1&path=';

// The page's own view with a clipboard that records, over a core that answers `extra` first.
async function mountView(rows, over = {}, extra = () => undefined) {
  const clip = [];
  const doc = D.makeDoc();
  const api = D.fakeApi((cmd) => {
    const custom = extra(cmd);
    if (custom !== undefined) return custom;
    if (cmd.type === 'ai_session_rows') return { ok: true, rows, more: false };
    return { ok: true };
  });
  const ctrl = V.createController({ api });
  const view = SV.createSessionView(doc, ctrl, { win: D.fakeWin(), clipboard: { writeText: async (t) => { clip.push(t); } } });
  doc.app.appendChild(view.el);
  view.render({ ai: V.normalizeAi(v1Ai(rows, over)) });
  await flush();
  return { doc, api, view, clip, root: doc.app };
}

// A finished turn: files written (or edited) by the given calls, then the answer.
function madeLog(calls, answer) {
  const l = log();
  l.start(); l.user('만들어 줘');
  l.asst(calls.map(([id, name]) => call(id, name, { file_path: 'x' })), 'toolUse');
  for (const [id, name, files, extra] of calls) l.add('toolResult', { toolCallId: id, toolName: name, content: [{ type: 'text', text: 'ok' }], details: files ? { filesChanged: files } : {}, isError: false, ...(extra || {}) });
  l.asst([text(answer)]); l.ev('end');
  return l;
}

test('sessionFilePath: below artifacts/ (not tab-previews) and, for images, tmp/; nothing else', () => {
  const ok = (src, image) => SV.sessionFilePath(src, image ? { image: true } : {});
  assert.equal(ok('artifacts/a.md'), 'artifacts/a.md');
  assert.equal(ok('./artifacts/sub/한글 파일.md'), 'artifacts/sub/한글 파일.md');
  assert.equal(ok('artifacts/a.PNG', true), 'artifacts/a.PNG');
  assert.equal(ok('tmp/shot.png', true), 'tmp/shot.png');
  assert.equal(ok('tmp/shot.png'), null); // tmp is for images
  assert.equal(ok('tmp/note.txt', true), null);
  assert.equal(ok('artifacts/a.txt', true), null); // an image must be an image
  for (const bad of [
    'artifacts/tab-previews/a.png', 'artifacts/Tab-Previews/a.png', 'attachments/a.png', 'session.json', 'artifacts', 'artifacts/', 'a.png',
    '../artifacts/a.png', 'artifacts/../a.png', 'artifacts/../../a.png', 'artifacts/./a.png', 'artifacts//a.png', './/artifacts/a.png', '././artifacts/a.png',
    '/artifacts/a.png', '//host/artifacts/a.png', 'C:/artifacts/a.png', 'C:\\artifacts\\a.png', 'artifacts\\a.png', 'artifacts/a\\..\\b.png',
    'https://example.com/artifacts/a.png', 'file:///artifacts/a.png', 'data:image/png;base64,AAAA', 'javascript:alert(1)', 'artifacts/a.png?x=1', 'artifacts/a.png#top',
    'artifacts/a\u0000.png', 'artifacts/a\n.png', 'artifacts/dir./a.png', 'artifacts/a.png.', 'Artifacts/a.png', '', ' ', null, undefined, 5,
  ]) {
    assert.equal(SV.sessionFilePath(bad, { image: true }), null, String(bad));
    assert.equal(SV.sessionFilePath(bad), null, String(bad));
  }
  assert.equal(SV.sessionFilePath('artifacts/' + 'a'.repeat(400)), null);
});

test('an answer shows its session images and links: one picture, a strip, downloads, and nothing from outside', async () => {
  const l = madeLog([['w', 'write_file', ['artifacts/notes-1.md']]], [
    '파일을 만들었습니다.', '',
    '![차트](artifacts/chart.png)', '',
    '![하나](artifacts/a.png)', '![둘](tmp/b.png)', '![밖](https://evil.example/x.png)', '',
    '![하나](artifacts/a.png)', '![둘](tmp/b.png)', '',
    '[notes-1.md](artifacts/notes-1.md) [그림](artifacts/chart.png) [임시](tmp/x.md) [나가기](../x.md) [원격](https://example.com/p)',
  ].join('\n'));
  const m = await mountView(l.rows);
  const answer = D.one(m.root, 'session-answer-text');
  const singles = D.byRole(answer, 'md-image-single');
  assert.equal(singles.length, 1);
  assert.equal(D.byRole(singles[0], 'md-image')[0].attributes.src, `${SFILE}artifacts/chart.png`);
  const strips = D.byRole(answer, 'md-image-strip');
  assert.equal(strips.length, 2); // the first one has a remote picture among its lines: that one stays text
  assert.equal(strips[1].attributes['aria-label'], '만든 이미지');
  assert.deepEqual(D.byRole(strips[1], 'md-image').map((e) => e.attributes.src), [`${SFILE}artifacts/a.png`, `${SFILE}tmp/b.png`]);
  assert.equal(D.byRole(strips[0], 'md-image').length, 2);
  assert.equal(D.byRole(answer, 'md-image').some((e) => /evil/.test(e.attributes.src)), false);
  assert.ok(D.text(answer).includes('밖 (https://evil.example/x.png)'));
  // clicking a picture opens the file in a new tab
  const pic = D.byRole(singles[0], 'md-image-link')[0];
  assert.equal(pic.attributes.target, '_blank');
  assert.equal(pic.attributes.href, `${SFILE}artifacts/chart.png`);
  // links: a non-image is a download, an image opens in a tab, the rest is not a session file
  const links = D.byRole(answer, 'md-file-link');
  assert.deepEqual(links.map((a) => [a.attributes['data-kind'], a.attributes.href, a.attributes.download, a.attributes.target]), [
    ['download', `${SFILE}artifacts/notes-1.md`, 'notes-1.md', undefined],
    ['image', `${SFILE}artifacts/chart.png`, undefined, '_blank'],
  ]);
  const other = D.all(answer, (e) => e.tagName === 'A' && e.attributes['data-role'] === undefined);
  assert.deepEqual(other.map((a) => a.attributes.href), ['https://example.com/p']);
  // an image that cannot be loaded becomes a link with its name
  D.byRole(singles[0], 'md-image')[0].fire('error');
  assert.equal(D.one(answer, 'md-image-failed').textContent, '차트');
});

test('file card: one new file is "만든 파일" with a preview for an image; the card sits under the answer, above the meta line', async () => {
  const l = madeLog([['w', 'write_file', ['artifacts/chart.png']]], '그렸어요');
  const m = await mountView(l.rows);
  const card = D.one(m.root, 'file-card');
  assert.equal(card.attributes['data-kind'], 'created');
  assert.equal(D.one(card, 'file-card-title').textContent, '만든 파일');
  const row = D.one(card, 'file-row');
  assert.equal(row.attributes['data-created'], 'true');
  assert.equal(D.one(row, 'file-name').textContent, 'chart.png');
  assert.equal(D.byRole(row, 'file-mark').length, 0);
  assert.equal(D.one(row, 'file-thumb').attributes.src, `${SFILE}artifacts/chart.png`);
  const open = D.one(row, 'file-open');
  assert.equal(open.attributes.href, `${SFILE}artifacts/chart.png`);
  assert.equal(open.attributes.target, '_blank');
  const answer = D.one(m.root, 'session-answer');
  assert.deepEqual(answer.children.map((e) => e.attributes['data-role']), ['session-answer-text', 'file-card', 'session-answer-meta']);
  // a picture that cannot be loaded leaves the icon
  D.one(row, 'file-thumb').fire('error');
  assert.equal(D.byRole(row, 'file-thumb').length, 0);
  // any other file: an icon, and a download
  const t = madeLog([['w', 'write_file', ['artifacts/notes/한글 메모.md']]], '썼어요');
  const n = await mountView(t.rows);
  const nrow = D.one(n.root, 'file-row');
  assert.equal(D.byRole(nrow, 'file-thumb').length, 0);
  assert.equal(D.one(nrow, 'file-open').attributes.download, '한글 메모.md');
  assert.equal(D.one(nrow, 'file-open').attributes.target, undefined);
  assert.equal(D.one(nrow, 'file-open').attributes.href, `${SFILE}artifacts/notes/%ED%95%9C%EA%B8%80%20%EB%A9%94%EB%AA%A8.md`);
});

test('file card: several files or an edited one make the list "파일 N개 변경" with made and changed marks, each path once', async () => {
  const l = madeLog([
    ['a', 'write_file', ['artifacts/a.md']],
    ['b', 'edit_file', ['artifacts/b.md']],
    ['c', 'edit_file', ['artifacts/a.md']],
    ['d', 'write_file', ['artifacts/failed.md'], { isError: true }],
  ], '끝');
  const m = await mountView(l.rows);
  const card = D.one(m.root, 'file-card');
  assert.equal(card.attributes['data-kind'], 'changed');
  assert.equal(D.one(card, 'file-card-title').textContent, '파일 2개 변경');
  const rows = D.byRole(card, 'file-row');
  assert.deepEqual(rows.map((r) => D.one(r, 'file-name').textContent), ['a.md', 'b.md']);
  assert.deepEqual(rows.map((r) => D.one(r, 'file-mark').textContent), ['새 파일', '수정됨']);
  assert.deepEqual(rows.map((r) => r.attributes['data-created']), ['true', 'false']);
  // one edited file: still a list, of one
  const e = madeLog([['a', 'edit_file', ['artifacts/a.md']]], '고쳤어요');
  const one = await mountView(e.rows);
  assert.equal(D.one(one.root, 'file-card-title').textContent, '파일 1개 변경');
  assert.equal(D.one(one.root, 'file-card').attributes['data-kind'], 'changed');
  // nothing made (read only, failures, files outside the session folder): no card
  const none = madeLog([['a', 'write_file', null], ['b', 'edit_file', ['artifacts/x.md'], { isError: true }]], '못 했어요');
  assert.equal(D.byRole((await mountView(none.rows)).root, 'file-card').length, 0);
});

test('file card: makes a neutral label for an observed new file and marks edited files', async () => {
  const l = log();
  l.start(); l.user('하나');
  const answer = l.asst([text('첫 답')]);
  l.add('turn-artifacts', { answerRowId: answer.id, answerAt: answer.timestamp, files: [{ path: 'artifacts/new #1.txt', created: true }] });
  l.user('둘');
  const second = l.asst([text('둘째 답')]);
  l.add('turn-artifacts', { answerRowId: second.id, answerAt: second.timestamp, files: [{ path: 'artifacts/edited.txt', created: false }] });
  l.ev('end');
  const m = await mountView(l.rows);
  const [created, edited] = D.byRole(m.root, 'file-card');
  assert.equal(D.one(created, 'file-card-title').textContent, '새 파일');
  assert.equal(D.one(created, 'file-open').attributes.href, `${SFILE}artifacts/new%20%231.txt`);
  assert.equal(D.one(edited, 'file-card-title').textContent, '파일 1개 변경');
  assert.equal(D.one(edited, 'file-mark').textContent, '수정됨');
});

test('file card: discloses when the observed list reaches the 200-file display limit', async () => {
  const l = log();
  l.start(); l.user('만들어 줘');
  const answer = l.asst([text('끝')]);
  const changes = Array.from({ length: 201 }, (_, index) => ({ path: `artifacts/${index}.txt`, created: true }));
  l.add('turn-artifacts', { answerRowId: answer.id, answerAt: answer.timestamp, files: changes.slice(0, 200) });
  l.ev('end');
  const m = await mountView(l.rows);
  assert.equal(D.byRole(m.root, 'file-row').length, 200);
  assert.match(D.one(m.root, 'file-card-limit').textContent, /표시 한도\(200개\).*대화 파일/);
});

test('file card: not while the turn runs', async () => {
  const l = log();
  l.start(); l.user('만들어');
  l.asst([call('w', 'write_file', { file_path: 'x' })], 'toolUse');
  l.add('toolResult', { toolCallId: 'w', toolName: 'write_file', content: [{ type: 'text', text: 'ok' }], details: { filesChanged: ['artifacts/a.md'] }, isError: false });
  l.asst([text('쓰는 중')], 'stop');
  const running = await mountView(l.rows, { status: 'running' });
  assert.equal(D.byRole(running.root, 'file-card').length, 0);
  l.ev('end');
  const done = await mountView(l.rows);
  assert.equal(D.byRole(done.root, 'file-card').length, 1);
});

test('image preview: menu entry only for session images; one passive img, replaced by the next, closed by button and Escape with focus back', async () => {
  const l = madeLog([['a', 'write_file', ['artifacts/그림 #1.png']], ['b', 'write_file', ['artifacts/b.webp']], ['c', 'write_file', ['artifacts/c.md']], ['d', 'write_file', ['artifacts/d.svg']]], '끝');
  const m = await mountView(l.rows);
  const rows = D.byRole(m.root, 'file-row');
  const menuOf = async (row) => { await D.one(row, 'file-menu-button').click(); return D.byRole(row, 'file-menu-image-preview'); };
  assert.equal((await menuOf(rows[2])).length, 0); // not an image
  assert.equal((await menuOf(rows[3])).length, 0); // svg is active content
  const first = await menuOf(rows[0]);
  assert.deepEqual(first.map((e) => D.text(e)), ['이미지 미리보기']);
  assert.equal(D.byRole(m.root, 'image-preview').length, 0); // manual only
  await first[0].click();
  let pane = D.one(m.root, 'image-preview');
  let img = D.one(pane, 'image-preview-img');
  assert.equal(img.tagName, 'IMG');
  assert.equal(img.attributes.src, SFILE + 'artifacts/' + encodeURIComponent('그림 #1.png'));
  assert.equal(img.attributes.alt, '그림 #1.png');
  assert.equal(D.text(D.one(pane, 'image-preview-title')), '그림 #1.png');
  assert.equal(D.one(pane, 'image-preview-note').textContent, '불러오는 중…');
  assert.equal(D.byRole(m.root, 'file-open').length, 4); // download/link actions stay
  await img.fire('load');
  assert.equal(img.hidden, false);
  assert.equal(D.one(pane, 'image-preview-note').hidden, true);
  // another image replaces it: one pane, the new path
  await menuOf(rows[1]);
  await D.one(rows[1], 'file-menu-image-preview').click();
  assert.equal(D.byRole(m.root, 'image-preview').length, 1);
  pane = D.one(m.root, 'image-preview');
  assert.equal(pane.attributes['data-path'], 'artifacts/b.webp');
  await img.fire('load'); // the stale img is not the pane's: nothing happens
  img = D.one(pane, 'image-preview-img');
  await img.fire('error');
  assert.equal(img.hidden, true);
  assert.equal(D.one(pane, 'image-preview-note').textContent, '이미지를 불러오지 못했습니다.');
  // Return to the last image the user chose.
  await pane.fire('keydown', { key: 'Escape' });
  assert.equal(D.byRole(m.root, 'image-preview').length, 0);
  assert.equal(m.doc.activeElement, D.one(rows[1], 'file-menu-button'));
  // the close button does the same
  await menuOf(rows[0]);
  await D.one(rows[0], 'file-menu-image-preview').click();
  await D.one(m.root, 'image-preview-close').click();
  assert.equal(D.byRole(m.root, 'image-preview').length, 0);
});

test('image preview: a conversation switch or destroy removes the pane and stale handlers do nothing', async () => {
  const l = madeLog([['a', 'write_file', ['artifacts/a.png']]], '끝');
  const m = await mountView(l.rows);
  const row = D.one(m.root, 'file-row');
  await D.one(row, 'file-menu-button').click();
  await D.one(row, 'file-menu-image-preview').click();
  const img = D.one(m.root, 'image-preview-img');
  const other = V.normalizeAi(v1Ai(l.rows));
  other.workspace.active_id = 'c2';
  m.view.render({ ai: other });
  await flush();
  assert.equal(D.byRole(m.root, 'image-preview').length, 0);
  await img.fire('load'); // stale: no throw, nothing shown
  assert.equal(img.hidden, true);
  m.view.render({ ai: V.normalizeAi(v1Ai(l.rows)) });
  await flush();
  const row2 = D.one(m.root, 'file-row');
  await D.one(row2, 'file-menu-button').click();
  await D.one(row2, 'file-menu-image-preview').click();
  assert.equal(D.byRole(m.root, 'image-preview').length, 1);
  m.view.destroy();
  assert.equal(D.byRole(m.root, 'image-preview').length, 0);
});

test('file menu: "경로 복사" copies the path relative to the session folder, "폴더에서 보기" asks the core and shows a refusal', async () => {
  const l = madeLog([['a', 'write_file', ['artifacts/sub/a.md']], ['b', 'write_file', ['artifacts/b.md']]], '끝');
  let reply = { ok: true };
  const m = await mountView(l.rows, {}, (cmd) => (cmd.type === 'ai_session_reveal' ? reply : undefined));
  const rows = D.byRole(m.root, 'file-row');
  const button = D.one(rows[0], 'file-menu-button');
  assert.equal(button.tagName, 'BUTTON');
  assert.equal(button.attributes['aria-label'], 'a.md 메뉴');
  await button.click();
  const menu = D.one(rows[0], 'file-menu');
  assert.equal(menu.hidden, false);
  assert.deepEqual(D.byRole(menu, 'file-menu-copy').map((e) => D.text(e)), ['경로 복사']);
  assert.deepEqual(D.byRole(menu, 'file-menu-reveal').map((e) => D.text(e)), ['폴더에서 보기']);
  const status = D.one(m.root, 'file-status');
  assert.equal(status.hidden, true);
  await D.one(rows[0], 'file-menu-copy').click();
  assert.deepEqual(m.clip, ['artifacts/sub/a.md']);
  assert.equal(status.hidden, false);
  assert.equal(status.textContent, '경로를 복사했습니다.');
  // the other row's menu has its own path
  await D.one(rows[1], 'file-menu-button').click();
  await D.one(rows[1], 'file-menu-copy').click();
  assert.deepEqual(m.clip, ['artifacts/sub/a.md', 'artifacts/b.md']);
  // reveal: the command carries the conversation and the relative path
  await D.one(rows[0], 'file-menu-button').click();
  await D.one(rows[0], 'file-menu-reveal').click();
  assert.deepEqual(m.api.commands.filter((c) => c.type === 'ai_session_reveal'), [{ type: 'ai_session_reveal', conversation_id: 'c1', path: 'artifacts/sub/a.md' }]);
  assert.equal(status.hidden, true);
  reply = { ok: false, error: '이 대화의 파일을 찾을 수 없습니다.' };
  await D.one(rows[0], 'file-menu-button').click();
  await D.one(rows[0], 'file-menu-reveal').click();
  assert.equal(status.hidden, false);
  assert.equal(status.textContent, '이 대화의 파일을 찾을 수 없습니다.');
  reply = { ok: false };
  await D.one(rows[0], 'file-menu-button').click();
  await D.one(rows[0], 'file-menu-reveal').click();
  assert.equal(status.textContent, '폴더를 열지 못했습니다.');
});

test('file menu: "파일 복사" asks the core for an artifacts/ file of the shown conversation only, shows the result, never touches the page clipboard', async () => {
  const name = '결과 #1, 최종.md';
  const l = madeLog([['a', 'write_file', [`artifacts/보고서/${name}`]], ['b', 'write_file', ['tmp/shot.png']]], '끝');
  let reply = { ok: true };
  const m = await mountView(l.rows, {}, (cmd) => (cmd.type === 'ai_session_copy_file' ? reply : undefined));
  const rows = D.byRole(m.root, 'file-row');
  const copies = () => m.api.commands.filter((c) => c.type === 'ai_session_copy_file');
  await D.one(rows[0], 'file-menu-button').click();
  const menu = D.one(rows[0], 'file-menu');
  const item = D.one(menu, 'file-menu-copy-file');
  assert.equal(D.text(item), '파일 복사');
  assert.equal(item.attributes.role, 'menuitem');
  // "경로 복사" stays, after "파일 복사".
  const labels = D.byRole(menu, 'file-menu-copy-file').concat(D.byRole(menu, 'file-menu-copy')).map((e) => D.text(e));
  assert.deepEqual(labels, ['파일 복사', '경로 복사']);
  assert.equal(copies().length, 0); // nothing before a click
  const status = D.one(m.root, 'file-status');
  await item.click();
  await flush();
  assert.deepEqual(copies(), [{ type: 'ai_session_copy_file', conversation_id: 'c1', path: `artifacts/보고서/${name}` }]);
  assert.deepEqual(m.clip, []); // the page clipboard is not used
  assert.equal(status.hidden, false);
  assert.equal(status.textContent, '파일을 복사했습니다.');
  // A refusal of the core is shown as it is; without a sentence, a fallback.
  reply = { ok: false, error: '복사할 파일을 찾을 수 없습니다.' };
  await D.one(rows[0], 'file-menu-button').click();
  await D.one(rows[0], 'file-menu-copy-file').click();
  await flush();
  assert.equal(status.textContent, '복사할 파일을 찾을 수 없습니다.');
  reply = { ok: false };
  await D.one(rows[0], 'file-menu-button').click();
  await D.one(rows[0], 'file-menu-copy-file').click();
  await flush();
  assert.equal(status.textContent, '파일을 복사하지 못했습니다.');
  assert.equal(copies().length, 3);
  // Not offered for a file outside artifacts/.
  await D.one(rows[1], 'file-menu-button').click();
  assert.equal(D.byRole(rows[1], 'file-menu-copy-file').length, 0);
  assert.equal(D.byRole(rows[1], 'file-menu-copy').length, 1);
  await D.one(rows[1], 'file-menu-button').click();
  // After a switch to another conversation, the old card's item asks nothing.
  await D.one(rows[0], 'file-menu-button').click();
  const stale = D.one(rows[0], 'file-menu-copy-file');
  const other = V.normalizeAi(v1Ai(l.rows));
  other.workspace.active_id = 'c2';
  m.view.render({ ai: other });
  await flush();
  await stale.click();
  await flush();
  assert.equal(copies().length, 3);
});

test('file menu opens the Windows app chooser only for an explicit selection on the current artifact', async () => {
  const path = 'artifacts/보고서/회의 최종.HWP';
  const l = madeLog([['a', 'write_file', [path, 'artifacts/file.cmd', 'artifacts/.txt', 'tmp/chart.png']]], '끝');
  let finish;
  const m = await mountView(l.rows, {}, cmd => cmd.type === 'ai_session_open_with' ? new Promise(resolve => { finish = resolve; }) : undefined);
  const rowFor = path => D.byRole(m.root, 'file-row').find(row => row.getAttribute('data-path') === path);
  const row = rowFor(path);
  const requests = () => m.api.commands.filter(cmd => cmd.type === 'ai_session_open_with');
  const item = D.one(row, 'file-menu-open-with');
  const status = D.one(m.root, 'file-status');
  const event = await row.fire('contextmenu');
  assert.equal(event.prevented, true);
  assert.equal(D.one(row, 'file-menu-button').getAttribute('aria-expanded'), 'true');
  assert.equal(D.text(item), '다른 앱으로 열기…');
  assert.deepEqual(requests(), []);
  await item.click();
  await D.one(row, 'file-menu-button').click();
  await item.click();
  assert.deepEqual(requests(), [{ type: 'ai_session_open_with', conversation_id: 'c1', path }]);
  finish({ ok: false, error: '앱 선택 창을 열지 못했습니다.' });
  await flush();
  assert.equal(status.textContent, '앱 선택 창을 열지 못했습니다.');
  assert.equal(status.hidden, false);
  await D.one(row, 'file-menu-button').click();
  await item.click();
  finish({ ok: true }); // Closing the chooser also succeeds.
  await flush();
  assert.equal(status.hidden, true);
  for (const file of ['artifacts/file.cmd', 'artifacts/.txt', 'tmp/chart.png']) {
    assert.equal(D.byRole(rowFor(file), 'file-menu-open-with').length, 0, file);
  }
  const other = V.normalizeAi(v1Ai(l.rows));
  other.workspace.active_id = 'c2';
  m.view.render({ ai: other });
  await flush();
  await item.click();
  assert.equal(requests().length, 2);
});

// A conversation that fetched two pages and cites them.
function citeLog(answer, sources = [{ id: 's1', url: 'https://www.example.com/a', title: '예시 문서' }, { id: 's2', url: 'https://docs.example.org/b', title: '' }, { id: 's3', url: 'javascript:alert(1)', title: '위험' }]) {
  const l = log();
  l.start(); l.user('읽어 줘');
  l.asst([call('f', 'webfetch', { url: 'https://www.example.com/a' })], 'toolUse');
  l.add('toolResult', { toolCallId: 'f', toolName: 'webfetch', content: [{ type: 'text', text: 'x' }], details: { sources }, isError: false });
  l.asst([text(answer)]); l.ev('end');
  return l;
}

test('citation badge: the domain of the first known source without www., +N for more, unknown ids ignored, none known -> no badge', async () => {
  const l = citeLog('<citation refs="s1">첫째 문장</citation> 그리고 <citation refs="zz,s2,s1">둘째 문장</citation> <citation refs="zz">셋째</citation> <citation refs="s3">넷째</citation> 끝.');
  const m = await mountView(l.rows);
  const answer = D.one(m.root, 'session-answer-text');
  const badges = D.byRole(answer, 'citation-badge');
  assert.deepEqual(badges.map((b) => b.textContent), ['example.com', 'docs.example.org +1']);
  assert.equal(badges[0].tagName, 'BUTTON');
  assert.equal(badges[0].attributes['aria-expanded'], 'false');
  assert.ok(D.text(answer).includes('셋째') && D.text(answer).includes('넷째'));
  assert.equal(D.byRole(answer, 'citation').length, 2);
  // the page text never turned into markup
  assert.equal(D.all(answer, (e) => e.tagName === 'SCRIPT').length, 0);
});

test('citation card: opens from the badge, shows title and address, steps through the sources, opens the source in a new tab, closes', async () => {
  const l = citeLog('<citation refs="s1,s2">문장</citation>');
  const m = await mountView(l.rows);
  const answer = D.one(m.root, 'session-answer-text');
  const badge = D.one(answer, 'citation-badge');
  const card = D.one(answer, 'citation-card');
  assert.equal(card.hidden, true);
  await badge.click();
  assert.equal(card.hidden, false);
  assert.equal(badge.attributes['aria-expanded'], 'true');
  assert.equal(D.one(card, 'citation-title').textContent, '예시 문서');
  assert.equal(D.one(card, 'citation-url').textContent, 'https://www.example.com/a');
  const link = D.one(card, 'citation-open');
  assert.equal(link.tagName, 'A');
  assert.equal(link.attributes.href, 'https://www.example.com/a');
  assert.equal(link.attributes.target, '_blank');
  assert.equal(link.attributes.rel, 'noopener noreferrer');
  assert.equal(D.one(card, 'citation-count').textContent, '1/2');
  assert.equal(D.one(card, 'citation-next').attributes['aria-label'], '다음 출처');
  assert.equal(D.one(card, 'citation-prev').attributes['aria-label'], '이전 출처');
  await D.one(card, 'citation-next').click();
  assert.equal(D.one(card, 'citation-title').textContent, 'docs.example.org'); // no title: the domain
  assert.equal(link.attributes.href, 'https://docs.example.org/b');
  assert.equal(D.one(card, 'citation-count').textContent, '2/2');
  await D.one(card, 'citation-next').click();
  assert.equal(D.one(card, 'citation-url').textContent, 'https://www.example.com/a');
  await D.one(card, 'citation-prev').click();
  assert.equal(D.one(card, 'citation-url').textContent, 'https://docs.example.org/b');
  // the badge toggles, Escape and a press elsewhere close
  await badge.click();
  assert.equal(card.hidden, true);
  await badge.click();
  await card.fire('keydown', { key: 'Escape' });
  assert.equal(card.hidden, true);
  await badge.click();
  await m.doc.fire('pointerdown', { target: m.root });
  assert.equal(card.hidden, true);
  await badge.click();
  await m.doc.fire('pointerdown', { target: card });
  assert.equal(card.hidden, false);
});

test('citation card: one source has no arrows; a single card is open at a time', async () => {
  const l = citeLog('<citation refs="s1">하나</citation> <citation refs="s2">둘</citation>');
  const m = await mountView(l.rows);
  const answer = D.one(m.root, 'session-answer-text');
  const [a, b] = D.byRole(answer, 'citation-badge');
  const [cardA, cardB] = D.byRole(answer, 'citation-card');
  assert.equal(D.byRole(cardA, 'citation-next').length, 0);
  assert.equal(D.byRole(cardA, 'citation-prev').length, 0);
  await a.click();
  await b.click();
  assert.equal(cardA.hidden, true);
  assert.equal(cardB.hidden, false);
});

test('a citation of a source that was never fetched shows only its sentence; the same id fetched shows a badge', async () => {
  const l = citeLog('<citation refs="s9">나중에 알려진 출처</citation>');
  const m = await mountView(l.rows);
  assert.equal(D.byRole(m.root, 'citation-badge').length, 0);
  assert.ok(D.text(D.one(m.root, 'session-answer-text')).includes('나중에 알려진 출처'));
  const before = citeLog('<citation refs="s9">나중에 알려진 출처</citation>', [{ id: 's9', url: 'https://late.example/x', title: '늦은 출처' }]);
  const n = await mountView(before.rows);
  assert.deepEqual(D.byRole(n.root, 'citation-badge').map((b) => b.textContent), ['late.example']);
});

test('copying an answer turns a citation into [sentence](address of the first known source); other text is as it was', async () => {
  const l = citeLog('앞 <citation refs="zz,s2,s1">인용 문장</citation> 뒤 <citation refs="zz">모르는 출처</citation>.');
  const m = await mountView(l.rows);
  const copy = D.one(D.one(m.root, 'session-answer-meta'), 'session-copy');
  await copy.click();
  assert.deepEqual(m.clip, ['앞 [인용 문장](https://docs.example.org/b) 뒤 모르는 출처.']);
  const plain = await mountView(finishedLog().rows);
  await D.one(D.one(plain.root, 'session-answer-meta'), 'session-copy').click();
  assert.deepEqual(plain.clip, ['다 만들었어요']);
});

// ---- R9-5: a run that went on after a restart of the app (docs/CEF_R9_SESSIONS.md 5) ----------------------------

test('a turn that went on after a restart of the app has one line that says so', async () => {
  const l = log();
  l.start('t1'); l.user('첫 질문'); l.ev('restarted', 't1'); l.asst([{ type: 'text', text: '이어 쓴 답' }]); l.ev('end', 't1');
  l.start('t2'); l.user('둘째 질문'); l.asst([{ type: 'text', text: '보통 답' }]); l.ev('end', 't2');
  const m = await mountView(l.rows);
  const turns = D.byRole(m.root, 'session-turn');
  assert.equal(turns.length, 2);
  const lines = D.byRole(turns[0], 'session-restarted');
  assert.equal(lines.length, 1);
  assert.equal(lines[0].textContent, '앱을 다시 시작해 이어서 실행했습니다.');
  assert.equal(D.byRole(turns[1], 'session-restarted').length, 0);
});

// ---- 기억하기 on a v1 answer or user message (ai_memory_add with a stored row as its source) --------------------

async function mountRemember(rows, extra = () => undefined, mutate = () => {}) {
  const doc = D.makeDoc();
  const api = D.fakeApi((cmd) => {
    const custom = extra(cmd);
    if (custom !== undefined) return custom;
    if (cmd.type === 'ai_session_rows') return { ok: true, rows, more: false };
    return { ok: true };
  });
  const ctrl = V.createController({ api });
  const view = SV.createSessionView(doc, ctrl, { win: D.fakeWin() });
  doc.app.appendChild(view.el);
  const show = async (change = () => {}) => { const ai = v1Ai(rows); mutate(ai); change(ai); view.render({ ai: V.normalizeAi(ai) }); await flush(); };
  await show();
  const adds = () => api.commands.filter((c) => c.type === 'ai_memory_add');
  const button = (kind) => D.byRole(doc.app, 'session-remember').filter((b) => b.attributes['data-kind'] === kind);
  return { doc, api, view, root: doc.app, show, adds, button };
}
const rememberLog = () => {
  const l = log();
  l.start(); l.user('내일 회의는 3시'); l.asst([text('알겠습니다. 3시 회의로 정리했어요.')]); l.ev('end');
  return l;
};

test('기억하기: review, cancel writes nothing, save sends the row as the source and says it was saved', async () => {
  const l = rememberLog();
  const m = await mountRemember(l.rows);
  const [user, answer] = [l.rows[1], l.rows[2]];
  assert.equal(m.button('user').length, 1);
  assert.equal(m.button('assistant').length, 1);
  assert.equal(D.byRole(m.root, 'session-remember-editor').length, 0);

  // open: prefilled with the visible text, focus in the box, nothing written yet
  await m.button('assistant')[0].click();
  const box = D.one(m.root, 'remember-text');
  assert.equal(box.value, '알겠습니다. 3시 회의로 정리했어요.');
  assert.equal(m.doc.activeElement, box);
  assert.equal(m.adds().length, 0);

  // cancel: no command, the editor is gone, the keyboard is back on the button
  await D.one(m.root, 'remember-cancel').click();
  assert.equal(m.adds().length, 0);
  assert.equal(D.byRole(m.root, 'session-remember-editor').length, 0);
  assert.equal(m.doc.activeElement, m.button('assistant')[0]);

  // edit and save: the edited text, the stored row as the source
  await m.button('assistant')[0].click();
  const edited = D.one(m.root, 'remember-text');
  const fullNote = '😀'.repeat(499) + '끝';
  assert.ok(Number(edited.attributes.maxlength) >= fullNote.length);
  edited.value = fullNote;
  await edited.fire('input');
  await D.one(m.root, 'remember-save').click();
  await flush();
  assert.deepEqual(m.adds(), [{
    type: 'ai_memory_add', text: fullNote,
    source: { kind: 'row', conversation_id: 'c1', row_id: answer.id, row_at: answer.timestamp, role: 'assistant', shown_start: '알겠습니다. 3시 회의로 정리했어요.' },
  }]);
  assert.equal(D.byRole(m.root, 'session-remember-editor').length, 0);
  assert.equal(D.one(m.root, 'session-remember-status').textContent, '기억했습니다.');
  assert.equal(m.doc.activeElement, m.button('assistant')[0]);

  // the user message uses the same flow with its own row
  await m.button('user')[0].click();
  assert.equal(D.one(m.root, 'remember-text').value, '내일 회의는 3시');
  await D.one(m.root, 'remember-save').click();
  await flush();
  assert.deepEqual(m.adds()[1].source, { kind: 'row', conversation_id: 'c1', row_id: user.id, row_at: user.timestamp, role: 'user', shown_start: '내일 회의는 3시' });
});

test('기억하기: a refusal stays in the editor with the draft and the focus; the user can fix it', async () => {
  const m = await mountRemember(rememberLog().rows, (cmd) => (cmd.type === 'ai_memory_add' ? { ok: false, error: '이미 같은 기억이 있습니다.' } : undefined));
  await m.button('assistant')[0].click();
  const box = D.one(m.root, 'remember-text');
  box.value = '내 초안';
  await box.fire('input');
  await D.one(m.root, 'remember-save').click();
  await flush();
  assert.equal(m.adds().length, 1);
  assert.match(D.one(m.root, 'remember-error').textContent, /기억하지 못했습니다\. 이미 같은 기억이 있습니다\./);
  assert.equal(D.one(m.root, 'remember-text').value, '내 초안');
  assert.equal(m.doc.activeElement, D.one(m.root, 'remember-text'));
  assert.equal(D.byRole(m.root, 'session-remember-status').length, 0);
});

test('기억하기: a draft is not kept or saved when another conversation is shown', async () => {
  const m = await mountRemember(rememberLog().rows);
  await m.button('assistant')[0].click();
  const box = D.one(m.root, 'remember-text');
  box.value = '다른 대화로 가면 안 되는 초안';
  await box.fire('input');
  await m.show((ai) => { ai.workspace.active_id = 'c2'; });
  assert.equal(D.byRole(m.root, 'session-remember-editor').length, 0);
  assert.equal(m.adds().length, 0);
  // back in the first conversation the button is closed and no stale draft comes back
  await m.show();
  assert.equal(D.byRole(m.root, 'session-remember-editor').length, 0);
  await m.button('assistant')[0].click();
  assert.equal(D.one(m.root, 'remember-text').value, '알겠습니다. 3시 회의로 정리했어요.');
});

test('기억하기: no control for rows that are no plain answer or message, or in a conversation that is not ordinary', async () => {
  const l = log();
  // a turn that only used a tool and then stopped by error, a message with an image, a steering message that led its run
  l.start('t1'); l.add('user', { content: [{ type: 'text', text: '사진 봐줘' }, { type: 'image', path: 'attachments/a.png', mimeType: 'image/png' }] });
  l.asst([text('보는 중'), call('r', 'read_file', { path: 'a' })], 'toolUse'); l.result('r', 'read_file', '내용');
  l.asst([text('끝내지 못한 답')], 'error', { errorMessage: '실패' }); l.ev('end', 't1');
  l.start('t2'); l.add('user', { content: [{ type: 'text', text: '끼어든 말' }], metadata: { steer: true } });
  l.asst([text('중단된 답')], 'aborted'); l.ev('end', 't2');
  const m = await mountRemember(l.rows);
  assert.equal(m.button('user').length, 0);
  assert.equal(m.button('assistant').length, 0);

  // an ordinary conversation shows them; a routine run, a subagent, an archived one and a side chat do not
  const ok = rememberLog().rows;
  for (const [name, change] of [
    ['routine run', (c) => { c.routine_run = { id: 'r1' }; }],
    ['routine home', (c) => { c.routine_home = { id: 'r1' }; }],
    ['subagent', (c) => { c.subagent = { id: 's' }; }],
    ['archived', (c) => { c.archived = true; }],
  ]) {
    const x = await mountRemember(ok, () => undefined, (ai) => change(ai.workspace.conversations[0]));
    assert.equal(x.button('user').length + x.button('assistant').length, 0, name);
  }
  const normal = await mountRemember(ok);
  assert.equal(normal.button('user').length + normal.button('assistant').length, 2);
});

// ---- memory source: go to the saved message (settings "기억" source link, message_id "v1:<row id>:<row time>") ----

test('memory source: the question and the final answer are found by row id AND time, focused and marked for a moment', async () => {
  const l = rememberLog();
  const m = await mountRemember(l.rows);
  const [user, answer] = [l.rows[1], l.rows[2]];
  const wraps = () => ({ user: D.one(m.root, 'session-user'), answer: D.one(m.root, 'session-answer') });

  assert.equal(m.view.focusSource({ conversationId: 'c1', rowId: user.id, at: user.timestamp }), true);
  assert.equal(wraps().user.scrolledIntoView, 1);
  assert.equal(m.doc.activeElement, wraps().user);
  assert.equal(wraps().user.attributes['aria-current'], 'true');
  assert.equal(wraps().answer.scrolledIntoView, undefined);

  assert.equal(m.view.focusSource({ conversationId: 'c1', rowId: answer.id, at: answer.timestamp }), true);
  assert.equal(wraps().answer.scrolledIntoView, 1);
  assert.equal(m.doc.activeElement, wraps().answer);
  assert.equal(wraps().user.attributes['aria-current'], undefined, 'the earlier mark is taken away');
  assert.equal(D.byRole(m.root, 'session-edit-notice')[0].hidden, true);
});

test('memory source: a row that was edited or is gone is never replaced by another row', async () => {
  const l = rememberLog();
  const m = await mountRemember(l.rows);
  const [user, answer] = [l.rows[1], l.rows[2]];
  const nothing = () => {
    assert.equal(D.one(m.root, 'session-user').scrolledIntoView, undefined);
    assert.equal(D.one(m.root, 'session-answer').scrolledIntoView, undefined);
  };
  for (const target of [
    { conversationId: 'c1', rowId: user.id, at: user.timestamp + 1 }, // same id, other time: the message was edited
    { conversationId: 'c1', rowId: user.id + 1, at: user.timestamp }, // same time, other id
    { conversationId: 'c1', rowId: 9999, at: 1 }, // no such row
    { conversationId: 'c1', rowId: answer.id, at: user.timestamp }, // an id of one row with the time of another
  ]) {
    assert.equal(m.view.focusSource(target), true);
    nothing();
    assert.match(D.byRole(m.root, 'session-edit-notice')[0].children[1].children[0].textContent, /찾지 못했습니다/);
  }
  assert.equal(m.doc.activeElement, null);
  // malformed requests are refused outright
  for (const bad of [null, {}, { conversationId: '', rowId: 1, at: 1 }, { conversationId: 'c1', rowId: '10', at: 1 }, { conversationId: 'c1', rowId: 1, at: NaN }]) assert.equal(m.view.focusSource(bad), false);
});

test('memory source: for another conversation nothing moves, and it is dropped once that conversation was left', async () => {
  const l = rememberLog();
  const m = await mountRemember(l.rows);
  const user = l.rows[1];
  m.view.focusSource({ conversationId: 'c2', rowId: user.id, at: user.timestamp });
  assert.equal(D.one(m.root, 'session-user').scrolledIntoView, undefined);
  assert.equal(D.byRole(m.root, 'session-edit-notice')[0].hidden, true);
  // A vanished conversation is not a verified source even when an outdated state names it as active.
  await m.show((ai) => {
    ai.workspace.conversations = ai.workspace.conversations.filter(c => c.id !== 'c2');
    ai.workspace.active_id = 'c2';
  });
  assert.equal(D.one(m.root, 'session-user').scrolledIntoView, undefined);
  assert.match(D.byRole(m.root, 'session-edit-notice')[0].children[1].children[0].textContent, /찾지 못했습니다/);
  // the request is spent: no later state moves the view
  await m.show((ai) => { ai.workspace.active_id = 'c1'; });
  await m.show();
  assert.equal(D.one(m.root, 'session-user').scrolledIntoView, undefined);
});

test('memory source: a conversation that is not ordinary (routine run, subagent) is not scrolled to', async () => {
  const l = rememberLog();
  const user = l.rows[1];
  const m = await mountRemember(l.rows, () => undefined, (ai) => { ai.workspace.conversations[0].subagent = { id: 's' }; });
  m.view.focusSource({ conversationId: 'c1', rowId: user.id, at: user.timestamp });
  assert.equal(D.one(m.root, 'session-user').scrolledIntoView, undefined);
  assert.match(D.byRole(m.root, 'session-edit-notice')[0].children[1].children[0].textContent, /찾지 못했습니다/);
});

test('memory source: a row on a later page is found only after the whole record was read, and the view moves once', async () => {
  const l = rememberLog();
  const answer = l.rows[2];
  let finishSecondPage = null;
  const paged = (cmd) => {
    if (cmd.type !== 'ai_session_rows') return undefined;
    if (cmd.after === null) return { ok: true, rows: l.rows.slice(0, 2), more: true };
    return new Promise((resolve) => { finishSecondPage = () => resolve({ ok: true, rows: l.rows.filter((r) => r.id > cmd.after), more: false }); });
  };
  const m = await mountRemember(l.rows, paged);
  // the answer is not read yet: the request waits and says nothing
  assert.equal(D.byRole(m.root, 'session-answer').length, 0);
  m.view.focusSource({ conversationId: 'c1', rowId: answer.id, at: answer.timestamp });
  assert.equal(D.byRole(m.root, 'session-edit-notice')[0].hidden, true);
  const commands = m.api.commands.length;
  finishSecondPage();
  await flush();
  assert.equal(D.one(m.root, 'session-answer').scrolledIntoView, 1);
  assert.equal(m.doc.activeElement, D.one(m.root, 'session-answer'));
  // asking to see a source reads nothing itself; later states do not move the view again
  assert.equal(m.api.commands.slice(commands).filter((c) => c.type !== 'ai_session_rows').length, 0);
  await m.show();
  await m.show();
  assert.equal(D.one(m.root, 'session-answer').scrolledIntoView, 1);
});

test('memory source: the mark goes away after a moment', async () => {
  const l = rememberLog();
  const user = l.rows[1];
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, rows: l.rows, more: false } : { ok: true }));
  const view = SV.createSessionView(doc, V.createController({ api }), { win });
  doc.app.appendChild(view.el);
  view.render({ ai: V.normalizeAi(v1Ai(l.rows)) });
  await flush();
  assert.equal(view.focusSource({ conversationId: 'c1', rowId: user.id, at: user.timestamp }), true);
  const node = D.one(view.el, 'session-user');
  assert.equal(node.attributes['data-memory-source'], 'true');
  win.runTimers();
  assert.equal(node.attributes['data-memory-source'], undefined);
  assert.equal(node.attributes['aria-current'], undefined);
});

test('memory source: the conversation page shows the message named by its address fragment and drops the fragment', async () => {
  const l = rememberLog();
  const user = l.rows[1];
  const doc = D.makeDoc();
  const win = D.fakeWin();
  win.location.href = 'chrome-extension://naru/conversation.html#naru-memory-source=x';
  win.location.hash = `#naru-memory-source=${user.id}.${user.timestamp}.c1`;
  const replaced = [];
  win.history = { replaceState: (...args) => replaced.push(args) };
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, rows: l.rows, more: false } : { ok: true }));
  P.PAGES.conversation({ doc, win, chrome: D.fakeChrome(), api });
  api.push(v1Ai(l.rows));
  await flush();
  assert.equal(D.one(doc.app, 'session-user').scrolledIntoView, 1);
  assert.equal(replaced.length, 1);
  assert.equal(replaced[0][2], 'chrome-extension://naru/conversation.html');
});

test('memory source: an open conversation tab is told by the settings page only, and ignores anyone else', async () => {
  const l = rememberLog();
  const user = l.rows[1];
  const doc = D.makeDoc();
  const chrome = D.fakeChrome({ tabId: 42 });
  const listeners = [];
  chrome.runtime.id = 'naru';
  chrome.runtime.onMessage = { addListener: (fn) => listeners.push(fn) };
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, rows: l.rows, more: false } : { ok: true }));
  P.PAGES.conversation({ doc, win: D.fakeWin(), chrome, api });
  api.push(v1Ai(l.rows));
  await flush();
  const message = { type: 'naru:memory-source-open', tab_id: 42, conversation_id: 'c1', row_id: user.id, row_at: user.timestamp };
  assert.ok(listeners.length >= 1);
  const deliver = (sender) => listeners.forEach((fn) => fn(message, sender));
  deliver({ id: 'other', url: 'chrome-extension://naru/settings.html' });
  deliver({ id: 'naru', url: 'https://example.com/settings.html' });
  deliver({ id: 'naru', url: 'chrome-extension://naru/tasks.html' });
  await flush();
  assert.equal(D.one(doc.app, 'session-user').scrolledIntoView, undefined);
  deliver({ id: 'naru', url: 'chrome-extension://naru/settings.html#memory' });
  await flush();
  assert.equal(D.one(doc.app, 'session-user').scrolledIntoView, 1);
});

test('Audit L-02: completed session-note suppresses draft body-copy/download while final session-answer keeps them', async () => {
  const l = log();
  l.start('t1');
  l.user('메시지 초안 만들어줘');
  l.asst([
    text('중간 메모입니다:\n\n```slack-message-draft\n{"channel":"#dev","text":"중간 메모 본문"}\n```', 'commentary'),
    call('tc1', 'noop', {}),
  ], 'toolUse');
  l.result('tc1', 'noop', 'ok');
  l.asst([
    text('최종 답변입니다:\n\n```slack-message-draft\n{"channel":"#dev","text":"최종 전송 본문"}\n```'),
  ], 'stop');
  l.ev('end', 't1');

  const doc = D.makeDoc();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, rows: l.rows, more: false } : { ok: true }));
  const view = SV.createSessionView(doc, V.createController({ api }), { win: D.fakeWin() });
  doc.app.appendChild(view.el);
  view.render({ ai: V.normalizeAi(v1Ai(l.rows)) });
  await flush();

  const noteNode = D.one(view.el, 'session-note');
  const answerNode = D.one(view.el, 'session-answer');
  assert.equal(D.byRole(noteNode, 'confirm-draft-kind').length, 1);
  assert.equal(D.byRole(noteNode, 'body-copy').length, 0);
  assert.equal(D.byRole(noteNode, 'body-download').length, 0);
  assert.equal(D.byRole(answerNode, 'body-copy').length, 1);
  assert.equal(D.byRole(answerNode, 'body-download').length, 1);
});
