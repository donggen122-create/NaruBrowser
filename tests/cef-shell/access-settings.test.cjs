'use strict';
// Settings section "접근 권한" (docs/CEF_R4_PERMISSIONS.md 2 and 8).
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const C = require(path.join(ext, 'settings-catalog.js'));
const cards = require(path.join(ext, 'session-cards.js'));

const flush = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

const SETTINGS = () => ({
  default_permission_mode: 'guard',
  readable_roots: ['D:\\자료'],
  writable_roots: [],
  tool_rules: [{ pattern: 'mcp__*', action: 'ask' }, { pattern: 'write_file', action: 'allow' }],
});

function mount({ agent = true, getReply = null, setReply = null, pickFolder = null } = {}) {
  const store = { settings: SETTINGS() };
  const doc = D.makeDoc();
  const api = D.fakeApi((cmd) => {
    if (cmd.type === 'ai_permission_settings_get') return getReply ? getReply(cmd, store) : { ok: true, revision: 1, settings: store.settings };
    if (cmd.type === 'ai_permission_settings_set') {
      if (setReply) { const custom = setReply(cmd, store); if (custom) return custom; }
      const { type, ...patch } = cmd;
      store.settings = { ...store.settings, ...patch };
      return { ok: true, revision: 1, settings: store.settings };
    }
    if (cmd.type === 'ai_pick_folder') return pickFolder ? pickFolder(cmd) : { ok: true, revision: 1, folder: null };
    return { ok: true, revision: 1 };
  });
  const quiet = [];
  const view = cards.createAccessSettings(doc, {
    send: (plan) => api.command(plan),
    query: (plan) => { quiet.push(plan); return api.command(plan); },
  });
  doc.app.appendChild(view.el);
  const m = { api, doc, root: doc.app, store, view, quiet };
  m.push = async (ai) => { view.render({ ai }); await flush(); };
  m.role = (role) => D.byRole(m.root, role);
  m.one = (role) => D.one(m.root, role);
  m.sent = () => api.commands.filter((c) => c.type.startsWith('ai_permission_settings'));
  m.ready = async () => { await m.push(D.sampleAi(agent ? { agent_settings: { default_permission_mode: 'guard' } } : {})); return m; };
  return m;
}
const section = (m) => m.view.el;

test('the section is hidden (and nothing is read) without ai.agent_settings; it appears and loads once with them', async () => {
  const m = mount({ agent: false });
  await m.ready();
  assert.equal(section(m).hidden, true);
  assert.deepEqual(m.sent(), []);
  await m.push(D.sampleAi({ agent_settings: { default_permission_mode: 'guard' } }));
  assert.equal(section(m).hidden, false);
  assert.deepEqual(m.sent(), [{ type: 'ai_permission_settings_get' }]);
  await m.push(D.sampleAi({ agent_settings: { default_permission_mode: 'guard' } }));
  assert.equal(m.sent().length, 1, 'read once');
  // the core stops reporting agent settings: hidden again
  await m.push(D.sampleAi());
  assert.equal(section(m).hidden, true);
});

test('the section shows title, description and the three parts as in the contract', async () => {
  const m = await mount().ready();
  const text = D.text(section(m));
  for (const expected of [
    '기본 권한', '파일 권한',
    '에이전트가 이 폴더의 파일을 볼 수 있습니다',
    '에이전트가 이 폴더에서 파일을 만들고 고치고 지울 수 있습니다. 목록을 작게 유지하세요.',
    '도구 권한', '규칙 우선순위: 막기가 묻기보다 먼저, 그다음 허용.',
  ]) assert.ok(text.includes(expected), expected);
  assert.equal(m.one('access-rule-input').getAttribute('placeholder'), '도구 이름 또는 글롭. 예: read_file, mcp__*');
  assert.deepEqual(m.role('access-mode').map((e) => e.children[0].textContent), ['읽기 전용', '가드', '전체 접근']);
  assert.deepEqual(m.role('access-mode').map((e) => e.attributes['aria-checked']), ['false', 'true', 'false']);
  assert.equal(m.one('access-modes').attributes.role, 'radiogroup');
  assert.deepEqual(m.role('access-read-row').map((e) => e.children[0].textContent), ['D:\\자료']);
  assert.equal(m.one('access-read-empty').hidden, true);
  assert.equal(m.one('access-write-empty').hidden, false);
  assert.deepEqual(m.role('access-rule-row').map((e) => e.children[0].textContent), ['mcp__*', 'write_file']);
  assert.deepEqual(m.role('access-rule-select').map((e) => e.value), ['ask', 'allow']);
  assert.deepEqual(D.all(m.one('access-rule-action'), (e) => e.tagName === 'OPTION').map((e) => e.textContent), ['확인 없이 실행', '실행 전에 묻기', '막기']);
});

test('default permission: saves the field alone; full access asks first', async () => {
  const m = await mount().ready();
  m.api.commands.length = 0;
  await m.role('access-mode')[0].click();
  assert.deepEqual(m.sent(), [{ type: 'ai_permission_settings_set', default_permission_mode: 'read-only' }]);
  assert.deepEqual(m.role('access-mode').map((e) => e.attributes['aria-checked']), ['true', 'false', 'false']);
  m.api.commands.length = 0;
  await m.role('access-mode')[0].click();
  assert.deepEqual(m.sent(), [], 'the current mode is not saved again');
  // full access: dialog, cancel
  await m.role('access-mode')[2].click();
  assert.equal(m.one('perm-dialog-backdrop').hidden, false);
  assert.equal(D.text(m.one('perm-dialog')).includes('전체 접근을 켤까요?'), true);
  assert.deepEqual(m.sent(), []);
  await m.one('perm-dialog-cancel').click();
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('perm-dialog-backdrop').hidden, true);
  // full access: confirm
  await m.role('access-mode')[2].click();
  await m.one('perm-dialog-confirm').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_permission_settings_set', default_permission_mode: 'full-access' }]);
  assert.deepEqual(m.role('access-mode').map((e) => e.attributes['aria-checked']), ['false', 'false', 'true']);
});

test('the question token budget defaults to unlimited, saves a positive integer, and clears', async () => {
  const m = await mount().ready();
  m.api.commands.length = 0;
  const input = m.one('access-turn-budget-input');
  const save = m.one('access-turn-budget-save');
  const error = m.one('access-error-turn-budget');
  assert.equal(input.value, '');
  assert.equal(input.getAttribute('placeholder'), '제한 없음');
  for (const invalid of ['0', '-1', '3.5', '1e3', '4294967296']) {
    input.value = invalid;
    await save.click();
    assert.equal(error.hidden, false);
  }
  assert.deepEqual(m.sent(), []);
  input.value = '2500';
  await input.fire('keydown', { key: 'Enter' });
  assert.deepEqual(m.sent(), [{ type: 'ai_permission_settings_set', turn_token_budget: 2500 }]);
  assert.equal(input.value, '2500');
  assert.equal(error.hidden, true);
  input.value = '';
  await save.click();
  assert.deepEqual(m.sent()[1], { type: 'ai_permission_settings_set', turn_token_budget: null });
  assert.equal(input.value, '');
});

test('folders: add by typing a path, remove; whole list is saved; empty and duplicate paths are refused here', async () => {
  const m = await mount().ready();
  m.api.commands.length = 0;
  const input = m.one('access-write-input');
  await m.one('access-write-add').click();
  assert.equal(m.one('access-error-write').textContent, '폴더 경로를 입력하세요.');
  assert.deepEqual(m.sent(), []);
  input.value = '  D:\\작업  ';
  await m.one('access-write-add').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_permission_settings_set', writable_roots: ['D:\\작업'] }]);
  assert.deepEqual(m.role('access-write-row').map((e) => e.children[0].textContent), ['D:\\작업']);
  assert.equal(input.value, '', 'the field is emptied after a save');
  assert.equal(m.one('access-error-write').hidden, true);
  // Enter adds too
  m.api.commands.length = 0;
  input.value = 'D:\\작업';
  await input.fire('keydown', { key: 'Enter' });
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('access-error-write').textContent, '이미 목록에 있습니다.');
  input.value = 'E:\\더';
  await input.fire('keydown', { key: 'Enter' });
  assert.deepEqual(m.sent(), [{ type: 'ai_permission_settings_set', writable_roots: ['D:\\작업', 'E:\\더'] }]);
  // remove
  m.api.commands.length = 0;
  await m.role('access-write-remove')[0].click();
  assert.deepEqual(m.sent(), [{ type: 'ai_permission_settings_set', writable_roots: ['E:\\더'] }]);
  await m.role('access-read-remove')[0].click();
  assert.equal(m.sent()[1].readable_roots.length, 0);
  assert.equal(m.one('access-read-empty').hidden, false);
});

test('tool rules: add with an action, change the action, remove, re-adding a pattern replaces its action', async () => {
  const m = await mount().ready();
  m.api.commands.length = 0;
  await m.one('access-rule-add').click();
  assert.equal(m.one('access-error-rules').hidden, false);
  assert.deepEqual(m.sent(), []);
  m.one('access-rule-input').value = ' bash ';
  m.one('access-rule-action').value = 'deny';
  await m.one('access-rule-add').click();
  assert.deepEqual(m.sent(), [{ type: 'ai_permission_settings_set', tool_rules: [{ pattern: 'mcp__*', action: 'ask' }, { pattern: 'write_file', action: 'allow' }, { pattern: 'bash', action: 'deny' }] }]);
  assert.deepEqual(m.role('access-rule-select').map((e) => e.value), ['ask', 'allow', 'deny']);
  assert.equal(m.one('access-rule-input').value, '');
  // change an existing rule
  m.api.commands.length = 0;
  const select = m.role('access-rule-select')[0];
  select.value = 'deny';
  await select.fire('change');
  assert.deepEqual(m.sent()[0].tool_rules.map((r) => [r.pattern, r.action]), [['mcp__*', 'deny'], ['write_file', 'allow'], ['bash', 'deny']]);
  // the same pattern again: replaced, not duplicated
  m.api.commands.length = 0;
  m.one('access-rule-input').value = 'write_file';
  m.one('access-rule-action').value = 'ask';
  await m.one('access-rule-add').click();
  assert.deepEqual(m.sent()[0].tool_rules.map((r) => [r.pattern, r.action]), [['mcp__*', 'deny'], ['write_file', 'ask'], ['bash', 'deny']]);
  // remove
  m.api.commands.length = 0;
  await m.role('access-rule-remove')[1].click();
  assert.deepEqual(m.sent()[0].tool_rules.map((r) => r.pattern), ['mcp__*', 'bash']);
});

test('a failed save shows the error where it happened and keeps the list as it was', async () => {
  const m = mount({ setReply: () => ({ ok: false, error: '폴더가 없습니다: D:\\없음' }) });
  await m.ready();
  m.one('access-read-input').value = 'D:\\없음';
  await m.one('access-read-add').click();
  assert.equal(m.one('access-error-read').hidden, false);
  assert.equal(m.one('access-error-read').textContent, '폴더가 없습니다: D:\\없음');
  assert.deepEqual(m.role('access-read-row').map((e) => e.children[0].textContent), ['D:\\자료']);
  assert.equal(m.one('access-read-input').value, 'D:\\없음', 'the typed path stays for a correction');
  await m.role('access-mode')[0].click();
  assert.equal(m.one('access-error-mode').textContent, '폴더가 없습니다: D:\\없음');
  assert.equal(m.role('access-mode')[1].attributes['aria-checked'], 'true');
  // the next success clears the message
  m.api.command = async (cmd) => { m.api.commands.push(cmd); return { ok: true, revision: 1 }; };
  await m.one('access-read-add').click();
  assert.equal(m.one('access-error-read').hidden, true);
});

test('a failed read shows the error with a retry button', async () => {
  let fail = true;
  const m = mount({ getReply: (cmd, store) => (fail ? { ok: false, error: '읽지 못했습니다.' } : { ok: true, revision: 1, settings: store.settings }) });
  await m.ready();
  assert.equal(m.one('access-load-error').textContent, '읽지 못했습니다.');
  assert.equal(m.one('access-body').hidden, true);
  fail = false;
  await m.one('access-retry').click();
  assert.equal(m.one('access-body').hidden, false);
  assert.equal(m.role('access-rule-row').length, 2);
});

// ---- the folder window (docs/CEF_R5_CONTEXT.md 3: "R4 설정 화면의 폴더 더하기도 이 명령으로 경로를 받는다") --------

test('folders: 폴더 더하기… asks the core for its folder window and adds what was chosen like a typed path', async () => {
  let answer = { ok: true, revision: 1, folder: { id: 'd1', name: '작업', path: 'D:\\작업' } };
  const m = await mount({ pickFolder: () => answer }).ready();
  m.api.commands.length = 0;
  for (const name of ['read', 'write']) {
    // the button stands under the list; the typed path is folded into a disclosure under it
    const block = m.one(`access-${name}`);
    assert.deepEqual(block.children.slice(2).map((c) => c.attributes['data-role'] || c.className), [`access-${name}-list`, `access-${name}-empty`, 'access-pick-line', `access-${name}-typed`, `access-error-${name}`]);
    assert.equal(m.one(`access-${name}-pick`).parent.className, 'access-pick-line');
    const typed = m.one(`access-${name}-typed`);
    assert.equal(typed.tagName, 'DETAILS');
    assert.equal(typed.children[0].tagName, 'SUMMARY');
    assert.equal(typed.children[0].textContent, '경로 직접 입력');
    assert.deepEqual(typed.children[1].children.map((c) => c.attributes['data-role']), [`access-${name}-input`, `access-${name}-add`]);
    assert.equal(m.one(`access-${name}-pick`).textContent, '폴더 더하기…');
  }
  assert.equal(m.one('access-write-pick').attributes['aria-label'], '쓰기 폴더 더하기');
  await m.one('access-write-pick').click();
  await flush();
  assert.deepEqual(m.api.commands, [{ type: 'ai_pick_folder' }, { type: 'ai_permission_settings_set', writable_roots: ['D:\\작업'] }]);
  assert.deepEqual(m.role('access-write-row').map((e) => e.children[0].textContent), ['D:\\작업']);
  assert.equal(m.one('access-write-input').value, '');
  // the read list has its own button
  m.api.commands.length = 0;
  answer = { ok: true, revision: 1, folder: { id: 'd2', name: '읽기', path: 'E:\\읽기' } };
  await m.one('access-read-pick').click();
  await flush();
  assert.deepEqual(m.sent(), [{ type: 'ai_permission_settings_set', readable_roots: ['D:\\자료', 'E:\\읽기'] }]);
  // a folder that is already in the list: the same refusal as for a typed path, and the path stays in the field
  m.api.commands.length = 0;
  answer = { ok: true, revision: 1, folder: { id: 'd3', name: '자료', path: 'D:\\자료' } };
  await m.one('access-read-pick').click();
  await flush();
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('access-error-read').textContent, '이미 목록에 있습니다.');
  assert.equal(m.one('access-read-input').value, 'D:\\자료');
});

test('folders: a window closed without a choice changes nothing; a failure is told at its list, not in the banner', async () => {
  let answer = { ok: true, revision: 1, folder: null };
  const m = await mount({ pickFolder: () => answer }).ready();
  m.api.commands.length = 0;
  m.one('access-read-input').value = 'D:\\치던 경로';
  await m.one('access-read-pick').click();
  await flush();
  assert.deepEqual(m.sent(), []);
  assert.equal(m.one('access-read-input').value, 'D:\\치던 경로', 'what was being typed is kept');
  assert.equal(m.one('access-error-read').hidden, true);
  answer = { ok: false, error: '폴더 고르기 창이 이미 열려 있습니다. 그 창에서 고르거나 창을 닫은 뒤 다시 시도해 주세요.', revision: null };
  await m.one('access-read-pick').click();
  await flush();
  assert.equal(m.one('access-error-read').textContent, '폴더 고르기 창이 이미 열려 있습니다. 그 창에서 고르거나 창을 닫은 뒤 다시 시도해 주세요.');
  assert.equal(m.one('access-error-write').hidden, true, 'only the list that asked says it');
  assert.equal(m.root.textContent.includes('명령을 처리하지 못했습니다'), false);
  answer = { ok: false, error: '', revision: null };
  await m.one('access-write-pick').click();
  await flush();
  assert.equal(m.one('access-error-write').textContent, '폴더 고르기 창을 열지 못했습니다.');
  assert.deepEqual(m.sent(), []);
});

test('folders: while the folder window is open the controls of the section wait, and they come back when it closes', async () => {
  let release = null;
  const m = await mount({ pickFolder: () => new Promise((resolve) => { release = resolve; }) }).ready();
  m.api.commands.length = 0;
  // not awaited: the click handler itself waits for the window
  m.one('access-read-pick').click();
  await flush();
  for (const role of ['access-read-pick', 'access-write-pick', 'access-read-add', 'access-write-input', 'access-rule-add']) assert.equal(m.one(role).disabled, true, role);
  await m.one('access-write-pick').click();
  await flush();
  assert.equal(m.api.commands.filter((c) => c.type === 'ai_pick_folder').length, 1, 'one window at a time');
  release({ ok: true, revision: 1, folder: null });
  await flush();
  for (const role of ['access-read-pick', 'access-write-pick', 'access-read-add', 'access-write-input', 'access-rule-add']) assert.equal(m.one(role).disabled, false, role);
});

test('the access deep link targets the catalog permission section and row', () => {
  const route = C.resolveRoute('#access');
  assert.deepEqual([route.pageId, route.sectionId], ['agents', 'access']);
  const row = C.ROW_BY_ID['default-permission-mode'];
  assert.equal(row.sectionId, route.sectionId);
  assert.equal(row.controlType, 'segment');
});

test('chooses, replaces and restores a completion sound without changing whether sound is enabled', async () => {
  const m = await mount({
    getReply: (_cmd, store) => ({ ok: true, settings: { ...store.settings, completion_sound: false }, completion_sound_file: '기존.wav' }),
  }).ready();
  const input = m.one('access-sound-input');
  const filename = m.one('access-sound-file');
  const toggle = m.role('access-notice').find((item) => item.getAttribute('data-notice') === 'completion_sound');
  assert.equal(toggle.checked, false);
  assert.equal(filename.textContent, '기존.wav');
  assert.equal(m.one('access-sound-pick').textContent, '소리 파일 바꾸기…');

  const file = (name, size = 3) => ({ name, size, arrayBuffer: async () => Uint8Array.of(82, 73, 70).buffer });
  input.files = [file('거절.mp3')];
  await input.fire('change');
  assert.match(m.one('access-error-sound').textContent, /PCM WAV/);
  assert.equal(filename.textContent, '기존.wav');
  input.files = [file('다른.wav')];
  await input.fire('change');
  assert.deepEqual(m.api.commands.filter((cmd) => cmd.type.startsWith('ai_completion_sound')), [
    { type: 'ai_completion_sound_set', name: '다른.wav', wav_base64: 'UklG' },
  ]);
  assert.equal(filename.textContent, '다른.wav');
  assert.equal(toggle.checked, false);

  await m.one('access-sound-reset').click();
  assert.equal(m.api.commands.at(-1).type, 'ai_completion_sound_reset');
  assert.equal(filename.textContent, 'Windows 기본 알림음');
  assert.equal(m.one('access-sound-reset').hidden, true);
  assert.equal(toggle.checked, false);
  assert.equal(m.sent().length, 1, 'no permission field was written');
});

test('previews through the scoped preview command, for a chosen file and for the default sound', async () => {
  let reply = { ok: true, requested: true, enabled: true, custom: true };
  const m = await mount({
    getReply: (_cmd, store) => ({ ok: true, settings: store.settings, completion_sound_file: '기존.wav' }),
  }).ready();
  const origSend = m.api.command;
  m.api.command = async (cmd) => (cmd.type === 'ai_completion_sound_preview' ? (m.api.commands.push(cmd), reply) : origSend(cmd));
  const button = m.one('access-sound-preview');
  const status = m.one('access-sound-preview-status');
  assert.equal(button.textContent, '소리 미리 듣기');
  assert.equal(status.hidden, true);

  await button.click();
  assert.deepEqual(m.api.commands.filter((c) => c.type === 'ai_completion_sound_preview'), [{ type: 'ai_completion_sound_preview' }]);
  assert.match(status.textContent, /선택한 소리 재생을 요청/);
  assert.match(status.textContent, /확인하지 않습니다/);
  reply = { ok: true, requested: false, enabled: false, custom: true };
  await button.click();
  assert.match(status.textContent, /꺼져 있어/);
  reply = { ok: true, requested: false, enabled: true, custom: true };
  await button.click();
  assert.match(status.textContent, /재생하지 못했습니다/);
  reply = { ok: false, error: '코어 오류' };
  await button.click();
  assert.equal(status.textContent, '코어 오류');
  assert.equal(button.disabled, false);

  // default sound: the same preview command, no file name or path, and a silent scheme is explained
  await m.one('access-sound-reset').click();
  assert.equal(status.hidden, true);
  reply = { ok: true, requested: true, enabled: true, custom: false };
  await button.click();
  assert.match(status.textContent, /Windows 기본 알림음 재생을 요청/);
  reply = { ok: true, requested: false, enabled: true, custom: false };
  await button.click();
  assert.match(status.textContent, /소리 없음/);
  const previews = m.api.commands.filter((c) => c.type === 'ai_completion_sound_preview');
  assert.ok(previews.every((c) => Object.keys(c).length === 1));
  assert.equal(m.api.commands.filter((c) => c.type === 'ai_completion_sound_play').length, 0, 'notice play command is not used');
  assert.equal(m.sent().length, 1, 'no permission field was written');
});

test('drops a preview answer that arrives after the sound or a setting changed', async () => {
  let release;
  const m = await mount({
    getReply: (_cmd, store) => ({ ok: true, settings: store.settings, completion_sound_file: '기존.wav' }),
  }).ready();
  const origSend = m.api.command;
  m.api.command = async (cmd) => {
    if (cmd.type !== 'ai_completion_sound_preview') return origSend(cmd);
    m.api.commands.push(cmd);
    return new Promise((resolve) => { release = () => resolve({ ok: true, requested: true, enabled: true, custom: true }); });
  };
  const button = m.one('access-sound-preview');
  const status = m.one('access-sound-preview-status');
  const pending = button.click();
  await Promise.resolve();
  assert.equal(button.disabled, true, 'a second preview cannot start while one is open');
  await m.one('access-sound-reset').click();
  release();
  await pending;
  assert.equal(status.hidden, true, 'the stale answer is not shown');
  assert.equal(button.disabled, false);
});
