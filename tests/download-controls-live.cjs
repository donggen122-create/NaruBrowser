'use strict';

// Windows 0.7 download QA draft. The compiled 0.6 UI lacks these controls.
// Run one named case on the integrated 0.7 debug build. No provider UI or IPC injection.
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const net = require('node:net');
const { once } = require('node:events');
const { createHash, randomUUID } = require('node:crypto');
const { spawn, spawnSync } = require('node:child_process');
const { setTimeout: delay } = require('node:timers/promises');
const { Cdp, until } = require('./native-smoke.cjs');

const PROJECT = fs.realpathSync.native(path.resolve(__dirname, '..'));
const SHELL = 'https://naru.localhost/shell';
const INDEX = '/download-controls-fixture.html';
const RESTART_REASON = '브라우저 재시작으로 다운로드가 중단되었습니다.';
const UUID = /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/;
const CHUNK = 64 * 1024;
const HOLD_AFTER = 12 * CHUNK;
const PAYLOAD = Buffer.alloc(2 * 1024 * 1024);
let fixtureSeed = 0x51da9e37;
for (let i = 0; i < PAYLOAD.length; i++) {
  fixtureSeed ^= fixtureSeed << 13;
  fixtureSeed ^= fixtureSeed >>> 17;
  fixtureSeed ^= fixtureSeed << 5;
  PAYLOAD[i] = fixtureSeed & 255;
}
const SMALL = PAYLOAD.subarray(0, CHUNK);
const ROUTES = Object.freeze({
  range: { mode: 'hold', file: 'naru-qa-range.bin' },
  'no-range': { mode: 'ignore-range', file: 'naru-qa-no-range.bin' },
  disconnect: { mode: 'abort', file: 'naru-qa-disconnect.bin' },
  'paused-cancel': { mode: 'hold', file: 'naru-qa-paused-cancel.bin' },
  completed: { mode: 'small', file: 'naru-qa-completed.bin' },
  interrupted: { mode: 'dead', file: 'naru-qa-interrupted.bin' },
  unfinished: { mode: 'hold', file: 'naru-qa-unfinished.bin' },
  'live-delete': { mode: 'hold', file: 'naru-qa-live-delete.bin' },
  folder: { mode: 'small', file: 'naru-qa-default-folder.bin' },
  'same-a': { mode: 'hold', file: 'naru-qa-same.bin' },
  'same-b': { mode: 'hold', file: 'naru-qa-same.bin' },
  'same-url': { mode: 'hold', file: 'naru-qa-same-url.bin' },
});
const CASES = Object.freeze({
  range: ['range'],
  'no-range': ['no-range'],
  disconnect: ['disconnect'],
  'paused-cancel': ['paused-cancel'],
  history: ['completed', 'paused-cancel', 'interrupted', 'unfinished', 'live-delete'],
  folder: ['folder'],
  'same-filename': ['same-a', 'same-b'],
  'same-url': ['same-url'],
});
const UI_IDS = ['feature-downloads', 'downloads-panel', 'download-count', 'download-folder',
  'downloads-open-folder', 'downloads-choose-folder', 'downloads-error', 'download-list',
  'downloads-history-search-form', 'downloads-history-search', 'downloads-history-list',
  'downloads-history-delete', 'downloads-history-delete-confirm', 'downloads-history-delete-count',
  'downloads-history-delete-apply'];
const USAGE = 'node tests/download-controls-live.cjs --run --case <' + Object.keys(CASES).join('|') + '>';
const FOLDER_MANUAL = [
  'Use agent-desktop to identify the native folder dialog owned by the recorded QA window and choose a fresh folder under its D: QA directory.',
  'Exercise picker cancellation and controlled validation/save failures. Confirm the old path remains in the shell and after a normal restart.',
  'Confirm a successful choice applies to downloads from an already-open tab and a new tab, remains after restart, and leaves a transfer started earlier at its reserved path.',
];

class CheckFailure extends Error {
  constructor(message) { super(message); this.fatal = true; }
}
function check(value, message) { if (!value) throw new CheckFailure(message); }
const samePath = (a, b) => a.toLowerCase() === b.toLowerCase();
const hash = bytes => createHash('sha256').update(bytes).digest('hex');
const routeUrl = name => '/download/' + name;
const expectedBytes = name => ROUTES[name].mode === 'small' ? SMALL : PAYLOAD;
const activeState = state => ['receiving', 'paused', 'interrupted_resumable'].includes(state);
let interrupted = false;

async function wait(label, predicate, timeout = 15_000, closing = false) {
  try {
    return await until(label, () => {
      check(closing || !interrupted, 'Download QA was interrupted');
      return predicate();
    }, timeout);
  }
  catch (error) {
    if (error instanceof CheckFailure) throw error;
    throw new CheckFailure(label + ' was not confirmed');
  }
}

function regular(file, directory = false) {
  const stat = fs.lstatSync(file);
  check((directory ? stat.isDirectory() : stat.isFile()) && samePath(fs.realpathSync(file), file),
    'A QA path is redirected or has the wrong type');
  return stat;
}

function ensureDirectory(directory) {
  if (!fs.existsSync(directory)) fs.mkdirSync(directory);
  regular(directory, true);
}

function confinedFile(folder, candidate) {
  check(typeof candidate === 'string' && path.isAbsolute(candidate)
    && samePath(path.resolve(candidate), candidate) && samePath(path.dirname(candidate), folder),
  'A download target is outside the owned fixture folder');
  regular(folder, true);
  return candidate;
}

function fileFingerprint(file, maximum = PAYLOAD.length) {
  const stat = regular(file);
  check(stat.size <= maximum, 'An owned fixture file exceeded the expected size');
  return { bytes: stat.size, sha256: hash(fs.readFileSync(file)) };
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
    } catch { /* Reserve a different pair before spawning. */ }
    finally { await Promise.all(servers.map(server => new Promise(resolve => server.close(resolve)))); }
  }
  throw new CheckFailure('No adjacent loopback debug ports are available');
}

function childEnv(temp) {
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) =>
    !/^(NARU_TEST_|NARU_DL_QA_|WEBVIEW2_|ANTHROPIC_|OPENAI_|CODEX_|CLAUDE_|CLAUDECODE$|TEMP$|TMP$)/i.test(key)));
  return { ...env, TEMP: temp, TMP: temp };
}

function appEnv(context, port) {
  const windows = process.env.SystemRoot;
  check(windows && path.isAbsolute(windows), 'The Windows system directory is unavailable');
  const env = Object.fromEntries(Object.entries(childEnv(context.temp)).filter(([key]) => !/^PATH$/i.test(key)));
  // Limit PATH discovery to Windows system executables. USERPROFILE is left
  // alone: on WebView2 157 a redirected USERPROFILE keeps the shell environment
  // from opening its debug listener (the page environment still opens its own),
  // so this runner could never attach. Like the other native runners, this one
  // makes no provider request.
  return { ...env, PATH: [path.join(windows, 'System32'), windows].join(path.delimiter),
    NARU_TEST_CDP_PORT: String(port), NARU_TEST_DOWNLOAD_TRACE: path.join(context.profile, 'download-start-trace.log') };
}

const LISTENERS = [
  '$rows=netstat.exe -ano -p tcp;',
  'foreach($port in $env:NARU_DL_QA_PORTS.Split(",")){',
  '  $pattern="^\\s*TCP\\s+127\\.0\\.0\\.1:$port\\s+0\\.0\\.0\\.0:0\\s+\\S+\\s+(\\d+)\\s*$";',
  '  $matchesFound=@($rows | Select-String -Pattern $pattern); if($matchesFound.Count -ne 1){exit 4};',
  '  $listener=[int]$matchesFound[0].Matches[0].Groups[1].Value; $owned=$false;',
  '  for($depth=0;$depth -lt 8;$depth++){',
  '    $current=Get-CimInstance Win32_Process -Filter "ProcessId = $listener";',
  '    if(!$current -or ($depth -eq 0 -and $current.Name -ine "msedgewebview2.exe")',
  '      -or $current.CreationDate.ToUniversalTime().Ticks -lt [long]$ticks){exit 5};',
  '    if($current.ParentProcessId -eq $p.Id){$owned=$true;break};',
  '    $listener=[int]$current.ParentProcessId;',
  '  }; if(!$owned){exit 6};',
  '}',
].join(' ');

function processCheck(record, action) {
  const identity = "$ErrorActionPreference='Stop'; $p=Get-Process -Id ([int]$env:NARU_DL_QA_PID); "
    + '$null=$p.Handle; if($p.Path -ine $env:NARU_DL_QA_EXE){exit 2}; '
    + '$ticks=$p.StartTime.ToUniversalTime().Ticks.ToString(); '
    + 'if($env:NARU_DL_QA_TICKS -and $ticks -cne $env:NARU_DL_QA_TICKS){exit 3}; ';
  return spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', identity + action], {
    encoding: 'utf8', windowsHide: true, timeout: 8_000,
    env: { ...childEnv(record.temp), NARU_DL_QA_PID: String(record.child.pid), NARU_DL_QA_EXE: record.app,
      NARU_DL_QA_TICKS: record.ticks || '', NARU_DL_QA_PORTS: record.ports.join(',') },
  });
}

async function launch(context) {
  const record = { app: context.app, temp: context.temp, ports: await reservePorts(), sockets: [], started: false };
  context.record = record;
  record.child = spawn(record.app, ['--profile', context.profile], {
    cwd: context.project, stdio: 'ignore', windowsHide: true,
    env: appEnv(context, record.ports[0]),
  });
  record.child.on('error', () => {});
  await once(record.child, 'spawn');
  record.started = true;
  const result = processCheck(record, '$ticks');
  record.ticks = result.stdout?.trim();
  check(result.status === 0 && /^\d{17,19}$/.test(record.ticks), 'Could not identify the owned application process');
  record.identity = { pid: record.child.pid, startTicks: record.ticks, ports: record.ports, listenersVerified: false, normalExit: false };
  context.report.processes.push(record.identity);
  await wait('Owned WebView2 listeners', () => processCheck(record, LISTENERS).status === 0, 30_000);
  record.identity.listenersVerified = true;
  return record;
}

async function attach(record, port, url) {
  check(record.ports.includes(port) && processCheck(record, LISTENERS).status === 0,
    'WebView2 listener ownership changed before connecting');
  const socket = await wait('Owned CDP page', async () => {
    const response = await fetch('http://127.0.0.1:' + port + '/json/list', {
      redirect: 'error', signal: AbortSignal.timeout(1000),
    });
    if (!response.ok) return null;
    const data = await response.json();
    const target = Array.isArray(data) && data.find(item => item.type === 'page' && item.url === url && item.webSocketDebuggerUrl);
    if (!target) return null;
    const ws = new URL(target.webSocketDebuggerUrl);
    check(ws.protocol === 'ws:' && ws.hostname === '127.0.0.1' && Number(ws.port) === port
      && !ws.username && !ws.password && ws.pathname.startsWith('/devtools/page/'), 'Unexpected CDP target endpoint');
    const candidate = await Cdp.connect(target, [port]);
    try {
      if (await candidate.evaluate('location.href===' + JSON.stringify(url) + ' && document.readyState==="complete"')) return candidate;
    } catch { /* The target may still be initializing. */ }
    candidate.close();
    return null;
  }, 25_000);
  record.sockets.push(socket);
  check(processCheck(record, LISTENERS).status === 0, 'WebView2 listener ownership changed after connecting');
  return socket;
}

async function stop(context) {
  const record = context.record;
  if (!record) return;
  record.sockets.forEach(socket => socket.close());
  record.sockets.length = 0;
  if (!record.started) { context.record = null; return; }
  try {
    if (record.child.exitCode === null && record.child.signalCode === null) {
      check(/^\d{17,19}$/.test(record.ticks)
        && processCheck(record, 'if(!$p.CloseMainWindow()){exit 7}').status === 0, 'Owned window did not accept normal close');
      await wait('Owned app normal exit', () => record.child.exitCode !== null || record.child.signalCode !== null, 25_000, true);
    }
    check(record.child.exitCode === 0, 'Owned application did not exit normally');
    if (record.identity) record.identity.normalExit = true;
  } finally {
    if (record.child.exitCode === null && record.child.signalCode === null) record.child.unref();
    context.record = null;
  }
}

async function startFixture(names) {
  const requests = [];
  const streams = new Set();
  const released = new Set();
  const index = '<!doctype html><meta charset="utf-8"><title>Naru download controls fixture</title><main>'
    + names.map(name => '<p><a id="fixture-' + name + '" href="' + routeUrl(name) + '">Download ' + name + '</a></p>').join('')
    + '</main>';
  let shuttingDown = false;
  const server = http.createServer((request, response) => {
    if (request.method !== 'GET') { response.writeHead(405).end(); return; }
    if (request.url === INDEX) {
      response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store',
        'Content-Security-Policy': "default-src 'none'" }).end(index);
      return;
    }
    const name = names.find(item => routeUrl(item) === request.url);
    if (!name) { response.writeHead(404).end(); return; }
    if (requests.length >= 64) { response.writeHead(429).end(); return; }

    const { mode, file } = ROUTES[name];
    const body = expectedBytes(name);
    const attempt = requests.filter(item => item.route === name).length + 1;
    const rangeHeader = request.headers.range;
    const range = typeof rangeHeader === 'string' && /^bytes=(\d{1,8})-$/.exec(rangeHeader);
    const offset = range ? Number(range[1]) : null;
    const invalidRange = rangeHeader !== undefined && (offset === null || offset >= body.length);
    const gone = mode === 'dead' && attempt > 1;
    const status = gone ? 404 : invalidRange ? 416 : offset !== null && mode !== 'ignore-range' ? 206 : 200;
    const firstByte = status === 206 ? offset : 0;
    const entry = { route: name, attempt, rangeRequested: rangeHeader !== undefined,
      rangeOffset: offset, status, contentRange: status === 206 ? 'bytes ' + firstByte + '-' + (body.length - 1) + '/' + body.length : null,
      bodyBytes: 0, end: 'open' };
    requests.push(entry);
    if (status === 404 || status === 416) {
      response.writeHead(status, status === 416 ? { 'Content-Range': 'bytes */' + body.length } : {}).end();
      entry.end = 'http-error';
      return;
    }

    const headers = {
      'Content-Type': 'application/octet-stream', 'Content-Disposition': 'attachment; filename="' + file + '"',
      'Content-Length': body.length - firstByte, 'Cache-Control': 'no-store',
      'Accept-Ranges': mode === 'ignore-range' && attempt > 1 ? 'none' : 'bytes',
      'ETag': '"naru-download-fixture-v1"', 'Last-Modified': 'Wed, 21 Oct 2015 07:28:00 GMT',
      'X-Content-Type-Options': 'nosniff',
    };
    if (entry.contentRange) headers['Content-Range'] = entry.contentRange;
    response.writeHead(status, headers);
    let timer;
    const finish = () => { clearInterval(timer); streams.delete(response); };
    response.on('error', finish);
    response.once('finish', () => { entry.end = 'response-finished'; finish(); });
    response.once('close', () => {
      if (entry.end === 'open') entry.end = shuttingDown ? 'fixture-closed' : 'client-disconnected';
      finish();
    });
    if (mode === 'small') { entry.bodyBytes = body.length; response.end(body); return; }
    streams.add(response);
    response.flushHeaders();
    const firstPartial = attempt === 1 && ['hold', 'ignore-range', 'abort', 'dead'].includes(mode);
    timer = setInterval(() => {
      if (response.destroyed || response.writableEnded || response.writableNeedDrain) return;
      if (firstPartial && entry.bodyBytes >= HOLD_AFTER && !released.has(name)) {
        if (mode === 'abort' || mode === 'dead' || mode === 'ignore-range') {
          entry.end = 'server-aborted';
          response.destroy();
          finish();
        }
        return;
      }
      const start = firstByte + entry.bodyBytes;
      const chunk = body.subarray(start, start + CHUNK);
      entry.bodyBytes += chunk.length;
      if (firstByte + entry.bodyBytes === body.length) { clearInterval(timer); response.end(chunk); }
      else response.write(chunk);
    }, 125);
    timer.unref();
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  server.unref();
  return {
    origin: 'http://127.0.0.1:' + server.address().port,
    requests,
    release: (...routes) => routes.forEach(route => released.add(route)),
    close: async () => {
      shuttingDown = true;
      const stopped = new Promise((resolve, reject) => server.close(error => error ? reject(error) : resolve()));
      streams.forEach(response => response.destroy());
      server.closeAllConnections();
      await stopped;
    },
  };
}

// Observe only the download portion of a genuine native render after forwarding
// it unchanged. All commands go through real DOM input and the built-in shell.
const OBSERVE = '(' + function () {
  const feature = window.naruFeatures;
  if (!feature || typeof feature.render !== 'function') return false;
  const observations = { current: null, trace: [] };
  const pick = item => ({
    record_id: item.record_id, run_id: item.run_id, id: item.id, url: item.url, filename: item.filename,
    path: item.path, state: item.state, received: item.received, total: item.total, error: item.error,
    can_pause: item.can_pause, can_resume: item.can_resume, can_cancel: item.can_cancel,
  });
  window.naruFeatures = Object.freeze({ ...feature, render(payload) {
    const result = feature.render(payload);
    const history = payload?.download_history;
    if (!history || !Array.isArray(history.entries) || !Array.isArray(payload.downloads)) return result;
    const active = payload.downloads.map(pick);
    observations.current = {
      active, history: { ready: history.ready, busy: history.busy, error: history.error, query: history.query,
        offset: history.offset, total: history.total, entries: history.entries.map(pick) },
      folder: payload.download_folder, error: payload.download_error,
    };
    for (const item of active) {
      const sample = { id: item.id, run: item.run_id, state: item.state, received: item.received, canResume: item.can_resume };
      const last = observations.trace.findLast(row => row.run === sample.run && row.id === sample.id);
      if (!last || last.state !== sample.state || last.received !== sample.received || last.canResume !== sample.canResume) {
        observations.trace.push(sample);
        if (observations.trace.length > 512) observations.trace.shift();
      }
    }
    return result;
  } });
  window.naruDownloadQaObservation = observations;
  return true;
}.toString() + ')()';

async function current(shell) {
  const view = await shell.evaluate('window.naruDownloadQaObservation?.current');
  check(!view?.history.error && !view?.error, 'The host reported a download or history error');
  return view;
}

async function init(context, fixture, contentRequired = true) {
  const record = await launch(context);
  const shell = context.shell = await attach(record, record.ports[0], SHELL);
  await wait('Trusted downloads launcher enabled', () => shell.evaluate('!!document.querySelector("#feature-downloads:enabled")'));
  check(await shell.evaluate(JSON.stringify(UI_IDS) + '.every(id=>!!document.getElementById(id))'),
    'The built app does not expose the 0.7 downloads contract');
  check(await shell.evaluate(OBSERVE), 'Could not observe the native download render');
  if (await shell.evaluate('document.getElementById("downloads-panel").hidden')) await shell.click('#feature-downloads');
  if (!(await current(shell))) {
    // A remembered open drawer need not send a panel command on startup.
    if (!(await shell.evaluate('document.getElementById("downloads-panel").hidden'))) {
      await shell.click('#feature-downloads');
      await wait('Drawer closed', () => shell.evaluate('document.getElementById("downloads-panel").hidden'));
      await shell.click('#feature-downloads');
    }
  }
  await wait('Downloads panel and history ready', async () => (await current(shell))?.history.ready
    && await shell.evaluate('!document.getElementById("downloads-panel").hidden'));
  context.report.checks.usesV07Shell = true;
  if (!contentRequired) { context.page = null; return; }
  // Downloads is a full-page settings surface: the address field and the page
  // view exist only on the web surface, so leave it to navigate and come back.
  const url = fixture.origin + INDEX;
  await shell.closeSettings();
  await shell.address(url);
  context.page = await attach(record, record.ports[1], url);
  check(await context.page.evaluate('typeof window.ipc === "undefined"'), 'The fixture page unexpectedly has shell authority');
  await wait('Fixture address committed in the browser', () => shell.evaluate('document.getElementById("address").value==='
    + JSON.stringify(url) + ' && document.querySelector(".toolbar").dataset.loading==="false"'));
  await openDownloads(shell);
}

async function openDownloads(shell) {
  if (await shell.evaluate('document.getElementById("downloads-panel").hidden')) await shell.click('#feature-downloads');
  await wait('Downloads panel visible', () => shell.evaluate('!document.getElementById("downloads-panel").hidden'));
}

function matches(item, fixture, route) { return item.url === fixture.origin + routeUrl(route); }
function sameOperation(a, b) { return a.run_id === b.run_id && a.id === b.id && a.record_id === b.record_id; }
function validOperation(item) { return UUID.test(item.run_id) && UUID.test(item.record_id) && Number.isSafeInteger(item.id) && item.id > 0; }
function showsFilename(shell, selector, filename) {
  return shell.evaluate('document.querySelector(' + JSON.stringify(selector) + ').textContent.includes(' + JSON.stringify(filename) + ')');
}
async function active(context, fixture, route, predicate) {
  return wait('Active ' + route + ' transfer', async () => {
    const row = (await current(context.shell))?.active.find(item => matches(item, fixture, route) && predicate(item));
    return row && await showsFilename(context.shell, '#download-list', row.filename) && row;
  });
}
async function historyEntry(context, fixture, route, predicate) {
  return wait('History state for ' + route, async () => {
    const row = (await current(context.shell))?.history.entries.find(item => matches(item, fixture, route) && predicate(item));
    return row && await showsFilename(context.shell, '#downloads-history-list', row.filename) && row;
  }, 22_000);
}
// The fixture link is clicked with real pointer input on the visible page view,
// then the downloads surface is reopened for observation and controls.
async function clickRoute(context, name) {
  await context.shell.closeSettings();
  await wait('Fixture page presented', () => context.shell.evaluate('document.body.dataset.featureSurface==="web"'));
  await context.page.click('#fixture-' + name);
  await openDownloads(context.shell);
}

async function action(shell, name) {
  const selector = '#download-list [data-action="download-' + name + '"]:enabled:not([hidden])';
  await wait('Single enabled ' + name + ' control', () => shell.evaluate('document.querySelectorAll('
    + JSON.stringify(selector) + ').length===1'));
  await shell.click(selector);
}

function diskHistory(context) {
  const file = path.join(context.profile, 'download-history.json');
  if (!fs.existsSync(file)) return null;
  check(regular(file).size <= 32 * 1024 * 1024, 'The fixture history exceeded the documented storage limit');
  const history = JSON.parse(fs.readFileSync(file, 'utf8'));
  check(history.version === 1 && Array.isArray(history.records) && history.records.length <= 2_000,
    'The persisted history is not the v1 format');
  return history.records;
}

async function persisted(context, row, state) {
  return wait('Durable ' + state + ' history', () => diskHistory(context)?.find(record => record.recordId === row.record_id
    && record.nativeId === row.id && record.runId === row.run_id && record.snapshot.state === state));
}

function fixtureFileProof(target, route) {
  const expected = expectedBytes(route);
  const proof = fileFingerprint(target, expected.length);
  check(proof.bytes === expected.length && proof.sha256 === hash(expected), 'The completed file does not match its fixture bytes');
  return { filename: path.basename(target), ...proof };
}

function payloadProof(context, row, route) {
  const expected = expectedBytes(route).length;
  check(row.state === 'completed' && row.received === expected && (row.total === null || row.total === expected),
    'The completed row did not report the fixture length');
  return fixtureFileProof(confinedFile(context.downloads, row.path), route);
}

function noCompletedFile(context, row, route) {
  const target = confinedFile(context.downloads, row.path);
  if (fs.existsSync(target)) check(regular(target).size < expectedBytes(route).length,
    'A cancelled or interrupted transfer has a full-sized destination file');
}

async function startPaused(context, fixture, route, releaseWhilePaused = false) {
  await clickRoute(context, route);
  const first = await active(context, fixture, route, row => row.state === 'receiving' && row.can_pause);
  check(validOperation(first), 'The active row lacks its current run, work, or history identity');
  const growing = await active(context, fixture, route, row => sameOperation(first, row)
    && row.state === 'receiving' && row.received > first.received && row.can_pause);
  await action(context.shell, 'pause');
  const paused = await active(context, fixture, route, row => sameOperation(first, row) && row.state === 'paused' && row.can_cancel);
  check(paused.received >= growing.received && paused.received < expectedBytes(route).length, 'The paused progress is not a partial transfer');
  await persisted(context, paused, 'paused');
  // A user pause keeps the HTTP response open: WebView2 stops reading it and
  // does not reconnect. Lifting the server hold while paused shows that the
  // reported progress stays put even though more bytes are on offer.
  if (releaseWhilePaused) fixture.release(route);
  const count = fixture.requests.filter(request => request.route === route).length;
  await delay(releaseWhilePaused ? 1_600 : 800);
  const stable = (await current(context.shell))?.active.find(row => sameOperation(paused, row));
  check(stable?.state === 'paused' && stable.received === paused.received && !stable.can_pause
    && fixture.requests.filter(request => request.route === route).length === count, 'Progress or requests advanced while paused');
  return stable;
}

async function trace(shell, row) {
  const samples = await shell.evaluate('window.naruDownloadQaObservation.trace');
  return samples.filter(sample => sample.id === row.id && sample.run === row.run_id);
}

async function verifyRange(context, fixture, route) {
  const paused = await startPaused(context, fixture, route, true);
  context.report.checks.pausedProgressStable = true;
  await active(context, fixture, route, row => sameOperation(paused, row) && row.state === 'paused' && row.can_resume);
  await action(context.shell, 'resume');
  const result = await historyEntry(context, fixture, route,
    row => sameOperation(paused, row) && ['completed', 'interrupted'].includes(row.state));
  const samples = await trace(context.shell, paused);
  const pauseIndex = samples.findIndex(sample => sample.state === 'paused');
  const resumed = pauseIndex >= 0 ? samples.slice(pauseIndex + 1) : [];
  const requests = fixture.requests.filter(request => request.route === route);
  // Either transport is a genuine resume of the same operation: the original
  // response continuing after the pause, or a reconnect at the paused offset.
  const ranged = requests.some(request => request.rangeOffset > 0 && request.status === 206
    && request.contentRange === 'bytes ' + request.rangeOffset + '-' + (PAYLOAD.length - 1) + '/' + PAYLOAD.length);
  const sameResponse = requests.length === 1 && requests[0].status === 200
    && requests[0].end === 'response-finished' && requests[0].bodyBytes === PAYLOAD.length;
  check(resumed.some(sample => sample.state === 'receiving') && result.state === 'completed' && (ranged || sameResponse),
    'The same paused operation did not resume and complete');
  context.report.checks.resumeTransport = ranged ? 'offset-range-206' : 'same-response';
  context.report.files.push(payloadProof(context, result, route));
  await persisted(context, result, result.state);
  context.report.outcome = result.state;
  context.report.transfer = { id: result.id, recordId: result.record_id, pausedBytes: paused.received,
    resumedReceiving: resumed.some(sample => sample.state === 'receiving'), interruptionReasonPresent: !!result.error };
  context.report.checks.sameOperationAndDurableTerminal = true;
}

// A server that drops the response and then answers the offset retry with a
// full HTTP 200 forces the same operation to restart from byte zero.
async function verifyNoRange(context, fixture) {
  const route = 'no-range';
  const result = await disconnect(context, fixture, route);
  const requests = fixture.requests.filter(request => request.route === route);
  check(requests.some(request => request.attempt > 1 && request.rangeOffset > 0 && request.status === 200
    && request.contentRange === null), 'The no-range fixture did not observe an offset request answered with full HTTP 200');
  context.report.outcome = result.state;
  context.report.transfer = { id: result.id, recordId: result.record_id, interruptionReasonPresent: !!result.error,
    requests: requests.map(request => ({ attempt: request.attempt, rangeOffset: request.rangeOffset, status: request.status, end: request.end })) };
  if (result.state === 'completed') {
    let peak = 0, reset = false;
    for (const sample of await trace(context.shell, result)) {
      if (sample.received < peak) reset = true;
      peak = Math.max(peak, sample.received);
    }
    // The restart is fast on loopback; a missed low sample is recorded, not failed.
    context.report.checks.progressResetObserved = reset;
  }
  context.report.checks.sameOperationAndDurableTerminal = true;
}

async function cancelPaused(context, fixture) {
  const route = 'paused-cancel';
  const paused = await startPaused(context, fixture, route);
  await action(context.shell, 'cancel');
  const cancelled = await historyEntry(context, fixture, route, row => sameOperation(paused, row) && row.state === 'cancelled');
  const saved = await persisted(context, cancelled, 'cancelled');
  await delay(1_300); // Longer than one progress flush period.
  const later = await historyEntry(context, fixture, route, row => sameOperation(cancelled, row) && row.state === 'cancelled');
  const after = diskHistory(context).find(record => record.recordId === saved.recordId);
  check(after?.snapshot.state === 'cancelled' && after.snapshot.received === saved.snapshot.received
    && later.received === cancelled.received && !(await current(context.shell)).active.some(row => sameOperation(cancelled, row)),
  'Late progress changed the confirmed cancellation or kept the operation active');
  noCompletedFile(context, cancelled, route);
  context.report.checks.pausedCancellationPersisted = true;
  if (context.report.scenario === 'paused-cancel') {
    context.report.outcome = cancelled.state;
    context.report.transfer = { id: cancelled.id, recordId: cancelled.record_id, pausedBytes: paused.received, finalBytes: cancelled.received };
  }
  return cancelled;
}

async function disconnect(context, fixture, route, requireTerminalInterruption = false) {
  await clickRoute(context, route);
  const start = await historyEntry(context, fixture, route, validOperation);
  await wait('Server interrupted a partial response', () => fixture.requests.some(request =>
    request.route === route && request.end === 'server-aborted' && request.bodyBytes > 0 && request.bodyBytes < PAYLOAD.length));
  const observation = await wait('WebView2 interruption, resume, or terminal', async () => {
    const view = await current(context.shell);
    const row = view?.active.find(item => sameOperation(start, item) && item.state === 'interrupted_resumable' && item.can_resume);
    const terminal = view?.history.entries.find(item => sameOperation(start, item) && !activeState(item.state));
    return row || terminal;
  }, 22_000);
  if (observation.state === 'interrupted_resumable') {
    context.report.checks.resumableInterruptionObserved = true;
    // Some builds start an automatic retry while the command is being rendered.
    const stillResumable = (await current(context.shell)).active.some(row => sameOperation(start, row) && row.can_resume);
    if (stillResumable) { await action(context.shell, 'resume'); context.report.checks.manualResumeRequested = true; }
  }
  const result = await historyEntry(context, fixture, route,
    row => sameOperation(start, row) && ['completed', 'interrupted'].includes(row.state));
  if (result.state === 'completed') {
    check(!requireTerminalInterruption && fixture.requests.some(request => request.route === route
      && request.attempt > 1 && [200, 206].includes(request.status) && request.end === 'response-finished'),
    'A disconnected response appeared to complete without a successful retry');
    context.report.files.push(payloadProof(context, result, route));
  } else {
    check(!!result.error && !(await current(context.shell)).active.some(row => sameOperation(result, row)),
      'A definitive interruption lacked a reason or retained the active operation');
    noCompletedFile(context, result, route);
  }
  await persisted(context, result, result.state);
  if (context.report.scenario === 'disconnect') {
    context.report.transfer = { id: result.id, recordId: result.record_id, firstObservedStateAfterDisconnect: observation.state,
      interruptionReasonPresent: !!result.error };
  }
  return result;
}

async function search(context, query, rows) {
  const shell = context.shell;
  await shell.fill('#downloads-history-search', query);
  await shell.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r' });
  await shell.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
  await wait('History search acknowledged and rendered', async () => {
    const history = (await current(shell))?.history;
    if (!history || history.busy || history.query !== query || history.offset !== 0 || history.total !== rows.length
      || history.entries.length !== rows.length || !rows.every(row => history.entries.some(entry => sameOperation(row, entry)))) return false;
    return shell.evaluate('document.querySelectorAll("#downloads-history-list input[type=checkbox]").length===' + rows.length);
  });
}

async function deleteOne(context, row) {
  const shell = context.shell;
  await shell.click('#downloads-history-list input[type=checkbox]');
  await shell.click('#downloads-history-delete');
  check(await shell.evaluate('!document.getElementById("downloads-history-delete-confirm").hidden'
    + ' && /(^|\\D)1(\\D|$)/.test(document.getElementById("downloads-history-delete-count").textContent)'),
  'The deletion confirmation did not name one selected history record');
  await shell.click('#downloads-history-delete-apply');
  await wait('History deletion saved and rendered', async () => {
    const history = (await current(shell))?.history;
    return history?.total === 0 && !history.busy && diskHistory(context)?.every(record => record.recordId !== row.record_id)
      && await shell.evaluate('!document.querySelector("#downloads-history-list input[type=checkbox]")');
  });
}

async function verifyHistory(context, fixture) {
  await clickRoute(context, 'completed');
  const completed = await historyEntry(context, fixture, 'completed', row => row.state === 'completed');
  const original = payloadProof(context, completed, 'completed');
  context.report.files.push(original);
  await persisted(context, completed, 'completed');
  const cancelled = await cancelPaused(context, fixture);
  const interrupted = await disconnect(context, fixture, 'interrupted', true);
  const unfinished = await startPaused(context, fixture, 'unfinished');
  await stop(context);
  await init(context, fixture);
  const recovered = await historyEntry(context, fixture, 'unfinished',
    row => sameOperation(row, unfinished) && row.state === 'interrupted' && row.error === RESTART_REASON);
  await persisted(context, recovered, 'interrupted');
  for (const row of [completed, cancelled, interrupted]) {
    const stable = await historyEntry(context, fixture, row.url.slice(row.url.lastIndexOf('/') + 1),
      entry => sameOperation(row, entry) && entry.state === row.state && entry.received === row.received && entry.error === row.error);
    await persisted(context, stable, stable.state);
  }
  check((await current(context.shell)).active.length === 0 && await context.shell.evaluate(
    '!document.querySelector("#download-list [data-action], #downloads-history-list [data-action^=download-]")'),
  'Old operations are still active or expose native operation controls');
  payloadProof(context, completed, 'completed');
  context.report.checks.restartPreservedTerminalRecordsAndRecoveredActive = true;

  await search(context, 'NARU-QA-COMPLETED.BIN', [completed]);
  await search(context, '/download/completed', [completed]);
  await deleteOne(context, completed);
  payloadProof(context, completed, 'completed');
  context.report.checks.filenameAndUrlSearchAndSelectedDeletion = true;

  await clickRoute(context, 'live-delete');
  const live = await active(context, fixture, 'live-delete', row => row.state === 'receiving' && row.received > 0);
  check(validOperation(live), 'Missing active history identity before deletion');
  await search(context, '/download/live-delete', [live]);
  await deleteOne(context, live);
  check((await current(context.shell)).active.some(row => row.run_id === live.run_id && row.id === live.id
    && row.state === 'receiving' && row.can_pause && row.can_cancel), 'Deleting active history stopped the native operation');
  fixture.release('live-delete');
  await wait('History-free transfer delivered all HTTP bytes', () => fixture.requests.some(request =>
    request.route === 'live-delete' && request.end === 'response-finished' && request.bodyBytes === PAYLOAD.length));
  const target = confinedFile(context.downloads, live.path);
  await wait('History-free transfer finished and file exists', async () => !(await current(context.shell)).active
    .some(row => row.run_id === live.run_id && row.id === live.id) && fs.existsSync(target));
  context.report.files.push(fixtureFileProof(target, 'live-delete'));
  await search(context, '/download/live-delete', []);
  await stop(context);
  await init(context, fixture, false);
  const entries = (await current(context.shell)).history.entries;
  check(entries.length === 3 && [cancelled, interrupted, recovered].every(row => entries.some(item => sameOperation(row, item)))
    && diskHistory(context)?.length === 3, 'Deleted history reappeared or another record was removed');
  payloadProof(context, completed, 'completed');
  check(fileFingerprint(target).sha256 === hash(PAYLOAD), 'An active-history deletion removed or changed the downloaded file');
  context.report.checks.deletedRecordsStayedDeletedAndPayloadsPreserved = true;
  context.report.records = { completed: completed.record_id, cancelled: cancelled.record_id, interrupted: interrupted.record_id,
    recovered: recovered.record_id, deletedWhileActive: live.record_id };
}

async function verifyFolder(context, fixture) {
  const { folder } = await current(context.shell);
  const displayed = await context.shell.evaluate('document.getElementById("download-folder").textContent.trim()');
  check(typeof folder === 'string' && samePath(folder, context.downloads) && samePath(displayed, context.downloads),
    'The initial folder is not the owned profile downloads directory');
  await clickRoute(context, 'folder');
  const row = await historyEntry(context, fixture, 'folder', item => item.state === 'completed');
  context.report.files.push(payloadProof(context, row, 'folder'));
  context.report.checks.initialProfileFolderUsed = true;
}

async function verifySameFilename(context, fixture) {
  regular(context.downloads, true);
  const original = path.join(context.downloads, ROUTES['same-a'].file);
  const bytes = Buffer.from('Naru QA pre-existing file. Preserve these bytes.\n', 'utf8');
  fs.writeFileSync(original, bytes, { flag: 'wx' });
  await clickRoute(context, 'same-a');
  const a = await active(context, fixture, 'same-a', row => row.state === 'receiving' && row.received > 0);
  await clickRoute(context, 'same-b');
  const b = await active(context, fixture, 'same-b', row => row.state === 'receiving' && row.received > 0);
  const live = (await current(context.shell)).active;
  check(validOperation(a) && validOperation(b) && a.run_id === b.run_id && a.id !== b.id
    && live.some(row => sameOperation(row, a)) && live.some(row => sameOperation(row, b)),
  'The duplicate transfers did not reserve paths concurrently');
  const paths = [original, confinedFile(context.downloads, a.path), confinedFile(context.downloads, b.path)];
  check(new Set(paths.map(file => file.toLowerCase())).size === 3 && fileFingerprint(original).sha256 === hash(bytes),
    'A reservation reused the existing or another active download path');
  fixture.release('same-a', 'same-b');
  for (const [route, receiving] of [['same-a', a], ['same-b', b]]) {
    const complete = await historyEntry(context, fixture, route, row => sameOperation(row, receiving) && row.state === 'completed');
    check(samePath(complete.path, receiving.path), 'The completed transfer changed its reserved path');
    context.report.files.push(payloadProof(context, complete, route));
    await persisted(context, complete, 'completed');
  }
  check(fileFingerprint(original).sha256 === hash(bytes), 'The pre-existing file was overwritten');
  context.report.checks.concurrentReservationsAndOriginalPreserved = true;
}

// Two user-started downloads of one URL are separate operations. The resume
// re-announcement handling must never fold the second into the first.
async function verifySameUrl(context, fixture) {
  const route = 'same-url';
  await clickRoute(context, route);
  const first = await active(context, fixture, route, row => row.state === 'receiving' && row.received > 0);
  await clickRoute(context, route);
  const second = await wait('Second transfer of the same URL', async () => {
    const view = await current(context.shell);
    return view?.active.concat(view.history.entries).find(row => matches(row, fixture, route) && row.id !== first.id);
  });
  check(validOperation(first) && validOperation(second) && first.run_id === second.run_id
    && first.record_id !== second.record_id && !samePath(first.path, second.path),
  'A genuine second download of one URL was merged into the first');
  const held = (await current(context.shell)).active.find(row => sameOperation(row, first));
  check(held?.state === 'receiving' && held.received < PAYLOAD.length, 'The first transfer did not stay separate and held');
  fixture.release(route);
  for (const row of [first, second]) {
    const complete = await historyEntry(context, fixture, route, item => sameOperation(item, row) && item.state === 'completed');
    check(samePath(complete.path, row.path), 'A completed transfer changed its reserved path');
    context.report.files.push(payloadProof(context, complete, route));
    await persisted(context, complete, 'completed');
  }
  check(fixture.requests.filter(request => request.route === route).length === 2, 'Unexpected request count for two transfers');
  context.report.checks.sameUrlTransfersStayedSeparate = true;
}

async function run(context, variant) {
  const { report } = context;
  let fixture, stage = 'loopback fixture';
  try {
    fixture = await startFixture(CASES[variant]);
    stage = 'owned Windows app and v0.7 UI';
    await init(context, fixture);
    stage = variant;
    if (variant === 'range') await verifyRange(context, fixture, variant);
    else if (variant === 'no-range') {
      await verifyNoRange(context, fixture);
      report.limitations.push('WebView2 retries a dropped response by itself; a manual resume of this route is exercised only if the runtime exposes it.');
    } else if (variant === 'disconnect') {
      report.outcome = (await disconnect(context, fixture, variant)).state;
      report.limitations.push('A CanResume query failure requires separate fault injection.');
    } else if (variant === 'paused-cancel') {
      await cancelPaused(context, fixture);
      report.limitations.push('A COM Cancel failure requires separate fault injection.');
    } else if (variant === 'history') await verifyHistory(context, fixture);
    else if (variant === 'folder') await verifyFolder(context, fixture);
    else if (variant === 'same-url') await verifySameUrl(context, fixture);
    else await verifySameFilename(context, fixture);
    report.status = variant === 'folder' ? 'partial' : 'passed';
  } catch (error) {
    // Keep what the shell last rendered so a failed expectation can be told apart from an app fault.
    try { report.lastObservation = await context.shell?.evaluate('window.naruDownloadQaObservation'); }
    catch { /* The shell may already be gone. */ }
    report.failure = error instanceof CheckFailure ? { stage, message: error.message }
      // Harness faults (timeouts, CDP evaluation errors) keep their own text so a failed run can be diagnosed.
      : { stage, message: 'Unexpected download QA error', detail: String(error?.stack || error).slice(0, 1200) };
  } finally {
    try { await stop(context); }
    catch (error) {
      report.status = 'failed';
      report.cleanupFailure = error instanceof CheckFailure ? error.message : 'Owned window cleanup was not confirmed';
    }
    if (fixture) {
      try { await fixture.close(); report.checks.fixtureClosed = true; }
      catch { report.status = 'failed'; report.fixtureCleanupFailure = true; }
      report.http = fixture.requests;
    }
    report.finished = new Date().toISOString();
  }
}

async function main() {
  const args = process.argv.slice(2);
  if (!args.length || (args.length === 1 && args[0] === '--list')) {
    console.log(JSON.stringify({ usage: USAGE, state: 'Draft for an integrated 0.7 debug build. The compiled 0.6 UI lacks these controls.',
      folder: { automated: 'initial profile folder', native: FOLDER_MANUAL } }, null, 2));
    return;
  }
  check(args.length === 3 && args[0] === '--run' && args[1] === '--case' && Object.hasOwn(CASES, args[2]), USAGE);
  check(process.platform === 'win32' && Number(process.versions.node.split('.')[0]) >= 22 && typeof WebSocket === 'function',
    'Windows and Node.js 22+ are required');
  const variant = args[2];
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  check(samePath(project, PROJECT), 'Use the canonical D: NaruBrowser workspace');
  const app = path.join(project, 'target', 'debug', 'naru-browser.exe');
  regular(app);
  const tools = path.join(project, '.tools');
  const smoke = path.join(tools, 'smoke');
  const evidence = path.join(project, 'evidence');
  [tools, smoke, evidence].forEach(ensureDirectory);
  const profile = fs.mkdtempSync(path.join(smoke, 'download-v07-' + variant + '-'));
  const temp = path.join(profile, 'temp');
  const downloads = path.join(profile, 'downloads');
  [temp, downloads].forEach(ensureDirectory);
  const report = { scenario: variant, status: 'failed', started: new Date().toISOString(), app, profile,
    history: path.join(profile, 'download-history.json'), processes: [], checks: {}, files: [], limitations: [],
    fixture: { streamBytes: PAYLOAD.length, streamSha256: hash(PAYLOAD), smallBytes: SMALL.length, smallSha256: hash(SMALL) } };
  if (variant === 'folder') report.nativeFolderPicker = { status: 'not-executed', followUp: FOLDER_MANUAL };
  const requestStop = () => { interrupted = true; };
  process.on('SIGINT', requestStop);
  process.on('SIGTERM', requestStop);
  try { await run({ app, project, profile, temp, downloads, report }, variant); }
  finally {
    process.off('SIGINT', requestStop);
    process.off('SIGTERM', requestStop);
  }
  const file = path.join(evidence, 'download-controls-v07-' + variant + '.json');
  const temporary = file + '.' + randomUUID() + '.tmp';
  fs.writeFileSync(temporary, JSON.stringify(report, null, 2) + '\n', { flag: 'wx' });
  fs.renameSync(temporary, file);
  console.log(JSON.stringify(report, null, 2));
  if (report.status === 'failed') process.exitCode = 1;
}

if (require.main === module) main().catch(error => {
  console.error(error instanceof CheckFailure ? error.message : 'Could not start or report download controls QA');
  process.exitCode = 1;
});
