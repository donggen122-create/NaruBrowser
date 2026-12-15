'use strict';
// "본문 미리보기" in the "…" menu of a file card: read-only plain text of .txt .md .csv .json files below artifacts/.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const V = require(path.join(ext, 'ai-view.js'));
const SV = require(path.join(ext, 'session-view.js'));

const SFILE = 'https://naru-api.localhost/v1/session-file?conversation=c1&path=';
const flush = async () => { for (let i = 0; i < 6; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

function rowsFor(files) {
  let id = 0;
  const add = (role, extra) => ({ id: (id += 10), role, timestamp: 1000 + id, ...extra });
  const rows = [
    add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r1' }),
    add('user', { content: [{ type: 'text', text: '만들어 줘' }] }),
    add('assistant', { content: [{ type: 'toolCall', id: 'w', name: 'write_file', arguments: { file_path: 'x' } }], stopReason: 'toolUse' }),
    add('toolResult', { toolCallId: 'w', toolName: 'write_file', content: [{ type: 'text', text: 'ok' }], details: { filesChanged: files }, isError: false }),
    add('assistant', { content: [{ type: 'text', text: '끝' }], stopReason: 'stop' }),
    add('turn-lifecycle', { event: 'end', turnId: 't1', runId: 'r1' }),
  ];
  return rows;
}

// A view over a window whose fetch is `fetchFn`; returns the rows of the file card by name.
async function mountFiles(files, fetchFn) {
  const rows = rowsFor(files);
  const doc = D.makeDoc();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, rows: cmd.conversation_id === 'c1' ? rows.filter(r => r.id > (cmd.after || 0)) : [], more: false } : { ok: true }));
  const ctrl = V.createController({ api });
  const win = Object.assign(D.fakeWin(), { fetch: fetchFn });
  const view = SV.createSessionView(doc, ctrl, { win, clipboard: { writeText: async () => {} } });
  doc.app.appendChild(view.el);
  const ai = D.sampleAi({ messages: [] });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.session = { id: 'c1', status: 'idle', permission_mode: 'guard', run_id: null, last_row_id: rows[rows.length - 1].id, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null };
  view.render({ ai: V.normalizeAi(ai) });
  await flush();
  const byName = (name) => D.byRole(doc.app, 'file-row').find((r) => D.one(r, 'file-name').textContent === name);
  return { doc, view, win, byName, root: doc.app };
}

const reply = (bytes, ok = true) => new Response(bytes, { status: ok ? 200 : 404 });
const openMenu = async (row) => { await D.one(row, 'file-menu-button').click(); };
const preview = async (row) => { await openMenu(row); await D.one(row, 'file-menu-preview').click(); await flush(); };

test('document preview: an artifact card only reads supported packages on click and keeps the original link', async () => {
  const calls = [];
  const m = await mountFiles(
    ['artifacts/발표 #1.PPTX', 'artifacts/old.ppt', 'artifacts/regular.html'],
    async (url, init) => {
      calls.push([url, init.method]);
      return Response.json({ ok: true, text: '[슬라이드 1]\n발표 본문', cut: false });
    }
  );
  await openMenu(m.byName('old.ppt'));
  assert.equal(D.byRole(m.byName('old.ppt'), 'file-menu-document-preview').length, 0);
  await openMenu(m.byName('regular.html'));
  assert.equal(D.byRole(m.byName('regular.html'), 'file-menu-document-preview').length, 0);
  const row = m.byName('발표 #1.PPTX');
  await openMenu(row);
  assert.deepEqual(calls, []);
  const link = D.one(row, 'file-open');
  assert.equal(link.attributes.href, `${SFILE}artifacts/${encodeURIComponent('발표 #1.PPTX')}`);
  assert.equal(link.attributes.download, '발표 #1.PPTX');
  await D.one(row, 'file-menu-document-preview').click();
  await flush();
  assert.deepEqual(calls, [[`${link.attributes.href}&format=document-text`, 'GET']]);
  assert.equal(D.one(row, 'file-preview').attributes['data-kind'], 'document');
  assert.equal(D.one(row, 'file-preview-text').textContent, '[슬라이드 1]\n발표 본문');
  assert.match(D.one(row, 'file-preview-note').textContent, /보이는 슬라이드.*발표자 노트/);
  await D.one(row, 'file-preview-close').click();
  assert.equal(D.byRole(row, 'file-preview').length, 0);
});

test('text preview: only .txt .md .csv .json below artifacts/ get the menu item; nothing is fetched before a click', async () => {
  const calls = [];
  const m = await mountFiles(['artifacts/a.txt', 'artifacts/b.MD', 'artifacts/c.csv', 'artifacts/d.json', 'artifacts/e.html', 'artifacts/f.png', 'artifacts/g.txt.exe'], async (url) => { calls.push(url); return reply('x'); });
  const names = D.byRole(m.root, 'file-row').map((r) => D.one(r, 'file-name').textContent);
  assert.deepEqual(names, ['a.txt', 'b.MD', 'c.csv', 'd.json', 'e.html', 'f.png', 'g.txt.exe']);
  for (const r of D.byRole(m.root, 'file-row')) await openMenu(r);
  const withItem = D.byRole(m.root, 'file-row').filter((r) => D.byRole(r, 'file-menu-preview').length === 1).map((r) => D.one(r, 'file-name').textContent);
  assert.deepEqual(withItem, ['a.txt', 'b.MD', 'c.csv', 'd.json']);
  assert.deepEqual(calls, []);
  assert.equal(D.byRole(m.root, 'file-preview-text').length, 0);
  // the download link stays
  assert.equal(D.one(m.byName('a.txt'), 'file-open').attributes.download, 'a.txt');
});

test('text preview: a click fetches the session file once and shows plain text; closing removes it', async () => {
  const calls = [];
  const m = await mountFiles(['artifacts/a.txt', 'artifacts/b.md'], async (url, init) => { calls.push([url, init && init.method]); return reply('<b>안녕</b>\n둘째 줄'); });
  const row = m.byName('a.txt');
  await preview(row);
  assert.deepEqual(calls, [[`${SFILE}artifacts/a.txt&format=text-preview`, 'GET']]);
  const box = D.one(row, 'file-preview-text');
  assert.equal(box.tagName, 'PRE');
  assert.equal(box.textContent, '<b>안녕</b>\n둘째 줄'); // text, never markup
  assert.equal(D.one(row, 'file-preview-close').tagName, 'BUTTON');
  // another file's preview is separate; the first stays
  await preview(m.byName('b.md'));
  assert.equal(D.byRole(m.root, 'file-preview-text').length, 2);
  await D.one(row, 'file-preview-close').click();
  assert.equal(D.byRole(row, 'file-preview-text').length, 0);
  assert.equal(D.byRole(m.root, 'file-preview-text').length, 1);
});

test('text preview: 64KiB limit cuts on a character boundary and says so; binary, invalid UTF-8 and failures give a notice', async () => {
  const body = { v: null };
  const m = await mountFiles(['artifacts/a.txt'], async () => body.v);
  const row = m.byName('a.txt');
  const text = () => D.one(row, 'file-preview-text').textContent;
  const note = () => D.one(row, 'file-preview-note');
  // exactly the limit: all of it, no truncation note
  body.v = reply('a'.repeat(65536));
  await preview(row);
  assert.equal(text().length, 65536);
  assert.equal(note().hidden, true);
  // longer, with a 3-byte character cut by the limit: the character is dropped whole
  body.v = reply('a'.repeat(65535) + '한' + 'b'.repeat(10));
  await preview(row);
  assert.equal(text(), 'a'.repeat(65535));
  assert.equal(note().hidden, false);
  assert.match(note().textContent, /64KiB/);
  // a limit that falls after a whole character keeps it
  body.v = reply('a'.repeat(65533) + '한' + 'b');
  await preview(row);
  assert.equal(text(), 'a'.repeat(65533) + '한');
  // binary, invalid UTF-8, HTTP failure, thrown fetch
  body.v = reply(Buffer.from([0x41, 0x00, 0x42]));
  await preview(row);
  assert.equal(text(), '');
  assert.match(note().textContent, /바이너리/);
  body.v = reply(Buffer.from([0xff, 0xfe, 0x41]));
  await preview(row);
  assert.match(note().textContent, /UTF-8/);
  body.v = reply('x', false);
  await preview(row);
  assert.match(note().textContent, /불러오지 못/);
  body.v = Promise.reject(new Error('offline'));
  body.v.catch(() => {});
  await preview(row);
  assert.match(note().textContent, /불러오지 못/);
  assert.equal(text(), '');
});

test('text preview: a late answer after close, a newer click or a changed conversation is dropped', async () => {
  const pending = [];
  const m = await mountFiles(['artifacts/a.txt'], (url) => new Promise((resolve) => { pending.push(resolve); }));
  const row = m.byName('a.txt');
  const click = async () => { await openMenu(row); await D.one(row, 'file-menu-preview').click(); };
  // close before the answer
  await click();
  assert.equal(D.one(row, 'file-preview-note').textContent, '불러오는 중…');
  await D.one(row, 'file-preview-close').click();
  pending[0](reply('늦은 답'));
  await flush();
  assert.equal(D.byRole(row, 'file-preview-text').length, 0);
  // a newer click replaces the older one: only the newest answer is shown
  await click();
  await click();
  assert.equal(D.byRole(row, 'file-preview-text').length, 1);
  pending[2](reply('새 것'));
  await flush();
  pending[1](reply('옛 것'));
  await flush();
  assert.equal(D.one(row, 'file-preview-text').textContent, '새 것');
  // the conversation changes while waiting
  await D.one(row, 'file-preview-close').click();
  await click();
  const ai = D.sampleAi({ messages: [] });
  ai.workspace.active_id = 'c2';
  ai.workspace.conversations[1].runtime = 'v1';
  ai.session = { id: 'c2', status: 'idle', permission_mode: 'guard', run_id: null, last_row_id: 0, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null };
  m.view.render({ ai: V.normalizeAi(ai) });
  await flush();
  pending[3](reply('다른 대화'));
  await flush();
  assert.equal(D.byRole(m.root, 'file-preview-text').some((e) => e.textContent === '다른 대화'), false);
  await click(); // detached row still belongs to the first conversation
  assert.equal(pending.length, 4);
});
