'use strict';

// Account-free check, in the real application, of routines with a permission mode (docs/CEF_R10_ROUTINES.md 5,
// R10-3): the debug bundle on a throw-away profile, fixture provider `perm-write` (its run writes two files into a
// folder outside what a session may write, then answers).
//   1. a routine in "가드": its run stops to ask, the routine is no longer running, its history says "확인 필요" and
//      names the conversation, the waiting session is the one the app announces, and the routines page shows it;
//      a message of the user in another conversation goes through meanwhile;
//   2. allowing lets the run go on: the same entry of the history becomes "완료", the files are there, and the
//      routine is the one that finished last;
//   3. a read-only routine with the same fixture asks nobody: its run ends by itself and nothing is written.
// Only DOM reads, clicks sent to the page and commands over CDP; never real input, never a window brought to the front.
// Report: cef-host/r10-evidence/.
//
//   node tests/cef-routine-permission-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const EVIDENCE = 'r10-evidence';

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

async function run(project, keep) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'routine-permission-live-'));
  const outside = fs.mkdtempSync(path.join(root, 'routine-permission-out-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-routine-permission-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const port = await A.reservePort();
  const exe = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp };
  for (const name of ENV_NAMES) delete env[name];
  env.NARU_TEST_RT_FIXTURE = 'perm-write';
  env.NARU_TEST_RT_FIXTURE_DIR = outside;
  env.NARU_TEST_CHAT_FIXTURE = 'echo';
  const child = H.spawnApp(exe, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(exe), stdio: 'ignore', env });
  const record = { exited: false, exitCode: null };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  let page;
  let stage = 'start';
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
    const texts = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).map(e => e.innerText.trim())');
    const press = selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0 && !e.disabled); if (!e) return false; e.click(); return true; })()');
    const routineOf = async id => (await ai()).routines.items.find(item => item.id === id);
    const written = () => fs.readdirSync(outside).sort();

    stage = 'ready';
    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, 300);
    const fresh = await command({ type: 'ai_new_conversation', project_id: null });
    check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));
    const own = (await until('A conversation of the user', async () => { const s = await ai(); return s.workspace.active_id ? s : null; }, 10_000, 200)).workspace.active_id;

    // ---- 1. a routine in "가드": its run stops to ask ----
    stage = 'waiting';
    let reply = await command({ type: 'ai_routine_create', name: '파일 정리', prompt: '밖에 있는 폴더에 파일 두 개를 써 주세요', schedule: { kind: 'daily', time: farTime(), weekdays: null },
      conversation: 'new', tool_mode: 'read', permission_mode: 'guard' });
    check(reply.ok, 'Create: ' + JSON.stringify(reply));
    const made = (await ai()).routines.items.find(item => item.name === '파일 정리');
    check(made && made.permission_mode === 'guard', 'The routine: ' + JSON.stringify(made));
    reply = await command({ type: 'ai_routine_run_now', id: made.id });
    check(reply.ok, 'Run now: ' + JSON.stringify(reply));
    const parked = await until('The run waits', async () => {
      const s = await ai();
      const item = s.routines.items.find(found => found.id === made.id);
      return item && item.history.length === 1 && item.history[0].status === 'waiting' && !s.routines.running ? s : null;
    }, 40_000, 300);
    const entry = parked.routines.items.find(found => found.id === made.id).history[0];
    const runConversation = entry.conversation_id;
    check(runConversation && runConversation !== own, 'The waiting entry names no conversation of its own: ' + JSON.stringify(entry));
    const attention = parked.tasks.attention;
    report.attention = attention;
    check(attention.approval === true && attention.session && attention.session.conversation_id === runConversation && attention.session.kind === 'approval',
      'The waiting session the app announces: ' + JSON.stringify(attention));
    check(written().length === 0, 'A file was written before the approval: ' + JSON.stringify(written()));
    check(!(parked.routines.last_finished && parked.routines.last_finished.routine_id === made.id), 'A parked run counts as finished: ' + JSON.stringify(parked.routines.last_finished));
    // The user is not held up by a run that waits.
    reply = await command({ type: 'ai_send', provider: state.provider, model: state.model, prompt: '내 대화의 메시지' });
    check(reply.ok && reply.queued !== true, 'A send of the user while a run waits: ' + JSON.stringify(reply).slice(0, 300));
    // The routines page says so.
    await page.evaluate('location.href = ' + JSON.stringify(A.CONVERSATION.replace('conversation.html', 'routines.html')) + '; null');
    await until('Waiting mark on the row', async () => (await texts('[data-role="routine-waiting"]')).join('') === '확인 필요', 20_000, 300);
    check((await texts('[data-role="routine-meta"]')).join('').includes('권한 가드'), 'Row of the routine: ' + JSON.stringify(await texts('[data-role="routine-meta"]')));
    check(await press('[data-role="routine-history-toggle"]'), 'No history button');
    await until('History says waiting', async () => (await texts('[data-role="routine-history-status"]')).join('|') === '확인 필요', 10_000, 200);
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'routine-waiting.png'), png));
    report.checks.waiting = true;

    // ---- 2. allowing lets the run go on; the same entry becomes final ----
    stage = 'allowed';
    reply = await command({ type: 'ai_session_resolve', conversation_id: runConversation, suspension_id: attention.session.suspension_id, response: { verdict: 'allow', always: true } });
    check(reply.ok, 'Allow: ' + JSON.stringify(reply));
    const ended = await until('The run ended', async () => {
      const s = await ai();
      const item = s.routines.items.find(found => found.id === made.id);
      return item && item.history.length === 1 && item.history[0].status === 'completed' ? s : null;
    }, 40_000, 300);
    const final = ended.routines.items.find(found => found.id === made.id).history[0];
    check(final.conversation_id === runConversation, 'The final entry is another one: ' + JSON.stringify(final));
    check(ended.routines.last_finished && ended.routines.last_finished.routine_id === made.id && ended.routines.last_finished.status === 'completed',
      'last_finished: ' + JSON.stringify(ended.routines.last_finished));
    report.written = written();
    check(written().length === 2, 'Files after the approval: ' + JSON.stringify(written()));
    await until('History says done', async () => (await texts('[data-role="routine-history-status"]')).join('|') === '완료' && (await texts('[data-role="routine-waiting"]')).length === 0, 10_000, 200);
    report.checks.allowed = true;

    // ---- 3. a read-only routine asks nobody ----
    stage = 'read-only';
    reply = await command({ type: 'ai_routine_create', name: '읽기만', prompt: '밖에 있는 폴더에 파일 두 개를 써 주세요', schedule: { kind: 'daily', time: farTime(), weekdays: null },
      conversation: 'new', tool_mode: 'read' });
    check(reply.ok, 'Create read-only: ' + JSON.stringify(reply));
    const plain = (await ai()).routines.items.find(item => item.name === '읽기만');
    check(plain && plain.permission_mode === 'read-only', 'The read-only routine: ' + JSON.stringify(plain));
    reply = await command({ type: 'ai_routine_run_now', id: plain.id });
    check(reply.ok, 'Run now (read-only): ' + JSON.stringify(reply));
    const done = await until('The read-only run ended by itself', async () => {
      const item = await routineOf(plain.id);
      return item && item.history.length === 1 && item.history[0].status !== 'waiting' && item.history[0].status !== 'running' && !(await ai()).routines.running ? item : null;
    }, 40_000, 300);
    report.readOnly = done.history[0].status;
    // (The conversation of the user waits by now: the fixture asked there too. The run of the routine does not.)
    const waitingNow = (await ai()).tasks.attention.session;
    check(!waitingNow || waitingNow.conversation_id !== done.history[0].conversation_id, 'A read-only run waits for the user: ' + JSON.stringify((await ai()).tasks.attention));
    check((await ai()).tasks.items.find(item => item.conversation_id === done.history[0].conversation_id).status !== 'suspended', 'The session of the read-only run is suspended');
    check(written().length === 2, 'A read-only run wrote a file: ' + JSON.stringify(written()));
    report.checks.readOnly = true;

    const errors = await page.evaluate('(window.__errors || []).slice()');
    check(errors.length === 0, 'The page raised errors: ' + JSON.stringify(errors));
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'routine-permission-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^routine-permission-live-[A-Za-z0-9]+$/) && removeOwn(root, outside, /^routine-permission-out-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test folders could not be removed: ' + profile + ', ' + outside);
    } else report.notes.push('Folders kept: ' + profile + ', ' + outside);
  }
  return report;
}

(async () => {
  const project = path.resolve(__dirname, '..');
  const report = await run(project, process.argv.includes('--keep'));
  report.finishedAt = new Date().toISOString();
  const file = path.join(project, 'cef-host', EVIDENCE, 'routine-permission-live-' + report.startedAt.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2));
  console.log((report.status === 'passed' ? 'PASSED' : 'FAILED') + ' routine-permission'
    + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  process.exit(report.status === 'passed' ? 0 : 1);
})();
