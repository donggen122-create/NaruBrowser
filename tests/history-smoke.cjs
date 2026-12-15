'use strict';
// Native WebView2 QA. The runner starts an app only with --run.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const net = require('node:net');
const path = require('node:path');
const { execFile, spawn } = require('node:child_process');
const { createHash } = require('node:crypto');
const { once } = require('node:events');
const { promisify } = require('node:util');
const { Cdp, until } = require('./native-smoke.cjs');

const SHELL_URL = 'https://naru.localhost/shell';
const RUN_COMMAND = 'node tests/history-smoke.cjs --run';
const ROUTES = { redirect: '/redirect-start', final: '/finished-url-marker', keep: '/keep-bookmark', other: '/other-visit', restored: '/restore-visit', alpha: '/bookmark-alpha', beta: '/bookmark-beta' };
const TITLES = { final: '방문 기록 최종 제목', keep: '기존 북마크', other: '보조 방문 기록', restored: '재시작 검증 방문 기록', alpha: '가져온 북마크 & <첫 항목>', beta: '두 번째 북마크' };
const CHECKS = [
  'Address bar redirect records only the final URL and its updated title',
  'A deliberate revisit increments the visit count once',
  'History searches by title and URL and opens a result in a new tab',
  'Deleting a single result preserves the other visited URL',
  'Recent-hour deletion requires confirmation and can be cancelled',
  'All-time deletion requires confirmation and can be cancelled',
  'Bookmark HTML preview and apply flatten folders and skip duplicate URLs',
  'HTML export writes expected contents and refuses an existing destination',
  'Graceful restart restores saved history and bookmarks',
  'Malformed history disables history operations and preserves the file bytes',
];
const LIMITS = [
  'The fixture server uses loopback HTTP. The recent-hour check covers recent visits created by the runner.',
  'The runner uses a fresh profile, a local HTML fixture and native shell controls. No account login or AI request is performed.',
];
const exec = promisify(execFile);
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');

function fixtureServer() {
  const titles = new Map(Object.entries(TITLES).map(([key, title]) => [ROUTES[key], title]));
  return http.createServer((request, response) => {
    const route = request.url;
    if (route === ROUTES.redirect) {
      response.writeHead(302, { Location: ROUTES.final, 'Cache-Control': 'no-store' }).end();
      return;
    }
    const title = titles.get(route);
    if (!title) { response.writeHead(404).end(); return; }
    const final = route === ROUTES.final;
    const lateTitle = final ? '<script>setTimeout(() => { document.title = ' + JSON.stringify(title) + '; }, 200);</script>' : '';
    response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' });
    response.end('<!doctype html><meta charset="utf-8"><title>' + (final ? '최초 페이지 제목' : title) + '</title>' + lateTitle + '<p>Naru history smoke fixture</p>');
  });
}

async function reservePorts() {
  for (let attempt = 0; attempt < 40; attempt++) {
    const base = 20000 + Math.floor(Math.random() * 30000);
    const listeners = [];
    try {
      for (const port of [base, base + 1]) {
        const server = net.createServer();
        listeners.push(server);
        server.listen(port, '127.0.0.1');
        await once(server, 'listening');
      }
      return [base, base + 1];
    } catch { /* Retry the adjacent pair. */ }
    finally { await Promise.all(listeners.map(server => new Promise(resolve => server.close(resolve)))); }
  }
  throw new Error('Could not reserve adjacent loopback CDP ports');
}

async function targets(port) {
  try {
    const response = await fetch('http://127.0.0.1:' + port + '/json/list', { signal: AbortSignal.timeout(1000) });
    if (!response.ok) return [];
    const result = await response.json();
    return Array.isArray(result) ? result : [];
  } catch { return []; }
}

function inputBookmarks(url) {
  return Buffer.from([
    '<!DOCTYPE NETSCAPE-Bookmark-file-1>',
    '<META HTTP-EQUIV="Content-Type" CONTENT="text/html; charset=UTF-8">',
    '<TITLE>Smoke bookmarks</TITLE><H1>Smoke bookmarks</H1><DL><p>',
    '<DT><A HREF="' + url.keep + '">기존 주소의 다른 이름</A>',
    '<DT><H3>중첩 폴더</H3><DL><p>',
    '<DT><A HREF="' + url.alpha + '">가져온 북마크 &amp; &lt;첫 항목&gt;</A>',
    '<DT><A HREF="' + url.beta + '">' + TITLES.beta + '</A>',
    '<DT><A HREF="' + url.alpha + '">파일 내부 중복</A>',
    '</DL><p></DL><p>',
  ].join('\n') + '\n');
}

async function main() {
  const args = process.argv.slice(2);
  if (!args.length || (args.length === 1 && args[0] === '--list')) {
    console.log(JSON.stringify({ checks: CHECKS, limitations: LIMITS, run: RUN_COMMAND }, null, 2));
    return;
  }
  assert.equal(args.shift(), '--run', 'Usage: node tests/history-smoke.cjs [--list | --run [--app PATH] [--timeout-ms NUMBER]]');
  assert(process.platform === 'win32', 'Native history smoke requires Windows');
  assert(Number(process.versions.node.split('.')[0]) >= 22 && typeof WebSocket === 'function', 'Node.js 22+ is required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  let app = path.join(project, 'target', 'debug', 'naru-browser.exe');
  let timeout = 30000;
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--app' && args[i + 1]) app = path.resolve(args[++i]);
    else if (args[i] === '--timeout-ms' && args[i + 1]) timeout = Number(args[++i]);
    else throw new Error('Unknown or incomplete argument: ' + args[i]);
  }
  assert(Number.isInteger(timeout) && timeout >= 5000 && timeout <= 120000, 'timeout-ms must be 5000..120000');
  app = fs.realpathSync(app);
  assert(fs.statSync(app).isFile() && path.basename(path.dirname(app)).toLowerCase() === 'debug', 'A debug/ executable is required');
  const artifactParent = path.join(project, 'artifacts');
  fs.mkdirSync(artifactParent, { recursive: true });
  assert.equal(fs.realpathSync(artifactParent), artifactParent, 'Artifacts must stay in the project');
  const artifacts = fs.mkdtempSync(path.join(artifactParent, 'history-smoke-'));
  const profile = path.join(artifacts, 'profile'), temp = path.join(artifacts, 'temp');
  fs.mkdirSync(profile);
  fs.mkdirSync(temp);
  const historyFile = path.join(profile, 'history.json'), sessionFile = path.join(profile, 'session.json');
  const source = path.join(artifacts, 'import-bookmarks.html'), output = path.join(artifacts, 'export-bookmarks.html');
  const reportPath = path.join(artifacts, 'report.json');
  const report = { started: new Date().toISOString(), app, artifacts, profile, limitations: LIMITS, checks: [], launches: [], passed: false };
  const server = fixtureServer();
  const readHistory = () => JSON.parse(fs.readFileSync(historyFile, 'utf8')).visits;
  const savedBookmarks = () => JSON.parse(fs.readFileSync(sessionFile, 'utf8')).bookmarks;
  let child, shell, interrupted = false;
  const interrupt = () => { interrupted = true; };
  process.once('SIGINT', interrupt);
  process.once('SIGTERM', interrupt);

  function assertActive() {
    if (interrupted || child?.finished) throw Object.assign(new Error(interrupted ? 'History smoke interrupted' : 'Owned debug app exited early'), { fatal: true });
  }
  const wait = (label, predicate) => until(label, () => { assertActive(); return predicate(); }, timeout);
  const observe = (label, expression) => wait(label, () => shell.evaluate(expression));
  const element = id => 'document.getElementById(' + JSON.stringify(id) + ')';
  const content = id => shell.evaluate(element(id) + '.textContent');
  const historyRows = () => shell.evaluate("[...document.querySelectorAll('#history-list .history-item')].map(row => ({ url: row.querySelector('.selectable-url').textContent, title: row.querySelector('[data-action=open]').textContent }))");
  const displayedBookmarks = () => shell.evaluate("[...document.querySelectorAll('#bookmarks .bookmark-item')].map(button => button.textContent.trim())");
  const tabCount = () => shell.evaluate("document.querySelectorAll('#tabs .tab-row').length");

  async function step(index, action) {
    const name = CHECKS[index], started = Date.now();
    console.log('START ' + name);
    try {
      assertActive();
      const detail = await action();
      assertActive();
      report.checks.push({ name, passed: true, durationMs: Date.now() - started, detail });
      console.log('PASS ' + name);
    } catch (error) {
      report.checks.push({ name, passed: false, durationMs: Date.now() - started, error: error.stack });
      throw error;
    }
  }

  async function key(keyName, windowsVirtualKeyCode) {
    const params = { key: keyName, code: keyName, windowsVirtualKeyCode };
    await shell.send('Input.dispatchKeyEvent', { type: 'keyDown', ...params });
    await shell.send('Input.dispatchKeyEvent', { type: 'keyUp', ...params });
  }

  async function openDetails(id) {
    if (!(await shell.evaluate(element(id) + '.open'))) await shell.click('#' + id + ' > summary');
    await observe('open ' + id, element(id) + '.open');
  }

  async function waitAddress(expected) {
    await observe('completed navigation ' + expected, element('address') + '.value === ' + JSON.stringify(expected) + " && document.querySelector('.toolbar').getAttribute('data-loading') === 'false'");
  }

  async function navigate(input, expected = input) {
    await shell.closeSettings();
    await shell.address(input);
    await waitAddress(expected);
  }

  async function openHistory() {
    if (await shell.evaluate(element('history-panel') + '.getClientRects().length === 0')) await shell.openSettings('history');
    await observe('history settings visible', element('history-panel') + '.getClientRects().length > 0');
  }

  const waitVisit = (url, predicate = () => true) => wait('persisted visit ' + url, () => readHistory().find(item => item.url === url && predicate(item)));
  const waitRows = (label, predicate) => wait(label, async () => { const rows = await historyRows(); return predicate(rows) && rows; });

  async function clearSearch() {
    assert(await shell.evaluate("(() => { const input = document.getElementById('history-search'); input.focus(); input.select(); return document.activeElement === input; })()"));
    await key('Backspace', 8);
    await observe('empty history search input', element('history-search') + ".value === ''");
  }

  async function clearRange(range, expectedLabel) {
    await openDetails('history-clear-tools');
    assert(await shell.evaluate("(() => { const select = document.getElementById('history-clear-range'); select.focus(); return document.activeElement === select; })()"));
    await key(range === 'hour' ? 'Home' : 'End', range === 'hour' ? 36 : 35);
    await observe('selected deletion range', element('history-clear-range') + '.value === ' + JSON.stringify(range));
    const before = readHistory();
    assert(before.length > 0);
    await shell.click('#history-clear');
    await observe('bulk deletion confirmation visible', '!' + element('history-clear-confirm') + '.hidden');
    assert.match(await content('history-clear-confirm-text'), expectedLabel);
    assert.deepEqual(readHistory(), before);
    await shell.click('#history-clear-confirm-no');
    await observe('bulk deletion confirmation dismissed', element('history-clear-confirm') + '.hidden');
    assert.deepEqual(readHistory(), before);
    await shell.click('#history-clear');
    await shell.click('#history-clear-confirm-yes');
    await wait('bulk deletion persisted', () => readHistory().length === 0);
    await observe('bulk deletion reflected in UI', element('history-clear') + '.disabled && ' + element('history-list') + '.children.length === 0');
    return { range, deletedUrls: before.map(item => item.url) };
  }

  async function start() {
    const ports = await reservePorts();
    const env = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_CDP_PORT: String(ports[0]) };
    const launched = spawn(app, ['--profile', profile], { cwd: project, env, windowsHide: true, stdio: 'ignore' });
    child = launched;
    const launch = { pid: launched.pid, ports, profile };
    report.launches.push(launch);
    launched.once('error', error => { launched.finished = true; launch.spawnError = error.message; });
    launched.once('exit', (code, signal) => { launched.finished = true; launch.exitCode = code; launch.signal = signal; });
    shell = await wait('owned shell with history controls', async () => {
      const target = (await targets(ports[0])).find(item => item.type === 'page' && item.url === SHELL_URL && item.webSocketDebuggerUrl);
      if (!target) return false;
      const candidate = await Cdp.connect(target, [ports[0]]);
      try { if (await candidate.evaluate("!!document.querySelector('#feature-history:enabled')")) return candidate; }
      catch { /* The shell may still be loading. */ }
      candidate.close();
      return false;
    });
    await openHistory();
  }

  async function stop() {
    shell?.close();
    shell = null;
    if (!child) return;
    const owned = child, launch = report.launches.at(-1);
    if (report.remainingOwnedPid) throw new Error('Owned app awaits manual closure');
    try {
      if (!owned.finished) {
        const script = "$ErrorActionPreference='Stop'; $p=Get-Process -Id ([int]$env:NARU_HISTORY_QA_PID) -ErrorAction SilentlyContinue; if(!$p){exit 0}; if($p.Path -ine $env:NARU_HISTORY_QA_EXE){throw 'Owned executable path mismatch'}; if(!$p.CloseMainWindow()){throw 'CloseMainWindow returned false'}";
        const env = { ...process.env, TEMP: temp, TMP: temp, NARU_HISTORY_QA_PID: String(owned.pid), NARU_HISTORY_QA_EXE: app };
        await exec('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], { env, timeout: 8000, windowsHide: true });
        await until('owned app exit', () => owned.finished, 10000);
      }
      assert.equal(launch.exitCode, 0, 'Owned debug app must exit normally');
      child = null;
      await until('old shell debug target released', async () => (await targets(launch.ports[0])).length === 0, 10000);
    } catch (error) {
      if (!owned.finished) { report.remainingOwnedPid = owned.pid; owned.unref(); }
      throw error;
    }
  }

  try {
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const base = 'http://127.0.0.1:' + server.address().port;
    const url = Object.fromEntries(Object.entries(ROUTES).map(([key, route]) => [key, base + route]));
    const imported = inputBookmarks(url);
    fs.writeFileSync(source, imported, { flag: 'wx' });
    const expectedBookmarks = ['keep', 'alpha', 'beta'].map(key => ({ url: url[key], title: TITLES[key] }));
    const expectedLabels = expectedBookmarks.map(item => item.title);
    const assertBookmarks = () => assert.deepEqual(savedBookmarks().map(({ url, title }) => ({ url, title })), expectedBookmarks);

    await step(0, async () => {
      await start();
      await observe('ready history search', '!' + element('history-search') + '.disabled');
      await navigate(url.redirect, url.final);
      const visit = await waitVisit(url.final, item => item.title === TITLES.final);
      assert.equal(visit.visit_count, 1);
      assert.deepEqual(readHistory().map(item => item.url), [url.final]);
      await openHistory();
      await waitRows('only the final redirect destination in history', rows => rows.length === 1 && rows[0].url === url.final && rows[0].title === TITLES.final);
      return { redirect: url.redirect, visit };
    });
    await step(1, async () => {
      await navigate(url.keep);
      await waitVisit(url.keep, item => item.title === TITLES.keep);
      await shell.click('#bookmark');
      await wait('existing bookmark displayed', async () => (await displayedBookmarks()).includes(TITLES.keep));
      await navigate(url.redirect, url.final);
      const visit = await waitVisit(url.final, item => item.visit_count === 2 && item.title === TITLES.final);
      assert(!readHistory().some(item => item.url === url.redirect));
      return visit;
    });
    await step(2, async () => {
      await openHistory();
      await shell.fill('#history-search', '최종 제목');
      await waitRows('title query result', rows => rows.length === 1 && rows[0].url === url.final);
      await shell.fill('#history-search', 'keep-bookmark');
      await waitRows('URL query result', rows => rows.length === 1 && rows[0].url === url.keep);
      const before = await tabCount();
      await shell.click('#history-list [data-action="open"]');
      await waitAddress(url.keep);
      await wait('history entry opened in new tab', async () => (await tabCount()) === before + 1);
      await waitVisit(url.keep, item => item.visit_count === 2);
      return { titleMatch: url.final, urlMatch: url.keep, tabs: before + 1 };
    });
    await step(3, async () => {
      await openHistory();
      await shell.fill('#history-search', 'finished-url-marker');
      await waitRows('target for URL deletion', rows => rows.length === 1 && rows[0].url === url.final);
      await shell.click('#history-list [data-action="remove"]');
      await wait('single URL deletion persisted', () => {
        const entries = readHistory();
        return entries.length === 1 && entries[0].url === url.keep;
      });
      await observe('deleted history row removed from search', element('history-list') + '.children.length === 0');
      await clearSearch();
      await waitRows('other URL still visible', rows => rows.length === 1 && rows[0].url === url.keep);
      return { removed: url.final, preserved: url.keep };
    });
    await step(4, () => clearRange('hour', /1시간/));
    await step(5, async () => {
      await navigate(url.other);
      await waitVisit(url.other, item => item.title === TITLES.other);
      await navigate(url.restored);
      await waitVisit(url.restored, item => item.title === TITLES.restored);
      await openHistory();
      const result = await clearRange('all', /모든 방문 기록/);
      await navigate(url.keep);
      await waitVisit(url.keep, item => item.title === TITLES.keep);
      await navigate(url.restored);
      await waitVisit(url.restored, item => item.title === TITLES.restored);
      return result;
    });
    await step(6, async () => {
      await openHistory();
      await openDetails('history-bookmarks');
      const body = await content('history-bookmarks');
      assert.match(body, /폴더 안의 북마크는 하나의 목록으로/);
      assert.deepEqual(await displayedBookmarks(), [TITLES.keep]);
      await shell.fill('#bookmarks-import-path', source);
      await shell.click('#bookmarks-import-preview');
      await observe('reviewed import path and count', element('bookmarks-import-source') + '.textContent === ' + JSON.stringify(source) + ' && ' + element('bookmarks-import-count') + ".textContent.includes('3개') && !" + element('bookmarks-import-apply') + '.disabled');
      assert.deepEqual(await displayedBookmarks(), [TITLES.keep]);
      await shell.click('#bookmarks-import-apply');
      await observe('native import result reports two additions', element('bookmarks-result') + ".textContent.includes('2개를 추가')");
      await wait('flat bookmark labels displayed', async () => JSON.stringify(await displayedBookmarks()) === JSON.stringify(expectedLabels));
      assertBookmarks();
      assert.deepEqual(fs.readFileSync(source), imported);
      return { previewCount: 3, addedCount: 2, bookmarks: expectedBookmarks, sourceSha256: sha256(imported) };
    });
    await step(7, async () => {
      assert(!fs.existsSync(output));
      await shell.fill('#bookmarks-export-path', output);
      await shell.click('#bookmarks-export');
      await observe('native export success', element('bookmarks-result') + ".textContent.includes('내보냈습니다')");
      const bytes = fs.readFileSync(output), modified = fs.statSync(output).mtimeMs;
      const html = bytes.toString('utf8');
      assert.match(html, /<!DOCTYPE NETSCAPE-Bookmark-file-1>/);
      const links = Array.from(html.matchAll(/<A HREF="([^"]+)"/g), match => match[1]);
      assert.deepEqual(links, expectedBookmarks.map(item => item.url));
      assert(html.includes(TITLES.keep) && html.includes(TITLES.beta) && html.includes('가져온 북마크 &amp; &lt;첫 항목&gt;'));
      await shell.click('#bookmarks-export');
      await observe('existing destination rejected', element('bookmarks-result') + ".textContent.includes('이전 파일을 보존')");
      assert.deepEqual(fs.readFileSync(output), bytes);
      assert.equal(fs.statSync(output).mtimeMs, modified);
      return { output, byteCount: bytes.length, sha256: sha256(bytes) };
    });
    await step(8, async () => {
      await stop();
      const before = readHistory();
      assert.deepEqual(before.map(item => item.url).sort(), [url.keep, url.restored].sort());
      assertBookmarks();
      await start();
      const rows = await waitRows('history restored in shell', rows => rows.length === 2 && rows.some(item => item.url === url.restored && item.title === TITLES.restored) && rows.some(item => item.url === url.keep && item.title === TITLES.keep));
      assert.deepEqual(await displayedBookmarks(), expectedLabels);
      assertBookmarks();
      return { rows, bookmarkCount: expectedBookmarks.length };
    });
    await step(9, async () => {
      await stop();
      assert.equal(fs.realpathSync(profile), profile);
      assert.equal(fs.realpathSync(historyFile), historyFile);
      const original = fs.readFileSync(historyFile);
      report.lastGoodHistory = { bytes: original.length, sha256: sha256(original), entries: JSON.parse(original.toString('utf8')).visits };
      const malformed = Buffer.from('{"version":1,"visits":[\n');
      fs.writeFileSync(historyFile, malformed);
      await start();
      await observe('malformed history error visible', '!' + element('history-error') + '.hidden && ' + element('history-error') + ".textContent.includes('원본을 보존')");
      await openDetails('history-clear-tools');
      assert(await shell.evaluate("['history-search','history-clear-range','history-clear'].every(id => document.getElementById(id).disabled) && document.getElementById('history-list').children.length === 0"));
      await navigate(url.other);
      await openHistory();
      await openDetails('history-bookmarks');
      assert(await shell.evaluate('!' + element('bookmarks-import-path') + '.disabled'));
      assert.deepEqual(await displayedBookmarks(), expectedLabels);
      assert.deepEqual(fs.readFileSync(historyFile), malformed);
      await stop();
      assert.deepEqual(fs.readFileSync(historyFile), malformed);
      return { preservedMalformedSha256: sha256(malformed), bytes: malformed.length };
    });
    report.passed = true;
  } catch (error) {
    report.error = error.stack;
    process.exitCode = 1;
  } finally {
    try { await stop(); }
    catch (error) { report.cleanupError = error.stack; report.passed = false; process.exitCode = 1; }
    if (server.listening) await new Promise(resolve => { server.closeAllConnections(); server.close(resolve); });
    if (interrupted) { report.interrupted = true; report.passed = false; process.exitCode = 130; }
    report.finished = new Date().toISOString();
    fs.writeFileSync(reportPath, JSON.stringify(report, null, 2) + '\n');
    console.log('RESULT ' + (report.passed ? 'PASS' : 'FAIL') + ' report=' + reportPath);
    process.removeListener('SIGINT', interrupt);
    process.removeListener('SIGTERM', interrupt);
  }
}

if (require.main === module) main().catch(error => { console.error(error.stack); process.exitCode = 1; });
