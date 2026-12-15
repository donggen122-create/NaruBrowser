'use strict';
// The new agent runtime is the default (docs/CEF_CUTOVER.md, T7). This test drives the old structure,
// so the app it starts is told to use it.
if (require.main === module) process.env.NARU_AGENT_LEGACY = '1'; // not when another test loads this file for its helpers

// Account-free checks of the message queue (C10) and routines (C9).
//
//   queue     NARU_TEST_CHAT_FIXTURE=slow: two messages sent while an answer
//             streams are queued and answered in order; a cancelled answer
//             pauses the queue, resume sends the rest.
//   routine   a daily routine a few minutes ahead is saved, the app is closed
//             and started again with the core clock moved past that time
//             (NARU_TEST_CLOCK_OFFSET_MS, debug only): the missed run is
//             caught up exactly once, in its own conversation, without
//             changing the conversation the user had open. 지금 실행 too.
//
//   node tests/cef-queue-routines-live.cjs [--only queue,routine] [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;

function startApp(project, profile, port, env) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  const childEnv = { ...process.env, TEMP: temp, TMP: temp, ...env };
  delete childEnv.NARU_TEST_AGENT_FIXTURE;
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(app), stdio: 'ignore', env: childEnv });
  const record = { child, port, exited: false };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  return record;
}

async function launch(project, profile, env) {
  const port = await A.reservePort();
  const record = startApp(project, profile, port, env);
  await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
    { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
  const before = new Set((await H.listTargets(port)).map(t => t.id));
  await H.openTab(port, A.CONVERSATION);
  const page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION) && !before.has(t.id), 'Conversation page')).cdp;
  await until('Conversation page ready', () => page.evaluate('document.readyState==="complete"'), 20_000);
  await until('Fixture provider ready', async () => {
    const ai = (await A.stateOf(page)).ai;
    return ai.provider && ai.model && ai.queue && ai.routines;
  }, 30_000);
  return { record, page };
}

async function close(session) {
  session?.page?.close();
  const record = session?.record;
  if (!record || record.exited) return true;
  await H.browserClose(record.port).catch(() => {});
  await until('Browser exit', () => record.exited, 50_000);
  return record.exitCode === 0;
}

const ai = async page => (await A.stateOf(page)).ai;
const send = async (page, prompt) => {
  const state = await ai(page);
  return A.commandOf(page, { type: 'ai_send', provider: state.provider, model: state.model, prompt });
};

async function queueCase(project, profile, report) {
  const session = await launch(project, profile, { NARU_TEST_CHAT_FIXTURE: 'slow' });
  try {
    const { page } = session;
    let reply = await send(page, 'Q1-첫째 질문입니다 조금 깁니다');
    check(reply.ok && reply.queued === false, 'First send: ' + JSON.stringify(reply));
    await until('First answer streaming', async () => (await ai(page)).running === true, 10_000);
    reply = await send(page, 'Q2-둘째');
    check(reply.ok && reply.queued === true, 'Second send was not queued: ' + JSON.stringify(reply));
    reply = await send(page, 'Q3-셋째');
    check(reply.ok && reply.queued === true, 'Third send was not queued');
    let state = await ai(page);
    check(state.queue.items.length === 2 && state.queue.items.map(i => i.prompt).join('|') === 'Q2-둘째|Q3-셋째', 'Queue: ' + JSON.stringify(state.queue.items));
    await until('Queue list shown', () => page.evaluate('!!document.querySelector("[data-role=queue]") && !document.querySelector("[data-role=queue]").hidden'), 5_000);
    report.checks.queuedTwo = true;
    state = await until('All three answered in order', async () => {
      const s = await ai(page);
      const answers = s.messages.filter(m => m.role === 'assistant' && m.status === 'complete').map(m => m.text);
      return answers.length === 3 && s.queue.items.length === 0 && !s.running && s;
    }, 90_000);
    const answers = state.messages.filter(m => m.role === 'assistant').map(m => m.text);
    check(answers[0].startsWith('Q1') && answers[1].startsWith('Q2') && answers[2].startsWith('Q3'), 'Order: ' + answers.map(a => a.slice(0, 3)));
    const users = state.messages.filter(m => m.role === 'user');
    check(!users[0].queued && users[1].queued === true && users[2].queued === true, 'queued marks: ' + users.map(u => u.queued));
    report.checks.answeredInOrder = true;

    // A cancelled answer pauses the queue; resume sends the rest.
    reply = await send(page, 'Q4-취소될 질문입니다 조금 깁니다');
    await until('Fourth streaming', async () => (await ai(page)).running === true, 10_000);
    reply = await send(page, 'Q5-다섯째');
    check(reply.queued === true, 'Fifth not queued');
    await A.commandOf(page, { type: 'ai_cancel' });
    state = await until('Queue paused after cancel', async () => { const s = await ai(page); return s.queue.paused && !s.running && s; }, 20_000);
    check(state.queue.items.length === 1 && state.queue.reason, 'Paused queue: ' + JSON.stringify(state.queue));
    await until('Paused banner', () => page.evaluate('!document.querySelector("[data-role=queue-paused]").hidden'), 5_000);
    reply = await A.commandOf(page, { type: 'ai_queue_resume' });
    check(reply.ok, 'Resume: ' + JSON.stringify(reply));
    await until('Fifth answered after resume', async () => {
      const s = await ai(page);
      return s.queue.items.length === 0 && !s.queue.paused && s.messages.filter(m => m.role === 'assistant').at(-1)?.text?.startsWith('Q5')
        && s.messages.filter(m => m.role === 'assistant').at(-1).status === 'complete';
    }, 60_000);
    report.checks.pauseAndResume = true;
  } finally {
    report.checks.normalExit = await close(session);
  }
}

function localHHMM(ms) {
  const d = new Date(ms);
  return String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0');
}

async function routineCase(project, profile, report) {
  // First run: create the routine a few minutes ahead and note the open conversation.
  let session = await launch(project, profile, { NARU_TEST_CHAT_FIXTURE: 'echo' });
  let routineId, userConversation, runNowConversation;
  const at = Date.now() + 4 * 60_000;
  try {
    const { page } = session;
    let reply = await send(page, '사용자 대화 첫 메시지');
    check(reply.ok, 'User message: ' + JSON.stringify(reply));
    await until('User answer', async () => { const s = await ai(page); return !s.running && s.messages.some(m => m.role === 'assistant' && m.status === 'complete'); }, 30_000);
    userConversation = (await ai(page)).workspace.active_id;
    reply = await A.commandOf(page, { type: 'ai_routine_create', name: '아침 점검', prompt: 'ROUTINE-PROMPT 오늘 할 일', schedule: { kind: 'daily', time: localHHMM(at), weekdays: null },
      conversation: 'new', tool_mode: 'off' });
    check(reply.ok, 'Create: ' + JSON.stringify(reply));
    let state = await ai(page);
    const routine = state.routines.items[0];
    routineId = routine.id;
    check(routine.next_run_at_ms && Math.abs(routine.next_run_at_ms - at) < 61_000, 'Next run ' + routine.next_run_at_ms + ' vs ' + at);
    report.checks.created = { next: new Date(routine.next_run_at_ms).toISOString(), timezone: state.routines.timezone };

    // 지금 실행: answers in its own conversation; the user's conversation stays open.
    reply = await A.commandOf(page, { type: 'ai_routine_run_now', id: routineId });
    check(reply.ok, 'Run now: ' + JSON.stringify(reply));
    state = await until('Run-now finished', async () => {
      const s = await ai(page);
      const last = s.routines.items[0].history[0];
      return last && last.status === 'completed' && s;
    }, 40_000);
    runNowConversation = state.routines.items[0].history[0].conversation_id;
    check(state.workspace.active_id === userConversation, 'Run now changed the open conversation');
    check(runNowConversation && runNowConversation !== userConversation, 'Run now did not use its own conversation');
    check(state.routines.last_finished?.routine_id === routineId, 'last_finished not set');
    report.checks.runNow = true;
  } finally {
    report.checks.firstExit = await close(session);
  }

  // Second run: the core clock is 6 minutes ahead, past the scheduled time -> one catch-up run.
  session = await launch(project, profile, { NARU_TEST_CHAT_FIXTURE: 'echo', NARU_TEST_CLOCK_OFFSET_MS: String(6 * 60_000) });
  try {
    const { page } = session;
    const state = await until('Missed run caught up', async () => {
      const s = await ai(page);
      const item = s.routines.items.find(r => r.id === routineId);
      return item && item.history.length === 2 && item.history[0].status === 'completed' && !s.routines.running && s;
    }, 90_000);
    const item = state.routines.items.find(r => r.id === routineId);
    check(item.next_run_at_ms > Date.now() + 6 * 60_000 + 20 * 3600_000, 'Next run not tomorrow: ' + new Date(item.next_run_at_ms).toISOString());
    await delay(5000);
    const again = (await ai(page)).routines.items.find(r => r.id === routineId);
    check(again.history.length === 2, 'The missed run ran more than once');
    const conversation = item.history[0].conversation_id;
    check(conversation && conversation !== userConversation && conversation !== runNowConversation, 'Catch-up conversation');
    report.checks.caughtUpOnce = true;
    // The routine's message carries its mark; the answer echoes its prompt.
    const reply = await A.commandOf(page, { type: 'ai_select_conversation', id: conversation });
    check(reply.ok, 'Select routine conversation: ' + JSON.stringify(reply));
    const s = await ai(page);
    const user = s.messages.find(m => m.role === 'user');
    check(user?.routine?.id === routineId && s.messages.some(m => m.role === 'assistant' && m.text.includes('ROUTINE-PROMPT')), 'Routine message: ' + JSON.stringify(user));
    await until('루틴 mark shown', () => page.evaluate('document.body.innerText.includes("루틴: 아침 점검")'), 5_000);
    report.checks.routineMessage = true;
  } finally {
    report.checks.secondExit = await close(session);
  }
}

async function main() {
  const args = process.argv.slice(2);
  const onlyIndex = args.indexOf('--only');
  const only = onlyIndex >= 0 ? (args[onlyIndex + 1] || '').split(',') : ['queue', 'routine'];
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const root = path.join(project, '.tools', 'smoke');
  const evidenceDir = path.join(project, 'cef-host', 'c10-evidence');
  fs.mkdirSync(evidenceDir, { recursive: true });
  const results = [];
  for (const name of only) {
    const profile = fs.mkdtempSync(path.join(root, 'c10-' + name + '-'));
    const report = { scenario: name, status: 'failed', profile, checks: {} };
    try {
      await (name === 'queue' ? queueCase : routineCase)(project, profile, report);
      report.status = 'passed';
    } catch (error) {
      report.failure = error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.message);
      const log = path.join(profile, 'naru-host.log');
      if (fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-25);
    }
    if (report.status === 'passed' && !args.includes('--keep')) {
      const real = fs.realpathSync(profile);
      if (path.dirname(real).toLowerCase() === fs.realpathSync(root).toLowerCase() && /^c10-(queue|routine)-[A-Za-z0-9]+$/.test(path.basename(real))) {
        fs.rmSync(real, { recursive: true, force: true });
      }
    }
    results.push(report);
    console.log(report.status.toUpperCase() + ' ' + name + (report.failure ? ' - ' + report.failure : ''));
  }
  const file = path.join(evidenceDir, 'live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(results, null, 2) + '\n');
  console.log(results.filter(r => r.status === 'passed').length + '/' + results.length + ' passed -> ' + path.relative(project, file));
  if (results.some(r => r.status !== 'passed')) process.exitCode = 1;
}

main().catch(error => { console.error(error); process.exitCode = 1; });
