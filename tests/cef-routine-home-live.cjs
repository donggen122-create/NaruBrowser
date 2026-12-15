'use strict';

// Account-free check, in the real application, of the home conversation of a routine (docs/CEF_R10_ROUTINES.md 6,
// R10-4a): the debug bundle on a throw-away profile.
//   1. fixture `routine-home`: a routine made on the routines page gets a home conversation (named after it, the
//      conversation shown does not change); "run now" ends, the result goes to the home, and the home answers in a
//      turn of its own; the routine is not announced by itself; the routines page leads to the home, and the home
//      shows one line that says where the turn came from, with the way to the run; a run while the home is archived
//      is refused; deleting the home deletes the routine.
//   2. fixture `routine-notify`: a run that calls `notify_parent` delivers that message and not its last answer.
// Only DOM reads, clicks sent to the page and commands over CDP; never real input, never a window brought to the front.
// Report: cef-host/r10-evidence/.
//
//   node tests/cef-routine-home-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const EVIDENCE = 'r10-evidence';
const NAME = '아침 뉴스';
const PROMPT = '오늘의 주요 뉴스를 정리해 줘';

const q = selector => JSON.stringify(selector);
// A daily time that is not due while the test runs.
const farTime = () => { const d = new Date(Date.now() + 5 * 3600_000); return String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0'); };

function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

// One run of the app on the profile with a fixture: `work` gets the page and what it needs; the app is closed after it.
async function withApp(project, profile, evidence, fixture, work) {
  const port = await A.reservePort();
  const exe = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp };
  for (const name of ENV_NAMES) delete env[name];
  env.NARU_TEST_RT_FIXTURE = fixture;
  env.NARU_TEST_CHAT_FIXTURE = 'echo';
  const child = H.spawnApp(exe, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(exe), stdio: 'ignore', env });
  const record = { exited: false, exitCode: null };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  let page;
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 40_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    const collect = 'if (!window.__errors) { window.__errors = []; window.addEventListener("error", e => window.__errors.push(String(e.message))); '
      + 'window.addEventListener("unhandledrejection", e => window.__errors.push("rejection: " + String(e.reason && e.reason.message || e.reason))); }';
    await page.send('Page.addScriptToEvaluateOnNewDocument', { source: collect });
    await page.evaluate(collect + ' null');
    const ai = async () => (await A.stateOf(page)).ai;
    const command = message => A.commandOf(page, message);
    await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model && s.routines ? s : null; }, 30_000, 300);
    const rowsOf = async id => {
      const reply = await command({ type: 'ai_session_rows', conversation_id: id, after: null, limit: 500 });
      check(reply.ok && Array.isArray(reply.rows), 'Rows: ' + JSON.stringify(reply).slice(0, 300));
      return reply.rows;
    };
    await work({
      page, ai, command, rowsOf,
      textOf: row => (row.content || []).filter(part => part.type === 'text').map(part => part.text).join('\n'),
      texts: selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).map(e => e.innerText.trim())'),
      press: selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0 && !e.disabled); if (!e) return false; e.click(); return true; })()'),
      go: name => page.evaluate('location.href = ' + JSON.stringify(A.CONVERSATION.replace('conversation.html', name + '.html')) + '; null'),
      shot: name => H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, name + '.png'), png)),
    });
    const errors = await page.evaluate('(window.__errors || []).slice()');
    check(errors.length === 0, 'The page raised errors: ' + JSON.stringify(errors));
  } catch (error) {
    try { if (page) fs.writeFileSync(path.join(evidence, 'routine-home-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
    throw error;
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
  }
  check(record.exitCode === 0, 'The app did not exit normally');
}

async function checkProject({page, ai, command, go, press, texts}) {
  const projects = [];
  for (const name of ['여행 계획','독서 모임']) {
    check((await command({type:'ai_create_project',name,instructions:''})).ok,'Could not create fixture project');
    projects.push((await until('Project listed', async () => (await ai()).workspace.projects.find(row => row.name === name))).id);
  }
  const created = await command({type:'ai_routine_create', name:'아침 노트', prompt:'오늘 메모를 준비해 줘',
    schedule:{kind:'daily',time:farTime(),weekdays:null}, conversation:'new', tool_mode:'read'});
  check(created.ok,'Could not create fixture routine');
  await go('routines');
  const role = name => '[data-role="routine-' + name + '"]';
  const routine = async () => (await ai()).routines.items.find(row=>row.name==='아침 노트');
  async function choose(id) {
    await until('Edit available',async ()=>(await texts(role('edit'))).length===1);
    check(await press(role('edit')),'Edit did not open');
    const select = role('project');
    await until('Project choice present',()=>page.evaluate('Array.from(document.querySelector('+q(select)+').options).some(o=>o.value==='+q(id)+')'));
    await page.evaluate('(()=>{const s=document.querySelector('+q(select)+');s.value='+q(id)+';s.dispatchEvent(new Event("change",{bubbles:true}));})()');
    check(await press(role('save')),'Could not submit project choice');
    await until('Project selection saved',async () => ((await routine()).project?.id || '')===id);
  }
  async function run(count) {
    check(await press(role('run')),'Run button missing');
    const row = await until('Fixture run completed',async () => {
      const item = await routine();
      return item.history.length===count && item.history.find(h=>h.status==='completed') && item.history.every(h=>h.status==='completed') ? item : null;
    },45000,250);
    return row.history.slice().sort((a,b)=>b.started_at_ms-a.started_at_ms)[0].conversation_id;
  }
  const filed = async (runId, id) => {
    const entry=(await ai()).tasks.items.find(row=>row.conversation_id===runId);
    return entry && !entry.project_id && entry.routine_project_id===id;
  };
  await choose(projects[0]);
  const first=await run(1);
  await until('First run filed',()=>filed(first,projects[0]));
  await choose(projects[1]);
  const second=await run(2);
  await until('Second run filed in the other project',()=>filed(second,projects[1]));
  await choose('');
  check(first!==second && await filed(first,projects[0]) && await filed(second,projects[1]),'Moving the routine changed an older run');
  return {projects:2,independentRuns:2,explicitChoice:true,previousGroupsSurviveMoveAndClear:true};
}

async function run(project, keep, onlyProject) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'routine-home-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-routine-home-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  let stage = 'start';
  try {
    if (onlyProject) {
      stage = 'project';
      await withApp(project, profile, evidence, 'routine-home', async context => {
        report.checks.routineProject = await checkProject(context);
      });
      report.status='passed';
      return report;
    }
    // ---- 1. the result of a run goes to the home, and the home answers ----
    await withApp(project, profile, evidence, 'routine-home', async ({ page, ai, command, rowsOf, textOf, texts, press, go, shot }) => {
      stage = 'home';
      let reply = await command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
      const own = (await until('A conversation of the user', async () => { const s = await ai(); return s.workspace.active_id ? s : null; }, 10_000, 200)).workspace.active_id;
      reply = await command({ type: 'ai_routine_create', name: NAME, prompt: PROMPT, schedule: { kind: 'daily', time: farTime(), weekdays: null }, conversation: 'new', tool_mode: 'read' });
      check(reply.ok && typeof reply.home_conversation_id === 'string' && reply.home_conversation_id, 'Create: ' + JSON.stringify(reply));
      const home = reply.home_conversation_id;
      let state = await ai();
      const made = state.routines.items.find(item => item.name === NAME);
      check(made && made.home_conversation_id === home, 'The routine: ' + JSON.stringify(made));
      const listed = state.workspace.conversations.find(item => item.id === home);
      check(listed && listed.routine_home === made.id && listed.title === NAME, 'The home in the list of conversations: ' + JSON.stringify(listed));
      check(state.workspace.active_id === own && home !== own, 'Making a routine changed the conversation shown');
      report.checks.home = true;

      stage = 'delivery';
      reply = await command({ type: 'ai_routine_run_now', id: made.id });
      check(reply.ok, 'Run now: ' + JSON.stringify(reply));
      state = await until('The run ended', async () => {
        const s = await ai();
        const item = s.routines.items.find(found => found.id === made.id);
        return item && item.history.length === 1 && item.history[0].status === 'completed' && !s.routines.running ? s : null;
      }, 40_000, 300);
      const runConversation = state.routines.items.find(found => found.id === made.id).history[0].conversation_id;
      check(runConversation && runConversation !== home && runConversation !== own, 'The conversation of the run: ' + runConversation);
      const expected = 'ROUTINE-RESULT ' + PROMPT;
      const runRows = await rowsOf(runConversation);
      check(textOf(runRows.filter(row => row.role === 'assistant').pop() || {}) === expected, 'Answer of the run: ' + JSON.stringify(runRows.filter(row => row.role === 'assistant').map(textOf)));
      // The home takes the result in a turn of its own.
      const homeRows = await until('The home answered', async () => {
        const rows = await rowsOf(home);
        const item = (await ai()).tasks.items.find(found => found.conversation_id === home);
        return rows.some(row => row.role === 'assistant' && textOf(row).startsWith('HOME-SAW')) && item && item.status === 'idle' ? rows : null;
      }, 40_000, 300);
      const notice = homeRows.find(row => row.kind === 'routine_notification');
      report.notice = notice;
      check(notice && notice.role === 'system-message' && notice.routine_notification && notice.routine_notification.routine_id === made.id
        && notice.routine_notification.name === NAME && notice.routine_notification.run_conversation_id === runConversation, 'The notification row: ' + JSON.stringify(notice));
      check(!JSON.stringify(notice).includes('ROUTINE-RESULT'), 'The notification row carries the result to the page: ' + JSON.stringify(notice));
      check(!homeRows.some(row => row.role === 'user'), 'The home got a message of the user: ' + JSON.stringify(homeRows.map(row => row.role)));
      const answer = textOf(homeRows.filter(row => row.role === 'assistant').pop());
      report.homeAnswer = answer;
      check(answer.startsWith('HOME-SAW') && answer.includes(expected), 'Answer of the home: ' + JSON.stringify(answer));
      state = await ai();
      check(state.routines.last_finished && state.routines.last_finished.routine_id === made.id && state.routines.last_finished.home_conversation_id === home
        && state.routines.last_finished.delivered === true, 'last_finished: ' + JSON.stringify(state.routines.last_finished));
      check(state.workspace.active_id === own, 'A run changed the conversation shown');
      // The turn of the home happened while the user was elsewhere: the home is unread.
      check(state.tasks.items.find(found => found.conversation_id === home).unread === true, 'The home is not unread: ' + JSON.stringify(state.tasks.items.find(found => found.conversation_id === home)));
      report.checks.delivery = true;

      stage = 'page';
      await go('routines');
      await until('Way to the home on the row', async () => (await texts('[data-role="routine-home-open"]')).join('') === '대화 열기', 20_000, 300);
      check(await press('[data-role="routine-home-open"]'), 'No "대화 열기"');
      await until('Conversation page', async () => String(await page.evaluate('location.href')).includes('conversation.html'), 15_000, 200);
      await until('The home is shown', async () => (await ai()).workspace.active_id === home, 10_000, 200);
      await until('Line of the result', async () => (await texts('[data-role="session-routine-result-text"]')).join('') === "루틴 '" + NAME + "'의 결과가 도착했습니다", 15_000, 200);
      check((await texts('[data-role="session-routine-run"]')).join('') === '실행 보기', 'No way to the run: ' + JSON.stringify(await texts('[data-role="session-routine-run"]')));
      check((await texts('[data-role="session-user"]')).length === 0, 'A bubble of the user in the home: ' + JSON.stringify(await texts('[data-role="session-user"]')));
      const shown = await page.evaluate('document.body.innerText');
      check(shown.includes('HOME-SAW') && !shown.includes('<routine_notification>'), 'What the home shows');
      await shot('routine-home');
      await until('Read after opening', async () => (await ai()).tasks.items.find(found => found.conversation_id === home).unread === false, 10_000, 200);
      check(await press('[data-role="session-routine-run"]'), 'The way to the run cannot be pressed');
      await until('The run is shown', async () => (await ai()).workspace.active_id === runConversation, 10_000, 200);
      report.checks.page = true;

      stage = 'archive and delete';
      reply = await command({ type: 'ai_archive_conversation', id: home, archived: true });
      check(reply.ok, 'Archive: ' + JSON.stringify(reply));
      reply = await command({ type: 'ai_routine_run_now', id: made.id });
      check(!reply.ok && String(reply.error).includes('보관'), 'Run now with an archived home: ' + JSON.stringify(reply));
      reply = await command({ type: 'ai_archive_conversation', id: home, archived: false });
      check(reply.ok, 'Unarchive: ' + JSON.stringify(reply));
      reply = await command({ type: 'ai_delete_conversation', id: home });
      check(reply.ok && reply.routines_deleted === 1, 'Delete the home: ' + JSON.stringify(reply));
      state = await ai();
      check(!state.routines.items.some(item => item.id === made.id), 'The routine outlived its home');
      check(state.workspace.conversations.some(item => item.id === runConversation), 'The conversation of the run went with the routine');
      report.checks.archiveAndDelete = true;
    });

    // ---- 2. a run that calls notify_parent ----
    await withApp(project, profile, evidence, 'routine-notify', async ({ ai, command, rowsOf, textOf }) => {
      stage = 'notify_parent';
      let reply = await command({ type: 'ai_routine_create', name: '점검', prompt: '서버 상태를 봐 줘', schedule: { kind: 'daily', time: farTime(), weekdays: null }, conversation: 'new', tool_mode: 'read' });
      check(reply.ok && reply.home_conversation_id, 'Create: ' + JSON.stringify(reply));
      const home = reply.home_conversation_id;
      const made = (await ai()).routines.items.find(item => item.name === '점검');
      reply = await command({ type: 'ai_routine_run_now', id: made.id });
      check(reply.ok, 'Run now: ' + JSON.stringify(reply));
      const state = await until('The run ended', async () => {
        const s = await ai();
        const item = s.routines.items.find(found => found.id === made.id);
        return item && item.history.length === 1 && item.history[0].status === 'completed' && !s.routines.running ? s : null;
      }, 40_000, 300);
      const runRows = await rowsOf(state.routines.items.find(found => found.id === made.id).history[0].conversation_id);
      const tools = runRows.filter(row => row.role === 'toolResult').map(row => [row.toolName, row.isError, textOf(row)]);
      report.notifyTool = tools;
      check(tools.length === 1 && tools[0][0] === 'notify_parent' && tools[0][1] === false, 'Tool results of the run: ' + JSON.stringify(tools));
      check(textOf(runRows.filter(row => row.role === 'assistant').pop()) === 'done quietly', 'Last answer of the run: ' + JSON.stringify(runRows.filter(row => row.role === 'assistant').map(textOf)));
      const homeRows = await until('The home answered', async () => {
        const rows = await rowsOf(home);
        const item = (await ai()).tasks.items.find(found => found.conversation_id === home);
        return rows.some(row => row.role === 'assistant' && textOf(row).startsWith('HOME-SAW')) && item && item.status === 'idle' ? rows : null;
      }, 40_000, 300);
      const answer = textOf(homeRows.filter(row => row.role === 'assistant').pop());
      report.notifyAnswer = answer;
      check(answer.includes('NOTIFIED 서버 상태를 봐 줘') && !answer.includes('done quietly'), 'Answer of the home: ' + JSON.stringify(answer));
      check(homeRows.filter(row => row.kind === 'routine_notification').length === 1, 'Notifications in the home: ' + homeRows.filter(row => row.kind === 'routine_notification').length);
      report.checks.notifyParent = true;
    });
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
  } finally {
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^routine-home-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  const project = path.resolve(__dirname, '..');
  const report = await run(project, process.argv.includes('--keep'), process.argv.includes('--only=project'));
  report.finishedAt = new Date().toISOString();
  const file = path.join(project, 'cef-host', EVIDENCE, 'routine-home-live-' + report.startedAt.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2));
  console.log((report.status === 'passed' ? 'PASSED' : 'FAILED') + ' routine-home'
    + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  process.exit(report.status === 'passed' ? 0 : 1);
})();
