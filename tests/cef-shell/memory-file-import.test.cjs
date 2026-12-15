'use strict';
// Memory settings: picking a local .md/.markdown/.txt file only fills the import box.
const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');

const flush = () => new Promise((resolve) => setImmediate(resolve));
const bytes = (text) => new TextEncoder().encode(text).buffer;
const file = (name, content, size) => ({ name, size: size ?? (content instanceof ArrayBuffer ? content.byteLength : Buffer.byteLength(content)), arrayBuffer: async () => (content instanceof ArrayBuffer ? content : bytes(content)) });
const memory = { enabled: true, items: [], trash: [], used_chars: 0, limit_chars: 4000, omitted: 0, error: null };

async function open(reply) {
  const { api, page, root, win } = D.mountSettings({ hash: '#memory', api: D.fakeApi(reply) });
  assert.equal(api.subscribers.size, 1);
  api.push(D.sampleAi({ memory }));
  await flush();
  assert.deepEqual(api.commands.splice(0), [{ type: 'ai_status' }]);
  await D.one(root, 'memory-import-open').click();
  const q = (role) => D.one(root, role);
  const pick = async (f) => { q('memory-import-file').files = [f]; await q('memory-import-file').fire('change'); await flush(); };
  return { api, page, root, win, q, pick };
}
const type = (el, value) => { el.value = value; return el.fire('input'); };

test('file import: reading fills the box, accessible name is Korean, nothing is sent until 가져오기 실행', async () => {
  const m = await open();
  assert.equal(m.q('memory-import-file').attributes['aria-label'], '가져올 Markdown 파일');
  let pickerClicks = 0;
  m.q('memory-import-file').addEventListener('click', () => { pickerClicks++; });
  await m.q('memory-import-pick').click();
  assert.equal(pickerClicks, 1);
  await m.pick(file('기억.md', '- 하나\n* 둘\n'));
  assert.equal(m.q('memory-import-text').value, '- 하나\n* 둘\n');
  assert.equal(m.q('memory-import-send').disabled, false);
  assert.deepEqual(m.api.commands, []);
  await type(m.q('memory-import-text'), '- 하나\n* 둘\n- 고침');
  await m.q('memory-import-send').click();
  assert.deepEqual(m.api.commands, [{ type: 'ai_memory_import', markdown: '- 하나\n* 둘\n- 고침' }]);
});

test('file import: wrong type, too large, bad UTF-8 and empty files leave the written text alone and send nothing', async () => {
  const m = await open();
  await type(m.q('memory-import-text'), '- 내가 쓴 글');
  const limit = 2 * 1024 * 1024;
  const invalid = [
    [file('a.pdf', '- x'), /파일만 가져올 수/],
    [file('big.md', '- x', limit + 1), /2 MiB 이하/],
    [file('euc.txt', Uint8Array.of(0xb0, 0xa1, 0xff).buffer), /UTF-8/],
    [file('빈.md', '  \n'), /가져올 글이 없습니다/],
    [file('escaped.markdown', '"'.repeat(limit / 2)), /명령 크기 한도/],
  ];
  for (const [f, reason] of invalid) {
    await m.pick(f);
    assert.equal(m.q('memory-import-error').hidden, false);
    assert.match(m.q('memory-import-error').textContent, reason);
    assert.match(m.q('memory-import-error').textContent, /입력란은 그대로입니다/);
    assert.equal(m.q('memory-import-text').value, '- 내가 쓴 글');
  }
  const pasted = '"'.repeat(limit / 2);
  await type(m.q('memory-import-text'), pasted);
  await m.q('memory-import-send').click();
  assert.match(m.q('memory-import-error').textContent, /명령 크기 한도/);
  assert.equal(m.q('memory-import-text').value, pasted);
  assert.deepEqual(m.api.commands, []);
});

test('file import: existing text is kept (file is appended), never replaced', async () => {
  const m = await open();
  await type(m.q('memory-import-text'), '- 먼저 쓴 글');
  await m.pick(file('b.txt', '- 파일 글\n'));
  assert.equal(m.q('memory-import-text').value, '- 먼저 쓴 글\n- 파일 글\n');
  assert.match(m.q('memory-import-file-status').textContent, /이미 적은 글 뒤에/);
});

test('saving an import submits once and keeps edits made while it is pending', async () => {
  let finish;
  const m = await open(cmd => cmd.type === 'ai_memory_import'
    ? new Promise(resolve => { finish = resolve; }) : { ok:true, revision:1 });
  await m.pick(file('note.md', '- 처음 파일'));
  const save = m.q('memory-import-send');
  const pending = save.click();
  await flush();
  await type(m.q('memory-import-text'), '- 다음에 저장할 글');
  assert.equal(save.disabled, true);
  await save.click();
  finish({ ok:true, revision:2 });
  await pending;
  assert.deepEqual(m.api.commands, [{type:'ai_memory_import', markdown:'- 처음 파일'}]);
  assert.equal(m.q('memory-import-text').value, '- 다음에 저장할 글');
  assert.equal(m.q('memory-import').hidden, false);
  assert.equal(save.disabled, false);
});

test('file import drops late reads after typing, reselecting, cancelling or leaving the route', async () => {
  const m = await open();
  let release;
  const slow = { name: 'slow.md', size: 4, arrayBuffer: () => new Promise((resolve) => { release = () => resolve(bytes('- 느림')); }) };
  m.q('memory-import-file').files = [slow];
  m.q('memory-import-file').fire('change');
  await flush();
  await type(m.q('memory-import-text'), '- 직접 입력');
  release(); await flush();
  assert.equal(m.q('memory-import-text').value, '- 직접 입력');

  m.q('memory-import-file').files = [slow];
  m.q('memory-import-file').fire('change');
  await flush();
  const stale = release;
  await m.pick(file('new.md', '- 최신'));
  stale(); await flush();
  assert.equal(m.q('memory-import-text').value, '- 직접 입력\n- 최신');

  m.q('memory-import-file').files = [slow];
  m.q('memory-import-file').fire('change');
  await flush();
  await m.q('memory-import-cancel').click();
  release(); await flush();
  assert.equal(m.q('memory-import-text').value, '- 직접 입력\n- 최신');
  assert.deepEqual(m.api.commands, []);

  await m.q('memory-import-open').click();
  const draft = m.q('memory-import-text');
  const picker = m.q('memory-import-file');
  picker.files = [slow];
  const pending = picker.fire('change');
  await m.win.setHash('general');
  assert.equal(m.api.subscribers.size, 0);
  assert.equal(D.byRole(m.root, 'memory-import-text').length, 0);
  release();
  await pending;
  assert.equal(draft.value, '- 직접 입력\n- 최신');
  assert.deepEqual(m.api.commands, []);
});
