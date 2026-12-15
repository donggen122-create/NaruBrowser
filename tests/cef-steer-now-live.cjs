'use strict';

// Account-free check, in the real application, that a steering message cuts the answer that is being written
// (docs/CEF_R9_SESSIONS.md 3, "즉시 끼어들기"). The debug bundle on a throw-away profile, fixture provider `slow`:
//   1. a slow answer is being streamed; a steering message is sent the way Ctrl+Enter sends it;
//   2. the model call is cut at once: the piece that was being written is not kept (no assistant row before the
//      message, nothing that says "stopped"), the message is a row of the same turn, and a new model call begins;
//   3. the run is then stopped, so the test does not wait for a whole slow answer; the page raised no error.
// Only DOM reads and commands over CDP; never real input, never a window brought to the front.
// Report: cef-host/r9-evidence/.
//
//   node tests/cef-steer-now-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const STATE_MS = 150;
const EVIDENCE = 'r9-evidence';
const STEER = '방향을 바꿔 주세요';

const q = selector => JSON.stringify(selector);
const textOf = row => (row.content || []).filter(p => p.type === 'text').map(p => p.text).join('\n');
const shape = rows => rows.map(row => row.role + (row.event ? ':' + row.event : ''));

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
  const profile = fs.mkdtempSync(path.join(root, 'steer-now-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-steer-now-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const port = await A.reservePort();
  const exe = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp };
  for (const name of ENV_NAMES) delete env[name];
  env.NARU_TEST_RT_FIXTURE = 'slow';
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
    const session = async () => (await ai()).session || null;
    const command = message => A.commandOf(page, message);
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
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
    const liveText = s => ((s && s.live && s.live.parts) || []).filter(p => p.type === 'text').map(p => p.text).join('');

    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, 300);
    const fresh = await command({ type: 'ai_new_conversation', project_id: null });
    check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));

    // ---- 1. a slow answer is being written ----
    stage = 'slow answer';
    await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
    await page.typeInto('[data-role="prompt"]', '천천히 길게 답해 주세요');
    await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
    await page.click('[data-role="send"]');
    const writing = await until('Answer being written', async () => { const s = await session(); return s && s.status === 'running' && liveText(s).length > 0 ? s : null; }, 30_000, STATE_MS);
    const id = writing.id;
    const firstStamp = writing.live.timestamp;
    report.pieceBeforeSteer = liveText(writing).slice(0, 80);

    // ---- 2. the steering message cuts it ----
    stage = 'steer';
    const sent = await command({ type: 'ai_send', provider: state.provider, model: state.model, prompt: STEER, steer: true, expected_turn_id: writing.open_turn_id });
    check(sent.ok, 'Steer: ' + JSON.stringify(sent).slice(0, 300));
    // A new model call begins without waiting for the slow answer to end: the message is a row, and the answer that
    // is being written is another one than before.
    const again = await until('New model call', async () => {
      const s = await session();
      if (!s || s.status !== 'running' || !s.live || s.live.timestamp === firstStamp) return null;
      const rows = await rowsOf(id);
      return rows.some(r => r.role === 'user' && textOf(r) === STEER) ? { s, rows } : null;
    }, 6_000, STATE_MS);
    const rows = again.rows;
    report.rowsAfterSteer = shape(rows);
    const steerAt = rows.findIndex(r => r.role === 'user' && textOf(r) === STEER);
    const before = rows.slice(0, steerAt);
    check(!before.some(r => r.role === 'assistant'), 'A piece of the cut answer was kept: ' + shape(before).join(' '));
    check(!rows.some(r => r.role === 'assistant' && r.stopReason === 'aborted'), 'The cut answer is marked as stopped: ' + shape(rows).join(' '));
    check(rows.filter(r => r.role === 'turn-lifecycle' && r.event === 'start').length === 1, 'The message began another turn: ' + shape(rows).join(' '));
    check(!rows.some(r => r.role === 'turn-lifecycle' && r.event === 'end'), 'The turn ended: ' + shape(rows).join(' '));
    check((again.s.steering || []).length === 0, 'The message still waits: ' + JSON.stringify(again.s.steering));
    report.checks.cutAtOnce = true;
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'steer-now.png'), png));

    // ---- 3. stop, so the test does not wait for a whole slow answer ----
    stage = 'stop';
    const stop = await command({ type: 'ai_cancel' });
    check(stop.ok, 'Cancel: ' + JSON.stringify(stop));
    await until('Interrupted', async () => { const s = await session(); return s && s.status === 'interrupted' ? s : null; }, 20_000, 200);
    const errors = await page.evaluate('window.__errors.slice()');
    check(errors.length === 0, 'The page raised errors: ' + JSON.stringify(errors));
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'steer-now-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^steer-now-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  const project = path.resolve(__dirname, '..');
  const report = await run(project, process.argv.includes('--keep'));
  report.finishedAt = new Date().toISOString();
  const file = path.join(project, 'cef-host', EVIDENCE, 'steer-now-live-' + report.startedAt.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2));
  console.log((report.status === 'passed' ? 'PASSED' : 'FAILED') + ' steer-now'
    + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  process.exit(report.status === 'passed' ? 0 : 1);
})();
