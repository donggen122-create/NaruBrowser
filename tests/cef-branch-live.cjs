'use strict';

// Account-free check of branching a conversation from an answer (docs/CEF_R9_SESSIONS.md, 2), in the real
// application. One run of the debug bundle on a throw-away profile, scripted model `echo`:
//   1. two messages are sent and answered;
//   2. the "분기" button of the first answer makes a new conversation and shows it: the same title, the rows
//      of the original up to that answer with the same ids, then a `session-branch` row; one bubble on the
//      page and the line "<title>에서 분기"; the original has its rows unchanged;
//   3. a message in the branch is answered and the model was given the copied history; the original still
//      has two user messages;
//   4. the title in the branch line opens the original again; a row that is no answer is refused.
// The page must raise no error on the way. Only DOM reads, clicks and events sent to the page target over
// CDP; never real input, never a window brought to the front. Report and screenshots: cef-host/r9-evidence/.
//
//   node tests/cef-branch-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const STATE_MS = 500;
const EVIDENCE = 'r9-evidence';
const FIRST = '분기 시험의 첫째 질문';
const SECOND = '분기 시험의 둘째 질문';
const IN_BRANCH = '분기한 대화에서 묻는 질문';

const q = selector => JSON.stringify(selector);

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
  const profile = fs.mkdtempSync(path.join(root, 'branch-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-branch-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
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
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    // Page errors are collected in every document of this tab (the page may still be loading now).
    const collect = 'if (!window.__errors) { window.__errors = []; window.addEventListener("error", e => window.__errors.push(String(e.message))); '
      + 'window.addEventListener("unhandledrejection", e => window.__errors.push("rejection: " + String(e.reason && e.reason.message || e.reason))); }';
    await page.send('Page.addScriptToEvaluateOnNewDocument', { source: collect });
    await page.evaluate(collect + ' null');
    const ai = async () => (await A.stateOf(page)).ai;
    const command = message => A.commandOf(page, message);
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const texts = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).map(e => e.innerText)');
    const errors = () => page.evaluate('window.__errors.slice()');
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
    const users = rows => rows.filter(r => r.role === 'user').map(textOf);
    const answered = (id, text) => until('Answer to "' + text + '"', async () => {
      const s = await ai();
      if (!s.session || s.session.id !== id || s.session.status !== 'idle' || s.session.suspension) return null;
      const rows = await rowsOf(id);
      const at = rows.map(r => r.role === 'user' && textOf(r) === text).lastIndexOf(true);
      return at >= 0 && rows.slice(at + 1).some(r => r.role === 'assistant' && textOf(r).includes(text)) ? rows : null;
    }, 60_000, STATE_MS);
    const say = async prompt => {
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
      await page.typeInto('[data-role="prompt"]', prompt);
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
      await page.click('[data-role="send"]');
    };

    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, STATE_MS);
    check(state.agent_settings, 'The new runtime is not on: no ai.agent_settings');
    const fresh = await command({ type: 'ai_new_conversation', project_id: null });
    check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));

    // ---- 1. two messages ----
    stage = 'messages';
    await say(FIRST);
    const original = (await until('Session', async () => { const s = await ai(); return s.session && s.session.id ? s.session : null; }, 20_000, STATE_MS)).id;
    await answered(original, FIRST);
    await say(SECOND);
    const before = await answered(original, SECOND);
    const title = (await ai()).workspace.conversations.find(c => c.id === original).title;
    await until('Two answers with a branch button', async () => await page.evaluate('document.querySelectorAll(\'[data-role="session-branch"]\').length') === 2, 15_000, 200);

    // ---- 2. the branch of the first answer ----
    stage = 'branch';
    const firstAnswer = before.filter(r => r.role === 'assistant' && textOf(r).includes(FIRST)).pop();
    check(await page.evaluate('(() => { const b = document.querySelector(\'[data-role="session-branch"]\'); b.click(); return true; })()'), 'No branch button on the first answer');
    const branched = await until('The branch is shown', async () => {
      const s = await ai();
      return s.workspace.active_id && s.workspace.active_id !== original && s.session && s.session.id === s.workspace.active_id ? s : null;
    }, 30_000, STATE_MS);
    const branch = branched.workspace.active_id;
    const entry = branched.workspace.conversations.find(c => c.id === branch);
    check(entry && entry.title === title && entry.branched_from && entry.branched_from.id === original, 'The entry of the branch: ' + JSON.stringify(entry));
    const copied = await rowsOf(branch);
    const prefix = before.filter(r => r.id <= firstAnswer.id);
    check(JSON.stringify(copied.slice(0, prefix.length)) === JSON.stringify(prefix), 'The rows of the branch are not the rows of the original up to the answer');
    const rest = copied.slice(prefix.length);
    check(rest.length >= 1 && rest[rest.length - 1].role === 'session-branch' && rest[rest.length - 1].parentSession.id === original && rest[rest.length - 1].parentSession.title === title,
      'What follows the copied rows: ' + JSON.stringify(rest).slice(0, 400));
    check(rest.slice(0, -1).every(r => r.role === 'turn-lifecycle'), 'Rows between the copy and the branch row: ' + JSON.stringify(rest.slice(0, -1).map(r => r.role)));
    check(JSON.stringify(await rowsOf(original)) === JSON.stringify(before), 'The rows of the original changed');
    await until('One bubble in the branch', async () => JSON.stringify(await texts('[data-role="session-user-text"]')) === JSON.stringify([FIRST]), 20_000, 300);
    await until('Branch line', async () => ((await texts('[data-role="session-branch-line"]'))[0] || '').includes('에서 분기'), 10_000, 200);
    check(((await texts('[data-role="session-branched-from"]'))[0] || '') === title, 'The title in the branch line: ' + JSON.stringify(await texts('[data-role="session-branched-from"]')));
    report.checks.branched = true;
    await delay(300);
    fs.writeFileSync(path.join(evidence, 'r9-2-branch.png'), await H.screenshot(page));

    // ---- 3. the branch goes on by itself ----
    stage = 'continue';
    await say(IN_BRANCH);
    const after = await answered(branch, IN_BRANCH);
    check(JSON.stringify(users(after)) === JSON.stringify([FIRST, IN_BRANCH]), 'User messages of the branch: ' + JSON.stringify(users(after)));
    check(JSON.stringify(users(await rowsOf(original))) === JSON.stringify([FIRST, SECOND]), 'The original got the message of the branch');
    report.checks.branchContinues = true;

    // ---- 4. back to the original; a row that is no answer ----
    stage = 'back';
    check(await page.evaluate('(() => { const b = document.querySelector(\'button[data-role="session-branched-from"]\'); if (!b) return false; b.click(); return true; })()'), 'The title in the branch line is not a button');
    await until('The original is shown again', async () => { const s = await ai(); return s.workspace.active_id === original && s.session && s.session.id === original; }, 20_000, STATE_MS);
    await until('Two bubbles again', async () => JSON.stringify(await texts('[data-role="session-user-text"]')) === JSON.stringify([FIRST, SECOND]), 20_000, 300);
    const userRow = before.find(r => r.role === 'user');
    const refused = await command({ type: 'ai_session_branch', conversation_id: original, row_id: userRow.id });
    check(refused.ok === false && refused.error === '답변에서만 분기할 수 있습니다.', 'A user row: ' + JSON.stringify(refused));
    check((await ai()).workspace.conversations.length === 2, 'A refused branch made a conversation');
    check((await errors()).length === 0, 'The page raised errors: ' + JSON.stringify(await errors()));
    report.checks.backAndRefusal = true;
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'r9-2-branch-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^branch-live-[A-Za-z0-9]+$/);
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
  const file = path.join(dir, 'branch-live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' branch' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error instanceof CheckFailure ? error.message : error); process.exitCode = 1; });
