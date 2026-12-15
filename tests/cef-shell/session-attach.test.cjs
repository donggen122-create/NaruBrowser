'use strict';
// Chips of the v1 composer: files, pasted text, folders, tabs, selection, menus (docs/CEF_R5_CONTEXT.md 2, 3, 4, 5.1, 6.1).
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const A = require(path.join(ext, 'session-attach.js'));

// ---- fixtures -------------------------------------------------------------------------------------------------

const MB = 1048576;
const file = (name, size = 100, type = '') => ({ name, size, type });
const flush = async () => { for (let i = 0; i < 6; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
const TAB_A = { target_id: 'TA', title: '예시 페이지', url: 'https://example.com/a', active: true };
const TAB_B = { target_id: 'TB', title: '구글 문서', url: 'https://docs.google.com/x', active: false };
const TAB_C = { target_id: 'TC', title: '뉴스', url: 'https://news.example.org/', active: false };

function v1Ai(over = {}, attach = null, extra = {}) {
  const ai = D.sampleAi({ messages: [], ...(attach ? { agent_settings: { default_permission_mode: 'guard', attach } } : {}), ...extra });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.session = { id: 'c1', status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: 0, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null, ...over };
  return ai;
}

// opts: tabs (what the core lists), active (the browser's active tab), selection, upload(file, name, extra),
// pickFolder() (the answer of ai_pick_folder; without it the folder window is closed without a choice)
function mount(name = 'sidepanel', opts = {}) {
  const state = { tabs: opts.tabs || [TAB_A, TAB_B, TAB_C], selection: opts.selection || null, upload: opts.upload || null, pickFolder: opts.pickFolder || null, gate: null, uploadCount: 0 };
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const chrome = D.fakeChrome();
  const listeners = { onActivated: [], onUpdated: [], onRemoved: [], onReplaced: [] };
  for (const key of Object.keys(listeners)) chrome.tabs[key] = { addListener: (fn) => listeners[key].push(fn) };
  chrome.active = opts.active === undefined ? { id: 1, url: TAB_A.url, title: TAB_A.title } : opts.active;
  chrome.tabs.query = async (q) => (q.active && chrome.active ? [chrome.active] : []);
  const api = D.fakeApi((cmd) => {
    if (cmd.type === 'ai_side_chat_state') return { ok: true, side_chats: [], session: cmd.conversation_id ? { ...v1Ai().session, id: cmd.conversation_id } : null };
    if (cmd.type === 'ai_session_rows') return { ok: true, revision: 1, rows: [], more: false };
    if (cmd.type === 'ai_context_tabs') return { ok: true, revision: 1, tabs: state.tabs };
    if (cmd.type === 'ai_context_selection') return { ok: true, revision: 1, selection: state.selection };
    if (cmd.type === 'ai_context_region') return state.region ? state.region(cmd) : { ok: true, region: null };
    if (cmd.type === 'ai_pick_folder') return state.pickFolder ? state.pickFolder(cmd) : { ok: true, revision: 1, folder: null };
    return { ok: true, revision: 1 };
  });
  api.uploads = [];
  api.upload = async (f, fileName, extra) => {
    api.uploads.push({ file: f, name: fileName, extra });
    if (state.gate) await state.gate;
    if (state.upload) return state.upload(f, fileName, extra);
    state.uploadCount += 1;
    const kind = /\.(png|jpe?g|gif|webp)$/i.test(fileName) ? 'image' : /\.pdf$/i.test(fileName) ? 'pdf' : 'text';
    return { ok: true, error: '', attachment: { id: `f${state.uploadCount}`, name: fileName, mime_type: f.type || 'text/plain', size: f.size, kind, ...(extra && extra.pasted ? { pasted_text: { character_count: 5000, preview: '앞' } } : {}) } };
  };
  P.PAGES[name]({ doc, win, chrome, api });
  api.commands.length = 0;
  const m = { api, doc, win, chrome, listeners, state, root: doc.app };
  m.push = async (ai) => { api.push(ai); await flush(); };
  m.session = async (over, attach, extra) => m.push(v1Ai(over, attach, extra));
  m.role = (role) => D.byRole(m.root, role);
  m.one = (role) => D.one(m.root, role);
  m.chips = () => m.role('attach-chip');
  m.kinds = () => m.chips().map((c) => c.attributes['data-kind']);
  m.labels = () => m.role('attach-chip').map((c) => D.byRole(c, 'attach-label')[0].textContent);
  m.sent = () => api.commands.filter((c) => c.type === 'ai_send' || c.type === 'ai_side_chat_send');
  m.cmds = (type) => api.commands.filter((c) => c.type === type);
  m.type = async (value, caret) => { const prompt = m.one('prompt'); prompt.value = value; prompt.selectionStart = caret === undefined ? value.length : caret; await prompt.fire('input'); };
  m.enter = async (extra = {}) => { const e = await m.one('prompt').fire('keydown', { key: 'Enter', shiftKey: false, ...extra }); await flush(); return e; };
  m.pick = async (...files) => { const input = m.one('attach-file-input'); input.files = files; await input.fire('change'); await flush(); };
  m.paste = async (data) => { const e = await m.one('composer').fire('paste', { clipboardData: data }); await flush(); return e; };
  m.drop = async (dataTransfer) => { const e = await m.one('composer').fire('drop', { dataTransfer }); await flush(); return e; };
  m.tabEvent = async (name, ...args) => { for (const fn of listeners[name]) await fn(...args); await flush(); };
  m.switchPanel = async (title) => {
    await m.one('switcher').click();
    await m.role('switcher-option').find((item) => D.text(item) === title).click();
    await flush();
  };
  // "+" -> "폴더 첨부"
  m.addFolder = async () => { await m.one('attach-add').click(); await m.one('attach-add-folder').click(); await flush(); };
  return m;
}

// ---- pre-checks (2.1) -----------------------------------------------------------------------------------------

test('classifyFile / checkFile: kinds, limits and the messages of the contract', () => {
  const s = A.normalizeSettings(null);
  assert.deepEqual(s, { kinds: ['text', 'image'], max_file_bytes: 32 * MB, max_items: 32, paste_chars: 5000 });
  const reason = (f, count = 0, settings = s) => A.checkFile(f, settings, count).reason;
  assert.equal(reason(file('a.txt')), '');
  assert.equal(reason(file('코드.rs')), '', 'rs and the other old code extensions are kept');
  assert.equal(A.checkFile(file('a.PNG'), s, 0).kind, 'image');
  assert.equal(reason(file('a.exe')), '이미지와 글·코드 파일만 첨부할 수 있습니다.');
  assert.equal(reason(file('README')), '이미지와 글·코드 파일만 첨부할 수 있습니다.', 'a name without an extension is refused');
  assert.equal(reason(file('a.docx')), 'Office 문서는 아직 읽을 수 없어 첨부할 수 없습니다.');
  assert.equal(reason(file('a.xls')), 'Office 문서는 아직 읽을 수 없어 첨부할 수 없습니다.');
  assert.equal(reason(file('a.mp4')), '동영상은 아직 첨부할 수 없습니다.');
  assert.equal(reason(file('a.webm', 100 * MB)), '동영상은 아직 첨부할 수 없습니다.', 'the kind is judged before the size');
  assert.equal(reason(file('a.txt', 0)), '비어 있는 파일입니다.');
  assert.equal(reason(file('a.txt', 32 * MB)), '', '32 MiB is allowed');
  assert.equal(reason(file('a.txt', 32 * MB + 1)), '파일은 32MB까지 첨부할 수 있습니다.');
  assert.equal(reason(file('a.txt'), 31), '');
  assert.equal(reason(file('a.txt'), 32), '첨부는 한 메시지에 32개까지 붙일 수 있습니다.');
  // PDF: only when the core lists it in `kinds` (the lead's decision 1)
  assert.equal(reason(file('a.pdf')), 'PDF는 아직 첨부할 수 없습니다.');
  assert.equal(reason(file('a.pdf'), 0, A.normalizeSettings({ kinds: ['text', 'image', 'pdf'] })), '');
  assert.equal(A.checkFile(file('a.pdf'), A.normalizeSettings({ kinds: ['pdf'] }), 0).kind, 'pdf');
  assert.equal(reason(file('a.exe'), 0, A.normalizeSettings({ kinds: ['text', 'image', 'pdf'] })), '이미지, PDF, 글·코드 파일만 첨부할 수 있습니다.');
  // limits come from the state
  assert.equal(reason(file('a.txt', 2 * MB), 0, A.normalizeSettings({ max_file_bytes: MB })), '파일은 1MB까지 첨부할 수 있습니다.');
  assert.equal(reason(file('a.txt'), 3, A.normalizeSettings({ max_items: 3 })), '첨부는 한 메시지에 3개까지 붙일 수 있습니다.');
});

test('a pasted image without a name gets image.<ext> from its MIME type', () => {
  assert.equal(A.uploadName(file('', 10, 'image/png')), 'image.png');
  assert.equal(A.uploadName(file('', 10, 'image/jpeg')), 'image.jpg');
  assert.equal(A.uploadName(file('사진.png', 10, 'image/png')), '사진.png');
  assert.equal(A.checkFile(file('', 10, 'image/webp'), A.normalizeSettings(null), 0).reason, '');
});

// ---- where it is active ---------------------------------------------------------------------------------------

test('a conversation of the old structure has no chips, no 추가 button and the old limit', async () => {
  const m = mount('sidepanel');
  const ai = D.sampleAi();
  await m.push(ai);
  assert.equal(m.one('attach-add-control').hidden, true);
  assert.equal(m.one('attach-area').hidden, true);
  assert.equal(m.one('prompt').attributes.maxlength, '8000');
  assert.deepEqual(m.cmds('ai_context_tabs'), [], 'nothing is asked of the core');
  // the old drop path is still the one that works there
  await m.one('composer').fire('drop', { dataTransfer: { types: ['Files'], files: [file('a.txt')] } });
  await flush();
  assert.equal(m.api.uploads.length, 1);
  assert.equal(m.chips().length, 0);
});

test('v1 conversation and a new conversation of an agent core: the "+" button leads the tool row; limit is 256,000', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  const row = m.one('attach-add-control').parent;
  assert.equal(row, m.one('composer-tools'));
  assert.equal(row.children[0], m.one('attach-add-control'));
  assert.equal(m.one('attach-add-control').hidden, false);
  assert.equal(m.one('attach-add').attributes['aria-label'], '추가', 'the round button shows only an icon: its name is said');
  assert.equal(m.one('attach-add').children[0].attributes['data-icon'], 'plus');
  assert.equal(m.one('prompt').attributes.maxlength, '256000');
  const draft = mount('conversation', { active: null });
  await draft.push(D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } }));
  assert.equal(draft.one('attach-add-control').hidden, false, 'a draft of an agent core is a future v1 conversation');
});

test('the old drop / paste handler does not also act in a v1 conversation', async () => {
  const m = mount('sidepanel', { active: null });
  await m.session({});
  await m.drop({ types: ['Files'], files: [file('a.txt')] });
  assert.equal(m.api.uploads.length, 1, 'one upload, not two');
  assert.equal(m.chips().length, 1);
});

// ---- "+" menu -------------------------------------------------------------------------------------------------

// The entries of a menu panel that are its own (not those of its submenus): [data-role, label, role].
const ownEntries = (panel) => panel.children.filter((cell) => cell.className === 'ui-menu-cell').map((cell) => cell.children[0])
  .map((item) => [item.attributes['data-role'], D.all(item, (e) => e.className === 'ui-menu-label')[0].textContent, item.attributes.role]);

test('"+" menu: 권한, 프로젝트, then 사진·파일 올리기, 폴더 첨부 and 열린 탭 추가; the file entry opens the picker; keys and outside presses', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  const button = m.one('attach-add');
  assert.equal(m.one('attach-add-menu').hidden, true);
  assert.equal(m.one('attach-add-menu').parent, m.one('attach-add-control'), 'the panel lives next to its button');
  await button.click();
  assert.equal(m.one('attach-add-menu').hidden, false);
  assert.equal(m.one('attach-add-menu').attributes.role, 'menu');
  assert.equal(button.attributes['aria-expanded'], 'true');
  assert.deepEqual(ownEntries(m.one('attach-add-menu')), [
    ['perm-button', '권한', 'menuitem'], ['plus-project', '프로젝트', 'menuitem'],
    ['attach-add-file', '사진·파일 올리기', 'menuitem'], ['attach-add-folder', '폴더 첨부', 'menuitem'], ['attach-add-tabs', '열린 탭 추가', 'menuitem'],
    ['attach-add-skill', '스킬 언급', 'menuitem'],
  ]);
  assert.equal(m.one('attach-add-menu').children.filter((c) => c.attributes.role === 'separator').length, 1, 'one line between the choices and what can be attached');
  assert.equal(m.doc.activeElement, m.one('perm-button'));
  const press = (key) => m.doc.activeElement.fire('keydown', { key });
  await press('ArrowDown');
  assert.equal(m.doc.activeElement, m.one('plus-project'));
  await press('ArrowDown');
  assert.equal(m.doc.activeElement, m.one('attach-add-file'));
  await press('ArrowDown');
  assert.equal(m.doc.activeElement, m.one('attach-add-folder'));
  await press('ArrowDown');
  assert.equal(m.doc.activeElement, m.one('attach-add-tabs'));
  await press('ArrowDown');
  assert.equal(m.doc.activeElement, m.one('attach-add-skill'));
  await press('ArrowDown');
  assert.equal(m.doc.activeElement, m.one('perm-button'), 'the keys wrap');
  await press('Escape');
  assert.equal(m.one('attach-add-menu').hidden, true);
  assert.equal(m.doc.activeElement, button);
  await button.click();
  await m.doc.fire('pointerdown', { target: m.one('prompt') });
  assert.equal(m.one('attach-add-menu').hidden, true);
  let clicked = 0;
  m.one('attach-file-input').listeners.click = [() => { clicked += 1; }];
  await button.click();
  await m.one('attach-add-file').click();
  assert.equal(clicked, 1);
  assert.equal(m.one('attach-add-menu').hidden, true);
  assert.match(m.one('attach-file-input').attributes.accept, /\.txt/);
  assert.doesNotMatch(m.one('attach-file-input').attributes.accept, /\.pdf/, 'PDF is not offered unless the core lists it');
});

test('the accept list of the picker follows the core\'s kinds (pdf)', async () => {
  const m = mount('conversation', { active: null });
  await m.session({}, { kinds: ['text', 'image', 'pdf'] });
  assert.match(m.one('attach-file-input').attributes.accept, /\.pdf/);
});

test('열린 탭 추가… lists the tabs of the core; picking one adds a chip; an empty list says so', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  await m.one('attach-add').click();
  await m.one('attach-add-tabs').click();
  await flush();
  assert.equal(m.cmds('ai_context_tabs').length, 1);
  assert.equal(m.one('tab-menu').hidden, false);
  assert.deepEqual(m.role('tab-option').map((o) => D.byRole(o, 'tab-option-title')[0].textContent), ['예시 페이지', '구글 문서', '뉴스']);
  assert.deepEqual(m.role('tab-option').map((o) => D.byRole(o, 'tab-option-host')[0].textContent), ['example.com', 'docs.google.com', 'news.example.org']);
  await m.one('tab-menu').fire('keydown', { key: 'ArrowDown' });
  await m.one('tab-menu').fire('keydown', { key: 'Enter' });
  assert.equal(m.one('tab-menu').hidden, true);
  assert.deepEqual(m.kinds(), ['tab']);
  assert.deepEqual(m.labels(), ['구글 문서']);
  // the same tab is not offered twice
  await m.one('attach-add').click();
  await m.one('attach-add-tabs').click();
  await flush();
  assert.deepEqual(m.role('tab-option').map((o) => o.attributes['data-target']), ['TA', 'TC']);
  const none = mount('conversation', { active: null, tabs: [] });
  await none.session({});
  await none.one('attach-add').click();
  await none.one('attach-add-tabs').click();
  await flush();
  assert.equal(none.one('tab-menu-empty').textContent, '멘션할 수 있는 탭이 없습니다.');
});

test('the "+" menu and the tab list do not stand open together: a press on "+" puts the list away', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  await m.one('attach-add').click();
  await m.one('attach-add-tabs').click();
  await flush();
  assert.equal(m.one('tab-menu').hidden, false);
  assert.equal(m.one('attach-add-menu').hidden, true, 'the menu closed when its entry was chosen');
  await m.doc.fire('mousedown', { target: m.one('attach-add') });
  assert.equal(m.one('tab-menu').hidden, false, 'the press itself does not close the list');
  await m.one('attach-add').click();
  assert.equal(m.one('tab-menu').hidden, true);
  assert.equal(m.one('attach-add-menu').hidden, false);
});

// ---- files: upload, remove, send --------------------------------------------------------------------------------

test('a picked file becomes a chip, uploads at once and is sent as {type:file,id}; the chips are gone after a successful send', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  await m.pick(file('보고서.txt', 2048, 'text/plain'));
  assert.equal(m.api.uploads.length, 1);
  assert.equal(m.api.uploads[0].name, '보고서.txt');
  assert.deepEqual(m.kinds(), ['text']);
  assert.equal(m.chips()[0].attributes['data-status'], 'ready');
  assert.equal(D.byRole(m.chips()[0], 'attach-sub')[0].textContent, '2KB');
  // no text: a file is enough to send
  assert.equal(m.one('send').disabled, false);
  await m.enter();
  assert.equal(m.sent().length, 1);
  assert.equal(m.sent()[0].prompt, '');
  assert.deepEqual(m.sent()[0].attachments, [{ type: 'file', id: 'f1' }]);
  assert.deepEqual(m.chips(), [], 'cleared after the send');
  assert.deepEqual(m.cmds('ai_attachment_discard'), [], 'a sent file is not discarded');
});

test('a send acknowledgement preserves attachments added while its reply was pending', async () => {
  const original = { create: URL.createObjectURL, revoke: URL.revokeObjectURL };
  const revoked = [];
  let preview = 0;
  URL.createObjectURL = () => `blob:pending-${++preview}`;
  URL.revokeObjectURL = (url) => revoked.push(url);
  try {
    const m = mount('conversation', { active: null });
    await m.session({});
    await m.pick(file('sent.png', 100, 'image/png'));
    const plain = m.api.command;
    let finishSend;
    m.api.command = async (cmd) => {
      if (cmd.type !== 'ai_send') return plain(cmd);
      m.api.commands.push(cmd);
      return new Promise((resolve) => { finishSend = resolve; });
    };
    await m.enter();
    await m.pick(file('new.txt'));
    let finishUpload;
    m.state.gate = new Promise((resolve) => { finishUpload = resolve; });
    await m.pick(file('new.png', 100, 'image/png'));
    finishSend({ ok: true, revision: 2, queued: false });
    await flush();
    assert.deepEqual(m.sent()[0].attachments, [{ type: 'file', id: 'f1' }]);
    assert.deepEqual(m.labels(), ['new.txt', 'new.png']);
    assert.deepEqual(m.chips().map((chip) => chip.attributes['data-status']), ['ready', 'uploading']);
    assert.equal(m.one('attach-thumb').attributes.src, 'blob:pending-2');
    assert.deepEqual(revoked, ['blob:pending-1']);
    finishUpload();
    await flush();
    assert.deepEqual(m.chips().map((chip) => chip.attributes['data-status']), ['ready', 'ready']);
  } finally {
    URL.createObjectURL = original.create;
    URL.revokeObjectURL = original.revoke;
  }
});

test('while a file uploads the chip says 올리는 중… and sending waits', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  let release;
  m.state.gate = new Promise((resolve) => { release = resolve; });
  await m.pick(file('a.txt'));
  assert.equal(m.chips()[0].attributes['data-status'], 'uploading');
  assert.equal(D.byRole(m.chips()[0], 'attach-sub')[0].textContent, '올리는 중…');
  await m.type('보내요');
  assert.equal(m.one('send').disabled, true);
  await m.enter();
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('composer-note').textContent, '파일을 올리는 중입니다. 끝난 뒤에 보내 주세요.');
  release();
  await flush();
  assert.equal(m.chips()[0].attributes['data-status'], 'ready');
  assert.equal(m.one('send').disabled, false);
});

test('removing a ready chip discards the staged file; removing one during the upload discards it when it lands', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  await m.pick(file('a.txt'));
  await D.byRole(m.chips()[0], 'attach-remove')[0].click();
  assert.deepEqual(m.chips(), []);
  assert.deepEqual(m.cmds('ai_attachment_discard'), [{ type: 'ai_attachment_discard', ids: ['f1'] }]);
  assert.equal(D.byRole(m.root, 'attach-remove').length, 0);
  assert.equal(m.doc.activeElement, m.one('prompt'), 'the focus goes back to the input');

  let release;
  m.state.gate = new Promise((resolve) => { release = resolve; });
  await m.pick(file('b.txt'));
  await D.byRole(m.chips()[0], 'attach-remove')[0].click();
  assert.equal(m.cmds('ai_attachment_discard').length, 1, 'nothing to discard yet');
  release();
  await flush();
  assert.deepEqual(m.cmds('ai_attachment_discard').map((c) => c.ids), [['f1'], ['f2']]);
  assert.deepEqual(m.chips(), []);
});

test('a failed upload keeps a chip with the reason; it is not sent and not discarded', async () => {
  const m = mount('conversation', { active: null, upload: () => ({ ok: false, error: '디스크가 가득 찼습니다.' }) });
  await m.session({});
  await m.pick(file('a.txt'));
  assert.equal(m.chips()[0].attributes['data-status'], 'failed');
  assert.equal(D.byRole(m.chips()[0], 'attach-sub')[0].textContent, '디스크가 가득 찼습니다.');
  assert.equal(m.one('send').disabled, true, 'a failed chip is no content');
  await m.type('글');
  await m.enter();
  assert.equal(m.sent()[0].attachments, undefined);
  assert.deepEqual(m.chips(), [], 'the failed chip does not outlive the message');
  assert.deepEqual(m.cmds('ai_attachment_discard'), []);
  await m.pick(file('b.txt'));
  await D.byRole(m.chips()[0], 'attach-remove')[0].click();
  assert.deepEqual(m.cmds('ai_attachment_discard'), [], 'a failed chip has nothing staged to discard');
});

test('refused files are named in a note, the acceptable ones still go; the count limit counts every chip', async () => {
  const m = mount('conversation', { active: null });
  await m.session({}, { max_items: 2 });
  await m.pick(file('a.txt'), file('b.mp4'), file('c.docx'), file('d.md'), file('e.md'));
  assert.deepEqual(m.labels(), ['a.txt', 'd.md']);
  const note = m.one('attach-note');
  assert.equal(note.hidden, false);
  // one refusal on a line
  assert.equal(note.textContent, 'b.mp4: 동영상은 아직 첨부할 수 없습니다.\nc.docx: Office 문서는 아직 읽을 수 없어 첨부할 수 없습니다.\ne.md: 첨부는 한 메시지에 2개까지 붙일 수 있습니다.');
  assert.equal(m.api.uploads.length, 2);
  await m.pick(file('f.txt'));
  assert.equal(m.one('attach-note').textContent, 'f.txt: 첨부는 한 메시지에 2개까지 붙일 수 있습니다.', 'a new attach replaces the old note');
});

test('an image chip shows a preview and its size once the core has measured it', async () => {
  const saved = { c: URL.createObjectURL, r: URL.revokeObjectURL };
  const revoked = [];
  URL.createObjectURL = () => 'blob:preview-1';
  URL.revokeObjectURL = (u) => { revoked.push(u); };
  try {
    const m = mount('conversation', { active: null, upload: (f, name) => ({ ok: true, error: '', attachment: { id: 'i1', name, mime_type: 'image/png', size: 5000, kind: 'image', width: 640, height: 480 } }) });
    await m.session({});
    await m.pick({ name: 'p.png', size: 5000, type: 'image/png' });
    assert.equal(m.one('attach-thumb').attributes.src, 'blob:preview-1');
    assert.equal(D.byRole(m.chips()[0], 'attach-sub')[0].textContent, '640×480');
    assert.equal(m.chips()[0].attributes['data-kind'], 'image');
    await m.enter();
    assert.deepEqual(revoked, ['blob:preview-1'], 'the preview URL is released after the send');
  } finally { URL.createObjectURL = saved.c; URL.revokeObjectURL = saved.r; }
});

// ---- drop and paste (2.2) ---------------------------------------------------------------------------------------

test('drop: files become chips; a folder is refused with the contract text; other drags are ignored', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  const over = await m.one('composer').fire('dragover', { dataTransfer: { types: ['Files'] } });
  assert.equal(over.prevented, true);
  const text = await m.one('composer').fire('dragover', { dataTransfer: { types: ['text/plain'] } });
  assert.equal(text.prevented, undefined);
  await m.drop({ types: ['Files'], files: [file('a.txt'), file('b.md')] });
  assert.deepEqual(m.labels(), ['a.txt', 'b.md']);
  const folder = { kind: 'file', webkitGetAsEntry: () => ({ isDirectory: true }), getAsFile: () => file('자료', 0) };
  const plain = { kind: 'file', webkitGetAsEntry: () => ({ isDirectory: false }), getAsFile: () => file('c.txt') };
  await m.drop({ types: ['Files'], items: [folder, plain], files: [] });
  assert.deepEqual(m.labels(), ['a.txt', 'b.md', 'c.txt']);
  assert.equal(m.one('attach-note').textContent, "폴더는 '추가' 메뉴의 '폴더 첨부'로 붙여 주세요.", 'a dropped folder has no path: the menu is where a folder is attached (2.2)');
  assert.deepEqual(m.kinds(), ['text', 'text', 'text'], 'no folder chip comes from a drop');
  assert.deepEqual(m.cmds('ai_pick_folder'), [], 'and no folder window opens by itself');
});

test('paste: a clipboard image with no text becomes a chip named after its type; text with files falls to the text path', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  const e = await m.paste({ files: [file('', 300, 'image/png')], getData: () => '' });
  assert.equal(e.prevented, true);
  assert.deepEqual(m.api.uploads.map((u) => u.name), ['image.png']);
  const short = await m.paste({ files: [], getData: () => '짧은 글' });
  assert.equal(short.prevented, undefined, 'short text pastes as text');
  assert.equal(m.chips().length, 1);
});

test('long paste: 4,999 characters stay text; 5,000 become 붙여넣은-글.txt with a count chip and a preview tip', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  const under = await m.paste({ files: [], getData: () => '가'.repeat(4999) });
  assert.equal(under.prevented, undefined);
  assert.deepEqual(m.chips(), []);
  const body = '나'.repeat(5000);
  const over = await m.paste({ files: [], getData: () => body });
  assert.equal(over.prevented, true, 'the text is not also pasted into the input');
  assert.equal(m.api.uploads.length, 1);
  assert.equal(m.api.uploads[0].name, '붙여넣은-글.txt');
  assert.deepEqual(m.api.uploads[0].extra, { pasted: true });
  assert.equal(m.api.uploads[0].file.size, Buffer.byteLength(body));
  assert.equal(m.chips()[0].attributes['data-kind'], 'pasted');
  assert.deepEqual(m.labels(), ['붙여 넣은 글 · 5,000자']);
  assert.equal(m.chips()[0].attributes.title, '앞', 'the tip is the preview the core sent');
  assert.equal(m.one('prompt').value, '');
  await m.enter();
  assert.deepEqual(m.sent()[0].attachments, [{ type: 'file', id: 'f1' }]);
});

test('long paste: the threshold follows the state; the local preview is 80 characters while uploading', async () => {
  const m = mount('conversation', { active: null });
  await m.session({}, { paste_chars: 100 });
  let release;
  m.state.gate = new Promise((resolve) => { release = resolve; });
  const over = await m.paste({ files: [], getData: () => `${'다'.repeat(80)}${'라'.repeat(40)}` });
  assert.equal(over.prevented, true);
  assert.equal(m.chips()[0].attributes.title, `${'다'.repeat(80)}…`);
  release();
  await flush();
});

test('long paste: when the upload fails the text goes into the input and the failure is told', async () => {
  const m = mount('conversation', { active: null, upload: () => ({ ok: false, error: 'x' }) });
  await m.session({});
  const input = m.one('prompt');
  input.value = '앞 뒤';
  input.selectionStart = 1;
  input.selectionEnd = 1;
  const body = '라'.repeat(5000);
  await m.paste({ files: [], getData: () => body });
  assert.deepEqual(m.chips(), [], 'no chip is left');
  assert.equal(input.value, `앞${body} 뒤`);
  assert.equal(m.one('attach-note').textContent, '붙여 넣은 글을 첨부하지 못했습니다. 입력란에 그대로 넣습니다.');
  assert.equal(m.one('send').disabled, false);
});

test('long paste that cannot become a file (count full) goes into the input at once', async () => {
  const m = mount('conversation', { active: null });
  await m.session({}, { max_items: 1 });
  await m.pick(file('a.txt'));
  const body = '마'.repeat(5000);
  await m.paste({ files: [], getData: () => body });
  assert.equal(m.chips().length, 1);
  assert.equal(m.one('prompt').value, body);
  assert.match(m.one('attach-note').textContent, /^붙여 넣은 글을 첨부하지 못했습니다\. 입력란에 그대로 넣습니다\./);
});

// ---- the composer rules ------------------------------------------------------------------------------------------

test('an empty text with only a tab chip keeps the send button locked; a file, a selection or text unlocks it', async () => {
  const m = mount('sidepanel', { selection: null });
  await m.session({});
  assert.deepEqual(m.kinds(), ['current-tab']);
  assert.equal(m.one('send').disabled, true);
  await m.enter();
  assert.deepEqual(m.sent(), []);
  await m.type('질문');
  assert.equal(m.one('send').disabled, false);
  await m.type('');
  assert.equal(m.one('send').disabled, true);
  await m.pick(file('a.txt'));
  assert.equal(m.one('send').disabled, false);
});

test('ai_send carries the attachments in the shape of 9.1, in the order of the chip row', async () => {
  const m = mount('sidepanel', { selection: { text: '고른 문장', source_kind: 'textarea', chars: 4, truncated: true } });
  await m.session({});
  await m.type('@뉴');
  await m.one('prompt').fire('keydown', { key: 'Enter', shiftKey: false });
  await m.pick(file('a.txt'));
  await m.one('prompt').fire('focus');
  await flush();
  await m.type('이걸 봐 줘');
  await m.enter();
  assert.deepEqual(m.sent()[0].attachments, [
    { type: 'tab', target_id: 'TA', name: '예시 페이지', url: 'https://example.com/a', current: true },
    { type: 'tab', target_id: 'TC', name: '뉴스', url: 'https://news.example.org/' },
    { type: 'selection', source_kind: 'textarea', text: '고른 문장', truncated: true },
    { type: 'file', id: 'f1' },
  ]);
  assert.equal(m.sent()[0].prompt, '이걸 봐 줘');
  // after the send only the automatic tab chip is left
  assert.deepEqual(m.kinds(), ['current-tab']);
});

test('R2 Claude sends chosen text files and excludes rich attachments and the ChatGPT draft tab', async () => {
  const m = mount('conversation', { selection: { text: '고른 문장', source_kind: 'document', chars: 5 } });
  await m.session({});
  await m.pick(file('draft.txt'));
  await m.type('@뉴');
  await m.enter();
  await m.type('@');
  assert.equal(m.one('tab-menu').hidden, false);

  const providers = D.sampleAi().providers.map((provider) => ({ ...provider, connected: true }));
  await m.session({}, null, { provider: 'claude-code', model: 'sonnet', providers });
  assert.equal(m.one('tab-menu').hidden, true);
  await m.type('@뉴스');
  assert.equal(m.one('tab-menu').hidden, true);
  assert.equal(m.one('attach-add-control').hidden, false);
  await m.one('attach-add').click();
  assert.equal(D.text(m.one('attach-add-file')), '글·코드 파일 첨부');
  assert.equal(m.role('attach-add-folder').length, 0);
  assert.equal(D.text(m.one('attach-add-tabs')), '열린 탭 추가');
  assert.equal(m.role('attach-add-skill').length, 0);
  assert.match(m.one('attach-file-input').attributes.accept, /\.txt/);
  assert.doesNotMatch(m.one('attach-file-input').attributes.accept, /\.png|\.docx/);
  await m.one('attach-add-file').click();
  assert.equal(m.chips()[0].getAttribute('title'), '보내면 이 탭의 제목과 주소가 Claude에게 전달됩니다.');
  await m.pick(file('other.txt'));
  assert.equal((await m.drop({ types: ['Files'], files: [file('drop.txt')] })).prevented, true);
  assert.equal((await m.paste({ files: [file('clipboard.png', 25, 'image/png')], getData: () => '' })).prevented, true);
  assert.equal((await m.paste({ files: [], getData: () => '가'.repeat(5000) })).prevented, undefined);
  await m.pick(file('image.png', 25, 'image/png'), file('doc.docx'), file('large.log', MB + 1));
  assert.match(m.one('attach-note').textContent, /1MB/);
  assert.deepEqual(m.api.uploads.map((item) => item.name), ['draft.txt', 'other.txt', 'drop.txt']);

  await m.one('prompt').fire('focus');
  await flush();
  assert.deepEqual(m.kinds(), ['current-tab', 'selection', 'text', 'text']);
  await m.type('이걸 봐 줘');
  await m.enter();
  assert.deepEqual(m.sent()[0], {
    type: 'ai_send', provider: 'claude-code', model: 'sonnet', prompt: '이걸 봐 줘', expected_active_id: 'c1',
    attachments: [
      { type: 'tab', target_id: 'TA', name: '예시 페이지', url: 'https://example.com/a', current: true },
      { type: 'selection', source_kind: 'document', text: '고른 문장' },
      { type: 'file', id: 'f2' },
      { type: 'file', id: 'f3' },
    ],
  });
  await m.session({});
  assert.deepEqual(m.kinds(), ['current-tab', 'tab', 'text']);
});

test('R2 Claude queues explicitly picked tabs once and restores the ambient chip after sending', async () => {
  const m = mount('sidepanel');
  const providers = D.sampleAi().providers.map((provider) => ({ ...provider, connected: true }));
  await m.session({ status: 'running', run_id: 'r1' }, null, { provider: 'claude-code', model: 'sonnet', providers });
  const pick = async (id) => {
    await m.one('attach-add').click();
    await m.one('attach-add-tabs').click();
    await flush();
    await m.role('tab-option').find((row) => row.attributes['data-target'] === id).click();
  };

  await pick('TA');
  assert.deepEqual(m.kinds(), ['tab']);
  assert.match(m.chips()[0].getAttribute('title'), /읽을 때마다 승인이 필요합니다/);
  await D.one(m.chips()[0], 'attach-remove').click();
  assert.deepEqual(m.kinds(), ['current-tab']);
  await pick('TA');
  await pick('TC');
  assert.deepEqual(m.kinds(), ['tab', 'tab']);
  await m.type('고른 탭을 읽어 줘');
  await m.enter();
  assert.equal(m.sent()[0].type, 'ai_side_chat_send');
  assert.equal(m.sent()[0].conversation_id, m.sent()[0].parent_id);
  assert.equal(m.sent()[0].expected_provider, 'claude-code');
  assert.deepEqual(m.sent()[0].attachments, [TAB_A, TAB_C].map((tab) => ({
    type: 'tab', target_id: tab.target_id, name: tab.title, url: tab.url, current: false,
  })));

  assert.deepEqual(m.kinds(), ['current-tab']);
  await m.type('이어서 답해 줘');
  await m.enter();
  assert.equal(m.sent()[1].expected_provider, undefined);
  assert.deepEqual(m.sent()[1].attachments, [
    { type: 'tab', target_id: 'TA', name: TAB_A.title, url: TAB_A.url, current: true },
  ]);
});

test('R2 Claude revokes a picked tab that navigates while confirming the paused queue', async () => {
  const m = mount('conversation');
  const providers = D.sampleAi().providers.map((provider) => ({ ...provider, connected: true }));
  await m.session({ queue_paused: true, queued: [{ timestamp: 1, text: '기존 대기 메시지' }] }, null,
    { provider: 'claude-code', model: 'sonnet', providers });
  await m.one('attach-add').click();
  await m.one('attach-add-tabs').click();
  await flush();
  await m.role('tab-option').find((row) => row.attributes['data-target'] === 'TB').click();
  await m.type('고른 탭을 읽어 줘');
  const submitting = m.one('prompt').fire('keydown', { key: 'Enter', shiftKey: false });
  await flush();
  assert.equal(m.one('queue-dialog-backdrop').hidden, false);
  const nextUrl = 'https://docs.google.com/y';
  m.state.tabs = [TAB_A, { ...TAB_B, url: nextUrl }, TAB_C];
  await m.tabEvent('onUpdated', 2, { url: nextUrl });
  assert.deepEqual(m.kinds(), ['current-tab']);
  await m.one('queue-dialog-keep').click();
  await submitting;
  await flush();
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('prompt').value, '고른 탭을 읽어 줘');
  assert.match(m.one('composer-note').textContent, /첨부한 탭이 바뀌었습니다/);
});

test('a failed send keeps the chips', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  await m.pick(file('a.txt'));
  m.api.command = async (cmd) => { m.api.commands.push(cmd); return cmd.type === 'ai_send' ? { ok: false, error: '실패', revision: 1 } : { ok: true, revision: 1 }; };
  await m.type('x');
  await m.enter();
  assert.equal(m.chips().length, 1);
});

test('message length: 256,000 characters are allowed, one more is refused with the contract text', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  await m.type('가'.repeat(256001));
  await m.enter();
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('composer-note').textContent, '메시지는 256,000자까지 보낼 수 있습니다.');
  await m.type('가'.repeat(256000));
  await m.enter();
  assert.equal(m.sent().length, 1);
});

test('while a run is active the chips go with a queued message (Enter) and with a steer (Ctrl+Enter); the button reads 대기열에 추가', async () => {
  const m = mount('conversation', { active: null });
  await m.session({ status: 'running' });
  assert.equal(D.text(m.one('send')), '중지');
  await m.pick(file('a.txt'));
  assert.equal(D.text(m.one('send')), '대기열에 추가', 'a file alone is a message to queue');
  assert.equal(m.one('send').disabled, false);
  await m.enter();
  assert.deepEqual(m.sent()[0].attachments, [{ type: 'file', id: 'f1' }]);
  assert.equal(m.sent()[0].steer, undefined);
  await m.pick(file('b.txt'));
  await m.type('끼어들기');
  await m.enter({ ctrlKey: true });
  assert.equal(m.sent()[1].steer, true);
  assert.deepEqual(m.sent()[1].attachments, [{ type: 'file', id: 'f2' }]);
});

// ---- waiting cards ---------------------------------------------------------------------------------------------

const ASK = { id: 's1', kind: 'ask-user-question', tool_call_id: 'k1', created_at_ms: 5000, questions: [{ question: '어느 쪽?', header: '쪽', multiple: false, options: [{ label: '가', description: '' }] }] };

test('chips hide while a waiting card is up and come back with the draft; the "+" button stays in its place and rests', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  await m.pick(file('a.txt'));
  await m.type('쓰던 글');
  await m.one('attach-add').click();
  assert.equal(m.one('attach-add-menu').hidden, false);
  await m.session({ status: 'suspended', suspension: ASK });
  assert.equal(m.one('attach-area').hidden, true);
  assert.equal(m.one('attach-add-control').hidden, false, 'the tool row does not lose its first button');
  assert.equal(m.one('attach-add').disabled, true);
  assert.equal(m.one('attach-add-menu').hidden, true, 'a menu that was open is closed');
  assert.equal(m.one('prompt').value, '');
  // a long paste is the answer to the question, not a file
  const e = await m.paste({ files: [], getData: () => '바'.repeat(6000) });
  assert.equal(e.prevented, undefined);
  assert.equal(m.api.uploads.length, 1);
  await m.session({ status: 'running', suspension: null });
  assert.equal(m.one('attach-area').hidden, false);
  assert.deepEqual(m.labels(), ['a.txt']);
  assert.equal(m.one('attach-add-control').hidden, false);
  assert.equal(m.one('attach-add').disabled, false);
  assert.equal(m.one('prompt').value, '쓰던 글');
});

// ---- chip row order ----------------------------------------------------------------------------------------------

test('chip row order: current tab, mentioned tabs, selection, folders, files', async () => {
  const m = mount('sidepanel', { selection: { text: '글', source_kind: 'document', chars: 1, truncated: false }, pickFolder: () => ({ ok: true, revision: 1, folder: { id: 'd1', name: '자료', path: 'D:\\자료' } }) });
  await m.session({});
  await m.pick(file('a.txt'));
  await m.addFolder();
  await m.one('attach-add').click();
  await m.one('attach-add-tabs').click();
  await flush();
  await m.role('tab-option')[0].click();
  await m.one('prompt').fire('focus');
  await flush();
  assert.deepEqual(m.kinds(), ['current-tab', 'tab', 'selection', 'folder', 'text']);
  assert.deepEqual(m.labels(), ['예시 페이지', '구글 문서', '선택한 글 · 1자', '자료', 'a.txt']);
});

// ---- the current tab chip (4.1) ----------------------------------------------------------------------------------

test('current tab: a chip with title and domain, the explanation as its tip, and a remove button named after the tab', async () => {
  const m = mount('sidepanel');
  await m.session({});
  assert.equal(m.cmds('ai_context_tabs').length, 1);
  const chip = m.chips()[0];
  assert.equal(chip.attributes['data-kind'], 'current-tab');
  assert.equal(D.byRole(chip, 'attach-label')[0].textContent, '예시 페이지');
  assert.equal(D.byRole(chip, 'attach-sub')[0].textContent, 'example.com');
  assert.equal(chip.attributes.title, '보내면 이 탭의 제목과 주소가 AI에게 전달됩니다. 페이지 내용은 AI가 필요할 때 직접 읽습니다.');
  assert.equal(D.byRole(chip, 'attach-remove')[0].attributes['aria-label'], '예시 페이지 문맥에서 빼기');
});

test('current tab: extension pages and forbidden addresses get no chip and no question to the core', async () => {
  for (const url of ['chrome-extension://naru/conversation.html', 'chrome://settings', 'file:///C:/a.txt', 'about:blank', '']) {
    const m = mount('sidepanel', { active: { id: 1, url, title: 'x' } });
    await m.session({});
    assert.deepEqual(m.chips(), [], url);
    assert.deepEqual(m.cmds('ai_context_tabs'), [], url);
  }
  const m = mount('sidepanel', { active: null });
  await m.session({});
  assert.deepEqual(m.chips(), []);
  // a web address the core does not list (a forbidden one such as an internal page) gets no chip
  const unlisted = mount('sidepanel', { tabs: [TAB_B] });
  await unlisted.session({});
  assert.deepEqual(unlisted.chips(), []);
});

test('current tab: not listed yet -> one more question after 300 ms, then the chip appears', async () => {
  const m = mount('sidepanel', { tabs: [] });
  await m.session({});
  assert.equal(m.cmds('ai_context_tabs').length, 1);
  assert.deepEqual(m.chips(), []);
  m.state.tabs = [TAB_A];
  m.win.runTimers();
  await flush();
  assert.equal(m.cmds('ai_context_tabs').length, 2);
  assert.deepEqual(m.kinds(), ['current-tab']);
  // still unknown: asked once, not forever
  const never = mount('sidepanel', { tabs: [] });
  await never.session({});
  never.win.runTimers();
  await flush();
  assert.equal(never.cmds('ai_context_tabs').length, 2);
  never.win.runTimers();
  await flush();
  assert.equal(never.cmds('ai_context_tabs').length, 2);
});

test('current tab: × removes it and suppresses that tab; it stays gone after switching away and back', async () => {
  const m = mount('sidepanel');
  await m.session({});
  await D.byRole(m.chips()[0], 'attach-remove')[0].click();
  assert.deepEqual(m.chips(), []);
  await m.type('질문');
  await m.enter();
  assert.equal(m.sent()[0].attachments, undefined, 'nothing about the tab is sent');
  m.chrome.active = { id: 2, url: TAB_B.url, title: TAB_B.title };
  await m.tabEvent('onActivated', { tabId: 2 });
  assert.deepEqual(m.labels(), ['구글 문서'], 'another tab gets its own chip');
  m.chrome.active = { id: 1, url: TAB_A.url, title: TAB_A.title };
  await m.tabEvent('onActivated', { tabId: 1 });
  assert.deepEqual(m.chips(), [], 'the suppressed tab does not come back');
});

test('current tab: suppression is per conversation and ends when the tab is closed', async () => {
  const m = mount('sidepanel');
  await m.session({});
  await D.byRole(m.chips()[0], 'attach-remove')[0].click();
  const other = v1Ai();
  other.workspace.conversations[1].runtime = 'v1';
  await m.push(other);
  await m.switchPanel(other.workspace.conversations[1].title);
  assert.deepEqual(m.kinds(), ['current-tab'], 'another conversation shows it');
  await m.switchPanel(other.workspace.conversations[0].title);
  assert.deepEqual(m.chips(), [], 'and the first one still hides it');
  // the tab leaves the list (closed), then a tab with that id is back
  m.state.tabs = [TAB_B];
  await m.tabEvent('onRemoved', 1, {});
  m.state.tabs = [TAB_A, TAB_B];
  await m.tabEvent('onUpdated', 1, { status: 'complete' });
  assert.deepEqual(m.kinds(), ['current-tab']);
});

test('current tab: replaced when the tab changes, follows title changes, ignores noise events; sent with current:true each time', async () => {
  const m = mount('sidepanel');
  await m.session({});
  m.chrome.active = { id: 2, url: TAB_B.url, title: TAB_B.title };
  await m.tabEvent('onActivated', { tabId: 2 });
  assert.deepEqual(m.labels(), ['구글 문서']);
  const before = m.cmds('ai_context_tabs').length;
  await m.tabEvent('onUpdated', 2, { audible: true });
  assert.equal(m.cmds('ai_context_tabs').length, before, 'an update that changes nothing shown is ignored');
  m.state.tabs = [TAB_A, { ...TAB_B, title: '새 제목' }, TAB_C];
  await m.tabEvent('onUpdated', 2, { title: '새 제목' });
  assert.deepEqual(m.labels(), ['새 제목']);
  await m.type('첫째');
  await m.enter();
  await m.type('둘째');
  await m.enter();
  assert.deepEqual(m.sent().map((c) => c.attachments), [
    [{ type: 'tab', target_id: 'TB', name: '새 제목', url: TAB_B.url, current: true }],
    [{ type: 'tab', target_id: 'TB', name: '새 제목', url: TAB_B.url, current: true }],
  ]);
  // the tab moves to a forbidden page: the chip goes
  m.chrome.active = { id: 2, url: 'chrome-extension://naru/conversation.html', title: '대화' };
  await m.tabEvent('onActivated', { tabId: 2 });
  assert.deepEqual(m.chips(), []);
});

test('current tab: the active tab is matched by address, preferring the engine\'s active one', async () => {
  const twin = { ...TAB_A, target_id: 'TA2', active: false };
  const m = mount('sidepanel', { tabs: [twin, TAB_A], active: { id: 1, url: `${TAB_A.url}#frag`, title: 'x' } });
  await m.session({});
  await m.type('x');
  await m.enter();
  assert.equal(m.sent()[0].attachments[0].target_id, 'TA');
});

// ---- selection chip (5.1) ----------------------------------------------------------------------------------------

test('selection: asked when the composer gets focus; a chip with the count and the first 300 characters as its tip', async () => {
  const text = '글'.repeat(400);
  const m = mount('sidepanel', { selection: { text, source_kind: 'document', chars: 400, truncated: false } });
  await m.session({});
  assert.equal(m.cmds('ai_context_selection').length, 1, 'the new current tab is asked right away');
  assert.deepEqual(m.cmds('ai_context_selection')[0], { type: 'ai_context_selection', target_id: 'TA' });
  const chip = m.chips().find((c) => c.attributes['data-kind'] === 'selection');
  assert.equal(D.byRole(chip, 'attach-label')[0].textContent, '선택한 글 · 400자');
  assert.equal(Array.from(chip.attributes.title).length, 300);
  const before = m.cmds('ai_context_selection').length;
  await m.one('prompt').fire('focus');
  await flush();
  assert.equal(m.cmds('ai_context_selection').length, before + 1);
  await m.doc.fire('mouseover', {});
  await flush();
  assert.equal(m.cmds('ai_context_selection').length, before + 2, 'the pointer entering the panel asks too');
  await m.doc.fire('mouseover', {});
  await flush();
  assert.equal(m.cmds('ai_context_selection').length, before + 2, 'only on entering');
  await m.doc.fire('mouseout', { relatedTarget: null });
  await m.doc.fire('mouseover', {});
  await flush();
  assert.equal(m.cmds('ai_context_selection').length, before + 3);
});

test('selection: 잘림 badge; withdrawn when the next answer has none; the content makes an empty text sendable', async () => {
  const m = mount('sidepanel', { selection: { text: '긴 글', source_kind: 'input', chars: 3, truncated: true } });
  await m.session({});
  const chip = m.chips().find((c) => c.attributes['data-kind'] === 'selection');
  assert.equal(D.byRole(chip, 'attach-badge')[0].textContent, '잘림');
  assert.equal(m.one('send').disabled, false);
  m.state.selection = null;
  await m.one('prompt').fire('focus');
  await flush();
  assert.deepEqual(m.kinds(), ['current-tab']);
  assert.equal(m.one('send').disabled, true);
});

test('selection: a removed selection is not attached again; a different one is; selecting the same text again after clearing is', async () => {
  const sel = (text) => ({ text, source_kind: 'document', chars: text.length, truncated: false });
  const m = mount('sidepanel', { selection: sel('하나') });
  await m.session({});
  const chip = () => m.chips().find((c) => c.attributes['data-kind'] === 'selection');
  await D.byRole(chip(), 'attach-remove')[0].click();
  assert.equal(chip(), undefined);
  await m.one('prompt').fire('focus');
  await flush();
  assert.equal(chip(), undefined, 'the same text stays away');
  m.state.selection = sel('둘');
  await m.one('prompt').fire('focus');
  await flush();
  assert.ok(chip());
  await D.byRole(chip(), 'attach-remove')[0].click();
  m.state.selection = null;
  await m.one('prompt').fire('focus');
  await flush();
  m.state.selection = sel('둘');
  await m.one('prompt').fire('focus');
  await flush();
  assert.ok(chip(), 'cleared in between, so it counts as a new selection');
});

test('selection: a sent selection is not attached again by the next focus; no selection is asked without a current tab', async () => {
  const m = mount('sidepanel', { selection: { text: '문장', source_kind: 'document', chars: 2, truncated: false } });
  await m.session({});
  await m.enter();
  assert.equal(m.sent()[0].attachments.length, 2);
  await m.one('prompt').fire('focus');
  await flush();
  assert.deepEqual(m.kinds(), ['current-tab']);
  const none = mount('conversation', { active: null, selection: { text: 'x', source_kind: 'document', chars: 1, truncated: false } });
  await none.session({});
  await none.one('prompt').fire('focus');
  await flush();
  assert.deepEqual(none.cmds('ai_context_selection'), []);
});

// ---- "@" menu (4.2) ----------------------------------------------------------------------------------------------

test('@ menu: opens when @ starts a word and asks the core for the tabs; not inside a word', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  await m.type('a@');
  assert.equal(m.one('tab-menu').hidden, true, 'an @ inside a word is just text');
  await m.type('', 0);
  await m.type('@');
  await flush();
  assert.equal(m.one('tab-menu').hidden, false);
  assert.equal(m.cmds('ai_context_tabs').length, 1);
  assert.deepEqual(m.role('tab-option').map((o) => o.attributes['data-target']), ['TA', 'TB', 'TC']);
  assert.equal(m.role('tab-option')[0].attributes['aria-selected'], 'true');
  await m.type('메일 @');
  await flush();
  assert.equal(m.one('tab-menu').hidden, false, 'after a space it opens again');
  await m.type('메일 @ 이후 글');
  assert.equal(m.one('tab-menu').hidden, true, 'a space closes it');
});

test('@ menu: typing filters by title and address without asking again; the list shows title and domain', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  await m.type('@');
  await flush();
  const asked = m.cmds('ai_context_tabs').length;
  await m.type('@구글');
  assert.deepEqual(m.role('tab-option').map((o) => o.attributes['data-target']), ['TB']);
  await m.type('@NEWS.example');
  assert.deepEqual(m.role('tab-option').map((o) => o.attributes['data-target']), ['TC']);
  await m.type('@없는');
  assert.equal(m.role('tab-option').length, 0);
  assert.equal(m.one('tab-menu-empty').textContent, '멘션할 수 있는 탭이 없습니다.');
  assert.equal(m.cmds('ai_context_tabs').length, asked);
  assert.equal(D.byRole(m.root, 'tab-option-host').length, 0);
  await m.type('@');
  assert.equal(D.byRole(m.role('tab-option')[1], 'tab-option-host')[0].textContent, 'docs.google.com');
});

test('@ menu keys: arrows wrap, Enter / Tab pick and remove the typed characters, Esc closes and stays closed for that @', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  await m.type('보세요 @구', 6);
  await flush();
  const prompt = m.one('prompt');
  assert.equal(m.role('tab-option').length, 1);
  const up = await prompt.fire('keydown', { key: 'ArrowUp' });
  assert.equal(up.prevented, true);
  await m.type('보세요 @');
  await flush();
  await prompt.fire('keydown', { key: 'ArrowDown' });
  assert.equal(m.role('tab-option')[1].attributes['aria-selected'], 'true');
  await prompt.fire('keydown', { key: 'ArrowUp' });
  await prompt.fire('keydown', { key: 'ArrowUp' });
  assert.equal(m.role('tab-option')[2].attributes['aria-selected'], 'true', 'wraps to the last');
  const enter = await prompt.fire('keydown', { key: 'Enter', shiftKey: false });
  assert.equal(enter.prevented, true);
  await flush();
  assert.deepEqual(m.sent(), [], 'Enter picked, it did not send');
  assert.equal(prompt.value, '보세요 ', 'the @ characters are gone');
  assert.deepEqual(m.labels(), ['뉴스']);
  assert.equal(m.one('tab-menu').hidden, true);
  assert.equal(m.doc.activeElement, prompt);
  // Tab picks too, in the middle of the text
  await m.type('앞 @구글 뒤', 5);
  await flush();
  await prompt.fire('keydown', { key: 'Tab' });
  assert.equal(prompt.value, '앞  뒤');
  assert.deepEqual(m.labels(), ['뉴스', '구글 문서']);
  // Esc closes, and the same @ does not reopen while it is edited
  await m.type('@', 1);
  await flush();
  const esc = await prompt.fire('keydown', { key: 'Escape' });
  assert.equal(esc.prevented, true);
  assert.equal(m.one('tab-menu').hidden, true);
  const asked = m.cmds('ai_context_tabs').length;
  await m.type('@예', 2);
  assert.equal(m.one('tab-menu').hidden, true);
  assert.equal(m.cmds('ai_context_tabs').length, asked);
  await m.type('', 0);
  await m.type('@', 1);
  await flush();
  assert.equal(m.one('tab-menu').hidden, false);
});

test('@ menu: with nothing to pick Enter sends as usual; IME composition keys are left alone; mouse pick works', async () => {
  const m = mount('conversation', { active: null, tabs: [] });
  await m.session({});
  await m.type('@질문');
  await flush();
  assert.equal(m.one('tab-menu-empty').textContent, '멘션할 수 있는 탭이 없습니다.');
  await m.enter();
  assert.equal(m.sent().length, 1, 'Enter went to the send');
  const n = mount('conversation', { active: null });
  await n.session({});
  await n.type('@');
  await flush();
  const e = await n.one('prompt').fire('keydown', { key: 'Enter', isComposing: true });
  assert.equal(e.prevented, undefined);
  const down = await n.role('tab-option')[1].fire('mousedown', {});
  assert.equal(down.prevented, true, 'the input keeps the focus');
  await n.role('tab-option')[1].click();
  assert.deepEqual(n.labels(), ['구글 문서']);
  assert.equal(n.one('prompt').value, '');
});

test('@ menu: tabs that already have a chip are not offered (the automatic one included)', async () => {
  const m = mount('sidepanel');
  await m.session({});
  await m.type('@');
  await flush();
  assert.deepEqual(m.role('tab-option').map((o) => o.attributes['data-target']), ['TB', 'TC']);
  await D.byRole(m.chips()[0], 'attach-remove')[0].click();
  await m.type('@');
  await flush();
  assert.deepEqual(m.role('tab-option').map((o) => o.attributes['data-target']), ['TA', 'TB', 'TC'], 'a suppressed tab may still be mentioned');
  await m.role('tab-option')[0].click();
  assert.deepEqual(m.chips().map((c) => c.attributes['data-kind']), ['tab']);
  await m.type('x');
  await m.enter();
  assert.deepEqual(m.sent()[0].attachments, [{ type: 'tab', target_id: 'TA', name: '예시 페이지', url: TAB_A.url }], 'a mention is not "current"');
});

test('@ menu: a lookup that fails shows the core\'s text; a menu is closed by a click elsewhere and while a card waits', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  m.api.command = async (cmd) => { m.api.commands.push(cmd); return cmd.type === 'ai_context_tabs' ? { ok: false, error: '엔진이 준비되지 않았습니다.', revision: null } : { ok: true, revision: 1 }; };
  await m.type('@');
  await flush();
  assert.equal(m.one('tab-menu-empty').textContent, '엔진이 준비되지 않았습니다.');
  assert.equal(D.byRole(m.root, 'error').length ? D.byRole(m.root, 'error')[0].textContent : '', '', 'no error banner for a background lookup');
  await m.doc.fire('mousedown', { target: m.one('send') });
  assert.equal(m.one('tab-menu').hidden, true);
});

test('the count limit applies to mentions too', async () => {
  const m = mount('conversation', { active: null });
  await m.session({}, { max_items: 1 });
  await m.pick(file('a.txt'));
  await m.type('@');
  await flush();
  await m.role('tab-option')[0].click();
  assert.equal(m.chips().length, 1);
  assert.equal(m.one('attach-note').textContent, '첨부는 한 메시지에 1개까지 붙일 수 있습니다.');
});

// ---- what the first run of the two halves together showed (docs/CEF_R5_CONTEXT.md 14.2) -----------------------

test('the chip of a mentioned tab follows that tab: its title and address of now, and it goes when the tab is closed', async () => {
  // The conversation page: the active tab is no web page, so only the mention keeps the tab list in view.
  const m = mount('conversation', { active: null });
  await m.session({});
  await m.type('@');
  await flush();
  await m.role('tab-option')[1].click();
  assert.deepEqual(m.labels(), ['구글 문서']);
  const before = m.cmds('ai_context_tabs').length;
  m.state.tabs = [TAB_A, { ...TAB_B, title: '바뀐 제목', url: 'https://docs.google.com/y' }, TAB_C];
  await m.tabEvent('onUpdated', 2, { title: '바뀐 제목' }, {});
  assert.ok(m.cmds('ai_context_tabs').length > before, 'the list is asked for although no web page is in front');
  assert.deepEqual(m.labels(), ['바뀐 제목']);
  await m.type('x');
  await m.enter();
  assert.deepEqual(m.sent()[0].attachments, [{ type: 'tab', target_id: 'TB', name: '바뀐 제목', url: 'https://docs.google.com/y' }]);
  // a second mention, then its tab is closed
  await m.type('@');
  await flush();
  await m.role('tab-option')[0].click();
  assert.deepEqual(m.labels(), ['예시 페이지']);
  m.state.tabs = [TAB_C];
  await m.tabEvent('onRemoved', 1, {});
  assert.deepEqual(m.labels(), [], 'the chip of a closed tab is gone');
});

test('a tab the core still lists in the moment it closes loses its chip at the second look', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  await m.type('@');
  await flush();
  await m.role('tab-option')[0].click();
  assert.deepEqual(m.labels(), ['예시 페이지']);
  await m.tabEvent('onRemoved', 1, {}); // the list has not changed yet
  assert.deepEqual(m.labels(), ['예시 페이지']);
  m.state.tabs = [TAB_B, TAB_C];
  m.win.runTimers();
  await flush();
  assert.deepEqual(m.labels(), []);
});

test('without a mention or a removed chip the conversation page does not ask for the tab list on tab events', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  const before = m.cmds('ai_context_tabs').length;
  await m.tabEvent('onUpdated', 2, { title: 'x' }, {});
  await m.tabEvent('onRemoved', 2, {});
  assert.equal(m.cmds('ai_context_tabs').length, before);
});

test('a file name needs something before its dot, as in the core: ".env" has no extension', () => {
  const s = A.normalizeSettings(null);
  assert.equal(A.checkFile(file('.env'), s, 0).reason, '이미지와 글·코드 파일만 첨부할 수 있습니다.');
  assert.equal(A.checkFile(file('prod.env'), s, 0).reason, '');
  assert.equal(A.checkFile(file('.png', 10), s, 0).kind, null);
});

test('a failed upload says why in the chip and in its tip; a dropped folder is pointed at the menu', async () => {
  const m = mount('conversation', { active: null, upload: () => ({ ok: false, error: 'UTF-8로 읽히는 글 파일만 첨부할 수 있습니다.' }) });
  await m.session({});
  await m.pick(file('깨진글.txt'));
  const chip = m.chips()[0];
  assert.equal(chip.attributes['data-status'], 'failed');
  assert.equal(D.byRole(chip, 'attach-sub')[0].textContent, 'UTF-8로 읽히는 글 파일만 첨부할 수 있습니다.');
  assert.equal(chip.attributes.title, '깨진글.txt: UTF-8로 읽히는 글 파일만 첨부할 수 있습니다.');
  assert.equal(A.MSG.folder, "폴더는 '추가' 메뉴의 '폴더 첨부'로 붙여 주세요.");
});

test('the tab list stands in a field with the input, before it: it opens above the input', async () => {
  const m = mount('conversation', { active: null });
  await m.session({});
  const field = m.one('composer-field');
  assert.deepEqual(field.children.map((c) => c.attributes['data-role']), ['tab-menu', 'prompt']);
  // the field is a part of the composer box: chips above it, the tool row below
  const box = m.one('composer-box');
  assert.equal(box.parent, m.one('composer'));
  assert.deepEqual(box.children.map((c) => c.attributes['data-role']), ['suspension-cards', 'attach-area', 'composer-field', 'skill-menu', 'composer-notes', 'composer-tools']);
});

// ---- folders (3, 6.1, 9.1) ---------------------------------------------------------------------------------------

const FOLDER = { id: 'a1b2c3d4e5f6', name: '자료', path: 'D:\\문서\\자료' };
const picked = (folder) => () => ({ ok: true, revision: 1, folder });

test('폴더 첨부…: the folder the core\'s window gives becomes a chip with its path and what attaching means; sent as {type:directory,id}', async () => {
  const m = mount('conversation', { active: null, pickFolder: picked(FOLDER) });
  await m.session({});
  await m.addFolder();
  assert.deepEqual(m.cmds('ai_pick_folder'), [{ type: 'ai_pick_folder' }], 'the core is asked; the page names no path');
  assert.equal(m.one('attach-add-menu').hidden, true);
  assert.deepEqual(m.kinds(), ['folder']);
  const chip = m.chips()[0];
  assert.equal(D.byRole(chip, 'attach-label')[0].textContent, '자료');
  assert.equal(chip.attributes.title, 'D:\\문서\\자료\n이 대화에서 AI가 이 폴더의 파일을 읽을 수 있게 됩니다.');
  assert.equal(A.FOLDER_TIP, '이 대화에서 AI가 이 폴더의 파일을 읽을 수 있게 됩니다.');
  assert.equal(D.byRole(chip, 'attach-remove')[0].attributes['aria-label'], '자료 첨부 빼기');
  assert.equal(D.byRole(chip, 'attach-sub').length, 0, 'the path is in the tip, not in the chip');
  // a folder alone is a message (6.1)
  assert.equal(m.one('send').disabled, false);
  await m.enter();
  assert.deepEqual(m.sent()[0].attachments, [{ type: 'directory', id: 'a1b2c3d4e5f6' }]);
  assert.equal(m.sent()[0].prompt, '');
  assert.deepEqual(m.kinds(), [], 'the chip is gone after the send');
  assert.equal(m.one('send').disabled, true);
});

test('폴더 첨부…: a window closed without a choice adds nothing; a failure is told in the note; the chip can be removed', async () => {
  let answer = { ok: true, revision: 1, folder: null };
  const m = mount('conversation', { active: null, pickFolder: () => answer });
  await m.session({});
  await m.addFolder();
  assert.deepEqual(m.kinds(), []);
  assert.equal(m.one('attach-area').hidden, true, 'no chip and no note');
  answer = { ok: false, error: '폴더 고르기 창이 이미 열려 있습니다. 그 창에서 고르거나 창을 닫은 뒤 다시 시도해 주세요.', revision: null };
  await m.addFolder();
  assert.deepEqual(m.kinds(), []);
  assert.equal(m.one('attach-note').textContent, '폴더 고르기 창이 이미 열려 있습니다. 그 창에서 고르거나 창을 닫은 뒤 다시 시도해 주세요.');
  assert.equal(m.root.textContent.includes('명령을 처리하지 못했습니다'), false, 'no error banner: the refusal stays at the composer');
  answer = { ok: false, error: '', revision: null };
  await m.addFolder();
  assert.equal(m.one('attach-note').textContent, '폴더 고르기 창을 열지 못했습니다.');
  // an answer that is no folder is no chip
  for (const folder of [{ id: '', name: 'x', path: 'D:\\x' }, { id: 'd1', name: 'x', path: '' }, 'D:\\x', []]) {
    answer = { ok: true, revision: 1, folder };
    await m.addFolder();
    assert.deepEqual(m.kinds(), [], JSON.stringify(folder));
  }
  answer = { ok: true, revision: 1, folder: FOLDER };
  await m.addFolder();
  assert.deepEqual(m.kinds(), ['folder']);
  assert.equal(m.one('attach-note').hidden, true, 'a pick that worked clears the note');
  await D.byRole(m.chips()[0], 'attach-remove')[0].click();
  assert.deepEqual(m.kinds(), []);
  assert.equal(m.one('send').disabled, true);
  assert.deepEqual(m.cmds('ai_attachment_discard'), [], 'nothing was uploaded for a folder');
});

test('폴더 첨부…: the same folder twice is one chip; a folder without a name is shown by its path; folders count against the limit', async () => {
  let answer = { ok: true, revision: 1, folder: FOLDER };
  const m = mount('conversation', { active: null, pickFolder: () => answer });
  await m.session({}, { kinds: ['text', 'image'], max_items: 3 });
  await m.addFolder();
  answer = { ok: true, revision: 1, folder: { id: 'ffff00001111', name: '자료', path: 'd:\\문서\\자료\\' } };
  await m.addFolder();
  assert.deepEqual(m.labels(), ['자료'], 'the same folder, written another way');
  answer = { ok: true, revision: 1, folder: { id: 'd2', name: '', path: 'E:\\' } };
  await m.addFolder();
  assert.deepEqual(m.labels(), ['자료', 'E:\\']);
  await m.pick(file('a.txt'));
  assert.deepEqual(m.kinds(), ['folder', 'folder', 'text']);
  // full: the window is not even opened
  m.api.commands.length = 0;
  answer = { ok: true, revision: 1, folder: { id: 'd3', name: '셋째', path: 'F:\\셋째' } };
  await m.addFolder();
  assert.deepEqual(m.cmds('ai_pick_folder'), []);
  assert.equal(m.one('attach-note').textContent, '첨부는 한 메시지에 3개까지 붙일 수 있습니다.');
  await m.type('둘 다 봐 줘');
  await m.enter();
  assert.deepEqual(m.sent()[0].attachments, [{ type: 'directory', id: 'a1b2c3d4e5f6' }, { type: 'directory', id: 'd2' }, { type: 'file', id: 'f1' }]);
});

test('폴더 첨부…: while the folder window is open the item is disabled and nothing else is asked; the chip belongs to the conversation that asked', async () => {
  let release = null;
  const m = mount('conversation', { active: null, pickFolder: () => new Promise((resolve) => { release = resolve; }) });
  await m.session({});
  await m.addFolder();
  assert.equal(m.cmds('ai_pick_folder').length, 1);
  await m.one('attach-add').click();
  assert.equal(m.one('attach-add-folder').attributes['aria-disabled'], 'true');
  await m.one('attach-add-file').focus();
  await m.doc.activeElement.fire('keydown', { key: 'ArrowDown' });
  assert.equal(m.doc.activeElement, m.one('attach-add-tabs'), 'the keys pass over the disabled item');
  await m.one('attach-add-folder').click();
  await flush();
  assert.equal(m.cmds('ai_pick_folder').length, 1, 'one window at a time');
  // the composer goes on working meanwhile
  await m.pick(file('a.txt'));
  assert.deepEqual(m.kinds(), ['text']);
  release({ ok: true, revision: 1, folder: FOLDER });
  await flush();
  assert.deepEqual(m.kinds(), ['folder', 'text']);
  if (m.one('attach-add-menu').hidden) await m.one('attach-add').click();
  assert.equal(m.one('attach-add-folder').attributes['aria-disabled'], undefined);
});

test('a folder chip hides with the others while a card waits and goes with a queued message of a running turn', async () => {
  const m = mount('conversation', { active: null, pickFolder: picked(FOLDER) });
  await m.session({ status: 'running', run_id: 'r1' });
  await m.addFolder();
  assert.equal(D.text(m.one('send')), '대기열에 추가');
  await m.enter();
  assert.deepEqual(m.sent()[0].attachments, [{ type: 'directory', id: 'a1b2c3d4e5f6' }]);
  assert.equal(m.sent()[0].steer, undefined);
});

// ---- PDF (2.1, 2.4) -------------------------------------------------------------------------------------------------

test('PDF: taken when the core lists it; the chip is a file chip of its own kind and the file is uploaded as it is', async () => {
  const m = mount('conversation', { active: null });
  await m.session({}, { kinds: ['text', 'image', 'pdf'] });
  await m.pick(file('보고서.pdf', 2 * MB, 'application/pdf'), file('a.zip'), file('표.xlsx'));
  assert.deepEqual(m.kinds(), ['pdf']);
  assert.deepEqual(m.labels(), ['보고서.pdf']);
  assert.equal(D.byRole(m.chips()[0], 'attach-sub')[0].textContent, '2.0MB');
  assert.equal(m.api.uploads.length, 1);
  assert.equal(m.api.uploads[0].name, '보고서.pdf');
  assert.equal(m.one('attach-note').textContent, 'a.zip: 이미지, PDF, 글·코드 파일만 첨부할 수 있습니다.\n표.xlsx: Office 문서는 아직 읽을 수 없어 첨부할 수 없습니다.');
  await m.enter();
  assert.deepEqual(m.sent()[0].attachments, [{ type: 'file', id: 'f1' }]);
  // a core that lists no pdf (an older one) still refuses it before the upload
  const old = mount('conversation', { active: null });
  await old.session({}, { kinds: ['text', 'image'] });
  await old.pick(file('보고서.pdf', 100, 'application/pdf'));
  assert.deepEqual(old.kinds(), []);
  assert.equal(old.one('attach-note').textContent, '보고서.pdf: PDF는 아직 첨부할 수 없습니다.');
});

// ---- Word documents (.docx as extracted text) -----------------------------------------------------------------------

const DOCX_KINDS = { kinds: ['text', 'image', 'pdf', 'docx'] };
const DOCX_MIME = 'application/vnd.openxmlformats-officedocument.wordprocessingml.document';

test('docx classify: taken as extracted text only when the core lists docx; .doc/.docm/.xls/.pptx stay refused', () => {
  const s = A.normalizeSettings(DOCX_KINDS);
  assert.deepEqual(s.kinds, ['text', 'image', 'pdf', 'docx']);
  const docx = A.checkFile(file('보고서.DOCX', 100, DOCX_MIME), s, 0);
  assert.deepEqual([docx.kind, docx.documentKind, docx.reason], ['text', 'docx', '']);
  assert.equal(A.checkFile(file('a.doc'), s, 0).reason, 'Word 문서는 .docx 형식만 글로 추출해 첨부할 수 있습니다.');
  assert.equal(A.checkFile(file('a.docm'), s, 0).reason, 'Word 문서는 .docx 형식만 글로 추출해 첨부할 수 있습니다.');
  for (const name of ['a.xls', 'a.xlsx', 'a.xlsm', 'a.pptx', 'a.ppt']) assert.equal(A.checkFile(file(name), s, 0).reason, 'Office 문서는 아직 읽을 수 없어 첨부할 수 없습니다.', name);
  // the usual bounds hold for a .docx too
  assert.equal(A.checkFile(file('a.docx', 0), s, 0).reason, '비어 있는 파일입니다.');
  assert.equal(A.checkFile(file('a.docx', 32 * MB + 1), s, 0).reason, '파일은 32MB까지 첨부할 수 있습니다.');
  assert.equal(A.checkFile(file('a.docx'), s, 32).reason, '첨부는 한 메시지에 32개까지 붙일 수 있습니다.');
  // a core that does not list docx (an older one): refused before any upload
  assert.equal(A.checkFile(file('a.docx'), A.normalizeSettings({ kinds: ['text', 'image', 'pdf'] }), 0).reason, 'Office 문서는 아직 읽을 수 없어 첨부할 수 없습니다.');
});

test('pptx picker stages a presentation as text and labels its source before send', async () => {
  const caps = { kinds: ['text', 'image', 'pdf', 'docx', 'pptx'] };
  const text = '슬라이드 1\n연구 발표';
  const name = '회의.PPTX';
  const m = mount('conversation', { active:null, upload: () => ({ ok:true, attachment:{
    id:'slides', name:name + '.txt', mime_type:'text/plain', kind:'text', size:text.length,
    extracted_text:{source_kind:'pptx',source_name:name,character_count:text.length,preview:text}
  } }) });
  await m.session({}, caps);
  assert.match(m.one('attach-file-input').attributes.accept, /\.pptx(?:,|$)/);
  assert.match(A.checkFile(file('legacy.ppt'), A.normalizeSettings(caps), 0).reason, /\.pptx/);
  await m.pick(file(name, 900));
  assert.deepEqual(m.kinds(), ['pptx']);
  const chip=m.chips()[0];
  assert.equal(D.one(chip, 'attach-label').textContent, name);
  assert.match(chip.getAttribute('title'), /발표 순서/);
  await D.one(chip,'attach-remove').click();
  assert.deepEqual(m.kinds(), []);
});

test('hwpx opens only with a capable core and explains how to attach a legacy hwp', () => {
  const enabled = A.normalizeSettings({ kinds: ['text', 'hwpx'] });
  assert.equal(A.checkFile(file('일정.HWPX'), enabled, 0).documentKind, 'hwpx');
  assert.match(A.checkFile(file('일정.hwp'), enabled, 0).reason, /\.hwpx 형식으로 저장/);
  assert.ok(A.checkFile(file('일정.hwpx'), A.normalizeSettings({ kinds: ['text'] }), 0).reason);
});

test('xlsx picker stages a workbook as cell text with its source chip; old Excel formats and older cores are refused', async () => {
  const caps = { kinds: ['text', 'image', 'pdf', 'docx', 'pptx', 'xlsx'] };
  const s = A.normalizeSettings(caps);
  assert.deepEqual(s.kinds, caps.kinds);
  const text = '[시트 1: 매출]\nA1: 지역\tC1: 서울';
  const name = '매출 보고.XLSX';
  const m = mount('conversation', { active: null, upload: (f, fileName) => (/깨진/.test(fileName)
    ? { ok: false, error: 'Excel 통합 문서(.xlsx)를 읽을 수 없습니다. 손상되었거나 표준 Excel 통합 문서가 아닙니다.' }
    : { ok: true, attachment: { id: 'sheet', name: `${fileName}.txt`, mime_type: 'text/plain', kind: 'text', size: 40,
      extracted_text: { source_kind: 'xlsx', source_name: fileName, character_count: text.length, preview: text.replace(/\s+/g, ' ') } } }) });
  await m.session({}, caps);
  assert.match(m.one('attach-file-input').attributes.accept, /\.xlsx(?:,|$)/);
  assert.doesNotMatch(m.one('attach-file-input').attributes.accept, /\.xlsm|\.xls,/);
  await m.pick(file(name, 900), file('옛 표.xls'), file('매크로.xlsm'), file('깨진.xlsx'));
  assert.equal(m.one('attach-note').textContent, ['옛 표.xls', '매크로.xlsm'].map((n) => `${n}: Excel 파일은 .xlsx 형식으로 저장한 뒤 첨부해 주세요.`).join('\n'));
  assert.deepEqual(m.api.uploads.map((u) => u.name), [name, '깨진.xlsx'], 'the chosen workbook goes to the core as it is');
  assert.deepEqual(m.kinds(), ['xlsx', 'xlsx']);
  const [chip, broken] = m.chips();
  assert.equal(D.one(chip, 'attach-label').textContent, name);
  assert.equal(D.one(chip, 'attach-sub').textContent, `추출한 글 · ${text.length}자`);
  assert.match(chip.getAttribute('title'), /저장된 셀 값/);
  assert.match(chip.getAttribute('title'), /A1: 지역 C1: 서울/);
  assert.equal(broken.getAttribute('data-status'), 'failed');
  await D.one(chip, 'attach-remove').click();
  assert.deepEqual(m.labels(), ['깨진.xlsx']);
  assert.deepEqual(m.cmds('ai_attachment_discard'), [{ type: 'ai_attachment_discard', ids: ['sheet'] }], 'the staged text is discarded before sending');
  // a core that lists no xlsx keeps refusing it before any upload, with the message it knew
  const older = A.normalizeSettings({ kinds: ['text', 'image', 'pdf', 'docx', 'pptx'] });
  assert.equal(A.checkFile(file('a.xlsx'), older, 0).reason, '이 Office 파일 형식은 첨부를 지원하지 않습니다.');
  assert.match(A.checkFile(file('a.zip'), s, 0).reason, /Excel\(\.xlsx\)/);
});

function docxUpload(f, fileName) {
  if (!/\.docx$/i.test(fileName)) return { ok: true, attachment: { id: 'ft', name: fileName, mime_type: 'text/plain', size: f.size, kind: 'text' } };
  return { ok: true, attachment: { id: 'fd', name: `${fileName}.txt`, mime_type: 'text/plain', size: 3000, kind: 'text', extracted_text: { source_kind: 'docx', source_name: fileName, character_count: 1234, preview: '<b>첫 문단</b> 둘째' } } };
}

test('docx chip: picked or dropped, uploaded as chosen, shown as extracted text, sent as {type:file,id}', async () => {
  const m = mount('conversation', { active: null, upload: docxUpload });
  await m.session({}, DOCX_KINDS);
  assert.match(m.one('attach-file-input').attributes.accept, /\.docx/);
  assert.doesNotMatch(m.one('attach-file-input').attributes.accept, /\.docm|\.doc,|\.xlsx/);
  let release;
  m.state.gate = new Promise((resolve) => { release = resolve; });
  await m.pick(file('보고서.docx', 50000, DOCX_MIME));
  assert.equal(m.api.uploads.length, 1);
  assert.equal(m.api.uploads[0].name, '보고서.docx', 'the user-selected file goes to the core, which extracts its text');
  assert.equal(m.api.uploads[0].extra, undefined, 'not a pasted text');
  assert.deepEqual(m.kinds(), ['docx']);
  assert.equal(m.chips()[0].attributes['data-status'], 'uploading');
  assert.equal(D.byRole(m.chips()[0], 'attach-sub')[0].textContent, '글을 추출하는 중…');
  assert.equal(m.one('send').disabled, true, 'sending waits for the extraction');
  release();
  await flush();
  const chip = m.chips()[0];
  assert.equal(chip.attributes['data-status'], 'ready');
  assert.deepEqual(m.labels(), ['보고서.docx']);
  assert.equal(D.byRole(chip, 'attach-sub')[0].textContent, '추출한 글 · 1,234자');
  assert.match(chip.attributes.title, /본문 글만 추출해 일반 텍스트로 첨부합니다/);
  assert.match(chip.attributes.title, /<b>첫 문단<\/b> 둘째$/, 'the preview is shown as text');
  assert.equal(D.byRole(chip, 'attach-thumb').length, 0, 'no picture preview');
  assert.equal(D.byRole(chip, 'attach-label')[0].textContent, '보고서.docx');
  await m.enter();
  assert.deepEqual(m.sent()[0].attachments, [{ type: 'file', id: 'fd' }]);
  assert.deepEqual(m.chips(), [], 'cleared after the send');

  // dropped
  await m.drop({ types: ['Files'], items: [{ kind: 'file', getAsFile: () => file('끌어온.docx', 10, DOCX_MIME) }] });
  assert.deepEqual(m.labels(), ['끌어온.docx']);
  assert.equal(m.api.uploads[m.api.uploads.length - 1].name, '끌어온.docx');
});

test('docx chip removal discards the staged text; a refused document fails alone and the other chips stay', async () => {
  const m = mount('conversation', { active: null, upload: (f, name) => (/깨진/.test(name) ? { ok: false, error: 'Word 문서(.docx)를 읽을 수 없습니다. 손상되었거나 표준 Word 문서가 아닙니다.' } : docxUpload(f, name)) });
  await m.session({}, DOCX_KINDS);
  await m.pick(file('메모.txt'), file('보고서.docx'), file('깨진.docx'), file('옛.doc'));
  assert.deepEqual(m.labels(), ['메모.txt', '보고서.docx', '깨진.docx']);
  assert.equal(m.one('attach-note').textContent, '옛.doc: Word 문서는 .docx 형식만 글로 추출해 첨부할 수 있습니다.');
  const broken = m.chips()[2];
  assert.equal(broken.attributes['data-status'], 'failed');
  assert.equal(D.byRole(broken, 'attach-sub')[0].textContent, 'Word 문서(.docx)를 읽을 수 없습니다. 손상되었거나 표준 Word 문서가 아닙니다.');
  assert.deepEqual(m.chips().slice(0, 2).map((c) => c.attributes['data-status']), ['ready', 'ready']);
  await D.byRole(m.chips()[1], 'attach-remove')[0].click();
  assert.deepEqual(m.cmds('ai_attachment_discard'), [{ type: 'ai_attachment_discard', ids: ['fd'] }]);
  assert.deepEqual(m.labels(), ['메모.txt', '깨진.docx']);
  await m.enter();
  assert.deepEqual(m.sent()[0].attachments, [{ type: 'file', id: 'ft' }], 'the failed document is not sent');
});

// ---- a first message (6.1) -------------------------------------------------------------------------------------------

test('a first message makes its conversation: the chips of the draft are cleared even when the state of the new conversation arrives before the answer to ai_send', async () => {
  const draft = () => { const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } }); ai.workspace.active_id = null; return ai; };
  const m = mount('conversation', { active: null, pickFolder: picked(FOLDER) });
  await m.push(draft());
  await m.pick(file('a.txt'));
  await m.addFolder();
  assert.deepEqual(m.kinds(), ['folder', 'text']);
  const plain = m.api.command;
  m.api.command = async (cmd) => {
    if (cmd.type !== 'ai_send') return plain(cmd);
    m.api.commands.push(cmd);
    // the core publishes the state with the new conversation, and the answer comes after it
    m.api.push(v1Ai());
    await flush();
    return { ok: true, revision: 2, queued: false, conversation_id: 'c1' };
  };
  await m.type('첫 메시지');
  await m.enter();
  assert.deepEqual(m.sent()[0].attachments, [{ type: 'directory', id: FOLDER.id }, { type: 'file', id: 'f1' }]);
  assert.deepEqual(m.kinds(), []);
  // back where no conversation is shown: nothing of the message that was sent is there
  await m.push(draft());
  assert.deepEqual(m.kinds(), [], 'the chips of the sent message do not come back');
  assert.equal(m.one('prompt').value, '', 'the accepted text does not come back');
  assert.equal(m.one('send').disabled, true);
});

test('page region in the side panel is removable, keeps selected text, and reaches only the send attachment', async () => {
  const original = { text: '원래 선택한 글', source_kind: 'document' };
  const m = mount('sidepanel', { selection: original });
  await m.session();
  const pick = async () => {
    await m.one('attach-add').click();
    await m.one('attach-add-region').click();
    await flush();
  };
  let resolve;
  m.state.region = () => new Promise((done) => { resolve = done; });
  await pick();
  assert.equal(m.one('attach-region-status').hidden, false);
  assert.deepEqual(m.cmds('ai_context_region'), [{ type: 'ai_context_region', target_id: 'TA' }]);
  await m.one('attach-add').click();
  assert.equal(m.one('attach-add-region').getAttribute('aria-disabled'), 'true');
  await m.one('attach-add-region').click();
  assert.equal(m.cmds('ai_context_region').length, 1);
  resolve({ ok: true, region: null });
  await flush();
  assert.equal(m.one('attach-region-status').hidden, true);
  assert.deepEqual(m.kinds(), ['current-tab', 'selection']);
  await m.one('attach-add').click();

  await pick();
  m.chrome.active = { id: 2, url: TAB_B.url, title: TAB_B.title };
  m.state.tabs = [{ ...TAB_A, active: false }, { ...TAB_B, active: true }];
  await m.tabEvent('onActivated', { tabId: 2 });
  resolve({ ok: true, region: { text: '이전 탭의 늦은 선택' } });
  await flush();
  assert.equal(m.kinds().includes('region'), false);

  const other = v1Ai();
  other.workspace.conversations[1].runtime = 'v1';
  await m.push(other);
  await pick();
  await m.switchPanel(other.workspace.conversations[1].title);
  resolve({ ok: true, region: { text: '이전 대화의 늦은 선택' } });
  await flush();
  assert.equal(m.kinds().includes('region'), false);
  await m.switchPanel(other.workspace.conversations[0].title);

  const picked = { text: '버튼 두 개', element_summary: '버튼 모음', elements: [{ tag_name: 'button', text: '하나' }], truncated: true };
  await pick();
  resolve({ ok: true, region: picked });
  await flush();
  assert.ok(m.labels().includes('선택한 영역'));
  assert.ok(m.labels().some((label) => label.startsWith('선택한 글')));
  const region = m.chips().find((chip) => chip.getAttribute('data-kind') === 'region');
  assert.match(region.getAttribute('title'), /docs\.google\.com/);
  await D.one(region, 'attach-remove').click();
  assert.equal(m.kinds().includes('region'), false);
  await pick();
  resolve({ ok: true, region: picked });
  await flush();
  assert.equal(m.cmds('ai_side_chat_send').length, 0);
  await m.enter();
  const sent = m.sent()[0];
  assert.deepEqual(sent.attachments.filter((item) => item.type === 'selection'), [
    { type: 'selection', source_kind: 'document', text: original.text },
    { type: 'selection', source_kind: 'region', selection_kind: 'region', ...picked },
  ]);
  assert.equal(m.kinds().includes('region'), false);
});

test('page region choice needs a confirmed active web tab in the side panel', async () => {
  const cases = [mount('conversation'), mount('sidepanel', { tabs: [{ ...TAB_A, active: false }] })];
  for (const m of cases) {
    await m.session();
    await m.one('attach-add').click();
    assert.equal(m.role('attach-add-region').length, 0);
  }
});

// ---- 번역 요청 작성 (ai.page_actions: selection translate) ----------------------------------------------------

const SEL = { text: '원문입니다.', source_kind: 'document', chars: 6, truncated: false };
const translateButton = (m) => D.byRole(m.chips().find((c) => c.attributes['data-kind'] === 'selection'), 'attach-translate')[0];

test('translate selection: pins the text, writes the request at the caret, keeps the draft, sends nothing', async () => {
  const m = mount('sidepanel', { selection: { ...SEL, truncated: true } });
  await m.session({});
  await m.type('앞뒤', 1);
  await translateButton(m).click();
  await flush();
  assert.equal(m.one('prompt').value, '앞 첨부한 원문을 한국어로 번역해 주세요. 뒤');
  assert.deepEqual(m.kinds(), ['current-tab', 'pinned']);
  assert.equal(D.byRole(m.chips().find((c) => c.attributes['data-kind'] === 'pinned'), 'attach-badge')[0].textContent, '잘림', 'the cut mark stays');
  assert.equal(m.sent().length, 0, 'nothing is sent by the button');
  // the page selection changes or goes: the pinned text stays
  m.state.selection = { text: '다른 글', source_kind: 'document', chars: 4, truncated: false };
  await m.one('prompt').fire('focus');
  await flush();
  assert.deepEqual(m.kinds(), ['current-tab', 'pinned']);
  await m.enter();
  const att = m.sent()[0].attachments.filter((a) => a.type === 'selection');
  assert.deepEqual(att.map((a) => a.text), ['원문입니다.']);
  assert.ok(att.some((a) => a.text === '원문입니다.' && a.truncated === true));
});

test('translate selection: the same text is attached once, removal and the send clear the chip', async () => {
  const m = mount('sidepanel', { selection: SEL });
  await m.session({});
  await translateButton(m).click();
  await flush();
  await m.one('prompt').fire('focus');
  await flush();
  assert.deepEqual(m.kinds(), ['current-tab', 'pinned'], 'the same words are not offered a second time');
  await D.byRole(m.chips().find((c) => c.attributes['data-kind'] === 'pinned'), 'attach-remove')[0].click();
  assert.deepEqual(m.kinds(), ['current-tab']);
  m.state.selection = null;
  await m.one('prompt').fire('focus');
  await flush();
  m.state.selection = SEL;
  await m.one('prompt').fire('focus');
  await flush();
  await translateButton(m).click();
  await flush();
  await m.enter();
  assert.equal(m.sent()[0].attachments.filter((a) => a.type === 'selection').length, 1);
  assert.deepEqual(m.kinds(), ['current-tab'], 'cleared after the send');
});
