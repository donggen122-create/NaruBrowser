'use strict';
// "PDF 본문 미리보기" in the "…" menu of a file card: the extracted text of a .pdf below artifacts/, as plain text.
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
  return [
    add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r1' }),
    add('user', { content: [{ type: 'text', text: '만들어 줘' }] }),
    add('assistant', { content: [{ type: 'toolCall', id: 'w', name: 'write_file', arguments: { file_path: 'x' } }], stopReason: 'toolUse' }),
    add('toolResult', { toolCallId: 'w', toolName: 'write_file', content: [{ type: 'text', text: 'ok' }], details: { filesChanged: files }, isError: false }),
    add('assistant', { content: [{ type: 'text', text: '끝' }], stopReason: 'stop' }),
    add('turn-lifecycle', { event: 'end', turnId: 't1', runId: 'r1' }),
  ];
}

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
  return { doc, view, byName, root: doc.app };
}

const json = (value, status = 200) => new Response(JSON.stringify(value), { status, headers: { 'content-type': 'application/json' } });
const ok = (text, extra = {}) => json({ ok: true, text, pages: 1, pagesRead: 1, pagesFailed: 0, noText: false, cut: false, ...extra });
const openMenu = async (row) => { await D.one(row, 'file-menu-button').click(); };
const previewPdf = async (row) => { await openMenu(row); await D.one(row, 'file-menu-pdf-preview').click(); await flush(); };

test('pdf preview: only .pdf below artifacts/ gets the item; nothing is fetched before a click; download and text preview stay', async () => {
  const calls = [];
  const m = await mountFiles(['artifacts/a.pdf', 'artifacts/B.PDF', 'artifacts/c.txt', 'artifacts/d.pdf.exe', 'artifacts/tab-previews/e.pdf'], async (url) => { calls.push(url); return ok('x'); });
  for (const r of D.byRole(m.root, 'file-row')) await openMenu(r);
  const withItem = D.byRole(m.root, 'file-row').filter((r) => D.byRole(r, 'file-menu-pdf-preview').length === 1).map((r) => D.one(r, 'file-name').textContent);
  assert.deepEqual(withItem, ['a.pdf', 'B.PDF']);
  assert.equal(D.byRole(m.byName('c.txt'), 'file-menu-preview').length, 1);
  assert.equal(D.byRole(m.byName('a.pdf'), 'file-menu-preview').length, 0);
  assert.deepEqual(calls, []);
  assert.equal(D.one(m.byName('a.pdf'), 'file-open').attributes.download, 'a.pdf');
});

test('pdf preview: a click asks the pdf-text format once and shows plain text with Korean notes', async () => {
  const calls = [];
  const body = { v: null };
  const m = await mountFiles(['artifacts/a.pdf'], async (url, init) => { calls.push([url, init && init.method]); return body.v; });
  const row = m.byName('a.pdf');
  const text = () => D.one(row, 'file-preview-text').textContent;
  const note = () => D.one(row, 'file-preview-note');
  body.v = ok('--- 1쪽 ---\n<b>안녕</b>');
  await previewPdf(row);
  assert.deepEqual(calls, [[`${SFILE}artifacts/a.pdf&format=pdf-text`, 'GET']]);
  assert.equal(D.one(row, 'file-preview-text').tagName, 'PRE');
  assert.equal(text(), '--- 1쪽 ---\n<b>안녕</b>'); // text, never markup
  assert.equal(note().hidden, true);
  // cut, fewer pages read, pages that failed
  body.v = ok('--- 1쪽 ---\n앞', { pages: 40, pagesRead: 30, pagesFailed: 2, cut: true });
  await previewPdf(row);
  assert.equal(note().hidden, false);
  assert.match(note().textContent, /64KiB/);
  assert.match(note().textContent, /전체 40쪽 중 앞 30쪽/);
  assert.match(note().textContent, /2쪽은 읽지 못했습니다/);
  // never more than 64Ki characters, even if the answer had more
  body.v = ok('a'.repeat(70000));
  await previewPdf(row);
  assert.equal(text().length, 65536);
  assert.match(note().textContent, /64KiB/);
  await D.one(row, 'file-preview-close').click();
  assert.equal(D.byRole(row, 'file-preview-text').length, 0);
});

test('pdf preview: no text, corrupt, encrypted, busy and failures give Korean notices', async () => {
  const body = { v: null };
  const m = await mountFiles(['artifacts/a.pdf'], async () => body.v);
  const row = m.byName('a.pdf');
  const text = () => D.one(row, 'file-preview-text').textContent;
  const note = () => D.one(row, 'file-preview-note').textContent;
  const cases = [
    [ok('', { noText: true }), /추출할 수 있는 글자가 없습니다/],
    [ok('  \n '), /추출할 수 있는 글자가 없습니다/],
    [json({ ok: false, error: 'pdf_corrupt' }), /손상/],
    [json({ ok: false, error: 'pdf_encrypted' }), /암호/],
    [json({ ok: false, error: 'pdf_not_pdf' }), /PDF 형식이 아니/],
    [json({ ok: false, error: 'pdf_timeout' }), /오래 걸려/],
    [json({ ok: false, error: 'pdf_busy' }, 429), /잠시 후/],
    [json({ ok: false, error: 'not_found' }, 404), /찾을 수 없습니다/],
    [json({ ok: false, error: 'file_too_large' }, 413), /너무 커서/],
    [json({ ok: false, error: '__proto__' }), /불러오지 못했습니다/],
    [new Response('not json', { status: 200 }), /불러오지 못했습니다/],
  ];
  for (const [reply, expected] of cases) {
    body.v = reply;
    await previewPdf(row);
    assert.match(note(), expected);
    assert.equal(text(), '');
  }
  body.v = Promise.reject(new Error('offline'));
  body.v.catch(() => {});
  await previewPdf(row);
  assert.match(note(), /불러오지 못했습니다/);
});

test('pdf preview: a late answer after close, a newer click or a changed conversation is dropped', async () => {
  const pending = [];
  const m = await mountFiles(['artifacts/a.pdf'], () => new Promise((resolve) => { pending.push(resolve); }));
  const row = m.byName('a.pdf');
  const click = async () => { await openMenu(row); await D.one(row, 'file-menu-pdf-preview').click(); };
  await click();
  assert.match(D.one(row, 'file-preview-note').textContent, /읽는 중/);
  await D.one(row, 'file-preview-close').click();
  pending[0](ok('늦은 답'));
  await flush();
  assert.equal(D.byRole(row, 'file-preview-text').length, 0);
  await click();
  await click();
  assert.equal(D.byRole(row, 'file-preview-text').length, 1);
  pending[2](ok('새 것'));
  await flush();
  pending[1](ok('옛 것'));
  await flush();
  assert.equal(D.one(row, 'file-preview-text').textContent, '새 것');
  await D.one(row, 'file-preview-close').click();
  await click();
  const ai = D.sampleAi({ messages: [] });
  ai.workspace.active_id = 'c2';
  ai.workspace.conversations[1].runtime = 'v1';
  ai.session = { id: 'c2', status: 'idle', permission_mode: 'guard', run_id: null, last_row_id: 0, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null };
  m.view.render({ ai: V.normalizeAi(ai) });
  await flush();
  pending[3](ok('다른 대화'));
  await flush();
  assert.equal(D.byRole(m.root, 'file-preview-text').some((e) => e.textContent === '다른 대화'), false);
  await click(); // the detached row still belongs to the first conversation: nothing is fetched
  assert.equal(pending.length, 4);
});
