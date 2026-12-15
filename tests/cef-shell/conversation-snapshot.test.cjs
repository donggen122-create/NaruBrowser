'use strict';
// "대화 사본 저장…" in the "…" menu of the conversation header (cef-host/extension/conversation-snapshot.js, shell-frame.js):
// an offline, user-reviewed .html snapshot of the plain user/assistant text of one ordinary conversation.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const S = require(path.join(ext, 'conversation-snapshot.js'));

const flush = async () => { for (let i = 0; i < 8; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

const TITLE = '<i>제목</i> & 더';

// Two turns. Besides the plain text there is everything that must never come out: an attachment with a private path, an
// image, a developer row, thinking, a tool call and its result.
function fixtureRows() {
  return [
    { id: 1, role: 'turn-lifecycle', event: 'start', turnId: 't1', timestamp: 1000 },
    { id: 2, role: 'user-message-metadata', attachments: [{ type: 'file', id: 'f', name: 'secret.txt', path: 'C:\\Users\\비밀\\secret.txt', mimeType: 'text/plain' }], timestamp: 1000 },
    { id: 3, role: 'user', content: [{ type: 'text', text: '첫 질문 <b>굵게</b> & "따옴표"' }, { type: 'image', path: 'C:\\Users\\비밀\\pic.png', mimeType: 'image/png' }], timestamp: 1001 },
    { id: 4, role: 'developer', content: [{ type: 'text', text: 'DEV_HIDDEN' }], timestamp: 1002 },
    {
      id: 5, role: 'assistant', stopReason: 'toolUse', timestamp: 1003,
      content: [{ type: 'thinking', thinking: 'SECRET_THINK' }, { type: 'text', text: '파일을 볼게요' }, { type: 'toolCall', id: 'tc1', name: 'read_file', arguments: { path: 'C:\\Users\\비밀\\x.txt' } }],
    },
    { id: 6, role: 'toolResult', toolCallId: 'tc1', content: [{ type: 'text', text: 'TOOL_OUT_SECRET' }], details: {}, timestamp: 1004 },
    { id: 7, role: 'assistant', stopReason: 'stop', timestamp: 1005, content: [{ type: 'text', text: '답변 😀 <script>alert(1)</script>' }] },
    { id: 8, role: 'turn-lifecycle', event: 'end', timestamp: 1006 },
    { id: 9, role: 'user', content: [{ type: 'text', text: '두 번째 질문' }], timestamp: 2000 },
    { id: 10, role: 'assistant', stopReason: 'stop', timestamp: 2001, content: [{ type: 'text', text: '두 번째 답' }] },
  ];
}
const PLAIN = ['첫 질문 <b>굵게</b> & "따옴표"', '파일을 볼게요', '답변 😀 <script>alert(1)</script>', '두 번째 질문', '두 번째 답'];
const NEVER = ['DEV_HIDDEN', 'SECRET_THINK', 'TOOL_OUT_SECRET', 'secret.txt', '비밀', 'pic.png', 'read_file'];

function v1Ai(active = 'c1', over = {}) {
  const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } });
  for (const c of ai.workspace.conversations) c.runtime = 'v1';
  ai.workspace.conversations[0].title = TITLE;
  ai.workspace.active_id = active;
  ai.session = { id: active, status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: 10, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null, ...over };
  return ai;
}

// rowsReply: (cmd) -> the answer of ai_session_rows.
function mount(ai, rowsReply = () => ({ ok: true, revision: 1, rows: fixtureRows(), more: false })) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const links = [];
  const made = [];
  const revoked = [];
  const realCreate = doc.createElement;
  doc.createElement = (tag) => { const node = realCreate(tag); if (tag === 'a') links.push(node); return node; };
  win.Blob = class { constructor(parts, options) { this.parts = parts; this.type = options && options.type; } };
  win.URL = { createObjectURL(blob) { made.push(blob); return `blob:naru/${made.length}`; }, revokeObjectURL(url) { revoked.push(url); } };
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? rowsReply(cmd) : { ok: true, revision: 1 }));
  P.PAGES.conversation({ doc, win, chrome: D.fakeChrome(), api });
  api.push(ai);
  const m = { api, win, links, made, revoked, one: (role) => D.one(doc.app, role), all: (role) => D.byRole(doc.app, role) };
  m.push = async (next) => { api.push(next); await flush(); };
  m.open = async () => { await m.one('conversation-menu-button').click(); await m.one('conversation-snapshot-open').click(); await flush(); };
  m.texts = () => m.all('conversation-snapshot-text').map((e) => e.textContent);
  m.toggle = async (index, on) => { const box = m.all('conversation-snapshot-message-toggle')[index]; box.checked = on; await box.fire('change'); };
  m.save = async (trusted = true) => { await m.one('conversation-snapshot-save').fire('click', trusted ? { isTrusted: true } : {}); await flush(); };
  m.html = () => made[made.length - 1].parts[0];
  m.link = () => links.find((a) => /^blob:/.test(a.attributes.href || ''));
  return m;
}

test('메뉴: 일반 대화에만 "대화 사본 저장…"이 있고, 열기 전에는 아무것도 읽지 않는다', async () => {
  const m = mount(v1Ai());
  await flush();
  m.api.commands.length = 0;
  await m.one('conversation-menu-button').click();
  assert.match(D.text(m.one('conversation-snapshot-open')), /대화 사본 저장…/);
  assert.equal(m.one('conversation-snapshot').hidden, true);
  assert.deepEqual(m.api.commands.filter((c) => c.type === 'ai_session_rows'), [], 'nothing is read before the click');
  // a routine run is no ordinary conversation
  const run = v1Ai();
  run.workspace.conversations[0].routine_run = true;
  const other = mount(run);
  await flush();
  await other.one('conversation-menu-button').click();
  assert.equal(other.all('conversation-snapshot-open').length, 0);
});

test('미리보기: 제목과 사용자·나루의 일반 글만 보이고 도구·숨은 내용·경로는 없다', async () => {
  const m = mount(v1Ai());
  await flush();
  await m.open();
  assert.equal(m.one('conversation-snapshot').hidden, false);
  assert.equal(m.one('conversation-snapshot-title').textContent, TITLE);
  assert.deepEqual(m.texts(), PLAIN);
  assert.deepEqual(m.all('conversation-snapshot-message').map((e) => e.attributes['data-snapshot-role']), ['user', 'assistant', 'assistant', 'user', 'assistant']);
  const shown = D.text(m.one('conversation-snapshot'));
  for (const secret of NEVER) assert.equal(shown.includes(secret), false, secret);
  assert.equal(m.all('conversation-snapshot-turn').length, 2);
  assert.equal(m.all('conversation-snapshot-message-toggle').length, 5);
  assert.equal(m.one('conversation-snapshot-partial').hidden, true);
  assert.equal(m.one('conversation-snapshot-save').disabled, false);
  assert.match(m.one('conversation-snapshot-count').textContent, /5 \/ 5/);
  // the record is read from its start, through the local core only
  assert.deepEqual(m.api.commands.filter((c) => c.type === 'ai_session_rows').pop(), { type: 'ai_session_rows', conversation_id: 'c1', after: null, limit: 500 });
});

test('저장: 고른 글만 담은 오프라인 .html을 blob으로 내려받고, 글은 모두 이스케이프된다', async () => {
  const m = mount(v1Ai());
  await flush();
  await m.open();
  await m.toggle(1, false); // 중간 글을 뺀다
  assert.match(m.one('conversation-snapshot-count').textContent, /4 \/ 5/);
  await m.save();
  assert.equal(m.made.length, 1);
  assert.equal(m.made[0].type, 'text/html;charset=utf-8');
  const html = m.html();
  assert.match(html, /^<!doctype html>\n<html lang="ko">/);
  assert.match(html, /<meta charset="utf-8">/);
  assert.match(html, /Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'/);
  assert.equal(html.includes('파일을 볼게요'), false, 'what was not chosen is not in the file');
  assert.ok(html.includes('첫 질문') && html.includes('두 번째 답') && html.includes('답변 😀'));
  // every special character of the text and of the title is escaped; nothing runs, loads or links
  assert.equal(html.includes('<script'), false);
  assert.equal(html.includes('<b>'), false);
  assert.equal(html.includes('<i>'), false);
  assert.ok(html.includes('&#60;script&#62;alert(1)&#60;/script&#62;'));
  assert.ok(html.includes('&#60;i&#62;제목&#60;/i&#62; &#38; 더'));
  assert.ok(html.includes('&#34;따옴표&#34;'));
  for (const bad of ['<a ', '<form', '<link', '<img', '<iframe', '<base', ' src=', ' href=', 'http:', 'https:', 'onclick', '<input', '<button']) assert.equal(html.includes(bad), false, bad);
  for (const secret of NEVER) assert.equal(html.includes(secret), false, secret);
  // the anchor that saves is a blob address with a safe name, and the address is let go later
  const link = m.link();
  assert.equal(link.attributes.href, 'blob:naru/1');
  assert.match(link.attributes.download, /\.html$/);
  assert.equal(/[\\/:*?"<>|]/.test(link.attributes.download), false);
  assert.equal(m.revoked.length, 0);
  m.win.runTimers();
  assert.deepEqual(m.revoked, ['blob:naru/1']);
  assert.match(m.one('conversation-snapshot-status').textContent, /4개 글/);
});

test('저장: 직접 누른 클릭이 아니면 아무것도 저장하지 않는다', async () => {
  const m = mount(v1Ai());
  await flush();
  await m.open();
  await m.save(false);
  assert.equal(m.made.length, 0);
  assert.equal(m.link(), undefined);
  assert.match(m.one('conversation-snapshot-status').textContent, /직접 누른 클릭/);
});

test('선택: 턴 단위와 모두 해제가 되고, 하나도 안 고르면 저장할 수 없다', async () => {
  const m = mount(v1Ai());
  await flush();
  await m.open();
  const turn = m.all('conversation-snapshot-turn-toggle')[0];
  turn.checked = false;
  await turn.fire('change');
  assert.deepEqual(m.all('conversation-snapshot-message-toggle').map((e) => e.checked), [false, false, false, true, true]);
  assert.equal(m.all('conversation-snapshot-turn-toggle')[1].checked, true);
  await m.one('conversation-snapshot-select-none').click();
  assert.equal(m.one('conversation-snapshot-save').disabled, true);
  assert.match(m.one('conversation-snapshot-status').textContent, /하나 이상/);
  await m.save();
  assert.equal(m.made.length, 0);
  await m.one('conversation-snapshot-select-all').click();
  assert.equal(m.one('conversation-snapshot-save').disabled, false);
  await m.toggle(3, false);
  await m.toggle(4, false);
  await m.save();
  const html = m.html();
  assert.equal(html.includes('두 번째'), false);
  assert.ok(html.includes('첫 질문'));
});

test('대화를 바꾸면 미리보기가 사라지고 이전 사본은 다른 대화로 저장되지 않는다', async () => {
  const m = mount(v1Ai());
  await flush();
  await m.open();
  const staleSave = m.one('conversation-snapshot-save');
  await m.push(v1Ai('c2'));
  assert.equal(m.one('conversation-snapshot').hidden, true);
  assert.equal(m.all('conversation-snapshot-message').length, 0);
  await staleSave.fire('click', { isTrusted: true });
  await flush();
  assert.equal(m.made.length, 0);
  // the record was rewritten under the preview: the preview goes as well
  await m.push(v1Ai('c1'));
  await m.open();
  assert.equal(m.one('conversation-snapshot').hidden, false);
  await m.push(v1Ai('c1', { transcript_revision: 2 }));
  assert.equal(m.one('conversation-snapshot').hidden, true);
});

test('대화를 바꾼 뒤 늦게 온 기록은 버린다', async () => {
  const releases = [];
  const m = mount(v1Ai(), () => new Promise((resolve) => { releases.push(() => resolve({ ok: true, revision: 1, rows: fixtureRows(), more: false })); }));
  await flush();
  await m.open();
  assert.match(m.one('conversation-snapshot-status').textContent, /불러오는 중/);
  await m.push(v1Ai('c2'));
  assert.equal(m.one('conversation-snapshot').hidden, true);
  for (const release of releases) release();
  await flush();
  assert.equal(m.one('conversation-snapshot').hidden, true);
  assert.equal(m.all('conversation-snapshot-message').length, 0);
});

test('불러온 기록이 일부뿐이면 분명히 알린다', async () => {
  // the state is ahead of the rows that came
  const m = mount(v1Ai('c1', { last_row_id: 99 }));
  await flush();
  await m.open();
  assert.equal(m.one('conversation-snapshot-partial').hidden, false);
  assert.match(m.one('conversation-snapshot-partial').textContent, /일부만/);
  // a refused page of the record is partial as well, and nothing is invented
  const failing = mount(v1Ai(), (cmd) => (cmd.after === null ? { ok: true, revision: 1, rows: fixtureRows().slice(0, 4), more: true } : { ok: false, revision: 1, error: 'x' }));
  await flush();
  await failing.open();
  assert.equal(failing.one('conversation-snapshot-partial').hidden, false);
  assert.deepEqual(failing.texts(), ['첫 질문 <b>굵게</b> & "따옴표"']);
});

test('진행 중인 대화는 저장하지 않는다', async () => {
  const m = mount(v1Ai('c1', { status: 'running', last_row_id: 10 }));
  await flush();
  await m.one('conversation-menu-button').click();
  const item = m.one('conversation-snapshot-open');
  assert.equal(item.attributes['aria-disabled'], 'true');
  await item.click();
  await flush();
  assert.equal(m.one('conversation-snapshot').hidden, true, 'a resting entry opens nothing');
});

test('너무 길거나 그대로 쓸 수 없는 글은 말없이 자르지 않고 거절한다', async () => {
  const rows = fixtureRows();
  rows[9].content[0].text = 'ㄱ'.repeat(S.LIMITS.messageChars + 1);
  const m = mount(v1Ai(), () => ({ ok: true, revision: 1, rows, more: false }));
  await flush();
  await m.open();
  assert.equal(m.one('conversation-snapshot-save').disabled, true);
  assert.match(m.one('conversation-snapshot-status').textContent, /너무 깁니다/);
  await m.save();
  assert.equal(m.made.length, 0);
  await m.toggle(4, false); // the long one is left out: the rest can be saved whole
  assert.equal(m.one('conversation-snapshot-save').disabled, false);
  await m.save();
  assert.equal(m.made.length, 1);

  const lone = fixtureRows();
  lone[2].content[0].text = '깨진 글 \ud800';
  const bad = mount(v1Ai(), () => ({ ok: true, revision: 1, rows: lone, more: false }));
  await flush();
  await bad.open();
  assert.equal(bad.one('conversation-snapshot-save').disabled, true);
  assert.match(bad.one('conversation-snapshot-status').textContent, /쓸 수 없는 문자/);
});

test('buildSnapshot: {title, messages:[{role, text}]}만 내고, 도구·생각·첨부·개발자 줄은 넣지 않는다', () => {
  const { snapshot, turns } = S.buildSnapshot({ rows: fixtureRows(), title: TITLE });
  assert.deepEqual(Object.keys(snapshot), ['title', 'messages']);
  assert.deepEqual(snapshot.messages.map((x) => Object.keys(x)), Array(5).fill(['role', 'text']));
  assert.deepEqual(snapshot.messages.map((x) => x.text), PLAIN);
  assert.deepEqual(turns, [[0, 1, 2], [3, 4]]);
  assert.equal(JSON.stringify(snapshot).includes('SECRET'), false);
  const checked = S.normalizeSnapshot({ title: ' 가나\n다 ', messages: [{ role: 'user', text: '안녕', extra: 'x', path: 'C:\\a' }, { role: 'assistant', text: '  ' }], more: 1 });
  assert.deepEqual(checked, { ok: true, snapshot: { title: '가나 다', messages: [{ role: 'user', text: '안녕' }] } });
  for (const role of ['system', 'developer', 'tool', 'toolResult']) assert.equal(S.normalizeSnapshot({ title: 't', messages: [{ role, text: 'x' }] }).ok, false, role);
});

test('형식 선택: 기본은 HTML이고, txt·md는 고른 글만 순서대로 담아 맞는 MIME·이름으로 저장한다', async () => {
  const m = mount(v1Ai());
  await flush();
  await m.open();
  const select = m.one('conversation-snapshot-format');
  assert.equal(select.value, 'html');
  assert.deepEqual(select.children.map((o) => o.value), ['html', 'txt', 'md']);
  await m.toggle(1, false);
  for (const [kind, mime, ext, label] of [['txt', 'text/plain;charset=utf-8', 'txt', /텍스트/], ['md', 'text/markdown;charset=utf-8', 'md', /마크다운/]]) {
    select.value = kind;
    await select.fire('change');
    assert.match(m.one('conversation-snapshot-save').textContent, label);
    await m.save();
    const blob = m.made[m.made.length - 1];
    assert.equal(blob.type, mime);
    assert.match(m.link().attributes.download, new RegExp(`\\.${ext}$`));
    const body = blob.parts[0];
    assert.equal(body.includes('파일을 볼게요'), false, 'unchosen message stays out');
    const at = ['첫 질문', '답변 😀', '두 번째 질문', '두 번째 답'].map((s) => body.indexOf(s));
    assert.ok(at.every((n) => n >= 0) && at.every((n, i) => i === 0 || n > at[i - 1]), 'display order');
    for (const secret of NEVER) assert.equal(body.includes(secret), false, secret);
    m.links.length = 0;
  }
  assert.ok(m.made[0].parts[0].includes('첫 질문 <b>굵게</b> & "따옴표"'), 'txt keeps the body as it is');
  assert.equal(m.made.length, 2);
  // the share action does not look at the format
  select.value = 'md';
  await select.fire('change');
  assert.equal(m.one('conversation-snapshot-share').disabled, false);
});

test('renderText·renderMarkdown: 줄바꿈·유니코드 보존, 믿지 못할 글은 해석되지 않는다', () => {
  const evil = '![x](https://evil.example/a.png)\n<img src=x onerror=alert(1)>\n```\n# 제목 <script>\n````\n  들여쓰기\t😀';
  const input = { title: '# [링크](https://e.x) <b>굵게</b> https://a.b `c`', messages: [{ role: 'user', text: evil }, { role: 'assistant', text: '두 줄\n한글 😀' }] };
  const txt = S.renderText(input);
  assert.equal(txt.ok, true);
  assert.equal(txt.text, `# [링크](https://e.x) <b>굵게</b> https://a.b \`c\`\n\n[사용자]\n${evil}\n\n[나루]\n두 줄\n한글 😀\n`);
  const md = S.renderMarkdown(input);
  assert.equal(md.ok, true);
  const lines = md.text.split('\n');
  // title: every punctuation mark escaped, so it stays a plain heading text
  assert.equal(lines[0], '# \\# \\[링크\\]\\(https\\:\\/\\/e\\.x\\) \\<b\\>굵게\\<\\/b\\> https\\:\\/\\/a\\.b \\`c\\`');
  // the body sits in a fence longer than the longest backtick run (4), so the inner fences cannot close it
  assert.ok(md.text.includes(`## 사용자\n\n\`\`\`\`\`text\n${evil}\n\`\`\`\`\`\n`));
  assert.ok(md.text.includes('## 나루\n\n```text\n두 줄\n한글 😀\n```\n'));
  // the same limits as HTML
  assert.equal(S.renderText({ title: 't', messages: [] }).ok, false);
  assert.equal(S.renderMarkdown({ title: 't', messages: [{ role: 'user', text: 'a\ud800' }] }).ok, false);
  assert.equal(S.renderTranscript(input, 'pdf').ok, false);
  assert.equal(S.renderTranscript(input).ext, 'html');
  assert.equal(S.renderTranscript(input, 'md').mime, 'text/markdown;charset=utf-8');
});

test('safeFileName: 확장자 선택, 기본은 .html', () => {
  assert.equal(S.safeFileName('한글 😀', 'txt'), '한글 😀.txt');
  assert.equal(S.safeFileName('../a:b', 'md'), 'a b.md');
  assert.equal(S.safeFileName('CON', 'md'), '나루-대화-사본.md');
  assert.equal(S.safeFileName('x', 'exe'), 'x.html');
  assert.equal(S.safeFileName('x'), 'x.html');
});

test('renderHtml과 safeFileName: 한글·이모지 보존, 안전한 이름', () => {
  const out = S.renderHtml({ title: '한글 😀', messages: [{ role: 'user', text: 'a\n  b\t한글' }] });
  assert.equal(out.ok, true);
  assert.ok(out.html.includes('a\n  b\t한글'));
  assert.ok(out.html.includes('<title>한글 😀</title>'));
  assert.equal(S.renderHtml({ title: 't', messages: [] }).ok, false);
  assert.equal(S.safeFileName('한글 😀'), '한글 😀.html');
  for (const title of ['../a:b*c?.html ', 'CON', '', '   ', '\u202e위험\u202c', 'a'.repeat(300)]) {
    const name = S.safeFileName(title);
    assert.match(name, /\.html$/, title);
    assert.equal(/[\\/:*?"<>|\u202a-\u202e\u0000-\u001f]/.test(name), false, title);
    assert.equal(name.startsWith('.'), false, title);
    assert.ok(Array.from(name).length <= 85, title);
  }
  assert.equal(S.safeFileName('CON'), '나루-대화-사본.html');
  assert.equal(S.escapeHtml(`<>&"'\``), '&#60;&#62;&#38;&#34;&#39;&#96;');
});
