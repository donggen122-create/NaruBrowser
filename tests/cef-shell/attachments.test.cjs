'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const V = require(path.join(ext, 'ai-view.js'));

const idle = { available: true, enabled: false, mode: 'read', running: false, run_id: null, status: '', tools: [], approval: null };
const item = (over = {}) => ({ kind: 'page', tab_id: 3, title: '문서', url: 'https://doc.example:8080/a', text: '본문 내용', truncated: false, stale: false, chars: 5, ...over });
const ai = (over = {}) => D.sampleAi({ agent: idle, ...over });

function mount(name, state = ai(), opts = {}) {
  const doc = D.makeDoc();
  const api = D.fakeApi(opts.reply);
  const page = P.PAGES[name]({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api, now: () => 1000 });
  api.commands.length = 0;
  if (state) api.push(state);
  return { doc, api, page, root: doc.app };
}
const BOTH = ['conversation', 'sidepanel'];
const choices = [
  { tab_id: 3, title: '첫 탭', url: 'https://one.example/x', active: true },
  { tab_id: 9, title: '<b>둘째</b>', url: 'https://two.example:81/y', active: false },
];

test('attach group has three buttons that send the right commands', async () => {
  for (const name of BOTH) {
    const { root, api } = mount(name);
    assert.equal(D.one(root, 'read-page').textContent, '현재 탭');
    assert.equal(D.one(root, 'pick-tabs').textContent, '탭 고르기…');
    assert.equal(D.one(root, 'attach-selection').textContent, '선택한 글자');
    await D.one(root, 'read-page').click();
    await D.one(root, 'attach-selection').click();
    assert.deepEqual(api.commands, [{ type: 'ai_read_page' }, { type: 'ai_attach_selection' }]);
  }
});

test('all attach buttons are disabled while a response runs or tool use is on', async () => {
  for (const state of [ai({ running: true }), ai({ agent: { ...idle, running: true } }), ai({ agent: { ...idle, enabled: true } })]) {
    const { root, api } = mount('sidepanel', state);
    for (const role of ['read-page', 'pick-tabs', 'attach-selection']) {
      assert.equal(D.one(root, role).disabled, true, role);
      await D.one(root, role).click();
    }
    assert.deepEqual(api.commands, []);
  }
});

test('tab picker: list command, rows with host and current marker, attach selected ids', async () => {
  for (const name of BOTH) {
    const { root, api } = mount(name);
    assert.equal(D.one(root, 'tab-dialog').hidden, true);
    await D.one(root, 'pick-tabs').click();
    assert.deepEqual(api.commands, [{ type: 'ai_list_tabs' }]);
    api.commands.length = 0;
    api.push(ai({ tab_choices: choices }), 2);
    assert.equal(D.one(root, 'tab-dialog').hidden, false);
    const titles = D.byRole(root, 'tab-choice-title');
    assert.deepEqual(titles.map((el) => el.textContent), ['첫 탭', '<b>둘째</b>']);
    assert.deepEqual(D.byRole(root, 'tab-choice-host').map((el) => el.textContent), ['one.example', 'two.example:81']);
    assert.equal(D.byRole(root, 'tab-choice-active').length, 1);
    assert.ok(!D.tags(root).includes('B'));
    // nothing checked -> nothing sent
    await D.one(root, 'attach-tabs').click();
    assert.deepEqual(api.commands, []);
    const boxes = D.byRole(root, 'tab-choice-box');
    boxes[1].checked = true; await boxes[1].fire('change');
    boxes[0].checked = true; await boxes[0].fire('change');
    await D.one(root, 'attach-tabs').click();
    assert.deepEqual(api.commands, [{ type: 'ai_attach_tabs', tab_ids: [3, 9] }]);
    assert.equal(D.one(root, 'tab-dialog').hidden, true, 'closes after success');
  }
});

test('tab picker: cancel sends nothing and closes; reopening starts unchecked', async () => {
  const { root, api } = mount('conversation');
  await D.one(root, 'pick-tabs').click();
  api.push(ai({ tab_choices: choices }), 2);
  const box = D.byRole(root, 'tab-choice-box')[0];
  box.checked = true; await box.fire('change');
  api.commands.length = 0;
  await D.one(root, 'cancel-tabs').click();
  assert.deepEqual(api.commands, []);
  assert.equal(D.one(root, 'tab-dialog').hidden, true);
  await D.one(root, 'pick-tabs').click();
  api.push(ai({ tab_choices: choices }), 3);
  assert.equal(D.byRole(root, 'tab-choice-box')[0].checked, false);
});

test('tab picker: empty choices show a message and disable attach', async () => {
  const { root } = mount('sidepanel');
  await D.one(root, 'pick-tabs').click();
  assert.equal(D.one(root, 'tab-dialog').hidden, false);
  assert.equal(D.one(root, 'tab-choices-empty').hidden, false);
  assert.equal(D.one(root, 'attach-tabs').disabled, true);
  assert.equal(D.byRole(root, 'tab-choice-box').length, 0);
});

test('tab picker: a failed list command does not leave the dialog open', async () => {
  const { root } = mount('sidepanel', ai(), { reply: () => ({ ok: false, error: '탭 목록 실패' }) });
  await D.one(root, 'pick-tabs').click();
  assert.equal(D.one(root, 'tab-dialog').hidden, true);
  assert.equal(D.one(root, 'error').textContent, '탭 목록 실패');
});

test('chips show kind, title, host, chars, markers, total; detach and clear payloads', async () => {
  const state = ai({
    context: [
      item(),
      item({ kind: 'selection', tab_id: 4, title: '글 일부', url: 'https://b.example/', text: '가'.repeat(900), truncated: true, stale: true, chars: 1234 }),
    ],
    context_total_chars: 1239,
  });
  for (const name of BOTH) {
    const { root, api } = mount(name, state);
    assert.equal(D.one(root, 'context-card').hidden, false);
    const kinds = D.byRole(root, 'context-kind');
    assert.deepEqual(kinds.map((el) => el.attributes['data-kind']), ['page', 'selection']);
    assert.ok(kinds[0].textContent.includes('본문'));
    assert.ok(kinds[1].textContent.includes('선택한 글자'));
    assert.deepEqual(D.byRole(root, 'context-title').map((el) => el.textContent), ['문서', '글 일부']);
    assert.deepEqual(D.byRole(root, 'context-host').map((el) => el.textContent), ['doc.example:8080', 'b.example']);
    assert.deepEqual(D.byRole(root, 'context-chars').map((el) => el.textContent), ['5자', '1,234자']);
    const trunc = D.byRole(root, 'context-truncated');
    assert.deepEqual(trunc.map((el) => el.hidden), [true, false]);
    const stale = D.byRole(root, 'context-stale');
    assert.deepEqual(stale.map((el) => el.hidden), [true, false]);
    assert.ok(stale[1].textContent.length > 0);
    assert.equal(D.byRole(root, 'context-chip')[1].attributes['data-stale'], 'true');
    assert.equal(D.one(root, 'context-total').textContent, '합계 1,239 / 60,000자');
    const preview = D.byRole(root, 'context-text');
    assert.equal(preview[0].textContent, '본문 내용');
    assert.equal(Array.from(preview[1].textContent).length, 601, 'beginning only, with ellipsis');
    await D.byRole(root, 'detach-context')[1].click();
    assert.deepEqual(api.commands, [{ type: 'ai_detach_context', index: 1 }]);
    api.commands.length = 0;
    await D.one(root, 'clear-context').click();
    assert.deepEqual(api.commands, [{ type: 'ai_clear_context' }]);
  }
});

test('stale page chip uses the page-changed wording; over-limit total is flagged', () => {
  const { root } = mount('sidepanel', ai({ context: [item({ stale: true })], context_total_chars: 61000 }));
  assert.equal(D.one(root, 'context-stale').textContent, '이후 페이지가 바뀌었습니다');
  assert.ok(D.one(root, 'context-total').textContent.includes('한도'));
});

test('no context: card hidden, clear disabled, total falls back to summed chars', async () => {
  const { root, api } = mount('conversation');
  assert.equal(D.one(root, 'context-card').hidden, true);
  assert.equal(D.one(root, 'clear-context').disabled, true);
  await D.one(root, 'clear-context').click();
  assert.deepEqual(api.commands, []);
  assert.equal(V.normalizeAi({ context: [item({ chars: 10 }), item({ chars: 7 })] }).context_total_chars, 17);
});

test('detach and clear are blocked while running', async () => {
  const { root, api } = mount('sidepanel', ai({ running: true, context: [item()] }));
  assert.equal(D.one(root, 'clear-context').disabled, true);
  await D.byRole(root, 'detach-context')[0].click();
  await D.one(root, 'clear-context').click();
  assert.deepEqual(api.commands, []);
});

test('sent user messages list their attachments; none when absent; stale marked', () => {
  const messages = [
    { id: 'a', role: 'user', text: '질문', status: 'complete', author: null, attachments: [
      { kind: 'page', title: '문서', url: 'https://doc.example:8080/a', stale: false, chars: 5 },
      { kind: 'selection', title: '글 일부', url: 'https://b.example/', stale: true, chars: 9 },
    ] },
    { id: 'b', role: 'assistant', text: '답', status: 'complete', author: { provider: 'openai-codex', model: 'm' }, attachments: [{ title: '무시' }] },
    { id: 'c', role: 'user', text: '옛 메시지', status: 'complete', author: null },
  ];
  for (const name of BOTH) {
    const { root } = mount(name, ai({ messages }));
    const lines = D.byRole(root, 'message-attachment');
    assert.equal(lines.length, 2);
    assert.equal(lines[0].textContent, '첨부: 문서 (doc.example:8080)');
    assert.equal(lines[0].attributes['data-stale'], 'false');
    assert.ok(lines[1].textContent.startsWith('첨부: 글 일부 (b.example)'));
    assert.ok(lines[1].textContent.length > '첨부: 글 일부 (b.example)'.length);
    assert.equal(lines[1].attributes['data-stale'], 'true');
    const lists = D.byRole(root, 'message-attachments');
    assert.deepEqual(lists.map((el) => el.hidden), [false, true, true]);
  }
});

test('old context shapes (object / null / junk) normalize to arrays', () => {
  assert.deepEqual(V.normalizeAi({ context: null }).context, []);
  assert.deepEqual(V.normalizeAi({}).context, []);
  assert.deepEqual(V.normalizeAi({ context: 'x' }).context, []);
  const one = V.normalizeAi({ context: { title: '옛', url: 'https://old.example/', text: 'abc', truncated: true } }).context;
  assert.equal(one.length, 1);
  assert.equal(one[0].kind, 'page');
  assert.equal(one[0].chars, 3);
  assert.equal(one[0].truncated, true);
  assert.equal(one[0].stale, false);
  assert.deepEqual(V.normalizeAi({ context: [null, 4, item()] }).context.length, 1);
  const { root } = mount('sidepanel', { ...ai(), context: { title: '옛', url: 'https://old.example/', text: 'abc', truncated: false } });
  assert.equal(D.one(root, 'context-title').textContent, '옛');
  assert.deepEqual(V.normalizeTabChoices([{ tab_id: -1 }, { tab_id: 2, title: 7, url: 'x', active: 1 }]), [{ tab_id: 2, title: '', url: 'x', active: false }]);
});

test('hostile titles, hosts and text in chips, dialog and messages stay inert', async () => {
  const evil = '<img src=x onerror=alert(1)>';
  const state = ai({
    context: [item({ title: evil, url: `https://x.example/?q=${evil}`, text: evil })],
    tab_choices: [{ tab_id: 1, title: evil, url: 'https://y.example/', active: true }],
    messages: [{ id: 'a', role: 'user', text: evil, status: 'complete', author: null, attachments: [{ kind: 'page', title: evil, url: 'https://z.example/', stale: true, chars: 1 }] }],
  });
  for (const name of BOTH) {
    const { root } = mount(name, state);
    await D.one(root, 'pick-tabs').click();
    assert.ok(!D.tags(root).includes('IMG'));
    assert.equal(D.one(root, 'context-title').textContent, evil);
    assert.equal(D.one(root, 'context-text').textContent, evil);
    assert.equal(D.one(root, 'tab-choice-title').textContent, evil);
    assert.ok(D.one(root, 'message-attachment').textContent.startsWith(`첨부: ${evil} (z.example)`));
  }
});
