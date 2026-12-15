'use strict';
// The new agent runtime is the default (docs/CEF_CUTOVER.md, T7). This test drives the old structure,
// so the app it starts is told to use it.
if (require.main === module) process.env.NARU_AGENT_LEGACY = '1'; // not when another test loads this file for its helpers

// Account-free checks of the task list, retry and approval attention (C6,
// docs/CEF_C6_TASKS.md "시험"). Reuses the page action fixture (click_button):
//
//   completed      one approved run -> listed as completed with its tool counts
//   interrupted    the browser is killed while an approval waits (test profile
//                  only), restarted on the same profile -> interrupted, can_retry;
//                  ai_task_retry starts a new run in the same conversation
//   attention      while an approval waits and Naru is not the foreground app:
//                  toolbar badge "1" and one notification
//
//   node tests/cef-tasks-live.cjs [--only a,b] [--keep]
const fs = require('node:fs');
const path = require('node:path');
const H = require('./helpers/cef-cdp.cjs');
const J = require('./helpers/cef-agent-judge.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const FIXTURE = 'click_button';
const PAGE = '/fixture/act/click-button';
const CASES = ['completed', 'interrupted', 'attention'];

async function openConversation(port) {
  // Session restore may bring back an earlier conversation tab; use the one opened here.
  const before = new Set((await H.listTargets(port)).map(t => t.id));
  await H.openTab(port, A.CONVERSATION);
  const page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION) && !before.has(t.id), 'Conversation page target')).cdp;
  await until('Conversation page ready', () => page.evaluate('!!document.querySelector(' + JSON.stringify(A.SELECT.prompt)
    + ') && document.readyState==="complete"'), 20_000);
  await until('Fixture provider and agent engine ready', async () => {
    const ai = (await A.stateOf(page)).ai;
    return ai.provider === J.PROVIDER && ai.model === J.MODEL && ai.agent?.available === true;
  }, 20_000);
  return page;
}

async function actMode(page) {
  await until('Mode select enabled', () => page.evaluate('!document.querySelector(' + JSON.stringify(A.SELECT.mode) + ').disabled'), 10_000);
  await page.evaluate('document.querySelector(' + JSON.stringify(A.SELECT.mode) + ').focus()');
  await page.key('End', 'End', 35);
  await until('Host acknowledged act mode', async () => {
    const agent = (await A.stateOf(page)).ai.agent;
    return agent.enabled && agent.mode === 'act';
  }, 10_000);
}

const approvalOf = page => until('Approval in state', async () => (await A.stateOf(page)).ai.agent.approval, 30_000);
const tasksOf = async page => (await A.stateOf(page)).ai.tasks;

async function launch(project, profile, fx, url) {
  const port = await A.reservePort();
  const record = A.startApp(project, profile, port, FIXTURE, fx.origin, url);
  await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
    { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
  return record;
}

async function startPageOf(port, fx) {
  const url = fx.origin + PAGE;
  const cdp = (await H.attach(port, t => t.url === url, 'Start page target', 30_000)).cdp;
  await until('Start page loaded', () => cdp.evaluate('document.readyState==="complete"'), 20_000);
  await delay(700);
  return cdp;
}

async function close(record, report, label) {
  if (!record || record.exited) return;
  await H.browserClose(record.port).catch(() => {});
  await until(label, () => record.exited, 50_000);
  report.checks[label] = record.exitCode === 0;
  check(record.exitCode === 0, label + ': exit code ' + record.exitCode);
}

async function runCase(project, name, keep) {
  const report = { scenario: name, status: 'failed', started: new Date().toISOString(), checks: {} };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'c2-' + FIXTURE + '-'));
  report.profile = profile;
  let fx, record, page, startPage, stage = 'startup';
  try {
    fx = await A.loopback();
    record = await launch(project, profile, fx, fx.origin + PAGE);
    startPage = await startPageOf(record.port, fx);
    page = await openConversation(record.port);
    await actMode(page);
    check(Array.isArray((await tasksOf(page))?.items), 'State has no ai.tasks.items');

    stage = 'first run';
    await page.typeInto(A.SELECT.prompt, A.PROMPT);
    await page.click(A.SELECT.send);
    const approval = await approvalOf(page);
    const runId = approval.run_id;
    report.runId = runId;
    await until('Task shows the waiting approval', async () => {
      const tasks = await tasksOf(page);
      return tasks.attention?.approval === true && tasks.items.some(item => item.run_id === runId && item.status === 'waiting_approval');
    }, 10_000);
    report.checks.waitingApprovalListed = true;

    if (name === 'completed') {
      await page.click(A.SELECT.allow);
      const item = await until('Task completed', async () => {
        const tasks = await tasksOf(page);
        const found = tasks.items.find(entry => entry.run_id === runId);
        return found?.status === 'completed' && tasks.attention?.approval === false && found;
      }, 30_000);
      report.item = item;
      check(item.tools >= 3 && item.writes === 1 && item.mode === 'act' && item.can_retry === false, 'Task counts: ' + JSON.stringify(item));
      check(fx.events.filter(e => e === 'click').length === 1, 'The approved click did not reach the page once');
      const last = (await tasksOf(page)).last_finished;
      check(last?.run_id === runId && last.status === 'completed', 'last_finished is not this run');
    } else if (name === 'attention') {
      stage = 'attention';
      // The browser window was started by this runner, so Naru is not the
      // foreground application: the user is "not looking".
      await startPage.send('Page.bringToFront');
      const seen = await until('Badge and notification', async () => {
        const badge = await page.evaluate('chrome.action.getBadgeText({})').catch(() => null);
        const notes = await page.evaluate('chrome.notifications.getAll().then(n=>Object.keys(n))').catch(() => null);
        return badge === '1' && Array.isArray(notes) && notes.length === 1 && { badge, notes };
      }, 45_000);
      report.attention = seen;
      await delay(2500);
      const notes = await page.evaluate('chrome.notifications.getAll().then(n=>Object.keys(n))');
      check(notes.length === 1, 'The same approval notified more than once');
      await page.send('Page.bringToFront');
      await delay(300);
      await page.click(A.SELECT.allow);
      await until('Badge cleared after the decision', async () => await page.evaluate('chrome.action.getBadgeText({})') === '', 45_000);
      report.checks.badgeCleared = true;
    } else {
      stage = 'kill while waiting';
      page.close(); startPage.close(); page = startPage = null;
      record.child.kill(); // test profile only: an app crash while an approval waits
      await until('Killed', () => record.exited, 15_000);
      await delay(1500);
      stage = 'restart';
      record = await launch(project, profile, fx, fx.origin + PAGE);
      page = await openConversation(record.port);
      const item = await until('Interrupted task listed', async () => {
        const found = (await tasksOf(page)).items.find(entry => entry.run_id === runId);
        return found && found.status !== 'waiting_approval' && found.status !== 'running' && found;
      }, 20_000);
      report.interruptedItem = item;
      check(item.status === 'interrupted' && item.can_retry === true, 'After the crash: ' + JSON.stringify(item));
      check(fx.events.length === 0, 'The killed run acted on the page');
      stage = 'retry';
      // The page tab is the user's current tab again before retrying.
      await until('Restored start page', async () => (await H.listTargets(record.port)).some(t => t.url === fx.origin + PAGE), 20_000);
      startPage = await startPageOf(record.port, fx);
      // Restored tabs load in the background; like a user, look at the page
      // once so Naru knows the current tab (C2 "현재 탭" rule), then go back.
      await startPage.send('Page.bringToFront');
      await delay(500);
      await startPage.click('h1'); // a real click in the page, as a user would
      await delay(500);
      await page.send('Page.bringToFront');
      await delay(400);
      const reply = await A.commandOf(page, { type: 'ai_task_retry', run_id: runId });
      check(reply.ok === true, 'Retry refused: ' + JSON.stringify(reply));
      const second = await approvalOf(page);
      check(second.run_id !== runId, 'Retry reused the old run');
      const cardProbe = '(()=>{const c=document.querySelector(' + JSON.stringify(A.SELECT.card) + ');const a=document.querySelector('
        + JSON.stringify(A.SELECT.allow) + ');return {card:!!c&&!c.hidden,allow:!!a&&!a.disabled&&a.offsetParent!==null,'
        + 'visible:document.visibilityState,conversations:document.querySelectorAll("[data-role=agent-mode]").length}})()';
      await until('Approval card ready', async () => {
        report.cardProbe = await page.evaluate(cardProbe);
        return report.cardProbe.card && report.cardProbe.allow;
      }, 15_000);
      await page.click(A.SELECT.allow);
      await until('Retried run completed', async () =>
        (await tasksOf(page)).items.some(entry => entry.run_id === second.run_id && entry.status === 'completed'), 30_000);
      const journals = A.readJournals(profile);
      const first = journals.find(j => j.header.run.run_id === runId);
      const retried = journals.find(j => j.header.run.run_id === second.run_id);
      check(first && retried && retried.header.conversation_id === first.header.conversation_id, 'Retry did not stay in the conversation');
      check(fx.events.filter(e => e === 'click').length === 1, 'The retried click did not reach the page once');
      report.checks.retrySameConversation = true;
    }
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.message) };
    if (page) report.failure.tasks = await tasksOf(page).catch(() => undefined);
    report.failure.serverLog = fx?.log.slice(-10);
  } finally {
    page?.close();
    startPage?.close();
    try { await close(record, report, 'normalExit'); } catch (error) {
      report.status = 'failed';
      report.cleanupFailure = error.message;
      if (record && !record.exited) { try { record.child.kill(); } catch { /* gone */ } }
    }
    await fx?.close();
    const log = path.join(profile, 'naru-host.log');
    if (report.status !== 'passed' && fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-20);
    report.finished = new Date().toISOString();
    if (report.status === 'passed' && !keep) report.profileRemoved = await A.removeProfile(root, profile);
  }
  return report;
}

async function main() {
  const args = process.argv.slice(2);
  const onlyIndex = args.indexOf('--only');
  const only = onlyIndex >= 0 ? (args[onlyIndex + 1] || '').split(',').filter(Boolean) : CASES;
  for (const name of only) check(CASES.includes(name), 'Unknown scenario: ' + name);
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const evidenceDir = path.join(project, 'cef-host', 'c6-evidence');
  fs.mkdirSync(evidenceDir, { recursive: true });
  const stamp = new Date().toISOString().replace(/[:.]/g, '-');
  const results = [];
  for (const name of only) {
    console.log('== ' + name);
    const result = await runCase(project, name, args.includes('--keep'));
    results.push(result);
    console.log(result.status.toUpperCase() + ' ' + name + (result.failure ? ' [' + result.failure.stage + '] ' + result.failure.message : '')
      + (result.cleanupFailure ? ' cleanup: ' + result.cleanupFailure : ''));
    fs.writeFileSync(path.join(evidenceDir, 'live-' + stamp + '.json'), JSON.stringify({ tool: 'tests/cef-tasks-live.cjs', results }, null, 2) + '\n');
  }
  const passed = results.filter(r => r.status === 'passed').length;
  console.log('\n' + passed + '/' + results.length + ' passed -> cef-host/c6-evidence/live-' + stamp + '.json');
  if (passed !== results.length) process.exitCode = 1;
}

main().catch(error => {
  console.error(error instanceof CheckFailure ? error.message : error);
  process.exitCode = 1;
});
