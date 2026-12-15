'use strict';

// Account-free check of the form of a custom MCP server in the settings page, in the real application.
// The unit tests of the form run on a fake DOM; the form used an array method on `element.children`,
// which a real element does not have, so every redraw of the form threw and the rest of the redraw (which
// fields show, the problem line, the state of "저장") never ran. This test opens the form, changes it and
// checks that the page raised no error and that the form follows what is typed:
//   - the field of the headers shows only for "headers", the advanced part only for "auto";
//   - an address that is not https names its problem and "저장" is off; a good one clears it.
// Nothing is saved and no server is contacted. Only DOM reads and events sent to the page target over CDP;
// never real input, never a window brought to the front. A JSON report goes to cef-host/c13-evidence/.
//
//   node tests/cef-mcp-form-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const SETTINGS = A.CONVERSATION.replace('conversation.html', 'settings.html');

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
  const profile = fs.mkdtempSync(path.join(root, 'mcp-form-live-'));
  const report = { test: 'cef-mcp-form-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const port = await A.reservePort();
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_RT_FIXTURE: 'echo', NARU_TEST_CHAT_FIXTURE: 'echo' };
  for (const name of ENV_NAMES) if (!['NARU_TEST_RT_FIXTURE', 'NARU_TEST_CHAT_FIXTURE'].includes(name)) delete env[name];
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(app), stdio: 'ignore', env });
  const record = { exited: false, exitCode: null };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  let page;
  let stage = 'start';
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, SETTINGS + '#mcp');
    page = (await H.attach(port, t => t.url.startsWith(SETTINGS), 'Settings page')).cdp;
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    await until('MCP section', () => page.evaluate('!!document.querySelector(\'[data-role="mcp-add"]\')'), 30_000, 300);
    await page.evaluate('window.__errors = []; window.addEventListener("error", e => window.__errors.push(String(e.message))); '
      + 'window.addEventListener("unhandledrejection", e => window.__errors.push("rejection: " + String(e.reason && e.reason.message || e.reason))); null');
    const errors = () => page.evaluate('window.__errors.slice()');
    const shown = selector => page.evaluate('(() => { const e = document.querySelector(' + q(selector) + '); return !!e && e.getClientRects().length > 0; })()');
    const set = (selector, value, event) => page.evaluate('(() => { const e = document.querySelector(' + q(selector) + '); e.value = ' + q(value) + '; e.dispatchEvent(new Event(' + q(event) + ', { bubbles: true })); return e.value; })()');
    const save = () => page.evaluate('document.querySelector(\'[data-role="mcp-form-save"]\').disabled');
    const problem = () => page.evaluate('(() => { const e = document.querySelector(\'[data-role="mcp-form-problem"]\'); return e && e.getClientRects().length > 0 ? e.textContent.trim() : ""; })()');

    stage = 'open';
    check(await page.evaluate('(() => { const b = document.querySelector(\'[data-role="mcp-add"]\'); b.click(); return true; })()'), 'No button to add a server');
    await until('Form', () => shown('[data-role="mcp-form-dialog"]'), 10_000, 200);
    await delay(300);
    check((await errors()).length === 0, 'The page raised errors when the form opened: ' + JSON.stringify(await errors()));
    report.checks.opensWithoutErrors = true;

    stage = 'fields';
    check(await page.evaluate('document.querySelector(\'[data-role="mcp-form-auth"]\').value') === 'auto', 'The form does not start with "auto"');
    check(!(await shown('[data-role="mcp-form-headers-field"]')), 'The field of the headers shows for "auto"');
    check(await shown('[data-role="mcp-form-advanced-field"]'), 'The advanced part does not show for "auto"');
    check(await set('[data-role="mcp-form-auth"]', 'headers', 'change') === 'headers', 'The form has no "headers" choice');
    await until('Field of the headers', () => shown('[data-role="mcp-form-headers-field"]'), 5_000, 200);
    check(!(await shown('[data-role="mcp-form-advanced-field"]')), 'The advanced part shows for "headers"');
    await set('[data-role="mcp-form-auth"]', 'auto', 'change');
    await until('Back to "auto"', async () => !(await shown('[data-role="mcp-form-headers-field"]')), 5_000, 200);
    report.checks.fieldsFollowTheChoice = true;

    stage = 'problem';
    await set('[data-role="mcp-form-name"]', 'formtest', 'input');
    await set('[data-role="mcp-form-url"]', 'http://mcp.example.com/mcp', 'input');
    await until('Problem named', async () => (await problem()) !== '' && await save() === true, 5_000, 200);
    report.problemText = await problem();
    await set('[data-role="mcp-form-url"]', 'https://mcp.example.com/mcp', 'input');
    await until('Problem gone', async () => (await problem()) === '' && await save() === false, 5_000, 200);
    report.checks.problemAndSave = true;
    check((await errors()).length === 0, 'The page raised errors while the form was used: ' + JSON.stringify(await errors()));
    report.checks.noErrors = true;

    // Nothing is saved.
    await page.evaluate('document.querySelector(\'[data-role="mcp-form-cancel"]\').click(); null');
    await until('Form closed', async () => !(await shown('[data-role="mcp-form-dialog"]')), 5_000, 200);
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^mcp-form-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', 'c13-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const report = await run(project, process.argv.includes('--keep'));
  const file = path.join(dir, 'mcp-form-live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' mcp-form' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error instanceof CheckFailure ? error.message : error); process.exitCode = 1; });
