'use strict';

// Account-free check, in the real application, of the `notification` tool and of unread conversations
// (docs/CEF_R11_TASKS.md 3 and 5): the debug bundle on a throw-away profile, fixture provider `notify` (its run calls
// the tool and then repeats what the tool answered).
//   1. a run that ends while the user is on another page: the notice is made, the tool says it was shown, and the
//      conversation is unread in the list (a dot);
//   2. opening the conversation makes it read;
//   3. a run in the conversation the user looks at: the notice is skipped, the tool says why, and the conversation
//      stays read.
// The notice is a window of the app on its own desktop, never a Windows toast (helpers/cef-cdp.cjs, spawnApp).
// Only DOM reads, clicks sent to the page and commands over CDP; never real input, never a window brought to the front.
// Report: cef-host/r11-evidence/.
//
//   node tests/cef-notice-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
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
  const profile = fs.mkdtempSync(path.join(root, 'notice-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-notice-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const port = await A.reservePort();
  const exe = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp };
  for (const name of ENV_NAMES) delete env[name];
  env.NARU_TEST_RT_FIXTURE = 'notify';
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
    const count = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const press = selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0 && !e.disabled); if (!e) return false; e.click(); return true; })()');
    const notices = () => page.evaluate('new Promise(resolve => chrome.notifications.getAll(all => resolve(Object.keys(all || {}))))');
    const go = name => page.evaluate('location.href = ' + JSON.stringify(A.CONVERSATION.replace('conversation.html', name + '.html')) + '; null');
    const itemOf = async id => (await ai()).tasks.items.find(item => item.conversation_id === id);
    const answerOf = async id => {
      const reply = await command({ type: 'ai_session_rows', conversation_id: id, after: null, limit: 500 });
      check(reply.ok && Array.isArray(reply.rows), 'Rows: ' + JSON.stringify(reply).slice(0, 300));
      const last = reply.rows.filter(row => row.role === 'assistant').pop() || {};
      return (last.content || []).filter(part => part.type === 'text').map(part => part.text).join('\n');
    };
    const answers = async id => {
      const reply = await command({ type: 'ai_session_rows', conversation_id: id, after: null, limit: 500 });
      return reply.rows.filter(row => row.role === 'assistant' && (row.content || []).some(part => part.type === 'text' && part.text.trim())).length;
    };

    stage = 'ready';
    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, 300);
    const fresh = await command({ type: 'ai_new_conversation', project_id: null });
    check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));
    const id = (await until('New session', async () => { const s = await ai(); return s.session && s.session.last_row_id === null ? s : null; }, 10_000, 200)).workspace.active_id;

    // ---- 1. the user is on another page when the run asks for a notice ----
    stage = 'shown';
    await go('tasks');
    await until('Tasks page', async () => String(await page.evaluate('location.href')).includes('tasks.html') && await page.evaluate('document.readyState === "complete"'), 15_000, 200);
    let sent = await command({ type: 'ai_send', provider: state.provider, model: state.model, prompt: '끝나면 알려 줘' });
    check(sent.ok, 'Send: ' + JSON.stringify(sent).slice(0, 300));
    await until('Answered', async () => { const item = await itemOf(id); return item && item.status === 'idle' && await answers(id) === 1; }, 40_000, 300);
    const first = await answerOf(id);
    report.first = first;
    check(first.includes('Notification shown.'), 'The tool did not say the notice was shown: ' + JSON.stringify(first));
    const made = await notices();
    report.notices = made;
    check(made.some(key => key.startsWith('naru-agent-')), 'No notice of the agent: ' + JSON.stringify(made));
    check((await ai()).notice_request == null, 'The request is still in the state: ' + JSON.stringify((await ai()).notice_request));
    // The conversation changed while the user was elsewhere: unread, with a dot in the list.
    await until('Unread in the state', async () => (await itemOf(id)).unread === true, 10_000, 200);
    await until('Dot in the list', async () => await count('[data-role="task-unread"]') === 1, 10_000, 200);
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'tasks-unread.png'), png));
    report.checks.shown = true;

    // ---- 2. opening the conversation makes it read ----
    stage = 'read';
    check(await press('[data-role="task-open"]'), 'No row to open');
    await until('Conversation page', async () => String(await page.evaluate('location.href')).includes('conversation.html'), 15_000, 200);
    await until('Read', async () => (await itemOf(id)).unread === false, 10_000, 200);
    report.checks.read = true;

    // ---- 3. a run in the conversation the user looks at ----
    stage = 'skipped';
    await page.evaluate('new Promise(resolve => chrome.notifications.getAll(all => Promise.all(Object.keys(all || {}).map(key => new Promise(done => chrome.notifications.clear(key, done)))).then(resolve)))');
    sent = await command({ type: 'ai_send', provider: state.provider, model: state.model, prompt: '다시 알려 줘' });
    check(sent.ok, 'Send again: ' + JSON.stringify(sent).slice(0, 300));
    await until('Answered again', async () => { const item = await itemOf(id); return item && item.status === 'idle' && await answers(id) === 2; }, 40_000, 300);
    const second = await answerOf(id);
    report.second = second;
    check(second.includes('Notification skipped because') && second.includes('looking at this conversation'), 'The tool did not say why the notice was skipped: ' + JSON.stringify(second));
    check((await notices()).filter(key => key.startsWith('naru-agent-')).length === 0, 'A notice was made while the user looked: ' + JSON.stringify(await notices()));
    // What happens in front of the user is read: the page says so.
    await until('Still read', async () => (await itemOf(id)).unread === false, 10_000, 200);
    report.checks.skipped = true;

    const errors = await page.evaluate('(window.__errors || []).slice()');
    check(errors.length === 0, 'The page raised errors: ' + JSON.stringify(errors));
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'notice-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^notice-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  const project = path.resolve(__dirname, '..');
  const report = await run(project, process.argv.includes('--keep'));
  report.finishedAt = new Date().toISOString();
  const file = path.join(project, 'cef-host', EVIDENCE, 'notice-live-' + report.startedAt.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2));
  console.log((report.status === 'passed' ? 'PASSED' : 'FAILED') + ' notice'
    + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  process.exit(report.status === 'passed' ? 0 : 1);
})();
