'use strict';

// Account-free check, in the real application, that a run which was going on when the app closed goes on at the
// next start (docs/CEF_R9_SESSIONS.md 5, R9-5). The debug bundle on one throw-away profile, fixture provider:
//   1. a run is started (fixture `slow`) and the app is closed the way a user closes it while the run goes on:
//      `session.json` still says `running`, nothing was added to the transcript;
//   2. the app is started again on the same profile (fixture `echo`): the run goes on by itself and ends, the
//      transcript has one `restarted` line in the turn that was open, the conversation shows
//      "앱을 다시 시작해 이어서 실행했습니다." once, the page raises no error;
//   3. with the setting turned off the same close leaves the session `interrupted` at the next start and nothing
//      is run.
// Only DOM reads and commands over CDP; never real input, never a window brought to the front.
// Report: cef-host/r9-evidence/.
//
//   node tests/cef-resume-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const STATE_MS = 300;
const EVIDENCE = 'r9-evidence';
const NOTE = '앱을 다시 시작해 이어서 실행했습니다.';

const q = selector => JSON.stringify(selector);

function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

// The session folder of a conversation, and what its files say.
function sessionDir(profile, id) {
  const sessions = path.join(profile, 'naru', 'ai', 'sessions');
  const name = fs.existsSync(sessions) ? fs.readdirSync(sessions).find(entry => entry.endsWith(id)) : null;
  return name ? path.join(sessions, name) : null;
}
const stored = dir => JSON.parse(fs.readFileSync(path.join(dir, 'session.json'), 'utf8'));
const linesOf = dir => fs.readFileSync(path.join(dir, 'messages.jsonl'), 'utf8').split('\n').filter(Boolean).map(line => JSON.parse(line));
const shape = rows => rows.map(row => row.role + (row.event ? ':' + row.event : ''));

// One run of the app on the profile. `work(app)` gets the page helpers; the app is closed afterwards as a user
// closes it (or by `work` itself, which then says so by returning 'closed').
async function withApp(project, profile, fixture, work) {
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
  const close = async () => {
    page?.close();
    page = null;
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    return record.exitCode;
  };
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
    const app = {
      page,
      ai: async () => (await A.stateOf(page)).ai,
      session: async () => (await A.stateOf(page)).ai.session || null,
      command: message => A.commandOf(page, message),
      visible: selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length'),
      texts: selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).map(e => e.innerText)'),
      errors: () => page.evaluate('window.__errors.slice()'),
      shot: (folder, name) => H.screenshot(page).then(png => fs.writeFileSync(path.join(folder, name + '.png'), png)),
      close,
    };
    await until('Provider and model', async () => { const s = await app.ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, STATE_MS);
    const outcome = await work(app);
    const code = outcome === 'closed' ? record.exitCode : await close();
    check(code === 0, 'The app did not exit normally: ' + code);
  } catch (error) {
    await close().catch(() => {});
    throw error;
  }
}

// Starts a slow run in a new conversation and returns its id once it is going on.
async function startSlowRun(app, prompt) {
  const fresh = await app.command({ type: 'ai_new_conversation', project_id: null });
  check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));
  await until('Composer ready', async () => await app.visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
  await app.page.typeInto('[data-role="prompt"]', prompt);
  await until('Send button', async () => await app.visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
  await app.page.click('[data-role="send"]');
  const running = await until('Run going on', async () => { const s = await app.session(); return s && s.status === 'running' ? s : null; }, 30_000, STATE_MS);
  return running.id;
}

async function run(project, keep) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'resume-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-resume-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  let stage = 'start';
  try {
    // ---- 1. a run is going on when the app closes ----
    stage = 'close during a run';
    let first;
    await withApp(project, profile, 'slow', async app => {
      check((await app.ai()).agent_settings.resume_after_restart === true, 'The setting is not on by default');
      first = await startSlowRun(app, '천천히 길게 답해 주세요');
      await app.close();
      return 'closed';
    });
    const dir = sessionDir(profile, first);
    check(dir, 'No session folder for ' + first);
    const left = stored(dir);
    check(left.status === 'running', 'After the close the session is not `running`: ' + left.status);
    const before = shape(linesOf(dir));
    check(!before.includes('turn-lifecycle:end') && !before.includes('assistant'), 'The close added rows: ' + before.join(' '));
    report.afterClose = { status: left.status, rows: before };
    report.checks.leftRunning = true;

    // ---- 2. the next start goes on with it ----
    stage = 'next start';
    await withApp(project, profile, 'echo', async app => {
      const done = await until('Resumed run ended', async () => { const s = await app.session(); return s && s.id === first && s.status === 'idle' ? s : null; }, 40_000, STATE_MS);
      check(done.id === first, 'Another session is shown');
      const rows = shape(linesOf(dir));
      report.afterResume = rows;
      check(rows.filter(r => r === 'turn-lifecycle:restarted').length === 1, 'Not exactly one restarted line: ' + rows.join(' '));
      check(rows[rows.length - 1] === 'turn-lifecycle:end', 'The turn was not ended: ' + rows.join(' '));
      check(rows.filter(r => r === 'turn-lifecycle:start').length === 1, 'A second turn was started: ' + rows.join(' '));
      check(rows.includes('assistant'), 'No answer was written: ' + rows.join(' '));
      check(stored(dir).resume_attempts === 0, 'The count of restarts was not reset: ' + stored(dir).resume_attempts);
      await until('Note in the conversation', async () => (await app.texts('[data-role="session-restarted"]')).length === 1, 15_000, 200);
      const note = await app.texts('[data-role="session-restarted"]');
      check(note[0].trim() === NOTE, 'The note says: ' + JSON.stringify(note));
      await app.shot(evidence, 'resume-after-restart');
      check((await app.errors()).length === 0, 'The page raised errors: ' + JSON.stringify(await app.errors()));
      report.checks.resumed = true;

      // ---- 3. the setting off ----
      stage = 'setting off';
      const off = await app.command({ type: 'ai_permission_settings_set', resume_after_restart: false });
      check(off.ok, 'Setting off: ' + JSON.stringify(off));
      check((await app.ai()).agent_settings.resume_after_restart === false, 'The state does not show the setting off');
    });
    let second;
    await withApp(project, profile, 'slow', async app => {
      second = await startSlowRun(app, '다시 천천히 답해 주세요');
      await app.close();
      return 'closed';
    });
    const dir2 = sessionDir(profile, second);
    check(dir2, 'No session folder for ' + second);
    report.settingOffAfterClose = stored(dir2).status;
    await withApp(project, profile, 'echo', async app => {
      const s = await until('Session shown', async () => { const now = await app.session(); return now && now.id === second ? now : null; }, 30_000, STATE_MS);
      check(s.status === 'interrupted', 'With the setting off the session is ' + s.status);
      const rows = shape(linesOf(dir2));
      check(!rows.includes('turn-lifecycle:restarted'), 'A restarted line with the setting off: ' + rows.join(' '));
      check((await app.texts('[data-role="session-restarted"]')).length === 0, 'A note is shown with the setting off');
      check((await app.errors()).length === 0, 'The page raised errors: ' + JSON.stringify(await app.errors()));
      report.checks.settingOff = true;
    });
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
  }
  if (report.status === 'passed' && !keep) {
    report.cleaned = removeOwn(root, profile, /^resume-live-[A-Za-z0-9]+$/);
    if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
  } else report.notes.push('Profile kept: ' + profile);
  return report;
}

(async () => {
  const project = path.resolve(__dirname, '..');
  const report = await run(project, process.argv.includes('--keep'));
  report.finishedAt = new Date().toISOString();
  const file = path.join(project, 'cef-host', EVIDENCE, 'resume-live-' + report.startedAt.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2));
  console.log((report.status === 'passed' ? 'PASSED' : 'FAILED') + ' resume'
    + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  process.exit(report.status === 'passed' ? 0 : 1);
})();
