'use strict';

// Account-free check of the message queue and of steering in the real application
// (docs/CEF_R9_SESSIONS.md, 3). One run of the debug bundle on a throw-away profile, scripted model
// `slow` (every answer takes long, so messages can wait behind it):
//   1. three messages are sent while an answer runs: they wait; each has "지금 보내기" and, because several
//      wait, a handle; the handle moves an item with the keyboard (ArrowDown), the stored queue follows;
//   2. "지금 보내기" takes one out of the queue (it is steered or already taken by the run);
//   3. a stop: the session is interrupted, the queue stays, the page says "중단해서 대기열이 멈췄습니다";
//      "이어서" sends everything that waited together (their user rows in order, the queue empty);
//   4. one more message waits, a stop, then a new message: the page asks "메시지를 보낼까요?"; "취소" sends
//      nothing and keeps the text; "메시지 보내기" sends it and keeps the queue; the model is told that the
//      message replaces the interrupted request (`interrupted_request` row);
//   5. once more with "대기열 비우기": the queue is empty afterwards;
//   6. the setting "끼워 넣기": a message sent during a run is steered instead of queued.
// The page must raise no error on the way. Only DOM reads, clicks and events sent to the page target over
// CDP; never real input, never a window brought to the front. Report and screenshots: cef-host/r9-evidence/.
//
//   node tests/cef-queue-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const STATE_MS = 400;
const EVIDENCE = 'r9-evidence';
const WAITING = ['첫째 대기 메시지', '둘째 대기 메시지', '셋째 대기 메시지'];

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
  const profile = fs.mkdtempSync(path.join(root, 'queue-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-queue-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const port = await A.reservePort();
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_RT_FIXTURE: 'slow', NARU_TEST_CHAT_FIXTURE: 'echo' };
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
    const session = async () => (await ai()).session || null;
    const command = message => A.commandOf(page, message);
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const texts = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).map(e => e.innerText)');
    const press = selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0 && !e.disabled); if (!e) return false; e.click(); return true; })()');
    const errors = () => page.evaluate('window.__errors.slice()');
    const shot = name => H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, name + '.png'), png));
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
    const type = async prompt => {
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
      await page.typeInto('[data-role="prompt"]', prompt);
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
    };
    const say = async prompt => { await type(prompt); await page.click('[data-role="send"]'); };
    const running = () => until('Run going on', async () => { const s = await session(); return s && s.status === 'running' ? s : null; }, 30_000, STATE_MS);
    const stop = async () => {
      const reply = await command({ type: 'ai_cancel' });
      check(reply.ok, 'Cancel: ' + JSON.stringify(reply));
      return until('Interrupted', async () => { const s = await session(); return s && s.status === 'interrupted' ? s : null; }, 20_000, 100);
    };
    const queuedTexts = async () => ((await session()).queued || []).map(item => item.text);

    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, STATE_MS);
    check(state.agent_settings && state.agent_settings.follow_up_behavior === 'queue', 'The setting does not start as "queue": ' + JSON.stringify(state.agent_settings));
    const fresh = await command({ type: 'ai_new_conversation', project_id: null });
    check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));

    // ---- 1. three messages wait; the handle moves one ----
    stage = 'queue';
    await say('천천히 길게 답해 주세요');
    const first = await running();
    const id = first.id;
    check(typeof first.open_turn_id === 'string' && first.open_turn_id.length > 0, 'No open turn id while a run goes on: ' + JSON.stringify(first.open_turn_id));
    for (const [index, message] of WAITING.entries()) {
      await say(message);
      await until('Queued ' + (index + 1), async () => (await queuedTexts()).length === index + 1, 15_000, STATE_MS);
    }
    await until('List on the page', async () => (await texts('[data-role="queued-text"]')).join('|') === WAITING.join('|'), 10_000, 200);
    check(await visible('[data-role="queued-send-now"]') === 3 && await visible('[data-role="queued-handle"]') === 3, 'Buttons of the list: send-now ' + await visible('[data-role="queued-send-now"]') + ', handles ' + await visible('[data-role="queued-handle"]'));
    await shot('r9-3-queue');
    // ArrowDown on the handle of the first item: it changes places with the second.
    check(await page.evaluate('(() => { const h = document.querySelector(\'[data-role="queued-item"] [data-role="queued-handle"]\'); if (!h) return false; h.focus(); '
      + 'h.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true })); return true; })()'), 'No handle on the first item');
    await until('Moved', async () => (await queuedTexts()).join('|') === [WAITING[1], WAITING[0], WAITING[2]].join('|'), 15_000, STATE_MS);
    await until('List after the move', async () => (await texts('[data-role="queued-text"]')).join('|') === [WAITING[1], WAITING[0], WAITING[2]].join('|'), 10_000, 200);
    report.checks.waitAndMove = true;

    // ---- 2. "지금 보내기" ----
    stage = 'send now';
    const third = (await session()).queued.find(item => item.text === WAITING[2]);
    check(await press('[data-role="queued-item"][data-timestamp="' + third.timestamp + '"] [data-role="queued-send-now"]'), 'No "지금 보내기" on the third message');
    await until('Out of the queue', async () => (await queuedTexts()).join('|') === [WAITING[1], WAITING[0]].join('|'), 15_000, STATE_MS);
    const afterNow = await session();
    const steeredOrSent = (afterNow.steering || []).some(item => item.text === WAITING[2]) || (await rowsOf(id)).some(r => r.role === 'user' && textOf(r) === WAITING[2]);
    check(steeredOrSent, 'The message that was sent now is neither steered nor in the rows');
    report.checks.sendNow = true;

    // ---- 3. a stop pauses the queue; "이어서" sends everything together ----
    stage = 'stop and resume';
    let stopped = await stop();
    check(stopped.queue_paused === true && stopped.queued.length === 2, 'After the stop: ' + JSON.stringify({ paused: stopped.queue_paused, queued: stopped.queued.length }));
    await until('Paused line', async () => ((await texts('[data-role="queued-paused-text"]'))[0] || '').includes('중단해서 대기열이 멈췄습니다'), 10_000, 200);
    await shot('r9-3-paused');
    const usersBefore = (await rowsOf(id)).filter(r => r.role === 'user').map(textOf);
    check(await press('[data-role="queued-resume"]'), 'No "이어서" button');
    await until('Everything sent together', async () => {
      const s = await session();
      if (!s || s.queued.length !== 0 || (s.steering || []).length !== 0) return false;
      const users = (await rowsOf(id)).filter(r => r.role === 'user').map(textOf);
      return [WAITING[2], WAITING[1], WAITING[0]].every(text => users.includes(text));
    }, 20_000, STATE_MS);
    const usersAfter = (await rowsOf(id)).filter(r => r.role === 'user').map(textOf);
    const added = usersAfter.slice(usersBefore.length);
    check(added.length >= 2 && added.indexOf(WAITING[1]) >= 0 && added.indexOf(WAITING[1]) < added.indexOf(WAITING[0]), 'Order of what was sent together: ' + JSON.stringify(added));
    report.sentTogether = added;
    report.checks.resume = true;

    // ---- 4. a new message to a stopped session with a waiting message: the question ----
    stage = 'dialog';
    await running();
    await say('넷째 대기 메시지');
    await until('One waits', async () => (await queuedTexts()).join('|') === '넷째 대기 메시지', 15_000, STATE_MS);
    stopped = await stop();
    check(stopped.queue_paused === true, 'The queue is not paused after the second stop');
    await type('중단 뒤에 보내는 새 메시지');
    await page.click('[data-role="send"]');
    await until('Question', async () => await visible('[data-role="queue-dialog"]') === 1, 10_000, 100);
    check(((await texts('[data-role="queue-dialog-text"]'))[0] || '').includes('1개'), 'The question: ' + JSON.stringify(await texts('[data-role="queue-dialog-text"]')));
    await shot('r9-3-dialog');
    check(await press('[data-role="queue-dialog-cancel"]'), 'No "취소" in the question');
    await until('Question closed', async () => await visible('[data-role="queue-dialog"]') === 0, 5_000, 100);
    check((await session()).status === 'interrupted' && await page.evaluate('document.querySelector(\'[data-role="prompt"]\').value') === '중단 뒤에 보내는 새 메시지', '"취소" sent the message or lost the text');
    await page.click('[data-role="send"]');
    await until('Question again', async () => await visible('[data-role="queue-dialog"]') === 1, 10_000, 100);
    check(await press('[data-role="queue-dialog-keep"]'), 'No "메시지 보내기" in the question');
    await running();
    check((await queuedTexts()).join('|') === '넷째 대기 메시지', '"메시지 보내기" changed the queue: ' + JSON.stringify(await queuedTexts()));
    const rows = await rowsOf(id);
    const at = rows.map(r => r.role === 'user' && textOf(r) === '중단 뒤에 보내는 새 메시지').lastIndexOf(true);
    const note = at >= 0 ? rows.slice(at + 1, at + 3).find(r => r.role === 'system-message' && r.kind === 'interrupted_request') : null;
    check(note && String(note.content).includes('<interrupted_request>'), 'No note about the interrupted request after the new message: ' + JSON.stringify(rows.slice(at, at + 3)).slice(0, 500));
    report.checks.dialogKeep = true;

    // ---- 5. "대기열 비우기" ----
    stage = 'clear';
    stopped = await stop();
    check(stopped.queue_paused === true && stopped.queued.length === 1, 'Before clearing: ' + JSON.stringify({ paused: stopped.queue_paused, queued: stopped.queued.length }));
    await type('대기열을 비우고 보내는 메시지');
    await page.click('[data-role="send"]');
    await until('Question once more', async () => await visible('[data-role="queue-dialog"]') === 1, 10_000, 100);
    check(await press('[data-role="queue-dialog-clear"]'), 'No "대기열 비우기" in the question');
    await running();
    await until('Queue empty', async () => (await queuedTexts()).length === 0, 10_000, STATE_MS);
    check((await rowsOf(id)).some(r => r.role === 'user' && textOf(r) === '대기열을 비우고 보내는 메시지') && !(await rowsOf(id)).some(r => r.role === 'user' && textOf(r) === '넷째 대기 메시지'), 'The cleared message was sent, or the new one was not');
    report.checks.dialogClear = true;

    // ---- 6. the setting "끼워 넣기" ----
    stage = 'setting';
    const set = await command({ type: 'ai_permission_settings_set', follow_up_behavior: 'steer' });
    check(set.ok && set.settings && set.settings.follow_up_behavior === 'steer', 'Setting: ' + JSON.stringify(set).slice(0, 300));
    await until('Setting in the state', async () => (await ai()).agent_settings.follow_up_behavior === 'steer', 10_000, STATE_MS);
    check((await session()).status === 'running', 'The run ended before the steering check');
    await say('설정대로 끼워 넣는 메시지');
    await until('Steered, not queued', async () => {
      const s = await session();
      return (s.queued || []).length === 0 && ((s.steering || []).some(item => item.text === '설정대로 끼워 넣는 메시지') || (await rowsOf(id)).some(r => r.role === 'user' && textOf(r) === '설정대로 끼워 넣는 메시지'));
    }, 15_000, STATE_MS);
    report.checks.steerBySetting = true;
    await stop();
    check((await errors()).length === 0, 'The page raised errors: ' + JSON.stringify(await errors()));
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'r9-3-queue-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^queue-live-[A-Za-z0-9]+$/);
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
  const file = path.join(dir, 'queue-live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' queue' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error instanceof CheckFailure ? error.message : error); process.exitCode = 1; });
