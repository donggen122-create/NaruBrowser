'use strict';

// Account-free check of response annotations in the real application (docs/CEF_R5_CONTEXT.md, 5.2).
// One run of the debug bundle on a throw-away profile, scripted model `echo`:
//   1. a first message is answered;
//   2. text of that answer is selected by script (a Range in the answer and a `selectionchange` event:
//      no real mouse) -> the "주석 달기" button shows; a selection inside the user's own bubble shows none;
//   3. the button opens the box with the selected text; a comment is typed; "추가" puts the chip
//      "답변 인용 · …" into the composer;
//   4. the next message carries the annotation: the stored rows hold the selected text and the comment as a
//      selection of kind `chat`, and the sent message shows the chip.
// The page must raise no error on the way. Only DOM reads, clicks and events sent to the page target over
// CDP; never real input, never a window brought to the front. Report and screenshots: cef-host/r5-evidence/.
//
//   node tests/cef-annotate-live.cjs [--keep]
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
const EVIDENCE = 'r5-evidence';
const COMMENT = '이 부분을 더 짧게 써 줘';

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
  const profile = fs.mkdtempSync(path.join(root, 'annotate-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-annotate-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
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
    const domClick = selector => page.evaluate('(() => { const e = document.querySelector(' + q(selector) + '); if (!e) return false; e.click(); return true; })()');
    const shown = selector => page.evaluate('(() => { const e = document.querySelector(' + q(selector) + '); return !!e && !e.hidden && e.getClientRects().length > 0; })()');
    const errors = () => page.evaluate('window.__errors.slice()');
    // Selects the whole text of the first element that matches, by script, and tells the page.
    const select = selector => page.evaluate('(() => { const e = document.querySelector(' + q(selector) + '); if (!e) return null; const range = document.createRange(); range.selectNodeContents(e); '
      + 'const selection = getSelection(); selection.removeAllRanges(); selection.addRange(range); document.dispatchEvent(new Event("selectionchange")); return selection.toString(); })()');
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
    const say = async prompt => {
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
      await page.typeInto('[data-role="prompt"]', prompt);
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
      await page.click('[data-role="send"]');
      return until('Answer to "' + prompt + '"', async () => {
        const s = await ai();
        if (!s.session || s.session.status !== 'idle' || s.session.suspension) return null;
        const rows = await rowsOf(s.session.id);
        const at = rows.map(r => r.role === 'user' && textOf(r).includes(prompt)).lastIndexOf(true);
        return at >= 0 && rows.slice(at + 1).some(r => r.role === 'assistant' && textOf(r).length > 0) ? { id: s.session.id, rows, at } : null;
      }, 60_000, STATE_MS);
    };

    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, STATE_MS);
    check(state.agent_settings, 'The new runtime is not on: no ai.agent_settings');
    const fresh = await command({ type: 'ai_new_conversation', project_id: null });
    check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));

    // ---- 1. an answer to annotate ----
    stage = 'first answer';
    await say('주석을 달 답을 하나 써 줘');
    await until('Answer on the page', async () => await visible('[data-role="session-answer-text"]') >= 1, 15_000, 200);

    // ---- 2. the button follows the selection ----
    stage = 'selection';
    check(!(await shown('[data-role="annotate-button"]')), 'The button shows without a selection');
    const own = await select('[data-role="session-user-text"]');
    check(own && own.length > 0, 'The user bubble could not be selected');
    await delay(400);
    check(!(await shown('[data-role="annotate-button"]')), 'The button shows for a selection in the user bubble');
    const selected = await select('[data-role="session-answer-text"]');
    check(selected && selected.trim().length > 0, 'The answer could not be selected');
    await until('Button', () => shown('[data-role="annotate-button"]'), 5_000, 100);
    check((await errors()).length === 0, 'The page raised errors: ' + JSON.stringify(await errors()));
    report.checks.buttonFollowsSelection = true;
    await delay(200);
    fs.writeFileSync(path.join(evidence, 'r5-8-annotate-button.png'), await H.screenshot(page));

    // ---- 3. the box and the chip ----
    stage = 'box';
    check(await domClick('[data-role="annotate-button"]'), 'No button to press');
    await until('Box', () => shown('[data-role="annotate-box"]'), 5_000, 100);
    const quote = (await texts('[data-role="annotate-quote"]'))[0] || '';
    const head = selected.replace(/\s+/g, ' ').trim().slice(0, 20);
    check(quote.replace(/\s+/g, ' ').includes(head), 'The box does not quote the selection: ' + JSON.stringify({ quote: quote.slice(0, 80), head }));
    await page.evaluate('(() => { const e = document.querySelector(\'[data-role="annotate-comment"]\'); e.value = ' + q(COMMENT) + '; e.dispatchEvent(new Event("input", { bubbles: true })); return true; })()');
    await delay(200);
    fs.writeFileSync(path.join(evidence, 'r5-8-annotate-box.png'), await H.screenshot(page));
    check(await domClick('[data-role="annotate-add"]'), 'No "추가" button');
    await until('Chip', async () => await visible('[data-role="attach-chip"][data-kind="annotation"]') === 1, 5_000, 100);
    check(!(await shown('[data-role="annotate-box"]')), 'The box stays open after "추가"');
    const chip = (await texts('[data-role="attach-chip"][data-kind="annotation"]'))[0] || '';
    check(chip.includes('답변 인용'), 'Chip text: ' + chip);
    report.chip = chip.slice(0, 80);
    report.checks.chipAdded = true;

    // ---- 4. the next message carries it ----
    stage = 'send';
    const sent = await say('그 부분을 고쳐 줘');
    // The annotation is an attachment of the message: a selection of kind `chat` with the text and the comment.
    const attached = sent.rows.slice(Math.max(0, sent.at - 2), sent.at + 1).flatMap(r => Array.isArray(r.attachments) ? r.attachments : []);
    const firstLine = selected.trim().split('\n')[0];
    const item = attached.find(a => a.type === 'selection' && a.sourceKind === 'chat');
    check(item && item.comment === COMMENT && typeof item.text === 'string' && item.text.includes(firstLine),
      'The rows of the message do not hold the annotation: ' + JSON.stringify(attached).slice(0, 600));
    await until('Chip of the sent message', async () => await visible('[data-role="session-chip"][data-source="chat"]') === 1, 10_000, 200);
    check((await texts('[data-role="session-chip"][data-source="chat"]'))[0].includes('답변 인용'), 'Sent chip text: ' + JSON.stringify(await texts('[data-role="session-chip"][data-source="chat"]')));
    check(await visible('[data-role="attach-chip"][data-kind="annotation"]') === 0, 'The chip stays in the composer after the send');
    report.answerExcerpt = sent.rows.filter(r => r.role === 'assistant').map(textOf).pop().slice(0, 500);
    report.modelSawComment = report.answerExcerpt.includes(COMMENT) || sent.rows.filter(r => r.role === 'assistant').map(textOf).pop().includes(COMMENT);
    check((await errors()).length === 0, 'The page raised errors: ' + JSON.stringify(await errors()));
    report.checks.sentWithMessage = true;
    await delay(300);
    fs.writeFileSync(path.join(evidence, 'r5-8-annotate-sent.png'), await H.screenshot(page));
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'r5-8-annotate-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^annotate-live-[A-Za-z0-9]+$/);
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
  const file = path.join(dir, 'annotate-live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' annotate' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + (report.modelSawComment === false ? ' (the echo answer does not show the comment)' : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error instanceof CheckFailure ? error.message : error); process.exitCode = 1; });
