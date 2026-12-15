'use strict';
// R7b-2b: the skills part of the settings page for the new runtime (skills-page.js, docs/CEF_R7_SKILLS.md 4).
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const S = require(path.join(ext, 'skills-page.js'));

const flush = async () => { for (let i = 0; i < 8; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

// ---- fixtures -------------------------------------------------------------------------------------------------

const entry = (name, over = {}) => ({
  name, description: `${name} 설명`, icon: null, enabled: true, source: 'user', internal: false, site_specific: false, single_file: false,
  overrides: null, keywords: [], websites: [], path: `C:/skills/${name}/SKILL.md`, folder: `C:/skills/${name}`, changed_ms: 1, ...over,
});
const BASE = () => [
  entry('주간 지표', { keywords: ['지표', '주간'], websites: ['https://example.com'], icon: '📈' }),
  entry('번역', { source: 'builtin', overrides: null }),
  entry('요약', { source: 'builtin', enabled: false }),
  entry('내부', { source: 'builtin', internal: true }),
];

function newAi() {
  const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.session = { id: 'c1', status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: 0, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null };
  return ai;
}

// A core that keeps the list: commands change it like the real ones do.
function mount({ skills = BASE(), ai = newAi(), hash = '#plugins/skills', handler = null, pick = null } = {}) {
  const state = { skills, bodies: {}, files: {}, refuse: null, gate: null };
  const api = D.fakeApi(async (cmd) => {
    if (handler) { const custom = await handler(cmd, state); if (custom) return custom; }
    if (state.refuse && cmd.type === state.refuse.type) return { ok: false, error: state.refuse.error, revision: 1 };
    if (state.gate && cmd.type === state.gate.type) await state.gate.promise;
    switch (cmd.type) {
      case 'ai_skills_list': return { ok: true, revision: 1, skills: state.skills };
      case 'ai_skills_read': {
        const found = state.skills.find((s) => s.path === cmd.path);
        const body = state.bodies[cmd.path] !== undefined ? state.bodies[cmd.path] : `# ${found ? found.name : ''}\n\n본문입니다.`;
        return { ok: true, revision: 1, text: `---\n---\n${body}`, body, files: state.files[cmd.path] || [{ path: 'SKILL.md', bytes: 120 }], files_truncated: false };
      }
      case 'ai_pick_folder': return pick ? pick(cmd) : { ok: true, revision: 1, folder: { id: 'f1', name: 'import-me', path: 'D:/import-me' } };
      case 'ai_skills_create': {
        const p = `C:/skills/${cmd.name}/SKILL.md`;
        state.skills = [...state.skills, entry(cmd.name, { description: cmd.description, keywords: cmd.keywords, websites: cmd.websites, path: p })];
        return { ok: true, revision: 1, path: p };
      }
      case 'ai_skills_update': {
        state.skills = state.skills.map((s) => (s.path === cmd.path ? { ...s, name: cmd.name, description: cmd.description, keywords: cmd.keywords, websites: cmd.websites } : s));
        return { ok: true, revision: 1, path: cmd.path };
      }
      case 'ai_skills_duplicate': {
        const src = state.skills.find((s) => s.path === cmd.path);
        const p = `C:/skills/${src.name}-2/SKILL.md`;
        state.skills = [...state.skills, entry(`${src.name}-2`, { overrides: 'builtin', path: p })];
        return { ok: true, revision: 1, path: p };
      }
      case 'ai_skills_import': {
        const p = 'C:/skills/import-me/SKILL.md';
        state.skills = [...state.skills, entry('가져온', { path: p, enabled: false })];
        return { ok: true, revision: 1, path: p };
      }
      case 'ai_skills_delete': state.skills = state.skills.filter((s) => s.path !== cmd.path); return { ok: true, revision: 1 };
      case 'ai_skills_enable': state.skills = state.skills.map((s) => (s.path === cmd.path ? { ...s, enabled: cmd.enabled } : s)); return { ok: true, revision: 1 };
      default: return { ok: true, revision: 1 };
    }
  });
  const m = D.mountSettings({ hash, api });
  api.commands.length = 0;
  m.state = state;
  m.push = async (next = ai) => { api.push(next); await flush(); };
  m.types = () => api.commands.map((c) => c.type);
  m.one = (name) => D.one(m.root, name);
  m.all = (name) => D.byRole(m.root, name);
  m.click = async (name) => { await m.one(name).click(); await flush(); };
  m.rows = () => m.all('skills-row').map((row) => D.byRole(row, 'skills-name')[0].textContent);
  m.set = async (name, value) => { const el = m.one(name); el.value = value; await el.fire('input'); };
  return m;
}
const noticeOf = (m) => { const n = m.one('skills-notice'); return n.hidden ? '' : n.textContent; };

// ---- helpers ------------------------------------------------------------------------------------------------

test('iconText keeps an emoji of at most two code points after trimming and nothing else', () => {
  assert.equal(S.iconText('📈'), '📈');
  assert.equal(S.iconText('  📈 '), '📈');
  assert.equal(S.iconText('👨‍👩'), '');
  assert.equal(S.iconText('ab'), 'ab');
  assert.equal(S.iconText('abc'), '');
  assert.equal(S.iconText('javascript:alert(1)'), '');
  assert.equal(S.iconText('<img src=x>'), '');
  assert.equal(S.iconText(''), '');
  assert.equal(S.iconText('   '), '');
  assert.equal(S.iconText(null), '');
  assert.equal(S.iconText(5), '');
});

test('keywords split at line ends and commas, websites at line ends; the summary line counts or says 수동 전용', () => {
  assert.deepEqual(S.parseKeywords('a, b\nc\r\n d ,, \n a'), ['a', 'b', 'c', 'd']);
  assert.deepEqual(S.parseKeywords(''), []);
  assert.deepEqual(S.parseWebsites('https://a.com, b\r\n\nhttps://c.com\nhttps://c.com'), ['https://a.com, b', 'https://c.com']);
  assert.equal(S.activationSummary([], []), '수동 전용');
  assert.equal(S.activationSummary(['a', 'b'], []), '키워드 2개 · 웹사이트 0개');
  assert.equal(S.activationSummary([], ['x']), '키워드 0개 · 웹사이트 1개');
});

test('fileTree lists folders first with their depth', () => {
  const rows = S.fileTree([{ path: 'SKILL.md', bytes: 5 }, { path: 'refs/b.md', bytes: 3 }, { path: 'refs/deep/c.md', bytes: 2 }, { path: 'a.txt', bytes: 1 }]);
  assert.deepEqual(rows.map((r) => [r.path, r.depth, r.dir]), [['refs', 0, true], ['refs/deep', 1, true], ['refs/deep/c.md', 2, false], ['refs/b.md', 1, false], ['SKILL.md', 0, false], ['a.txt', 0, false]]);
  assert.deepEqual(S.fileTree([]), []);
  assert.deepEqual(S.fileTree(null), []);
});

// ---- the list ------------------------------------------------------------------------------------------------

// Previously: the list is asked when the section is shown, in three groups, with the marks of a row
test('the list is asked when the section is shown, in two groups, with the marks of a row', async () => {
  const m = mount();
  await m.push();
  assert.deepEqual(m.types().filter((t) => t === 'ai_skills_list'), ['ai_skills_list']);
  assert.equal(m.one('skills-page').hidden, false);
  assert.equal(m.all('skills-intro').length, 0);
  const groups = m.all('skills-group');
  assert.deepEqual(groups.map((g) => g.attributes['data-group']), ['user', 'builtin']);
  assert.deepEqual(groups.map((g) => D.one(g, 'skills-group-title').textContent), ['내 스킬', '내장 스킬']);
  assert.deepEqual(D.byRole(groups[0], 'skills-name').map((n) => n.textContent), ['주간 지표']);
  assert.deepEqual(D.byRole(groups[1], 'skills-name').map((n) => n.textContent), ['번역', '요약']);
  const rows = m.all('skills-row');
  const off = rows.find((r) => r.attributes['data-name'] === '요약');
  assert.equal(D.one(off, 'skills-off').textContent, '꺼짐');
  assert.ok(off.className.includes('is-off'));
  assert.equal(D.byRole(rows.find((r) => r.attributes['data-name'] === '번역'), 'skills-off').length, 0);
  assert.equal(D.one(rows[0], 'skills-desc').textContent, '주간 지표 설명');
  assert.equal(m.all('skills-row-menu-button').length, 0);
  assert.equal(m.all('skills-open').length, rows.length);
});

// Previously: an empty group is hidden, except "내 스킬", which says there is none yet
test('the groups stay visible and an empty "내 스킬" says there is none yet', async () => {
  const m = mount({ skills: [entry('번역', { source: 'builtin' })] });
  await m.push();
  assert.deepEqual(m.all('skills-group').map((g) => g.attributes['data-group']), ['user', 'builtin']);
  assert.equal(m.one('skills-none').textContent, '아직 만든 스킬이 없습니다.');
  const none = mount({ skills: [] });
  await none.push();
  assert.deepEqual(none.all('skills-group').map((g) => g.attributes['data-group']), ['user', 'builtin']);
  assert.equal(none.one('skills-none').textContent, '아직 만든 스킬이 없습니다.');
  assert.equal(none.all('skills-row').length, 0);
});

test('a skill that overrides a built-in one carries the badge "덮어씀"', async () => {
  const m = mount({ skills: [entry('번역', { overrides: 'builtin' }), entry('x')] });
  await m.push();
  const rows = m.all('skills-row');
  assert.equal(D.one(rows[0], 'skills-overrides').textContent, '덮어씀');
  assert.equal(D.byRole(rows[1], 'skills-overrides').length, 0);
});

test('the icon is shown as text only when it is short; anything else is the default icon of the kit', async () => {
  const icons = ['📈', 'ab', 'abc', 'javascript:alert(1)', '<img src=x onerror=1>', 'https://x/y.png', '   ', null];
  const m = mount({ skills: icons.map((icon, i) => entry(`s${i}`, { icon })) });
  await m.push();
  const shown = m.all('skills-row').map((row) => {
    const slot = D.one(row, 'skills-icon');
    const svg = D.all(slot, (el) => el.tagName === 'svg');
    return { text: slot.textContent, svg: svg.length, name: svg.length ? svg[0].attributes['data-icon'] : '', kids: slot.children.length };
  });
  assert.deepEqual(shown.map((s) => s.text), ['📈', 'ab', '', '', '', '', '', '']);
  assert.deepEqual(shown.map((s) => s.svg), [0, 0, 1, 1, 1, 1, 1, 1]);
  assert.ok(shown.slice(2).every((s) => s.name === 'sparkle'));
  // No element is made from the text: no image, no class from the text.
  assert.equal(D.all(m.root, (el) => el.tagName === 'IMG').length, 0);
  assert.ok(!m.all('skills-icon').some((el) => /javascript|onerror/.test(el.className)));
});

test('the list is asked again after a change and when the page becomes visible; other sections do not ask', async () => {
  const hidden = mount({ hash: '#mcp' });
  await hidden.push();
  assert.ok(!hidden.types().includes('ai_skills_list'), 'another section is shown');
  await hidden.win.setHash('skills'); await flush();
  assert.equal(hidden.win.location.hash, '#plugins/skills');
  assert.ok(!hidden.types().includes('ai_skills_list'), 'waits for the new route controller to receive state');
  await hidden.push();
  assert.equal(hidden.types().filter((t) => t === 'ai_skills_list').length, 1, 'asked when the section comes up');

  const m = mount();
  await m.push();
  m.api.commands.length = 0;
  m.state.skills = [...m.state.skills, entry('새것')];
  m.doc.visibilityState = 'visible';
  await m.doc.fire('visibilitychange'); await flush();
  assert.equal(m.types().filter((t) => t === 'ai_skills_list').length, 1);
  assert.ok(m.rows().includes('새것'));
  m.api.commands.length = 0;
  m.doc.visibilityState = 'hidden';
  await m.doc.fire('visibilitychange'); await flush();
  assert.equal(m.types().length, 0, 'a hidden page does not ask');
});

test('a refusal of the list shows as the command message', async () => {
  const m = mount();
  m.state.refuse = { type: 'ai_skills_list', error: '스킬 폴더를 읽지 못했습니다.' };
  await m.push();
  assert.equal(noticeOf(m), '스킬 폴더를 읽지 못했습니다.');
  assert.equal(m.one('skills-notice').attributes['data-tone'], 'error');
});

// ---- import ------------------------------------------------------------------------------------------------------

test('import asks for the folder first, then sends its id; the notice names the skill', async () => {
  const m = mount();
  await m.push();
  m.api.commands.length = 0;
  await m.click('skills-import-button');
  assert.deepEqual(m.types().slice(0, 2), ['ai_pick_folder', 'ai_skills_import']);
  assert.deepEqual(m.api.commands[1], { type: 'ai_skills_import', folder: 'f1' });
  assert.equal(noticeOf(m), '가져온을(를) 가져왔습니다.');
  assert.ok(m.rows().includes('가져온'));
});

test('import: a closed folder window sends nothing; a refusal and a failed window show their message', async () => {
  const closed = mount({ pick: () => ({ ok: true, revision: 1, folder: null }) });
  await closed.push(); closed.api.commands.length = 0;
  await closed.click('skills-import-button');
  assert.deepEqual(closed.types(), ['ai_pick_folder']);
  assert.equal(noticeOf(closed), '');

  const refused = mount();
  await refused.push();
  refused.state.refuse = { type: 'ai_skills_import', error: 'SKILL.md frontmatter is invalid' };
  await refused.click('skills-import-button');
  assert.equal(noticeOf(refused), 'SKILL.md frontmatter is invalid');

  const failed = mount({ pick: () => ({ ok: false, revision: 1, error: '창을 열 수 없습니다.' }) });
  await failed.push(); failed.api.commands.length = 0;
  await failed.click('skills-import-button');
  assert.equal(noticeOf(failed), '창을 열 수 없습니다.');
  assert.ok(!failed.types().includes('ai_skills_import'));
});

// ---- the form ----------------------------------------------------------------------------------------------------

async function openNewForm(m) {
  assert.equal(m.one('skills-new').textContent, '만들기');
  await m.click('skills-new');
}

// Previously: the create form: placeholders, validation, the summary line, and what is sent
test('the create form: labels, validation, the summary line, and what is sent', async () => {
  const m = mount();
  await m.push();
  await openNewForm(m);
  const form = m.one('skills-form');
  assert.equal(form.attributes['data-mode'], 'create');
  assert.equal(m.one('skills-field-name').attributes['aria-label'], '이름');
  assert.equal(m.one('skills-field-description').attributes['aria-label'], '설명');
  assert.equal(m.one('skills-activation-title').children[0].textContent, '활성화');
  assert.equal(m.one('skills-activation-summary').textContent, '수동 전용');
  const save = m.one('skills-save');
  assert.equal(save.disabled, true);
  await m.set('skills-field-name', '주간 검토');
  assert.equal(save.disabled, true, 'description and instructions are missing');
  await m.set('skills-field-description', '  주간 지표를 볼 때  ');
  await m.set('skills-field-instructions', '   ');
  assert.equal(save.disabled, true, 'blank instructions do not count');
  await m.set('skills-field-instructions', '1. 지표를 연다.');
  assert.equal(save.disabled, false);
  await m.set('skills-field-keywords', '지표, 주간\n 리포트 ');
  await m.set('skills-field-websites', 'https://a.example\n\nhttps://b.example');
  assert.equal(m.one('skills-activation-summary').textContent, '키워드 3개 · 웹사이트 2개');
  m.api.commands.length = 0;
  await save.click(); await flush();
  assert.deepEqual(m.api.commands[0], {
    type: 'ai_skills_create', name: '주간 검토', description: '주간 지표를 볼 때', instructions: '1. 지표를 연다.',
    keywords: ['지표', '주간', '리포트'], websites: ['https://a.example', 'https://b.example'],
  });
  assert.equal(noticeOf(m), '주간 검토을(를) 저장했습니다.');
  assert.equal(m.all('skills-form').length, 0, 'back to the list');
  assert.ok(m.rows().includes('주간 검토'));
});

test('a refused save keeps the form and shows the message; cancel leaves without sending', async () => {
  const m = mount();
  await m.push();
  await openNewForm(m);
  await m.set('skills-field-name', '번역');
  await m.set('skills-field-description', 'd');
  await m.set('skills-field-instructions', 'i');
  m.state.refuse = { type: 'ai_skills_create', error: '같은 이름의 스킬이 이미 있습니다.' };
  await m.click('skills-save');
  assert.equal(noticeOf(m), '같은 이름의 스킬이 이미 있습니다.');
  assert.equal(m.one('skills-form').attributes['data-mode'], 'create');
  assert.equal(m.one('skills-field-name').value, '번역', 'the text is kept');
  m.api.commands.length = 0;
  await m.click('skills-cancel');
  assert.equal(m.all('skills-form').length, 0);
  assert.equal(m.types().length, 0);
});

test('the edit form is filled from the list entry and the body of ai_skills_read; it sends the path', async () => {
  const m = mount();
  m.state.bodies['C:/skills/주간 지표/SKILL.md'] = '지침 본문\n둘째 줄';
  await m.push();
  m.api.commands.length = 0;
  await D.byRole(m.all('skills-row')[0], 'skills-open')[0].click(); await flush();
  await m.click('skills-edit');
  assert.deepEqual(m.api.commands.filter((c) => c.type === 'ai_skills_read').map((c) => c.path), ['C:/skills/주간 지표/SKILL.md', 'C:/skills/주간 지표/SKILL.md']);
  assert.equal(m.one('skills-form').attributes['data-mode'], 'edit');
  assert.equal(m.one('skills-field-name').value, '주간 지표');
  assert.equal(m.one('skills-field-description').value, '주간 지표 설명');
  assert.equal(m.one('skills-field-keywords').value, '지표\n주간');
  assert.equal(m.one('skills-field-websites').value, 'https://example.com');
  assert.equal(m.one('skills-field-instructions').value, '지침 본문\n둘째 줄');
  assert.equal(m.one('skills-activation-summary').textContent, '키워드 2개 · 웹사이트 1개');
  assert.equal(m.one('skills-save').disabled, false);
  await m.set('skills-field-description', '바꾼 설명');
  m.api.commands.length = 0;
  await m.click('skills-save');
  assert.deepEqual(m.api.commands[0], {
    type: 'ai_skills_update', path: 'C:/skills/주간 지표/SKILL.md', name: '주간 지표', description: '바꾼 설명', instructions: '지침 본문\n둘째 줄',
    keywords: ['지표', '주간'], websites: ['https://example.com'],
  });
  assert.equal(noticeOf(m), '주간 지표을(를) 저장했습니다.');
});

// ---- the detail --------------------------------------------------------------------------------------------------

async function openDetail(m, name) {
  const row = m.all('skills-row').find((r) => r.attributes['data-name'] === name);
  await D.one(row, 'skills-open').click(); await flush();
}

test('the detail shows the files as an indented list, the Markdown body, and the lines of the skill', async () => {
  const m = mount();
  const p = 'C:/skills/주간 지표/SKILL.md';
  m.state.files[p] = [{ path: 'SKILL.md', bytes: 2048 }, { path: 'refs/guide.md', bytes: 10 }];
  m.state.bodies[p] = '# 제목\n\n**굵게** <img src=x onerror=alert(1)>\n\n- 하나';
  await m.push();
  await openDetail(m, '주간 지표');
  assert.deepEqual(m.api.commands.slice(-1)[0], { type: 'ai_skills_read', path: p });
  assert.equal(m.one('skills-detail-title').textContent, '주간 지표');
  const files = m.all('skills-file');
  assert.deepEqual(files.map((f) => [f.attributes['data-path'], f.attributes['data-depth'], f.attributes['data-kind']]), [['refs', '0', 'dir'], ['refs/guide.md', '1', 'file'], ['SKILL.md', '0', 'file']]);
  assert.equal(files[1].style['--depth'], undefined);
  assert.equal(files[1].children[0].children[0].attributes['aria-hidden'], 'true');
  assert.ok(D.text(files[2]).includes('2.0 KB'));
  const body = m.one('skills-body');
  assert.equal(D.byRole(body, 'markdown').length, 1, 'the page renderer draws it');
  assert.ok(D.all(body, (el) => el.tagName === 'H1').length === 1);
  assert.equal(D.all(body, (el) => el.tagName === 'IMG').length, 0, 'markup in the text is text');
  assert.equal(m.one('skills-fact-description-value').textContent, '주간 지표 설명');
  assert.equal(m.one('skills-fact-keywords-value').textContent, '지표, 주간');
  assert.equal(m.one('skills-fact-websites-value').textContent, 'https://example.com');
  // Without websites the line is absent.
  await m.click('skills-back');
  await openDetail(m, '번역');
  assert.equal(m.all('skills-fact-websites').length, 0);
  assert.equal(m.one('skills-fact-keywords-value').textContent, '없음');
});

test('the switch of the detail turns the skill on or off and carries the tooltip', async () => {
  const m = mount();
  await m.push();
  await openDetail(m, '주간 지표');
  let sw = m.one('skills-switch');
  assert.equal(sw.attributes.title, '이 스킬 사용 안 함');
  assert.equal(sw.attributes['aria-checked'], 'true');
  m.api.commands.length = 0;
  await sw.click(); await flush();
  assert.deepEqual(m.api.commands[0], { type: 'ai_skills_enable', path: 'C:/skills/주간 지표/SKILL.md', enabled: false });
  assert.ok(m.types().includes('ai_skills_list'), 'the list is asked again');
  sw = m.one('skills-switch');
  assert.equal(sw.attributes.title, '이 스킬 사용');
  assert.equal(sw.attributes['aria-checked'], 'false');
  await m.click('skills-back');
  assert.ok(D.byRole(m.all('skills-row').find((r) => r.attributes['data-name'] === '주간 지표'), 'skills-off').length === 1);
});

// Previously: a built-in skill offers "복제해서 고치기": duplicate, then the edit form of the copy
test('a built-in skill offers "복제하여 편집": duplicate, then the edit form of the copy', async () => {
  const m = mount();
  await m.push();
  await openDetail(m, '번역');
  assert.equal(m.one('skills-duplicate').textContent, '복제하여 편집');
  assert.equal(m.all('skills-edit').length + m.all('skills-delete').length, 0);
  m.api.commands.length = 0;
  await m.click('skills-duplicate');
  assert.deepEqual(m.api.commands[0], { type: 'ai_skills_duplicate', path: 'C:/skills/번역/SKILL.md' });
  assert.equal(m.one('skills-form').attributes['data-mode'], 'edit');
  assert.equal(m.one('skills-field-name').value, '번역-2');
  assert.equal(noticeOf(m), '번역을(를) 복제했습니다.');
  assert.ok(m.api.commands.some((c) => c.type === 'ai_skills_read' && c.path === 'C:/skills/번역-2/SKILL.md'));
});

async function openDelete(m) {
  const trigger = m.one('skills-delete');
  await trigger.fire('click', { currentTarget: trigger });
  const dialog = D.all(m.root, (el) => el.tagName === 'DIALOG' && !el.hidden)[0];
  assert.ok(dialog);
  const [cancel, confirm] = D.all(dialog, (el) => el.tagName === 'BUTTON');
  return { dialog, cancel, confirm };
}

// Previously: delete asks first, from the detail and from the row menu; "취소" sends nothing
test('delete asks first from the detail; "취소" sends nothing', async () => {
  const m = mount();
  await m.push();
  await openDetail(m, '주간 지표');
  assert.equal(m.all('skills-switch').length, 1);
  m.api.commands.length = 0;
  const deletion = await openDelete(m);
  assert.match(D.text(deletion.dialog), /주간 지표을\(를\) 삭제할까요\?/);
  assert.match(D.text(deletion.dialog), /스킬과 그 파일을 지웁니다\./);
  assert.ok(!m.types().includes('ai_skills_delete'));
  await deletion.cancel.click();
  assert.equal(deletion.dialog.hidden, true);
  assert.ok(!m.types().includes('ai_skills_delete'));
  const reopened = await openDelete(m);
  await reopened.confirm.click();
  await flush();
  assert.deepEqual(m.api.commands.find((c) => c.type === 'ai_skills_delete'), { type: 'ai_skills_delete', path: 'C:/skills/주간 지표/SKILL.md' });
  assert.equal(noticeOf(m), '주간 지표을(를) 삭제했습니다.');
  assert.ok(!m.rows().includes('주간 지표'));
  assert.equal(m.all('skills-detail-title').length, 0, 'back to the list');
});

test('a refused delete or enable shows the message of the core', async () => {
  const m = mount();
  await m.push();
  await openDetail(m, '주간 지표');
  m.state.refuse = { type: 'ai_skills_delete', error: '지울 수 없습니다.' };
  const deletion = await openDelete(m);
  await deletion.confirm.click();
  assert.equal(deletion.dialog.hidden, false);
  assert.match(D.text(deletion.dialog), /지울 수 없습니다\./);
  assert.equal(m.one('skills-detail-title').textContent, '주간 지표', 'the detail stays');
  await deletion.cancel.click();
  m.state.refuse = { type: 'ai_skills_enable', error: '켤 수 없습니다.' };
  await m.click('skills-switch');
  assert.equal(noticeOf(m), '켤 수 없습니다.');
});

test('a single-file skill is read-only: no switch, edit, duplicate or delete, and a note', async () => {
  const m = mount({ skills: [entry('한장', { single_file: true, path: 'C:/skills/한장.md' }), entry('한장내장', { single_file: true, source: 'builtin', path: 'C:/skills/b.md' })] });
  await m.push();
  assert.equal(m.all('skills-delete').length, 0, 'no delete from the list either');
  await openDetail(m, '한장');
  assert.equal(m.one('skills-note').textContent, '파일 하나로 된 스킬이라 여기서는 읽기만 할 수 있습니다.');
  for (const name of ['skills-switch', 'skills-edit', 'skills-delete', 'skills-duplicate']) assert.equal(m.all(name).length, 0, name);
  await m.click('skills-back');
  await openDetail(m, '한장내장');
  assert.equal(m.all('skills-duplicate').length, 0);
});

// ---- running and the old structure --------------------------------------------------------------------------------

test('while a command runs its controls are disabled and a second press sends nothing', async () => {
  const m = mount();
  await m.push();
  let release;
  m.state.gate = { type: 'ai_skills_import', promise: new Promise((resolve) => { release = resolve; }) };
  m.api.commands.length = 0;
  const pending = m.one('skills-import-button').click();
  await flush();
  assert.equal(m.one('skills-import-button').disabled, true);
  assert.equal(m.one('skills-new').disabled, true);
  const scope = m.one('skills-scope-select');
  assert.equal(scope.disabled, true);
  scope.value = 'p1';
  await scope.fire('change');
  assert.deepEqual(m.types(), ['ai_pick_folder', 'ai_skills_import']);
  scope.value = '';
  assert.ok(m.all('skills-open').every((b) => b.disabled));
  await m.one('skills-import-button').click(); await flush();
  assert.equal(m.types().filter((t) => t === 'ai_skills_import').length, 1);
  release(); await pending; await flush();
  assert.equal(m.one('skills-import-button').disabled, false);
  assert.equal(m.types().filter((t) => t === 'ai_skills_import').length, 1);

  // The form: save is disabled while it runs.
  await openNewForm(m);
  await m.set('skills-field-name', 'n'); await m.set('skills-field-description', 'd'); await m.set('skills-field-instructions', 'i');
  let release2;
  m.state.gate = { type: 'ai_skills_create', promise: new Promise((resolve) => { release2 = resolve; }) };
  m.api.commands.length = 0;
  const saving = m.one('skills-save').click();
  await flush();
  assert.equal(m.one('skills-save').disabled, true);
  assert.equal(m.one('skills-field-name').disabled, true);
  await m.one('skills-save').click(); await flush();
  assert.equal(m.types().filter((t) => t === 'ai_skills_create').length, 1);
  release2(); await saving; await flush();
});

// Previously: the old structure keeps the old skills view; the new part stays hidden and asks nothing
test('the old structure mounts the old skills view alone and asks for no v1 list', async () => {
  const ai = D.sampleAi({ skills: { items: [] } });
  const m = mount({ ai });
  await m.push(ai);
  assert.equal(m.all('skills-page').length, 0);
  assert.ok(!m.types().some((t) => t.startsWith('ai_skills_')));
  assert.equal(m.all('skills-list').length, 1, 'the old view is still there');
  const fresh = mount();
  await fresh.push();
  assert.equal(fresh.all('skills-list').length, 0);
  assert.equal(fresh.one('skills-page').hidden, false);
});

test('the page loads what the section needs', () => {
  const html = fs.readFileSync(path.join(ext, 'settings.html'), 'utf8');
  for (const file of ['markdown.css', 'markdown.js', 'ui-icons.js', 'skills-page.js']) assert.ok(html.includes(file), file);
  assert.ok(html.indexOf('skills-page.js') < html.indexOf('pages.js'));
});

// ---- project skills (read-only) ---------------------------------------------------------------------------------

const projectEntry = (name, over = {}) => entry(name, { source: 'project', path: `C:/naru/projects/p1/.agents/skills/${name}/SKILL.md`, ...over });
function projectHandler(items) {
  return async (cmd, state) => {
    if (cmd.type === 'ai_skills_list' && cmd.project_id) {
      if (state.projectGate) await state.projectGate;
      return { ok: true, revision: 1, skills: cmd.project_id === 'p1' ? items : [] };
    }
    if (cmd.type === 'ai_skills_read' && cmd.project_id) {
      if (state.readGate) await state.readGate;
      const found = items.find((s) => s.path === cmd.path);
      return found ? { ok: true, revision: 1, text: 't', body: `# ${found.name}\n\n프로젝트 본문`, files: [{ path: 'SKILL.md', bytes: 9 }], files_truncated: false } : { ok: false, error: '목록에 없는 스킬입니다.', revision: 1 };
    }
    return null;
  };
}
const pick = async (m, id) => { const sel = m.one('skills-scope-select'); sel.value = id; await sel.fire('change'); await flush(); };

test('a project is picked in a select; its skills are a read-only group and the account view is not touched', async () => {
  const m = mount({ handler: projectHandler([projectEntry('프로젝트 규칙')]) });
  const initial = newAi();
  initial.workspace.projects = [];
  await m.push(initial);
  assert.equal(m.all('skills-scope-select').length, 0);
  await m.push();
  const sel = m.one('skills-scope-select');
  assert.deepEqual(sel.children.map((o) => [o.attributes.value, o.textContent]), [['', '내 계정'], ['p1', '연구']]);
  m.api.commands.length = 0;
  await pick(m, 'p1');
  assert.deepEqual(m.api.commands, [{ type: 'ai_skills_list', project_id: 'p1' }]);
  assert.deepEqual(m.all('skills-group').map((g) => g.attributes['data-group']), ['project']);
  assert.equal(D.one(m.root, 'skills-group-title').textContent, '프로젝트 스킬');
  assert.deepEqual(m.rows(), ['프로젝트 규칙']);
  assert.equal(m.all('skills-import-button').length, 0);
  assert.equal(m.all('skills-new').length, 0);
  assert.equal(m.all('skills-row-menu-button').length, 0);
  // The detail reads with the project, and has no switch, edit, duplicate or delete.
  m.api.commands.length = 0;
  await m.all('skills-open')[0].click(); await flush();
  assert.deepEqual(m.api.commands, [{ type: 'ai_skills_read', path: 'C:/naru/projects/p1/.agents/skills/프로젝트 규칙/SKILL.md', project_id: 'p1' }]);
  assert.equal(m.one('skills-detail-title').textContent, '프로젝트 규칙');
  assert.equal(m.one('skills-note').textContent, '프로젝트 스킬은 여기서 읽기만 할 수 있습니다.');
  for (const name of ['skills-switch', 'skills-edit', 'skills-delete', 'skills-duplicate']) assert.equal(m.all(name).length, 0, name);
  assert.ok(D.text(m.one('skills-body')).includes('프로젝트 본문'));
  assert.deepEqual(m.types().filter((t) => !['ai_skills_read'].includes(t)), []);
  // Back to the account view asks the account list without a project.
  await m.click('skills-back');
  m.api.commands.length = 0;
  await pick(m, '');
  assert.deepEqual(m.api.commands, [{ type: 'ai_skills_list' }]);
  assert.deepEqual(m.all('skills-group').map((g) => g.attributes['data-group']), ['user', 'builtin']);
});

test('a project without skills shows the empty state in Korean', async () => {
  const m = mount({ handler: projectHandler([]) });
  await m.push();
  await pick(m, 'p1');
  assert.equal(m.one('skills-none').textContent, '이 프로젝트에는 스킬이 없습니다.');
  assert.equal(m.all('skills-row').length, 0);
});

test('switching while a list or a read is pending drops the stale answer and keeps the new selection', async () => {
  const m = mount({ handler: projectHandler([projectEntry('규칙')]) });
  await m.push();
  let release;
  m.state.projectGate = new Promise((resolve) => { release = resolve; });
  await pick(m, 'p1'); // the project list is pending
  await pick(m, ''); // back to the account at once
  release(); await flush();
  assert.equal(m.one('skills-scope-select').value, '');
  assert.deepEqual(m.all('skills-group').map((g) => g.attributes['data-group']), ['user', 'builtin']);
  assert.equal(m.rows().includes('규칙'), false);
  // A read that is pending when the project is left does not open a detail.
  m.state.projectGate = null;
  await pick(m, 'p1');
  let releaseRead;
  m.state.readGate = new Promise((resolve) => { releaseRead = resolve; });
  const opening = m.all('skills-open')[0].click(); // pending until the gate opens
  await flush();
  await pick(m, '');
  releaseRead(); await opening; await flush();
  assert.equal(m.all('skills-detail-title').length, 0);
  assert.equal(m.all('skills-body').length, 0);
  assert.equal(m.one('skills-scope-select').value, '');
  // A project that disappears from the workspace sends the page back to the account.
  await pick(m, 'p1');
  const ai = newAi(); ai.workspace.projects = [];
  await m.push(ai);
  assert.equal(m.all('skills-scope-select').length, 0);
  assert.deepEqual(m.all('skills-group').map((g) => g.attributes['data-group']), ['user', 'builtin']);
  assert.equal(noticeOf(m), '프로젝트를 찾을 수 없습니다.');
});

test('no command that changes a skill is sent while a project is selected', async () => {
  const m = mount({ handler: projectHandler([projectEntry('규칙')]) });
  await m.push();
  m.api.commands.length = 0;
  await pick(m, 'p1');
  await m.all('skills-open')[0].click(); await flush();
  await m.click('skills-back');
  assert.deepEqual(m.api.commands, [
    { type: 'ai_skills_list', project_id: 'p1' },
    { type: 'ai_skills_read', project_id: 'p1', path: projectEntry('규칙').path },
  ]);
});

test('settings exposes the two catalog groups and opens the built-in copy in the wide edit form', async () => {
  const m = mount();
  const main = D.all(m.root, (el) => el.tagName === 'MAIN')[0];
  await m.push();
  assert.deepEqual(m.types(), ['ai_skills_list']);
  assert.equal(m.all('skills-intro').length, 0);
  assert.deepEqual(m.all('skills-group').map((g) => [D.one(g, 'skills-group-title').textContent, g.attributes.id]), [
    ['내 스킬', 'settings-row-personal-skills'],
    ['내장 스킬', 'settings-row-builtin-skills'],
  ]);
  assert.equal(m.one('skills-new').textContent, '만들기');
  await openDetail(m, '번역');
  assert.ok(main.className.split(' ').includes('settings-content-wide'));
  assert.equal(m.one('skills-content').attributes.id, 'settings-section-skill-details');
  assert.equal(m.one('skills-detail-title').attributes.id, 'settings-row-skill-name');
  assert.equal(m.one('skills-fact-description').attributes.id, 'settings-row-skill-description');
  assert.equal(m.one('skills-body').attributes.id, 'settings-row-skill-instructions');
  assert.equal(m.all('skills-edit').length + m.all('skills-delete').length + m.all('skills-switch').length, 0);
  assert.equal(m.one('skills-duplicate').textContent, '복제하여 편집');
  await m.click('skills-duplicate');
  assert.ok(m.types().includes('ai_skills_duplicate'));
  assert.equal(m.one('skills-form').attributes['data-mode'], 'edit');
  for (const field of ['name', 'description', 'instructions']) {
    assert.equal(m.one(`skills-field-${field}`).attributes.id, `settings-row-skill-${field}`);
  }
  await m.click('skills-cancel');
  assert.ok(main.className.split(' ').includes('settings-content-wide'));
  assert.equal(m.one('skills-content').attributes.id, undefined);
  assert.ok(m.types().every((name) => name.startsWith('ai_skills_')));
});

test('settings imports with a picked folder ID and keeps server activation and deletion decisions', async () => {
  const m = mount();
  await m.push();
  await m.click('skills-import-button');
  assert.deepEqual(m.api.commands.slice(1), [
    { type: 'ai_pick_folder' },
    { type: 'ai_skills_import', folder: 'f1' },
    { type: 'ai_skills_list' },
  ]);
  await openDetail(m, '가져온');
  const sw = m.one('skills-switch');
  assert.equal(sw.attributes['aria-checked'], 'false');
  m.state.refuse = { type: 'ai_skills_enable', error: '검토가 필요합니다.' };
  await sw.click(); await flush();
  assert.equal(noticeOf(m), '검토가 필요합니다.');
  assert.equal(m.one('skills-switch').attributes['aria-checked'], 'false');
  m.state.refuse = null;

  const trigger = m.one('skills-delete');
  const { cancel } = await openDelete(m);
  assert.equal(m.doc.activeElement, cancel);
  assert.ok(!m.types().includes('ai_skills_delete'));
  await cancel.click();
  assert.equal(m.doc.activeElement, trigger);
  const { confirm } = await openDelete(m);
  await confirm.click(); await flush();
  assert.ok(m.api.commands.some((c) => c.type === 'ai_skills_delete' && c.path === 'C:/skills/import-me/SKILL.md'));
  assert.ok(!m.rows().includes('가져온'));
});

test('leaving settings during folder selection does not import or refresh after teardown', async () => {
  let finishPicking;
  const m = mount({ pick: () => new Promise((resolve) => { finishPicking = resolve; }) });
  await m.push();
  await m.one('skills-import-button').click();
  await flush();
  await m.win.setHash('general');
  assert.equal(m.api.subscribers.size, 0);
  finishPicking({ ok: true, folder: { id: 'picked' } });
  await m.doc.fire('visibilitychange');
  await flush();
  assert.deepEqual(m.types(), ['ai_skills_list', 'ai_pick_folder']);
});
