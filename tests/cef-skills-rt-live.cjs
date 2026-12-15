'use strict';

// Account-free check of skills in the new agent runtime (docs/CEF_R7_SKILLS.md, R7b). One run of the
// debug bundle on a throw-away profile, with the scripted model `skill` (it reads the first skill a
// notice names and says so):
//   1. the built-in skill of the bundle (`skill-creator`) was copied into the profile at start and is in
//      `ai_skills_list`; a skill of the user's is made with `ai_skills_create` (keyword "주간 보고");
//   2. a message with the keyword gets a skill notice (a `system-message` row of kind `site_skill`), the
//      model reads the SKILL.md, the result row names the skill (`details.skill`), `session.json` has it
//      in `tool_state.read_skills`, and the conversation shows "<name> 스킬 사용"; a second message with
//      the keyword gets no notice (the skill was read);
//   3. the settings page lists both skills in their groups, shows the detail of the user's skill (files,
//      the text, the keywords), switches it off (`disabled: true` in the file), deletes it after the
//      confirmation (folder gone), and makes another one with the form.
// Only DOM reads, clicks and typing sent to the page targets over CDP; never real input, never a window
// brought to the front. A JSON report and screenshots go to cef-host/c12-evidence/.
//
//   node tests/cef-skills-rt-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY'];
const PAGE = name => A.CONVERSATION.replace('conversation.html', name + '.html');
const STATE_MS = 500;
const EVIDENCE = 'c12-evidence';
const SKILL = { name: '주간-보고', description: '주간 보고를 써 달라고 할 때', instructions: '1. 이번 주에 끝낸 일을 모은다.\n2. 다음 주 계획을 세 줄로 쓴다.', keywords: ['주간 보고'] };
const READ_ANSWER = '스킬 문서를 읽었습니다.';
const NO_NOTICE = '스킬 알림이 없었습니다.';
const NOTICE_START = 'Skill documents that may apply';

const q = selector => JSON.stringify(selector);

function startApp(project, profile, port, env) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const full = { ...process.env, TEMP: temp, TMP: temp, ...env };
  for (const name of ENV_NAMES) if (!(name in env)) delete full[name];
  delete full.NARU_AGENT_LEGACY;
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(app), stdio: 'ignore', env: full });
  const record = { child, port, exited: false };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  return record;
}

async function stopApp(record) {
  if (!record.exited) await H.browserClose(record.port).catch(() => {});
  try { await until('Browser exit', () => record.exited, 50_000); } catch { record.child.kill(); return false; }
  return record.exitCode === 0;
}

const hostLog = profile => {
  const file = path.join(profile, 'naru-host.log');
  return fs.existsSync(file) ? fs.readFileSync(file, 'utf8').trim().split('\n') : [];
};

function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

const textOf = row => (row.content || []).filter(p => p.type === 'text').map(p => p.text).join('\n');

async function run(project, keep) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'skills-rt-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-skills-rt-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const skills = path.join(profile, 'naru', 'ai', 'skills');
  const port = await A.reservePort();
  // The chat fixture gives the profile a provider and a model without an account, as in the other tests.
  const record = startApp(project, profile, port, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'skill', NARU_TEST_CHAT_FIXTURE: 'echo' });
  let page;
  let stage = 'start';
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    const ai = async () => (await A.stateOf(page)).ai;
    const command = body => A.commandOf(page, body);
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const texts = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).map(e => e.innerText)');
    const shot = async name => fs.writeFileSync(path.join(evidence, name + '.png'), await H.screenshot(page));
    const go = async (name, hash = '') => {
      const url = PAGE(name) + hash;
      await page.evaluate('location.href = ' + q(url) + '; null');
      await until('Page ' + name, () => page.evaluate('location.href === ' + q(url) + ' && document.readyState === "complete" && !!document.querySelector("#app > *")'), 20_000, 200);
      await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    };
    const say = async prompt => {
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
      await page.typeInto('[data-role="prompt"]', prompt);
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
      await page.click('[data-role="send"]');
    };
    const rowsOf = async id => {
      const rows = [];
      let after = null;
      for (;;) {
        const reply = await command({ type: 'ai_session_rows', conversation_id: id, after, limit: 500 });
        check(reply.ok && Array.isArray(reply.rows), 'Rows: ' + JSON.stringify(reply).slice(0, 300));
        rows.push(...reply.rows);
        if (!reply.more || !reply.rows.length) return rows;
        after = reply.rows[reply.rows.length - 1].id;
      }
    };
    const listed = async () => {
      const reply = await command({ type: 'ai_skills_list' });
      check(reply.ok && Array.isArray(reply.skills), 'ai_skills_list: ' + JSON.stringify(reply).slice(0, 300));
      return reply.skills;
    };
    // A message and the rows after it, once the session is idle again and has answered it.
    const ask = async (id, prompt) => {
      await say(prompt);
      return until('Answer to "' + prompt + '"', async () => {
        const s = await ai();
        if (!s.session || s.session.id !== id || s.session.status !== 'idle' || s.session.suspension) return null;
        const rows = await rowsOf(id);
        const at = rows.map(r => r.role === 'user' && textOf(r).includes(prompt)).lastIndexOf(true);
        const tail = at >= 0 ? rows.slice(at + 1) : [];
        return tail.some(r => r.role === 'assistant' && textOf(r).length > 0) ? tail : null;
      }, 60_000, STATE_MS);
    };

    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, STATE_MS);
    check(state.agent_settings, 'The new runtime is not on: no ai.agent_settings');

    // ---- 1. the built-in skill of the bundle, and a skill of the user's ----
    stage = 'store';
    const builtinFile = path.join(skills, 'builtin', 'skill-creator', 'SKILL.md');
    await until('Built-in skill copied at start', () => fs.existsSync(builtinFile), 30_000, 300);
    check(fs.existsSync(path.join(skills, 'builtin', '.bootstrap-manifest.json')), 'No manifest of the built-in skills');
    let list = await until('Built-in skill listed', async () => { const all = await listed(); return all.some(s => s.name === 'skill-creator') ? all : null; }, 15_000, 500);
    const creator = list.find(s => s.name === 'skill-creator');
    check(creator.source === 'builtin' && creator.enabled === true && creator.internal === false, 'skill-creator: ' + JSON.stringify(creator));
    // The skill that tells the model how to write a `visual` block (docs/CEF_R5B_OUTPUTS.md, 3A).
    list = await until('visualize listed', async () => { const all = await listed(); return all.some(s => s.name === 'visualize') ? all : null; }, 15_000, 500);
    const visualize = list.find(s => s.name === 'visualize');
    check(visualize.source === 'builtin' && visualize.enabled === true && /chart|diagram/.test(visualize.description || ''), 'visualize: ' + JSON.stringify(visualize));
    report.checks.builtinSynced = true;
    const made = await command({ type: 'ai_skills_create', ...SKILL, websites: [] });
    check(made.ok && typeof made.path === 'string', 'ai_skills_create: ' + JSON.stringify(made));
    check(fs.existsSync(made.path) && path.dirname(path.dirname(made.path)).toLowerCase() === path.join(skills, 'user').toLowerCase(), 'The new skill is not under skills\\user: ' + made.path);
    list = await listed();
    const mine = list.find(s => s.name === SKILL.name);
    check(mine && mine.source === 'user' && mine.enabled && mine.keywords.includes('주간 보고'), 'The new skill in the list: ' + JSON.stringify(mine));
    const refused = await command({ type: 'ai_skill_create', name: '옛-방식', instructions: '지시' });
    check(refused.ok === false, 'The old command is not refused: ' + JSON.stringify(refused));
    report.checks.created = true;

    // ---- 2. a message with the keyword: notice, read, record, "스킬 사용" ----
    stage = 'conversation';
    const fresh = await command({ type: 'ai_new_conversation', project_id: null });
    check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));
    const id = (await until('Conversation', async () => { const s = await ai(); return s.workspace.active_id ? s : null; }, 15_000, STATE_MS)).workspace.active_id;
    let tail = await ask(id, '이번 주 주간 보고 써 줘');
    const notice = tail.find(r => r.role === 'system-message');
    check(notice && notice.kind === 'site_skill' && String(notice.content).startsWith(NOTICE_START) && String(notice.content).includes(SKILL.name + ': ' + made.path),
      'The skill notice: ' + JSON.stringify(notice).slice(0, 400));
    const result = tail.find(r => r.role === 'toolResult');
    check(result && result.toolName === 'read_file' && !result.isError && result.details && result.details.skill === SKILL.name,
      'The read of the skill: ' + JSON.stringify(result && { tool: result.toolName, isError: result.isError, details: result.details }));
    check(textOf(result).includes('이번 주에 끝낸 일을 모은다'), 'The result does not hold the skill text');
    const answer = tail.filter(r => r.role === 'assistant').map(textOf).join('\n');
    check(answer.includes(READ_ANSWER), 'The answer: ' + answer.slice(0, 200));
    const sessions = path.join(profile, 'naru', 'ai', 'sessions');
    const folder = fs.readdirSync(sessions).find(entry => entry.endsWith('_' + id));
    const toolState = JSON.parse(fs.readFileSync(path.join(sessions, folder, 'session.json'), 'utf8')).tool_state;
    check(Array.isArray(toolState.read_skills) && toolState.read_skills.length === 1 && Array.isArray(toolState.sent_skill_signatures) && toolState.sent_skill_signatures.length === 1,
      'tool_state: ' + JSON.stringify(toolState));
    report.toolState = toolState;
    report.checks.noticeAndRead = true;
    await until('"스킬 사용" in the conversation', () => page.evaluate('document.querySelector("#app").textContent.includes(' + q(SKILL.name + ' 스킬 사용') + ')'), 15_000, 300);
    report.checks.usedLabel = true;
    await delay(400);
    await shot('r7-skill-used');
    // The skill was read: the keyword says nothing new.
    tail = await ask(id, '주간 보고 한 번 더');
    check(!tail.some(r => r.role === 'system-message'), 'A second notice for a skill that was read');
    check(tail.filter(r => r.role === 'assistant').map(textOf).join('\n').includes(NO_NOTICE), 'The second answer is not the "no notice" one');
    report.checks.notAnnouncedTwice = true;

    // ---- 3. the settings page ----
    stage = 'settings list';
    const text = selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0); return e ? e.innerText : null; })()');
    const row = name => '[data-role="skills-row"][data-name=' + JSON.stringify(name) + ']';
    await go('settings', '#skills');
    await until('Skills part shown', async () => await visible('[data-role="skills-page"]') === 1 && await visible('[data-role="skills-row"]') >= 2, 20_000, 200);
    check(await visible('[data-role="skills-old"]') === 0, 'The old skills view is shown in the new runtime');
    check(await visible('[data-role="skills-group"][data-group="user"] ' + row(SKILL.name)) === 1, 'The user skill is not in "내 스킬"');
    check(await visible('[data-role="skills-group"][data-group="builtin"] ' + row('skill-creator')) === 1, 'skill-creator is not in "내장 스킬"');
    report.groups = await texts('[data-role="skills-group-title"]');
    report.checks.settingsList = true;
    await delay(300);
    await shot('r7-skills-settings-list');

    stage = 'settings detail';
    await page.click(row(SKILL.name) + ' [data-role="skills-open"]');
    await until('Detail', async () => (await text('[data-role="skills-detail-title"]') || '').includes(SKILL.name) && (await text('[data-role="skills-body"]') || '').includes('이번 주에 끝낸 일을 모은다'), 15_000, 200);
    check(await visible('[data-role="skills-file"]') >= 1, 'No file is listed in the detail');
    check((await text('[data-role="skills-fact-keywords-value"]') || '').includes('주간 보고'), 'The keywords line: ' + await text('[data-role="skills-fact-keywords-value"]'));
    await delay(300);
    await shot('r7-skills-settings-detail');
    await page.click('[data-role="skills-switch"]');
    await until('Switched off', async () => { const found = (await listed()).find(s => s.name === SKILL.name); return found && found.enabled === false; }, 15_000, 300);
    check(/^disabled:\s*true\s*$/m.test(fs.readFileSync(made.path, 'utf8')), 'SKILL.md does not say disabled: true');
    report.checks.switchedOff = true;

    stage = 'settings delete';
    await until('Delete button', async () => await visible('[data-role="skills-delete"]:not([disabled])') === 1, 10_000, 200);
    await page.click('[data-role="skills-delete"]');
    await until('Confirmation', async () => (await text('[data-role="skills-confirm-title"]') || '').includes(SKILL.name), 10_000, 200);
    check(fs.existsSync(made.path), 'The skill was deleted before the confirmation');
    await page.click('[data-role="skills-confirm-yes"]');
    await until('Deleted', async () => !fs.existsSync(path.dirname(made.path)) && !(await listed()).some(s => s.name === SKILL.name), 15_000, 300);
    await until('Notice of the delete', async () => (await text('[data-role="skills-notice"]') || '').includes('지웠습니다'), 10_000, 200);
    report.checks.deleted = true;

    stage = 'settings create';
    await until('List again', async () => await visible('[data-role="skills-new-menu-button"]:not([disabled])') === 1, 10_000, 200);
    await page.click('[data-role="skills-new-menu-button"]');
    await until('Menu', async () => await visible('[data-role="skills-new"]') === 1, 10_000, 200);
    await page.click('[data-role="skills-new"]');
    await until('Form', async () => await visible('[data-role="skills-form"]') === 1, 10_000, 200);
    check(await visible('[data-role="skills-save"][disabled]') === 1, 'Saving is possible with an empty form');
    await page.typeInto('[data-role="skills-field-name"]', '회의록 정리');
    await page.typeInto('[data-role="skills-field-description"]', '회의록을 정리해 달라고 할 때');
    await page.typeInto('[data-role="skills-field-instructions"]', '1. 결정된 것과 할 일을 나눈다.');
    await until('Save enabled', async () => await visible('[data-role="skills-save"]:not([disabled])') === 1, 10_000, 200);
    await delay(200);
    await shot('r7-skills-settings-form');
    await page.click('[data-role="skills-save"]');
    const saved = await until('Saved', async () => (await listed()).find(s => s.name === '회의록 정리'), 15_000, 300);
    check(saved.source === 'user' && saved.enabled === true && fs.existsSync(saved.path), 'The skill of the form: ' + JSON.stringify(saved));
    await until('Notice of the save', async () => (await text('[data-role="skills-notice"]') || '').includes('저장했습니다'), 10_000, 200);
    report.savedByForm = { path: path.relative(profile, saved.path) };
    report.checks.createdByForm = true;

    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'r7-skills-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    const linesBefore = 0;
    const clean = await stopApp(record);
    const added = hostLog(profile).slice(linesBefore);
    if (report.status === 'passed' && !(clean && added.length && /clean shutdown/.test(added[added.length - 1]))) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit cleanly: ' + added.slice(-3).join(' | ') };
    }
    if (report.status !== 'passed') report.hostLogTail = added.slice(-15);
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^skills-rt-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(dir, { recursive: true });
  const report = await run(project, process.argv.includes('--keep'));
  const file = path.join(dir, 'skills-rt-live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' skills-rt' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error instanceof CheckFailure ? error.message : error); process.exitCode = 1; });
