'use strict';

// Account-free check, in the real application, of what a run of a routine knows (docs/CEF_R10_ROUTINES.md 2 and 3,
// R10-1): the debug bundle on a throw-away profile, fixture provider `echo`. A routine that runs once is made a little
// ahead; "run now" twice, then its own time comes. Each run is told about the runs before it (0, 1, 2), carries the
// memory file of the routine, which the core made with the name of the routine, and may write that folder although it
// is read-only. After its time the routine is "완료됨": no next run, nothing to pause. An interval of one minute is
// accepted. The page raises no error.
// Only DOM reads, clicks sent to the page and commands over CDP; never real input, never a window brought to the front.
// Report: cef-host/r10-evidence/.
//
//   node tests/cef-routine-context-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const EVIDENCE = 'r10-evidence';
const NAME = '아침 점검';
const PROMPT = 'ROUTINE-CONTEXT 오늘 할 일을 정리해 줘';

const q = selector => JSON.stringify(selector);
const pad = n => String(n).padStart(2, '0');
// "YYYY-MM-DDTHH:MM" of the local clock, as the routine form sends it.
const localMinute = ms => { const d = new Date(ms); return d.getFullYear() + '-' + pad(d.getMonth() + 1) + '-' + pad(d.getDate()) + 'T' + pad(d.getHours()) + ':' + pad(d.getMinutes()); };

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
  const profile = fs.mkdtempSync(path.join(root, 'routine-context-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-routine-context-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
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
    const answerOf = async id => {
      const reply = await command({ type: 'ai_session_rows', conversation_id: id, after: null, limit: 500 });
      check(reply.ok && Array.isArray(reply.rows), 'Rows: ' + JSON.stringify(reply).slice(0, 300));
      const last = reply.rows.filter(row => row.role === 'assistant').pop() || {};
      return (last.content || []).filter(part => part.type === 'text').map(part => part.text).join('\n');
    };
    const routineOf = async id => (await ai()).routines.items.find(item => item.id === id);
    // Waits until the routine has `count` runs and nothing runs, then gives the answer of the newest one.
    const afterRun = async (id, count, wait) => {
      const item = await until('Run ' + count, async () => {
        const s = await ai();
        const found = s.routines.items.find(r => r.id === id);
        return found && found.history.length === count && found.history[0].status === 'completed' && !s.routines.running ? found : null;
      }, wait, 400);
      return { item, answer: await answerOf(item.history[0].conversation_id) };
    };
    const routineLine = answer => (answer.split('\n').find(line => line.startsWith('- routine: ')) || '');

    stage = 'ready';
    await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, 300);

    // ---- an interval of one minute is accepted; it is removed before it can run ----
    stage = 'interval';
    let reply = await command({ type: 'ai_routine_create', name: '자주', prompt: 'x', schedule: { kind: 'interval', minutes: 1 }, conversation: 'new', tool_mode: 'off', notifications: false });
    check(reply.ok, 'A one-minute interval was refused: ' + JSON.stringify(reply));
    const often = (await ai()).routines.items.find(item => item.name === '자주');
    // Its own notice was turned off with the command (docs/CEF_R11_TASKS.md 2).
    check(often && often.schedule.minutes === 1 && often.completed === false && often.notifications === false, 'The interval routine: ' + JSON.stringify(often));
    reply = await command({ type: 'ai_routine_delete', id: often.id });
    check(reply.ok, 'Delete: ' + JSON.stringify(reply));
    reply = await command({ type: 'ai_routine_create', name: '너무 자주', prompt: 'x', schedule: { kind: 'interval', minutes: 0 }, conversation: 'new', tool_mode: 'off' });
    check(!reply.ok && String(reply.error).includes('1분에서 1,440분'), 'A zero interval: ' + JSON.stringify(reply));
    report.checks.interval = true;

    // ---- a routine that runs once, a little ahead ----
    stage = 'create';
    // The second minute from now: at least a minute away, so the two runs by hand come first.
    const at = (Math.floor(Date.now() / 60_000) + 2) * 60_000;
    reply = await command({ type: 'ai_routine_create', name: NAME, prompt: PROMPT, schedule: { kind: 'once', at: localMinute(at) }, conversation: 'new', tool_mode: 'read' });
    check(reply.ok, 'Create: ' + JSON.stringify(reply));
    const made = (await ai()).routines.items.find(item => item.name === NAME);
    check(made && made.completed === false && made.notifications === true && Math.abs(made.next_run_at_ms - at) < 1000, 'The routine: ' + JSON.stringify(made));
    const id = made.id;

    stage = 'first run';
    reply = await command({ type: 'ai_routine_run_now', id });
    check(reply.ok, 'Run now: ' + JSON.stringify(reply));
    const first = await afterRun(id, 1, 40_000);
    report.first = routineLine(first.answer);
    check(report.first === '- routine: ' + NAME + ', earlier results: 0, memory: yes', 'First run: ' + JSON.stringify(first.answer.slice(0, 600)));
    const tools = (first.answer.split('\n- tools: ')[1] || '').split('\n')[0].split(', ');
    check(tools.includes('write_file') && tools.includes('edit_file') && !tools.includes('ask_user_question'),
      'Tools of the run: ' + tools.join(', '));
    // The memory file the core made for the routine.
    const memory = path.join(profile, 'naru', 'ai', 'memory', 'routines', id, 'MEMORY.md');
    check(fs.existsSync(memory) && fs.readFileSync(memory, 'utf8').trim() === '# ' + NAME, 'Memory file: ' + (fs.existsSync(memory) ? JSON.stringify(fs.readFileSync(memory, 'utf8')) : 'missing'));
    const session = JSON.parse(fs.readFileSync(path.join(profile, 'naru', 'ai', 'sessions',
      fs.readdirSync(path.join(profile, 'naru', 'ai', 'sessions')).find(entry => entry.endsWith('_' + first.item.history[0].conversation_id)), 'session.json'), 'utf8'));
    check(session.routine_id === id && session.permission_mode === 'read-only', 'session.json of the run: ' + JSON.stringify({ routine: session.routine_id, mode: session.permission_mode }));
    report.checks.firstRun = true;

    stage = 'second run';
    reply = await command({ type: 'ai_routine_run_now', id });
    check(reply.ok, 'Run now again: ' + JSON.stringify(reply));
    const second = await afterRun(id, 2, 40_000);
    report.second = routineLine(second.answer);
    check(report.second === '- routine: ' + NAME + ', earlier results: 1, memory: yes', 'Second run: ' + JSON.stringify(second.answer.slice(0, 600)));
    check((await routineOf(id)).completed === false, 'Runs by hand finished the routine');
    report.checks.secondRun = true;

    // ---- its own time: the third run, after which it is finished ----
    stage = 'scheduled run';
    const third = await afterRun(id, 3, Math.max(60_000, at - Date.now() + 90_000));
    report.third = routineLine(third.answer);
    check(report.third === '- routine: ' + NAME + ', earlier results: 2, memory: yes', 'Third run: ' + JSON.stringify(third.answer.slice(0, 600)));
    check(third.item.completed === true && third.item.next_run_at_ms === null, 'After its time: ' + JSON.stringify({ completed: third.item.completed, next: third.item.next_run_at_ms }));
    report.checks.scheduledRun = true;

    // ---- the routines page ----
    stage = 'page';
    await page.evaluate('location.href = ' + JSON.stringify(A.CONVERSATION.replace('conversation.html', 'routines.html')) + '; null');
    await until('Routine row', async () => (await texts('[data-role="routine-completed"]')).join('') === '완료됨', 20_000, 300);
    check((await texts('[data-role="routine-next"]')).join('') === '다음 실행: 없음 (한 번 실행하고 끝났습니다)', 'Next run line: ' + JSON.stringify(await texts('[data-role="routine-next"]')));
    check((await texts('[data-role="routine-pause"]')).length === 0 && (await texts('[data-role="routine-run"]')).length === 1, 'Buttons of a finished routine');
    check(await press('[data-role="routine-history-toggle"]'), 'No history button');
    await until('History', async () => (await texts('[data-role="routine-history-status"]')).join('|') === '완료|완료|완료', 10_000, 200);
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'routine-completed.png'), png));
    report.checks.page = true;

    // ---- the tasks page: the runs of a routine are behind their switch (docs/CEF_R11_TASKS.md 3) ----
    stage = 'tasks';
    const runs = (await ai()).tasks.items.filter(item => item.routine === true);
    check(runs.length === 3 && runs.every(item => item.preview.startsWith('받은 요청을 그대로 적습니다.')), 'Task items of the runs: ' + JSON.stringify(runs).slice(0, 500));
    check((await ai()).routines.last_finished.notifications === true, 'last_finished does not say the notice of the routine: ' + JSON.stringify((await ai()).routines.last_finished));
    await page.evaluate('location.href = ' + JSON.stringify(A.CONVERSATION.replace('conversation.html', 'tasks.html')) + '; null');
    await until('Routine switch', async () => (await texts('[data-role="tasks-routines"]')).join('') === '루틴 실행', 20_000, 300);
    // Without the switch: the conversations that are not runs. Here those are the home conversations of the
    // routines (docs/CEF_R10_ROUTINES.md 6.1; the home of the routine that was deleted stayed as a conversation).
    const others = (await ai()).tasks.items.filter(item => item.routine !== true).map(item => item.title).sort();
    check(JSON.stringify((await texts('[data-role="task-open"]')).sort()) === JSON.stringify(others) && others.includes(NAME) && (await texts('[data-role="task-routine"]')).length === 0,
      'The list without the switch: ' + JSON.stringify(await texts('[data-role="task-open"]')) + ' vs ' + JSON.stringify(others));
    check(await press('[data-role="tasks-routines"]'), 'No routine switch');
    await until('Runs of the routine', async () => (await texts('[data-role="task-open"]')).join('|') === [NAME, NAME, NAME].join('|'), 10_000, 200);
    check((await texts('[data-role="task-routine"]')).join('|') === '루틴|루틴|루틴', 'Marks of the runs: ' + JSON.stringify(await texts('[data-role="task-routine"]')));
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'tasks-routine-runs.png'), png));
    report.checks.tasks = true;

    const errors = await page.evaluate('(window.__errors || []).slice()');
    check(errors.length === 0, 'The page raised errors: ' + JSON.stringify(errors));
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'routine-context-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^routine-context-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  const project = path.resolve(__dirname, '..');
  const report = await run(project, process.argv.includes('--keep'));
  report.finishedAt = new Date().toISOString();
  const file = path.join(project, 'cef-host', EVIDENCE, 'routine-context-live-' + report.startedAt.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2));
  console.log((report.status === 'passed' ? 'PASSED' : 'FAILED') + ' routine-context'
    + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  process.exit(report.status === 'passed' ? 0 : 1);
})();
