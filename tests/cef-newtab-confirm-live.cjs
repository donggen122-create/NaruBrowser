'use strict';

// Account-free check, in the real application, of the card on the new tab page of a conversation that waits for a
// confirmation (docs/CEF_R11_TASKS.md 4, R11-3): the debug bundle on a throw-away profile, fixture provider
// `perm-confirm`. A message makes the agent ask for a confirmation; the new tab page shows the card with what is
// asked, "확인" on it lets the run go on to its answer, and the card is a plain card again. The page raises no error.
// Only DOM reads, clicks sent to the page and commands over CDP; never real input, never a window brought to the front.
// Report: cef-host/r11-evidence/.
//
//   node tests/cef-newtab-confirm-live.cjs [--keep]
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
  const profile = fs.mkdtempSync(path.join(root, 'newtab-confirm-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-newtab-confirm-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const port = await A.reservePort();
  const exe = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp };
  for (const name of ENV_NAMES) delete env[name];
  env.NARU_TEST_RT_FIXTURE = 'perm-confirm';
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

    // ---- a run that stops to ask for a confirmation ----
    stage = 'ask';
    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, 300);
    const fresh = await command({ type: 'ai_new_conversation', project_id: null });
    check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));
    // The agent asks before a final action only in a conversation set to "먼저 묻기".
    const made = (await until('New session', async () => { const s = await ai(); return s.session && s.session.last_row_id === null ? s : null; }, 10_000, 200)).workspace.active_id;
    const asked = await command({ type: 'ai_session_set', conversation_id: made, final_confirm: true });
    check(asked.ok, 'Final confirmation on: ' + JSON.stringify(asked));
    // The picture the fixture names with its request is an image of the session folder.
    const sessions = path.join(profile, 'naru', 'ai', 'sessions');
    const folder = fs.readdirSync(sessions).find(entry => entry.endsWith('_' + made));
    check(folder, 'No session folder for ' + made);
    fs.mkdirSync(path.join(sessions, folder, 'tmp'), { recursive: true });
    fs.writeFileSync(path.join(sessions, folder, 'tmp', 'r4-confirm.png'), await H.screenshot(page));
    const sent = await command({ type: 'ai_send', provider: state.provider, model: state.model, prompt: '메일을 보내 줘' });
    check(sent.ok, 'Send: ' + JSON.stringify(sent).slice(0, 300));
    const waiting = await until('Waiting for a confirmation', async () => {
      const s = await ai();
      const session = s.tasks.attention && s.tasks.attention.session;
      return session && session.kind === 'action-confirmation' ? s : null;
    }, 40_000, 300);
    const id = waiting.tasks.attention.session.conversation_id;
    report.attention = waiting.tasks.attention;
    check(waiting.tasks.items.find(item => item.conversation_id === id).status === 'suspended', 'The item of the conversation is not "suspended"');

    // ---- the card on the new tab page ----
    stage = 'card';
    await page.evaluate('location.href = ' + JSON.stringify(A.CONVERSATION.replace('conversation.html', 'newtab.html')) + '; null');
    await until('Waiting card', async () => (await texts('[data-role="recent-card"][data-waiting="action-confirmation"]')).length === 1, 20_000, 300);
    const ask = (await texts('[data-role="recent-ask"]')).join('');
    report.ask = ask;
    check(ask.length > 0 && ask === String(waiting.tasks.attention.text || ''), 'What the card asks: ' + JSON.stringify(ask) + ' vs ' + JSON.stringify(waiting.tasks.attention.text));
    check((await texts('[data-role="recent-open"]')).join('') === '메일을 보내 줘', 'Title on the card: ' + JSON.stringify(await texts('[data-role="recent-open"]')));
    check((await texts('[data-role="recent-confirm"]')).join('') === '확인' && (await texts('[data-role="recent-cancel"]')).join('') === '취소', 'Buttons of the card');
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'newtab-confirm-card.png'), png));
    report.checks.card = true;

    // ---- "확인" lets the run go on ----
    stage = 'confirm';
    // The card takes no "확인" for a moment after it appeared.
    await new Promise(resolve => setTimeout(resolve, 800));
    check(await press('[data-role="recent-confirm"]'), 'No "확인" button');
    await until('The run went on to its answer', async () => {
      const s = await ai();
      const item = s.tasks.items.find(found => found.conversation_id === id);
      return item && item.status === 'idle' && !(s.tasks.attention && s.tasks.attention.session);
    }, 40_000, 300);
    await until('A plain card again', async () => (await texts('[data-role="recent-card"][data-waiting]')).length === 0 && (await texts('[data-role="recent-card"]')).length === 1, 10_000, 200);
    check((await texts('[data-role="recent-status"]')).join('') === '완료', 'Status of the card: ' + JSON.stringify(await texts('[data-role="recent-status"]')));
    check((await texts('[data-role="start-message"]')).join('') === '', 'A message on the page: ' + JSON.stringify(await texts('[data-role="start-message"]')));
    report.checks.confirmed = true;

    const errors = await page.evaluate('(window.__errors || []).slice()');
    check(errors.length === 0, 'The page raised errors: ' + JSON.stringify(errors));
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'newtab-confirm-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^newtab-confirm-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  const project = path.resolve(__dirname, '..');
  const report = await run(project, process.argv.includes('--keep'));
  report.finishedAt = new Date().toISOString();
  const file = path.join(project, 'cef-host', EVIDENCE, 'newtab-confirm-live-' + report.startedAt.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2));
  console.log((report.status === 'passed' ? 'PASSED' : 'FAILED') + ' newtab-confirm'
    + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  process.exit(report.status === 'passed' ? 0 : 1);
})();
