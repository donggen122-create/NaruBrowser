'use strict';
const { readWorkspace } = require('./helpers/workspace-storage.cjs');

// Account-free approval and native navigation checks against an owned debug app.
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const net = require('node:net');
const { randomUUID } = require('node:crypto');
const { once } = require('node:events');
const { spawn, spawnSync } = require('node:child_process');
const { setTimeout: delay } = require('node:timers/promises');
const { Cdp, until } = require('./native-smoke.cjs');

const SHELL = 'https://naru.localhost/shell';
const MODEL = 'naru-fixture';
const START = '/fixture/start';
const REPLACEMENT = '/fixture/replacement';
const CALLBACK = '/auth/callback';
const POPUP = '/fixture/popup';
const REDIRECT_FINAL = '/fixture/navigate-final';
const CASES = {
  read: ['read', null],
  open: ['open', '/fixture/open'],
  navigate: ['navigate', '/fixture/navigate'],
  deny: ['deny', '/fixture/deny'],
  expire: ['expire', '/fixture/expire'],
  cancel: ['cancel_navigation', '/fixture/cancel-navigation'],
  close: ['cancel_navigation', '/fixture/cancel-navigation'],
  overlap: ['cancel_navigation', '/fixture/cancel-navigation'],
  stale: ['navigate', '/fixture/navigate'],
  redirect: ['navigate', '/fixture/navigate'],
  'blocked-redirect': ['navigate', '/fixture/navigate'],
  'http-error': ['navigate', '/fixture/navigate'],
  'network-error': ['navigate', '/fixture/navigate'],
  fragment: ['navigate_fragment', START + '#agent-fragment'],
  'same-url': ['navigate_same_url', START],
  'same-url-http-error': ['navigate_same_url', START],
};
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const dom = id => 'document.getElementById(' + JSON.stringify(id) + ')';
const activeTab = 'document.querySelector("#tabs .tab-row.is-active")';

class CheckFailure extends Error {}
function check(value, message) {
  if (!value) throw new CheckFailure(message);
}

async function reservePorts() {
  for (let attempt = 0; attempt < 30; attempt++) {
    const base = 20_000 + Math.floor(Math.random() * 30_000);
    const servers = [];
    try {
      for (const port of [base, base + 1]) {
        const server = net.createServer();
        servers.push(server);
        server.listen(port, '127.0.0.1');
        await once(server, 'listening');
      }
      return [base, base + 1];
    } catch { /* Try another adjacent port pair. */ }
    finally { await Promise.all(servers.map(server => new Promise(resolve => server.close(resolve)))); }
  }
  throw new CheckFailure('No loopback CDP port pair available');
}

function readJournal(profile) {
  const dir = path.join(profile, 'ai', 'runs');
  if (!fs.existsSync(dir)) return null;
  const files = fs.readdirSync(dir).filter(name => name.endsWith('.jsonl'));
  if (!files.length) return null;
  check(files.length === 1 && UUID.test(files[0].slice(0, -6)), 'Unexpected run file identity');
  const file = path.join(dir, files[0]);
  check(fs.lstatSync(file).isFile() && fs.realpathSync(file).toLowerCase() === file.toLowerCase()
    && fs.statSync(file).size <= 256 * 1024, 'Unsafe or oversized journal file');
  const raw = fs.readFileSync(file, 'utf8');
  if (!raw.endsWith('\n')) return null;
  const [header, ...records] = raw.trimEnd().split('\n').map(JSON.parse);
  check(header.version === 1 && header.run?.run_id === files[0].slice(0, -6)
    && header.provider === 'openai-codex' && header.model === MODEL
    && Array.isArray(header.scope?.tab_ids) && header.scope.tab_ids.length <= 1,
  'Unexpected journal header');
  check(records.every((record, i) => record.seq === i + 1 && UUID.test(record.event_id)),
    'Journal sequence or event ID changed');
  return { header, events: records.map(record => record.event) };
}

function recordFor(events, type, callId) {
  return events.find(event => event.event === type && (!callId || event.call_id === callId));
}

function approvalFor(journal) {
  const request = journal && recordFor(journal.events, 'approval_requested');
  return request && {
    run_id: journal.header.run.run_id,
    call_id: request.call_id,
    approval_id: request.approval_id,
  };
}

function admittedAtRequest(profile) {
  const journal = readJournal(profile);
  const ids = approvalFor(journal);
  const decided = ids && recordFor(journal.events, 'approval_decided', ids.call_id);
  const dispatched = ids && recordFor(journal.events, 'tool_dispatch_started', ids.call_id);
  return decided?.decision === 'allow_once' && decided.approval_id === ids.approval_id && !!dispatched
    && journal.events.indexOf(decided) < journal.events.indexOf(dispatched);
}

async function loopback(variant, profile, destination) {
  const hits = new Map();
  const waiting = [];
  const admissions = [];
  const route = destination?.split('#')[0];
  const hold = variant === 'open' || ['cancel', 'close', 'overlap'].includes(variant);
  const body = name => '<!doctype html><meta charset="utf-8"><title>Naru fixture '
    + name + '</title><main id="agent-fragment"><h1>Fixture ' + name + '</h1></main>';
  const html = (response, name, status = 200) => response.writeHead(status, {
    'Content-Type': 'text/html; charset=utf-8',
    'Cache-Control': 'no-store',
    'Content-Security-Policy': "default-src 'none'",
    'X-Content-Type-Options': 'nosniff',
  }).end(body(name));
  const start = async server => {
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    return 'http://127.0.0.1:' + server.address().port;
  };
  let redirectServer, redirectOrigin;
  if (variant === 'redirect') {
    redirectServer = http.createServer((request, response) => {
      if (request.url !== REDIRECT_FINAL || request.method !== 'GET') return response.writeHead(404).end();
      hits.set(REDIRECT_FINAL, (hits.get(REDIRECT_FINAL) || 0) + 1);
      html(response, 'redirect-final');
    });
    redirectOrigin = await start(redirectServer);
  }
  const server = http.createServer((request, response) => {
    if (request.method !== 'GET') return response.writeHead(405).end();
    const url = new URL(request.url, 'http://127.0.0.1');
    if (![START, REPLACEMENT, CALLBACK, POPUP, route].includes(url.pathname)) return response.writeHead(404).end();
    const count = (hits.get(url.pathname) || 0) + 1;
    hits.set(url.pathname, count);
    if (url.pathname === CALLBACK) return response.writeHead(418).end();
    if (url.pathname === route && (route !== START || count > 1)) {
      try { admissions.push(admittedAtRequest(profile)); } catch { admissions.push(false); }
      if (variant === 'redirect') return response.writeHead(302, { Location: redirectOrigin + REDIRECT_FINAL }).end();
      if (variant === 'blocked-redirect') return response.writeHead(302, { Location: CALLBACK + '?fixture=blocked' }).end();
      if (variant === 'network-error') return request.socket.destroy();
      if (hold) {
        waiting.push(response);
        return;
      }
      return html(response, 'destination', variant.endsWith('http-error') ? 404 : 200);
    }
    html(response, url.pathname === POPUP ? 'popup' : url.pathname === REPLACEMENT ? 'replacement' : 'start');
  });
  const origin = await start(server);
  return {
    origin, redirectOrigin, admissions,
    hits: name => hits.get(name) || 0,
    release: () => {
      for (const response of waiting.splice(0)) {
        if (!response.destroyed) html(response, 'destination');
      }
    },
    close: async () => {
      await Promise.all([server, redirectServer].filter(Boolean).map(instance => {
        const stopped = new Promise(resolve => instance.close(resolve));
        instance.closeAllConnections();
        return stopped;
      }));
    },
  };
}

function ownedProcess(record, operation = '') {
  const script = "$ErrorActionPreference='Stop'; $p=Get-Process -Id ([int]$env:NARU_FIXTURE_PID); "
    + "$null=$p.Handle; if($p.Path -ine $env:NARU_FIXTURE_EXE){exit 2}; "
    + "$ticks=$p.StartTime.ToUniversalTime().Ticks.ToString(); "
    + "if($env:NARU_FIXTURE_TICKS -and $ticks -cne $env:NARU_FIXTURE_TICKS){exit 3}; $ticks" + operation;
  return spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], {
    encoding: 'utf8', windowsHide: true, timeout: 5000,
    env: { ...process.env, NARU_FIXTURE_PID: String(record.child.pid), NARU_FIXTURE_EXE: record.app,
      NARU_FIXTURE_TICKS: record.ticks || '', NARU_FIXTURE_PORTS: record.ports.join(',') },
  });
}

// Prove who actually owns the reserved loopback endpoints before CDP attach.
const VERIFY_LISTENERS = [
  '; $ports=$env:NARU_FIXTURE_PORTS.Split(\',\'); $rows=netstat.exe -ano -p tcp;',
  'foreach($port in $ports){',
  '  $pattern="^\\s*TCP\\s+127\\.0\\.0\\.1:$port\\s+0\\.0\\.0\\.0:0\\s+\\S+\\s+(\\d+)\\s*$";',
  '  $found=@($rows | Select-String -Pattern $pattern); if($found.Count -ne 1){exit 4};',
  '  $listener=[int]$found[0].Matches[0].Groups[1].Value; $owned=$false;',
  '  for($depth=0;$depth -lt 8;$depth++){',
  '    $current=Get-CimInstance Win32_Process -Filter "ProcessId = $listener";',
  '    if(!$current -or ($depth -eq 0 -and $current.Name -ine "msedgewebview2.exe")',
  '      -or $current.CreationDate.ToUniversalTime().Ticks -lt [long]$ticks){exit 5};',
  '    if($current.ParentProcessId -eq $p.Id){$owned=$true;break};',
  '    $listener=[int]$current.ParentProcessId;',
  '  }; if(!$owned){exit 6};',
  '}',
].join(' ');

function requestClose(record) {
  check(/^\d{17,19}$/.test(record.ticks) && ownedProcess(record,
    '; if(!$p.CloseMainWindow()){exit 4}').status === 0, 'Owned app did not accept normal close');
}

function startApp(project, profile, ports, scenario, fixture) {
  const app = fs.realpathSync(path.join(project, 'target', 'debug', 'naru-browser.exe'));
  const temp = path.join(project, '.tools', 'temp');
  const env = { ...process.env, TEMP: temp, TMP: temp,
    NARU_TEST_CDP_PORT: String(ports[0]), NARU_TEST_AGENT_FIXTURE: scenario,
    NARU_TEST_AGENT_FIXTURE_ORIGIN: fixture.origin };
  delete env.NARU_TEST_AGENT_FIXTURE_REDIRECT_ORIGIN;
  if (fixture.redirectOrigin) env.NARU_TEST_AGENT_FIXTURE_REDIRECT_ORIGIN = fixture.redirectOrigin;
  const child = spawn(app, ['--profile', profile], { cwd: project, windowsHide: true, stdio: ['ignore', 'ignore', 'pipe'], env });
  const record = { app, child, profile, ports, ticks: '', diagnostics: '' };
  child.stderr.setEncoding('utf8').on('data', chunk => {
    record.diagnostics = (record.diagnostics + chunk).slice(-4096);
  });
  return record;
}

async function confirmProcess(record) {
  await once(record.child, 'spawn');
  const processInfo = ownedProcess(record);
  record.ticks = processInfo.stdout?.trim() || '';
  check(processInfo.status === 0 && /^\d{17,19}$/.test(record.ticks), 'Owned debug process identity unavailable');
  fs.writeFileSync(path.join(record.profile, 'owned-process.json'), JSON.stringify({
    app: record.app, profile: record.profile, ports: record.ports,
    pid: record.child.pid, ticks: record.ticks,
  }) + '\n', { flag: 'wx' });
}

async function attachTarget(record, port, url, label) {
  await until('Owned WebView2 listeners', () => ownedProcess(record, VERIFY_LISTENERS).status === 0, 20_000);
  const cdp = await until(label, async () => {
    const response = await fetch('http://127.0.0.1:' + port + '/json/list', {
      signal: AbortSignal.timeout(1000), redirect: 'error',
    });
    if (!response.ok) return null;
    const targets = await response.json();
    const target = Array.isArray(targets) && targets.find(item => item.type === 'page' && item.url === url && item.webSocketDebuggerUrl);
    if (!target) return null;
    const socket = new URL(target.webSocketDebuggerUrl);
    check(socket.protocol === 'ws:' && socket.hostname === '127.0.0.1' && Number(socket.port) === port
      && !socket.username && !socket.password && socket.pathname.startsWith('/devtools/page/'), 'Unexpected WebView2 debugger target');
    const candidate = await Cdp.connect(target, [port]);
    try {
      if (await candidate.evaluate('location.href===' + JSON.stringify(url))) return candidate;
    } catch { /* Startup or a target navigation can still be completing. */ }
    candidate.close();
    return null;
  }, 20_000);
  if (ownedProcess(record, VERIFY_LISTENERS).status === 0) return cdp;
  cdp.close();
  throw new CheckFailure('Owned app identity changed after target attach');
}

async function verifyPopupOpener(record, shell, fixture, route, hadFocus) {
  const popupUrl = fixture.origin + POPUP;
  const page = await attachTarget(record, record.ports[1], fixture.origin + route, 'Owned background page endpoint');
  const requestPopup = async () => {
    const result = await page.send('Runtime.evaluate', {
      expression: 'Boolean(window.open(' + JSON.stringify(popupUrl) + ', "_blank"))',
      userGesture: true,
      returnByValue: true,
    });
    check(!result.exceptionDetails, 'Fixture popup could not be requested');
  };
  try {
    await requestPopup();
    let hiddenCallbackObserved = true;
    try {
      await until('Hidden opener callback', () => record.diagnostics.includes('NARU_FIXTURE_POPUP_ACTIVE=false'), 3_000);
    } catch {
      hiddenCallbackObserved = false;
    }
    check(fixture.hits(POPUP) === 0 && await shell.evaluate(activeTab + '===globalThis.naruFixtureOriginalTab'
      + ' && document.activeElement===' + dom('address') + (hadFocus ? ' && document.hasFocus()' : '')
      + ' && document.querySelectorAll("#tabs .tab-row").length===2'), 'Hidden opener changed tabs or focus');
    await shell.click('#tabs .tab-row:not(.is-active) .tab-select');
    await until('Background page activated by the user', () => shell.evaluate(activeTab + '!==globalThis.naruFixtureOriginalTab'));
    await requestPopup();
    await until('Active opener still opens a tab', async () => record.diagnostics.includes('NARU_FIXTURE_POPUP_ACTIVE=true')
      && fixture.hits(POPUP) === 1 && await shell.evaluate('document.querySelectorAll("#tabs .tab-row").length===3'));
    return { hiddenCallbackObserved, activeCallbackObserved: true };
  } finally {
    page.close();
  }
}

async function selectMode(shell, navigate, blank, setStage) {
  setStage('open research popover');
  await shell.click('#ai-agent-toggle');
  await until('Research controls are visible', () => shell.evaluate('!' + dom('ai-agent-menu') + '.hidden'));
  if (blank) {
    check(await shell.evaluate(dom('ai-agent-mode') + '.disabled && !' + dom('ai-agent-access') + '.disabled && '
      + dom('ai-agent-access') + '.value===""'), 'Empty start tab did not require an explicit navigation mode');
  } else {
    setStage('enable read and wait for host acknowledgement');
    await shell.click('#ai-agent-mode');
    await until('Host acknowledged read mode', () => shell.evaluate(dom('ai-agent-mode') + '.checked && !' + dom('ai-agent-access') + '.disabled'));
    check(await shell.evaluate(dom('ai-agent-access') + '.value==="read"'), 'Read mode was not the default');
  }
  if (navigate) {
    setStage('select navigation and wait for host acknowledgement');
    await shell.evaluate(dom('ai-agent-access') + '.focus()');
    await shell.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'End', code: 'End', windowsVirtualKeyCode: 35 });
    await shell.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'End', code: 'End', windowsVirtualKeyCode: 35 });
    await until('Host acknowledged navigate mode', () => shell.evaluate(dom('ai-agent-access') + '.value==="navigate" && !'
      + dom('ai-agent-access') + '.disabled && ' + dom('ai-agent-mode') + '.checked'));
  }
  setStage('close research popover');
  if (await shell.evaluate('!' + dom('ai-agent-menu') + '.hidden')) await shell.click('#ai-agent-toggle');
}

async function injectApproval(shell, ids, changedField) {
  const command = { type: 'ai_agent_approval', ...ids, allow: true };
  if (changedField) command[changedField] = randomUUID();
  await shell.evaluate('window.ipc.postMessage(' + JSON.stringify(JSON.stringify(command)) + ')');
}

function verifyTurn(profile, header, terminal) {
  const file = path.join(profile, 'ai', 'workspace.json');
  check(fs.lstatSync(file).isFile() && fs.realpathSync(file).toLowerCase() === file.toLowerCase()
    && fs.statSync(file).size <= 32 * 1024 * 1024, 'Unsafe or oversized saved workspace');
  const workspace = readWorkspace(file);
  const turn = workspace.conversations?.find(item => item.id === header.conversation_id)?.messages;
  const answer = turn?.find(message => message.id === header.assistant_message_id);
  const expected = terminal === 'completed' ? 'complete' : terminal === 'cancelled' ? 'cancelled' : 'error';
  check(answer?.run_id === header.run.run_id && answer.author?.model === MODEL
    && answer.author?.provider === 'openai-codex' && answer.status === expected,
  'Saved assistant terminal does not match the journal');
}

function verifyTimeline(journal, variant, fixture, route) {
  const { header, events } = journal;
  const terminal = events.at(-1);
  check(terminal?.event === 'run_finished' && events.filter(event => event.event === 'run_finished').length === 1,
    'Expected one final run terminal');
  const proposals = events.filter(event => event.event === 'tool_proposed');
  check(proposals.every(event => ['list_tabs', 'inspect_tab', 'open_tab', 'navigate'].includes(event.tool)),
    'Unexpected registered tool reached the journal');
  const writes = proposals.filter(event => ['open_tab', 'navigate'].includes(event.tool));
  if (variant === 'read') {
    check(!writes.length && terminal.status === 'completed', 'Read-only run contained a write or failed');
    return { runId: header.run.run_id, terminal: terminal.status, toolCount: proposals.length };
  }
  check(writes.length === 1, 'Expected exactly one write proposal');
  const write = writes[0];
  const timeline = events.filter(event => event.call_id === write.call_id);
  const requested = recordFor(timeline, 'approval_requested');
  const decided = recordFor(timeline, 'approval_decided');
  const dispatched = recordFor(timeline, 'tool_dispatch_started');
  const finished = recordFor(timeline, 'tool_finished');
  check(requested && decided?.approval_id === requested.approval_id && finished
    && timeline[0] === write && timeline[1] === requested && timeline[2] === decided
    && timeline.at(-1) === finished, 'Write approval or result order changed');
  const summary = finished.summary;
  const requestCount = fixture.hits(route?.split('#')[0]) - (route?.split('#')[0] === START ? 1 : 0);
  if (variant === 'deny' || variant === 'expire') {
    check(decided.decision === (variant === 'deny' ? 'deny' : 'expired') && !dispatched
      && summary.status === 'denied' && summary.effect === 'none' && requestCount === 0,
    'Unapproved write reached the native target');
  } else {
    check(decided.decision === 'allow_once' && dispatched && timeline[3] === dispatched,
      'Native submission did not follow durable approval');
    check(fixture.admissions.every(Boolean), 'A destination request preceded durable approval or dispatch');
    if (variant === 'stale') {
      check(requestCount === 0 && summary.status === 'error' && summary.effect === 'none'
        && summary.error_code === 'stale_target', 'Changed document was not rejected before native submission');
    } else if (variant === 'fragment') {
      check(requestCount === 0 && summary.status === 'ok'
        && summary.effect === 'applied' && terminal.status === 'completed',
      'The same-document fragment transition did not complete with a verified effect');
    } else if (['open', 'navigate', 'redirect', 'same-url'].includes(variant)) {
      check(requestCount === 1
        && summary.status === 'ok' && summary.effect === 'applied' && terminal.status === 'completed',
      'Approved navigation did not complete with a verified effect');
      if (variant === 'redirect') check(fixture.hits(REDIRECT_FINAL) === 1, 'Cross-origin redirect did not reach the fixture');
    } else if (variant.endsWith('http-error')) {
      check(requestCount === 1 && summary.status === 'error' && summary.effect === 'applied',
        'HTTP failure was not separated from the committed browser effect');
    } else if (variant === 'blocked-redirect' || variant === 'network-error') {
      check(requestCount >= 1, 'The approved initial destination was not requested');
      check(summary.status !== 'ok', 'An incomplete navigation was reported as successful');
      check(fixture.hits(CALLBACK) === 0, 'The denied callback endpoint received a request');
    } else if (variant === 'overlap') {
      check(requestCount === 1 && summary.effect === 'unknown' && terminal.status === 'failed',
        'Overlapping navigation did not stop the run as uncertain');
    } else {
      check(requestCount === 1 && ['applied', 'unknown'].includes(summary.effect)
        && terminal.status === (summary.effect === 'unknown' ? 'failed' : 'cancelled'),
      'Post-submission cancellation did not preserve the observed effect');
    }
  }
  if (summary.effect === 'unknown') {
    check(terminal.status === 'failed' && !events.slice(events.indexOf(finished) + 1)
      .some(event => event.event === 'tool_proposed'), 'A tool ran after an uncertain effect');
  }
  return { runId: header.run.run_id, terminal: terminal.status, toolCount: proposals.length,
    effect: summary.effect, toolStatus: summary.status, destinationRequests: requestCount };
}

async function runCase(project, variant, reportSuffix) {
  const [scenario, route] = CASES[variant];
  const report = { scenario: variant, status: 'failed', started: new Date().toISOString(), checks: {} };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  check(fs.realpathSync(root).toLowerCase() === root.toLowerCase(), 'Fixture profile root is redirected');
  const profile = fs.mkdtempSync(path.join(root, 'v06-' + scenario + '-'));
  report.profile = profile;
  let fixture, record, shell, closing = false, stage = 'startup';
  try {
    fixture = await loopback(variant, profile, route);
    record = startApp(project, profile, await reservePorts(), scenario, fixture);
    await confirmProcess(record);
    report.ownerMetadata = path.join(profile, 'owned-process.json');
    shell = await attachTarget(record, record.ports[0], SHELL, 'Owned shell endpoint');
    report.checks.ownedWebView2Ports = true;
    await until('Ready shell', () => shell.evaluate("document.readyState==='complete' && !!document.querySelector('#feature-ai:enabled')"));
    if (variant !== 'open') {
      await shell.address(fixture.origin + START);
      await until('Initial fixture loaded', async () => fixture.hits(START) === 1
        && await shell.evaluate('document.querySelector(".toolbar").dataset.loading==="false"'));
    }
    check(await shell.evaluate('(globalThis.naruFixtureOriginalTab=' + activeTab + ')!==null'),
      'Active tab unavailable');
    stage = 'open Ask panel and wait for provider and model';
    await shell.click('#feature-ai');
    const blank = variant === 'open';
    const readinessControl = blank ? 'ai-agent-access' : 'ai-agent-mode';
    await until('Fake provider and workspace ready', () => shell.evaluate('!' + dom(readinessControl) + '.disabled && '
      + dom('ai-provider') + '.value==="openai-codex" && ' + dom('ai-model') + '.value===' + JSON.stringify(MODEL)));
    await selectMode(shell, !!route, blank, value => { stage = value; });
    stage = 'fill user prompt';
    await shell.fill('#ai-prompt', '나루 승인형 탐색 검증');
    stage = 'submit user prompt';
    await shell.click('#ai-send');
    report.checks.readDefaultAndFixtureModel = true;

    if (route) {
      stage = 'approval request';
      const destination = fixture.origin + route;
      await until('Host approval card', () => shell.evaluate('!' + dom('ai-agent-approval') + '.hidden && '
        + dom('ai-agent-approval-destination') + '.textContent===' + JSON.stringify(destination)), 20_000);
      const ids = approvalFor(readJournal(profile));
      check(ids && [ids.run_id, ids.call_id, ids.approval_id].every(id => UUID.test(id)),
        'Approval was displayed before its correlated journal request');
      const count = () => fixture.hits(route.split('#')[0]) - (route.split('#')[0] === START ? 1 : 0);
      check(count() === 0, 'Destination was contacted while waiting for approval');
      for (const field of ['run_id', 'call_id', 'approval_id']) await injectApproval(shell, ids, field);
      await delay(150);
      check(count() === 0 && !recordFor(readJournal(profile).events, 'approval_decided', ids.call_id),
        'A stale approval identity affected the run');
      report.checks.noSubmitBeforeApproval = true;
      report.checks.staleApprovalIdsRejected = true;
      let hadFocus;
      if (variant === 'stale') {
        await shell.address(fixture.origin + REPLACEMENT);
        await until('User replaced the approved document', async () => fixture.hits(REPLACEMENT) === 1
          && await shell.evaluate('document.querySelector(".toolbar").dataset.loading==="false"'));
        await shell.click('#ai-agent-approval-allow');
        report.checks.documentChangedBeforeApproval = true;
      } else if (variant === 'deny') {
        await shell.click('#ai-agent-approval-deny');
      } else if (variant === 'open') {
        // Move focus in the same shell turn as approval, before the host can
        // receive the decision and durable dispatch ACKs.
        hadFocus = await shell.evaluate('(() => { const allow=' + dom('ai-agent-approval-allow')
          + ', address=' + dom('address') + '; if (!allow || allow.disabled) return null; '
          + 'allow.click(); address.focus(); return document.hasFocus(); })()');
        check(hadFocus !== null, 'Approval could not be submitted before the focus observation');
        report.documentFocusObservedBeforeSubmission = hadFocus;
        await injectApproval(shell, ids, null);
      } else if (variant !== 'expire') {
        await shell.click('#ai-agent-approval-allow');
        if (!['cancel', 'close', 'overlap'].includes(variant)) await injectApproval(shell, ids, null);
      }

      if (variant === 'open') {
        stage = 'background open and focus';
        await until('Approved destination request', () => count() === 1);
        fixture.release();
        await until('Background open settled', () => recordFor(readJournal(profile)?.events || [], 'run_finished'));
        check(await shell.evaluate(activeTab + '===globalThis.naruFixtureOriginalTab'
          + ' && document.activeElement===' + dom('address')
          + (hadFocus ? ' && document.hasFocus()' : '')), 'Background open changed selection or focus');
        report.checks.backgroundSelectionAndFocus = true;
        stage = 'page popup opener identity';
        report.popup = await verifyPopupOpener(record, shell, fixture, route, hadFocus);
      }
      if (['cancel', 'close', 'overlap'].includes(variant)) {
        stage = 'post-submission control';
        await until('Owned delayed navigation request', () => count() === 1);
        if (variant === 'cancel') {
          await shell.click('#ai-cancel');
        } else if (variant === 'close') {
          requestClose(record);
          closing = true;
        } else {
          await shell.address(fixture.origin + REPLACEMENT);
          await until('User navigation overlapped the submitted request', () => fixture.hits(REPLACEMENT) === 1);
        }
        if (variant !== 'overlap') {
          await delay(250);
          check(record.child.exitCode === null && !recordFor(readJournal(profile).events, 'run_finished'),
            'Run terminated before the submitted native navigation settled');
          report.checks.drainsNativeEffectBeforeTerminal = true;
        }
        fixture.release();
      }
    }

    stage = variant === 'expire' ? '120 second approval expiry' : 'terminal and journal';
    const journal = await until('Durable terminal', () => {
      const current = readJournal(profile);
      return current?.events.at(-1)?.event === 'run_finished' && current;
    }, variant === 'expire' ? 145_000 : 55_000);
    Object.assign(report, verifyTimeline(journal, variant, fixture, route));
    check(journal.header.scope.tab_ids.length === (variant === 'open' ? 0 : 1),
      'Initial scope does not match the selected test page');
    if (variant === 'open') report.checks.blankStartWithEmptyScope = true;
    if (variant === 'fragment') {
      await until('Browser address shows the requested fragment', () => shell.evaluate(dom('address')
        + '.value===' + JSON.stringify(fixture.origin + route)));
      report.checks.fragmentUrlObserved = true;
    }
    if (variant.endsWith('http-error')) {
      await until('Browser shows the committed HTTP error document', () => shell.evaluate(activeTab
        + '?.querySelector(".tab-select")?.title===' + JSON.stringify('Naru fixture destination\n' + fixture.origin + route)));
      report.checks.httpErrorDocumentObserved = true;
    }
    await until('Saved assistant terminal', () => {
      verifyTurn(profile, journal.header, report.terminal);
      return true;
    }, 10_000);
    report.checks.journalMatchesWorkspace = true;
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Fixture stage failed' };
    if (shell && !closing) {
      report.failure.shell = await shell.evaluate(`(() => {
        const byId=id=>document.getElementById(id);
        const visible=id=>!!byId(id)?.getClientRects().length;
        const pointHit=id=>{
          const e=byId(id), r=e.getBoundingClientRect();
          return e.contains(document.elementFromPoint(r.x+r.width/2,r.y+r.height/2));
        };
        return {
          loading:document.querySelector('.toolbar')?.dataset.loading==='true',
          providerReady:byId('ai-provider')?.value==='openai-codex', modelReady:byId('ai-model')?.value===${JSON.stringify(MODEL)},
          popoverVisible:visible('ai-agent-menu'), toggleHit:pointHit('ai-agent-toggle'),
          readChecked:byId('ai-agent-mode')?.checked===true, readDisabled:byId('ai-agent-mode')?.disabled===true,
          readHit:pointHit('ai-agent-mode'), accessDisabled:byId('ai-agent-access')?.disabled===true,
          navigateSelected:byId('ai-agent-access')?.value==='navigate',
          promptDisabled:byId('ai-prompt')?.disabled===true, sendDisabled:byId('ai-send')?.disabled===true,
          promptHasText:!!byId('ai-prompt')?.value.trim(), sendHit:pointHit('ai-send'),
        };
      })()`).catch(() => undefined);
    }
  } finally {
    shell?.close();
    fixture?.release();
    if (fixture) report.callbackRequests = fixture.hits(CALLBACK);
    if (record) {
      try {
        if (!closing && record.child.exitCode === null) requestClose(record);
        await until('Owned process normal exit', () => record.child.exitCode !== null, 50_000);
        check(record.child.exitCode === 0, 'Owned app exited unsuccessfully');
        report.checks.normalExit = true;
      } catch {
        report.status = 'failed';
        report.cleanupFailure = 'Owned app normal exit was not confirmed';
      }
    }
    await fixture?.close();
    try {
      const journal = readJournal(profile);
      if (journal) report.journal = path.join(profile, 'ai', 'runs', journal.header.run.run_id + '.jsonl');
    } catch { /* Preserve the profile path for a damaged or incomplete journal. */ }
    const observationPath = path.join(profile, 'navigation-observations.json');
    if (fs.existsSync(observationPath) && fs.lstatSync(observationPath).isFile()
        && fs.realpathSync(observationPath).toLowerCase() === observationPath.toLowerCase()
        && fs.statSync(observationPath).size <= 16 * 1024) {
      try {
        report.navigation = JSON.parse(fs.readFileSync(observationPath, 'utf8')).map(entry => ({
          phase: ['started', 'completed', 'same_document', 'uncertain'].includes(entry.phase) ? entry.phase : 'other',
          navigationId: Number.isSafeInteger(entry.navigation_id) ? entry.navigation_id : null,
          baselineNavigationId: Number.isSafeInteger(entry.baseline_navigation_id) ? entry.baseline_navigation_id : null,
          documentEpoch: Number.isSafeInteger(entry.document_epoch) ? entry.document_epoch : null,
          httpStatus: Number.isSafeInteger(entry.http_status) ? entry.http_status : null,
        }));
      } catch { /* Native shape diagnostics are optional for this report. */ }
    }
    if (variant === 'fragment' && report.status === 'passed') {
      const trace = report.navigation || [];
      const sameDocument = trace.length === 1 && trace[0].phase === 'same_document'
        && trace[0].navigationId === null && trace[0].baselineNavigationId > 0 && trace[0].documentEpoch > 0;
      report.checks.fragmentUsesSameDocumentEvidence = sameDocument;
      if (!sameDocument) {
        report.status = 'failed';
        report.failure = { stage: 'fragment event correlation', message: 'Fragment result did not match the native event trace' };
      }
    }
    if (variant.endsWith('http-error') && report.status === 'passed') {
      const trace = report.navigation || [];
      const matchedError = trace.some(completed => completed.phase === 'completed' && completed.httpStatus === 404
        && trace.some(started => started.phase === 'started' && started.navigationId === completed.navigationId));
      report.checks.httpErrorNavigationCorrelated = matchedError;
      if (!matchedError) {
        report.status = 'failed';
        report.failure = { stage: 'HTTP error event correlation', message: 'Expected a matching 404 navigation completion' };
      }
    }
    report.finished = new Date().toISOString();
    fs.writeFileSync(path.join(project, 'evidence', 'navigation-agent-v06-' + variant + reportSuffix + '.json'),
      JSON.stringify(report, null, 2) + '\n');
    console.log(JSON.stringify(report, null, 2));
  }
  return report.status === 'passed';
}

async function main() {
  const [variant, option, label, ...extra] = process.argv.slice(2);
  if (!variant || variant === '--list') {
    console.log(Object.keys(CASES).join('\n'));
    return;
  }
  check(Object.hasOwn(CASES, variant), 'Unknown fixture scenario');
  check(option === undefined || (option === '--report-label' && /^[a-z0-9][a-z0-9-]{0,31}$/.test(label || '')
    && extra.length === 0), 'Expected --report-label followed by a lowercase report label');
  check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  fs.mkdirSync(path.join(project, 'evidence'), { recursive: true });
  if (!await runCase(project, variant, label ? '-' + label : '')) process.exitCode = 1;
}

main().catch(error => {
  console.error(error instanceof CheckFailure ? error.message : 'Could not run navigation fixture');
  process.exitCode = 1;
});
