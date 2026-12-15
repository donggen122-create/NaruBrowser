'use strict';
// C8 memory UI: settings "기억" section, message "기억하기", ai.memory normalization.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const V = require(path.join(ext, 'ai-view.js'));
const { createController } = require(path.join(ext, 'ai', 'controller.js'));
const { memoryToolsView } = require(path.join(ext, 'ai', 'memory.js'));

const flush = () => new Promise((resolve) => setImmediate(resolve));
const mem = (over = {}) => ({
  enabled: true, items: [], trash: [], used_chars: 0, limit_chars: 4000, omitted: 0, error: null, ...over,
});
const item = (id, text, over = {}) => ({
  id, text, enabled: true, source: { kind: 'user', conversation_id: '', message_id: '', title: '' }, updated_at_ms: 1794470000000, ...over,
});
const withMemory = (memory, over = {}) => D.sampleAi({ memory, ...over });

async function mountMemory({ ai, reply, chrome, hash = '#memory' } = {}) {
  const f = D.mountSettings({ hash, chrome, api: D.fakeApi(reply) });
  assert.equal(f.api.subscribers.size, 1);
  f.api.push(ai ?? D.sampleAi());
  await flush();
  assert.deepEqual(f.api.commands.splice(0), [{ type: 'ai_status' }]);
  return f;
}

function mountConversation(name, { ai, reply } = {}) {
  const doc = D.makeDoc(); const api = D.fakeApi(reply); const chrome = D.fakeChrome(); const win = D.fakeWin();
  P.PAGES[name]({ doc, win, chrome, api });
  api.commands.length = 0;
  api.push(ai);
  return { api, root: doc.app };
}

function mountTools(t, ai, reply, onOpenConversation) {
  const { doc, api, win, page } = D.mountSettings({ api: D.fakeApi(reply) });
  assert.equal(api.subscribers.size, 0);
  const lifetime = new AbortController();
  const ctrl = createController({ api });
  const view = memoryToolsView(doc, ctrl, { win, signal: lifetime.signal, onOpenConversation });
  doc.body.appendChild(view.el);
  const unbind = ctrl.onChange(view.render);
  ctrl.start();
  api.push(ai);
  assert.deepEqual(api.commands.splice(0), [{ type: 'ai_status' }]);
  t.after(() => { lifetime.abort(); unbind(); ctrl.stop(); page.dispose(); });
  return { root: view.el, api, lifetime };
}

async function mountExport(t, ai) {
  const { root, doc, win, api, page } = D.mountSettings({ hash: '#memory-tools' });
  t.after(() => page.dispose());
  const blobs = [];
  const revoked = [];
  const anchors = [];
  win.Blob = Blob;
  win.URL = {
    createObjectURL(blob) { blobs.push(blob); return `blob:naru/${blobs.length}`; },
    revokeObjectURL(url) { revoked.push(url); },
  };
  const create = doc.createElement;
  doc.createElement = (tag) => {
    const el = create(tag);
    if (tag === 'a') {
      const click = el.click.bind(el);
      el.click = () => {
        if (el.getAttribute('download')) anchors.push(el);
        return click();
      };
    }
    return el;
  };
  // pages.js loads the advanced view with a dynamic import before subscribing.
  for (let attempt = 0; attempt < 100 && !D.byRole(root, 'memory-export').length; attempt++) {
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  const section = doc.getElementById('memory-tools');
  assert.ok(section, '#memory-tools settings section mounted');
  D.one(section, 'memory-export');
  assert.equal(win.location.hash, '#memory-tools');
  assert.equal(api.subscribers.size, 1);
  api.push(ai);
  assert.deepEqual(api.commands.splice(0), [{ type: 'ai_status' }]);
  assert.deepEqual(blobs, []);
  assert.deepEqual(anchors, []);
  return { root: section, win, api, blobs, revoked, anchors };
}

const byAttr = (root, name, value) => D.all(root, (node) => node.getAttribute(name) === value);
const dialog = (root, title) => {
  const matches = byAttr(root, 'role', 'dialog').filter((el) => el.children[0].textContent === title);
  assert.equal(matches.length, 1);
  return matches[0];
};
const cancel = (dialog) => D.all(dialog, (el) => el.tagName === 'BUTTON' && el.textContent === '취소' && !el.hidden)[0];
const input = (el, value) => { el.value = value; return el.fire('input'); };

// ---- normalization -----------------------------------------------------------------------

test('normalizeAi gives safe memory defaults when the host sends none', () => {
  for (const raw of [undefined, null, 'x', [], {}]) {
    const m = V.normalizeAi(raw === undefined ? {} : { memory: raw }).memory;
    assert.deepEqual(m, { enabled: true, items: [], trash: [], used_chars: 0, limit_chars: 4000, omitted: 0, error: '' });
  }
});

test('normalizeMemory keeps valid fields and drops malformed entries', () => {
  const m = V.normalizeMemory({
    enabled: false,
    items: [item('a', '하나', { source: { kind: 'message', conversation_id: 'c1', message_id: 'm1', title: '제목' } }), null, { id: 'x' }, { id: '', text: 't' },
      { id: 'b', text: '둘', enabled: false, source: { kind: 'weird' }, updated_at_ms: 'soon' }],
    trash: [{ id: 't1', text: '버림', deleted_at_ms: 5 }, { text: 'no id' }],
    used_chars: 12, limit_chars: 0, omitted: -1, error: '파일 손상',
  });
  assert.equal(m.enabled, false);
  assert.deepEqual(m.items.map((i) => i.id), ['a', 'b']);
  assert.deepEqual(m.items[0].source, { kind: 'message', conversation_id: 'c1', message_id: 'm1', title: '제목' });
  assert.equal(m.items[1].enabled, false);
  assert.equal(m.items[1].source.kind, 'user');
  assert.equal(m.items[1].updated_at_ms, null);
  assert.deepEqual(m.trash, [{ id: 't1', text: '버림', deleted_at_ms: 5 }]);
  assert.equal(m.used_chars, 12);
  assert.equal(m.limit_chars, 4000);
  assert.equal(m.omitted, 0);
  assert.equal(m.error, '파일 손상');
});

// ---- settings section --------------------------------------------------------------------

test('#memory opens the overview and shows empty state without ai.memory', async () => {
  const { root } = await mountMemory({ ai: D.sampleAi() });
  assert.ok(D.all(root, (el) => el.tagName === 'H1' && el.textContent === '개요').length);
  assert.equal(D.byRole(root, 'memory-enable').length, 0);
  assert.equal(D.byRole(root, 'memory-export').length, 0);
  assert.equal(D.byRole(root, 'recall-search').length, 0);
  assert.equal(D.one(root, 'memory-empty').textContent, '저장된 기억이 없습니다.');
  assert.equal(D.one(root, 'memory-usage').textContent, '0 / 4,000자');
  assert.equal(D.one(root, 'memory-omitted').hidden, true);
  assert.equal(D.one(root, 'memory-error').hidden, true);
  assert.equal(D.one(root, 'memory-trash-toggle').textContent, '휴지통(0)');
});

test('usage, omitted count and state error are shown', async () => {
  const { root } = await mountMemory({ ai: withMemory(mem({ used_chars: 1234, omitted: 2, error: '기억 파일이 손상되어 비웠습니다.', items: [item('a', '하나')] })) });
  assert.equal(D.one(root, 'memory-usage').hidden, true);
  assert.equal(D.one(root, 'memory-omitted').hidden, false);
  assert.match(D.one(root, 'memory-omitted').textContent, /일부 기억 2개가 빠졌습니다/);
  assert.equal(D.one(root, 'memory-error').hidden, false);
  assert.equal(D.one(root, 'memory-error').textContent, '기억 파일이 손상되어 비웠습니다.');
});

test('#memory-configure sends ai_memory_enable explicitly and follows the host state', async () => {
  const { root, api } = await mountMemory({ hash: '#memory-configure', ai: withMemory(mem()) });
  const [row] = byAttr(root, 'data-settings-row', 'memory-enabled');
  const [toggle] = byAttr(row, 'role', 'switch');
  assert.equal(toggle.getAttribute('aria-checked'), 'true');
  await toggle.click();
  assert.deepEqual(api.commands, [{ type: 'ai_memory_enable', enabled: false }]);
  assert.equal(toggle.getAttribute('aria-checked'), 'true');
  api.push(withMemory(mem({ enabled: false })), 2);
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  const [link] = byAttr(root, 'href', '#memory-tools');
  assert.equal(link.textContent, '고급 메모리 관리');
});

test('rows show text, source label, time, enabled toggle; HTML-special text stays inert', async () => {
  const evil = '<img src=x onerror=alert(1)> & "q"';
  const { root } = await mountMemory({ ai: withMemory(mem({ items: [
    item('a', evil),
    item('b', '대화에서', { source: { kind: 'message', conversation_id: 'c1', message_id: 'm1', title: '<b>제목</b>' } }),
    item('c', '가져온 것', { source: { kind: 'import', conversation_id: '', message_id: '', title: '' }, enabled: false }),
  ] })) });
  const rows = D.byRole(root, 'memory-list')[0].children;
  assert.equal(rows.length, 3);
  assert.equal(D.one(rows[0], 'memory-item-text').textContent, evil);
  assert.equal(D.one(rows[0], 'memory-source').textContent, '직접 입력');
  assert.equal(D.one(rows[0], 'memory-source').hidden, false);
  assert.equal(D.one(rows[0], 'memory-source-link').hidden, true);
  assert.ok(D.one(rows[0], 'memory-time').textContent.length > 0);
  assert.equal(D.one(rows[1], 'memory-source-link').textContent, '대화: <b>제목</b>');
  assert.equal(D.one(rows[1], 'memory-source-link').hidden, false);
  assert.equal(D.one(rows[1], 'memory-source').hidden, true);
  assert.equal(D.one(rows[2], 'memory-source').textContent, '가져옴');
  assert.equal(D.one(rows[2], 'memory-item-enable').checked, false);
  assert.equal(D.one(rows[0], 'memory-item-enable').checked, true);
  assert.ok(!D.tags(root).includes('B') && !D.tags(root).includes('IMG'));
});

test('a message source without a title says 삭제된 대화', async () => {
  const { root } = await mountMemory({ ai: withMemory(mem({ items: [item('b', 'x', { source: { kind: 'message', conversation_id: 'c1', message_id: 'm1', title: '' } })] })) });
  assert.equal(D.one(root, 'memory-source-link').textContent, '대화: 삭제된 대화');
});

test('clicking the source link selects that conversation and opens the conversation page', async () => {
  const { root, api, chrome } = await mountMemory({ ai: withMemory(mem({ items: [item('b', 'x', { source: { kind: 'message', conversation_id: 'c2', message_id: 'm9', title: '둘째' } })] })) });
  await D.one(root, 'memory-source-link').click();
  assert.deepEqual(api.commands, [{ type: 'ai_select_conversation', id: 'c2' }]);
  assert.deepEqual(chrome.log.updated, [[7, { url: 'chrome-extension://naru/conversation.html' }]]);
  assert.equal(D.one(root, 'memory-message').hidden, true);
});

test('memorySourceTarget accepts only exactly v1:<row id>:<time> of a message source', () => {
  const src = (message_id, over = {}) => ({ kind: 'message', conversation_id: 'c1', message_id, title: '', ...over });
  assert.deepEqual(V.memorySourceTarget(src('v1:20:1300')), { conversationId: 'c1', rowId: 20, at: 1300 });
  for (const bad of [src('m9'), src('v1:20'), src('v1:20:'), src('v1::5'), src('v1:-1:5'), src('v1:1.5:5'), src('v1:20:1300:9'), src(' v1:20:1300'), src('V1:20:1300'),
    src('v1:1234567890123456:5'), src('v1:20:1300', { conversation_id: '' }), src('v1:20:1300', { kind: 'import' }), src('v1:20:1300', { kind: 'user' }), null, undefined]) {
    assert.equal(V.memorySourceTarget(bad), null, JSON.stringify(bad));
  }
});

test('a v1 source link selects the conversation and opens a new conversation page with the ids of the row only', async () => {
  const source = { kind: 'message', conversation_id: 'c 2/x', message_id: 'v1:20:1300', title: '둘째' };
  const { root, api, chrome } = await mountMemory({ ai: withMemory(mem({ items: [item('b', '비밀스러운 기억 내용', { source })] })) });
  await D.one(root, 'memory-source-link').click();
  assert.deepEqual(api.commands, [{ type: 'ai_select_conversation', id: 'c 2/x' }]);
  assert.deepEqual(chrome.log.updated, [[7, { url: 'chrome-extension://naru/conversation.html#naru-memory-source=20.1300.c%202%2Fx' }]]);
  assert.ok(!JSON.stringify(chrome.log.updated).includes('비밀스러운'), 'no note text in the address');
  assert.deepEqual(chrome.log.messages.filter((m) => m.type === 'naru:memory-source-open'), []);
});

test('restoring a conversation without a source receipt delivers the fragment only to the original active tab', async () => {
  const source = { kind: 'message', conversation_id: 'c2', message_id: 'v1:20:1300', title: '둘째' };
  for (const url of ['chrome-extension://naru/conversation.html', 'https://example.test/']) {
    const chrome = D.fakeChrome();
    chrome.openTabs.push({ id: 3, windowId: 9, url: 'chrome-extension://naru/conversation.html', discarded: true });
    chrome.runtime.sendMessage = async () => undefined;
    chrome.tabs.get = async () => ({id: 3, active: true, url});
    const { root } = await mountMemory({ chrome, ai: withMemory(mem({ items: [item('b', 'x', { source })] })) });
    await D.one(root, 'memory-source-link').click();
    const updates = [[3, {active: true}]];
    if (url.startsWith('chrome-extension:')) updates.push([3, {url: url + '#naru-memory-source=20.1300.c2'}]);
    assert.deepEqual(chrome.log.updated, updates);
  }
});

test('a v1 source link brings an open conversation tab forward without reloading it, and tells it the ids', async () => {
  const source = { kind: 'message', conversation_id: 'c2', message_id: 'v1:20:1300', title: '둘째' };
  const { root, chrome } = await mountMemory({ ai: withMemory(mem({ items: [item('b', 'x', { source })] })) });
  chrome.openTabs.push({ id: 3, windowId: 9, url: 'chrome-extension://naru/conversation.html' });
  await D.one(root, 'memory-source-link').click();
  assert.deepEqual(chrome.log.updated, [[3, { active: true }]], 'the open page keeps its draft: no new address');
  assert.deepEqual(chrome.log.windows, [[9, { focused: true }]]);
  assert.deepEqual(chrome.log.messages.filter((m) => m.type === 'naru:memory-source-open'), [{ type: 'naru:memory-source-open', tab_id: 3, conversation_id: 'c2', row_id: 20, row_at: 1300 }]);
  assert.equal(chrome.log.created.length, 0, 'no second conversation tab');
});

test('an old source link still only opens its conversation (no fragment, no message), also in an open tab', async () => {
  const source = { kind: 'message', conversation_id: 'c2', message_id: 'm9', title: '둘째' };
  const { root, chrome } = await mountMemory({ ai: withMemory(mem({ items: [item('b', 'x', { source })] })) });
  chrome.openTabs.push({ id: 3, windowId: 9, url: 'chrome-extension://naru/conversation.html' });
  await D.one(root, 'memory-source-link').click();
  assert.deepEqual(chrome.log.updated, [[3, { active: true }]]);
  assert.deepEqual(chrome.log.messages.filter((m) => m.type === 'naru:memory-source-open'), []);
});

test('a failed source link shows the error in place and does not navigate', async () => {
  const { root, chrome } = await mountMemory({
    ai: withMemory(mem({ items: [item('b', 'x', { source: { kind: 'message', conversation_id: 'gone', message_id: 'm9', title: '' } })] })),
    reply: () => ({ ok: false, error: '대화를 찾지 못했습니다.' }),
  });
  await D.one(root, 'memory-source-link').click();
  assert.equal(D.one(root, 'memory-message').textContent, '대화를 찾지 못했습니다.');
  assert.deepEqual(chrome.log.updated, []);
});

test('search filters client-side, case-insensitive, without sending commands', async () => {
  const { root, api } = await mountMemory({ ai: withMemory(mem({ items: [item('a', 'I like Tea'), item('b', '커피를 좋아함'), item('c', 'tea time at 5')] })) });
  const rows = () => D.byRole(root, 'memory-list')[0].children.map((r) => D.one(r, 'memory-item-text').textContent);
  await input(D.one(root, 'memory-search'), 'TEA');
  assert.deepEqual(rows(), ['I like Tea', 'tea time at 5']);
  await input(D.one(root, 'memory-search'), '커피');
  assert.deepEqual(rows(), ['커피를 좋아함']);
  await input(D.one(root, 'memory-search'), '없는말');
  assert.deepEqual(rows(), []);
  assert.equal(D.one(root, 'memory-empty').hidden, false);
  assert.equal(D.one(root, 'memory-empty').textContent, '검색에 일치하는 기억이 없습니다. 다른 단어로 찾거나 검색어를 지워 보세요.');
  await input(D.one(root, 'memory-search'), '');
  assert.equal(rows().length, 3);
  assert.deepEqual(api.commands, []);
});

test('memory search folds NFC Korean and whitespace and keeps the empty hint', async () => {
  const { root, api } = await mountMemory({ ai: withMemory(mem({ items: [item('a', '한국어  커피\n좋아함'), item('b', 'other')] })) });
  const rows = () => D.byRole(root, 'memory-list')[0].children.map((r) => D.one(r, 'memory-item-text').textContent);
  await input(D.one(root, 'memory-search'), '한국어'.normalize('NFD') + ' 커피 좋아');
  assert.equal(rows().length, 1);
  await input(D.one(root, 'memory-search'), '  ');
  assert.equal(rows().length, 2);
  await input(D.one(root, 'memory-search'), 'zzz');
  assert.match(D.one(root, 'memory-empty').textContent, /지워 보세요/);
  assert.deepEqual(api.commands, []);
});

test('add modal opens and focuses the editor, ignores empty text and closes after saving trimmed text', async () => {
  const { root, api, doc } = await mountMemory({ ai: withMemory(mem()) });
  const opener = D.one(root, 'memory-add-open');
  const modal = dialog(root, '기억 추가');
  assert.equal(modal.hidden, true);
  await opener.click();
  const text = D.one(modal, 'memory-add-text');
  assert.equal(modal.hidden, false);
  assert.equal(doc.activeElement, text);
  assert.equal(text.attributes.maxlength, '1000'); // HTML counts UTF-16 code units, the store counts Unicode code points.
  assert.equal(D.one(root, 'memory-add-count').textContent, '0 / 500');
  assert.equal(D.one(root, 'memory-add-save').disabled, true);
  await D.one(root, 'memory-add-save').click();
  assert.deepEqual(api.commands, []);
  await input(text, '🎵'.repeat(500));
  assert.equal(D.one(root, 'memory-add-count').textContent, '500 / 500');
  assert.equal(D.one(root, 'memory-add-save').disabled, false);
  await input(text, '  나는 채식을 합니다  ');
  await D.one(root, 'memory-add-save').click();
  assert.deepEqual(api.commands, [{ type: 'ai_memory_add', text: '나는 채식을 합니다' }]);
  assert.equal(text.value, '');
  assert.equal(D.one(root, 'memory-add-count').textContent, '0 / 500');
  assert.equal(D.one(root, 'memory-add-error').hidden, true);
  assert.equal(modal.hidden, true);
  assert.equal(doc.activeElement, opener);
});

test('add modal refuses over 500 characters locally', async () => {
  const { root, api } = await mountMemory({ ai: withMemory(mem()) });
  await D.one(root, 'memory-add-open').click();
  await input(D.one(root, 'memory-add-text'), '가'.repeat(501));
  assert.equal(D.one(root, 'memory-add-count').textContent, '501 / 500');
  await D.one(root, 'memory-add-save').click();
  assert.deepEqual(api.commands, []);
  assert.match(D.one(root, 'memory-add-error').textContent, /500자/);
});

test('a secret refusal comes back in place and keeps the typed text', async () => {
  const { root, api } = await mountMemory({ ai: withMemory(mem()), reply: () => ({ ok: false, error: '비밀값으로 보이는 글은 저장하지 않습니다.' }) });
  await D.one(root, 'memory-add-open').click();
  await input(D.one(root, 'memory-add-text'), 'api_key = abc');
  await D.one(root, 'memory-add-save').click();
  assert.equal(api.commands.length, 1);
  const error = D.one(root, 'memory-add-error');
  assert.equal(error.hidden, false);
  assert.equal(error.textContent, '비밀값으로 보이는 글은 저장하지 않습니다.');
  assert.equal(D.one(root, 'memory-add-text').value, 'api_key = abc');
  const modal = dialog(root, '기억 추가');
  assert.equal(modal.hidden, false);
  await cancel(modal).click();
  assert.equal(modal.hidden, true);
  assert.equal(api.commands.length, 1);
});

test('toggle, edit and delete send update / delete commands', async () => {
  const { root, api } = await mountMemory({ ai: withMemory(mem({ items: [item('a', '하나'), item('b', '둘')] })) });
  const [first, second] = D.byRole(root, 'memory-list')[0].children;
  const toggle = D.one(first, 'memory-item-enable');
  toggle.checked = false;
  await toggle.fire('change');
  assert.deepEqual(api.commands[0], { type: 'ai_memory_update', id: 'a', enabled: false });
  assert.equal(toggle.checked, true, 'follows the host state');
  await D.one(second, 'memory-delete').click();
  assert.deepEqual(api.commands[1], { type: 'ai_memory_delete', id: 'b' });
  // inline edit
  assert.equal(D.one(first, 'memory-edit-save').parent.parent.parent.hidden, true);
  await D.one(first, 'memory-edit').click();
  assert.equal(D.one(first, 'memory-edit-text').value, '하나');
  assert.equal(D.one(first, 'memory-edit-text').parent.hidden, false);
  await input(D.one(first, 'memory-edit-text'), '하나 수정');
  await D.one(first, 'memory-edit-save').click();
  assert.deepEqual(api.commands[2], { type: 'ai_memory_update', id: 'a', text: '하나 수정' });
  assert.equal(D.one(first, 'memory-edit-text').parent.hidden, true, 'editor closes after a successful save');
});

test('edit: cancel sends nothing; a refusal stays in the editor', async () => {
  const { root, api } = await mountMemory({ ai: withMemory(mem({ items: [item('a', '하나')] })), reply: (c) => (c.type === 'ai_memory_update' ? { ok: false, error: '이미 있는 기억입니다.' } : { ok: true }) });
  const row = D.byRole(root, 'memory-list')[0].children[0];
  await D.one(row, 'memory-edit').click();
  await D.one(row, 'memory-edit-cancel').click();
  assert.deepEqual(api.commands, []);
  assert.equal(D.one(row, 'memory-edit-text').parent.hidden, true);
  await D.one(row, 'memory-edit').click();
  await D.one(row, 'memory-edit-save').click();
  assert.equal(D.one(row, 'memory-edit-error').textContent, '이미 있는 기억입니다.');
  assert.equal(D.one(row, 'memory-edit-error').hidden, false);
  assert.equal(D.one(row, 'memory-edit-text').parent.hidden, false, 'still editing');
});

test('toggle / delete errors appear in the section message', async () => {
  const { root } = await mountMemory({ ai: withMemory(mem({ items: [item('a', '하나')] })), reply: () => ({ ok: false, error: '기억을 찾지 못했습니다.' }) });
  await D.one(root, 'memory-delete').click();
  assert.equal(D.one(root, 'memory-message').textContent, '기억을 찾지 못했습니다.');
  assert.equal(D.one(root, 'memory-message').hidden, false);
});

// ---- trash -------------------------------------------------------------------------------

test('trash: count, expand, restore, purge needs confirmation', async () => {
  const { root, api } = await mountMemory({ ai: withMemory(mem({ trash: [{ id: 't1', text: '<i>버림</i>', deleted_at_ms: 1794470000000 }, { id: 't2', text: '둘', deleted_at_ms: 1794470000001 }] })) });
  assert.equal(D.one(root, 'memory-trash-toggle').textContent, '휴지통(2)');
  assert.equal(D.one(root, 'memory-trash').hidden, true);
  await D.one(root, 'memory-trash-toggle').click();
  assert.equal(D.one(root, 'memory-trash').hidden, false);
  assert.deepEqual(D.byRole(root, 'memory-trash-text').map((e) => e.textContent), ['<i>버림</i>', '둘']);
  assert.ok(!D.tags(root).includes('I'));
  await D.byRole(root, 'memory-restore')[1].click();
  assert.deepEqual(api.commands, [{ type: 'ai_memory_restore', id: 't2' }]);
  const modal = dialog(root, '영구 삭제');
  assert.equal(modal.hidden, true);
  await D.one(root, 'memory-purge').click();
  assert.equal(api.commands.length, 1);
  assert.equal(modal.hidden, false);
  assert.match(D.text(modal), /휴지통의 기억 2개/);
  await cancel(modal).click();
  assert.equal(api.commands.length, 1);
  assert.equal(modal.hidden, true);
  await D.one(root, 'memory-purge').click();
  await D.one(modal, 'memory-purge-confirm').click();
  assert.deepEqual(api.commands[1], { type: 'ai_memory_purge' });
  assert.equal(modal.hidden, true);
});

test('empty trash shows its empty text and no purge button', async () => {
  const { root } = await mountMemory({ ai: withMemory(mem()) });
  await D.one(root, 'memory-trash-toggle').click();
  assert.equal(D.one(root, 'memory-trash-empty').hidden, false);
  assert.equal(D.one(root, 'memory-purge').hidden, true);
});

test('overview handles topic source errors and history runs or reverts only on explicit clicks', async () => {
  const fact = { id: 'fact-1', text: '아침에는 차를 마신다.', conversation_id: 'c2', row_id: 20, row_at: 1300 };
  const ai = withMemory(mem(), {
    agent_settings: {}, episodes: { items: [fact] },
    dream: {
      available: true, automatic: true,
      topics: [{ topic: '취향', text: fact.text, source_ids: [fact.id] }],
      history: [{ id: 'run-2', changed: 1, can_revert: true }, { id: 'run-1', changed: 0 }],
    },
  });
  const { root, api, chrome, win, page } = await mountMemory({
    ai, reply: (command) => command.type === 'ai_select_conversation'
      ? { ok: false, error: '출처 대화를 찾지 못했습니다.' } : { ok: true },
  });
  assert.equal(D.one(root, 'dream-topic-title').textContent, '취향');
  for (const role of ['dream-run', 'dream-revert', 'dream-auto']) assert.equal(D.byRole(root, role).length, 0);
  await D.one(root, 'dream-source-link').click();
  const error = D.one(root, 'dream-message');
  assert.equal(error.hidden, false);
  assert.equal(error.textContent, '출처 대화를 찾지 못했습니다.');
  assert.deepEqual(chrome.log.updated, []);
  assert.deepEqual(api.commands.splice(0), [{ type: 'ai_select_conversation', id: 'c2' }]);

  await win.setHash('memory-history');
  assert.equal(api.subscribers.size, 1);
  api.push(ai);
  await flush();
  assert.deepEqual(api.commands.splice(0), [{ type: 'ai_status' }]);
  assert.equal(D.byRole(root, 'dream-topic').length, 0);
  assert.equal(D.byRole(root, 'dream-auto').length, 0);
  const run = D.one(root, 'dream-run');
  const disclosure = D.one(root, 'dream-disclosure');
  assert.equal(disclosure.hidden, false);
  assert.match(disclosure.textContent, /최근 14일의 일화 중 최신 80개까지 현재 선택한 모델에 보내/);
  assert.ok(run.getAttribute('aria-describedby').split(' ').includes(disclosure.getAttribute('id')));
  const history = D.byRole(root, 'dream-history-row');
  assert.deepEqual(history.map((row) => row.getAttribute('data-id')), ['run-2', 'run-1']);
  assert.equal(D.one(history[1], 'dream-revert').hidden, true);
  await run.click();
  await D.one(history[0], 'dream-revert').click();
  assert.deepEqual(api.commands, [{ type: 'ai_dream_run' }, { type: 'ai_dream_revert', id: 'run-2' }]);
  page.dispose();
  assert.equal(api.subscribers.size, 0);
});

// ---- import / export ---------------------------------------------------------------------

test('import: paste Markdown sends ai_memory_import; success clears, errors stay in place', async () => {
  const ok = await mountMemory({ ai: withMemory(mem()) });
  assert.equal(D.one(ok.root, 'memory-import').hidden, true);
  await D.one(ok.root, 'memory-import-open').click();
  assert.equal(D.one(ok.root, 'memory-import').hidden, false);
  assert.equal(D.one(ok.root, 'memory-import-send').disabled, true);
  await input(D.one(ok.root, 'memory-import-text'), '- 하나\n* 둘\n');
  await D.one(ok.root, 'memory-import-send').click();
  assert.deepEqual(ok.api.commands, [{ type: 'ai_memory_import', markdown: '- 하나\n* 둘\n' }]);
  assert.equal(D.one(ok.root, 'memory-import-text').value, '');
  assert.equal(D.one(ok.root, 'memory-import').hidden, true);
  assert.equal(D.one(ok.root, 'memory-info').textContent, '가져오기를 마쳤습니다.');

  const bad = await mountMemory({ ai: withMemory(mem()), reply: () => ({ ok: false, error: '2번째 줄: 비밀값으로 보이는 글입니다. 건너뛴 줄 1개.' }) });
  await D.one(bad.root, 'memory-import-open').click();
  await input(D.one(bad.root, 'memory-import-text'), '- a\n- token: xyz');
  await D.one(bad.root, 'memory-import-send').click();
  assert.equal(D.one(bad.root, 'memory-import-error').textContent, '2번째 줄: 비밀값으로 보이는 글입니다. 건너뛴 줄 1개.');
  assert.equal(D.one(bad.root, 'memory-import-text').value, '- a\n- token: xyz');
  assert.equal(D.one(bad.root, 'memory-import').hidden, false);
  await D.one(bad.root, 'memory-import-cancel').click();
  assert.equal(D.one(bad.root, 'memory-import').hidden, true);
});

test('export downloads a .md of enabled items only and tells how many were left out', async (t) => {
  const { root, win, blobs, revoked, anchors, api } = await mountExport(t, withMemory(mem({ enabled: false, items: [
    item('a', '채식을 합니다'), item('b', '꺼진 기억', { enabled: false }), item('c', '줄이\n나뉜 글'), item('d', '<b>x</b>'), item('e', '또 꺼짐', { enabled: false }),
  ], trash: [{ id: 't1', text: '버린 기억', deleted_at_ms: 1794470000000 }] })));
  await D.one(root, 'memory-export').click();
  assert.equal(blobs.length, 1);
  assert.equal(blobs[0].type, 'text/markdown;charset=utf-8');
  assert.equal(await blobs[0].text(), '- 채식을 합니다\n- 줄이 나뉜 글\n- <b>x</b>\n');
  assert.equal(anchors.length, 1);
  assert.equal(anchors[0].attributes.download, 'naru-memory.md');
  assert.equal(anchors[0].attributes.href, 'blob:naru/1');
  const info = D.one(root, 'memory-info');
  assert.equal(info.hidden, false);
  assert.match(info.textContent, /기억 3개/);
  assert.match(info.textContent, /꺼진 기억 2개는 빠졌습니다/);
  win.runTimers();
  assert.deepEqual(revoked, ['blob:naru/1']);
  assert.deepEqual(api.commands, []);
});

test('export without a left-out item has no left-out note; nothing enabled downloads nothing', async (t) => {
  const one = await mountExport(t, withMemory(mem({ items: [item('a', '하나')] })));
  await D.one(one.root, 'memory-export').click();
  assert.doesNotMatch(D.one(one.root, 'memory-info').textContent, /빠졌습니다/);
  const none = await mountExport(t, withMemory(mem({ items: [item('a', '하나', { enabled: false })] })));
  await D.one(none.root, 'memory-export').click();
  assert.equal(none.blobs.length, 0);
  assert.equal(none.anchors.length, 0);
  assert.match(D.one(none.root, 'memory-info').textContent, /내보낼 기억이 없습니다/);
  assert.match(D.one(none.root, 'memory-info').textContent, /1개/);
});

test('advanced tools restore saved switches and send setting changes only on user input', async (t) => {
  const ai = withMemory(mem({ enabled: false }), { dream: { automatic: true }, recall: { enabled: false } });
  const { root, api } = mountTools(t, ai);
  const cleanup = D.one(root, 'dream-auto');
  const recall = D.one(root, 'recall-enable');
  assert.equal(cleanup.checked, true);
  assert.equal(recall.checked, false);
  assert.match(D.text(root), /새 대화가 5개.*하루가 지나면/);
  assert.match(D.text(root), /최근 일화 사실이 2개 이상/);
  assert.deepEqual(api.commands, []);
  cleanup.checked = false;
  await cleanup.fire('change');
  assert.equal(cleanup.checked, true);
  recall.checked = true;
  await recall.fire('change');
  assert.equal(recall.checked, false);
  api.push({ ...ai, dream: { automatic: false }, recall: { enabled: true } }, 2);
  assert.equal(cleanup.checked, false);
  assert.equal(recall.checked, true);
  assert.deepEqual(api.commands, [{ type: 'ai_dream_auto', enabled: false }, { type: 'ai_recall_enable', enabled: true }]);
});

test('advanced local search works with memory off, guards exact source IDs and drops late replies', async (t) => {
  const ai = withMemory(mem({ enabled: false }), { recall: { ready: true, revision: 1 } });
  const opened = [];
  const pending = [];
  const { root, api, lifetime } = mountTools(t, ai, (command) => command.type === 'ai_recall_search'
    ? new Promise((resolve) => pending.push(resolve)) : { ok: true },
  (id, target) => opened.push({ id, target }));
  const search = D.one(root, 'recall-search');
  const form = D.one(root, 'recall-submit').parent;
  const hit = { kind: 'episode', id: 'fact-1', text: '<b>아침</b>', source: { conversation_id: 'c 2/x', row_id: 20, row_at: 1300 } };
  await input(search, '  오전 습관  ');
  assert.deepEqual(api.commands, []);
  const first = form.fire('submit');
  assert.deepEqual(api.commands, [{ type: 'ai_recall_search', query: '오전 습관' }]);
  pending.shift()({ ok: true, hits: [hit, { ...hit, id: 'fact-2', source: { ...hit.source, row_at: '1300' } }] });
  await first;
  assert.equal(D.byRole(root, 'recall-result').length, 2);
  assert.ok(!D.tags(root).includes('B'));
  await D.one(root, 'recall-source').click();
  assert.deepEqual(api.commands[1], { type: 'ai_select_conversation', id: 'c 2/x' });
  assert.deepEqual(opened, [{ id: 'c 2/x', target: { conversationId: 'c 2/x', rowId: 20, at: 1300 } }]);

  const stale = form.fire('submit');
  api.push({ ...ai, recall: { ready: true, revision: 2 } }, 2);
  pending.shift()({ ok: true, hits: [hit] });
  await stale;
  assert.equal(D.byRole(root, 'recall-result').length, 0);
  const failed = form.fire('submit');
  pending.shift()({ ok: false, error: '검색 모델을 불러오지 못했습니다.' });
  await failed;
  assert.equal(D.one(root, 'recall-error').textContent, '검색 모델을 불러오지 못했습니다.');
  const leaving = form.fire('submit');
  lifetime.abort();
  pending.shift()({ ok: true, hits: [hit] });
  await leaving;
  assert.equal(D.byRole(root, 'recall-result').length, 0);
});

// ---- message "기억하기" ------------------------------------------------------------------

for (const page of ['conversation', 'sidepanel']) {
  test(`${page}: every user and assistant message has 기억하기 with a prefilled editor (first 500 chars)`, async () => {
    const long = '가'.repeat(700);
    const ai = D.sampleAi({ messages: [
      { id: 'm1', role: 'user', text: '안녕', status: 'complete', author: null },
      { id: 'm2', role: 'assistant', text: long, status: 'complete', author: { provider: 'openai-codex', model: 'gpt-x' } },
    ] });
    const { root, api } = mountConversation(page, { ai });
    const rows = D.byRole(root, 'messages')[0].children;
    assert.equal(D.byRole(root, 'remember').length, 2);
    assert.equal(D.one(rows[1], 'remember-text').parent.hidden, true);
    await D.one(rows[1], 'remember').click();
    const box = D.one(rows[1], 'remember-text');
    assert.equal(box.parent.hidden, false);
    assert.equal(Array.from(box.value).length, 500);
    assert.equal(D.one(rows[1], 'remember-count').textContent, '500 / 500');
    assert.equal(D.one(rows[1], 'remember').parent.hidden, true, 'button hides while editing');
    await input(box, '짧게 줄인 기억');
    await D.one(rows[1], 'remember-save').click();
    assert.deepEqual(api.commands, [{ type: 'ai_memory_add', text: '짧게 줄인 기억', source: { kind: 'message', conversation_id: 'c1', message_id: 'm2' } }]);
    assert.equal(D.one(rows[1], 'remember-text').parent.hidden, true, 'closed after saving');
    assert.equal(D.one(rows[1], 'remember').parent.hidden, false);
    // user message uses its own id
    await D.one(rows[0], 'remember').click();
    assert.equal(D.one(rows[0], 'remember-text').value, '안녕');
    await D.one(rows[0], 'remember-save').click();
    assert.equal(api.commands[1].source.message_id, 'm1');
  });
}

test('message 기억하기: cancel sends nothing; refusal and errors show in place; editor stays open', async () => {
  const { root, api } = mountConversation('conversation', { ai: D.sampleAi(), reply: () => ({ ok: false, error: '비밀값으로 보이는 글은 저장하지 않습니다.' }) });
  const row = D.byRole(root, 'messages')[0].children[0];
  await D.one(row, 'remember').click();
  await D.one(row, 'remember-cancel').click();
  assert.deepEqual(api.commands, []);
  assert.equal(D.one(row, 'remember-text').parent.hidden, true);
  await D.one(row, 'remember').click();
  await D.one(row, 'remember-save').click();
  assert.equal(api.commands.length, 1);
  assert.equal(D.one(row, 'remember-error').hidden, false);
  assert.equal(D.one(row, 'remember-error').textContent, '비밀값으로 보이는 글은 저장하지 않습니다.');
  assert.equal(D.one(row, 'remember-text').parent.hidden, false);
  await D.one(row, 'remember-cancel').click();
  assert.equal(D.one(row, 'remember-error').hidden, true);
});

test('message 기억하기 text is inert and the button is hidden while streaming, for empty text or without an id', () => {
  const ai = D.sampleAi({ messages: [
    { id: 'm1', role: 'assistant', text: '<script>x</script>', status: 'streaming', author: null },
    { id: 'm2', role: 'assistant', text: '', status: 'complete', author: null },
    { role: 'user', text: '아이디 없음', status: 'complete' },
    { id: 'm4', role: 'assistant', text: '정상', status: 'complete', author: null },
  ] });
  const { root } = mountConversation('sidepanel', { ai });
  const rows = D.byRole(root, 'messages')[0].children;
  assert.deepEqual(rows.map((r) => D.one(r, 'remember').parent.hidden), [true, true, true, false]);
  assert.ok(!D.tags(root).includes('SCRIPT'));
});

test('message 기억하기 editor closes when the row is reused for another message', async () => {
  const { root, api } = mountConversation('conversation', { ai: D.sampleAi() });
  const row = D.byRole(root, 'messages')[0].children[0];
  await D.one(row, 'remember').click();
  assert.equal(D.one(row, 'remember-text').parent.hidden, false);
  api.push(D.sampleAi({ messages: [{ id: 'z9', role: 'user', text: '다른 대화', status: 'complete', author: null }] }), 2);
  assert.equal(D.one(row, 'remember-text').parent.hidden, true);
  assert.equal(D.one(row, 'remember').parent.hidden, false);
  await flush();
});

test('settings.html and the stylesheet still load the shared files; css has the memory rules', () => {
  const html = fs.readFileSync(path.join(ext, 'settings.html'), 'utf8');
  assert.match(html, /<script src="ai\/index\.js" type="module">/);
  assert.match(fs.readFileSync(path.join(ext, 'ai-view.css'), 'utf8'), /\.memory-section/);
});
