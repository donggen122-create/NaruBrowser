'use strict';

// Account-free check of editing a user message in place (docs/CEF_R9_SESSIONS.md, 1), in the real
// application. One run of the debug bundle on a throw-away profile, scripted model `echo`:
//   1. three messages are sent and answered;
//   2. the second one is edited with the command: the reply names the new row, the revision and the two
//      turns that went; the rows before the turn are the same ids as before; the third message is gone;
//      the removed rows are in `.internal\edits\<ms>.jsonl` of the session folder; a new answer comes for
//      the new text; refusals (an assistant row, an empty text) change nothing;
//   3. the page: the conversation shows the new rows without a reload (the revision of the session view
//      changed); the first message is edited through its "고치기" button and editor; because turns follow
//      it the page asks first, and after the confirmation the conversation has one user bubble with the
//      new text and its answer.
// The page must raise no error on the way. Only DOM reads, clicks and events sent to the page target over
// CDP; never real input, never a window brought to the front. Report and screenshots: cef-host/r9-evidence/.
//
//   node tests/cef-edit-message-live.cjs [--keep]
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
const MESSAGES = ['첫째 질문입니다', '둘째 질문입니다', '셋째 질문입니다'];
const EDITED_SECOND = '둘째를 고친 질문입니다';
const EDITED_FIRST = '첫째를 화면에서 고친 질문입니다';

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
  const profile = fs.mkdtempSync(path.join(root, 'edit-message-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-edit-message-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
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
    const users = rows => rows.filter(r => r.role === 'user');
    // The session is idle and its last user message, `text`, has an answer.
    const answered = (id, text) => until('Answer to "' + text + '"', async () => {
      const s = await ai();
      if (!s.session || s.session.id !== id || s.session.status !== 'idle' || s.session.suspension) return null;
      const rows = await rowsOf(id);
      const at = rows.map(r => r.role === 'user' && textOf(r) === text).lastIndexOf(true);
      return at >= 0 && rows.slice(at + 1).some(r => r.role === 'assistant' && textOf(r).includes(text)) ? { rows, session: s.session } : null;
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

    // ---- 1. three messages ----
    stage = 'messages';
    await say(MESSAGES[0]);
    const id = (await until('Session', async () => { const s = await ai(); return s.session && s.session.id ? s.session : null; }, 20_000, STATE_MS)).id;
    let now = await answered(id, MESSAGES[0]);
    for (const text of MESSAGES.slice(1)) { await say(text); now = await answered(id, text); }
    const before = now.rows;
    check(users(before).length === 3 && (now.session.transcript_revision || 0) === 0, 'Before the edit: ' + users(before).length + ' user rows, revision ' + now.session.transcript_revision);
    await until('Three bubbles', async () => (await texts('[data-role="session-user-text"]')).length === 3, 15_000, 200);
    // The page is the one that was opened: what the test put into it is still there.
    await page.evaluate('window.__sameDocument = true; null');
    const samePage = () => page.evaluate('window.__sameDocument === true');

    // ---- 2. the second message is edited with the command ----
    stage = 'command';
    const second = users(before)[1];
    let reply = await command({ type: 'ai_session_edit_message', conversation_id: id, row_id: before.find(r => r.role === 'assistant').id, text: '안 됨' });
    check(reply.ok === false && reply.error === '사용자 메시지만 고칠 수 있습니다.', 'An assistant row: ' + JSON.stringify(reply));
    reply = await command({ type: 'ai_session_edit_message', conversation_id: id, row_id: second.id, text: '   ' });
    check(reply.ok === false && /비어 있습니다/.test(reply.error || ''), 'An empty text: ' + JSON.stringify(reply));
    check(JSON.stringify((await rowsOf(id)).map(r => r.id)) === JSON.stringify(before.map(r => r.id)), 'A refused edit changed the rows');
    reply = await command({ type: 'ai_session_edit_message', conversation_id: id, row_id: second.id, text: EDITED_SECOND });
    check(reply.ok === true && reply.transcript_revision === 1 && reply.removed_turns === 2 && Number.isInteger(reply.row_id), 'The edit: ' + JSON.stringify(reply));
    now = await answered(id, EDITED_SECOND);
    const after = now.rows;
    check(now.session.transcript_revision === 1, 'The revision of the session view: ' + now.session.transcript_revision);
    check(JSON.stringify(users(after).map(textOf)) === JSON.stringify([MESSAGES[0], EDITED_SECOND]), 'User rows after the edit: ' + JSON.stringify(users(after).map(textOf)));
    // The rows before the turn of the message are untouched (same ids, same content); the edited row follows.
    const starts = before.filter(r => r.role === 'turn-lifecycle' && r.event === 'start' && r.id < second.id);
    const turnStart = starts[starts.length - 1];
    check(turnStart, 'No start row of the second turn');
    const prefix = before.filter(r => r.id < turnStart.id);
    check(prefix.length > 0 && JSON.stringify(after.slice(0, prefix.length)) === JSON.stringify(prefix), 'The rows before the turn changed');
    check(after.some(r => r.id === reply.row_id && r.role === 'user' && textOf(r) === EDITED_SECOND), 'The edited row is not where the reply says');
    check(!JSON.stringify(after).includes(MESSAGES[2]), 'The third message is still in the rows');
    report.keptRows = prefix.length;
    // What was removed is kept in the session folder.
    const sessions = path.join(profile, 'naru', 'ai', 'sessions');
    const folder = fs.readdirSync(sessions).find(entry => entry.endsWith('_' + id));
    const edits = path.join(sessions, folder, '.internal', 'edits');
    const files = fs.existsSync(edits) ? fs.readdirSync(edits).filter(name => /^\d+\.jsonl$/.test(name)) : [];
    check(files.length === 1, 'Files of removed rows: ' + JSON.stringify(files));
    const removed = fs.readFileSync(path.join(edits, files[0]), 'utf8');
    check(removed.includes(MESSAGES[1]) && removed.includes(MESSAGES[2]) && !removed.includes(MESSAGES[0] + '"'), 'The kept file does not hold the removed turns');
    report.checks.editedByCommand = true;

    // ---- 3. the page ----
    stage = 'page';
    await until('Bubbles of the new revision', async () => JSON.stringify(await texts('[data-role="session-user-text"]')) === JSON.stringify([MESSAGES[0], EDITED_SECOND]), 20_000, 300);
    report.pageKeptAfterEdit = await samePage();
    check(report.pageKeptAfterEdit, 'The page was loaded again by the edit: the rows must change in place');
    check((await errors()).length === 0, 'The page raised errors: ' + JSON.stringify(await errors()));
    report.checks.pageFollowsTheRevision = true;

    // The first message is edited through its button and editor. A turn follows it, so the page asks first.
    stage = 'editor';
    const shown = selector => page.evaluate('(() => { const e = document.querySelector(' + q(selector) + '); return !!e && !e.hidden && e.getClientRects().length > 0; })()');
    const press = selector => page.evaluate('(() => { const e = document.querySelector(' + q(selector) + '); if (!e) return false; e.click(); return true; })()');
    check(await page.evaluate('document.querySelectorAll(\'[data-role="session-edit"]\').length') === 2, 'Edit buttons: ' + await page.evaluate('document.querySelectorAll(\'[data-role="session-edit"]\').length'));
    check(await press('[data-role="session-edit"]'), 'No edit button on the first bubble');
    await until('Editor', () => shown('[data-role="session-editor"]'), 5_000, 100);
    check(await page.evaluate('document.querySelector(\'[data-role="session-edit-text"]\').value') === MESSAGES[0], 'The editor does not start with the text of the message');
    await page.evaluate('(() => { const e = document.querySelector(\'[data-role="session-edit-text"]\'); e.value = ' + q(EDITED_FIRST) + '; e.dispatchEvent(new Event("input", { bubbles: true })); return true; })()');
    await delay(200);
    fs.writeFileSync(path.join(evidence, 'r9-1-editor.png'), await H.screenshot(page));
    check(await press('[data-role="session-edit-send"]'), 'No "보내기" in the editor');
    await until('Question', () => shown('[data-role="session-edit-confirm"]'), 5_000, 100);
    const question = (await texts('[data-role="session-edit-confirm-text"]'))[0] || '';
    check(/대화 1개가 지워집니다/.test(question), 'The question: ' + question);
    check(((await ai()).session.transcript_revision) === 1 && users(await rowsOf(id)).length === 2, 'The record changed before the confirmation');
    await delay(200);
    fs.writeFileSync(path.join(evidence, 'r9-1-confirm.png'), await H.screenshot(page));
    check(await press('[data-role="session-edit-confirm-send"]'), 'No "고쳐서 보내기"');
    now = await answered(id, EDITED_FIRST);
    check(now.session.transcript_revision === 2 && JSON.stringify(users(now.rows).map(textOf)) === JSON.stringify([EDITED_FIRST]), 'After the edit on the page: revision ' + now.session.transcript_revision + ', ' + JSON.stringify(users(now.rows).map(textOf)));
    await until('One bubble with the new text', async () => JSON.stringify(await texts('[data-role="session-user-text"]')) === JSON.stringify([EDITED_FIRST]), 20_000, 300);
    await until('Editor closed', async () => !(await shown('[data-role="session-editor"]')), 10_000, 200);
    await until('Answer to the new text', async () => (await texts('[data-role="session-answer-text"]')).some(text => text.includes(EDITED_FIRST)), 15_000, 300);
    check((await texts('[data-role="session-answer-text"]')).length === 1, 'Answers on the page: ' + (await texts('[data-role="session-answer-text"]')).length);
    check(fs.readdirSync(edits).filter(name => /^\d+\.jsonl$/.test(name)).length === 2, 'Files of removed rows after the second edit: ' + JSON.stringify(fs.readdirSync(edits)));
    check((await errors()).length === 0, 'The page raised errors: ' + JSON.stringify(await errors()));
    report.checks.editedOnThePage = true;
    await delay(300);
    fs.writeFileSync(path.join(evidence, 'r9-1-edited.png'), await H.screenshot(page));

    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'r9-1-edit-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^edit-message-live-[A-Za-z0-9]+$/);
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
  const file = path.join(dir, 'edit-message-live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' edit-message' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error instanceof CheckFailure ? error.message : error); process.exitCode = 1; });
