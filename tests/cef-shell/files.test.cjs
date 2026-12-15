'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const V = require(path.join(ext, 'ai-view.js'));
const P = require(path.join(ext, 'pages.js'));
const { createNaruApi } = require(path.join(ext, 'naru-api.js'));

const MB = 1048576;
const idle = { available: true, enabled: false, mode: 'read', running: false, run_id: null, status: '', tools: [], approval: null };
const ai = (over = {}) => D.sampleAi({ agent: idle, ...over });
const file = (name, size = 100, type = '') => ({ name, size, type });
const fileItem = (over = {}) => ({ kind: 'file', title: 'notes.md', url: null, text: '내용', chars: 2, truncated: false, ...over });
const imageItem = (over = {}) => ({ kind: 'image', title: 'a.png', url: null, text: '', chars: 0, bytes: 2048, width: 640, height: 480, mime: 'image/png', ...over });

// Builds the real composer + attach controls around a fake api that records uploads.
function mount(state = ai(), opts = {}) {
  const doc = D.makeDoc();
  const api = D.fakeApi();
  api.uploads = [];
  api.upload = async (f, name) => {
    api.uploads.push({ file: f, name });
    if (opts.gate) await opts.gate.promise;
    return opts.uploadReply ? opts.uploadReply(f) : { ok: true, error: '' };
  };
  const ctrl = V.createController({ api });
  const win = D.fakeWin();
  const created = []; const revoked = [];
  const urlApi = { createObjectURL: (f) => { const url = `blob:${f.name}`; created.push(url); return url; }, revokeObjectURL: (u) => revoked.push(u) };
  const tools = V.agentControls(doc, ctrl, { win, urlApi });
  const composer = V.composer(doc, ctrl, {});
  tools.watchComposer(composer.el);
  doc.app.appendChild(tools.el); doc.app.appendChild(composer.el);
  ctrl.start();
  V.bind(ctrl, [tools, composer]);
  api.commands.length = 0;
  if (state) api.push(state);
  return { doc, api, root: doc.app, tools, composer, win, created, revoked, push: (s, r = 2) => api.push(s, r) };
}

test('upload helper: raw body, method, headers, percent-encoded name', async () => {
  const calls = [];
  const api = createNaruApi({ fetch: async (url, init) => { calls.push({ url, init }); return { status: 200, text: async () => '{"ok":true}' }; } });
  const body = { name: '보고서 1.md', type: 'text/markdown', size: 9 };
  assert.deepEqual(await api.upload(body), { ok: true, error: '' });
  assert.equal(calls[0].url, 'https://naru-api.localhost/v1/attach-file');
  assert.equal(calls[0].init.method, 'POST');
  assert.equal(calls[0].init.body, body);
  assert.equal(calls[0].init.headers['x-naru-file-name'], encodeURIComponent('보고서 1.md'));
  assert.equal(calls[0].init.headers['content-type'], 'text/markdown');
  await api.upload({ name: 'x.txt', type: '' }, 'renamed.png');
  assert.equal(calls[1].init.headers['content-type'], 'application/octet-stream');
  assert.equal(calls[1].init.headers['x-naru-file-name'], 'renamed.png');
  await api.upload(body, 'pasted.png', { uploadOrigin: 'paste' });
  assert.equal(calls[2].init.headers['x-naru-upload-origin'], 'paste');
});

test('upload helper: host errors, statuses and network failures never reject', async () => {
  const make = (reply) => createNaruApi({ fetch: async () => reply });
  assert.deepEqual(await make({ status: 200, text: async () => '{"ok":false,"error":"손상된 이미지입니다."}' }).upload(file('a.png')), { ok: false, error: '손상된 이미지입니다.' });
  assert.match((await make({ status: 413, text: async () => '' }).upload(file('a.txt'))).error, /32MB/);
  assert.match((await make({ status: 403, text: async () => '' }).upload(file('a.txt'))).error, /허용하지/);
  assert.match((await make({ status: 500, text: async () => 'x' }).upload(file('a.txt'))).error, /500/);
  const down = createNaruApi({ fetch: async () => { throw new Error('boom'); } });
  const result = await down.upload(file('a.txt'));
  assert.equal(result.ok, false);
  assert.ok(result.error.includes('boom'));
});

test('pre-checks: kinds, size limits and counts with Korean refusals', () => {
  const none = { items: 0, images: 0 };
  assert.equal(V.checkAttachFile(file('a.TXT', 10), none), '');
  assert.equal(V.checkAttachFile(file('shot.png', 10, 'image/png'), none), '');
  assert.equal(V.checkAttachFile(file('image', 10, 'image/webp'), none), '', 'MIME alone is enough for pasted images');
  assert.match(V.checkAttachFile(file('x.exe', 10), none), /^x\.exe: 지원하지 않는 형식/);
  assert.match(V.checkAttachFile(file('x.svg', 10, 'image/svg+xml'), none), /지원하지 않는 형식/);
  assert.match(V.checkAttachFile(file('x.pdf', 10, 'application/pdf'), none), /지원하지 않는 형식/);
  assert.match(V.checkAttachFile(file('a.txt', 0), none), /비어 있는/);
  assert.equal(V.checkAttachFile(file('a.txt', MB), none), '');
  assert.match(V.checkAttachFile(file('a.txt', MB + 1), none), /글 파일은 1MB까지/);
  assert.equal(V.checkAttachFile(file('a.png', 5 * MB, 'image/png'), none), '');
  assert.match(V.checkAttachFile(file('a.png', 5 * MB + 1, 'image/png'), none), /이미지는 5MB까지/);
  assert.match(V.checkAttachFile(file('a.png', 8 * MB + 1, 'image/png'), none), /8MB를 넘는/);
  assert.match(V.checkAttachFile(file('a.txt', 8 * MB + 1), none), /8MB를 넘는/);
  assert.match(V.checkAttachFile(file('a.png', 10, 'image/png'), { items: 2, images: 3 }), /3장/);
  assert.equal(V.checkAttachFile(file('a.txt', 10), { items: 4, images: 3 }), '');
  assert.match(V.checkAttachFile(file('a.txt', 10), { items: 5, images: 0 }), /5개/);
  assert.match(V.checkAttachFile(file('a.png', 10, 'image/png'), { items: 5, images: 0 }), /5개/);
});

test('file button opens the hidden multi-file input; picked files upload one at a time', async () => {
  const gate = { promise: null };
  let release; gate.promise = new Promise((r) => { release = r; });
  const m = mount(ai(), { gate });
  const input = D.one(m.root, 'file-input');
  assert.equal(input.attributes.type, 'file');
  assert.ok('multiple' in input.attributes);
  assert.equal(input.hidden, true);
  assert.equal(D.one(m.root, 'attach-file').textContent, '파일');
  let opened = 0;
  input.addEventListener('click', () => { opened++; });
  await D.one(m.root, 'attach-file').click();
  assert.equal(opened, 1);

  input.files = [file('a.txt', 10, 'text/plain'), file('b.md', 20)];
  const pending = input.fire('change');
  await Promise.resolve(); await Promise.resolve();
  assert.equal(m.api.uploads.length, 1, 'second file waits for the first');
  assert.equal(D.one(m.root, 'file-status').hidden, false);
  assert.equal(D.one(m.root, 'file-status').textContent, '올리는 중: a.txt (1/2)');
  assert.equal(D.one(m.root, 'attach-file').disabled, true, 'locked while uploading');
  release();
  await pending;
  assert.deepEqual(m.api.uploads.map((u) => u.name), ['a.txt', 'b.md']);
  assert.equal(D.one(m.root, 'file-status').hidden, true);
  assert.equal(D.one(m.root, 'file-error').hidden, true);
  assert.equal(D.one(m.root, 'attach-file').disabled, false);
  assert.deepEqual(m.api.commands, [], 'uploads never go through the command path');
});

test('refused files are not uploaded and their reasons show in place', async () => {
  const m = mount(ai({ context: [fileItem(), imageItem(), imageItem({ title: 'b.png' }), imageItem({ title: 'c.png' })] }));
  await m.tools.addFiles([file('x.exe'), file('d.png', 10, 'image/png'), file('e.txt', 10), file('f.txt', 10)]);
  // 4 items in state: exe refused, d.png refused (3 images), e.txt fits (5th), f.txt refused (5 items)
  assert.deepEqual(m.api.uploads.map((u) => u.name), ['e.txt']);
  const text = D.one(m.root, 'file-error').textContent;
  assert.ok(text.includes('x.exe: 지원하지 않는 형식'));
  assert.ok(text.includes('d.png: 이미지는 3장까지'));
  assert.ok(text.includes('f.txt: 첨부는 5개까지'));
  assert.equal(D.one(m.root, 'file-error').hidden, false);
});

test('host upload errors show in place and the next attempt clears them', async () => {
  const m = mount(ai(), { uploadReply: (f) => (f.name === 'bad.png' ? { ok: false, error: '이미지가 손상되었습니다.' } : { ok: true, error: '' }) });
  await m.tools.addFiles([file('bad.png', 10, 'image/png')]);
  assert.equal(D.one(m.root, 'file-error').textContent, 'bad.png: 이미지가 손상되었습니다.');
  assert.equal(m.created.length, 0, 'no preview for a failed upload');
  await m.tools.addFiles([file('ok.txt', 10)]);
  assert.equal(D.one(m.root, 'file-error').hidden, true);
});

test('disabled in tool mode and while running: no upload, button disabled, reason shown', async () => {
  for (const state of [ai({ running: true }), ai({ agent: { ...idle, running: true } }), ai({ agent: { ...idle, enabled: true } })]) {
    const m = mount(state);
    assert.equal(D.one(m.root, 'attach-file').disabled, true);
    let opened = 0;
    D.one(m.root, 'file-input').addEventListener('click', () => { opened++; });
    await D.one(m.root, 'attach-file').click();
    assert.equal(opened, 0);
    await m.tools.addFiles([file('a.txt')]);
    const drop = await m.composer.el.fire('drop', { dataTransfer: { types: ['Files'], files: [file('a.txt')] } });
    assert.equal(drop.prevented, true);
    assert.deepEqual(m.api.uploads, []);
    assert.ok(D.one(m.root, 'file-error').textContent.length > 0);
  }
});

test('drag and drop: files are accepted, other drags are ignored', async () => {
  const m = mount();
  const over = await m.composer.el.fire('dragover', { dataTransfer: { types: ['Files'] } });
  assert.equal(over.prevented, true);
  const text = await m.composer.el.fire('dragover', { dataTransfer: { types: ['text/plain'] } });
  assert.equal(text.prevented, undefined);
  const textDrop = await m.composer.el.fire('drop', { dataTransfer: { types: ['text/plain'], files: [] } });
  assert.equal(textDrop.prevented, undefined);
  assert.deepEqual(m.api.uploads, []);
  const drop = await m.composer.el.fire('drop', { dataTransfer: { types: ['Files'], files: [file('d.csv', 5), file('e.png', 5, 'image/png')] } });
  assert.equal(drop.prevented, true);
  assert.deepEqual(m.api.uploads.map((u) => u.name), ['d.csv', 'e.png']);
});

test('paste: images go through the same path, plain text paste is left alone', async () => {
  const m = mount();
  const text = await m.composer.el.fire('paste', { clipboardData: { files: [] } });
  assert.equal(text.prevented, undefined);
  const doc = await m.composer.el.fire('paste', { clipboardData: { files: [file('x.txt', 5, 'text/plain')] } });
  assert.equal(doc.prevented, undefined, 'only images are taken from the clipboard');
  const pasted = await m.composer.el.fire('paste', { clipboardData: { files: [file('image.png', 50, 'image/png')] } });
  assert.equal(pasted.prevented, true);
  assert.deepEqual(m.api.uploads.map((u) => u.name), ['image.png']);
  assert.equal(m.api.uploads[0].file.type, 'image/png');
  await m.composer.el.fire('paste', { clipboardData: { files: [file('', 50, 'image/jpeg')] } });
  assert.equal(m.api.uploads[1].name, 'image.jpg', 'unnamed paste gets an extension from its type');
});

test('file and image chips: name, chars, truncated, size, preview from an object URL, revoked on removal', async () => {
  const m = mount();
  await m.tools.addFiles([file('a.png', 2048, 'image/png')]);
  assert.deepEqual(m.created, ['blob:a.png']);
  assert.equal(m.tools.previewCount(), 1);
  m.push(ai({ context: [fileItem({ truncated: true, chars: 24000, text: '가'.repeat(30) }), imageItem()], context_total_chars: 24000 }));
  assert.deepEqual(D.byRole(m.root, 'context-kind').map((el) => el.attributes['data-kind']), ['file', 'image']);
  assert.deepEqual(D.byRole(m.root, 'context-title').map((el) => el.textContent), ['notes.md', 'a.png']);
  assert.deepEqual(D.byRole(m.root, 'context-chars').map((el) => [el.textContent, el.hidden]), [['24,000자', false], ['0자', true]]);
  assert.deepEqual(D.byRole(m.root, 'context-truncated').map((el) => el.hidden), [false, true]);
  assert.deepEqual(D.byRole(m.root, 'context-dims').map((el) => [el.textContent, el.hidden]), [['', true], ['640×480', false]]);
  assert.deepEqual(D.byRole(m.root, 'context-bytes').map((el) => el.textContent), ['', '2KB']);
  const img = D.one(m.root, 'context-preview');
  assert.equal(img.tagName, 'IMG');
  assert.equal(img.attributes.src, 'blob:a.png');
  assert.deepEqual(m.revoked, [], 'kept while the chip is shown');
  m.push(ai({ context: [fileItem()], context_total_chars: 2 }), 3);
  assert.deepEqual(m.revoked, ['blob:a.png']);
  assert.equal(m.tools.previewCount(), 0);
  assert.equal(D.byRole(m.root, 'context-preview').length, 0);
});

test('image size formats as KB and MB; chips without a preview have no image element', () => {
  const m = mount(ai({ context: [imageItem({ bytes: 1500000, title: 'big.jpg' }), imageItem({ bytes: 100, title: 'tiny.gif' })] }));
  assert.deepEqual(D.byRole(m.root, 'context-bytes').map((el) => el.textContent), ['1.4MB', '1KB']);
  assert.equal(D.byRole(m.root, 'context-preview').length, 0);
});

test('a preview that never reaches the host state is revoked after the grace period', async () => {
  const m = mount();
  await m.tools.addFiles([file('lost.png', 10, 'image/png')]);
  assert.deepEqual(m.revoked, []);
  m.push(ai({ context: [] }), 3);
  assert.deepEqual(m.revoked, [], 'still waiting for the state to catch up');
  m.win.runTimers();
  assert.deepEqual(m.revoked, ['blob:lost.png']);
  assert.equal(m.tools.previewCount(), 0);
});

test('a preview seen once is revoked as soon as its chip disappears; clear removes all', async () => {
  const m = mount();
  await m.tools.addFiles([file('a.png', 2048, 'image/png'), file('b.png', 2048, 'image/png')]);
  m.push(ai({ context: [imageItem(), imageItem({ title: 'b.png' })] }), 3);
  assert.equal(D.byRole(m.root, 'context-preview').length, 2);
  m.push(ai({ context: [imageItem({ title: 'b.png' })] }), 4);
  assert.deepEqual(m.revoked, ['blob:a.png']);
  m.push(ai({ context: [] }), 5);
  assert.deepEqual(m.revoked, ['blob:a.png', 'blob:b.png']);
});

test('new context kinds normalize with safe defaults', () => {
  const n = V.normalizeAi({ context: [
    { kind: 'file', text: 'abc' },
    { kind: 'image', width: -3, height: 'x', bytes: 1.5, text: '숨김', chars: 9, title: 7 },
    { kind: 'bogus' },
    { kind: 'image', title: 'p.png', bytes: 10, width: 2, height: 3, mime: 'image/png' },
  ] }).context;
  assert.equal(n[0].kind, 'file');
  assert.equal(n[0].title, '파일');
  assert.equal(n[0].chars, 3);
  assert.equal(n[0].url, '');
  assert.equal(n[1].kind, 'image');
  assert.equal(n[1].title, '이미지');
  assert.equal(n[1].text, '');
  assert.equal(n[1].chars, 0);
  assert.deepEqual([n[1].bytes, n[1].width, n[1].height, n[1].mime], [0, 0, 0, '']);
  assert.equal(n[2].kind, 'page');
  assert.deepEqual([n[3].bytes, n[3].width, n[3].height, n[3].mime], [10, 2, 3, 'image/png']);
  assert.equal(V.normalizeAi({ context: [imageItem(), fileItem()] }).context_total_chars, 2);
});

test('sent messages list file and image names in the attachment line', () => {
  const messages = [{ id: 'a', role: 'user', text: '질문', status: 'complete', author: null, attachments: [
    { kind: 'file', title: 'notes.md', chars: 12 },
    { kind: 'image', title: 'shot.png', bytes: 2048, width: 10, height: 20 },
  ] }];
  for (const name of ['conversation', 'sidepanel']) {
    const doc = D.makeDoc();
    const api = D.fakeApi();
    P.PAGES[name]({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api, now: () => 1000 });
    api.push(ai({ messages }));
    const lines = D.byRole(doc.app, 'message-attachment');
    assert.deepEqual(lines.map((el) => el.textContent), ['첨부: notes.md', '첨부: shot.png']);
    assert.equal(D.one(doc.app, 'attach-file').textContent, '파일');
  }
  const att = V.normalizeAttachments([{ kind: 'image', title: 'x.png', bytes: 5, width: 1, height: 2 }, { kind: 'zzz' }]);
  assert.deepEqual(att.map((a) => [a.kind, a.bytes, a.width, a.height]), [['image', 5, 1, 2], ['page', 0, 0, 0]]);
});

test('hostile file names stay inert in chips, status and errors', async () => {
  const evil = '<img src=x onerror=alert(1)>.txt';
  const m = mount(ai({ context: [fileItem({ title: evil })] }));
  await m.tools.addFiles([file(evil, 5), file('<b>.exe', 5)]);
  assert.ok(!D.tags(m.root).includes('IMG'));
  assert.ok(!D.tags(m.root).includes('B'));
  assert.equal(D.one(m.root, 'context-title').textContent, evil);
  assert.ok(D.one(m.root, 'file-error').textContent.includes('<b>.exe'));
});

test('without an upload function the controls report it instead of failing', async () => {
  const doc = D.makeDoc();
  const api = D.fakeApi();
  const ctrl = V.createController({ api });
  const tools = V.agentControls(doc, ctrl, { win: D.fakeWin() });
  doc.app.appendChild(tools.el);
  ctrl.start();
  V.bind(ctrl, [tools]);
  api.push(ai());
  await tools.addFiles([file('a.txt', 5)]);
  assert.equal(D.one(doc.app, 'file-error').textContent, 'a.txt: 파일 올리기를 지금은 사용할 수 없습니다.');
});
