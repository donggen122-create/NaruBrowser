'use strict';

// Account-free check, in the real application, of a routine an agent makes in a conversation
// (docs/CEF_R10_ROUTINES.md 6.3, R10-4b): the debug bundle on a throw-away profile, fixture provider `routine-make`
// (its first answer calls `routine_update` to make a daily routine, then repeats what the tool answered; a routine
// run and a routine notification are answered as in `routine-home`).
//   1. in a guard conversation the tool asks first: the card says what will be made; nothing is made before the answer;
//   2. after "allow" the routine exists: it belongs to this conversation (its home), has the conversation's mode, and
//      the answer tells the next run; the routines page says it was made in a conversation;
//   3. its run delivers the result to this conversation, which answers in a turn of its own; the conversation of the
//      run stays out of the list of conversations;
//   4. a refusal makes nothing; a read-only conversation is refused without a question.
// Only DOM reads, clicks sent to the page and commands over CDP; never real input, never a window brought to the front.
// Report: cef-host/r10-evidence/.
//
//   node tests/cef-routine-make-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const EVIDENCE = 'r10-evidence';
const NAME = '아침 뉴스';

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
  const profile = fs.mkdtempSync(path.join(root, 'routine-make-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-routine-make-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const port = await A.reservePort();
  const exe = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp };
  for (const name of ENV_NAMES) delete env[name];
  env.NARU_TEST_RT_FIXTURE = 'routine-make';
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
    const go = name => page.evaluate('location.href = ' + JSON.stringify(A.CONVERSATION.replace('conversation.html', name + '.html')) + '; null');
    const rowsOf = async id => {
      const reply = await command({ type: 'ai_session_rows', conversation_id: id, after: null, limit: 500 });
      check(reply.ok && Array.isArray(reply.rows), 'Rows: ' + JSON.stringify(reply).slice(0, 300));
      return reply.rows;
    };
    const textOf = row => (row && row.content || []).filter(part => part.type === 'text').map(part => part.text).join('\n');
    const lastAnswer = async id => textOf((await rowsOf(id)).filter(row => row.role === 'assistant').pop());
    const idle = id => until('Idle: ' + id.slice(0, 8), async () => { const item = (await ai()).tasks.items.find(found => found.conversation_id === id); return item && item.status === 'idle'; }, 40_000, 300);
    const waitingOf = id => until('Asked: ' + id.slice(0, 8), async () => { const s = await ai(); const w = s.tasks.attention.session; return w && w.conversation_id === id && w.kind === 'approval' ? s.tasks.attention : null; }, 40_000, 300);
    const newConversation = async () => {
      const reply = await command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
      return (await until('New session', async () => { const s = await ai(); return s.session && s.session.last_row_id === null ? s : null; }, 10_000, 200)).workspace.active_id;
    };

    stage = 'ready';
    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, 300);
    const send = prompt => command({ type: 'ai_send', provider: state.provider, model: state.model, prompt });

    // ---- 1. the tool asks first ----
    stage = 'asked';
    const first = await newConversation();
    let reply = await send('매일 아침 뉴스를 정리해서 알려 줘');
    check(reply.ok, 'Send: ' + JSON.stringify(reply).slice(0, 300));
    const asked = await waitingOf(first);
    report.asked = asked.text;
    check(typeof asked.text === 'string' && asked.text.includes('루틴 만들기') && asked.text.includes(NAME), 'What the question says: ' + JSON.stringify(asked.text));
    check((await ai()).routines.items.length === 0, 'A routine was made before the answer');
    await until('Approval card', async () => await count('[data-role="approval-card"]') === 1, 15_000, 200);
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'routine-make-card.png'), png));
    report.checks.asked = true;

    // ---- 2. allowed: the routine belongs to this conversation ----
    stage = 'made';
    reply = await command({ type: 'ai_session_resolve', conversation_id: first, suspension_id: asked.session.suspension_id, response: { verdict: 'allow', always: false } });
    check(reply.ok, 'Allow: ' + JSON.stringify(reply));
    await idle(first);
    let now = await ai();
    const made = now.routines.items.find(item => item.name === NAME);
    report.made = made && { schedule: made.schedule, rule: made.rule, origin: made.origin, home: made.home_conversation_id, mode: made.permission_mode, next: made.next_run_at_ms };
    check(made && made.origin === 'conversation' && made.home_conversation_id === first && made.permission_mode === 'guard', 'The routine: ' + JSON.stringify(report.made));
    check(made.schedule.kind === 'daily' && made.schedule.time === '09:00' && new Date(made.next_run_at_ms).getHours() === 9 && made.next_run_at_ms > Date.now(), 'Its schedule: ' + JSON.stringify(report.made));
    check(!now.workspace.conversations.some(item => item.routine_home === made.id), 'A new home conversation was made for a routine of a conversation');
    const told = await lastAnswer(first);
    report.told = told;
    check(told.includes(NAME) && told.includes('next run'), 'What the agent was told: ' + JSON.stringify(told));
    await go('routines');
    await until('Routine row', async () => (await texts('[data-role="routine-origin"]')).join('') === '대화에서 만듦', 20_000, 300);
    report.checks.made = true;

    // ---- 3. its run delivers to this conversation ----
    stage = 'delivery';
    reply = await command({ type: 'ai_routine_run_now', id: made.id });
    check(reply.ok, 'Run now: ' + JSON.stringify(reply));
    now = await until('The run ended', async () => {
      const s = await ai();
      const item = s.routines.items.find(found => found.id === made.id);
      return item && item.history.length === 1 && item.history[0].status === 'completed' && !s.routines.running ? s : null;
    }, 40_000, 300);
    const runConversation = now.routines.items.find(found => found.id === made.id).history[0].conversation_id;
    await until('The conversation answered the result', async () => {
      const rows = await rowsOf(first);
      const item = (await ai()).tasks.items.find(found => found.conversation_id === first);
      return rows.some(row => row.kind === 'routine_notification') && rows.some(row => row.role === 'assistant' && textOf(row).startsWith('HOME-SAW')) && item && item.status === 'idle';
    }, 40_000, 300);
    const answer = await lastAnswer(first);
    report.answer = answer;
    check(answer.startsWith('HOME-SAW') && answer.includes('ROUTINE-RESULT'), 'Answer to the result: ' + JSON.stringify(answer));
    // The list of conversations: the run is not in it.
    reply = await command({ type: 'ai_select_conversation', id: first });
    check(reply.ok, 'Select: ' + JSON.stringify(reply));
    await go('conversation');
    now = await ai();
    const run = now.workspace.conversations.find(item => item.id === runConversation);
    check(run && run.routine_run === made.id, 'The conversation of the run in the state: ' + JSON.stringify(run));
    const listed = now.workspace.conversations.filter(item => !item.archived && !item.routine_run).length;
    await until('List of conversations', async () => (await page.evaluate('document.querySelectorAll(\'[data-role="conversation-list"] > li\').length')) === listed, 20_000, 300);
    await until('Line of the result', async () => (await texts('[data-role="session-routine-result-text"]')).length === 1, 15_000, 200);
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'routine-make-conversation.png'), png));
    report.checks.delivery = true;

    // ---- 4. a refusal makes nothing; read-only is refused without a question ----
    stage = 'refused';
    const second = await newConversation();
    reply = await send('다른 루틴도 만들어 줘');
    check(reply.ok, 'Send: ' + JSON.stringify(reply).slice(0, 300));
    const again = await waitingOf(second);
    reply = await command({ type: 'ai_session_resolve', conversation_id: second, suspension_id: again.session.suspension_id, response: { verdict: 'deny', always: false } });
    check(reply.ok, 'Deny: ' + JSON.stringify(reply));
    await idle(second);
    check((await ai()).routines.items.length === 1, 'A refused routine was made: ' + JSON.stringify((await ai()).routines.items.map(item => item.name)));
    const third = await newConversation();
    reply = await command({ type: 'ai_session_set', conversation_id: third, permission_mode: 'read-only' });
    check(reply.ok, 'Read-only: ' + JSON.stringify(reply));
    reply = await send('읽기 전용에서 루틴을 만들어 줘');
    check(reply.ok, 'Send: ' + JSON.stringify(reply).slice(0, 300));
    await idle(third);
    const refused = (await rowsOf(third)).filter(row => row.role === 'toolResult').map(row => [row.toolName, row.isError, textOf(row)]);
    report.readOnly = refused;
    check((await ai()).routines.items.length === 1 && !(await ai()).tasks.attention.session, 'A read-only conversation made a routine or asked: ' + JSON.stringify(refused));
    report.checks.refused = true;

    const errors = await page.evaluate('(window.__errors || []).slice()');
    check(errors.length === 0, 'The page raised errors: ' + JSON.stringify(errors));
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'routine-make-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^routine-make-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  const project = path.resolve(__dirname, '..');
  const report = await run(project, process.argv.includes('--keep'));
  report.finishedAt = new Date().toISOString();
  const file = path.join(project, 'cef-host', EVIDENCE, 'routine-make-live-' + report.startedAt.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2));
  console.log((report.status === 'passed' ? 'PASSED' : 'FAILED') + ' routine-make'
    + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  process.exit(report.status === 'passed' ? 0 : 1);
})();
