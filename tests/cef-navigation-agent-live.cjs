'use strict';
// The new agent runtime is the default (docs/CEF_CUTOVER.md, T7). This test drives the old structure,
// so the app it starts is told to use it.
if (require.main === module) process.env.NARU_AGENT_LEGACY = '1'; // not when another test loads this file for its helpers

// Account-free approval + native navigation checks for the CEF host (C2 task E).
// Port of tests/navigation-agent-live.cjs: same 16 scenarios, same judges
// (server request counts, journal, saved workspace), CEF bundle + extension UI.
//
//   node tests/cef-navigation-agent-live.cjs [--only a,b] [--keep] [--list]
//   node tests/cef-navigation-agent-live.cjs --self-test     (no browser)
//
// Needs: debug bundle target\cef\bundle\naru-cef\naru-cef.exe, the agent core
// integrated (state JSON `ai.agent`, fixture accepted for c2-<scenario>- profiles).
// Never touches other naru-cef instances: it only talks to its own debug port
// and closes its own browser with Browser.close.
const fs = require('node:fs');
const path = require('node:path');
const net = require('node:net');
const { randomUUID } = require('node:crypto');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const H = require('./helpers/cef-cdp.cjs');
const S = require('./helpers/cef-fixture-server.cjs');
const J = require('./helpers/cef-agent-judge.cjs');

const { CheckFailure, check, until, delay } = H;
const { START, REPLACEMENT, CALLBACK, CASES } = S;
const API = 'https://naru-api.localhost';
const EXTENSION_ID = 'gpeoaafiehpfjmacmkloaghjnndnfjok'; // built-in extension (cef-host/extension)
const CONVERSATION = 'chrome-extension://' + EXTENSION_ID + '/conversation.html';
const SELECT = {
  mode: '[data-role="agent-mode"]', prompt: '[data-role="prompt"]', send: '[data-role="send"]',
  cancel: '[data-role="cancel"]', allow: '[data-role="approval-allow"]', deny: '[data-role="approval-deny"]',
  card: '[data-role="approval"]', destination: '[data-role="approval-destination"]',
};
const PROMPT = '나루 승인형 탐색 검증';

// What replaces the WebView2-only checks (reported in the evidence file).
const NOT_APPLICABLE = {
  ownedWebView2Ports: 'msedgewebview2 process/listener ownership: the CEF browser is our own child process; we attach only to the port we reserved and close only our child.',
  popupOpener: 'WebView2 popup opener hook is gone; Chromium default popup policy applies (contract "빠지는 것"). The open scenario instead checks that the active tab set does not change.',
  navigationObservations: 'navigation-observations.json was a WebView2 diagnostic; CEF judging is covered by the journal effect and server request counts.',
  documentFocus: 'WebView2 focus probe replaced by the active-tab (visibilityState) check.',
};

function reservePort() {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
    server.on('error', reject);
  });
}

function startApp(project, profile, port, scenario, fixture, startUrl) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp,
    NARU_TEST_CDP_PORT: String(port), NARU_TEST_AGENT_FIXTURE: scenario,
    NARU_TEST_AGENT_FIXTURE_ORIGIN: fixture.origin };
  delete env.NARU_TEST_AGENT_FIXTURE_REDIRECT_ORIGIN;
  if (fixture.redirectOrigin) env.NARU_TEST_AGENT_FIXTURE_REDIRECT_ORIGIN = fixture.redirectOrigin;
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=' + startUrl],
    { cwd: path.dirname(app), stdio: 'ignore', env });
  const record = { app, child, port, exited: false };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  return record;
}

// Page-side helpers (the extension page is the only origin the API accepts).
const stateOf = page => page.evaluate('fetch(' + JSON.stringify(API + '/v1/state?since=0')
  + ',{cache:"no-store"}).then(r=>r.json())');
const commandOf = (page, command) => page.evaluate('fetch(' + JSON.stringify(API + '/v1/command')
  + ',{method:"POST",headers:{"content-type":"application/json"},body:' + JSON.stringify(JSON.stringify(command))
  + '}).then(r=>r.json())');

async function selectMode(page, navigate, setStage) {
  const wait = (label, want) => until(label, async () => {
    const agent = (await stateOf(page)).ai.agent;
    return agent.enabled && (!want || agent.mode === want);
  }, 10_000);
  setStage('select read mode');
  await page.evaluate('document.querySelector(' + JSON.stringify(SELECT.mode) + ').focus()');
  await page.key('ArrowDown', 'ArrowDown', 40);
  await wait('Host acknowledged read mode', 'read');
  if (navigate) {
    setStage('select navigate mode');
    await page.evaluate('document.querySelector(' + JSON.stringify(SELECT.mode) + ').focus()');
    // One step down from 읽기 (the last option is 페이지 조작 since C4).
    await page.key('ArrowDown', 'ArrowDown', 40);
    await wait('Host acknowledged navigate mode', 'navigate');
  }
}

async function runCase(project, variant, evidenceDir, keep) {
  const [scenario, route] = CASES[variant];
  const report = { scenario: variant, fixture: scenario, status: 'failed', started: new Date().toISOString(), checks: {} };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'c2-' + scenario + '-'));
  report.profile = profile;
  let fixture, record, page, startPage, closing = false, stage = 'startup', lastState = null;
  try {
    fixture = await S.loopback(variant, route, () => J.admittedAtRequest(profile));
    const port = await reservePort();
    report.port = port;
    const blank = variant === 'open';
    // The empty start is Naru's own new tab, as a user would have it.
    record = startApp(project, profile, port, scenario, fixture, blank ? 'chrome://newtab/' : fixture.origin + START);
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    check(!record.exited, 'Browser exited during startup');
    if (!blank) {
      stage = 'initial fixture page';
      await until('Initial fixture loaded', async () => fixture.hits(START) === 1
        && (await H.listTargets(port)).some(t => t.type === 'page' && t.url === fixture.origin + START), 30_000);
      startPage = (await H.attach(port, t => t.url === fixture.origin + START, 'Start page target')).cdp;
      // Like a user: the start page has finished loading in front before the
      // conversation tab is opened, so Naru knows which page "the current tab" is.
      await until('Start page loaded', () => startPage.evaluate('document.readyState==="complete"'), 20_000);
      await new Promise(resolve => setTimeout(resolve, 700));
    } else {
      stage = 'initial new tab';
      const newTabUrls = new Set(['chrome://newtab/', 'chrome://new-tab-page/', CONVERSATION.replace('conversation.html', 'newtab.html')]);
      startPage = (await H.attach(port, t => newTabUrls.has(t.url), 'Initial new tab')).cdp;
      await until('New tab loaded and visible', () => startPage.evaluate(
        'document.readyState === "complete" && document.visibilityState === "visible"'), 20_000);
    }
    stage = 'open conversation page';
    await H.openTab(port, CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(CONVERSATION), 'Conversation page target')).cdp;
    await until('Conversation page ready', () => page.evaluate('!!document.querySelector('
      + JSON.stringify(SELECT.prompt) + ') && document.readyState==="complete"'), 20_000);
    const before = await H.visibleTargets(port);
    report.visibleBefore = before.length;

    stage = 'provider, model and agent availability';
    await until('Fixture provider and agent engine ready', async () => {
      const ai = (await stateOf(page)).ai;
      return ai.provider === J.PROVIDER && ai.model === J.MODEL && ai.agent?.available === true;
    }, 20_000);
    await until('Mode select enabled', () => page.evaluate('!document.querySelector('
      + JSON.stringify(SELECT.mode) + ').disabled'), 10_000);
    await selectMode(page, !!route, s => { stage = s; });
    report.checks.readDefaultAndFixtureModel = true;
    stage = 'submit user prompt';
    await page.typeInto(SELECT.prompt, PROMPT);
    await page.click(SELECT.send);

    if (route) {
      stage = 'approval request';
      const destination = fixture.origin + route;
      const approval = await until('Host approval in state', async () => {
        lastState = await stateOf(page);
        const found = lastState.ai.agent.approval;
        return found && found.destination_url === destination && found;
      }, 20_000);
      await until('Approval card visible', () => page.evaluate('(()=>{const c=document.querySelector('
        + JSON.stringify(SELECT.card) + ');const d=document.querySelector(' + JSON.stringify(SELECT.destination)
        + ');return !!c&&!c.hidden&&!!d&&d.textContent===' + JSON.stringify(destination) + '})()'), 10_000);
      const ids = { run_id: approval.run_id, call_id: approval.call_id, approval_id: approval.approval_id };
      check(Object.values(ids).every(id => J.UUID.test(id)), 'Approval ids are not UUIDs');
      const journalIds = await until('Journal approval request', () => J.approvalFor(J.readJournal(profile)), 10_000);
      check(journalIds.call_id === ids.call_id && journalIds.approval_id === ids.approval_id,
        'Approval shown in state is not the journal request');
      check(fixture.destinationCount() === 0, 'Destination was contacted while waiting for approval');
      const first = approval.expires_in_ms;
      await delay(1500);
      const second = (await stateOf(page)).ai.agent.approval?.expires_in_ms;
      check(typeof first === 'number' && typeof second === 'number' && second < first,
        'expires_in_ms does not count down while waiting');
      report.checks.expiryCountsDown = true;
      for (const field of ['run_id', 'call_id', 'approval_id']) {
        // As in 0.6 the host ignores a decision that matches no pending
        // approval (the reply is still ok); what counts is that nothing happens.
        await commandOf(page, { type: 'ai_agent_approval', ...ids, allow: true, [field]: randomUUID() });
        check((await stateOf(page)).ai.agent.approval?.approval_id === ids.approval_id,
          'A stale approval identity removed the pending approval (' + field + ')');
      }
      await delay(150);
      check(fixture.destinationCount() === 0 && !J.recordFor(J.readJournal(profile).events, 'approval_decided', ids.call_id),
        'A stale approval identity affected the run');
      report.checks.noSubmitBeforeApproval = true;
      report.checks.staleApprovalIdsRejected = true;

      if (variant === 'stale') {
        // The user replaces the approved document in the start tab before approving.
        check(startPage, 'Stale scenario needs the start tab');
        await startPage.send('Page.navigate', { url: fixture.origin + REPLACEMENT });
        await until('User replaced the approved document', () => fixture.hits(REPLACEMENT) === 1, 15_000);
        await delay(300);
        await page.click(SELECT.allow);
        report.checks.documentChangedBeforeApproval = true;
      } else if (variant === 'deny') {
        await page.click(SELECT.deny);
      } else if (variant !== 'expire') {
        await page.click(SELECT.allow);
        // Buttons lock after the click; a second real click must not send another decision.
        report.checks.buttonsLockedAfterDecision = await until('Buttons locked', () => page.evaluate('(()=>{const a=document.querySelector('
          + JSON.stringify(SELECT.allow) + '),d=document.querySelector(' + JSON.stringify(SELECT.deny)
          + ');return !a||!d||(a.disabled&&d.disabled)||document.querySelector(' + JSON.stringify(SELECT.card) + ').hidden})()'), 5_000)
          .then(() => true, () => false);
      }

      if (variant === 'open') {
        stage = 'background open';
        await until('Approved destination request', () => fixture.destinationCount() === 1, 15_000);
        fixture.release();
      }
      if (['cancel', 'close', 'overlap'].includes(variant)) {
        stage = 'post-submission control';
        await until('Delayed navigation request reached the server', () => fixture.destinationCount() === 1, 15_000);
        if (variant === 'cancel') {
          await page.click(SELECT.cancel);
        } else if (variant === 'close') {
          closing = true;
          report.closeRequestedAt = Date.now();
          await H.browserClose(port);
        } else {
          check(startPage, 'Overlap needs the start tab');
          await startPage.send('Page.navigate', { url: fixture.origin + REPLACEMENT });
          await until('User navigation overlapped the submitted request', () => fixture.hits(REPLACEMENT) === 1, 15_000);
        }
        if (variant !== 'overlap') {
          await delay(250);
          if (variant === 'cancel') {
            check(!J.recordFor(J.readJournal(profile)?.events || [], 'run_finished'),
              'Run terminated before the submitted native navigation settled');
          } else {
            check(!record.exited || Date.now() - report.closeRequestedAt > 250, 'Browser exit order unexpected');
          }
          report.checks.drainsNativeEffectBeforeTerminal = true;
        }
        if (variant === 'close') {
          // Contract "종료": a submitted navigation is awaited at most 5 s, then Unknown;
          // the window is not delayed. Keep the response held past that to force Unknown.
          await until('Browser exited after close', () => record.exited, 40_000);
          report.closeToExitMs = Date.now() - report.closeRequestedAt;
          report.checks.exitDidNotWaitForServer = report.closeToExitMs < 30_000;
        }
        fixture.release();
      }
    }

    stage = variant === 'expire' ? '120 second approval expiry' : 'terminal and journal';
    const journal = await until('Durable terminal', () => {
      const current = J.readJournal(profile);
      return current?.events.at(-1)?.event === 'run_finished' && current;
    }, variant === 'expire' ? 145_000 : variant === 'close' ? 40_000 : 55_000);
    Object.assign(report, J.verifyTimeline(journal, {
      variant, route, requestCount: fixture.destinationCount(), admissions: fixture.admissions,
      callbackHits: fixture.hits(CALLBACK), redirectHits: fixture.hits(S.REDIRECT_FINAL),
    }));
    check(journal.header.scope.tab_ids.length === (blank ? 0 : 1) || blank,
      'Initial scope does not match the selected test page');
    if (blank) report.checks.blankStartScope = journal.header.scope.tab_ids.length === 0;

    if (!closing) {
      stage = 'final state';
      await until('Run finished in state', async () => (lastState = await stateOf(page)).ai.agent.running === false, 10_000);
      report.finalTools = J.verifyFinalState(lastState, variant);
      report.checks.stateToolsAndApprovalCleared = true;
      const targets = await H.listTargets(port);
      if (variant === 'fragment') {
        check(targets.some(t => t.url === fixture.origin + route), 'Browser address does not show the requested fragment');
        report.checks.fragmentUrlObserved = true;
      }
      if (variant.endsWith('http-error')) {
        check(targets.some(t => t.url === fixture.origin + route && t.title === 'Naru fixture destination'),
          'Browser does not show the committed HTTP error document');
        report.checks.httpErrorDocumentObserved = true;
      }
      if (variant === 'open') {
        check(targets.some(t => t.url === fixture.origin + route), 'Opened tab is not in the target list');
        const after = await H.visibleTargets(port);
        check(JSON.stringify(after) === JSON.stringify(before), 'Background open changed the active tab');
        report.checks.backgroundOpenKeptActiveTab = true;
      }
      if (variant === 'redirect') {
        check(targets.some(t => t.url === fixture.redirectOrigin + S.REDIRECT_FINAL), 'Redirect final page not shown');
      }
    }
    stage = 'saved assistant terminal';
    if (closing) {
      report.workspaceSource = J.verifyTurn(profile, journal.header, report.terminal, null);
    } else {
      await until('Saved assistant terminal', () => {
        report.workspaceSource = J.verifyTurn(profile, journal.header, report.terminal, lastState);
        return true;
      }, 10_000);
    }
    report.checks.journalMatchesWorkspace = true;
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.message) };
    if (page && !closing) report.failure.state = await stateOf(page).then(s => ({ agent: s.ai?.agent, provider: s.ai?.provider, model: s.ai?.model, error: s.ai?.error, lastMessages: (s.ai?.messages || []).slice(-2).map(m => ({ role: m.role, status: m.status, text: String(m.text || '').slice(0, 300) })) }), () => undefined);
    report.failure.serverLog = fixture?.log.slice(-12);
  } finally {
    page?.close();
    startPage?.close();
    fixture?.release();
    if (fixture) report.callbackRequests = fixture.hits(CALLBACK);
    if (record) {
      try {
        if (!record.exited) await H.browserClose(record.port).catch(() => {});
        await until('Browser exit', () => record.exited, 50_000);
        report.checks.normalExit = record.exitCode === 0;
        check(record.exitCode === 0, 'Browser exited with code ' + record.exitCode);
      } catch {
        report.status = 'failed';
        report.cleanupFailure = 'Normal exit not confirmed' + (record.exited ? ' (code ' + record.exitCode + ')' : '');
        if (!record.exited) { try { record.child.kill(); } catch { /* gone */ } report.cleanupFailure += '; own child killed'; }
      }
    }
    await fixture?.close();
    try {
      const journal = J.readJournal(profile);
      if (journal) report.journal = journal.file;
    } catch { /* Keep the profile for a damaged journal. */ }
    const log = path.join(profile, 'naru-host.log');
    if (report.status !== 'passed' && fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-15);
    report.finished = new Date().toISOString();
    if (report.status === 'passed' && !keep) report.profileRemoved = await removeProfile(root, profile);
  }
  return report;
}

async function removeProfile(root, profile) {
  const real = fs.realpathSync(profile);
  const parent = fs.realpathSync(root);
  if (path.dirname(real).toLowerCase() !== parent.toLowerCase() || !/^c2-[a-z_]+-[A-Za-z0-9]+$/.test(path.basename(real))
      || fs.lstatSync(profile).isSymbolicLink()) return false;
  for (let attempt = 0; attempt < 5; attempt++) {
    try { fs.rmSync(real, { recursive: true, force: true }); return !fs.existsSync(real); } catch { await delay(500); }
  }
  return false;
}

// ---- self test: server + judges without a browser ----------------------------------------

async function selfTest() {
  const assert = require('node:assert/strict');
  let admitted = true;
  const fx = await S.loopback('navigate', '/fixture/navigate', () => admitted);
  const get = (p) => fetch(fx.origin + p).then(r => r.status);
  assert.equal(await get(START), 200);
  assert.equal(fx.destinationCount(), 0);
  assert.equal(await get('/fixture/navigate'), 200);
  assert.equal(await get(CALLBACK), 418);
  assert.equal(await get('/nope'), 404);
  assert.deepEqual([fx.destinationCount(), fx.hits(CALLBACK), fx.admissions], [1, 1, [true]]);
  await fx.close();
  const hx = await S.loopback('http-error', '/fixture/navigate', () => true);
  assert.equal(await fetch(hx.origin + '/fixture/navigate').then(r => r.status), 404);
  await hx.close();
  const rx = await S.loopback('redirect', '/fixture/navigate', () => true);
  const redirected = await fetch(rx.origin + '/fixture/navigate', { redirect: 'manual' });
  assert.equal(redirected.status, 302);
  assert.equal(await fetch(redirected.headers.get('location')).then(r => r.status), 200);
  assert.equal(rx.hits(S.REDIRECT_FINAL), 1);
  await rx.close();
  const fragment = S.CASES.fragment[1];
  assert.equal(fragment, START + '#agent-fragment');
  assert.equal((await S.loopback('same-url', START, () => true).then(async s => {
    await fetch(s.origin + START); await fetch(s.origin + START);
    const count = s.destinationCount(); await s.close(); return count;
  })), 1);

  // Journal judge on a synthetic run.
  const id = () => randomUUID();
  const run = id(), call = id(), approval = id();
  const header = { version: 1, run: { run_id: run }, provider: J.PROVIDER, model: J.MODEL,
    conversation_id: id(), assistant_message_id: id(), scope: { tab_ids: [1] } };
  const make = (events) => ({ header, events });
  const base = [
    { event: 'tool_proposed', call_id: call, tool: 'navigate' },
    { event: 'approval_requested', call_id: call, approval_id: approval },
    { event: 'approval_decided', call_id: call, approval_id: approval, decision: 'allow_once' },
    { event: 'tool_dispatch_started', call_id: call },
  ];
  const finish = (summary, terminal) => make([...base,
    { event: 'tool_finished', call_id: call, summary }, { event: 'run_finished', status: terminal }]);
  const ctx = (variant, over = {}) => ({ variant, requestCount: 1, admissions: [true], callbackHits: 0, redirectHits: 0, ...over });
  assert.equal(J.verifyTimeline(finish({ status: 'ok', effect: 'applied' }, 'completed'), ctx('navigate')).effect, 'applied');
  assert.throws(() => J.verifyTimeline(finish({ status: 'ok', effect: 'applied' }, 'completed'), ctx('navigate', { admissions: [false] })), CheckFailure);
  assert.throws(() => J.verifyTimeline(finish({ status: 'ok', effect: 'applied' }, 'completed'), ctx('navigate', { callbackHits: 1 })), CheckFailure);
  J.verifyTimeline(finish({ status: 'error', effect: 'none' }, 'completed'), ctx('blocked-redirect'));
  assert.throws(() => J.verifyTimeline(finish({ status: 'error', effect: 'unknown' }, 'failed'), ctx('blocked-redirect')), CheckFailure);
  J.verifyTimeline(finish({ status: 'error', effect: 'unknown' }, 'failed'), ctx('overlap'));
  J.verifyTimeline(finish({ status: 'ok', effect: 'applied' }, 'completed'), ctx('fragment', { requestCount: 0 }));
  const denied = make([{ event: 'tool_proposed', call_id: call, tool: 'open_tab' },
    { event: 'approval_requested', call_id: call, approval_id: approval },
    { event: 'approval_decided', call_id: call, approval_id: approval, decision: 'deny' },
    { event: 'tool_finished', call_id: call, summary: { status: 'denied', effect: 'none' } },
    { event: 'run_finished', status: 'completed' }]);
  J.verifyTimeline(denied, ctx('deny', { requestCount: 0 }));
  assert.throws(() => J.verifyTimeline(denied, ctx('deny', { requestCount: 1 })), CheckFailure);

  // Journal file reader + admission on disk.
  const tmp = fs.mkdtempSync(path.join(require('node:os').tmpdir(), 'cef-judge-'));
  try {
    const dir = J.journalDir(tmp);
    fs.mkdirSync(dir, { recursive: true });
    const lines = [header, ...base.map((event, i) => ({ seq: i + 1, event_id: id(), event }))];
    lines.slice(1).forEach(l => { l.event_id = '12345678-1234-4234-8234-123456789012'; });
    fs.writeFileSync(path.join(dir, run + '.jsonl'), lines.map(l => JSON.stringify(l)).join('\n') + '\n');
    const journal = J.readJournal(tmp);
    assert.equal(journal.events.length, 4);
    assert.equal(J.admittedAtRequest(tmp), true);
    assert.equal(J.approvalFor(journal).approval_id, approval);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
  assert.deepEqual(Object.keys(CASES).length, 16);
  console.log('self-test passed: fixture server routes, 16 scenarios, journal judges');
}

async function main() {
  const args = process.argv.slice(2);
  if (args.includes('--list')) return void console.log(Object.keys(CASES).join('\n'));
  if (args.includes('--self-test')) return selfTest();
  const onlyIndex = args.indexOf('--only');
  const only = onlyIndex >= 0 ? (args[onlyIndex + 1] || '').split(',').filter(Boolean) : Object.keys(CASES);
  for (const name of only) check(Object.hasOwn(CASES, name), 'Unknown scenario: ' + name);
  check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const evidenceDir = path.join(project, 'cef-host', 'c2-evidence');
  fs.mkdirSync(evidenceDir, { recursive: true });
  const stamp = new Date().toISOString().replace(/[:.]/g, '-');
  const results = [];
  for (const variant of only) {
    console.log('== ' + variant);
    const result = await runCase(project, variant, evidenceDir, args.includes('--keep'));
    results.push(result);
    console.log(result.status.toUpperCase() + ' ' + variant
      + (result.failure ? ' [' + result.failure.stage + '] ' + result.failure.message : '')
      + (result.cleanupFailure ? ' cleanup: ' + result.cleanupFailure : ''));
    // Write after each scenario so a crash keeps what was learned.
    fs.writeFileSync(path.join(evidenceDir, 'live-' + stamp + '.json'), JSON.stringify({
      tool: 'tests/cef-navigation-agent-live.cjs', node: process.version, assumptions: {
        journalPath: '<profile>/' + J.DATA_DIR + '/' + J.JOURNAL_DIR.join('/') + '/<run>.jsonl',
        workspacePath: '<profile>/' + J.DATA_DIR + '/' + J.WORKSPACE_FILE.join('/'),
      }, notApplicable: NOT_APPLICABLE, results,
    }, null, 2) + '\n');
  }
  const passed = results.filter(r => r.status === 'passed').length;
  console.log('\n' + passed + '/' + results.length + ' passed -> cef-host/c2-evidence/live-' + stamp + '.json');
  if (passed !== results.length) process.exitCode = 1;
}

main().catch(error => {
  console.error(error instanceof CheckFailure ? error.message : error);
  process.exitCode = 1;
});
