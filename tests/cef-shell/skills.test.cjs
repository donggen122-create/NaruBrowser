'use strict';
// C12 skills UI: composer slash menu, settings "스킬" section, import preview, export, message mark.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const V = require(path.join(ext, 'ai-view.js'));

const skill = (name, over = {}) => ({
  name, title: `${name} 제목`, description: `${name} 설명`, instructions: `${name} 지시`, argument_hint: '', enabled: true, origin: 'user', updated_at_ms: 1794470000000, ...over,
});
const BUILTINS = [
  skill('요약', { title: '요약', description: '핵심 위주로 요약', origin: 'builtin' }),
  skill('번역', { title: '번역', description: '다른 언어로', origin: 'builtin', argument_hint: '[언어]' }),
  skill('메일', { title: '메일 초안', origin: 'builtin', enabled: false }),
];
const skills = (items = BUILTINS, over = {}) => ({ items, import: null, error: null, ...over });
const withSkills = (s, over = {}) => D.sampleAi({ skills: s, ...over });

function mount(name, { ai, reply, hash = '#plugins/skills' } = {}) {
  const api = D.fakeApi(reply);
  const settings = name === 'settings' ? D.mountSettings({ hash, api }) : null;
  const { doc, chrome, win } = settings || { doc: D.makeDoc(), chrome: D.fakeChrome(), win: D.fakeWin() };
  win.Blob = Blob; win.blobs = []; win.revoked = [];
  win.URL = { createObjectURL: (blob) => { win.blobs.push(blob); return `blob:naru/${win.blobs.length}`; }, revokeObjectURL: (url) => win.revoked.push(url) };
  const anchors = [];
  const create = doc.createElement;
  doc.createElement = (tag) => { const el = create(tag); if (tag === 'a') { el.click = async () => { anchors.push(el); }; } return el; };
  const page = settings?.page || P.PAGES[name]({ doc, win, chrome, api });
  api.commands.length = 0;
  if (ai) api.push(ai);
  return { doc, api, chrome, win, page, root: doc.app, anchors };
}
const type = (el, value, extra = {}) => { el.value = value; if ('selectionStart' in extra) el.selectionStart = extra.selectionStart; return el.fire('input'); };
const names = (root) => D.byRole(root, 'skill-option').map((el) => el.attributes['data-name']);
const key = (el, k, extra = {}) => el.fire('keydown', { key: k, ...extra });

// ---- normalization -----------------------------------------------------------------------

test('normalizeAi gives safe skills defaults when the host sends none', () => {
  for (const raw of [undefined, null, 'x', [], {}]) {
    const s = V.normalizeAi(raw === undefined ? {} : { skills: raw }).skills;
    assert.deepEqual(s, { items: [], import: null, error: '' });
  }
});

test('normalizeSkills keeps valid items, defaults the rest and drops malformed or duplicate ones', () => {
  const s = V.normalizeSkills({
    items: [skill('a'), null, { name: '' }, { title: 'x' }, { name: 'a', title: 'dup' },
      { name: 'b', title: 7, enabled: 'yes', origin: 'weird', updated_at_ms: 'soon' }, { name: 'c', origin: 'import', enabled: true }, { name: 'd', origin: 'builtin' }],
    import: { imported: 2, skipped: -1, refused: ['이유', 5] }, error: '파일 손상',
  });
  assert.deepEqual(s.items.map((i) => i.name), ['a', 'b', 'c', 'd']);
  assert.equal(s.items[1].title, '');
  assert.equal(s.items[1].enabled, false);
  assert.equal(s.items[1].origin, 'user');
  assert.equal(s.items[1].updated_at_ms, null);
  assert.equal(s.items[2].origin, 'import');
  assert.equal(s.items[3].origin, 'builtin');
  assert.deepEqual(s.import, { imported: 2, skipped: 0, refused: ['이유'] });
  assert.equal(s.error, '파일 손상');
  assert.equal(V.normalizeSkills({ import: 'x' }).import, null);
});

test('skillNameProblem follows the name rule', () => {
  for (const ok of ['번역', 'translate-en', 'ab12', 'a', '가'.repeat(32), '한글English-1']) assert.equal(V.skillNameProblem(ok), '', ok);
  for (const bad of ['', 'a b', 'a\tb', 'a'.repeat(33), 'a_b', 'a.b', '번역!', '<b>', 'a/b']) assert.notEqual(V.skillNameProblem(bad), '', bad);
});

// ---- composer slash menu -----------------------------------------------------------------

test('slash menu lists enabled skills only, filtered by name, title or hint', async () => {
  const items = [...BUILTINS, skill('회의록', { title: '회의 정리', argument_hint: '[날짜]' })];
  const { root } = mount('conversation', { ai: withSkills(skills(items)) });
  const prompt = D.one(root, 'prompt');
  assert.equal(D.one(root, 'skill-menu').hidden, true);
  await type(prompt, '/');
  assert.deepEqual(names(root), ['요약', '번역', '회의록'], 'the disabled 메일 is not offered');
  assert.equal(D.one(root, 'skill-menu').hidden, false);
  await type(prompt, '/번');
  assert.deepEqual(names(root), ['번역']);
  await type(prompt, '/정리');
  assert.deepEqual(names(root), ['회의록'], 'matches the title');
  await type(prompt, '/날짜');
  assert.deepEqual(names(root), ['회의록'], 'matches the argument hint');
  const row = D.byRole(root, 'skill-option')[0];
  assert.match(D.text(row), /\/회의록/);
  assert.match(D.text(row), /회의 정리/);
  assert.match(D.text(row), /\[날짜\]/);
  await type(prompt, '/없는이름');
  assert.equal(D.one(root, 'skill-menu').hidden, true, 'no match: no menu, Enter sends as usual');
});

test('name matches sort before title matches and the filter is case-insensitive', async () => {
  const items = [skill('zeta', { title: 'Alpha 도구' }), skill('alpha-1'), skill('Beta', { enabled: true })];
  const { root } = mount('conversation', { ai: withSkills(skills(items)) });
  await type(D.one(root, 'prompt'), '/ALPHA');
  assert.deepEqual(names(root), ['alpha-1', 'zeta']);
});

test('menu only shows while the caret is in the first word of a "/" message', async () => {
  const { root } = mount('conversation', { ai: withSkills(skills()) });
  const prompt = D.one(root, 'prompt');
  await type(prompt, '요약 /번');
  assert.equal(D.one(root, 'skill-menu').hidden, true, 'not at the start');
  await type(prompt, '/번역 영어');
  assert.equal(D.one(root, 'skill-menu').hidden, true, 'caret is past the first word');
  await type(prompt, '/번역 영어', { selectionStart: 2 });
  assert.deepEqual(names(root), ['번역'], 'caret moved back into the first word');
  await type(prompt, '//번');
  assert.equal(D.one(root, 'skill-menu').hidden, true, '// is the literal escape');
  await type(prompt, '/번', { selectionStart: 0 });
  assert.equal(D.one(root, 'skill-menu').hidden, true, 'caret before the slash');
});

test('arrow keys move, Enter and Tab pick, Esc closes, the input keeps focus', async () => {
  const { root, api, doc } = mount('conversation', { ai: withSkills(skills([skill('a1'), skill('a2'), skill('a3')])) });
  const prompt = D.one(root, 'prompt');
  await type(prompt, '/a');
  const selected = () => D.byRole(root, 'skill-option').map((el) => el.attributes['aria-selected']);
  assert.deepEqual(selected(), ['true', 'false', 'false']);
  let e = await key(prompt, 'ArrowDown');
  assert.equal(e.prevented, true);
  assert.deepEqual(selected(), ['false', 'true', 'false']);
  await key(prompt, 'ArrowDown'); await key(prompt, 'ArrowDown');
  assert.deepEqual(selected(), ['true', 'false', 'false'], 'wraps around');
  await key(prompt, 'ArrowUp');
  assert.deepEqual(selected(), ['false', 'false', 'true'], 'wraps upward');
  e = await key(prompt, 'Enter');
  assert.equal(e.prevented, true);
  assert.equal(prompt.value, '/a3 ');
  assert.equal(doc.activeElement, prompt);
  assert.equal(D.one(root, 'skill-menu').hidden, true);
  assert.equal(api.commands.length, 0, 'Enter picked, nothing was sent');

  await type(prompt, '/a');
  await key(prompt, 'ArrowDown');
  await key(prompt, 'Tab');
  assert.equal(prompt.value, '/a2 ');

  await type(prompt, '/a');
  e = await key(prompt, 'Escape');
  assert.equal(D.one(root, 'skill-menu').hidden, true);
  assert.equal(e.prevented, true);
  assert.equal(prompt.value, '/a', 'Esc leaves the text alone');
  await type(prompt, '/a1');
  assert.equal(D.one(root, 'skill-menu').hidden, false, 'typing opens it again');
});

test('picking keeps the rest of the message and a click on an option picks it', async () => {
  const { root } = mount('conversation', { ai: withSkills(skills([skill('번역', { argument_hint: '[언어]' }), skill('번호')])) });
  const prompt = D.one(root, 'prompt');
  await type(prompt, '/번 영어로 바꿔 줘', { selectionStart: 2 });
  await key(prompt, 'Enter');
  assert.equal(prompt.value, '/번역 영어로 바꿔 줘');
  await type(prompt, '/번');
  const mouse = await D.byRole(root, 'skill-option')[1].fire('mousedown');
  assert.equal(mouse.prevented, true, 'keeps focus in the input');
  await D.byRole(root, 'skill-option')[1].click();
  assert.equal(prompt.value, '/번호 ');
});

test('Enter with the menu closed still sends; Shift+Enter never picks', async () => {
  const { root, api } = mount('conversation', { ai: withSkills(skills()) });
  const prompt = D.one(root, 'prompt');
  await type(prompt, '/요약 이 글');
  const e = await key(prompt, 'Enter');
  assert.equal(e.prevented, true);
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(api.commands.map((c) => c.type), ['ai_send']);
  assert.equal(api.commands[0].prompt, '/요약 이 글');
  await type(prompt, '/요');
  const shifted = await key(prompt, 'Enter', { shiftKey: true });
  assert.notEqual(shifted.prevented, true);
  assert.equal(prompt.value, '/요');
});

test('IME composition: keys are left alone and nothing is sent or picked', async () => {
  const { root, api } = mount('conversation', { ai: withSkills(skills()) });
  const prompt = D.one(root, 'prompt');
  await type(prompt, '/번');
  for (const k of ['Enter', 'ArrowDown', 'ArrowUp', 'Tab', 'Escape']) {
    const e = await key(prompt, k, { isComposing: true });
    assert.notEqual(e.prevented, true, k);
  }
  const legacy = await key(prompt, 'Enter', { keyCode: 229 });
  assert.notEqual(legacy.prevented, true);
  assert.equal(prompt.value, '/번');
  assert.equal(D.one(root, 'skill-menu').hidden, false, 'the menu stays and keeps following the text');
  assert.equal(api.commands.length, 0);
  prompt.value = '/번역';
  await prompt.fire('compositionend');
  assert.deepEqual(names(root), ['번역']);
});

test('menu is not offered while the input is locked, after sending, or once the skills list is empty', async () => {
  const { root, api } = mount('conversation', { ai: withSkills(skills()) });
  const prompt = D.one(root, 'prompt');
  await type(prompt, '/요약 읽어 줘');
  await key(prompt, 'Enter');
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(prompt.value, '', 'cleared after the send');
  assert.equal(D.one(root, 'skill-menu').hidden, true);
  await type(prompt, '/');
  assert.equal(D.one(root, 'skill-menu').hidden, false);
  api.push(withSkills(skills([])), 5);
  assert.equal(D.one(root, 'skill-menu').hidden, true, 'the list emptied while open');
  api.push(D.sampleAi(), 6);
  await type(prompt, '/');
  assert.equal(D.one(root, 'skill-menu').hidden, true, 'absent state: no skills, no menu');
});

test('side panel composer has the same slash menu', async () => {
  const { root } = mount('sidepanel', { ai: withSkills(skills()) });
  await type(D.one(root, 'prompt'), '/번');
  assert.deepEqual(names(root), ['번역']);
  await key(D.one(root, 'prompt'), 'Enter');
  assert.equal(D.one(root, 'prompt').value, '/번역 ');
});

test('hostile skill strings stay text in the menu', async () => {
  const evil = '<img src=x onerror=alert(1)>';
  const { root } = mount('conversation', { ai: withSkills(skills([skill('evil', { title: evil, argument_hint: evil })])) });
  await type(D.one(root, 'prompt'), '/');
  const row = D.byRole(root, 'skill-option')[0];
  assert.ok(D.text(row).includes(evil));
  assert.ok(!D.tags(row).includes('IMG'));
});

// ---- message mark ------------------------------------------------------------------------

test('a sent message with a skill shows 스킬: <title>; others show nothing', () => {
  const ai = withSkills(skills(), {
    messages: [
      { id: 'm1', role: 'user', text: '/번역 영어 안녕', status: 'complete', author: null, skill: { name: '번역', title: '번역' } },
      { id: 'm2', role: 'user', text: '/x', status: 'complete', author: null, skill: { name: 'x', title: '' } },
      { id: 'm3', role: 'user', text: '그냥', status: 'complete', author: null },
      { id: 'm4', role: 'assistant', text: '답', status: 'complete', author: { provider: 'openai-codex', model: 'm' }, skill: { name: 'a', title: 'b' } },
      { id: 'm5', role: 'user', text: 'y', status: 'complete', author: null, skill: 'bad' },
    ],
  });
  const { root } = mount('conversation', { ai });
  const marks = D.byRole(root, 'message-skill');
  assert.equal(marks.length, 5);
  assert.equal(marks[0].textContent, '스킬: 번역');
  assert.equal(marks[0].hidden, false);
  assert.equal(marks[1].textContent, '스킬: x', 'falls back to the name');
  assert.deepEqual(marks.slice(2).map((m) => m.hidden), [true, true, true]);
});

test('a hostile skill title in a message is inert text', () => {
  const evil = '<script>alert(1)</script>';
  const ai = withSkills(skills(), { messages: [{ id: 'm1', role: 'user', text: 't', status: 'complete', author: null, skill: { name: 'x', title: evil } }] });
  const { root } = mount('conversation', { ai });
  assert.equal(D.one(root, 'message-skill').textContent, `스킬: ${evil}`);
  assert.ok(!D.tags(root).includes('SCRIPT'));
});

// ---- settings section --------------------------------------------------------------------

test('settings has the 스킬 section and nav link, empty state without ai.skills', () => {
  const { root, win, api } = mount('settings', { hash: '#skills', ai: D.sampleAi() });
  assert.equal(win.location.hash, '#plugins/skills');
  assert.equal(D.all(root, (e) => e.attributes.id === 'settings-section-skill-list').length, 1);
  assert.equal(D.all(root, (e) => e.tagName === 'A' && e.attributes.href === 'settings.html#plugins/skills' && e.getAttribute('aria-current') === 'page' && e.textContent === '스킬').length, 1);
  assert.equal(D.byRole(root, 'skills-page').length, 0);
  assert.deepEqual(api.commands, []);
  assert.equal(D.one(root, 'skills-empty').hidden, false);
  assert.equal(D.byRole(root, 'skill-title').length, 0);
  assert.equal(D.one(root, 'skills-error').hidden, true);
  assert.equal(D.one(root, 'skills-import-result').hidden, true);
  assert.equal(D.one(root, 'skills-export-all').disabled, true);
});

test('the v1 renderer waits for host state and survives list refusal, disconnect and reconnect', async () => {
  const { doc, root, api, page } = mount('settings', { reply: () => ({ ok: false, error: '스킬 폴더를 읽지 못했습니다.' }) });
  const list = { type: 'ai_skills_list' };
  const legacy = withSkills(skills([skill('기존')]));
  const section = doc.getElementById('settings-section-skill-list');
  const [status, content] = section.children;
  const renders = () => D.byRole(root, 'skills-page').length + D.byRole(root, 'skills-list').length;
  assert.match(status.textContent, /불러오는 중/);
  assert.equal(renders(), 0);
  api.onConn(false);
  assert.match(status.textContent, /불러오지 못했습니다/);
  api.onConn(true);
  assert.equal(renders(), 0);
  assert.deepEqual(api.commands, []);

  api.push({ ...legacy, agent_settings: {} });
  await new Promise((resolve) => setImmediate(resolve));
  const view = D.one(root, 'skills-page');
  assert.equal(D.one(view, 'skills-notice').textContent, '스킬 폴더를 읽지 못했습니다.');
  assert.equal(D.byRole(root, 'skills-import-open').length, 0);
  assert.deepEqual(api.commands, [list]);

  api.onConn(false);
  assert.equal(content.inert, true);
  await doc.fire('visibilitychange');
  await D.one(view, 'skills-import-button').click();
  assert.deepEqual(api.commands, [list]);
  api.push(legacy, 2);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(content.inert, false);
  assert.equal(D.one(root, 'skills-page'), view);
  assert.equal(D.byRole(root, 'skills-import-open').length, 0);
  assert.deepEqual(api.commands, [list, list]);
  page.dispose();
  assert.equal(api.subscribers.size, 0);
});

const rowOf = (root, name) => D.all(root, (e) => e.attributes['data-name'] === name && e.tagName === 'LI' && e.className === 'skill-row')[0];
const inRow = (row, role) => D.byRole(row, role)[0];

test('list shows title, /name, description, origin label and the enable toggle', () => {
  const items = [...BUILTINS, skill('내것', { description: '내 설명' }), skill('들여옴', { origin: 'import', enabled: false })];
  const { root } = mount('settings', { ai: withSkills(skills(items)) });
  assert.deepEqual(D.byRole(root, 'skill-name').map((e) => e.textContent), ['/요약', '/번역', '/메일', '/내것', '/들여옴']);
  const mine = rowOf(root, '내것');
  assert.equal(inRow(mine, 'skill-title').textContent, '내것 제목');
  assert.equal(inRow(mine, 'skill-description').textContent, '내 설명');
  assert.equal(inRow(mine, 'skill-origin').textContent, '직접');
  assert.equal(inRow(rowOf(root, '요약'), 'skill-origin').textContent, '내장');
  assert.equal(inRow(rowOf(root, '들여옴'), 'skill-origin').textContent, '가져옴');
  assert.equal(inRow(rowOf(root, '번역'), 'skill-hint').textContent, '[언어]');
  assert.equal(inRow(rowOf(root, '요약'), 'skill-hint').hidden, true);
  assert.equal(inRow(mine, 'skill-enable').checked, true);
  assert.equal(inRow(rowOf(root, '메일'), 'skill-enable').checked, false);
  assert.equal(D.one(root, 'skills-empty').hidden, true);
});

test('built-ins offer 복제 and the toggle but not 고치기, 지우기 or 내보내기', () => {
  const { root } = mount('settings', { ai: withSkills(skills([...BUILTINS, skill('내것')])) });
  const builtin = rowOf(root, '요약');
  assert.equal(inRow(builtin, 'skill-duplicate').hidden, false);
  for (const role of ['skill-edit', 'skill-delete', 'skill-export']) assert.equal(inRow(builtin, role).hidden, true, role);
  const mine = rowOf(root, '내것');
  for (const role of ['skill-edit', 'skill-delete', 'skill-export', 'skill-duplicate']) assert.equal(inRow(mine, role).hidden, false, role);
});

test('enable toggle, duplicate and their failures', async () => {
  const { root, api } = mount('settings', { ai: withSkills(skills([...BUILTINS, skill('내것')])), reply: (c) => (c.type === 'ai_skill_duplicate' ? { ok: false, error: '스킬은 100개까지 만들 수 있습니다.' } : { ok: true, revision: 2 }) });
  const toggle = inRow(rowOf(root, '내것'), 'skill-enable');
  toggle.checked = false;
  await toggle.fire('change');
  assert.deepEqual(api.commands.pop(), { type: 'ai_skill_enable', name: '내것', enabled: false });
  await inRow(rowOf(root, '요약'), 'skill-duplicate').click();
  assert.deepEqual(api.commands.pop(), { type: 'ai_skill_duplicate', name: '요약' });
  assert.equal(D.one(root, 'skills-message').textContent, '스킬은 100개까지 만들 수 있습니다.');
  assert.equal(D.one(root, 'skills-message').hidden, false);
});

test('delete needs a confirmation and is for user skills only', async () => {
  const { root, api } = mount('settings', { ai: withSkills(skills([...BUILTINS, skill('내것')])) });
  const row = rowOf(root, '내것');
  assert.equal(inRow(row, 'skill-delete-box').hidden, true);
  await inRow(row, 'skill-delete').click();
  assert.equal(api.commands.length, 0, 'asking first');
  assert.equal(inRow(row, 'skill-delete-box').hidden, false);
  assert.match(D.text(inRow(row, 'skill-delete-box')), /내것 제목/);
  await inRow(row, 'skill-delete-cancel').click();
  assert.equal(inRow(row, 'skill-delete-box').hidden, true);
  assert.equal(api.commands.length, 0);
  await inRow(row, 'skill-delete').click();
  await inRow(row, 'skill-delete-confirm').click();
  assert.deepEqual(api.commands.pop(), { type: 'ai_skill_delete', name: '내것' });
});

test('create form: counters, name validation, command and error in place', async () => {
  const { root, api } = mount('settings', { ai: withSkills(skills([skill('있는이름')])), reply: (c) => (c.name === '있는이름' && c.type === 'ai_skill_create' ? { ok: false, error: '이미 있는 이름입니다.' } : { ok: true, revision: 2 }) });
  const form = D.one(root, 'skill-form');
  assert.equal(form.hidden, true);
  await D.one(root, 'skill-create').click();
  assert.equal(form.hidden, false);
  assert.equal(D.one(root, 'skill-form-heading').textContent, '새 스킬 만들기');
  const fields = { name: D.one(root, 'skill-form-name'), title: D.one(root, 'skill-form-title'), description: D.one(root, 'skill-form-description'), hint: D.one(root, 'skill-form-hint'), instructions: D.one(root, 'skill-form-instructions') };
  assert.equal(D.one(root, 'skill-form-save').disabled, true, 'empty form cannot be saved');
  assert.equal(D.one(root, 'skill-form-instructions-count').textContent, '0 / 6,000');
  assert.equal(D.one(root, 'skill-form-name-count').textContent, '0 / 32');

  await type(fields.name, 'a b');
  assert.match(D.one(root, 'skill-form-name-error').textContent, /공백/);
  assert.equal(D.one(root, 'skill-form-name-error').hidden, false);
  await type(fields.name, 'a_b');
  assert.match(D.one(root, 'skill-form-name-error').textContent, /한글·영문·숫자/);
  await type(fields.name, 'x'.repeat(33));
  assert.match(D.one(root, 'skill-form-name-error').textContent, /32자/);
  await type(fields.name, '있는이름');
  assert.equal(D.one(root, 'skill-form-name-error').hidden, true);
  assert.equal(D.one(root, 'skill-form-name-count').textContent, '4 / 32');
  await type(fields.title, '제목');
  await type(fields.description, '설명');
  await type(fields.hint, '[인수]');
  await type(fields.instructions, '  지시  ');
  assert.equal(D.one(root, 'skill-form-instructions-count').textContent, '6 / 6,000');
  assert.equal(D.one(root, 'skill-form-title-count').textContent, '2 / 80');
  assert.equal(D.one(root, 'skill-form-save').disabled, false);

  await D.one(root, 'skill-form-save').click();
  assert.deepEqual(api.commands.pop(), { type: 'ai_skill_create', name: '있는이름', title: '제목', description: '설명', instructions: '지시', argument_hint: '[인수]' });
  assert.equal(D.one(root, 'skill-form-error').textContent, '이미 있는 이름입니다.');
  assert.equal(form.hidden, false, 'stays open on error');

  await type(fields.name, '새이름');
  await D.one(root, 'skill-form-save').click();
  assert.equal(api.commands.pop().name, '새이름');
  assert.equal(form.hidden, true, 'closes on success');
  assert.equal(D.one(root, 'skills-info').textContent, '스킬을 저장했습니다.');
});

test('client-side limits keep over-long values from being sent', async () => {
  const { root, api } = mount('settings', { ai: withSkills(skills([])) });
  await D.one(root, 'skill-create').click();
  await type(D.one(root, 'skill-form-name'), 'ok');
  await type(D.one(root, 'skill-form-title'), 't');
  await type(D.one(root, 'skill-form-instructions'), '가'.repeat(6001));
  assert.equal(D.one(root, 'skill-form-save').disabled, true);
  await D.one(root, 'skill-form-save').click();
  assert.equal(api.commands.length, 0);
  await type(D.one(root, 'skill-form-instructions'), '가'.repeat(6000));
  assert.equal(D.one(root, 'skill-form-save').disabled, false);
  await type(D.one(root, 'skill-form-hint'), 'h'.repeat(61));
  assert.equal(D.one(root, 'skill-form-save').disabled, true);
});

test('edit form is prefilled, sends new_name only when the name changed, and cancels cleanly', async () => {
  const mine = skill('내것', { title: '내 제목', description: 'd', instructions: '원래 지시', argument_hint: '[x]' });
  const { root, api } = mount('settings', { ai: withSkills(skills([...BUILTINS, mine])) });
  await inRow(rowOf(root, '내것'), 'skill-edit').click();
  assert.equal(D.one(root, 'skill-form-heading').textContent, '스킬 고치기: /내것');
  assert.equal(D.one(root, 'skill-form-name').value, '내것');
  assert.equal(D.one(root, 'skill-form-title').value, '내 제목');
  assert.equal(D.one(root, 'skill-form-instructions').value, '원래 지시');
  assert.equal(D.one(root, 'skill-form-hint').value, '[x]');
  await type(D.one(root, 'skill-form-instructions'), '새 지시');
  await D.one(root, 'skill-form-save').click();
  assert.deepEqual(api.commands.pop(), { type: 'ai_skill_update', name: '내것', title: '내 제목', description: 'd', instructions: '새 지시', argument_hint: '[x]' });

  await inRow(rowOf(root, '내것'), 'skill-edit').click();
  await type(D.one(root, 'skill-form-name'), '이름바꿈');
  await D.one(root, 'skill-form-save').click();
  const sent = api.commands.pop();
  assert.equal(sent.name, '내것');
  assert.equal(sent.new_name, '이름바꿈');

  await inRow(rowOf(root, '내것'), 'skill-edit').click();
  await D.one(root, 'skill-form-cancel').click();
  assert.equal(D.one(root, 'skill-form').hidden, true);
  assert.equal(api.commands.length, 0);
});

test('editing form closes when the edited skill disappears from the state', async () => {
  const { root, api } = mount('settings', { ai: withSkills(skills([skill('내것')])) });
  await inRow(rowOf(root, '내것'), 'skill-edit').click();
  assert.equal(D.one(root, 'skill-form').hidden, false);
  api.push(withSkills(skills([])), 5);
  assert.equal(D.one(root, 'skill-form').hidden, true);
});

// ---- import ------------------------------------------------------------------------------

const importText = (root) => D.one(root, 'skills-import-text');
const previewItems = (root) => D.byRole(root, 'skills-import-preview-item').map((e) => D.text(e).replace(/\n/g, ''));

test('import preview shows names and titles for one skill or an array before anything is sent', async () => {
  const { root, api } = mount('settings', { ai: withSkills(skills([])) });
  assert.equal(D.one(root, 'skills-import').hidden, true);
  await D.one(root, 'skills-import-open').click();
  assert.equal(D.one(root, 'skills-import').hidden, false);
  assert.equal(D.one(root, 'skills-import-send').disabled, true);
  await type(importText(root), JSON.stringify({ name: 'one', title: '하나', instructions: 'x' }));
  assert.deepEqual(previewItems(root), ['/one 하나']);
  assert.match(D.one(root, 'skills-import-preview-note').textContent, /1개/);
  await type(importText(root), JSON.stringify([{ name: 'a', title: 'A' }, { name: 'b' }, 7, { title: 'no name' }, null]));
  assert.deepEqual(previewItems(root), ['/a A', '/b ']);
  assert.match(D.one(root, 'skills-import-preview-note').textContent, /2개/);
  assert.match(D.one(root, 'skills-import-preview-note').textContent, /3개는 건너/);
  assert.equal(D.one(root, 'skills-import-send').disabled, false);
  assert.equal(api.commands.length, 0, 'preview sends nothing');
});

test('invalid JSON, wrong shape, empty and oversized imports show an error and cannot be confirmed', async () => {
  const { root, api } = mount('settings', { ai: withSkills(skills([])) });
  await D.one(root, 'skills-import-open').click();
  const cases = [['{ nope', /올바른 JSON/], ['42', /하나 또는 스킬 배열/], ['[]', /읽을 수 있는 항목이 없/], ['[1, 2]', /읽을 수 있는 항목이 없/], ['"x"', /하나 또는 스킬 배열/], ['{"title": "이름 없음"}', /읽을 수 있는 항목이 없/], [JSON.stringify({ name: 'a', instructions: 'x'.repeat(200 * 1024) }), /200KB/]];
  for (const [text, expected] of cases) {
    await type(importText(root), text);
    assert.match(D.one(root, 'skills-import-preview-note').textContent, expected, text.slice(0, 20));
    assert.equal(D.one(root, 'skills-import-send').disabled, true, text.slice(0, 20));
    assert.equal(previewItems(root).length, 0);
    await D.one(root, 'skills-import-send').click();
  }
  assert.equal(api.commands.length, 0);
});

test('confirming sends the raw text, shows the result and clears the box', async () => {
  const raw = '[ {"name":"a","title":"A","instructions":"x"},\n  {"name":"b","title":"B","instructions":"y"} ]';
  const { root, api } = mount('settings', { ai: withSkills(skills([])) });
  await D.one(root, 'skills-import-open').click();
  await type(importText(root), raw);
  await D.one(root, 'skills-import-send').click();
  assert.deepEqual(api.commands.pop(), { type: 'ai_skill_import', json: raw }, 'exact text, not a re-serialized copy');
  assert.equal(D.one(root, 'skills-import').hidden, true);
  assert.equal(importText(root).value, '');
  api.push(withSkills(skills([skill('a', { origin: 'import', enabled: false })], { import: { imported: 1, skipped: 1, refused: ['「b」: 비밀값처럼 보이는 글이 있어 거절했습니다.'] } })), 7);
  assert.equal(D.one(root, 'skills-import-result').hidden, false);
  assert.match(D.one(root, 'skills-import-summary').textContent, /가져온 스킬 1개, 건너뜀 1개/);
  assert.match(D.one(root, 'skills-import-summary').textContent, /꺼져 있으니/);
  assert.deepEqual(D.byRole(root, 'skills-import-refusal').map((e) => e.textContent), ['「b」: 비밀값처럼 보이는 글이 있어 거절했습니다.']);
});

test('a refused import keeps the box open with the error in place', async () => {
  const { root } = mount('settings', { ai: withSkills(skills([])), reply: () => ({ ok: false, error: '가져오기 글이 너무 큽니다.' }) });
  await D.one(root, 'skills-import-open').click();
  await type(importText(root), '{"name":"a"}');
  await D.one(root, 'skills-import-send').click();
  assert.equal(D.one(root, 'skills-import-error').textContent, '가져오기 글이 너무 큽니다.');
  assert.equal(D.one(root, 'skills-import-error').hidden, false);
  assert.equal(D.one(root, 'skills-import').hidden, false);
  assert.equal(importText(root).value, '{"name":"a"}');
});

test('file picker reads the file into the preview; too large or unreadable files are refused', async () => {
  const { root, api } = mount('settings', { ai: withSkills(skills([])) });
  await D.one(root, 'skills-import-open').click();
  const picker = D.one(root, 'skills-import-file');
  picker.files = [{ size: 30, text: async () => '{"name":"파일","title":"파일에서"}' }];
  await picker.fire('change');
  assert.equal(importText(root).value, '{"name":"파일","title":"파일에서"}');
  assert.deepEqual(previewItems(root), ['/파일 파일에서']);
  picker.files = [{ size: 300 * 1024, text: async () => { throw new Error('must not read'); } }];
  await picker.fire('change');
  assert.match(D.one(root, 'skills-import-error').textContent, /너무 큽니다/);
  assert.equal(importText(root).value, '');
  picker.files = [{ size: 5, text: async () => { throw new Error('boom'); } }];
  await picker.fire('change');
  assert.match(D.one(root, 'skills-import-error').textContent, /읽지 못했습니다/);
  assert.equal(api.commands.length, 0);
});

test('cancel closes and clears the import box', async () => {
  const { root } = mount('settings', { ai: withSkills(skills([])) });
  await D.one(root, 'skills-import-open').click();
  await type(importText(root), '{"name":"a"}');
  await D.one(root, 'skills-import-cancel').click();
  assert.equal(D.one(root, 'skills-import').hidden, true);
  assert.equal(importText(root).value, '');
  assert.equal(D.one(root, 'skills-import-send').disabled, true);
});

test('hostile names and refusal reasons in import preview and result stay text', async () => {
  const evil = '<img src=x onerror=alert(1)>';
  const { root, api } = mount('settings', { ai: withSkills(skills([])) });
  await D.one(root, 'skills-import-open').click();
  await type(importText(root), JSON.stringify([{ name: evil, title: evil }]));
  assert.ok(previewItems(root)[0].includes(evil));
  api.push(withSkills(skills([], { import: { imported: 0, skipped: 1, refused: [evil] } })), 9);
  assert.equal(D.byRole(root, 'skills-import-refusal')[0].textContent, evil);
  assert.ok(!D.tags(root).includes('IMG'));
});

// ---- export ------------------------------------------------------------------------------

test('export one downloads that user skill as a .json object', async () => {
  const mine = skill('내것', { title: '내 제목', description: 'd', instructions: '지시', argument_hint: '[x]', enabled: false, origin: 'import' });
  const { root, win, anchors } = mount('settings', { ai: withSkills(skills([...BUILTINS, mine])) });
  await inRow(rowOf(root, '내것'), 'skill-export').click();
  assert.equal(anchors.length, 1);
  assert.equal(anchors[0].attributes.download, 'naru-skill-내것.json');
  assert.equal(anchors[0].attributes.href, 'blob:naru/1');
  const blob = win.blobs[0];
  assert.match(blob.type, /^application\/json/);
  assert.deepEqual(JSON.parse(await blob.text()), { name: '내것', title: '내 제목', description: 'd', instructions: '지시', argument_hint: '[x]' });
  win.runTimers();
  assert.deepEqual(win.revoked, ['blob:naru/1']);
  assert.match(D.one(root, 'skills-info').textContent, /\/내것/);
});

test('export all downloads every user skill as an array and leaves built-ins out', async () => {
  const items = [...BUILTINS, skill('a'), skill('b', { origin: 'import' })];
  const { root, win, anchors } = mount('settings', { ai: withSkills(skills(items)) });
  assert.equal(D.one(root, 'skills-export-all').disabled, false);
  await D.one(root, 'skills-export-all').click();
  assert.equal(anchors[0].attributes.download, 'naru-skills.json');
  const data = JSON.parse(await win.blobs[0].text());
  assert.deepEqual(data.map((s) => s.name), ['a', 'b']);
  assert.deepEqual(Object.keys(data[0]), ['name', 'title', 'description', 'instructions', 'argument_hint']);
  assert.match(D.one(root, 'skills-info').textContent, /2개/);
});

test('exported file imports back through the preview', async () => {
  const items = [skill('a', { title: '에이' }), skill('b', { title: '비' })];
  const { root, win } = mount('settings', { ai: withSkills(skills(items)) });
  await D.one(root, 'skills-export-all').click();
  const text = await win.blobs[0].text();
  await D.one(root, 'skills-import-open').click();
  await type(importText(root), text);
  assert.deepEqual(previewItems(root), ['/a 에이', '/b 비']);
});

test('a hostile name gives a safe file name', async () => {
  const { root, anchors } = mount('settings', { ai: withSkills(skills([skill('../../evil\\x:*')])) });
  await inRow(rowOf(root, '../../evil\\x:*'), 'skill-export').click();
  assert.match(anchors[0].attributes.download, /^naru-skill-[A-Za-z0-9가-힣_-]+\.json$/);
});

// ---- hostile state / absent state ----------------------------------------------------------

test('hostile strings in the state render as text only', () => {
  const evil = '<img src=x onerror=alert(1)><script>alert(2)</script>';
  const items = [skill(evil, { title: evil, description: evil, argument_hint: evil, instructions: evil })];
  const { root } = mount('settings', { ai: withSkills(skills(items, { error: evil, import: { imported: 0, skipped: 0, refused: [evil] } })) });
  const row = D.byRole(root, 'skill-title')[0];
  assert.equal(row.textContent, evil);
  assert.equal(D.byRole(root, 'skill-name')[0].textContent, `/${evil}`);
  assert.equal(D.one(root, 'skills-error').textContent, evil);
  const tags = D.tags(root);
  assert.ok(!tags.includes('IMG') && !tags.includes('SCRIPT'));
});

test('state errors are shown in place and absent skills state still renders', () => {
  const { root, api } = mount('settings', { ai: withSkills(skills([], { error: '스킬 파일이 손상되어 새로 만들었습니다.' })) });
  assert.equal(D.one(root, 'skills-error').textContent, '스킬 파일이 손상되어 새로 만들었습니다.');
  assert.equal(D.one(root, 'skills-error').hidden, false);
  api.push(D.sampleAi(), 5);
  assert.equal(D.one(root, 'skills-error').hidden, true);
  assert.equal(D.one(root, 'skills-empty').hidden, false);
});
