'use strict';

// Account-free check, in the real application, of the tools of the tasks page (docs/CEF_R11_TASKS.md 3, R11-2): the
// debug bundle on a throw-away profile, fixture provider `echo`. Three conversations are made; the tasks page lists
// them newest first, the search narrows them by title, the status filter keeps the finished ones, the order turns,
// the view turns to cards, and a row opens its conversation. The page raises no error.
// Only DOM reads, clicks sent to the page and commands over CDP; never real input, never a window brought to the front.
// Report: cef-host/r11-evidence/.
//
//   node tests/cef-tasks-list-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const EVIDENCE = 'r11-evidence';
const TITLES = ['고래 이야기를 들려줘', '보고서 초안을 써 줘', '고래 사진을 찾아 줘'];

const q = selector => JSON.stringify(selector);

function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

async function run(project, keep) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'tasks-list-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-tasks-list-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const port = await A.reservePort();
  const exe = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp };
  for (const name of ENV_NAMES) delete env[name];
  env.NARU_TEST_RT_FIXTURE = 'echo';
  env.NARU_TEST_CHAT_FIXTURE = 'echo';
  const child = H.spawnApp(exe, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(exe), stdio: 'ignore', env });
  const record = { exited: false, exitCode: null };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  let page;
  let stage = 'start';
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    const collect = 'if (!window.__errors) { window.__errors = []; window.addEventListener("error", e => window.__errors.push(String(e.message))); '
      + 'window.addEventListener("unhandledrejection", e => window.__errors.push("rejection: " + String(e.reason && e.reason.message || e.reason))); }';
    await page.send('Page.addScriptToEvaluateOnNewDocument', { source: collect });
    await page.evaluate(collect + ' null');
    const ai = async () => (await A.stateOf(page)).ai;
    const command = message => A.commandOf(page, message);
    const texts = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).map(e => e.innerText.trim())');
    const press = selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0 && !e.disabled); if (!e) return false; e.click(); return true; })()');

    // ---- three conversations, each with one answered message ----
    stage = 'conversations';
    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, 300);
    for (const title of TITLES) {
      const fresh = await command({ type: 'ai_new_conversation', project_id: null });
      check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));
      const sent = await command({ type: 'ai_send', provider: state.provider, model: state.model, prompt: title });
      check(sent.ok, 'Send: ' + JSON.stringify(sent).slice(0, 300));
      await until('Answered: ' + title, async () => { const s = (await ai()).session; return s && s.status === 'idle'; }, 40_000, 300);
    }

    // ---- the tasks page ----
    stage = 'list';
    const tasksUrl = A.CONVERSATION.replace('conversation.html', 'tasks.html');
    await page.evaluate('location.href = ' + JSON.stringify(tasksUrl) + '; null');
    await until('Tasks page', async () => (await texts('[data-role="task-open"]')).length >= 3, 20_000, 300);
    const titles = () => texts('[data-role="task-open"]');
    const first = await titles();
    report.listed = first;
    // newest first: the last conversation made is on top
    check(first[0].startsWith('고래 사진') && first.length === 3, 'Order of the list: ' + JSON.stringify(first));
    check((await texts('[data-role="tasks-filter"]')).join('|') === '전체|실행 중|실패|검토 필요|완료', 'Filters: ' + JSON.stringify(await texts('[data-role="tasks-filter"]')));
    // The start of the last answer under each title (the echo answer, on one line, a hundred characters at most).
    const previews = await texts('[data-role="task-preview"]');
    report.previews = previews;
    check(previews.length === 3 && previews.every(text => text.startsWith('받은 요청을 그대로 적습니다. - message: ') && Array.from(text).length <= 100) && previews[0].includes('고래 사진'),
      'Previews: ' + JSON.stringify(previews));
    // No run of a routine and no project: neither switch shows.
    check((await texts('[data-role="tasks-routines"]')).length === 0 && (await texts('[data-role="tasks-project"]')).length === 0, 'Switches without anything to switch');
    report.checks.listed = true;

    stage = 'search';
    await page.typeInto('[data-role="tasks-search"]', '고래');
    await until('Search result', async () => (await titles()).length === 2, 10_000, 200);
    check((await titles()).every(t => t.includes('고래')), 'Search: ' + JSON.stringify(await titles()));
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'tasks-search.png'), png));
    report.checks.search = true;

    stage = 'filter and order';
    check(await press('[data-role="tasks-filter"][data-status="running"]'), 'No "실행 중" filter');
    await until('Nothing is running', async () => (await titles()).length === 0, 10_000, 200);
    check((await texts('[data-role="tasks-empty"]')).join('') === '조건에 맞는 대화가 없습니다.', 'Empty text: ' + JSON.stringify(await texts('[data-role="tasks-empty"]')));
    check(await press('[data-role="tasks-filter"][data-status="done"]'), 'No "완료" filter');
    await until('Finished ones', async () => (await titles()).length === 2, 10_000, 200);
    check(await press('[data-role="tasks-order"]'), 'No order button');
    await until('Oldest first', async () => { const list = await titles(); return list.length === 2 && list[0].startsWith('고래 이야기'); }, 10_000, 200);
    report.checks.filterAndOrder = true;

    stage = 'cards';
    check(await press('[data-role="tasks-view"]'), 'No view button');
    await until('Cards', async () => page.evaluate('document.querySelector(\'[data-role="tasks-list"]\').className.includes("task-list--cards")'), 10_000, 200);
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'tasks-cards.png'), png));
    report.checks.cards = true;

    stage = 'open';
    check(await press('[data-role="task-open"]'), 'No row to open');
    await until('Conversation page', async () => String(await page.evaluate('location.href')).includes('conversation.html'), 15_000, 200);
    await until('Its conversation', async () => { const s = (await ai()).session; return s && s.status === 'idle'; }, 15_000, 300);

    // ---- the new tab page: the latest conversations as cards (docs/CEF_R11_TASKS.md 4) ----
    stage = 'new tab';
    await page.evaluate('location.href = ' + JSON.stringify(A.CONVERSATION.replace('conversation.html', 'newtab.html')) + '; null');
    await until('Recent cards', async () => (await texts('[data-role="recent-card"]')).length === 3, 20_000, 300);
    const recent = await texts('[data-role="recent-card"]');
    report.recent = recent;
    check(recent.every(text => text.includes('완료')) && recent.some(text => text.includes('고래 사진')), 'Recent cards: ' + JSON.stringify(recent));
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'newtab-recent.png'), png));
    check(await press('[data-role="recent-tab"][data-tab="routines"]'), 'No routines tab');
    await until('No routine yet', async () => (await texts('[data-role="recent-empty"]')).join('') === '루틴이 아직 없습니다.', 10_000, 200);
    check(await press('[data-role="recent-tab"][data-tab="chats"]'), 'No chats tab');
    await until('Cards again', async () => (await texts('[data-role="recent-card"]')).length === 3, 10_000, 200);
    check(await press('[data-role="recent-card"]'), 'No card to open');
    await until('Conversation page from a card', async () => String(await page.evaluate('location.href')).includes('conversation.html'), 15_000, 200);
    report.checks.newTab = true;

    // ---- a project: its switch on the tasks page keeps the conversations of that project ----
    stage = 'project';
    let reply = await command({ type: 'ai_create_project', name: '바다', instructions: '' });
    check(reply.ok, 'Project: ' + JSON.stringify(reply));
    const project = (await ai()).workspace.projects.find(item => item.name === '바다');
    check(project, 'No project in the state');
    reply = await command({ type: 'ai_new_conversation', project_id: project.id });
    check(reply.ok, 'New conversation in the project: ' + JSON.stringify(reply));
    reply = await command({ type: 'ai_send', provider: state.provider, model: state.model, prompt: '돌고래 이야기' });
    check(reply.ok, 'Send in the project: ' + JSON.stringify(reply).slice(0, 300));
    await until('Answered in the project', async () => { const s = (await ai()).session; return s && s.status === 'idle'; }, 40_000, 300);
    const inProject = (await ai()).tasks.items.filter(item => item.project_id === project.id);
    check(inProject.length === 1 && inProject[0].routine === false && inProject[0].preview.includes('돌고래'), 'The item of the project: ' + JSON.stringify(inProject));
    await page.evaluate('location.href = ' + JSON.stringify(tasksUrl) + '; null');
    await until('Four conversations', async () => (await titles()).length === 4, 20_000, 300);
    check((await texts('[data-role="tasks-project"]')).join('|') === '바다', 'Project switches: ' + JSON.stringify(await texts('[data-role="tasks-project"]')));
    check(await press('[data-role="tasks-project"]'), 'No project switch');
    await until('Only the project', async () => { const list = await titles(); return list.length === 1 && list[0].startsWith('돌고래'); }, 10_000, 200);
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'tasks-project.png'), png));
    report.checks.project = true;

    // ---- settings: which notices are made (docs/CEF_R11_TASKS.md 2) ----
    stage = 'notices';
    const NOTICE_FIELDS = ['notify_needs_attention', 'notify_task_completions', 'notify_routine_completions', 'completion_sound'];
    const notices = async () => { const s = (await ai()).agent_settings; return NOTICE_FIELDS.map(name => s[name]); };
    check((await notices()).every(value => value === true), 'Notices are not all on at first: ' + JSON.stringify(await notices()));
    await page.evaluate('location.href = ' + JSON.stringify(A.CONVERSATION.replace('conversation.html', 'settings.html')) + '; null');
    const boxes = () => page.evaluate('[...document.querySelectorAll(\'[data-role="access-notice"]\')].filter(e => e.getClientRects().length > 0).map(e => e.checked).join(",")');
    await until('Notice switches', async () => await boxes() === 'true,true,true,true', 20_000, 300);
    await page.evaluate('document.querySelector(\'[data-role="access-notices-part"]\').scrollIntoView({ block: "center" }); null');
    check(await page.evaluate('(() => { const e = document.querySelector(\'[data-role="access-notice"][data-notice="completion_sound"]\'); e.click(); return e.checked === false; })()'), 'The sound switch did not turn');
    await until('Sound off in the state', async () => (await notices()).join(',') === 'true,true,true,false', 10_000, 200);
    check(await page.evaluate('(() => { const e = document.querySelector(\'[data-role="access-notice"][data-notice="notify_task_completions"]\'); e.click(); return e.checked === false; })()'), 'The completion switch did not turn');
    await until('Completions off in the state', async () => (await notices()).join(',') === 'true,false,true,false', 10_000, 200);
    await until('Switches follow', async () => await boxes() === 'true,false,true,false', 10_000, 200);
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'settings-notices.png'), png));
    reply = await command({ type: 'ai_permission_settings_get' });
    check(reply.ok && NOTICE_FIELDS.map(name => reply.settings[name]).join(',') === 'true,false,true,false', 'Stored settings: ' + JSON.stringify(reply).slice(0, 400));
    report.checks.notices = true;

    const errors = await page.evaluate('(window.__errors || []).slice()');
    check(errors.length === 0, 'The page raised errors: ' + JSON.stringify(errors));
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'tasks-list-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^tasks-list-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  const project = path.resolve(__dirname, '..');
  const report = await run(project, process.argv.includes('--keep'));
  report.finishedAt = new Date().toISOString();
  const file = path.join(project, 'cef-host', EVIDENCE, 'tasks-list-live-' + report.startedAt.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2));
  console.log((report.status === 'passed' ? 'PASSED' : 'FAILED') + ' tasks-list'
    + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  process.exit(report.status === 'passed' ? 0 : 1);
})();
