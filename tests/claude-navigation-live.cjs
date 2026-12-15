'use strict';
const { readWorkspace } = require('./helpers/workspace-storage.cjs');

// Real Claude subscription QA. Run one explicitly selected case at a time.
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const net = require('node:net');
const { createHash, randomUUID } = require('node:crypto');
const { once } = require('node:events');
const { spawn, spawnSync } = require('node:child_process');
const { setTimeout: delay } = require('node:timers/promises');
const { Cdp, until } = require('./native-smoke.cjs');

const PROJECT = path.resolve(__dirname, '..');
const SHELL = 'https://naru.localhost/shell';
const PROVIDER = 'claude-code';
const MODEL = 'sonnet';
const START = '/fixture/claude-navigation-start';
const DESTINATION = '/fixture/claude-navigation-destination';
const START_TITLE = 'Naru Claude fixture start';
const DESTINATION_TITLE = 'Naru Claude fixture destination';
const TOOLS = ['list_tabs', 'inspect_tab', 'open_tab', 'navigate'];
const CASES = { allow: 'open_tab', deny: 'navigate', cancel: 'navigate' };
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const CHECKS = [
  'noInheritedFixtureOrProviderOverrides', 'ownedProcessAndCdpPorts',
  'claudeReadyAndOpenAiDisconnected', 'isolatedFixtureAndConversation',
  'readDefaultThenNavigate', 'submittedSingleClaudeTurn', 'approvalCardMatchesFixture',
  'noDestinationRequestBeforeDecision', 'driverAcceptedExactInitToolSet',
  'orderedApprovalAndResult', 'destinationRequestPolicy', 'effectMatchesBrowser',
  'savedAssistantAndRunIdsMatch', 'normalExit', 'plaintextLeaseAbsent',
  'claudeRunDirectoryRemoved', 'copiedCredentialRemoved', 'fixtureClosed',
];
const USAGE = 'node tests/claude-navigation-live.cjs --run --case <allow|deny|cancel>';
const dom = id => 'document.getElementById(' + JSON.stringify(id) + ')';

class CheckFailure extends Error {
  constructor(message) { super(message); this.fatal = true; }
}
function check(value, message) { if (!value) throw new CheckFailure(message); }
function samePath(a, b) { return a.toLowerCase() === b.toLowerCase(); }
function regular(file, directory = false) {
  const stat = fs.lstatSync(file);
  check((directory ? stat.isDirectory() : stat.isFile() && stat.nlink === 1)
    && samePath(fs.realpathSync(file), file), 'An expected fixture path is redirected or has an unexpected type');
  return stat;
}
function ensureDirectory(directory) {
  if (absent(directory)) fs.mkdirSync(directory);
  regular(directory, true);
}
function absent(file) {
  try { fs.lstatSync(file); return false; }
  catch (error) { if (error.code === 'ENOENT') return true; throw error; }
}
function boundedText(file, limit) {
  const info = regular(file);
  check(info.size <= limit, 'An expected fixture file is oversized');
  return fs.readFileSync(file, 'utf8');
}
function keys(value, names) {
  return value && typeof value === 'object' && Object.keys(value).length === names.length
    && names.every(name => Object.hasOwn(value, name));
}

async function wait(label, predicate, timeout = 15_000) {
  try { return await until(label, predicate, timeout); }
  catch (error) {
    if (error instanceof CheckFailure) throw error;
    throw new CheckFailure(label + ' was not confirmed within the test timeout');
  }
}

function cleanEnv() {
  // Strip all debug fixtures, alternate credentials/endpoints and browser
  // overrides from every child environment. Add only our own CDP switch later.
  return Object.fromEntries(Object.entries(process.env).filter(([key]) =>
    !/^(NARU_TEST_|NARU_QA_|WEBVIEW2_|ANTHROPIC_|OPENAI_|CODEX_|CLAUDE_|CLAUDECODE$)/i.test(key)));
}

async function reservePorts() {
  for (let attempt = 0; attempt < 24; attempt++) {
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
    } catch { /* Reserve another pair before creating any account process. */ }
    finally { await Promise.all(servers.map(server => new Promise(resolve => server.close(resolve)))); }
  }
  throw new CheckFailure('Could not reserve two adjacent loopback ports');
}

function processCheck(record, operation = '') {
  const script = "$ErrorActionPreference='Stop'; $p=Get-Process -Id ([int]$env:NARU_QA_PID); "
    + '$null=$p.Handle; if($p.Path -ine $env:NARU_QA_EXE){exit 2}; '
    + '$ticks=$p.StartTime.ToUniversalTime().Ticks.ToString(); '
    + 'if($env:NARU_QA_TICKS -and $ticks -cne $env:NARU_QA_TICKS){exit 3}; ' + operation;
  return spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], {
    encoding: 'utf8', windowsHide: true, timeout: 8000,
    env: { ...cleanEnv(), TEMP: record.temp, TMP: record.temp, NARU_QA_PID: String(record.child.pid),
      NARU_QA_EXE: record.app, NARU_QA_TICKS: record.ticks || '',
      NARU_QA_PORTS: record.ports.join(',') },
  });
}

// The reservation prevents accidental reuse. Independently require the
// actual listening PIDs to be WebView2 descendants of the identified app.
const VERIFY_LISTENERS = [
  '$ports=$env:NARU_QA_PORTS.Split(\',\');',
  '$rows=netstat.exe -ano -p tcp;',
  'foreach($port in $ports){',
  '  $pattern="^\\s*TCP\\s+127\\.0\\.0\\.1:$port\\s+0\\.0\\.0\\.0:0\\s+\\S+\\s+(\\d+)\\s*$";',
  '  $found=@($rows | Select-String -Pattern $pattern); if($found.Count -ne 1){exit 4};',
  '  $listener=[int]$found[0].Matches[0].Groups[1].Value;',
  '  $owned=$false;',
  '  for($depth=0;$depth -lt 8;$depth++){',
  '    $current=Get-CimInstance Win32_Process -Filter "ProcessId = $listener";',
  '    if(!$current -or ($depth -eq 0 -and $current.Name -ine "msedgewebview2.exe")',
  '      -or $current.CreationDate.ToUniversalTime().Ticks -lt [long]$ticks){exit 5};',
  '    if($current.ParentProcessId -eq $p.Id){$owned=$true;break};',
  '    $listener=[int]$current.ParentProcessId;',
  '  }; if(!$owned){exit 6};',
  '}',
].join(' ');

async function prepare(project, variant) {
  const app = path.join(project, 'target', 'debug', 'naru-browser.exe');
  regular(app);
  regular(path.join(path.dirname(app), 'naru-browser-mcp.exe'));
  const source = path.join(project, 'profile', 'ai', 'claude', 'credentials.dpapi');
  regular(source); // Never read or print the blob; copy its encrypted bytes only.
  const ports = await reservePorts();
  const tools = path.join(project, '.tools');
  const root = path.join(tools, 'smoke');
  ensureDirectory(tools);
  ensureDirectory(root);
  const profile = fs.mkdtempSync(path.join(root, 'claude-navigation-v06-' + variant + '-'));
  const auth = path.join(profile, 'ai', 'claude');
  const temp = path.join(profile, 'temp');
  fs.mkdirSync(auth, { recursive: true });
  fs.mkdirSync(temp);
  return { project, app, profile, ports, temp, auth, source, sealed: path.join(auth, 'credentials.dpapi') };
}

async function startApp(record, report) {
  const env = { ...cleanEnv(), TEMP: record.temp, TMP: record.temp, NARU_TEST_CDP_PORT: String(record.ports[0]) };
  check(Object.keys(env).filter(key => /^NARU_TEST_/i.test(key)).join() === 'NARU_TEST_CDP_PORT',
    'A debug fixture remained in the child environment');
  report.checks.noInheritedFixtureOrProviderOverrides = true;
  regular(record.source);
  regular(record.auth, true);
  fs.copyFileSync(record.source, record.sealed, fs.constants.COPYFILE_EXCL);
  const child = record.child = spawn(record.app, ['--profile', record.profile], {
    cwd: record.project, windowsHide: true, stdio: 'ignore', env,
  });
  child.on('error', () => {}); // The start failure is handled by once(), with no raw output.
  await once(child, 'spawn');
  record.started = true;
  const result = processCheck(record, '$ticks');
  record.ticks = result.stdout?.trim() || '';
  check(result.status === 0 && /^\d{17,19}$/.test(record.ticks), 'Owned app PID and start time could not be verified');
  fs.writeFileSync(path.join(record.profile, 'owned-process.json'), JSON.stringify({
    app: record.app, profile: record.profile, ports: record.ports, pid: child.pid, ticks: record.ticks,
  }) + '\n', { flag: 'wx' });
}

async function attachShell(record) {
  await wait('Owned WebView2 listeners', () => processCheck(record, VERIFY_LISTENERS).status === 0, 30_000);
  const [port] = record.ports;
  const shell = await wait('Owned trusted shell', async () => {
    const response = await fetch('http://127.0.0.1:' + port + '/json/list', {
      signal: AbortSignal.timeout(1000), redirect: 'error',
    });
    if (!response.ok) return null;
    const targets = await response.json();
    const target = Array.isArray(targets) && targets.find(item => item.type === 'page' && item.url === SHELL && item.webSocketDebuggerUrl);
    if (!target) return null;
    const url = new URL(target.webSocketDebuggerUrl);
    check(url.protocol === 'ws:' && url.hostname === '127.0.0.1' && Number(url.port) === port
      && !url.username && !url.password && url.pathname.startsWith('/devtools/page/'), 'Unexpected shell WebSocket endpoint');
    const candidate = await Cdp.connect(target, [port]);
    try {
      if (await candidate.evaluate("location.href === 'https://naru.localhost/shell' && document.readyState === 'complete' && !!document.querySelector('#feature-ai:enabled')")) return candidate;
    } catch { /* Startup can still be completing. */ }
    candidate.close();
    return null;
  });
  if (processCheck(record, VERIFY_LISTENERS).status === 0) return shell;
  shell.close();
  throw new CheckFailure('Owned shell listener identity changed');
}

const EVENT_KEYS = {
  model_step_completed: ['event', 'step'],
  tool_proposed: ['event', 'call_id', 'tool', 'args_digest', 'fill_chars'],
  approval_requested: ['event', 'call_id', 'approval_id'],
  approval_decided: ['event', 'call_id', 'approval_id', 'decision'],
  tool_dispatch_started: ['event', 'call_id'],
  tool_finished: ['event', 'call_id', 'summary'],
  run_finished: ['event', 'status'],
};

function readJournal(record) {
  const directory = path.join(record.profile, 'ai', 'runs');
  if (absent(directory)) return null;
  regular(directory, true);
  const files = fs.readdirSync(directory).filter(name => name.endsWith('.jsonl'));
  if (!files.length) return null;
  const id = files[0].slice(0, -6);
  check(files.length === 1 && UUID.test(id), 'Expected exactly one run journal in the fixture profile');
  const file = path.join(directory, files[0]);
  const raw = boundedText(file, 256 * 1024);
  if (!raw.endsWith('\n')) return null; // It can be between append and flush.
  const [header, ...records] = raw.trimEnd().split('\n').map(line => JSON.parse(line));
  check(keys(header, ['version', 'run', 'conversation_id', 'user_message_id', 'assistant_message_id',
    'provider', 'model', 'scope', 'started_at_unix_ms']) && keys(header.run, ['run_id', 'run_epoch'])
    && keys(header.scope, ['tab_ids']) && header.version === 1 && header.run.run_id === id
    && Number.isSafeInteger(header.run.run_epoch) && header.run.run_epoch > 0
    && [header.conversation_id, header.user_message_id, header.assistant_message_id].every(value => UUID.test(value))
    && header.provider === PROVIDER && header.model === MODEL && Array.isArray(header.scope.tab_ids)
    && header.scope.tab_ids.length === 1 && Number.isSafeInteger(header.scope.tab_ids[0])
    && Number.isSafeInteger(header.started_at_unix_ms), 'The run journal header is not the expected Claude metadata');
  check(records.every((item, i) => keys(item, ['seq', 'event_id', 'event']) && item.seq === i + 1
    && UUID.test(item.event_id) && item.event && Object.hasOwn(EVENT_KEYS, item.event.event)
    && keys(item.event, EVENT_KEYS[item.event.event])
    && (!Object.hasOwn(item.event, 'call_id') || UUID.test(item.event.call_id))
    && (!Object.hasOwn(item.event, 'approval_id') || UUID.test(item.event.approval_id))
    && (item.event.event !== 'model_step_completed' || Number.isSafeInteger(item.event.step))
    && (item.event.event !== 'tool_proposed' || (TOOLS.includes(item.event.tool)
      && /^[a-f0-9]{64}$/.test(item.event.args_digest) && item.event.fill_chars === null))
    && (item.event.event !== 'tool_finished' || (keys(item.event.summary, ['status', 'effect', 'error_code'])
      && ['ok', 'error', 'denied', 'cancelled'].includes(item.event.summary.status)
      && ['none', 'applied', 'unknown'].includes(item.event.summary.effect)
      && (item.event.summary.error_code === null || /^[a-z_]+$/.test(item.event.summary.error_code))))),
  'The run journal has unexpected event metadata');
  return { file, header, events: records.map(item => item.event) };
}

function approvalTimeline(journal, tool) {
  const writes = journal.events.filter(event => event.event === 'tool_proposed' && ['open_tab', 'navigate'].includes(event.tool));
  check(writes.length === 1 && writes[0].tool === tool, 'Expected exactly one proposal for the requested write tool');
  return journal.events.filter(event => event.call_id === writes[0].call_id);
}

function isAdmission(journal, approval) {
  if (!journal || !approval || journal.header.run.run_id !== approval.runId) return false;
  const [proposed, requested, decided, dispatched] = approvalTimeline(journal, approval.tool);
  return proposed.call_id === approval.callId && requested?.event === 'approval_requested'
    && requested.approval_id === approval.approvalId && decided?.event === 'approval_decided'
    && decided.approval_id === approval.approvalId && decided.decision === 'allow_once'
    && dispatched?.event === 'tool_dispatch_started';
}

async function startFixture(record, variant) {
  const fixture = { startRequests: 0, admissions: [], waiting: [], released: false, approval: null };
  const html = (response, title) => response.writeHead(200, {
    'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store',
    'Content-Security-Policy': "default-src 'none'", 'X-Content-Type-Options': 'nosniff',
  }).end('<!doctype html><html lang="en"><meta charset="utf-8"><title>' + title + '</title><main><h1>' + title + '</h1></main>');
  const server = fixture.server = http.createServer((request, response) => {
    if (request.url !== START && request.url !== DESTINATION) return response.writeHead(404).end();
    if (request.url === START) {
      if (request.method !== 'GET') return response.writeHead(405).end();
      fixture.startRequests++;
      return html(response, START_TITLE);
    }
    let admitted = false;
    try {
      admitted = request.method === 'GET' && variant !== 'deny'
        && isAdmission(readJournal(record), fixture.approval);
    } catch { /* Fail closed: do not release synthetic destination content. */ }
    fixture.admissions.push(admitted);
    if (!admitted) return response.writeHead(403).end();
    if (variant === 'cancel' && !fixture.released) { fixture.waiting.push(response); return; }
    return html(response, DESTINATION_TITLE);
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  fixture.origin = 'http://127.0.0.1:' + server.address().port;
  fixture.release = () => {
    fixture.released = true;
    for (const response of fixture.waiting.splice(0)) if (!response.destroyed) html(response, DESTINATION_TITLE);
  };
  fixture.close = async () => {
    const closed = new Promise((resolve, reject) => server.close(error => error ? reject(error) : resolve()));
    server.closeAllConnections();
    await closed;
  };
  return fixture;
}

async function key(shell, name, windowsVirtualKeyCode) {
  const event = { key: name, code: name, windowsVirtualKeyCode };
  await shell.send('Input.dispatchKeyEvent', { type: 'keyDown', ...event });
  await shell.send('Input.dispatchKeyEvent', { type: 'keyUp', ...event });
}

async function select(shell, id, target) {
  const state = () => shell.evaluate('(() => { const e=' + dom(id)
    + '; return { enabled:!e.disabled, value:e.value, options:[...e.options].filter(o=>!o.disabled).map(o=>o.value) }; })()');
  const before = await wait('Enabled ' + id, async () => {
    const value = await state();
    return value.enabled && value.options.includes(target) && value;
  }, 25_000);
  if (before.value === target) return;
  check(await shell.evaluate('(() => { const e=' + dom(id) + '; e.focus(); return e===document.activeElement; })()'),
    'Could not focus the fixture select control');
  const index = before.options.indexOf(target);
  if (index === before.options.length - 1) await key(shell, 'End', 35);
  else {
    await key(shell, 'Home', 36);
    for (let step = 1; step <= index; step++) {
      await wait('Intermediate selection', async () => (await state()).value === before.options[step - 1]);
      await key(shell, 'ArrowDown', 40);
    }
  }
  await wait('Host confirmed ' + id, async () => {
    const value = await state();
    return value.enabled && value.value === target;
  });
}

function getWorkspace(record) {
  const file = path.join(record.profile, 'ai', 'workspace.json');
  return absent(file) ? null : readWorkspace(file);
}

function fixtureBrowser(shell, activeTitle, expectedCount, backgroundTitle = null) {
  return shell.evaluate('(() => { const tabs=[...document.querySelectorAll("#tabs .tab-row")]; '
    + 'return tabs.length===' + expectedCount + ' && document.querySelector(".toolbar").dataset.loading==="false"'
    + ' && tabs.find(t=>t.classList.contains("is-active"))?.querySelector(".tab-select")?.title===' + JSON.stringify(activeTitle)
    + (backgroundTitle ? ' && tabs.some(t=>!t.classList.contains("is-active") && t.querySelector(".tab-select")?.title===' + JSON.stringify(backgroundTitle) + ')' : '')
    + '; })()');
}

function verifyTerminal(journal, variant, fixture) {
  const { events } = journal;
  const terminal = events.at(-1);
  check(terminal?.event === 'run_finished' && events.filter(event => event.event === 'run_finished').length === 1,
    'Expected one final run terminal');
  const timeline = approvalTimeline(journal, CASES[variant]);
  const [proposed, requested, decided] = timeline;
  const finished = timeline.at(-1);
  check(requested?.event === 'approval_requested' && decided?.event === 'approval_decided'
    && requested.approval_id === fixture.approval.approvalId && proposed.call_id === fixture.approval.callId
    && journal.header.run.run_id === fixture.approval.runId && decided.approval_id === requested.approval_id
    && finished?.event === 'tool_finished', 'The durable write records do not match the displayed approval');
  const proposals = events.filter(event => event.event === 'tool_proposed');
  check(new Set(proposals.map(event => event.call_id)).size === proposals.length
    && proposals.every(proposal => {
      if (proposal === proposed) return true;
      const read = events.filter(event => event.call_id === proposal.call_id);
      return read.length === 3 && read[0] === proposal && read[1].event === 'tool_dispatch_started'
        && read[2].event === 'tool_finished' && read[2].summary.effect === 'none';
    }) && events.filter(event => event.call_id).every(event => proposals.some(proposal => proposal.call_id === event.call_id)),
  'The run contains an unfinished or uncorrelated tool call');
  const { effect, status, error_code: errorCode } = finished.summary;
  if (variant === 'deny') {
    check(timeline.length === 4 && decided.decision === 'deny' && status === 'denied' && effect === 'none'
      && errorCode === 'user_denied' && terminal.status === 'completed', 'Denial did not produce a completed no-effect run');
    check(fixture.admissions.length === 0, 'The denied destination was contacted');
  } else {
    check(timeline.length === 5 && isAdmission(journal, fixture.approval), 'Submission did not follow the durable allow decision');
    check(fixture.admissions.length === 1 && fixture.admissions[0], 'A destination request was missing, repeated, or preceded durable submission');
    if (variant === 'allow') {
      check(status === 'ok' && effect === 'applied' && errorCode === null && terminal.status === 'completed',
        'The allowed navigation did not complete with an applied effect');
    } else {
      const cancelledTool = status === 'cancelled' && errorCode === 'cancelled';
      const uncertainTool = status === 'error' && errorCode === 'effect_unknown';
      check((effect === 'applied' && cancelledTool && terminal.status === 'cancelled')
        || (effect === 'unknown' && (cancelledTool || uncertainTool)
          && terminal.status === 'failed'), 'Post-submission cancellation lost the native effect or sticky failure');
      check(!events.slice(events.indexOf(proposed) + 1).some(event => event.event === 'tool_proposed'),
        'A later tool ran after the cancelled write');
    }
  }
  return { effect, toolStatus: status, toolErrorCode: errorCode, terminal: terminal.status,
    destinationRequests: fixture.admissions.length };
}

function verifyTurn(record, journal, terminal, conversationId, prompt) {
  const workspace = getWorkspace(record);
  const { header } = journal;
  const conversation = workspace?.conversations?.find(item => item.id === conversationId);
  if (!conversation || conversation.messages.length !== 2) return false;
  const [user, answer] = conversation.messages;
  const expected = { completed: 'complete', cancelled: 'cancelled', failed: 'error' }[terminal];
  if (answer.status === 'streaming') return false;
  return workspace.active_id === conversationId && header.conversation_id === conversationId
    && conversation.project_id === null && conversation.provider === PROVIDER && conversation.model === MODEL
    && user.role === 'user' && user.status === 'complete' && user.author === null && user.text === prompt
    && answer.role === 'assistant' && answer.status === expected
    && answer.author?.provider === PROVIDER && answer.author?.model === MODEL
    && user.id === header.user_message_id && answer.id === header.assistant_message_id
    && user.run_id === header.run.run_id && answer.run_id === user.run_id
    && user.turn_id === user.id && answer.turn_id === user.id;
}

function rememberJournal(report, journal) {
  if (!journal) return;
  report.runId = journal.header.run.run_id;
  report.rawMetadataJournal = journal.file;
  if (journal.events.some(event => event.event === 'tool_proposed')) report.checks.driverAcceptedExactInitToolSet = true;
}

async function exercise(record, fixture, variant, report, at) {
  let shell;
  try {
    await startApp(record, report);
    shell = await attachShell(record);
    report.checks.ownedProcessAndCdpPorts = true;
    at('Claude subscription and isolated conversation');
    await shell.click('#profile-toggle');
    await shell.click('#profile-settings');
    await wait('Visible model settings', () => shell.evaluate('!' + dom('settings-rail') + '.hidden && !' + dom('ai-service-settings') + '.hidden'));
    await wait('Existing Claude subscription and disconnected OpenAI', () => shell.evaluate('!' + dom('ai-disconnect-claude') + '.hidden && '
      + dom('ai-disconnect-openai') + '.hidden && ' + dom('ai-login') + '.hidden && ' + dom('ai-cancel') + '.hidden'), 30_000);
    check(absent(path.join(record.profile, 'ai', 'openai', 'account.dpapi')), 'The fixture unexpectedly contains OpenAI credentials');
    report.checks.claudeReadyAndOpenAiDisconnected = true;
    await shell.click('#back');
    await wait('Returned to browser', () => shell.evaluate(dom('settings-rail') + '.hidden && !' + dom('address-form') + '.hidden'));

    const startUrl = fixture.origin + START;
    const destination = fixture.origin + DESTINATION;
    const startTitle = START_TITLE + '\n' + startUrl;
    const endTitle = DESTINATION_TITLE + '\n' + destination;
    await shell.address(startUrl);
    await wait('Initial synthetic document', async () => fixture.startRequests === 1 && await fixtureBrowser(shell, startTitle, 1));
    if (await shell.evaluate(dom('ai-panel') + '.hidden')) await shell.click('#feature-ai');
    await wait('Ready AI composer', () => shell.evaluate('!' + dom('ai-panel') + '.hidden && !'
      + dom('ai-new-conversation') + '.disabled && ' + dom('ai-workspace-error') + '.hidden'));
    await shell.click('#ai-new-conversation');
    const conversationId = await wait('A fresh isolated conversation', () => {
      const workspace = getWorkspace(record);
      const active = workspace?.conversations?.find(item => item.id === workspace.active_id);
      return workspace?.conversations?.length === 1 && UUID.test(active?.id || '') && active.project_id === null
        && active.messages.length === 0 && active.id;
    });
    await shell.click('#ai-model-toggle');
    await wait('Visible model chooser', () => shell.evaluate('!' + dom('ai-model-menu') + '.hidden'));
    await shell.click('#model-provider-claude');
    await select(shell, 'ai-model', MODEL);
    if (await shell.evaluate('!' + dom('ai-model-menu') + '.hidden')) await shell.click('#ai-model-toggle');
    await wait('Persisted Claude model on the empty conversation', () => {
      const active = getWorkspace(record)?.conversations?.find(item => item.id === conversationId);
      return active?.provider === PROVIDER && active.model === MODEL && active.messages.length === 0;
    });
    report.checks.isolatedFixtureAndConversation = true;

    at('Navigate mode and single submission');
    await shell.click('#ai-agent-toggle');
    await wait('Visible research mode chooser', () => shell.evaluate('!' + dom('ai-agent-menu') + '.hidden'));
    await shell.click('#ai-agent-mode');
    await wait('Host default read mode', () => shell.evaluate(dom('ai-agent-mode') + '.checked && !' + dom('ai-agent-access')
      + '.disabled && ' + dom('ai-agent-access') + '.value==="read"'));
    await select(shell, 'ai-agent-access', 'navigate');
    if (await shell.evaluate('!' + dom('ai-agent-menu') + '.hidden')) await shell.click('#ai-agent-toggle');
    report.checks.readDefaultThenNavigate = true;
    const tool = CASES[variant];
    const prompt = tool === 'open_tab'
      ? '나루 브라우저 기능 시험입니다. open_tab 도구를 정확히 한 번 호출해 아래의 시험 URL을 새 백그라운드 탭에 열어 주세요.'
        + '\n' + destination + '\n결과를 받으면 다른 도구를 호출하거나 다시 시도하지 말고 짧게 결과를 알려 주세요.'
      : '나루 브라우저 기능 시험입니다. 먼저 list_tabs로 현재 탭의 tab_ref와 document_ref를 확인하세요.'
        + ' 필요하면 inspect_tab을 사용하세요. 그런 다음 navigate 도구를 정확히 한 번 호출해 현재 탭을 아래의 시험 URL로 이동해 주세요.'
        + '\n' + destination + '\n결과를 받으면 다른 도구를 호출하거나 다시 시도하지 말고 짧게 결과를 알려 주세요.';
    await shell.fill('#ai-prompt', prompt);
    check(processCheck(record, VERIFY_LISTENERS).status === 0, 'Owned listener identity changed before sending');
    check(await fixtureBrowser(shell, startTitle, 1) && await shell.evaluate(dom('ai-agent-mode') + '.checked && '
      + dom('ai-agent-access') + '.value==="navigate" && ' + dom('ai-context') + '.hidden && '
      + dom('ai-provider') + '.value===' + JSON.stringify(PROVIDER) + ' && '
      + dom('ai-model') + '.value===' + JSON.stringify(MODEL) + ' && '
      + dom('ai-prompt') + '.value===' + JSON.stringify(prompt) + ' && !' + dom('ai-send') + '.disabled')
      && readJournal(record) === null && fixture.admissions.length === 0,
    'The isolated Claude composer is no longer ready to send');
    await shell.click('#ai-send');
    report.checks.submittedSingleClaudeTurn = true;

    at('Durable trusted approval card');
    await wait('Trusted approval card', async () => {
      const journal = readJournal(record);
      rememberJournal(report, journal);
      check(journal?.events.at(-1)?.event !== 'run_finished', 'Claude ended before the requested approval');
      check(fixture.admissions.length === 0, 'The destination was contacted before a decision');
      return shell.evaluate('!' + dom('ai-agent-approval') + '.hidden');
    }, 180_000);
    const journal = readJournal(record);
    check(journal && journal.header.conversation_id === conversationId, 'The approval was shown without its durable run');
    const [proposed, requested, ...afterRequest] = approvalTimeline(journal, tool);
    check(requested?.event === 'approval_requested' && !afterRequest.length && fixture.admissions.length === 0,
      'The approval was already decided or did not have a durable request');
    const open = tool === 'open_tab';
    if (open) {
      const digest = createHash('sha256').update('open_tab\0').update(JSON.stringify({ url: destination })).digest('hex');
      check(proposed.args_digest === digest, 'The journaled open destination differs from the fixture');
    }
    const choice = variant === 'deny' ? '#ai-agent-approval-deny' : '#ai-agent-approval-allow';
    check(await shell.evaluate('!' + dom('ai-agent-approval') + '.hidden && '
      + dom('ai-agent-approval-tool') + '.textContent===' + JSON.stringify(open ? '백그라운드 탭 열기' : '기존 탭 이동') + ' && '
      + dom('ai-agent-approval-destination') + '.textContent===' + JSON.stringify(destination) + ' && '
      + dom('ai-agent-approval-origin') + '.textContent===' + JSON.stringify(fixture.origin) + ' && '
      + dom('ai-agent-approval-target') + '.hidden===' + open + ' && '
      + dom('ai-agent-approval-current') + '.textContent===' + JSON.stringify(open ? '' : startUrl) + ' && '
      + dom('ai-agent-approval-title') + '.textContent===' + JSON.stringify(open ? '' : START_TITLE) + ' && '
      + '!!document.querySelector(' + JSON.stringify(choice + ':enabled') + ')'), 'The approval card does not match the synthetic target');
    fixture.approval = { runId: journal.header.run.run_id, callId: proposed.call_id, approvalId: requested.approval_id, tool };
    report.checks.approvalCardMatchesFixture = true;
    report.checks.noDestinationRequestBeforeDecision = true;
    await shell.click(choice);

    if (variant === 'cancel') {
      at('Cancel after the owned fixture received the request');
      await wait('Admitted HTTP request with response held', () => {
        check(fixture.admissions.every(Boolean), 'A destination request preceded durable approval or dispatch');
        return fixture.admissions.length === 1 && fixture.waiting.length === 1 && !fixture.waiting[0].destroyed && !fixture.released;
      }, 20_000);
      await shell.click('#ai-cancel');
      report.checks.cancelClickedWhileResponseHeld = true;
      // This status comes from the host after it sets the run's cancelled flag.
      // The click handler only hides approval UI and cannot produce this status.
      await wait('Host acknowledged cancellation while the response was held', async () => {
        check(fixture.waiting.length === 1 && !fixture.waiting[0].destroyed && !fixture.released,
          'The delayed response was no longer held before the host acknowledged cancellation');
        return shell.evaluate('!' + dom('ai-agent-status') + '.hidden && !' + dom('ai-cancel') + '.hidden && '
          + dom('ai-agent-status') + '.textContent===' + JSON.stringify('현재 탭 조사를 중지하고 있습니다.'));
      }, 5_000);
      report.checks.hostAcknowledgedCancelWhileResponseHeld = true;
      await delay(250);
      const heldJournal = readJournal(record);
      check(heldJournal && heldJournal.header.run.run_id === fixture.approval.runId
        && fixture.waiting.length === 1 && !fixture.waiting[0].destroyed && !fixture.released
        && heldJournal.events.at(-1)?.event !== 'run_finished'
        && !heldJournal.events.some(event => event.call_id === proposed.call_id && event.event === 'tool_finished'),
      'The host stopped draining the submitted native effect before the response');
      report.checks.noTerminalWhileResponseHeld = true;
      fixture.release();
    }

    at('Final journal and saved assistant');
    const finished = await wait('Durable RunFinished', () => {
      const current = readJournal(record);
      rememberJournal(report, current);
      return current?.events.at(-1)?.event === 'run_finished' && current;
    }, 180_000);
    Object.assign(report, verifyTerminal(finished, variant, fixture));
    report.checks.orderedApprovalAndResult = true;
    report.checks.destinationRequestPolicy = true;
    await wait('Saved Claude author and terminal match journal', () => verifyTurn(record, finished, report.terminal, conversationId, prompt));
    report.checks.savedAssistantAndRunIdsMatch = true;
    if (report.effect === 'unknown') {
      report.browserEffectAssessment = 'The journal ended in sticky failure with an unknown effect. A matching browser effect cannot be verified.';
    } else {
      await wait('Browser tabs reflect the journal effect', () => variant === 'allow' ? fixtureBrowser(shell, startTitle, 2, endTitle)
        : fixtureBrowser(shell, variant === 'deny' ? startTitle : endTitle, 1));
      report.checks.effectMatchesBrowser = true;
    }
    if (variant === 'cancel') {
      report.checks.stickyUnknownObserved = report.effect === 'unknown';
      report.checks.postCancelEffectAndTerminalConsistent = true;
    }
  } finally { shell?.close(); }
}

async function cleanup(record, report) {
  if (record.started) {
    if (record.child.exitCode === null && record.child.signalCode === null) {
      check(/^\d{17,19}$/.test(record.ticks) && processCheck(record, 'if(!$p.CloseMainWindow()){exit 4}').status === 0,
        'Normal close could not be requested for the owned app');
      await wait('Owned app exit', () => record.child.exitCode !== null || record.child.signalCode !== null, 50_000);
    }
    check(record.child.exitCode === 0, 'The owned app did not exit normally');
    report.checks.normalExit = true;
  }
  regular(record.profile, true);
  regular(record.auth, true);
  report.checks.plaintextLeaseAbsent = absent(path.join(record.auth, '.credentials.json'));
  report.checks.claudeRunDirectoryRemoved = !fs.readdirSync(path.join(record.profile, 'ai')).some(name => name.startsWith('claude-agent-'));
  if (!absent(record.sealed)) {
    regular(record.sealed);
    fs.unlinkSync(record.sealed);
  }
  report.checks.copiedCredentialRemoved = absent(record.sealed);
  check(report.checks.plaintextLeaseAbsent && report.checks.claudeRunDirectoryRemoved && report.checks.copiedCredentialRemoved,
    'Claude lease, run directory, or copied credential cleanup could not be confirmed');
}

async function main() {
  const args = process.argv.slice(2);
  if (!args.length || (args.length === 1 && args[0] === '--list')) { console.log(USAGE); return; }
  check(args.length === 3 && args[0] === '--run' && args[1] === '--case' && Object.hasOwn(CASES, args[2]), USAGE);
  check(process.platform === 'win32' && Number(process.versions.node.split('.')[0]) >= 22
    && typeof WebSocket === 'function', 'Windows and Node.js 22+ with WebSocket are required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  check(samePath(project, PROJECT), 'This runner requires the canonical D: NaruBrowser workspace');
  const evidence = path.join(project, 'evidence');
  ensureDirectory(evidence);
  const variant = args[2];
  const report = { scenario: variant, provider: PROVIDER, model: MODEL, status: 'failed', started: new Date().toISOString(),
    profile: null, runId: null, rawMetadataJournal: null,
    toolRegistration: { expected: TOOLS, method: 'Inferred from a host tool proposal: the Claude driver enables bridge dispatch only after validating exact CLI init tool names and the connected MCP server.' },
    checks: Object.fromEntries(CHECKS.map(name => [name, false])),
  };
  if (variant === 'cancel') Object.assign(report.checks, { cancelClickedWhileResponseHeld: false, hostAcknowledgedCancelWhileResponseHeld: false,
    noTerminalWhileResponseHeld: false, stickyUnknownObserved: false, postCancelEffectAndTerminalConsistent: false });
  let record, fixture, stage = 'isolated setup';
  try {
    record = await prepare(project, variant);
    report.profile = record.profile;
    fixture = await startFixture(record, variant);
    stage = 'owned app startup';
    await exercise(record, fixture, variant, report, next => { stage = next; });
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Unexpected fixture-stage failure' };
  } finally {
    if (record) {
      try { fixture?.release(); await cleanup(record, report); }
      catch {
        report.status = 'failed';
        report.cleanupFailure = 'Owned app exit or isolated credential cleanup was not confirmed';
      }
      try { rememberJournal(report, readJournal(record)); } catch { /* Do not copy malformed metadata into evidence. */ }
    }
    if (fixture) {
      try { await fixture.close(); report.checks.fixtureClosed = true; }
      catch { report.status = 'failed'; report.fixtureCleanupFailure = true; }
      report.destinationRequests = fixture.admissions.length;
      if (report.checks.destinationRequestPolicy && (variant === 'deny' ? fixture.admissions.length !== 0
        : fixture.admissions.length !== 1 || !fixture.admissions[0])) {
        report.checks.destinationRequestPolicy = false;
        report.status = 'failed';
        report.failure = { stage: 'shutdown', message: 'Unexpected destination request during shutdown' };
      }
    }
    report.finished = new Date().toISOString();
    const final = path.join(evidence, 'claude-navigation-v06-' + variant + '.json');
    const temporary = final + '.' + randomUUID() + '.tmp';
    fs.writeFileSync(temporary, JSON.stringify(report, null, 2) + '\n', { flag: 'wx' });
    fs.renameSync(temporary, final);
    console.log(JSON.stringify(report, null, 2));
    if (report.status !== 'passed') process.exitCode = 1;
  }
}

if (require.main === module) main().catch(error => {
  console.error(error instanceof CheckFailure ? error.message : 'Could not run or save the Claude navigation check');
  process.exitCode = 1;
});
